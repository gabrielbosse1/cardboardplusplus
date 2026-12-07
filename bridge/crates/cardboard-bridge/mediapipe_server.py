"""MediaPipe Hand Landmarker over TCP.

Listens on 127.0.0.1:42073, accepts connections from the Rust bridge.
Each connection: bridge sends raw JPEG bytes, server runs hand detection
and replies with a fixed-size binary frame.

Wire protocol (little-endian), one TCP connection, sequential requests:
  Bridge -> Server:  [4 bytes u32 LE: jpeg_length] [jpeg_length bytes: JPEG data]
  Server replies:
    [1 byte: num_hands]
    Per hand:
      [1 byte: handedness (0=left, 1=right)]
      [4 bytes f32 LE: score]
      [21 * 3 * 4 = 252 bytes: 21 image landmarks as (x,y,z) f32 LE each]
      [21 * 3 * 4 = 252 bytes: 21 world landmarks as (x,y,z) f32 LE each, meters]
    If num_hands == 0: just the 1 zero byte.

  Live config (no restart needed):
  Bridge -> Server:  [4 bytes u32 LE: 0xFFFFFFFF] [1 byte kind=0x01]
                     [4 bytes f32 LE: min_detection]
                     [4 bytes f32 LE: min_presence]
                     [4 bytes f32 LE: min_tracking]
                     [4 bytes f32 LE: palm_every (frames between full palm
                      re-scans; 0 = re-scan opportunity every frame)]
  Server recreates the landmarker and replies b"\\x00" as ack.
  A JPEG can never be 4 GiB, so the sentinel can't collide with a frame.

Palm detection cost: MediaPipe's VIDEO tracker re-runs the (expensive) palm
detector on every frame while any hand slot is unfilled. With two hand slots
and only one hand in view that tax is paid forever (~2.4x per-frame cost).
To make the palm detector run "only sometimes", the tracker drops to ONE slot
(cheap pure landmark tracking) and a separate stateless IMAGE-mode detector
(num_hands=2, full palm scan) re-scans on a schedule; when it consistently
sees a different hand count the tracker is replaced with the matching slot
count. palm_every=0 keeps the tracker at two slots (MediaPipe then re-scans
every frame by itself — maximum responsiveness, maximum cost).

CRITICAL LATENCY RULE (this fixed the "6 fps tracking / blinking skeleton"
regression): the per-request path must never block on a scan or on a tracker
rebuild. Rebuilding a landmarker loads the model and can take hundreds of ms
to seconds on a SteamVR-loaded CPU; doing that inside a request blew the
bridge's read timeout, the bridge dropped the connection, the sidecar exited
(serves exactly one), and the 5 s respawn loop turned tracking into bursts —
an average "6 fps" with the skeleton blinking in and out. So the scan AND the
replacement-tracker build both run on a background thread; the request loop
only performs an instant reference swap of an already-built tracker.
"""

import os
import queue
import socket
import struct
import sys
import threading
import time

import cv2
import numpy as np
from mediapipe.tasks.python import BaseOptions
from mediapipe.tasks.python.vision import HandLandmarker, HandLandmarkerOptions, RunningMode

MODEL_PATH = str(__import__("pathlib").Path(__file__).parent / "models" / "hand_landmarker.task")
PORT = 42073
# Both hands are always supported: the tracker runs with up to MAX_HANDS
# slots and only ever drops to one slot between palm re-scans.
MAX_HANDS = 2
# Default frames between full palm re-scans (bridge can retune live).
PALM_EVERY_DEFAULT = 15
# Cadence of the video tracker the bridge is told about (used only to convert
# palm_every frames into a wall-clock scan interval).
FRAME_INTERVAL_S = 0.033
# A slot-count switch needs this many consecutive agreeing scans and this
# much wall-clock time since the last switch. One noisy scan (MediaPipe can
# briefly report two overlapping detections for a single hand) must never
# trigger a tracker rebuild storm.
SWITCH_AGREE_SCANS = 2
SWITCH_MIN_INTERVAL_S = 2.0

# Length prefix that can never be a JPEG: selects a config frame instead.
CONFIG_SENTINEL = 0xFFFFFFFF
CONFIG_KIND_MODEL = 0x01
CONFIG_BODY_LEN = 1 + 4 * 4  # kind + 4× f32 LE (detection/presence/tracking/palm_every)

# The VIDEO-mode tracker. Replaced (instant reference swap) when the scan
# thread publishes a matching-slot replacement; recreated eagerly on config.
landmarker = None
# Slots the tracker currently runs with (1..=MAX_HANDS).
tracker_hands = MAX_HANDS
# Stateless IMAGE-mode full detector used for the periodic palm re-scan.
# Created eagerly at startup; recreated lazily in the scan thread on config
# changes or failures.
scanner = None
# Frames between palm re-scans (0 = never drop the second slot).
palm_every = PALM_EVERY_DEFAULT
# Live thresholds (retuned by config frames, used on every creation).
live_cfg = (0.5, 0.5, 0.5)
# Hands the tracker reported on the previous frame: while both slots are
# filled there is nothing to re-scan for.
last_count = 0

# Newest frame handed to the scan thread (latest-wins, size 1).
scan_queue = queue.Queue(maxsize=1)
# A ready-built replacement tracker published by the scan thread, plus the
# slot count it was built for. Swapped into `landmarker` by the request loop.
swap_lock = threading.Lock()
pending_tracker = None
pending_tracker_hands = 0

# VIDEO mode requires strictly increasing timestamps, and `landmarker` outlives
# the connection that created it. A per-connection counter restarts at 0 and
# hands the model a timestamp it has already consumed, which makes every
# detect_for_video raise for the rest of the process's life.
#
# Advances by the MEASURED interval between frames that reach the tracker
# (clamped to a plausible 10–100 ms cadence), so the motion model is told the
# truth about how much time passed: inference no longer runs at the camera's
# cadence once it is decoupled from the receive loop. Frames rejected before
# inference (undecodable JPEG, wrong channel count) consume no timestamp and
# must not advance it.
frame_idx = 0
timestamp_ms = 0.0
last_infer_time = None


def create_landmarker(min_detection=0.5, min_presence=0.5, min_tracking=0.5,
                      hands=MAX_HANDS, mode=RunningMode.VIDEO):
    # Inference is CPU-only: MediaPipe's GPU delegate is built for Linux
    # ("GPU support is currently limited to Ubuntu platforms"), and the Windows
    # wheels disable it in build flags. Cost is ~30ms/frame with no hand and
    # ~50ms with one, which is what caps hand tracking near 20fps.
    opts = HandLandmarkerOptions(
        base_options=BaseOptions(model_asset_path=MODEL_PATH),
        running_mode=mode,
        num_hands=max(1, min(int(hands), MAX_HANDS)),
        min_hand_detection_confidence=min_detection,
        min_hand_presence_confidence=min_presence,
        min_tracking_confidence=min_tracking,
    )
    return HandLandmarker.create_from_options(opts)


def handle_config(conn):
    """One sentinel-selected config frame: recreate models, ack 0x00."""
    global landmarker, scanner, palm_every, live_cfg, last_count, tracker_hands
    global pending_tracker, pending_tracker_hands
    body = recv_exact(conn, CONFIG_BODY_LEN)
    if body is None:
        return
    if body[0] == CONFIG_KIND_MODEL:
        det, pres, track, every = struct.unpack("<ffff", body[1:17])
        # Clamp so a corrupt frame can't wedge the model with NaNs.
        det = min(max(det, 0.01), 1.0)
        pres = min(max(pres, 0.01), 1.0)
        track = min(max(track, 0.01), 1.0)
        palm_every = max(0, min(int(every), 1000))
        live_cfg = (det, pres, track)
        # Reset to full capability: with palm_every=0 the tracker must keep
        # both slots forever (MediaPipe re-scans every frame by itself); with
        # palm_every>0 the scan thread trims the count back down if only one
        # hand is in view. Never let a stale slot count survive a config.
        tracker_hands = MAX_HANDS
        landmarker = create_landmarker(det, pres, track, tracker_hands)
        # Discard any in-flight replacement built with the old thresholds.
        with swap_lock:
            pending_tracker = None
            pending_tracker_hands = 0
        # The scanner picks the new thresholds up on its next lazy rebuild.
        scanner = None
        last_count = 0
        print(f"[mediapipe] model config: detection={det:.2f} presence={pres:.2f} "
              f"tracking={track:.2f} palm_every={palm_every}", file=sys.stderr)
        sys.stderr.flush()
    try:
        conn.sendall(b"\x00")
    except OSError:
        pass


def scan_loop():
    """Background palm re-scan: owns the scanner AND builds replacement
    trackers, so neither ever blocks the request path. Reads the newest
    offered frame (latest-wins), runs the full-frame detector on its own
    cadence, and publishes a ready-built replacement tracker only after the
    scan consistently disagrees with the current slot count."""
    global scanner, pending_tracker, pending_tracker_hands
    last_offer_seen = None
    agree = 0
    last_switch = 0.0
    while True:
        try:
            mp_image = scan_queue.get(timeout=0.25)
        except queue.Empty:
            continue
        if palm_every <= 0:
            # Never drop the second slot; drop any stale offer.
            agree = 0
            continue
        if last_offer_seen is mp_image:
            continue
        last_offer_seen = mp_image
        if scanner is None:
            try:
                scanner = create_landmarker(*live_cfg, MAX_HANDS, RunningMode.IMAGE)
            except Exception as exc:
                print(f"[mediapipe] palm scanner creation failed: {exc!r}", file=sys.stderr)
                sys.stderr.flush()
                time.sleep(1.0)
                continue
        try:
            scan = scanner.detect(mp_image)
        except Exception as exc:
            print(f"[mediapipe] palm scan failed: {exc!r}", file=sys.stderr)
            sys.stderr.flush()
            scanner = None
            continue
        count = len(scan.hand_landmarks or [])
        want = MAX_HANDS if count >= MAX_HANDS else 1
        if want == tracker_hands:
            agree = 0
            continue
        agree += 1
        now_s = time.monotonic()
        if agree < SWITCH_AGREE_SCANS or now_s - last_switch < SWITCH_MIN_INTERVAL_S:
            continue
        # Build the replacement HERE (model load happens off the request
        # path); the request loop swaps it in with zero cost.
        try:
            replacement = create_landmarker(*live_cfg, want, RunningMode.VIDEO)
        except Exception as exc:
            print(f"[mediapipe] tracker rebuild failed: {exc!r}", file=sys.stderr)
            sys.stderr.flush()
            time.sleep(1.0)
            continue
        with swap_lock:
            pending_tracker = replacement
            pending_tracker_hands = want
        last_switch = now_s
        agree = 0
        print(f"[mediapipe] palm scan found {count} hand(s); publishing {want}-slot tracker",
              file=sys.stderr)
        sys.stderr.flush()


def maybe_swap_tracker():
    """Instantly adopt a replacement tracker the scan thread finished
    building. O(1): never loads a model, never runs inference."""
    global landmarker, tracker_hands, pending_tracker, pending_tracker_hands
    with swap_lock:
        if pending_tracker is None:
            return
        replacement = pending_tracker
        want = pending_tracker_hands
        # Consume the offer so a stale tracker is never kept alive or
        # re-checked; the scan thread publishes a fresh one when needed.
        pending_tracker = None
        pending_tracker_hands = 0
    # Reference swap is atomic under the GIL and the request thread is the
    # only writer of `landmarker`.
    if want != tracker_hands:
        landmarker = replacement
        tracker_hands = want


def recv_exact(conn, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


def handle_connection(conn):
    global landmarker, frame_idx, timestamp_ms, last_infer_time, last_count
    last_scan_offer = 0.0
    try:
        while True:
            # Read length-prefixed JPEG frame
            hdr = recv_exact(conn, 4)
            if hdr is None:
                break
            jpeg_len = struct.unpack("<I", hdr)[0]
            if jpeg_len == CONFIG_SENTINEL:
                handle_config(conn)
                continue
            if jpeg_len > 10_000_000:
                break  # sanity limit 10MB
            jpeg_data = recv_exact(conn, jpeg_len)
            if jpeg_data is None:
                break

            # Decode JPEG
            arr = np.frombuffer(jpeg_data, dtype=np.uint8)
            bgr = cv2.imdecode(arr, cv2.IMREAD_COLOR)
            if bgr is None:
                # Send zero-hands response
                conn.sendall(b"\x00")
                continue

            if bgr.ndim != 3 or bgr.shape[2] != 3:
                # Landmarks need 3 channels; a non-color decode would make
                # cvtColor raise and kill the connection.
                conn.sendall(b"\x00")
                continue

            rgb = cv2.cvtColor(bgr, cv2.COLOR_BGR2RGB)
            mp_image = __import__("mediapipe").Image(image_format=__import__("mediapipe").ImageFormat.SRGB, data=rgb)

            # Adopt a ready-built replacement tracker, if the scan thread
            # published one (instant reference swap).
            maybe_swap_tracker()

            # Offer the newest frame to the scan thread on its cadence.
            # Non-blocking latest-wins: the scan thread is never allowed to
            # stall this loop.
            now_s = time.monotonic()
            if palm_every > 0 and last_count < MAX_HANDS \
                    and now_s - last_scan_offer >= palm_every * FRAME_INTERVAL_S:
                last_scan_offer = now_s
                try:
                    scan_queue.put_nowait(mp_image)
                except queue.Full:
                    pass

            # Monotonic per-frame timestamp (VIDEO mode requires non-decreasing
            # timestamps; wall-clock can jump on NTP/sleep adjustments). The
            # step is the measured interval between frames that reach the
            # tracker, clamped to a 10–100 ms cadence: the motion model reads
            # that step, and inference runs at its own pace, not the camera's.
            now_s = time.perf_counter()
            if last_infer_time is None:
                step_ms = 33.0
            else:
                step_ms = min(100.0, max(10.0, (now_s - last_infer_time) * 1000.0))
            last_infer_time = now_s
            timestamp_ms += step_ms

            try:
                result = landmarker.detect_for_video(mp_image, int(timestamp_ms))
            except Exception as exc:
                # Drop this frame only; report zero hands and keep serving.
                print(f"[mediapipe] frame {frame_idx} failed: {exc!r}", file=sys.stderr)
                sys.stderr.flush()
                conn.sendall(b"\x00")
                frame_idx += 1
                continue
            frame_idx += 1
            last_count = len(result.hand_landmarks or [])

            # Build binary response
            hands = result.hand_landmarks or []
            world_hands = result.hand_world_landmarks or []
            handednesses = result.handedness or []
            n = min(len(hands), MAX_HANDS)
            buf = bytearray([n])
            for i in range(n):
                lm = hands[i]
                wh = world_hands[i] if i < len(world_hands) else None
                hh = handednesses[i][0].category_name if handednesses[i] else "Right"
                h_code = 0 if hh == "Left" else 1
                score = handednesses[i][0].score if handednesses[i] else 0.0
                buf.append(h_code)
                buf.extend(struct.pack("<f", score))
                for pt in lm:
                    buf.extend(struct.pack("<fff", pt.x, pt.y, pt.z))
                if wh:
                    for pt in wh:
                        buf.extend(struct.pack("<fff", pt.x, pt.y, pt.z))
                else:
                    for _ in range(21):
                        buf.extend(struct.pack("<fff", 0.0, 0.0, 0.0))

            conn.sendall(bytes(buf))
    except (ConnectionResetError, BrokenPipeError, OSError):
        pass
    except Exception as exc:
        # A per-frame failure (bad JPEG, model error) must not take the whole
        # sidecar down: the bridge holds no other recovery path, and a dead
        # sidecar means hand tracking is gone until the bridge restarts.
        print(f"[mediapipe] fatal in connection handler: {exc!r}", file=sys.stderr)
        sys.stderr.flush()


def main():
    global landmarker, scanner
    print(f"[mediapipe] loading model from {MODEL_PATH}", file=sys.stderr)
    landmarker = create_landmarker()
    try:
        # Eager: a lazy first scan would otherwise pay the model load
        # mid-session as a one-frame skeleton freeze.
        scanner = create_landmarker(*live_cfg, MAX_HANDS, RunningMode.IMAGE)
    except Exception as exc:
        scanner = None
        print(f"[mediapipe] palm scanner unavailable: {exc!r}", file=sys.stderr)
    print(f"[mediapipe] model loaded, listening on 127.0.0.1:{PORT}", file=sys.stderr)
    sys.stderr.flush()

    worker = threading.Thread(target=scan_loop, daemon=True)
    worker.start()

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", PORT))
    srv.listen(1)
    srv.settimeout(1.0)

    # Serves exactly one bridge: when that connection ends the sidecar has
    # no purpose, so it exits. os._exit discards the socket without an
    # active close, so port 42073 is immediately free for the next bridge
    # (no TIME_WAIT) and a killed bridge never orphans this process.
    while True:
        try:
            conn, addr = srv.accept()
            print(f"[mediapipe] bridge connected from {addr}", file=sys.stderr)
            sys.stderr.flush()
            handle_connection(conn)
            print("[mediapipe] bridge disconnected, exiting", file=sys.stderr)
            sys.stderr.flush()
        except socket.timeout:
            continue
        except KeyboardInterrupt:
            break
        os._exit(0)


if __name__ == "__main__":
    main()

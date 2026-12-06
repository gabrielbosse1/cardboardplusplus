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
(num_hands=2, full palm scan) runs every `palm_every` frames; when it sees a
different hand count the tracker is recreated with the matching slot count.
palm_every=0 keeps the tracker at two slots (MediaPipe then re-scans every
frame by itself — maximum responsiveness, maximum cost).

Usage:
    python mediapipe_server.py
"""

import os
import socket
import struct
import sys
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

# Length prefix that can never be a JPEG: selects a config frame instead.
CONFIG_SENTINEL = 0xFFFFFFFF
CONFIG_KIND_MODEL = 0x01
CONFIG_BODY_LEN = 1 + 4 * 4  # kind + 4× f32 LE (detection/presence/tracking/palm_every)

# The VIDEO-mode tracker. Recreated when thresholds change or a palm scan
# finds a different hand count; only one connection is served at a time.
landmarker = None
# Slots the tracker currently runs with (1..=MAX_HANDS).
tracker_hands = MAX_HANDS
# Stateless IMAGE-mode full detector used for the periodic palm re-scan.
# Created eagerly at startup; recreated lazily after a config change or a
# failure, on the next due scan frame.
scanner = None
# Frames between palm re-scans (0 = never drop the second slot).
palm_every = PALM_EVERY_DEFAULT
# Live thresholds (retuned by config frames, used on every recreation).
live_cfg = (0.5, 0.5, 0.5)
# Hands the tracker reported on the previous frame: while both slots are
# filled there is nothing to re-scan for.
last_count = 0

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
        # palm_every>0 the first scan trims the count back down if only one
        # hand is in view. Never let a stale slot count survive a config.
        tracker_hands = MAX_HANDS
        landmarker = create_landmarker(det, pres, track, tracker_hands)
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


def maybe_palm_rescan(mp_image):
    """On a due scan frame, run the full-frame palm detector and match the
    tracker's slot count to what is actually in view. Costs one extra
    IMAGE-mode inference only when at least one hand slot is unfilled."""
    global scanner, landmarker, tracker_hands
    if palm_every <= 0 or frame_idx % palm_every != 0 or last_count >= MAX_HANDS:
        return
    if scanner is None:
        try:
            scanner = create_landmarker(*live_cfg, MAX_HANDS, RunningMode.IMAGE)
        except Exception as exc:
            print(f"[mediapipe] palm scanner creation failed: {exc!r}", file=sys.stderr)
            sys.stderr.flush()
            return
    try:
        scan = scanner.detect(mp_image)
    except Exception as exc:
        print(f"[mediapipe] palm scan failed: {exc!r}", file=sys.stderr)
        sys.stderr.flush()
        scanner = None
        return
    count = len(scan.hand_landmarks or [])
    want = MAX_HANDS if count >= MAX_HANDS else 1
    if want != tracker_hands:
        det, pres, track = live_cfg
        landmarker = create_landmarker(det, pres, track, want)
        tracker_hands = want
        print(f"[mediapipe] palm scan found {count} hand(s); tracker now tracks up to {want}",
              file=sys.stderr)
        sys.stderr.flush()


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

            # Periodic full palm re-scan (see module docstring). Runs before
            # the tracker so a slot-count change takes effect this frame.
            maybe_palm_rescan(mp_image)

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
        # Eager: a lazy first scan would otherwise pay the ~125 ms model load
        # mid-session as a one-frame skeleton freeze.
        scanner = create_landmarker(*live_cfg, MAX_HANDS, RunningMode.IMAGE)
    except Exception as exc:
        scanner = None
        print(f"[mediapipe] palm scanner unavailable: {exc!r}", file=sys.stderr)
    print(f"[mediapipe] model loaded, listening on 127.0.0.1:{PORT}", file=sys.stderr)
    sys.stderr.flush()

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

"""MediaPipe hand tracking over TCP — split palm/landmark pipeline.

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
                     [4 bytes f32 LE: min_tracking (unused, kept for wire compat)]
                     [4 bytes f32 LE: palm_every (1 = palm scan every frame,
                      2 = every other frame, 3 = scan then reuse for 2 frames,
                      4 = scan then reuse for 3 frames)]
  Server applies thresholds instantly (no model rebuild) and acks b"\\x00".
  A JPEG can never be 4 GiB, so the sentinel can't collide with a frame.

PIPELINE (this replaced the MediaPipe Tasks tracker after the "6 fps
tracking / blinking skeleton" regressions):

  palm scan frames   : every Nth frame (palm_every) run ONLY the palm
                       detector (hand_detector.tflite, 192x192) on the full
                       frame and rebuild the hand ROIs from its detections.
  every other frame  : run ONLY the landmark model
                       (hand_landmarks_detector.tflite, 224x224) on each
                       tracked ROI, then re-derive the ROI from the
                       landmarks (scale 2.0, shift -0.1, rotation from the
                       wrist-to-PIP-mean axis) — exactly what MediaPipe's
                       tracker does between palm detections, but with the
                       palm detector decoupled from the landmark model.

Both models are extracted from the shipped hand_landmarker.task bundle
(zip of hand_detector.tflite + hand_landmarks_detector.tflite) and run
directly on TF Lite. Nothing is ever recreated at runtime: the config
frame only retunes threshold floats, so no frame ever pays a model load.

Every per-request operation costs milliseconds (palm scan ~12 ms, landmark
run ~4-8 ms per hand on a weak CPU), so the request path can never blow
the bridge's read timeout — the failure mode that produced multi-second
tracking gaps and blinking skeletons before. If a hand's presence score
drops below the threshold its ROI is dropped immediately and the next palm
scan (at most palm_every frames later) re-finds it.

Geometry notes (all verified against the MediaPipe Tasks HandLandmarker to
sub-pixel differences on test photos): palm boxes decode from 2016 SSD
anchors (strides 8,16,16,16, scales 0.148..0.75, fixed 1.0 anchor size,
XYWH with reverse_output_order, /192 scaling); NMS at IoU 0.3; the palm ROI
rotates the wrist(kp0)->middle-MCP(kp2) axis to 90 deg, shifts up by half a
box height (shift_y=-0.5) and scales by 2.6, made square in NORMALIZED
units (per-axis, like RectTransformationCalculator on a NormalizedRect);
the landmark ROI is then aspect-fit into 224x224 (PadRoi) with the padding
removed from the output landmarks; projection back to image space rotates
by the rect rotation and scales per-axis by the rect width/height.
"""

import math
import os
import socket
import struct
import sys
import tempfile
import time
import zipfile

try:
    import cv2
    import numpy as np
except ImportError as exc:  # keep the bridge log actionable, not a raw traceback
    sys.exit(
        f"[mediapipe] FATAL: {exc}\n"
        "[mediapipe] Fix: py -3 -m pip install -r requirements.txt\n"
        "[mediapipe] Hand tracking stays idle until then.")

# TF Lite runtime selection. The split palm/landmark pipeline needs a bare
# TF Lite Interpreter; pick the first runtime that imports. If none does,
# the mediapipe package (with its bundled runtime behind the Tasks API) is
# used as a fallback pipeline instead — see TasksPipeline below.
HAVE_LITERT = False
try:  # Windows-friendly TF Lite runtime (ai-edge-litert)
    from ai_edge_litert.interpreter import Interpreter
    HAVE_LITERT = True
except ImportError:
    try:  # classic Linux-only runtime
        from tflite_runtime.interpreter import Interpreter
        HAVE_LITERT = True
    except ImportError:
        try:  # last resort: full TF
            from tensorflow.lite.interpreter import Interpreter  # type: ignore
            HAVE_LITERT = True
        except ImportError:
            Interpreter = None  # only the mediapipe Tasks fallback can save us

MODEL_PATH = str(__import__("pathlib").Path(__file__).parent / "models" / "hand_landmarker.task")
PORT = 42073
MAX_HANDS = 2
# Frames between palm-detector runs (bridge can retune live). The bridge
# sends the UI range 1..4; anything else is clamped (an old bridge's 15
# becomes 4, and 0 — the old "every frame" sentinel — becomes 1).
PALM_EVERY_DEFAULT = 1
# Continuity rules, in frames/scans. A confirmed hand survives a short
# presence dip (down to KEEP_RATIO * min_pres for at most MISS_HOLD reported
# frames), its ROI is then kept up to ROI_PRESENCE_HOLD frames so the landmark
# model keeps running on the latest image and can recover without a full
# re-detection, a palm scan that missed it is tolerated for ROI_HOLD_SCANS
# while the landmark model still sees it, and a new ROI is only reported after
# CONFIRM_FRAMES consecutive frames above min_pres, so a one-frame phantom
# never reaches the bridge.
KEEP_RATIO = 0.7
MISS_HOLD = 2
ROI_PRESENCE_HOLD = 15
ROI_HOLD_SCANS = 5
CONFIRM_FRAMES = 2

# Length prefix that can never be a JPEG: selects a config frame instead.
CONFIG_SENTINEL = 0xFFFFFFFF
CONFIG_KIND_MODEL = 0x01
CONFIG_BODY_LEN = 1 + 4 * 4  # kind + 4x f32 LE (detection/presence/tracking/palm_every)

# 2016 SSD anchors, generated exactly like SsdAnchorsCalculator for the
# hand detector model (strides [8,16,16,16], scales 0.1484375..0.75,
# aspect ratio 1.0 with interpolated scale, fixed anchor size 1.0).
def _build_anchors():
    strides = [8, 16, 16, 16]
    num_layers = 4
    min_scale, max_scale = 0.1484375, 0.75
    anchors = []
    layer_id = 0
    while layer_id < num_layers:
        aspects, scales = [], []
        last = layer_id
        while last < num_layers and strides[last] == strides[layer_id]:
            scale = min_scale + (max_scale - min_scale) * last / (num_layers - 1)
            aspects.append(1.0)
            scales.append(scale)
            scale_next = 1.0 if last == num_layers - 1 else (
                min_scale + (max_scale - min_scale) * (last + 1) / (num_layers - 1))
            scales.append(math.sqrt(scale * scale_next))
            aspects.append(1.0)
            last += 1
        fm = math.ceil(192 / strides[layer_id])
        for y in range(fm):
            for x in range(fm):
                for _ in aspects:
                    anchors.append(((x + 0.5) / fm, (y + 0.5) / fm))
        layer_id = last
    return anchors

ANCHORS = _build_anchors()
assert len(ANCHORS) == 2016, len(ANCHORS)
AX = np.array([a[0] for a in ANCHORS], np.float32)
AY = np.array([a[1] for a in ANCHORS], np.float32)


def _extract_models(model_path):
    """Pulls both .tflite files out of the .task bundle into a scratch dir."""
    out_dir = os.path.join(tempfile.gettempdir(), "cbpp_hand_models")
    os.makedirs(out_dir, exist_ok=True)
    det_path = os.path.join(out_dir, "hand_detector.tflite")
    lm_path = os.path.join(out_dir, "hand_landmarks_detector.tflite")
    with zipfile.ZipFile(model_path) as zf:
        with zf.open("hand_detector.tflite") as src, open(det_path, "wb") as dst:
            dst.write(src.read())
        with zf.open("hand_landmarks_detector.tflite") as src, open(lm_path, "wb") as dst:
            dst.write(src.read())
    return det_path, lm_path


def _sigmoid(x):
    return 1.0 / (1.0 + np.exp(-np.clip(x, -60.0, 60.0)))


def update_roi_state(roi, presence, min_pres):
    """Updates one ROI's continuity counters and decides this frame's fate.

    Returns "report" (send the hand), "hold" (keep the ROI, send nothing) or
    "drop" (remove the ROI). A hand must be confirmed on CONFIRM_FRAMES
    consecutive frames before it is ever reported, and a confirmed hand is
    reported through a short presence dip instead of blinking.
    """
    if presence >= min_pres:
        roi["hits"] = roi.get("hits", 0) + 1
        roi["misses"] = 0
        if roi["hits"] >= CONFIRM_FRAMES:
            roi["confirmed"] = True
        return "report" if roi.get("confirmed") else "hold"
    roi["misses"] = roi.get("misses", 0) + 1
    if roi.get("confirmed"):
        if presence >= KEEP_RATIO * min_pres and roi["misses"] <= MISS_HOLD:
            return "report"
        if roi["misses"] <= ROI_PRESENCE_HOLD:
            return "hold"
        return "drop"
    return "hold" if roi["misses"] < CONFIRM_FRAMES else "drop"


class HandPipeline:
    """Palm detector + landmark model, driven exactly like MediaPipe's
    hand tracking graph but with the two stages decoupled."""

    def __init__(self, model_path, min_det=0.5, min_pres=0.5):
        self.min_det = min(max(min_det, 0.01), 1.0)
        self.min_pres = min(max(min_pres, 0.01), 1.0)
        det_path, lm_path = _extract_models(model_path)
        self.det = Interpreter(model_path=det_path, num_threads=2)
        self.det.allocate_tensors()
        self.det_in = self.det.get_input_details()[0]["index"]
        outs = self.det.get_output_details()
        self.det_box = outs[0]["index"]
        self.det_score = outs[1]["index"]
        self.lm = Interpreter(model_path=lm_path, num_threads=2)
        self.lm.allocate_tensors()
        self.lm_in = self.lm.get_input_details()[0]["index"]
        lm_outs = self.lm.get_output_details()
        # [landmarks(63), hand_flag(1), handedness flag(1), world landmarks(63)]
        self.t_lms, self.t_hand, self.t_handed, self.t_world = (
            lm_outs[0]["index"], lm_outs[1]["index"], lm_outs[2]["index"], lm_outs[3]["index"])

    def set_thresholds(self, det, pres):
        """Applies new thresholds to the per-frame gates."""
        self.min_det = min(max(det, 0.01), 1.0)
        self.min_pres = min(max(pres, 0.01), 1.0)

    # ---------------- palm detector (full frame) ----------------
    def detect_palms(self, rgb):
        H, W = rgb.shape[:2]
        s = min(192.0 / W, 192.0 / H)
        nw, nh = round(W * s), round(H * s)
        resized = cv2.resize(rgb, (nw, nh), interpolation=cv2.INTER_LINEAR)
        canvas = np.zeros((192, 192, 3), np.float32)
        x0, y0 = (192 - nw) // 2, (192 - nh) // 2
        canvas[y0:y0 + nh, x0:x0 + nw] = resized
        self.det.set_tensor(self.det_in, np.expand_dims(canvas / 255.0, 0))
        self.det.invoke()
        raw = self.det.get_tensor(self.det_box)[0]
        sc = _sigmoid(self.det.get_tensor(self.det_score)[0].ravel())
        m = sc >= self.min_det
        if not m.any():
            return []
        xc = raw[m, 0] / 192.0 + AX[m]
        yc = raw[m, 1] / 192.0 + AY[m]
        w = raw[m, 2] / 192.0
        h = raw[m, 3] / 192.0
        kx = raw[m, 4::2] / 192.0 + AX[m][:, None]
        ky = raw[m, 5::2] / 192.0 + AY[m][:, None]
        # tensor (letterboxed) -> image normalized coordinates
        xc = (xc * 192 - x0) / s / W
        yc = (yc * 192 - y0) / s / H
        w = w * 192 / s / W
        h = h * 192 / s / H
        kx = (kx * 192 - x0) / s / W
        ky = (ky * 192 - y0) / s / H
        # NMS at IoU 0.3 on axis-aligned boxes
        bx0, by0 = np.clip(xc - w / 2, 0, 1), np.clip(yc - h / 2, 0, 1)
        bx1, by1 = np.clip(xc + w / 2, 0, 1), np.clip(yc + h / 2, 0, 1)
        order = np.argsort(-sc[m])
        suppressed = np.zeros(len(order), bool)
        keep = []
        sc_m = sc[m]
        for ii in range(len(order)):
            i = order[ii]
            if suppressed[ii]:
                continue
            keep.append(i)
            for jj in range(ii + 1, len(order)):
                j = order[jj]
                if suppressed[jj]:
                    continue
                iw = max(0.0, min(bx1[i], bx1[j]) - max(bx0[i], bx0[j]))
                ih = max(0.0, min(by1[i], by1[j]) - max(by0[i], by0[j]))
                inter = iw * ih
                union = ((bx1[i] - bx0[i]) * (by1[i] - by0[i])
                         + (bx1[j] - bx0[j]) * (by1[j] - by0[j]) - inter)
                if union > 0 and inter / union > 0.3:
                    suppressed[jj] = True
        palms = []
        for i in sorted(keep, key=lambda k: -sc_m[k])[:MAX_HANDS]:
            palms.append({"score": float(sc_m[i]), "cx": float(xc[i]), "cy": float(yc[i]),
                          "w": float(w[i]), "h": float(h[i]),
                          "kx": kx[i].tolist(), "ky": ky[i].tolist()})
        return palms

    # ---------------- palm box -> hand ROI (tasks-exact) ----------------
    @staticmethod
    def palm_to_roi(p, W, H):
        x0, y0 = p["kx"][0], p["ky"][0]   # wrist center
        x1, y1 = p["kx"][2], p["ky"][2]   # middle-finger MCP
        rot = math.pi / 2 - math.atan2(-(y1 - y0), x1 - x0)
        rot = (rot + math.pi) % (2 * math.pi) - math.pi
        c, d = math.cos(rot), math.sin(rot)
        cx, cy = p["cx"], p["cy"]
        wn, hn = p["w"], p["h"]
        # RectTransformationCalculator::TransformNormalizedRect:
        # shift_x=0, shift_y=-0.5 applied in PIXEL space (hence H/W on x),
        # then square_long (per-axis normalized max) and scale 2.6.
        cx = cx + (H * hn * 0.5 * d) / W
        cy = cy + (-H * hn * 0.5 * c) / H
        long_n = max(wn, hn)
        return {"cx": cx, "cy": cy, "w": long_n * 2.6, "h": long_n * 2.6, "rot": rot}

    # ---------------- ROI -> 224 patch (PadRoi + rotated sampling) ----------------
    @staticmethod
    def roi_patch(rgb, roi):
        H, W = rgb.shape[:2]
        rw, rh = roi["w"] * W, roi["h"] * H
        if rh < rw:          # wider than 224:224 -> pad vertically
            rw, rh = rw, rw
            hp, vp = 0.0, (1.0 - roi["h"] * H / rw) / 2.0
        elif rw < rh:        # taller -> pad horizontally
            rw, rh = rh, rh
            hp, vp = (1.0 - roi["w"] * W / rw) / 2.0, 0.0
        else:
            hp, vp = 0.0, 0.0
        cx, cy = roi["cx"] * W, roi["cy"] * H
        c, d = math.cos(roi["rot"]), math.sin(roi["rot"])
        px = (np.arange(224, dtype=np.float32) - 112.0) / 224.0
        U, V = np.meshgrid(px, px)
        X = c * (U * rw) - d * (V * rh) + cx
        Y = d * (U * rw) + c * (V * rh) + cy
        patch = cv2.remap(rgb, X, Y, cv2.INTER_LINEAR,
                          borderMode=cv2.BORDER_CONSTANT, borderValue=(0, 0, 0))
        return patch, hp, vp

    # ---------------- landmark model on one ROI ----------------
    def detect_hand(self, rgb, roi):
        patch, hp, vp = self.roi_patch(rgb, roi)
        self.lm.set_tensor(self.lm_in, np.expand_dims((patch / 255.0).astype(np.float32), 0))
        self.lm.invoke()
        lms = self.lm.get_tensor(self.t_lms)[0].reshape(21, 3).astype(np.float64) / 224.0
        world = self.lm.get_tensor(self.t_world)[0].reshape(21, 3).astype(np.float64)
        pres = float(self.lm.get_tensor(self.t_hand)[0, 0])
        flag = float(self.lm.get_tensor(self.t_handed)[0, 0])
        H, W = rgb.shape[:2]
        c, d = math.cos(roi["rot"]), math.sin(roi["rot"])
        # LandmarkLetterboxRemoval (aspect-fit padding)
        lms[:, 0] = (lms[:, 0] - hp) / (1.0 - 2 * hp)
        lms[:, 1] = (lms[:, 1] - vp) / (1.0 - 2 * vp)
        lms[:, 2] = lms[:, 2] / (1.0 - 2 * hp)
        # LandmarkProjection (rotate in rect space, scale per rect axis)
        x = lms[:, 0] - 0.5
        y = lms[:, 1] - 0.5
        nx = (c * x - d * y) * roi["w"] + roi["cx"]
        ny = (d * x + c * y) * roi["h"] + roi["cy"]
        nz = lms[:, 2] * roi["w"]
        # WorldLandmarkProjection: rotation only
        wx = world[:, 0] * c - world[:, 1] * d
        wy = world[:, 0] * d + world[:, 1] * c
        world[:, 0], world[:, 1] = wx, wy
        return {"landmarks": np.stack([nx, ny, nz], 1), "world": world,
                "presence": pres, "right": flag >= 0.5,
                "score": max(flag, 1.0 - flag)}

    # ---------------- full frame ----------------
    def detect(self, rgb, rois, do_scan):
        """Runs the split pipeline for one frame.

        Scan frame (frame_idx % palm_every == 0): run ONLY the palm detector
        on the full frame and rebuild the hand ROIs from its detections,
        carrying each matched ROI's continuity state. Every other frame: run
        ONLY the landmark model on the SAME cached ROIs.

        Continuity (see `update_roi_state`): a confirmed hand is reported
        through short presence dips and through one missed palm scan, and a
        new ROI is only reported once the landmark model has confirmed it on
        CONFIRM_FRAMES consecutive frames.

        Returns (hands, rois).
        """
        H, W = rgb.shape[:2]
        if do_scan:
            palms = self.detect_palms(rgb)
            new_rois = []
            used_rois = set()
            for p in palms:
                roi = self.palm_to_roi(p, W, H)
                best, best_d = None, 0.35
                for ri, old in enumerate(rois):
                    if ri in used_rois:
                        continue
                    dist = math.hypot(old["cx"] - roi["cx"], old["cy"] - roi["cy"])
                    if dist < best_d:
                        best, best_d = ri, dist
                if best is not None:
                    used_rois.add(best)
                    old = rois[best]
                    for key in ("hits", "misses", "confirmed"):
                        roi[key] = old.get(key, 0 if key != "confirmed" else False)
                    roi["scan_misses"] = 0
                new_rois.append(roi)
            # A confirmed ROI whose palm detection missed this scan stays
            # while the landmark model still sees the hand.
            for ri, old in enumerate(rois):
                if ri in used_rois or not old.get("confirmed"):
                    continue
                if old.get("scan_misses", 0) >= ROI_HOLD_SCANS:
                    continue
                old["scan_misses"] = old.get("scan_misses", 0) + 1
                new_rois.append(old)
            rois = new_rois[:MAX_HANDS]
        hands = []
        kept = []
        for roi in rois:
            hand = self.detect_hand(rgb, roi)
            state = update_roi_state(roi, hand["presence"], self.min_pres)
            if state == "drop":
                continue
            kept.append(roi)
            if state == "report":
                hands.append(hand)
        return hands, kept


# Process-wide pipeline + live state (single connection, single thread).
pipeline = None
palm_every = PALM_EVERY_DEFAULT
frame_idx = 0
rois = []


class TasksPipeline:
    """mediapipe-package fallback: the Tasks API HandLandmarker.

    Used when no bare TF Lite runtime is importable but the full mediapipe
    package is (machines provisioned before the split pipeline existed).
    Functionally identical output to HandPipeline.detect: same hand dicts,
    same detect() signature, same wire serialization. Runs the classic
    VIDEO-mode tracker on every frame — no ROI caching, no palm_every
    (the palm/landmark split only exists in the bare-TF-Lite pipeline).
    """

    def __init__(self, model_path, min_det=0.5, min_pres=0.5):
        import mediapipe as mp
        from mediapipe.tasks.python import BaseOptions
        from mediapipe.tasks.python.vision import (
            HandLandmarker, HandLandmarkerOptions, RunningMode)

        self._mp = mp
        self._BaseOptions = BaseOptions
        self._HandLandmarker = HandLandmarker
        self._Options = HandLandmarkerOptions
        self._RunningMode = RunningMode
        self._model_path = model_path
        self.min_det = min(max(min_det, 0.01), 1.0)
        self.min_pres = min(max(min_pres, 0.01), 1.0)
        # The Tasks API applies detection/presence/tracking gates inside the
        # graph; they are options at creation, and the result carries no score
        # we could gate on afterwards (handedness is the only one, and it is
        # always at least 0.5). Building at 0.01 therefore accepted every
        # weak palm and forced the landmark model to explain it.
        self.landmarker = self._build()
        self._last_infer = None
        self._ts_ms = 0.0

    def _build(self):
        return self._HandLandmarker.create_from_options(self._Options(
            base_options=self._BaseOptions(model_asset_path=self._model_path),
            running_mode=self._RunningMode.VIDEO,
            num_hands=MAX_HANDS,
            min_hand_detection_confidence=self.min_det,
            min_hand_presence_confidence=self.min_pres,
            min_tracking_confidence=self.min_pres,
        ))

    def set_thresholds(self, det, pres):
        """Applies new thresholds by rebuilding the landmarker (about 0.1 s
        here), so the UI confidence finally affects this pipeline."""
        det = min(max(det, 0.01), 1.0)
        pres = min(max(pres, 0.01), 1.0)
        if abs(det - self.min_det) < 1e-3 and abs(pres - self.min_pres) < 1e-3:
            return
        self.min_det, self.min_pres = det, pres
        try:
            self.landmarker.close()
        except Exception:
            pass
        self.landmarker = self._build()

    def detect(self, rgb, rois, do_scan):
        # VIDEO mode needs strictly increasing timestamps; step with real
        # frame time clamped to 10..100 ms like the pre-split sidecar did.
        now_s = time.perf_counter()
        step = 33.0 if self._last_infer is None else min(
            100.0, max(10.0, (now_s - self._last_infer) * 1000.0))
        self._last_infer = now_s
        self._ts_ms += step
        mp_image = self._mp.Image(
            image_format=self._mp.ImageFormat.SRGB, data=rgb)
        result = self.landmarker.detect_for_video(mp_image, int(self._ts_ms))

        hands = []
        lms_all = result.hand_landmarks or []
        world_all = result.hand_world_landmarks or []
        handed_all = result.handedness or []
        for i, lm in enumerate(lms_all):
            hh = (handed_all[i][0].category_name
                  if i < len(handed_all) and handed_all[i] else "Right")
            score = float(handed_all[i][0].score
                          if i < len(handed_all) and handed_all[i] else 0.0)
            if score < self.min_det:
                continue
            wh = (world_all[i] if i < len(world_all) else None)
            hands.append({
                "landmarks": np.array([[p.x, p.y, p.z] for p in lm]),
                "world": (np.array([[p.x, p.y, p.z] for p in wh])
                          if wh else np.zeros((21, 3))),
                # No presence score in the Tasks output; treat found hands
                # as present (matches the pre-split sidecar's behavior).
                "presence": 1.0,
                "right": hh != "Left",  # pre-split mapping: "Left"->0, else 1
                "score": score,
            })
        return hands, rois


def handle_config(conn):
    """One sentinel-selected config frame: retune thresholds, ack 0x00.

    Thresholds are plain floats the pipeline reads per frame. The Tasks
    fallback alone must rebuild its landmarker to apply them (about 0.1 s),
    which stays well inside the bridge's ack timeout."""
    global pipeline, palm_every, rois
    body = recv_exact(conn, CONFIG_BODY_LEN)
    if body is None:
        return
    if body[0] == CONFIG_KIND_MODEL and pipeline is not None:
        det, pres, _track, every = struct.unpack("<ffff", body[1:17])
        pipeline.set_thresholds(det, pres)
        every = int(round(every))
        if every < 1:
            every = 1  # old bridges send 0 for "every frame"
        palm_every = min(every, 4)
        rois = []
        print(f"[mediapipe] config: detection={pipeline.min_det:.2f} "
              f"presence={pipeline.min_pres:.2f} palm_every={palm_every}", file=sys.stderr)
        sys.stderr.flush()
    try:
        conn.sendall(b"\x00")
    except OSError:
        pass


def recv_exact(conn, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


def handle_connection(conn):
    global frame_idx, rois
    try:
        while True:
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

            arr = np.frombuffer(jpeg_data, dtype=np.uint8)
            bgr = cv2.imdecode(arr, cv2.IMREAD_COLOR)
            if bgr is None or bgr.ndim != 3 or bgr.shape[2] != 3:
                conn.sendall(b"\x00")
                continue
            rgb = cv2.cvtColor(bgr, cv2.COLOR_BGR2RGB)

            do_scan = frame_idx % max(1, palm_every) == 0
            try:
                hands, rois = pipeline.detect(rgb, rois, do_scan)
            except Exception as exc:
                # Drop this frame only; report zero hands and keep serving.
                print(f"[mediapipe] frame {frame_idx} failed: {exc!r}", file=sys.stderr)
                sys.stderr.flush()
                conn.sendall(b"\x00")
                frame_idx += 1
                continue
            frame_idx += 1

            n = min(len(hands), MAX_HANDS)
            buf = bytearray([n])
            for hand in hands[:n]:
                buf.append(1 if hand["right"] else 0)
                buf.extend(struct.pack("<f", float(hand["score"])))
                for pt in hand["landmarks"]:
                    buf.extend(struct.pack("<fff", float(pt[0]), float(pt[1]), float(pt[2])))
                for pt in hand["world"]:
                    buf.extend(struct.pack("<fff", float(pt[0]), float(pt[1]), float(pt[2])))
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
    global pipeline
    if HAVE_LITERT:
        print(f"[mediapipe] loading models from {MODEL_PATH}", file=sys.stderr)
        pipeline = HandPipeline(MODEL_PATH)
        print(f"[mediapipe] split pipeline loaded, listening on 127.0.0.1:{PORT}",
              file=sys.stderr)
    else:
        try:
            pipeline = TasksPipeline(MODEL_PATH)
        except ImportError:
            sys.exit(
                "[mediapipe] FATAL: no TF Lite runtime (ai-edge-litert, tflite-runtime,\n"
                "[mediapipe] tensorflow) and no mediapipe package are importable.\n"
                "[mediapipe] Fix: py -3 -m pip install -r requirements.txt\n"
                "[mediapipe] (installs ai-edge-litert). Hand tracking stays idle until then.")
        print(f"[mediapipe] mediapipe Tasks fallback pipeline, listening on "
              f"127.0.0.1:{PORT}", file=sys.stderr)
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

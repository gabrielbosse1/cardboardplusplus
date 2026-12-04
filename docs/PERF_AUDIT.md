# Android Performance Audit

Ranked findings for the phone-side hot paths. Every landed optimization must
carry a measurement or a regression test; every number states its source:
`JVM-microbench` (CI Linux JVM), `native-microbench` (CI/local g++ under
ASan/UBSan), `emulator-E2E` (CI API 29 x86_64 emulator), or
`expected, needs on-device` (no phone in CI; reasoning + on-device checklist
at the bottom). Pipeline map: `ARCHITECTURE.md` §2/§3; ports: `PROTOCOL.md`.

Baseline (pre-overhaul): PC side delivers 60+ fps end to end; the phone
camera uplink reaches roughly 30-40 fps capture with fewer frames actually
encoded and sent, and the decode path is expected to keep up with 60 fps.

## Camera uplink (Camera2 → NV21 → JPEG → UDP 42072)

| # | Finding | Location | Cost hypothesis | Fix | Evidence | Status |
|---|---------|----------|-----------------|-----|----------|--------|
| C1 | `scalePlanesToNv21` reads Y/UV planes pixel-by-pixel through `ByteBuffer.get(index)` on Camera2 direct buffers (~73k per-pixel direct reads per 256x192 frame at 640x480 source) | `cardboardplusplus-android/src/main/java/com/google/cardboard/streaming/CameraStreamer.java:417-449` | Direct-buffer per-call access is measurably slower than bulk row copies into a heap scratch row; per-pixel loop also re-computes `(dx*srcW)/dstW` per pixel | Copy each source row once with a bulk `get()` into reusable scratch arrays, then sample from the heap arrays; identical nearest-neighbor output | JVM-microbench (slice commit) | pending-measurement |
| C2 | JPEG stage allocates `new YuvImage` + `new Rect` per frame | `cardboardplusplus-android/src/main/java/com/google/cardboard/streaming/CameraStreamer.java:347-348` | 2 allocations per frame at 30 fps feeds the GC on the sender thread | Reuse the `Rect`; recreate `YuvImage` only when the scratch buffer identity or dimensions change | allocation math + emulator camera E2E; rate is `expected, needs on-device` | pending-measurement |
| C3 | `chooseTargetFpsRange` prefers the exact `[30,30]` fixed range; in dim light the AE cannot lengthen exposure past 33 ms and must raise gain instead of dropping cadence; when only wide ranges exist it picks the narrowest covering range | `cardboardplusplus-android/src/main/java/com/google/cardboard/camera/CameraController.java:151-197` | A fixed range keeps cadence stable in normal light; the question is whether indoor-low-light devices deliver fewer frames under `[30,30]` than under a flexible range | Behavior locked by an emulator test; any policy change is a quality tradeoff that needs on-device A/B | emulator test + `needs on-device` | pending-measurement |
| C4 | Latest-wins plumbing is sound: the Camera2 image is closed right after the NV21 scale (before JPEG + send), the reader is `maxImages=3`, and displaced pending images are counted | `CameraStreamer.java:289-341`, `CameraController.java:250-275` | `staleFramesReplaced` + `framesCaptured` vs `framesSent` counters already expose starvation; no structural fix planned without counter evidence from a phone | none (instrumentation exists: `acquireUs`, `yuvScaleUs`, `jpegEncodeUs`, `udpSendUs`, `totalPhonePipelineUs`) | on-device counters | no-change (verified design) |

## Video downlink (UDP 42069 → reassembler → MediaCodec → OES)

| # | Finding | Location | Cost hypothesis | Fix | Evidence | Status |
|---|---------|----------|-----------------|-----|----------|--------|
| V1 | `feedDirect` copies the entire access unit to a heap array on every keyframe just to locate SPS/PPS (a 1440p IDR can be tens of KB) | `cardboardplusplus-android/src/main/java/com/google/cardboard/video/VideoDecoder.java:171` (`copyFromBuffer`) | One full-AU heap copy per keyframe; scans for NALs can run directly on the frame ByteBuffer with a small scratch | Byte-by-ByteBuffer scan writing only the (tiny) SPS/PPS NAL into reusable scratch | JVM-microbench (slice commit) | pending-measurement |
| V2 | Non-keyframes call `dequeueInputBuffer(0)`; under load the input pool empties and P-frames are silently dropped, breaking the H.264 reference chain until the next IDR | `cardboardplusplus-android/src/main/java/com/google/cardboard/video/VideoDecoder.java:220` (`inputFramesDroppedNoBuffer`) | Dropped P-frames corrupt output and can trip the output-stall watchdog (`VideoWatchdog`), causing avoidable reconfigures | Small bounded dequeue timeout for non-keyframes (default 3 ms), A/B-measured on the emulator | emulator-E2E A/B (slice commit) | pending-measurement |
| V3 | `updateVideoTexture`/`drainWithoutRender` allocate `new MediaCodec.BufferInfo()` per GL frame; `getTransformMatrixSnapshot()` allocates a fresh `float[16]` per frame in `VideoManager.updateTexture` | `VideoDecoder.java:355,414`, `VideoDecoder.java:492-493`, `VideoManager.java:191` | 60-90 avoidable allocations/s on the GL thread add GC pressure | Reuse a decoder-owned `BufferInfo`; copy the transform into a caller-owned array | emulator E2E green; rate is `expected, needs on-device` | pending-measurement |
| V4 | `H264FrameReassembler::DrainStreamBuffer` constructs a fresh `std::vector` per completed access unit | `cardboardplusplus-android/src/main/jni/H264FrameReassembler.h:296` | One malloc/free per frame; queue hands the vector to MediaCodec input anyway, so the copy is structural | Measure reassembly throughput with a native microbench first; pool only if measured | native-microbench (slice commit) | pending-measurement |
| V5 | `ReceiveLoop::sync_stats` refreshes ~8 relaxed atomics after every datagram | `cardboardplusplus-android/src/main/jni/VideoReceiver.cpp:230,254` | ~780 relaxed loads/s at 60 fps; noise-level | none (rejected on inspection; revisit only if a profiler flags it) | code inspection | rejected-before-measurement (cost is noise-level) |

## System-level

| # | Finding | Location | Cost hypothesis | Fix | Evidence | Status |
|---|---------|----------|-----------------|-----|----------|--------|
| S1 | `CameraStreamer.socketLoop` and `TelemetrySender.connectLoop` re-resolve the target every 250 ms; with no configured IP and no learned peer each poll performs `WifiManager.getDhcpInfo()` (Binder IPC) | `CameraStreamer.java:185`, `TelemetrySender.java:197`, `NetworkUtils.java:43-56` | Up to 8 Binder calls/s across the two loops while unconnected | Cache the broadcast resolution behind a short TTL (learned-peer/configured paths already cache) | `expected, needs on-device` | pending-measurement |
| S2 | Telemetry hot path is already allocation-free (`rawBuf`/`rotBuf`/packets reused, rotation caching, 10 Hz raw cap) | `TelemetrySender.java` | none | none | code inspection | no-change (verified design) |

## CI-proven vs on-device

- CI proves: unit/replay correctness, JVM/native microbenchmark deltas,
  emulator functionality (MediaCodec A/B drop counts, camera uplink path,
  decoder lifecycle). CI never proves real-device fps.
- On-device checklist (maintainer, after landing): watch `logcat -s
  CameraStreamer VideoDecoder VrRenderer` for `yuvScaleUs`, `jpegEncodeUs`,
  `udpSendUs`, `totalPhonePipelineUs`; compare `framesCaptured` vs
  `framesSent` vs `staleFramesReplaced`; watch tag 0x13 `fps`/`stalls` on the
  bridge status readout; watch `inputDroppedNoBuffer`, `droppedLateOutput`,
  `reconfigureCount` in the decoder diagnostics JSON.

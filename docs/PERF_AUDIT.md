# Android Performance Audit

Ranked findings for the phone-side hot paths. Every landed optimization must
carry a measurement or a regression test; every number states its source:
`JVM-microbench` (CI Linux JVM, Temurin 17), `native-microbench` (CI/local
g++ under ASan+UBSan, plus a plain -O2 local run), `emulator-E2E` (CI API 29
x86_64 emulator), or `expected, needs on-device` (no phone in CI; reasoning
plus the on-device checklist at the bottom). Pipeline map:
`ARCHITECTURE.md` §2/§3; ports: `PROTOCOL.md`. Benchmark numbers surface as
`::notice` annotations in the Android CI run summary (gradle.yml "Emit JVM
microbenchmark evidence annotations" + ci-audio-emulator.sh markers).

Baseline (pre-overhaul): PC side delivers 60+ fps end to end; the phone
camera uplink reaches roughly 30-40 fps capture with fewer frames actually
encoded and sent, and the decode path must keep up with 60 fps. CI cannot
measure a phone, so on-device deltas below are labeled explicitly.

## Camera uplink (Camera2 → NV21 → JPEG → UDP 42072)

| # | Finding | Location | Fix | Evidence | Status |
|---|---------|----------|-----|----------|--------|
| C1 | `scalePlanesToNv21` read Y/UV planes pixel-by-pixel through `ByteBuffer.get(index)` on Camera2 direct buffers (~73k per-pixel direct reads per 256x192 frame at 640x480 source) and re-computed `(dx*srcW)/dstW` per pixel | `cardboardplusplus-android/src/main/java/com/google/cardboard/streaming/CameraStreamer.java` (`scalePlanesToNv21`) | Copy each source row once with a bulk buffer read into caller-owned scratch arrays and sample from plain heap arrays with stride-scaled column maps; identical nearest-neighbor output, zero steady-state allocation | JVM-microbench `CameraScalingPerfTest.rowBulkIsNotSlowerThanPerPixelDirectAccess` asserts the row-bulk pattern beats per-pixel direct access on the CI JVM; CI-annotation best: perPixel=93,315 ns/frame vs rowBulk=32,835 ns/frame (2.84x); parity test `rowBulkMatchesPerPixelReferenceAcrossStridesAndScales` (128 cases incl. odd sizes, strides, pixel strides) is byte-exact | fixed |
| C2 | JPEG stage allocated `new YuvImage` + `new Rect` per frame (2 allocations per captured frame feeding the GC on the sender thread) | `CameraStreamer.processAndSend` | Reuse one `YuvImage` bound to the stable NV21 scratch (rebuilt only when the backing array or dimensions change) and one `Rect` updated on dimension change | emulator-E2E `CameraJpegStageAllocationTest.reusedEncoderProducesIdenticalJpegOutputToPerFrameConstruction` proves byte-identical framed JPEG for both patterns across contents/seqs; saving is arithmetic (encoder + rect per frame at 30 fps); GC impact `expected, needs on-device` | fixed (allocation saving needs on-device confirmation) |
| C3 | `chooseTargetFpsRange` prefers the exact `[30,30]` fixed range, else the narrowest range covering 30, else the highest upper bound. Whether a fixed 30 fps cadence costs frames in dim indoor light (AE cannot lengthen exposure past 33 ms) is a quality tradeoff | `cardboardplusplus-android/src/main/java/com/google/cardboard/camera/CameraController.java:151-197` | none (policy unchanged) | emulator test `CameraFpsRangeSelectionTest` pins all four selection rules so any policy change is explicit; dim-light A/B `needs on-device` | verified, policy needs on-device A/B |
| C4 | Latest-wins plumbing is sound: the Camera2 image is closed right after the NV21 scale (before JPEG + send), the reader is `maxImages=3`, displaced pending images are counted, and `acquireLatestPreservingInFlight` never closes an image an async consumer still holds | `CameraStreamer.onFrame`/`processAndSend`, `CameraController:250-275` | none (instrumentation already exposes starvation: `acquireUs`, `yuvScaleUs`, `jpegEncodeUs`, `udpSendUs`, `totalPhonePipelineUs`, `framesCaptured` vs `framesSent` vs `staleFramesReplaced`) | code inspection + existing counters | no-change (verified design) |

## Video downlink (UDP 42069 → reassembler → MediaCodec → OES)

| # | Finding | Location | Fix | Evidence | Status |
|---|---------|----------|-----|----------|--------|
| V1 | `feedDirect` copied the entire access unit to a heap array on every keyframe just to locate SPS/PPS (a 1440p IDR is tens of KB) | `cardboardplusplus-android/src/main/java/com/google/cardboard/video/VideoDecoder.java` (`feedDirect`) | In-place ByteBuffer scan (`H264NalParser.extractNal(buf, length, type, scratch)`) writing only the small parameter-set NALs into reusable scratch; change detection compares scratch against the stored sets without allocating | JVM-microbench `H264NalParserPerfTest.inPlaceExtractionIsNotSlowerThanFullAccessUnitCopy` asserts the in-place scan beats the full-AU copy on the CI JVM; CI-annotation best: fullAuCopy=2,787 ns/keyframe vs inPlace=69 ns/keyframe (40.39x); parity test across 13 AU shapes x 12 NAL types x direct/heap buffers | fixed |
| V2 | Non-keyframes called `dequeueInputBuffer(0)`; under load the input pool empties and P-frames are silently dropped (`inputFramesDroppedNoBuffer`), breaking the H.264 reference chain until the next IDR and feeding the output-stall watchdog | `VideoDecoder.feedDirect` | Bounded 3 ms dequeue wait for non-keyframes on the native DecodeLoop thread (keyframes keep the 5 ms wait); the wait only triggers where the old policy dropped a frame | emulator-E2E A/B `VideoDecoderBackpressureIntegrationTest` feeds the same synthetic burst with a 0 us and a bounded wait, asserts the bounded policy never queues fewer frames nor drops more; CI annotation: zeroWait drops=0 queued=40 decoded=38, boundedWait identical (emulator is uncontended, the separation shows under real device starvation); device-only deltas `needs on-device` | fixed |
| V3 | Per-frame GL-thread allocations: `new MediaCodec.BufferInfo()` in `updateVideoTexture`/`drainWithoutRender`, a `ByteBuffer` duplicate per frame in `feedDirect`, and a fresh `float[16]` per frame from `getTransformMatrixSnapshot()` in `VideoManager.updateTexture` | `VideoDecoder.java:355,414,492`, `VideoManager.updateTexture` | Decoder-owned `BufferInfo` shared by the GL-thread callers, position/limit-normalized in-place copy without the duplicate, and `copyTransformMatrixInto(float[])` into a VideoManager-owned array | emulator E2E pipeline tests cover all changed paths (functional identity); rate saving is arithmetic (3 allocations per rendered frame at 60+ fps); GC impact `expected, needs on-device` | fixed (rate needs on-device confirmation) |
| V4 | `H264FrameReassembler::DrainStreamBuffer` constructs a fresh `std::vector` per completed access unit | `cardboardplusplus-android/src/main/jni/H264FrameReassembler.h` | none: measured and rejected | native-microbench `TestReassemblyThroughputBudget` (new): 400 x 25 KB AUs in 1400 B chunks under ASan best 93,593 ns/frame = 0.56% of the 16.7 ms 60 fps budget; plain -O2 local run best 17,386 ns/frame = 0.10%; CI emits the ASan number as a run-summary annotation. The per-frame malloc is a fraction of that; pooling would not buy a frame | rejected-after-measurement |
| V5 | `ReceiveLoop::sync_stats` refreshes ~8 relaxed atomics after every datagram | `cardboardplusplus-android/src/main/jni/VideoReceiver.cpp:230,254` | none | code inspection: ~780 relaxed loads/s at 60 fps is noise-level | rejected-before-measurement (cost is noise-level) |

## System-level

| # | Finding | Location | Fix | Evidence | Status |
|---|---------|----------|-----|----------|--------|
| S1 | `CameraStreamer.socketLoop` and `TelemetrySender.connectLoop` re-resolve the target every 250 ms; with no configured IP and no learned peer each poll performs `WifiManager.getDhcpInfo()` (Binder IPC), up to 8 calls/s across the two loops while unconnected | `CameraStreamer.java`, `TelemetrySender.java`, `NetworkUtils.java` | none: documented and rejected for now. The waste window is the transient unconnected state (a learned peer or configured IP short-circuits it), the cost is not measurable in CI, and caching broadcast answers risks masking network switches for no measured gain | arithmetic + code inspection | rejected-for-now (revisit with on-device traces if unconnected-state battery/CPU shows up) |
| S2 | Telemetry hot path is already allocation-free (`rawBuf`/`rotBuf`/packets reused, rotation caching, 10 Hz raw cap) | `TelemetrySender.java` | none | code inspection | no-change (verified design) |
| S3 | Thread priorities: the camera handler thread, camera sender thread, native DecodeLoop thread and GL thread all run at default priority; boosting the capture/decode threads on a phone is a real lever but unmeasurable in CI and a scheduling-behavior change | `CameraController`, `CameraStreamer`, JNI `DecodeLoop` | none; recommendation recorded for on-device A/B (`Process.setThreadPriority(THREAD_PRIORITY_DISPLAY)`-class experiment) | reasoning | needs on-device |

## CI-proven vs on-device

- CI proves: unit/replay correctness, JVM/native microbenchmark deltas and
  their printed numbers (run-summary annotations), emulator functionality
  (MediaCodec A/B drop counters, JPEG-stage output identity, camera uplink
  path, decoder lifecycle). CI never proves real-device fps.
- On-device checklist (maintainer, after landing):
  - `adb logcat -s CameraStreamer VideoDecoder VrRenderer`: watch
    `yuvScaleUs`, `jpegEncodeUs`, `udpSendUs`, `totalPhonePipelineUs`
    (p50/p95/max) before/after this branch; `yuvScaleUs` and `jpegEncodeUs`
    are the stages this overhaul targeted.
  - Camera starvation: compare `framesCaptured` vs `framesSent` vs
    `staleFramesReplaced` in the streamer diagnostics JSON; the gap should
    narrow as per-frame CPU work drops.
  - Decode health: tag 0x13 `fps`/`stalls` on the bridge readout;
    `inputDroppedNoBuffer` (expect ~0 now that P-frame waits are bounded),
    `droppedLateOutput`, `reconfigureCount` in the decoder diagnostics JSON.
  - GC: `adb shell dumpsys meminfo com.cardboardplusplus` and logcat GC
    lines during a 10-minute stream; the removed per-frame allocations
    (BufferInfo, float[16], duplicate, YuvImage+Rect, 73k direct-buffer
    accesses) should show up as fewer young-gen pauses on the GL/sender
    threads.
  - Dim-light camera A/B: stream a dim indoor scene with `[30,30]` forced vs
    the narrowest covering range and compare `framesSent` cadence before
    changing any policy in `chooseTargetFpsRange`.

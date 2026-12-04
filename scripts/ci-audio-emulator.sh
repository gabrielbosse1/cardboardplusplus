#!/usr/bin/env bash
# Runs the two-phase Android emulator end-to-end validation suite:
#   Phase 1: Host PulseAudio -> Rust Bridge Opus downlink -> UDP 42076 -> Android AudioTrack.
#   Phase 2: Synthetic H.264 MediaCodec -> OpenGL ES OES pixel verification,
#            SteamVR-vs-Camera mode isolation, impaired CBA1 Opus recovery,
#            YUV_420_888 -> 256x192 JPEG camera uplink, and VrActivity lifecycle stress.
set -euo pipefail

REPORT_DIR="/tmp/cbpp-e2e-reports"
rm -rf "$REPORT_DIR"
mkdir -p "$REPORT_DIR/phase1" "$REPORT_DIR/phase2"

./gradlew :app:assembleDebug :app:assembleDebugAndroidTest 2>&1 | tee /tmp/cbpp-connected.log

adb logcat -c || true

# Phase 1: Host Bridge PulseAudio capture -> emulator UDP 42076 -> AudioPlaybackTest.
adb emu redir add udp:42076:42076
cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge --test pulse_to_android -- --ignored --nocapture > /tmp/cbpp-host-audio.log 2>&1 &
host=$!

cleanup() {
  local status=$?
  kill "$host" 2>/dev/null || true
  pulseaudio --kill 2>/dev/null || true
  adb logcat -d -v threadtime > "$REPORT_DIR/emulator-logcat.txt" 2>/dev/null || true
  adb exec-out run-as com.cardboardplusplus cat cache/cbpp-test-diagnostics.json \
    > "$REPORT_DIR/cbpp-test-diagnostics.json" 2>/dev/null || true
  tail -n 40 /tmp/cbpp-host-audio.log || true
  exit "$status"
}
trap cleanup EXIT

./gradlew :app:connectedDebugAndroidTest \
  -Pandroid.testInstrumentationRunnerArguments.class=com.google.cardboard.audio.AudioPlaybackTest \
  -Pandroid.testInstrumentationRunnerArguments.cbppExternalAudio=1 \
  2>&1 | tee /tmp/cbpp-connected-phase1.log
cp -R cardboardplusplus-android/build/outputs/androidTest-results/connected/. "$REPORT_DIR/phase1/" 2>/dev/null || true

# Stop background host audio generator before Phase 2 launches VrActivity on UDP 42076.
kill "$host" 2>/dev/null || true
wait "$host" 2>/dev/null || true
adb emu redir del udp:42076 2>/dev/null || true

# Phase 2: Video GLES pixel verification, mode isolation, audio impairments, camera & lifecycle E2E.
./gradlew :app:connectedDebugAndroidTest \
  -Pandroid.testInstrumentationRunnerArguments.class=com.google.cardboard.audio.AudioImpairmentIntegrationTest,com.google.cardboard.video.VideoRenderAndIsolationIntegrationTest,com.google.cardboard.LifecycleAndTrackingIntegrationTest \
  2>&1 | tee /tmp/cbpp-connected-phase2.log
cp -R cardboardplusplus-android/build/outputs/androidTest-results/connected/. "$REPORT_DIR/phase2/" 2>/dev/null || true

cat /tmp/cbpp-connected-phase1.log /tmp/cbpp-connected-phase2.log > /tmp/cbpp-connected.log

# Enforce zero silently skipped or failed emulator tests across both phases.
python3 - "$REPORT_DIR" <<'PY'
import glob, os, sys, xml.etree.ElementTree as ET

report_dir = sys.argv[1]
xml_files = sorted(glob.glob(os.path.join(report_dir, "**", "*.xml"), recursive=True))
if not xml_files:
    sys.exit("ERROR: No androidTest XML result files generated")

total = 0
skipped = 0
failed = 0
for path in xml_files:
    root = ET.parse(path).getroot()
    suites = [root] if root.tag == "testsuite" else list(root.iter("testsuite"))
    for s in suites:
        total += int(s.attrib.get("tests", "0"))
        skipped += int(s.attrib.get("skipped", "0"))
        failed += int(s.attrib.get("failures", "0")) + int(s.attrib.get("errors", "0"))

print(f"Verified emulator E2E XML summary: total={total} failed={failed} skipped={skipped}")
if total < 8:
    sys.exit(f"ERROR: Expected at least 8 emulator E2E tests, ran {total}")
if failed > 0:
    sys.exit(f"ERROR: {failed} emulator E2E test(s) failed")
if skipped > 0:
    sys.exit(f"ERROR: {skipped} emulator E2E test(s) were skipped")
PY

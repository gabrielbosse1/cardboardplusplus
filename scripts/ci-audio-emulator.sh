#!/usr/bin/env bash
# Exercises the real Bridge PulseAudio capture -> UDP -> Android AudioTrack.
# Called by the Android emulator CI job after emulator and private Pulse start.
set -euo pipefail
./gradlew :app:assembleDebug :app:assembleDebugAndroidTest
adb emu redir add udp:42076:42076
cargo test --manifest-path bridge/Cargo.toml -p cardboard-bridge --test pulse_to_android -- --ignored --nocapture > /tmp/cbpp-host-audio.log 2>&1 &
host=$!
trap 'kill "$host" 2>/dev/null || true; pulseaudio --kill || true; cat /tmp/cbpp-host-audio.log || true' EXIT
./gradlew :app:connectedDebugAndroidTest -Pandroid.testInstrumentationRunnerArguments.cbppExternalAudio=1

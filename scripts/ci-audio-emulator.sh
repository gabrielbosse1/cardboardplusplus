#!/usr/bin/env bash
# Exercises the real Bridge PulseAudio capture -> UDP -> Android AudioTrack.
# Called by the Android emulator CI job after the emulator and a private
# PulseAudio daemon (null sink as the default output) are running.
set -euo pipefail
./gradlew :app:assembleDebug :app:assembleDebugAndroidTest
# Host 127.0.0.1:42076 -> emulator 42076 (inside, the sender is 10.0.2.2).
adb emu redir add udp:42076:42076
cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge --test pulse_to_android -- --ignored --nocapture > /tmp/cbpp-host-audio.log 2>&1 &
host=$!
trap 'kill "$host" 2>/dev/null || true; pulseaudio --kill || true; tail -n 40 /tmp/cbpp-host-audio.log || true' EXIT
./gradlew :app:connectedDebugAndroidTest -Pandroid.testInstrumentationRunnerArguments.cbppExternalAudio=1 2>&1 | tee /tmp/cbpp-connected.log
exit "${PIPESTATUS[0]}"

#!/usr/bin/env bash
# Runs the real-audio-server tests against PipeWire (pipewire + WirePlumber +
# pipewire-pulse), separately from the PulseAudio job: passing on PulseAudio
# does not prove the pipewire-pulse implementation of module-pipe-source,
# its default-device policy or its device teardown.
#
# Usage (from the repo root, inside `dbus-run-session`):
#   scripts/ci-pipewire.sh
# Requires: pipewire pipewire-pulse wireplumber pulseaudio-utils pipewire-bin.
set -euo pipefail

export XDG_RUNTIME_DIR="$(mktemp -d)"
chmod 700 "$XDG_RUNTIME_DIR"
logdir="$(mktemp -d)"
pids=()
cleanup() {
  for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  rm -rf "$XDG_RUNTIME_DIR"
}
trap cleanup EXIT

pipewire > "$logdir/pipewire.log" 2>&1 & pids+=($!)
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break; sleep 0.1; done
wireplumber > "$logdir/wireplumber.log" 2>&1 & pids+=($!)
pipewire-pulse > "$logdir/pipewire-pulse.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do pactl info > /dev/null 2>&1 && break; sleep 0.1; done
if ! pactl info > /dev/null 2>&1; then
  echo "::error::pipewire-pulse did not come up"
  tail -n 20 "$logdir"/*.log | while IFS= read -r line; do echo "::error::${line:0:200}"; done
  exit 1
fi
server="$(pactl info | sed -n 's/^Server Name: //p')"
echo "::notice title=PipeWire integration::server: $server"
case "$server" in
  *PipeWire*) ;;
  *) echo "::error::expected pipewire-pulse, got '$server'"; exit 1 ;;
esac

# Headless runner: no hardware. A null sink stands in for the speakers (the
# downlink captures its monitor) and a virtual source stands in for the
# user's own microphone, which must stay the default throughout.
pactl load-module module-null-sink sink_name=cbpp_speakers > /dev/null
pactl set-default-sink cbpp_speakers
if ! pactl load-module module-null-source source_name=cbpp_existing_microphone > /dev/null 2>&1; then
  pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=cbpp_existing_microphone media.class=Audio/Source/Virtual audio.position=[ MONO ] object.linger=true }' > /dev/null
fi
for _ in $(seq 50); do pactl list short sources | grep -q cbpp_existing_microphone && break; sleep 0.1; done
pactl set-default-source cbpp_existing_microphone
sleep 0.5
default_source="$(pactl get-default-source)"
echo "::notice title=PipeWire integration::default source before tests: $default_source"
[ "$default_source" = cbpp_existing_microphone ] || { echo "::error::could not establish a stand-in default source"; exit 1; }

set +e
CBPP_TEST_PULSE=1 CBPP_EXPECT_SERVER=PipeWire cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge \
  --test pulse_virtual_mic --test pulse_downlink --test pulse_mic_uplink -- --test-threads=1 2>&1 | tee pipewire-test.log
status=${PIPESTATUS[0]}
set -e

# Annotations are capped at 10 per step: pack the per-test lines into a few.
sed 's/\x1b\[[0-9;]*m//g' pipewire-test.log | grep -a -E '^test [a-z_]+ \.\.\. |^test result:' \
  | sed -E 's/^test ([a-z_]+) \.\.\. (ok|FAILED)$/\1: \2/' \
  | paste -sd ';' | fold -w 900 | while IFS= read -r chunk; do echo "::notice title=PipeWire tests::$chunk"; done
after="$(pactl get-default-source)"
leaked="$(pactl list short sources | grep -c cbpp_mic_ || true)"
echo "::notice title=PipeWire integration::default source after tests: $after; cbpp_mic sources left: $leaked"
if [ "$after" != cbpp_existing_microphone ]; then echo "::error::default source changed to $after"; status=1; fi
if [ "$leaked" -ne 0 ]; then echo "::error::virtual microphone sources leaked"; status=1; fi
if [ "$status" -ne 0 ]; then
  grep -a -m 12 -E 'panicked at|assertion|error\[E|error:|FAILED' pipewire-test.log | while IFS= read -r line; do echo "::error::${line:0:220}"; done
  tail -n 8 "$logdir/pipewire-pulse.log" | while IFS= read -r line; do echo "::warning title=pipewire-pulse log::${line:0:200}"; done
fi
exit "$status"

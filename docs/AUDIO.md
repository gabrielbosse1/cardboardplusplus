# Audio: PC → phone playback and phone → PC microphone

Cardboard++ carries audio in both directions next to the video stream. All
audio lives in the Bridge (`bridge/crates/cardboard-bridge/src/audio/`) and
the Android app (`cardboardplusplus-android/src/main/java/com/google/cardboard/audio/`).
The SteamVR driver is not involved.

| Direction | Default | Source | Sink |
|-----------|---------|--------|------|
| PC → phone | **on** | default OS playback device (loopback / monitor) | Android `AudioTrack` |
| phone → PC | **off** (opt-in) | Android `AudioRecord` (`VOICE_COMMUNICATION`) | Windows: VB-CABLE "CABLE Output"; Linux: a pipe source |

Each direction runs on its own thread and socket. A failure in one (no
capture device, VB-CABLE not installed, mic permission denied) raises an
alert and is retried, but never stops video, telemetry or the other
direction. Audio does not depend on whether video is streaming.

## Wire formats

Both directions send one Opus frame (20 ms, 48 kHz) per UDP datagram with a
24-byte header. Each stream carries a fresh 64-bit stream id; a new id (new
device, encoder restart, reconnect) resets the receiver's jitter buffer so
samples from different lifetimes are never mixed.

**Downlink** – UDP `42076` on the phone, header `"CBA1"`, stream id `u64`,
sequence `u32`, timestamp (`seq × 960`). Stereo. Bitrate follows the quality
setting, shown in the UI by its bitrate: 32, 64 (default; persisted key
`"auto"` for compatibility -- it is a fixed mode, not adaptive), 96 or 128
kbit/s. A change is applied to the running encoder (`opus_encoder_ctl`)
without reopening capture.

**Uplink** – UDP `42077` on the PC, header `"CBUP"`, stream id `u64` BE,
sequence `u32` BE, capture timestamp `u64` BE. Mono, 24 kbit/s. The Bridge
accepts datagrams only from the connected phone's IP and only while the
microphone is enabled. Reordering window 8 frames, at most 4 concealed
frames per gap, stream considered ended after 1.5 s of silence.

**Telemetry / control** (existing port `42071`):

| Tag | Direction | Meaning |
|-----|-----------|---------|
| `0x13` | phone → PC | video decoder stats (frames, stalls, fps) |
| `0x14` | phone → PC | microphone state (off / requesting / denied / blocked / ready / streaming / error) + flags |
| `0x15` | phone → PC | playback totals (lost, concealed, late resets) |
| `0x21`/`0x22` | PC ↔ phone | echo request / response for RTT (nonce echoed verbatim) |
| `"CBMC"` | PC → phone | microphone enable/disable, re-sent on every hello so a reconnecting phone converges |

## PC → phone playback

The **PC audio source** setting picks which output device is captured: the
system default (followed when it changes) or one specific device, by its
stable ID (Windows endpoint ID / PulseAudio sink name). The list comes from
live enumeration (`audio/devices.rs`, refreshed every 2 s); VB-CABLE's own
pins are excluded so the phone's voice is never looped back. If the chosen
device disappears, capture stops and the UI and `GET /audio/capabilities`
say so -- **another device is never substituted**; capture resumes when it
returns. A device ID that is not in the current list is refused (HTTP 400).

* **Windows** – WASAPI loopback (via `cpal`) of the chosen render endpoint
  (matched by name; ambiguous duplicates are refused rather than guessed).
  The endpoint is re-checked every second. Gaps (loopback delivers nothing
  while the endpoint is silent) are filled with silence so the phone sees a
  continuous stream.
* **Linux** – `parec` capture (float32, 48 kHz, stereo) of
  `<sink>.monitor` of the chosen (or default) sink, PulseAudio or
  PipeWire-Pulse.
* **Android** – `AudioReceiver` decodes with the bundled libopus (JNI,
  `src/main/jni/AudioOpus.cpp`), keeps a small adaptive jitter buffer
  (`AudioJitterBuffer`: target = measured arrival jitter + an adaptive
  headroom band, grown when playout consumes the band and reclaimed a step
  at a time when a window never touches it), uses
  Opus packet-loss concealment for gaps and writes to a low-latency
  `AudioTrack` (`USAGE_MEDIA`). Stats go back as tag `0x15`.

## Phone → PC microphone

The phone **never asks for the microphone permission at app start.** The
permission prompt is shown only when the user enables the microphone in the
Bridge (General page) or on the phone. Denied and "don't ask again" states
are reported to the Bridge, which shows a popup with what to do.

* **Android** – `MicCoordinator` owns the state machine; `MicStreamer`
  captures 48 kHz mono, encodes Opus and sends `CBUP` datagrams. Capture
  stops when the activity pauses and resumes when it returns; failures
  retry after 3 s.
* **Linux** – `LinuxVirtualMic` loads `module-pipe-source` named
  `cbpp_mic_<pid>_<n>` (48 kHz mono s16le) backed by a FIFO in a private
  `0700` directory. It appears as a normal input device
  ("Cardboard++ Phone Microphone") that any application can select. It works
  the same on PulseAudio and on PipeWire (pipewire-pulse), and CI tests both. The user's default input
  device is never changed. The source exists as long as the microphone is
  enabled and carries silence between streams, so applications can select
  it before the phone starts talking. Sources left behind by a crashed
  Bridge (dead pid) are unloaded on the next start.
* **Windows** – the Bridge plays the decoded audio into **VB-CABLE**
  (VB-Audio Software, donationware, <https://www.vb-cable.com/>), which the
  user installs. `windows_vbcable::VbCable` finds the cable's "CABLE Input"
  playback device by its metadata, opens it in WASAPI shared mode in the
  device's own mix format (`render_pcm` resamples and maps channels) and
  renders into it explicitly; applications record **"CABLE Output"**. The
  Bridge never plays to the default device and never changes default
  devices. When VB-CABLE is missing the Bridge shows a "VB-CABLE needed"
  popup and the in-app setup guide (below), keeps retrying, and picks the
  cable up as soon as it is installed; everything else keeps running.

Both backends implement `audio::virtual_mic::VirtualMicBackend`: 20 ms
48 kHz mono s16le frames, validated before writing, nonblocking (never
stalls the network thread), flushed on stream restart and disable, and
probed every 2 s so a removed/disabled device or a restarted audio service
is reopened. Discovery rules, format handling, failure recovery, licensing
and security are in [VIRTUAL_MIC.md](VIRTUAL_MIC.md).

### Setting up the Windows microphone

General page → *Set up microphone…* opens a six-step guide (EN / PT-BR)
driven by `audio/vbcable_setup.rs`, whose state is persisted in
`vbcable_setup.json` and is also served at `GET /audio/vbcable`:

1. **What VB-CABLE is** -- and what will happen. Nothing starts until the
   user clicks *Download VB-CABLE* (or *Open vb-audio.com*).
2. **Download** -- `audio/vbcable_download.rs` reads the official page
   <https://vb-audio.com/Cable/> and follows only an exact vendor package
   URL (`https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack<N>.zip`)
   over HTTPS with redirects disabled. Pack46 must match the pinned size
   (1 324 680 bytes) and SHA-256; any pack must contain only setup
   executables whose Authenticode signature is valid and signed by
   "BUREL VINCENT" (VB-Audio's founder). The ZIP is saved unmodified to
   `Downloads\Cardboard++` (written as `.part`, renamed when verified) and
   never executed. If automatic download is impossible, the guide falls
   back to the official website.
3. **Install** -- the user opens the file (Explorer, after re-verifying the
   file), extracts it and runs `VBCABLE_Setup_x64.exe` *as administrator* →
   *Install Driver*, then clicks *Installation finished*.
4. **Restart** -- the user restarts Windows (or chooses *I'll restart
   later*). A restart is recognised by a change of the boot time.
5. **Check the device** -- success is declared only when endpoint discovery
   finds "CABLE Input"/"CABLE Output"; a disabled pin is reported with a
   button to the Sound settings, and no device after a restart is an error
   with *Start over*.
6. **Use it** -- pick "CABLE Output" as the microphone in your apps.

The Bridge never runs the installer, never elevates, never reboots and never
changes default devices. If Windows made "CABLE Input" your default speakers
or "CABLE Output" your default microphone, switch them back in *Settings →
System → Sound*.

On Linux the same button shows guidance instead: nothing to install, the
virtual source appears while the microphone is enabled; if PulseAudio /
pipewire-pulse or `pactl` is missing, the guide says what to install.

The origin of VB-CABLE: www.vb-cable.com. VB-CABLE is a donationware, all
participations are welcome.

## Bandwidth management

`src/bandwidth.rs` budgets each direction separately:

* **downlink** (PC → phone): video + audio
* **uplink** (phone → PC): microphone + camera/hand tracking

The allocator runs once a second on the network monitor's samples. Audio is
a protected reservation: it is never paused or lowered. On congestion
(decoder stalls, audio loss/concealment, RTT inflation, decoded fps
collapse), more than 3 % loss or more than 6 playback underruns a minute, it
steps video down the tiers 20 → 12 → 8 → 4 Mbit/s (cooldown 8 s). After 15 s
clean, and only when the estimated spare capacity exceeds the audio
reservation, it recovers one step at a time, **never above the bitrate the
user configured**.
Video changes go through the existing driver configuration path
(`BRIDGE_CFG`), which rebuilds the encoder. With bandwidth management off,
the configured settings are used unchanged.

## Network monitor

`src/net_monitor.rs` starts with the Bridge and samples about once a second
(no manual test): delivered throughput of each stream, peak/average, RTT
(9-byte echo probes every 2 s; min/avg/max/jitter over 60 s), per-direction
loss, playback underruns, decoder stalls and an estimated headroom.

* Rates are counter deltas divided by the **real** interval between
  samples, so a late tick does not inflate them.
* Missing data stays missing (`null` in JSON, a gap in the charts): the
  first sample, counters that reset, intervals outside 0.2–10 s and
  streams without a source never become a fabricated 0.
* Microphone loss = sequence gaps / (received + gaps); PC-audio loss =
  packets the phone reports lost / packets sent. No traffic = unknown.
* The headroom figure is a **lower bound inferred from observed traffic
  without congestion**, not a link-speed measurement; the UI labels it as an
  estimate and never reports "high" confidence.

The General page draws four charts on the same 120 s axis (sent to phone:
video, video budget, PC audio; received: microphone, camera; latency: RTT,
jitter; playback events), each with a labelled y axis and unit, a legend
with the latest values and a hover read-out per second. Chart geometry and
axis labels are computed in `src/ui_model.rs` (unit-tested). The same data
is served at `GET /network_metrics` on the local REST API
(`127.0.0.1:8567`).

## Settings

`audio_settings.json` in the Bridge user data directory (schema version 3):

| Key | Default |
|-----|---------|
| `playback_enabled` | `true` |
| `phone_mic_enabled` | `false` |
| `quality` | `"auto"` |
| `bandwidth_management` | `true` |
| `network_monitor` | `true` |
| `capture_endpoint` | `""` (follow the system default output) |

Missing keys take defaults, older versions are migrated, a corrupt file is
moved aside to `audio_settings.json.corrupt` and defaults are used. Writes
are atomic and happen before the change is applied. REST: `GET /audio`,
`POST /audio` (partial patch; 400 for an unknown quality or an unlisted
device, 500 if the file cannot be saved), `GET /audio/capabilities` (codecs,
rates, channels, presets, output devices, selection present or not, capture
status, microphone backend, limitations), `GET`/`POST /audio/vbcable`
(guide state / one explicit guide action). The UI shows *Saved* or the
backend's error after each change.

## Alerts

Important events open a small native popup window (Slint): microphone
permission required / denied / blocked, audio device unavailable, audio or
virtual microphone initialisation failure, VB-CABLE needed (with a button
that opens the setup guide), connection lost, video stream reset. Identical alerts are deduplicated (45 s), at most 8 are queued, and
while SteamVR is running the popup opens minimized so it never takes focus
from the headset.

## Testing

| What | How |
|------|-----|
| Opus, wire formats, settings migration, allocator, monitor math (real intervals, gaps, resets, loss per direction, bounded windows, fuzzed for NaN/negatives), device list parsing and selection, chart axes/paths, VB-CABLE package/ZIP/hash checks, guide state machine | `cargo test` (Windows + Linux CI) |
| Audio settings over REST: validation (400), persistence across a Bridge restart, capabilities report, guide endpoint | `tests/e2e` (`audio_settings_validate_persist_and_report_capabilities`, private data dir) |
| Slint UI: compile + instantiate, FFI parity with `main.rs`, contrast, EN/PT-BR, callbacks, audio/guide surface | `tests/ui_slint_runtime_test.py` in the `ui-runtime` job (Python 3.12, Xvfb) |
| Default sink monitor → Opus → UDP | `tests/pulse_downlink.rs` on a private PulseAudio daemon (CI) |
| Phone datagrams → virtual mic → recorded by `parec` | `tests/pulse_mic_uplink.rs`, `tests/pulse_virtual_mic.rs` on PulseAudio (`test-linux`) and on PipeWire + WirePlumber + pipewire-pulse (`test-linux-pipewire`) |
| Mic lifecycle: phone stops → silence, new stream, disable/enable, Bridge restart, crashed-Bridge reaping, external removal | same files, both servers |
| VB-CABLE endpoint identification, PCM conversion (resampling, channel mapping, sample types), jitter buffer | unit tests in `audio/vbcable.rs`, `audio/render_pcm.rs` (`cargo test`) |
| Phone datagrams → Bridge → "CABLE Input" → "CABLE Output" recorded by ffmpeg; absent/install/uninstall/reinstall, endpoint disable, uninstall while streaming, install while running, Windows Audio restart, Bridge restart, underrun/overflow, 44.1 kHz mono and 96 kHz stereo mix formats | `tests/windows_vbcable.rs` in the `windows-vbcable` job (real VB-CABLE on a hosted Windows runner) |
| In-app guide on the real network: the bridge's WinHTTP download from the official page into `Downloads\Cardboard++`, pinned SHA-256, Authenticode "BUREL VINCENT" on every executable, installer opened only on the click, a package changed on disk refused at the click; real WinVerifyTrust refuses a tampered vendor installer, an unsigned executable and another publisher's signed executable; redirects not followed. CI then installs exactly the file the guide downloaded, and the guide reports `device_detected` from endpoint detection (`ready` after a simulated restart) | `tests/windows_vbcable_setup.rs` in `windows-vbcable (core)` |
| Bridge capture → UDP → emulator `AudioTrack` | `audio-emulator` job in `gradle.yml` (Android API 29 x86_64 emulator) |
| Android wire encoders/parsers | JVM unit tests (`AudioWireContractTest`, `ControlDatagramTest`) |

Not covered by CI and pending real hardware: Windows WASAPI loopback on a
physical endpoint, VB-CABLE on a physical PC with specific applications
(Discord, OBS, games), and audio on physical phones.

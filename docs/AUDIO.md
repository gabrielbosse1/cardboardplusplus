# Audio: PC → phone playback and phone → PC microphone

Cardboard++ carries audio in both directions next to the video stream. All
audio lives in the Bridge (`bridge/crates/cardboard-bridge/src/audio/`) and
the Android app (`cardboardplusplus-android/src/main/java/com/google/cardboard/audio/`).
The SteamVR driver is not involved.

| Direction | Default | Source | Sink |
|-----------|---------|--------|------|
| PC → phone | **on** | default OS playback device (loopback / monitor) | Android `AudioTrack` |
| phone → PC | **off** (opt-in) | Android `AudioRecord` (`VOICE_COMMUNICATION`) | OS virtual microphone |

Each direction runs on its own thread and socket. A failure in one (no
capture device, no virtual mic driver, mic permission denied) raises an
alert and is retried, but never stops video, telemetry or the other
direction. Audio does not depend on whether video is streaming.

## Wire formats

Both directions send one Opus frame (20 ms, 48 kHz) per UDP datagram with a
24-byte header. Each stream carries a fresh 64-bit stream id; a new id (new
device, encoder restart, reconnect) resets the receiver's jitter buffer so
samples from different lifetimes are never mixed.

**Downlink** – UDP `42076` on the phone, header `"CBA1"`, stream id `u64`,
sequence `u32`, timestamp (`seq × 960`). Stereo. Bitrate follows the quality
setting: Auto 64 kbit/s, Low 32, Medium 96, High 128.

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

* **Windows** – WASAPI loopback of the default render endpoint (via `cpal`).
  The endpoint is re-checked every second; switching speakers/headphones or
  unplugging a device reopens capture on the new default. Gaps (loopback
  delivers nothing while the endpoint is silent) are filled with silence so
  the phone sees a continuous stream.
* **Linux** – `parec` capture (float32, 48 kHz, stereo) of
  `<default sink>.monitor`, PulseAudio or PipeWire-Pulse. A change of the
  default sink reopens capture on the new monitor.
* **Android** – `AudioReceiver` decodes with the bundled libopus (JNI,
  `src/main/jni/AudioOpus.cpp`), keeps a small adaptive jitter buffer, uses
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
* **Windows** – a kernel-mode virtual capture endpoint, *CbppPhoneMic*
  (`third_party/acxmic`, MIT, KMDF + ACX). The Bridge writes PCM frames
  through `\\.\CbppPhoneMic` (`src/audio/windows_vad.rs`); applications
  record from the "Cardboard++ Phone Microphone" endpoint. When the driver
  is not installed the Bridge raises a "virtual microphone unavailable"
  alert and keeps everything else running.

Both backends implement `audio::virtual_mic::VirtualMicBackend`: 20 ms
48 kHz s16le frames, validated before writing, nonblocking (a full device
drops the frame), flushed on stream restart and disable, and probed every
2 s so a removed driver or restarted audio server is reopened. The choice of
these backends over Virtual-Audio-Driver and the other candidates, the
pinned upstream, the exact interface and the security model are documented
in [VIRTUAL_MIC.md](VIRTUAL_MIC.md).

### Building and installing the Windows driver

Requirements: Visual Studio 2022 (Build Tools are enough) and the Windows
Driver Kit 10.0.26100. Then:

```cmd
third_party\acxmic\build.cmd
```

produces `third_party\acxmic\out\padmic.{sys,inf,cat}` (KMDF 1.31, ACX 1.1,
Windows 10 2004+ x64). The CI job `virtual-mic-driver` in
`.github/workflows/bridge.yml` builds the same package on every push and
uploads it as the `cbpp-phone-mic-driver-unsigned` artifact.

The package is **unsigned**. Loading it requires one of:

1. **Test signing** (development machines): `third_party\acxmic\sign-test.cmd`
   creates a test certificate and signs the package;
   `import-test-cert.cmd` trusts it; `bcdedit /set testsigning on` and a
   reboot allow loading. Not suitable for end users.
2. **Attestation signing** (distribution): an EV code-signing certificate
   registered with the Microsoft Partner Center Hardware program;
   `submission.cmd` builds the CAB to submit. See
   `third_party/acxmic/docs/SIGNING.md`.

Signing credentials are an external requirement of the project owner; the
driver source, build and package do not depend on them. After signing,
`scripts/install-vad.ps1` (elevated) installs the package and creates the
root-enumerated device `Root\CbppPhoneMic`.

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

`src/net_monitor.rs` starts with the Bridge and samples once a second (no
manual test): TX/RX throughput, peak/average, RTT (echo, min/avg/jitter),
audio loss and concealment, decoder stalls, queue growth and an estimated
headroom. The headroom figure is a **lower bound inferred from observed
traffic without loss**, not a link-speed measurement; the UI labels it as
an estimate and never reports "high" confidence. Graphs are on the General
page; the same data is served at `GET /network_metrics` on the local REST
API (`127.0.0.1:8567`).

## Settings

`audio_settings.json` in the Bridge user data directory (schema version 2):

| Key | Default |
|-----|---------|
| `playback_enabled` | `true` |
| `phone_mic_enabled` | `false` |
| `quality` | `"auto"` |
| `bandwidth_management` | `true` |
| `network_monitor` | `true` |

Missing keys take defaults, version 1 files are migrated, a corrupt file is
moved aside to `audio_settings.json.corrupt` and defaults are used. Writes
are atomic. REST: `GET /audio`, `POST /audio` (partial patch).

## Alerts

Important events open a small native popup window (Slint): microphone
permission required / denied / blocked, audio device unavailable, audio or
virtual microphone initialisation failure, connection lost, video stream
reset. Identical alerts are deduplicated (45 s), at most 8 are queued, and
while SteamVR is running the popup opens minimized so it never takes focus
from the headset.

## Testing

| What | How |
|------|-----|
| Opus, wire formats, settings migration, allocator, monitor math | `cargo test` (Windows + Linux CI) |
| Default sink monitor → Opus → UDP | `tests/pulse_downlink.rs` on a private PulseAudio daemon (CI) |
| Phone datagrams → virtual mic → recorded by `parec` | `tests/pulse_mic_uplink.rs`, `tests/pulse_virtual_mic.rs` on PulseAudio (`test-linux`) and on PipeWire + WirePlumber + pipewire-pulse (`test-linux-pipewire`) |
| Mic lifecycle: phone stops → silence, new stream, disable/enable, Bridge restart, crashed-Bridge reaping, external removal | same files, both servers |
| Windows driver builds; candidate drivers' signatures and integration surface | `virtual-mic-driver`, `virtual-mic-candidates` (CI) |
| Bridge capture → UDP → emulator `AudioTrack` | `audio-emulator` job in `gradle.yml` (Android API 29 x86_64 emulator) |
| Android wire encoders/parsers | JVM unit tests (`AudioWireContractTest`, `ControlDatagramTest`) |

Not covered by CI and pending real hardware: Windows WASAPI loopback on a
physical endpoint, the signed Windows driver recording in an application,
and audio on physical phones.

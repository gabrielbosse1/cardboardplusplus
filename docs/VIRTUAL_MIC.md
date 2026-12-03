# Virtual microphone: VB-CABLE on Windows, PipeWire/PulseAudio on Linux

The phone microphone reaches PC applications as an ordinary recording
device. The Bridge receives the phone's Opus datagrams, decodes them and
hands 20 ms frames of 48 kHz mono PCM to one backend per platform behind
`audio::virtual_mic::VirtualMicBackend`:

| Platform | Backend | Recording device apps select | What Cardboard++ installs |
|---|---|---|---|
| Windows 10/11 | `windows_vbcable::VbCable`: WASAPI shared-mode **playback** into VB-CABLE's "CABLE Input" | **"CABLE Output (VB-Audio Virtual Cable)"** | nothing. VB-CABLE is VB-Audio's driver, installed by the user |
| Linux | `linux_virtual_mic::LinuxVirtualMic`: `module-pipe-source` on PulseAudio or pipewire-pulse | "Cardboard++ Phone Microphone" | nothing (a userspace module of the running audio server) |

Cardboard++ maintains **no audio kernel driver** on any platform. Networking,
Opus and the permission flow live in the Bridge; the OS side is reached only
through standard audio interfaces (WASAPI / the audio server's own module).

## VB-CABLE

> **VB-CABLE is a product of VB-Audio Software, not of Cardboard++.**
> The origin of VB-CABLE: [www.vb-cable.com](https://www.vb-cable.com/)
> VB-CABLE is a donationware, all participations are welcome.

VB-CABLE is a signed virtual audio driver: whatever is played into its
playback device **"CABLE Input"** comes out of its recording device
**"CABLE Output"**. Cardboard++ uses the standard cable only (not the A+B /
C+D packs, Hi-Fi Cable or Voicemeeter).

### Getting it (users)

1. In the Bridge, General page → *Set up microphone…* opens a six-step
   guide. *Download VB-CABLE* fetches VB-Audio's current package from the
   official page <https://vb-audio.com/Cable/> (at the time of writing
   `VBCABLE_Driver_Pack46.zip`, Windows XP to 11, 32/64-bit and Arm64),
   checks it (pinned size + SHA-256 for Pack46; for any pack, valid
   Authenticode by "BUREL VINCENT" on every setup executable) and saves the
   unmodified ZIP to `Downloads\Cardboard++`. *Open vb-audio.com* is always
   available as the manual route. See [AUDIO.md](AUDIO.md#setting-up-the-windows-microphone).
2. Extract **all** files, right-click `VBCABLE_Setup_x64.exe` (or the Arm64
   / 32-bit setup) → *Run as administrator* → *Install Driver*.
3. Restart Windows (VB-Audio's instructions ask for a reboot after install
   and after uninstall).
4. In Cardboard++ enable the phone microphone. The Bridge finds the cable by
   itself (the guide's last steps confirm it from endpoint discovery, never
   from the installer's exit); no restart of the Bridge is needed. In Discord, OBS, games etc.
   choose **"CABLE Output"** as the microphone.

Uninstall: run the same setup again as administrator → *Remove Driver*, then
restart Windows (or remove "VB-Audio Virtual Cable" in Device Manager).

**Default devices.** Windows 10/11 may make the most recently installed
audio driver the default playback and/or recording device. If your speakers
went quiet after installing VB-CABLE, set your real speakers (and real
microphone) back as default in *Settings → System → Sound*. The Bridge
itself never changes default devices and never plays to the default device;
it addresses "CABLE Input" explicitly.

### The package, as verified in CI

The `windows-vbcable` job downloads VB-Audio's package, refuses it unless
the SHA-256 matches the pin below, and reports what Windows sees. Findings
(run on 2026-12-03):

| Item | Value |
|---|---|
| URL | `https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip` |
| Size / SHA-256 | 1,324,680 bytes / `bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90` |
| Setup | `VBCABLE_Setup_x64.exe` 2.1.5.8 (also `VBCABLE_Setup.exe` 32-bit, `VBCABLE_ControlPanel.exe`), Authenticode **Valid**, signed by "BUREL VINCENT Entrepreneur individuel" (VB-Audio's founder) |
| Windows 10/11 x64 driver | `vbaudio_cable64_win10.sys` + `.cat` + `vbMmeCable64_win10.inf`; the catalog's signer is **Microsoft Windows Hardware Compatibility Publisher** (Microsoft-signed, loads with Secure Boot, no test mode). Arm64 driver `vbaudio_cable64arm_win10.sys` in the same package |
| Older Windows | XP/2003/Vista/7 drivers signed by Vincent Burel (VeriSign Class 3 code signing, timestamped) |
| Installed driver | "VB-Audio Virtual Cable", class MEDIA, `ROOT\MEDIA\0000`, provider VB-Audio Software, version 3.5.2.0, hardware ID `VBAudioVACWDM` |
| Endpoints created | render "CABLE Input" (the PnP list calls it "Speakers (VB-Audio Virtual Cable)"), render "CABLE In 16ch" (Device Manager: "CABLE In 16 Ch"), capture "CABLE Output"; shared-mode default 48 kHz, 2 ch, 32-bit float |
| Silent install | `VBCABLE_Setup_x64.exe -i -h` (administrator) exits 0 and the endpoints appear after restarting the audio services, without a reboot on the CI runner |
| Kernel signature check | `signtool verify /kp` on `vbaudio_cable64_win10.sys` passes against `vbaudio_cable64_win10.cat` (the `.sys`'s own embedded signature is VB-Audio's EV certificate, not Microsoft's) |
| Silent uninstall | `VBCABLE_Setup_x64.exe -u -h` exits 0 and the endpoints disappear without a reboot -- **only when no application is using the cable**. While one is (e.g. the Bridge with the phone mic on), it exits 1, the endpoints stay, DirectShow stops listing "CABLE Output" and a second `-u -h` run after the Bridge exited still left the endpoints in place two minutes later (VB-Audio asks for a reboot after uninstalling; CI cannot reboot). Turn the phone mic off (or close the Bridge) before uninstalling VB-CABLE |
| Reinstall | new endpoint IDs; found again by name and interface |
| Mono "CABLE Input" | with the playback format set to 1 channel, a mono recording of "CABLE Output" is at half level (-6 dB) -- the cable carries a mono input on one side of its stereo output. Keep the default stereo format |

The CI runner has no other audio devices, so Windows makes the cable its
default playback and recording device there; that says nothing about a
desktop with real devices (see *Default devices* above).

### Licensing

VB-CABLE is donationware: free to use, with a licence expected for
professional use ([VB-Audio licensing](https://vb-audio.com/Services/licensing.htm)).
Cardboard++'s position:

* Cardboard++ **does not bundle** the package; the user installs VB-Audio's
  original package from VB-Audio's site, where they can donate or buy a
  licence. The Bridge's setup note and this page name VB-Audio and carry the
  two statements VB-Audio requires.
* VB-Audio's terms *would* allow redistributing the unmodified package
  inside an installer (and installing it silently) as long as the user can
  still identify it as a VB-Audio application and the donationware model
  stays applicable. If a future Cardboard++ installer does that, it must ship
  the package unmodified, show both statements above, and link
  vb-cable.com. The A+B and C+D packs may not be bundled.
* Deployments in companies, schools or public administration, where end
  users neither choose nor fund VB-CABLE, need licences bought by the
  distributor from VB-Audio's shop (volume pricing, minimum pack of 100 at
  the time of writing). That is the deployer's obligation; Cardboard++ only
  points to it.
* Package modification, rebranding or wrapping VB-CABLE as a Cardboard++
  component is not allowed and is not done.

### Data path

```text
phone AudioRecord -> Opus -> UDP 42077 (CBUP) -> Bridge receiver + decoder (48 kHz mono)
  -> VbCable: bounded jitter buffer (prime 60 ms, cap 200 ms)
  -> render_pcm: resample 48 kHz -> mix rate, mono -> mix channels, pack to mix sample type
  -> IAudioClient (AUDCLNT_SHAREMODE_SHARED, the endpoint's GetMixFormat) on "CABLE Input"
  -> VB-CABLE -> "CABLE Output" -> any recording application
```

* **Discovery by metadata, every open** (`audio/vbcable.rs`). All endpoints
  of both flows and every state are listed; the cable is the endpoint whose
  `PKEY_DeviceInterface_FriendlyName` (adapter) is exactly
  `VB-Audio Virtual Cable` and whose `PKEY_Device_DeviceDesc` is exactly
  `CABLE Input` (render) / `CABLE Output` (capture). This ignores the
  look-alikes `CABLE-A Input` ("VB-Audio Cable A"), Voicemeeter, Hi-Fi
  Cable, other vendors' "CABLE Input", and VB-CABLE's second Windows 10/11
  render pin **"CABLE In 16ch"** (which cannot be used at the same time as
  "CABLE Input"). Renaming an endpoint in the Sound settings changes its
  description, so a renamed pin is accepted only through a fallback: the
  adapter's only active speaker-form-factor render pin (never "CABLE In
  16ch") or its only capture pin. Endpoint IDs are never stored or hardcoded, so a reinstall that
  renumbers the endpoints is picked up on the next open.
* **Both halves must be active.** A render-only or capture-only cable is
  refused with a message naming the missing/disabled side, because playing
  into "CABLE Input" is pointless if apps cannot record "CABLE Output".
* **Format.** The stream uses the endpoint's own shared-mode mix format
  (whatever the user set for "CABLE Input": 44.1–192 kHz, 1–8 channels;
  f32, s16, s24 or s32 containers). Nothing is forced on the device, and
  other applications can keep using the cable. Conversion is in
  `audio/render_pcm.rs`: Catmull-Rom resampling from 48 kHz (bit-exact
  pass-through at 48 kHz), the mono voice on every channel for mono/stereo
  and on front-left/right only for wider layouts.
* **Pacing.** A dedicated thread owns all COM objects, keeps about 40 ms
  queued in the engine buffer (`GetCurrentPadding`) and fills from the
  jitter buffer. The network thread never blocks on the device. An empty
  jitter buffer renders silence and re-primes (no stale audio is replayed);
  an overfull one drops the oldest audio back to the prime level.
* **Failures and recovery.** `AUDCLNT_E_DEVICE_INVALIDATED` (cable
  disabled/removed/reconfigured), `AUDCLNT_E_SERVICE_NOT_RUNNING` (Windows
  Audio restarting) or either endpoint leaving the active state (checked
  every second) end the stream. The receiver logs "virtual microphone lost",
  reopens every 2 s, which re-runs discovery, and continues once the cable
  is back. Disabling the phone mic or stopping the Bridge stops and releases
  the stream after discarding queued audio.
* **Missing cable.** `open` fails with a `MissingDependency` payload
  (product, vendor, official URL). The Bridge shows a "VB-CABLE needed"
  popup and the setup guide on the General page, publishes
  `virtual_mic_setup_url` on `GET /audio` (and the guide state on
  `GET /audio/vbcable`), and keeps
  retrying, so installing the cable clears the state without restarting the
  Bridge. Video and PC → phone audio are unaffected.

### Security

VB-CABLE is a shared cable: any local program can record "CABLE Output"
(that is its purpose) and any local program can also play into "CABLE
Input". Treat audio on it as visible to every program in the session.
Cardboard++ opens nothing but a WASAPI stream and installs nothing. The
network side (unauthenticated UDP from the phone's IP) is described in
[SECURITY.md](../SECURITY.md).

## Linux: `module-pipe-source`

`LinuxVirtualMic` loads `module-pipe-source` named `cbpp_mic_<pid>_<n>`
(48 kHz mono s16le, description "Cardboard++ Phone Microphone") backed by a
FIFO in a private `0700` directory. pipewire-pulse implements the same
module, so one backend serves PulseAudio and PipeWire. The user's default
source is never changed; the source exists while the mic is enabled and
carries silence between streams; a full pipe drops the frame (never blocks);
removal by the user or an audio-server restart is detected (write `EPIPE`,
module missing from `pactl list short modules` in the 2 s probe) and the
source is recreated; sources left by a crashed Bridge (dead pid) are
unloaded on the next start. Only the Bridge user (or root) can write the
FIFO, matching the audio server's per-user trust model. Linux does not use
or need VB-CABLE.

## CI evidence

| Job | What it proves |
|---|---|
| `test` (Windows) | Unit tests incl. `vbcable` identification against a crowded endpoint list (look-alikes, "CABLE In 16ch", renamed/disabled/duplicate pins), `render_pcm` (wave-format parsing, jitter buffer, resampler pitch/level, sample packing), the missing-dependency alert; the Bridge builds without any custom mic driver |
| `windows-vbcable` | On a hosted Windows runner: VB-CABLE absent → install hint; VB-Audio's pinned package fetched, hashed and its signatures reported; silent install; then, through the **real** receiver/decoder/backend and with **ffmpeg recording "CABLE Output"** as the independent application, the recording is correlated with the expected signal. Scenarios: discovery by metadata with default devices unchanged, opt-in gate, continuous injection, underrun (silence, then re-prime) and overflow bound, "CABLE Output" disabled and "CABLE Input" disabled (each detected, reported, recovered), VB-Audio's uninstaller run while the Bridge streams (it refuses while the cable is in use; the Bridge keeps delivering), VB-CABLE installed while the Bridge runs (picked up without a restart), Windows Audio restart, Bridge restart, CABLE Input at 44.1 kHz mono and 96 kHz stereo, uninstall → absent again, reinstall → rediscovered and working |
| `test-linux` | PulseAudio: create/record/remove, Opus → source → `parec`, receiver gate, stream stop → silence, disable/enable, Bridge restart, crashed-Bridge reaping, external removal, default source untouched |
| `test-linux-pipewire` | The same tests on PipeWire + WirePlumber + pipewire-pulse, with a check that the server really is PipeWire and that no source leaks |

Each `windows-vbcable` scenario is its own CI step that must run exactly one
test and pass; a test started without its precondition
(`CBPP_VBCABLE_EXPECT`) fails instead of passing vacuously.

## What is not proven by CI

* Physical Windows machines (as opposed to a hosted runner VM): the cable
  with real audio hardware present, Windows' "make the new device default"
  behaviour on a desktop, and the reboot VB-Audio recommends after install.
* Specific applications (Discord, OBS, Steam voice, Audacity in WASAPI
  exclusive mode) recording "CABLE Output".
* The whole chain with a physical phone's microphone.

## History: the CbppPhoneMic driver (removed)

Up to commit `adb8ff5` (and, kept until VB-CABLE was verified, `8420316`)
the Windows microphone was **CbppPhoneMic**, a
vendored copy of [nezucloud/acxmic](https://github.com/nezucloud/acxmic)
(commit `22db6c4`, MIT, KMDF + ACX) exposing an exclusive control device
`\\.\CbppPhoneMic` that the Bridge wrote PCM to. It was chosen after
comparing the public source and release binaries of VirtualDrivers'
Virtual-Audio-Driver (no PCM injection path; its "signed" 25.7.14 release
is SignPath-signed and fails `signtool verify /kp`), DeckX, MicyWMD, an OBS
virtual-mic plugin, jlpetz/acx-ll-cable-filter, Scream and Microsoft's
Sysvad samples. VB-CABLE was excluded at the time on the mistaken premise
that it may not be redistributed.

The decision was reversed: CbppPhoneMic was unsigned, and loading it on a
stock Windows 10/11 machine required test signing or a Microsoft
attestation submission that the project cannot provide, so in practice it
could not reach users. VB-CABLE is already signed, widely deployed, needs no
custom interface (the Bridge is an ordinary playback client), and its terms
permit the use described above. The driver source (`third_party/acxmic`),
its WDK build, INF, signing and install scripts (`scripts/install-vad.ps1`),
the binary-inspection tooling and their CI jobs (`virtual-mic-driver`,
`virtual-mic-candidates`) were removed. They remain in the git history; the
acxmic MIT attribution is kept in [NOTICE](../NOTICE). The SteamVR driver
(`driver_cardboardplusplus`) was never part of that package and is
unchanged.

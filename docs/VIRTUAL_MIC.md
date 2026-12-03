# Virtual microphone backend: candidates, decision and interface

This page records why the phone microphone reaches Windows applications
through **CbppPhoneMic** (a pinned, lightly modified copy of
[nezucloud/acxmic](https://github.com/nezucloud/acxmic)) and Linux
applications through **`module-pipe-source`**. The evidence comes from each
candidate's source code at a pinned commit and, for Windows, from its
published release binaries, which the `virtual-mic-candidates` CI job
downloads and inspects. READMEs were not taken as evidence.

## Requirements used for the comparison

The Bridge receives Opus from the phone, decodes it and must hand plain PCM
to a recording device that any Windows or Linux application can select.
Networking, Opus and permission logic stay in the Bridge, never in a kernel
driver. The interface must:

1. accept PCM from the Bridge (a mic that only produces silence fails);
2. let only the Cardboard++ process write, through a narrow interface;
3. have a reproducible build, a clear licence and pinned provenance;
4. need as little custom kernel code as possible;
5. install and uninstall separately from the SteamVR driver.

## Primary candidate: VirtualDrivers/Virtual-Audio-Driver (VAD)

Inspected at commit `bb34fba` (2026-03-03) and release `25.7.14`.

| Question | Finding (source location) |
|---|---|
| Architecture | PortCls WaveRT miniport derived from Microsoft Sysvad (`Source/Main/{adapter,common,minwavert,minwavertstream}.cpp`); speaker and mic-array filters in `Source/Filters`. |
| How the mic endpoint is registered | Through PortCls subdevice registration and `IoRegisterDeviceInterface(KSCATEGORY_AUDIO…)` in `common.cpp`. It enumerates as an ordinary capture endpoint. |
| How samples enter the capture path | `CMiniportWaveRTStream::WriteBytes` (`minwavertstream.cpp`, about line 1392) calls `RtlZeroMemory` on the DMA buffer. A sine `ToneGenerator` exists, but `DisableToneGenerator=1` turns it off by default. **The microphone records silence.** |
| Programmatic PCM injection | **None.** `DriverEntry` sets only `MajorFunction[IRP_MJ_PNP]`; every other IRP goes to `PcDispatchIrp`. The source has no IOCTL handler, control device, symbolic link, section object, shared memory or named pipe. |
| Integration features in the README (pipes, shared memory) | The README offers them as a paid custom build ("contact us for quotes"). The public repository doesn't include them. |
| Render path | `ReadBytes` can save rendered audio to a file (`CSaveData`). Nothing routes render audio to capture. |
| Build | `VirtualAudioDriver.sln` / `build.bat`, VS 2022 + WDK. Builds independently of SteamVR. |
| Install | Manual "Add legacy hardware" in Device Manager, or the upstream Inno Setup installer. Independent of SteamVR. |
| Signing | The upstream workflow `VAD-compile-and-sign.yml` signs through SignPath (`SIGNPATH_API_TOKEN`, policy `release-signing`). The README says "beta, requires test signing". CI reports what the 25.7.14 binaries actually carry (see [CI evidence](#ci-evidence)). |
| Licence | MIT (© 2025 MikeTheTech) plus MS-PL for the Sysvad-derived parts (`THIRD_PARTY_NOTICES.md`). Redistributing binaries is allowed if both notices are kept. |

**Conclusion:** stock VAD, signed or not, cannot carry Bridge audio. Using it
would mean adding a control device, a secured interface and a capture ring to
a 19,000-line PortCls driver. That is more new kernel code than the purpose-built
alternative already contains. Any change would also invalidate the upstream
signature, so the "signed release" advantage would disappear.

## Other candidates

All inspected from source at the commit shown. Release binaries were inspected
where releases exist.

| Candidate (commit) | How PCM gets in | Write access | Licence | Maintenance / build | Signing | Verdict |
|---|---|---|---|---|---|---|
| **nezucloud/acxmic** (`22db6c4`, 2026-10-09) | `WriteFile` to a KMDF control device `\\.\…`; ACX capture circuit reads a 170 ms ring (20 ms prime, 100 ms cap). Status/reset IOCTLs. | SDDL `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)`, **exclusive** (one writer). Ring reset on open and on handle cleanup. Odd, empty or >16 KiB writes rejected. | MIT + MS-PL (ACX samples) | Single purpose, about 1,050 lines of driver code, 5 commits, one author. `build.cmd` with VS 2022 + WDK 26100. Builds in our CI. | No upstream binaries; signing tools for test and attestation signing included. | **Selected** (already vendored as CbppPhoneMic) |
| VirtualDrivers/Virtual-Audio-Driver (`bb34fba`) | None (capture is zero-filled) | n/a | MIT + MS-PL | Active, 443★ | SignPath-signed releases (status in CI evidence) | Rejected: no injection |
| DeckX-Development/DeckX-Virtual-Audio-Driver (`22d6a01`, VAD fork) | Render→capture loopback: audio played into its "DeckX Audio Cable" render endpoint comes out of its mic (a global 64 KiB ring in `minwavertstream.cpp`). | **Any process** that can play audio can write to the render endpoint. The cable also shows up as a playback device that could become the default output. | MIT + MS-PL | 52 commits, 1★, single vendor | Release ships a `DeckX_Driver.cer` (status in CI evidence) | Rejected: injection open to every app; adds a playback device |
| Mithronn/MicyWMD (`c5d2e11`) | `IOCTL_SIMPLEAUDIOSAMPLE_SET_AUDIO_DATA` on `\Device\MICY` | `IoCreateDevice` with default security, `FILE_ANY_ACCESS`, non-exclusive | MIT + MS-PL | 4 commits; README says "readability and education rather than enterprise production" | none | Rejected: broad access, not production-oriented |
| R1kkku/OBS-Virtual-Mic-Plugin (`2af9dbc`) | Kernel opens a user-created section and event in `\BaseNamedObjects` / `\Sessions\N\BaseNamedObjects` | User side creates the mapping with default security (`nullptr`); the kernel maps a user-named object | GPL-2.0-or-later | 1 commit, AVStream, part of an OBS plugin | none | Rejected: unvetted kernel↔user section design, immature |
| jlpetz/acx-ll-cable-filter (`38dfa03`) | ACX cable. Apps attach a capture ring with `NF_VMIC_IOCTL_ATTACH`. | SDDL `…(A;;GR;;;IU)` | MIT/Apache-2.0 + MS-PL | 68 commits, active, but a full cable + mixer + effects suite (516 files) | test-signed tester build only | Rejected for now: far larger than needed |
| duncanthrax/scream (`d789743`) | Render only (DAC → speaker topology; no capture endpoint) | n/a | MS-PL | mature | — | Not applicable (no microphone) |
| microsoft/Windows-driver-samples Sysvad / SimpleAudioSample | Capture produces a tone or silence; no injection interface | n/a | MS-PL | reference sample | — | Same gap as VAD (VAD is derived from it) |
| VB-Audio VB-Cable | Closed source, licence forbids redistribution in other products without agreement | — | proprietary | — | signed | Excluded (not open source, not redistributable) |

### Decision

**Windows: keep CbppPhoneMic (acxmic).** It is the only inspected driver whose
public source already has the integration interface this project needs. It
accepts PCM through a dedicated, exclusive control device with a restricted
DACL and keeps the endpoint on a bounded low-latency ring. Its licence is
compatible (MIT/MS-PL alongside the project's GPL-3.0-or-later). It has the
least kernel code of all candidates and builds in our CI from source.
Adopting VAD would mean writing that same interface into VAD and then
re-signing it ourselves, which is the "new custom driver" outcome the
evaluation was meant to avoid.

Known weaknesses of acxmic, accepted and tracked:

* Young upstream with one author and 5 commits. It is pinned and vendored, so
  upstream changes cannot affect builds.
* Interactive users (`IU`) may open the control device. See
  [Security](#security) for what this means and how it is limited.
* One fixed format: 48 kHz, mono, 16-bit PCM (`EvtPinSetDataFormat` returns
  `STATUS_NOT_SUPPORTED`). Windows' audio engine converts for shared-mode
  clients. Exclusive-mode clients must request this exact format.

**Linux: keep `module-pipe-source`.** It is the native mechanism on both
PulseAudio and PipeWire (pipewire-pulse implements the same module) and
needs no kernel code. CI validates it on both servers separately.

## Pinned provenance

| Component | Upstream | Pin | Local path | Changes |
|---|---|---|---|---|
| CbppPhoneMic | https://github.com/nezucloud/acxmic (formerly NezucloudResearch/acxmic) | commit `22db6c4` (2026-10-09) | `third_party/acxmic` | Rename only: device and symbolic link `\Device\CbppPhoneMic` / `\DosDevices\Global\CbppPhoneMic`, hardware ID `ROOT\CbppPhoneMic`, INF provider and strings, `PADMIC_USER_PATH`. Driver logic, ring and SDDL are unchanged. See `third_party/acxmic/UPSTREAM.md`. |

The project ships no third-party binary. The driver is built from that
source by the `virtual-mic-driver` CI job (artifact
`cbpp-phone-mic-driver-unsigned`). The candidate binaries that CI downloads
are only inspected and are never redistributed.

## Integration interface (Bridge → driver)

| | Windows (CbppPhoneMic) | Linux (`module-pipe-source`) |
|---|---|---|
| Endpoint | `\\.\CbppPhoneMic` control device, opened `GENERIC_READ \| GENERIC_WRITE`, share mode 0 (exclusive) | FIFO created by the audio server in a private `0700` directory `/tmp/cbpp_mic_<pid>_<n>/audio` |
| Frame | one 20 ms frame per `WriteFile`: 1920 bytes, 48 kHz mono s16le | one 20 ms frame per `write`: 1920 bytes, atomic (< `PIPE_BUF`) |
| Back-pressure | none. The driver ring drops its oldest audio beyond 100 ms | nonblocking pipe of one page (~43 ms). A full pipe drops the frame |
| Flush | `IOCTL_PADMIC_RESET` (`0x0022A004`) on stream restart and disable; the driver also resets on open and close | not needed (one-page queue drained in real time) |
| Liveness | `IOCTL_PADMIC_GET_STATUS` (`0x00226000`, v2, 144 bytes) every 2 s | module still listed by `pactl list short modules` every 2 s |
| Removal | write/status fail → Bridge drops the handle and retries every 2 s | `EPIPE` on write or module missing → Bridge rebuilds the source |

In the Bridge both sit behind `audio::virtual_mic::VirtualMicBackend`
(`backend`, `endpoint_name`, `format`, `write_frame`, `discard_queued`,
`check_alive`), with `virtual_mic::open()` / `detect()` choosing the
platform's single backend. `negotiate()` refuses any backend format that is
not 48 kHz instead of resampling silently. Mono is widened to stereo if a
backend ever asks for it. `validate_frame()` rejects any frame that is not
exactly 20 ms before it reaches the device.

## Security

* The microphone is off by default. The receiver decodes and writes nothing
  until the user enables it, and only datagrams from the connected phone's IP
  are accepted. The phone only sends after its own `RECORD_AUDIO` permission
  is granted. On disable the Bridge flushes the device and then releases it.
* **Windows:** the control device admits SYSTEM, Administrators and
  interactive users. It is exclusive, so while the Bridge holds it (mic
  enabled) no other process can open it, and a second writer gets a sharing
  violation. When the Bridge is not holding it, a program running in the
  user's interactive session could open it and play audio into the virtual
  microphone. Such a program already runs with the user's rights. It could
  equally drive any other audio device or the user's input. Services, network
  logons and other non-interactive accounts cannot open it. Narrowing access
  to the Bridge's executable would need process-identity checks in the kernel
  driver. These are not reliable for an unsigned-binary desktop app, so they
  were not added. The driver validates every write (non-empty, even length,
  at most 16 KiB) and resets its ring when a writer closes or crashes, so a
  dead Bridge cannot leave stale speech playing.
* **Linux:** the FIFO lives in a `0700` directory owned by the Bridge user.
  Only that user (or root) can write, which matches the audio server's own
  per-user trust model. The default input device is never changed, and
  sources left by a crashed Bridge are removed on the next start.

## CI evidence

| Job | What it proves |
|---|---|
| `test-linux` | PulseAudio: create/record/remove, Opus → source → `parec`, product receiver gate, stream stop → silence, disable/enable, Bridge restart, crashed-Bridge reaping, external removal detected, default input untouched |
| `test-linux-pipewire` | The same tests on PipeWire + WirePlumber + pipewire-pulse. The job checks that the server really is PipeWire and that no source leaks |
| `virtual-mic-driver` | CbppPhoneMic builds from source (x64 native PE). Integration surface and (unsigned) signature status reported |
| `virtual-mic-candidates` | VAD 25.7.14 and DeckX v1.0.17 release binaries: sha256, Authenticode/kernel-policy status, user-mode integration surface |

### Release-binary findings (run of 2026-12-03, commit `7d8b073`)

| Binary | sha256 | Signature as Windows sees it | Integration surface in the binary |
|---|---|---|---|
| VAD 25.7.14 `Virtual.Audio.Driver.Signed.-.25.7.14.zip` (`VirtualAudioDriver.sys` 74,552 B, `.cat`, `.inf`) | `dd10560994de65a7e587fb8b93c0d7e9838292d9c3566a0976c2786d727292bd` (zip) | `.sys` and `.cat` carry a **valid Authenticode signature from "SignPath Foundation"** (GlobalSign GCC R45 CodeSigning CA 2020 → GlobalSign Code Signing Root R45, DigiCert timestamp). The chain has **no Microsoft Windows Hardware Compatibility Publisher**. `signtool verify /kp` fails: "Signing Cert does not chain to a Microsoft Root Cert". | Imports `portcls.sys` (`PcAddAdapterDevice`, `PcDispatchIrp`, `PcNewPort`), `IoRegisterDeviceInterface`, KMDF binding. **No** `IoCreateDevice`/`IoCreateSymbolicLink`/section imports, and no named device or SDDL strings. |
| DeckX v1.0.17 `VirtualAudioDriver.sys` (64,936 B) | `44eca82ea3f4b16fe6b4ea7d7c5976ffcddaf9352a7c1988c140c1995f55046a` | `.sys` embedded signature: **self-signed** "CN=DeckX Virtual Audio Driver" (the release also ships that `.cer`). The `.cat` is SignPath-signed, but the `.sys` is not in it ("File not found in the specified catalog"). Kernel policy fails. | Same PortCls surface as VAD; no control device. |
| CbppPhoneMic (our build) `padmic.sys` (22,528 B) | built per commit | **Unsigned** (`NotSigned`). | `\Device\CbppPhoneMic`, `\DosDevices\Global\CbppPhoneMic`, SDDL `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)`, KMDF binding. |

What this means:

* Since Windows 10 1607, a stock Windows 10/11 machine with Secure Boot
  loads only kernel drivers signed through Microsoft's hardware program
  (attestation or WHQL). **VAD's "signed" release does not meet that.** It
  loads only with test signing enabled, as its README says ("beta, requires
  test signing"). On signing, then, VAD has no advantage over CbppPhoneMic:
  both need test mode today, and both need a Microsoft attestation
  submission before ordinary users can install them.
* The binaries confirm the source findings. Neither VAD nor DeckX exposes any
  user-mode path for injecting PCM.
* Redistribution: VAD's MIT/MS-PL licence would allow shipping its binaries
  with notices, but there is nothing useful to ship.

### Linux findings (same run)

`test-linux-pipewire` ran on "PulseAudio (on PipeWire 1.0.5)" with
WirePlumber. The real-server tests passed there, including the external
`parec` recorder receiving the phone path's decoded Opus, disable/enable,
Bridge restart, crashed-Bridge reaping and external removal. The stand-in
default source was unchanged afterwards and no `cbpp_mic_*` source was left.
`test-linux` runs the same tests on PulseAudio.

## What is not proven yet (hardware-pending)

GitHub-hosted Windows runners cannot load a test-signed kernel driver:
`bcdedit /set testsigning on` takes effect only after a reboot, and a
hosted runner cannot reboot without losing the job. Cardboard++ never turns
test signing on automatically. The following therefore need a Windows 10/11
machine with either test signing enabled by its owner or an
attestation-signed package:

1. the endpoint "Cardboard++ Phone Microphone" appears under Recording
   devices;
2. a recorder (Sound Recorder, Audacity in WASAPI shared and exclusive
   mode) captures the phone's voice through the Bridge;
3. `scripts/install-vad.ps1` install, `-Uninstall`, reinstall and upgrade on
   a real machine.

The procedure is in [AUDIO.md](AUDIO.md#building-and-installing-the-windows-driver).

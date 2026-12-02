# Cardboard++ SteamVR Driver

SteamVR direct-mode HMD driver: composes the eye layers SteamVR submits,
encodes them to H.264 and streams them to the Android phone over UDP. It also
owns and persists the stream/encoder settings and publishes two hand devices
(pose + skeleton) fed by the Bridge.

This file is a short orientation. The authoritative descriptions are:

- `../ARCHITECTURE.md`: frame path, settings flow, platform split, encoder
  selection, threading.
- `../PROTOCOL.md`: every port and message (video, discovery, sensors, settings
  protocol v2 on TCP 42075).
- `../docs/LINUX_PORT.md`: Linux status (experimental).
- `../AGENTS.md`: build and test commands.

## Frame path (summary)

1. `IVRDriverDirectModeComponent` receives the submitted layers (D3D11 shared
   textures on Windows, Vulkan images on Linux).
2. `VulkanCompose` composes both eyes side by side and converts to NV12 on the
   GPU (Windows imports the D3D11 textures into Vulkan first).
3. `VideoEncoder` encodes with FFmpeg (hardware candidate or `libx264`).
4. `UdpTransport` sends each access unit with a 4-byte big-endian length prefix,
   chunked into 1400-byte datagrams, to the phone on UDP 42069, plus a raw copy
   to the Bridge preview on `127.0.0.1:42069`.

## Defaults

Defaults come from the settings schema in `src/DriverSettings.cpp` and are
editable at runtime from the Bridge: stream 1920×1072 at 60 fps, 20 Mbps,
GOP 10, encoder `auto`. Stored in `driver_settings.json` under
`DriverSettings::DefaultStorageDir()`.

## Encoder selection

`auto` probes the candidates from `CandidateEncoders()` (`include/EncoderProbe.h`):
Windows `h264_nvenc` → `h264_amf` → `h264_qsv`; Linux `h264_nvenc` →
`h264_vaapi` → `h264_qsv`; then `libx264`. The chosen encoder is logged in
`vrserver.txt`.

## Build

- Windows: `scripts/compile-driver.ps1` (generates SPIR-V headers, builds
  `driver_cardboardplusplus.sln` Release|x64, runs the driver unit tests).
- Linux: `scripts/compile-driver-linux.sh` (CMake).

FFmpeg (`lib/ffmpeg/`) and the OpenVR headers (`include/`) are vendored.
Install with `scripts/install-driver.ps1` (Windows) or the Linux scripts
described in `../docs/LINUX_SETUP_GUIDE.md`; the Bridge's General tab can also
install the driver.

## License

[GNU General Public License v3.0](LICENSE)

This driver links against FFmpeg, which includes libx264 (GPL v2+). The combined work is licensed under GPL v3.

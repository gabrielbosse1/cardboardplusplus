# Linux port status

This is the authoritative status of the Linux port. Installation steps live in
`docs/LINUX_SETUP_GUIDE.md`; the full test log is
`audit-reports/linux-port-test-report.md` (2026-11-25).

**Status: experimental, partially verified.** On one host (CachyOS, AMD RX 6600M /
RADV, X11, SteamVR 2.17.10, no HMD and no phone) the Linux driver builds, installs,
loads in SteamVR and runs the full Vulkan compose + NV12 + libx264 + UDP + DirectMode
pipeline; the bridge attached to the POSIX shared memory and reported 60 fps preview
with 0 drops. CI (`.github/workflows/linux-driver.yml`) builds the driver and runs the
driver tests on Ubuntu.

Not verified on Linux:
- End to end with a phone (head pose, SBS image on the phone, sensor path 42071/42074).
  Without a phone SteamVR keeps the headset in `Searching`; that is expected.
- `h264_vaapi` GPU encoding (the live run used libx264).
- The MediaPipe sidecar (`cv2` was missing on the test host; the bridge then runs
  preview-only).
- Other distros, NVIDIA/Intel GPUs, Wayland, Flatpak/Snap Steam (code paths exist in
  `scripts/lib/linux-common.sh`, not exercised).

## Build and run (Linux)

```bash
scripts/compile-driver-linux.sh   # driver .so (needs cmake, FFmpeg dev libs, Vulkan, dxc)
scripts/install-linux.sh          # per-user install of driver + bridge (+ MediaPipe)
```

Per-distro dependencies, the dxc download, verification steps and uninstalling are in
`docs/LINUX_SETUP_GUIDE.md`.

Driver log: SteamVR's `vrserver.txt` (native Steam: `~/.local/share/Steam/logs/`).
`CARDBOARD_DEBUG=1` enables the verbose lines; before the SteamVR log host exists, driver
lines fall back to stderr.

## What is already ported

| Area | Change | Status |
|---|---|---|
| Sockets | `include/Platform.h` wraps Winsock vs POSIX: `PlatformSocket`, `PlatformCloseSocket`, `PlatformWouldBlock`, `PlatformTimedOut`, `PlatformSetRecvTimeout`, `PlatformSetNonBlocking` | Windows build + live verified |
| Timing / env | `PlatformNowMs/PlatformNowUs` (steady_clock), `PlatformGetEnv`, `PlatformDebugEnv` | verified |
| Logging | `snprintf` everywhere, stderr fallback when `VRDriverLog()` is null | verified |
| Parsing | `PlatformParseInts` / `PlatformParseWord` replace `sscanf_s` | verified |
| Bridge SHM | `PlatformCreateMapping/PlatformMapView/PlatformUnmapView/PlatformCloseMapping` — `CreateFileMappingW` vs `shm_open`+`ftruncate`+`mmap` | verified on Windows |
| Vulkan loader | `dlopen` instead of `LoadLibrary`, `libvulkan.so.1`, adapter LUID optional (`PlatformAdapterLuid`) | verified |
| Vulkan extensions | Linux requests `VK_KHR_external_memory{,_fd,_dma_buf}`, `VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_KHR_external_semaphore{,_fd}` | not yet exercised |
| Shader source | HLSL moved to `include/shaders/*.hlsli`, one copy for both builds | verified |
| SPIR-V | CMake runs `dxc -spirv` with `-fvk-*-shift` register mapping and embeds the result (`cmake/EmbedSpirv.cmake`); Windows generates the same headers offline with `scripts/build-spirv.ps1` | verified on Linux (spirv-val, live run) |
| Eye images | `GpuImage` struct (handle + extent + format) replaces `ID3D11Texture2D*` end to end; `VideoEncoder::OpenSharedEyeTextures` deleted | verified |
| Eye import | `VulkanCompose::FindOrImportEye` has a dma-buf branch behind `#else` | verified on Linux (live run, no HMD) |
| Swap textures | `src/DirectModePosix.cpp`: Vulkan images with DRM format modifiers, exported as dma-buf and registered through `IVRIPCResourceManagerClient::ImportDmabuf` (`include/LinuxDmabuf.h`) | verified on Linux (compositor starts, no HMD) |
| Encoder | Linux candidates NVENC > VAAPI > QSV, libx264 fallback (`EncoderProbe.h`) | libx264 verified; VAAPI/NVENC/QSV untested on Linux |

Windows-only files that Linux does not compile: `DirectMode.cpp`, `SpirvCompiler.cpp`
(runtime DXBC translation; still in the Windows project but no longer called) and
everything under `include/dxil-spirv/`. Everything else is in the CMake source list.

## Open items for the Linux side

The original first-compile items (descriptor bindings, first compile, swap-set handle
convention, bridge SHM names) are resolved; see the test report. Remaining notes:

1. **Sync semaphore.** `HmdDriver::AcquireSyncTexture` (`DirectModePosix.cpp`) imports the
   compositor's sync handle with `vkImportSemaphoreFdKHR`. With an HMD-less run it was
   not exercised against real app frames; if the handle is not an fd semaphore, this is
   where the mismatch shows up.
2. **GPU encoding.** With GPU encoding off, `libx264` encodes the host-visible NV12 from
   the Vulkan compute pass (verified). `h264_vaapi` is a probe candidate but has never
   been seen to open on a test host.
3. **Phone end to end.** Head pose, the SBS image on the phone and the hand path have
   not been run on Linux.

## Do not change

- `driver_cardboardplusplus/include/CardboardWire.h` — locked UDP contract.
- `driver_cardboardplusplus/include/BridgeProtocol.h` layout — mirrored by `protocol.rs`.
- Anything in `cardboardplusplus-android/` — the phone side is platform-neutral.

## Reference

- Windows verification recipe: `scripts/compile-driver.ps1` → `scripts/install-driver.ps1`
  → restart SteamVR → `vrserver.txt` shows `VK-COMPOSE: frame=<n>`, bridge `/preview`
  reports 60 fps and 0 drops.
- `ARCHITECTURE.md` describes the component split and data paths.
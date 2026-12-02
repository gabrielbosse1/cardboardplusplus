# fetch-ffmpeg-deps.ps1: entry point the bridge uses to fetch the driver's FFmpeg runtime.
#
# Thin wrapper over ffmpeg-deps.ps1 (Ensure-FfmpegDeps) so the bridge
# (bridge-core/src/driver_deps.rs) triggers the same fetch the build/install
# scripts use. No args; exit code + stdout are the contract (the bridge
# surfaces both on failure). Throws when the fetch or the version assert fails.
# Output/side effects: FFmpeg DLLs in driver_cardboardplusplus\lib\ffmpeg\bin
#   (downloaded per driver_cardboardplusplus\lib\ffmpeg\deps.json).
# Dependencies: PowerShell, network access.
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes (no download when the pinned DLLs are present).
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
. "$PSScriptRoot\ffmpeg-deps.ps1"
Ensure-FfmpegDeps "$root\driver_cardboardplusplus\lib\ffmpeg"

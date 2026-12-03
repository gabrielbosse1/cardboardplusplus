# compile-bridge.ps1: builds the bridge Cargo workspace.
#
# Inputs: -Release (default debug).
# Output: bridge\target\<debug|release>\cardboard-bridge-svc.exe, the Bridge
#   desktop app. BRIDGE_BUILD_COUNT is baked by bridge-core/build.rs.
# Side effects: Cargo target dir. Fails when cargo fails (exit code check;
#   cargo's stderr progress output is not treated as failure).
# Dependencies: Rust stable toolchain, CMake and a C/C++ compiler.
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes (incremental build).
param([switch]$Release)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$cfg = if ($Release) { "release" } else { "debug" }
Write-Host "Building bridge ($cfg)..." -ForegroundColor Cyan
# Native stderr must not be fatal under Stop (cargo always writes there);
# the exit code below is the real failure signal.
$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
cargo build $(if ($Release) { "--release" }) --manifest-path "$root\bridge\Cargo.toml"
$nativeExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($nativeExit -ne 0) { throw "bridge build failed" }
Write-Host "Bridge built: target\$cfg\cardboard-bridge-svc.exe" -ForegroundColor Green

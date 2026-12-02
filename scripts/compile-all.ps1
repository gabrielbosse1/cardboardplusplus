# compile-all.ps1: full Windows build gate.
#
# Builds the bridge, the driver, the APK, then the Inno Setup installer
# (reusing the just-built bridge via -SkipBridge). Run after touching shared
# contracts. Stops at the first failing step.
#
# Inputs: -Release (release bridge/installer, Release driver; default debug
#   bridge + Debug driver). Output/side effects: those of compile-bridge.ps1,
#   compile-driver.ps1, compile-app.ps1, compile-installer.ps1.
# Dependencies: everything those scripts need (Rust, VS 2022 + MSBuild, JDK 17
#   + Android SDK/NDK, Inno Setup 6).
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes (incremental builds).
param([switch]$Release)
$ErrorActionPreference = "Stop"
Write-Host "=== Building all components ===" -ForegroundColor Yellow
& "$PSScriptRoot\compile-bridge.ps1" -Release:$Release
& "$PSScriptRoot\compile-driver.ps1" -Configuration $(if ($Release) { "Release" } else { "Debug" })
& "$PSScriptRoot\compile-app.ps1"
& "$PSScriptRoot\compile-installer.ps1" -Release:$Release -SkipBridge
Write-Host "`n=== All builds succeeded ===" -ForegroundColor Green

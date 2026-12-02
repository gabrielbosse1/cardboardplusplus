# compile-installer.ps1: builds the Inno Setup web installer (Setup.exe).
#
# Builds the bridge first unless -SkipBridge, then compiles installer\bridge.iss
# with ISCC. The Setup.exe is a small web installer; it downloads
# bridge-files.zip from the GitHub release at install time.
#
# Inputs: -Release (release bridge build), -SkipBridge (reuse the existing
#   build). AppVersion is the Cargo package version from bridge\Cargo.toml (an
#   Inno-required x.y.z field, not the release identity).
# Output: installer\dist\CardboardPlusPlus-Setup-<cargo-version>.exe and
#   installer\dist\iscc.log (release.yml publishes it as CardboardBridge-Setup.exe).
# Dependencies: Inno Setup 6 (Program Files, LOCALAPPDATA or PATH); Rust
#   unless -SkipBridge.
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes (overwrites the output).
param([switch]$Release, [switch]$SkipBridge)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$outDir = Join-Path $root "installer\dist"
if (-not $SkipBridge) {
  & "$PSScriptRoot\compile-bridge.ps1" -Release:$Release
}
$ver = (Select-String -LiteralPath (Join-Path $root "bridge\Cargo.toml") -Pattern '^version = "([^"]+)"' |
  Select-Object -First 1).Matches[0].Groups[1].Value
$iscc = "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"
if (-not (Test-Path -LiteralPath $iscc)) {
  $iscc = Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"
}
if (-not (Test-Path -LiteralPath $iscc)) {
  $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1)
}
if (-not $iscc) { throw "Inno Setup 6 not found -- winget install --id JRSoftware.InnoSetup -e" }
New-Item -ItemType Directory -Path $outDir -Force | Out-Null
# Native stderr must not be fatal under Stop; the exit code below is the
# real failure signal. Capture ISCC output to a file so failures can be
# re-emitted as a job annotation (blob-hosted job logs are not readable
# from every client): file redirection cannot lose native output the way
# pipeline capture can.
$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
$isccLog = Join-Path $outDir "iscc.log"
& $iscc (Join-Path $root "installer\bridge.iss") "/DAppVersion=$ver" "/DOutputDir=$outDir" > $isccLog 2>&1
$nativeExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if (Test-Path -LiteralPath $isccLog) {
  Get-Content -LiteralPath $isccLog | ForEach-Object { Write-Host $_ }
}
if ($nativeExit -ne 0) {
  $logText = ""
  if (Test-Path -LiteralPath $isccLog) {
    $logText = (Get-Content -LiteralPath $isccLog -Raw) -replace "`r`n", "`n"
  }
  if ([string]::IsNullOrWhiteSpace($logText)) { $logText = "(ISCC produced no output)" }
  # Workflow commands end at the first raw newline: encode newlines as %0A
  # so the whole compiler error lands in one annotation.
  $ann = $logText.TrimEnd() -replace "`n", "%0A"
  Write-Host "::error::ISCC failed (exit ${nativeExit}):%0A$ann"
  throw "ISCC failed"
}
Write-Host "Setup built: $outDir\CardboardPlusPlus-Setup-$ver.exe" -ForegroundColor Green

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
# real failure signal. Capture ISCC output so failures surface as a job
# annotation (blob-hosted job logs are not readable from every client).
$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
$isccOutput = @(& $iscc (Join-Path $root "installer\bridge.iss") "/DAppVersion=$ver" "/DOutputDir=$outDir" 2>&1 | ForEach-Object { "$_" })
$nativeExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
$isccOutput | ForEach-Object { Write-Host $_ }
if ($nativeExit -ne 0) {
  $msg = ($isccOutput -join "`n")
  Write-Host "::error::ISCC failed (exit ${nativeExit}):`n$msg"
  throw "ISCC failed"
}
Write-Host "Setup built: $outDir\CardboardPlusPlus-Setup-$ver.exe" -ForegroundColor Green

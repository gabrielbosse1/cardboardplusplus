# check-driver-wiring.ps1: guards required production call sites in the driver.
#
# The pure policy tests (fence-wait and bounds normalization) pass even if a
# later edit deletes the call in the driver, so this greps
# VulkanCompose.cpp/.h and EncodingThread.cpp for the calls and fails the
# build when one disappears. Called by scripts/compile-driver.ps1 and
# .github/workflows/build-driver.yml.
#
# Inputs: none. Output: ok/FAIL lines; exit 1 on a missing call site.
# Side effects: none (read-only). Dependencies: PowerShell.
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$compose = Join-Path $root "driver_cardboardplusplus\src\VulkanCompose.cpp"
$encode = Join-Path $root "driver_cardboardplusplus\src\EncodingThread.cpp"
$header = Join-Path $root "driver_cardboardplusplus\include\VulkanCompose.h"
$bad = @()
function Require([string]$file, [string]$pattern, [int]$min, [string]$what) {
    $text = Get-Content -LiteralPath $file -Raw
    $count = [regex]::Matches($text, $pattern).Count
    if ($count -lt $min) {
        $script:bad += "$what ($count < $min)"
        Write-Host "FAIL $what : found $count, need $min" -ForegroundColor Red
    } else {
        Write-Host "ok   $what ($count)" -ForegroundColor Green
    }
}
Require $compose 'NormalizeBounds\(' 2 'VulkanCompose normalizes both eyes before mapping bounds'
Require $compose 'FenceWaitDisablesCompose\(' 1 'fence wait uses the transient policy'
Require $compose 'm_fencePending' 3 'pending fence is waited out before reset'
Require $header 'bool m_fencePending' 1 'fence state is tracked in the header'
Require $encode 's_composeFailLog' 2 'ComposeSBSGPU failures are rate-limited'
if ($bad.Count) { Write-Host "WIRING CHECK FAILED: $($bad -join '; ')" -ForegroundColor Red; exit 1 }
Write-Host "WIRING CHECK PASSED" -ForegroundColor Green
exit 0

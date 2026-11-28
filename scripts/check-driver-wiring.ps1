# Guard the production call sites behind the two app-transition fixes. The
# pure policy tests pass even if a later edit deletes the call in the driver,
# so this check fails the build when that happens.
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

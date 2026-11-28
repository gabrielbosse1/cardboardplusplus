# Smoke-check a vrserver.txt for the driver failures that show up as a black
# picture or a frozen frame on the phone. Run it after a repro so regressions
# are catchable without watching SteamVR's performance graph.
param([Parameter(Mandatory=$true)][string]$Path,
      [int]$MaxComposeFails = 20,
      [int]$MaxReadbackFails = 10,
      [int]$MaxMutexFails = 5)
$ErrorActionPreference = "Stop"
if (-not (Test-Path $Path)) { throw "Log not found: $Path" }
$lines = Get-Content -LiteralPath $Path
$issues = @()
function Count-Pattern([string]$pattern) {
    @($lines | Where-Object { $_ -match $pattern }).Count
}
function Check-Count([string]$name, [int]$count, [int]$limit) {
    if ($count -gt $limit) {
        $script:issues += "$name = $count (limit $limit)"
        Write-Host "FAIL $name = $count (limit $limit)" -ForegroundColor Red
    } else {
        Write-Host "ok   $name = $count" -ForegroundColor Green
    }
}

Check-Count "ComposeSBSGPU failed" (Count-Pattern 'ComposeSBSGPU failed') $MaxComposeFails
Check-Count "ReadbackToBuffer failed" (Count-Pattern 'ReadbackToBuffer failed') $MaxReadbackFails
Check-Count "Eye copy mutex acquisition failed" (Count-Pattern 'Eye copy mutex acquisition failed') $MaxMutexFails
Check-Count "Vulkan compose disabled/unavailable" (Count-Pattern 'VK-COMPOSE disabled|Vulkan compose unavailable') 0

$deviceErrors = Count-Pattern '0x887a0005|0x887a0006|887a0005|887a0006'
Check-Count "D3D device hung/removed" $deviceErrors 0

$stalls = @($lines | Where-Object { $_ -match '\[STALL\].*took (\d+) ms' } | ForEach-Object {
    [int]([regex]::Match($_, 'took (\d+) ms').Groups[1].Value)
} | Where-Object { $_ -gt 200 })
Check-Count "STALL entries > 200 ms" $stalls.Count 0

if ($issues.Count) {
    Write-Host "LOG CHECK FAILED: $($issues -join '; ')" -ForegroundColor Red
    exit 1
}
Write-Host "LOG CHECK PASSED: $Path" -ForegroundColor Green
exit 0

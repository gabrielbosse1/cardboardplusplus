# compile-driver.ps1: builds the Windows SteamVR driver DLL and runs its unit tests.
#
# Ensures the FFmpeg runtime (ffmpeg-deps.ps1), bakes DriverVersion.h
# (bake-driver-version.ps1), generates the SPIR-V headers (build-spirv.ps1),
# locates MSBuild via vswhere, builds the solution, runs
# check-driver-wiring.ps1, then compiles and runs the standalone driver tests.
#
# Inputs: -Configuration (Release default, or Debug).
# Output: driver_cardboardplusplus\x64\<Configuration>\driver_cardboardplusplus.dll
#   plus test executables (deleted and rebuilt each run).
# Side effects: rewrites DriverVersion.h and the SPIR-V headers; may download
#   the FFmpeg runtime into driver_cardboardplusplus\lib\ffmpeg.
# Dependencies: Visual Studio 2022 (C++ workload, Windows SDK), git (for the
#   version number), network access on first run (FFmpeg, dxc).
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes.
param([string]$Configuration = "Release")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$sln = "$root\driver_cardboardplusplus\driver_cardboardplusplus.sln"
. "$PSScriptRoot\ffmpeg-deps.ps1"
Ensure-FfmpegDeps "$root\driver_cardboardplusplus\lib\ffmpeg"
# Compile the Vulkan SPIR-V headers (compose_vs/ps, nv12_cs) before msbuild;
# the driver sources include them from include/shaders/spirv.
& "$PSScriptRoot\build-spirv.ps1"
& "$PSScriptRoot\bake-driver-version.ps1"
$vsWhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vsWhere)) { throw "vswhere.exe not found - install Visual Studio" }
# Native stderr must not be fatal under Stop (external tools always write
# there); the exit code after each call is the real failure signal.
$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
$LASTEXITCODE = 0
$msbuild = & $vsWhere -latest -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\amd64\MSBuild.exe" | Select-Object -First 1
$vsWhereExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($vsWhereExit -ne 0) { throw "vswhere failed" }
if (-not $msbuild) { throw "MSBuild not found - install the C++ build tools in Visual Studio" }
Write-Host "Building driver ($Configuration|x64)..." -ForegroundColor Cyan
$ErrorActionPreference = "Continue"
$LASTEXITCODE = 0
& $msbuild $sln /p:Configuration=$Configuration /p:Platform=x64 /v:minimal
$nativeExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($nativeExit -ne 0) { throw "driver build failed" }
Write-Host "Driver built: driver_cardboardplusplus\x64\$Configuration\driver_cardboardplusplus.dll" -ForegroundColor Green

Write-Host "Running driver tests..." -ForegroundColor Cyan
$clPath = & $vsWhere -latest -find "VC\Tools\MSVC\**\bin\Hostx64\x64\cl.exe" | Select-Object -First 1
if (-not $clPath) { throw "cl.exe not found - cannot build driver tests" }
$vsRoot = & $vsWhere -latest -property installationPath
$devCmd = Join-Path $vsRoot "Common7\Tools\VsDevCmd.bat"
if (-not (Test-Path $devCmd)) { throw "VsDevCmd.bat not found - cannot build driver tests" }
$testObj = Join-Path $env:TEMP "cbpp_driver_tests"
New-Item -ItemType Directory -Force -Path $testObj | Out-Null
$testExe = Join-Path $testObj "driver_tests.exe"
# Delete the previous binary first: cl exits non-zero on failure, but if the error is
# swallowed anywhere below, running a stale exe would report a green suite that no
# longer matches the source.
if (Test-Path $testExe) { Remove-Item -Force $testExe }
$testCmd = "`"$devCmd`" -arch=x64 >nul && cd /d `"$testObj`" && cl /nologo /EHsc /std:c++14 /I `"$root\driver_cardboardplusplus\include`" /Fe:driver_tests.exe `"$root\driver_cardboardplusplus\tests\test_wire_protocol.cpp`""
$ErrorActionPreference = "Continue"
$LASTEXITCODE = 0
$testBuildLog = cmd /c $testCmd 2>&1
$testCompileExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
$testBuildLog | ForEach-Object { Write-Host $_ }
if ($testCompileExit -ne 0 -or -not (Test-Path $testExe)) {
    throw "driver tests failed to build (cl exit $testCompileExit)"
}
& $testExe
if ($LASTEXITCODE -ne 0) { throw "driver tests failed" }
Write-Host "Driver tests passed" -ForegroundColor Green
# Compose fence-wait policy: a transient GPU stall must drop one frame, not
# disable the pipeline for the rest of the session.
$policyExe = Join-Path $testObj "fence_wait_policy_tests.exe"
if (Test-Path $policyExe) { Remove-Item -Force $policyExe }
$policyCmd = "`"$devCmd`" -arch=x64 >nul && cd /d `"$testObj`" && cl /nologo /EHsc /std:c++17 /I `"$root\driver_cardboardplusplus\include`" /Fe:fence_wait_policy_tests.exe `"$root\driver_cardboardplusplus\tests\fence_wait_policy_test.cpp`""
$ErrorActionPreference = "Continue"
$LASTEXITCODE = 0
$policyBuildLog = cmd /c $policyCmd 2>&1
$policyCompileExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
$policyBuildLog | ForEach-Object { Write-Host $_ }
if ($policyCompileExit -ne 0 -or -not (Test-Path $policyExe)) {
    throw "fence wait policy tests failed to build (cl exit $policyCompileExit)"
}
& $policyExe
if ($LASTEXITCODE -ne 0) { throw "fence wait policy tests failed" }
Write-Host "Fence wait policy tests passed" -ForegroundColor Green
# Inverted texture bounds (Media Player) must normalize instead of clearing black.
$boundsExe = Join-Path $testObj "bounds_normalize_tests.exe"
if (Test-Path $boundsExe) { Remove-Item -Force $boundsExe }
$boundsCmd = "`"$devCmd`" -arch=x64 >nul && cd /d `"$testObj`" && cl /nologo /EHsc /std:c++17 /I `"$root\driver_cardboardplusplus\include`" /Fe:bounds_normalize_tests.exe `"$root\driver_cardboardplusplus\tests\bounds_normalize_test.cpp`""
$ErrorActionPreference = "Continue"
$LASTEXITCODE = 0
$boundsBuildLog = cmd /c $boundsCmd 2>&1
$boundsCompileExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
$boundsBuildLog | ForEach-Object { Write-Host $_ }
if ($boundsCompileExit -ne 0 -or -not (Test-Path $boundsExe)) {
    throw "bounds normalize tests failed to build (cl exit $boundsCompileExit)"
}
& $boundsExe
if ($LASTEXITCODE -ne 0) { throw "bounds normalize tests failed" }
Write-Host "Bounds normalize tests passed" -ForegroundColor Green
& "$PSScriptRoot\check-driver-wiring.ps1"
if ($LASTEXITCODE -ne 0) { throw "driver wiring check failed" }

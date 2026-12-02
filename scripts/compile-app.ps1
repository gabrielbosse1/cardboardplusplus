# compile-app.ps1: builds the debug APK via the Gradle wrapper.
#
# Inputs: none (signing: CBPP_DEBUG_KEYSTORE et al., see build.gradle).
# Output: cardboardplusplus-android\build\outputs\apk\debug\app-debug.apk,
#   consumed by install-app.ps1. versionName/versionCode come from
#   build.gradle (commit count; see AGENTS.md, Version naming).
# Side effects: Gradle build dirs and caches. Fails when Gradle fails (exit
#   code check; Gradle's stderr chatter is not treated as failure).
# Dependencies: JDK 17, Android SDK + NDK (local.properties sdk.dir).
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes (incremental build).
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Write-Host "Building Android app..." -ForegroundColor Cyan
# Native stderr must not be fatal under Stop (Gradle always writes there);
# the exit code below is the real failure signal.
$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
& "$root\gradlew.bat" assembleDebug
$nativeExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($nativeExit -ne 0) { throw "app build failed" }
Write-Host "APK built: cardboardplusplus-android\build\outputs\apk\debug\app-debug.apk" -ForegroundColor Green

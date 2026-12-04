# compile-msi.ps1: builds the offline Windows MSI (WiX v3).
#
# Same payload as the Inno Setup web installer, but embedded.
#
#   ./scripts/compile-msi.ps1            # payload = installer/stage (from
#                                        #   scripts/stage-bridge-files.ps1)
#   ./scripts/compile-msi.ps1 -StageDir <dir>   # explicit payload directory
#   ./scripts/compile-msi.ps1 -Stub      # tiny dummy payload: validates the
#                                        #   .wxs + toolchain on every PR
#
# Inputs: -Stub, -StageDir, -OutDir (default installer/dist).
# Output: installer/dist/CardboardPlusPlus-<cargo-version>-x64.msi. The MSI
#   ProductVersion must be x.y.z, so it is the Cargo package version (a
#   tool-required field, not the release identity).
# Side effects: WiX v3 (candle/light) is used from PATH or the standard install
#   dirs, otherwise downloaded from the official wix3 GitHub release into a
#   temp dir. File/component GUIDs are deterministic (MD5 of the relative
#   path) so rebuilds are stable.
# OS: Windows (PowerShell 5.1+ or 7). Working directory: any; paths resolve from $PSScriptRoot.
# Idempotent: yes.
param(
  [switch]$Stub,
  [string]$StageDir = "",
  [string]$OutDir = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $StageDir) { $StageDir = Join-Path $root "installer\stage" }
if (-not $OutDir) { $OutDir = Join-Path $root "installer\dist" }

# Stage markers + failures surface as CI annotations (job logs are not
# always retrievable through the sandbox's host allowlist).
function Stage([string]$m) { Write-Host "::notice::compile-msi: $m" }
function Fail([string]$m) {
  Write-Host "::error::compile-msi: $m"
  throw $m
}

# --- payload ----------------------------------------------------------------
if ($Stub) {
  $StageDir = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-msi-stub"
  if (Test-Path -LiteralPath $StageDir) { Remove-Item -LiteralPath $StageDir -Recurse -Force }
  New-Item -ItemType Directory -Path (Join-Path $StageDir "models") -Force | Out-Null
  New-Item -ItemType Directory -Path (Join-Path $StageDir "python") -Force | Out-Null
  Set-Content -LiteralPath (Join-Path $StageDir "cardboard-bridge-svc.exe") -Value "stub bridge payload"
  Set-Content -LiteralPath (Join-Path $StageDir "mediapipe_server.py") -Value "# stub sidecar"
  Set-Content -LiteralPath (Join-Path $StageDir "models\hand_landmarker.task") -Value "stub model"
  Set-Content -LiteralPath (Join-Path $StageDir "python\python.exe") -Value "stub python"
}
if (-not (Test-Path -LiteralPath $StageDir)) {
  Fail "payload not found: $StageDir (run scripts/stage-bridge-files.ps1 -Release, or pass -StageDir / -Stub)"
}
$exe = Join-Path $StageDir "cardboard-bridge-svc.exe"
if (-not (Test-Path -LiteralPath $exe)) {
  Fail "payload incomplete: missing $exe"
}
Stage "payload ready: $StageDir"

# --- version ----------------------------------------------------------------
$verRaw = (Select-String -LiteralPath (Join-Path $root "bridge\Cargo.toml") -Pattern '^version = "([^"]+)"' |
  Select-Object -First 1).Matches[0].Groups[1].Value
# ProductVersion must be up to three numeric parts (major.minor.build).
$verParts = ($verRaw -replace '[^0-9.].*$', '') -split '\.'
$ver = (@($verParts[0], $(if ($verParts.Count -gt 1) { $verParts[1] } else { '0' }),
             $(if ($verParts.Count -gt 2) { $verParts[2] } else { '0' })) -join '.')
if ($ver -notmatch '^\d+\.\d+\.\d+$') { $ver = "0.1.0" }
Stage "product version: $ver"

# --- locate WiX v3 (candle / light) -----------------------------------------
function Find-WiX {
  $names = @("candle.exe", "light.exe")
  $dirs = @()
  $pf86 = ${env:ProgramFiles(x86)}
  if ($pf86) { $dirs += (Join-Path $pf86 "WiX Toolset v3.14\bin"), (Join-Path $pf86 "WiX Toolset v3.11\bin") }
  if ($env:ProgramFiles) { $dirs += (Join-Path $env:ProgramFiles "WiX Toolset v3.14\bin"), (Join-Path $env:ProgramFiles "WiX Toolset v3.11\bin") }
  $cmd = Get-Command candle.exe -ErrorAction SilentlyContinue
  if ($cmd) { $dirs += (Split-Path -Parent $cmd.Source) }
  foreach ($d in $dirs) {
    if ($d -and (Test-Path (Join-Path $d "candle.exe")) -and (Test-Path (Join-Path $d "light.exe"))) { return $d }
  }
  return $null
}
$wixBin = Find-WiX
if (-not $wixBin) {
  # Tag/asset verified against https://github.com/wixtoolset/wix3/releases
  # (v3.14.1: tag wix3141rtm, asset wix314-binaries.zip).
  $wixUrl = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
  $wixTmp = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-wix3"
  Write-Host "WiX not found -- downloading $wixUrl" -ForegroundColor Cyan
  if (Test-Path -LiteralPath $wixTmp) { Remove-Item -LiteralPath $wixTmp -Recurse -Force }
  $zip = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-wix3.zip"
  & curl.exe -fSL --retry 3 -o $zip $wixUrl
  if ($LASTEXITCODE -ne 0) { Fail "WiX download failed: $wixUrl" }
  Expand-Archive -LiteralPath $zip -DestinationPath $wixTmp -Force
  Remove-Item -LiteralPath $zip -Force
  # The archive may nest one directory level; find candle.exe either way.
  $candle = Get-ChildItem -LiteralPath $wixTmp -Recurse -Filter candle.exe | Select-Object -First 1
  if (-not $candle) { Fail "downloaded WiX archive has no candle.exe" }
  $wixBin = Split-Path -Parent $candle.FullName
}
$candle = Join-Path $wixBin "candle.exe"
$light = Join-Path $wixBin "light.exe"
Write-Host "WiX: $wixBin" -ForegroundColor Cyan
Stage "wix toolchain: $wixBin"

# --- license -> RTF (WixUI_Minimal reads Binary WixUILicenseRTF) -------------
$licenseText = Get-Content -LiteralPath (Join-Path $root "LICENSE") -Raw
$sbRtf = New-Object System.Text.StringBuilder
[void]$sbRtf.Append("{\rtf1\ansi\deff0{\fonttbl{\f0\fswiss Helvetica;}}\f0\fs20 ")
$lines = $licenseText -split "`r?`n"
for ($li = 0; $li -lt $lines.Count; $li++) {
  foreach ($ch in $lines[$li].ToCharArray()) {
    $code = [int]$ch
    if ($ch -eq '\') { [void]$sbRtf.Append("\\") }
    elseif ($ch -eq '{') { [void]$sbRtf.Append("\{") }
    elseif ($ch -eq '}') { [void]$sbRtf.Append("\}") }
    elseif ($code -lt 128) { [void]$sbRtf.Append($ch) }
    else { [void]$sbRtf.Append("\u$($code)?") }
  }
  if ($li -lt $lines.Count - 1) { [void]$sbRtf.Append("\par ") }
}
[void]$sbRtf.Append("}")
$rtfPath = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-license.rtf"
Set-Content -LiteralPath $rtfPath -Value $sbRtf.ToString() -NoNewline -Encoding ASCII

# --- deterministic WiX ids from relative paths --------------------------------
function Get-WixId([string]$rel, [string]$prefix) {
  $norm = $rel.Replace('\', '/').ToLowerInvariant()
  $md5 = [System.Security.Cryptography.MD5]::Create()
  $hash = $md5.ComputeHash([System.Text.Encoding]::UTF8.GetBytes("cardboardplusplus:$norm"))
  $hex = ($hash | ForEach-Object { $_.ToString("x2") }) -join ''
  return $prefix + $hex.Substring(0, 12)
}
function Get-WixGuid([string]$rel) {
  $norm = $rel.Replace('\', '/').ToLowerInvariant()
  $md5 = [System.Security.Cryptography.MD5]::Create()
  $hash = $md5.ComputeHash([System.Text.Encoding]::UTF8.GetBytes("cardboardplusplus:guid:$norm"))
  return ([guid]::new($hash)).ToString("B").ToUpperInvariant()
}
function Escape-Xml([string]$s) {
  return [System.Security.SecurityElement]::Escape($s)
}

# --- payload.wxs: Directory tree + one-file Components -------------------------
$componentIds = New-Object System.Collections.Generic.List[string]
$sb = New-Object System.Text.StringBuilder
function Add-DirChildren([string]$dirPath) {
  Get-ChildItem -LiteralPath $dirPath -Directory | Sort-Object Name | ForEach-Object {
    $rel = $_.FullName.Substring($stageRootLen)
    $id = Get-WixId $rel "d_"
    [void]$sb.AppendLine("      <Directory Id=`"$id`" Name=`"$(Escape-Xml $_.Name)`">")
    Add-DirChildren $_.FullName
    [void]$sb.AppendLine("      </Directory>")
  }
  Get-ChildItem -LiteralPath $dirPath -File | Sort-Object Name | ForEach-Object {
    $rel = $_.FullName.Substring($stageRootLen)
    $compId = Get-WixId $rel "c_"
    $fileId = Get-WixId $rel "f_"
    $guid = Get-WixGuid $rel
    $componentIds.Add($compId)
    [void]$sb.AppendLine("      <Component Id=`"$compId`" Guid=`"$guid`">")
    [void]$sb.AppendLine("        <File Id=`"$fileId`" Name=`"$(Escape-Xml $_.Name)`" Source=`"$(Escape-Xml $_.FullName)`" KeyPath=`"yes`" />")
    [void]$sb.AppendLine("      </Component>")
  }
}
$stageFull = (Resolve-Path -LiteralPath $StageDir).Path.TrimEnd('\')
$stageRootLen = $stageFull.Length + 1
[void]$sb.AppendLine('<?xml version="1.0" encoding="utf-8"?>')
[void]$sb.AppendLine('<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi">')
[void]$sb.AppendLine('  <Fragment>')
[void]$sb.AppendLine('    <DirectoryRef Id="INSTALLFOLDER">')
Add-DirChildren $stageFull
[void]$sb.AppendLine('    </DirectoryRef>')
[void]$sb.AppendLine('    <ComponentGroup Id="PayloadGroup">')
foreach ($c in $componentIds) { [void]$sb.AppendLine("      <ComponentRef Id=`"$c`" />") }
[void]$sb.AppendLine('    </ComponentGroup>')
[void]$sb.AppendLine('  </Fragment>')
[void]$sb.AppendLine('</Wix>')
$payloadWxs = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-payload.wxs"
Set-Content -LiteralPath $payloadWxs -Value $sb.ToString() -Encoding UTF8
Stage "payload.wxs generated ($($componentIds.Count) components)"

# --- product.wxs ----------------------------------------------------------------
$iconPath = Join-Path $root "bridge\crates\cardboard-bridge\ui\icons\app.ico"
$productWxs = @'
<?xml version="1.0" encoding="utf-8"?>
<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi"
     xmlns:fw="http://schemas.microsoft.com/wix/FirewallExtension">
  <Product Id="*" Name="Cardboard++" Language="1033" Version="__VER__" Manufacturer="Cardboard++" UpgradeCode="{5F2C9A44-6E31-4B7D-9C08-2E1A7B6D4F13}">
    <Package InstallerVersion="500" Compressed="yes" InstallScope="perMachine" Platform="x64"
             Description="Cardboard++ Setup" />
    <!-- Same payload as the Inno Setup web installer, embedded so the MSI
         installs offline. The previous version is removed before the new
         files land; equal versions may republish (AllowSameVersionUpgrades). -->
    <MajorUpgrade Schedule="afterInstallInitialize" AllowSameVersionUpgrades="yes"
                  DowngradeErrorMessage="A newer version of Cardboard++ is already installed." />
    <MediaTemplate EmbedCab="yes" CompressionLevel="high" />
    <Icon Id="AppIcon" SourceFile="__ICON__" />
    <Property Id="ARPPRODUCTICON" Value="AppIcon" />
    <Directory Id="TARGETDIR" Name="SourceDir">
      <Directory Id="ProgramFiles64Folder">
        <Directory Id="INSTALLFOLDER" Name="CardboardPlusPlus" />
      </Directory>
      <Directory Id="ProgramMenuFolder" />
    </Directory>
    <Feature Id="Main" Title="Cardboard++" Level="1">
      <ComponentGroupRef Id="PayloadGroup" />
      <ComponentRef Id="StartMenuShortcut" />
      <ComponentRef Id="FirewallRules" />
    </Feature>
    <!-- WixUI_Minimal shows the license (Binary WixUILicenseRTF) + progress,
         matching the Inno Setup wizard's fixed install dir. -->
    <UIRef Id="WixUI_Minimal" />
    <Binary Id="WixUILicenseRTF" SourceFile="__RTF__" />
  </Product>
  <Fragment>
    <DirectoryRef Id="ProgramMenuFolder">
      <Component Id="StartMenuShortcut" Guid="{A17E4C9D-3B52-4E86-9F01-6D2C8B45E7A0}">
        <Shortcut Id="StartMenuShortcutEntry" Directory="ProgramMenuFolder" Name="Cardboard++"
                  Description="Cardboard++ bridge control plane"
                  Target="[INSTALLFOLDER]cardboard-bridge-svc.exe" Icon="AppIcon" />
        <RemoveFolder Id="RemoveStartMenuFolder" On="uninstall" />
        <!-- ICE38/43/57: Windows Installer classifies ProgramMenuFolder as a
             per-user location even for per-machine installs, so the keypath
             marker must be HKCU. The shortcut itself still lands in the
             all-users Start Menu (ALLUSERS=1); the value only marks the
             component as installed. -->
        <RegistryValue Root="HKCU" Key="SOFTWARE\CardboardPlusPlus" Name="StartMenuShortcut"
                       Type="integer" Value="1" KeyPath="yes" />
      </Component>
    </DirectoryRef>
    <DirectoryRef Id="INSTALLFOLDER">
      <!-- Mirrors the Inno Setup netsh rules; WiX removes them on uninstall.
           FirewallException lives in the WiX Firewall extension (needs
           -ext WixFirewallExtension); Name is required by the v3 schema and
           IgnoreFailure keeps a hardened firewall API from rolling back the
           install (parity with Inno's non-fatal netsh). -->
      <Component Id="FirewallRules" Guid="{B28F5D0E-4C63-4F97-A012-7E3D9C56F8B1}">
        <RegistryValue Root="HKLM" Key="SOFTWARE\CardboardPlusPlus" Name="FirewallRules"
                       Type="integer" Value="1" KeyPath="yes" />
        <fw:FirewallException Id="FwUdp42070" Name="Cardboard++ bridge UDP 42070"
                              Port="42070" Protocol="udp" Scope="any" IgnoreFailure="yes" />
        <fw:FirewallException Id="FwUdp42071" Name="Cardboard++ bridge UDP 42071"
                              Port="42071" Protocol="udp" Scope="any" IgnoreFailure="yes" />
        <fw:FirewallException Id="FwUdp42072" Name="Cardboard++ bridge UDP 42072"
                              Port="42072" Protocol="udp" Scope="any" IgnoreFailure="yes" />
        <fw:FirewallException Id="FwUdp42077" Name="Cardboard++ bridge UDP 42077"
                              Port="42077" Protocol="udp" Scope="any" IgnoreFailure="yes" />
      </Component>
    </DirectoryRef>
  </Fragment>
</Wix>
'@
$productWxs = $productWxs.Replace('__VER__', $ver)
$productWxs = $productWxs.Replace('__ICON__', $iconPath)
$productWxs = $productWxs.Replace('__RTF__', $rtfPath)
$productPath = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-product.wxs"
Set-Content -LiteralPath $productPath -Value $productWxs -Encoding UTF8
Stage "product.wxs generated"

# --- compile + link -------------------------------------------------------------
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$work = Join-Path ([System.IO.Path]::GetTempPath()) "cbpp-msi-build"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Path $work -Force | Out-Null

$nativePref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
Stage "candle (compile)"
$fwExt = Join-Path $wixBin "WixFirewallExtension.dll"
if (-not (Test-Path -LiteralPath $fwExt)) { Fail "WiX Firewall extension missing: $fwExt" }
$candleOut = @()
& $candle -nologo -arch x64 -ext $fwExt -out "$work\\" $productPath $payloadWxs 2>&1 | Tee-Object -Variable candleOut
$candleExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($candleExit -ne 0) {
  $candleOut | Select-Object -First 30 | ForEach-Object { Write-Host "::error::candle: $_" }
  Fail "candle failed (exit $candleExit)"
}

$msiName = "CardboardPlusPlus-$ver-x64.msi"
$msiPath = Join-Path $OutDir $msiName
if (Test-Path -LiteralPath $msiPath) { Remove-Item -LiteralPath $msiPath -Force }
$ErrorActionPreference = "Continue"
Stage "light (link + ICE validation)"
$lightOut = @()
& $light -nologo -ext WixUIExtension -ext $fwExt -cultures:en-us -out $msiPath `
  (Join-Path $work "cbpp-product.wixobj") (Join-Path $work "cbpp-payload.wixobj") 2>&1 | Tee-Object -Variable lightOut
$lightExit = $LASTEXITCODE
$ErrorActionPreference = $nativePref
if ($lightExit -ne 0) {
  $lightOut | Select-Object -First 30 | ForEach-Object { Write-Host "::error::light: $_" }
  Fail "light failed (exit $lightExit)"
}
if (-not (Test-Path -LiteralPath $msiPath)) { Fail "MSI not produced: $msiPath" }

Stage "msi built: $msiPath"
Write-Host "MSI built: $msiPath" -ForegroundColor Green

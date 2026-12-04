<#
.SYNOPSIS
  CI fixture for the Windows phone microphone on a real VB-CABLE install.

.DESCRIPTION
  Used only by the `windows-vbcable` job in .github/workflows/bridge.yml.
  VB-CABLE is VB-Audio Software's product (https://vb-cable.com/,
  donationware); this script downloads VB-Audio's unmodified package from
  their server, verifies it against the pinned SHA-256, reports its
  provenance and signatures, and drives the scenarios the integration tests
  need (install, uninstall, endpoint format changes). It never changes the
  default playback or recording device.

  Actions:
    Fetch      download + verify + expand the pinned package, report contents,
               INF identity and Authenticode status. With VBCABLE_FROM_GUIDE=1
               the package is the file the bridge's in-app guide downloaded
               (path in $env:RUNNER_TEMP\guide-package.txt), still checked
               against the pinned SHA-256, so CI installs exactly that file
    Install    silent install (-i -h) after trusting VB-Audio's publisher
               certificate *on the CI runner only*, then wait for endpoints
    Uninstall  silent uninstall (-u -h), then wait for the endpoints to go
    SetFormat  set the "CABLE Input" shared-mode device format (Rate,
               Channels) the way the Sound control panel stores it, restarting
               the Windows Audio service
    Test       run one #[ignore]d scenario of tests/<Suite>.rs (default
               windows_vbcable) and fail unless exactly one test ran and passed
#>
param(
    [Parameter(Mandatory)][ValidateSet('Fetch', 'Install', 'Uninstall', 'SetFormat', 'Test')][string]$Action,
    [string]$Dir = "$env:RUNNER_TEMP\vbcable",
    [string]$Url = $env:VBCABLE_URL,
    [string]$Sha256 = $env:VBCABLE_SHA256,
    [int]$Rate = 48000,
    [int]$Channels = 2,
    [string]$Name,
    [string]$Expect = 'present',
    [string]$Mix = '',
    [ValidateSet('windows_vbcable', 'windows_vbcable_setup')][string]$Suite = 'windows_vbcable'
)
$GuidePackageFile = Join-Path $env:RUNNER_TEMP 'guide-package.txt'
$ErrorActionPreference = 'Stop'

function Note([string]$title, [string]$msg) {
    $m = $msg -replace "`r?`n", ' | '
    if ($m.Length -gt 3800) { $m = $m.Substring(0, 3800) }
    Write-Output "::notice title=${title}::$m"
}

function Get-CableEndpoints {
    @(Get-PnpDevice -Class AudioEndpoint -ErrorAction SilentlyContinue |
        Where-Object { $_.FriendlyName -like '*(VB-Audio Virtual Cable)' })
}

function Wait-Endpoints([bool]$present, [int]$seconds) {
    $deadline = (Get-Date).AddSeconds($seconds)
    do {
        $eps = @(Get-CableEndpoints | Where-Object { $_.Present })
        $ok = if ($present) { $eps.Count -ge 2 } else { $eps.Count -eq 0 }
        if ($ok) { return $eps }
        Start-Sleep -Seconds 2
    } while ((Get-Date) -lt $deadline)
    $all = (Get-CableEndpoints | ForEach-Object { "$($_.FriendlyName) present=$($_.Present) status=$($_.Status)" }) -join '; '
    throw "VB-CABLE endpoints did not become $(if ($present) { 'present' } else { 'absent' }) within ${seconds}s: $all"
}

function Restart-Audio {
    Restart-Service -Name Audiosrv -Force
    (Get-Service AudioEndpointBuilder, Audiosrv | ForEach-Object { "$($_.Name)=$($_.Status)" }) -join ', '
}

function Invoke-Setup([string[]]$arguments) {
    $setup = Join-Path $Dir 'pkg\VBCABLE_Setup_x64.exe'
    $p = Start-Process -FilePath $setup -ArgumentList $arguments -Wait -PassThru
    return $p.ExitCode
}

try {
switch ($Action) {
    'Fetch' {
        if (-not $Url -or -not $Sha256) { throw 'VBCABLE_URL and VBCABLE_SHA256 must be set' }
        New-Item -ItemType Directory -Force -Path $Dir | Out-Null
        $zip = Join-Path $Dir (Split-Path $Url -Leaf)
        if ($env:VBCABLE_FROM_GUIDE -eq '1') {
            if (-not (Test-Path $GuidePackageFile)) { throw 'VBCABLE_FROM_GUIDE=1 but the guide scenario recorded no downloaded package' }
            $guideZip = (Get-Content $GuidePackageFile -Raw).Trim()
            Copy-Item -LiteralPath $guideZip -Destination $zip -Force
            Note 'VB-CABLE package source' "the file the bridge's in-app guide downloaded and verified: $guideZip"
        } else {
            Invoke-WebRequest -Uri $Url -OutFile $zip -UseBasicParsing
        }
        $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
        $size = (Get-Item $zip).Length
        Note 'VB-CABLE package' "$Url $size bytes sha256 $hash"
        if ($hash -ne $Sha256.ToLower()) {
            Write-Output "::error title=VB-CABLE package::sha256 $hash does not match the pinned $Sha256 (VB-Audio published a new build? re-verify and re-pin)"
            exit 1
        }
        Expand-Archive -Path $zip -DestinationPath (Join-Path $Dir 'pkg') -Force
        $listing = (Get-ChildItem (Join-Path $Dir 'pkg') -Recurse -File | Sort-Object Name | ForEach-Object {
            "$($_.Name) $($_.Length)"
        }) -join ', '
        Write-Output "package contents: $listing"
        $exe = Get-Item (Join-Path $Dir 'pkg\VBCABLE_Setup_x64.exe')
        $v = $exe.VersionInfo
        $sig = Get-AuthenticodeSignature $exe.FullName
        $inf = Join-Path $Dir 'pkg\vbMmeCable64_win10.inf'
        $infLines = (Select-String -Path $inf -Pattern '^\s*(DriverVer|CatalogFile)\s*=|^\s*Provider\s*=\s*"' |
            Select-Object -First 4 | ForEach-Object { $_.Line.Trim() }) -join ' ; '
        Note 'VB-CABLE package' "$($exe.Name) $($v.FileVersion) ($($v.CompanyName)), Authenticode $($sig.Status) by $($sig.SignerCertificate.Subject -replace ',.*$', ''); vbMmeCable64_win10.inf: $infLines; files: $listing"
    }
    'Install' {
        # CI runner only: pre-trust VB-Audio's publisher certificate so the
        # silent setup is not blocked by the "Would you like to install this
        # device software?" prompt. End users see and answer that prompt in
        # VB-Audio's own installer; Cardboard++ never does this on a user PC.
        $cat = Get-ChildItem (Join-Path $Dir 'pkg') -Filter 'vbaudio_cable64_win10.cat' -File | Select-Object -First 1
        if (-not $cat) { $cat = Get-ChildItem (Join-Path $Dir 'pkg') -Filter '*64*.cat' -File | Select-Object -First 1 }
        $signer = (Get-AuthenticodeSignature $cat.FullName).SignerCertificate
        $store = New-Object System.Security.Cryptography.X509Certificates.X509Store('TrustedPublisher', 'LocalMachine')
        $store.Open('ReadWrite'); $store.Add($signer); $store.Close()
        $code = Invoke-Setup @('-i', '-h')
        Start-Sleep -Seconds 5
        $svc = Restart-Audio
        $eps = Wait-Endpoints $true 120
        $epText = ($eps | ForEach-Object { "$($_.FriendlyName) [$($_.InstanceId)] $($_.Status)" }) -join '; '
        $drv = Get-PnpDevice -Class MEDIA -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -eq 'VB-Audio Virtual Cable' }
        $drvText = ($drv | ForEach-Object {
            $props = Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_DriverVersion, DEVPKEY_Device_DriverProvider, DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue
            "$($_.FriendlyName) [$($_.InstanceId)] status=$($_.Status); $(($props | ForEach-Object { "$($_.KeyName)=$($_.Data -join ',')" }) -join '; ')"
        }) -join ' | '
        Note 'VB-CABLE install' "setup -i -h exit $code; catalog signer trusted for the silent install (CI only): $($signer.Subject -replace ',.*$', ''); $svc; adapter: $drvText; endpoints: $epText"
    }
    'Uninstall' {
        $code = Invoke-Setup @('-u', '-h')
        Start-Sleep -Seconds 5
        $svc = Restart-Audio
        $left = @(Get-CableEndpoints | ForEach-Object { "$($_.FriendlyName) present=$($_.Present) status=$($_.Status)" }) -join '; '
        $adapter = @(Get-PnpDevice -Class MEDIA -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -eq 'VB-Audio Virtual Cable' } |
            ForEach-Object { "$($_.InstanceId) present=$($_.Present) status=$($_.Status)" }) -join '; '
        Write-Output "after setup -u -h (exit $code): $svc; endpoints: $left; adapter: $adapter"
        [void](Wait-Endpoints $false 120)
        Note 'VB-CABLE uninstall' "setup -u -h exit $code; endpoints gone without a reboot (adapter now: $adapter)"
    }
    'SetFormat' {
        # Sets the "CABLE Input" shared-mode format as the Sound control
        # panel's Default Format list does (scripts/ci-audio-policy.ps1).
        # The MMDevice ID is the endpoint's PnP instance ID without the
        # SWD\MMDEVAPI\ prefix; "CABLE Input" is the cable's render endpoint
        # that is not the 16-channel line pin.
        $render = @(Get-PnpDevice -Class AudioEndpoint -PresentOnly | Where-Object {
            $_.FriendlyName -like '*(VB-Audio Virtual Cable)' -and $_.InstanceId -like 'SWD\MMDEVAPI\{0.0.0.*' -and $_.FriendlyName -notlike '*16*'
        })
        if ($render.Count -ne 1) { throw "expected one CABLE Input endpoint, found: $(($render | ForEach-Object { "$($_.FriendlyName) $($_.InstanceId)" }) -join '; ')" }
        $id = ($render[0].InstanceId -replace '^SWD\\MMDEVAPI\\', '').ToLower()
        $out = & "$PSScriptRoot\ci-audio-policy.ps1" -Id $id -Rate $Rate -Channels $Channels
        Note 'VB-CABLE format' "CABLE Input: $out"
    }
    'Test' {
        if (-not $Name) { throw '-Name is required' }
        $env:CBPP_VBCABLE_EXPECT = $Expect
        $env:CBPP_VBCABLE_IDS_FILE = Join-Path $env:RUNNER_TEMP 'vbcable-ids.txt'
        $env:CBPP_VBCABLE_SETUP = Join-Path $Dir 'pkg\VBCABLE_Setup_x64.exe'
        $env:CBPP_GUIDE_DATA = Join-Path $env:RUNNER_TEMP 'guide-data'
        $env:CBPP_GUIDE_PACKAGE_FILE = $GuidePackageFile
        if ($Mix) { $env:CBPP_VBCABLE_EXPECT_MIX = $Mix } else { Remove-Item Env:CBPP_VBCABLE_EXPECT_MIX -ErrorAction SilentlyContinue }
        $log = Join-Path $env:RUNNER_TEMP "vbcable-$Name.log"
        $ErrorActionPreference = 'Continue'
        cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge --test $Suite -- `
            --ignored --exact $Name --nocapture --test-threads=1 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath $log
        $status = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        $text = @(Get-Content $log)
        $passed = [bool]($text | Where-Object { $_ -match 'test result: ok\. 1 passed; 0 failed' })
        # Evidence lines the tests print (measurements, device states).
        # Evidence lines the tests print (measurements, device states). The
        # first line of a test's output follows cargo's "test name ... ".
        $evidence = ($text | ForEach-Object { $_ -replace '^test \S+ \.\.\. ', '' } | Where-Object {
            $_ -match '^(endpoint|mix format|CABLE Input mix|defaults|detect|gated|gap rms|stats after|setup|policy|Audiosrv after)' -or $_ -match 'correlation'
        } | Select-Object -First 30) -join ' ; '
        if ($status -ne 0 -or -not $passed) {
            $i = [array]::FindIndex([string[]]$text, [Predicate[string]] { param($l) $l -match 'panicked at' })
            $panic = if ($i -ge 0) { ($text[$i..([math]::Min($i + 6, $text.Count - 1))]) -join ' | ' } else { 'no panic message; last lines: ' + (($text | Select-Object -Last 12) -join ' | ') }
            $m = "exit $status; $panic"
            if ($m.Length -gt 3500) { $m = $m.Substring(0, 3500) }
            Write-Output "::error title=VB-CABLE ${Name}::$m"
            if ($evidence) { Write-Output "::error title=VB-CABLE ${Name} evidence::$($evidence.Substring(0, [math]::Min(3500, $evidence.Length)))" }
            exit 1
        }
        $summary = "passed (expect=$Expect$(if ($Mix) { ", mix=$Mix" })); $evidence"
        Note "VB-CABLE $Name" $summary
    }
}
} catch {
    $m = "$($_.Exception.Message) at $($_.InvocationInfo.PositionMessage)" -replace "`r?`n", ' | '
    if ($m.Length -gt 3000) { $m = $m.Substring(0, 3000) }
    Write-Output "::error title=ci-vbcable ${Action}::$m"
    exit 1
}
exit 0

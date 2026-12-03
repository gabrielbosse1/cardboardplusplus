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
               INF identity and Authenticode status
    Install    silent install (-i -h) after trusting VB-Audio's publisher
               certificate *on the CI runner only*, then wait for endpoints
    Uninstall  silent uninstall (-u -h), then wait for the endpoints to go
    SetFormat  set the "CABLE Input" shared-mode device format (Rate,
               Channels) the way the Sound control panel stores it, restarting
               the Windows Audio service
    Test       run one #[ignore]d scenario of tests/windows_vbcable.rs and
               fail unless exactly one test ran and passed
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
    [string]$Mix = ''
)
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
        Invoke-WebRequest -Uri $Url -OutFile $zip -UseBasicParsing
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
        # The Sound control panel stores the shared-mode device format as
        # PKEY_AudioEngine_DeviceFormat ({f19f064d-082c-4e27-bc73-6882a1bb8e4c},0)
        # under the endpoint's MMDevices key, a VT_BLOB: 8-byte header, then
        # a WAVEFORMATEXTENSIBLE. Only SYSTEM may write there, so the patched
        # blob is written by a one-shot SYSTEM scheduled task while both
        # audio services are stopped, then the services start again.
        $root = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
        $descKey = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'
        $fmtKey = '{f19f064d-082c-4e27-bc73-6882a1bb8e4c},0'
        $candidates = foreach ($k in Get-ChildItem $root) {
            if ((Get-ItemProperty -Path $k.PSPath -ErrorAction SilentlyContinue).DeviceState -ne 1) { continue }
            $p = Get-ItemProperty -Path "$($k.PSPath)\Properties" -ErrorAction SilentlyContinue
            if (-not $p -or $p.$descKey -ne 'CABLE Input') { continue }
            $onCable = $p.PSObject.Properties | Where-Object { $_.Value -is [string] -and $_.Value -eq 'VB-Audio Virtual Cable' }
            if ($onCable) { $k }
        }
        $ep = @($candidates)
        if ($ep.Count -ne 1) {
            $seen = (Get-ChildItem $root | ForEach-Object {
                $p = Get-ItemProperty -Path "$($_.PSPath)\Properties" -ErrorAction SilentlyContinue
                "$($_.PSChildName) state=$((Get-ItemProperty -Path $_.PSPath).DeviceState) desc=$($p.$descKey)"
            }) -join '; '
            throw "expected one active CABLE Input endpoint key, found $($ep.Count): $seen"
        }
        $ep = $ep[0]
        $propsPath = "Registry::$($ep.Name)\Properties"
        $blob = [byte[]](Get-ItemProperty -Path $propsPath).$fmtKey
        if (-not $blob) { throw "no stored device format under $($ep.PSChildName)" }
        $before = ($blob | ForEach-Object { $_.ToString('x2') }) -join ''
        $off = 8
        if ($blob.Length -lt $off + 40 -or [BitConverter]::ToUInt16($blob, $off) -ne 0xFFFE) { throw "unexpected PKEY_AudioEngine_DeviceFormat layout: $before" }
        $bits = [BitConverter]::ToUInt16($blob, $off + 14)
        $align = [uint16]($Channels * $bits / 8)
        $mask = if ($Channels -eq 1) { 4 } else { 3 }
        [BitConverter]::GetBytes([uint16]$Channels).CopyTo($blob, $off + 2)
        [BitConverter]::GetBytes([uint32]$Rate).CopyTo($blob, $off + 4)
        [BitConverter]::GetBytes([uint32]($Rate * $align)).CopyTo($blob, $off + 8)
        [BitConverter]::GetBytes($align).CopyTo($blob, $off + 12)
        [BitConverter]::GetBytes([uint32]$mask).CopyTo($blob, $off + 20)
        $hex = ($blob | ForEach-Object { $_.ToString('x2') }) -join ''
        $done = Join-Path $env:RUNNER_TEMP 'vbcable-format.done'
        $bin = Join-Path $env:RUNNER_TEMP 'vbcable-format.bin'
        Remove-Item $done -ErrorAction SilentlyContinue
        [IO.File]::WriteAllBytes($bin, $blob)
        $job = Join-Path $env:RUNNER_TEMP 'vbcable-format.ps1'
        @"
`$ErrorActionPreference = 'Stop'
try {
  `$bytes = [IO.File]::ReadAllBytes('$bin')
  Set-ItemProperty -Path '$propsPath' -Name '$fmtKey' -Value `$bytes -Type Binary
  'ok' | Set-Content '$done'
} catch { "error: `$(`$_.Exception.Message)" | Set-Content '$done' }
"@ | Set-Content -Path $job -Encoding UTF8
        Stop-Service -Name Audiosrv -Force
        Stop-Service -Name AudioEndpointBuilder -Force
        schtasks /create /tn cbpp-vbcable-format /ru SYSTEM /sc once /st 00:00 /f /tr "powershell -NoProfile -ExecutionPolicy Bypass -File `"$job`"" | Out-Null
        schtasks /run /tn cbpp-vbcable-format | Out-Null
        $deadline = (Get-Date).AddSeconds(60)
        while (-not (Test-Path $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        schtasks /delete /tn cbpp-vbcable-format /f | Out-Null
        Start-Service -Name AudioEndpointBuilder
        Start-Service -Name Audiosrv
        $result = if (Test-Path $done) { (Get-Content $done -Raw).Trim() } else { 'timeout' }
        Start-Sleep -Seconds 3
        $after = ([byte[]](Get-ItemProperty -Path $propsPath).$fmtKey | ForEach-Object { $_.ToString('x2') }) -join ''
        if ($result -ne 'ok' -or $after -ne $hex) {
            throw "device format not stored ($result); before $before, wanted $hex, now $after"
        }
        Note 'VB-CABLE format' "CABLE Input ($($ep.PSChildName)) set to $Rate Hz x$Channels ($bits-bit container); stored format $after"
    }
    'Test' {
        if (-not $Name) { throw '-Name is required' }
        $env:CBPP_VBCABLE_EXPECT = $Expect
        $env:CBPP_VBCABLE_IDS_FILE = Join-Path $env:RUNNER_TEMP 'vbcable-ids.txt'
        if ($Mix) { $env:CBPP_VBCABLE_EXPECT_MIX = $Mix } else { Remove-Item Env:CBPP_VBCABLE_EXPECT_MIX -ErrorAction SilentlyContinue }
        $log = Join-Path $env:RUNNER_TEMP "vbcable-$Name.log"
        $ErrorActionPreference = 'Continue'
        cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge --test windows_vbcable -- `
            --ignored --exact $Name --nocapture --test-threads=1 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath $log
        $status = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        $text = @(Get-Content $log)
        $passed = [bool]($text | Where-Object { $_ -match 'test result: ok\. 1 passed; 0 failed' })
        # Evidence lines the tests print (measurements, device states).
        $evidence = ($text | Where-Object {
            $_ -match '^(endpoint|endpoints after|mix format|CABLE Input mix|defaults|detect|gated|gap rms|stats after|Enable-PnpDevice|Disable-PnpDevice|Audiosrv after)' -or $_ -match 'correlation'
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

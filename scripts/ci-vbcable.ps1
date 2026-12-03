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

switch ($Action) {
    'Fetch' {
        if (-not $Url -or -not $Sha256) { throw 'VBCABLE_URL and VBCABLE_SHA256 must be set' }
        New-Item -ItemType Directory -Force -Path $Dir | Out-Null
        $zip = Join-Path $Dir (Split-Path $Url -Leaf)
        Invoke-WebRequest -Uri $Url -OutFile $zip -UseBasicParsing
        $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
        $size = (Get-Item $zip).Length
        Note 'VB-CABLE package' "$Url $size bytes sha256 $hash"
        if ($Sha256 -eq 'unpinned') {
            Write-Output "::warning title=VB-CABLE package::no pinned sha256 yet; the provenance step fails this job until VBCABLE_SHA256 is set to the value above"
        } elseif ($hash -ne $Sha256.ToLower()) {
            Write-Output "::error title=VB-CABLE package::sha256 $hash does not match the pinned $Sha256 (VB-Audio published a new build? re-verify and re-pin)"
            exit 1
        }
        Expand-Archive -Path $zip -DestinationPath (Join-Path $Dir 'pkg') -Force
        $listing = (Get-ChildItem (Join-Path $Dir 'pkg') -Recurse -File | Sort-Object Name | ForEach-Object {
            "$($_.Name) $($_.Length)"
        }) -join ', '
        Note 'VB-CABLE package contents' $listing
        foreach ($exe in Get-ChildItem (Join-Path $Dir 'pkg') -Filter *.exe -File) {
            $v = $exe.VersionInfo
            $sig = Get-AuthenticodeSignature $exe.FullName
            Note 'VB-CABLE setup' "$($exe.Name): product=$($v.ProductName) version=$($v.FileVersion) company=$($v.CompanyName); signature=$($sig.Status) signer=$($sig.SignerCertificate.Subject)"
        }
        foreach ($inf in Get-ChildItem (Join-Path $Dir 'pkg') -Filter *.inf -File) {
            $lines = Select-String -Path $inf.FullName -Pattern '^\s*(DriverVer|Provider|CatalogFile|Class)\s*=|ROOT\\|VBAudio' |
                Select-Object -First 8 | ForEach-Object { $_.Line.Trim() }
            Note "VB-CABLE INF $($inf.Name)" ($lines -join ' ; ')
        }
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
        Note 'VB-CABLE install' "trusted publisher (CI only): $($signer.Subject) thumbprint $($signer.Thumbprint)"
        $code = Invoke-Setup @('-i', '-h')
        Note 'VB-CABLE install' "VBCABLE_Setup_x64.exe -i -h exit code $code"
        Start-Sleep -Seconds 5
        Note 'VB-CABLE install' "audio services: $(Restart-Audio)"
        $eps = Wait-Endpoints $true 120
        Note 'VB-CABLE install' (($eps | ForEach-Object { "$($_.FriendlyName) [$($_.InstanceId)] $($_.Status)" }) -join '; ')
        $drv = Get-PnpDevice -Class MEDIA -ErrorAction SilentlyContinue | Where-Object { $_.FriendlyName -eq 'VB-Audio Virtual Cable' }
        foreach ($d in $drv) {
            $props = Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName DEVPKEY_Device_DriverVersion, DEVPKEY_Device_DriverProvider, DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue
            Note 'VB-CABLE install' "adapter $($d.FriendlyName) [$($d.InstanceId)] status=$($d.Status); $(($props | ForEach-Object { "$($_.KeyName)=$($_.Data -join ',')" }) -join '; ')"
        }
    }
    'Uninstall' {
        $code = Invoke-Setup @('-u', '-h')
        Note 'VB-CABLE uninstall' "VBCABLE_Setup_x64.exe -u -h exit code $code"
        Start-Sleep -Seconds 5
        Note 'VB-CABLE uninstall' "audio services: $(Restart-Audio)"
        try {
            [void](Wait-Endpoints $false 120)
            Note 'VB-CABLE uninstall' 'endpoints gone without a reboot'
        } catch {
            Write-Output "::error title=VB-CABLE uninstall::$($_.Exception.Message)"
            exit 1
        }
    }
    'SetFormat' {
        # The Sound control panel stores the shared-mode device format as
        # PKEY_AudioEngine_DeviceFormat under the endpoint's MMDevices key,
        # which only the audio service / SYSTEM may write. Patch the stored
        # WAVEFORMATEXTENSIBLE (rate, channels, mask) with the service
        # stopped, as SYSTEM via a one-shot scheduled task.
        $root = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
        $descKey = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'
        $adapterKey = '{026e516e-b814-414b-83cd-856d6fef4822},2'
        $fmtKey = '{f19f064d-082c-4e27-bc73-6882a1bb8e4c},0'
        $ep = Get-ChildItem $root | Where-Object {
            $p = Get-ItemProperty -Path "$($_.PSPath)\Properties" -ErrorAction SilentlyContinue
            $p -and $p.$descKey -eq 'CABLE Input' -and $p.$adapterKey -eq 'VB-Audio Virtual Cable'
        } | Where-Object { (Get-ItemProperty -Path $_.PSPath).DeviceState -eq 1 } | Select-Object -First 1
        if (-not $ep) { throw 'no active CABLE Input endpoint key under MMDevices' }
        $blob = [byte[]](Get-ItemProperty -Path "Registry::$($ep.Name)\Properties").$fmtKey
        Note 'VB-CABLE format' "stored device format before: $(($blob | ForEach-Object { $_.ToString('x2') }) -join '')"
        $off = 8
        if ($blob.Length -lt $off + 40 -or [BitConverter]::ToUInt16($blob, $off) -ne 0xFFFE) { throw 'unexpected PKEY_AudioEngine_DeviceFormat layout' }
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
  Set-ItemProperty -Path 'Registry::$($ep.Name)\Properties' -Name '$fmtKey' -Value `$bytes -Type Binary
  'ok' | Set-Content '$done'
} catch { "error: `$(`$_.Exception.Message)" | Set-Content '$done' }
"@ | Set-Content -Path $job -Encoding UTF8
        Stop-Service -Name Audiosrv -Force
        schtasks /create /tn cbpp-vbcable-format /ru SYSTEM /sc once /st 00:00 /f /tr "powershell -NoProfile -ExecutionPolicy Bypass -File `"$job`"" | Out-Null
        schtasks /run /tn cbpp-vbcable-format | Out-Null
        $deadline = (Get-Date).AddSeconds(60)
        while (-not (Test-Path $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        schtasks /delete /tn cbpp-vbcable-format /f | Out-Null
        Start-Service -Name Audiosrv
        $result = if (Test-Path $done) { (Get-Content $done -Raw).Trim() } else { 'timeout' }
        $after = [byte[]](Get-ItemProperty -Path "Registry::$($ep.Name)\Properties").$fmtKey
        $afterHex = ($after | ForEach-Object { $_.ToString('x2') }) -join ''
        Note 'VB-CABLE format' "requested $Rate Hz x$Channels on $($ep.PSChildName): $result; stored after: $afterHex"
        if ($result -ne 'ok' -or $afterHex -ne $hex) { Write-Output '::error title=VB-CABLE format::device format was not stored'; exit 1 }
    }
    'Test' {
        if (-not $Name) { throw '-Name is required' }
        $env:CBPP_VBCABLE_EXPECT = $Expect
        $env:CBPP_VBCABLE_IDS_FILE = Join-Path $env:RUNNER_TEMP 'vbcable-ids.txt'
        if ($Mix) { $env:CBPP_VBCABLE_EXPECT_MIX = $Mix } else { Remove-Item Env:CBPP_VBCABLE_EXPECT_MIX -ErrorAction SilentlyContinue }
        $log = Join-Path $env:RUNNER_TEMP "vbcable-$Name.log"
        $ErrorActionPreference = 'Continue'
        cargo test --locked --manifest-path bridge/Cargo.toml -p cardboard-bridge --test windows_vbcable -- `
            --ignored --exact $Name --nocapture --test-threads=1 2>&1 | Tee-Object -FilePath $log
        $status = $LASTEXITCODE
        $text = Get-Content $log
        $evidence = $text | Where-Object { $_ -match '^(endpoint |mix format|CABLE Input mix|defaults |detect|gated |gap rms|stats after|Enable-PnpDevice|Disable-PnpDevice|Audiosrv after)|correlation' } |
            Select-Object -First 40
        $chunk = ''
        $chunks = @()
        foreach ($line in $evidence) {
            if (($chunk.Length + $line.Length) -gt 3500) { $chunks += $chunk; $chunk = '' }
            $chunk += "$line ; "
        }
        if ($chunk) { $chunks += $chunk }
        $chunks | Select-Object -First 8 | ForEach-Object { Note "VB-CABLE $Name" $_ }
        $passed = [bool]($text | Where-Object { $_ -match 'test result: ok\. 1 passed; 0 failed' })
        if ($status -ne 0 -or -not $passed) {
            $text | Select-String -Pattern 'panicked at|assertion|error\[E|^error:|test result' | Select-Object -First 8 |
                ForEach-Object { $m = "$_".Trim(); if ($m.Length -gt 600) { $m = $m.Substring(0, 600) }; Write-Output "::error title=VB-CABLE ${Name}::$m" }
            exit 1
        }
        Note "VB-CABLE $Name" "passed (expect=$Expect$(if ($Mix) { ", mix=$Mix" }))"
    }
}
exit 0

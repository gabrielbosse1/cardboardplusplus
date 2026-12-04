<#
.SYNOPSIS
  Reports the real signature status of driver packages as CI annotations.
  Used by the windows-vbcable job for VB-Audio's VB-CABLE package.

.DESCRIPTION
  For each .sys and .cat under the given directories: Authenticode status,
  signer and issuer, the root of the chain, whether the chain contains the
  Microsoft "Windows Hardware Compatibility Publisher" (attestation/WHQL
  signing, the only kind a stock Windows 10/11 machine loads with Secure Boot
  and without test mode), and `signtool verify /kp` (kernel-mode policy).
  Informational: never fails because a package is unsigned.

.PARAMETER Label
  Annotation title prefix.

.PARAMETER Path
  Directories to scan.

.PARAMETER Include
  File patterns to report (default: every .sys and .cat).
#>
param(
    [Parameter(Mandatory)][string]$Label,
    [Parameter(Mandatory)][string[]]$Path,
    [string[]]$Include = @('*.sys', '*.cat')
)
$ErrorActionPreference = 'Continue'

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1

function Note([string]$msg) {
    $m = $msg -replace "`r?`n", ' | '
    if ($m.Length -gt 900) { $m = $m.Substring(0, 900) }
    Write-Output "::notice title=${Label}::$m"
}

$files = foreach ($p in $Path) { Get-ChildItem -Path $p -Recurse -Include $Include -File -ErrorAction SilentlyContinue }
if (-not $files) { Write-Output "::error::${Label}: no .sys/.cat files under $($Path -join ', ')"; exit 1 }

foreach ($f in $files) {
    $sig = Get-AuthenticodeSignature -FilePath $f.FullName
    $summary = "$($f.Name): status=$($sig.Status)"
    if ($sig.SignerCertificate) {
        $c = $sig.SignerCertificate
        $chain = New-Object System.Security.Cryptography.X509Certificates.X509Chain
        $chain.ChainPolicy.RevocationMode = 'NoCheck'
        [void]$chain.Build($c)
        $names = $chain.ChainElements | ForEach-Object { $_.Certificate.Subject }
        $root = ($names | Select-Object -Last 1)
        $whcp = [bool]($names | Where-Object { $_ -match 'Windows Hardware Compatibility Publisher|Windows Hardware Driver' })
        $summary += "; signer=$($c.Subject); issuer=$($c.Issuer); valid $($c.NotBefore.ToString('yyyy-MM-dd'))..$($c.NotAfter.ToString('yyyy-MM-dd')); root=$root; microsoft-hardware-signed=$whcp"
        if ($sig.TimeStamperCertificate) { $summary += "; timestamp by $($sig.TimeStamperCertificate.Subject)" }
    }
    Note $summary
    if ($signtool -and $f.Extension -eq '.sys') {
        $out = & $signtool.FullName verify /kp /v $f.FullName 2>&1 | Out-String
        $verdict = if ($LASTEXITCODE -eq 0) { 'passes' } else { "fails (exit $LASTEXITCODE)" }
        $why = ($out -split "`r?`n" | Where-Object { $_ -match 'SignTool Error|Successfully verified|Number of errors|Issued to' } | Select-Object -First 6) -join ' / '
        Note "$($f.Name): signtool verify /kp (kernel policy) $verdict -- $why"
        # The catalog that covers this .sys: the CatalogFile of the INF that
        # installs it, else the .cat with the same base name.
        $catName = $null
        foreach ($inf in Get-ChildItem -Path $f.DirectoryName -Filter *.inf -File) {
            $text = Get-Content -Raw $inf.FullName
            if ($text -match [regex]::Escape($f.Name) -and $text -match '(?im)^\s*CatalogFile(?:\.\w+)?\s*=\s*([^\s;]+)') { $catName = $Matches[1]; break }
        }
        if (-not $catName) { $catName = "$($f.BaseName).cat" }
        $cat = Get-ChildItem -Path $f.DirectoryName -Filter $catName -File | Select-Object -First 1
        if ($cat) {
            $out = & $signtool.FullName verify /kp /c $cat.FullName $f.FullName 2>&1 | Out-String
            $verdict = if ($LASTEXITCODE -eq 0) { 'passes' } else { "fails (exit $LASTEXITCODE)" }
            $why = ($out -split "`r?`n" | Where-Object { $_ -match 'SignTool Error|Successfully verified|Number of errors' } | Select-Object -First 4) -join ' / '
            Note "$($f.Name): signtool verify /kp via catalog $($cat.Name) $verdict -- $why"
        }
    }
}
exit 0

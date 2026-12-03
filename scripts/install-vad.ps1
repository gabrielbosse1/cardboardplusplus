<#
.SYNOPSIS
  Installs the Cardboard++ phone microphone driver (CbppPhoneMic) and creates
  its root-enumerated device. Run elevated.

.DESCRIPTION
  The package (padmic.sys/.inf/.cat) comes from third_party\acxmic\build.cmd or
  the `cbpp-phone-mic-driver-unsigned` CI artifact. Windows only loads it once
  it is signed: test-signed (sign-test.cmd + test signing mode) on development
  machines, attestation-signed for distribution. See docs/AUDIO.md.

.PARAMETER PackageDir
  Directory containing padmic.inf (default: third_party\acxmic\out).

.PARAMETER Uninstall
  Removes the device and the driver package instead.
#>
param(
    [string]$PackageDir = (Join-Path $PSScriptRoot '..\third_party\acxmic\out'),
    [switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
$HardwareId = 'ROOT\CbppPhoneMic'
$MediaClass = [Guid]'4d36e96c-e325-11ce-bfc1-08002be10318'

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this script from an elevated PowerShell.'
}

function Get-PhoneMicDevices {
    Get-PnpDevice -Class MEDIA -ErrorAction SilentlyContinue |
        Where-Object { (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName 'DEVPKEY_Device_HardwareIds' -ErrorAction SilentlyContinue).Data -contains $HardwareId }
}

if ($Uninstall) {
    foreach ($dev in Get-PhoneMicDevices) {
        Write-Host "Removing device $($dev.InstanceId)"
        & pnputil.exe /remove-device "$($dev.InstanceId)" | Out-Host
    }
    $published = & pnputil.exe /enum-drivers | Select-String -Context 1,0 'padmic.inf'
    foreach ($m in $published) {
        $oem = ($m.Context.PreContext[0] -split ':')[-1].Trim()
        if ($oem -like 'oem*.inf') {
            Write-Host "Deleting driver package $oem"
            & pnputil.exe /delete-driver $oem /uninstall /force | Out-Host
        }
    }
    return
}

$inf = Resolve-Path (Join-Path $PackageDir 'padmic.inf')
foreach ($f in 'padmic.sys', 'padmic.cat') {
    if (-not (Test-Path (Join-Path $PackageDir $f))) { throw "Missing $f in $PackageDir" }
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CbppDevInstall {
    [StructLayout(LayoutKind.Sequential)]
    public struct SP_DEVINFO_DATA { public int cbSize; public Guid ClassGuid; public int DevInst; public IntPtr Reserved; }
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid classGuid, IntPtr hwnd);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfoW(IntPtr set, string name, ref Guid classGuid, string desc, IntPtr hwnd, int flags, ref SP_DEVINFO_DATA data);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryPropertyW(IntPtr set, ref SP_DEVINFO_DATA data, int property, byte[] buffer, int size);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiCallClassInstaller(int function, IntPtr set, ref SP_DEVINFO_DATA data);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevicesW(IntPtr hwnd, string hardwareId, string infPath, int flags, out bool reboot);

    const int DICD_GENERATE_ID = 1, SPDRP_HARDWAREID = 1, DIF_REGISTERDEVICE = 0x19, INSTALLFLAG_FORCE = 1;

    public static void CreateRootDevice(string hardwareId, Guid classGuid) {
        IntPtr set = SetupDiCreateDeviceInfoList(ref classGuid, IntPtr.Zero);
        if (set == new IntPtr(-1)) throw new System.ComponentModel.Win32Exception();
        try {
            var data = new SP_DEVINFO_DATA { cbSize = Marshal.SizeOf(typeof(SP_DEVINFO_DATA)) };
            if (!SetupDiCreateDeviceInfoW(set, "MEDIA", ref classGuid, null, IntPtr.Zero, DICD_GENERATE_ID, ref data))
                throw new System.ComponentModel.Win32Exception();
            byte[] ids = System.Text.Encoding.Unicode.GetBytes(hardwareId + "\0\0");
            if (!SetupDiSetDeviceRegistryPropertyW(set, ref data, SPDRP_HARDWAREID, ids, ids.Length))
                throw new System.ComponentModel.Win32Exception();
            if (!SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, ref data))
                throw new System.ComponentModel.Win32Exception();
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }

    public static bool InstallDriver(string hardwareId, string infPath) {
        bool reboot;
        if (!UpdateDriverForPlugAndPlayDevicesW(IntPtr.Zero, hardwareId, infPath, INSTALLFLAG_FORCE, out reboot))
            throw new System.ComponentModel.Win32Exception();
        return reboot;
    }
}
'@

if (-not (Get-PhoneMicDevices)) {
    Write-Host "Creating device $HardwareId"
    [CbppDevInstall]::CreateRootDevice($HardwareId, $MediaClass)
}
Write-Host "Installing $inf"
try {
    $reboot = [CbppDevInstall]::InstallDriver($HardwareId, $inf.Path)
} catch {
    Write-Warning "Driver installation failed: $($_.Exception.Message)"
    Write-Warning 'An unsigned or test-signed package needs test signing mode (bcdedit /set testsigning on) and the test certificate (third_party\acxmic\import-test-cert.cmd).'
    exit 1
}
if ($reboot) { Write-Host 'Windows requests a restart to finish the installation.' }
Write-Host 'Cardboard++ phone microphone installed.'

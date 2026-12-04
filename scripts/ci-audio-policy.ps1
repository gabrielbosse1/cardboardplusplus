<#
.SYNOPSIS
  CI fixture: change an audio endpoint the way the Windows Sound control
  panel does (disable/enable it, or set its shared-mode format).

.DESCRIPTION
  Used only by the windows-vbcable CI job and tests/windows_vbcable.rs to
  create the conditions a user can create by hand in the Sound control
  panel: "Disable" / "Enable" on a device, and Properties -> Advanced ->
  Default Format. The control panel does this through the audio service's
  policy-config COM interface (IPolicyConfig, undocumented but stable since
  Windows 7); Cardboard++ itself never uses it, never changes formats or
  visibility on a user's machine, and never sets default devices.

.PARAMETER Id
  MMDevice endpoint ID, e.g. {0.0.0.00000000}.{guid}.

.PARAMETER Visible
  1 = enable the endpoint, 0 = disable it.

.PARAMETER Rate / Channels
  New shared-mode format (24-bit PCM device format, as VB-CABLE stores it,
  and a 32-bit float mix format).
#>
param(
    [Parameter(Mandatory)][string]$Id,
    [int]$Visible = -1,
    [int]$Rate = 0,
    [int]$Channels = 0
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

[ComImport, Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPolicyConfig {
    [PreserveSig] int GetMixFormat([MarshalAs(UnmanagedType.LPWStr)] string id, out IntPtr format);
    [PreserveSig] int GetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id, int useDefault, out IntPtr format);
    [PreserveSig] int ResetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id);
    [PreserveSig] int SetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr endpointFormat, IntPtr mixFormat);
    [PreserveSig] int GetProcessingPeriod([MarshalAs(UnmanagedType.LPWStr)] string id, int useDefault, out long defaultPeriod, out long minimumPeriod);
    [PreserveSig] int SetProcessingPeriod([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr period);
    [PreserveSig] int GetShareMode([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr mode);
    [PreserveSig] int SetShareMode([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr mode);
    [PreserveSig] int GetPropertyValue([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr key, IntPtr value);
    [PreserveSig] int SetPropertyValue([MarshalAs(UnmanagedType.LPWStr)] string id, IntPtr key, IntPtr value);
    [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
    [PreserveSig] int SetEndpointVisibility([MarshalAs(UnmanagedType.LPWStr)] string id, int visible);
}

[ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")]
class CPolicyConfigClient { }

public static class CbppAudioPolicy {
    static IPolicyConfig Policy() { return (IPolicyConfig)new CPolicyConfigClient(); }

    public static void SetVisibility(string id, bool visible) {
        int hr = Policy().SetEndpointVisibility(id, visible ? 1 : 0);
        if (hr != 0) Marshal.ThrowExceptionForHR(hr);
    }

    // WAVEFORMATEXTENSIBLE: 18-byte WAVEFORMATEX + 22-byte extension.
    static IntPtr Extensible(int rate, int channels, int bits, int validBits, bool isFloat) {
        byte[] b = new byte[40];
        int align = channels * bits / 8;
        BitConverter.GetBytes((ushort)0xFFFE).CopyTo(b, 0);
        BitConverter.GetBytes((ushort)channels).CopyTo(b, 2);
        BitConverter.GetBytes((uint)rate).CopyTo(b, 4);
        BitConverter.GetBytes((uint)(rate * align)).CopyTo(b, 8);
        BitConverter.GetBytes((ushort)align).CopyTo(b, 12);
        BitConverter.GetBytes((ushort)bits).CopyTo(b, 14);
        BitConverter.GetBytes((ushort)22).CopyTo(b, 16);
        BitConverter.GetBytes((ushort)validBits).CopyTo(b, 18);
        BitConverter.GetBytes((uint)(channels == 1 ? 0x4 : 0x3)).CopyTo(b, 20);
        Guid sub = isFloat ? new Guid("00000003-0000-0010-8000-00aa00389b71") : new Guid("00000001-0000-0010-8000-00aa00389b71");
        sub.ToByteArray().CopyTo(b, 24);
        IntPtr p = Marshal.AllocCoTaskMem(40);
        Marshal.Copy(b, 0, p, 40);
        return p;
    }

    public static string Describe(IntPtr f) {
        if (f == IntPtr.Zero) return "(none)";
        return string.Format("{0} Hz x{1} {2}-bit tag 0x{3:x4}",
            Marshal.ReadInt32(f, 4), Marshal.ReadInt16(f, 2), Marshal.ReadInt16(f, 14), (ushort)Marshal.ReadInt16(f, 0));
    }

    public static string DeviceFormat(string id) {
        IntPtr f;
        int hr = Policy().GetDeviceFormat(id, 0, out f);
        if (hr != 0) return string.Format("GetDeviceFormat 0x{0:x8}", hr);
        string s = Describe(f);
        Marshal.FreeCoTaskMem(f);
        return s;
    }

    public static string MixFormat(string id) {
        IntPtr f;
        int hr = Policy().GetMixFormat(id, out f);
        if (hr != 0) return string.Format("GetMixFormat 0x{0:x8}", hr);
        string s = Describe(f);
        Marshal.FreeCoTaskMem(f);
        return s;
    }

    public static void SetFormat(string id, int rate, int channels) {
        IntPtr device = Extensible(rate, channels, 24, 24, false);
        IntPtr mix = Extensible(rate, channels, 32, 32, true);
        try {
            int hr = Policy().SetDeviceFormat(id, device, mix);
            // Some engine versions want the device format for both.
            if (hr != 0) hr = Policy().SetDeviceFormat(id, device, device);
            if (hr != 0) throw new Exception(string.Format("SetDeviceFormat({0}, {1} Hz x{2}) failed 0x{3:x8}; device format now {4}, mix format {5}",
                id, rate, channels, hr, DeviceFormat(id), MixFormat(id)));
        } finally {
            Marshal.FreeCoTaskMem(device);
            Marshal.FreeCoTaskMem(mix);
        }
    }
}
'@

if ($Visible -ge 0) {
    [CbppAudioPolicy]::SetVisibility($Id, $Visible -eq 1)
    Write-Output "endpoint $Id visible=$Visible"
}
if ($Rate -gt 0 -and $Channels -gt 0) {
    $before = [CbppAudioPolicy]::MixFormat($Id)
    [CbppAudioPolicy]::SetFormat($Id, $Rate, $Channels)
    Write-Output "endpoint $Id mix format $before -> $([CbppAudioPolicy]::MixFormat($Id))"
}

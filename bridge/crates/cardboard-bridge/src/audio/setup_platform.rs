//! Platform pieces of the VB-CABLE setup flow: HTTPS transport (WinHTTP,
//! redirects disabled), Authenticode signer check (WinVerifyTrust), the
//! Explorer shell actions, the Downloads folder, the boot-time estimate and
//! endpoint detection. Other platforms get inert stand-ins: they never need
//! VB-CABLE (Linux has its own userspace virtual microphone).
use crate::audio::vbcable_setup::{Detection, Shell};
use std::path::{Path, PathBuf};

/// True where the phone microphone depends on VB-CABLE.
pub const NEEDS_CABLE: bool = cfg!(target_os = "windows");

/// Unix time at which this OS session booted (wall clock minus uptime).
pub fn boot_time() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        let uptime = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } / 1000;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(now.saturating_sub(uptime))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// `<Downloads>\Cardboard++`: a folder the user can find in Explorer.
pub fn downloads_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Downloads, KF_FLAG_DEFAULT};
        unsafe {
            if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, windows::Win32::Foundation::HANDLE::default()) {
                let path = p.to_string().ok();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                if let Some(path) = path {
                    return PathBuf::from(path).join("Cardboard++");
                }
            }
        }
    }
    bridge_core::paths::user_data_dir().join("downloads")
}

/// Current VB-CABLE endpoint discovery, with stable endpoint IDs.
pub fn detect() -> Detection {
    #[cfg(target_os = "windows")]
    {
        use crate::audio::vbcable::{self, DiscoveryError};
        match crate::audio::windows_vbcable::list_endpoints() {
            Err(e) => Detection::Failed(e.to_string()),
            Ok(endpoints) => match vbcable::identify(&endpoints) {
                Ok(pair) => Detection::Ready {
                    render_id: pair.render.id,
                    capture_id: pair.capture.id,
                    capture_name: pair.capture.friendly_name,
                },
                Err(DiscoveryError::NotInstalled) => Detection::NotInstalled,
                Err(e) => Detection::Unavailable(e.to_string()),
            },
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Detection::NotInstalled
    }
}

pub struct ExplorerShell;

impl Shell for ExplorerShell {
    fn open(&self, path: &Path) -> Result<(), String> {
        open_path(path)
    }
    fn reveal(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            // Explorer parses `/select,"path"` itself; std's quoting of the
            // whole argument would break paths with spaces.
            std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", path.display()))
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "windows"))]
        {
            open_path(path.parent().unwrap_or(path))
        }
    }
}

/// Opens a file or folder with the desktop's default handler. Never used on
/// anything the bridge did not verify first.
pub fn open_path(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(not(target_os = "windows"))]
    let r = std::process::Command::new("xdg-open").arg(path).spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}

/// Opens an https URL in the default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https links are opened".into());
    }
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(not(target_os = "windows"))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(target_os = "windows")]
pub use win::{Authenticode, WinHttp};

#[cfg(target_os = "windows")]
mod win {
    use crate::audio::vbcable_download::{HttpBody, HttpResponse, SignatureVerifier, Transport};
    use std::ffi::c_void;
    use windows::core::{GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{BOOL, HANDLE, HWND};
    use windows::Win32::Networking::WinHttp::*;
    use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
    use windows::Win32::Security::WinTrust::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct Handle(*mut c_void);
    unsafe impl Send for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    fn handle(h: *mut c_void, what: &str) -> Result<Handle, String> {
        if h.is_null() {
            Err(format!("{what}: {}", std::io::Error::last_os_error()))
        } else {
            Ok(Handle(h))
        }
    }

    /// WinHTTP GET over TLS with the system proxy configuration. Redirects
    /// are disabled: a 3xx is returned to the caller, which rejects it.
    pub struct WinHttp;

    struct Body {
        request: Handle,
        _connect: Handle,
        _session: Handle,
    }
    impl HttpBody for Body {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let mut got = 0u32;
            unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut got) }
                .map_err(|e| e.message().to_string())?;
            Ok(got as usize)
        }
    }

    fn query_number(request: &Handle, info: u32) -> Option<u32> {
        let mut value = 0u32;
        let mut len = 4u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                info | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut value as *mut u32 as *mut c_void),
                &mut len,
                std::ptr::null_mut(),
            )
        }
        .ok()
        .map(|_| value)
    }

    impl Transport for WinHttp {
        fn get(&self, url: &str) -> Result<HttpResponse, String> {
            let rest = url.strip_prefix("https://").ok_or("only https URLs are fetched")?;
            let (host, path) = match rest.split_once('/') {
                Some((h, p)) => (h, format!("/{p}")),
                None => (rest, "/".to_string()),
            };
            let agent = wide("Cardboard++ Bridge");
            let host_w = wide(host);
            let path_w = wide(&path);
            let verb = wide("GET");
            unsafe {
                let session = handle(
                    WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
                    "WinHttpOpen",
                )?;
                WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(|e| e.message().to_string())?;
                let connect = handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0), "WinHttpConnect")?;
                let request = handle(
                    WinHttpOpenRequest(
                        connect.0,
                        PCWSTR(verb.as_ptr()),
                        PCWSTR(path_w.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        std::ptr::null(),
                        WINHTTP_FLAG_SECURE,
                    ),
                    "WinHttpOpenRequest",
                )?;
                let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
                WinHttpSetOption(Some(request.0 as *const c_void), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never))
                    .map_err(|e| e.message().to_string())?;
                WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| e.message().to_string())?;
                WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.message().to_string())?;
                let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).ok_or("no HTTP status")? as u16;
                let content_length = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
                Ok(HttpResponse {
                    status,
                    content_length,
                    body: Box::new(Body { request, _connect: connect, _session: session }),
                })
            }
        }
    }

    /// WinVerifyTrust (generic Authenticode policy, no UI) on a private
    /// temporary copy of one executable; returns the leaf signer's name.
    /// The temporary file is deleted before returning and is never run.
    pub struct Authenticode;

    impl SignatureVerifier for Authenticode {
        fn signer(&self, exe: &[u8]) -> Result<String, String> {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = bridge_core::paths::user_data_dir().join("verify");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = dir.join(format!("check-{}-{}.bin", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::write(&path, exe).map_err(|e| e.to_string())?;
            let result = verify_file(&path);
            let _ = std::fs::remove_file(&path);
            result
        }
    }

    fn trust_error(code: i32) -> String {
        let name = match code as u32 {
            0x800B_0100 => "no signature",
            0x8009_6010 => "the file was modified after signing",
            0x800B_0109 => "untrusted root certificate",
            0x800B_0101 => "certificate expired",
            0x800B_010C => "certificate revoked",
            0x800B_0111 => "signature explicitly distrusted",
            0x8009_6004 => "signer certificate invalid",
            _ => "signature invalid",
        };
        format!("{name} (0x{:08X})", code as u32)
    }

    fn verify_file(path: &std::path::Path) -> Result<String, String> {
        let path_w = wide(&path.to_string_lossy());
        let mut file = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(path_w.as_ptr()),
            hFile: HANDLE::default(),
            pgKnownSubject: std::ptr::null_mut(),
        };
        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            pPolicyCallbackData: std::ptr::null_mut(),
            pSIPClientData: std::ptr::null_mut(),
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
            dwStateAction: WTD_STATEACTION_VERIFY,
            hWVTStateData: HANDLE::default(),
            pwszURLReference: PWSTR::null(),
            dwProvFlags: WINTRUST_DATA_PROVIDER_FLAGS(0),
            dwUIContext: WINTRUST_DATA_UICONTEXT(0),
            pSignatureSettings: std::ptr::null_mut(),
        };
        let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = unsafe { WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut WINTRUST_DATA as *mut c_void) };
        let signer = if status == 0 {
            unsafe {
                let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
                let sgnr = if prov.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, BOOL(0), 0) };
                if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
                    Err("signature verified but no signer certificate was found".to_string())
                } else {
                    let cert = (*(*sgnr).pasCertChain).pCert;
                    let mut buf = [0u16; 256];
                    let n = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf));
                    let len = (n as usize).saturating_sub(1).min(buf.len());
                    Ok(String::from_utf16_lossy(&buf[..len]))
                }
            }
        } else {
            Err(trust_error(status))
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe {
            WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut WINTRUST_DATA as *mut c_void);
        }
        signer
    }
}

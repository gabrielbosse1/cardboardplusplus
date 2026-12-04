//! Verified download of the official VB-CABLE package.
//!
//! The flow always starts at the vendor's product page (`OFFICIAL_PAGE`) and
//! only follows a package link the page itself publishes, on the vendor's
//! download host, over HTTPS, matching the vendor's naming scheme exactly.
//! No mirror, no constructed URL. VB-Audio publishes no checksum, so:
//! - the package CI verified (`PINNED`) must also match its pinned size and
//!   SHA-256;
//! - every package (pinned or newer) must be a well-formed ZIP whose
//!   executables all carry a valid Authenticode signature from the vendor's
//!   signer (`EXPECTED_SIGNER`).
//!
//! The archive is saved unmodified under a name the bridge builds from the
//! validated pack number (server-supplied file names are never used), via a
//! `.part` file that is renamed only after every check passed. Nothing is
//! ever executed here; opening the installer is a separate, explicit user
//! action in the setup service.
use crate::audio::pkg;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const OFFICIAL_PAGE: &str = "https://vb-audio.com/Cable/";
pub const PACKAGE_PREFIX: &str = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack";
/// Subject common name of the vendor's code-signing certificate (VB-Audio
/// is published by "BUREL VINCENT Entrepreneur individuel").
pub const EXPECTED_SIGNER: &str = "BUREL VINCENT";

/// The package CI downloaded, signature-checked and installed
/// (`.github/workflows/bridge.yml`, job windows-vbcable).
pub struct Pinned {
    pub pack: u32,
    pub size: u64,
    pub sha256: &'static str,
}
pub const PINNED: Pinned = Pinned {
    pack: 46,
    size: 1_324_680,
    sha256: "bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90",
};

pub const MAX_PAGE_BYTES: u64 = 1 << 20;
pub const MAX_PACKAGE_BYTES: u64 = 32 << 20;
const MAX_EXE_BYTES: u64 = 64 << 20;

/// Minimal blocking HTTP GET used by the downloader. The Windows
/// implementation is WinHTTP with redirects disabled; tests inject mocks.
pub trait Transport: Send + Sync {
    fn get(&self, url: &str) -> Result<HttpResponse, String>;
}
pub trait HttpBody: Send {
    /// Ok(0) = end of body.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
}
pub struct HttpResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub body: Box<dyn HttpBody>,
}

/// Authenticode check of one executable from the archive; returns the
/// signer's display name.
pub trait SignatureVerifier: Send + Sync {
    fn signer(&self, exe: &[u8]) -> Result<String, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    Cancelled,
    PageUnavailable(String),
    NoPackageLink,
    Network(String),
    Http(u16),
    TooLarge,
    Truncated { got: u64, expected: u64 },
    ChecksumMismatch { got: String },
    BadArchive(String),
    UnsafeEntry(String),
    NoInstaller,
    Signature(String),
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "download cancelled"),
            Self::PageUnavailable(e) => write!(f, "the official VB-CABLE page could not be loaded ({e})"),
            Self::NoPackageLink => write!(f, "the official VB-CABLE page has no recognizable package link"),
            Self::Network(e) => write!(f, "download interrupted: {e}"),
            Self::Http(code) if (300..400).contains(code) => write!(f, "the vendor server redirected the download (HTTP {code}); refusing to follow"),
            Self::Http(code) => write!(f, "the vendor server answered HTTP {code}"),
            Self::TooLarge => write!(f, "the download is larger than any VB-CABLE package; rejected"),
            Self::Truncated { got, expected } => write!(f, "download incomplete ({got} of {expected} bytes)"),
            Self::ChecksumMismatch { got } => write!(f, "checksum mismatch (got sha256 {got}); the file was rejected"),
            Self::BadArchive(e) => write!(f, "the download is not a valid package: {e}"),
            Self::UnsafeEntry(n) => write!(f, "the package contains an unsafe path ({n}); rejected"),
            Self::NoInstaller => write!(f, "the package contains no installer"),
            Self::Signature(e) => write!(f, "signature check failed: {e}"),
            Self::Io(e) => write!(f, "could not save the download: {e}"),
        }
    }
}

/// What the official page offers right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub pack: u32,
    pub url: String,
}

impl Offer {
    pub fn file_name(&self) -> String {
        format!("VBCABLE_Driver_Pack{}.zip", self.pack)
    }
    pub fn is_pinned(&self) -> bool {
        self.pack == PINNED.pack
    }
}

/// Pack number of an exact vendor package URL, or None for anything else
/// (other hosts, plain HTTP, query strings, path tricks, other products).
pub fn vendor_package_pack(url: &str) -> Option<u32> {
    let rest = url.strip_prefix(PACKAGE_PREFIX)?;
    let digits = rest.strip_suffix(".zip")?;
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The newest Windows package the page links to. Only the exact vendor URL
/// shape is accepted, so A+B / C+D / macOS packages never match.
pub fn parse_offer(page: &str) -> Option<Offer> {
    let mut best: Option<Offer> = None;
    let mut from = 0;
    while let Some(i) = page[from..].find(PACKAGE_PREFIX) {
        let start = from + i;
        let tail = &page[start..];
        let end = tail.find(|c: char| c == '"' || c == '\'' || c == '<' || c == '>' || c.is_whitespace()).unwrap_or(tail.len());
        let candidate = &tail[..end];
        if let Some(pack) = vendor_package_pack(candidate) {
            if best.as_ref().map_or(true, |b| pack > b.pack) {
                best = Some(Offer { pack, url: candidate.to_string() });
            }
        }
        from = start + PACKAGE_PREFIX.len();
    }
    best
}

fn read_bounded(resp: &mut HttpResponse, limit: u64, cancel: &AtomicBool, mut sink: impl FnMut(&[u8]) -> Result<(), DownloadError>) -> Result<u64, DownloadError> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadError::Cancelled);
        }
        let n = resp.body.read(&mut buf).map_err(DownloadError::Network)?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if total > limit {
            return Err(DownloadError::TooLarge);
        }
        sink(&buf[..n])?;
    }
}

/// Loads the official page and picks the package it links to.
pub fn check_official_page(transport: &dyn Transport, cancel: &AtomicBool) -> Result<Offer, DownloadError> {
    let mut resp = transport.get(OFFICIAL_PAGE).map_err(DownloadError::PageUnavailable)?;
    if resp.status != 200 {
        return Err(DownloadError::PageUnavailable(format!("HTTP {}", resp.status)));
    }
    let mut page = Vec::new();
    read_bounded(&mut resp, MAX_PAGE_BYTES, cancel, |c| {
        page.extend_from_slice(c);
        Ok(())
    })
    .map_err(|e| match e {
        DownloadError::Cancelled => e,
        other => DownloadError::PageUnavailable(other.to_string()),
    })?;
    parse_offer(&String::from_utf8_lossy(&page)).ok_or(DownloadError::NoPackageLink)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    /// Pinned size + SHA-256 and the vendor's Authenticode signer.
    PinnedChecksumAndSignature,
    /// Newer package from the official page: no published checksum, so the
    /// vendor's Authenticode signer on every executable.
    SignatureOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub sha256: String,
    pub size: u64,
    pub signer: String,
    pub executables: usize,
    pub verification: Verification,
}

/// Every check on the complete archive bytes.
pub fn verify_package(bytes: &[u8], offer: &Offer, verifier: &dyn SignatureVerifier) -> Result<Verified, DownloadError> {
    let sha = pkg::sha256_hex(bytes);
    if offer.is_pinned() {
        if bytes.len() as u64 != PINNED.size {
            return Err(DownloadError::Truncated { got: bytes.len() as u64, expected: PINNED.size });
        }
        if sha != PINNED.sha256 {
            return Err(DownloadError::ChecksumMismatch { got: sha });
        }
    }
    let entries = pkg::zip_entries(bytes).map_err(|e| DownloadError::BadArchive(e.to_string()))?;
    if let Some(bad) = entries.iter().find(|e| e.is_unsafe_name()) {
        return Err(DownloadError::UnsafeEntry(bad.name.clone()));
    }
    let exes: Vec<_> = entries.iter().filter(|e| e.is_executable()).collect();
    if exes.is_empty() {
        return Err(DownloadError::NoInstaller);
    }
    let mut signer = String::new();
    for exe in &exes {
        let data = pkg::zip_read(bytes, exe, MAX_EXE_BYTES).map_err(|e| DownloadError::BadArchive(e.to_string()))?;
        if !data.starts_with(b"MZ") {
            return Err(DownloadError::BadArchive(format!("{} is not a Windows executable", exe.name)));
        }
        let name = verifier.signer(&data).map_err(|e| DownloadError::Signature(format!("{}: {e}", exe.name)))?;
        if !name.to_ascii_uppercase().contains(EXPECTED_SIGNER) {
            return Err(DownloadError::Signature(format!("{} is signed by \"{name}\", not by VB-Audio's publisher", exe.name)));
        }
        signer = name;
    }
    Ok(Verified {
        sha256: sha,
        size: bytes.len() as u64,
        signer,
        executables: exes.len(),
        verification: if offer.is_pinned() { Verification::PinnedChecksumAndSignature } else { Verification::SignatureOnly },
    })
}

/// Progress callback: (bytes received, expected total when known).
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

/// Downloads `offer` into `dest_dir` and verifies it. On any failure the
/// partial file is removed and no final file is left behind.
pub fn download(
    transport: &dyn Transport,
    offer: &Offer,
    dest_dir: &Path,
    cancel: &AtomicBool,
    verifier: &dyn SignatureVerifier,
    progress: Progress<'_>,
) -> Result<(PathBuf, Verified), DownloadError> {
    if vendor_package_pack(&offer.url) != Some(offer.pack) {
        return Err(DownloadError::NoPackageLink);
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| DownloadError::Io(e.to_string()))?;
    let final_path = dest_dir.join(offer.file_name());
    let part_path = dest_dir.join(format!("{}.part", offer.file_name()));
    let result = (|| {
        let mut resp = transport.get(&offer.url).map_err(DownloadError::Network)?;
        if resp.status != 200 {
            return Err(DownloadError::Http(resp.status));
        }
        let expected = resp.content_length;
        if expected.is_some_and(|n| n > MAX_PACKAGE_BYTES) {
            return Err(DownloadError::TooLarge);
        }
        if offer.is_pinned() && expected.is_some_and(|n| n != PINNED.size) {
            return Err(DownloadError::Truncated { got: expected.unwrap_or(0), expected: PINNED.size });
        }
        let mut file = std::fs::File::create(&part_path).map_err(|e| DownloadError::Io(e.to_string()))?;
        let mut bytes = Vec::new();
        let total = read_bounded(&mut resp, MAX_PACKAGE_BYTES, cancel, |c| {
            bytes.extend_from_slice(c);
            file.write_all(c).map_err(|e| DownloadError::Io(e.to_string()))?;
            progress(bytes.len() as u64, expected);
            Ok(())
        })?;
        if let Some(n) = expected {
            if total != n {
                return Err(DownloadError::Truncated { got: total, expected: n });
            }
        }
        file.sync_all().map_err(|e| DownloadError::Io(e.to_string()))?;
        drop(file);
        let verified = verify_package(&bytes, offer, verifier)?;
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadError::Cancelled);
        }
        std::fs::rename(&part_path, &final_path).map_err(|e| DownloadError::Io(e.to_string()))?;
        Ok((final_path.clone(), verified))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part_path);
    }
    result
}

/// Re-checks a previously verified archive (before it is opened, and on
/// startup): it must still exist with the recorded size and hash.
pub fn reverify_file(path: &Path, sha256: &str, size: u64) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|_| "the downloaded package is no longer on disk".to_string())?;
    if meta.len() != size || meta.len() > MAX_PACKAGE_BYTES {
        return Err("the downloaded package changed on disk".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if pkg::sha256_hex(&bytes) != sha256 {
        return Err("the downloaded package changed on disk".into());
    }
    Ok(())
}

/// Removes a `.part` left by an interrupted run (app or Windows shutdown).
pub fn remove_stale_part(dest_dir: &Path) {
    let Ok(dir) = std::fs::read_dir(dest_dir) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("VBCABLE_Driver_Pack") && name.ends_with(".zip.part") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    pub enum Reply {
        Ok { status: u16, content_length: Option<u64>, body: Vec<u8>, fail_after: Option<usize> },
        Err(String),
    }
    pub struct MockTransport {
        pub replies: Mutex<HashMap<String, Reply>>,
        pub requested: Mutex<Vec<String>>,
    }
    impl MockTransport {
        pub fn new() -> Self {
            Self { replies: Mutex::new(HashMap::new()), requested: Mutex::new(Vec::new()) }
        }
        pub fn ok(self, url: &str, body: Vec<u8>) -> Self {
            let len = body.len() as u64;
            self.replies.lock().unwrap().insert(url.into(), Reply::Ok { status: 200, content_length: Some(len), body, fail_after: None });
            self
        }
        pub fn reply(self, url: &str, reply: Reply) -> Self {
            self.replies.lock().unwrap().insert(url.into(), reply);
            self
        }
    }
    struct Body {
        data: Vec<u8>,
        pos: usize,
        fail_after: Option<usize>,
    }
    impl HttpBody for Body {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            if self.fail_after.is_some_and(|n| self.pos >= n) {
                return Err("connection reset".into());
            }
            let end = (self.pos + buf.len().min(4096)).min(self.data.len());
            let end = self.fail_after.map_or(end, |n| end.min(n.max(self.pos)));
            let n = end - self.pos;
            buf[..n].copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;
            Ok(n)
        }
    }
    impl Transport for MockTransport {
        fn get(&self, url: &str) -> Result<HttpResponse, String> {
            self.requested.lock().unwrap().push(url.into());
            match self.replies.lock().unwrap().get(url) {
                None => Err(format!("no route to {url}")),
                Some(Reply::Err(e)) => Err(e.clone()),
                Some(Reply::Ok { status, content_length, body, fail_after }) => Ok(HttpResponse {
                    status: *status,
                    content_length: *content_length,
                    body: Box::new(Body { data: body.clone(), pos: 0, fail_after: *fail_after }),
                }),
            }
        }
    }
    pub struct MockVerifier(pub Result<String, String>);
    impl SignatureVerifier for MockVerifier {
        fn signer(&self, _exe: &[u8]) -> Result<String, String> {
            self.0.clone()
        }
    }
    pub fn vendor() -> MockVerifier {
        MockVerifier(Ok("BUREL VINCENT Entrepreneur individuel".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::mock::*;
    use super::*;
    use crate::audio::pkg::test_zip;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cbpp_dl_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }
    fn page_for(pack: u32) -> Vec<u8> {
        format!(
            "<a href=\"https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack43.zip\">old</a>\
             <a href=\"{PACKAGE_PREFIX}{pack}.zip\">new</a>\
             <a href=\"https://download.vb-audio.com/Download_MAC/VBCable_MACDriver_Pack108.zip\">mac</a>"
        )
        .into_bytes()
    }
    fn newer_offer() -> Offer {
        Offer { pack: 47, url: format!("{PACKAGE_PREFIX}47.zip") }
    }
    fn good_zip() -> Vec<u8> {
        test_zip::build(&[("readme.txt", b"VB-CABLE"), ("Setup64.exe", b"MZ\x90\x00setup"), ("Setup.exe", b"MZ\x90\x00setup32")])
    }
    fn no_cancel() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn only_exact_vendor_urls_are_accepted() {
        assert_eq!(vendor_package_pack(&format!("{PACKAGE_PREFIX}46.zip")), Some(46));
        for bad in [
            "http://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip",
            "https://download.vb-audio.com.evil.example/Download_CABLE/VBCABLE_Driver_Pack46.zip",
            "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip?x=1",
            "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack.zip",
            "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack4a.zip",
            "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip/../x.exe",
            "https://download.vb-audio.com/Download_CABLE/VBCABLE_A_B_Driver_Pack45.zip",
        ] {
            assert_eq!(vendor_package_pack(bad), None, "{bad}");
        }
    }

    #[test]
    fn page_parser_picks_newest_windows_package() {
        let offer = parse_offer(&String::from_utf8(page_for(46)).unwrap()).unwrap();
        assert_eq!(offer.pack, 46);
        assert_eq!(offer.url, "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip");
        assert!(parse_offer("<html>no links</html>").is_none());
        assert_eq!(parse_offer(&String::from_utf8(page_for(52)).unwrap()).unwrap().pack, 52);
    }

    #[test]
    fn unreachable_or_linkless_page_falls_back() {
        let t = MockTransport::new().reply(OFFICIAL_PAGE, Reply::Err("dns failure".into()));
        assert!(matches!(check_official_page(&t, &no_cancel()), Err(DownloadError::PageUnavailable(_))));
        let t = MockTransport::new().ok(OFFICIAL_PAGE, b"<html>maintenance</html>".to_vec());
        assert_eq!(check_official_page(&t, &no_cancel()), Err(DownloadError::NoPackageLink));
        let t = MockTransport::new().reply(OFFICIAL_PAGE, Reply::Ok { status: 503, content_length: None, body: vec![], fail_after: None });
        assert!(matches!(check_official_page(&t, &no_cancel()), Err(DownloadError::PageUnavailable(_))));
    }

    #[test]
    fn newer_signed_package_downloads_and_is_saved_unmodified() {
        let dir = tmp("ok");
        let zip = good_zip();
        let t = MockTransport::new().ok(OFFICIAL_PAGE, page_for(47)).ok(&newer_offer().url, zip.clone());
        let offer = check_official_page(&t, &no_cancel()).unwrap();
        let mut seen = Vec::new();
        let (path, v) = download(&t, &offer, &dir, &no_cancel(), &vendor(), &mut |n, total| seen.push((n, total))).unwrap();
        assert_eq!(path, dir.join("VBCABLE_Driver_Pack47.zip"));
        assert_eq!(std::fs::read(&path).unwrap(), zip, "package must be byte-identical");
        assert_eq!(v.verification, Verification::SignatureOnly);
        assert_eq!(v.executables, 2);
        assert_eq!(seen.last().unwrap(), &(zip.len() as u64, Some(zip.len() as u64)));
        assert!(!dir.join("VBCABLE_Driver_Pack47.zip.part").exists());
        reverify_file(&path, &v.sha256, v.size).unwrap();
        std::fs::write(&path, b"tampered").unwrap();
        assert!(reverify_file(&path, &v.sha256, v.size).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_pack_requires_the_pinned_checksum() {
        let dir = tmp("pin");
        let offer = Offer { pack: 46, url: format!("{PACKAGE_PREFIX}46.zip") };
        // Right size claim, wrong bytes: rejected before anything else.
        let mut fake = good_zip();
        fake.resize(PINNED.size as usize, 0);
        let t = MockTransport::new().ok(&offer.url, fake);
        let err = download(&t, &offer, &dir, &no_cancel(), &vendor(), &mut |_, _| {}).unwrap_err();
        assert!(matches!(err, DownloadError::ChecksumMismatch { .. }), "{err:?}");
        assert!(!dir.join("VBCABLE_Driver_Pack46.zip").exists());
        assert!(!dir.join("VBCABLE_Driver_Pack46.zip.part").exists());
        // Wrong advertised length is refused before writing.
        let t = MockTransport::new().ok(&offer.url, good_zip());
        assert!(matches!(download(&t, &offer, &dir, &no_cancel(), &vendor(), &mut |_, _| {}), Err(DownloadError::Truncated { .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_truncated_oversized_and_http_errors_leave_nothing() {
        let dir = tmp("errs");
        let offer = newer_offer();
        let zip = good_zip();
        let cases: Vec<(Reply, fn(&DownloadError) -> bool)> = vec![
            (Reply::Ok { status: 200, content_length: Some(zip.len() as u64), body: zip.clone(), fail_after: Some(10) }, |e| matches!(e, DownloadError::Network(_))),
            (Reply::Ok { status: 200, content_length: Some(zip.len() as u64 + 100), body: zip.clone(), fail_after: None }, |e| matches!(e, DownloadError::Truncated { .. })),
            (Reply::Ok { status: 200, content_length: Some(MAX_PACKAGE_BYTES + 1), body: vec![], fail_after: None }, |e| *e == DownloadError::TooLarge),
            (Reply::Ok { status: 200, content_length: None, body: vec![0u8; MAX_PACKAGE_BYTES as usize + 10], fail_after: None }, |e| *e == DownloadError::TooLarge),
            (Reply::Ok { status: 302, content_length: None, body: vec![], fail_after: None }, |e| *e == DownloadError::Http(302)),
            (Reply::Ok { status: 404, content_length: None, body: vec![], fail_after: None }, |e| *e == DownloadError::Http(404)),
            (Reply::Ok { status: 200, content_length: None, body: b"<html>captive portal</html>".to_vec(), fail_after: None }, |e| matches!(e, DownloadError::BadArchive(_))),
            (Reply::Err("TLS handshake failed".into()), |e| matches!(e, DownloadError::Network(_))),
        ];
        for (i, (reply, check)) in cases.into_iter().enumerate() {
            let t = MockTransport::new().reply(&offer.url, reply);
            let err = download(&t, &offer, &dir, &no_cancel(), &vendor(), &mut |_, _| {}).unwrap_err();
            assert!(check(&err), "case {i}: {err:?}");
            assert!(!dir.join(offer.file_name()).exists(), "case {i}");
            assert!(!dir.join(format!("{}.part", offer.file_name())).exists(), "case {i}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancellation_stops_and_cleans_up() {
        let dir = tmp("cancel");
        let offer = newer_offer();
        let t = MockTransport::new().ok(&offer.url, good_zip());
        let cancel = AtomicBool::new(true);
        assert_eq!(download(&t, &offer, &dir, &cancel, &vendor(), &mut |_, _| {}).unwrap_err(), DownloadError::Cancelled);
        assert!(!dir.join(format!("{}.part", offer.file_name())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_and_content_policy() {
        let offer = newer_offer();
        let wrong = MockVerifier(Ok("Some Other Publisher".into()));
        assert!(matches!(verify_package(&good_zip(), &offer, &wrong), Err(DownloadError::Signature(_))));
        let unsigned = MockVerifier(Err("no signature present".into()));
        assert!(matches!(verify_package(&good_zip(), &offer, &unsigned), Err(DownloadError::Signature(_))));
        let traversal = test_zip::build(&[("../../Startup/evil.exe", b"MZ\x90")]);
        assert!(matches!(verify_package(&traversal, &offer, &vendor()), Err(DownloadError::UnsafeEntry(_))));
        let no_exe = test_zip::build(&[("readme.txt", b"hi")]);
        assert_eq!(verify_package(&no_exe, &offer, &vendor()), Err(DownloadError::NoInstaller));
        let fake_exe = test_zip::build(&[("setup.exe", b"#!/bin/sh")]);
        assert!(matches!(verify_package(&fake_exe, &offer, &vendor()), Err(DownloadError::BadArchive(_))));
    }

    #[test]
    fn stale_part_files_are_removed() {
        let dir = tmp("stale");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("VBCABLE_Driver_Pack46.zip.part"), b"half").unwrap();
        std::fs::write(dir.join("keep.txt"), b"user file").unwrap();
        remove_stale_part(&dir);
        assert!(!dir.join("VBCABLE_Driver_Pack46.zip.part").exists());
        assert!(dir.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

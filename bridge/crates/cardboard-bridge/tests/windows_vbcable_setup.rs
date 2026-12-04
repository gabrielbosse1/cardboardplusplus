//! The in-app VB-CABLE guide against the real world, on a Windows CI runner:
//! the real official page and vendor download over the network, the real
//! WinHTTP transport, the real Authenticode check (WinVerifyTrust), the real
//! Downloads folder and the real endpoint detection.
//!
//! The tests are `#[ignore]`d in the default suite (they need the network and
//! a specific cable state) and run one per step by the `windows-vbcable (core)`
//! CI job through `scripts/ci-vbcable.ps1 -Suite windows_vbcable_setup`:
//!
//! 1. cable absent: `guide_downloads_verifies_and_opens_only_on_click`. The
//!    guide downloads into `Downloads\Cardboard++`; CI then installs exactly
//!    that file (Fetch copies it and re-checks the pinned hash).
//! 2. cable absent: `signatures_accept_only_vb_audio_and_tampering_is_refused`
//! 3. after the install: `guide_reports_the_installed_cable`
//!
//! A test run without its precondition fails instead of passing vacuously.
#![cfg(windows)]
use cardboard_bridge::audio::pkg;
use cardboard_bridge::audio::setup_platform::{self, Authenticode, WinHttp};
use cardboard_bridge::audio::vbcable_download::{
    self as dl, DownloadError, Offer, SignatureVerifier, Transport, Verification, EXPECTED_SIGNER, PACKAGE_PREFIX, PINNED,
};
use cardboard_bridge::audio::vbcable_setup::{Detection, SetupService, SetupView, Shell};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- helpers

fn require_expectation(expected: &str) {
    let got = std::env::var("CBPP_VBCABLE_EXPECT").unwrap_or_default();
    assert_eq!(
        got, expected,
        "scenario precondition: run with CBPP_VBCABLE_EXPECT={expected} (set by the windows-vbcable CI job)"
    );
}

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set (scripts/ci-vbcable.ps1 sets it)")))
}

fn log() -> Arc<dyn Fn(String) + Send + Sync> {
    Arc::new(|line: String| println!("setup log: {line}"))
}

/// Records what the guide asks Explorer to open; launches nothing.
#[derive(Default)]
struct RecordingShell {
    opened: Mutex<Vec<PathBuf>>,
    revealed: Mutex<Vec<PathBuf>>,
}
impl RecordingShell {
    fn opened(&self) -> Vec<PathBuf> {
        self.opened.lock().unwrap().clone()
    }
}
impl Shell for RecordingShell {
    fn open(&self, path: &Path) -> Result<(), String> {
        self.opened.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.revealed.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
}

/// Waits for the download worker to finish; returns the final view and the
/// largest progress value seen while it ran.
fn wait_download(svc: &SetupService) -> (SetupView, u64) {
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut peak = 0u64;
    loop {
        let v = svc.view();
        peak = peak.max(v.progress_bytes);
        if !matches!(v.state, "downloading" | "downloaded") {
            return (v, peak);
        }
        assert!(Instant::now() < deadline, "download still running after 180 s: {v:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_detection(want_ready: bool, timeout: Duration) -> Detection {
    let deadline = Instant::now() + timeout;
    loop {
        let det = setup_platform::detect();
        if matches!(det, Detection::Ready { .. }) == want_ready {
            return det;
        }
        assert!(Instant::now() < deadline, "endpoint detection did not reach ready={want_ready}: {det:?}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn zips_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("VBCABLE_Driver_Pack"))
                .collect()
        })
        .unwrap_or_default()
}

/// File offset of the Authenticode certificate table (the only part of a
/// PE file the signature digest does not cover, besides the checksum).
fn cert_table_offset(pe: &[u8]) -> usize {
    let lfanew = u32::from_le_bytes(pe[0x3C..0x40].try_into().unwrap()) as usize;
    assert_eq!(&pe[lfanew..lfanew + 4], b"PE\0\0", "not a PE file");
    let opt = lfanew + 24;
    let magic = u16::from_le_bytes([pe[opt], pe[opt + 1]]);
    let dirs = opt + if magic == 0x20b { 112 } else { 96 };
    let security = dirs + 4 * 8;
    u32::from_le_bytes(pe[security..security + 4].try_into().unwrap()) as usize
}

/// One byte changed inside the signed region of a signed executable.
fn tamper(pe: &[u8]) -> Vec<u8> {
    let signed_end = cert_table_offset(pe);
    assert!(signed_end > 0x2000 && signed_end <= pe.len(), "unexpected certificate table offset {signed_end}");
    let mut t = pe.to_vec();
    t[signed_end / 2] ^= 0x5A;
    t
}

/// Stored (uncompressed) ZIP, the shape the package reader accepts.
fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = pkg::crc32(data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// A validly signed executable from another publisher on the runner.
fn foreign_signed_exe() -> (PathBuf, Vec<u8>, String) {
    let candidates = [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\Git\cmd\git.exe",
        r"C:\Program Files\Git\bin\git.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Mozilla Firefox\firefox.exe",
    ];
    let mut tried = Vec::new();
    for c in candidates {
        let Ok(bytes) = std::fs::read(c) else { continue };
        match Authenticode.signer(&bytes) {
            Ok(name) if !name.to_ascii_uppercase().contains(EXPECTED_SIGNER) => return (PathBuf::from(c), bytes, name),
            other => tried.push(format!("{c}: {other:?}")),
        }
    }
    panic!("no validly signed third-party executable found on the runner; tried: {tried:?}");
}

// ------------------------------------------------------------------ tests

/// Step 1 (cable absent). The full download path a user gets from the
/// "Download" button, then the "Open installer" click.
#[test]
#[ignore]
fn guide_downloads_verifies_and_opens_only_on_click() {
    require_expectation("absent");
    let data = env_path("CBPP_GUIDE_DATA");
    let _ = std::fs::remove_dir_all(&data);
    let downloads = setup_platform::downloads_dir();
    println!("setup downloads folder: {}", downloads.display());
    assert!(downloads.ends_with("Cardboard++"), "the guide saves into Downloads\\Cardboard++: {}", downloads.display());
    for old in zips_in(&downloads) {
        std::fs::remove_file(downloads.join(old)).unwrap();
    }
    let shell = RecordingShell::default();

    let svc = SetupService::new(true, &data, downloads.clone(), setup_platform::boot_time, log());
    svc.on_detection(setup_platform::detect());
    let v = svc.view();
    assert_eq!((v.state, v.step), ("download_available", 2), "cable absent must offer the download: {v:?}");
    assert!(zips_in(&downloads).is_empty(), "nothing is downloaded before the user asks");

    let started = Instant::now();
    svc.start_download(Arc::new(WinHttp), Arc::new(Authenticode)).expect("start download");
    let (v, peak) = wait_download(&svc);
    let took = started.elapsed();
    svc.shutdown();
    assert_eq!((v.state, v.step), ("installer_available", 3), "download did not verify: {v:?}");
    assert!(v.signer.to_ascii_uppercase().contains(EXPECTED_SIGNER), "signer {:?}", v.signer);

    let path = PathBuf::from(&v.download_path);
    assert_eq!(path.parent(), Some(downloads.as_path()));
    let bytes = std::fs::read(&path).expect("downloaded package on disk");
    let sha = pkg::sha256_hex(&bytes);
    if v.download_pack == PINNED.pack {
        assert_eq!(v.verification, "sha256+authenticode");
        assert_eq!(bytes.len() as u64, PINNED.size);
        assert_eq!(sha, PINNED.sha256);
    } else {
        // The official page moved to a newer pack: signature-only path.
        assert!(v.download_pack > PINNED.pack, "older pack offered: {}", v.download_pack);
        assert_eq!(v.verification, "authenticode");
    }
    assert_eq!(v.progress_bytes, bytes.len() as u64, "progress must end at the file size");
    assert!(peak > 0);
    assert_eq!(zips_in(&downloads), vec![path.file_name().unwrap().to_string_lossy().into_owned()], "no .part left behind");
    assert!(shell.opened().is_empty(), "the installer is never opened without a click");
    assert!(setup_platform::detect() == Detection::NotInstalled, "downloading must not install anything");

    // App restart: the verified download is remembered (and re-verified).
    let svc = SetupService::new(true, &data, downloads.clone(), setup_platform::boot_time, log());
    svc.on_detection(setup_platform::detect());
    let v2 = svc.view();
    assert_eq!((v2.state, v2.download_path.as_str()), ("installer_available", v.download_path.as_str()), "{v2:?}");

    // The click: re-verified, then handed to Explorer (recorded here).
    svc.open_installer(&shell).expect("open installer");
    assert_eq!(shell.opened(), vec![path.clone()]);
    let v3 = svc.view();
    assert_eq!((v3.state, v3.step), ("installation_started", 3), "{v3:?}");
    svc.reveal_download(&shell).expect("reveal");

    std::fs::write(env_path("CBPP_GUIDE_PACKAGE_FILE"), path.display().to_string()).unwrap();
    println!(
        "setup download: VBCABLE_Driver_Pack{} {} bytes sha256 {sha} via WinHTTP in {:.1}s, verification {}, signer \"{}\", saved to {}; opened only after the click",
        v.download_pack,
        bytes.len(),
        took.as_secs_f32(),
        v.verification,
        v.signer,
        path.display()
    );
}

/// Step 2 (cable absent). The real Authenticode check accepts the vendor's
/// executables and refuses everything else; the package check refuses
/// tampered archives; a package changed on disk is refused at the click.
#[test]
#[ignore]
fn signatures_accept_only_vb_audio_and_tampering_is_refused() {
    require_expectation("absent");
    let tmp = std::env::temp_dir().join(format!("cbpp-guide-signatures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let downloads = tmp.join("downloads");
    let svc = SetupService::new(true, &tmp.join("data"), downloads.clone(), setup_platform::boot_time, log());
    svc.on_detection(setup_platform::detect());
    svc.start_download(Arc::new(WinHttp), Arc::new(Authenticode)).expect("start download");
    let (v, _) = wait_download(&svc);
    svc.shutdown();
    assert_eq!(v.state, "installer_available", "{v:?}");
    let path = PathBuf::from(&v.download_path);
    let genuine = std::fs::read(&path).unwrap();

    // 1. Changed on disk after the download: refused at the click, nothing
    //    opened, the guide falls back to offering the download again.
    let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(b"x").unwrap();
    drop(f);
    let shell = RecordingShell::default();
    let err = svc.open_installer(&shell).expect_err("a modified package must not be opened");
    assert!(shell.opened().is_empty());
    assert_eq!(svc.view().state, "download_available");
    println!("setup changed-on-disk package: refused at the click ({err})");

    // 2. Every executable in the genuine package is signed by the vendor.
    let entries = pkg::zip_entries(&genuine).unwrap_or_else(|e| panic!("{e}"));
    let mut exes = Vec::new();
    for e in entries.iter().filter(|e| e.is_executable()) {
        let data = pkg::zip_read(&genuine, e, 64 << 20).unwrap_or_else(|err| panic!("{}: {err}", e.name));
        let signer = Authenticode.signer(&data).unwrap_or_else(|err| panic!("{}: {err}", e.name));
        assert!(signer.to_ascii_uppercase().contains(EXPECTED_SIGNER), "{} signed by {signer}", e.name);
        println!("setup signer: {} ({} bytes) Authenticode OK, signed by \"{signer}\"", e.name, data.len());
        exes.push((e.name.clone(), data));
    }
    assert!(!exes.is_empty(), "the package has no executables");
    let (exe_name, exe) = exes.iter().find(|(n, _)| n.contains("x64")).unwrap_or(&exes[0]).clone();

    // 3. One byte changed in the vendor's installer: bad digest.
    let tampered = tamper(&exe);
    let err = Authenticode.signer(&tampered).expect_err("tampered installer must fail");
    assert!(err.contains("0x80096010"), "expected TRUST_E_BAD_DIGEST, got {err}");
    println!("setup tampered {exe_name}: refused ({err})");

    // 4. Unsigned executable (this test binary).
    let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let err = Authenticode.signer(&me).expect_err("unsigned executable must fail");
    assert!(err.contains("0x800B0100"), "expected TRUST_E_NOSIGNATURE, got {err}");
    println!("setup unsigned exe: refused ({err})");

    // 5. Validly signed, but by someone else.
    let (foreign_path, foreign, foreign_signer) = foreign_signed_exe();
    println!("setup foreign exe: {} is validly signed by \"{foreign_signer}\"", foreign_path.display());

    // 6. The package check with the real verifier.
    let pinned = Offer { pack: PINNED.pack, url: format!("{PACKAGE_PREFIX}{}.zip", PINNED.pack) };
    let newer = Offer { pack: 9999, url: format!("{PACKAGE_PREFIX}9999.zip") };
    if v.download_pack == PINNED.pack {
        let ok = dl::verify_package(&genuine, &pinned, &Authenticode).expect("genuine pinned package");
        assert_eq!(ok.verification, Verification::PinnedChecksumAndSignature);
        let mut corrupt = genuine.clone();
        let mid = corrupt.len() / 2;
        corrupt[mid] ^= 0xFF;
        let err = dl::verify_package(&corrupt, &pinned, &Authenticode).expect_err("corrupt package");
        assert!(matches!(err, DownloadError::ChecksumMismatch { .. }), "{err:?}");
        println!("setup package: genuine Pack{} accepted ({} executables); one flipped byte -> {err}", PINNED.pack, ok.executables);
    }
    let ok = dl::verify_package(&genuine, &newer, &Authenticode).expect("genuine package via the signature-only path");
    assert_eq!(ok.verification, Verification::SignatureOnly);
    let cases: [(&str, Vec<u8>, &str); 3] = [
        ("tampered vendor installer", stored_zip(&[(exe_name.as_str(), &tampered[..])]), "modified after signing"),
        ("installer signed by another publisher", stored_zip(&[("VBCABLE_Setup_x64.exe", &foreign[..])]), "not by VB-Audio's publisher"),
        ("unsigned installer", stored_zip(&[("VBCABLE_Setup_x64.exe", &me[..])]), "no signature"),
    ];
    for (what, zip, expect) in cases {
        let err = dl::verify_package(&zip, &newer, &Authenticode).expect_err(what);
        match &err {
            DownloadError::Signature(m) => assert!(m.contains(expect), "{what}: {m}"),
            other => panic!("{what}: expected a signature error, got {other:?}"),
        }
        println!("setup package with {what}: refused ({err})");
    }

    // 7. Transport: redirects are reported, never followed; no plain HTTP.
    let r = WinHttp.get("https://github.com/gabrielbosse1/cardboardplusplus/archive/HEAD.zip").expect("github request");
    assert!((300..400).contains(&r.status), "expected a redirect status, got {}", r.status);
    assert!(WinHttp.get("http://vb-audio.com/Cable/").is_err(), "plain http must be refused");
    println!("setup transport: redirect answered HTTP {} and was not followed; http:// refused", r.status);

    let _ = std::fs::remove_dir_all(&tmp);
}

fn next_boot() -> Option<u64> {
    setup_platform::boot_time().map(|b| b + 3_600)
}

/// Step 3 (after CI installed the package the guide downloaded). Success is
/// reported only from endpoint detection.
#[test]
#[ignore]
fn guide_reports_the_installed_cable() {
    require_expectation("present");
    let data = env_path("CBPP_GUIDE_DATA");
    assert!(data.join("vbcable_setup.json").exists(), "run guide_downloads_verifies_and_opens_only_on_click first");
    let downloads = setup_platform::downloads_dir();

    let svc = SetupService::new(true, &data, downloads.clone(), setup_platform::boot_time, log());
    let v = svc.view();
    assert_eq!(v.state, "installation_started", "before any detection the guide waits: {v:?}");
    let det = wait_detection(true, Duration::from_secs(60));
    svc.on_detection(det);
    let v = svc.view();
    assert_eq!((v.state, v.step), ("device_detected", 5), "{v:?}");
    assert!(v.capture_name.contains("CABLE Output"), "capture name {:?}", v.capture_name);
    svc.install_finished();
    assert_eq!(svc.view().state, "device_detected", "same Windows session: restart still recommended");
    let refused = svc.start_download(Arc::new(WinHttp), Arc::new(Authenticode));
    assert!(refused.is_err(), "no download once the cable is installed");
    drop(svc);
    println!("setup detected: {} -> device_detected (step 5)", v.capture_name);

    // Simulated restart (a CI runner cannot reboot): same record, a boot
    // time one hour later, real detection.
    let svc = SetupService::new(true, &data, downloads, next_boot, log());
    svc.on_detection(setup_platform::detect());
    let v = svc.view();
    assert_eq!((v.state, v.step), ("ready", 6), "{v:?}");
    println!("setup after a (simulated) restart: ready (step 6), capture {}", v.capture_name);
}

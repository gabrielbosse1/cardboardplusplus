//! VB-CABLE setup progress: a persisted, UI-independent state machine plus
//! the service that drives it (verified download, explicit "open installer",
//! restart bookkeeping, endpoint detection).
//!
//! Success is never inferred from an installer exiting: only endpoint
//! detection (both "CABLE Input" and "CABLE Output" active) produces
//! `DeviceDetected`/`Ready`. The bridge never runs the installer, never
//! elevates, never restarts Windows and never changes default devices.
use crate::audio::vbcable_download::{self as dl, DownloadError, Offer, SignatureVerifier, Transport, Verification};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const FILE_NAME: &str = "vbcable_setup.json";
const RECORD_VERSION: u32 = 1;
/// Two boot-time estimates closer than this are the same Windows session
/// (the estimate is wall clock minus uptime, so it jitters slightly).
const SAME_BOOT_TOLERANCE_S: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupState {
    NotRequired,
    NotInstalled,
    DownloadAvailable,
    Downloading,
    Downloaded,
    DownloadFailed,
    InstallerAvailable,
    InstallationStarted,
    RestartRequired,
    WaitingForRestart,
    DeviceDetected,
    Unavailable,
    Ready,
    Error,
}

impl SetupState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::NotInstalled => "not_installed",
            Self::DownloadAvailable => "download_available",
            Self::Downloading => "downloading",
            Self::Downloaded => "downloaded",
            Self::DownloadFailed => "download_failed",
            Self::InstallerAvailable => "installer_available",
            Self::InstallationStarted => "installation_started",
            Self::RestartRequired => "restart_required",
            Self::WaitingForRestart => "waiting_for_restart",
            Self::DeviceDetected => "device_detected",
            Self::Unavailable => "unavailable",
            Self::Ready => "ready",
            Self::Error => "error",
        }
    }
    /// Tutorial step the UI opens for this state (1-based, 6 steps).
    pub fn step(self) -> u8 {
        match self {
            Self::NotRequired | Self::NotInstalled => 1,
            Self::DownloadAvailable | Self::Downloading | Self::Downloaded | Self::DownloadFailed => 2,
            Self::InstallerAvailable | Self::InstallationStarted => 3,
            Self::RestartRequired | Self::WaitingForRestart | Self::Error => 4,
            Self::DeviceDetected | Self::Unavailable => 5,
            Self::Ready => 6,
        }
    }
}

/// What endpoint discovery currently reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detection {
    /// No discovery has completed yet.
    Unknown,
    NotInstalled,
    /// Adapter present but a pin is disabled, missing or ambiguous.
    Unavailable(String),
    Ready { render_id: String, capture_id: String, capture_name: String },
    /// Discovery itself failed (audio service down, COM error).
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub path: PathBuf,
    pub pack: u32,
    pub sha256: String,
    pub size: u64,
    pub signer: String,
    pub pinned_checksum: bool,
}

/// The persisted part. Everything transient (progress, live detection)
/// lives in the service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupRecord {
    pub version: u32,
    pub download: Option<DownloadRecord>,
    /// Set while a download runs; still set at startup = it was interrupted
    /// (Cardboard++ closed or Windows shut down).
    pub download_in_progress: bool,
    pub last_error: Option<String>,
    /// Official page had no usable package: only the website is offered.
    pub website_only: bool,
    /// Boot-time estimate (unix seconds) of the session in which the user
    /// opened the installer, plus when.
    pub installer_opened_boot: Option<u64>,
    pub installer_opened_at: Option<u64>,
    pub install_finished: bool,
    pub restart_deferred: bool,
    pub ever_ready: bool,
    pub endpoints: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// App start: `part_dir` cleanup is the caller's job; `file_ok` says
    /// whether the recorded download still verifies.
    Startup { file_ok: bool },
    DownloadStarted,
    DownloadSucceeded(DownloadRecord),
    DownloadFailed(String),
    DownloadCancelled,
    WebsiteOnly(String),
    InstallerOpened { boot: Option<u64>, now: u64 },
    InstallFinished,
    RestartLater,
    StartOver,
    Detected(Detection),
}

pub fn same_boot(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.abs_diff(b) <= SAME_BOOT_TOLERANCE_S,
        // Unknown boot time: assume no restart happened (never claim one).
        _ => true,
    }
}

impl SetupRecord {
    /// Applies one event. `boot` is the current boot-time estimate.
    pub fn apply(&mut self, event: &Event, boot: Option<u64>) -> Option<String> {
        self.version = RECORD_VERSION;
        match event {
            Event::Startup { file_ok } => {
                let mut note = None;
                if self.download_in_progress {
                    self.download_in_progress = false;
                    self.last_error = Some("the previous download was interrupted (Cardboard++ or Windows closed)".into());
                    note = self.last_error.clone();
                }
                if self.download.is_some() && !file_ok {
                    self.download = None;
                    note = Some("the previously downloaded VB-CABLE package is missing or changed; download it again".into());
                }
                note
            }
            Event::DownloadStarted => {
                self.download_in_progress = true;
                self.last_error = None;
                self.website_only = false;
                None
            }
            Event::DownloadSucceeded(rec) => {
                self.download_in_progress = false;
                self.last_error = None;
                self.download = Some(rec.clone());
                None
            }
            Event::DownloadFailed(e) => {
                self.download_in_progress = false;
                self.last_error = Some(e.clone());
                None
            }
            Event::DownloadCancelled => {
                self.download_in_progress = false;
                self.last_error = None;
                None
            }
            Event::WebsiteOnly(e) => {
                self.download_in_progress = false;
                self.website_only = true;
                self.last_error = Some(e.clone());
                None
            }
            Event::InstallerOpened { boot, now } => {
                self.installer_opened_boot = *boot;
                self.installer_opened_at = Some(*now);
                self.install_finished = false;
                self.restart_deferred = false;
                None
            }
            Event::InstallFinished => {
                self.install_finished = true;
                None
            }
            Event::RestartLater => {
                self.install_finished = true;
                self.restart_deferred = true;
                None
            }
            Event::StartOver => {
                self.installer_opened_boot = None;
                self.installer_opened_at = None;
                self.install_finished = false;
                self.restart_deferred = false;
                self.last_error = None;
                self.website_only = false;
                None
            }
            Event::Detected(Detection::Ready { render_id, capture_id, .. }) => {
                let ids = (render_id.clone(), capture_id.clone());
                let mut note = None;
                if self.ever_ready && self.endpoints.as_ref().is_some_and(|old| *old != ids) {
                    note = Some("VB-CABLE endpoints changed (driver update or reinstall); using the new devices".into());
                }
                if !self.ever_ready {
                    note = Some("VB-CABLE detected: CABLE Input and CABLE Output are active".into());
                }
                self.ever_ready = true;
                self.endpoints = Some(ids);
                self.last_error = None;
                // A restart since the installer ran completes the flow.
                if self.installer_opened_boot.is_some() && !same_boot(self.installer_opened_boot, boot) {
                    self.installer_opened_boot = None;
                    self.installer_opened_at = None;
                    self.install_finished = false;
                    self.restart_deferred = false;
                }
                note
            }
            Event::Detected(Detection::NotInstalled) => {
                if self.ever_ready && self.endpoints.take().is_some() {
                    return Some("VB-CABLE is no longer installed (removed or uninstalled)".into());
                }
                None
            }
            Event::Detected(_) => None,
        }
    }
}

/// Transient job state owned by the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Job {
    #[default]
    Idle,
    CheckingPage,
    Downloading,
    Verifying,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub state: SetupState,
    pub detail: String,
}

/// The pure decision: persisted record + live detection + job → state.
pub fn derive(needs_cable: bool, rec: &SetupRecord, det: &Detection, job: Job, boot: Option<u64>) -> Derived {
    let d = |state, detail: &str| Derived { state, detail: detail.to_string() };
    if !needs_cable {
        return d(SetupState::NotRequired, "");
    }
    let installer_this_boot = rec.installer_opened_boot.is_some() && same_boot(rec.installer_opened_boot, boot);
    match det {
        Detection::Ready { capture_name, .. } if installer_this_boot => d(SetupState::DeviceDetected, capture_name),
        Detection::Ready { capture_name, .. } => d(SetupState::Ready, capture_name),
        Detection::Unavailable(why) => d(SetupState::Unavailable, why),
        Detection::Failed(why) => d(SetupState::Error, why),
        Detection::Unknown | Detection::NotInstalled => {
            match job {
                Job::CheckingPage | Job::Downloading => return d(SetupState::Downloading, ""),
                Job::Verifying => return d(SetupState::Downloaded, ""),
                Job::Idle => {}
            }
            if rec.installer_opened_boot.is_some() {
                if !installer_this_boot {
                    return d(
                        SetupState::Error,
                        "VB-CABLE was not detected after restarting. Run the installer again as administrator, or check that CABLE Input and CABLE Output are enabled in the Windows Sound settings.",
                    );
                }
                if rec.restart_deferred {
                    return d(SetupState::WaitingForRestart, "");
                }
                if rec.install_finished {
                    return d(SetupState::RestartRequired, "");
                }
                return d(SetupState::InstallationStarted, "");
            }
            if let Some(e) = &rec.last_error {
                return d(if rec.website_only { SetupState::NotInstalled } else { SetupState::DownloadFailed }, e);
            }
            if rec.download.is_some() {
                return d(SetupState::InstallerAvailable, "");
            }
            if rec.ever_ready {
                return d(SetupState::NotInstalled, "VB-CABLE was removed. Install it again to use the phone microphone.");
            }
            if *det == Detection::Unknown {
                return d(SetupState::NotInstalled, "");
            }
            d(SetupState::DownloadAvailable, "")
        }
    }
}

/// Everything the UI and REST show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupView {
    pub state: &'static str,
    pub step: u8,
    pub detail: String,
    pub progress_bytes: u64,
    pub progress_total: Option<u64>,
    pub download_path: String,
    pub download_pack: u32,
    pub verification: String,
    pub signer: String,
    pub official_page: &'static str,
    pub capture_name: String,
}

/// Opens files/folders for the user (Explorer). Injected so tests never
/// launch anything.
pub trait Shell: Send + Sync {
    fn open(&self, path: &Path) -> Result<(), String>;
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

struct Inner {
    rec: SetupRecord,
    det: Detection,
    job: Job,
    progress: (u64, Option<u64>),
    cancel: Option<Arc<AtomicBool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

pub struct SetupService {
    needs_cable: bool,
    record_path: PathBuf,
    downloads_dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
    log: Arc<dyn Fn(String) + Send + Sync>,
    boot: fn() -> Option<u64>,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn load_record(path: &Path) -> SetupRecord {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_record(path: &Path, rec: &SetupRecord) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(rec).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

impl SetupService {
    pub fn new(
        needs_cable: bool,
        data_dir: &Path,
        downloads_dir: PathBuf,
        boot: fn() -> Option<u64>,
        log: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        let record_path = data_dir.join(FILE_NAME);
        let mut rec = load_record(&record_path);
        dl::remove_stale_part(&downloads_dir);
        let file_ok = rec.download.as_ref().is_some_and(|d| dl::reverify_file(&d.path, &d.sha256, d.size).is_ok());
        let note = rec.apply(&Event::Startup { file_ok }, boot());
        let svc = Self {
            needs_cable,
            record_path,
            downloads_dir,
            inner: Arc::new(Mutex::new(Inner {
                rec,
                det: Detection::Unknown,
                job: Job::Idle,
                progress: (0, None),
                cancel: None,
                worker: None,
            })),
            log,
            boot,
        };
        if let Some(n) = note {
            (svc.log)(format!("vb-cable setup: {n}"));
        }
        if needs_cable {
            svc.persist();
        }
        svc
    }

    fn persist(&self) {
        let rec = self.inner.lock().map(|i| i.rec.clone()).unwrap_or_default();
        if let Err(e) = save_record(&self.record_path, &rec) {
            (self.log)(format!("vb-cable setup: could not save progress: {e}"));
        }
    }

    fn apply(&self, event: Event) {
        let note = {
            let Ok(mut inner) = self.inner.lock() else { return };
            inner.rec.apply(&event, (self.boot)())
        };
        if let Some(n) = note {
            (self.log)(format!("vb-cable setup: {n}"));
        }
        self.persist();
    }

    pub fn view(&self) -> SetupView {
        let inner = self.inner.lock().expect("setup lock");
        let derived = derive(self.needs_cable, &inner.rec, &inner.det, inner.job, (self.boot)());
        let dlr = inner.rec.download.clone().unwrap_or_default();
        SetupView {
            state: derived.state.as_str(),
            step: derived.state.step(),
            detail: derived.detail,
            progress_bytes: inner.progress.0,
            progress_total: inner.progress.1,
            download_path: dlr.path.display().to_string(),
            download_pack: dlr.pack,
            verification: match (inner.rec.download.as_ref(), dlr.pinned_checksum) {
                (None, _) => String::new(),
                (Some(_), true) => "sha256+authenticode".into(),
                (Some(_), false) => "authenticode".into(),
            },
            signer: dlr.signer,
            official_page: dl::OFFICIAL_PAGE,
            capture_name: match &inner.det {
                Detection::Ready { capture_name, .. } => capture_name.clone(),
                _ => String::new(),
            },
        }
    }

    pub fn state(&self) -> SetupState {
        let inner = self.inner.lock().expect("setup lock");
        derive(self.needs_cable, &inner.rec, &inner.det, inner.job, (self.boot)()).state
    }

    /// Feeds the latest endpoint discovery result (called by the device
    /// monitor; only changes are applied).
    pub fn on_detection(&self, det: Detection) {
        if !self.needs_cable {
            return;
        }
        let changed = self.inner.lock().map(|mut i| {
            let changed = i.det != det;
            i.det = det.clone();
            changed
        });
        if changed.unwrap_or(false) {
            self.apply(Event::Detected(det));
        }
    }

    /// Starts the verified download on a worker thread. Returns an error
    /// when a download already runs or the state does not allow one.
    pub fn start_download(&self, transport: Arc<dyn Transport>, verifier: Arc<dyn SignatureVerifier>) -> Result<(), String> {
        if !self.needs_cable {
            return Err("VB-CABLE is not used on this platform".into());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self.inner.lock().map_err(|_| "setup state poisoned")?;
            if inner.job != Job::Idle {
                return Err("a download is already running".into());
            }
            if matches!(inner.det, Detection::Ready { .. }) {
                return Err("VB-CABLE is already installed".into());
            }
            if let Some(old) = inner.worker.take() {
                let _ = old.join();
            }
            inner.job = Job::CheckingPage;
            inner.progress = (0, None);
            inner.cancel = Some(cancel.clone());
        }
        self.apply(Event::DownloadStarted);
        (self.log)(format!("vb-cable setup: checking {}", dl::OFFICIAL_PAGE));
        let inner = self.inner.clone();
        let dir = self.downloads_dir.clone();
        let log = self.log.clone();
        let record_path = self.record_path.clone();
        let boot = self.boot;
        let handle = std::thread::Builder::new()
            .name("vbcable-download".into())
            .spawn(move || {
                let outcome = run_download(&*transport, &*verifier, &dir, &cancel, &inner);
                let (event, line) = match outcome {
                    Ok(rec) => {
                        let line = format!("downloaded and verified {} ({} bytes, signer {})", rec.path.display(), rec.size, rec.signer);
                        (Event::DownloadSucceeded(rec), line)
                    }
                    Err(DownloadError::Cancelled) => (Event::DownloadCancelled, "download cancelled".to_string()),
                    Err(e @ (DownloadError::PageUnavailable(_) | DownloadError::NoPackageLink)) => {
                        let msg = e.to_string();
                        (Event::WebsiteOnly(msg.clone()), format!("{msg}; use the official website"))
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        (Event::DownloadFailed(msg.clone()), format!("download failed: {msg}"))
                    }
                };
                log(format!("vb-cable setup: {line}"));
                if let Ok(mut i) = inner.lock() {
                    i.rec.apply(&event, boot());
                    i.job = Job::Idle;
                    i.cancel = None;
                    if let Err(e) = save_record(&record_path, &i.rec) {
                        log(format!("vb-cable setup: could not save progress: {e}"));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        if let Ok(mut i) = self.inner.lock() {
            i.worker = Some(handle);
        }
        Ok(())
    }

    pub fn cancel_download(&self) -> bool {
        self.inner.lock().ok().and_then(|i| i.cancel.clone()).map(|c| c.store(true, Ordering::Release)).is_some()
    }

    /// Explicit user action only: re-verifies the archive, then asks
    /// Explorer to open it. The installer itself is started by the user
    /// from there (UAC prompts as usual); the bridge never runs it.
    pub fn open_installer(&self, shell: &dyn Shell) -> Result<(), String> {
        let rec = self.inner.lock().map_err(|_| "setup state poisoned")?.rec.download.clone();
        let rec = rec.ok_or("no verified VB-CABLE package has been downloaded")?;
        if let Err(e) = dl::reverify_file(&rec.path, &rec.sha256, rec.size) {
            self.apply(Event::Startup { file_ok: false });
            return Err(e);
        }
        shell.open(&rec.path)?;
        self.apply(Event::InstallerOpened { boot: (self.boot)(), now: now_unix() });
        (self.log)(format!("vb-cable setup: opened {} for the user", rec.path.display()));
        Ok(())
    }

    pub fn reveal_download(&self, shell: &dyn Shell) -> Result<(), String> {
        let rec = self.inner.lock().map_err(|_| "setup state poisoned")?.rec.download.clone();
        let rec = rec.ok_or("no VB-CABLE package has been downloaded")?;
        shell.reveal(&rec.path)
    }

    pub fn install_finished(&self) {
        self.apply(Event::InstallFinished);
    }
    pub fn restart_later(&self) {
        self.apply(Event::RestartLater);
    }
    pub fn start_over(&self) {
        self.apply(Event::StartOver);
    }

    /// Stops a running download (app shutdown) and waits for the worker.
    pub fn shutdown(&self) {
        self.cancel_download();
        let worker = self.inner.lock().ok().and_then(|mut i| i.worker.take());
        if let Some(w) = worker {
            let _ = w.join();
        }
    }

    #[cfg(test)]
    fn wait_idle(&self) {
        for _ in 0..500 {
            if self.inner.lock().unwrap().job == Job::Idle {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let w = self.inner.lock().unwrap().worker.take();
        if let Some(w) = w {
            w.join().unwrap();
        }
    }
}

fn run_download(
    transport: &dyn Transport,
    verifier: &dyn SignatureVerifier,
    dir: &Path,
    cancel: &AtomicBool,
    inner: &Arc<Mutex<Inner>>,
) -> Result<DownloadRecord, DownloadError> {
    let offer: Offer = dl::check_official_page(transport, cancel)?;
    if let Ok(mut i) = inner.lock() {
        i.job = Job::Downloading;
    }
    let mut on_progress = |n: u64, total: Option<u64>| {
        if let Ok(mut i) = inner.lock() {
            i.progress = (n, total);
            if total.is_some_and(|t| n >= t) {
                i.job = Job::Verifying;
            }
        }
    };
    let (path, v) = dl::download(transport, &offer, dir, cancel, verifier, &mut on_progress)?;
    Ok(DownloadRecord {
        path,
        pack: offer.pack,
        sha256: v.sha256,
        size: v.size,
        signer: v.signer,
        pinned_checksum: v.verification == Verification::PinnedChecksumAndSignature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::pkg::test_zip;
    use crate::audio::vbcable_download::mock::*;
    use crate::audio::vbcable_download::{OFFICIAL_PAGE, PACKAGE_PREFIX};

    const BOOT_A: u64 = 1_800_000_000;
    const BOOT_B: u64 = BOOT_A + 3_600;

    fn ready() -> Detection {
        Detection::Ready { render_id: "{r1}".into(), capture_id: "{c1}".into(), capture_name: "CABLE Output (VB-Audio Virtual Cable)".into() }
    }
    fn st(rec: &SetupRecord, det: &Detection, boot: u64) -> SetupState {
        derive(true, rec, det, Job::Idle, Some(boot)).state
    }

    #[test]
    fn linux_and_other_platforms_never_need_the_cable() {
        assert_eq!(derive(false, &SetupRecord::default(), &Detection::NotInstalled, Job::Idle, None).state, SetupState::NotRequired);
    }

    #[test]
    fn already_working_cable_is_ready_without_any_tutorial_step() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::Detected(ready()), Some(BOOT_A));
        assert_eq!(st(&rec, &ready(), BOOT_A), SetupState::Ready);
        assert_eq!(SetupState::Ready.step(), 6);
    }

    #[test]
    fn full_happy_path_requires_detection_not_installer_exit() {
        let mut rec = SetupRecord::default();
        let det = Detection::NotInstalled;
        assert_eq!(st(&rec, &det, BOOT_A), SetupState::DownloadAvailable);
        rec.apply(&Event::DownloadStarted, Some(BOOT_A));
        assert_eq!(derive(true, &rec, &det, Job::Downloading, Some(BOOT_A)).state, SetupState::Downloading);
        assert_eq!(derive(true, &rec, &det, Job::Verifying, Some(BOOT_A)).state, SetupState::Downloaded);
        rec.apply(&Event::DownloadSucceeded(DownloadRecord { pack: 46, ..Default::default() }), Some(BOOT_A));
        assert_eq!(st(&rec, &det, BOOT_A), SetupState::InstallerAvailable);
        rec.apply(&Event::InstallerOpened { boot: Some(BOOT_A), now: BOOT_A + 60 }, Some(BOOT_A));
        assert_eq!(st(&rec, &det, BOOT_A + 30), SetupState::InstallationStarted, "installer running is not success");
        rec.apply(&Event::InstallFinished, Some(BOOT_A));
        assert_eq!(st(&rec, &det, BOOT_A), SetupState::RestartRequired, "installer done is still not success");
        // Endpoints appear before the restart: usable, restart still advised.
        assert_eq!(st(&rec, &ready(), BOOT_A), SetupState::DeviceDetected);
        // After restarting, detection completes the flow.
        rec.apply(&Event::Detected(ready()), Some(BOOT_B));
        assert_eq!(st(&rec, &ready(), BOOT_B), SetupState::Ready);
        assert!(rec.installer_opened_boot.is_none());
    }

    #[test]
    fn restart_later_is_quiet_and_survives_app_restarts() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::InstallerOpened { boot: Some(BOOT_A), now: BOOT_A }, Some(BOOT_A));
        rec.apply(&Event::RestartLater, Some(BOOT_A));
        let json = serde_json::to_string(&rec).unwrap();
        let mut reloaded: SetupRecord = serde_json::from_str(&json).unwrap();
        reloaded.apply(&Event::Startup { file_ok: true }, Some(BOOT_A + 10));
        assert_eq!(st(&reloaded, &Detection::NotInstalled, BOOT_A + 10), SetupState::WaitingForRestart);
        // Late device (no restart needed after all).
        assert_eq!(st(&reloaded, &ready(), BOOT_A + 20), SetupState::DeviceDetected);
    }

    #[test]
    fn no_device_after_restart_is_an_explained_error_with_start_over() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::InstallerOpened { boot: Some(BOOT_A), now: BOOT_A }, Some(BOOT_A));
        rec.apply(&Event::InstallFinished, Some(BOOT_A));
        let d = derive(true, &rec, &Detection::NotInstalled, Job::Idle, Some(BOOT_B));
        assert_eq!(d.state, SetupState::Error);
        assert!(d.detail.contains("not detected after restarting"));
        rec.apply(&Event::StartOver, Some(BOOT_B));
        assert_eq!(st(&rec, &Detection::NotInstalled, BOOT_B), SetupState::DownloadAvailable);
    }

    #[test]
    fn interrupted_download_and_vanished_file_are_reported_on_startup() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::DownloadStarted, Some(BOOT_A));
        let note = rec.apply(&Event::Startup { file_ok: true }, Some(BOOT_A));
        assert!(note.unwrap().contains("interrupted"));
        assert_eq!(st(&rec, &Detection::NotInstalled, BOOT_A), SetupState::DownloadFailed);
        let mut rec = SetupRecord { download: Some(DownloadRecord::default()), ..Default::default() };
        rec.apply(&Event::Startup { file_ok: false }, Some(BOOT_A));
        assert!(rec.download.is_none());
        assert_eq!(st(&rec, &Detection::NotInstalled, BOOT_A), SetupState::DownloadAvailable);
    }

    #[test]
    fn removal_reinstall_and_endpoint_changes() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::Detected(ready()), Some(BOOT_A));
        let note = rec.apply(&Event::Detected(Detection::NotInstalled), Some(BOOT_A));
        assert!(note.unwrap().contains("no longer installed"));
        let d = derive(true, &rec, &Detection::NotInstalled, Job::Idle, Some(BOOT_A));
        assert_eq!(d.state, SetupState::NotInstalled);
        assert!(d.detail.contains("removed"));
        let new_ids = Detection::Ready { render_id: "{r2}".into(), capture_id: "{c2}".into(), capture_name: "CABLE Output".into() };
        rec.apply(&Event::Detected(ready()), Some(BOOT_A));
        let note = rec.apply(&Event::Detected(new_ids.clone()), Some(BOOT_A));
        assert!(note.unwrap().contains("changed"));
        assert_eq!(st(&rec, &new_ids, BOOT_A), SetupState::Ready);
    }

    #[test]
    fn disabled_pin_and_discovery_failure_are_distinct() {
        let rec = SetupRecord::default();
        assert_eq!(st(&rec, &Detection::Unavailable("CABLE Output is disabled".into()), BOOT_A), SetupState::Unavailable);
        assert_eq!(st(&rec, &Detection::Failed("audio service stopped".into()), BOOT_A), SetupState::Error);
    }

    #[test]
    fn website_only_when_page_has_no_package() {
        let mut rec = SetupRecord::default();
        rec.apply(&Event::DownloadStarted, None);
        rec.apply(&Event::WebsiteOnly("no link".into()), None);
        assert_eq!(st(&rec, &Detection::NotInstalled, BOOT_A), SetupState::NotInstalled);
    }

    struct RecordingShell(Mutex<Vec<String>>);
    impl Shell for RecordingShell {
        fn open(&self, p: &Path) -> Result<(), String> {
            self.0.lock().unwrap().push(format!("open {}", p.display()));
            Ok(())
        }
        fn reveal(&self, p: &Path) -> Result<(), String> {
            self.0.lock().unwrap().push(format!("reveal {}", p.display()));
            Ok(())
        }
    }

    fn service(tag: &str) -> (SetupService, PathBuf) {
        let root = std::env::temp_dir().join(format!("cbpp_setup_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let svc = SetupService::new(true, &root.join("data"), root.join("Downloads"), || Some(BOOT_A), Arc::new(|_| {}));
        (svc, root)
    }

    #[test]
    fn service_downloads_opens_only_on_request_and_persists() {
        let (svc, root) = service("svc");
        svc.on_detection(Detection::NotInstalled);
        assert_eq!(svc.state(), SetupState::DownloadAvailable);
        let zip = test_zip::build(&[("Setup64.exe", b"MZ\x90\x00setup")]);
        let page = format!("<a href=\"{PACKAGE_PREFIX}47.zip\">x</a>").into_bytes();
        let t = Arc::new(MockTransport::new().ok(OFFICIAL_PAGE, page).ok(&format!("{PACKAGE_PREFIX}47.zip"), zip));
        svc.start_download(t.clone(), Arc::new(vendor())).unwrap();
        svc.wait_idle();
        assert_eq!(svc.state(), SetupState::InstallerAvailable);
        assert_eq!(t.requested.lock().unwrap()[0], OFFICIAL_PAGE, "the flow starts at the official page");
        let v = svc.view();
        assert_eq!(v.verification, "authenticode");
        assert!(v.download_path.ends_with("VBCABLE_Driver_Pack47.zip"));
        let shell = RecordingShell(Mutex::new(Vec::new()));
        assert!(shell.0.lock().unwrap().is_empty(), "nothing opens without a click");
        svc.open_installer(&shell).unwrap();
        assert_eq!(svc.state(), SetupState::InstallationStarted);
        assert_eq!(shell.0.lock().unwrap().len(), 1);
        // Reload from disk: progress survives an app restart.
        let again = SetupService::new(true, &root.join("data"), root.join("Downloads"), || Some(BOOT_A), Arc::new(|_| {}));
        again.on_detection(Detection::NotInstalled);
        assert_eq!(again.state(), SetupState::InstallationStarted);
        // Tampered archive: refused, back to downloading.
        std::fs::write(&v.download_path, b"evil").unwrap();
        assert!(again.open_installer(&shell).is_err());
        assert_eq!(shell.0.lock().unwrap().len(), 1, "a changed file is never opened");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn service_reports_failures_and_rejects_parallel_or_needless_downloads() {
        let (svc, root) = service("fail");
        svc.on_detection(Detection::NotInstalled);
        let page = format!("<a href=\"{PACKAGE_PREFIX}47.zip\">x</a>").into_bytes();
        let t = Arc::new(MockTransport::new().ok(OFFICIAL_PAGE, page).ok(&format!("{PACKAGE_PREFIX}47.zip"), b"<html/>".to_vec()));
        svc.start_download(t.clone(), Arc::new(vendor())).unwrap();
        svc.wait_idle();
        assert_eq!(svc.state(), SetupState::DownloadFailed);
        assert!(svc.view().detail.contains("not a valid package"));
        svc.on_detection(ready());
        assert!(svc.start_download(t, Arc::new(vendor())).is_err(), "no download when the cable works");
        assert_eq!(svc.state(), SetupState::Ready);
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! A real PulseAudio-compatible recording source backed by a private FIFO.
//!
//! The caller supplies decoded 48 kHz mono signed 16-bit little-endian PCM.
//! `module-pipe-source` publishes a source, not a monitor of a playback sink:
//! it cannot accidentally play phone speech through the PC's speakers.
//! No default-device setting is changed. The caller owns this object only while
//! the microphone is explicitly enabled. `pactl` and a server supporting the
//! module are required; errors are returned rather than claiming an active mic.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const FRAME_BYTES: usize = 1920; // 20 ms at 48 kHz mono s16le
const O_NONBLOCK: i32 = 0o4000;
const F_SETPIPE_SZ: i32 = 1031;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }

/// A created OS source. Drop unloads only this instance's module.
pub struct LinuxVirtualMic {
    dir: PathBuf,
    fifo: File,
    source_name: String,
    module_id: String,
    dropped_frames: u64,
}

fn pactl(args: &[&str]) -> io::Result<Output> {
    let result = Command::new("pactl").args(args).output()?;
    if result.status.success() { return Ok(result); }
    Err(io::Error::new(io::ErrorKind::Other,
        format!("pactl {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&result.stderr).trim())))
}

fn output_text(output: Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

impl LinuxVirtualMic {
    /// Creates one private source without touching the user's default source.
    pub fn create() -> io::Result<Self> {
        // Fail before creating anything if the server or utility is absent.
        let previous_default = output_text(pactl(&["get-default-source"])?);
        reap_stale_sources();
        let mut selected = None;
        for _ in 0..16 {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let stem = format!("cbpp_mic_{}_{}", std::process::id(), id);
            // A private parent protects the FIFO even though PulseAudio's
            // module creates the FIFO itself with mode 0666.
            let dir = PathBuf::from("/tmp").join(&stem);
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => { selected = Some((stem, dir)); break; }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (source_name, dir) = selected.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "cannot allocate private audio directory"))?;
        let fifo_path = dir.join("audio");
        let source_arg = format!("source_name={source_name}");
        let file_arg = format!("file={}", fifo_path.display());
        let result = pactl(&["load-module", "module-pipe-source", &source_arg, &file_arg,
            "format=s16le", "rate=48000", "channels=1",
            "source_properties=device.description=Cardboard_Phone_Microphone"]);
        let module_id = match result {
            Ok(out) => output_text(out),
            Err(e) => { let _ = fs::remove_dir_all(&dir); return Err(e); }
        };
        // Module ids are untrusted process output; never pass a non-numeric
        // argument to unload-module (which also accepts module names).
        if module_id.is_empty() || !module_id.bytes().all(|b| b.is_ascii_digit()) {
            let _ = fs::remove_dir_all(&dir);
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid PulseAudio module id"));
        }
        let setup = (|| {
            let metadata = fs::symlink_metadata(&fifo_path)?;
            if !metadata.file_type().is_fifo() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "audio endpoint is not a FIFO"));
            }
            let fifo = OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(&fifo_path)?;
            // Bound the kernel queue to about 43 ms (Linux minimum is one page).
            // If this is unsupported, fail instead of silently buffering stale audio.
            let size = unsafe { fcntl(fifo.as_raw_fd(), F_SETPIPE_SZ, 4096) };
            if size < 0 || size > 4096 {
                return Err(io::Error::new(io::ErrorKind::Other, "cannot bound microphone FIFO"));
            }
            // Some server policies auto-select new sources. Do not retain a
            // virtual device if doing so would silently replace the user's mic.
            let current_default = output_text(pactl(&["get-default-source"])?);
            if current_default != previous_default {
                return Err(io::Error::new(io::ErrorKind::Other, "audio server changed the default input while creating the source"));
            }
            Ok(fifo)
        })();
        match setup {
            Ok(fifo) => Ok(Self { dir, fifo, source_name, module_id, dropped_frames: 0 }),
            Err(e) => {
                let _ = pactl(&["unload-module", &module_id]);
                let _ = fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    pub fn source_name(&self) -> &str { &self.source_name }
    pub fn dropped_frames(&self) -> u64 { self.dropped_frames }

    /// Nonblocking, atomic 20 ms write. Returns false when the bounded pipe
    /// is full; a slow application must never delay decoding/network threads.
    pub fn write_frame(&mut self, pcm: &[u8]) -> io::Result<bool> {
        if pcm.len() != FRAME_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected 20 ms of 48 kHz mono s16le"));
        }
        match self.fifo.write(pcm) {
            Ok(n) if n == pcm.len() => Ok(true),
            Ok(_) => Err(io::Error::new(io::ErrorKind::WriteZero, "partial microphone FIFO write")),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.dropped_frames = self.dropped_frames.saturating_add(1);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

/// Parses `cbpp_mic_{pid}_{n}` and returns the owning pid.
fn owner_pid(source_name: &str) -> Option<u32> {
    let rest = source_name.strip_prefix("cbpp_mic_")?;
    let (pid, n) = rest.split_once('_')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) { return None; }
    pid.parse().ok()
}

/// Unloads sources left behind by a bridge process that no longer exists
/// (crash, SIGKILL): without this every crash would leak one more
/// "Cardboard Phone Microphone" entry into the user's device list.
fn reap_stale_sources() {
    let Ok(out) = pactl(&["list", "short", "modules"]) else { return };
    for line in output_text(out).lines() {
        let mut fields = line.split('\t');
        let (Some(id), Some("module-pipe-source"), Some(args)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if !id.bytes().all(|b| b.is_ascii_digit()) { continue; }
        let Some(name) = args.split_whitespace().find_map(|a| a.strip_prefix("source_name=")) else { continue };
        let Some(pid) = owner_pid(name) else { continue };
        if pid == std::process::id() || PathBuf::from(format!("/proc/{pid}")).exists() { continue; }
        let _ = pactl(&["unload-module", id]);
        let _ = fs::remove_dir_all(PathBuf::from("/tmp").join(name));
    }
}

impl Drop for LinuxVirtualMic {
    fn drop(&mut self) {
        // A restarted daemon may reuse numeric IDs. Verify both the module type
        // and this instance's unique source name before unloading anything.
        if let Ok(out) = pactl(&["list", "short", "modules"]) {
            let listing = output_text(out);
            let ours = listing.lines().any(|line| {
                let mut fields = line.split('\t');
                fields.next() == Some(self.module_id.as_str())
                    && fields.next() == Some("module-pipe-source")
                    && fields.next().map_or(false, |args| args.split_whitespace().any(|s| s == format!("source_name={}", self.source_name)))
            });
            if ours { let _ = pactl(&["unload-module", &self.module_id]); }
        }
        let _ = fs::remove_file(self.dir.join("audio"));
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::owner_pid;

    #[test]
    fn owner_pid_only_matches_our_naming_scheme() {
        assert_eq!(owner_pid("cbpp_mic_1234_0"), Some(1234));
        assert_eq!(owner_pid("cbpp_mic_1234_x"), None);
        assert_eq!(owner_pid("cbpp_mic_1234"), None);
        assert_eq!(owner_pid("alsa_input.pci"), None);
    }
}

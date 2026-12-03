//! Windows side of the phone microphone: the bundled KMDF+ACX virtual
//! microphone driver (`third_party/acxmic`, MIT — see NOTICE) exposes a real
//! "Cardboard++ Phone Microphone" recording endpoint. The bridge opens the
//! driver's control device and writes decoded 48 kHz mono s16le PCM; every
//! application that records from the endpoint receives it. The driver bounds
//! its own ring (it drops when the writer runs ahead and reports underruns
//! when a reader drains it) so this side stays a plain nonblocking producer.
//!
//! The driver is installed separately (elevated installer step, see
//! `scripts/install-vad.ps1`); when the control device does not exist the
//! bridge reports the state instead of pretending the microphone works.
use std::io;

/// Kernel control device exposed by the driver (`\\.\CbppPhoneMic`).
const CONTROL_DEVICE: &str = r"\\.\CbppPhoneMic";
/// Endpoint label, kept in sync with the driver INF strings.
pub const ENDPOINT_NAME: &str = "Cardboard++ Phone Microphone";
/// Driver contract: 48 kHz mono s16le, at most this many bytes per write.
pub const MAX_WRITE_BYTES: usize = 16_384;
pub const SAMPLE_RATE: u32 = 48_000;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const INVALID_HANDLE_VALUE: isize = -1;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;

// FILE_DEVICE_UNKNOWN, METHOD_BUFFERED (see third_party/acxmic include/padmic_public.h).
const fn padmic_ctl(code: u32, access: u32) -> u32 {
    (0x22 << 16) | (access << 14) | (code << 2)
}
const IOCTL_PADMIC_GET_STATUS: u32 = padmic_ctl(0x800, 1);
const IOCTL_PADMIC_RESET: u32 = padmic_ctl(0x801, 2);

// Driver status layout (padmic_public.h, v2). Only the fields the bridge
// reports are parsed; the buffer always covers the full v2 struct.
const STATUS_V2_BYTES: usize = 144;

extern "system" {
    fn CreateFileW(
        name: *const u16, access: u32, share: u32, security: *const core::ffi::c_void,
        disposition: u32, flags: u32, template: isize,
    ) -> isize;
    fn WriteFile(
        handle: isize, buffer: *const u8, bytes: u32, written: *mut u32, overlapped: *const core::ffi::c_void,
    ) -> i32;
    fn DeviceIoControl(
        handle: isize, code: u32, in_buf: *const core::ffi::c_void, in_bytes: u32,
        out_buf: *mut core::ffi::c_void, out_bytes: u32, ret: *mut u32, overlapped: *const core::ffi::c_void,
    ) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> i32;
}

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError() })
}

/// Diagnostics snapshot from the driver (IOCTL_PADMIC_GET_STATUS).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VadStatus {
    pub version: u32,
    pub ring_fill_samples: u32,
    pub streams_running: u32,
    pub primed: bool,
    pub underruns: u32,
    pub drops: u32,
    pub samples_written: u64,
    pub samples_read: u64,
}

/// One open control-device session. Exclusive: a second writer (another
/// bridge instance) fails with a sharing violation instead of mixing audio.
pub struct WindowsVad {
    handle: isize,
}

impl WindowsVad {
    /// Opens `\\.\CbppPhoneMic`. `ErrorKind::NotFound` means the driver is
    /// not installed; `ErrorKind::PermissionDenied` maps to sharing/permission
    /// failures (another writer already owns the device).
    pub fn open() -> io::Result<Self> {
        let mut path: Vec<u16> = CONTROL_DEVICE.encode_utf16().collect();
        path.push(0);
        let handle = unsafe {
            // GET_STATUS is a FILE_READ_ACCESS IOCTL, RESET and writes need
            // FILE_WRITE_ACCESS: the handle must carry both.
            CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, 0)
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = last_error();
            let kind = match err.raw_os_error() {
                Some(ERROR_FILE_NOT_FOUND) | Some(ERROR_PATH_NOT_FOUND) => io::ErrorKind::NotFound,
                Some(ERROR_ACCESS_DENIED) | Some(ERROR_SHARING_VIOLATION) => io::ErrorKind::PermissionDenied,
                _ => io::ErrorKind::Other,
            };
            return Err(io::Error::new(kind, format!("open {CONTROL_DEVICE}: {err}")));
        }
        Ok(Self { handle })
    }

    pub fn endpoint_name(&self) -> &'static str { ENDPOINT_NAME }

    /// Writes one chunk of s16le mono PCM. The driver drops when its bounded
    /// ring is full, so a full write always completes quickly; Ok(true) means
    /// the driver accepted the bytes (they may replace older audio).
    pub fn write_frame(&mut self, pcm: &[u8]) -> io::Result<bool> {
        if pcm.is_empty() || pcm.len() > MAX_WRITE_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("pcm chunk {} outside 1..={MAX_WRITE_BYTES}", pcm.len())));
        }
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(self.handle, pcm.as_ptr(), pcm.len() as u32, &mut written, std::ptr::null())
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(written == pcm.len() as u32)
    }

    /// Reads the driver's counters; failures are non-fatal diagnostics.
    pub fn status(&self) -> io::Result<VadStatus> {
        let mut buf = [0u8; STATUS_V2_BYTES];
        let mut ret: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                self.handle, IOCTL_PADMIC_GET_STATUS, std::ptr::null(), 0,
                buf.as_mut_ptr() as *mut core::ffi::c_void, buf.len() as u32,
                &mut ret, std::ptr::null(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        let n = (ret as usize).min(buf.len());
        let read_u32 = |off: usize| -> u32 {
            if off + 4 > n { return 0; }
            u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
        };
        let read_u64 = |off: usize| -> u64 {
            if off + 8 > n { return 0; }
            u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
        };
        Ok(VadStatus {
            version: read_u32(0),
            ring_fill_samples: read_u32(4),
            streams_running: read_u32(8),
            primed: read_u32(12) != 0,
            underruns: read_u32(16),
            drops: read_u32(20),
            samples_written: read_u64(24),
            samples_read: read_u64(32),
        })
    }

    /// Empties the ring (stream restart: never replay old speech).
    pub fn reset(&self) -> io::Result<()> {
        let mut ret: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                self.handle, IOCTL_PADMIC_RESET, std::ptr::null(), 0,
                std::ptr::null_mut(), 0, &mut ret, std::ptr::null(),
            )
        };
        if ok == 0 { Err(last_error()) } else { Ok(()) }
    }
}

impl Drop for WindowsVad {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.handle); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_reports_missing_driver_as_not_found() {
        // No kernel driver in the test environment: the open must fail with
        // a NotFound io error, never a panic or a fake success.
        if cfg!(windows) {
            // On a Windows runner without the driver installed this holds;
            // with the driver present the open may legitimately succeed.
            match WindowsVad::open() {
                Err(e) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
                Ok(v) => assert_eq!(v.endpoint_name(), ENDPOINT_NAME),
            }
        }
    }

    #[test]
    fn ioctl_constants_match_the_driver_contract() {
        assert_eq!(IOCTL_PADMIC_GET_STATUS, (0x22 << 16) | (1 << 14) | (0x800 << 2));
        assert_eq!(IOCTL_PADMIC_RESET, (0x22 << 16) | (2 << 14) | (0x801 << 2));
    }
}

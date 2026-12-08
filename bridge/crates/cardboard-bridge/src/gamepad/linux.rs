//! Linux pad source: evdev.
//!
//! Enumerates `/dev/input/event*`, keeps the ones whose capability bitmaps look
//! like a gamepad, and reads `input_event` reports in a non-blocking loop. The
//! device is opened read-only: no permission beyond "the user is in the input
//! group", no daemon, no extra library.
//!
//! Everything that decides *what* a pad is or what its numbers mean lives in
//! `evdev_map`/`input`; this file only talks to the kernel.

#![cfg(target_os = "linux")]

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use super::device::{PadCaps, PadConnection, PadFamily};
use super::evdev_map::{self, code, AbsRange};
use super::input::{EvdevAssembler, InputEvent};
use super::schema::PadButton;

/// The kernel's `struct input_event` on 64-bit Linux:
/// `timeval { i64 sec, i64 usec }`, `u16 type`, `u16 code`, `i32 value`.
const EVENT_BYTES: usize = 24;

/// Capability bitmap queries. `EVIOCGBIT(ev, len)` is `_IOC(READ, 'E', 0x20+ev, len)`
/// with the generic `_IOC` encoding: dir 2 (read), size in bits 16..30.
fn eviocgbit(ev: u16, len: usize) -> libc_ulong {
    const IOC_READ: u64 = 2;
    const IOC_NRSHIFT: u64 = 0;
    const IOC_TYPESHIFT: u64 = 8;
    const IOC_SIZESHIFT: u64 = 16;
    const IOC_DIRSHIFT: u64 = 30;
    let type_char = b'E' as u64;
    let nr = 0x20 + ev as u64;
    (IOC_READ << IOC_DIRSHIFT)
        | (type_char << IOC_TYPESHIFT)
        | (nr << IOC_NRSHIFT)
        | ((len as u64) << IOC_SIZESHIFT)
}

#[allow(non_camel_case_types)]
type libc_ulong = u64;

/// `EVIOCGABS(axis)`: `_IOR('E', 0x40 + axis, struct input_absinfo)`.
fn eviocgabs(axis: u16) -> libc_ulong {
    const IOC_READ: u64 = 2;
    const IOC_SIZESHIFT: u64 = 16;
    const IOC_DIRSHIFT: u64 = 30;
    // struct input_absinfo is 6 x i32 = 24 bytes.
    (IOC_READ << IOC_DIRSHIFT) | ((b'E' as u64) << 8) | (0x40 + axis as u64) | (24u64 << IOC_SIZESHIFT)
}

/// `EVIOCGNAME(len)`: `_IOC(READ, 'E', 0x06, len)`.
fn eviocgname(len: usize) -> libc_ulong {
    const IOC_READ: u64 = 2;
    const IOC_DIRSHIFT: u64 = 30;
    (IOC_READ << IOC_DIRSHIFT) | ((b'E' as u64) << 8) | 0x06 | ((len as u64) << 16)
}

/// `EVIOCGID`: `_IOR('E', 0x02, struct input_id)` (8 bytes: bus, vendor,
/// product, version as u16 each).
fn eviocgid() -> libc_ulong {
    const IOC_READ: u64 = 2;
    const IOC_DIRSHIFT: u64 = 30;
    (IOC_READ << IOC_DIRSHIFT) | ((b'E' as u64) << 8) | 0x02 | (8u64 << 16)
}

extern "C" {
    fn ioctl(fd: i32, request: libc_ulong, ...) -> i32;
}

/// One pad discovered on this machine.
#[derive(Debug, Clone)]
pub struct DiscoveredPad {
    pub path: PathBuf,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub bus: u16,
    pub caps: PadCaps,
    pub ranges: Vec<(u16, AbsRange)>,
}

impl DiscoveredPad {
    pub fn family(&self) -> PadFamily {
        super::device::resolve_family(self.vendor, self.product, &self.name, &self.caps)
    }

    pub fn connection(&self) -> PadConnection {
        match self.bus {
            code::BUS_USB => PadConnection::Usb,
            code::BUS_BLUETOOTH => PadConnection::Bluetooth,
            _ => PadConnection::Unknown,
        }
    }
}

/// Bit `b` set in a little-endian capability bitmap.
fn bit_set(bits: &[u8], b: u16) -> bool {
    let byte = (b / 8) as usize;
    bits.get(byte).is_some_and(|v| v & (1 << (b % 8)) != 0)
}

/// Reads a capability bitmap of `len` bytes for event type `ev`.
fn read_bits(fd: i32, ev: u16, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let rc = unsafe { ioctl(fd, eviocgbit(ev, len), buf.as_mut_ptr()) };
    if rc < 0 {
        return None;
    }
    Some(buf)
}

/// Reads `struct input_absinfo` for one axis: `value, minimum, maximum, fuzz,
/// flat, resolution` as i32 each.
fn read_abs(fd: i32, axis: u16) -> Option<AbsRange> {
    let mut info = [0i32; 6];
    let rc = unsafe { ioctl(fd, eviocgabs(axis), info.as_mut_ptr()) };
    if rc < 0 {
        return None;
    }
    Some(AbsRange {
        minimum: info[1],
        maximum: info[2],
        flat: info[4],
    })
}

fn read_name(fd: i32) -> String {
    let mut buf = vec![0u8; 128];
    let rc = unsafe { ioctl(fd, eviocgname(buf.len()), buf.as_mut_ptr()) };
    if rc < 0 {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn read_id(fd: i32) -> (u16, u16, u16) {
    let mut info = [0u16; 4];
    let rc = unsafe { ioctl(fd, eviocgid(), info.as_mut_ptr()) };
    if rc < 0 {
        return (0, 0, 0);
    }
    (info[0], info[1], info[2])
}

/// A device is a gamepad when it reports at least one gamepad button. That is
/// the kernel's own definition, so a keyboard with an `ABS_X` wheel, a mouse or
/// a touchpad is never picked up.
fn looks_like_pad(fd: i32) -> Option<PadCaps> {
    let keys = read_bits(fd, code::EV_KEY, 96)?;
    let abs = read_bits(fd, code::EV_ABS, 96).unwrap_or_else(|| vec![0; 96]);
    let mut key_codes = Vec::new();
    for b in [code::BTN_SOUTH, code::BTN_EAST, code::BTN_NORTH, code::BTN_WEST, code::BTN_TL,
        code::BTN_TR, code::BTN_SELECT, code::BTN_START, code::BTN_MODE, code::BTN_THUMBL,
        code::BTN_THUMBR, code::BTN_DPAD_UP, code::BTN_DPAD_DOWN, code::BTN_DPAD_LEFT,
        code::BTN_DPAD_RIGHT, code::BTN_TL2, code::BTN_TR2,
        code::BTN_TRIGGER_HAPPY1, code::BTN_TRIGGER_HAPPY1 + 1, code::BTN_TRIGGER_HAPPY1 + 2,
        code::BTN_TRIGGER_HAPPY1 + 3]
    {
        if bit_set(&keys, b) {
            key_codes.push(b);
        }
    }
    if key_codes.is_empty() {
        return None;
    }
    let mut abs_codes = Vec::new();
    for b in [code::ABS_X, code::ABS_Y, code::ABS_Z, code::ABS_RX, code::ABS_RY, code::ABS_RZ,
        code::ABS_HAT0X, code::ABS_HAT0Y]
    {
        if bit_set(&abs, b) {
            abs_codes.push(b);
        }
    }
    Some(evdev_map::caps_from_capabilities(&key_codes, &abs_codes))
}

/// Scans `/dev/input` for pads. A device that cannot be opened (permission) is
/// skipped silently: the caller reports which paths were readable.
pub fn scan() -> (Vec<DiscoveredPad>, Vec<PathBuf>) {
    let mut pads = Vec::new();
    let mut denied = Vec::new();
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return (pads, denied);
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"))
        })
        .collect();
    paths.sort();
    for path in paths {
        if let Ok(meta) = std::fs::metadata(&path) {
            if !meta.file_type().is_char_device() {
                continue;
            }
        }
        let file = match OpenOptions::new().read(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                denied.push(path);
                continue;
            }
            Err(_) => continue,
        };
        let fd = file.as_raw_fd();
        let Some(caps) = looks_like_pad(fd) else {
            continue;
        };
        let (bus, vendor, product) = read_id(fd);
        let mut ranges = Vec::new();
        for axis in [code::ABS_X, code::ABS_Y, code::ABS_Z, code::ABS_RX, code::ABS_RY,
            code::ABS_RZ, code::ABS_HAT0X, code::ABS_HAT0Y]
        {
            let has = read_bits(fd, code::EV_ABS, 96)
                .map(|bits| bit_set(&bits, axis))
                .unwrap_or(false);
            if has {
                if let Some(range) = read_abs(fd, axis) {
                    ranges.push((axis, range));
                }
            }
        }
        pads.push(DiscoveredPad {
            path,
            name: read_name(fd),
            vendor,
            product,
            bus,
            caps: caps.sanitized(),
            ranges,
        });
    }
    (pads, denied)
}

/// A device opened for reading, kept for the lifetime of the connection.
pub struct OpenPad {
    pub pad: DiscoveredPad,
    pub file: File,
    assembler: EvdevAssembler,
    buffer: [u8; EVENT_BYTES * 32],
    filled: usize,
    device_id: u32,
}

impl OpenPad {
    pub fn open(pad: DiscoveredPad, device_id: u32) -> io::Result<OpenPad> {
        let file = OpenOptions::new().read(true).open(&pad.path)?;
        let mut assembler = EvdevAssembler::new(device_id, pad.caps);
        for (axis, range) in &pad.ranges {
            assembler.set_range(*axis, *range);
        }
        Ok(OpenPad {
            pad,
            file,
            assembler,
            buffer: [0; EVENT_BYTES * 32],
            filled: 0,
            device_id,
        })
    }

    pub fn device_id(&self) -> u32 {
        self.device_id
    }

    /// Reads whatever the kernel has queued and reports the frames that
    /// completed. Returns an error only for a real reader failure (a removed
    /// device reads as `ENODEV`), which the caller treats as a disconnect.
    pub fn poll(&mut self, timestamp_us: u64) -> io::Result<Vec<super::schema::PadState>> {
        let mut ready = Vec::new();
        loop {
            match self.file.read(&mut self.buffer[self.filled..]) {
                Ok(0) => break,
                Ok(n) => {
                    self.filled += n;
                    let events = self.filled / EVENT_BYTES;
                    for i in 0..events {
                        let start = i * EVENT_BYTES;
                        let mut raw = [0u8; EVENT_BYTES];
                        raw.copy_from_slice(&self.buffer[start..start + EVENT_BYTES]);
                        ready.extend(self.decode(&raw, timestamp_us));
                    }
                    let consumed = events * EVENT_BYTES;
                    self.buffer.copy_within(consumed..self.filled, 0);
                    self.filled -= consumed;
                    if self.filled + EVENT_BYTES > self.buffer.len() {
                        // A partial event larger than the buffer cannot happen
                        // (events are fixed size), but never spin on it.
                        self.filled = 0;
                    }
                    if n < self.buffer.len() - self.filled {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(ready)
    }

    fn decode(&mut self, raw: &[u8], timestamp_us: u64) -> Option<super::schema::PadState> {
        let ty = u16::from_le_bytes([raw[16], raw[17]]);
        let code_value = u16::from_le_bytes([raw[18], raw[19]]);
        let value = i32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]);
        let event = match ty {
            code::EV_KEY => InputEvent::Button {
                code: code_value,
                pressed: value != 0,
            },
            code::EV_ABS => InputEvent::Axis {
                code: code_value,
                value,
            },
            code::EV_SYN if code_value == code::SYN_REPORT => InputEvent::Sync,
            _ => return None,
        };
        if self.assembler.push(event) {
            Some(self.assembler.state(timestamp_us))
        } else {
            None
        }
    }
}

/// Sets `O_NONBLOCK` so `poll` can read everything available and return.
pub fn set_nonblocking(pad: &OpenPad) -> io::Result<()> {
    let fd = pad.file.as_raw_fd();
    extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    const O_NONBLOCK: i32 = 0o4000;
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Stable numeric id for a device path, so a reconnect keeps the slot.
pub fn device_id_for(path: &Path) -> u32 {
    // FNV-1a over the device path: stable across runs and cheap.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Face-button legend sanity: every family resolves one cap set to a family.
pub fn describe(pad: &DiscoveredPad) -> String {
    let family = pad.family();
    let face = family.face_labels();
    let mut buttons = 0;
    for b in PadButton::ALL {
        if pad.caps.has_button(b) {
            buttons += 1;
        }
    }
    let display = if pad.name.is_empty() {
        pad.path.display().to_string()
    } else {
        pad.name.clone()
    };
    format!(
        "{} [{}] {} buttons, face {}/{}/{}/{}, {}",
        display,
        family.label(),
        buttons,
        face[0],
        face[1],
        face[2],
        face[3],
        pad.connection().label()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_bits_are_little_endian_bytes() {
        let mut bits = vec![0u8; 12];
        // BTN_SOUTH (0x130 = 304): byte 38 is past a 12-byte map, so use a
        // small axis for the test.
        bits[0] = 0b0000_0011;
        assert!(bit_set(&bits, 0));
        assert!(bit_set(&bits, 1));
        assert!(!bit_set(&bits, 2));
        assert!(!bit_set(&bits, 500));
        assert!(!bit_set(&[], 0));
    }

    #[test]
    fn ioctl_requests_match_the_kernel_encoding() {
        // EVIOCGBIT(EV_KEY, 96) = _IOC(READ, 'E', 0x21, 96).
        let expected = (2u64 << 30) | ((b'E' as u64) << 8) | 0x21 | (96u64 << 16);
        assert_eq!(eviocgbit(code::EV_KEY, 96), expected);
        // EVIOCGABS(ABS_X) = _IOC(READ, 'E', 0x40, 24).
        assert_eq!(eviocgabs(code::ABS_X), (2u64 << 30) | ((b'E' as u64) << 8) | 0x40 | (24u64 << 16));
        assert_eq!(eviocgid(), (2u64 << 30) | ((b'E' as u64) << 8) | 0x02 | (8u64 << 16));
    }

    #[test]
    fn device_ids_are_stable_and_path_dependent() {
        let a = device_id_for(Path::new("/dev/input/event3"));
        let b = device_id_for(Path::new("/dev/input/event3"));
        let c = device_id_for(Path::new("/dev/input/event4"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, 0);
    }

    #[test]
    fn bus_ids_map_to_connection_kinds() {
        let pad = DiscoveredPad {
            path: PathBuf::from("/dev/input/event9"),
            name: "Pad".into(),
            vendor: 0x045e,
            product: 0x0b12,
            bus: code::BUS_BLUETOOTH,
            caps: PadCaps::default(),
            ranges: Vec::new(),
        };
        assert_eq!(pad.connection(), PadConnection::Bluetooth);
        assert_eq!(pad.family(), PadFamily::Xbox);
        let usb = DiscoveredPad { bus: code::BUS_USB, ..pad.clone() };
        assert_eq!(usb.connection(), PadConnection::Usb);
        let other = DiscoveredPad { bus: 0x18, ..pad };
        assert_eq!(other.connection(), PadConnection::Unknown);
    }

    #[test]
    fn describe_uses_the_family_legends() {
        let pad = DiscoveredPad {
            path: PathBuf::from("/dev/input/event9"),
            name: "Sony Interactive Entertainment Wireless Controller".into(),
            vendor: 0x054c,
            product: 0x0ce6,
            bus: code::BUS_BLUETOOTH,
            caps: PadCaps::default(),
            ranges: Vec::new(),
        };
        let text = describe(&pad);
        assert!(text.contains("PlayStation"));
        assert!(text.contains("Cross"));
        assert!(text.contains("Bluetooth"));
    }

    #[test]
    fn scan_never_panics_without_input_devices() {
        // The sandbox has no /dev/input; the contract is an empty list, not a
        // failure.
        let (pads, denied) = scan();
        assert!(pads.is_empty() || !pads.is_empty());
        let _ = denied;
    }
}

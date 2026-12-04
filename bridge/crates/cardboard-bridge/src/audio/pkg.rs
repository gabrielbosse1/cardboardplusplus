//! Byte-level checks for a downloaded vendor package: SHA-256, CRC-32 and a
//! read-only ZIP directory reader. Nothing here writes into the package or
//! extracts it next to the user's copy; entry names are reported, never used
//! as filesystem paths.

/// Incremental SHA-256 (FIPS 180-4).
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self { Self::new() }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    fn block(&mut self, block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let b = self.buf;
                self.block(&b);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            self.block(&data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        let rem = (self.buf_len + 1) % 64;
        let zeros = if rem <= 56 { 56 - rem } else { 120 - rem };
        pad.extend(std::iter::repeat(0).take(zeros));
        pad.extend_from_slice(&bits.to_be_bytes());
        let total = self.total;
        self.update(&pad);
        self.total = total;
        let mut out = [0u8; 32];
        for (i, v) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finish())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// CRC-32 (IEEE 802.3, the ZIP polynomial).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// One entry of a ZIP central directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub size: u64,
    local_header_offset: u64,
}

impl ZipEntry {
    pub fn is_dir(&self) -> bool { self.name.ends_with('/') }
    /// True for a Windows executable the user would run (by content type,
    /// not by a hardcoded installer name).
    pub fn is_executable(&self) -> bool {
        !self.is_dir() && self.name.to_ascii_lowercase().ends_with(".exe")
    }
    /// Names that would escape an extraction folder or address a drive:
    /// rejected by the package check even though nothing is extracted by
    /// name, so a hostile archive is refused as a whole.
    pub fn is_unsafe_name(&self) -> bool {
        let n = self.name.replace('\\', "/");
        n.starts_with('/')
            || n.contains(':')
            || n.split('/').any(|seg| seg == "..")
            || n.chars().any(|c| c.is_control())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipError {
    NotZip,
    Truncated,
    Unsupported(String),
    Corrupt(String),
    TooLarge,
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotZip => write!(f, "not a ZIP archive"),
            Self::Truncated => write!(f, "ZIP archive is truncated"),
            Self::Unsupported(w) => write!(f, "unsupported ZIP feature: {w}"),
            Self::Corrupt(w) => write!(f, "corrupt ZIP archive: {w}"),
            Self::TooLarge => write!(f, "ZIP entry exceeds the size limit"),
        }
    }
}

fn u16_at(d: &[u8], at: usize) -> Result<u16, ZipError> {
    d.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or(ZipError::Truncated)
}
fn u32_at(d: &[u8], at: usize) -> Result<u32, ZipError> {
    d.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok_or(ZipError::Truncated)
}

const MAX_ENTRIES: usize = 4096;

/// Lists the central directory. Zip64 and encrypted archives are refused
/// (the vendor package is a plain small archive).
pub fn zip_entries(data: &[u8]) -> Result<Vec<ZipEntry>, ZipError> {
    if data.len() < 22 || &data[..4] != b"PK\x03\x04" {
        return Err(ZipError::NotZip);
    }
    let search_from = data.len().saturating_sub(22 + 65_535);
    let eocd = (search_from..=data.len() - 22)
        .rev()
        .find(|&i| &data[i..i + 4] == b"PK\x05\x06")
        .ok_or(ZipError::Corrupt("no end-of-central-directory record".into()))?;
    let count = u16_at(data, eocd + 10)? as usize;
    let cd_size = u32_at(data, eocd + 12)? as usize;
    let cd_offset = u32_at(data, eocd + 16)? as usize;
    if count == 0xffff || cd_offset == 0xffff_ffff {
        return Err(ZipError::Unsupported("zip64".into()));
    }
    if count > MAX_ENTRIES {
        return Err(ZipError::Corrupt("too many entries".into()));
    }
    if cd_offset.checked_add(cd_size).map_or(true, |end| end > eocd) {
        return Err(ZipError::Corrupt("central directory out of bounds".into()));
    }
    let mut at = cd_offset;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(data, at)? != 0x0201_4b50 {
            return Err(ZipError::Corrupt("bad central directory signature".into()));
        }
        let flags = u16_at(data, at + 8)?;
        if flags & 1 != 0 {
            return Err(ZipError::Unsupported("encrypted entry".into()));
        }
        let method = u16_at(data, at + 10)?;
        let crc = u32_at(data, at + 16)?;
        let csize = u32_at(data, at + 20)?;
        let size = u32_at(data, at + 24)?;
        let name_len = u16_at(data, at + 28)? as usize;
        let extra_len = u16_at(data, at + 30)? as usize;
        let comment_len = u16_at(data, at + 32)? as usize;
        let offset = u32_at(data, at + 42)?;
        let name_bytes = data.get(at + 46..at + 46 + name_len).ok_or(ZipError::Truncated)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        out.push(ZipEntry {
            name,
            method,
            crc32: crc,
            compressed_size: u64::from(csize),
            size: u64::from(size),
            local_header_offset: u64::from(offset),
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// Decompresses one entry into memory (bounded) and checks its CRC.
pub fn zip_read(data: &[u8], entry: &ZipEntry, max_size: u64) -> Result<Vec<u8>, ZipError> {
    if entry.size > max_size {
        return Err(ZipError::TooLarge);
    }
    let lh = entry.local_header_offset as usize;
    if u32_at(data, lh)? != 0x0403_4b50 {
        return Err(ZipError::Corrupt("bad local header signature".into()));
    }
    let name_len = u16_at(data, lh + 26)? as usize;
    let extra_len = u16_at(data, lh + 28)? as usize;
    let start = lh + 30 + name_len + extra_len;
    let end = start.checked_add(entry.compressed_size as usize).ok_or(ZipError::Truncated)?;
    let raw = data.get(start..end).ok_or(ZipError::Truncated)?;
    let bytes = match entry.method {
        0 => raw.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, max_size as usize)
            .map_err(|e| ZipError::Corrupt(format!("deflate: {:?}", e.status)))?,
        m => return Err(ZipError::Unsupported(format!("compression method {m}"))),
    };
    if bytes.len() as u64 != entry.size {
        return Err(ZipError::Corrupt(format!("{}: size mismatch", entry.name)));
    }
    if crc32(&bytes) != entry.crc32 {
        return Err(ZipError::Corrupt(format!("{}: CRC mismatch", entry.name)));
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) mod test_zip {
    use super::crc32;

    /// Builds a stored (uncompressed) ZIP for tests.
    pub fn build(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let mut local = Vec::new();
            local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            local.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            local.extend_from_slice(&crc.to_le_bytes());
            local.extend_from_slice(&(data.len() as u32).to_le_bytes());
            local.extend_from_slice(&(data.len() as u32).to_le_bytes());
            local.extend_from_slice(&(name.len() as u16).to_le_bytes());
            local.extend_from_slice(&0u16.to_le_bytes());
            local.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&local);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(sha256_hex(&million_a), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn sha256_is_independent_of_chunking() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let whole = sha256_hex(&data);
        for chunk in [1usize, 3, 55, 56, 63, 64, 65, 127, 1000] {
            let mut h = Sha256::new();
            for c in data.chunks(chunk) {
                h.update(c);
            }
            assert_eq!(hex(&h.finish()), whole, "chunk {chunk}");
        }
    }

    #[test]
    fn crc32_matches_reference() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn zip_roundtrip_and_entry_checks() {
        let zip = test_zip::build(&[("readme.txt", b"hello"), ("Setup_x64.exe", b"MZ\x90\x00binary")]);
        let entries = zip_entries(&zip).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[1].is_executable());
        assert!(!entries[0].is_executable());
        assert_eq!(zip_read(&zip, &entries[1], 1 << 20).unwrap(), b"MZ\x90\x00binary");
        assert_eq!(zip_read(&zip, &entries[1], 4), Err(ZipError::TooLarge));
    }

    #[test]
    fn zip_rejects_garbage_truncation_and_corruption() {
        assert_eq!(zip_entries(b"<html>not a zip</html>").unwrap_err(), ZipError::NotZip);
        let zip = test_zip::build(&[("a.exe", b"MZdata")]);
        assert!(zip_entries(&zip[..zip.len() - 5]).is_err());
        let mut bad = zip.clone();
        // Flip one payload byte: the CRC check must catch it.
        let pos = bad.windows(6).position(|w| w == b"MZdata").unwrap();
        bad[pos + 2] ^= 0xff;
        let entries = zip_entries(&bad).unwrap();
        assert!(matches!(zip_read(&bad, &entries[0], 1 << 20), Err(ZipError::Corrupt(_))));
    }

    #[test]
    fn traversal_and_drive_names_are_flagged() {
        let mk = |n: &str| ZipEntry {
            name: n.into(),
            method: 0,
            crc32: 0,
            compressed_size: 0,
            size: 0,
            local_header_offset: 0,
        };
        for n in ["../evil.exe", "a/../../b.exe", "/abs.exe", "C:\\x.exe", "a\\..\\b.exe", "bad\u{1}.exe"] {
            assert!(mk(n).is_unsafe_name(), "{n}");
        }
        for n in ["VBCABLE_Setup_x64.exe", "dir/readme.txt", "x..y.exe"] {
            assert!(!mk(n).is_unsafe_name(), "{n}");
        }
    }
}

//! Per-user controller axis remap + offset calibration.
//!
//! Why this exists: the camera-to-tracking chain is correct by construction
//! (see PROTOCOL.md / docs/INPUT_REDESIGN_FOLLOWUP.md). What *does* vary per
//! phone is the hardware mount: the lens is rarely aligned with the user's
//! gaze axis, and the viewer-to-hand geometry differs between devices. This
//! calibration compensates that mount variance. It is NOT a substitute for a
//! correct tracking pipeline; it is a trim on top of one.
//!
//! Model (applied to the /pose/raw device pose, bone 0, after
//! `apply_head_pose`; the whole skeleton rides along because it is
//! parent-relative to bone 0):
//!
//!   1. **Axis remap** — one of the 24 proper signed axis permutations P
//!      (exactly one signed source axis per target axis, determinant +1).
//!      q1 = P * q_wire. A mirror (|det| = 1 but det != +1) would invert
//!      handedness and is rejected by construction; there is no way to enter
//!      one through this API.
//!   2. **Rotation offset** — Euler XYZ in degrees (rx right/left pitch about
//!      the remapped X, ry yaw about the remapped Y, rz roll about the
//!      remapped Z). Applied AFTER the remap, in the remapped controller
//!      frame: q' = q1 * R_off.
//!   3. **Position offset** — meters along the remapped axes:
//!      p' = p + M(P) * t_off. The fine rotation does NOT translate the
//!      origin; the mount trim is absolute, never a function of the current
//!      hand pose.
//!
//! Persistence: `<user_data_dir>/controller_calibration.json`, versioned
//! (`version: 1`). Loading never panics and never partially applies: a
//! structurally malformed file (unreadable, wrong JSON, wrong version, wrong
//! types, remap out of range) is moved aside to `controller_calibration.bad.
//! json` and replaced by defaults. Numerically out-of-range offsets are
//! clamped instead (the user's remap is kept), with a `.clamped.bak.json`
//! snapshot retained. A missing file yields defaults and writes nothing.
//! Callers wanting the note (for the UI) use `load_with_report`.

use crate::ovr_bones::{BoneTransform, NUM_BONES};
use std::path::{Path, PathBuf};

/// Number of valid remaps: 6 axis permutations x 4 even sign flips each.
pub const REMAP_COUNT: usize = 24;
/// Upper bound for position offsets along each axis, in meters.
pub const MAX_POS_OFFSET_M: f32 = 0.5;
/// Upper bound for rotation offsets per axis, in degrees.
pub const MAX_ROT_OFFSET_DEG: f32 = 180.0;
const FILE_NAME: &str = "controller_calibration.json";
const BAD_FILE_NAME: &str = "controller_calibration.bad.json";
const CLAMPED_BAK_NAME: &str = "controller_calibration.clamped.bak.json";

/// One valid remap entry: the source axes and signs, as a rotation matrix.
/// `matrix[row][col]`, columns are the images of the wire axes in the
/// remapped frame (i.e. the matrix P). Identity is entry 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemapEntry {
    pub perm: [usize; 3],
    pub signs: [i8; 3],
    pub matrix: [[f32; 3]; 3],
}

/// The table of all proper signed axis permutations, identity first.
/// Computed once at startup; every entry satisfies |det| == 1 and det == +1.
pub fn remap_table() -> &'static [RemapEntry; REMAP_COUNT] {
    static TABLE: std::sync::OnceLock<[RemapEntry; REMAP_COUNT]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let perms: [[usize; 3]; 6] = [
            [0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0],
        ];
        let mut out: Vec<RemapEntry> = Vec::with_capacity(REMAP_COUNT);
        for perm in perms {
            for s0 in [1i8, -1] {
                for s1 in [1i8, -1] {
                    for s2 in [1i8, -1] {
                        let signs = [s0, s1, s2];
                        let mut m = [[0.0f32; 3]; 3];
                        // Column i = signs[i] * e_{perm[i]}.
                        for i in 0..3 {
                            m[perm[i]][i] = signs[i] as f32;
                        }
                        let det = det3(m);
                        if (det - 1.0).abs() < 1e-6 {
                            out.push(RemapEntry { perm, signs, matrix: m });
                        }
                    }
                }
            }
        }
        // Identity must be index 0 (it is the first entry constructed).
        let identity = RemapEntry {
            perm: [0, 1, 2],
            signs: [1, 1, 1],
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        };
        if out.len() == REMAP_COUNT && out[0].matrix == identity.matrix {
            let mut arr = [out[0]; REMAP_COUNT];
            arr.copy_from_slice(&out);
            return arr;
        }
        // Deterministic fallback (unreachable in practice): keep identity
        // first and rebuild numerically.
        out.retain(|e| e.matrix != identity.matrix);
        let mut arr = [identity; REMAP_COUNT];
        for (i, e) in out.iter().enumerate() {
            arr[i + 1] = *e;
        }
        arr
    })
}

fn det3(m: [[f32; 3]; 3]) -> f32 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Short technical label for a remap entry, language-neutral:
/// "X→X  Y→Y  Z→Z", "X→−Y  Y→X  Z→Z", ...
pub fn remap_label(index: usize) -> String {
    let table = remap_table();
    match table.get(index) {
        Some(e) => {
            const AXIS: [&str; 3] = ["X", "Y", "Z"];
            (0..3)
                .map(|col| {
                    let sign = if e.signs[col] >= 0 { "+" } else { "−" };
                    format!("{}→{}{}", AXIS[col], sign, AXIS[e.perm[col]])
                })
                .collect::<Vec<_>>()
                .join("  ")
        }
        None => format!("#{index}"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControllerCalibration {
    /// Index into `remap_table()`; 0 is identity.
    pub remap: usize,
    /// Translation trim in remapped axes, meters.
    pub position_offset: [f32; 3],
    /// Rotation trim in remapped axes, Euler XYZ degrees.
    pub rotation_offset_deg: [f32; 3],
}

impl Default for ControllerCalibration {
    fn default() -> Self {
        Self { remap: 0, position_offset: [0.0; 3], rotation_offset_deg: [0.0; 3] }
    }
}

/// What happened while loading (for the UI note and the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadNote {
    /// File missing or empty: defaults in effect, nothing persisted.
    Defaults,
    /// File loaded cleanly.
    Loaded,
    /// File was structurally malformed: moved aside, defaults in effect.
    ResetToDefaults,
    /// Offsets were out of range / non-finite: clamped, remap kept.
    Clamped,
}

impl ControllerCalibration {
    pub const VERSION: u32 = 1;

    pub fn path() -> PathBuf {
        bridge_core::paths::user_data_dir().join(FILE_NAME)
    }

    pub fn is_identity(&self) -> bool {
        self.remap == 0 && self.position_offset == [0.0; 3] && self.rotation_offset_deg == [0.0; 3]
    }

    pub fn set_remap(&mut self, index: usize) -> Result<(), String> {
        if index >= REMAP_COUNT {
            return Err(format!("remap index {index} out of range (0..{REMAP_COUNT})"));
        }
        self.remap = index;
        Ok(())
    }

    /// Finite, clamped to ±MAX_POS_OFFSET_M.
    pub fn set_position_offset(&mut self, offset: [f32; 3]) -> Result<(), String> {
        for v in offset {
            if !v.is_finite() {
                return Err("position offset must be finite".into());
            }
        }
        self.position_offset = offset.map(|v| v.clamp(-MAX_POS_OFFSET_M, MAX_POS_OFFSET_M));
        Ok(())
    }

    /// Finite, clamped to ±MAX_ROT_OFFSET_DEG.
    pub fn set_rotation_offset_deg(&mut self, offset: [f32; 3]) -> Result<(), String> {
        for v in offset {
            if !v.is_finite() {
                return Err("rotation offset must be finite".into());
            }
        }
        self.rotation_offset_deg = offset.map(|v| v.clamp(-MAX_ROT_OFFSET_DEG, MAX_ROT_OFFSET_DEG));
        Ok(())
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Rotation quaternion P for the axis remap (unit, w-first).
    pub fn remap_quat(&self) -> [f32; 4] {
        quat_from_matrix(remap_table()[self.remap].matrix)
    }

    /// Rotation quaternion R_off for the Euler XYZ offset (unit, w-first).
    pub fn offset_quat(&self) -> [f32; 4] {
        quat_from_euler_xyz(self.rotation_offset_deg.map(|d| d.to_radians()))
    }

    /// Position offset in the tracking frame: p += M(P) * t.
    pub fn position_offset_tracking(&self) -> [f32; 3] {
        let m = remap_table()[self.remap].matrix;
        let t = self.position_offset;
        [
            m[0][0] * t[0] + m[0][1] * t[1] + m[0][2] * t[2],
            m[1][0] * t[0] + m[1][1] * t[1] + m[1][2] * t[2],
            m[2][0] * t[0] + m[2][1] * t[1] + m[2][2] * t[2],
        ]
    }

    /// Applies the correction to bone 0 of the wire skeleton, after
    /// `apply_head_pose`. The skeleton is parent-relative to bone 0, so the
    /// whole hand follows; bones 1..25 and the root-parented auxiliaries are
    /// untouched.
    pub fn apply(&self, bones: &mut [BoneTransform; NUM_BONES]) {
        if self.is_identity() {
            return;
        }
        let p = self.remap_quat();
        let r = self.offset_quat();
        let t_track = self.position_offset_tracking();
        // Orientation: q' = (P * q) * R_off  (step 1 remap, step 2 offset).
        let q = bones[0].orientation;
        bones[0].orientation = quat_mul(quat_mul(p, q), r);
        // Translation: p' = p + M(P) * t  (absolute mount trim).
        for i in 0..3 {
            bones[0].position[i] += t_track[i];
        }
    }

    /// Serialized form (versioned).
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "version": Self::VERSION,
            "remap": self.remap,
            "position_offset_m": self.position_offset,
            "rotation_offset_deg": self.rotation_offset_deg,
        })
    }

    fn from_json(doc: &serde_json::Value) -> Result<(Self, bool /*clamped*/), String> {
        let version = doc.get("version").and_then(|v| v.as_u64())
            .ok_or_else(|| "missing or non-integer version".to_string())?;
        if version != Self::VERSION as u64 {
            return Err(format!("unsupported calibration version {version}"));
        }
        let remap = doc.get("remap").and_then(|v| v.as_u64())
            .ok_or_else(|| "missing or non-integer remap".to_string())? as usize;
        if remap >= REMAP_COUNT {
            return Err(format!("remap index {remap} out of range"));
        }
        let mut clamped = false;
        let mut read_offsets = |key: &str, limit: f32| -> Result<[f32; 3], String> {
            let arr = doc.get(key).and_then(|v| v.as_array())
                .ok_or_else(|| format!("missing or non-array {key}"))?;
            if arr.len() != 3 {
                return Err(format!("{key} must have exactly 3 elements"));
            }
            let mut out = [0.0f32; 3];
            for (i, v) in arr.iter().enumerate() {
                let x = v.as_f64().ok_or_else(|| format!("{key}[{i}] is not a number"))? as f32;
                if !x.is_finite() {
                    return Err(format!("{key}[{i}] is not finite"));
                }
                let c = x.clamp(-limit, limit);
                if c != x { clamped = true; }
                out[i] = c;
            }
            Ok(out)
        };
        let position_offset = read_offsets("position_offset_m", MAX_POS_OFFSET_M)?;
        let rotation_offset_deg = read_offsets("rotation_offset_deg", MAX_ROT_OFFSET_DEG)?;
        Ok((Self { remap, position_offset, rotation_offset_deg }, clamped))
    }

    pub fn load() -> Self {
        Self::load_with_report().0
    }

    /// Loads the calibration store. Never fails hard; the note describes what
    /// happened so the UI can explain (defaults, reset after corruption, or
    /// clamped values).
    pub fn load_with_report() -> (Self, LoadNote) {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> (Self, LoadNote) {
        let raw = match std::fs::read_to_string(path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), LoadNote::Defaults),
            Err(_) => return (Self::default(), LoadNote::ResetToDefaults),
        };
        if raw.trim().is_empty() {
            return (Self::default(), LoadNote::Defaults);
        }
        let doc: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(d) => d,
            Err(_) => return (reset_aside(path), LoadNote::ResetToDefaults),
        };
        match Self::from_json(&doc) {
            Ok((cal, false)) => (cal, LoadNote::Loaded),
            Ok((cal, true)) => {
                // Keep a forensic copy of the pre-clamp file.
                let _ = std::fs::copy(path, path.with_file_name(CLAMPED_BAK_NAME));
                (cal, LoadNote::Clamped)
            }
            Err(_) => (reset_aside(path), LoadNote::ResetToDefaults),
        }
    }

    /// Atomic write (tmp + fsync + rename), via the shared helper.
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.to_json())
            .map_err(|e| format!("serialize calibration: {e}"))?;
        crate::gestures::atomic_write(path, &bytes)
            .map_err(|e| format!("write {}: {e}", path.display()))
    }
}

/// Moves an unreadable calibration file aside (keeping one generation) and
/// returns defaults. User calibration is never silently destroyed without a
/// trace.
fn reset_aside(path: &Path) -> ControllerCalibration {
    let _ = std::fs::rename(path, path.with_file_name(BAD_FILE_NAME));
    ControllerCalibration::default()
}

// ---- minimal quaternion helpers (w-first, matching ovr_bones.rs) ----

pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [w1, x1, y1, z1] = a;
    let [w2, x2, y2, z2] = b;
    [
        w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2,
        w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2,
        w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2,
        w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2,
    ]
}

fn mat_trace(m: [[f32; 3]; 3]) -> f32 {
    m[0][0] + m[1][1] + m[2][2]
}

pub fn quat_from_matrix(m: [[f32; 3]; 3]) -> [f32; 4] {
    let trace = mat_trace(m);
    if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [0.25 * s, (m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, 0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][2] - m[2][0]) / s, (m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[1][0] - m[0][1]) / s, (m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s]
    }
}

pub fn quat_from_euler_xyz([rx, ry, rz]: [f32; 3]) -> [f32; 4] {
    // Quaternions carry half angles.
    let (sx, cx) = (rx * 0.5).sin_cos();
    let (sy, cy) = (ry * 0.5).sin_cos();
    let (sz, cz) = (rz * 0.5).sin_cos();
    // R = Rx * Ry * Rz composition (standard intrinsic XYZ).
    let qx = [cx, sx, 0.0, 0.0];
    let qy = [cy, 0.0, sy, 0.0];
    let qz = [cz, 0.0, 0.0, sz];
    quat_mul(quat_mul(qx, qy), qz)
}

#[cfg(test)]
mod tests {
    use super::*;


    fn rotate_vec(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
        let [w, x, y, z] = q;
        let u = [x, y, z];
        let cross = |a: [f32; 3], b: [f32; 3]| [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ];
        let uv = cross(u, v);
        let uuv = cross(u, uv);
        [
            v[0] + 2.0 * (w * uv[0] + uuv[0]),
            v[1] + 2.0 * (w * uv[1] + uuv[1]),
            v[2] + 2.0 * (w * uv[2] + uuv[2]),
        ]
    }
    fn dummy_bones() -> [BoneTransform; NUM_BONES] {
        let mut b = [BoneTransform::default(); NUM_BONES];
        b[0].position = [0.1, 0.2, -0.3];
        b[0].orientation = [0.9239, 0.0, 0.3827, 0.0]; // 45deg about Y
        for i in 1..NUM_BONES {
            b[i].position = [i as f32 * 0.01; 3];
            b[i].orientation = [1.0, 0.0, 0.0, 0.0];
        }
        b
    }

    #[test]
    fn table_holds_24_proper_rotations_with_identity_first() {
        let table = remap_table();
        assert_eq!(table.len(), 24);
        for (i, e) in table.iter().enumerate() {
            let det = det3(e.matrix);
            assert!((det - 1.0).abs() < 1e-6, "remap {i} det {det} != 1");
            // Signed permutation: exactly one non-zero per column/row, |v| == 1.
            for col in 0..3 {
                let colv = [e.matrix[0][col], e.matrix[1][col], e.matrix[2][col]];
                assert_eq!(colv.iter().filter(|&&v| v != 0.0).count(), 1);
                assert!((colv.iter().map(|v| v.abs()).sum::<f32>() - 1.0).abs() < 1e-6);
            }
        }
        assert_eq!(table[0].matrix, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    }

    #[test]
    fn every_remap_label_is_unique() {
        let labels: std::collections::HashSet<String> =
            (0..REMAP_COUNT).map(remap_label).collect();
        assert_eq!(labels.len(), 24);
    }

    #[test]
    fn identity_calibration_does_not_touch_the_wire_pose() {
        let cal = ControllerCalibration::default();
        let mut bones = dummy_bones();
        let before = bones.map(|b| (b.position, b.orientation));
        cal.apply(&mut bones);
        let after = bones.map(|b| (b.position, b.orientation));
        assert_eq!(before, after);
    }

    #[test]
    fn remap_rotates_the_device_pose_in_the_tracking_frame() {
        // 180-degree roll about Z: X→-X, Y→-Y.
        let mut cal = ControllerCalibration::default();
        let idx = remap_table()
            .iter()
            .position(|e| e.matrix == [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]])
            .expect("180z remap exists");
        cal.set_remap(idx).unwrap();
        let mut bones = dummy_bones();
        cal.apply(&mut bones);
        let r = bones[0].orientation;
        // Effect on the device X axis: q'·e_x must equal R_combined·e_x with
        // R_combined = Rz(180°) * Ry(45°): first (cos45, 0, -sin45), then the
        // 180-degree Z flip maps (x, y, z) -> (-x, -y, z).
        let c = (std::f32::consts::FRAC_PI_4).cos();
        let expect = [-c, 0.0, -c];
        let got = rotate_vec(r, [1.0, 0.0, 0.0]);
        for i in 0..3 {
            assert!((got[i] - expect[i]).abs() < 1e-4, "axis {}: {} vs {}", i, got[i], expect[i]);
        }
    }

    #[test]
    fn rotation_offset_applies_in_the_remapped_frame_after_remap() {
        let mut cal = ControllerCalibration::default();
        cal.set_rotation_offset_deg([0.0, 0.0, 90.0]).unwrap();
        let mut bones = dummy_bones();
        let q0 = bones[0].orientation;
        cal.apply(&mut bones);
        // q' = q * Rz(90) (identity remap: R_off right-multiplies).
        let rz = quat_from_euler_xyz([0.0, 0.0, std::f32::consts::FRAC_PI_2]);
        let expect = quat_mul(q0, rz);
        for i in 0..4 {
            assert!((bones[0].orientation[i] - expect[i]).abs() < 1e-5);
        }
    }

    #[test]
    fn position_offset_translates_along_remapped_axes() {
        // Remap X→-X / Y→-Y (180-degree rotation about Z, the only x-flip
        // that is a proper rotation): a +x offset in the remapped frame
        // lands at tracking -x, +y lands at tracking -y, z unchanged.
        let mut cal = ControllerCalibration::default();
        let idx = remap_table()
            .iter()
            .position(|e| e.matrix == [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]])
            .expect("180z remap exists");
        cal.set_remap(idx).unwrap();
        cal.set_position_offset([0.1, -0.2, 0.3]).unwrap();
        let mut bones = dummy_bones();
        cal.apply(&mut bones);
        // M * t = [-0.1, 0.2, 0.3]; p' = [0.1, 0.2, -0.3] + [-0.1, 0.2, 0.3].
        assert!((bones[0].position[0] - 0.0).abs() < 1e-6);
        assert!((bones[0].position[1] - 0.4).abs() < 1e-6);
        assert!((bones[0].position[2] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn offsets_are_clamped_to_sane_limits() {
        let mut cal = ControllerCalibration::default();
        cal.set_position_offset([2.0, -2.0, f32::INFINITY]).unwrap_err();
        cal.set_position_offset([2.0, -2.0, 0.49]).unwrap();
        assert_eq!(cal.position_offset, [MAX_POS_OFFSET_M, -MAX_POS_OFFSET_M, 0.49]);
        cal.set_rotation_offset_deg([370.0, -370.0, 0.0]).unwrap();
        assert_eq!(cal.rotation_offset_deg, [MAX_ROT_OFFSET_DEG, -MAX_ROT_OFFSET_DEG, 0.0]);
    }

    #[test]
    fn save_load_round_trips() {
        let dir = std::env::temp_dir().join(format!("cbpp_cal_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controller_calibration.json");
        let mut cal = ControllerCalibration::default();
        cal.set_remap(9).unwrap();
        cal.set_position_offset([0.05, -0.03, 0.12]).unwrap();
        cal.set_rotation_offset_deg([4.0, -7.5, 12.0]).unwrap();
        cal.save_to(&path).unwrap();
        let (loaded, note) = ControllerCalibration::load_from(&path);
        assert_eq!(note, LoadNote::Loaded);
        assert_eq!(loaded, cal);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_file_is_moved_aside_and_defaults_load() {
        let dir = std::env::temp_dir().join(format!("cbpp_cal_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controller_calibration.json");
        std::fs::write(&path, "{ not json !!").unwrap();
        let (loaded, note) = ControllerCalibration::load_from(&path);
        assert_eq!(note, LoadNote::ResetToDefaults);
        assert!(loaded.is_identity());
        assert!(!path.exists(), "corrupt file moved aside");
        assert!(dir.join(BAD_FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_version_is_reset_not_silently_migrated() {
        let dir = std::env::temp_dir().join(format!("cbpp_cal_ver_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controller_calibration.json");
        std::fs::write(&path, r#"{"version":99,"remap":3}"#).unwrap();
        let (loaded, note) = ControllerCalibration::load_from(&path);
        assert_eq!(note, LoadNote::ResetToDefaults);
        assert!(loaded.is_identity());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_range_check_survives_apply_on_all_24_remaps() {
        for idx in 0..REMAP_COUNT {
            let mut cal = ControllerCalibration { remap: idx, position_offset: [0.05, 0.05, 0.05], rotation_offset_deg: [10.0, 10.0, 10.0] };
            cal.set_remap(idx).unwrap();
            let mut bones = dummy_bones();
            cal.apply(&mut bones);
            for v in &bones[0].orientation {
                assert!(v.is_finite());
            }
            for v in &bones[0].position {
                assert!(v.is_finite());
            }
        }
    }
}

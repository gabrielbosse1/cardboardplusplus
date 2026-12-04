//! Shared evaluated bindings and legacy-compatible persistence.
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Hands × targets per hand (matches the 12 rows in controls_page.slint).
pub const HANDS: usize = 2;
pub const TARGETS: usize = 25;

/// One condition clause. `kind`: −1 off, 0 pinch, 1 index, 2 middle, 3 ring,
/// 4 pinky (matches the ConditionEditor segmented options). `thresh` is the
/// minimum curl % (5..95, step 5) and only applies to finger kinds ≥ 1:
/// pinch has no threshold in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cond {
    pub kind: i32,
    pub thresh: i32,
}

impl Cond {
    pub const OFF: Cond = Cond { kind: -1, thresh: 70 };
    pub fn new(kind: i32, thresh: i32) -> Cond {
        Cond { kind, thresh }
    }
}

/// Four AND-ed main conditions plus one alternate (OR) clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Binding {
    pub conds: [Cond; 4],
    pub alt: Cond,
    pub hysteresis: i32,
    pub debounce_ms: u32,
    pub edge: bool,
    pub source: i32,
    pub deadzone: i32,
    pub gain: i32,
}

impl Default for Binding { fn default()->Self { Self::unbound() } }

impl Binding {
    pub fn unbound() -> Binding {
        Binding { conds: [Cond::OFF; 4], alt: Cond::OFF, hysteresis: 15, debounce_ms: 25, edge: false, source: -1, deadzone: 10, gain: 100 }
    }
}

/// On-disk shape: `[hand][target]` rows, `Vec` for serde simplicity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct GestureFile {
    input_mode: i32,
    mirror: bool,
    bindings: Vec<Vec<Binding>>,
}

/// In-memory store held by `AppState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureStore {
    pub version: u32,
    pub capacitive: bool,
    pub full: bool,
    pub suppress: bool,
    pub preset: String,
    pub mirror: bool,
    pub bindings: [[Binding; TARGETS]; HANDS],
}

impl GestureStore {
    /// Sensible defaults per spec: trigger = pinch, grip = 4-finger, A =
    /// index, B = middle, grip-force mirrors grip, trigger-val mirrors
    /// trigger, everything else unbound. Mode 1 (action set) + mirror on,
    /// matching the UI defaults.
    pub fn defaults() -> GestureStore {
        let pinch = Binding {
            conds: [Cond::new(0, 70), Cond::OFF, Cond::OFF, Cond::OFF],
            alt: Cond::OFF,
            ..Binding::unbound()
        };
        let grip = Binding {
            conds: [
                Cond::new(1, 70),
                Cond::new(2, 70),
                Cond::new(3, 70),
                Cond::new(4, 70),
            ],
            alt: Cond::OFF,
            ..Binding::unbound()
        };
        let index = Binding { conds: [Cond::new(1, 70), Cond::OFF, Cond::OFF, Cond::OFF], alt: Cond::OFF, ..Binding::unbound() };
        let middle = Binding { conds: [Cond::new(2, 70), Cond::OFF, Cond::OFF, Cond::OFF], alt: Cond::OFF, ..Binding::unbound() };

        let mut bindings = [[Binding::unbound(); TARGETS]; HANDS];
        for hand in 0..HANDS {
            bindings[hand][0] = pinch; // trigger
            bindings[hand][1] = grip; // grip (4-finger)
            bindings[hand][2] = index; // A
            bindings[hand][3] = middle; // B
            // 4..9 (trackpad/stick and their axes) stay unbound.
            bindings[hand][10] = grip; // grip-force mirrors grip
            bindings[hand][11] = pinch; // trigger-val mirrors trigger
        }
        for hand in &mut bindings {
            for (t,source) in [(11,0),(1,2),(10,2),(20,5),(21,1),(22,2),(23,3),(24,4)] { if t>=20 { hand[t]=Binding::analog(source); } else { hand[t].source=source; } }
        }
        GestureStore { version: 2, capacitive: false, full: true, suppress: true, preset: "vrchat_safe".into(), mirror: true, bindings }
    }

    fn valid(hand: i32, target: i32) -> Option<(usize, usize)> {
        if (0..HANDS as i32).contains(&hand) && (0..TARGETS as i32).contains(&target) {
            Some((hand as usize, target as usize))
        } else {
            None
        }
    }

    /// Row summary for the bindings list: `"unbound"` (the UI maps the
    /// sentinel to i18n), `"Pinch"`, `"Index ≥ 70% + …"`, `"Middle ≥ 70%"`.
    pub fn summary(&self, hand: i32, target: i32) -> String {
        let Some((h, t)) = Self::valid(hand, target) else { return "unbound".into() };
        let b = &self.bindings[h][t];
        let active: Vec<&Cond> = b.conds.iter().filter(|c| c.kind >= 0).collect();
        let first = match active.first() {
            Some(c) => *c,
            None if b.alt.kind >= 0 => &b.alt,
            None => return "unbound".into(),
        };
        let mut s = kind_name(first.kind).to_string();
        if first.kind >= 1 {
            s.push_str(&format!(" ≥ {}%", first.thresh));
        }
        if active.len() > 1 {
            s.push_str(" + …");
        }
        s
    }

    /// A row counts as bound when any main clause or the alternate is live.
    pub fn is_bound(&self, hand: i32, target: i32) -> bool {
        match Self::valid(hand, target) {
            Some((h, t)) => {
                let b = &self.bindings[h][t];
                b.conds.iter().any(|c| c.kind >= 0) || b.alt.kind >= 0 || b.source >= 0
            }
            None => false,
        }
    }

    /// Reads one binding as parallel kind/thresh arrays (c0..c3 + alt) for
    /// the `sel-*` UI properties.
    pub fn binding_kinds(&self, hand: i32, target: i32) -> ([i32; 5], [i32; 5]) {
        let mut kinds = [-1i32; 5];
        let mut threshes = [70i32; 5];
        if let Some((h, t)) = Self::valid(hand, target) {
            let b = &self.bindings[h][t];
            for i in 0..4 {
                kinds[i] = b.conds[i].kind;
                threshes[i] = b.conds[i].thresh;
            }
            kinds[4] = b.alt.kind;
            threshes[4] = b.alt.thresh;
        }
        (kinds, threshes)
    }

    /// Writes one binding from the `sel-*` arrays (clamped to legal values).
    pub fn set_binding(&mut self, hand: i32, target: i32, kinds: [i32; 5], threshes: [i32; 5]) {
        let Some((h, t)) = Self::valid(hand, target) else { return };
        let sanitize = |k: i32, th: i32| Cond::new(k.clamp(-1, 11), th.clamp(5, 95));
        self.bindings[h][t] = Binding {
            conds: [
                sanitize(kinds[0], threshes[0]),
                sanitize(kinds[1], threshes[1]),
                sanitize(kinds[2], threshes[2]),
                sanitize(kinds[3], threshes[3]),
            ],
            alt: sanitize(kinds[4], threshes[4]),
            ..self.bindings[h][t]
        };
    }

    /// Mirror toggle: record the flag and, when enabled, copy left → right.
    pub fn set_mirror(&mut self, on: bool) {
        self.mirror = on;
        if on {
            self.mirror_left_to_right();
        }
    }

    pub fn mirror_left_to_right(&mut self) {
        self.bindings[1] = self.bindings[0];
    }

    /// Reset gesture bindings to defaults (mode + mirror stay as chosen).
    pub fn reset_defaults(&mut self) {
        let d = GestureStore::defaults();
        self.bindings = d.bindings;
    }

    /// Diagram part index for a target (controller SVG highlight), per the
    /// TARGET_PART table: 0→1,1→2,2→3,3→4,4→5,5→6,6→5,7→5,8→6,9→6,10→2,11→1.
    pub fn target_part(target: i32) -> i32 {
        const TABLE: [i32; TARGETS] = [1,2,3,4,5,6,5,5,6,6,2,1,7,7,1,2,3,4,5,6,2,2,2,2,2];
        if (0..TARGETS as i32).contains(&target) {
            TABLE[target as usize]
        } else {
            0
        }
    }

    /// English target name (the UI's localized list covers 0..11; this is
    /// the fallback for out-of-range lookups).
    pub fn target_name(target: i32) -> &'static str {
        const NAMES: [&str; TARGETS] = [
            "Trigger",
            "Grip",
            "A",
            "B",
            "Trackpad",
            "Stick",
            "Trackpad X",
            "Trackpad Y",
            "Stick X",
            "Stick Y",
            "Grip Force",
            "Trigger Val", "System Click", "System Touch", "Trigger Touch", "Grip Touch", "A Touch", "B Touch", "Trackpad Force", "Stick Touch", "Thumb Curl", "Index Curl", "Middle Curl", "Ring Curl", "Pinky Curl",
        ];
        if (0..TARGETS as i32).contains(&target) {
            NAMES[target as usize]
        } else {
            ""
        }
    }

    pub fn validate(&self)->Result<(),String> {
        if self.version!=2 {return Err("unsupported input schema".into());}
        if self.preset.is_empty() || self.preset.len()>64 {return Err("invalid preset name".into());}
        for b in self.bindings.iter().flatten() {
            if !(-1..=11).contains(&b.source) || !(0..=95).contains(&b.deadzone) || !(-200..=200).contains(&b.gain)
                || !(0..=50).contains(&b.hysteresis) || b.debounce_ms>500 {return Err("invalid binding options".into());}
            for c in b.conds.iter().chain(std::iter::once(&b.alt)) {
                if !(-1..=11).contains(&c.kind) || !(5..=95).contains(&c.thresh) {return Err("invalid condition".into());}
            }
        }
        Ok(())
    }
    pub fn driver_profile(&self)->serde_json::Value {
        let id=if ["default","vrchat_safe","opengloves","controller_only"].contains(&self.preset.as_str()) {self.preset.as_str()}else{"custom"};
        serde_json::json!({"schema_version":1,"settings":{
            "input.capacitive_sensing":self.capacitive,"input.full_tracking":self.full,
            "input.app_derives_gestures":self.suppress,"input.preset":id}})
    }
    pub fn row_kind(&self,h:usize,t:usize)->i32 {
        let b=&self.bindings[h.min(1)][t.min(TARGETS-1)];
        if b.source>=0 {b.source}else{b.conds.iter().chain(std::iter::once(&b.alt)).find(|c|c.kind>=0).map(|c|c.kind).unwrap_or(-1)}
    }
    pub fn conflict(&self)->bool {
        self.bindings.iter().any(|hand| [0usize,2,3,5,12].iter().enumerate().any(|(i,&a)|
            (hand[a].conds.iter().any(|c|c.kind>=0)||hand[a].alt.kind>=0) && [0usize,2,3,5,12][i+1..].iter().any(|&b|
                hand[a].conds==hand[b].conds && hand[a].alt==hand[b].alt)))
    }

    /// Loads `<user_data>/gesture_bindings.json`; missing or malformed files
    /// fall back to defaults (never fail startup over gestures).
    pub fn load() -> GestureStore {
        Self::load_from(&bridge_core::paths::gesture_bindings_path())
    }

    pub fn load_from(path: &Path) -> GestureStore {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return GestureStore::defaults();
        };
        if let Ok(store)=serde_json::from_str::<GestureStore>(&raw) {
            if store.validate().is_ok() {return store;}
            return Self::defaults();
        }
        let Ok(doc) = serde_json::from_str::<GestureFile>(&raw) else {
            return GestureStore::defaults();
        };
        let mut store = GestureStore::defaults();
        store.full=doc.input_mode==2;
        store.capacitive=doc.input_mode==1;
        store.suppress=store.full;
        store.preset="custom".into();
        store.mirror = doc.mirror;
        for (h, row) in doc.bindings.iter().take(HANDS).enumerate() {
            for (t, b) in row.iter().take(TARGETS).enumerate() {
                let sanitize = |c: Cond| Cond::new(c.kind.clamp(-1, 11), c.thresh.clamp(5, 95));
                store.bindings[h][t] = Binding {
                    conds: [
                        sanitize(b.conds[0]),
                        sanitize(b.conds[1]),
                        sanitize(b.conds[2]),
                        sanitize(b.conds[3]),
                    ],
                    alt: sanitize(b.alt),
                    ..*b
                };
            }
        }
        store
    }

    /// Persists the whole store to the gesture bindings path.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&bridge_core::paths::gesture_bindings_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.validate().map_err(|e|std::io::Error::new(std::io::ErrorKind::InvalidData,e))?;
        let text = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write(path,&text)

    }
}

fn kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "Pinch",
        1 => "Index",
        2 => "Middle",
        3 => "Ring",
        4 => "Pinky",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("cbpp-gestures-{tag}-{}.json", std::process::id()))
    }

    #[test]
    fn capabilities_are_independent_and_atomic_replacement_preserves_bindings() {
        let path=tmp_path("capabilities");let mut store=GestureStore::defaults();
        let original=store.bindings;
        for c in [false,true] {for f in [false,true] {
            store.capacitive=c;store.full=f;store.save_to(&path).unwrap();
            let loaded=GestureStore::load_from(&path);assert_eq!(loaded,store);
            assert_eq!(loaded.bindings,original);
            let p=loaded.driver_profile();assert_eq!(p["settings"]["input.capacitive_sensing"],c);
            assert_eq!(p["settings"]["input.full_tracking"],f);
        }}
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn defaults_match_the_spec_table() {
        let s = GestureStore::defaults();
        for hand in 0..HANDS {
            // trigger = pinch
            assert_eq!(s.bindings[hand][0].conds[0], Cond::new(0, 70));
            assert_eq!(s.bindings[hand][0].conds[1].kind, -1);
            // grip = 4-finger (index/middle/ring/pinky)
            let grip: Vec<i32> = s.bindings[hand][1].conds.iter().map(|c| c.kind).collect();
            assert_eq!(grip, vec![1, 2, 3, 4]);
            // A = index, B = middle
            assert_eq!(s.bindings[hand][2].conds[0].kind, 1);
            assert_eq!(s.bindings[hand][3].conds[0].kind, 2);
            // grip-force mirrors grip, trigger-val mirrors trigger
            assert_eq!(s.bindings[hand][10], s.bindings[hand][1]);
            assert_eq!(s.bindings[hand][11].conds, s.bindings[hand][0].conds);
            assert_eq!(s.bindings[hand][11].source, 0);
            // trackpad/stick slots unbound
            for t in 4..10 {
                assert!(!s.is_bound(hand as i32, t as i32), "target {t} should be unbound");
            }
        }
        assert!(s.full);
        assert!(!s.capacitive);
        assert!(s.mirror);
    }

    #[test]
    fn summary_formats_unbound_pinch_and_multi_cond() {
        let mut s = GestureStore::defaults();
        assert_eq!(s.summary(0, 4), "unbound");
        assert_eq!(s.summary(0, 0), "Pinch");
        assert_eq!(s.summary(0, 1), "Index ≥ 70% + …");
        assert_eq!(s.summary(0, 3), "Middle ≥ 70%");
        // Custom threshold, single clause.
        s.set_binding(0, 2, [1, -1, -1, -1, -1], [50, 70, 70, 70, 70]);
        assert_eq!(s.summary(0, 2), "Index ≥ 50%");
        // Out-of-range rows degrade safely.
        assert_eq!(s.summary(9, 9), "unbound");
        assert!(!s.is_bound(9, 9));
    }

    #[test]
    fn target_part_follows_the_table() {
        let expected = [1, 2, 3, 4, 5, 6, 5, 5, 6, 6, 2, 1];
        for (i, want) in expected.iter().enumerate() {
            assert_eq!(GestureStore::target_part(i as i32), *want, "target {i}");
        }
        assert_eq!(GestureStore::target_part(-1), 0);
        assert_eq!(GestureStore::target_part(25), 0);
        assert_eq!(GestureStore::target_name(0), "Trigger");
        assert_eq!(GestureStore::target_name(11), "Trigger Val");
        assert_eq!(GestureStore::target_name(25), "");
    }

    #[test]
    fn save_and_load_roundtrip() {
        let path = tmp_path("roundtrip");
        let _ = std::fs::remove_file(&path);
        let mut s = GestureStore::defaults();
        s.full = true;
        s.mirror = false;
        s.set_binding(1, 4, [0, -1, -1, -1, 3], [70, 70, 70, 70, 40]);
        s.save_to(&path).expect("save");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded, s);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_or_corrupt_file_falls_back_to_defaults() {
        let missing = tmp_path("missing");
        let _ = std::fs::remove_file(&missing);
        assert_eq!(GestureStore::load_from(&missing), GestureStore::defaults());

        let corrupt = tmp_path("corrupt");
        std::fs::write(&corrupt, "{not json").expect("write corrupt");
        assert_eq!(GestureStore::load_from(&corrupt), GestureStore::defaults());
        let _ = std::fs::remove_file(&corrupt);
    }

    #[test]
    fn mirror_copies_left_onto_right_and_reset_restores_defaults() {
        let mut s = GestureStore::defaults();
        s.set_binding(0, 5, [4, -1, -1, -1, -1], [30, 70, 70, 70, 70]);
        s.set_mirror(true);
        assert_eq!(s.bindings[1][5], s.bindings[0][5]);
        assert!(s.mirror);
        s.reset_defaults();
        assert_eq!(s, GestureStore::defaults());
        // Reset keeps mode + mirror as chosen.
        s.full = false;
        s.mirror = false;
        s.reset_defaults();
        assert!(!s.full);
        assert!(!s.mirror);
    }

    #[test]
    fn load_sanitizes_out_of_range_values() {
        let path = tmp_path("sanitize");
        std::fs::write(
            &path,
            r#"{"input_mode": 9, "mirror": false,
                "bindings": [[{"conds":[{"kind":99,"thresh":500},{"kind":-1,"thresh":70},{"kind":-1,"thresh":70},{"kind":-1,"thresh":70}],"alt":{"kind":-1,"thresh":70}}]]}"#,
        )
        .expect("write");
        let s = GestureStore::load_from(&path);
        assert!(!s.full);
        assert_eq!(s.bindings[0][0].conds[0], Cond::new(11, 95));
        // Short rows leave the remaining targets at defaults.
        assert_eq!(s.bindings[0][1], GestureStore::defaults().bindings[0][1]);
        let _ = std::fs::remove_file(&path);
    }
}

/// Same-directory atomic replacement, including Windows where rename cannot
/// replace an existing file. Never unlink the destination before replacement.
pub fn atomic_write(path:&Path,bytes:&[u8])->std::io::Result<()> {
    use std::io::Write;
    static SERIAL:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
    if let Some(parent)=path.parent().filter(|p|!p.as_os_str().is_empty()) {std::fs::create_dir_all(parent)?;}
    let tmp=path.with_extension(format!("tmp-{}-{}",std::process::id(),SERIAL.fetch_add(1,std::sync::atomic::Ordering::Relaxed)));
    let result=(|| {let mut f=std::fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        f.write_all(bytes)?;f.sync_all()?;drop(f);
        #[cfg(not(windows))] {std::fs::rename(&tmp,path)?;}
        #[cfg(windows)] {
            use std::os::windows::ffi::OsStrExt;
            #[link(name="kernel32")] extern "system" {fn MoveFileExW(from:*const u16,to:*const u16,flags:u32)->i32;}
            let from:Vec<u16>=tmp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
            if unsafe{MoveFileExW(from.as_ptr(),to.as_ptr(),1|8)}==0 {return Err(std::io::Error::last_os_error());}
        }
        Ok(())
    })();
    if result.is_err() {let _=std::fs::remove_file(&tmp);}
    result
}

//! Shared evaluated bindings and legacy-compatible persistence.
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Hands × targets per hand (matches the 12 rows in controls_page.slint).
pub const HANDS: usize = 2;
pub const TARGETS: usize = 25;

/// One condition clause. `kind`: −1 off, 0 pinch, 1 index, 2 middle, 3 ring,
/// 4 pinky (matches the ConditionEditor segmented options). Finger curls
/// (kinds 1..=4, 5, 11) keep `thresh` as the minimum curl % (5..95, step 5).
/// Pinches (kinds 0, 6, 7, 8) are DISTANCES: `thresh` is the trip distance in
/// tenths of a palm width (the world index-MCP to pinky-MCP span) — storage
/// 1..95, the editor offers 0.1–9.5 palm widths in 0.1 steps. The condition
/// trips while the tips are closer than it, and releases at the distance plus
/// the hysteresis margin. Palm-width units are scale-free: the same threshold
/// trips at the same relative pose for every hand size.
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
    /// A binding counts as live when any main clause, the alternate or an
    /// analog source is set (the row-level view of `GestureStore::is_bound`).
    pub fn is_bound(&self) -> bool {
        self.conds.iter().any(|c| c.kind >= 0) || self.alt.kind >= 0 || self.source >= 0
    }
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

/// Floating pinch-clutch joystick. Distances are percentages of the palm
/// span captured at activation; IDs retain the existing 0/6/7/8 pinch sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JoystickConfig {
    pub clutch: i32,
    pub radius_pct: i32,
    pub deadzone_pct: i32,
    pub smoothing_ms: u32,
    pub hold_ms: u32,
}
impl Default for JoystickConfig {
    fn default() -> Self {
        Self { clutch: 7, radius_pct: 100, deadzone_pct: 12, smoothing_ms: 30, hold_ms: 100 }
    }
}
impl JoystickConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.clutch, 0 | 6 | 7 | 8) || !(50..=200).contains(&self.radius_pct)
            || !(0..=50).contains(&self.deadzone_pct) || self.smoothing_ms > 100
            || !(50..=300).contains(&self.hold_ms) {
            return Err("invalid joystick configuration".into());
        }
        Ok(())
    }
}

/// In-memory store held by `AppState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureStore {
    pub version: u32,
    pub capacitive: bool,
    pub full: bool,
    pub preset: String,
    pub mirror: bool,
    pub bindings: [[Binding; TARGETS]; HANDS],
    #[serde(default)]
    pub joystick: JoystickConfig,
}

impl GestureStore {
    /// Shipped initial state = the `full_hand` preset: the Full hand with
    /// bindings limited to what apps do not derive from the skeleton
    /// (system click + curl passthrough telemetry). Safety is structural: the
    /// driver never exposes a second gesture-derived interface while Full is
    /// active, regardless of preset. Reset and corrupt-file fallback return
    /// the same content (`builtin_preset("full_hand")`), keeping restart/live
    /// parity. Menu gestures stay left-only (see `enforce_system_left_only`).
    pub fn defaults() -> GestureStore {
        let mut bindings = [[Binding::unbound(); TARGETS]; HANDS];
        for hand in 0..HANDS {
            let h = &mut bindings[hand];
            for (t, source) in [(20, 5), (21, 1), (22, 2), (23, 3), (24, 4)] {
                h[t] = Binding::analog(source);
            }
        }
        // Left pinky pinch → system click only (dashboard stays reachable;
        // the right hand never carries system gestures). Pinch conditions
        // carry trip distances in tenths of a palm width: 8 = 0.8 palm
        // widths, a deliberate approach to a touching pinch (the old 0.5 cm
        // floor sat below what a landmark-measured pinch ever reaches).
        bindings[0][12] = Binding { conds: [Cond::new(8, 8), Cond::OFF, Cond::OFF, Cond::OFF], ..Binding::unbound() };
        GestureStore { version: 4, capacitive: false, full: true, preset: "full_hand".into(), mirror: true, bindings, joystick: JoystickConfig::default() }
    }

    /// Mirror enforcement: with mirroring on the right column follows the
    /// edited side, but system click/touch (menu/dashboard) stay left-only —
    /// the right hand can never publish a system gesture, even mirrored.
    pub fn enforce_system_left_only(&mut self) {
        self.bindings[1][12] = Binding::unbound();
        self.bindings[1][13] = Binding::unbound();
    }

    /// Copies the edited hand onto the other one while mirroring (left is
    /// canonical for right-hand edits) and re-applies the system left-only
    /// rule afterwards.
    pub fn mirror_from(&mut self, edited: usize) {
        if edited == 0 {
            self.bindings[1] = self.bindings[0];
        } else {
            self.bindings[0] = self.bindings[1];
        }
        self.enforce_system_left_only();
    }

    fn valid(hand: i32, target: i32) -> Option<(usize, usize)> {
        if (0..HANDS as i32).contains(&hand) && (0..TARGETS as i32).contains(&target) {
            Some((hand as usize, target as usize))
        } else {
            None
        }
    }

    /// Row summary for the bindings list: `"unbound"` (the UI maps the
    /// sentinel to i18n), `"Pinch ≤ 0.8 palm widths"`, `"Index ≥ 70% + …"`,
    /// `"Middle ≥ 70%"`.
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
        if matches!(first.kind, 0 | 6 | 7 | 8) {
            // Pinch thresholds are distances in tenths of a palm width.
            s.push_str(&format!(" ≤ {:.1} palm widths", first.thresh as f32 / 10.));
        } else if first.kind >= 1 {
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
        let sanitize = |k: i32, th: i32| Cond::new(k.clamp(-1, 11), th.clamp(1, 95));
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
        self.enforce_system_left_only();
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
        if self.version!=4 {return Err("unsupported input schema".into());}
        self.joystick.validate()?;
        if self.preset.is_empty() || self.preset.len()>64 {return Err("invalid preset name".into());}
        for b in self.bindings.iter().flatten() {
            if !(-1..=11).contains(&b.source) || !(0..=95).contains(&b.deadzone) || !(-200..=200).contains(&b.gain)
                || !(0..=50).contains(&b.hysteresis) || b.debounce_ms>500 {return Err("invalid binding options".into());}
            for c in b.conds.iter().chain(std::iter::once(&b.alt)) {
                if !(-1..=11).contains(&c.kind) || !(1..=95).contains(&c.thresh) {return Err("invalid condition".into());}
            }
        }
        Ok(())
    }
    pub fn driver_profile(&self)->serde_json::Value {
        let id=if BUILTIN_PRESETS.contains(&self.preset.as_str()) {self.preset.as_str()}else{"custom"};
        serde_json::json!({"schema_version":1,"settings":{
            "input.capacitive_sensing":self.capacitive,"input.full_tracking":self.full,
            "input.preset":id}})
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
        if let Ok(mut store)=serde_json::from_str::<GestureStore>(&raw) {
            // Identity migration: stores saved before the neutral-preset
            // library keep their bindings and adopt the current preset id
            // (every legacy app-named identity maps through
            // `migrated_preset_name`; `controller_only` becomes `custom`).
            store.preset=migrated_preset_name(&store.preset);
            migrate_store(&mut store);
            if store.validate().is_ok() {return store;}
            return Self::defaults();
        }
        let Ok(doc) = serde_json::from_str::<GestureFile>(&raw) else {
            return GestureStore::defaults();
        };
        let mut store = GestureStore::defaults();
        store.full=doc.input_mode==2;
        store.capacitive=doc.input_mode==1;
        store.preset="custom".into();
        store.mirror = doc.mirror;
        for (h, row) in doc.bindings.iter().take(HANDS).enumerate() {
            for (t, b) in row.iter().take(TARGETS).enumerate() {
                let sanitize = |c: Cond| Cond::new(c.kind.clamp(-1, 11), c.thresh.clamp(1, 95));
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
        // Pre-v3 wire shape: pinch thresholds arrive as percentages of the
        // old strength ramp and are translated into centimetres.
        migrate_v2_pinch_thresholds(&mut store.bindings);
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
        5 => "Thumb",
        6 => "Middle pinch",
        7 => "Ring pinch",
        8 => "Pinky pinch",
        9 => "Clutch joystick X",
        10 => "Clutch joystick Y",
        11 => "Finger min",
        _ => "",
    }
}

/// Built-in preset ids. Presets are neutral input styles named for what they
/// do, not for any target app — capability states (controller-only,
/// curls-only) are owned by the Controls toggles, not the preset menu.
/// App compatibility (VRChat / ALVR / OpenGloves) is documented per preset in
/// `builtin_preset`, never shown as the primary label. Each id is also
/// recognized by the driver's `input.preset` enum (see `driver_profile`).
pub const BUILTIN_PRESETS: [&str; 3] = ["full_hand", "gesture_controller", "glove_index"];

/// Maps preset identities that existed before the neutral-preset library to
/// their current meaning (identity rename only — stored bindings are kept
/// verbatim so migration never loses data):
/// - `vrchat_safe` / `vrchat` -> `full_hand` (the full-skeleton preset),
/// - `controller_only` -> `custom` (a capability state, not a preset),
/// - `default` / `alvr` / `alvr_style` -> `gesture_controller`,
/// - `opengloves` -> `glove_index`.
pub fn migrated_preset_name(name: &str) -> String {
    match name {
        "vrchat_safe" | "vrchat" => "full_hand".into(),
        "controller_only" => "custom".into(),
        "default" | "alvr" | "alvr_style" => "gesture_controller".into(),
        "opengloves" => "glove_index".into(),
        other => other.into(),
    }
}

/// Reference palm width (cm) used to translate legacy pinch thresholds. The
/// v2 evaluator normalised pinch strength by a 0.65-palm-width ramp, so a v2
/// percentage `t` tripped at `(1 - t/100) × 0.65 × 7.5 cm`.
const LEGACY_PALM_CM: f32 = 7.5;

/// v2 → v3 binding migration: pinch thresholds were percentages of the old
/// strength ramp and are distances now, so each legacy percentage maps to the
/// tip distance that used to trip it. The intermediate v3 unit is centimetres
/// ×10, but the value is converted onward to palm-width units immediately and
/// clamped to the final legal range (0.1–9.5 palm widths). Curl thresholds
/// stay percentages and pass through.
fn migrate_v2_pinch_thresholds(bindings: &mut [[Binding; TARGETS]; HANDS]) {
    for row in bindings.iter_mut().flatten() {
        for c in row.conds.iter_mut().chain(std::iter::once(&mut row.alt)) {
            if matches!(c.kind, 0 | 6 | 7 | 8) {
                let dist_cm = (1. - c.thresh as f32 / 100.) * 0.65 * LEGACY_PALM_CM;
                // Straight to the final unit: centimetres → tenths of a palm
                // width on the 7.5 cm reference palm (÷ palm width × 10).
                c.thresh = ((dist_cm * 10. / LEGACY_PALM_CM).round() as i32).clamp(1, 95);
            }
        }
    }
}

/// v3 → v4 binding migration: pinch thresholds were centimetres (×10) and
/// are palm-width units (×10) now. The v3 reference palm was 7.5 cm, so a
/// stored v3 threshold `t` (tenths of cm) becomes `t / 7.5` tenths of a
/// palm width: the same physical tip distance in the new units.
fn migrate_v3_cm_to_palm_widths(bindings: &mut [[Binding; TARGETS]; HANDS]) {
    for row in bindings.iter_mut().flatten() {
        for c in row.conds.iter_mut().chain(std::iter::once(&mut row.alt)) {
            if matches!(c.kind, 0 | 6 | 7 | 8) {
                c.thresh = ((c.thresh as f32 / LEGACY_PALM_CM).round() as i32).clamp(1, 95);
            }
        }
    }
}

/// Brings a deserialized store up to the current schema. Schema v4 = pinch
/// condition thresholds are palm-width units (×10) instead of centimetres
/// (v3) or ramp percentages (v2). Idempotent: v4 stores pass through
/// untouched, so callers can run it on every load/import path before
/// validation.
pub fn migrate_store(store: &mut GestureStore) {
    // The v2 stage already emits final palm-width units, so the v3 centimetre
    // stage must only run for stores that genuinely stopped at v3.
    if store.version < 3 {
        migrate_v2_pinch_thresholds(&mut store.bindings);
        store.version = 4;
    } else if store.version < 4 {
        migrate_v3_cm_to_palm_widths(&mut store.bindings);
        store.version = 4;
    }
}

/// Strips the retired "— built-in" display suffix from a stored custom name.
/// The suffix was rendered by the UI and never part of the identity, but
/// exports saved through older builds could carry it; migration cleans it.
fn migrated_custom_name(name: &str) -> String {
    migrated_preset_name(name)
        .trim_end_matches(" — built-in")
        .trim_end_matches("— built-in")
        .trim_end()
        .to_string()
}

/// Content of one built-in preset. Restart/live parity: applying a preset and
/// restarting with the same preset name produce identical stores, because both
/// paths call this function (live: `input_preset_apply`; restart: the store is
/// persisted verbatim and loaded back). The shipped default/Reset fallback is
/// `full_hand`: the Full hand is safe by construction (single-interface
/// ownership is enforced structurally by the driver whenever Full is active),
/// and its bindings cover only what apps do not derive from the skeleton —
/// system click and the finger-curl telemetry. `gesture_controller` and
/// `glove_index` run Partial so bindings drive buttons/axes normally.
/// Compatibility notes (internal metadata, not user-facing labels):
/// `full_hand` serves full-skeleton apps such as VRChat; `gesture_controller`
/// mirrors the ALVR hand-tracking controller map; `glove_index` targets
/// OpenGloves / Index-knuckles-class glove drivers. Menu gestures stay
/// left-only under mirroring.
pub fn builtin_preset(name: &str) -> Option<GestureStore> {
    // Built-in pinch trip distance in tenths of a palm width: 0.8 palm
    // widths. A thumb tip meeting its fingertip reads ~0.3–0.6 palm widths
    // on the world landmarks, so 0.8 fires on a deliberate approach to a
    // touching pinch; the old 0.5 cm floor (~0.07 palm widths) sat below
    // what landmark noise ever reaches and could never trip.
    const PINCH_TRIP: i32 = 8;
    let pinch = |t: i32| Binding { conds: [Cond::new(0, t), Cond::OFF, Cond::OFF, Cond::OFF], ..Binding::unbound() };
    let one = |k: i32, t: i32| Binding { conds: [Cond::new(k, t), Cond::OFF, Cond::OFF, Cond::OFF], ..Binding::unbound() };
    let analog = |src: i32| Binding { source: src, ..Binding::unbound() };
    let mut s = GestureStore::defaults();
    match name {
        // Full hand tracking (shipped default, = `defaults()`): Full
        // skeleton on, bindings limited to what apps do not derive from the
        // skeleton — left pinky pinch -> system click and curl passthrough
        // telemetry. No synthesized gameplay booleans/scalars are exposed at
        // all. (Compatibility target: VRChat-class full-skeleton apps.)
        "full_hand" => {}
        // Gesture controller, Partial emulation: curls on, Full off, clicks
        // on, mirroring the ALVR hand-tracking map (compatibility target).
        // Index pinch -> trigger, finger-min
        // (middle/ring/pinky) -> grip, ring pinch -> A/X, middle pinch -> B/Y,
        // left pinky pinch -> system/menu, analog index curl -> trigger value,
        // finger-min curl -> grip force/value.
        "gesture_controller" => {
            for hand in 0..HANDS {
                let h = &mut s.bindings[hand];
                h[0] = pinch(PINCH_TRIP);
                h[1] = one(11, 70);
                h[2] = one(7, PINCH_TRIP);
                h[3] = one(6, PINCH_TRIP);
                h[10] = analog(11);
                h[11] = analog(1);
                if hand == 0 { h[12] = one(8, PINCH_TRIP); }
            }
            s.capacitive = true; s.full = false;
        }
        // Glove / Index compatible mapping for glove-expecting apps:
        // knuckles-compatible curls/components — five curl channels drive the
        // analog rows directly (trigger = index curl, grip = finger-min
        // force), the stick rides thumb X/Y, A = pinch, B = middle pinch,
        // left system = pinky pinch.
        "glove_index" => {
            for hand in 0..HANDS {
                let h = &mut s.bindings[hand];
                h[11] = analog(1);
                h[0] = one(1, 60);
                h[10] = analog(11);
                h[1] = one(11, 70);
                h[8] = analog(9);
                h[9] = analog(10);
                h[5] = one(5, 60);
                h[2] = pinch(PINCH_TRIP);
                h[3] = one(6, PINCH_TRIP);
                if hand == 0 { h[12] = one(8, PINCH_TRIP); }
                for (t, src) in [(20, 5), (21, 1), (22, 2), (23, 3), (24, 4)] { h[t] = analog(src); }
            }
            s.capacitive = true; s.full = false;
        }
        _ => return None,
    }
    s.preset = name.into();
    s.enforce_system_left_only();
    if s.validate().is_err() { return None; }
    Some(s)
}

/// Validates and normalizes a user-supplied custom preset name. Custom names
/// never shadow the built-ins (those are code-defined and the driver's
/// `input.preset` enum depends on them staying stable).
pub fn valid_preset_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() || n.len() > 64 { return Err("invalid preset name".into()); }
    if BUILTIN_PRESETS.contains(&n) { return Err("protected presets cannot be replaced".into()); }
    Ok(n.to_string())
}

/// One user-saved preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomPreset {
    pub name: String,
    pub store: GestureStore,
}

/// Library schema: version 4 = neutral, behavior-describing preset identities
/// (`full_hand`, `gesture_controller`, `glove_index`) over palm-width pinch
/// thresholds. Version 1/2/3 files are migrated on load/import: legacy
/// identities map through `migrated_preset_name`, retired "— built-in"
/// display suffixes are stripped from custom names, entries named after any
/// built-in are dropped without data loss (their content lives in the
/// code-defined presets) and capability-state presets are reproduced by the
/// Controls toggles. Entries that fail validation are dropped when loaded,
/// never fatal at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetLibrary {
    pub version: u32,
    pub presets: Vec<CustomPreset>,
}

impl Default for PresetLibrary {
    /// Version 4 from birth so an in-memory fresh library equals what
    /// `save_to` persists and `load_from` reads back (restart parity).
    fn default() -> Self {
        Self { version: 4, presets: Vec::new() }
    }
}

/// Rewrites pre-v3 entries into the current schema. Entries named after any
/// legacy or current built-in (`vrchat_safe`, `vrchat`, `controller_only`,
/// `default`, `alvr`, `alvr_style`, `opengloves`) collapse into the code-
/// defined presets or capability toggles with no data loss. Custom-named
/// entries keep their content, get their name cleaned through
/// `migrated_custom_name`, and pass through (the suppression flag field no
/// longer exists and is simply ignored during deserialization).
fn migrate_legacy_presets(presets: Vec<CustomPreset>) -> Vec<CustomPreset> {
    presets
        .into_iter()
        .filter(|p| !matches!(p.name.as_str(), "vrchat_safe" | "vrchat" | "controller_only" | "default" | "alvr" | "alvr_style" | "opengloves"))
        .map(|p| {
            let name = migrated_custom_name(&p.name);
            let mut store = p.store;
            store.preset = name.clone();
            CustomPreset { name, store }
        })
        .collect()
}

impl PresetLibrary {
    pub fn load() -> PresetLibrary {
        Self::load_from(&bridge_core::paths::input_presets_path())
    }

    pub fn load_from(path: &Path) -> PresetLibrary {
        let Ok(raw) = std::fs::read_to_string(path) else { return PresetLibrary::default() };
        match serde_json::from_str::<PresetLibrary>(&raw) {
            Ok(mut lib) if lib.version <= 4 => {
                if lib.version < 3 { lib.presets = migrate_legacy_presets(lib.presets); }
                // Entries saved before schema v4 carry older stores (pinch
                // thresholds as ramp percentages or centimetres); migrate in
                // place so they validate instead of being silently dropped.
                for preset in &mut lib.presets {
                    migrate_store(&mut preset.store);
                }
                lib.version = 4;
                lib.retain_valid();
                lib
            }
            _ => PresetLibrary::default(),
        }
    }

    fn retain_valid(&mut self) {
        self.presets.retain(|p| valid_preset_name(&p.name).is_ok()
            && !BUILTIN_PRESETS.contains(&p.name.as_str())
            && p.store.validate().is_ok());
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
        let mut lib = self.clone(); lib.version = 4; lib.retain_valid();
        let text = serde_json::to_vec_pretty(&lib)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write(path, &text)
    }

    pub fn get(&self, name: &str) -> Option<GestureStore> {
        self.presets.iter().find(|p| p.name == name).map(|p| p.store.clone())
    }

    /// Inserts or replaces one custom preset (name + content validated).
    pub fn upsert(&mut self, store: GestureStore) -> Result<(), String> {
        let name = valid_preset_name(&store.preset)?;
        let mut preset = CustomPreset { name, store };
        preset.store.validate()?;
        self.presets.retain(|x| x.name != preset.name);
        self.presets.push(preset);
        Ok(())
    }

    /// Removes one custom preset; built-ins are rejected. Returns whether
    /// anything was removed.
    pub fn remove(&mut self, name: &str) -> Result<bool, String> {
        valid_preset_name(name)?;
        let before = self.presets.len();
        self.presets.retain(|x| x.name != name);
        Ok(self.presets.len() != before)
    }

    /// Writes the exchange file: custom presets plus one extra entry for the
    /// currently applied store (so a tweaked built-in can travel to another
    /// machine). Atomic replacement; returns the entry count.
    pub fn export_to(&self, extra: Option<&GestureStore>, path: &Path) -> std::io::Result<usize> {
        let mut out = PresetLibrary { version: 4, presets: self.presets.clone() };
        if let Some(store) = extra {
            if out.presets.iter().all(|p| p.name != store.preset) {
                out.presets.push(CustomPreset { name: store.preset.clone(), store: store.clone() });
            }
        }
        let n = out.presets.len();
        // The transfer file bypasses the custom-only filter: a tweaked
        // built-in travels under its own name and the importer decides to
        // skip it (code wins over a stale file copy).
        let text = serde_json::to_vec_pretty(&out)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write(path, &text)?;
        Ok(n)
    }

    /// Reads an exchange file and merges its entries: customs are upserted,
    /// built-in-named entries are skipped (code wins), invalid entries are
    /// dropped. Returns (imported, skipped). The target library is only
    /// mutated when every surviving entry is valid.
    pub fn import_from(&mut self, path: &Path) -> Result<(usize, usize), String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let lib: PresetLibrary = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if lib.version > 4 { return Err("unsupported preset schema".into()); }
        // Pre-v3 transfer files are migrated (legacy preset identities
        // collapse into the current presets / capability toggles); v3 passes
        // through.
        let mut imported = 0; let mut skipped = 0;
        for p in migrate_legacy_presets(lib.presets) {
            match valid_preset_name(&p.name) {
                Err(_) => skipped += 1,
                Ok(_) if BUILTIN_PRESETS.contains(&p.name.as_str()) => skipped += 1,
                Ok(_) => {
                    let mut store = p.store;
                    store.preset = p.name;
                    migrate_store(&mut store);
                    match self.upsert(store) {
                        Ok(()) => imported += 1,
                        Err(_) => skipped += 1,
                    }
                }
            }
        }
        Ok((imported, skipped))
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
        // Shipped default is the neutral full-hand preset: Full on, curls on
        // (analog passthrough), actions unbound, left system only.
        assert_eq!(s.preset, "full_hand");
        assert!(s.full);
        assert!(!s.capacitive);
        assert!(s.mirror);
        for hand in 0..HANDS {
            // All action rows unbound (system/pose/skeleton only).
            for t in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11] {
                assert!(!s.is_bound(hand as i32, t as i32), "action target {t} should be unbound");
            }
            // Curl passthrough telemetry stays bound.
            for (t, src) in [(20, 5), (21, 1), (22, 2), (23, 3), (24, 4)] {
                assert_eq!(s.bindings[hand][t].source, src);
            }
        }
        // Left pinky pinch → system click; right system never bound.
        assert_eq!(s.bindings[0][12].conds[0], Cond::new(8, 8));
        assert!(!s.bindings[1][12].is_bound());
        assert_eq!(s, builtin_preset("full_hand").unwrap());
    }

    #[test]
    fn summary_formats_unbound_pinch_and_multi_cond() {
        let mut s = GestureStore::defaults();
        // Defaults bind only system + curls; seed the summary fixtures.
        s.set_binding(0, 0, [0, -1, -1, -1, -1], [8, 70, 70, 70, 70]);
        s.set_binding(0, 1, [1, 2, 3, 4, -1], [70, 70, 70, 70, 70]);
        s.set_binding(0, 3, [2, -1, -1, -1, -1], [70, 70, 70, 70, 70]);
        assert_eq!(s.summary(0, 4), "unbound");
        assert_eq!(s.summary(0, 0), "Pinch ≤ 0.8 palm widths");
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
    fn menu_bindings_stay_left_only_under_mirroring() {
        let mut s = GestureStore::defaults();
        // A left-hand edit mirrors to the right except the system rows.
        s.set_binding(0, 12, [8, -1, -1, -1, -1], [70, 70, 70, 70, 70]);
        s.mirror_from(0);
        assert!(s.bindings[0][12].is_bound());
        assert!(!s.bindings[1][12].is_bound(), "right system click must never mirror");
        assert!(!s.bindings[1][13].is_bound(), "right system touch must never mirror");
        // A right-hand edit still lands on the left (menu side), never stays
        // on the right.
        s.set_binding(1, 12, [8, -1, -1, -1, -1], [60, 70, 70, 70, 70]);
        s.mirror_from(1);
        assert_eq!(s.bindings[0][12].conds[0], Cond::new(8, 60));
        assert!(!s.bindings[1][12].is_bound());
        // Built-ins always re-enforce the rule.
        for name in BUILTIN_PRESETS {
            let p = builtin_preset(name).unwrap();
            assert!(!p.bindings[1][12].is_bound() && !p.bindings[1][13].is_bound(), "{name} right system");
        }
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

    #[test]
    fn v2_stores_migrate_pinch_thresholds_to_palm_widths() {
        // A v2 store (pinch thresholds as ramp percentages) loads migrated:
        // version bumps to 4 and every pinch condition maps through the v3
        // centimetre stage to palm-width units, while curl thresholds pass
        // through.
        let path = tmp_path("v2-pinch");
        let mut old = builtin_preset("gesture_controller").unwrap();
        old.version = 2;
        // Write true v2 pinch percentages (the preset itself carries v4).
        old.bindings[0][0].conds[0] = Cond::new(0, 70);
        old.bindings[0][2].conds[0] = Cond::new(7, 70);
        old.bindings[0][3].conds[0] = Cond::new(6, 70);
        old.bindings[0][12].conds[0] = Cond::new(8, 70);
        std::fs::write(&path, serde_json::to_string(&old).unwrap()).expect("write v2 store");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.version, 4);
        // 70% of the old 0.65-palm ramp ≈ 1.46 cm ≈ 0.2 palm widths on the
        // 7.5 cm reference palm (stored ×10).
        assert_eq!(loaded.bindings[0][0].conds[0], Cond::new(0, 2));
        assert_eq!(loaded.bindings[0][2].conds[0], Cond::new(7, 2));
        assert_eq!(loaded.bindings[0][12].conds[0], Cond::new(8, 2));
        // Curl conditions keep their percentages.
        assert_eq!(loaded.bindings[0][1].conds[0], Cond::new(11, 70));
        // Saved pinch percentages at the extremes clamp into the legal range.
        let path2 = tmp_path("v2-pinch-extremes");
        let mut extreme = GestureStore::defaults();
        extreme.version = 2;
        extreme.bindings[0][12] = Binding { conds: [Cond::new(8, 5), Cond::OFF, Cond::OFF, Cond::OFF], ..Binding::unbound() };
        extreme.bindings[0][2] = Binding { conds: [Cond::new(7, 95), Cond::OFF, Cond::OFF, Cond::OFF], ..Binding::unbound() };
        std::fs::write(&path2, serde_json::to_string(&extreme).unwrap()).expect("write v2 extremes");
        let loaded = GestureStore::load_from(&path2);
        assert_eq!(loaded.bindings[0][12].conds[0], Cond::new(8, 6), "5% was nearly 4.6 cm ≈ 0.6 palm widths");
        assert_eq!(loaded.bindings[0][2].conds[0], Cond::new(7, 1), "95% was a touching pinch, clamped to the floor");
        // The migrated store round-trips as v4.
        let path3 = tmp_path("v2-pinch-roundtrip");
        loaded.save_to(&path3).expect("save migrated");
        assert_eq!(GestureStore::load_from(&path3), loaded);
        for p in [&path, &path2, &path3] { let _ = std::fs::remove_file(p); }
    }

    #[test]
    fn v3_stores_migrate_cm_pinch_thresholds_to_palm_widths() {
        // A v3 store (pinch thresholds as centimetres ×10) loads migrated:
        // the same physical tip distance expressed in tenths of a palm width
        // on the 7.5 cm reference palm (15 tenths-cm = 1.5 cm = 2.0 widths).
        let path = tmp_path("v3-pinch");
        let mut old = builtin_preset("gesture_controller").unwrap();
        old.version = 3;
        old.bindings[0][0].conds[0] = Cond::new(0, 15);
        old.bindings[0][12].conds[0] = Cond::new(8, 5);
        std::fs::write(&path, serde_json::to_string(&old).unwrap()).expect("write v3 store");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.version, 4);
        assert_eq!(loaded.bindings[0][0].conds[0], Cond::new(0, 2));
        assert_eq!(loaded.bindings[0][12].conds[0], Cond::new(8, 1), "0.5 cm ≈ 0.7 palm widths, clamped to the floor");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn preset_library_entries_with_old_stores_migrate_instead_of_dropping() {
        // A v4 library saved before the palm-width schema carries v2 stores;
        // loading migrates each entry so it survives retain_valid.
        let path = tmp_path("library-v2-stores");
        let mut custom = builtin_preset("gesture_controller").unwrap();
        custom.preset = "my pinches".into();
        custom.version = 2;
        // A true v2 percentage: migrates to the 2.0-palm-width-equivalent
        // distance.
        custom.bindings[0][0].conds[0] = Cond::new(0, 70);
        let v2 = format!(
            r#"{{"version":4,"presets":[{{"name":"my pinches","store":{}}}]}}"#,
            serde_json::to_string(&custom).unwrap(),
        );
        std::fs::write(&path, v2).expect("write library");
        let lib = PresetLibrary::load_from(&path);
        let got = lib.get("my pinches").expect("v2 store entry survives");
        assert_eq!(got.version, 4);
        assert_eq!(got.bindings[0][0].conds[0], Cond::new(0, 2));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn builtin_presets_validate_and_match_their_spec_tables() {
        for name in BUILTIN_PRESETS {
            let s = builtin_preset(name).expect(name);
            s.validate().expect("built-ins are always valid");
            assert_eq!(s.preset, name);
        }
        assert!(builtin_preset("nope").is_none());

        // Gesture controller = Partial emulation: trigger pinch, finger-min
        // grip, A ring pinch, B middle pinch, left system pinky pinch, analog
        // index curl -> trigger value, finger-min -> grip force, curls on.
        let base = builtin_preset("gesture_controller").unwrap();
        assert_eq!(base.bindings[0][0].conds[0], Cond::new(0, 8));
        assert_eq!(base.bindings[0][1].conds[0], Cond::new(11, 70));
        assert_eq!(base.bindings[0][2].conds[0], Cond::new(7, 8));
        assert_eq!(base.bindings[0][3].conds[0], Cond::new(6, 8));
        assert_eq!(base.bindings[0][10].source, 11);
        assert_eq!(base.bindings[0][11].source, 1);
        assert_eq!(base.bindings[0][12].conds[0], Cond::new(8, 8));
        assert!(!base.bindings[1][12].is_bound());
        assert!(base.capacitive && !base.full);

        // Full hand tracking is the shipped default verbatim:
        // system/pose/skeleton only, no synthesized action bindings, curls
        // passthrough allowed.
        let full_hand = builtin_preset("full_hand").unwrap();
        assert_eq!(full_hand, GestureStore::defaults());
        for hand in full_hand.bindings.iter() {
            for t in [0usize, 1, 2, 3, 10, 11] {
                assert!(!hand[t].is_bound(), "full_hand action target {t} must stay unbound");
            }
        }
        assert!(full_hand.full && !full_hand.capacitive);
        assert!(builtin_preset("vrchat_safe").is_none() && builtin_preset("controller_only").is_none()
            && builtin_preset("default").is_none() && builtin_preset("vrchat").is_none()
            && builtin_preset("alvr_style").is_none() && builtin_preset("opengloves").is_none(),
            "removed preset ids are gone");

        // Glove / Index compatible: curl passthrough on all five curl rows.
        let og = builtin_preset("glove_index").unwrap();
        for (t, src) in [(20, 5), (21, 1), (22, 2), (23, 3), (24, 4)] {
            assert_eq!(og.bindings[1][t].source, src);
        }

    }

    #[test]
    fn legacy_preset_identities_migrate_without_data_loss() {
        // Applied-store identity mapping keeps bindings verbatim.
        let path = tmp_path("legacy-store");
        let mut old = builtin_preset("gesture_controller").unwrap();
        old.preset = "default".into(); // as saved before the renames
        old.save_to(&path).expect("save");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.preset, "gesture_controller");
        assert_eq!(loaded.bindings, old.bindings);
        let _ = std::fs::remove_file(&path);

        // vrchat_safe / vrchat applied stores -> full_hand (content identical).
        let path = tmp_path("legacy-vrchat");
        let mut old = builtin_preset("full_hand").unwrap();
        old.preset = "vrchat_safe".into();
        old.save_to(&path).expect("save");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.preset, "full_hand");
        assert_eq!(loaded.bindings, builtin_preset("full_hand").unwrap().bindings);
        let mut old = builtin_preset("full_hand").unwrap();
        old.preset = "vrchat".into();
        old.save_to(&path).expect("save");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.preset, "full_hand");
        assert_eq!(loaded.bindings, builtin_preset("full_hand").unwrap().bindings);
        let _ = std::fs::remove_file(&path);

        // controller_only applied store -> custom capability state; the
        // both-toggles-off state is preserved with its (inert) bindings.
        let path = tmp_path("legacy-controller");
        let mut old = GestureStore::defaults();
        old.bindings = [[Binding::unbound(); TARGETS]; HANDS];
        old.capacitive = false; old.full = false; old.mirror = false;
        old.preset = "controller_only".into();
        old.save_to(&path).expect("save");
        let loaded = GestureStore::load_from(&path);
        assert_eq!(loaded.preset, "custom");
        assert!(!loaded.full && !loaded.capacitive);
        assert_eq!(loaded.bindings, [[Binding::unbound(); TARGETS]; HANDS]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn preset_library_legacy_files_and_transfers_migrate_to_v4() {
        // A v1 library file (with the old suppress field present) migrates:
        // legacy builtin-named entries collapse into the code-defined
        // presets, customs pass through (retired display suffixes stripped).
        let path = tmp_path("library-v1");
        let mut custom = builtin_preset("glove_index").unwrap();
        custom.preset = "glove tune".into();
        let mut suffixed = custom.clone();
        suffixed.preset = "glove tune — built-in".into();
        let v1 = format!(
            r#"{{"version":1,"presets":[
                {{"name":"vrchat_safe","store":{}}},
                {{"name":"controller_only","store":{}}},
                {{"name":"glove tune — built-in","store":{}}}
            ]}}"#,
            serde_json::to_string(&builtin_preset("full_hand").unwrap()).unwrap(),
            serde_json::to_string(&GestureStore::defaults()).unwrap(),
            serde_json::to_string(&suffixed).unwrap(),
        );
        std::fs::write(&path, v1).expect("write v1 library");
        let lib = PresetLibrary::load_from(&path);
        assert_eq!(lib.version, 4);
        assert_eq!(lib.presets.len(), 1, "legacy builtin-named entries collapse, customs survive");
        assert_eq!(lib.get("glove tune"), Some(custom.clone()));
        assert!(lib.get("glove tune — built-in").is_none(), "display suffix stripped");
        let _ = std::fs::remove_file(&path);

        // A legacy transfer file with a `default` entry imports as
        // gesture_controller? No: builtin-named entries are skipped in favor
        // of code-defined presets; the (identical) content survives as the
        // builtin.
        let export_path = tmp_path("transfer-v1");
        let applied = builtin_preset("gesture_controller").unwrap();
        let mut old_named = applied.clone();
        old_named.preset = "default".into();
        let v1 = format!(
            r#"{{"version":1,"presets":[{{"name":"default","store":{}}}]}}"#,
            serde_json::to_string(&old_named).unwrap(),
        );
        std::fs::write(&export_path, v1).expect("write v1 transfer");
        let mut target = PresetLibrary::default();
        let (imported, skipped) = target.import_from(&export_path).expect("import v1");
        // The legacy name collapses into the v2 builtin before the merge, so
        // nothing is imported or skipped; the content lives in the builtin.
        assert_eq!((imported, skipped), (0, 0));
        assert!(target.get("alvr_style").is_none() && target.get("default").is_none());
        let _ = std::fs::remove_file(&export_path);

        // A v2-era library file migrates in place; the v4 result round-trips
        // stably and never resurrects legacy names. The file is built the
        // way a real v2 save looked: library version 2 and stores that carry
        // version 2 with pinch thresholds as ramp PERCENTAGES (a blind
        // version-string rewrite of a v4 file would fabricate an impossible
        // "v2" store with palm-width thresholds, which double-migrates by
        // design).
        let path = tmp_path("library-v2");
        let mut lib = PresetLibrary::default();
        let mut pct_store = builtin_preset("glove_index").unwrap();
        pct_store.preset = "glove tune".into();
        // True v2 content: every pinch condition is a ramp percentage. The
        // version downgrade happens on the serialized doc below (upsert
        // validates the current schema, so the in-memory store stays v4).
        pct_store.bindings[0][0].conds[0] = Cond::new(0, 70);
        pct_store.bindings[0][2].conds[0] = Cond::new(7, 70);
        pct_store.bindings[0][3].conds[0] = Cond::new(6, 70);
        pct_store.bindings[0][12].conds[0] = Cond::new(8, 70);
        lib.upsert(pct_store).expect("upsert");
        // save_to always persists the current schema, so a genuine v2 file is
        // written by serializing and downgrading the version fields.
        let mut doc = serde_json::to_value(&lib).unwrap();
        doc["version"] = serde_json::json!(2);
        doc["presets"][0]["store"]["version"] = serde_json::json!(2);
        std::fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).expect("write v2 library");
        let migrated = PresetLibrary::load_from(&path);
        assert_eq!(migrated.version, 4);
        let got = migrated.get("glove tune").expect("entry survives the v2 migration");
        assert_eq!(got.version, 4);
        for (t, kind) in [(0, 0), (2, 7), (3, 6), (12, 8)] {
            assert_eq!(got.bindings[0][t].conds[0], Cond::new(kind, 2), "70% ramp maps to 0.2 palm widths");
        }
        let roundtrip = tmp_path("library-v2-roundtrip");
        migrated.save_to(&roundtrip).expect("save migrated");
        assert_eq!(PresetLibrary::load_from(&roundtrip), migrated, "v4 roundtrip is stable");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&roundtrip);
    }

    #[test]
    fn preset_apply_save_delete_roundtrip_with_restart_parity() {
        let path = tmp_path("library");
        let _ = std::fs::remove_file(&path);
        let mut lib = PresetLibrary::default();
        let mut tweaked = builtin_preset("glove_index").unwrap();
        tweaked.preset = "my gloves".into();
        tweaked.bindings[0][2] = Binding::unbound();
        lib.upsert(tweaked.clone()).expect("upsert");
        lib.save_to(&path).expect("save");
        // Restart parity: loading the library back yields the same entry.
        let reloaded = PresetLibrary::load_from(&path);
        assert_eq!(reloaded, lib);
        assert_eq!(reloaded.get("my gloves"), Some(tweaked.clone()));
        // Applying is idempotent: apply, save, reload == apply again.
        let applied = reloaded.get("my gloves").unwrap();
        applied.save_to(&tmp_path("applied-store")).expect("save store");
        assert_eq!(GestureStore::load_from(&tmp_path("applied-store")), applied);
        // Built-in names are protected; delete is custom-only.
        assert!(lib.upsert(builtin_preset("full_hand").unwrap()).is_err());
        assert!(lib.remove("full_hand").is_err());
        assert!(lib.remove("my gloves").expect("remove"));
        assert!(lib.get("my gloves").is_none());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&tmp_path("applied-store"));
    }

    #[test]
    fn preset_library_drops_invalid_entries_and_corrupt_files() {
        let path = tmp_path("library-bad");
        std::fs::write(&path, "{not json").expect("write");
        assert_eq!(PresetLibrary::load_from(&path), PresetLibrary::default());
        let mut lib = PresetLibrary::default();
        let mut bad = builtin_preset("glove_index").unwrap();
        bad.preset = "bad thresholds".into();
        bad.bindings[0][0].conds[0].thresh = 500; // validate() must reject
        lib.presets.push(CustomPreset { name: bad.preset.clone(), store: bad });
        lib.save_to(&path).expect("save drops invalid entries");
        assert!(PresetLibrary::load_from(&path).presets.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn preset_export_import_moves_customs_and_skips_builtins_atomically() {
        let export_path = tmp_path("export");
        let _ = std::fs::remove_file(&export_path);
        let mut lib = PresetLibrary::default();
        let mut mine = builtin_preset("glove_index").unwrap();
        mine.preset = "gloves tweaked".into();
        lib.upsert(mine).expect("upsert");
        // Export customs plus the (built-in-named) applied store.
        let applied = builtin_preset("gesture_controller").unwrap();
        let n = lib.export_to(Some(&applied), &export_path).expect("export");
        assert_eq!(n, 2);
        // Import into a fresh library: customs upserted, builtin names skipped.
        let mut target = PresetLibrary::default();
        let (imported, skipped) = target.import_from(&export_path).expect("import");
        assert_eq!((imported, skipped), (1, 1));
        assert!(target.get("gloves tweaked").is_some());
        assert!(target.get("gesture_controller").is_none());
        // Corrupt exchange file: error, and the library stays untouched.
        std::fs::write(&export_path, "{oops").expect("write");
        let before = target.clone();
        assert!(target.import_from(&export_path).is_err());
        assert_eq!(target, before);
        let _ = std::fs::remove_file(&export_path);
    }
}

#[cfg(test)]
mod joystick_compat_tests {
    use super::*;
    #[test]
    fn pre_joystick_profiles_load_with_safe_defaults_and_roundtrip() {
        let original=builtin_preset("glove_index").unwrap();
        let mut json=serde_json::to_value(&original).unwrap();
        json.as_object_mut().unwrap().remove("joystick");
        let loaded:GestureStore=serde_json::from_value(json).unwrap();
        assert_eq!(loaded,original);
        assert_eq!(loaded.bindings[0][8].source,9);
        assert_eq!(loaded.bindings[0][9].source,10);
        assert_eq!(loaded.joystick,JoystickConfig::default());
        loaded.validate().unwrap();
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

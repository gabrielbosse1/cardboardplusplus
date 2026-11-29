#pragma once
// Driver-owned settings system: schema, validation, persistence, apply
// modes, presets, and profiles. The driver is the single source of truth —
// the bridge only renders what this module reports and sends change intents.
//
// Persistence is a JSON document in the driver's user-data directory,
// written atomically (temp file + fsync + rename) with a `.bak` copy kept
// from the last known-good write. A corrupt file never crashes SteamVR:
// load falls back to the backup, then to defaults, and reports the recovery
// through WasRecoveredFromCorrupt() so the bridge can show a notice.
//
// This module is intentionally free of SteamVR/FFmpeg/Vulkan includes so it
// builds and tests standalone on Windows and Linux; the HmdDriver wires the
// apply callback and feeds capability probe results in.
#include <cstdint>
#include <functional>
#include <map>
#include <mutex>
#include <string>
#include <vector>
#include "Json.h"

namespace cbpp {

// S prefix: X11 Bool/Int macros collide with bare member names.
enum class SettingType { SBool, SInt, SFloat, SEnum };

// How a value reaches real behavior:
//   Hot            - applies immediately (flag flips or encoder restarts mid-stream).
//   StreamRestart  - the encode session re-initializes as part of applying
//                    (fresh SPS/PPS + IDR); SteamVR keeps rendering.
//   SteamVRRestart - only loaded when SteamVR (re)loads the driver.
enum class ApplyMode { Hot, StreamRestart, SteamVRRestart };

struct SettingOption {
    std::string value;    // wire value (e.g. "h264_nvenc")
    bool supported = true;
    std::string reason;   // why unsupported, shown by the bridge as a tooltip
};

struct SettingDesc {
    std::string id;
    std::string label_en, label_pt, desc_en, desc_pt;  // localization-ready (en + pt-BR)
    SettingType type = SettingType::SInt;
    ApplyMode apply_mode = ApplyMode::Hot;
    // Int/Float bounds and step; Enum uses options. Bool ignores these.
    int64_t min_int = 0, max_int = 0, step_int = 1;
    double min_float = 0, max_float = 0, step_float = 1;
    double default_float = 0;
    int64_t default_int = 0;
    bool default_bool = false;
    std::string default_string;
    std::vector<SettingOption> options;
    // When set, the value is a driver-maintained fact (e.g. the phone decoder
    // cap reported via CARDBOARD_CAP); client `set` requests are refused.
    bool read_only = false;
    // When non-empty, changes require the parent setting's requested value to
    // equal depends_equal. The driver enforces this regardless of UI order.
    std::string depends_on;
    Json depends_equal;
};

enum class SetValueResult {
    Ok,
    UnknownSetting,
    ReadOnly,
    BadType,
    OutOfRange,
    UnsupportedValue,
    DependencyViolation,
    InternalError,
};

struct SetOutcome {
    SetValueResult result = SetValueResult::Ok;
    std::string detail;       // human-readable reason for rejections
    bool pending = false;     // effective != requested after this change
    std::string restart;      // "", "stream" or "steamvr" when a restart is required
};

class DriverSettings;

// SteamVR-facing geometry resolved from a loaded store: what
// GetRecommendedRenderTargetSize must report after Activate (render.*), plus
// the headset IPD. This is the SteamVR render target — deliberately distinct
// from the encoded stream size (stream.width/height, encoder rebuild path).
// SteamVR may scale the reported base with its own user render scale.
struct RenderGeometry {
    int width_per_eye = 960;
    int height_per_eye = 1080;
    float ipd_meters = 0.064f;
};
// Pure: reads effective values with schema-default fallbacks so callers and
// tests share one resolution path.
RenderGeometry ResolveRenderGeometry(const DriverSettings& settings);

class DriverSettings; // (forward declared above)

class DriverSettings {
public:
    static constexpr uint32_t kSchemaVersion = 1;

    // Per-user storage location for the settings document. Windows:
    // %APPDATA%\CardboardPlusPlus; Linux: $XDG_DATA_HOME or
    // $HOME/.local/share + CardboardPlusPlus. Never a SteamVR-owned path, so
    // Steam updates cannot wipe user settings.
    static std::string DefaultStorageDir();

    // `storage_dir` is where driver_settings.json lives; created on demand.
    // An empty dir means "defaults only, no persistence" (used by tests that
    // exercise pure validation).
    explicit DriverSettings(std::string storage_dir);

    // Loads the persisted document (then the .bak on corruption, then
    // defaults). Returns true when any file was read successfully.
    bool Load();

    // Writes the current requested values atomically; false when the write
    // could not be completed (logged by the caller).
    bool Save();

    // Recommended/known values. Defaults are effective from construction, so
    // a driver with no persisted file still reports a complete state.
    static std::vector<SettingDesc> BuildSchema();
    const std::vector<SettingDesc>& Schema() const { return schema_; }
    const SettingDesc* Find(const std::string& id) const;

    // Values the user asked for (defaults when unset).
    Json GetRequested(const std::string& id) const;
    // Values currently applied to real behavior.
    Json GetEffective(const std::string& id) const;
    bool IsPending(const std::string& id) const;

    // Validates, persists, and (when the apply mode allows) applies one
    // change. On success the `changed` broadcast is the caller's job.
    SetOutcome RequestChange(const std::string& id, const Json& value);

    // Validates and persists without invoking the apply hook (used by legacy
    // multi-field pushes so a group of values triggers one encoder rebuild).
    // Non-hot settings are marked pending until the driver reports effective.
    SetOutcome RequestChangeDeferred(const std::string& id, const Json& value);

    // Marks the listed settings' requested values as effective (driver calls
    // this after it actually applied a deferred group).
    void MarkSettingsEffective(const std::vector<std::string>& ids);


    // The driver's apply hook: attempts to make `value` effective for `id`,
    // returning false + a reason when it could not (the value stays requested
    // and pending).
    using ApplyFn = std::function<bool(const std::string& id, const Json& value, std::string& err)>;
    void SetApplyFn(ApplyFn fn) { apply_fn_ = std::move(fn); }

    // The driver reports the value it actually made effective (after an
    // apply, a fallback, or a load). This is what `get_state` exposes.
    void SetEffective(const std::string& id, const Json& value);
    // Marks every SteamVRRestart setting effective (driver reload path).
    void MarkAllEffective();
    // Driver-maintained fact (read_only schema entries, e.g. the phone
    // decoder cap). Bypasses validation, writes through, and reports as both
    // requested and effective.
    SetOutcome SetFact(const std::string& id, const Json& value);

    // Capability probe results (encoder probing reports here; probing lives
    // outside this module so it stays testable without FFmpeg).
    void SetOptionSupport(const std::string& setting_id, const std::string& option_value,
                          bool supported, const std::string& reason);

    // Maintenance operations, all through the same validation path as `set`.
    SetOutcome ResetDefaults();
    SetOutcome ApplyPreset(const std::string& name);
    static const std::vector<std::string>& PresetNames();
    // Atomic-or-rollback preset apply: validates the whole bundle first; on
    // any validation failure nothing is changed.
    std::vector<SetOutcome> ApplyPresetDetailed(const std::string& name, bool commit);

    // Versioned portable profile (schema_version + settings object). Unknown
    // fields are dropped, values are validated, older versions migrate.
    std::string ExportProfile() const;
    // Returns per-setting outcomes; an empty settings object or a version too
    // new is rejected wholesale (nothing applied).
    std::vector<SetOutcome> ImportProfile(const std::string& json_text, bool commit);

    bool WasRecoveredFromCorrupt() const { return recovered_from_corrupt_; }
    const std::vector<std::string>& UnknownKeysFromLoad() const { return unknown_keys_; }
    uint32_t LoadedSchemaVersion() const { return loaded_schema_version_; }

    // Validation helper shared with `set` and profile import: returns Ok and
    // the normalized value, or a rejection reason.
    SetOutcome ValidateValue(const SettingDesc& desc, const Json& value, Json& normalized) const;

private:
    // Locking: every public method takes the mutex; private helpers assume it
    // is held. Call chains stay acyclic (public wrappers -> *Locked helpers),
    // so no recursive locking is needed.
    void InitDefaultsLocked();
    SetOutcome RequestChangeLocked(const std::string& id, const Json& value);
    SetOutcome SetFactLocked(const std::string& id, const Json& value);
    void SetEffectiveLocked(const std::string& id, const Json& value);
    bool PersistLocked();
    mutable std::mutex lock_;

    std::string storage_dir_;
    std::vector<SettingDesc> schema_;
    std::map<std::string, Json> requested_;   // user-chosen (or default) values
    std::map<std::string, Json> effective_;   // values actually applied
    std::map<std::string, bool> pending_;
    ApplyFn apply_fn_;
    bool recovered_from_corrupt_ = false;
    std::vector<std::string> unknown_keys_;
    uint32_t loaded_schema_version_ = kSchemaVersion;
};

// Installs the module log sink (HmdDriver routes it into the SteamVR driver
// log; the default goes to stderr). Process-wide, call once at startup.
void SetSettingsLogSink(void (*sink)(const char*));

}  // namespace cbpp

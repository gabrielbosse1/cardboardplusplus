#include "DriverSettings.h"
#include "EncoderProbe.h"
#include "Platform.h"
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>

#ifdef _WIN32
#include <io.h>
#else
#include <unistd.h>
#endif

namespace fs = std::filesystem;

namespace cbpp {
namespace {

// Module-local log sink so this file stays linkable in standalone tests (the
// SteamVR DriverLog needs the openvr factory). HmdDriver installs the real
// sink at startup; default goes to stderr.
static void (*g_settings_log)(const char*) = nullptr;
static void SettingsLog(const char* what) {
    if (g_settings_log)
        g_settings_log(what);
    else
        PlatformLogStderr(what);
}

// True when two JSON values carry the same kind and payload. Used for
// dependency checks and preset rollback comparisons; Dump-and-compare would
// work but allocates.
SetOutcome Rej(SetValueResult r, std::string detail) {
    SetOutcome o;
    o.result = r;
    o.detail = std::move(detail);
    return o;
}

bool JsonEqual(const Json& a, const Json& b) {
    if (a.kind != b.kind) {
        // A request may send 60 as 60.0; compare across number kinds.
        if (a.IsNumber() && b.IsNumber()) {
            double x, y;
            return a.AsNumber(x) && b.AsNumber(y) && x == y;
        }
        return false;
    }
    switch (a.kind) {
        case Json::Kind::JNull: return true;
        case Json::Kind::JBool: return a.boolean == b.boolean;
        case Json::Kind::JInt: return a.integer == b.integer;
        case Json::Kind::JReal: return a.real == b.real;
        case Json::Kind::JString: return a.text == b.text;
        case Json::Kind::JArray:
        case Json::Kind::JObject: return a.Dump() == b.Dump();
    }
    return false;
}

// Rounds to the step grid anchored at min (integer settings use it for
// range/step validation; floats use a tolerance-based check).
bool OnStepGrid(double v, double min, double step) {
    if (step <= 0) return true;
    double k = (v - min) / step;
    double rounded = std::floor(k + 0.5);
    return std::fabs(k - rounded) < 1e-6;
}

double RoundToStep(double v, double min, double step) {
    if (step <= 0) return v;
    double k = (v - min) / step;
    double rounded = std::floor(k + 0.5);
    return min + rounded * step;
}

}  // namespace

std::string DriverSettings::DefaultStorageDir() {
#ifdef _WIN32
    const char* base = PlatformGetEnv("APPDATA");
    if (base && base[0]) return std::string(base) + "\\CardboardPlusPlus";
    return std::string();
#else
    const char* xdg = PlatformGetEnv("XDG_DATA_HOME");
    if (xdg && xdg[0]) return std::string(xdg) + "/CardboardPlusPlus";
    const char* home = PlatformGetEnv("HOME");
    if (home && home[0]) return std::string(home) + "/.local/share/CardboardPlusPlus";
    return std::string();
#endif
}

std::vector<SettingDesc> DriverSettings::BuildSchema() {
    std::vector<SettingDesc> s;
    auto Enum = [&](const char* id, const char* en, const char* pt, const char* den,
                    const char* dpt, ApplyMode mode, std::vector<SettingOption> opts,
                    const char* def) {
        SettingDesc d;
        d.id = id;
        d.label_en = en;
        d.label_pt = pt;
        d.desc_en = den;
        d.desc_pt = dpt;
        d.type = SettingType::SEnum;
        d.apply_mode = mode;
        d.options = std::move(opts);
        d.default_string = def;
        s.push_back(std::move(d));
    };
    auto Int = [&](const char* id, const char* en, const char* pt, const char* den,
                   const char* dpt, ApplyMode mode, int64_t min, int64_t max, int64_t step,
                   int64_t def) {
        SettingDesc d;
        d.id = id;
        d.label_en = en;
        d.label_pt = pt;
        d.desc_en = den;
        d.desc_pt = dpt;
        d.type = SettingType::SInt;
        d.apply_mode = mode;
        d.min_int = min;
        d.max_int = max;
        d.step_int = step;
        d.default_int = def;
        s.push_back(std::move(d));
    };
    auto Flt = [&](const char* id, const char* en, const char* pt, const char* den,
                   const char* dpt, ApplyMode mode, double min, double max, double step,
                   double def) {
        SettingDesc d;
        d.id = id;
        d.label_en = en;
        d.label_pt = pt;
        d.desc_en = den;
        d.desc_pt = dpt;
        d.type = SettingType::SFloat;
        d.apply_mode = mode;
        d.min_float = min;
        d.max_float = max;
        d.step_float = step;
        d.default_float = def;
        s.push_back(std::move(d));
    };
    auto Bool = [&](const char* id, const char* en, const char* pt, const char* den,
                    const char* dpt, ApplyMode mode, bool def) {
        SettingDesc d;
        d.id = id;
        d.label_en = en;
        d.label_pt = pt;
        d.desc_en = den;
        d.desc_pt = dpt;
        d.type = SettingType::SBool;
        d.apply_mode = mode;
        d.default_bool = def;
        s.push_back(std::move(d));
    };

    // Encoder group. The advertised option set derives from the platform
    // candidate list (EncoderProbe.h): encoders outside it (AMF on Linux,
    // VAAPI on Windows) are never offered, so an explicit request for them
    // is refused at validation instead of dead-locking the stream. Platform
    // candidates start supported=true and are corrected by the runtime probe
    // via SetOptionSupport(); libx264 ships with every FFmpeg build.
    {
#ifdef _WIN32
        const bool schemaWindows = true;
#else
        const bool schemaWindows = false;
#endif
        std::vector<SettingOption> encoderOptions;
        encoderOptions.push_back({"auto", true, ""});
        for (const char* candidate : cbpp::CandidateEncoders(schemaWindows)) {
            encoderOptions.push_back({candidate, true, ""});
        }
        encoderOptions.push_back({"libx264", true, ""});
        Enum("encoder.name", "Encoder", "Codificador",
             "Codec backend used for the video stream. Auto picks the best working one.",
             "Backend de codec usado no fluxo de vídeo. Automático escolhe o melhor disponível.",
             ApplyMode::StreamRestart, std::move(encoderOptions), "auto");
    }
    Enum("encoder.preset", "Encoder preset", "Predefinição do codificador",
         "Speed/quality trade-off; Auto maps per encoder.",
         "Compensação velocidade/qualidade; Automático ajusta por codificador.",
         ApplyMode::StreamRestart,
         {{"auto", true, ""}, {"speed", true, ""}, {"balanced", true, ""}, {"quality", true, ""}},
         "auto");
    Enum("encoder.rate_control", "Rate control", "Controle de taxa",
         "CBR keeps constant bitrate; VBR allows short peaks.",
         "CBR mantém taxa constante; VBR permite picos curtos.",
         ApplyMode::StreamRestart, {{"cbr", true, ""}, {"vbr", true, ""}}, "cbr");
    Int("encoder.gop", "Keyframe interval (GOP)", "Intervalo de keyframes (GOP)",
        "Frames between IDR keyframes; smaller eases mid-join recovery.",
        "Quadros entre keyframes IDR; menor facilita a recuperação em entradas tardias.",
        ApplyMode::StreamRestart, 1, 600, 1, 10);

    // Stream group (the encode session; independent of SteamVR render size).
    Bool("stream.enabled", "Streaming", "Transmissão", "Send the encoded stream to the phone.",
         "Enviar o fluxo codificado ao telefone.", ApplyMode::Hot, true);
    Int("stream.width", "Stream width (SBS)", "Largura do fluxo (SBS)",
        "Encoded side-by-side frame width; per-eye image is half.",
        "Largura codificada do quadro lado a lado; a imagem por olho é a metade.",
        ApplyMode::StreamRestart, 320, 4096, 16, 1920);
    Int("stream.height", "Stream height", "Altura do fluxo",
        "Encoded frame height; H.264 macroblocks make this a multiple of 16.",
        "Altura do quadro codificado; macroblocos H.264 exigem múltiplos de 16.",
        ApplyMode::StreamRestart, 160, 4096, 16, 1072);
    Int("stream.fps", "Target FPS", "FPS alvo", "Encoding frame rate.",
        "Taxa de quadros da codificação.", ApplyMode::StreamRestart, 1, 120, 1, 60);
    Int("stream.bitrate_kbps", "Bitrate (kbps)", "Taxa de bits (kbps)",
        "Video bitrate in kilobits per second.", "Taxa de bits do vídeo em kbps.",
        ApplyMode::StreamRestart, 500, 100000, 500, 20000);
    Bool("stream.adaptive_bitrate", "Adaptive bitrate", "Taxa de bits adaptativa",
         "Not implemented yet: the value is saved but the bitrate stays fixed.",
         "Ainda não implementado: o valor é salvo, mas a taxa de bits fica fixa.",
         ApplyMode::Hot, false);
    Bool("preview.enabled", "Bridge preview", "Pré-visualização na ponte",
         "Localhost copy of the stream for the bridge preview window.",
         "Cópia em localhost do fluxo para a janela de pré-visualização.",
         ApplyMode::Hot, true);

    // Render group: what SteamVR asks apps to render into (per eye).
    Int("render.width_per_eye", "Render width per eye", "Largura de renderização por olho",
        "Per-eye render target reported to SteamVR (requires SteamVR restart).",
        "Alvo de renderização por olho informado ao SteamVR (requer reiniciar o SteamVR).",
        ApplyMode::SteamVRRestart, 320, 4096, 16, 960);
    Int("render.height_per_eye", "Render height per eye", "Altura de renderização por olho",
        "Per-eye render target height (requires SteamVR restart).",
        "Altura do alvo de renderização por olho (requer reiniciar o SteamVR).",
        ApplyMode::SteamVRRestart, 240, 4096, 2, 1080);
    Flt("headset.ipd_meters", "IPD (meters)", "IPD (metros)",
        "Interpupillary distance reported to SteamVR apps.",
        "Distância interpupilar informada aos aplicativos SteamVR.",
        ApplyMode::SteamVRRestart, 0.050, 0.080, 0.001, 0.064);
    Flt("headset.height_meters", "Standing height (meters)", "Altura em pé (metros)",
        "Floor-to-eye height the virtual HMD stands at, and the height the hand controllers are placed above the tracking origin (the floor of this driver's universe). Measure your eyes, not the top of your head.",
        "Altura do piso aos olhos, na qual o HMD virtual fica posicionado — e na qual os controles das mãos são colocados acima da origem de rastreamento (o chão do universo deste driver). Meça até os olhos, não o topo da cabeça.",
        ApplyMode::Hot, 1.00, 2.10, 0.01, 1.60);

    // Features + debugging.
    Bool("hands.enabled", "Hand tracking", "Rastreamento de mãos",
         "Accept hand-skeleton data from the bridge pipeline.",
         "Aceitar dados de esqueleto das mãos do pipeline da ponte.",
         ApplyMode::Hot, true);
    Bool("input.capacitive_sensing", "Index-style capacitive finger sensing", "Sensoriamento capacitivo de dedos estilo Index",
         "Publish emulated finger curls and Partial skeletal input.",
         "Publicar flexão emulada dos dedos e esqueleto Partial.", ApplyMode::Hot, false);
    Bool("input.full_tracking", "Full hand tracking", "Rastreamento manual completo",
         "Use a dedicated Full skeletal hand device without restarting SteamVR.",
         "Usar um dispositivo de mão Full dedicado sem reiniciar o SteamVR.", ApplyMode::Hot, true);
    Enum("input.controller_mode", "Controller mode", "Modo do controle",
         "Hand tracking drives the emulated Knuckles from the cameras. Gamepad drives the same emulated Knuckles from a physical controller; bindings live in the bridge and are stored per mode.",
         "O rastreamento manual controla o Knuckles emulado pelas câmeras. O controle físico controla os mesmos Knuckles emulados; os vínculos ficam na ponte e são guardados por modo.",
         ApplyMode::Hot,
         {{"hand_tracking", true, ""}, {"gamepad", true, ""}}, "hand_tracking");
    Enum("input.preset", "Input preset", "Predefinição de entrada",
         "Input preset identity; binding definitions are edited in the bridge.",
         "Identidade da predefinição; os vínculos são editados na ponte.", ApplyMode::Hot,
         {{"full_hand", true, ""}, {"gesture_controller", true, ""}, {"glove_index", true, ""},
          {"custom", true, ""}}, "full_hand");
    Enum("debug.log_level", "Driver log level", "Nível de log do driver",
         "Verbose logging writes debug detail to the SteamVR driver log.",
         "O log detalhado grava informações extras no log do driver.",
         ApplyMode::Hot, {{"normal", true, ""}, {"verbose", true, ""}}, "normal");

    // Driver-maintained facts (phone decoder cap). Not client-settable.
    Int("decoder.cap_width", "Phone decoder max width", "Largura máxima do decodificador",
        "Decoder capability reported by the phone; clamps the stream.",
        "Capacidade do decodificador informada pelo telefone; limita o fluxo.",
        ApplyMode::Hot, 0, 7680, 1, 0);
    Int("decoder.cap_height", "Phone decoder max height", "Altura máxima do decodificador",
        "Decoder capability reported by the phone; clamps the stream.",
        "Capacidade do decodificador informada pelo telefone; limita o fluxo.",
        ApplyMode::Hot, 0, 7680, 1, 0);
    {
        for (auto& d : s) {
            if (d.id.rfind("decoder.", 0) == 0) d.read_only = true;
        }
        // A genuine dependency: adaptive bitrate is meaningless (and confusing)
        // while streaming itself is off. Enforced by the driver regardless of UI.
        for (auto& d : s) {
            if (d.id == "stream.adaptive_bitrate") {
                d.depends_on = "stream.enabled";
                // Not implemented: no rate controller consumes this value
                // (HmdDriver::SettingsApplyHook only accepts it), so toggling
                // it has no effect beyond validation.
                d.depends_equal = Json::OfBool(true);
            }
        }
    }
    return s;
}

const std::vector<std::string>& DriverSettings::PresetNames() {
    static const std::vector<std::string> kNames = {"potato", "balanced", "quality"};
    return kNames;
}

// Preset bundles. Values flow through the same validation as `set`, so an
// unsupported encoder in a preset is refused instead of half-applied.
static const std::vector<std::pair<std::string, Json>>& PresetBundle(const std::string& name) {
    static const std::vector<std::pair<std::string, Json>> kPotato = {
        {"stream.width", Json::OfInt(1280)},        {"stream.height", Json::OfInt(720)},
        {"stream.fps", Json::OfInt(60)},            {"stream.bitrate_kbps", Json::OfInt(8000)},
        {"encoder.name", Json::OfStr("auto")},      {"encoder.preset", Json::OfStr("speed")},
        {"encoder.rate_control", Json::OfStr("cbr")}, {"stream.adaptive_bitrate", Json::OfBool(true)},
    };
    static const std::vector<std::pair<std::string, Json>> kBalanced = {
        {"stream.width", Json::OfInt(1920)},        {"stream.height", Json::OfInt(1072)},
        {"stream.fps", Json::OfInt(60)},            {"stream.bitrate_kbps", Json::OfInt(16000)},
        {"encoder.name", Json::OfStr("auto")},      {"encoder.preset", Json::OfStr("auto")},
        {"encoder.rate_control", Json::OfStr("cbr")}, {"stream.adaptive_bitrate", Json::OfBool(false)},
    };
    static const std::vector<std::pair<std::string, Json>> kQuality = {
        {"stream.width", Json::OfInt(2560)},        {"stream.height", Json::OfInt(1440)},
        {"stream.fps", Json::OfInt(60)},            {"stream.bitrate_kbps", Json::OfInt(30000)},
        {"encoder.name", Json::OfStr("auto")},      {"encoder.preset", Json::OfStr("quality")},
        {"encoder.rate_control", Json::OfStr("cbr")}, {"stream.adaptive_bitrate", Json::OfBool(false)},
    };
    if (name == "potato") return kPotato;
    if (name == "quality") return kQuality;
    return kBalanced;
}

DriverSettings::DriverSettings(std::string storage_dir) : storage_dir_(std::move(storage_dir)) {
    schema_ = BuildSchema();
    InitDefaultsLocked();
}

void DriverSettings::InitDefaultsLocked() {
    requested_.clear();
    pending_.clear();
    for (const auto& d : schema_) {
        Json v;
        switch (d.type) {
            case SettingType::SBool: v = Json::OfBool(d.default_bool); break;
            case SettingType::SInt: v = Json::OfInt(d.default_int); break;
            case SettingType::SFloat: v = Json::OfReal(d.default_float); break;
            case SettingType::SEnum: v = Json::OfStr(d.default_string); break;
        }
        requested_[d.id] = v;
        effective_[d.id] = v;
        pending_[d.id] = false;
    }
}

const SettingDesc* DriverSettings::Find(const std::string& id) const {
    for (const auto& d : schema_) {
        if (d.id == id) return &d;
    }
    return nullptr;
}

Json DriverSettings::GetRequested(const std::string& id) const {
    std::lock_guard<std::mutex> lock(lock_);
    auto it = requested_.find(id);
    return it == requested_.end() ? Json() : it->second;
}

Json DriverSettings::GetEffective(const std::string& id) const {
    std::lock_guard<std::mutex> lock(lock_);
    auto it = effective_.find(id);
    return it == effective_.end() ? Json() : it->second;
}

bool DriverSettings::IsPending(const std::string& id) const {
    std::lock_guard<std::mutex> lock(lock_);
    auto it = pending_.find(id);
    return it != pending_.end() && it->second;
}

SetOutcome DriverSettings::ValidateValue(const SettingDesc& desc, const Json& value,
                                         Json& normalized) const {
    switch (desc.type) {
        case SettingType::SBool:
            if (!value.IsBool()) return Rej(SetValueResult::BadType, "expected a boolean");
            normalized = value;
            return {};
        case SettingType::SInt: {
            if (!value.IsNumber()) return Rej(SetValueResult::BadType, "expected a number");
            double v;
            value.AsNumber(v);
            double rounded = std::floor(v + 0.5);
            if (std::fabs(v - rounded) > 1e-9)
                return Rej(SetValueResult::BadType, "expected an integer");
            int64_t i = (int64_t)rounded;
            if (i < desc.min_int || i > desc.max_int)
                return Rej(SetValueResult::OutOfRange,
                           "value out of range " + std::to_string(desc.min_int) + ".." +
                               std::to_string(desc.max_int));
            if (!OnStepGrid((double)i, (double)desc.min_int, (double)desc.step_int))
                return Rej(SetValueResult::OutOfRange,
                           "value not on the step grid (" + std::to_string(desc.step_int) + ")");
            normalized = Json::OfInt(i);
            return {};
        }
        case SettingType::SFloat: {
            if (!value.IsNumber()) return Rej(SetValueResult::BadType, "expected a number");
            double v;
            value.AsNumber(v);
            if (std::isnan(v) || std::isinf(v)) return Rej(SetValueResult::BadType, "not finite");
            if (v < desc.min_float || v > desc.max_float)
                return Rej(SetValueResult::OutOfRange, "value out of range");
            v = RoundToStep(v, desc.min_float, desc.step_float);
            normalized = Json::OfReal(v);
            return {};
        }
        case SettingType::SEnum: {
            if (!value.IsString()) return Rej(SetValueResult::BadType, "expected a string");
            for (const auto& opt : desc.options) {
                if (opt.value == value.text) {
                    if (!opt.supported)
                        return Rej(SetValueResult::UnsupportedValue,
                               opt.reason.empty() ? "option not supported" : opt.reason);
                    normalized = value;
                    return {};
                }
            }
            return Rej(SetValueResult::OutOfRange, "unknown option '" + value.text + "'");
        }
    }
    return Rej(SetValueResult::InternalError, "unhandled setting type");
}

SetOutcome DriverSettings::RequestChange(const std::string& id, const Json& value) {
    std::lock_guard<std::mutex> lock(lock_);
    return RequestChangeLocked(id, value);
}

// Validates, persists, and applies one change. The apply hook runs with the
// mutex RELEASED: hooks read back into the store (GetRequested) and rebuild
// the encoder, so holding the lock would self-deadlock. Mutations before and
// after the apply window stay serialized; the brief unlocked apply window
// means a concurrent change may interleave, which is the documented
// last-wins behavior for racing clients.
SetOutcome DriverSettings::RequestChangeLocked(const std::string& id, const Json& value) {
    const SettingDesc* desc = Find(id);
    if (!desc) return Rej(SetValueResult::UnknownSetting, "no setting named '" + id + "'");
    if (desc->read_only) return Rej(SetValueResult::ReadOnly, "'" + id + "' is maintained by the driver");

    Json normalized;
    SetOutcome v = ValidateValue(*desc, value, normalized);
    if (v.result != SetValueResult::Ok) return v;

    if (!desc->depends_on.empty()) {
        auto it = requested_.find(desc->depends_on);
        Json parent = it == requested_.end() ? Json() : it->second;
        if (!JsonEqual(parent, desc->depends_equal))
            return Rej(SetValueResult::DependencyViolation,
                       "requires '" + desc->depends_on + "' = " + desc->depends_equal.Dump());
    }

    // Persist the intent first so it survives a crash mid-apply.
    requested_[desc->id] = normalized;
    PersistLocked();

    SetOutcome out;
    out.result = SetValueResult::Ok;
    if (desc->apply_mode == ApplyMode::SteamVRRestart) {
        // Loaded when SteamVR next starts the driver; not effective yet.
        pending_[desc->id] = true;
        out.pending = true;
        out.restart = "steamvr";
        return out;
    }
    if (apply_fn_) {
        std::string err;
        bool applied;
        {
            lock_.unlock();
            applied = apply_fn_(desc->id, normalized, err);
            lock_.lock();
        }
        if (applied) {
            effective_[desc->id] = normalized;
            pending_[desc->id] = false;
        } else {
            // Accepted and persisted; the driver keeps the previous effective
            // value and reports pending so clients never mistake intent for state.
            pending_[desc->id] = true;
            out.pending = true;
            out.detail = err.empty() ? "apply deferred" : err;
        }
        if (desc->apply_mode == ApplyMode::StreamRestart) out.restart = "stream";
    } else {
        // No apply hook wired (pure-validation tests): requested only.
        pending_[desc->id] = desc->apply_mode != ApplyMode::Hot;
        out.pending = pending_[desc->id];
        if (desc->apply_mode == ApplyMode::StreamRestart) out.restart = "stream";
    }
    return out;
}

SetOutcome DriverSettings::RequestChangeDeferred(const std::string& id, const Json& value) {
    std::lock_guard<std::mutex> lock(lock_);
    const SettingDesc* desc = Find(id);
    if (!desc) return Rej(SetValueResult::UnknownSetting, "no setting named '" + id + "'");
    if (desc->read_only)
        return Rej(SetValueResult::ReadOnly, "'" + id + "' is maintained by the driver");
    Json normalized;
    SetOutcome v = ValidateValue(*desc, value, normalized);
    if (v.result != SetValueResult::Ok) return v;
    requested_[id] = normalized;
    // The value is persisted intent, not behavior: pending until the driver
    // reports it effective (MarkSettingsEffective).
    if (desc->apply_mode != ApplyMode::Hot) pending_[id] = true;
    PersistLocked();
    return {};
}

void DriverSettings::MarkSettingsEffective(const std::vector<std::string>& ids) {
    std::lock_guard<std::mutex> lock(lock_);
    for (const auto& id : ids) {
        auto it = requested_.find(id);
        if (it == requested_.end()) continue;
        effective_[id] = it->second;
        pending_[id] = false;
    }
    PersistLocked();
}

SetOutcome DriverSettings::SetFact(const std::string& id, const Json& value) {
    std::lock_guard<std::mutex> lock(lock_);
    return SetFactLocked(id, value);
}

SetOutcome DriverSettings::SetFactLocked(const std::string& id, const Json& value) {
    const SettingDesc* desc = Find(id);
    if (!desc || !desc->read_only) return Rej(SetValueResult::UnknownSetting, "not a driver fact");
    requested_[id] = value;
    effective_[id] = value;
    pending_[id] = false;
    PersistLocked();
    return {};
}

void DriverSettings::SetEffective(const std::string& id, const Json& value) {
    std::lock_guard<std::mutex> lock(lock_);
    SetEffectiveLocked(id, value);
}

void DriverSettings::SetEffectiveLocked(const std::string& id, const Json& value) {
    effective_[id] = value;
    pending_[id] = false;
}

void DriverSettings::MarkAllEffective() {
    std::lock_guard<std::mutex> lock(lock_);
    for (const auto& d : schema_) {
        auto it = requested_.find(d.id);
        if (it != requested_.end()) effective_[d.id] = it->second;
        pending_[d.id] = false;
    }
}

void DriverSettings::SetOptionSupport(const std::string& setting_id, const std::string& option_value,
                                      bool supported, const std::string& reason) {
    std::lock_guard<std::mutex> lock(lock_);
    for (auto& d : schema_) {
        if (d.id != setting_id) continue;
        for (auto& opt : d.options) {
            if (opt.value == option_value) {
                opt.supported = supported;
                opt.reason = reason;
                return;
            }
        }
    }
}

SetOutcome DriverSettings::ResetDefaults() {
    std::lock_guard<std::mutex> lock(lock_);
    std::vector<SetOutcome> outcomes;
    for (const auto& d : schema_) {
        Json def;
        switch (d.type) {
            case SettingType::SBool: def = Json::OfBool(d.default_bool); break;
            case SettingType::SInt: def = Json::OfInt(d.default_int); break;
            case SettingType::SFloat: def = Json::OfReal(d.default_float); break;
            case SettingType::SEnum: def = Json::OfStr(d.default_string); break;
        }
        if (d.read_only) {
            requested_[d.id] = def;
            effective_[d.id] = def;
            pending_[d.id] = false;
            continue;
        }
        auto curIt = requested_.find(d.id);
        Json cur = curIt == requested_.end() ? Json() : curIt->second;
        if (JsonEqual(cur, def)) continue;
        outcomes.push_back(RequestChangeLocked(d.id, def));
    }
    SetOutcome out;
    for (const auto& o : outcomes) {
        if (o.result != SetValueResult::Ok) {
            out.result = o.result;
            out.detail = o.detail;
            return out;
        }
        out.pending = out.pending || o.pending;
        if (!o.restart.empty()) out.restart = o.restart;
    }
    return out;
}

std::vector<SetOutcome> DriverSettings::ApplyPresetDetailed(const std::string& name, bool commit) {
    std::lock_guard<std::mutex> lock(lock_);
    bool known = false;
    for (const auto& n : PresetNames()) known = known || n == name;
    if (!known) return {Rej(SetValueResult::OutOfRange, "unknown preset '" + name + "'")};
    const auto& bundle = PresetBundle(name);

    // Validate the whole bundle against the current requested state before
    // touching anything (atomic-or-rollback semantics).
    auto snapshot = requested_;
    std::vector<SetOutcome> outcomes;
    bool allOk = true;
    for (const auto& kv : bundle) {
        SetOutcome o = RequestChangeLocked(kv.first, kv.second);
        outcomes.push_back(o);
        allOk = allOk && o.result == SetValueResult::Ok;
    }
    if (!commit) {
        // Dry run: restore the pre-bundle requested values.
        requested_ = snapshot;
        return outcomes;
    }
    if (!allOk) {
        // Rollback: restore requested values and re-apply what changed so the
        // running behavior matches the restored state. Apply hooks run with
        // the lock released (see RequestChangeLocked).
        auto applied = requested_;
        requested_ = snapshot;
        std::vector<std::pair<std::string, Json>> restore;
        for (const auto& kv : bundle) {
            Json before;
            auto it = snapshot.find(kv.first);
            if (it != snapshot.end()) before = it->second;
            if (!JsonEqual(applied[kv.first], before)) restore.emplace_back(kv.first, before);
        }
        PersistLocked();
        if (apply_fn_) {
            lock_.unlock();
            for (const auto& r : restore) {
                std::string err;
                apply_fn_(r.first, r.second, err);
            }
            lock_.lock();
        }
        return outcomes;
    }
    PersistLocked();
    return outcomes;
}

SetOutcome DriverSettings::ApplyPreset(const std::string& name) {
    std::lock_guard<std::mutex> lock(lock_);
    SetOutcome out;
    bool known = false;
    for (const auto& n : PresetNames()) known = known || n == name;
    if (!known) return Rej(SetValueResult::OutOfRange, "unknown preset '" + name + "'");
    const auto& bundle = PresetBundle(name);
    auto snapshot = requested_;
    std::vector<SetOutcome> outcomes;
    bool allOk = true;
    for (const auto& kv : bundle) {
        SetOutcome o = RequestChangeLocked(kv.first, kv.second);
        outcomes.push_back(o);
        allOk = allOk && o.result == SetValueResult::Ok;
    }
    if (!allOk) {
        auto applied = requested_;
        requested_ = snapshot;
        std::vector<std::pair<std::string, Json>> restore;
        for (const auto& kv : bundle) {
            Json before;
            auto it = snapshot.find(kv.first);
            if (it != snapshot.end()) before = it->second;
            if (!JsonEqual(applied[kv.first], before)) restore.emplace_back(kv.first, before);
        }
        PersistLocked();
        if (apply_fn_) {
            lock_.unlock();
            for (const auto& r : restore) {
                std::string err;
                apply_fn_(r.first, r.second, err);
            }
            lock_.lock();
        }
    } else {
        PersistLocked();
    }
    for (const auto& o : outcomes) {
        if (o.result != SetValueResult::Ok) {
            out.result = o.result;
            out.detail = o.detail;
            return out;
        }
        out.pending = out.pending || o.pending;
        if (!o.restart.empty()) out.restart = o.restart;
    }
    return out;
}

std::string DriverSettings::ExportProfile() const {
    std::lock_guard<std::mutex> lock(lock_);
    Json doc = Json::OfObj();
    doc.Set("schema_version", Json::OfInt(kSchemaVersion));
    Json settings = Json::OfObj();
    for (const auto& d : schema_) {
        if (d.read_only) continue;  // machine facts are not portable
        auto it = requested_.find(d.id);
        if (it != requested_.end()) settings.Set(d.id, it->second);
    }
    doc.Set("settings", std::move(settings));
    return doc.Dump();
}

std::vector<SetOutcome> DriverSettings::ImportProfile(const std::string& json_text, bool commit) {
    std::lock_guard<std::mutex> lock(lock_);
    Json doc;
    std::string err;
    if (!Json::Parse(json_text, doc, err) || !doc.IsObject())
        return {Rej(SetValueResult::BadType, "profile is not valid JSON: " + err)};
    const Json* version = doc.Find("schema_version");
    uint32_t versionNum = 1;
    if (version) {
        if (!version->IsInt())
            return {Rej(SetValueResult::BadType, "schema_version must be an integer")};
        if (version->integer < 0 || version->integer > 0xFFFF)
            return {Rej(SetValueResult::OutOfRange, "schema_version out of range")};
        versionNum = (uint32_t)version->integer;
    }
    if (versionNum > kSchemaVersion)
        return {Rej(SetValueResult::UnsupportedValue,
                    "profile schema " + std::to_string(versionNum) +
                        " is newer than this driver (" + std::to_string(kSchemaVersion) +
                        "); update the bridge or the driver")};
    // Migration hook: older versions would be rewritten here before
    // validation. Version 1 is the first versioned layout, so this is a no-op.
    // (LoadedSchemaVersion records what ran for diagnostics.)
    loaded_schema_version_ = versionNum;

    const Json* settings = doc.Find("settings");
    if (!settings || !settings->IsObject())
        return {Rej(SetValueResult::BadType, "profile has no settings object")};

    auto snapshot = requested_;
    std::vector<SetOutcome> outcomes;
    bool allOk = true;
    for (const auto& kv : settings->object) {
        const SettingDesc* desc = Find(kv.first);
        if (!desc) {
            // Unknown future setting: keep going, do not reject the profile.
            outcomes.push_back(Rej(SetValueResult::UnknownSetting, "unknown setting '" + kv.first + "' (ignored)"));
            continue;
        }
        if (desc->read_only) {
            outcomes.push_back(Rej(SetValueResult::ReadOnly, "'" + kv.first + "' is driver-maintained (ignored)"));
            continue;
        }
        SetOutcome o = RequestChangeLocked(kv.first, kv.second);
        outcomes.push_back(o);
        allOk = allOk && (o.result == SetValueResult::Ok || o.result == SetValueResult::UnknownSetting);
    }
    if (!commit) {
        requested_ = snapshot;
        return outcomes;
    }
    if (!allOk) {
        auto applied = requested_;
        requested_ = snapshot;
        std::vector<std::pair<std::string, Json>> restore;
        for (const auto& kv : settings->object) {
            Json before;
            auto it = snapshot.find(kv.first);
            if (it != snapshot.end()) before = it->second;
            if (!JsonEqual(applied[kv.first], before)) restore.emplace_back(kv.first, before);
        }
        PersistLocked();
        if (apply_fn_) {
            lock_.unlock();
            for (const auto& r : restore) {
                std::string aerr;
                apply_fn_(r.first, r.second, aerr);
            }
            lock_.lock();
        }
        return outcomes;
    }
    PersistLocked();
    return outcomes;
}

// --- persistence ---------------------------------------------------------------

static bool WriteFileFlushed(const fs::path& p, const std::string& data) {
#ifdef _WIN32
    FILE* f = nullptr;
    fopen_s(&f, p.string().c_str(), "wb");
#else
    FILE* f = fopen(p.string().c_str(), "wb");
#endif
    if (!f) return false;
    size_t n = fwrite(data.data(), 1, data.size(), f);
    bool ok = (n == data.size());
    if (ok) {
        fflush(f);
#ifdef _WIN32
        ok = _commit(_fileno(f)) == 0;
#else
        ok = fsync(fileno(f)) == 0;
#endif
        ok = fclose(f) == 0 && ok;
        return ok;
    }
    fclose(f);
    return false;
}

static bool ReadFileString(const fs::path& p, std::string& out) {
#ifdef _WIN32
    FILE* f = nullptr;
    fopen_s(&f, p.string().c_str(), "rb");
#else
    FILE* f = fopen(p.string().c_str(), "rb");
#endif
    if (!f) return false;
    char buf[4096];
    size_t total = 0;
    bool ok = true;
    while (true) {
        size_t n = fread(buf, 1, sizeof(buf), f);
        out.append(buf, n);
        total += n;
        if (total > 8u * 1024 * 1024) {
            ok = false;  // absurdly large settings file: refuse, don't buffer
            break;
        }
        if (n == 0) break;
        if (ferror(f)) {
            ok = false;
            break;
        }
    }
    fclose(f);
    return ok;
}

bool DriverSettings::PersistLocked() {
    // lock_ held by the caller
    if (storage_dir_.empty()) return true;  // defaults-only mode (tests)
    std::error_code ec;
    fs::create_directories(fs::path(storage_dir_), ec);
    fs::path target = fs::path(storage_dir_) / "driver_settings.json";
    fs::path tmp = fs::path(storage_dir_) / "driver_settings.json.tmp";
    fs::path bak = fs::path(storage_dir_) / "driver_settings.json.bak";

    Json doc = Json::OfObj();
    doc.Set("schema_version", Json::OfInt(kSchemaVersion));
    Json settings = Json::OfObj();
    for (const auto& d : schema_) {
        auto it = requested_.find(d.id);
        if (it != requested_.end()) settings.Set(d.id, it->second);
    }
    doc.Set("settings", std::move(settings));
    std::string payload = doc.Dump();

    if (!WriteFileFlushed(tmp, payload)) {
        SettingsLog(("settings: failed to write " + tmp.string()).c_str());
        return false;
    }
    // Keep the last good file as .bak. Copy is best-effort: a missing backup
    // only costs one recovery level, not correctness.
    {
        std::error_code cec;
        if (fs::exists(target, cec)) fs::copy_file(target, bak, fs::copy_options::overwrite_existing, cec);
    }
    // std::filesystem::rename replaces the destination on both Windows
    // (MoveFileExW with REPLACE_EXISTING) and POSIX (atomic rename).
    fs::rename(tmp, target, ec);
    if (ec) {
        SettingsLog(("settings: rename " + tmp.string() + " -> " + target.string() + " failed (" +
                     ec.message() + ")")
                        .c_str());
        std::error_code rec;
        fs::remove(tmp, rec);
        return false;
    }
    return true;
}

bool DriverSettings::Save() {
    std::lock_guard<std::mutex> lock(lock_);
    return PersistLocked();
}

// Preset identities were renamed to neutral, behavior-describing ids
// ("full_hand", "gesture_controller", "glove_index"); map every legacy
// app-named identity so persisted selections survive the rename. Unknown
// values still fall through to ValidateValue and reset to the default.
static Json NormalizeLegacyInputPreset(Json value) {
    if (!value.IsString()) return value;
    const char* mapped = nullptr;
    if (value.text == "vrchat" || value.text == "vrchat_safe") mapped = "full_hand";
    else if (value.text == "alvr_style" || value.text == "alvr" || value.text == "default") mapped = "gesture_controller";
    else if (value.text == "opengloves") mapped = "glove_index";
    else if (value.text == "controller_only") mapped = "custom";
    if (mapped) SettingsLog(("settings: mapped legacy input.preset '" + value.text + "' -> '" + mapped + "'").c_str());
    return mapped ? Json::OfStr(mapped) : value;
}

bool DriverSettings::Load() {
    std::lock_guard<std::mutex> lock(lock_);
    if (storage_dir_.empty()) return false;
    fs::path target = fs::path(storage_dir_) / "driver_settings.json";
    fs::path bak = fs::path(storage_dir_) / "driver_settings.json.bak";

    // Load attempt with an explicit source so corruption handling can try the
    // backup before giving up on persistence entirely.
    auto tryLoad = [&](const fs::path& p, bool primary) -> bool {
        std::string text;
        if (!ReadFileString(p, text) || text.empty()) return false;
        Json doc;
        std::string err;
        if (!Json::Parse(text, doc, err) || !doc.IsObject()) {
            SettingsLog(("settings: " + p.string() + " is corrupt (" + err + ")").c_str());
            return false;
        }
        const Json* version = doc.Find("schema_version");
        uint32_t versionNum = 1;
        if (version && version->IsInt() && version->integer > 0 && version->integer <= 0xFFFF)
            versionNum = (uint32_t)version->integer;
        if (versionNum > kSchemaVersion) {
            SettingsLog(("settings: " + p.string() + " schema " + std::to_string(versionNum) +
                         " newer than driver " + std::to_string(kSchemaVersion) + "; using defaults")
                            .c_str());
            return false;
        }
        loaded_schema_version_ = versionNum;
        // Migration hook for future versions; version 1 needs no rewrite.
        const Json* settings = doc.Find("settings");
        if (!settings || !settings->IsObject()) return false;
        unknown_keys_.clear();
        for (const auto& kv : settings->object) {
            const SettingDesc* desc = Find(kv.first);
            if (!desc) {
                unknown_keys_.push_back(kv.first);
                continue;
            }
            Json value = kv.second;
            if (kv.first == "input.preset") value = NormalizeLegacyInputPreset(std::move(value));
            Json normalized;
            SetOutcome v = ValidateValue(*desc, value, normalized);
            if (v.result != SetValueResult::Ok) {
                // A bad value falls back to the default for that key only;
                // the rest of the file still loads.
                SettingsLog(("settings: '" + kv.first + "' rejected (" + v.detail +
                             "); using default")
                                .c_str());
                continue;
            }
            requested_[kv.first] = normalized;
            effective_[kv.first] = normalized;
            pending_[kv.first] = false;
        }
        if (primary) recovered_from_corrupt_ = false;
        return true;
    };

    bool loaded = tryLoad(target, true);
    if (!loaded) {
        if (tryLoad(bak, false)) {
            recovered_from_corrupt_ = true;
            SettingsLog("settings: primary file corrupt/unreadable; recovered from .bak");
            PersistLocked();  // re-materialize a good primary file
            return true;
        }
        // Fresh machine or unrecoverable: defaults stay active.
        InitDefaultsLocked();
        recovered_from_corrupt_ = false;
        return false;
    }
    return true;
}

RenderGeometry ResolveRenderGeometry(const DriverSettings& settings) {
    RenderGeometry g;
    double w = 0, h = 0, ipd = 0;
    settings.GetEffective("render.width_per_eye").AsNumber(w);
    settings.GetEffective("render.height_per_eye").AsNumber(h);
    settings.GetEffective("headset.ipd_meters").AsNumber(ipd);
    if (w >= 320 && w <= 4096) g.width_per_eye = (int)w;
    if (h >= 240 && h <= 4096) g.height_per_eye = (int)h;
    if (ipd >= 0.050 && ipd <= 0.080) g.ipd_meters = (float)ipd;
    return g;
}

void SetSettingsLogSink(void (*sink)(const char*)) { g_settings_log = sink; }

}  // namespace cbpp

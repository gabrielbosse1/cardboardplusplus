#pragma once
// Minimal strict JSON value + parser + serializer for the driver's settings
// store, capabilities schema, profiles, and the protocol v2 control channel.
// The driver links no JSON library, and the vendored FFmpeg does not expose
// one, so this is the single JSON implementation for everything that speaks
// structured data. Scope is deliberately narrow: objects/arrays/strings/
// numbers/bools/null, UTF-8 pass-through, no comments, no trailing data,
// bounded nesting and sizes so hostile input can never grow memory.
//
// Everything here is pure (no I/O, no sockets) so the robustness tests can
// hammer it without a SteamVR or network environment.
#include <cstdint>
#include <string>
#include <utility>
#include <vector>

namespace cbpp {

class Json {
public:
    // J prefix: X11 (via the vulkan xlib headers) macros Bool/Int/None collide
    // with bare member names in the full driver build.
    enum class Kind { JNull, JBool, JInt, JReal, JString, JArray, JObject };

    Kind kind = Kind::JNull;
    bool boolean = false;
    int64_t integer = 0;
    double real = 0.0;
    std::string text;
    std::vector<Json> array;
    // Order-preserving members; duplicate keys keep both but lookup sees the first.
    std::vector<std::pair<std::string, Json>> object;

    Json() = default;
    static Json OfNull() { return Json(); }
    static Json OfBool(bool v) { Json j; j.kind = Kind::JBool; j.boolean = v; return j; }
    static Json OfInt(int64_t v) { Json j; j.kind = Kind::JInt; j.integer = v; return j; }
    static Json OfReal(double v) { Json j; j.kind = Kind::JReal; j.real = v; return j; }
    static Json OfStr(std::string v) { Json j; j.kind = Kind::JString; j.text = std::move(v); return j; }
    static Json OfArr() { Json j; j.kind = Kind::JArray; return j; }
    static Json OfObj() { Json j; j.kind = Kind::JObject; return j; }

    bool IsNull() const { return kind == Kind::JNull; }
    bool IsBool() const { return kind == Kind::JBool; }
    bool IsInt() const { return kind == Kind::JInt; }
    bool IsReal() const { return kind == Kind::JReal; }
    bool IsNumber() const { return kind == Kind::JInt || kind == Kind::JReal; }
    bool IsString() const { return kind == Kind::JString; }
    bool IsArray() const { return kind == Kind::JArray; }
    bool IsObject() const { return kind == Kind::JObject; }

    // First member with this key, or nullptr. Objects rarely exceed a dozen
    // members so a linear scan beats keeping a hash side-table.
    const Json* Find(const char* key) const {
        if (kind != Kind::JObject) return nullptr;
        for (const auto& kv : object) {
            if (kv.first == key) return &kv.second;
        }
        return nullptr;
    }
    Json& Set(const std::string& key, Json value) {
        for (auto& kv : object) {
            if (kv.first == key) {
                kv.second = std::move(value);
                return kv.second;
            }
        }
        object.emplace_back(key, std::move(value));
        return object.back().second;
    }
    // Numeric read that accepts either Int or Real encodings (a peer may send
    // 60 as 60 or 60.0; both are valid settings values).
    bool AsNumber(double& out) const {
        if (kind == Kind::JInt) { out = (double)integer; return true; }
        if (kind == Kind::JReal) { out = real; return true; }
        return false;
    }

    // Parses one JSON document. Returns false and fills `error` on any
    // malformed input; trailing non-whitespace after the document is an error.
    static bool Parse(const char* data, size_t len, Json& out, std::string& error);
    static bool Parse(const std::string& s, Json& out, std::string& error) {
        return Parse(s.data(), s.size(), out, error);
    }

    // Compact serialization (no whitespace). Numbers keep their kind: Int as
    // digits, Real with %.9g. Strings escape per RFC 8259.
    std::string Dump() const;
};

}  // namespace cbpp

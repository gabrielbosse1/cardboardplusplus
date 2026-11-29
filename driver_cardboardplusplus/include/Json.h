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
    enum class Kind { Null, Bool, Int, Real, String, Array, Object };

    Kind kind = Kind::Null;
    bool boolean = false;
    int64_t integer = 0;
    double real = 0.0;
    std::string text;
    std::vector<Json> array;
    // Order-preserving members; duplicate keys keep both but lookup sees the first.
    std::vector<std::pair<std::string, Json>> object;

    Json() = default;
    static Json Null() { return Json(); }
    static Json Bool(bool v) { Json j; j.kind = Kind::Bool; j.boolean = v; return j; }
    static Json Int(int64_t v) { Json j; j.kind = Kind::Int; j.integer = v; return j; }
    static Json Real(double v) { Json j; j.kind = Kind::Real; j.real = v; return j; }
    static Json Str(std::string v) { Json j; j.kind = Kind::String; j.text = std::move(v); return j; }
    static Json Arr() { Json j; j.kind = Kind::Array; return j; }
    static Json Obj() { Json j; j.kind = Kind::Object; return j; }

    bool IsNull() const { return kind == Kind::Null; }
    bool IsBool() const { return kind == Kind::Bool; }
    bool IsInt() const { return kind == Kind::Int; }
    bool IsReal() const { return kind == Kind::Real; }
    bool IsNumber() const { return kind == Kind::Int || kind == Kind::Real; }
    bool IsString() const { return kind == Kind::String; }
    bool IsArray() const { return kind == Kind::Array; }
    bool IsObject() const { return kind == Kind::Object; }

    // First member with this key, or nullptr. Objects rarely exceed a dozen
    // members so a linear scan beats keeping a hash side-table.
    const Json* Find(const char* key) const {
        if (kind != Kind::Object) return nullptr;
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
        if (kind == Kind::Int) { out = (double)integer; return true; }
        if (kind == Kind::Real) { out = real; return true; }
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

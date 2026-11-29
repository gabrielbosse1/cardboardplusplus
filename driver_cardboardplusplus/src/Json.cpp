#include "Json.h"
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace cbpp {
namespace {

// Hard bounds so hostile payloads fail fast instead of growing memory. The
// control channel enforces the same frame cap before calling Parse.
constexpr size_t kMaxInput = 1024 * 1024;
constexpr int kMaxDepth = 64;

struct Parser {
    const char* p;
    const char* end;
    std::string error;
    int depth = 0;

    bool Fail(const char* what) {
        // Keep the first error; callers log it alongside the raw payload.
        if (error.empty()) error = what;
        return false;
    }

    void SkipWs() {
        while (p < end && (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n')) p++;
    }

    bool Value(Json& out) {
        if (depth >= kMaxDepth) return Fail("nesting too deep");
        SkipWs();
        if (p >= end) return Fail("unexpected end of input");
        char c = *p;
        switch (c) {
            case '{': return Object(out);
            case '[': return Array(out);
            case '"': {
                out.kind = Json::Kind::JString;
                return String(out.text);
            }
            case 't': return Literal(out, "true", Json::OfBool(true));
            case 'f': return Literal(out, "false", Json::OfBool(false));
            case 'n': return Literal(out, "null", Json::OfNull());
            default: return Number(out);
        }
    }

    bool Literal(Json& out, const char* word, Json value) {
        size_t n = strlen(word);
        if ((size_t)(end - p) < n || strncmp(p, word, n) != 0) return Fail("invalid literal");
        p += n;
        out = std::move(value);
        return true;
    }

    bool Object(Json& out) {
        out = Json::OfObj();
        p++;  // '{'
        depth++;
        SkipWs();
        if (p < end && *p == '}') {
            p++;
            depth--;
            return true;
        }
        while (p < end) {
            SkipWs();
            if (p >= end || *p != '"') return Fail("object key must be a string");
            std::string key;
            if (!String(key)) return false;
            SkipWs();
            if (p >= end || *p != ':') return Fail("expected ':'");
            p++;
            Json member;
            if (!Value(member)) return false;
            out.object.emplace_back(std::move(key), std::move(member));
            SkipWs();
            if (p < end && *p == ',') {
                p++;
                continue;
            }
            if (p < end && *p == '}') {
                p++;
                depth--;
                return true;
            }
            return Fail("expected ',' or '}'");
        }
        return Fail("unterminated object");
    }

    bool Array(Json& out) {
        out = Json::OfArr();
        p++;  // '['
        depth++;
        SkipWs();
        if (p < end && *p == ']') {
            p++;
            depth--;
            return true;
        }
        while (p < end) {
            Json item;
            if (!Value(item)) return false;
            out.array.push_back(std::move(item));
            SkipWs();
            if (p < end && *p == ',') {
                p++;
                continue;
            }
            if (p < end && *p == ']') {
                p++;
                depth--;
                return true;
            }
            return Fail("expected ',' or ']'");
        }
        return Fail("unterminated array");
    }

    bool Utf8Append(std::string& out, uint32_t cp) {
        char buf[4];
        int n = 0;
        if (cp <= 0x7F) {
            buf[n++] = (char)cp;
        } else if (cp <= 0x7FF) {
            buf[n++] = (char)(0xC0 | (cp >> 6));
            buf[n++] = (char)(0x80 | (cp & 0x3F));
        } else if (cp <= 0xFFFF) {
            buf[n++] = (char)(0xE0 | (cp >> 12));
            buf[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            buf[n++] = (char)(0x80 | (cp & 0x3F));
        } else if (cp <= 0x10FFFF) {
            buf[n++] = (char)(0xF0 | (cp >> 18));
            buf[n++] = (char)(0x80 | ((cp >> 12) & 0x3F));
            buf[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            buf[n++] = (char)(0x80 | (cp & 0x3F));
        } else {
            return false;
        }
        out.append(buf, (size_t)n);
        return true;
    }

    bool Hex4(uint32_t& out) {
        if (end - p < 4) return Fail("truncated \\u escape");
        uint32_t v = 0;
        for (int i = 0; i < 4; i++) {
            char c = *p++;
            v <<= 4;
            if (c >= '0' && c <= '9') v |= (uint32_t)(c - '0');
            else if (c >= 'a' && c <= 'f') v |= (uint32_t)(c - 'a' + 10);
            else if (c >= 'A' && c <= 'F') v |= (uint32_t)(c - 'A' + 10);
            else return Fail("bad hex digit in \\u escape");
        }
        out = v;
        return true;
    }

    bool String(std::string& out) {
        p++;  // '"'
        out.clear();
        while (p < end) {
            unsigned char c = (unsigned char)*p;
            if (c == '"') {
                p++;
                return true;
            }
            if (c < 0x20) return Fail("control character in string");
            if (c == '\\') {
                p++;
                if (p >= end) return Fail("truncated escape");
                char e = *p++;
                switch (e) {
                    case '"': out.push_back('"'); break;
                    case '\\': out.push_back('\\'); break;
                    case '/': out.push_back('/'); break;
                    case 'b': out.push_back('\b'); break;
                    case 'f': out.push_back('\f'); break;
                    case 'n': out.push_back('\n'); break;
                    case 'r': out.push_back('\r'); break;
                    case 't': out.push_back('\t'); break;
                    case 'u': {
                        uint32_t cp;
                        if (!Hex4(cp)) return false;
                        if (cp >= 0xD800 && cp <= 0xDBFF) {
                            // Surrogate pair; a lone high surrogate is invalid.
                            if (end - p < 2 || p[0] != '\\' || p[1] != 'u')
                                return Fail("lone high surrogate");
                            p += 2;
                            uint32_t lo;
                            if (!Hex4(lo)) return false;
                            if (lo < 0xDC00 || lo > 0xDFFF) return Fail("bad low surrogate");
                            cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                        } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
                            return Fail("lone low surrogate");
                        }
                        if (!Utf8Append(out, cp)) return Fail("bad codepoint");
                        break;
                    }
                    default: return Fail("invalid escape");
                }
                continue;
            }
            out.push_back((char)c);
            p++;
        }
        return Fail("unterminated string");
    }

    bool Number(Json& out) {
        const char* start = p;
        if (p < end && *p == '-') p++;
        bool isReal = false;
        const char* digitsStart = p;
        while (p < end && *p >= '0' && *p <= '9') p++;
        if (p == digitsStart) return Fail("not a number");
        // Strict JSON: "0" alone is fine, "01"/"00" are not.
        if (p - digitsStart > 1 && *digitsStart == '0') return Fail("leading zero in number");
        if (p < end && *p == '.') {
            isReal = true;
            p++;
            const char* fracStart = p;
            while (p < end && *p >= '0' && *p <= '9') p++;
            if (p == fracStart) return Fail("digit required after '.'");
        }
        if (p < end && (*p == 'e' || *p == 'E')) {
            isReal = true;
            p++;
            if (p < end && (*p == '-' || *p == '+')) p++;
            const char* expStart = p;
            while (p < end && *p >= '0' && *p <= '9') p++;
            if (p == expStart) return Fail("digit required in exponent");
        }
        std::string token(start, p);
        if (!isReal) {
            errno = 0;
            char* endp = nullptr;
            long long v = strtoll(token.c_str(), &endp, 10);
            if (errno == ERANGE) {
                // Out-of-int64 magnitudes degrade to double rather than failing;
                // callers validate against the schema range anyway.
                out = Json::OfReal(strtod(token.c_str(), nullptr));
                return true;
            }
            out = Json::OfInt(v);
            return true;
        }
        out = Json::OfReal(strtod(token.c_str(), nullptr));
        return true;
    }
};

void EscapeInto(const std::string& in, std::string& out) {
    out.push_back('"');
    char buf[8];
    for (unsigned char c : in) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\b': out += "\\b"; break;
            case '\f': out += "\\f"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (c < 0x20) {
                    snprintf(buf, sizeof(buf), "\\u%04x", c);
                    out += buf;
                } else {
                    out.push_back((char)c);
                }
        }
    }
    out.push_back('"');
}

void DumpNumber(const Json& j, std::string& out) {
    if (j.kind == Json::Kind::JInt) {
        char buf[32];
        snprintf(buf, sizeof(buf), "%lld", (long long)j.integer);
        out += buf;
        return;
    }
    if (std::isnan(j.real) || std::isinf(j.real)) {
        // JSON has no NaN/Inf; serialize as null rather than invalid syntax.
        out += "null";
        return;
    }
    char buf[40];
    snprintf(buf, sizeof(buf), "%.9g", j.real);
    out += buf;
}

void DumpInto(const Json& j, std::string& out, int depth) {
    if (depth > 64) {
        // Schema data is shallow; a runaway structure means a caller bug, and
        // truncation beats unbounded recursion.
        out += "null";
        return;
    }
    switch (j.kind) {
        case Json::Kind::JNull: out += "null"; break;
        case Json::Kind::JBool: out += j.boolean ? "true" : "false"; break;
        case Json::Kind::JInt:
        case Json::Kind::JReal: DumpNumber(j, out); break;
        case Json::Kind::JString: EscapeInto(j.text, out); break;
        case Json::Kind::JArray: {
            out.push_back('[');
            bool first = true;
            for (const auto& item : j.array) {
                if (!first) out.push_back(',');
                first = false;
                DumpInto(item, out, depth + 1);
            }
            out.push_back(']');
            break;
        }
        case Json::Kind::JObject: {
            out.push_back('{');
            bool first = true;
            for (const auto& kv : j.object) {
                if (!first) out.push_back(',');
                first = false;
                EscapeInto(kv.first, out);
                out.push_back(':');
                DumpInto(kv.second, out, depth + 1);
            }
            out.push_back('}');
            break;
        }
    }
}

}  // namespace

bool Json::Parse(const char* data, size_t len, Json& out, std::string& error) {
    error.clear();
    if (len > kMaxInput) {
        error = "input too large";
        return false;
    }
    Parser parser{data, data + len, {}, 0};
    if (!parser.Value(out)) {
        error = parser.error.empty() ? "parse failed" : parser.error;
        return false;
    }
    parser.SkipWs();
    if (parser.p != parser.end) {
        error = "trailing data after document";
        return false;
    }
    return true;
}

std::string Json::Dump() const {
    std::string out;
    out.reserve(256);
    DumpInto(*this, out, 0);
    return out;
}

}  // namespace cbpp

// JSON module robustness: parse/serialize round-trips plus the malformed
// inputs the protocol robustness suite relies on (truncation, trailing data,
// bad escapes, deep nesting, control characters). Pure — no sockets, no
// SteamVR. Build: g++ -std=c++17 -O2 -I include -o json_test tests/json_test.cpp
#include "Json.h"
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>

static int g_failures = 0;
static void Check(bool ok, const char* what) {
    printf("%s %s\n", ok ? "== PASS" : "== FAIL", what);
    if (!ok) g_failures++;
}

using cbpp::Json;

static bool Parses(const std::string& s, Json& out) {
    std::string err;
    return Json::Parse(s, out, err);
}
static bool Rejects(const std::string& s) {
    Json out;
    std::string err;
    bool ok = Json::Parse(s, out, err);
    return !ok;
}

int main() {
    // --- happy paths ---
    Json v;
    Check(Parses("{\"a\":1,\"b\":[true,false,null],\"c\":\"x\\u00e9\"}", v), "mixed document parses");
    Check(v.IsObject() && v.Find("a")->IsInt() && v.Find("a")->integer == 1, "int member read back");
    Check(v.Find("b")->array.size() == 3 && v.Find("b")->array[0].boolean, "array members read back");
    Check(v.Find("c")->text == std::string("x\xc3\xa9"), "\\u escape decodes to UTF-8");

    Json pair;
    Check(Parses("\"\\ud83d\\ude00\"", pair) && pair.IsString(), "surrogate pair parses");
    Check(pair.text == std::string("\xf0\x9f\x98\x80"), "surrogate pair becomes 4-byte UTF-8");

    Json numbers;
    Check(Parses("[0, -1, 1.5, -2.25e2, 1e3]", numbers), "number shapes parse");
    Check(numbers.array[0].IsInt() && numbers.array[0].integer == 0, "zero is an integer");
    Check(numbers.array[3].IsReal(), "exponent is a real");
    {
        double d = 0;
        Check(numbers.array[4].AsNumber(d) && d == 1000.0, "AsNumber on real");
    }

    // --- round-trip ---
    Json rt;
    std::string src = "{\"s\":\"quote\\\" back\\\\slash nl\\n\\t\\u0001\",\"n\":-42,\"f\":0.064,\"b\":true,\"z\":null,\"a\":[1,2,3]}";
    Check(Parses(src, rt), "round-trip source parses");
    std::string dumped = rt.Dump();
    Json rt2;
    Check(Parses(dumped, rt2) && rt2.Dump() == dumped, "dump -> parse -> dump is stable");
    Check(rt2.Find("n")->integer == -42 && rt2.Find("f")->real > 0.0639 && rt2.Find("f")->real < 0.0641,
          "numbers survive the round-trip");

    // --- rejections ---
    Check(Rejects(""), "empty input rejected");
    Check(Rejects("{"), "lone brace rejected");
    Check(Rejects("{\"a\":1} extra"), "trailing data rejected");
    Check(Rejects("{\"a\":1,}"), "trailing comma in object rejected");
    Check(Rejects("[1,2,]"), "trailing comma in array rejected");
    Check(Rejects("{\"a\" 1}"), "missing colon rejected");
    Check(Rejects("{a:1}"), "unquoted key rejected");
    Check(Rejects("\"unterminated"), "unterminated string rejected");
    Check(Rejects("\"bad\\xescape\""), "unknown escape rejected");
    Check(Rejects("\"lone\\ud800\""), "lone high surrogate rejected");
    Check(Rejects("\"lone\\udc00\""), "lone low surrogate rejected");
    Check(Rejects("\"bad\\ud800pair\\u0041\""), "high surrogate without low rejected");
    Check(Rejects("\"ctrl\nnewline\""), "raw control character rejected");
    Check(Rejects("01"), "leading zero rejected");
    Check(Rejects("+1"), "plus sign rejected");
    Check(Rejects("1."), "digit required after dot");
    Check(Rejects("1e"), "digit required after exponent");
    Check(Rejects("-"), "lone minus rejected");
    Check(Rejects("tru"), "truncated literal rejected");
    Check(Rejects("nul"), "truncated null rejected");
    Check(Rejects("{\"a\":1"), "truncated object rejected");
    Check(Rejects("[1,2"), "truncated array rejected");

    // deep nesting must fail rather than blow the stack
    std::string deep;
    for (int i = 0; i < 200; i++) deep += "[";
    deep += "1";
    for (int i = 0; i < 200; i++) deep += "]";
    Check(Rejects(deep), "excess nesting rejected");

    // oversized input rejected before allocation work
    std::string big(1024 * 1024 + 1, 'x');
    Check(Rejects(big), "oversized input rejected");

    // --- serializer hardening ---
    {
        Json f = Json::OfObj();
        f.Set("nan", Json::OfReal(std::nan("")));
        f.Set("inf", Json::OfReal(HUGE_VAL));  // MSVC C2124s on constant 1.0/0.0
        Json back;
        Check(Parses(f.Dump(), back), "NaN/Inf serialize as null and re-parse");
    }
    {
        Json esc = Json::OfObj();
        esc.Set("k", Json::OfStr(std::string("\x01\x1f \" \\\\ / \t")));
        Json back;
        Check(Parses(esc.Dump(), back) && back.Find("k")->text == esc.Find("k")->text,
              "control characters escape and round-trip");
    }
    {
        // duplicate keys: first wins on lookup, parser keeps both (documented)
        Json dup;
        Check(Parses("{\"a\":1,\"a\":2}", dup), "duplicate keys parse");
        Check(dup.Find("a")->integer == 1, "first duplicate wins on lookup");
    }
    printf(g_failures == 0 ? "\nALL PASS\n" : "\n%d FAILURES\n", g_failures);
    return g_failures == 0 ? 0 : 1;
}

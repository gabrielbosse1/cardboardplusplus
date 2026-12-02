//! Steam / SteamVR location discovery across install layouts.
//!
//! The old code only probed `Program Files (x86)\Steam` (Windows) or a fixed
//! list of Unix paths, so every non-default install — Steam on another drive
//! via `libraryfolders.vdf`, a user who moved Steam through the registry
//! `SteamPath`, or a runtime registered in `openvrpaths.vrpath` — came up
//! empty and the bridge told the user "Steam not found".
//!
//! Discovery order (most authoritative first):
//!   1. `openvrpaths.vrpath` — SteamVR's own record of its runtime roots
//!   2. HKCU `Software\Valve\Steam\SteamPath` — where Steam actually lives
//!   3. `libraryfolders.vdf` — every Steam library folder (other drives)
//!   4. Conventional Program Files / Unix paths (last-resort fallbacks)
//!
//! All parsers here are pure functions over file/`reg query` text so the
//! unit tests cover them without touching the machine.

/// Extracts SteamVR runtime roots from `openvrpaths.vrpath` content.
///
/// The file is a JSON object whose `"runtime"` key holds an array of paths;
/// Steam writes the primary runtime first. Returns candidates in file order
/// (missing file / malformed JSON / no runtime key → empty).
pub fn parse_openvrpaths_runtime(json: &str) -> Vec<String> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    doc.get("runtime")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Reads one VDF quoted string starting at `pos` (which must point at the
/// opening quote). Returns the unescaped value and the index just past the
/// closing quote. Handles the VDF escapes that matter for paths: `\\` -> `\`
/// and `\"` -> `"`. A missing closing quote returns None.
fn read_vdf_string(text: &str, pos: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if pos >= bytes.len() || bytes[pos] != b'"' {
        return None;
    }
    let mut out = String::new();
    let mut i = pos + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                if i + 1 >= bytes.len() {
                    return None;
                }
                match bytes[i + 1] {
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    other => out.push(other as char),
                }
                i += 2;
            }
            b'"' => return Some((out, i + 1)),
            c => {
                // Copy the full UTF-8 scalar, not just one byte, so non-ASCII
                // paths survive. bytes[i] is a continuation start only for
                // multi-byte characters; char::from_u32 is safe here because
                // UTF-8 text is valid.
                let ch = text[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

/// Extracts Steam library folder paths from `libraryfolders.vdf` content.
///
/// VDF is Valve's text format; each library entry carries a `"path"` key.
/// The scanner is token-based rather than line-based so tabs, CRLF, a UTF-8
/// BOM, inline keys, nested objects and escaped quotes/backslashes in paths
/// are all handled. Only `"path"` values are returned, so sibling keys such
/// as `contentstatsid` can never leak into the list.
pub fn parse_libraryfolders_paths(vdf: &str) -> Vec<String> {
    let mut out = Vec::new();
    let text = vdf.strip_prefix('\u{feff}').unwrap_or(vdf);
    let mut i = 0;
    while i < text.len() {
        // Skip whitespace and structural characters between tokens.
        while i < text.len() && text[i..].starts_with(|c: char| c.is_whitespace() || c == '{' || c == '}') {
            i += text[i..].chars().next().unwrap().len_utf8();
        }
        if i >= text.len() {
            break;
        }
        let Some((key, next)) = read_vdf_string(text, i) else {
            // Unquoted token (numbers, braces): advance one char and keep
            // scanning so malformed input cannot loop forever.
            i += text[i..].chars().next().unwrap().len_utf8();
            continue;
        };
        i = next;
        if key == "path" {
            // Skip whitespace between the key and its value.
            while i < text.len() && text[i..].starts_with(|c: char| c.is_whitespace()) {
                i += text[i..].chars().next().unwrap().len_utf8();
            }
            if let Some((value, next)) = read_vdf_string(text, i) {
                i = next;
                if !value.is_empty() {
                    out.push(value);
                }
                continue;
            }
        }
    }
    out
}

/// Extracts `SteamPath` from `reg query HKCU\Software\Valve\Steam /v SteamPath`
/// output. Windows `reg query` prints a data line like:
/// `    SteamPath    REG_SZ    C:\Program Files (x86)\Steam`
/// (localized builds vary spacing, not the key/type tokens we match on).
pub fn parse_steam_path_reg_query(reg_output: &str) -> Option<String> {
    for line in reg_output.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.is_empty() || !cols[0].eq_ignore_ascii_case("SteamPath") {
            continue;
        }
        // REG_SZ token pins the row to a string value; it sits after the
        // value name, and the (possibly space-containing) data follows it.
        let Some(type_pos) = cols.iter().position(|c| c.eq_ignore_ascii_case("REG_SZ")) else {
            continue;
        };
        if type_pos == 0 || cols.len() <= type_pos + 1 {
            continue;
        }
        let path = cols[type_pos + 1..].join(" ");
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

/// True when a candidate SteamVR root actually looks like one for the
/// current platform. A runtime artifact for a different OS must never make a
/// directory valid: a Linux bridge must not accept a Windows DLL (or vice
/// versa), and a leftover empty folder is not a runtime.
#[cfg(windows)]
pub fn looks_like_steamvr(root: &std::path::Path) -> bool {
    root.join("bin/win64/openvr_api.dll").exists()
        || root.join("bin/win64/vrclient_x64.dll").exists()
}
#[cfg(not(windows))]
pub fn looks_like_steamvr(root: &std::path::Path) -> bool {
    root.join("bin/linux64/openvr_api.so").exists()
        || root.join("bin/linux64/libopenvr_api.so").exists()
        || root.join("bin/vrpathreg.sh").exists()
}

/// Steam library folders + primary root → SteamVR runtime candidates.
///
/// `steam_roots` are Steam install roots (…/Steam); SteamVR lives at
/// `<root>/steamapps/common/SteamVR` for every library folder.
pub fn steamvr_candidates_from_steam_roots(steam_roots: &[String]) -> Vec<String> {
    steam_roots
        .iter()
        .map(|r| {
            std::path::Path::new(r)
                .join("steamapps")
                .join("common")
                .join("SteamVR")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// Windows: reads HKCU `SteamPath` through `reg query` (no winreg crate —
/// the bridge ships dependency-free). Returns None when reg fails or the
/// value is absent.
#[cfg(windows)]
pub fn query_hkcu_steam_path() -> Option<String> {
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_steam_path_reg_query(&String::from_utf8_lossy(&out.stdout))
}

/// Reads `openvrpaths.vrpath` from a Steam config dir if present.
pub fn read_openvrpaths_runtime(steam_config_dir: &std::path::Path) -> Vec<String> {
    let p = steam_config_dir.join("openvrpaths.vrpath");
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    parse_openvrpaths_runtime(&text)
}

/// Reads `libraryfolders.vdf` from a Steam steamapps dir if present.
pub fn read_libraryfolders_paths(steamapps_dir: &std::path::Path) -> Vec<String> {
    let p = steamapps_dir.join("libraryfolders.vdf");
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    parse_libraryfolders_paths(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openvrpaths_primary_runtime_first() {
        let json = r#"{
            "config": ["C:\\Program Files (x86)\\Steam\\config"],
            "external_drivers": [],
            "log": ["C:\\Program Files (x86)\\Steam\\logs"],
            "runtime": ["D:\\SteamLibrary\\steamapps\\common\\SteamVR"]
        }"#;
        assert_eq!(
            parse_openvrpaths_runtime(json),
            vec!["D:\\SteamLibrary\\steamapps\\common\\SteamVR"]
        );
    }

    #[test]
    fn openvrpaths_malformed_and_missing_runtime_are_empty() {
        assert!(parse_openvrpaths_runtime("not json at all").is_empty());
        assert!(parse_openvrpaths_runtime(r#"{"config": []}"#).is_empty());
        assert!(parse_openvrpaths_runtime("").is_empty());
    }

    #[test]
    fn openvrpaths_runtime_array_order_preserved() {
        let json = r#"{"runtime": ["C:\\a\\SteamVR", "D:\\b\\SteamVR"]}"#;
        assert_eq!(
            parse_openvrpaths_runtime(json),
            vec!["C:\\a\\SteamVR", "D:\\b\\SteamVR"]
        );
    }

    #[test]
    fn libraryfolders_extracts_paths_only() {
        // Shape mirrors a real SteamWR-serialized libraryfolders.vdf.
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"contentstatsid"		"-12345"
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"apps"
		{
			"250820"		"1234"
		}
	}
}
"#;
        assert_eq!(
            parse_libraryfolders_paths(vdf),
            vec![
                "C:\\Program Files (x86)\\Steam",
                "D:\\SteamLibrary"
            ]
        );
    }

    #[test]
    fn libraryfolders_ignores_non_path_keys() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"label"		"not a path"
		"contentstatsid"		"-1"
	}
}
"#;
        assert!(parse_libraryfolders_paths(vdf).is_empty());
    }

    #[test]
    fn libraryfolders_tolerates_plain_forward_slashes() {
        let vdf = "\"path\"\t\t\"/home/u/.local/share/Steam\"";
        assert_eq!(
            parse_libraryfolders_paths(vdf),
            vec!["/home/u/.local/share/Steam"]
        );
    }

    #[test]
    fn reg_query_steam_path_extracted() {
        let out = "\nHKEY_CURRENT_USER\\Software\\Valve\\Steam\n    SteamPath    REG_SZ    C:\\Program Files (x86)\\Steam\n\n";
        assert_eq!(
            parse_steam_path_reg_query(out),
            Some("C:\\Program Files (x86)\\Steam".to_string())
        );
    }

    #[test]
    fn reg_query_missing_value_is_none() {
        let out = "\nThe system was unable to find the specified registry key or value.\n";
        assert_eq!(parse_steam_path_reg_query(out), None);
        assert_eq!(parse_steam_path_reg_query(""), None);
        // A row for a different value must not be mistaken for SteamPath.
        let other = "    SteamExe    REG_SZ    C:\\Steam\\steam.exe\n";
        assert_eq!(parse_steam_path_reg_query(other), None);
    }

    #[test]
    fn steamvr_candidates_are_steam_root_plus_common_layout() {
        let c = steamvr_candidates_from_steam_roots(&["/x/Steam".to_string()]);
        assert_eq!(c.len(), 1);
        // Layout is <root>/steamapps/common/SteamVR. Path::join emits the
        // platform separator (backslash on Windows), so compare segments
        // instead of the raw string.
        let parts: Vec<&str> = c[0]
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(parts, ["x", "Steam", "steamapps", "common", "SteamVR"]);
    }

    #[cfg(windows)]
    #[test]
    fn looks_like_steamvr_requires_windows_loader() {
        let tmp = std::env::temp_dir().join(format!("cbpp-sv-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("bin/win64")).unwrap();
        assert!(!looks_like_steamvr(&tmp));
        std::fs::write(tmp.join("bin/win64/openvr_api.dll"), b"x").unwrap();
        assert!(looks_like_steamvr(&tmp));
        // A Linux artifact must not validate a Windows runtime.
        std::fs::create_dir_all(tmp.join("bin/linux64")).unwrap();
        std::fs::write(tmp.join("bin/linux64/openvr_api.so"), b"x").unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(not(windows))]
    #[test]
    fn looks_like_steamvr_requires_linux_loader() {
        let tmp = std::env::temp_dir().join(format!("cbpp-sv-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("bin/linux64")).unwrap();
        assert!(!looks_like_steamvr(&tmp));
        std::fs::write(tmp.join("bin/linux64/openvr_api.so"), b"x").unwrap();
        assert!(looks_like_steamvr(&tmp));
        // A Windows artifact must not validate a Linux runtime.
        std::fs::create_dir_all(tmp.join("bin/win64")).unwrap();
        std::fs::write(tmp.join("bin/win64/openvr_api.dll"), b"x").unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn libraryfolders_handles_escaped_quotes_and_bom() {
        // BOM stripped; VDF \\ -> \ and \" -> " in path values.
        let vdf = "\u{feff}\"path\"\"C:\\\\dir\\\\file\\\"quoted\\\"\"";
        assert_eq!(
            parse_libraryfolders_paths(vdf),
            vec!["C:\\dir\\file\"quoted\""]
        );
    }

    #[test]
    fn libraryfolders_handles_crlf_and_inline_keys() {
        // VDF escapes: \\ -> \ in path values. The CRLF + inline-key shape
        // (key immediately followed by value, no whitespace) exercises the
        // token scanner rather than line parsing.
        let vdf = "\r\n\"libraryfolders\"\r\n{\r\n\"path\"\"D:\\\\SteamLibrary\"\r\n\"label\"\"games\"\r\n}\r\n";
        assert_eq!(parse_libraryfolders_paths(vdf), vec!["D:\\SteamLibrary"]);
    }
}

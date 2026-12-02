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

/// Extracts Steam library folder paths from `libraryfolders.vdf` content.
///
/// VDF is Valve's text format; each library entry carries a `"path"` key
/// (escaped Windows paths use `\\`). Only `"path"` values are returned, so
/// the `"contentstatsid"` sibling keys can never leak into the list.
pub fn parse_libraryfolders_paths(vdf: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in vdf.lines() {
        let t = line.trim();
        // Shapes:  "path"  "D:\SteamLibrary"   (tabs/spaces vary by version)
        let Some(rest) = t.strip_prefix("\"path\"") else {
            continue;
        };
        // Skip whitespace, then the value's opening quote — otherwise
        // find('"') lands on that quote at index 0 and every path is dropped.
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else { continue };
        let raw = &rest[..end];
        // VDF escapes backslashes: "D:\\Steam" means D:\Steam.
        let unescaped = raw.replace("\\\\", "\\");
        if !unescaped.is_empty() {
            out.push(unescaped);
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

/// True when a candidate SteamVR root actually looks like one (the loader
/// library must be present; a leftover empty folder is not a runtime).
pub fn looks_like_steamvr(root: &std::path::Path) -> bool {
    root.join("bin/linux64/openvr_api.so").exists()
        || root.join("bin/linux64/libopenvr_api.so").exists()
        || root.join("bin/win64/openvr_api.dll").exists()
        || root.join("bin/win64/vrclient_x64.dll").exists()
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

    #[test]
    fn looks_like_steamvr_requires_loader_library() {
        let tmp = std::env::temp_dir().join(format!("cbpp-sv-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("bin/win64")).unwrap();
        assert!(!looks_like_steamvr(&tmp));
        std::fs::write(tmp.join("bin/win64/openvr_api.dll"), b"x").unwrap();
        assert!(looks_like_steamvr(&tmp));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

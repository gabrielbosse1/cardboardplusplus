use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::{collections::HashSet, process::Command};
use super::paths;
/// Copy of deps.json baked in at compile time, so installed bridges (outside
/// a checkout) still know the pinned FFmpeg version and DLL set.
const EMBEDDED_DEPS_JSON: &str =
    include_str!("../../../../driver_cardboardplusplus/lib/ffmpeg/deps.json");
/// Pin used when no manifest is readable anywhere. Must match deps.json or
/// the installer copies a mismatched runtime next to the driver DLL.
pub const FALLBACK_FFMPEG_VERSION: &str = "8.1";
pub const FALLBACK_DLLS: &[&str] = &[
    "avcodec-62.dll",
    "avformat-62.dll",
    "avutil-60.dll",
    "swscale-9.dll",
    "swresample-6.dll",
];
/// Live manifest in the checkout. None for installed bridges (they use the
/// embedded copy via manifest_text).
pub fn manifest_path() -> Option<PathBuf> {
    paths::repo_root().map(|r| {
        r.join("driver_cardboardplusplus")
            .join("lib")
            .join("ffmpeg")
            .join("deps.json")
    })
}
/// Vendored FFmpeg bin directory in the checkout. Empty when there is no
/// checkout; every consumer below treats that as "cannot fetch, use fallback".
pub fn ffmpeg_bin_src() -> String {
    match paths::repo_root() {
        Some(r) => r
            .join("driver_cardboardplusplus")
            .join("lib")
            .join("ffmpeg")
            .join("bin")
            .to_string_lossy()
            .into_owned(),
        None => String::new(),
    }
}
/// Parses a deps.json manifest into (ffmpeg_version, dlls, bin_zip_url).
/// The URL is optional (vendored checkouts omit it); empty dll lists and
/// non-JSON input are None so callers fall back to the baked-in pin.
fn parse_manifest(text: &str) -> Option<(String, Vec<String>, Option<String>)> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let version = v.get("ffmpeg_version")?.as_str()?.to_string();
    let dlls = v
        .get("dlls")?
        .as_array()?
        .iter()
        .filter_map(|d| d.as_str().map(str::to_string))
        .collect::<Vec<_>>();
    if dlls.is_empty() {
        return None;
    }
    let url = v
        .get("bin_zip_url")
        .and_then(|u| u.as_str())
        .map(str::to_string);
    Some((version, dlls, url))
}
/// Pinned FFmpeg version for display and mismatch errors. Manifest first,
/// FALLBACK_FFMPEG_VERSION when nothing parses.
pub fn ffmpeg_version() -> String {
    manifest_text()
        .and_then(|t| parse_manifest(&t).map(|(v, _, _)| v))
        .unwrap_or_else(|| FALLBACK_FFMPEG_VERSION.into())
}
/// Runtime DLL set the driver directory must contain. Manifest first,
/// FALLBACK_DLLS when nothing parses.
pub fn expected_dlls() -> Vec<String> {
    manifest_text()
        .and_then(|t| parse_manifest(&t).map(|(_, d, _)| d))
        .unwrap_or_else(|| FALLBACK_DLLS.iter().map(|s| s.to_string()).collect())
}
/// Download URL for the matching FFmpeg bin zip. None when the manifest
/// omits it (fully vendored checkout): then only local copies are used.
pub fn bin_zip_url() -> Option<String> {
    manifest_text().and_then(|t| parse_manifest(&t).and_then(|(_, _, u)| u))
}
/// Manifest source priority: live file in the checkout, else the baked-in
/// copy. Always Some: the embedded JSON is the last resort.
fn manifest_text() -> Option<String> {
    let from_repo = manifest_path().and_then(|p| std::fs::read_to_string(p).ok());
    if from_repo.is_some() {
        return from_repo;
    }
    Some(EMBEDDED_DEPS_JSON.to_string())
}
/// Lists av*/sw* DLLs in `dir` that are NOT in the pinned set: leftovers
/// from a previous FFmpeg major that would shadow the new runtime.
/// Anything else (driver DLL, notes) is left alone.
pub fn stale_runtime_dlls(dir: &Path) -> Vec<PathBuf> {
    let expected = expected_dlls();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            (lower.starts_with("av") || lower.starts_with("sw"))
                && lower.ends_with(".dll")
                && !expected.iter().any(|d| d.eq_ignore_ascii_case(name))
        })
        .collect()
}
/// fetch-ffmpeg-deps.ps1 in the checkout. None for installed bridges, which
/// cannot download and must use vendored DLLs.
pub fn fetch_script_path() -> Option<PathBuf> {
    paths::repo_root().map(|r| r.join("scripts").join("fetch-ffmpeg-deps.ps1"))
}
/// Ensures the vendored bin holds every pinned DLL, running the fetch script
/// when something is missing. Ok(()) means install_ffmpeg_dlls can copy.
/// Called before driver installs and bridge staging.
pub fn ensure_ffmpeg_bin() -> Result<(), String> {
    // Linux uses the distro FFmpeg packages; there is no vendored DLL set.
    if !cfg!(windows) {
        return Ok(());
    }
    let src_bin = ffmpeg_bin_src();
    if src_bin.is_empty() {
        return Err("repo checkout not found — cannot locate vendored FFmpeg".into());
    }
    let src = Path::new(&src_bin);
    if expected_dlls().iter().all(|d| src.join(d).exists()) {
        return Ok(());
    }
    let Some(script) = fetch_script_path().filter(|p| p.exists()) else {
        return Err("fetch script missing (scripts/fetch-ffmpeg-deps.ps1)".into());
    };
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script.to_string_lossy(),
        ])
        .output()
        .map_err(|e| format!("could not start powershell for FFmpeg fetch: {e}"))?;
    if !out.status.success() {
        let detail = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return Err(format!("FFmpeg fetch failed: {}", detail.trim()));
    }
    Ok(())
}
/// Copies the pinned FFmpeg runtime next to the driver DLL. With `refresh`
/// it first deletes stale majors via stale_runtime_dlls. Returns the copied
/// set for the install log; errors name the missing DLLs and the pin to bump.
pub fn install_ffmpeg_dlls(dst_dir: &Path, refresh: bool) -> Result<Vec<String>, String> {
    let src_bin = ffmpeg_bin_src();
    if src_bin.is_empty() {
        return Err("repo checkout not found — cannot locate vendored FFmpeg".into());
    }
    let src = Path::new(&src_bin);
    let expected = expected_dlls();
    if expected.iter().any(|d| !src.join(d).exists()) {
        ensure_ffmpeg_bin()?;
    }
    let missing: Vec<_> = expected
        .iter()
        .filter(|d| !src.join(d).exists())
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "FFmpeg {} runtime DLLs still missing under {} ({}) after fetch; the pin moved — bump dlls + bin_zip_url in deps.json",
            ffmpeg_version(),
            src.display(),
            missing.join(", ")
        ));
    }
    std::fs::create_dir_all(dst_dir)
        .map_err(|e| format!("mkdir {}: {e}", dst_dir.display()))?;
    if refresh {
        for stale in stale_runtime_dlls(dst_dir) {
            std::fs::remove_file(&stale)
                .map_err(|e| format!("remove {}: {e}", stale.display()))?;
        }
    }
    for dll in &expected {
        copy_over_locked(&src.join(dll), &dst_dir.join(dll))
            .map_err(|e| format!("copy {}: {}", dll, e))?;
    }
    Ok(expected)
}
const LOCK_ATTEMPTS: u32 = 4;
/// Copies a DLL that may be locked by a running vrserver: retries with 2s
/// pauses, then reports which process to quit via lock_hint.
pub fn copy_over_locked(src: &Path, dst: &Path) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..LOCK_ATTEMPTS {
        match std::fs::copy(src, dst) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last = lock_hint(dst, &e);
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    }
    Err(last)
}
/// Atomically swaps tmp into place (rename), retrying through locks like
/// copy_over_locked. Removes tmp on final failure so no .tmp litter remains.
pub fn replace_locked(tmp: &Path, dst: &Path) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..LOCK_ATTEMPTS {
        match std::fs::rename(tmp, dst) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last = lock_hint(dst, &e);
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    }
    let _ = std::fs::remove_file(tmp);
    Err(last)
}
/// Formats a copy/rename failure with the "quit SteamVR" remedy. Shared by
/// copy_over_locked and replace_locked so every locked-DLL error reads the same.
fn lock_hint(dst: &Path, e: &std::io::Error) -> String {
    format!(
        "{}: {} (is SteamVR/vrserver.exe still running? Quit SteamVR and re-run)",
        dst.display(),
        e
    )
}
/// Directories searched for the driver's shared libraries, in priority order.
/// Flatpak Steam ships the FFmpeg ABI the driver was built against; the host
/// distro may only have a different major, so its runtime dirs are included.
#[cfg(not(windows))]
fn linux_library_dirs(so: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_dir() && !dirs.contains(&p) { dirs.push(p); }
    };
    if let Some(parent) = so.parent() { push(parent.to_path_buf()); }
    push(paths::user_data_dir().join("driver"));
    if let Ok(extra) = std::env::var("CBPP_FFMPEG_LIB_DIR") {
        for part in extra.split(':').filter(|s| !s.is_empty()) { push(PathBuf::from(part)); }
    }
    // Flatpak runtime codecs-extra has the full FFmpeg build the driver
    // links against, including libx264 and working VAAPI. Steam's bundled
    // steamrt64 copy is stripped down, so runtime dirs come first.
    let mut roots = vec![PathBuf::from("/var/lib/flatpak/runtime")];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/flatpak/runtime"));
    }
    for root in roots {
        let Ok(runtimes) = std::fs::read_dir(&root) else { continue };
        for runtime in runtimes.flatten() {
            let Ok(branches) = std::fs::read_dir(runtime.path().join("x86_64")) else { continue };
            for branch in branches.flatten() {
                let Ok(commits) = std::fs::read_dir(branch.path()) else { continue };
                for commit in commits.flatten() {
                    let lib = commit.path().join("files/lib");
                    push(lib.clone());
                    push(lib.join("x86_64-linux-gnu"));
                    push(lib.join("x86_64-linux-gnu/codecs-extra/lib"));
                }
            }
        }
    }
    let mut homes: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") { homes.push(PathBuf::from(home)); }
    if let Ok(fp) = std::env::var("FLATPAK_HOME") { homes.push(PathBuf::from(fp)); }
    for home in &homes {
        let steam_roots = [
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
            home.join(".var/app/com.valvesoftware.Steam/.steam/steam"),
            home.join(".steam/steam"),
            home.join(".local/share/Steam"),
        ];
        for steam in steam_roots {
            for runtime in ["steamrt64", "ubuntu12_64"] {
                push(steam.join(runtime));
                push(steam.join(runtime).join("video"));
            }
        }
    }
    dirs
}
/// Extracts resolved `name => /path` entries from `ldd` output. Entries marked
/// "not found" and the loader lines without an arrow carry no staging path.
#[cfg(not(windows))]
fn parse_ldd(text: &str) -> Vec<(String, PathBuf)> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            if words.next() != Some("=>") { return None; }
            let path = words.next()?;
            if !path.starts_with('/') { return None; }
            Some((name.to_string(), PathBuf::from(path)))
        })
        .collect()
}
#[cfg(not(windows))]
fn is_system_lib(name: &str) -> bool {
    matches!(
        name,
        "libc.so.6" | "libm.so.6" | "libpthread.so.0" | "libdl.so.2" | "librt.so.1"
            | "libgcc_s.so.1" | "libopenvr_api.so" | "libvulkan.so.1" | "libX11.so.6"
    ) || name.starts_with("ld-linux") || name.starts_with("linux-vdso")
}
/// Points a staged library at its own directory first. The driver's RUNPATH
/// does not apply to its dependencies, so each copied library needs one too.
#[cfg(not(windows))]
fn set_origin_runpath(so: &Path) {
    let _ = Command::new("patchelf")
        .args(["--set-rpath", "$ORIGIN:/run/host/usr/lib:/usr/lib:/usr/lib64"])
        .arg(so)
        .output();
}
/// Adds `$ORIGIN` to the driver's RUNPATH when its build left it out, so the
/// staged libraries next to it are found by the SteamVR driver loader.
#[cfg(not(windows))]
pub fn ensure_origin_runpath(so: &Path) {
    let Ok(out) = Command::new("readelf").arg("-d").arg(so).output() else {
        return;
    };
    if String::from_utf8_lossy(&out.stdout).contains("$ORIGIN") { return; }
    set_origin_runpath(so);
}
/// Copies the driver's shared-library closure beside it. Returns the number of
/// staged libraries; unresolved system libraries are left to Steam's runtime.
#[cfg(not(windows))]
pub fn stage_linux_driver_dependencies(so: &Path, target_dir: &Path) -> Result<usize, String> {
    let dirs = linux_library_dirs(so);
    let lib_path = dirs.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join(":");
    let mut staged: HashSet<String> = HashSet::new();
    let mut queue = vec![so.to_path_buf()];
    let mut count = 0;
    while let Some(target) = queue.pop() {
        let out = Command::new("ldd")
            .arg(&target)
            .env("LD_LIBRARY_PATH", &lib_path)
            .output()
            .map_err(|e| format!("ldd {}: {e}", target.display()))?;
        if !out.status.success() { continue; }
        for (name, path) in parse_ldd(&String::from_utf8_lossy(&out.stdout)) {
            if is_system_lib(&name) || path.starts_with(target_dir) || !staged.insert(name.clone()) {
                continue;
            }
            let dest = target_dir.join(&name);
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("copy {}: {e}", path.display()))?;
            set_origin_runpath(&dest);
            count += 1;
            queue.push(dest);
        }
    }
    Ok(count)
}
#[cfg(test)]
mod tests {
    // Pin + file-op tests: the embedded manifest agrees with the fallback
    // constants, the parser accepts/ rejects manifest shapes, stale detection
    // only flags unpinned av*/sw* majors, and the locked-file helpers swap or
    // report correctly using temp dirs. Test names read as the spec.
    use super::*;
    #[test]
    fn embedded_manifest_matches_fallback_pin() {
        let (v, d, u) = parse_manifest(EMBEDDED_DEPS_JSON).expect("embedded parses");
        assert_eq!(v, FALLBACK_FFMPEG_VERSION);
        let fallback: Vec<String> = FALLBACK_DLLS.iter().map(|s| s.to_string()).collect();
        assert_eq!(d, fallback);
        assert!(u.is_some_and(|s| s.starts_with("https://")));
    }
    #[test]
    fn manifest_parses_version_and_dlls() {
        let text = r#"{"ffmpeg_version":"8.1","dlls":["avcodec-62.dll","avutil-60.dll"],"bin_zip_url":"https://example.invalid/f.zip"}"#;
        let (v, d, u) = parse_manifest(text).expect("parses");
        assert_eq!(v, "8.1");
        assert_eq!(d, vec!["avcodec-62.dll", "avutil-60.dll"]);
        assert_eq!(u.as_deref(), Some("https://example.invalid/f.zip"));
    }
    #[test]
    fn manifest_url_is_optional() {
        let text = r#"{"ffmpeg_version":"8.1","dlls":["avcodec-62.dll"]}"#;
        let (_, _, u) = parse_manifest(text).expect("parses");
        assert_eq!(u, None);
    }
    #[test]
    fn manifest_rejects_empty_dlls() {
        assert!(parse_manifest(r#"{"ffmpeg_version":"8.0","dlls":[]}"#).is_none());
        assert!(parse_manifest("not json").is_none());
    }
    #[test]
    fn fallback_lists_five_pinned_dlls() {
        assert_eq!(FALLBACK_DLLS.len(), 5);
        assert!(FALLBACK_DLLS.iter().all(|d| d.ends_with(".dll")));
    }
    #[cfg(not(windows))]
    #[test]
    fn parse_ldd_keeps_resolved_paths_only() {
        let text = "\tlibavformat.so.62 => /usr/lib/libavformat.so.62 (0x1)\n\tlibbz2.so.1.0 => not found\n\t/lib64/ld-linux-x86-64.so.2 (0x2)\n";
        assert_eq!(
            parse_ldd(text),
            vec![("libavformat.so.62".into(), PathBuf::from("/usr/lib/libavformat.so.62"))]
        );
    }
    #[test]
    fn stale_detection_keeps_pinned_removes_old_major() {
        let dir = std::env::temp_dir().join(format!("cb-deps-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pinned = expected_dlls().first().cloned().unwrap();
        for name in [
            pinned.as_str(),
            "avcodec-61.dll",
            "swscale-8.dll",
            "driver_cardboardplusplus.dll",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut stale: Vec<String> = stale_runtime_dlls(&dir)
            .iter()
            .filter_map(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .collect();
        stale.sort();
        assert_eq!(stale, vec!["avcodec-61.dll", "swscale-8.dll"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn replace_locked_swaps_atomically() {
        let dir = std::env::temp_dir().join(format!("cb-replace-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("new.dll.tmp-1");
        let dst = dir.join("driver.dll");
        std::fs::write(&tmp, b"new").unwrap();
        std::fs::write(&dst, b"old").unwrap();
        replace_locked(&tmp, &dst).expect("rename succeeds");
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        assert!(!tmp.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn lock_hint_names_steamvr() {
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
        let hint = lock_hint(Path::new("C:\\dst\\driver.dll"), &err);
        assert!(hint.contains("vrserver.exe"), "{hint}");
    }
}

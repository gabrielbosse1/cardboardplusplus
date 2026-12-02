/// Bakes the commit number into BRIDGE_BUILD_COUNT at compile time.
///
/// The commit number is `git rev-list --count HEAD` over the full history
/// (authoritative definition: scripts/release-id.sh). It is a bare number,
/// never an r<N>/d<N> label; driver_install builds the release download URL
/// `releases/download/r<N>/driver_cardboardplusplus-r<N>.dll` from it.
///
/// When the number cannot be determined honestly (git missing, not a
/// checkout, or a shallow clone whose count would be wrong) the value is
/// "dev", which disables the release DLL download path in driver_install,
/// and cargo prints a warning. No date or guessed number is used.
fn git(args: &[&str]) -> Option<String> {
    std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    let count = match git(&["rev-parse", "--is-shallow-repository"]).as_deref() {
        Some("false") => git(&["rev-list", "--count", "HEAD"]),
        Some(_) => {
            println!("cargo:warning=shallow git clone: BRIDGE_BUILD_COUNT=dev (git fetch --unshallow for a real number)");
            None
        }
        None => None,
    }
    .unwrap_or_else(|| "dev".to_string());
    println!("cargo:rustc-env=BRIDGE_BUILD_COUNT={count}");
}

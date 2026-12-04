/// Compiles the Slint UI at build time so `app.rs` can include the generated
/// structs. Re-runs only when the .slint source or icons change. On Windows
/// also stamps ui/icons/app.ico into the exe so shortcuts show the logo.
/// Also builds the bundled Opus codec (third_party/opus) as a static library
/// shared by the Bridge and the Android app.
fn build_opus() {
    use std::path::PathBuf;
    use std::process::Command;
    let source = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../../third_party/opus");
    let build = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("opus-build");
    println!("cargo:rerun-if-changed={}", source.display());
    let status = Command::new("cmake").arg("-S").arg(&source).arg("-B").arg(&build)
        .args(["-DOPUS_BUILD_SHARED_LIBRARY=OFF", "-DOPUS_BUILD_TESTING=OFF",
            "-DOPUS_BUILD_PROGRAMS=OFF", "-DCMAKE_BUILD_TYPE=Release",
            "-DCMAKE_POSITION_INDEPENDENT_CODE=ON"])
        .status().expect("cmake is required to build the bundled Opus codec");
    assert!(status.success(), "Opus configure failed");
    let status = Command::new("cmake").arg("--build").arg(&build)
        .args(["--config", "Release", "--parallel", "2"])
        .status().expect("could not build bundled Opus");
    assert!(status.success(), "Opus build failed");
    println!("cargo:rustc-link-search=native={}", build.display());
    println!("cargo:rustc-link-search=native={}", build.join("Release").display());
    println!("cargo:rustc-link-lib=static=opus");
    if std::env::var("CARGO_CFG_UNIX").is_ok() {
        println!("cargo:rustc-link-lib=m");
    }
}

fn main() {
    build_opus();
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/icons");
    slint_build::compile("ui/app.slint").expect("Slint UI compilation failed");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo:rerun-if-changed=ui/icons/app.ico");
        println!("cargo:rerun-if-changed=app.rc");
        embed_resource::compile("app.rc", embed_resource::NONE)
            .manifest_required()
            .expect("Windows resource compilation failed");
    }
}
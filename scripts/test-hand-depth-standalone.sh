#!/usr/bin/env bash
# Compile the real depth, orientation, slot, bone, gesture-binding and input
# evaluator modules without Cargo dependencies. This checks geometry/wire
# logic only, NOT the bridge network or sidecar. `gestures` is compiled from
# a copy with its own test module removed — those tests exercise serde
# persistence, which needs crates.io. serde/serde_json are shimmed below:
# their derives compile to nothing and their entry points error, which is
# enough because nothing under test serializes at runtime. Requires rustc;
# creates only a temporary directory, removed on exit.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# --- serde shim: derive macros that emit nothing, traits that exist ---------
mkdir -p "$tmp/shim"
cat > "$tmp/shim/serde_derive.rs" <<'EOF_RUST'
extern crate proc_macro;
use proc_macro::TokenStream;
#[proc_macro_derive(Serialize, attributes(serde))]
pub fn serialize(_: TokenStream) -> TokenStream { TokenStream::new() }
#[proc_macro_derive(Deserialize, attributes(serde))]
pub fn deserialize(_: TokenStream) -> TokenStream { TokenStream::new() }
EOF_RUST
cat > "$tmp/shim/serde.rs" <<'EOF_RUST'
pub trait Serialize {}
pub trait Deserialize {}
pub use serde_derive::{Deserialize, Serialize};
EOF_RUST
cat > "$tmp/shim/serde_json.rs" <<'EOF_RUST'
#[derive(Debug, Clone)]
pub enum Value { Null }
impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "null") }
}
#[derive(Debug)]
pub struct Error;
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "shimmed serde_json") }
}
impl std::error::Error for Error {}
pub fn from_str<T>(_: &str) -> Result<T, Error> { Err(Error) }
pub fn from_value<T>(_: Value) -> Result<T, Error> { Err(Error) }
pub fn to_string<T: ?Sized>(_: &T) -> Result<String, Error> { Err(Error) }
pub fn to_value<T: ?Sized>(_: &T) -> Result<Value, Error> { Err(Error) }
pub fn to_vec_pretty<T: ?Sized>(_: &T) -> Result<Vec<u8>, Error> { Err(Error) }
#[macro_export]
macro_rules! json { ($($t:tt)*) => { $crate::Value::Null }; }
EOF_RUST
cat > "$tmp/shim/bridge_core.rs" <<'EOF_RUST'
pub mod paths {
    use std::path::PathBuf;
    pub fn gesture_bindings_path() -> PathBuf { PathBuf::from("/nonexistent/gesture-bindings.json") }
    pub fn input_presets_path() -> PathBuf { PathBuf::from("/nonexistent/input-presets.json") }
}
EOF_RUST

rustc --edition=2021 --crate-type proc-macro "$tmp/shim/serde_derive.rs" -o "$tmp/shim/libserde_derive.so"
rustc --edition=2021 --crate-type rlib --extern serde_derive="$tmp/shim/libserde_derive.so" "$tmp/shim/serde.rs" -o "$tmp/shim/libserde.rlib"
rustc --edition=2021 --crate-type rlib "$tmp/shim/serde_json.rs" -o "$tmp/shim/libserde_json.rlib"
rustc --edition=2021 --crate-type rlib "$tmp/shim/bridge_core.rs" -o "$tmp/shim/libbridge_core.rlib"

# gestures and controller_input without their test modules (see header):
# drop each `#[cfg(test)]` block, keeping real code that follows it.
python3 - "$tmp" <<'PYEOF'
import sys, re
out = sys.argv[1]
def strip_tests(src: str) -> str:
    lines = src.splitlines(keepends=True)
    kept, i = [], 0
    while i < len(lines):
        if lines[i].rstrip("\n") == "#[cfg(test)]":
            i += 1
            while i < len(lines) and lines[i].rstrip("\n") != "}":
                i += 1
            i += 1
            continue
        kept.append(lines[i])
        i += 1
    return "".join(kept)
for name in ("gestures", "controller_input"):
    src = open(f"bridge/crates/cardboard-bridge/src/{'gestures' if name=='gestures' else 'net/controller_input'}.rs").read()
    open(f"{out}/{name}.rs", "w").write(strip_tests(src))
PYEOF

cat > "$tmp/tests.rs" <<EOF_RUST
#![allow(dead_code)]
mod net {
    pub const SENSOR_PORT: u16 = 42074;
    pub mod mediapipe {
        #[derive(Debug, Clone, Copy, Default)] pub struct Landmark { pub x:f32, pub y:f32, pub z:f32 }
        #[derive(Debug, Clone)] pub struct DetectedHand { pub landmarks:[Landmark;21], pub world_landmarks:[Landmark;21], pub handedness:String, pub score:f32 }
    }
    #[path="$tmp/controller_input.rs"] pub mod controller_input;
}
#[path="$tmp/gestures.rs"] mod gestures;
#[path="$root/bridge/crates/cardboard-bridge/src/input_eval.rs"] mod input_eval;
#[path="$root/bridge/crates/cardboard-bridge/src/ovr_bones.rs"] mod ovr_bones;
#[path="$root/bridge/crates/cardboard-bridge/src/hand_depth.rs"] mod hand_depth;
#[path="$root/bridge/crates/cardboard-bridge/src/hand_orientation.rs"] mod hand_orientation;
#[path="$root/bridge/crates/cardboard-bridge/src/hand_slots.rs"] mod hand_slots;
EOF_RUST

rustc --edition=2021 --test "$tmp/tests.rs" \
    -L "$tmp/shim" \
    --extern serde="$tmp/shim/libserde.rlib" \
    --extern serde_json="$tmp/shim/libserde_json.rlib" \
    --extern bridge_core="$tmp/shim/libbridge_core.rlib" \
    -o "$tmp/tests"
"$tmp/tests"

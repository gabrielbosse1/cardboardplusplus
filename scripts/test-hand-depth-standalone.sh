#!/usr/bin/env bash
# Compile the real depth, slot and bone modules without Cargo dependencies.
# This checks geometry/wire logic only, NOT the bridge network or sidecar.
# The one bone test needing the real input evaluator is deliberately skipped.
# Requires rustc; creates only a temporary directory, removed on exit.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/tests.rs" <<EOF_RUST
#![allow(dead_code)]
mod net { pub mod mediapipe {
 #[derive(Debug, Clone, Copy, Default)] pub struct Landmark { pub x:f32, pub y:f32, pub z:f32 }
 #[derive(Debug, Clone)] pub struct DetectedHand { pub landmarks:[Landmark;21], pub world_landmarks:[Landmark;21], pub handedness:String, pub score:f32 }
} }
// Only needed to compile an unrelated test; that test is skipped below.
mod input_eval { use crate::net::mediapipe::Landmark; pub struct Observation { pub sources:[f32;9] } impl Observation { pub fn from_landmarks(_: &[Landmark;21])->Option<Self> { Some(Self{sources:[0.;9]}) } } }
#[path="$root/bridge/crates/cardboard-bridge/src/ovr_bones.rs"] mod ovr_bones;
#[path="$root/bridge/crates/cardboard-bridge/src/hand_depth.rs"] mod hand_depth;
#[path="$root/bridge/crates/cardboard-bridge/src/hand_slots.rs"] mod hand_slots;
EOF_RUST
rustc --edition=2021 --test "$tmp/tests.rs" -o "$tmp/tests"
"$tmp/tests" --skip curls_are_mirror_symmetric_bounded_and_monotonic

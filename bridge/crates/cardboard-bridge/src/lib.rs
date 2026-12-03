//! Bridge service library: shared app state (`app`), UDP/TCP plane (`net`),
//! and the camera hand skeleton painter (`hand_overlay`).
pub mod app;
pub mod audio;
pub mod net;
pub mod network_health;
pub mod core;
pub mod gestures;
pub mod hand_overlay;
pub mod hand_slots;
pub mod ovr_bones;

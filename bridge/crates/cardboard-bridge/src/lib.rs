//! Bridge service library: shared app state (`app`), UDP/TCP plane (`net`),
//! the audio subsystem (`audio`), the continuous network monitor, the shared
//! bandwidth allocator, persistent audio settings, popup alerts, and the
//! camera hand skeleton painter (`hand_overlay`).
pub mod alerts;
pub mod app;
pub mod audio;
pub mod audio_settings;
pub mod bandwidth;
pub mod controller_calibration;
pub mod core;
pub mod gamepad;
pub mod gestures;
pub mod input_eval;
pub mod hand_overlay;
pub mod hand_depth;
pub mod hand_geometry;
pub mod hand_orientation;
pub mod hand_slots;
pub mod hand_synth;
pub mod net;
pub mod net_monitor;
pub mod ovr_bones;
pub mod ui_model;

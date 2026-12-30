//! Shared, zero-GTK display and input management library for Depot.
//!
//! Keeps canonical intent in `~/.config/lamproom/hardware.toml`, compiles
//! git-clean compositor drop-ins under `$XDG_STATE_HOME/lamproom/compositor/`,
//! and guards live display changes with an out-of-process 15-second rollback
//! watchdog (`guard`).

pub mod backend;
pub mod guard;
pub mod input_probe;
pub mod model;
pub mod niri;
pub mod profile;
pub mod roadbed;
pub mod status;
pub mod sway;
pub mod watch;

pub use backend::{BackendKind, Capabilities, CompositorBackend, ConfigConflict, detect_backend};
pub use model::{
    AccelProfile, ClickMethod, DisplayProfile, DisplaysConfig, FocusConfig, HardwareConfig,
    InputConfig, KeyboardConfig, OutputRule, PointerConfig, TouchpadConfig, TrackLayout, VrrMode,
};
pub use status::HwBarStatus;

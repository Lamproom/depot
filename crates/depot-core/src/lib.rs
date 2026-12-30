//! Shared non-GTK primitives for `depot` (`lamproom`) and `depot-session`
//! (`lamproom-session`).

pub mod defaults;
pub mod portal;
pub mod prefs;
pub mod proc;
pub mod session;
pub mod text;
pub mod toolkits;
#[cfg(target_os = "linux")]
pub mod watch;
pub mod zones;

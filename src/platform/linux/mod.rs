//! Linux (X11 / Wayland) side of the platform API. Every public function has a
//! namesake in `platform::macos`; most are explicit no-ops because the feature
//! is macOS-only (Dock, native tabs, menu bar, Secure Keyboard Entry).

mod activation;
mod activation_wire;
mod app;
mod dialog;
mod input;
mod menu;
mod native_clipboard;
mod notifications;
mod tabs;
mod window;
pub(crate) mod native;

pub use self::{activation::*, app::*, dialog::*, input::*, menu::*, native_clipboard::*, notifications::*, tabs::*, window::*};

mod filesystem;
pub use filesystem::exchange_directories;

mod power;
pub use power::cpu_power_setting;

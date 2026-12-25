//! OS integration that does not depend on window or terminal state:
//! detached child processes, notifications, URL / file opening, clipboard.

pub(crate) mod activation;
pub(crate) mod clipboard;
pub(crate) mod exit_signals;
pub(crate) mod gui;
pub(crate) mod input;
pub(crate) mod process;
mod types;
#[cfg(any(not(target_os = "macos"), test))]
pub(crate) mod zenity;

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
use macos as imp;

#[cfg(not(target_os = "macos"))]
pub(crate) mod linux;
#[cfg(not(target_os = "macos"))]
use linux as imp;

// The cross-platform API, listed by name (never `imp::*`): a function missing
// on one platform fails that platform's build instead of silently vanishing.
pub(crate) use activation::{
    ActivationServer, start_activation, reuse_window,
    NotificationRouter, start_notification_router, notify_pane, random_token,
};
pub(crate) use imp::{
    startup_is_notification,

    capture_startup_activation, activate_app, add_tabbed_window, alert, alert_choice, apply_window_config, beep, caps_lock,
    cleanup_window, clipboard_string, clipboard_write_string, init_clipboard, primary_string, primary_write_string, close_progress_dialog,
    confirm_if_available, cpu_power_setting, install_menu,
    register_reopen_handler, release_free_memory, select_native_tab, set_dock_icon, set_option_as_alt,
    set_secure_input, set_secure_input_menu_state, set_tabbing_allowed, set_terminate_exit_code,
    show_progress_dialog, system_dark,
};
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub(crate) use imp::{init_notifications, shutdown_notifications, consume_notification_reopen};
// Only called from macOS-gated code (see the cfg inventory in
// docs/plans/2026-11-01-layered-layout.md); the Linux twin keeps the API symmetric.
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub(crate) use imp::set_window_represented_filename;
pub(crate) use types::{ColorSpace, EventSink, MenuCommand, OptionAsAlt, PlatformEvent, WindowBorderStyle, WindowLook};
// Only the macOS backend delivers events from OS callbacks through a slot.
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub(crate) use types::SinkSlot;

#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub(crate) use imp::exchange_directories;

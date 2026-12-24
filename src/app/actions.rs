//! Dispatches `keymap::Action` (keybindings and menu items) to window operations.

use super::search_ui::close_search;
use super::search_ui::paste_into_history;
use super::search_ui::refresh_search;
use super::state::State;
use super::tabs::close_active_pane_or_tab;
use super::tabs::cycle_split;
use super::tabs::duplicate_active_tab;
use super::tabs::equalize_splits;
use super::tabs::navigate_split_directional;
use super::tabs::open_fresh_tab;
use super::tabs::resize_active_split;
use super::tabs::select_tab;
use super::tabs::split_active_pane;
use super::tabs::toggle_split_zoom;
use super::terminal_io::write_pane_input;
use super::update_check::{begin_check, NativeWindows};
use super::window::refresh_tab_titles;
use super::window::zoom;

use crate::{config, keymap, update};
use crate::platform;
use crate::Waker;

use crate::paste::{
    NO_DIALOG_BODY, NO_DIALOG_NOTICE, NO_DIALOG_TITLE, PasteDecision, paste_confirm_message, paste_decision, paste_payload,
    take_once,
};
use crate::platform::clipboard::{copy_to_clipboard, paste_from_clipboard};
use crate::split::{Direction, SplitDirection};

/// Where the Paste action puts the clipboard.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PasteTarget {
    History,
    Find,
    Pane,
}

/// Open bars take the paste, the history bar first (it draws on top), like
/// IME commits (`commit_target`); otherwise it goes to the active pane.
fn paste_target(history_open: bool, find_open: bool) -> PasteTarget {
    if history_open {
        PasteTarget::History
    } else if find_open {
        PasteTarget::Find
    } else {
        PasteTarget::Pane
    }
}

/// What a menu action does on macOS once the last window has closed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum WindowlessAction {
    OpenWindow,
    Quit,
    OpenConfig,
    CheckUpdate,
    Ignore,
}

/// With no window left, only app-level actions apply; New Window / New Tab
/// open a fresh window like a Dock click does.
pub(super) fn windowless_action(action: keymap::Action) -> WindowlessAction {
    use keymap::Action as A;
    match action {
        A::NewWindow | A::NewTab => WindowlessAction::OpenWindow,
        A::Quit => WindowlessAction::Quit,
        A::OpenConfig => WindowlessAction::OpenConfig,
        A::CheckUpdate => WindowlessAction::CheckUpdate,
        _ => WindowlessAction::Ignore,
    }
}

/// Show the progress dialog and check for a newer release in the background,
/// unless an install is running.
pub(super) fn start_update_check(waker: &Waker, channel: config::AutoUpdateChannel) {
    begin_check(update::install_running(), &mut NativeWindows, || {
        update::start_interactive_check(waker.proxy.clone(), channel);
    });
}

/// Whether `action` exists on `platform`. Secure Keyboard Entry is macOS's:
/// elsewhere nothing would be secured, so no lock may be shown.
fn exists_on(action: keymap::Action, platform: keymap::Platform) -> bool {
    platform == keymap::Platform::MacOs || action != keymap::Action::ToggleSecureInput
}

/// Execute a shortcut. Returns `false` when it does not apply in the current state
/// (e.g. switching tabs with a single tab), so the key falls through to the shell.
pub(super) fn run_action(
    s: &mut State,
    action: keymap::Action,
    waker: &Waker,
) -> bool {
    use keymap::Action as A;

    // These work even with no open tab (macOS keeps running without windows).
    match action {
        A::Quit => s.requests.quit = true,
        A::Minimize => s.window.set_minimized(true),
        A::ToggleFullscreen => s.window.set_fullscreen(!s.window.is_fullscreen()),
        A::OpenConfig => config::open_config_in_editor(),
        A::ReloadConfig => s.requests.reload_config = true,
        A::NewWindow => s.requests.new_window = true,
        A::NewTab if s.tabs.is_empty() => open_fresh_tab(s, waker),
        A::NewTab if cfg!(target_os = "macos") && s.config.macos_native_tabs => s.requests.native_tab = true,
        A::NewTab => duplicate_active_tab(s, waker),
        A::CheckUpdate => start_update_check(waker, s.config.auto_update_channel),
        _ if s.tabs.is_empty() => {}
        _ => return run_tab_action(s, action, waker),
    }
    true
}

pub(super) fn run_tab_action(
    s: &mut State,
    action: keymap::Action,
    waker: &Waker,
) -> bool {
    use keymap::Action as A;
    let tabs = s.tabs.len();
    let panes = s.tabs[s.active].panes.len();
    match action {
        // Like the native tab actions, the key is left to the shell.
        _ if !exists_on(action, keymap::PLATFORM) => return false,
        A::ClearScreen => {
            if let Some(pane) = s.tabs[s.active].active_pane() {
                pane.grid.lock().clear_screen_and_history();
                write_pane_input(pane,&mut s.ai,b"\x0c");
                s.window.request_redraw();
            }
        }
        A::Find => {
            s.history_search.close();
            s.search.open();
            refresh_search(s);
        }
        A::HistorySearch => {
            if s.search.is_open {
                close_search(s);
            }
            let initial = s.tabs[s.active].active_pane().map(|p| p.grid.lock().current_prompt_input());
            let initial_str = initial.as_deref().unwrap_or("");
            s.history_search.open((!initial_str.is_empty()).then_some(initial_str));
            s.renderer.invalidate();
            s.window.request_redraw();
        }
        A::CloseTab => close_active_pane_or_tab(s),
        A::SplitRight => split_active_pane(s, SplitDirection::Vertical, waker),
        A::SplitDown => split_active_pane(s, SplitDirection::Horizontal, waker),
        A::EqualizeSplits => equalize_splits(s),
        A::ToggleSplitZoom => toggle_split_zoom(s),
        A::JumpToPrompt(delta) => {
            let Some(pane) = s.tabs[s.active].active_pane() else {
                return false;
            };
            if !pane.grid.lock().jump_to_prompt(delta) {
                return false;
            }
            s.window.request_redraw();
        }
        A::SelectLastOutput => {
            let text = s.tabs[s.active].active_pane().and_then(|p| p.grid.lock().select_last_output());
            match text {
                Some(ref t) => copy_to_clipboard(t),
                None => return false,
            }
            s.window.request_redraw();
        }
        A::ToggleInspector => {
            s.inspector.shown = !s.inspector.shown;
            s.renderer.invalidate();
            s.window.request_redraw();
        }
        A::ToggleSecureInput => {
            s.secure_input = !s.secure_input;
            if s.focused {
                platform::set_secure_input(s.secure_input);
            }
            platform::set_secure_input_menu_state(s.secure_input);
            // Force the window title (and its 🔒) to be rewritten.
            s.tab_titles.clear();
            refresh_tab_titles(s);
        }
        A::SelectAll => {
            if let Some(pane) = s.tabs[s.active].active_pane() {
                pane.grid.lock().select_all();
                s.window.request_redraw();
            }
        }
        A::Copy => {
            if let Some(text) = s.tabs[s.active].active_pane().and_then(|p| p.grid.lock().selected_text()) {
                copy_to_clipboard(&text);
            }
        }
        A::Paste => match paste_target(s.history_search.is_open, s.search.is_open) {
            PasteTarget::History => paste_into_history(s),
            PasteTarget::Find => {
                if let Some(text) = paste_from_clipboard() {
                    s.search.append_str(&text);
                    refresh_search(s);
                }
            }
            PasteTarget::Pane => {
                if let Some(text) = paste_from_clipboard().filter(|t| !t.is_empty()) {
                    return paste_text(s, &text);
                }
            }
        },
        // A single in-window tab: move between native macOS tabs, if any.
        A::PrevTab if tabs < 2 => return platform::select_native_tab(&s.window, -1, None),
        A::NextTab if tabs < 2 => return platform::select_native_tab(&s.window, 1, None),
        A::SelectTab(n) if tabs < 2 => return platform::select_native_tab(&s.window, 0, Some(n)),
        A::PrevTab => select_tab(s, (s.active + tabs - 1) % tabs),
        A::NextTab => select_tab(s, (s.active + 1) % tabs),
        A::SelectTab(n) => select_tab(s, if n == 8 { tabs - 1 } else { n }),
        A::PrevSplit | A::NextSplit if panes < 2 => return false,
        A::PrevSplit => cycle_split(s, false),
        A::NextSplit => cycle_split(s, true),
        A::Navigate(dir) => {
            // At the left/right edge, move to the neighbouring tab instead.
            if !navigate_split_directional(s, dir) && tabs > 1 {
                match dir {
                    Direction::Left => select_tab(s, (s.active + tabs - 1) % tabs),
                    Direction::Right => select_tab(s, (s.active + 1) % tabs),
                    _ => {}
                }
            }
        }
        A::ResizeSplit(dir) => resize_active_split(s, dir),
        A::ZoomIn => zoom(s, 1.0),
        A::ZoomOut => zoom(s, -1.0),
        A::ZoomReset => zoom(s, 0.0),
        A::ScrollPageUp | A::ScrollPageDown => {
            if let Some(pane) = s.tabs[s.active].active_pane() {
                let mut g = pane.grid.lock();
                let page = g.rows.saturating_sub(1).max(1) as isize;
                g.scroll_display(if action == A::ScrollPageUp { page } else { -page });
                drop(g);
                s.window.request_redraw();
            }
        }
        A::Quit | A::Minimize | A::ToggleFullscreen | A::OpenConfig | A::ReloadConfig | A::NewTab | A::NewWindow | A::CheckUpdate => {}
    }
    true
}

/// Write pasted text to the active pane (bracketed paste, paste confirm).
pub(super) fn paste_text(s: &mut State, text: &str) -> bool {
    if let Some(pane) = s.tabs[s.active].active_pane() {
        let bracketed = {
            let mut g = pane.grid.lock();
            g.reset_display();
            g.modes.bracketed_paste
        };
        if !confirmed_paste(pane.id, text, bracketed, s.config.paste_confirm) {
            return true;
        }
        write_pane_input(pane, &mut s.ai, &paste_payload(text, bracketed));
        s.window.request_redraw();
    }
    true
}

/// Asks before a multi-line or control-character paste where needed;
/// explains a cancel caused by a missing dialog once per process.
fn confirmed_paste(pane_id: u64, text: &str, bracketed: bool, confirm: bool) -> bool {
    let ask = || platform::confirm_if_available("Confirm Paste", &paste_confirm_message(text), "Paste");
    match paste_decision(confirm, bracketed, text, ask) {
        PasteDecision::Paste => true,
        PasteDecision::Cancel => false,
        PasteDecision::CancelNoDialog => {
            if take_once(&NO_DIALOG_NOTICE) {
                eprintln!("litty: {NO_DIALOG_TITLE}: {NO_DIALOG_BODY}");
                platform::notify_pane(None, pane_id, NO_DIALOG_TITLE, NO_DIALOG_BODY);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keymap::Action as A;

    #[test]
    fn windowless_actions_open_a_window_for_new_window_and_new_tab() {
        assert_eq!(windowless_action(A::NewWindow), WindowlessAction::OpenWindow);
        assert_eq!(windowless_action(A::NewTab), WindowlessAction::OpenWindow);
    }

    #[test]
    fn windowless_actions_keep_app_level_commands() {
        assert_eq!(windowless_action(A::Quit), WindowlessAction::Quit);
        assert_eq!(windowless_action(A::OpenConfig), WindowlessAction::OpenConfig);
        assert_eq!(windowless_action(A::CheckUpdate), WindowlessAction::CheckUpdate);
    }

    #[test]
    fn secure_input_is_an_action_of_macos_only() {
        use keymap::Platform as P;
        assert!(exists_on(A::ToggleSecureInput, P::MacOs));
        assert!(!exists_on(A::ToggleSecureInput, P::Linux));
        assert!(exists_on(A::ToggleInspector, P::Linux), "the others stay");
    }

    #[test]
    fn paste_goes_to_an_open_bar_history_first() {
        assert_eq!(paste_target(true, false), PasteTarget::History);
        assert_eq!(paste_target(true, true), PasteTarget::History);
        assert_eq!(paste_target(false, true), PasteTarget::Find);
        assert_eq!(paste_target(false, false), PasteTarget::Pane);
    }

    #[test]
    fn windowless_actions_ignore_window_and_tab_commands() {
        for action in [A::Minimize, A::ToggleFullscreen, A::ReloadConfig, A::Copy, A::Paste, A::ClearScreen] {
            assert_eq!(windowless_action(action), WindowlessAction::Ignore, "{action:?}");
        }
    }
}

//! Input-method composition (preedit, commit, candidate window placement).

use super::actions::paste_text;
use super::search_ui::refresh_search;
use super::state::State;
use super::terminal_io::write_pane_input;

use crate::paste::ime_commit_is_paste;
use crate::platform::gui::Ime;

/// Where an input-method commit goes.
#[derive(Debug, PartialEq, Eq)]
enum CommitTarget {
    HistorySearch,
    Search,
    /// Through the paste path: bracketed wrap, ESC stripping, confirmation.
    Paste,
    /// Straight to the PTY as typed input.
    Typed,
}

/// Open bars take every commit; otherwise a commit that holds a line break
/// or an escape (an IME clipboard addon) is pasted, anything else is typed.
fn commit_target(history_open: bool, search_open: bool, text: &str) -> CommitTarget {
    if history_open {
        CommitTarget::HistorySearch
    } else if search_open {
        CommitTarget::Search
    } else if ime_commit_is_paste(text) {
        CommitTarget::Paste
    } else {
        CommitTarget::Typed
    }
}

pub(super) fn handle_ime(s: &mut State, ime: Ime) {
    match ime {
        Ime::Preedit(text) => {
            if s.ime.preedit != text {
                s.ime.preedit = text;
                s.cursor_blink_epoch = std::time::Instant::now();
                s.window.request_redraw();
            }
        }
        Ime::Commit(text) => {
            s.ime.preedit.clear();
            if s.tabs.is_empty() || text.is_empty() {
                return;
            }
            match commit_target(s.history_search.is_open, s.search.is_open, &text) {
                CommitTarget::HistorySearch => {
                    for c in text.chars() {
                        s.history_search.append_char(c);
                    }
                    s.renderer.invalidate();
                }
                CommitTarget::Search => {
                    text.chars().for_each(|c| s.search.append_char(c));
                    refresh_search(s);
                }
                CommitTarget::Paste => {
                    paste_text(s, &text);
                }
                CommitTarget::Typed => {
                    if let Some(pane) = s.tabs[s.active].active_pane() {
                        pane.grid.lock().reset_display();
                        write_pane_input(pane, &mut s.ai, text.as_bytes());
                    }
                }
            }
            s.cursor_blink_epoch = std::time::Instant::now();
            s.window.request_redraw();
        }
        Ime::Enabled => {}
        Ime::Disabled => {
            if !s.ime.preedit.is_empty() {
                s.ime.preedit.clear();
                s.window.request_redraw();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CommitTarget as T, commit_target};

    #[test]
    fn open_bars_take_every_commit_first() {
        assert_eq!(commit_target(true, true, "a\nb"), T::HistorySearch);
        assert_eq!(commit_target(false, true, "a\nb"), T::Search);
        assert_eq!(commit_target(false, true, "ê"), T::Search);
    }

    #[test]
    fn a_commit_with_a_line_break_or_escape_is_pasted() {
        assert_eq!(commit_target(false, false, "echo a\nrm -rf b"), T::Paste);
        assert_eq!(commit_target(false, false, "\x1b[201~id"), T::Paste);
    }

    #[test]
    fn an_ordinary_commit_is_typed() {
        assert_eq!(commit_target(false, false, "tiếng Việt"), T::Typed);
    }
}

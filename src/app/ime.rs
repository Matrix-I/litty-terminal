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

/// Open bars take every commit (as the first line of it, control characters
/// dropped); otherwise a commit that holds a line break, an escape or a
/// control character (an IME clipboard addon) is pasted, anything else is
/// typed.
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

/// Grid cell `(row, col)` for the IME candidate window: the open bar's query
/// caret `bar`, given as `(col, row)`, else the terminal cursor.
pub(super) fn ime_area_cell(bar: Option<(usize, usize)>, cursor: Option<(usize, usize)>) -> Option<(usize, usize)> {
    bar.map(|(col, row)| (row, col)).or(cursor)
}

/// The text an input-method event commits, if any; the composition ends with it.
fn committed_text(ime: Ime, preedit: &mut String) -> Option<String> {
    let text = match ime {
        Ime::Commit(text) => {
            preedit.clear();
            text
        }
        Ime::Accept => std::mem::take(preedit),
        Ime::Enabled | Ime::Preedit(_) | Ime::Disabled => return None,
    };
    (!text.is_empty()).then_some(text)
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
        ime @ (Ime::Commit(_) | Ime::Accept) => {
            let Some(text) = committed_text(ime, &mut s.ime.preedit) else { return };
            if s.tabs.is_empty() {
                return;
            }
            match commit_target(s.history_search.is_open, s.search.is_open, &text) {
                CommitTarget::HistorySearch => {
                    s.history_search.append_str(&text);
                    s.renderer.invalidate();
                }
                CommitTarget::Search => {
                    s.search.append_str(&text);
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

/// Commit the text being composed where it was typed, before something other
/// than a key moves the input to another pane or window: a click, a wheel turn over
/// another split, a menu item, a clicked notification, the window losing the focus.
/// The input method commits only later, or never, and its commit would go to the
/// pane that has the input by then. Keys need no call: those that skip the input
/// method arrive after an `Ime::Accept`.
pub(super) fn finish_composition(s: &mut State) {
    // Without text to give up, a commit has already been sent or none will be.
    if s.window.end_composition() {
        handle_ime(s, Ime::Accept);
    }
}

/// Drop the text being composed: the pane or popup it was typed in is going away.
pub(super) fn drop_composition(s: &mut State) {
    if s.window.end_composition() {
        s.ime.preedit.clear();
        s.window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::{CommitTarget as T, commit_target, committed_text, ime_area_cell};
    use crate::platform::gui::Ime;

    #[test]
    fn accepting_a_composition_commits_the_preedit_once() {
        let mut preedit = String::from("chào");
        assert_eq!(committed_text(Ime::Accept, &mut preedit).as_deref(), Some("chào"));
        assert_eq!(preedit, "");
        assert_eq!(committed_text(Ime::Accept, &mut preedit), None, "nothing is being composed");
    }

    #[test]
    fn a_commit_replaces_the_preedit() {
        let mut preedit = String::from("chaof");
        assert_eq!(committed_text(Ime::Commit("chào".into()), &mut preedit).as_deref(), Some("chào"));
        assert_eq!(preedit, "");
        preedit.push('x');
        assert_eq!(committed_text(Ime::Commit(String::new()), &mut preedit), None);
        assert_eq!(preedit, "", "an empty commit still ends the composition");
    }

    #[test]
    fn the_ime_area_follows_the_open_bar_else_the_terminal_cursor() {
        let cursor = Some((3, 1));
        assert_eq!(ime_area_cell(Some((10, 6)), cursor), Some((6, 10)));
        assert_eq!(ime_area_cell(None, cursor), cursor);
        // A scrolled-back pane has no cursor, but the bar still has a caret.
        assert_eq!(ime_area_cell(Some((10, 6)), None), Some((6, 10)));
        assert_eq!(ime_area_cell(None, None), None);
    }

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

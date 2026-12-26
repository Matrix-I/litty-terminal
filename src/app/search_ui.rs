//! Find box and history search popup key handling.

use crate::terminal::grid::Grid;
use super::history_ui::{HistorySearch, typed_text};
use super::state::State;
use super::terminal_io::write_pane_input;

use crate::ai;
use crate::keymap;
use crate::terminal::search::LiveRefresh;

use crate::input::{Key, NamedKey};

use crate::paste::history_insert_payload;
use crate::platform::clipboard::paste_from_clipboard;

/// Paste the clipboard's first line into the history query.
pub(super) fn paste_into_history(s: &mut State) {
    if let Some(text) = paste_from_clipboard() {
        s.history_search.append_str(&text);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}

/// What the history bar does with a key (pure decision; see `handle_history_search_key`).
#[derive(Debug, PartialEq)]
enum HistoryCmd {
    Close,
    /// Enter runs the selected command, Tab leaves it for editing.
    Accept { run: bool },
    Delete,
    Next,
    Prev,
    PageDown,
    PageUp,
    First,
    Last,
    Backspace,
    ToggleSort,
    ClearQuery,
    /// Text for the query (`HistorySearch::type_key`).
    Type,
    /// The bar has no use for the key: only its effective shortcut runs, and
    /// nothing reaches the shell.
    Shortcut,
    /// A chord that is not the bar's (e.g. `Alt+X`, `Cmd+X`): `history_chord` decides.
    Pass,
}

/// Outcome of a key while the history bar is open.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum HistoryKey {
    /// The bar handled the key.
    Consumed,
    /// Run only the key's effective shortcut, never send it to the shell.
    Shortcut,
    /// Normal key handling, for a chord with a `text:` binding.
    Pass,
}

fn history_bar_command(key: &Key, m: keymap::Mods) -> HistoryCmd {
    // Named keys with Ctrl/Alt/Super held are shortcuts (e.g. Ctrl+Tab), not bar keys.
    let bare = !m.ctrl && !m.alt && !m.sup;
    match key {
        Key::Named(NamedKey::Escape) => HistoryCmd::Close,
        Key::Named(NamedKey::Enter) if bare => HistoryCmd::Accept { run: true },
        Key::Named(NamedKey::Tab) if bare => HistoryCmd::Accept { run: false },
        Key::Named(NamedKey::Delete) if bare => HistoryCmd::Delete,
        Key::Named(NamedKey::ArrowDown) if bare => HistoryCmd::Next,
        Key::Named(NamedKey::ArrowUp) if bare => HistoryCmd::Prev,
        Key::Named(NamedKey::PageDown) if bare => HistoryCmd::PageDown,
        Key::Named(NamedKey::PageUp) if bare => HistoryCmd::PageUp,
        Key::Named(NamedKey::Home) if bare => HistoryCmd::First,
        Key::Named(NamedKey::End) if bare => HistoryCmd::Last,
        Key::Named(NamedKey::Backspace) => HistoryCmd::Backspace,
        Key::Character(ch) if m.ctrl => match ch.as_str() {
            // fzf bindings: Ctrl+R toggles relevance/recency sorting, Ctrl+D deletes.
            "r" | "R" => HistoryCmd::ToggleSort,
            "d" => HistoryCmd::Delete,
            "n" | "j" => HistoryCmd::Next,
            "p" | "k" => HistoryCmd::Prev,
            "c" | "g" => HistoryCmd::Close,
            "u" | "w" => HistoryCmd::ClearQuery,
            // No Ctrl chord reaches the shell; unmapped ones run their shortcut.
            _ => HistoryCmd::Shortcut,
        },
        Key::Character(ch) if m.alt && ch.eq_ignore_ascii_case("s") => HistoryCmd::ToggleSort,
        _ if typed_text(key, m).is_some() => HistoryCmd::Type,
        Key::Character(_) => HistoryCmd::Pass,
        _ => HistoryCmd::Shortcut,
    }
}

/// What the bar does with a chord it has no key of its own for (`HistoryCmd::Pass`).
/// Such a chord never reaches the shell unbound: only a bound one does anything.
fn history_chord(platform: keymap::Platform, keybinds: &[(keymap::Trigger, keymap::Binding)], unshifted: &Key, logical: &Key, m: keymap::Mods) -> HistoryKey {
    if matches!(keymap::user_binding(keybinds, unshifted, logical, m), Some(keymap::Binding::Text(_))) {
        // The user asked for these bytes; normal handling writes them.
        HistoryKey::Pass
    } else if keymap::history_bar_action(platform, keybinds, unshifted, logical, m).is_some() {
        HistoryKey::Shortcut
    } else {
        HistoryKey::Consumed
    }
}

/// The keys that put a history entry on the input line and, with `run`, run it.
/// A `yo` line that Litty would take over is never run from here: only an Enter
/// the user presses is intercepted, and the shell would take the question for a
/// command.
pub(super) fn history_payload(cmd: &str, run: bool, trigger: &str, g: &Grid) -> Vec<u8> {
    let held = g.shell_prompt_ready() && g.ai.available && ai::query(cmd, trigger).is_some();
    history_insert_payload(cmd, run && !held, g.modes.bracketed_paste)
}

/// Keys while the history search popup is open (paste is handled by the caller).
/// Keys the popup does not use never reach the shell, apart from a `text:`
/// binding on an `Alt` or `Cmd` chord (`Pass`). `unshifted` matches keybinds.
/// `is_repeat`: the key is held down.
pub(super) fn handle_history_search_key(s: &mut State, unshifted: &Key, key: &Key, m: keymap::Mods, is_repeat: bool) -> HistoryKey {
    let visible_rows = s.renderer.history_popup_geometry(&s.history_search.view(), s.bands()).map_or(10, |g| g.4);
    let hs = &mut s.history_search;
    match history_bar_command(key, m) {
        HistoryCmd::Accept { run } => {
            if let (Some(cmd), Some(tab)) = (hs.accept(), s.tabs.get(s.active))
                && let Some(pane) = tab.active_pane() {
                    let payload = history_payload(&cmd, run, s.config.ai.trigger(), &pane.grid.lock());
                    write_pane_input(pane,&mut s.ai,&payload);
                }
        }
        HistoryCmd::Pass => return history_chord(keymap::PLATFORM, &s.config.keybinds, unshifted, key, m),
        HistoryCmd::Shortcut => return HistoryKey::Shortcut,
        cmd => run_in_history_bar(hs, cmd, key, m, is_repeat, visible_rows),
    }
    s.renderer.invalidate();
    s.window.request_redraw();
    HistoryKey::Consumed
}

/// Run a command that only changes the bar; the others are the caller's.
fn run_in_history_bar(hs: &mut HistorySearch, cmd: HistoryCmd, key: &Key, m: keymap::Mods, is_repeat: bool, visible_rows: usize) {
    // The notice may be about an entry deleted earlier: another deletion keeps it.
    if cmd != HistoryCmd::Delete { hs.dismiss_notice(); }
    match cmd {
        HistoryCmd::Close => hs.close(),
        HistoryCmd::Delete if is_repeat => {
            hs.delete_selected_while_held();
        }
        HistoryCmd::Delete => {
            hs.delete_selected();
        }
        HistoryCmd::Next => hs.select_next(visible_rows),
        HistoryCmd::Prev => hs.select_prev(),
        HistoryCmd::PageDown => hs.page_down(visible_rows),
        HistoryCmd::PageUp => hs.page_up(visible_rows),
        HistoryCmd::First => hs.select_first(),
        HistoryCmd::Last => hs.select_last(visible_rows),
        HistoryCmd::Backspace => hs.backspace(),
        HistoryCmd::ToggleSort => hs.toggle_sort(),
        HistoryCmd::ClearQuery => hs.clear_query(),
        HistoryCmd::Type => hs.type_key(key, m),
        HistoryCmd::Accept { .. } | HistoryCmd::Pass | HistoryCmd::Shortcut => {}
    }
}

/// What the find box does with a key (pure decision; see `handle_search_key`).
#[derive(Debug, PartialEq)]
enum FindCmd<'a> {
    Close,
    Step { up: bool },
    ClearQuery,
    Backspace,
    Append(&'a str),
    ToggleRegex,
}

/// `None`: the box does not consume the key, so only its effective shortcut
/// runs (nothing reaches the shell).
fn find_box_command(key: &Key, m: keymap::Mods) -> Option<FindCmd<'_>> {
    let bare = !m.ctrl && !m.alt && !m.sup;
    let plain_ctrl = m.ctrl && !m.shift && !m.alt && !m.sup;
    Some(match key {
        Key::Named(NamedKey::Escape) => FindCmd::Close,
        // Enter searches upwards (older output), Shift+Enter downwards.
        Key::Named(NamedKey::Enter) if bare => FindCmd::Step { up: !m.shift },
        Key::Named(NamedKey::ArrowUp) if bare => FindCmd::Step { up: true },
        Key::Named(NamedKey::ArrowDown) if bare => FindCmd::Step { up: false },
        Key::Named(NamedKey::Backspace) if m.ctrl || m.alt || m.sup => FindCmd::ClearQuery,
        Key::Named(NamedKey::Backspace) => FindCmd::Backspace,
        Key::Named(NamedKey::Space) if !m.ctrl && !m.sup => FindCmd::Append(" "),
        // Cmd+G / Cmd+Shift+G (Super on Linux): find next / previous.
        Key::Character(ch) if m.sup && !m.ctrl && !m.alt && ch.eq_ignore_ascii_case("g") => FindCmd::Step { up: !m.shift },
        Key::Character(ch) if plain_ctrl || (m.alt && !m.ctrl && !m.sup && ch.eq_ignore_ascii_case("r")) => {
            match ch.to_lowercase().as_str() {
                "r" => FindCmd::ToggleRegex,
                "u" | "w" => FindCmd::ClearQuery,
                "c" | "g" => FindCmd::Close,
                "p" => FindCmd::Step { up: true },
                "n" => FindCmd::Step { up: false },
                _ => return None,
            }
        }
        // An Alt chord the box has no key for is a shortcut's, as in the history
        // bar. Option that composed the character has already been spent.
        Key::Character(ch) if bare => FindCmd::Append(ch),
        Key::Character(_) => return None,
        _ => return None,
    })
}

/// Keys while the find box is open; paste chords are handled by the caller.
/// Returns `false` for keys it does not consume (e.g. `Cmd+1`), which go through
/// shortcut handling.
pub(super) fn handle_search_key(s: &mut State, key: &Key, m: keymap::Mods) -> bool {
    let Some(cmd) = find_box_command(key, m) else { return false };
    match cmd {
        FindCmd::Close => close_search(s),
        FindCmd::Step { up } => search_step(s, up),
        FindCmd::ClearQuery => {
            s.search.clear_query();
            refresh_search(s);
        }
        FindCmd::Backspace => {
            s.search.backspace();
            refresh_search(s);
        }
        FindCmd::Append(text) => {
            text.chars().for_each(|c| s.search.append_char(c));
            refresh_search(s);
        }
        FindCmd::ToggleRegex => {
            s.search.toggle_regex();
            refresh_search(s);
        }
    }
    true
}

/// Re-run the find query on the active pane, moving the matches off a pane that
/// lost focus.
pub(super) fn refresh_search(s: &mut State) {
    rerun_search(s, false);
}

/// Re-run the find query when the searched pane printed more output, at most
/// every `LIVE_REFRESH_INTERVAL`. Returns when to look again while a refresh
/// is held back.
pub(super) fn refresh_search_on_output(s: &mut State, now: std::time::Instant) -> Option<std::time::Instant> {
    let tab = s.tabs.get(s.active)?;
    // `render_active` re-runs the query when focus moves to another pane.
    if !s.search.is_open || s.search.pane_id != Some(tab.active_pane_id) {
        return None;
    }
    let seq = tab.active_pane()?.grid.lock().output_seq;
    match s.search.live_refresh(seq, now) {
        LiveRefresh::Idle => None,
        LiveRefresh::At(at) => Some(at),
        LiveRefresh::Now => {
            rerun_search(s, true);
            None
        }
    }
}

/// `live`: new output arrived, so keep the focused match and the viewport.
fn rerun_search(s: &mut State, live: bool) {
    let Some(tab) = s.tabs.get(s.active) else { return };
    let Some(pane) = tab.active_pane() else { return };
    if let Some(old) = s.search.pane_id.filter(|&id| id != pane.id)
        && let Some(p) = s.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == old) {
            p.grid.lock().clear_search();
        }
    if s.search.pane_id != Some(pane.id) { s.search.snapshot = None; }
    s.search.pane_id = Some(pane.id);
    // Copy the text under the lock, match outside it.
    let (matches, seq, copy, find) = match s.search.compile() {
        Some(re) => {
            let snapshot = s.search.snapshot.take();
            let (text, seq, copy) = {
                let grid = pane.grid.lock();
                // Time the copy under the lock: it paces the live refresh.
                let copy_start = std::time::Instant::now();
                let text = match snapshot { Some(snapshot) => grid.search_text_reusing(snapshot), None => grid.search_text() };
                (text, grid.output_seq, copy_start.elapsed())
            };
            let find_start = std::time::Instant::now();
            let matches = text.find(&re);
            let find = find_start.elapsed();
            s.search.keep_snapshot(text);
            (matches, seq, copy, find)
        }
        None => (Vec::new(), pane.grid.lock().output_seq, std::time::Duration::ZERO, std::time::Duration::ZERO),
    };
    {
        let mut g = pane.grid.lock();
        if live {
            g.update_search_matches(matches);
        } else if matches.is_empty() {
            g.clear_search();
        } else {
            g.set_search_matches(matches);
        }
        (s.search.current, s.search.total) = g.search_status();
    }
    s.search.mark_refreshed(seq, std::time::Instant::now(), copy, find);
    s.renderer.invalidate();
    s.window.request_redraw();
}

pub(super) fn search_step(s: &mut State, up: bool) {
    if let Some(tab) = s.tabs.get(s.active)
        && let Some(pane) = tab.active_pane() {
            pane.grid.lock().search_step(up);
            s.window.request_redraw();
        }
}

pub(super) fn close_search(s: &mut State) {
    if let Some(id) = s.search.pane_id
        && let Some(p) = s.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == id) {
            p.grid.lock().clear_search();
        }
    s.search.close();
    s.renderer.invalidate();
    s.window.request_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: keymap::Mods = keymap::Mods { ctrl: false, alt: false, shift: false, sup: false };
    const CTRL: keymap::Mods = keymap::Mods { ctrl: true, ..NONE };
    const CTRL_SHIFT: keymap::Mods = keymap::Mods { ctrl: true, shift: true, ..NONE };
    const ALT: keymap::Mods = keymap::Mods { alt: true, ..NONE };
    const SHIFT: keymap::Mods = keymap::Mods { shift: true, ..NONE };

    fn ch(c: &str) -> Key {
        Key::Character(c.to_string())
    }

    fn named(k: NamedKey) -> Key {
        Key::Named(k)
    }

    #[test]
    fn find_box_leaves_unmapped_ctrl_chords_to_shortcuts() {
        assert_eq!(find_box_command(&ch("2"), CTRL), None);
        assert_eq!(find_box_command(&ch("="), CTRL), None);
        assert_eq!(find_box_command(&named(NamedKey::Tab), CTRL), None);
        for k in [NamedKey::Enter, NamedKey::ArrowUp, NamedKey::ArrowDown] {
            assert_eq!(find_box_command(&named(k), CTRL_SHIFT), None);
        }
    }

    #[test]
    fn find_box_keeps_its_own_keys() {
        assert_eq!(find_box_command(&ch("r"), CTRL), Some(FindCmd::ToggleRegex));
        assert_eq!(find_box_command(&ch("u"), CTRL), Some(FindCmd::ClearQuery));
        assert_eq!(find_box_command(&ch("a"), NONE), Some(FindCmd::Append("a")));
        assert_eq!(find_box_command(&ch("r"), ALT), Some(FindCmd::ToggleRegex));
        assert_eq!(find_box_command(&named(NamedKey::Space), NONE), Some(FindCmd::Append(" ")));
        assert_eq!(find_box_command(&named(NamedKey::Enter), NONE), Some(FindCmd::Step { up: true }));
        assert_eq!(find_box_command(&named(NamedKey::Escape), NONE), Some(FindCmd::Close));
        assert_eq!(find_box_command(&named(NamedKey::Enter), SHIFT), Some(FindCmd::Step { up: false }));
    }

    #[test]
    fn find_box_does_not_type_the_letter_of_an_unmapped_alt_chord() {
        for c in ["x", "X", "1", "."] {
            assert_eq!(find_box_command(&ch(c), ALT), None, "Alt+{c}");
        }
    }

    #[test]
    fn history_bar_leaves_unmapped_chords_to_shortcuts() {
        assert_eq!(history_bar_command(&ch("2"), CTRL), HistoryCmd::Shortcut);
        assert_eq!(history_bar_command(&ch("T"), CTRL_SHIFT), HistoryCmd::Shortcut);
        assert_eq!(history_bar_command(&named(NamedKey::F5), NONE), HistoryCmd::Shortcut);
        assert_eq!(history_bar_command(&named(NamedKey::Enter), CTRL_SHIFT), HistoryCmd::Shortcut);
        assert_eq!(history_bar_command(&named(NamedKey::Tab), CTRL), HistoryCmd::Shortcut);
        assert_eq!(history_bar_command(&named(NamedKey::Tab), CTRL_SHIFT), HistoryCmd::Shortcut);
        for k in [NamedKey::PageUp, NamedKey::PageDown] {
            assert_eq!(history_bar_command(&named(k), CTRL), HistoryCmd::Shortcut);
        }
        for k in [NamedKey::ArrowUp, NamedKey::ArrowDown] {
            assert_eq!(history_bar_command(&named(k), CTRL_SHIFT), HistoryCmd::Shortcut);
        }
        assert_eq!(history_bar_command(&ch("W"), CTRL_SHIFT), HistoryCmd::Shortcut);
    }

    #[test]
    fn history_bar_keeps_its_own_keys() {
        assert_eq!(history_bar_command(&ch("r"), CTRL), HistoryCmd::ToggleSort);
        assert_eq!(history_bar_command(&ch("n"), CTRL), HistoryCmd::Next);
        assert_eq!(history_bar_command(&named(NamedKey::Escape), NONE), HistoryCmd::Close);
        assert_eq!(history_bar_command(&named(NamedKey::Enter), NONE), HistoryCmd::Accept { run: true });
        assert_eq!(history_bar_command(&named(NamedKey::Tab), NONE), HistoryCmd::Accept { run: false });
        assert_eq!(history_bar_command(&ch("a"), NONE), HistoryCmd::Type);
        assert_eq!(history_bar_command(&ch("x"), ALT), HistoryCmd::Pass);
        assert_eq!(history_bar_command(&ch("s"), ALT), HistoryCmd::ToggleSort);
        assert_eq!(history_bar_command(&named(NamedKey::Enter), SHIFT), HistoryCmd::Accept { run: true });
        assert_eq!(history_bar_command(&named(NamedKey::Tab), SHIFT), HistoryCmd::Accept { run: false });
        assert_eq!(history_bar_command(&named(NamedKey::Backspace), CTRL), HistoryCmd::Backspace);
    }

    #[test]
    fn history_bar_consumes_unbound_chords_and_runs_bound_ones() {
        use keymap::Platform::{Linux, MacOs};
        const CMD: keymap::Mods = keymap::Mods { sup: true, ..NONE };
        let bind = |trigger: &str, action: &str| {
            (keymap::parse_trigger(trigger).unwrap(), keymap::parse_binding(action).unwrap())
        };
        let chord = |p, binds: &[_], c: &str, m| history_chord(p, binds, &ch(c), &ch(c), m);
        for p in [MacOs, Linux] {
            assert_eq!(history_bar_command(&ch("x"), ALT), HistoryCmd::Pass);
            assert_eq!(chord(p, &[], "x", ALT), HistoryKey::Consumed, "{p:?} Alt+x");
            assert_eq!(chord(p, &[], "x", CMD), HistoryKey::Consumed, "{p:?} Cmd+x");
            assert_eq!(chord(p, &[], "1", CMD), HistoryKey::Shortcut, "{p:?} Cmd+1");
            assert_eq!(chord(p, &[bind("alt+x", "new_tab")], "x", ALT), HistoryKey::Shortcut, "{p:?}");
            assert_eq!(chord(p, &[bind("cmd+x", "new_tab")], "x", CMD), HistoryKey::Shortcut, "{p:?}");
            // `text:` writes its bytes through normal handling, as it always has.
            assert_eq!(chord(p, &[bind("alt+x", "text:hi")], "x", ALT), HistoryKey::Pass, "{p:?}");
            assert_eq!(chord(p, &[bind("alt+x", "ignore")], "x", ALT), HistoryKey::Consumed, "{p:?}");
            // An unbound built-in would otherwise reach the shell.
            assert_eq!(chord(p, &[bind("cmd+1", "unbind")], "1", CMD), HistoryKey::Consumed, "{p:?}");
            assert_eq!(history_bar_command(&ch("s"), ALT), HistoryCmd::ToggleSort);
        }
        // Alt+1 selects a tab on Linux only.
        assert_eq!(chord(Linux, &[], "1", ALT), HistoryKey::Shortcut);
        assert_eq!(chord(MacOs, &[], "1", ALT), HistoryKey::Consumed);
    }

    #[test]
    fn history_bar_ctrl_shift_r_toggles_sort() {
        assert_eq!(history_bar_command(&ch("R"), CTRL_SHIFT), HistoryCmd::ToggleSort);
    }

    /// A bar over `cmd 0..20` with a pending outcome of an earlier deletion.
    fn bar_with_notice() -> HistorySearch {
        use crate::terminal::history::{DeletionNotice, HistoryStore};
        let mut store = HistoryStore::isolated();
        for i in 0..20 { store.add_session_command(&format!("cmd {i}")); }
        store.report_deletion(Some(DeletionNotice::StillElsewhere));
        let mut hs = HistorySearch::with_store(store);
        hs.is_open = true;
        hs.append_str("cmd");
        hs.poll(5);
        assert!(hs.view().notice.is_some());
        hs
    }

    fn press(hs: &mut HistorySearch, key: &Key, m: keymap::Mods) {
        run_in_history_bar(hs, history_bar_command(key, m), key, m, false, 5);
    }

    #[test]
    fn only_a_first_press_of_the_delete_key_says_that_the_queue_is_full() {
        use super::super::history_ui::{search_with_full_queue, take_alerts_for_test};
        let (mut hs, _pending) = search_with_full_queue();
        let (listed, selected) = (hs.view().match_count(), hs.selected_command().map(str::to_string));
        for (key, m) in [(ch("d"), CTRL), (named(NamedKey::Delete), SHIFT)] {
            assert_eq!(history_bar_command(&key, m), HistoryCmd::Delete);
            run_in_history_bar(&mut hs, HistoryCmd::Delete, &key, m, true, 5);
            assert_eq!(take_alerts_for_test(), Vec::<String>::new(), "{key:?} held");
            run_in_history_bar(&mut hs, HistoryCmd::Delete, &key, m, false, 5);
            assert!(matches!(&take_alerts_for_test()[..], [text] if text.contains("busy")), "{key:?} pressed");
            assert_eq!((hs.view().match_count(), hs.selected_command()), (listed, selected.as_deref()), "nothing is deleted");
        }
    }

    #[test]
    fn a_handled_key_dismisses_the_deletion_notice_once_it_was_drawn() {
        let keys = [
            (named(NamedKey::ArrowDown), NONE), (named(NamedKey::ArrowUp), NONE), (named(NamedKey::PageDown), NONE),
            (named(NamedKey::PageUp), NONE), (named(NamedKey::End), NONE), (named(NamedKey::Home), NONE),
            (ch("r"), CTRL), (ch("c"), NONE), (named(NamedKey::Backspace), NONE), (ch("u"), CTRL),
        ];
        for (key, m) in keys {
            let mut hs = bar_with_notice();
            press(&mut hs, &key, m);
            assert!(hs.view().notice.is_some(), "{key:?} before the first frame");
            hs.mark_notice_drawn();
            press(&mut hs, &key, m);
            assert_eq!(hs.view().notice, None, "{key:?}");
        }
        let mut hs = bar_with_notice();
        hs.mark_notice_drawn();
        press(&mut hs, &named(NamedKey::Escape), NONE);
        assert!(!hs.is_open && hs.view().notice.is_none());
    }

    #[test]
    fn deleting_another_entry_keeps_the_deletion_notice() {
        for (key, m) in [(ch("d"), CTRL), (named(NamedKey::Delete), SHIFT)] {
            let mut hs = bar_with_notice();
            hs.mark_notice_drawn();
            press(&mut hs, &key, m);
            assert_eq!(hs.view().match_count(), 19, "{key:?} deleted an entry");
            assert!(hs.view().notice.is_some(), "{key:?}: the earlier entry is still on disk");
        }
    }
}

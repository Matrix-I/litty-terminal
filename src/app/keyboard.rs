//! Key events: shortcuts first, then Kitty / legacy encoding to the PTY. Pure key -> bytes lives in `crate::keymap`.

use super::actions::run_action;
use super::ai_bridge::{REPORT_WAIT, ai_display, handle_ai_requests};
use super::search_ui::{HistoryKey, handle_history_search_key};
use super::search_ui::handle_search_key;
use super::search_ui::paste_into_history;
use super::state::State;
use super::terminal_io::write_pane_input;
use super::terminal_io::write_pty;

use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::terminal::grid::Grid;
use crate::{ai, keymap};
use crate::platform;
use crate::{next_id, Waker};

use crate::input::{Key, KeyInput, NamedKey, PhysicalKey};

#[derive(Copy, Clone, Debug, Default)]
pub(super) struct HeldShortcut {
    /// The last key press that asked for an action which runs once per press,
    /// and whether it did: its repeats are swallowed, or follow the press to
    /// the shell when the action did not apply.
    last: Option<(PhysicalKey, bool)>,
    /// The next press of this key continues a hold from before the window had
    /// the focus.
    announced: Option<PhysicalKey>,
    /// Whether the press being handled is that one.
    held_over: bool,
}

impl HeldShortcut {
    /// The backend's next press of `key` is its first repeat here, though not
    /// marked as one: a shell gets it as typed, a once action must not run.
    pub(super) fn held_since_focus(&mut self, key: PhysicalKey) {
        self.announced = Some(key);
    }

    /// Called for every non-modifier press and repeat, before anything sees it:
    /// true when it repeats a press whose action ran. It may arrive in the box
    /// or bar that action opened, or with its modifiers already released.
    fn swallows(&mut self, ev: &KeyInput) -> bool {
        self.held_over = self.announced.take() == Some(ev.physical);
        if !ev.repeat {
            self.last = None;
        }
        self.last == Some((ev.physical, true))
    }

    /// Whether `ev`, the press being handled, continues a hold instead of starting one.
    fn is_repeat(&self, ev: &KeyInput) -> bool {
        ev.repeat || self.held_over
    }

    /// Run `action` for `ev`; true when the key is used up. A window that never
    /// saw the press (the shortcut opened it, or closed the one before it) gets
    /// only repeats, and uses them up.
    fn run(&mut self, ev: &KeyInput, action: keymap::Action, apply: impl FnOnce() -> bool) -> bool {
        if action.repeats_while_held() {
            return apply();
        }
        if self.is_repeat(ev) {
            return self.last != Some((ev.physical, false));
        }
        let applied = apply();
        self.last = Some((ev.physical, applied));
        applied
    }
}

/// `run_action` for a key: see `HeldShortcut::run`.
fn run_shortcut(s: &mut State, ev: &KeyInput, action: keymap::Action, waker: &Waker) -> bool {
    let mut held = s.held_shortcut;
    let used = held.run(ev, action, || run_action(s, action, waker));
    s.held_shortcut = held;
    used
}

pub(super) fn handle_key(
    s: &mut State,
    ev: &KeyInput,
    waker: &Waker,
) {
    let m = s.mods;
    if !ev.pressed {
        handle_key_release(s, ev, m);
        return;
    }
    s.locks = keymap::infer_locks(s.locks, &ev.logical, ev.location, m.shift);

    let is_modifier = keymap::is_modifier_key(&ev.logical);
    if !is_modifier && s.config.mouse_hide_while_typing && !s.pointer.mouse_hidden {
        s.window.set_cursor_visible(false);
        s.pointer.mouse_hidden = true;
    }
    s.cursor_blink_epoch = std::time::Instant::now();
    let (key, typed) = shortcut_key(&s.config.keybinds, ev, m);
    if !is_modifier && s.held_shortcut.swallows(ev) {
        consume_key(s, ev);
        return;
    }

    if s.history_search.is_open {
        // A key pastes here exactly when its effective binding is paste (user
        // `keybind` first).
        if keymap::history_bar_pastes(keymap::PLATFORM, &s.config.keybinds, &key.unshifted, &key.logical, m) {
            paste_into_history(s);
            consume_key(s, ev);
            return;
        }
        let is_repeat = s.held_shortcut.is_repeat(ev);
        match handle_history_search_key(s, &key.unshifted, &key.logical, typed, is_repeat) {
            HistoryKey::Consumed => {
                consume_key(s, ev);
                return;
            }
            HistoryKey::Shortcut => {
                if let Some(action) = keymap::history_bar_action(keymap::PLATFORM, &s.config.keybinds, &key.unshifted, &key.logical, m) {
                    run_shortcut(s, ev, action, waker);
                }
                consume_key(s, ev);
                return;
            }
            HistoryKey::Pass => {}
        }
    }

    let alt_screen = s.tabs.get(s.active).and_then(|t| t.active_pane()).is_some_and(|p| p.grid.lock().alt_active);
    if s.search.is_open {
        // Keys belong to the search box; shortcuts it does not consume still work,
        // but nothing reaches the shell. Paste and fall-through keys follow the
        // effective binding (user `keybind` first).
        consume_key(s, ev);
        match keymap::find_box_key(keymap::PLATFORM, &s.config.keybinds, &key.unshifted, &key.logical, m, alt_screen) {
            keymap::FindBoxKey::Paste => {
                run_action(s, keymap::Action::Paste, waker);
            }
            keymap::FindBoxKey::Box(action) => {
                if !handle_search_key(s, &key.logical, typed)
                    && let Some(action) = action {
                        run_shortcut(s, ev, action, waker);
                    }
            }
        }
        return;
    }
    // User `keybind` entries come first; the last matching one wins.
    let user_binding = keymap::user_binding(&s.config.keybinds, &key.unshifted, &key.logical, m).cloned();
    let builtin = match user_binding {
        Some(keymap::Binding::Action(action)) => {
            run_shortcut(s, ev, action, waker);
            consume_key(s, ev);
            return;
        }
        Some(keymap::Binding::Text(bytes)) => {
            if let Some(tab) = s.tabs.get(s.active)
                && let Some(pane) = tab.active_pane() {
                    write_pane_input(pane,&mut s.ai,&bytes);
                }
            consume_key(s, ev);
            return;
        }
        Some(keymap::Binding::Ignore) => {
            consume_key(s, ev);
            return;
        }
        Some(keymap::Binding::Unbind) => None,
        None => keymap::resolve(keymap::PLATFORM, &key.logical, m, alt_screen),
    };
    if let Some(action) = builtin
        && run_shortcut(s, ev, action, waker) {
            consume_key(s, ev);
            return;
        }
    if s.tabs.is_empty() {
        consume_key(s, ev);
        return;
    }

    let Some(pane) = s.tabs[s.active].active_pane() else {
        consume_key(s, ev);
        return;
    };
    let pane_id = pane.id;
    if let Some(ai) = s.ai.get_mut(&pane_id).filter(|a| a.busy) {
        let cancel = keymap::ai_cancel(&key.logical, m);
        if cancel {
            ai.cancel_request();
            let (line_dropped, by_chord) = {
                let g = pane.grid.lock();
                (g.ai.line_dropped, g.ai.by_chord())
            };
            // The request is `authorized` until the shell next says something,
            // which after a dropped line may be never.
            let waiting = ai.submitted.take().is_some() || (line_dropped && ai.authorized.take().is_some());
            if waiting {
                // No prompt to start at yet, and none may come: a hung shell
                // hook, or an editor that took the abort key for something
                // else and still holds the line. End here and send the key, so
                // that the next Enter does not run the line. A repeat on its
                // own could interrupt a prompt hook.
                write_pty(pane, ai::abort_keys::abort_line(by_chord));
                pane.grid.lock().ai.request = None;
                ai.busy = false;
                ai.status.clear();
                ai_display(&pane.grid, "\r\x1b[2KCancelled\r\n");
            } else if ai.authorized.take().is_some() {
                // A canceled bridge must not leave input waiting for a worker
                // that was never started (including a malformed OSC payload).
                {
                    let mut g = pane.grid.lock();
                    g.ai.armed = false;
                    g.ai.request = None;
                }
                ai.result = Some(ai::Outcome {
                    session: ai.session.take().unwrap_or_default(),
                    command: None,
                    text: "Cancelled".into(),
                    error: true,
                    literal: false,
                });
            }
        } else {
            let (app_cursor, kitty_flags, modify_other_keys) = {
                let g = pane.grid.lock();
                (g.modes.app_cursor, g.kitty_keyboard_flags(), g.modes.modify_other_keys)
            };
            if let Some(bytes) =
                encode_terminal_key(ev, m, lock_state(s.locks, kitty_flags), app_cursor, kitty_flags, modify_other_keys)
            {
                ai.enqueue(&bytes);
            }
        }
        consume_key(s, ev);
        if cancel {
            handle_ai_requests(s, waker);
            s.window.request_redraw();
        }
        return;
    }
    // An Enter without modifiers is intercepted whatever it encodes to (Kitty
    // flags a shell turned on), and so is any other that the shell gets as a
    // return and would submit the line with.
    let is_enter = ev.logical == Key::Named(NamedKey::Enter)
        && !m.sup
        && (!(m.alt || m.ctrl || m.shift) || {
            let (app_cursor, kitty_flags, modify_other_keys) = {
                let g = pane.grid.lock();
                (g.modes.app_cursor, g.kitty_keyboard_flags(), g.modes.modify_other_keys)
            };
            let locks = lock_state(s.locks, kitty_flags);
            encode_terminal_key(ev, m, locks, app_cursor, kitty_flags, modify_other_keys).is_some_and(|bytes| bytes == b"\r")
        });
    if is_enter {
        let trigger = s.config.ai.trigger().to_owned();
        let trigger = trigger.as_str();
        let (decision, empty_line_settles) = {
            let mut g = pane.grid.lock();
            // Without an input mark the grid cannot read the line a suggestion
            // was typed on: an empty reading settles nothing, OSC 133 C does.
            // Nor does it at a mark that a theme drew its prompt over.
            let settles = !g.input_mark_stale() && s.ai.get(&pane_id).is_some_and(|ai| ai.suggestion.is_none() || g.prompt_ready());
            (inspect_enter(&mut g, settles, trigger), settles)
        };
        let EnterDecision { input, epoch, intercept } = decision;
        if let Some(Intercept { query, direct }) = intercept {
            let ai = s.ai.entry(pane_id).or_default();
            ai.submitted(&input, trigger);
            ai.awaiting = false;
            ai.authorized = Some(query);
            ai.generation = next_id();
            ai.cancel = Arc::new(AtomicBool::new(false));
            ai.busy = true;
            ai.prompt_epoch = epoch;
            ai.wait_until = (!direct).then(|| std::time::Instant::now() + REPORT_WAIT);
            if direct {
                // Throw the line away, never submit it: no key clears it in
                // every editor mode, and an Enter would then run the query. The
                // shell opens a new prompt below it.
                s.history_search.add_session_command(&input);
                let by_chord = pane.grid.lock().ai.by_chord();
                write_pty(pane, ai::abort_keys::abort_line(by_chord));
                consume_key(s, ev);
                return;
            }
        } else if let Some(ai) = s.ai.get_mut(&pane_id) {
            if input.trim().is_empty() && empty_line_settles {
                ai.submitted("", trigger);
            }
            ai.prompt_epoch = epoch;
        }
    } else if m.ctrl
        && matches!(&key.logical,Key::Character(ch) if ch.eq_ignore_ascii_case("c"))
        && let Some(ai) = s.ai.get_mut(&pane_id)
    {
        ai.suggestion = None;
        ai.awaiting = false;
        ai.executed = None;
        pane.grid.lock().ai.track = false;
    }

    let (app_cursor, kitty_flags, modify_other_keys, ctrl_u_bytes) = {
        let mut g = pane.grid.lock();
        let app_cursor = g.modes.app_cursor;
        let kitty_flags = g.kitty_keyboard_flags();
        let modify_other_keys = g.modes.modify_other_keys;

        // A lone modifier (Cmd before C, Shift before a click) keeps the selection
        // and the scrollback position; only real keys snap back to the prompt.
        if !is_modifier {
            g.reset_display();
        }

        let ctrl_u_bytes = match &key.logical {
            // Ctrl+U at a prompt: delete back to the prompt only (vim keeps its half-page scroll).
            Key::Character(ch) if m == (keymap::Mods { ctrl: true, ..Default::default() }) && ch.eq_ignore_ascii_case("u") => {
                if !g.alt_active {
                    g.calculate_delete_before_cursor()
                } else {
                    None
                }
            }
            Key::Named(NamedKey::Enter) => {
                g.note_entered_line();
                None
            }
            _ => None,
        };

        (app_cursor, kitty_flags, modify_other_keys, ctrl_u_bytes)
    };

    if !is_modifier && drops_super_chord(m, kitty_flags) {
        consume_key(s, ev);
        return;
    }

    if let Some(bytes) = ctrl_u_bytes {
        write_pty(pane, &bytes);
        s.window.request_redraw();
        return;
    }

    let bytes=encode_terminal_key(ev,m,lock_state(s.locks, kitty_flags),app_cursor,kitty_flags,modify_other_keys);
    if let Some(bytes) = &bytes {
        write_pty(pane, bytes);
    }
    if s.inspector.shown {
        s.inspector.last_key = describe_key(&ev.logical, m, bytes.as_deref());
        s.window.request_redraw();
    }
}

/// The key Litty's own shortcuts and bars see for a press, and the modifiers the
/// bars type it with. A user `keybind` that names the typed letter keeps it.
fn shortcut_key<'a>(
    keybinds: &[(keymap::Trigger, keymap::Binding)],
    ev: &'a KeyInput,
    m: keymap::Mods,
) -> (Cow<'a, KeyInput>, keymap::Mods) {
    let bound = keymap::user_binding(keybinds, &ev.unshifted, &ev.logical, m);
    let typed = if matches!(bound, None | Some(keymap::Binding::Unbind)) { keymap::typed_mods(ev, m) } else { m };
    let latin = if bound.is_none() { keymap::latin_chord(ev, m) } else { None };
    (latin.map_or(Cow::Borrowed(ev), Cow::Owned), typed)
}

/// An Enter at a prompt that the AI bridge takes over.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Intercept {
    pub(super) query: String,
    /// The shell never sees the text: the buffer is cleared and an empty line submitted.
    pub(super) direct: bool,
}

pub(super) struct EnterDecision {
    pub(super) input: String,
    pub(super) epoch: u64,
    pub(super) intercept: Option<Intercept>,
}

/// Longest query that may still travel through the shell's own line editor.
const MAX_SHELL_MEDIATED_QUERY: usize = 4096;

/// Whether Litty throws a `yo` line away itself instead of leaving it to the
/// shell's Enter binding: the shell has none, a blank in front keeps the line
/// from it, or the query is longer than the shell's report may be.
pub(super) fn litty_drops_line(shell_direct: bool, line: &str, query: &str) -> bool {
    shell_direct || line.starts_with(char::is_whitespace) || query.len() > MAX_SHELL_MEDIATED_QUERY
}

/// Inspect the prompt and update the grid's AI state in one critical section, so
/// the request, the epoch and the input always describe the same prompt. Taking
/// `&mut Grid` makes that the only way to call it; the caller drops the lock
/// before touching UI state, history or the PTY.
pub(super) fn inspect_enter(g: &mut Grid, empty_line_settles: bool, trigger: &str) -> EnterDecision {
    let input = g.full_prompt_input();
    let epoch = g.prompt_epoch;
    // Nothing can be read there. The shell still tells of a question.
    g.await_unread_line(!trigger.is_empty());
    let query = (g.shell_prompt_ready() && g.ai.available)
        .then(|| ai::query(&input, trigger))
        .flatten();
    let intercept = query.map(|query| {
        let direct = litty_drops_line(g.ai.direct, &input, query);
        g.ai.track = false;
        g.mark_question();
        g.ai.line_dropped = direct;
        if direct {
            g.ai.request = Some(query.into());
        } else {
            g.ai.armed = true;
        }
        Intercept { query: query.into(), direct }
    });
    if intercept.is_none() && empty_line_settles && input.trim().is_empty() {
        g.ai.track = false;
    }
    EnterDecision { input, epoch, intercept }
}

/// The key an encoding names. A program that disambiguates keys is told the letter
/// typed, plus the US key if it asked for alternates. Every other encoding only
/// knows Latin chords.
fn encoded_key(ev: &KeyInput, m: keymap::Mods, kitty_flags: u8) -> Cow<'_, KeyInput> {
    let latin = if kitty_flags & (keymap::KITTY_DISAMBIGUATE | keymap::KITTY_REPORT_ALL) == 0 {
        keymap::latin_chord(ev, m)
    } else {
        None
    };
    latin.map_or(Cow::Borrowed(ev), Cow::Owned)
}

/// Whether a Cmd/Super chord without a binding is Litty's to drop: only programs
/// that speak the Kitty protocol can be told of the modifier, and a shell would
/// just see the bare key.
fn drops_super_chord(m: keymap::Mods, kitty_flags: u8) -> bool {
    m.sup && kitty_flags == 0
}

/// Encode queued input with the same protocol and modifiers as immediate input.
pub(super) fn encode_terminal_key(
    ev: &KeyInput,
    m: keymap::Mods,
    locks: u8,
    app_cursor: bool,
    kitty_flags: u8,
    modify_other_keys: u8,
) -> Option<Vec<u8>> {
    if drops_super_chord(m, kitty_flags) {
        return None;
    }
    let m = keymap::typed_mods(ev, m);
    let key = encoded_key(ev, m, kitty_flags);
    let ev = key.as_ref();
    if kitty_flags != 0 {
        let kind = if ev.repeat {
            keymap::KeyKind::Repeat
        } else {
            keymap::KeyKind::Press
        };
        keymap::encode_kitty(
            keymap::PLATFORM,
            &kitty_key(ev, kind, locks),
            m,
            kitty_flags,
            app_cursor,
        )
    } else if modify_other_keys != 0 {
        let text = ev.text.as_deref();
        keymap::encode_modify_other_keys(
            keymap::PLATFORM,
            &ev.logical,
            text,
            m,
            modify_other_keys,
            app_cursor,
        )
    } else {
        keymap::encode(
            keymap::PLATFORM,
            &ev.logical,
            ev.text.as_deref(),
            m,
            app_cursor,
        )
    }
}

/// `Ctrl+Shift+A → "\e[97;6u"` for the inspector.
pub(super) fn describe_key(key: &Key, m: keymap::Mods, bytes: Option<&[u8]>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for (on, name) in [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+"), (m.sup, "Super+")] {
        if on {
            out.push_str(name);
        }
    }
    match key {
        Key::Character(c) => out.push_str(c),
        other => {
            let _ = write!(out, "{other:?}");
        }
    }
    out.push_str(" → ");
    match bytes {
        None => out.push_str("(nothing)"),
        Some(bytes) => {
            out.push('"');
            for &b in bytes {
                match b {
                    0x1b => out.push_str("\\e"),
                    0x20..=0x7e => out.push(b as char),
                    _ => {
                        let _ = write!(out, "\\x{b:02x}");
                    }
                }
            }
            out.push('"');
        }
    }
    out
}

/// Remember that Litty handled this key press itself.
pub(super) fn consume_key(s: &mut State, ev: &KeyInput) {
    if !s.consumed_keys.contains(&ev.physical) {
        // A release can be lost (e.g. focus moved away mid-press); never grow unbounded.
        if s.consumed_keys.len() >= 16 {
            s.consumed_keys.clear();
        }
        s.consumed_keys.push(ev.physical);
    }
}

/// Key releases only matter to applications that asked for Kitty event reporting.
pub(super) fn handle_key_release(s: &mut State, ev: &KeyInput, m: keymap::Mods) {
    if let Some(i) = s.consumed_keys.iter().position(|k| *k == ev.physical) {
        s.consumed_keys.swap_remove(i);
        return;
    }
    if s.tabs.get(s.active).and_then(|t|t.active_pane()).is_some_and(|p|s.ai.get(&p.id).is_some_and(|a|a.busy)) {return;}
    if s.tabs.is_empty() || s.search.is_open || s.history_search.is_open {
        return;
    }
    let Some(pane) = s.tabs[s.active].active_pane() else { return; };
    let (app_cursor, kitty_flags) = {
        let g = pane.grid.lock();
        (g.modes.app_cursor, g.kitty_keyboard_flags())
    };
    if kitty_flags & keymap::KITTY_REPORT_EVENTS == 0 {
        return;
    }
    if let Some(bytes) = encode_release(ev, m, lock_state(s.locks, kitty_flags), app_cursor, kitty_flags) {
        write_pty(pane, &bytes);
    }
}

/// A key release for a program that asked for Kitty event reporting.
fn encode_release(ev: &KeyInput, m: keymap::Mods, locks: u8, app_cursor: bool, kitty_flags: u8) -> Option<Vec<u8>> {
    let m = keymap::typed_mods(ev, m);
    let key = encoded_key(ev, m, kitty_flags);
    keymap::encode_kitty(keymap::PLATFORM, &kitty_key(&key, keymap::KeyKind::Release, locks), m, kitty_flags, app_cursor)
}

pub(super) fn kitty_key<'a>(ev: &'a KeyInput, kind: keymap::KeyKind, locks: u8) -> keymap::KittyKey<'a> {
    keymap::KittyKey {
        key: &ev.logical,
        unshifted: &ev.unshifted,
        physical: ev.physical.code(),
        location: ev.location,
        text: ev.text.as_deref(),
        kind,
        locks,
    }
}

/// The lock state a Kitty escape reports; other encodings do not use it. Key
/// events carry none: macOS reads Caps Lock from AppKit (and has no Num Lock),
/// elsewhere it is inferred from the keys typed.
fn lock_state(inferred: u8, kitty_flags: u8) -> u8 {
    if kitty_flags == 0 {
        0
    } else if cfg!(target_os = "macos") {
        if platform::caps_lock() { keymap::KITTY_CAPS_LOCK } else { 0 }
    } else {
        inferred
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::grid::Grid;

    fn feed(g: &mut Grid, s: &str) {
        let mut p = vte::Parser::new();
        for b in s.bytes() {
            g.feed_byte(&mut p, b);
        }
    }

    fn prompt_with(input: &str) -> Grid {
        let mut g = Grid::new(80, 8);
        g.ai.set_token("t0k");
        feed(&mut g, &format!("\x1b]133;A\x07$ \x1b]778;t0k;prompt\x07\x1b]133;B\x07{input}"));
        g.ai.available = true;
        g.ai.track = true;
        g
    }

    /// Press `ev` then repeat it once; how often the action ran and whether
    /// each event was used up.
    fn hold(action: keymap::Action, applies: bool) -> (usize, [bool; 2]) {
        let press_ev = press(crate::input::KeyCode::KeyD, "d", "d");
        let repeat_ev = KeyInput { repeat: true, ..press_ev.clone() };
        let (mut held, mut runs) = (HeldShortcut::default(), 0);
        let used = [press_ev, repeat_ev].map(|ev| {
            held.swallows(&ev) || held.run(&ev, action, || {
                runs += 1;
                applies
            })
        });
        (runs, used)
    }

    #[test]
    fn a_held_once_action_runs_once_and_uses_up_its_repeats() {
        assert_eq!(hold(keymap::Action::ToggleFullscreen, true), (1, [true, true]));
    }

    #[test]
    fn a_key_held_since_focus_runs_no_once_action() {
        // Its first auto-repeat in the newly focused window is not marked as
        // one: X11 reported no press to this window.
        let n = press(crate::input::KeyCode::KeyN, "n", "n");
        let repeat = KeyInput { repeat: true, ..n.clone() };
        let mut held = HeldShortcut::default();
        held.held_since_focus(n.physical);
        for ev in [&n, &repeat] {
            assert!(!held.swallows(ev), "a shell still gets the key");
            assert!(held.run(ev, keymap::Action::NewWindow, || panic!("opened another window")));
        }
        // Released and pressed again: a press like any other.
        let mut runs = 0;
        assert!(!held.swallows(&n));
        assert!(held.run(&n, keymap::Action::NewWindow, || { runs += 1; true }));
        assert_eq!(runs, 1);
    }

    #[test]
    fn a_hold_counts_as_repeats_also_when_it_began_before_the_focus() {
        let first = press(crate::input::KeyCode::KeyD, "d", "d");
        let repeat = KeyInput { repeat: true, ..first.clone() };
        let mut held = HeldShortcut::default();
        let is_repeat = |held: &mut HeldShortcut, ev: &KeyInput| { held.swallows(ev); held.is_repeat(ev) };
        assert!(!is_repeat(&mut held, &first), "a plain press");
        assert!(is_repeat(&mut held, &repeat), "marked by the OS");
        held.held_since_focus(first.physical);
        assert!(is_repeat(&mut held, &first), "held since before the focus");
        assert!(!is_repeat(&mut held, &first), "released and pressed again");
    }

    #[test]
    fn a_key_held_since_focus_leaves_other_keys_alone() {
        let mut held = HeldShortcut::default();
        held.held_since_focus(press(crate::input::KeyCode::KeyN, "n", "n").physical);
        let w = press(crate::input::KeyCode::KeyW, "w", "w");
        assert!(!held.swallows(&w));
        let mut runs = 0;
        held.run(&w, keymap::Action::CloseTab, || { runs += 1; true });
        assert_eq!(runs, 1);
    }

    #[test]
    fn a_held_stepping_action_runs_on_every_repeat() {
        assert_eq!(hold(keymap::Action::ZoomIn, true), (2, [true, true]));
    }

    #[test]
    fn repeats_of_a_press_that_fell_through_fall_through() {
        assert_eq!(hold(keymap::Action::SelectLastOutput, false), (1, [false, false]));
        assert_eq!(hold(keymap::Action::PrevSplit, false), (2, [false, false]));
    }

    #[test]
    fn a_repeat_without_its_press_is_used_up_and_runs_nothing() {
        let repeat = KeyInput { repeat: true, ..press(crate::input::KeyCode::KeyW, "w", "w") };
        let mut held = HeldShortcut::default();
        assert!(!held.swallows(&repeat));
        assert!(held.run(&repeat, keymap::Action::CloseTab, || panic!("ran for a repeat")));
    }

    #[test]
    fn the_next_press_ends_the_swallowing() {
        let w = press(crate::input::KeyCode::KeyW, "w", "w");
        let mut held = HeldShortcut::default();
        held.run(&w, keymap::Action::CloseTab, || true);
        assert!(!held.swallows(&w), "a fresh press of the same key");
        assert!(!held.swallows(&KeyInput { repeat: true, ..w }), "and its repeats");
    }

    #[test]
    fn the_status_of_a_dropped_line_is_not_the_last_exit_status() {
        let prompt = "\x1b]133;A\x07P> \x1b]778;t0k;prompt\x07\x1b]133;B\x07";
        let mut g = Grid::new(80, 8);
        g.ai.set_token("t0k");
        // Bash 3.2: a command that failed, the next prompt and the typed line.
        g.feed_local(&format!("\x1b]778;t0k;init;direct\x07\x1b]133;D;7\x07{prompt}yo why"));
        assert!(inspect_enter(&mut g, true, "yo").intercept.is_some_and(|i| i.direct));
        // What it prints for Litty's Ctrl+C.
        g.feed_local(&format!("^C\r\n\x1b]133;D;1\x07{prompt}"));
        assert_eq!(g.last_exit, Some(7));
        // The next command that runs is reported again, also when the shell
        // said nothing about a dropped line.
        g.feed_local("yo again");
        assert!(inspect_enter(&mut g, true, "yo").intercept.is_some());
        g.feed_local("\r\n\x1b]133;C\x07\x1b]133;D;3\x07");
        assert_eq!(g.last_exit, Some(3));
    }

    #[test]
    fn a_renamed_trigger_replaces_yo() {
        let mut g = prompt_with("ask list files");
        let d = inspect_enter(&mut g, true, "ask");
        assert_eq!(d.intercept.map(|i| i.query), Some("list files".into()));
        let mut g = prompt_with("yo generator");
        assert_eq!(inspect_enter(&mut g, true, "ask").intercept, None);
        assert!(!g.ai.armed && g.ai.request.is_none());
    }

    #[test]
    fn a_disabled_trigger_never_intercepts() {
        for line in ["yo list files", "ask list files"] {
            let mut g = prompt_with(line);
            assert_eq!(inspect_enter(&mut g, true, "").intercept, None, "{line}");
            assert!(!g.ai.armed && g.ai.request.is_none());
        }
    }

    #[test]
    fn enter_shell_mediated_arms_bridge_and_stops_tracking() {
        let mut g = prompt_with("yo list files");
        let epoch = g.prompt_epoch;
        let d = inspect_enter(&mut g, true, "yo");
        assert_eq!(d.epoch, epoch);
        assert_eq!(d.input, "yo list files");
        assert_eq!(d.intercept, Some(Intercept { query: "list files".into(), direct: false }));
        assert!(g.ai.armed && !g.ai.track && g.ai.request.is_none());
    }

    #[test]
    fn enter_direct_mode_queues_request_for_the_inspected_query() {
        let mut g = prompt_with("yo old query");
        g.ai.direct = true;
        let d = inspect_enter(&mut g, true, "yo");
        assert_eq!(d.intercept, Some(Intercept { query: "old query".into(), direct: true }));
        assert_eq!(g.ai.request.as_deref(), Some("old query"));
        assert!(!g.ai.armed && !g.ai.track);
    }

    #[test]
    fn enter_leading_whitespace_forces_direct() {
        let mut g = prompt_with(" yo hi");
        let d = inspect_enter(&mut g, true, "yo");
        assert!(d.intercept.is_some_and(|i| i.direct));
        assert_eq!(g.ai.request.as_deref(), Some("hi"));
    }

    #[test]
    fn enter_request_and_epoch_come_from_the_same_prompt() {
        // The grid is only reachable through `&mut Grid`, so a second prompt
        // cannot be parsed between inspection and mutation.
        let mut g = prompt_with("yo old query");
        g.ai.direct = true;
        let d = inspect_enter(&mut g, true, "yo");
        feed(&mut g, "\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07different command");
        assert_ne!(d.epoch, g.prompt_epoch);
        assert_eq!(g.ai.request.as_deref(), Some("old query"));
        assert_eq!(d.intercept.map(|i| i.query), Some("old query".into()));
    }

    #[test]
    fn enter_ordinary_command_is_not_intercepted() {
        let mut g = prompt_with("ls -la");
        let d = inspect_enter(&mut g, true, "yo");
        assert_eq!(d.intercept, None);
        assert_eq!(d.input, "ls -la");
        assert!(g.ai.track && !g.ai.armed && g.ai.request.is_none());
    }

    /// A prompt that the pane's own shell did not mark: another machine's, or
    /// what a program printed. The line goes where every other one goes.
    #[test]
    fn enter_at_a_prompt_that_is_not_the_shells_is_not_intercepted() {
        for direct in [true, false] {
            let mut g = prompt_with("exit");
            g.ai.direct = direct;
            feed(&mut g, "\r\n\x1b]133;C\x07\x1b]133;A\x07$ \x1b]133;B\x07yo hi");
            let d = inspect_enter(&mut g, true, "yo");
            assert_eq!((d.input.as_str(), d.intercept), ("yo hi", None));
            assert!(!g.ai.armed && g.ai.request.is_none() && !g.ai.line_dropped);
        }
    }

    /// What goes to the model after a suggested command: from the question on.
    #[test]
    fn the_text_for_the_next_step_starts_at_the_question() {
        let prompt = "\x1b]133;A\x07$ \x1b]778;t0k;prompt\x07\x1b]133;B\x07";
        let ran = |line: &str, output: &str| format!("{line}\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07{prompt}");
        let mut g = prompt_with("");
        feed(&mut g, &ran("cat notes", "PRIVATE\r\n"));
        feed(&mut g, "yo old question");
        inspect_enter(&mut g, true, "yo");
        feed(&mut g, &format!("\r\nold answer\r\n{prompt}yo fix it"));
        inspect_enter(&mut g, true, "yo");
        feed(&mut g, &format!("\r\nanswer\r\n{prompt}{}", ran("make", "failed\r\n")));
        let expected = "$ yo fix it\nanswer\n$ make\nfailed\n";
        assert_eq!(g.extract_since_question(200), expected);
        assert_eq!(g.extract_since_question(2), "$ make\nfailed\n", "still at most the newest lines");
        // The question moves with its line.
        g.resize(9, 8);
        assert_eq!(g.extract_since_question(200), expected);
        // Cleared and written over: only the last command.
        g.resize(80, 8);
        feed(&mut g, &format!("\x1b[H\x1b[2J\x1b[3J{prompt}"));
        feed(&mut g, &ran("ls", "a b\r\n"));
        assert_eq!(g.extract_since_question(200), "$ ls\na b\n");
    }

    #[test]
    fn enter_empty_stops_tracking_only_with_ai_state() {
        let mut g = prompt_with("");
        inspect_enter(&mut g, false, "yo");
        assert!(g.ai.track);
        inspect_enter(&mut g, true, "yo");
        assert!(!g.ai.track);
    }

    #[test]
    fn enter_unavailable_or_alt_screen_is_not_intercepted() {
        let mut g = prompt_with("yo hi");
        g.ai.available = false;
        assert_eq!(inspect_enter(&mut g, true, "yo").intercept, None);
        let mut g = prompt_with("yo hi");
        feed(&mut g, "\x1b[?1049h");
        assert_eq!(inspect_enter(&mut g, true, "yo").intercept, None);
        assert!(!g.ai.armed && g.ai.request.is_none());
    }

    fn press(physical: crate::input::KeyCode, ch: &str, unshifted: &str) -> KeyInput {
        KeyInput {
            logical: Key::Character(ch.into()),
            unshifted: Key::Character(unshifted.into()),
            physical: crate::input::PhysicalKey::Code(physical),
            location: crate::input::KeyLocation::Standard,
            text: Some(ch.into()),
            pressed: true,
            repeat: false,
            composed: false,
            layout_c: None,
        }
    }

    /// The bytes a plain shell (no Kitty, no modifyOtherKeys) receives.
    fn legacy_bytes(ev: &KeyInput, m: keymap::Mods) -> Option<Vec<u8>> {
        encode_terminal_key(ev, m, 0, false, 0, 0)
    }

    #[test]
    fn ctrl_c_interrupts_on_a_non_latin_layout() {
        let ctrl = keymap::Mods { ctrl: true, ..Default::default() };
        // What the C key types on the Russian, Greek, Hebrew and Arabic layouts.
        let sent: Vec<_> = ["\u{441}", "\u{3c8}", "\u{5d1}", "\u{630}"]
            .map(|c| (c, legacy_bytes(&press(crate::input::KeyCode::KeyC, c, c), ctrl)))
            .into();
        let expected: Vec<_> = sent.iter().map(|&(c, _)| (c, Some(vec![3]))).collect();
        assert_eq!(sent, expected);
    }

    #[test]
    fn a_non_latin_ctrl_chord_reaches_programs_with_enhanced_keys() {
        use crate::input::KeyCode::KeyC;
        let ctrl = keymap::Mods { ctrl: true, ..Default::default() };
        let es = press(KeyC, "\u{441}", "\u{441}");
        assert_eq!(encode_terminal_key(&es, ctrl, 0, false, 0, 1).as_deref(), Some(&b"\x03"[..]), "modifyOtherKeys 1");
        assert_eq!(encode_terminal_key(&es, ctrl, 0, false, 0, 2).as_deref(), Some(&b"\x1b[27;5;99~"[..]), "modifyOtherKeys 2");
        // Event reporting alone keeps the legacy bytes.
        assert_eq!(encode_terminal_key(&es, ctrl, 0, false, keymap::KITTY_REPORT_EVENTS, 0).as_deref(), Some(&b"\x03"[..]));
        // A program that disambiguates keys gets the letter typed, as before.
        assert_eq!(encode_terminal_key(&es, ctrl, 0, false, keymap::KITTY_DISAMBIGUATE, 0).as_deref(), Some(&b"\x1b[1089;5u"[..]));
    }

    #[test]
    fn shortcuts_work_on_a_non_latin_layout() {
        use crate::input::KeyCode::{KeyC, KeyV};
        use keymap::{Action, Platform};
        let ctrl_shift = keymap::Mods { ctrl: true, shift: true, ..Default::default() };
        let cmd = keymap::Mods { sup: true, ..Default::default() };
        // Linux: Ctrl+Shift+C copies instead of interrupting.
        let ev = press(KeyC, "\u{421}", "\u{441}");
        let key = shortcut_key(&[], &ev, ctrl_shift).0;
        assert_eq!(keymap::resolve(Platform::Linux, &key.logical, ctrl_shift, false), Some(Action::Copy));
        // macOS: Cmd already types Latin; a user keybind matches the base key.
        let bind = [(keymap::parse_trigger("cmd+v").unwrap(), keymap::Binding::Ignore)];
        let ev = press(KeyV, "v", "\u{43c}");
        let key = shortcut_key(&bind, &ev, cmd).0;
        assert_eq!(keymap::user_binding(&bind, &key.unshifted, &key.logical, cmd), Some(&keymap::Binding::Ignore));
    }

    #[test]
    fn a_keybind_for_the_typed_letter_wins_over_its_us_key() {
        let ctrl = keymap::Mods { ctrl: true, ..Default::default() };
        let bind = [(keymap::parse_trigger("ctrl+\u{441}").unwrap(), keymap::Binding::Ignore)];
        let ev = press(crate::input::KeyCode::KeyC, "\u{441}", "\u{441}");
        assert_eq!(shortcut_key(&bind, &ev, ctrl).0.logical, Key::Character("\u{441}".into()));
        assert_eq!(shortcut_key(&[], &ev, ctrl).0.logical, Key::Character("c".into()));
    }

    /// A shell would only see the bare key, so an unbound Cmd chord is no input,
    /// neither at once nor in the queue of a pane whose assistant works.
    #[test]
    fn an_unbound_super_chord_types_nothing_in_a_shell() {
        let cmd = keymap::Mods { sup: true, ..Default::default() };
        let s = press(crate::input::KeyCode::KeyS, "s", "s");
        for mods in [cmd, keymap::Mods { shift: true, ..cmd }, keymap::Mods { ctrl: true, ..cmd }] {
            assert_eq!(legacy_bytes(&s, mods), None, "{mods:?}");
            assert_eq!(encode_terminal_key(&s, mods, 0, false, 0, 2), None, "modifyOtherKeys, {mods:?}");
        }
        assert_eq!(legacy_bytes(&s, Default::default()).as_deref(), Some(&b"s"[..]));
        // A program that can be told of the modifier is.
        let kitty = encode_terminal_key(&s, cmd, 0, false, keymap::KITTY_DISAMBIGUATE, 0);
        assert_eq!(kitty.as_deref(), Some(&b"\x1b[115;9u"[..]));
    }

    fn option_press(physical: crate::input::KeyCode, ch: &str, unshifted: &str) -> KeyInput {
        KeyInput { composed: true, ..press(physical, ch, unshifted) }
    }

    #[test]
    fn option_types_the_layout_character_by_default() {
        let option = keymap::Mods { alt: true, ..Default::default() };
        // US Option+B and German Option+L.
        let us = option_press(crate::input::KeyCode::KeyB, "\u{222b}", "b");
        let german = option_press(crate::input::KeyCode::KeyL, "@", "l");
        assert_eq!((legacy_bytes(&us, option), legacy_bytes(&german, option)), (Some("\u{222b}".into()), Some(b"@".to_vec())));
        for level in [1, 2] {
            assert_eq!(encode_terminal_key(&german, option, 0, false, 0, level), Some(b"@".to_vec()), "modifyOtherKeys {level}");
        }
        assert_eq!(encode_terminal_key(&us, option, 0, false, keymap::KITTY_DISAMBIGUATE, 0), Some("\u{222b}".into()));
        let all = keymap::KITTY_REPORT_ALL | keymap::KITTY_REPORT_TEXT;
        assert_eq!(encode_terminal_key(&us, option, 0, false, all, 0).as_deref(), Some(&b"\x1b[98;;8747u"[..]));
    }

    #[test]
    fn a_composed_release_has_no_alt() {
        let option = keymap::Mods { alt: true, ..Default::default() };
        let flags = keymap::KITTY_DISAMBIGUATE | keymap::KITTY_REPORT_EVENTS;
        let release = |ev: KeyInput| encode_release(&KeyInput { pressed: false, ..ev }, option, 0, false, flags);
        let composed = option_press(crate::input::KeyCode::KeyB, "\u{222b}", "b");
        assert_eq!(release(composed).as_deref(), Some(&b"\x1b[98;1:3u"[..]));
        assert_eq!(release(press(crate::input::KeyCode::KeyB, "b", "b")).as_deref(), Some(&b"\x1b[98;3:3u"[..]));
    }

    #[test]
    fn a_release_names_the_same_key_as_its_press() {
        let ctrl = keymap::Mods { ctrl: true, ..Default::default() };
        let es = KeyInput { pressed: false, ..press(crate::input::KeyCode::KeyC, "\u{441}", "\u{441}") };
        let release = |flags| encode_release(&es, ctrl, 0, false, flags);
        assert_eq!(release(keymap::KITTY_REPORT_EVENTS).as_deref(), Some(&b"\x1b[99;5:3u"[..]));
        let disambiguate = keymap::KITTY_REPORT_EVENTS | keymap::KITTY_DISAMBIGUATE;
        assert_eq!(release(disambiguate).as_deref(), Some(&b"\x1b[1089;5:3u"[..]));
    }

    #[test]
    fn option_as_alt_sends_meta() {
        let option = keymap::Mods { alt: true, ..Default::default() };
        assert_eq!(legacy_bytes(&press(crate::input::KeyCode::KeyB, "b", "b"), option), Some(b"\x1bb".to_vec()));
    }

    #[test]
    fn composed_text_is_typed_into_the_bars_unless_bound() {
        let option = keymap::Mods { alt: true, ..Default::default() };
        let at = option_press(crate::input::KeyCode::KeyL, "@", "l");
        let (key, mods) = shortcut_key(&[], &at, option);
        assert_eq!(super::super::history_ui::typed_text(&key.logical, mods), Some("@"));
        let bind = |b| [(keymap::parse_trigger("alt+l").unwrap(), b)];
        assert_eq!(shortcut_key(&bind(keymap::Binding::Ignore), &at, option).1, option, "the keybind still sees Alt");
        assert!(!shortcut_key(&bind(keymap::Binding::Unbind), &at, option).1.alt, "unbind leaves the text");
    }
}

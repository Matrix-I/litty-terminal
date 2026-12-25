//! Event translation from NSEvent to WindowEvent and KeyInput.

#![deny(clippy::undocumented_unsafe_blocks)]

use std::cell::Cell;
use std::ffi::c_void;

use crate::platform::gui::{ButtonState, MouseButton, PhysicalPosition, ScrollDelta, TouchPhase, WindowEvent};
use crate::platform::input::{Key, KeyCode, KeyInput, KeyLocation, Mods, NamedKey, PhysicalKey};
use crate::platform::macos::objc::*;
use crate::platform::OptionAsAlt;

/// Where `event` happened, in the coordinates of `view` (flipped: (0, 0) is its
/// top-left corner), so it lines up with the terminal grid, tab bar and scrollbars.
///
/// An event without a window (the pointer was over no window of ours when it was
/// generated) carries screen coordinates in `locationInWindow`; it is first moved
/// into `win`, the window it is being delivered to.
///
/// # Safety
/// `event` is a live mouse or scroll `NSEvent`; `win` is nil or a live `NSWindow`; `view` is nil or a live `NSView` in `win`. Called on the main thread (view coordinate conversion is main-thread only).
unsafe fn location_in_view(event: Id, win: Id, view: Id) -> NSPoint {
    // SAFETY: receivers are live or nil per this fn's contract; nil view returns before converting, and win is messaged only when non-nil; each selector's signature matches (NSPoint in and out, nil fromView: means window coordinates).
    unsafe {
        let mut loc = msg_send!(event, c"locationInWindow"; -> NSPoint);
        if view.is_null() {
            return loc;
        }
        let event_window = msg_send!(event, c"window"; -> Id);
        if event_window.is_null() && !win.is_null() {
            loc = msg_send!(win, c"convertPointFromScreen:", loc => NSPoint; -> NSPoint);
        }
        msg_send!(view, c"convertPoint:fromView:", loc => NSPoint, std::ptr::null_mut::<c_void>() => Id; -> NSPoint)
    }
}

/// The button an `NSEvent` names by its `buttonNumber`. AppKit counts the side
/// buttons on from 3 (back), X11, whose numbers applications know, from 8.
fn mouse_button(number: isize) -> MouseButton {
    match number {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Side(8),
        4 => MouseButton::Side(9),
        5 => MouseButton::Side(10),
        6 => MouseButton::Side(11),
        _ => MouseButton::Other,
    }
}

/// Buttons whose last press was outside the content view, one bit per
/// `buttonNumber`. There is one pointer, so one set for all windows.
///
/// The title bar and the frame around the content belong to AppKit, which may
/// or may not pass on the release that follows (a window drag keeps it).
#[derive(Clone, Copy, Default)]
struct OutsidePresses(u32);

impl OutsidePresses {
    fn bit(button: isize) -> u32 {
        u32::try_from(button).ok().and_then(|b| 1u32.checked_shl(b)).unwrap_or(0)
    }

    /// Whether the app gets this press.
    fn press(&mut self, button: isize, inside: bool) -> bool {
        self.0 &= !Self::bit(button);
        if !inside {
            self.0 |= Self::bit(button);
        }
        inside
    }

    /// Whether the app gets this release: wherever it is, unless it did not get
    /// the press.
    fn release(&mut self, button: isize) -> bool {
        let outside = self.0 & Self::bit(button) != 0;
        self.0 &= !Self::bit(button);
        !outside
    }
}

thread_local! {
    /// Set and read on the main thread.
    static OUTSIDE_PRESSES: Cell<OutsidePresses> = const { Cell::new(OutsidePresses(0)) };
}

/// Whether `pt`, in the coordinates of `view`, is in it. True for a nil view.
///
/// # Safety
/// `view` is nil or a live, flipped `NSView`, on the main thread.
unsafe fn is_in_view(pt: NSPoint, view: Id) -> bool {
    if view.is_null() {
        return true;
    }
    // SAFETY: view is live per this fn's contract; bounds takes no arguments and returns an NSRect.
    let bounds = unsafe { msg_send!(view, c"bounds"; -> NSRect) };
    (bounds.x..bounds.x + bounds.w).contains(&pt.x) && (bounds.y..bounds.y + bounds.h).contains(&pt.y)
}

/// Process a pointer or modifier `NSEvent` delivered to `win`, converting it to
/// one or more `WindowEvent`s and invoking `emit`.
///
/// Key events are not handled here: they go through AppKit to `LittyView`, which
/// runs them through the input method first (see `view.rs`).
///
/// # Safety
/// `event` is a live `NSEvent`; `win` is nil or the live `NSWindow` it is delivered to, and `view` is nil or that window's content view. Called on the main thread.
pub unsafe fn process_ns_event<F: FnMut(WindowEvent)>(
    event: Id,
    win: Id,
    view: Id,
    scale: f64,
    mut emit: F,
) {
    // SAFETY: receivers live per this fn's contract; type-specific selectors (scrollingDeltaY, hasPreciseScrollingDeltas, phase, momentumPhase) are sent only for scroll events and buttonNumber only for mouse buttons, is_in_view gets the view of this contract (LittyView is flipped), and location_in_view is called only for mouse and scroll types, meeting its contract; hasPreciseScrollingDeltas's BOOL is read by msg_send! as a signed char, so any non-zero value is YES.
    unsafe {
        let event_type = msg_send!(event, c"type"; -> usize);
        match event_type {
            // NSLeftMouseDown = 1, NSRightMouseDown = 3, NSOtherMouseDown = 25
            1 | 3 | 25 => {
                let pt = location_in_view(event, win, view);
                let number = msg_send!(event, c"buttonNumber"; -> isize);
                let mut presses = OUTSIDE_PRESSES.get();
                let deliver = presses.press(number, is_in_view(pt, view));
                OUTSIDE_PRESSES.set(presses);
                if !deliver {
                    return;
                }
                let pos = PhysicalPosition::new(pt.x * scale, pt.y * scale);
                emit(WindowEvent::CursorMoved(pos));

                let button = mouse_button(number);
                emit(WindowEvent::MouseInput { state: ButtonState::Pressed, button });
            }
            // NSLeftMouseUp = 2, NSRightMouseUp = 4, NSOtherMouseUp = 26
            2 | 4 | 26 => {
                let number = msg_send!(event, c"buttonNumber"; -> isize);
                let mut presses = OUTSIDE_PRESSES.get();
                let deliver = presses.release(number);
                OUTSIDE_PRESSES.set(presses);
                if !deliver {
                    return;
                }
                let pt = location_in_view(event, win, view);
                let pos = PhysicalPosition::new(pt.x * scale, pt.y * scale);
                emit(WindowEvent::CursorMoved(pos));

                let button = mouse_button(number);
                emit(WindowEvent::MouseInput { state: ButtonState::Released, button });
            }
            // NSMouseMoved = 5, NSLeftMouseDragged = 6, NSRightMouseDragged = 7, NSOtherMouseDragged = 27
            5 | 6 | 7 | 27 => {
                let pt = location_in_view(event, win, view);
                let pos = PhysicalPosition::new(pt.x * scale, pt.y * scale);
                emit(WindowEvent::CursorMoved(pos));
            }
            // NSScrollWheel = 22
            22 => {
                let pt = location_in_view(event, win, view);
                let pos = PhysicalPosition::new(pt.x * scale, pt.y * scale);
                emit(WindowEvent::CursorMoved(pos));

                let dy = msg_send!(event, c"scrollingDeltaY"; -> f64);
                let has_prec = msg_send!(event, c"hasPreciseScrollingDeltas"; -> bool);
                let delta = if has_prec {
                    ScrollDelta::Pixels(PhysicalPosition::new(0.0, dy * scale))
                } else {
                    ScrollDelta::Lines { y: dy as f32 }
                };
                let phase = msg_send!(event, c"phase"; -> usize);
                let momentum = msg_send!(event, c"momentumPhase"; -> usize);
                emit(WindowEvent::MouseWheel { delta, phase: scroll_phase(phase, momentum) });
            }
            // NSFlagsChanged = 12
            12 => {
                let flags = msg_send!(event, c"modifierFlags"; -> usize);
                let mods = convert_modifier_flags(flags);
                emit(WindowEvent::ModifiersChanged(mods));
            }
            _ => {}
        }
    }
}

/// `NSEventPhase` bits.
const PHASE_BEGAN: usize = 1;
const PHASE_ENDED: usize = 8;
const PHASE_CANCELLED: usize = 16;
const PHASE_MAY_BEGIN: usize = 32;

/// Gesture phase of a scroll event from its `phase` and `momentumPhase`
/// (as winit mapped them), so a new gesture drops the previous one's
/// fractional remainder.
fn scroll_phase(phase: usize, momentum: usize) -> TouchPhase {
    let map = |p: usize| {
        if p & (PHASE_MAY_BEGIN | PHASE_BEGAN) != 0 {
            Some(TouchPhase::Started)
        } else if p & (PHASE_ENDED | PHASE_CANCELLED) != 0 {
            Some(TouchPhase::Ended)
        } else {
            None
        }
    };
    map(momentum).or_else(|| map(phase)).unwrap_or(TouchPhase::Moved)
}

/// `NSEventModifierFlagCommand`.
pub(super) const MODIFIER_COMMAND: usize = 1 << 20;
/// `NSEventModifierFlagControl` and `NSEventModifierFlagOption`.
const MODIFIER_CONTROL: usize = 1 << 18;
const MODIFIER_OPTION: usize = 1 << 19;
/// Device-dependent bits naming the Option key held (`NX_DEVICELALTKEYMASK`, `NX_DEVICERALTKEYMASK`).
const LEFT_OPTION: usize = 0x20;
const RIGHT_OPTION: usize = 0x40;

thread_local! {
    /// `macos-option-as-alt`, set and read on the main thread.
    static OPTION_AS_ALT: Cell<OptionAsAlt> = const { Cell::new(OptionAsAlt::Off) };
}

pub fn set_option_as_alt(setting: OptionAsAlt) {
    OPTION_AS_ALT.set(setting);
}

pub(super) fn option_as_alt() -> OptionAsAlt {
    OPTION_AS_ALT.get()
}

/// Whether the Option key held in `flags` acts as Alt.
fn option_is_alt(flags: usize, setting: OptionAsAlt) -> bool {
    flags & MODIFIER_OPTION != 0
        && match setting {
            OptionAsAlt::Off => false,
            OptionAsAlt::Both => true,
            OptionAsAlt::Left => flags & LEFT_OPTION != 0,
            OptionAsAlt::Right => flags & RIGHT_OPTION != 0,
        }
}

/// Where a key press goes first.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyRoute {
    /// Through the input method, which may use it (Telex, CJK, dead keys).
    InputMethod,
    /// Straight to the terminal: the key is never text.
    Direct,
    /// Like `Direct`, once the text being composed has been accepted.
    CommitThenDirect,
}

/// Route a key press. Cmd shortcuts are never text (the menu has already had its
/// chance), nor is Option as Alt, which would start a dead key (US Option+E).
/// `composing`: there is marked text, which is accepted before such a key acts:
/// Cmd+V pastes after the word, Cmd+T leaves it in its own shell.
pub(super) fn key_route(flags: usize, setting: OptionAsAlt, composing: bool) -> KeyRoute {
    if flags & MODIFIER_COMMAND == 0 && !option_is_alt(flags, setting) {
        KeyRoute::InputMethod
    } else if composing {
        KeyRoute::CommitThenDirect
    } else {
        KeyRoute::Direct
    }
}

/// What a key press becomes once the input method has seen it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyDownOutcome {
    /// An ordinary key: deliver it as `WindowEvent::Key`.
    Key,
    /// The input method replaced the key with other text, without composing.
    Commit(String),
    /// The input method used the key (composition started, went on or was committed).
    Nothing,
}

/// Decide what a key press turns into after `interpretKeyEvents:`.
///
/// `composing_before` / `composing_after`: whether there was marked (preedit) text
/// before and after the input method handled the key. `inserted`: text inserted
/// while nothing was being composed. `characters`: the key event's own text.
/// `command`: the input method asked for an editing command (`insertNewline:`,
/// `deleteBackward:`, `moveLeft:` ...), meaning the key is not text.
pub(super) fn key_down_outcome(
    composing_before: bool,
    composing_after: bool,
    inserted: Option<String>,
    characters: Option<&str>,
    command: bool,
) -> KeyDownOutcome {
    if composing_after {
        return KeyDownOutcome::Nothing;
    }
    if composing_before {
        // The composition was committed (or cancelled) by this key; its text
        // already went out as `Ime::Commit`. A key the input method passes on
        // after committing (Enter in some layouts) still reaches the terminal.
        return if command { KeyDownOutcome::Key } else { KeyDownOutcome::Nothing };
    }
    match inserted {
        Some(text) if Some(text.as_str()) != characters => KeyDownOutcome::Commit(text),
        _ => KeyDownOutcome::Key,
    }
}

pub fn convert_modifier_flags(flags: usize) -> Mods {
    Mods {
        // NSEventModifierFlagControl = 1 << 18
        ctrl: (flags & (1 << 18)) != 0,
        // NSEventModifierFlagOption = 1 << 19
        alt: (flags & (1 << 19)) != 0,
        // NSEventModifierFlagShift = 1 << 17
        shift: (flags & (1 << 17)) != 0,
        // NSEventModifierFlagCommand = 1 << 20
        sup: (flags & (1 << 20)) != 0,
    }
}

/// The logical key of a non-named key event.
///
/// With Control held, AppKit's `characters` is already the control character
/// (Ctrl+C gives "\u{3}"), which neither shortcut matching nor the terminal
/// encoder recognise; the key underneath (`charactersIgnoringModifiers`) is what
/// they expect, matching the Linux backend.
pub(super) fn character_key(characters: Option<&str>, characters_ignoring_modifiers: Option<&str>) -> Key {
    let Some(s) = characters.filter(|s| !s.is_empty()) else {
        return Key::Unidentified;
    };
    if s.chars().all(|c| c.is_ascii_control())
        && let Some(base) = characters_ignoring_modifiers.filter(|b| !b.is_empty())
    {
        return Key::Character(base.into());
    }
    Key::Character(s.into())
}

/// AppKit's Private Use range for function keys (`NSUpArrowFunctionKey` ...
/// `NSModeSwitchFunctionKey`, reserved up to U+F8FF).
const APPKIT_FUNCTION_KEYS: std::ops::RangeInclusive<char> = '\u{f700}'..='\u{f8ff}';

/// The text a key event types: none for function keys, whose `characters` are
/// AppKit's Private Use codes rather than text (the Linux backend reports none
/// either). Encoders send text as is, so keeping them broke arrows under the
/// Kitty keyboard protocol.
pub(super) fn key_text(characters: Option<String>) -> Option<String> {
    characters.filter(|s| !s.chars().any(|c| APPKIT_FUNCTION_KEYS.contains(&c)))
}

/// The position of a key, from its `kVK_ANSI_*` virtual key code.
fn physical_key(key_code: u16) -> PhysicalKey {
    match key_code {
        0 => PhysicalKey::Code(KeyCode::KeyA),
        11 => PhysicalKey::Code(KeyCode::KeyB),
        8 => PhysicalKey::Code(KeyCode::KeyC),
        2 => PhysicalKey::Code(KeyCode::KeyD),
        14 => PhysicalKey::Code(KeyCode::KeyE),
        3 => PhysicalKey::Code(KeyCode::KeyF),
        5 => PhysicalKey::Code(KeyCode::KeyG),
        4 => PhysicalKey::Code(KeyCode::KeyH),
        34 => PhysicalKey::Code(KeyCode::KeyI),
        38 => PhysicalKey::Code(KeyCode::KeyJ),
        40 => PhysicalKey::Code(KeyCode::KeyK),
        37 => PhysicalKey::Code(KeyCode::KeyL),
        46 => PhysicalKey::Code(KeyCode::KeyM),
        45 => PhysicalKey::Code(KeyCode::KeyN),
        31 => PhysicalKey::Code(KeyCode::KeyO),
        35 => PhysicalKey::Code(KeyCode::KeyP),
        12 => PhysicalKey::Code(KeyCode::KeyQ),
        15 => PhysicalKey::Code(KeyCode::KeyR),
        1 => PhysicalKey::Code(KeyCode::KeyS),
        17 => PhysicalKey::Code(KeyCode::KeyT),
        32 => PhysicalKey::Code(KeyCode::KeyU),
        9 => PhysicalKey::Code(KeyCode::KeyV),
        13 => PhysicalKey::Code(KeyCode::KeyW),
        7 => PhysicalKey::Code(KeyCode::KeyX),
        16 => PhysicalKey::Code(KeyCode::KeyY),
        6 => PhysicalKey::Code(KeyCode::KeyZ),
        18 => PhysicalKey::Code(KeyCode::Digit1),
        19 => PhysicalKey::Code(KeyCode::Digit2),
        20 => PhysicalKey::Code(KeyCode::Digit3),
        21 => PhysicalKey::Code(KeyCode::Digit4),
        23 => PhysicalKey::Code(KeyCode::Digit5),
        22 => PhysicalKey::Code(KeyCode::Digit6),
        26 => PhysicalKey::Code(KeyCode::Digit7),
        28 => PhysicalKey::Code(KeyCode::Digit8),
        25 => PhysicalKey::Code(KeyCode::Digit9),
        29 => PhysicalKey::Code(KeyCode::Digit0),
        24 => PhysicalKey::Code(KeyCode::Equal),
        27 => PhysicalKey::Code(KeyCode::Minus),
        30 => PhysicalKey::Code(KeyCode::BracketRight),
        33 => PhysicalKey::Code(KeyCode::BracketLeft),
        39 => PhysicalKey::Code(KeyCode::Quote),
        41 => PhysicalKey::Code(KeyCode::Semicolon),
        42 => PhysicalKey::Code(KeyCode::Backslash),
        43 => PhysicalKey::Code(KeyCode::Comma),
        44 => PhysicalKey::Code(KeyCode::Slash),
        47 => PhysicalKey::Code(KeyCode::Period),
        50 => PhysicalKey::Code(KeyCode::Backquote),
        49 => PhysicalKey::Code(KeyCode::Space),
        other => PhysicalKey::Code(KeyCode::Other(other as u32)),
    }
}

/// The key press an `NSEvent` describes; the caller fills in `pressed` and `repeat`.
fn key_input(
    key_code: u16,
    flags: usize,
    characters: Option<String>,
    unshifted_text: Option<String>,
    setting: OptionAsAlt,
) -> KeyInput {
    // With Ctrl or Cmd, Option is one more modifier of a chord either way.
    let option_only = flags & MODIFIER_OPTION != 0 && flags & (MODIFIER_CONTROL | MODIFIER_COMMAND) == 0;
    let is_alt = option_is_alt(flags, setting);
    let text = if option_only && is_alt { unshifted_text.clone() } else { characters };
    let (logical, named) = match key_code {
        36 => (Key::Named(NamedKey::Enter), Some(NamedKey::Enter)),
        48 => (Key::Named(NamedKey::Tab), Some(NamedKey::Tab)),
        49 => (Key::Named(NamedKey::Space), Some(NamedKey::Space)),
        51 => (Key::Named(NamedKey::Backspace), Some(NamedKey::Backspace)),
        53 => (Key::Named(NamedKey::Escape), Some(NamedKey::Escape)),
        117 => (Key::Named(NamedKey::Delete), Some(NamedKey::Delete)),
        115 => (Key::Named(NamedKey::Home), Some(NamedKey::Home)),
        119 => (Key::Named(NamedKey::End), Some(NamedKey::End)),
        116 => (Key::Named(NamedKey::PageUp), Some(NamedKey::PageUp)),
        121 => (Key::Named(NamedKey::PageDown), Some(NamedKey::PageDown)),
        126 => (Key::Named(NamedKey::ArrowUp), Some(NamedKey::ArrowUp)),
        125 => (Key::Named(NamedKey::ArrowDown), Some(NamedKey::ArrowDown)),
        123 => (Key::Named(NamedKey::ArrowLeft), Some(NamedKey::ArrowLeft)),
        124 => (Key::Named(NamedKey::ArrowRight), Some(NamedKey::ArrowRight)),
        122 => (Key::Named(NamedKey::F1), Some(NamedKey::F1)),
        120 => (Key::Named(NamedKey::F2), Some(NamedKey::F2)),
        99 => (Key::Named(NamedKey::F3), Some(NamedKey::F3)),
        118 => (Key::Named(NamedKey::F4), Some(NamedKey::F4)),
        96 => (Key::Named(NamedKey::F5), Some(NamedKey::F5)),
        97 => (Key::Named(NamedKey::F6), Some(NamedKey::F6)),
        98 => (Key::Named(NamedKey::F7), Some(NamedKey::F7)),
        100 => (Key::Named(NamedKey::F8), Some(NamedKey::F8)),
        101 => (Key::Named(NamedKey::F9), Some(NamedKey::F9)),
        109 => (Key::Named(NamedKey::F10), Some(NamedKey::F10)),
        103 => (Key::Named(NamedKey::F11), Some(NamedKey::F11)),
        111 => (Key::Named(NamedKey::F12), Some(NamedKey::F12)),
        _ => (character_key(text.as_deref(), unshifted_text.as_deref()), None),
    };

    let unshifted = if let Some(n) = named {
        Key::Named(n)
    } else if let Some(ref s) = unshifted_text {
        if !s.is_empty() {
            Key::Character(s.clone())
        } else {
            logical.clone()
        }
    } else {
        logical.clone()
    };

    let text = key_text(text);
    KeyInput {
        composed: option_only && !is_alt && named.is_none() && text.as_ref().is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control)),
        layout_c: None,
        logical,
        unshifted,
        physical: physical_key(key_code),
        location: KeyLocation::Standard,
        text,
        pressed: true,
        repeat: false,
    }
}

/// Whether `event` is a key-down that AppKit sends because the key is held.
///
/// # Safety
/// `event` is null or a live `NSEvent`.
unsafe fn is_key_repeat(event: Id) -> bool {
    const NS_EVENT_TYPE_KEY_DOWN: usize = 10;
    // SAFETY: per this fn's contract; `isARepeat` is only sent to a key-down,
    // as other event types raise an exception for it.
    unsafe {
        !event.is_null()
            && msg_send!(event, c"type"; -> usize) == NS_EVENT_TYPE_KEY_DOWN
            && msg_send!(event, c"isARepeat"; -> bool)
    }
}

/// Whether the event AppKit is handling is a key repeat: how a menu action or
/// window selector learns that a held key equivalent sent it.
///
/// # Safety
/// Called on the main thread.
pub(in crate::platform::macos) unsafe fn current_event_is_key_repeat() -> bool {
    // SAFETY: `NSApp.currentEvent` is nil or a live event on the main thread.
    unsafe {
        shared_application().is_some_and(|app| is_key_repeat(msg_send!(app, c"currentEvent"; -> Id)))
    }
}

/// The `KeyInput` for a key-down (`pressed`) or key-up `event`.
///
/// # Safety
/// `event` is a live key-down or key-up `NSEvent`: `keyCode`, `isARepeat` and `characters` raise an Objective-C exception on other event types, which cannot unwind through Rust.
pub(super) unsafe fn convert_key_event(event: Id, pressed: bool) -> KeyInput {
    // SAFETY: event is a live key event per this fn's contract, so keyCode, modifierFlags, isARepeat (sent only when pressed; its BOOL is read by msg_send! as a signed char, so any non-zero value is YES) and both characters selectors are valid; a nil string gives None in ns_string_to_string.
    unsafe {
        let key_code = msg_send!(event, c"keyCode"; -> u16);
        let flags = msg_send!(event, c"modifierFlags"; -> usize);
        let is_repeat = if pressed {
            msg_send!(event, c"isARepeat"; -> bool)
        } else {
            false
        };

        let characters_obj = msg_send!(event, c"characters"; -> Id);
        let text = ns_string_to_string(characters_obj);

        let characters_ignoring_modifiers_obj = msg_send!(event, c"charactersIgnoringModifiers"; -> Id);
        let unshifted_text = ns_string_to_string(characters_ignoring_modifiers_obj);

        KeyInput { pressed, repeat: is_repeat, ..key_input(key_code, flags, text, unshifted_text, option_as_alt()) }
    }
}

/// Run by the `native_activation` executable: `NSWindow` needs the main thread.
/// The window is never shown, and AppKit does not see the events.
#[cfg(test)]
pub(crate) fn assert_a_press_outside_the_content_view_is_not_delivered() {
    use crate::platform::gui::{LogicalSize, WindowSpec};
    const DOWN: [usize; 2] = [1, 3];
    const UP: [usize; 2] = [2, 4];
    const HEIGHT: f64 = 400.0;
    let window = super::window::NativeWindow::create(&WindowSpec {
        title: "presses", decorations: true, visible: false, transparent: false,
        inner_size: LogicalSize::new(600.0, HEIGHT), position: None,
    })
    .expect("window");
    // Whether the app gets the `event_type` at `(x, y)` of the window, y up.
    let delivered = |event_type: usize, x: f64, y: f64| {
        let mut seen = Vec::new();
        // SAFETY: main thread per the harness; the event's selector has the signature Apple documents and a nil context is allowed; the window and its view outlive the call.
        unsafe {
            let event = msg_send!(
                class(c"NSEvent").unwrap(),
                c"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
                event_type => usize,
                NSPoint { x, y } => NSPoint,
                0usize => usize,
                0.0f64 => f64,
                msg_send!(window.ns_window(), c"windowNumber"; -> isize) => isize,
                std::ptr::null_mut::<c_void>() => Id,
                0isize => isize,
                1isize => isize,
                1.0f32 => f32
                ; -> Id
            );
            process_ns_event(event, window.ns_window(), window.ns_view(), 1.0, |e| seen.push(e));
        }
        seen.iter().any(|e| matches!(e, WindowEvent::MouseInput { .. }))
    };
    let title_bar = HEIGHT + 10.0;
    for (down, up) in DOWN.into_iter().zip(UP) {
        assert!(!delivered(down, 200.0, title_bar), "a press on the title bar");
        assert!(!delivered(up, 200.0, title_bar), "its release");
        assert!(!delivered(down, 200.0, title_bar) && !delivered(up, 200.0, 200.0), "released inside");
        assert!(!delivered(down, -2.0, 200.0) && !delivered(up, -2.0, 200.0), "the resize edge");
        assert!(delivered(down, 200.0, HEIGHT - 1.0), "the first row, or the tab bar");
        assert!(delivered(up, 200.0, title_bar), "a drag that ended outside");
        // AppKit kept the release of a window drag.
        assert!(!delivered(down, 200.0, title_bar));
        assert!(delivered(down, 200.0, 200.0) && delivered(up, 200.0, 200.0), "the next click");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_buttons_are_not_the_middle_button() {
        use MouseButton::{Left, Middle, Other, Right, Side};
        let buttons = [0, 1, 2, 3, 4, 5, 6, 7].map(mouse_button);
        assert_eq!(buttons, [Left, Right, Middle, Side(8), Side(9), Side(10), Side(11), Other]);
    }

    #[test]
    fn a_release_follows_the_press_of_its_own_button() {
        let mut presses = OutsidePresses::default();
        assert!(!presses.press(0, false));
        assert!(presses.press(1, true), "another button, in the content");
        assert!(presses.release(1));
        assert!(!presses.release(0));
        assert!(presses.release(0), "forgotten once released");
        assert!(!presses.press(40, false) && presses.release(40), "a number without a bit");
    }

    #[test]
    fn function_keys_type_no_text() {
        // AppKit spells arrows, F-keys, Home/End, PageUp/Down and Forward Delete
        // as Private Use characters; reported as text, the Kitty encoder sent
        // them as is instead of `CSI A` (arrows dead in Claude Code's pickers).
        assert_eq!(key_text(Some("\u{f700}".into())), None, "Up");
        assert_eq!(key_text(Some("\u{f703}".into())), None, "Right");
        assert_eq!(key_text(Some("\u{f704}".into())), None, "F1");
        assert_eq!(key_text(Some("\u{f728}".into())), None, "Forward Delete");
        assert_eq!(key_text(Some("\u{f8ff}".into())), None, "end of the range");
    }

    #[test]
    fn typed_text_is_kept() {
        assert_eq!(key_text(Some("a".into())), Some("a".into()));
        assert_eq!(key_text(Some("ç".into())), Some("ç".into()));
        assert_eq!(key_text(Some("\r".into())), Some("\r".into()), "Enter keeps its text");
        assert_eq!(key_text(Some("\u{f6ff}".into())), Some("\u{f6ff}".into()), "just below the range");
        assert_eq!(key_text(Some("\u{f900}".into())), Some("\u{f900}".into()), "just above the range");
        assert_eq!(key_text(None), None);
    }

    #[test]
    fn ctrl_letter_resolves_to_the_letter_not_its_control_character() {
        // AppKit reports Ctrl+C as `characters` "\u{3}"; the keymap expects "c".
        assert_eq!(character_key(Some("\u{3}"), Some("c")), Key::Character("c".into()));
        assert_eq!(character_key(Some("\u{1b}"), Some("[")), Key::Character("[".into()), "Ctrl+[");
        assert_eq!(character_key(Some("\u{1f}"), Some("-")), Key::Character("-".into()), "Ctrl+-");
    }

    #[test]
    fn printable_characters_keep_the_layout_text() {
        assert_eq!(character_key(Some("a"), Some("a")), Key::Character("a".into()));
        assert_eq!(character_key(Some("A"), Some("A")), Key::Character("A".into()));
        assert_eq!(character_key(Some("ç"), Some("c")), Key::Character("ç".into()), "Option+C");
    }

    #[test]
    fn a_control_character_without_a_base_key_stays_as_is() {
        assert_eq!(character_key(Some("\u{3}"), None), Key::Character("\u{3}".into()));
        assert_eq!(character_key(Some("\u{3}"), Some("")), Key::Character("\u{3}".into()));
        assert_eq!(character_key(None, Some("c")), Key::Unidentified);
        assert_eq!(character_key(Some(""), None), Key::Unidentified);
    }

    #[test]
    fn a_plain_key_is_delivered_as_a_key() {
        assert_eq!(key_down_outcome(false, false, Some("a".into()), Some("a"), false), KeyDownOutcome::Key);
        assert_eq!(key_down_outcome(false, false, None, Some("\r"), true), KeyDownOutcome::Key, "Enter: insertNewline:");
        assert_eq!(key_down_outcome(false, false, None, Some("\u{f702}"), true), KeyDownOutcome::Key, "arrow: moveLeft:");
        assert_eq!(key_down_outcome(false, false, None, None, false), KeyDownOutcome::Key, "nothing asked for");
    }

    #[test]
    fn a_key_used_by_the_input_method_is_not_delivered() {
        // Telex: "a" starts a composition, "a" again turns it into "â".
        assert_eq!(key_down_outcome(false, true, None, Some("a"), false), KeyDownOutcome::Nothing);
        assert_eq!(key_down_outcome(true, true, None, Some("a"), false), KeyDownOutcome::Nothing);
        // Space commits "â" (sent as `Ime::Commit` by `insertText:`).
        assert_eq!(key_down_outcome(true, false, None, Some(" "), false), KeyDownOutcome::Nothing);
        // Backspace removing the last composed letter.
        assert_eq!(key_down_outcome(true, false, None, Some("\u{7f}"), false), KeyDownOutcome::Nothing);
    }

    #[test]
    fn a_command_after_a_commit_still_reaches_the_terminal() {
        assert_eq!(key_down_outcome(true, false, None, Some("\r"), true), KeyDownOutcome::Key);
    }

    #[test]
    fn text_replaced_without_composing_is_committed() {
        assert_eq!(
            key_down_outcome(false, false, Some("ê".into()), Some("e"), false),
            KeyDownOutcome::Commit("ê".into())
        );
    }

    #[test]
    fn test_convert_modifier_flags() {
        // NSEventModifierFlagControl = 1 << 18
        // NSEventModifierFlagOption = 1 << 19
        // NSEventModifierFlagShift = 1 << 17
        // NSEventModifierFlagCommand = 1 << 20
        let mods_none = convert_modifier_flags(0);
        assert!(!mods_none.ctrl && !mods_none.alt && !mods_none.shift && !mods_none.sup);

        let mods_cmd_shift = convert_modifier_flags((1 << 20) | (1 << 17));
        assert!(mods_cmd_shift.sup);
        assert!(mods_cmd_shift.shift);
        assert!(!mods_cmd_shift.ctrl);
        assert!(!mods_cmd_shift.alt);

        let mods_all = convert_modifier_flags((1 << 18) | (1 << 19) | (1 << 17) | (1 << 20));
        assert!(mods_all.ctrl && mods_all.alt && mods_all.shift && mods_all.sup);
    }

    #[test]
    fn scroll_phase_follows_gesture_then_momentum() {
        const CHANGED: usize = 4;
        assert_eq!(scroll_phase(0, 0), TouchPhase::Moved, "mouse wheel without phases");
        assert_eq!(scroll_phase(PHASE_MAY_BEGIN, 0), TouchPhase::Started);
        assert_eq!(scroll_phase(PHASE_BEGAN, 0), TouchPhase::Started);
        assert_eq!(scroll_phase(CHANGED, 0), TouchPhase::Moved);
        assert_eq!(scroll_phase(PHASE_ENDED, 0), TouchPhase::Ended);
        assert_eq!(scroll_phase(PHASE_CANCELLED, 0), TouchPhase::Ended);
        assert_eq!(scroll_phase(0, PHASE_BEGAN), TouchPhase::Started, "momentum start");
        assert_eq!(scroll_phase(0, CHANGED), TouchPhase::Moved);
        assert_eq!(scroll_phase(0, PHASE_ENDED), TouchPhase::Ended);
    }

    #[test]
    fn punctuation_keys_have_a_position() {
        let codes = [24, 27, 30, 33, 39, 41, 42, 43, 44, 47, 50].map(|c| physical_key(c).code());
        use KeyCode::*;
        let expected = [Equal, Minus, BracketRight, BracketLeft, Quote, Semicolon, Backslash, Comma, Slash, Period, Backquote];
        assert_eq!(codes, expected.map(Some));
        assert_eq!(physical_key(8), PhysicalKey::Code(KeyC));
        assert_eq!(physical_key(10), PhysicalKey::Code(Other(10)), "ISO section key");
    }

    const OPTION: usize = MODIFIER_OPTION;

    #[test]
    fn option_is_alt_on_the_configured_side() {
        use OptionAsAlt::{Both, Left, Off, Right};
        let sides = |flags| [Off, Both, Left, Right].map(|s| option_is_alt(flags, s));
        assert_eq!(sides(OPTION | LEFT_OPTION), [false, true, true, false]);
        assert_eq!(sides(OPTION | RIGHT_OPTION), [false, true, false, true]);
        assert_eq!(sides(OPTION | LEFT_OPTION | RIGHT_OPTION), [false, true, true, true]);
        assert_eq!(sides(OPTION), [false, true, false, false], "no side reported");
        assert_eq!(sides(0), [false; 4]);
    }

    #[test]
    fn option_as_alt_skips_the_input_method_and_accepts_a_composition() {
        use KeyRoute::{CommitThenDirect, Direct, InputMethod};
        let route = |flags, composing| key_route(flags, OptionAsAlt::Both, composing);
        assert_eq!(route(OPTION, false), Direct, "US Option+E must not start a dead key");
        assert_eq!(route(OPTION, true), CommitThenDirect, "Option+B after a Telex word");
        assert_eq!([route(0, false), route(0, true)], [InputMethod, InputMethod]);
        assert_eq!(route(MODIFIER_COMMAND | OPTION, false), Direct);
        for composing in [false, true] {
            assert_eq!(key_route(OPTION, OptionAsAlt::Off, composing), InputMethod);
            assert_eq!(key_route(OPTION | RIGHT_OPTION, OptionAsAlt::Left, composing), InputMethod, "the other side");
        }
    }

    /// Passed on alone, the key is dropped: the app takes no key while text is
    /// being composed.
    #[test]
    fn a_cmd_shortcut_accepts_a_composition_first() {
        for setting in [OptionAsAlt::Off, OptionAsAlt::Both] {
            for flags in [MODIFIER_COMMAND, MODIFIER_COMMAND | OPTION, MODIFIER_COMMAND | MODIFIER_CONTROL] {
                assert_eq!(key_route(flags, setting, false), KeyRoute::Direct, "{flags:#x}");
                assert_eq!(key_route(flags, setting, true), KeyRoute::CommitThenDirect, "{flags:#x}: Cmd+T after a Telex word");
            }
        }
    }

    #[test]
    fn option_composes_text_or_acts_as_alt() {
        let key = |code, flags, chars: &str, base: &str, setting| {
            let k = key_input(code, flags, Some(chars.into()), Some(base.into()), setting);
            (k.logical, k.text, k.composed)
        };
        let typed = |s: &str, composed| (Key::Character(s.into()), Some(s.to_string()), composed);
        const CONTROL: usize = 1 << 18;
        assert_eq!(key(11, OPTION, "\u{222b}", "b", OptionAsAlt::Off), typed("\u{222b}", true));
        assert_eq!(key(11, OPTION, "\u{222b}", "b", OptionAsAlt::Both), typed("b", false));
        assert_eq!(key(14, OPTION, "", "e", OptionAsAlt::Both), typed("e", false), "dead key");
        assert_eq!(key(11, 0, "b", "b", OptionAsAlt::Both), typed("b", false), "no Option");
        // Ctrl and Cmd make a chord whatever the setting.
        assert!(!key(11, OPTION | CONTROL, "\u{2}", "b", OptionAsAlt::Off).2);
        assert_eq!(key(11, OPTION | CONTROL, "\u{2}", "b", OptionAsAlt::Off).0, Key::Character("b".into()));
        assert!(!key(11, OPTION | MODIFIER_COMMAND, "\u{222b}", "b", OptionAsAlt::Off).2);
        assert!(!key(76, OPTION, "\u{3}", "\u{3}", OptionAsAlt::Off).2, "Option+Keypad Enter types no text");
        // Named keys keep Alt: Option+Space and Option+Left.
        assert!(!key(49, OPTION, "\u{a0}", " ", OptionAsAlt::Off).2);
        assert!(!key(123, OPTION, "\u{f702}", "\u{f702}", OptionAsAlt::Off).2);
    }

    /// The Option+B press or release that AppKit builds for the left Option key,
    /// converted under `setting`.
    fn converted_option_b(setting: OptionAsAlt, pressed: bool) -> KeyInput {
        const NS_EVENT_KEY_DOWN: usize = 10;
        const NS_EVENT_KEY_UP: usize = 11;
        crate::platform::set_option_as_alt(setting);
        autoreleasepool(|| {
            // SAFETY: the signature is the one Apple documents for this NSEvent class method; both strings are live autoreleased NSStrings, a nil context is allowed, and the pool outlives the event, a live key event as convert_key_event requires.
            unsafe {
                let event = msg_send!(
                    class(c"NSEvent").unwrap(),
                    c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                    if pressed { NS_EVENT_KEY_DOWN } else { NS_EVENT_KEY_UP } => usize,
                    NSPoint { x: 0.0, y: 0.0 } => NSPoint,
                    OPTION | LEFT_OPTION => usize,
                    0.0f64 => f64,
                    0isize => isize,
                    std::ptr::null_mut::<c_void>() => Id,
                    ns_string("\u{222b}").unwrap() => Id,
                    ns_string("b").unwrap() => Id,
                    0i8 => i8,
                    11u16 => u16
                    ; -> Id
                );
                assert!(!event.is_null(), "AppKit built no key event");
                convert_key_event(event, pressed)
            }
        })
    }

    #[test]
    fn the_configured_option_setting_reaches_real_key_events() {
        for pressed in [true, false] {
            for (setting, text, composed) in [
                (OptionAsAlt::Off, "\u{222b}", true),
                (OptionAsAlt::Both, "b", false),
                (OptionAsAlt::Right, "\u{222b}", true),
                (OptionAsAlt::Left, "b", false),
            ] {
                let key = converted_option_b(setting, pressed);
                assert_eq!(
                    (key.logical, key.text.as_deref(), key.composed, key.pressed),
                    (Key::Character(text.into()), Some(text), composed, pressed),
                    "{setting:?}"
                );
            }
        }
    }

    #[test]
    fn only_a_held_key_down_is_a_key_repeat() {
        let repeat = |event_type: usize, is_repeat: bool| {
            autoreleasepool(|| {
                // SAFETY: the signature is the one Apple documents for this NSEvent class method; the strings are live autoreleased NSStrings, a nil context is allowed, and the pool outlives the event.
                unsafe {
                    let event = msg_send!(
                        class(c"NSEvent").unwrap(),
                        c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                        event_type => usize,
                        NSPoint { x: 0.0, y: 0.0 } => NSPoint,
                        (1usize << 18) | MODIFIER_COMMAND => usize, // Ctrl+Cmd
                        0.0f64 => f64,
                        0isize => isize,
                        std::ptr::null_mut::<c_void>() => Id,
                        ns_string("f").unwrap() => Id,
                        ns_string("f").unwrap() => Id,
                        i8::from(is_repeat) => i8,
                        3u16 => u16
                        ; -> Id
                    );
                    assert!(!event.is_null(), "AppKit built no key event");
                    is_key_repeat(event)
                }
            })
        };
        assert!(repeat(10, true), "held key-down");
        assert!(!repeat(10, false), "first key-down");
        assert!(!repeat(11, true), "key-up");
        // SAFETY: nil is allowed.
        assert!(!unsafe { is_key_repeat(std::ptr::null_mut()) }, "no current event");
    }
}

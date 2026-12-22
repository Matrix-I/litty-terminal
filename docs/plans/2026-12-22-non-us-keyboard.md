# Non-US Keyboard Layouts (RV-01, RV-02) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** Ctrl and Cmd/Super chords work on layouts that type no Latin letters, and on macOS Option types the layout's character unless `macos-option-as-alt` makes it Alt.
**Architecture:** Both fixes are pure decisions in `src/keymap.rs` that `src/app/keyboard.rs` applies before shortcut lookup and before encoding. The macOS backend decides, per key event, whether Option composed the text (`KeyInput::composed`), because only it sees the left/right modifier bits and the input method.
**Tech Stack:** Rust, AppKit through `msg_send!`; no new dependency.
**Branch:** `fix/non-us-keyboard`
**Plan review:** round 2: round 1 fixes confirmed (1 Critical, 6 Important); 1 new Important (Ctrl+Z on Devanagari and Bangla layouts) fixed as the reviewer proposed, with tests, and left to the whole-branch review: the maintainer asked to go on to the PR without stopping; rejected: none

## Amendments (whole-branch review, 2026-12-22)

These replace what the tasks below say:

- Keys that type ASCII punctuation or nothing (Greek and Hebrew `Q`, Devanagari `Z`): with Ctrl on macOS the layout's own control code, which AppKit leaves in the event's text, names the letter when it agrees with the US position (`ctrl_letter`). A control character no longer counts as non-Latin: that sent ESC for French `Ctrl+^`.
- Option as Alt during a composition accepts the word (`Ime::Accept`), then acts as Alt; `key_route` replaces `skips_input_method`.
- On two Latin layouts a punctuation key now follows the layout's own control code, where it sent nothing before: Kabyle-AZERTY `Ctrl+,` sends CR, and DVORAK-QWERTYCMD `Ctrl` with `;`, `'` or `,` sends the codes of Z, Q and W. One key event does not tell these from Greek `Q`.
- With Kitty flag 2 alone, releasing Ctrl before the letter still reports the letter typed (`CSI 1089;1:3u`): no chord is held by then.
- Press and release choose the key through one helper (`encoded_key`), so they agree with Kitty flag 2 alone.
- A test builds real `NSEvent`s to show that the setting reaches the key conversion. The calls at window creation and reload stay a manual check.

## Confirmed Requirements

- D1 (maintainer, 2026-12-22): Option types the layout's character by default; new key `macos-option-as-alt` = `false` (default), `true`, `left`, `right`, as in Ghostty.
- Maintainer, 2026-12-22: do both items on one branch and open the PR without stopping for plan approval. Merging stays with the maintainer.

## Decision Log

- D1 → not posted: the project has no tickets; recorded in `2026-12-22-project-review-backlog.md` (Task 3) and in the PR description.

## Scope Map

Invariant: a key chord does what the same physical key does on a US layout when the layout types a non-Latin character there, and text composed with Option is text, never Meta.

- Legacy encoding, `modifyOtherKeys`, and Kitty without flags 1 and 8 → in (Task 1)
- Built-in shortcuts, user `keybind`, history bar, find box, AI cancel, Ctrl+C / Ctrl+U handling in `handle_key` → in (Task 1)
- macOS physical key table without punctuation → in (Task 1)
- Kitty with flag 1 or 8 → out: the protocol reports the typed letter, and the US key only to a program that also asks for alternates (flag 4: `CSI 1089::99;5u`). A program with flag 1 alone gets `CSI 1089;5u` and cannot tell it is Ctrl+C (follow-up, Task 3)
- Alt-only chords on a non-Latin layout (`Alt+С` sends `ESC` + the letter) → out (follow-up: not reported, and the letter is text to the shell)
- A key that types ASCII punctuation on a non-Latin layout → in for Ctrl on macOS (see Amendments); out for Linux, Cmd and Shift levels (follow-up RV-57: those events carry nothing that tells such a key from a real punctuation key)
- Letter keys of rare scripts that type marks from U+2C00 up (some of Pahawh Hmong, Osage, Syriac, Wancho) → out (follow-up)
- Latin layouts (German `Ctrl+ü`) → out: unchanged on purpose, the US position and the layout disagree there
- Option + character in legacy, `modifyOtherKeys` and Kitty encoding, press and release → in (Task 2)
- History bar (`@` on a German layout) and find box → in (Task 2)
- Dead keys under option-as-alt (US `Option+E`) → in (Task 2)
- `keybind = alt+x` on macOS → in (Task 2): keeps matching before Option counts as text
- Option with Ctrl or Cmd, and with named keys (arrows, Backspace, Enter, Space) → out: unchanged
- Find box types the letter of an unmapped Alt chord (Linux today, macOS with option-as-alt) → out (follow-up)
- Mouse reports → out: Option is a real modifier there

## Impact Map

- `KeyInput` gains `composed: bool` → constructors in `app/gui_bench.rs`, `platform/linux/native/events.rs` (2), `platform/linux/native/wayland_input.rs` (test), `platform/macos/native/events.rs`, `app/keyboard.rs` (test) → set `false` except macOS → unchanged behavior on Linux
- `encode_terminal_key` → `handle_key`, the AI input queue → non-Latin Ctrl chords and composed text encode differently → intended (Tasks 1 and 2, tests there)
- `encode_kitty` in `handle_key_release` → composed text releases without the Alt bit → intended (Task 2, `a_composed_release_has_no_alt`)
- `kitty_key` and `encode_terminal_key` take the real lock state instead of reading Caps Lock themselves → `handle_key` (twice), `handle_key_release` pass `lock_state(..)` → bytes unchanged (Task 1); tests no longer depend on the keyboard
- macOS `physical` for punctuation changes from `Other(n)` to the named code → Kitty now reports the base key for them; `consumed_keys` compares equal codes on press and release → intended (Task 1)
- `encode`, `encode_modify_other_keys`, `encode_kitty`, `resolve`, `trigger_matches` → signatures and results unchanged

## Existing Data & States

- A `keybind` that names a Cyrillic letter (`ctrl+с`) → still wins over the US fallback → Task 1 test
- A config without the new key → default `false` → Task 2 test
- Open windows on a config reload → the setting is read per key press, so it applies at once → Task 2 wiring
- A composition in progress under option-as-alt → the word is accepted, then the key acts as Alt → tests of `key_route`, `committed_text` and `accept_marked_text`

## Global Constraints

- Project rules: `CLAUDE.md`; global rules: `~/.claude/CLAUDE.md`. Both targets must compile; platform functions exist in both `platform/macos` and `platform/linux`.
- `cargo` on this Mac has no Linux target. Use:
  `TC=$(rustup run 1.100.1 rustc --print sysroot); RUSTC=$TC/bin/rustc $TC/bin/cargo check --offline --tests --target x86_64-unknown-linux-gnu`
- Implementers do not commit; the orchestrator commits after its audit, one commit per task.

## Technical Defaults

- "Non-Latin" = the blocks U+0370–U+1DFF and U+1F00–U+1FFF, and letters from U+2C00 up — no Unicode script table needed. Marks count (Devanagari `D` types U+094D), and so do U+02BC (Bangla `Z`) and a bare control character; `€`, dashes and curly quotes of Latin layouts do not.
- Prefer the event's own Latin character (`us,ru` on Linux, a letter with Cmd on macOS) over the US position — keeps Dvorak and AZERTY users' letters.
- With Shift, a punctuation key stands for its unshifted US character (Russian `Ctrl+Shift+[` sends ESC, as `Ctrl+[` does); shortcuts accept both.
- `modifyOtherKeys` also gets the Latin letter — a program cannot act on `CSI 27;5;1089~`.
- `Alt+S` (history bar) and `Alt+R` (find box) need option-as-alt on macOS; `Ctrl+R` does both without it.

## Risks & Rollback

- US users who relied on `ESC ∫`: none known, no shell binds it. Users who want Meta set one key. Revert: the two fix commits are independent of stored data.
- An input method that inserts its text only after `discardMarkedText` returns would type the word twice; Telex mid-word is in the manual check.
- Real key presses on foreign layouts cannot be automated here: a manual check stays open and the PR says so.

### Task 1: Non-Latin layouts keep Ctrl and Cmd chords (RV-01)

Type: feature · Test level: unit
Files: `src/keymap.rs`, `src/app/keyboard.rs`, `src/platform/macos/native/events.rs`
Interfaces — Produces: `keymap::latin_chord(ev: &KeyInput, m: Mods) -> Option<KeyInput>`; `app::keyboard::shortcut_key<'a>(keybinds: &[(Trigger, Binding)], ev: &'a KeyInput, m: Mods) -> Cow<'a, KeyInput>` (Task 2 extends it); `events::physical_key(key_code: u16) -> PhysicalKey`; `app::keyboard::lock_state(inferred: u8, kitty_flags: u8) -> u8`.

- [x] The captured test `ctrl_c_interrupts_on_a_non_latin_layout` in `src/app/keyboard.rs` is the first failing test. Add next to it:

```rust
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
        let key = shortcut_key(&[], &ev, ctrl_shift);
        assert_eq!(keymap::resolve(Platform::Linux, &key.logical, ctrl_shift, false), Some(Action::Copy));
        // macOS: Cmd already types Latin; a user keybind matches the base key.
        let bind = [(keymap::parse_trigger("cmd+v").unwrap(), keymap::Binding::Ignore)];
        let ev = press(KeyV, "v", "\u{43c}");
        let key = shortcut_key(&bind, &ev, cmd);
        assert_eq!(keymap::user_binding(&bind, &key.unshifted, &key.logical, cmd), Some(&keymap::Binding::Ignore));
    }

    #[test]
    fn a_keybind_for_the_typed_letter_wins_over_its_us_key() {
        let ctrl = keymap::Mods { ctrl: true, ..Default::default() };
        let bind = [(keymap::parse_trigger("ctrl+\u{441}").unwrap(), keymap::Binding::Ignore)];
        let ev = press(crate::input::KeyCode::KeyC, "\u{441}", "\u{441}");
        assert_eq!(shortcut_key(&bind, &ev, ctrl).logical, Key::Character("\u{441}".into()));
        assert_eq!(shortcut_key(&[], &ev, ctrl).logical, Key::Character("c".into()));
    }
```

- [x] Add to the tests of `src/keymap.rs`:

```rust
    fn typed(code: KeyCode, logical: &str, unshifted: &str) -> KeyInput {
        KeyInput {
            logical: ch(logical),
            unshifted: ch(unshifted),
            physical: crate::input::PhysicalKey::Code(code),
            location: KeyLocation::Standard,
            text: Some(logical.into()),
            pressed: true,
            repeat: false,
        }
    }

    #[test]
    fn latin_chord_replaces_only_non_latin_letters() {
        let keys = |ev: &KeyInput, m| latin_chord(ev, m).map(|k| (k.logical, k.unshifted));
        let both = |c: &str| Some((ch(c), ch(c)));
        assert_eq!(keys(&typed(KeyCode::KeyC, "\u{441}", "\u{441}"), CTRL), both("c"), "Russian");
        assert_eq!(keys(&typed(KeyCode::KeyB, "\u{644}\u{627}", "\u{644}\u{627}"), CTRL), both("b"), "Arabic lam-alef");
        assert_eq!(keys(&typed(KeyCode::BracketLeft, "\u{445}", "\u{445}"), CTRL), both("["), "punctuation key");
        assert_eq!(keys(&typed(KeyCode::KeyC, "\u{421}", "\u{441}"), CTRL_SHIFT), Some((ch("C"), ch("c"))), "Shift");
        // `us,ru`-style layouts: the event's own Latin letter beats the US position.
        assert_eq!(keys(&typed(KeyCode::KeyI, "\u{448}", "c"), CTRL), both("c"), "Dvorak, Russian");
        assert_eq!(keys(&typed(KeyCode::KeyC, "C", "\u{441}"), CMD_SHIFT), Some((ch("C"), ch("c"))), "Cmd types Latin");
        // Keys that type a mark or punctuation of the script, not a letter.
        for (what, code, c, us) in [
            ("Devanagari virama", KeyCode::KeyD, "\u{94d}", "d"),
            ("Kannada virama", KeyCode::KeyD, "\u{ccd}", "d"),
            ("Khmer coeng", KeyCode::KeyJ, "\u{17d2}", "j"),
            ("Thai tone mark", KeyCode::KeyH, "\u{e49}", "h"),
            ("Hebrew geresh", KeyCode::KeyW, "\u{5f3}", "w"),
            ("Bangla apostrophe", KeyCode::KeyZ, "\u{2bc}", "z"),
            // Z types nothing on a Hindi layout: AppKit leaves only the control character.
            ("Devanagari Z", KeyCode::KeyZ, "\u{1a}", "z"),
        ] {
            assert_eq!(keys(&typed(code, c, c), CTRL), both(us), "{what}");
        }
        // ASCII punctuation on the Shift level is not what the chord means.
        assert_eq!(keys(&typed(KeyCode::KeyF, "[", "\u{628}"), CTRL_SHIFT), Some((ch("F"), ch("f"))), "Arabic Shift+F");
        assert_eq!(keys(&typed(KeyCode::BracketLeft, "{", "\u{425}"), CMD_SHIFT), both("["), "Russian Cmd+Shift+[");
        for (what, ev, m) in [
            ("text", typed(KeyCode::KeyC, "\u{441}", "\u{441}"), NONE),
            ("Alt alone", typed(KeyCode::KeyC, "\u{441}", "\u{441}"), ALT),
            ("Latin", typed(KeyCode::KeyC, "c", "c"), CTRL),
            ("German \u{fc}", typed(KeyCode::BracketLeft, "\u{fc}", "\u{fc}"), CTRL),
            ("Vietnamese \u{1ea1}", typed(KeyCode::Digit5, "\u{1ea1}", "\u{1ea1}"), CTRL),
            ("euro sign", typed(KeyCode::KeyE, "\u{20ac}", "e"), CTRL),
            ("curly quote", typed(KeyCode::BracketLeft, "\u{201c}", "\u{201c}"), CTRL),
            ("no US key", typed(KeyCode::Other(10), "\u{441}", "\u{441}"), CTRL),
        ] {
            assert_eq!(keys(&ev, m), None, "{what}");
        }
    }
```

- [x] Add to the tests of `src/platform/macos/native/events.rs`:

```rust
    #[test]
    fn punctuation_keys_have_a_position() {
        let codes = [24, 27, 30, 33, 39, 41, 42, 43, 44, 47, 50].map(|c| physical_key(c).code());
        use KeyCode::*;
        let expected = [Equal, Minus, BracketRight, BracketLeft, Quote, Semicolon, Backslash, Comma, Slash, Period, Backquote];
        assert_eq!(codes, expected.map(Some));
        assert_eq!(physical_key(8), PhysicalKey::Code(KeyC));
        assert_eq!(physical_key(10), PhysicalKey::Code(Other(10)), "ISO section key");
    }
```

- [x] Run `cargo test --bin litty -- keymap:: keyboard::tests events::tests`. Expect the captured test to fail on its assertion; the new ones do not compile until `latin_chord`, `shortcut_key` and `physical_key` exist. Add those three as stubs that change nothing (`None`, `Cow::Borrowed(ev)`, the old table) and record the assertion failures.
- [x] `src/keymap.rs`, above `us_layout_char` (import `KeyInput` from `crate::input`):

```rust
/// Whether a key types a script other than Latin (Cyrillic, Greek, Hebrew,
/// Arabic, Thai ...), its marks and punctuation included: Devanagari `D` types a
/// virama, Bangla `Z` a modifier apostrophe. The gaps are Latin Extended
/// Additional and, from U+2000, symbols such as `€` that Latin layouts type too.
/// A control character counts: AppKit reports one with Ctrl for a key that types
/// nothing by itself (Devanagari `Z`).
fn is_non_latin(key: &Key) -> bool {
    let other_script = |c: char| {
        matches!(c, '\0'..='\x1f' | '\u{2bc}' | '\u{370}'..='\u{1dff}' | '\u{1f00}'..='\u{1fff}') || (c >= '\u{2c00}' && c.is_alphabetic())
    };
    matches!(key, Key::Character(s) if !s.is_empty() && s.chars().all(other_script))
}

/// The key a Ctrl or Cmd/Super chord means on a layout that types no Latin
/// character there: programs and shortcuts only know Latin ones, so Ctrl+С on a
/// Russian layout is Ctrl+C. `None` when the key already is what it means.
///
/// The event's own Latin character wins (Linux reports the first layout's, AppKit
/// a letter with Cmd held), so a Dvorak user keeps their letters; else the US
/// position. Punctuation the layout types with Shift says nothing about the key.
pub fn latin_chord(ev: &KeyInput, m: Mods) -> Option<KeyInput> {
    if !m.ctrl && !m.sup {
        return None;
    }
    let (logical, unshifted) = (is_non_latin(&ev.logical), is_non_latin(&ev.unshifted));
    if !logical && !unshifted {
        return None;
    }
    let own = match (&ev.logical, &ev.unshifted) {
        (Key::Character(s), _) if !logical => single_char(s).filter(char::is_ascii_alphabetic),
        (_, Key::Character(s)) if !unshifted => single_char(s).filter(char::is_ascii_graphic),
        _ => None,
    };
    let latin = own.or_else(|| ev.physical.code().and_then(us_layout_char))?.to_ascii_lowercase();
    let mut key = ev.clone();
    key.logical = Key::Character(if m.shift { latin.to_ascii_uppercase() } else { latin }.into());
    if unshifted {
        key.unshifted = Key::Character(latin.into());
    }
    Some(key)
}
```

- [x] `src/app/keyboard.rs`: add `use std::borrow::Cow;` and

```rust
/// The key Litty's own shortcuts and bars see for a press. A user `keybind` that
/// names the typed letter keeps it.
fn shortcut_key<'a>(
    keybinds: &[(keymap::Trigger, keymap::Binding)],
    ev: &'a KeyInput,
    m: keymap::Mods,
) -> Cow<'a, KeyInput> {
    if keymap::user_binding(keybinds, &ev.unshifted, &ev.logical, m).is_some() {
        return Cow::Borrowed(ev);
    }
    keymap::latin_chord(ev, m).map_or(Cow::Borrowed(ev), Cow::Owned)
}
```

  In `handle_key`, after the `cursor_blink_epoch` line: `let key = shortcut_key(&s.config.keybinds, ev, m);`. Then read `key.logical` / `key.unshifted` instead of `ev.logical` / `ev.unshifted` in every later lookup: `history_bar_pastes`, `handle_history_search_key`, `history_bar_action`, `find_box_key`, `handle_search_key`, `user_binding`, `resolve`, `ai_cancel`, the Ctrl+C check that clears the AI suggestion, and the `ctrl_u_bytes` match. Keep `ev` for `consume_key`, `infer_locks`, `is_modifier_key`, `is_enter`, `describe_key` and `encode_terminal_key`.

- [x] Start of `encode_terminal_key`:

```rust
    // A program that disambiguates keys is told the letter typed, plus the US key
    // if it asked for alternates. Every other encoding only knows Latin chords.
    let latin = if kitty_flags & (keymap::KITTY_DISAMBIGUATE | keymap::KITTY_REPORT_ALL) == 0 {
        keymap::latin_chord(ev, m)
    } else {
        None
    };
    let ev = latin.as_ref().unwrap_or(ev);
```

- [x] `src/app/keyboard.rs`: encoders no longer read the keyboard's lock state (the tests above would depend on Caps Lock and need a window server). Replace the `locks:` expression in `kitty_key` with its parameter, renamed `locks`, and add:

```rust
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
```

  Both `encode_terminal_key` calls in `handle_key` and the `kitty_key` call in `handle_key_release` pass `lock_state(s.locks, kitty_flags)` instead of `s.locks`.
- [x] `src/platform/macos/native/events.rs`: move the `let physical = match key_code { .. }` table into `fn physical_key(key_code: u16) -> PhysicalKey` (doc: "The position of a key, from its `kVK_ANSI_*` virtual key code."), call it from `convert_key_event`, and add: `24 => Equal`, `27 => Minus`, `30 => BracketRight`, `33 => BracketLeft`, `39 => Quote`, `41 => Semicolon`, `42 => Backslash`, `43 => Comma`, `44 => Slash`, `47 => Period`, `50 => Backquote`.
- [x] Run the same command: all pass except `option_types_the_layout_character_by_default` (Task 2). Run the Linux check from Global Constraints and `cargo clippy --all-targets -- -D warnings`.
- [x] Ready to commit: the three files without the Option test, and this plan — `fix(keymap): keep ctrl and cmd chords on non-latin layouts`

### Task 2: Option types the layout's character on macOS (RV-02)

Type: feature · Test level: unit; the glue in `keyDown:`, `reload_config` and `handle_key` (needs a window) is covered by the manual check in Task 3
Files: `src/platform/types.rs`, `src/platform/mod.rs`, `src/platform/input.rs`, `src/platform/macos/window.rs`, `src/platform/linux/window.rs`, `src/platform/macos/native/{events,view}.rs`, `src/platform/linux/native/{events,wayland_input}.rs`, `src/config.rs`, `src/keymap.rs`, `src/app/{keyboard,window,gui_bench}.rs`
Interfaces — Consumes: `shortcut_key`, `latin_chord`, `physical_key` (Task 1). Produces: `platform::OptionAsAlt { Off, Both, Left, Right }`; `platform::set_option_as_alt(OptionAsAlt)`; `Config::macos_option_as_alt`; `KeyInput::composed`; `keymap::typed_mods(ev: &KeyInput, m: Mods) -> Mods`; `shortcut_key` now returns `(Cow<'a, KeyInput>, Mods)`; `app::keyboard::encode_release(ev, m, locks, app_cursor, kitty_flags) -> Option<Vec<u8>>`.

- [x] `src/app/keyboard.rs` tests: give `press` a `composed: false` field, replace the captured Option test (the platform now marks composed text) and add the others. Update Task 1's `shortcut_key(..)` calls to `.0`.

```rust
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
```

- [x] `src/config.rs` tests:

```rust
    #[test]
    fn option_as_alt_values() {
        assert_eq!(Config::default().macos_option_as_alt, OptionAsAlt::Off);
        for (value, expected) in [
            ("true", OptionAsAlt::Both),
            ("left", OptionAsAlt::Left),
            ("right", OptionAsAlt::Right),
            ("false", OptionAsAlt::Off),
            ("", OptionAsAlt::Off),
        ] {
            let (c, errs) = Config::parse(&format!("macos-option-as-alt = true\nmacos-option-as-alt = {value}\n"));
            assert!(errs.is_empty(), "{errs:?}");
            assert_eq!(c.macos_option_as_alt, expected, "`{value}`");
        }
        assert_eq!(Config::parse("macos-option-as-alt = both\n").1.len(), 1);
    }
```

- [x] `src/platform/macos/native/events.rs` tests:

```rust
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
    fn option_as_alt_skips_the_input_method_outside_a_composition() {
        let skips = |flags, composing| skips_input_method(flags, OptionAsAlt::Both, composing);
        assert!(skips(OPTION, false), "US Option+E must not start a dead key");
        assert!(!skips(OPTION, true));
        assert!(!skips(0, false));
        assert!(skips(MODIFIER_COMMAND, false) && skips(MODIFIER_COMMAND, true));
        assert!(!skips_input_method(OPTION, OptionAsAlt::Off, false));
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
```

- [x] Run `cargo test --bin litty -- keymap:: keyboard::tests events::tests config::tests`; record the compile errors for the missing items and the assertion failure of the captured test before this task's changes (`left: (Some([27, 226, 136, 171]), Some([27, 64]))`).
- [x] `src/platform/types.rs` (export it in the `pub(crate) use types::{..}` line of `mod.rs`, and in `config.rs` next to `ColorSpace`):

```rust
/// `macos-option-as-alt`: which Option key acts as Alt instead of typing the
/// layout's character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionAsAlt {
    Off,
    Both,
    Left,
    Right,
}
```

- [x] `src/platform/input.rs`, last field of `KeyInput`:

```rust
    /// macOS: Option composed `text` (US Option+B types `∫`), so for whatever
    /// receives the text Alt is not held. Always `false` elsewhere.
    pub composed: bool,
```

  Set `composed: false` in the constructors in `app/gui_bench.rs`, `platform/linux/native/events.rs` (two), `platform/linux/native/wayland_input.rs` (test) and Task 1's `typed` helper in `keymap.rs`.

- [x] `src/platform/macos/native/events.rs`: import `std::cell::Cell` and `crate::platform::OptionAsAlt`; keep `convert_key_event` as the unsafe reader (key code, `modifierFlags`, repeat, both character strings) and build the result in a pure function:

```rust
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

/// Whether a key press is never text, so the input method must not see it: Cmd
/// shortcuts (the menu has already had its chance), and Option as Alt, which would
/// start a dead key (US Option+E). A composition in progress keeps getting keys.
pub(super) fn skips_input_method(flags: usize, setting: OptionAsAlt, composing: bool) -> bool {
    flags & MODIFIER_COMMAND != 0 || (option_is_alt(flags, setting) && !composing)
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
    // ... the existing `(logical, named)` and `unshifted` code ...
    let text = key_text(text);
    KeyInput {
        composed: option_only && !is_alt && named.is_none() && text.as_ref().is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control)),
        logical,
        unshifted,
        physical: physical_key(key_code),
        location: KeyLocation::Standard,
        text,
        pressed: true,
        repeat: false,
    }
}
```

  `convert_key_event` ends with `KeyInput { pressed, repeat: is_repeat, ..key_input(key_code, flags, text, unshifted_text, option_as_alt()) }`. Its SAFETY comment also names `modifierFlags`.

- [x] `src/platform/macos/native/view.rs`, `key_down`: compute `composing_before` first, then replace the Cmd check with `if skips_input_method(flags, option_as_alt(), composing_before) { emit_event(id, WindowEvent::Key(convert_key_event(event, true))); return; }`. Import `option_as_alt` and `skips_input_method`; drop imports this leaves unused.
- [x] `set_option_as_alt` in both `platform/{macos,linux}/window.rs`, listed by name in `mod.rs` after `set_dock_icon`:

```rust
// macos
/// Apply `macos-option-as-alt` to the key presses that follow.
pub fn set_option_as_alt(setting: OptionAsAlt) {
    super::native::events::set_option_as_alt(setting);
}
// linux
/// macOS only: Linux layouts have AltGr for composed characters.
pub fn set_option_as_alt(_setting: crate::platform::OptionAsAlt) {}
```

- [x] `src/config.rs`: field after `macos_native_tabs` (`/// macOS: which Option key acts as Alt instead of typing the layout's character.` / `pub macos_option_as_alt: OptionAsAlt,`), default `OptionAsAlt::Off`, and after the `macos-native-tabs` arm:

```rust
            "macos-option-as-alt" => {
                self.macos_option_as_alt = match value {
                    "" | "false" => OptionAsAlt::Off,
                    "true" => OptionAsAlt::Both,
                    "left" => OptionAsAlt::Left,
                    "right" => OptionAsAlt::Right,
                    v => return Err(format!("expected true, false, left or right, got `{v}`")),
                }
            }
```

  Add to `TEMPLATE`, above the Shell integration section:

```text
# ---------------------------------------------------------------------------
# Keyboard
# ---------------------------------------------------------------------------

# macOS: use Option as Alt (Option+B sends Alt+B, a word back in most shells)
# instead of typing the layout's character: true, false, left or right.
# macos-option-as-alt = false
```

- [x] `src/app/window.rs`: after both `platform::apply_window_config(..)` calls, `platform::set_option_as_alt(cfg.macos_option_as_alt);` (window creation) and `platform::set_option_as_alt(new.macos_option_as_alt);` (`reload_config`).
- [x] `src/keymap.rs`, below `latin_chord`:

```rust
/// The modifiers that apply to the text a key types: Option that composed it is spent.
pub fn typed_mods(ev: &KeyInput, m: Mods) -> Mods {
    Mods { alt: m.alt && !ev.composed, ..m }
}
```

- [x] `src/app/keyboard.rs`: `shortcut_key` returns `(Cow<'a, KeyInput>, keymap::Mods)`; extend its doc: "and the modifiers the bars type it with". Its body:

```rust
    let bound = keymap::user_binding(keybinds, &ev.unshifted, &ev.logical, m);
    let typed = if matches!(bound, None | Some(keymap::Binding::Unbind)) { keymap::typed_mods(ev, m) } else { m };
    let latin = if bound.is_none() { keymap::latin_chord(ev, m) } else { None };
    (latin.map_or(Cow::Borrowed(ev), Cow::Owned), typed)
```

  In `handle_key`: `let (key, typed) = shortcut_key(..)`, and pass `typed` instead of `m` to `handle_history_search_key` and `handle_search_key` only. First line of `encode_terminal_key`: `let m = keymap::typed_mods(ev, m);`. `handle_key_release` calls the new

```rust
/// A key release for a program that asked for Kitty event reporting.
fn encode_release(ev: &KeyInput, m: keymap::Mods, locks: u8, app_cursor: bool, kitty_flags: u8) -> Option<Vec<u8>> {
    let key = kitty_key(ev, keymap::KeyKind::Release, locks);
    keymap::encode_kitty(keymap::PLATFORM, &key, keymap::typed_mods(ev, m), kitty_flags, app_cursor)
}
```
- [x] Run the test command, the Linux check and clippy: all pass.
- [x] Ready to commit: the files above — `fix(macos): let option type the layout's characters`

### Task 3: Verification & Docs

Type: docs · RED: n/a — no executable behavior, checked by a diff review and `cargo test` (`template_is_valid_config`)
Files: `docs/guide/configuration.md`, `docs/guide/shortcuts.md`, `README.md` (only if it lists config keys or Option behavior), `docs/plans/2026-12-22-project-review-backlog.md`, `docs/plans/2026-11-26-full-test-fix-backlog.md`, this plan

- [x] `configuration.md`: a table row in Keybindings & Actions (`macos-option-as-alt` · `true`, `false`, `left`, `right` · `false` · what it does and that Option types the layout's character by default) and an example line `# macos-option-as-alt = false   # true, left or right: Option acts as Alt`.
- [x] `shortcuts.md`: a short note: Ctrl and Cmd/Super shortcuts follow the key's Latin letter on non-Latin layouts; on macOS Option types characters unless `macos-option-as-alt` is set, and then `Option+B` / `Option+F` / `Option+D` reach the shell as Alt.
- [x] Project review backlog: tick D1 with the decision; describe RV-01 and RV-02 as fixed in the PR, not merged (the file ticks an item only once merged); add the follow-ups of the Scope Map (Kitty flag 1 without 4, Alt-only chords, ASCII keys of non-Latin layouts, rare scripts, unmapped Alt chords in the find box); update **Next up** and **State**.
- [x] Full test backlog: mark the Option follow-up (line ~1154) as fixed for typing into the history bar; `Alt+S` / `Alt+R` need option-as-alt.
- [x] Verification from `CLAUDE.md`: `cargo check`; the Linux check; `cargo test` outside the sandbox; `cargo clippy --all-targets -- -D warnings`; `git diff --check`.
- [x] End-to-end: start the built app once with a scratch config that sets `macos-option-as-alt = left` and see no config error. Pressing real keys on a Russian and a German layout stays a manual check, listed in the PR:
  - Russian: `Ctrl+С` interrupts `sleep 100`; `Ctrl+R` (physical) opens the history bar and toggles its sort order; `Ctrl+U` clears the prompt; `keybind = ctrl+j=new_tab` opens a tab; `Cmd+C` / `Cmd+V` still work.
  - German: `Option+L` types `@` at the prompt, in the history bar and in the find box.
  - US: change `macos-option-as-alt` from `false` to `true` and reload with `Cmd+Shift+,`: `Option+B` first types `∫`, then moves a word back, and `Option+E` starts no dead key. With `true` and Telex, `Option+B` right after a word (no space yet) types the word once and moves a word back.
- [x] Ready to commit: the docs and this plan — `docs: describe option and non-latin keyboard behavior`

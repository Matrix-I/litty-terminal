# Linux bar follow-ups (find box, history bar, IME) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** Close the ten open Linux follow-ups from the PR #150 review in
`docs/plans/2026-11-26-full-test-fix-backlog.md` (lines 897-926).

**Architecture:** No new modules. Key routing for open bars consults the
same user-then-built-in binding as the main path (`src/keymap.rs` gains two
pure helpers). Overlay layout and preedit colour logic move into small pure
functions so they get unit tests. Live find refresh is paced on copy plus
match time. CI and the X11 smoke cover what had only a manual check.

**Tech Stack:** Rust (edition per `Cargo.toml`), Python 3 smoke script, GitHub Actions.

**Branch:** `fix/linux-bar-followups`

## Confirmed Requirements
User asked (2026-12-04): fix the ten follow-ups on one fix branch. Choices
below were taken as the recommended option (delegated, per standing user
preference):
- (delegated) A key in an open bar pastes when its **effective binding** is
  `paste_from_clipboard`: the last matching user `keybind`, else the
  built-in table. `unbind` of a built-in paste chord disables paste there;
  a user `text:`/`ignore` binding is not a paste.
- (delegated) In the find box, keys the box does not consume run the
  effective binding's action (user `keybind` first), not only the built-in
  table. `text:` bindings are not written to the shell while the box is open
  (unchanged: nothing reaches the shell from the find box).
- (delegated) Item 901 is addressed by pacing live refresh on copy + match
  time. The keystroke-triggered full scan at a very large `scrollback-limit`
  (~130 ms inferred at 100 MB) needs a structural change (incremental or
  bounded scan, H effort) and is recorded as a new follow-up, not fixed here.
- (delegated) While composing, a bar's query yields room to the preedit but
  keeps at least 4 cells of its tail; the history bar shows the tail of a
  long query (like the find box), not the head.
- (delegated) When a frame is skipped (`acquire_frame` fails) while a bar is
  open, the IME area keeps the last drawn bar anchor.
- (delegated) One shared constant replaces the three `0xF2F2_F780` uses the
  item names (`QUERY_FG` ×2, `BAR_PREEDIT_FG`); the same value in
  `inspector.rs`, `tab_bar.rs` ×2 and `link_preview.rs` is a different role
  and stays.
- (delegated) The X11 smoke gains two scenarios: history paste through a
  user `keybind`, and an IBus Unikey Telex commit into the history bar. The
  test image (`scripts/linux/Containerfile`) adds `xclip`, `ibus`,
  `ibus-unikey` (test image only; the shipped binary gains nothing).

## Decision Log
- Decisions above → not posted: no ticket system; the backlog file is the
  record. The PR description repeats the bullets above.

## Scope Map
Invariant: *while a bar is open, a key pastes exactly when its effective
binding (user `keybind` first, else built-in) is `paste_from_clipboard`,
and the bar's query, preedit and IME area stay visible and anchored to it.*

- History bar paste chord check (`src/app/search_ui.rs:31-36`) → in (Task 2)
- Find box key path (`src/app/keyboard.rs:46-56`, `search_ui.rs:86`) → in (Task 3)
- Main terminal key path (`keyboard.rs:58-85`) → in (Task 1, behavior-preserving)
- `A::Paste` dispatch (`src/app/actions.rs:186`, `paste_target`) → unchanged; reused by Task 3
- Find box query layout (`ui/search_box.rs`) → in (Task 6)
- History bar query layout and caret (`ui/history_popup.rs:36-39,151-170`) → in (Task 6)
- Preedit drawing / colours (`frame.rs:451-470`, `ui/preedit.rs`) → in (Tasks 4, 6)
- IME area anchor across skipped frames (`frame.rs:107,135`) → in (Task 7)
- Early return `panes.is_empty()` (`frame.rs:108`) → in (Task 7: no bar can be drawn, anchor cleared)
- Live find refresh pacing (`src/terminal/search.rs:20-53`, `search_ui.rs:198`) → in (Task 8)
- Keystroke full scan scaling with `scrollback-limit` → out (follow-up: incremental/bounded scan; H effort, recorded in Task 10)
- `0xF2F2_F780` in `inspector.rs:22`, `tab_bar.rs:63,104`, `link_preview.rs:19` → out (different roles; item names only the bar ones)
- History bar Ctrl chords (`search_ui.rs:62-73`, `_ => return true`) swallow non-paste user keybinds → out (follow-up: let unconsumed history-bar chords fall through to user keybinds; recorded in Task 10; outside the paste items requested)
- Find box: keys the box consumes (`plain_ctrl` arm, Named keys) never reach user keybinds → out (same follow-up)
- Find box paste e2e (Shift+Insert) → out of the smoke (no PTY-visible effect); covered by the Task 3 unit tests of the routing decision plus a manual Xvfb check in Task 10
- Preedit pixels in the bar and the `window.rs:640` IME-area wiring → out of the smoke (needs screenshot diffing / IME geometry probes); covered by Task 4/6/7 unit tests and the warm GPU test added to CI in Task 9; recorded as a follow-up in Task 10
- macOS: same routing applies via `keymap::PLATFORM`; macOS build and run deferred (project memory: Linux focus) → out (follow-up: macOS pass for this branch, recorded in Task 10)

## Impact Map
- `search_ui::is_paste_chord` → removed; its only caller (`handle_history_search_key`) moves to `keymap::effective_action` in `keyboard.rs` (Task 2). Its three tests are replaced by `keymap` tests covering the same chords (Task 2).
- `handle_history_search_key` → no longer checks paste; called only from `keyboard.rs:40` → paste is decided before it (Task 2, smoke in Task 11).
- `keyboard.rs` main path → uses `keymap::user_binding` → unchanged behavior (Task 1, existing tests + `user_binding` tests).
- `search_box::build(…, composing: bool, …)` → `(…, preedit_cells: usize, …)`; callers `frame.rs:445`, `ui/mod.rs` warm test → updated (Task 6).
- `history_popup::build` same change; callers `frame.rs:451`, warm test → updated (Task 6).
- `history_popup::query_caret(geometry, query)` → `(geometry, query, preedit_cells)`; callers `history_popup.rs:167`, its test → updated (Task 6). Caret for a non-composing long query stays at `x0 + 4 + (w - 6)` (pinned by the existing test).
- History bar query drawing → wide chars now take 2 cells (`glyph_slots`, as in the find box) instead of 1; a visible change, intended (Task 6 warm-test tail assert).
- `search_box::query_layout` → moves to `ui/mod.rs` (`ui::query_layout`), same behavior; callers `search_box.rs:139`, its test, and new `history_popup` use (Task 6).
- `SearchBar::mark_refreshed(seq, now, copy)` → `(seq, now, copy, find)`; callers `search_ui.rs:198` and `search.rs` tests → updated (Task 8). With `find = 0` the wait is unchanged (existing tests pin it).
- `Renderer::ime_bar_anchor` getter (`renderer/mod.rs:606`) → value now survives a skipped frame while a bar is open; caller `window.rs:640` → intended (Task 7).

## Existing Data & States
- User configs with `keybind = <chord>=unbind` on `ctrl+shift+v` / `shift+insert`: before, the history bar still pasted; after, it does not (Task 2 test `unbind_removes_the_builtin_paste`). Intended: the user's unbind wins everywhere.
- User configs binding a chord to another action (e.g. `ctrl+shift+v=new_tab`): before, history bar pasted; after, it does not paste (Task 2 test `a_user_action_overrides_a_builtin_paste_chord`).
- Find box with a user `unbind`/`text:`/`ignore` on a built-in chord the box does not consume (e.g. `ctrl+shift+w=unbind`): before, the built-in action ran; after, nothing runs while the box is open (key consumed, nothing reaches the shell). Intended: the user binding wins (Task 2 tests `unbind_removes_the_builtin_paste`, `a_user_action_overrides_a_builtin_paste_chord` pin `effective_action`).
- No persisted data or format changes.

## Global Constraints
- Project rules: `CLAUDE.md` (layering `terminal`/`render`/`platform` → no `app` imports; zero allocation on render hot paths; `Cell` stays 12 bytes; Linux paste chords use `Ctrl+Shift`).
- Global rules: `~/.claude/CLAUDE.md` (TDD, no weakened tests, scope).
- Verification per commit touching `src/` (run the whole set in every task's commit step, after the task's filtered RED/GREEN runs): `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
- Commits: user asked for the work on a branch; commit each task on `fix/linux-bar-followups` with the project format `type(scope): summary`. Stage files explicitly. No push without the orchestrator's PR step.
- macOS is not built here; every `#[cfg]` path stays shared (no platform-specific code is added).

## Technical Defaults
- `MIN_QUERY_CELLS = 4` — enough to show the last word typed before composing; preedit beyond the rest is clipped by the existing `limit`.
- Helpers live in `src/keymap.rs` (pure module with unit tests, per project rules), not `keyboard.rs` (needs `State`).
- History bar keeps `alt_screen = false` for the built-in lookup, as `is_paste_chord` did.

## Risks & Rollback
- Routing change makes a user binding steal a key a bar used to handle (only for paste, checked before the bar) → covered by tests; revert Task 2/3 commits.
- Pacing on match time slows live refresh on huge scrollbacks (intended); revert Task 8.
- New test-image packages may be missing in trixie → Task 11 checks `apt-get install` in the image build; on failure, report and keep the scenario out.
- Warm GPU test may fail on lavapipe (CI comment says some offscreen tests do) → Task 9 runs it locally under Xvfb+lavapipe first; if it fails, do not add it and report.

### Task 1: Extract the user keybind lookup into `keymap::user_binding`
Type: refactor · Test level: unit
Files: `src/keymap.rs` (new fn after `trigger_matches`, ~line 445; tests module ~1001), `src/app/keyboard.rs:58-66`
Interfaces: Produces `pub fn user_binding<'a>(keybinds: &'a [(Trigger, Binding)], unshifted: &Key, logical: &Key, m: Mods) -> Option<&'a Binding>`

RED: n/a — behavior-preserving, covered by the new characterization tests below and the existing `keymap` tests.

- [x] Add characterization tests in `src/keymap.rs` `mod tests` (they pass once the fn exists; it is a pure extraction of `keyboard.rs:60-66`):
```rust
    #[test]
    fn user_binding_takes_the_last_matching_entry() {
        let binds = vec![
            (parse_trigger("ctrl+v").unwrap(), Binding::Action(Action::Paste)),
            (parse_trigger("ctrl+v").unwrap(), Binding::Ignore),
        ];
        assert_eq!(user_binding(&binds, &ch("v"), &ch("v"), CTRL), Some(&Binding::Ignore));
        assert_eq!(user_binding(&binds, &ch("x"), &ch("x"), CTRL), None);
        assert_eq!(user_binding(&[], &ch("v"), &ch("v"), CTRL), None);
    }
```
  (`ch` is the existing test helper used at `keymap.rs:1194`; `CTRL` is at `:1008`.)
- [x] Add the function:
```rust
/// The last user `keybind` entry matching the key, if any.
pub fn user_binding<'a>(keybinds: &'a [(Trigger, Binding)], unshifted: &Key, logical: &Key, m: Mods) -> Option<&'a Binding> {
    keybinds.iter().rev().find(|(t, _)| trigger_matches(t, unshifted, logical, m)).map(|(_, b)| b)
}
```
- [x] In `src/app/keyboard.rs`, replace the `user_binding` computation (the `let unshifted_key = …; let user_binding = s.config.keybinds.iter().rev()…clone());` lines) with:
```rust
    // User `keybind` entries come first; the last matching one wins.
    let user_binding = keymap::user_binding(&s.config.keybinds, &ev.unshifted, &ev.logical, m).cloned();
```
- [x] Run `cargo test keymap` and `cargo clippy --all-targets -- -D warnings`; expect PASS, zero warnings.
- [x] Run the Global Constraints verification set, then commit `src/keymap.rs src/app/keyboard.rs` — `refactor(keymap): extract the user keybind lookup`.

### Task 2: History bar pastes on the effective paste binding
Type: feature (bug fix: items 899, 906) · Test level: unit + e2e (Task 11)
Files: `src/keymap.rs`, `src/app/keyboard.rs:40-43`, `src/app/search_ui.rs:14-18,31-36,221-247`
Interfaces: Produces `pub fn effective_action(user: Option<&Binding>, builtin: Option<Action>) -> Option<Action>`

- [x] Write failing tests in `src/keymap.rs` `mod tests` (replacing the coverage of `search_ui::is_paste_chord`):
```rust
    fn effective(binds: &[(Trigger, Binding)], key: &Key, m: Mods) -> Option<Action> {
        effective_action(user_binding(binds, key, key, m), resolve(Platform::Linux, key, m, false))
    }

    #[test]
    fn builtin_paste_chords_are_effective_without_user_binds() {
        assert_eq!(effective(&[], &ch("V"), CTRL_SHIFT), Some(Action::Paste));
        assert_eq!(effective(&[], &Key::Named(NamedKey::Insert), Mods { shift: true, ..NONE }), Some(Action::Paste));
        assert_ne!(effective(&[], &ch("v"), CTRL), Some(Action::Paste));
        assert_ne!(effective(&[], &Key::Named(NamedKey::Insert), CTRL), Some(Action::Paste));
        assert_ne!(effective(&[], &ch("x"), CTRL), Some(Action::Paste));
        assert_ne!(effective(&[], &ch("R"), CTRL_SHIFT), Some(Action::Paste));
    }

    #[test]
    fn a_user_paste_bind_is_effective() {
        let binds = vec![(parse_trigger("ctrl+alt+p").unwrap(), parse_binding("paste_from_clipboard").unwrap())];
        assert_eq!(effective(&binds, &ch("p"), Mods { ctrl: true, alt: true, ..NONE }), Some(Action::Paste));
    }

    #[test]
    fn unbind_removes_the_builtin_paste() {
        let binds = vec![(parse_trigger("ctrl+shift+v").unwrap(), Binding::Unbind)];
        assert_eq!(effective(&binds, &ch("V"), CTRL_SHIFT), None);
    }

    #[test]
    fn a_user_action_overrides_a_builtin_paste_chord() {
        let binds = vec![(parse_trigger("ctrl+shift+v").unwrap(), Binding::Action(Action::NewTab))];
        assert_eq!(effective(&binds, &ch("V"), CTRL_SHIFT), Some(Action::NewTab));
        let text = vec![(parse_trigger("ctrl+shift+v").unwrap(), Binding::Text(b"x".to_vec()))];
        assert_eq!(effective(&text, &ch("V"), CTRL_SHIFT), None);
        let ignore = vec![(parse_trigger("ctrl+shift+v").unwrap(), Binding::Ignore)];
        assert_eq!(effective(&ignore, &ch("V"), CTRL_SHIFT), None);
    }
```
  (`trigger_matches` lowercases both sides, so `ctrl+shift+v` matches `"V"`; `Action::NewTab` exists.)
- [x] Run `cargo test keymap::tests`; expect FAIL: `effective_action` not found.
- [x] Add to `src/keymap.rs` after `user_binding`:
```rust
/// The action a key runs: its last matching user `keybind` decides (`unbind`,
/// `text:` and `ignore` run none), else the built-in table.
pub fn effective_action(user: Option<&Binding>, builtin: Option<Action>) -> Option<Action> {
    match user {
        Some(Binding::Action(action)) => Some(*action),
        Some(_) => None,
        None => builtin,
    }
}
```
- [x] In `src/app/keyboard.rs`, replace the history bar branch (`if s.history_search.is_open && handle_history_search_key(…) { consume_key(s, ev); return; }`) with:
```rust
    if s.history_search.is_open {
        // Paste follows the effective binding (user `keybind` first), so a
        // rebound or unbound paste chord behaves here as in the shell.
        let user = keymap::user_binding(&s.config.keybinds, &ev.unshifted, &ev.logical, m);
        let builtin = keymap::resolve(keymap::PLATFORM, &ev.logical, m, false);
        if keymap::effective_action(user, builtin) == Some(keymap::Action::Paste) {
            paste_into_history(s);
            consume_key(s, ev);
            return;
        }
        if handle_history_search_key(s, &ev.logical, m) {
            consume_key(s, ev);
            return;
        }
    }
```
  and import `paste_into_history` from `super::search_ui` (it is already `pub(super)`).
- [x] In `src/app/search_ui.rs`: delete `is_paste_chord` (lines 14-18) and the paste check at the top of `handle_history_search_key`; update its doc comment to "Keys while the history search popup is open (paste is handled by the caller)"; delete the `mod tests` block whose three tests only covered `is_paste_chord` (their chords are now covered by `builtin_paste_chords_are_effective_without_user_binds`, including the macOS `Cmd+V` case — add `assert_eq!(effective_action(None, resolve(Platform::MacOs, &ch("v"), CMD, false)), Some(Action::Paste));` to that test). Remove imports left unused.
- [x] Run `cargo test keymap` and `cargo clippy --all-targets -- -D warnings`; expect PASS.
- [x] Run the Global Constraints verification set, then commit `src/keymap.rs src/app/keyboard.rs src/app/search_ui.rs` — `fix(keymap): paste in the history bar on the effective binding`.

### Task 3: Find box pastes on Shift+Insert and honors user keybinds
Type: feature (bug fix: items 897, 899) · Test level: unit (routing decision) + manual Xvfb (Task 10)
Files: `src/app/keyboard.rs:45-56`, `src/app/search_ui.rs:84-85` (doc comment)

- [x] Write a failing test in `src/keymap.rs` `mod tests` pinning the decision the find box now uses (Shift+Insert is a paste, and a user action wins on fall-through):
```rust
    #[test]
    fn find_box_fall_through_uses_the_user_binding() {
        let binds = vec![(parse_trigger("ctrl+shift+f").unwrap(), Binding::Action(Action::Paste))];
        let m = CTRL_SHIFT;
        assert_eq!(effective_action(user_binding(&binds, &ch("f"), &ch("F"), m), resolve(Platform::Linux, &ch("F"), m, false)), Some(Action::Paste));
        assert_eq!(effective_action(None, resolve(Platform::Linux, &Key::Named(NamedKey::Insert), Mods { shift: true, ..NONE }, false)), Some(Action::Paste));
    }
```
  This test passes on Task 2's code (the helper exists); the failing behavior is the wiring in `keyboard.rs`, which needs `State` and has no unit-test seam. **Exception to the project rule "bug fixes start with a failing regression test":** RED is the manual Xvfb repro in the next step, recorded in the report; state this exception in the PR.
- [x] Reproduce before the change (Xvfb, see memory `xvfb-e2e-ime-setup`): open find (`Ctrl+Shift+F`), with `xclip -selection clipboard` holding `needle`, press `Shift+Insert`; expect the query stays empty (bug). Record the observation in the task report.
- [x] Replace the find box branch in `src/app/keyboard.rs` with:
```rust
    if s.search.is_open {
        // Keys belong to the search box; shortcuts it does not consume still work,
        // but nothing reaches the shell. Paste and fall-through keys follow the
        // effective binding (user `keybind` first).
        consume_key(s, ev);
        let user = keymap::user_binding(&s.config.keybinds, &ev.unshifted, &ev.logical, m);
        let action = keymap::effective_action(user, keymap::resolve(keymap::PLATFORM, &ev.logical, m, alt_screen));
        if action == Some(keymap::Action::Paste) {
            run_action(s, keymap::Action::Paste, waker);
            return;
        }
        if !handle_search_key(s, &ev.logical, m)
            && let Some(action) = action {
                run_action(s, action, waker);
            }
        return;
    }
```
- [x] Update the doc comment of `handle_search_key` (`search_ui.rs`) to: "Keys while the find box is open; paste chords are handled by the caller. Returns `false` for keys it does not consume (e.g. `Cmd+1`), which go through shortcut handling."
- [x] Run `cargo test` and clippy; expect PASS. Re-run the manual repro; expect the query `needle` and a match count.
- [x] Run the Global Constraints verification set, then commit `src/keymap.rs src/app/keyboard.rs src/app/search_ui.rs` — `fix(keymap): paste into the find box on shift+insert and user binds`.

### Task 4: Pin the bar-vs-shell preedit colours
Type: refactor (item 909) · Test level: unit
Files: `src/render/renderer/ui/preedit.rs` (after `BAR_PREEDIT_FG`; tests at :66), `src/render/renderer/frame.rs:463-467`

RED: n/a — behavior-preserving, covered by `preedit_colours_differ_for_bars_and_the_shell` (new characterization test).

- [x] Add to `ui/preedit.rs` and a test in its `mod tests`:
```rust
/// Preedit `(fg, bg)`: the bar colours inside the find box or history bar,
/// the theme foreground (`0`) with an underline at the shell cursor.
pub(in crate::render::renderer) fn colours(in_bar: bool) -> (u32, u32) {
    if in_bar { (BAR_PREEDIT_FG, BAR_PREEDIT_BG) } else { (0, BG_UNDERLINE) }
}
```
```rust
    #[test]
    fn preedit_colours_differ_for_bars_and_the_shell() {
        use super::{colours, BAR_PREEDIT_BG, BAR_PREEDIT_FG};
        use crate::terminal::grid::BG_UNDERLINE;
        assert_eq!(colours(true), (BAR_PREEDIT_FG, BAR_PREEDIT_BG));
        assert_eq!(colours(false), (0, BG_UNDERLINE));
    }
```
- [x] In `frame.rs` replace the `let (fg, bg) = if a.in_bar { … } else { … };` block with `let (fg, bg) = ui::preedit::colours(a.in_bar);` and drop the now-unused `BG_UNDERLINE` import there only if nothing else uses it.
- [x] Run `cargo test preedit` and clippy; expect PASS.
- [x] Run the Global Constraints verification set, then commit `src/render/renderer/ui/preedit.rs src/render/renderer/frame.rs` — `refactor(render): name the preedit colour choice`.

### Task 5: Share the bar query colour constant
Type: refactor (item 911) · Test level: unit
Files: `src/render/renderer/ui/mod.rs` (top-level consts), `ui/search_box.rs:52`, `ui/history_popup.rs:61`, `ui/preedit.rs:16`

RED: n/a — behavior-preserving, covered by Task 4's test and the warm GPU test (identical values; checked by `cargo build` and diff review).

- [x] Add to `ui/mod.rs`:
```rust
/// Query text in the find box and history bar, and their IME preedit.
pub(in crate::render::renderer) const BAR_QUERY_FG: u32 = 0xF2F2_F780;
```
- [x] Replace `const QUERY_FG: u32 = 0xF2F2_F780;` in `search_box.rs` and `history_popup.rs` with `const QUERY_FG: u32 = super::BAR_QUERY_FG;` (keeps the local names and trailing comment), and `BAR_PREEDIT_FG`'s value with `super::BAR_QUERY_FG`.
- [x] `grep -rn "0xF2F2_F780" src/render/renderer/ui` must list only `mod.rs`, `inspector.rs`, `tab_bar.rs`, `link_preview.rs`.
- [x] Run `cargo test` and clippy; expect PASS.
- [x] Run the Global Constraints verification set, then commit `src/render/renderer/ui/mod.rs src/render/renderer/ui/search_box.rs src/render/renderer/ui/history_popup.rs src/render/renderer/ui/preedit.rs` — `refactor(render): share the bar query colour`.

### Task 6: Bars reserve room for the preedit; the history bar shows the query tail
Type: feature (item 913) · Test level: unit + GPU warm test
Files: `src/render/renderer/ui/mod.rs`, `ui/search_box.rs:16-34,118-155,156-175`, `ui/history_popup.rs:34-49,150-170,353-372`, `ui/preedit.rs`, `src/render/renderer/frame.rs:440-452`, warm test in `ui/mod.rs:86-150`
Interfaces: Produces `ui::query_layout(query: &str, room: usize) -> (usize, bool, usize)` (moved), `ui::query_room(room: usize, preedit_cells: usize) -> usize`, `ui::preedit::display_cells(preedit: &str) -> usize`; changes `search_box::build(.., preedit_cells: usize, ..)`, `history_popup::build(.., preedit_cells: usize, ..)`, `history_popup::query_caret(geometry, query, preedit_cells)`.

- [x] Write failing tests:
  - `ui/mod.rs` `mod tests`:
```rust
    #[test]
    fn query_room_yields_to_the_preedit_but_keeps_a_tail() {
        use super::query_room;
        assert_eq!(query_room(30, 0), 30);
        assert_eq!(query_room(30, 6), 24);
        assert_eq!(query_room(30, 40), 4, "keeps MIN_QUERY_CELLS of the query");
        assert_eq!(query_room(3, 2), 3, "never more than the room");
    }
```
  - `ui/preedit.rs` `mod tests`:
```rust
    #[test]
    fn preedit_cells_count_display_width() {
        assert_eq!(super::display_cells(""), 0);
        assert_eq!(super::display_cells("việt"), 4);
        assert_eq!(super::display_cells("日本"), 4);
        assert_eq!(super::display_cells("e\u{0301}"), 1, "zero-width marks take no cell");
    }
```
  - `ui/history_popup.rs` tests (keep the existing one, updating calls to pass `0`):
```rust
    #[test]
    fn query_caret_shows_the_tail_and_yields_to_the_preedit() {
        let g = geometry(100, 40).unwrap();
        let (x0, y0, w, _, _) = g;
        let long = "a".repeat(w + 10);
        assert_eq!(query_caret(g, &long, 6), Some((x0 + 4 + (w - 6 - 6), y0 + 1)));
        assert_eq!(query_caret(g, "ls", 6), Some((x0 + 6, y0 + 1)));
    }
```
- [x] Run `cargo test ui::`; expect FAIL: `query_room`, `cells` not found, `query_caret` takes 2 arguments.
- [x] Implement:
  - Move `query_layout` (with its doc comment and test `query_layout_shows_the_tail_and_places_the_caret`) from `search_box.rs` to `ui/mod.rs` as `pub(in crate::render::renderer) fn query_layout`; `search_box.rs` calls `super::query_layout`.
  - `ui/mod.rs`:
```rust
/// Query cells a bar keeps while an IME preedit is composed after it, so the
/// last typed word stays in view.
const MIN_QUERY_CELLS: usize = 4;

/// Cells for a bar's query when `preedit_cells` follow its caret: the preedit
/// takes what it needs, the query keeps `MIN_QUERY_CELLS` (or all of `room`).
pub(in crate::render::renderer) fn query_room(room: usize, preedit_cells: usize) -> usize {
    room.saturating_sub(preedit_cells).max(room.min(MIN_QUERY_CELLS))
}
```
  - `ui/preedit.rs`:
```rust
/// Cells `preedit` takes when drawn (zero-width marks take none).
pub(in crate::render::renderer) fn display_cells(preedit: &str) -> usize {
    preedit.chars().map(char_width).sum()
}
```
  - `search_box::build`: parameter `composing: bool` → `preedit_cells: usize`; `let composing = preedit_cells > 0;` at the top; `let room = super::query_room(status_x.saturating_sub(6), preedit_cells);`. Doc comment unchanged otherwise.
  - `history_popup::query_caret`:
```rust
/// Query caret `(col, row)` in frame cells: after the query's shown tail, which
/// yields room to `preedit_cells` of IME preedit; `None` when it would sit on
/// the border.
pub(in crate::render::renderer) fn query_caret(geometry: (usize, usize, usize, usize, usize), query: &str, preedit_cells: usize) -> Option<(usize, usize)> {
    let (x0, y0, popup_w, _, _) = geometry;
    let (_, _, caret) = super::query_layout(query, super::query_room(popup_w.saturating_sub(6), preedit_cells));
    let col = x0 + 4 + caret;
    (col < x0 + popup_w - 1).then_some((col, y0 + 1))
}
```
  - `history_popup::build`: `composing: bool` → `preedit_cells: usize`, `let composing = preedit_cells > 0;`; replace the `prefix(search.query, max_q)` drawing with the tail layout (mirrors `search_box`):
```rust
    } else {
        let room = super::query_room(popup_w.saturating_sub(6), preedit_cells);
        let (start, ellipsis, _) = super::query_layout(search.query, room);
        let mut col = x0 + 4;
        if ellipsis {
            let slot = cells.atlas.slot(queue, '…' as u32) as u32;
            cells.instances[r1 + col] = Instance { glyph: slot, fg: DIM_FG, bg: POPUP_BG };
            col += 1;
        }
        for ch in search.query[start..].chars() {
            let width = char_width(ch).max(1);
            let (left, right) = cells.atlas.glyph_slots(queue, ch as u32, width, GlyphStyle::default());
            cells.instances[r1 + col] = Instance { glyph: left as u32, fg: QUERY_FG, bg: POPUP_BG };
            if width == 2 {
                cells.instances[r1 + col + 1] = Instance { glyph: right as u32, fg: QUERY_FG, bg: POPUP_BG };
            }
            col += width;
        }
    }
    let caret = query_caret(geometry, search.query, preedit_cells);
```
    (Import `char_width` and `GlyphStyle` as `preedit.rs` does. Remove `prefix` from `ui/mod.rs` only if no other caller remains: `grep -rn "prefix(" src/render/renderer/ui`.)
  - `frame.rs` `collect_overlays`: replace `let composing = !preedit.is_empty();` with `let preedit_cells = ui::preedit::display_cells(preedit);`; find box gets `if history_popup.is_none() { preedit_cells } else { 0 }`; history popup gets `preedit_cells`. Update the comment above accordingly.
  - Warm test (`ui/mod.rs`): `false` → `0` in every `build` call; the placeholder loop becomes `for preedit_cells in [0, 2] { let composing = preedit_cells > 0; … build(…, preedit_cells, …) … }`; add **after the placeholder loop** (it uses `hy`, defined just before that loop, and must not leave `history.query` non-empty for the placeholder asserts), for `history.query = wide.as_str()` with `preedit_cells = 0`: the cell left of the caret holds the right half of the query's last char `😀`:
```rust
    history.query = wide.as_str();
    let (col, _) = history_popup::query_caret(geometry, history.query, 0).unwrap();
    history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty);
    let (_, right) = cells.atlas.glyph_slots(cells.queue, '😀' as u32, 2, crate::render::atlas::GlyphStyle::default());
    assert_eq!(cells.instances[(hy + 1) * 160 + col - 1].glyph, right as u32, "history bar shows the query tail");
```
- [x] Run `cargo test ui::` (expect PASS) and, under Xvfb + lavapipe, `VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json xvfb-run -a cargo test --bin litty -- --include-ignored render::renderer::ui::warm_overlay_builders_do_not_allocate --exact` (expect PASS, zero allocations).
- [x] Run the Global Constraints verification set, then commit `src/render/renderer/ui/mod.rs src/render/renderer/ui/search_box.rs src/render/renderer/ui/history_popup.rs src/render/renderer/ui/preedit.rs src/render/renderer/frame.rs` — `fix(render): keep the bar query tail and room for the preedit`.

### Task 7: Keep the bar IME anchor across a skipped frame
Type: feature (bug fix: item 918) · Test level: unit
Files: `src/render/renderer/frame.rs:105-115` and its `mod tests` (:677)

- [x] Write the failing test in `frame.rs` `mod tests`:
```rust
    #[test]
    fn the_bar_anchor_survives_a_frame_start_only_while_a_bar_is_open() {
        use super::bar_anchor_at_frame_start;
        assert_eq!(bar_anchor_at_frame_start(Some((5, 0)), true), Some((5, 0)));
        assert_eq!(bar_anchor_at_frame_start(Some((5, 0)), false), None);
        assert_eq!(bar_anchor_at_frame_start(None, true), None);
    }
```
- [x] Run `cargo test frame::tests`; expect FAIL: function not found.
- [x] Add (module level in `frame.rs`, near `preedit_anchor`):
```rust
/// The IME bar anchor at the start of a frame: the last drawn one while a bar
/// is open, so a frame that cannot draw (no swapchain image) leaves the IME
/// area on the bar instead of the shell cursor; `collect_overlays` replaces it.
fn bar_anchor_at_frame_start(prev: Option<(usize, usize)>, bar_open: bool) -> Option<(usize, usize)> {
    prev.filter(|_| bar_open)
}
```
  In `render_panes` (`frame.rs:94`) replace `self.ime_bar_anchor = None;` and its comment with:
```rust
        let is_search_open = history_search.is_some_and(|h| h.is_open) || search.is_open;
        // Set again by `collect_overlays` once this frame draws an open bar.
        self.ime_bar_anchor = bar_anchor_at_frame_start(self.ime_bar_anchor, is_search_open && !panes.is_empty());
```
  and delete the later duplicate `let is_search_open = …;` line.
- [x] Run `cargo test` and clippy; expect PASS.
- [x] Run the Global Constraints verification set, then commit `src/render/renderer/frame.rs` — `fix(render): keep the ime area on the bar when a frame is skipped`.

### Task 8: Pace live find refresh on copy plus match time
Type: feature (item 901, pacing part) · Test level: unit
Files: `src/terminal/search.rs:20-53,75,80,100,324-415`, `src/app/search_ui.rs:170-198`

- [x] Write the failing test in `search.rs` tests:
```rust
    #[test]
    fn live_refresh_waits_for_the_match_time_too() {
        let ms = std::time::Duration::from_millis;
        let t0 = std::time::Instant::now();
        let mut bar = SearchBar::new();
        bar.open();
        bar.mark_refreshed(1, t0, ms(1), ms(49));
        assert_eq!(bar.live_refresh(2, t0 + ms(499)), LiveRefresh::At(t0 + ms(500)));
        assert_eq!(bar.live_refresh(2, t0 + ms(500)), LiveRefresh::Now);
    }
```
- [x] Run `cargo test search::tests`; expect FAIL: `mark_refreshed` takes 3 arguments.
- [x] Implement: rename field `last_copy` → `last_cost` (lines 41, 52, 75, 80, 100); `LIVE_REFRESH_COST_FACTOR` doc → "A live refresh waits at least this many times the last refresh's cost (the scrollback copy under the grid lock plus matching it on the main thread), so refreshes take at most ~10% of the time while output streams."; `live_refresh` uses `self.last_cost`; and:
```rust
    /// `copy`: how long the grid lock was held to copy the scrollback; `find`:
    /// how long matching the copy took. Both delay the next live refresh.
    pub fn mark_refreshed(&mut self, output_seq: u64, now: std::time::Instant, copy: std::time::Duration, find: std::time::Duration) {
        self.seen_output = output_seq;
        self.refreshed_at = Some(now);
        self.last_cost = copy.saturating_add(find);
    }
```
  Existing test calls get a fourth argument `std::time::Duration::ZERO`. In `rerun_search` (`search_ui.rs`): time `let find_start = std::time::Instant::now(); let matches = text.find(&re); let find = find_start.elapsed();`, return `(matches, seq, copy, find)` from the match (the `None` arm returns `Duration::ZERO` twice), and call `s.search.mark_refreshed(seq, std::time::Instant::now(), copy, find);`.
- [x] Run `cargo test` and clippy; expect PASS.
- [x] Run the Global Constraints verification set, then commit `src/terminal/search.rs src/app/search_ui.rs` — `perf(search): pace live find refresh on copy and match time`.

### Task 9: Run the warm overlay allocation test in CI
Type: feature (CI, item 921) · Test level: GPU test under Xvfb + lavapipe
Files: `.github/workflows/ci.yml:114-133`

- [x] Run locally: `VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json xvfb-run -a -s "-screen 0 1280x800x24" cargo test --bin litty -- --include-ignored render::renderer::ui::warm_overlay_builders_do_not_allocate --exact`; expect `1 passed`. If it fails on lavapipe, stop and report (do not add it).
- [x] Add `render::renderer::ui::warm_overlay_builders_do_not_allocate` to the `X11 swapchain tests (Xvfb, lavapipe)` list, after the two `render::renderer::tests::…` entries, and extend the step comment: "…plus the warm overlay builders' zero-allocation check, which needs a GPU adapter."
- [x] Validate YAML: `python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml'))"` (PyYAML is installed on this host).
- [x] Run the Global Constraints verification set, then commit `.github/workflows/ci.yml` — `build(ci): run the warm overlay allocation test under xvfb`.

### Task 10: Manual Xvfb check of find-box paste and record follow-ups
Type: docs · Test level: manual e2e
Files: `docs/plans/2026-11-26-full-test-fix-backlog.md`

RED: n/a — no executable behavior, checked by the manual run below and diff review.

- [x] Under Xvfb (memory `xvfb-e2e-ime-setup`: lavapipe ICD, XTEST chords): with clipboard `needle` and output containing `needle`, open find, press `Shift+Insert`; expect query `needle` and counter `1/1` (ffmpeg screenshot as evidence, described in text).
- [x] Append to section 7 of the backlog file two new `- [x]` follow-ups: (a) "find's keystroke-triggered full scan still scales with `scrollback-limit` (~130 ms inferred at 100 MB); needs an incremental or bounded scan (H). Live refresh is now paced on copy + match time (fix/linux-bar-followups)."; (b) "(macOS) macOS pass for fix/linux-bar-followups: compile, clippy, `Cmd+V` into find and history bars."; (c) "history bar and find box: chords the bar consumes (`search_ui.rs` Ctrl arms, `_ => return true`) never reach non-paste user keybinds."; (d) "bar preedit pixels and the `window.rs:640` IME-area wiring have no automated e2e (the X11 smoke checks the Telex commit only)."
- [x] Run the Global Constraints verification set, then commit `docs/plans/2026-11-26-full-test-fix-backlog.md` — `docs: record the linux bar follow-up leftovers`.

### Task 11: Automate history paste and bar IME commit in the X11 smoke
Type: feature (test tooling, item 924) · Test level: e2e (container)
Files: `scripts/linux/Containerfile:3-7`, `scripts/linux/x11_smoke.py` (module level, `main` at :65-188, `__main__` at :191)

RED: after writing Scenario A, create `git worktree add ../litty-smoke-red origin/main`, copy the new `scripts/linux/x11_smoke.py` and `scripts/linux/Containerfile` into it (untracked there; `test.sh:20-29` ships `scripts/linux/*`), and run that worktree's `scripts/linux/test.sh`: the container builds origin/main's app and Scenario A must FAIL with `history bar pasted the user-bound clipboard`. Both runs share the `litty-linux-target` volume (`test.sh:37`; same `/workspace` path), which only costs a rebuild. Record the output, then `git worktree remove ../litty-smoke-red`.

- [x] Containerfile: add `xclip ibus ibus-unikey` to the `apt-get install` list.
- [x] Move the probe shell script text out of `main` into a module-level constant `PROBE_SHELL = '''…'''` (identical content; `main` writes `shell.write_text(PROBE_SHELL)`), so the IME run can reuse it.
- [x] In `main`'s setup: append `'keybind = ctrl+alt+p=paste_from_clipboard\n'` to the config text; write the history file and add it to `env`:
```python
        history = home / 'history'
        history.write_text('echo old-marker-litty\necho recent-entry\n')
```
  and `HISTFILE=str(history)` in the `env = dict(…)` call.
- [x] Scenario A, appended inside `main`'s `try` after the Caps/Num Lock check (the `normal` window is active):
```python
            # History bar paste through a user keybind: the pasted query
            # selects the older entry, so Enter runs it, not the newest one.
            clip = subprocess.Popen(['xclip', '-quiet', '-selection', 'clipboard'],
                                    stdin=subprocess.PIPE, stdout=log, stderr=log, env=env)
            processes.append(clip)
            clip.stdin.write(b'old-marker')
            clip.stdin.close()
            time.sleep(.3)
            start = len(records())
            run('xdotool', 'key', '--delay', '150', 'ctrl+r', 'ctrl+alt+p', 'Return')
            wait_for(lambda: since(start), lambda d: b'echo old-marker-litty\r' in d,
                     'history bar pasted the user-bound clipboard')
            print('PASS X11 history bar pastes through a user keybind', flush=True)
```
- [x] Scenario B as a new module-level function, called at the end of `main` after its `with` block (so the first app, Openbox and xclip are gone):
```python
def ime_history_smoke(binary):
    """IBus Unikey (Telex) commits into the open history bar, not the shell."""
    processes = []
    keyboard = Keyboard()
    with tempfile.TemporaryDirectory(prefix='litty-x11-ime-') as temporary:
        root = pathlib.Path(temporary)
        home = root / 'home'
        (home / '.litty').mkdir(parents=True)
        (home / '.litty/config').write_text(
            'auto-update = off\nshell-integration = none\nconfirm-close-surface = false\n')
        history = home / 'history'
        history.write_text('echo việt-marker\necho recent-entry\n')
        runtime = root / 'runtime'
        runtime.mkdir(mode=0o700)
        events = root / 'keys.jsonl'
        shell = root / 'probe-shell'
        shell.write_text(PROBE_SHELL)
        shell.chmod(0o700)
        env = dict(os.environ, HOME=str(home), SHELL=str(shell), HISTFILE=str(history),
                   LITTY_PROBE_EVENTS=str(events), XDG_RUNTIME_DIR=str(runtime),
                   WINIT_UNIX_BACKEND='x11', XMODIFIERS='@im=ibus', GTK_IM_MODULE='ibus')
        env.pop('WAYLAND_DISPLAY', None)
        log = (root / 'litty.log').open('w+')

        def records():
            if not events.exists():
                return []
            return [json.loads(line) for line in events.read_text().splitlines()]

        def since(start):
            return b''.join(bytes.fromhex(x['hex']) for x in records()[start:] if 'hex' in x)

        try:
            processes.append(subprocess.Popen(['ibus-daemon', '-rx'], stdout=log, stderr=log, env=env))
            processes.append(subprocess.Popen(['openbox'], stdout=log, stderr=log, env=env))
            wait_for(lambda: run('ibus', 'engine', 'Unikey', check=False, env=env).returncode,
                     lambda code: code == 0, 'ibus Unikey engine', seconds=10)
            app = subprocess.Popen([binary], stdout=log, stderr=log, env=env)
            processes.append(app)
            wait_for(records, lambda r: any('ready' in x for x in r), 'IME run shell start')
            window = wait_for(lambda: run('xdotool', 'search', '--onlyvisible', '--pid', str(app.pid),
                                          check=False).stdout.split(),
                              lambda v: len(v) == 1, 'IME run window')[0]
            run('xdotool', 'windowactivate', '--sync', window)
            start = len(records())
            run('xdotool', 'key', 'ctrl+r')
            time.sleep(.3)
            # Raw XTEST keys so IBus sees real key events; space commits the
            # Telex syllable, then Enter runs the entry the query selects.
            for key in ['v', 'i', 'e', 'e', 't', 'j', 'space']:
                keyboard.press(key)
            time.sleep(.5)
            keyboard.press('Return')
            wait_for(lambda: since(start), lambda d: 'echo việt-marker\r'.encode() in d,
                     'Telex commit filled the history query')
            print('PASS X11 IME commit goes to the history bar', flush=True)
        except Exception:
            log.flush()
            print(log.name + ':\n' + pathlib.Path(log.name).read_text(), file=sys.stderr)
            print('key records:', records(), file=sys.stderr)
            raise
        finally:
            for process in reversed(processes):
                process.terminate()
            for process in reversed(processes):
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            log.close()
            keyboard.close()
```
  In `main`, after the `with tempfile.TemporaryDirectory(...)` block ends, add `ime_history_smoke(binary)`.
- [x] `python3 -m py_compile scripts/linux/x11_smoke.py`; expect no output.
- [x] Build and run the container: `scripts/linux/test.sh` (podman); expect `PASS X11 history bar pastes through a user keybind` and `PASS X11 IME commit goes to the history bar`. If `ibus-unikey` is not installable in trixie or Unikey cannot attach, keep Scenario A, remove Scenario B and its packages, and report it as a remaining gap.
- [x] Run the Global Constraints verification set, then commit `scripts/linux/Containerfile scripts/linux/x11_smoke.py` — `test(linux): automate history paste and ime commit in the x11 smoke`.

### Task 12: Verification & Docs
Type: docs · Test level: full suite

RED: n/a — no new behavior, checked by the verification commands below.

- [x] `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`; quote results.
- [x] Docs: `docs/guide/keybinding-actions.md:33` — extend the `paste_from_clipboard` row: "…; also pastes into the find box and history bar". Check `README.md` for a Shift+Insert or history-bar paste mention (`grep -n "Shift+Insert\|history" README.md`) and update only if it describes the old behavior.
- [x] Backlog: tick the ten items (lines 897-926 of `docs/plans/2026-11-26-full-test-fix-backlog.md`) with a `Status:` note naming the branch and task; item 901 notes the remaining scan follow-up from Task 10.
- [x] CI coverage note for the PR: unit tests run in CI; the warm GPU test runs in CI's Xvfb step (Task 9); the X11 smoke runs only in the container (`scripts/linux/test.sh`), not CI; macOS not built (follow-up in Task 10).
- [x] Final gate per `~/.claude/CLAUDE.md` (diff read, self-review, `code-review-strict`).

# Linux UX polish Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** fix three Linux UX bugs from
`docs/plans/2026-11-26-full-test-fix-backlog.md`: find keeps the oldest
10,000 matches, `Ctrl+Shift+V` does nothing while the history bar is open,
and the IME preedit is drawn at the shell cursor while the find box or the
history bar takes the commit.
**Architecture:** no ADR; fixes inside existing modules. Facts read on
`06e4dfe` (file:line in each task).
**Tech Stack:** Rust 2024, binary crate (`cargo test --bin litty <filter>`).
**Branch:** `fix/linux-ux-polish`

## Confirmed Requirements
- Take the recommended option for every open choice (user, 2026-12-03,
  standing preference) — marked `(delegated)`.
- Linux only; macOS gets parity compile only, deferred (standing user
  preference); shared code changes are noted as macOS follow-ups.
- When the match cap is hit, find keeps the newest 10,000 matches
  (backlog item text; user chose "do it", 2026-12-03).
- A clipboard paste while the history bar is open goes into the history
  query, first line only, control characters dropped (`append_str`), like
  the find box does (`src/app/actions.rs:165-170`) `(delegated)`. Every
  built-in Paste chord counts (Linux `Ctrl+Shift+V` and `Shift+Insert`,
  `src/keymap.rs:207`; macOS `Cmd+V`), handled inside the history bar so
  user `keybind` entries never see the key while the bar is open (today
  they never do either). This also changes macOS, where `Cmd+V` today
  pastes into the shell under the popup.
- While the find box or history bar is open, the preedit is drawn at that
  bar's query caret and the IME candidate window follows it; this matches
  where the commit already goes (`commit_target`, `src/app/ime.rs:25-35`)
  `(delegated)`.
- Backlog item 4 (zenity `alert` `.output()` blocking): not reproduced on
  this host's configurations (2026-12-03; see Task 4); the risky setup
  (no session bus + dbus-x11 autolaunch) is untested, so the item is parked
  (user decision 2026-12-03: park low-impact items until reported), not
  closed. No code change.

## Decision Log
not posted: no ticket tracker; the backlog file and the PR body carry the
delegated decisions above.

## Scope Map
Invariants: (a) find's matches always include the newest output's matches;
(b) the Paste action works with the history bar open on both platforms;
(c) IME composition is shown where its commit will land.
- `SearchText::find` (`src/terminal/search.rs:162-176`) → in (task 1)
- `MAX_MATCHES` "+" counter (`src/render/renderer/ui/search_box.rs:84`) →
  unchanged: still means "capped", now "older ones dropped"
- `handle_history_search_key` (`src/app/search_ui.rs:15-61`): Ctrl arm
  (Ctrl+Shift+V) and the `_ => return true` arm (Shift+Insert) → in (task 2)
- `run_action` `A::Paste` (`src/app/actions.rs:165-175`) → in (task 2)
- user `keybind` entries (`src/app/keyboard.rs:56-83`) → unchanged: the
  history bar consumes the paste chord itself, so a `ctrl+shift+v=text:…`
  or `=unbind` binding still never runs while the bar is open (task 2 keeps
  the key consumed). A user binding that maps another chord to `paste`
  is still swallowed by the bar → out (follow-up note; outside scope)
- find box swallowing `Shift+Insert` (`src/app/search_ui.rs:~108`) → out
  (follow-up note in the backlog; outside requested scope)
- preedit draw (`src/render/renderer/frame.rs:411-416`) → in (task 3)
- IME candidate area (`src/app/window.rs:634-645`) → in (task 3)
- find box caret (`search_box.rs:105-127`), history caret
  (`history_popup.rs:139-160`) → in (task 3)
- X11 preedit: XIM on-the-spot emits `Ime::Preedit`
  (`src/platform/linux/native/xim.rs:5, 344`), so X11 and Wayland share the
  fix and the e2e runs on X11 (task 3, task 4)
- inspector overlay (`frame.rs:428-430`) → out: takes no text input

## Impact Map
- `SearchText::find` → `refresh_search` (`src/app/search_ui.rs:160`): before
  oldest 10,000 / after newest 10,000; intended (task 1 test).
  `set_search_matches`/`update_search_matches`
  (`src/terminal/grid/selection.rs:493-519`): a focused match that drops off
  the front falls back to the last match above the bottom row (existing
  `None =>` branch); intended. `src/terminal/grid/tests.rs:1212, 2661, 2673`:
  fewer than 10,000 matches, unchanged. `search.rs:432` test: still exactly
  `MAX_MATCHES`, unchanged. `src/bench.rs:757`: uses `find_iter` directly,
  unchanged.
- `handle_history_search_key` → `src/app/keyboard.rs:40`: a Paste chord is
  now handled inside (query filled, key consumed, returns `true`), so
  nothing reaches user keybinds or the shell; intended (task 2 helper
  test + e2e). Every other key: unchanged (test pins `Ctrl+Shift+R`,
  `Ctrl+X`).
- `A::Paste` in `run_action` (menu item, user `keybind` action) → history
  open: before pasted into the pane / after appended to the history query
  via the same `paste_into_history`; intended (e2e in task 4).
- `search_box::build`, `history_popup::build`, `preedit::build` signatures
  → only caller `collect_overlays` (`frame.rs:395-433`) and the ignored GPU
  test `src/render/renderer/ui/mod.rs:74-110`; both updated in task 3.
- `history_popup::build` caret: unchanged position, including the cap for
  long queries (`history_popup.rs:150-158`); `query_caret` mirrors it
  (task 3 test).
- `collect_overlays` return value (cursor) → `frame.rs:142-146`: with a
  bar open the shell cursor is hidden already (`frame.rs:144`), so not
  moving it by the preedit is invisible; unchanged when no bar is open.

## Existing Data & States
- Find box open while output streams past the cap → newest kept on the next
  live refresh (task 1 test covers the cap).
- Preedit in progress when a bar opens or closes → it moves with the next
  frame; nothing persisted.
- No persisted data or formats change.

## Global Constraints
- Rules: `CLAUDE.md` (project) and `~/.claude/CLAUDE.md`; layering
  (`src/layering_tests.rs`): `render` must not import `app`.
- Zero heap allocation in the render loop: the new caret helpers return
  plain tuples; `ui::mod.rs` allocation test stays (GPU, ignored by default).
- Verification per commit touching `src/`: `cargo check`,
  `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`,
  `git diff --check`. `cargo check --target x86_64-unknown-linux-gnu` is
  the host target here. macOS check cannot run on this host (`build.rs`
  panics on cross-compile): record as a macOS follow-up.
- One commit per task, Conventional Commits with scope (`search`, `app`,
  `render`); PR squash-merged when CI is green (user standing preference).

## Technical Defaults
- Newest-N via a `VecDeque` of byte spans capped at `MAX_MATCHES` — bounded
  memory, one pass; the full scan replaces `take()`'s early stop (see Risks).
- Paste chord detection reuses `keymap::resolve` instead of hardcoding
  `Ctrl+Shift+V`, so both platforms' tables stay the source of truth.
- Caret positions are computed by pure helpers that `build` also uses, so
  they are unit-testable without a GPU and cannot drift from the drawing.

## Risks & Rollback
- Find over a huge scrollback with a dense pattern (`.`) now scans all
  text instead of stopping at 10,000 matches. `find` runs on the event
  loop and the live-refresh pacing times only the copy
  (`src/app/search_ui.rs:153-160`), so a slow match stalls input. Budget:
  `find(".")` and `find(r"ERR_\d{4}")` on a full default scrollback
  (160 columns: about 5,200 lines, `lines_for_bytes`) ≤ 16 ms in release; Task 1 measures it and switches to the tail-window
  scan if over. Revert: the task 1 commit.
- macOS behavior changes (paste target, preedit position) are compiled and
  run only on Linux → macOS follow-up in the backlog. Revert: per-task commit.

### Task 1: find keeps the newest matches
Type: feature · Test level: unit · Files: `src/terminal/search.rs:160-176`
(and its `mod tests`, from line ~179); only if the budget step fails:
`src/terminal/regex_lite/mod.rs:120-123`.
Interfaces: `pub fn find(&self, re: &Regex) -> Vec<Selection>` unchanged.
Fallback only: Produces
`pub fn find_iter_at<'r, 't>(&'r self, text: &'t str, pos: usize) -> Matches<'r, 't>`
on `Regex`.

- [x] Add to `mod tests` in `src/terminal/search.rs`:
```rust
    #[test]
    fn find_keeps_the_newest_matches_when_capped() {
        // 150 rows of 80 `x` = 12,000 matches; the newest 10,000 start at row 25.
        let mut g = Grid::new(80, 24);
        for _ in 0..150 {
            feed(&mut g, &format!("{}\r\n", "x".repeat(80)));
        }
        let snapshot = g.search_text();
        let matches = snapshot.find(&Regex::new("x").unwrap());
        assert_eq!(matches.len(), MAX_MATCHES);
        assert_eq!(matches.first().map(|m| m.start), Some((25, 0)));
        assert_eq!(matches.last().map(|m| m.end), Some((149, 79)));
    }

    #[test]
    fn capped_find_keeps_line_anchors_and_order() {
        // 12,000 one-cell lines "a"; `^a` must still match every line start.
        let mut g = Grid::new(80, 24);
        for _ in 0..12_000 {
            feed(&mut g, "a\r\n");
        }
        let snapshot = g.search_text();
        let matches = snapshot.find(&Regex::new("^a").unwrap());
        assert_eq!(matches.len(), MAX_MATCHES);
        assert!(matches.windows(2).all(|w| w[0].start.0 + 1 == w[1].start.0), "consecutive rows, oldest first");
        assert_eq!(matches.last().map(|m| m.start.0), Some(matches.first().unwrap().start.0 + MAX_MATCHES - 1));
    }
```
  (Grid scrollback is 10,416 lines, so the second test checks order and
  contiguity, not absolute rows.)
- [x] Run `cargo test --bin litty find_keeps_the_newest` → FAIL: first
  start is `(0, 0)` (oldest kept).
- [x] Budget, old body first: add a temporary, uncommitted test
  `tmp_find_dense_timing` in `search.rs` that feeds a `Grid::new(160, 50)`
  10,500 lines of 160 `x` + `\r\n` (the scrollback keeps its default
  limit), then prints the best of 5 release-mode timings of
  `snapshot.find(&Regex::new(".").unwrap())`, and the same for a sparse
  grid (lines `log ERR_0042 …` padded to 160 columns, one in 50 lines)
  with `r"ERR_\d{4}"`. Run
  `cargo test --release --bin litty tmp_find_dense_timing -- --nocapture`
  now (old body) and record the number.
- [x] Replace the body after the empty check in `find` (full scan):
```rust
        // Keep the newest matches: output streams in at the bottom and Enter
        // walks up from there, so the oldest are the ones to drop.
        let mut spans = std::collections::VecDeque::with_capacity(MAX_MATCHES.min(1024));
        for m in re.find_iter(&self.text).filter(|m| !m.is_empty()) {
            if spans.len() == MAX_MATCHES {
                spans.pop_front();
            }
            spans.push_back((m.start(), m.end()));
        }
        spans.into_iter().map(|(start, end)| self.selection(start, end)).collect()
```
  with the existing mapping moved into
  `fn selection(&self, start: usize, end: usize) -> Selection` (same body as
  the old `.map` closure), and the doc comment: "at most `MAX_MATCHES`
  non-empty matches, the newest, in top-to-bottom order".
- [x] Run the timing test on the new body. **Both ≤ 16 ms → skip the next — done: dense `.` old 1.19 ms / new 12.4–14.1 ms, sparse 0.12 / 0.10–0.12 ms (release, best of 5); fallback not taken.
  step.**
- [x] Only if > 16 ms — tail-window scan. Add to `regex_lite/mod.rs`: — skipped: budget met.
```rust
    /// `find_iter` starting at byte `pos` (a char boundary); assertions still
    /// see the text before `pos`.
    pub fn find_iter_at<'r, 't>(&'r self, text: &'t str, pos: usize) -> Matches<'r, 't> {
        Matches { re: self, text, last_end: pos, last_match_end: None, scratch: None }
    }
```
  and split `find` into `find(re)` = `self.find_newest(re, TAIL_WINDOW)`
  with `const TAIL_WINDOW: usize = 256 * 1024;` and
  `fn find_newest(&self, re: &Regex, first_window: usize) -> Vec<Selection>`,
  which scans windows that start just after a `\n` (a hard line start, so
  `^` restarts cleanly), doubling from `first_window` bytes from the end; accept a window when it holds more than
  `MAX_MATCHES` matches (the oldest one, which a full scan could have
  split differently at the window start, is then always dropped) or starts
  at byte 0:
```rust
        let mut window = first_window.max(1);
        loop {
            let from = self.text.len().saturating_sub(window);
            let start = if from == 0 { 0 } else {
                self.text[from..].find('\n').map_or(self.text.len(), |i| from + i + 1)
            };
            let mut spans = std::collections::VecDeque::with_capacity(MAX_MATCHES.min(1024));
            let mut seen = 0usize;
            for m in re.find_iter_at(&self.text, start).filter(|m| !m.is_empty()) {
                seen += 1;
                if spans.len() == MAX_MATCHES {
                    spans.pop_front();
                }
                spans.push_back((m.start(), m.end()));
            }
            if start == 0 || seen > MAX_MATCHES {
                return spans.into_iter().map(|(s, e)| self.selection(s, e)).collect();
            }
            window *= 2;
        }
```
  Add a unit test in `regex_lite` that `find_iter_at(text, pos)` yields the
  same matches as `find_iter(text)` filtered to `start >= pos` when `pos`
  follows a `\n`. Add in `search.rs` tests a windowed-path test:
```rust
    #[test]
    fn windowed_find_matches_the_full_scan_tail() {
        // 12,000 lines; a 64-byte first window forces several doublings.
        let mut g = Grid::new(80, 24);
        for i in 0..12_000 {
            feed(&mut g, &format!("a{} ERR_{:04}\r\n", i % 7, i % 50));
        }
        let snapshot = g.search_text();
        for pattern in ["^a", "a", r"ERR_\d{4}", r"a3 ERR"] {
            let re = Regex::new(pattern).unwrap();
            let full = snapshot.find_newest(&re, usize::MAX);
            let windowed = snapshot.find_newest(&re, 64);
            assert_eq!(windowed, full, "pattern {pattern}");
        }
    }
```
  (`usize::MAX` makes the first window the whole text: the full scan.)
  Document on `find_newest`: a pattern that can match `\n` may differ from
  a full scan at the oldest kept matches; the first window that holds more
  than `MAX_MATCHES` drops the one match that can straddle its start. Re-run
  the timing for both patterns; report all numbers; if either is still
  > 16 ms, stop and report to the orchestrator.
- [x] Delete `tmp_find_dense_timing`. Run `cargo test --bin litty search`
  and `cargo test --bin litty regex` → PASS (incl.
  `ascii_snapshot_mapping_is_sparse` and the grid search tests).
- [x] Commit: `git add src/terminal/search.rs` (+ `src/terminal/regex_lite/mod.rs`
  if changed) + `git commit -m "fix(search): keep the newest matches when find hits the cap"`;
  body: live output stopped being counted and highlighted; the timing
  numbers.

### Task 2: paste into the history query
Type: feature · Test level: unit + e2e (task 4) · Files:
`src/app/search_ui.rs:15-61` (+ a `#[cfg(test)] mod tests` at the end),
`src/app/actions.rs:165-175`.
Interfaces: Produces, in `search_ui.rs`:
`fn is_paste_chord(platform: keymap::Platform, key: &Key, m: keymap::Mods) -> bool`
(private) and `pub(super) fn paste_into_history(s: &mut State)`.

- [x] Add at the end of `src/app/search_ui.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::is_paste_chord;
    use crate::input::{Key, NamedKey};
    use crate::keymap::{Mods, Platform};

    fn mods(ctrl: bool, shift: bool, sup: bool) -> Mods {
        Mods { ctrl, shift, sup, ..Mods::default() }
    }

    #[test]
    fn linux_paste_chords_are_recognised() {
        assert!(is_paste_chord(Platform::Linux, &Key::Character("V".into()), mods(true, true, false)));
        assert!(is_paste_chord(Platform::Linux, &Key::Named(NamedKey::Insert), mods(false, true, false)));
    }

    #[test]
    fn the_macos_paste_chord_is_recognised() {
        assert!(is_paste_chord(Platform::MacOs, &Key::Character("v".into()), mods(false, false, true)));
    }

    #[test]
    fn other_chords_are_not_paste() {
        assert!(!is_paste_chord(Platform::Linux, &Key::Character("v".into()), mods(true, false, false)));
        assert!(!is_paste_chord(Platform::Linux, &Key::Character("x".into()), mods(true, false, false)));
        assert!(!is_paste_chord(Platform::Linux, &Key::Character("R".into()), mods(true, true, false)));
        assert!(!is_paste_chord(Platform::Linux, &Key::Named(NamedKey::Insert), mods(true, false, false)));
    }
}
```
  (`Mods` is `{ctrl, alt, shift, sup}` with `Default`,
  `src/platform/input.rs:8`; check the `crate::input` re-export path used
  at the top of `search_ui.rs` and use the same.)
- [x] Add `fn is_paste_chord(..) -> bool { false }` and run
  `cargo test --bin litty paste_chord` → the two positive tests FAIL.
- [x] Implement:
```rust
/// Whether `key` is a built-in Paste chord (`Ctrl+Shift+V`, `Shift+Insert`,
/// `Cmd+V`): the history bar fills its query instead of losing the key.
fn is_paste_chord(platform: keymap::Platform, key: &Key, m: keymap::Mods) -> bool {
    keymap::resolve(platform, key, m, false) == Some(keymap::Action::Paste)
}

/// Paste the clipboard's first line into the history query.
pub(super) fn paste_into_history(s: &mut State) {
    if let Some(text) = paste_from_clipboard() {
        s.history_search.append_str(&text);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}
```
  (import `paste_from_clipboard` from where `actions.rs` imports it), and
  as the first statement of `handle_history_search_key`, before the
  `visible_rows` line:
```rust
    if is_paste_chord(keymap::PLATFORM, key, m) {
        paste_into_history(s);
        return true;
    }
```
- [x] In `src/app/actions.rs`, before `A::Paste if s.search.is_open`, add
  `A::Paste if s.history_search.is_open => paste_into_history(s),` (import
  it from `super::search_ui`), so the menu item and user `paste` bindings
  agree with the chord.
- [x] Run `cargo test --bin litty paste_chord` and `cargo test --bin litty app::`
  → PASS.
- [x] Commit: `git add src/app/search_ui.rs src/app/actions.rs` + — deviated: review fix 89a7392 adds a tested `paste_target` helper (checkpoint 1).
  `git commit -m "fix(app): paste into the history query while it is open"`;
  body: the Ctrl arm and the fallback arm swallowed `Ctrl+Shift+V` and
  `Shift+Insert`; macOS `Cmd+V` now also fills the query instead of the
  shell under the popup.

### Task 3: draw the IME preedit in the open bar
Type: feature · Test level: unit (pure helpers) + e2e (task 4) · Files:
`src/render/renderer/ui/search_box.rs:16-142`,
`src/render/renderer/ui/history_popup.rs:33-160, 341+`,
`src/render/renderer/ui/preedit.rs:9-38`,
`src/render/renderer/frame.rs:76-146, 394-433` (+ a new field and getter
on the renderer struct in `src/render/renderer/mod.rs`),
`src/render/renderer/ui/mod.rs:74-110` (ignored GPU test call sites),
`src/app/window.rs:633-645`.
Interfaces: Produces
- `search_box::query_layout(query: &str, room: usize) -> (usize, bool, usize)`
  — `(start byte of the shown tail, ellipsis shown, caret offset from box
  column 4)`.
- `search_box::build(..) -> Option<((usize, usize), usize)>` — caret
  `(col, row)` in frame cells and the exclusive preedit column limit
  `x0 + status_x` (so the preedit never covers the counter or `.*` badge).
- `history_popup::query_caret(geometry: (usize, usize, usize, usize, usize), query: &str) -> Option<(usize, usize)>`;
  `history_popup::build(..) -> Option<((usize, usize), usize)>` — caret and
  limit `x0 + popup_w - 1`.
- `preedit::build(cells, preedit, cursor, limit: usize, bg: u32, dirty)` —
  `limit` exclusive column bound; `bg` the cell background (`BG_UNDERLINE`
  for the shell; `BAR_PREEDIT_BG = 0x1819_2490 | BG_UNDERLINE` in a bar:
  the underline style lives in the low 3 bits, `BG_UNDERLINE_MASK = 0x07`,
  `src/terminal/grid/cell.rs:16-18`, which the bars' colour leaves 0).
- `fn preedit_anchor(shell: Option<(usize, usize)>, history: Option<((usize, usize), usize)>, find: Option<((usize, usize), usize)>, cols: usize) -> Option<PreeditAnchor>`
  in `frame.rs`, with
  `struct PreeditAnchor { at: (usize, usize), limit: usize, in_bar: bool }`
  (`#[derive(Debug, PartialEq, Eq, Clone, Copy)]`) — history first, then
  find, then the shell (`limit = cols`).
- `Renderer::ime_bar_anchor(&self) -> Option<(usize, usize)>` — last
  frame's bar caret as `(col, grid row)`.

- [x] Tests first. In `search_box.rs` `mod tests` (import `query_layout`):
```rust
    #[test]
    fn query_layout_shows_the_tail_and_places_the_caret() {
        assert_eq!(query_layout("abc", 20), (0, false, 3));
        let long = "a".repeat(30);
        // 9 chars + the ellipsis fill the 10 cells.
        assert_eq!(query_layout(&long, 10), (21, true, 10));
        assert_eq!(query_layout("日本", 20), (0, false, 4));
        assert_eq!(query_layout("", 20), (0, false, 0));
    }
```
  In `history_popup.rs` `mod tests` (line 341, import `query_caret`,
  `geometry`):
```rust
    #[test]
    fn query_caret_follows_the_query_and_stops_at_the_border() {
        let g = geometry(100, 40).unwrap();
        let (x0, y0, w, _, _) = g;
        assert_eq!(query_caret(g, ""), Some((x0 + 4, y0 + 1)));
        assert_eq!(query_caret(g, "ls"), Some((x0 + 6, y0 + 1)));
        // Long queries are cut at `w - 6` chars, as `build` draws them.
        let long = "a".repeat(w + 10);
        assert_eq!(query_caret(g, &long), Some((x0 + 4 + (w - 6), y0 + 1)));
    }
```
  (`x0 + 4 + w - 6 = x0 + w - 2 < x0 + w - 1`, so the capped caret is
  always inside the border, matching `build` at lines 150-158.)
  In `frame.rs`, a new `#[cfg(test)] mod tests`:
```rust
#[cfg(test)]
mod tests {
    use super::{preedit_anchor, PreeditAnchor};

    #[test]
    fn preedit_goes_to_the_shell_without_a_bar() {
        assert_eq!(preedit_anchor(Some((1, 5)), None, None, 80),
            Some(PreeditAnchor { at: (1, 5), limit: 80, in_bar: false }));
        assert_eq!(preedit_anchor(None, None, None, 80), None);
    }

    #[test]
    fn an_open_bar_takes_the_preedit_history_first() {
        let find = Some(((40, 2), 70));
        let history = Some(((10, 8), 60));
        assert_eq!(preedit_anchor(Some((1, 5)), None, find, 80),
            Some(PreeditAnchor { at: (40, 2), limit: 70, in_bar: true }));
        assert_eq!(preedit_anchor(Some((1, 5)), history, find, 80),
            Some(PreeditAnchor { at: (10, 8), limit: 60, in_bar: true }));
        assert_eq!(preedit_anchor(None, None, find, 80),
            Some(PreeditAnchor { at: (40, 2), limit: 70, in_bar: true }));
    }
}
```
- [x] Add stubs (`query_layout` → `(0, false, 0)`, `query_caret` → `None`,
  `preedit_anchor` → `None`) and run
  `cargo test --bin litty -- query_layout query_caret preedit_` → FAIL.
- [x] Implement:
  - `query_layout`: the loop at `search_box.rs:111-125` moved out —
    `total` = sum of `char_width(c).max(1)`; `budget = if total > room
    { room.saturating_sub(1) } else { room }`; walk `char_indices().rev()`
    as today; caret offset = `shown + ellipsis as usize`; empty query →
    `(0, false, 0)`. `build` draws with it (same pixels as before) and
    returns `Some(((x0 + 4 + offset, y0 + 1), x0 + status_x))`.
  - `query_caret`: `let col = x0 + 4 + query.chars().count().min(popup_w.saturating_sub(6));`
    `(col < x0 + popup_w - 1).then_some((col, y0 + 1))`; `build` draws its
    cursor glyph at that caret (empty and non-empty query) and returns
    `query_caret(..).map(|c| (c, x0 + popup_w - 1))`.
  - `preedit::build`: stop when `col + w > limit`; write `bg` instead of
    the hardcoded `BG_UNDERLINE`.
  - `preedit_anchor`: `history.or(find).map(|(at, limit)| PreeditAnchor { at, limit, in_bar: true })
    .or(shell.map(|at| PreeditAnchor { at, limit: cols, in_bar: false }))`.
  - `collect_overlays`: keep the link preview first; build the find box,
    then the history popup, keeping their returns; then
```rust
        let anchor = preedit_anchor(active_cur, history_caret, find_caret, cols);
        self.ime_bar_anchor = anchor
            .filter(|a| a.in_bar)
            .and_then(|a| Some((a.at.0, a.at.1.checked_sub(top_rows)?)));
        let mut cursor = active_cur;
        if let Some(a) = anchor
            && !preedit.is_empty() && a.at.1 < total_rows && a.at.0 < a.limit {
                let bg = if a.in_bar { BAR_PREEDIT_BG } else { BG_UNDERLINE };
                let end = ui::preedit::build(&mut self.cells(cols), preedit, a.at, a.limit, bg, dirty);
                if !a.in_bar { cursor = Some(end); }
            }
```
    then the inspector last; `BAR_PREEDIT_BG` is one `pub(in crate::render::renderer) const`
    in `ui/preedit.rs`. The shell cursor is hidden while a bar is open
    (`frame.rs:144`), so `cursor` stays `active_cur` then.
  - Renderer field `ime_bar_anchor: Option<(usize, usize)>`, initialised
    `None`, reset to `None` at the start of `render_panes` (before any
    early return such as a failed frame acquire) and set only in
    `collect_overlays`; getter `pub fn ime_bar_anchor(&self) -> Option<(usize, usize)>`.
  - `src/app/window.rs:634-645`: `let ime_cell = s.renderer.ime_bar_anchor().map(|(col, row)| (row, col)).or(cursor_cell);`
    and use `ime_cell` in place of `cursor_cell` for the area.
- [x] Update the ignored GPU test (`ui/mod.rs:74-110`) for the new
  `build` returns/arguments; `cargo test --no-run` must compile it.
- [x] Run `cargo test --bin litty` → PASS.
- [x] Commit: `git add` the files above + — deviated: review fix 7b8907e adds `fg` (`BAR_PREEDIT_FG`) and a pure `placements` helper with tests (checkpoint 1).
  `git commit -m "fix(render): draw the ime preedit in the open find or history bar"`.

### Task 4: Verification & Docs
Type: docs + verification.

Open from checkpoint 1 (task review of tasks 1–3, approved round 2; Minor):
add to the backlog follow-ups — (1) find's full scan scales with a large
configured `scrollback-limit` (dense `.` ≈130 ms at 100 MB, inferred; live
refresh pacing ignores find time); (2) `is_paste_chord` uses the built-in
table, so a user who rebinds `Ctrl+Shift+V` still pastes in the history
bar; (3) no test pins the bar-vs-shell preedit colour choice
(`frame.rs:151-155`); (4) `0xF2F2_F780` duplicated in `QUERY_FG` ×2 and
`BAR_PREEDIT_FG`. E2E (b) must also exercise menu/`keybind` Paste only if
reachable; `paste_target` unit tests cover the routing.

- [x] Run, outside the sandbox, and quote results: `cargo check`, — done on 2a489af: check, check --target x86_64-unknown-linux-gnu, clippy -D warnings, git diff --check clean; cargo test 1110 + 24 passed, 0 failed; warm_overlay_builders_do_not_allocate --ignored 1 passed (GPU adapter present). macOS not run.
  `cargo check --target x86_64-unknown-linux-gnu`, `cargo test`,
  `cargo clippy --all-targets -- -D warnings`, `git diff --check`, and
  `cargo test -- --ignored warm_overlay_builders_do_not_allocate` (needs a
  GPU adapter; report if none).
- [x] E2E under Xvfb (`Xvfb :99`) + X11 backend, driven by a scratch — done (scratch report outside the repo): (a) PASS `10000/10000+`, bottom rows highlighted (needed `scrollback-limit` raised: the default 10 MB keeps ~7.1k of 12k lines); (b) PASS Ctrl+Shift+V and Shift+Insert fill the query, shell untouched; (c) PASS on 2a489af after a fix: the first run showed the bar placeholder under the preedit → fix commit 2a489af (deviation); Unikey drew no candidate window, so `window.rs` candidate area unverified. Setup deviations: lavapipe `VK_ICD_FILENAMES`, X input focus set by hand (no WM), Escape under XIM+Unikey closes the bar instead of cancelling the preedit (pre-existing, not changed here).
  Python script (outside the repo) that copies the XTEST setup of
  `scripts/linux/x11_smoke.py:34-61` (no `xdotool` here) and adds separate
  `down(keysym)` / `up(keysym)` calls (`XTestFakeKeyEvent(display, code, 1|0, 0)`
  + `XFlush`) so chords hold their modifiers; screenshots with
  `ffmpeg -loglevel error -f x11grab -video_size <WxH> -i :99 -frames:v 1 <png>`
  (`import`/`scrot` are absent). A `reader` subagent reads the PNGs and
  returns text findings:
  (a) `litty -e sh -c 'i=0; while [ $i -lt 12000 ]; do echo x$i; i=$((i+1)); done; exec sh'`,
      open find (`Ctrl+Shift+F`), type `x` → counter `…/10000+` and the
      last rows (`x11999`) highlighted;
  (b) `printf hello | xclip -selection clipboard`, `Ctrl+R`, then
      `Ctrl+Shift+V` → query shows `hello`; repeat with `Shift+Insert`;
  (c) run litty and `ibus-daemon -drx` inside one
      `dbus-run-session --` (ibus needs a session bus), select the Unikey
      engine (`ibus engine Unikey`), launch litty with
      `XMODIFIERS=@im=ibus`, open find, type `tieeng` → the underlined
      preedit appears inside the find box after `❯`, not at the shell
      prompt; repeat in the history bar. If ibus cannot attach under Xvfb,
      report (c) as not verified with the error.
- [x] Backlog `docs/plans/2026-11-26-full-test-fix-backlog.md`: on the
  three items add `Fixed on fix/linux-ux-polish, tick after merge: <one
  line>`; on the zenity `alert` `.output()` item add `Not reproduced
  (2026-12-03, this host): under Xvfb, `strace -f -e trace=execve,clone,clone3,exit_group
  zenity --info --text hi --timeout=2 2>&1 | cat` (`env -i` with and
  without `DBUS_SESSION_BUS_ADDRESS`) reached EOF on the pipe 2.3 s after
  start with a session bus and 2.9 s without one, no child outliving
  zenity (GLib's dbus-launch autolaunch fails:
  dbus-x11 not installed). No session bus + dbus-x11 is untested.` plus
  `Parked until a user reports it (user decision 2026-12-03).` (leave
  `[ ]`). Add follow-ups: "macOS pass for fix/linux-ux-polish: compile and
  clippy; Cmd+V into the history query untested; `set_ime_cursor_area` is
  a no-op on macOS (`src/platform/macos/native/window.rs:586`), so the
  candidate window does not follow the bars" (S4, L, macOS); "the find box
  swallows `Shift+Insert` (`src/app/search_ui.rs` `handle_search_key`)"
  (S4, L); "a user `keybind` mapping another chord to `paste` is swallowed
  while the history bar is open" (S4, L).
- [x] Docs: `docs/guide/shortcuts.md:43` history row: "paste (`Cmd+V` /
  `Ctrl+Shift+V` / `Shift+Insert`) fills the query"; `docs/guide/features.md:13`
  find bullet: highlight is capped at the newest 10,000 matches.
- [x] Final gate (global CLAUDE.md "Before reporting done"), then — code-review-strict: general reviewer only (gate not high-risk), 2 rounds, Approved; round 1 Important ×2 (call-site wiring without a unit test) accepted with e2e (b)/(c) as evidence + backlog follow-up; Minors fixed or in the backlog.
  `code-review-strict`.
- [x] Commit: `git add docs/plans/2026-11-26-full-test-fix-backlog.md docs/guide/shortcuts.md docs/guide/features.md docs/plans/2026-12-03-linux-ux-polish.md`
  + `git commit -m "docs: record the linux ux polish fixes"`.
- [x] CI note for the PR body: CI runs `cargo test` (new unit tests run);
  the e2e checks ran locally only — quote their findings.

# Search, links, text and render fixes (backlog group 5) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close the group 5 items of
[the fix backlog](2026-11-26-full-test-fix-backlog.md) that have a root
cause: ISSUE-038, ISSUE-042, ISSUE-041, ISSUE-040, ISSUE-037, ISSUE-039,
ISSUE-032; close ISSUE-034 as matching the spec; record ISSUE-033 and
ISSUE-036 as not fixed here (evidence in
[the issue note](../validation/2026-11-23-full-test-issues.md)).

**Architecture:** each fix stays in the module that owns the behavior.
History popup text entry moves into `HistorySearch::type_key`
(`src/app/history_ui.rs`) so Space is typed (038). The scanlines example
keeps alpha (042). Plain-text link detection in
`Grid::find_hyperlink_candidate_at` (`src/terminal/grid/links.rs`) shares
the OSC 8 scheme list (041) and scans the whole soft-wrapped logical line
(040). `src/shell/litty.bash` titles the running command (037). The find
box re-runs on new output, throttled, through a grid output counter and a
pure throttle on `SearchBar` (039). The initial window size includes the
Linux title-bar band (032). No new dependency.

**Tech Stack:** Rust 2024, bash, GLSL (naga), existing PTY test harness
(`tests/yo_shells.rs`).

**Branch:** `fix/search-links-render` (created from `main` at `7dcca6e`).

## Confirmed Requirements

- **D6** ISSUE-034: no code change. Litty already replies
  `EINVAL:unsupported delete selector` when the command carries `i=`/`I=`
  (`src/terminal/graphics/kitty.rs:224-227`, test
  `src/terminal/graphics/tests.rs:774`); the test case sent `a=d,d=Q`
  without an id, and the kitty spec sends no reply without `i`/`I`
  (`kitty_reply`, `kitty.rs:116`). Close as matching the spec. (user,
  2026-11-30)
- **D7** ISSUE-042: fix the example shader (scale rgb, keep the texture's
  alpha); the post-process pass is unchanged. (user, 2026-11-30)
- ISSUE-033 (complex script shaping): out of this group; it needs an
  architecture decision (shaping engine, binary-size budget) through
  `architecture-strict` on its own branch. (user, 2026-11-30)
- ISSUE-036: left out of this plan until a reproduction gives a root
  cause (`bugfix-strict`); it reproduces on the headless GNOME Wayland
  harness, so the follow-up starts there. (user, 2026-11-30)
- ISSUE-032 server-side frames: the platform layer has no resize call,
  so a window the compositor frames (KDE, sway tiled) still opens 2 rows
  taller than configured. Accepted; a platform `request_inner_size` is a
  backlog follow-up recorded in Task 8. (user, 2026-11-30, after Task 7
  review)
- ISSUE-039 lock hold: the live refresh backs off adaptively: the next
  one waits `max(LIVE_REFRESH_INTERVAL, 10 × last copy time)`, so the
  scrollback copy holds the grid lock at most ~10% of the time while
  output streams; measured with `+bench-pty-throughput-gui` in Task 8.
  (user, 2026-11-30, after Task 6 review)
- ISSUE-038, -041, -040, -037, -039, -032: the issue note's "Expected".

## Decision Log

- D6, D7, ISSUE-033 split → not posted: no ticket system; recorded here,
  in the backlog Decisions list and the issue note `Status:` lines
  (Task 8), and in these PR description lines:
  - "ISSUE-034 closed: Litty replies EINVAL to an unknown delete selector
    when the command has i=/I=; without an id the kitty spec sends no
    reply (D6)."
  - "ISSUE-042: the scanlines example keeps the window's alpha (D7)."
  - "ISSUE-033 moves to its own ADR (shaping engine); ISSUE-036 stays open
    pending a reproduction."

## Scope Map

Invariant A (038): every printable key the find box types into its query,
the history popup types into its query.

- `handle_history_search_key` (`src/app/search_ui.rs:14-58`) Space → in
  (Task 1).
- IME commit into the popup (`src/app/ime.rs:23`) → none: already appends
  text including spaces.
- Paste into the popup (`actions.rs`) → none: not reported; unchanged.

Invariant B (042): a shipped example shader leaves an opaque window opaque.

- `examples/shaders/scanlines.glsl` → in (Task 2).
- `examples/shaders/invert.glsl` → none: writes alpha 1.0.

Invariant C (041): a link Litty opens from OSC 8 is also recognised in plain
text.

- Plain-text matcher (`links.rs:51-87`) → in (Task 3).
- `osc8_target_on` scheme list (`links.rs:469`) → in (Task 3, shared const).
- Opening the link (`open` / `xdg-open`, one argument) → none: unchanged.

Invariant D (040): Ctrl/Cmd+Click opens the whole link or path, however it
wraps.

- Plain-text URL and implicit path detection → in (Task 4).
- OSC 8 explicit links across rows → none: the URI comes from the escape,
  not the text.
- Hover underline across rows → out (follow-up: the underline marks only
  the hovered row's part, since `Hyperlink` holds one row; the opened
  target is whole).
- Double-click selection → none: `block_selection` already joins wraps.

Invariant E (037): with the `title` feature every integrated shell titles
the window with the directory at the prompt and the command while it runs.

- bash ≥ 4.4 (PS0 path) and bash 3.2 (DEBUG trap path) → in (Task 5).
- bash with another DEBUG-trap owner (bash-preexec) → out (follow-up:
  `litty.bash` installs no trap then, so no command title).
- zsh, elvish → none: already title the command.
- fish → none: fish sets the title itself (`fish_title`).
- nushell → out (follow-up: check `litty.nu` command titles; not reported).

Invariant F (039): while the find box is open its matches follow the
active pane's text.

- New output in the searched pane → in (Task 6).
- Focus moving to another pane → none: `render_active` already re-runs
  (`src/app/window.rs:508-511`).
- Clear screen / reset from the UI → none: produces no PTY output; next
  output refreshes.

Invariant G (032): `window-width` × `window-height` give that many columns
and rows.

- Linux initial window (`build_window`, `src/app/window.rs:72-82`) → in
  (Task 7).
- Linux on a compositor that turns out to draw server-side decorations
  (`server_decorations()` known only after the window exists) → out
  (follow-up: the window then has 2 rows more than asked).
- macOS → none: not reported; native title bar.
- Torn-off tabs → none: keep their old window size.

Not in this plan:

- ISSUE-033 → out (user excluded; ADR follow-up).
- ISSUE-036 → out: no root cause yet. Units in
  `Grid::placeholder_draw` and `frame.rs:296-305` agree (physical pixels);
  the seam shows only on Wayland with fractional scale, so it needs a
  reproduction on a fractional-scale GNOME session before a fix is
  planned (`bugfix-strict`).

## Impact Map

- `HistorySearch::type_key` (new) → `handle_history_search_key` → before:
  Character without Cmd/Alt appended, Space ignored; after: same, plus
  Space without Ctrl/Cmd/Alt appended → intended (Task 1 test).
- `TEXT_LINK_PREFIXES` / `LINK_SCHEMES` → `find_hyperlink_candidate_at`,
  `osc8_target_on` → before: plain text http(s) only; after: http(s),
  ftp(s), mailto, with today's minimum length (more than 7 characters:
  http(s) behaves exactly as before, a bare `https://` included; a bare
  `mailto:`, `ftp://` or `ftps://` is not a link) → intended (Task 3
  tests); OSC 8 result
  unchanged (existing `osc8_file_links_only_resolve_on_this_host` and
  scheme tests keep passing).
- `find_hyperlink_candidate_at` logical-line scan → callers
  `update_hovered_link` (`src/app/pointer.rs:212`), the hover cache check
  (`pointer.rs:153-169`), `find_hyperlink_at`, benchmarks
  (`latency_benchmarks.rs:389`, `:412`) → before: span and text from one
  row; after: text from the logical line, `start_col`/`end_col` still on
  the hovered row (clipped) → intended (Task 4 tests); the cache compares
  row-local columns, which stay row-local.
- `Grid::output_seq` (new, bumped in `feed_bytes` and `feed_byte`) → hot
  PTY path: one `wrapping_add` per call, no allocation → intended (Task 6).
- `refresh_search` → callers in `actions.rs:102`, `:165`, `ime.rs:30`,
  `search_ui.rs` keys, `window.rs:511`, `:639`, `:657` (resize) →
  unchanged behavior (delegates to
  `rerun_search(s, false)`); it also records the output it searched.
- `SearchBar` gains `seen_output`, `refreshed_at` → `SearchBar::new`,
  `close` → intended (Task 6 test).
- `initial_inner_size` (new) → `build_window` → before on Linux: height
  `rows × ch + 2 × pad_y`; after: plus one 2-cell band → intended
  (Task 7 test); macOS unchanged (test).

## Existing Data & States

- A find box open when the new build starts → none: state is per process.
- User shell configs that already set `PS0` → `litty.bash` prepends to
  the existing `PS0` as today; the title part is prepended too (Task 5).
- User shaders copied from the old scanlines example → unchanged; only
  the shipped example changes.
- Saved window sizes → none: Litty does not persist window size.

## Global Constraints

- Project rules: `CLAUDE.md` (hot path zero allocation, grid lock hold
  time, platform parity, keymap rules, verification list, commit format).
  Global rules: `~/.claude/CLAUDE.md`.
- Verification (each task, before its commit checkpoint): `cargo check`,
  `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside
  the sandbox; PTY tests need `openpty`), `cargo clippy --all-targets --
  -D warnings`, `git diff --check`.
- One commit per issue, Conventional Commits; commit only when the user
  asks (checkpoints say `Ready to commit`). Stage files explicitly.
- No new dependency, no config key, no keybinding change.

## Technical Defaults

- 039 throttle: at most one live refresh per 200 ms per window
  (`LIVE_REFRESH_INTERVAL`), plus a trailing one when output stops — a
  full scrollback copy under the grid lock every frame would break the
  lock-hold-time rule. A live refresh keeps the focused match (same start)
  and never scrolls the viewport; key-driven refreshes behave as before.
- 040 bound: a link spans at most 64 rows (`LINK_MAX_ROWS`, a 4096-byte
  path at 64 columns), so a pathological wrapped line costs a bounded scan.
- 041: prefixes are matched case-sensitively in lowercase, as http(s) is
  today; `mailto:` needs no `//`; the minimum link length stays as today
  (more than 7 characters).
- 037: bash ≥ 4 takes the title from the line Enter accepts
  (`READLINE_LINE` in the existing `\C-m` binding), so commands history
  leaves out are titled correctly; a multi-line command's lines are joined
  with spaces (zsh strips the newlines). bash 3.2 uses `history 1` and
  gives no command title to a command history did not record
  (`ignorespace`, `ignoredups` repeats).
- 032: one band is 2 cells, as `State::bands_for` and
  `Renderer::tab_strip_top` draw it.

## Risks & Rollback

- 039 lock hold: a refresh copies the scrollback under the grid lock, at
  most every 200 ms while output streams and only while the find box is
  open → measured by the e2e check (no visible stall while `yes` floods
  with the box open) → revert Task 6's commit.
- 039 idle CPU: no deadline is set once the output was searched (unit
  test `Idle`) → check `top` idle 0% with the box open and no output.
- 039 allocation: a live refresh allocates a text snapshot and the match
  list, at most 5 times a second, on the main thread and only while the
  box is open; the PTY parsing hot path only gains a counter add.
- 040 lock hold: a hover scan copies at most 64 rows under the grid lock
  per Ctrl-held mouse move (bounded by `LINK_MAX_ROWS`).
- 037: `PS0='${_litty_cmd_title}'` needs `promptvars` (on by default;
  off, the literal text prints before each command); a user binding that
  replaces `\C-m` after the integration loads loses the command title
  (as it already loses `yo`) → revert Task 5's commit restores cwd-only
  titles.
- 037 bash 3.2 (macOS `/bin/bash`, DEBUG-trap path) is not exercised by
  the Linux PTY test → Task 8 macOS e2e, or reported unverified.
- 032: on an SSD Wayland compositor the window opens 2 rows taller than
  asked → follow-up listed; revert Task 7's commit.
- 040: hover underline covers only the hovered row → follow-up listed.
- No persisted data, API or message format changes.

### Task 1: History popup types Space (ISSUE-038)

Type: bugfix · Test level: unit
Files: `src/app/history_ui.rs` (impl `HistorySearch`, after `append_char`
at line 123; tests module at line 224), `src/app/search_ui.rs:14-58`.
Interfaces: Produces `pub(super) fn type_key(&mut self, key: &Key, m: Mods) -> bool`
on `HistorySearch` (`Key`, `NamedKey` from `crate::input`, `Mods` from
`crate::keymap`).

- [x] Add the failing test to the `tests` module of `src/app/history_ui.rs`:

```rust
    #[test]
    fn space_is_typed_into_the_query() {
        use crate::input::{Key, NamedKey};
        let mut s = search(&["zeta neg", "zeta ok"]);
        for c in "zeta !neg".chars() {
            let key = if c == ' ' { Key::Named(NamedKey::Space) } else { Key::Character(c.to_string()) };
            assert!(s.type_key(&key, crate::keymap::Mods::default()), "{c:?} not typed");
        }
        assert_eq!(s.query, "zeta !neg");
        assert_eq!(s.view().match_count(), 1);
        assert_eq!(s.selected_command(), Some("zeta ok"));
        // Shortcuts are not text.
        let cmd = crate::keymap::Mods { sup: true, ..Default::default() };
        assert!(!s.type_key(&Key::Character("v".into()), cmd));
        let ctrl = crate::keymap::Mods { ctrl: true, ..Default::default() };
        assert!(!s.type_key(&Key::Named(NamedKey::Space), ctrl));
        assert_eq!(s.query, "zeta !neg");
    }
```

- [x] Add `type_key` with today's behavior only (characters, no Space) so
  the test compiles, after `append_char`:

```rust
    /// Type `key` into the query when it is text: a character key or Space
    /// without Ctrl, Cmd or Alt. Returns whether it was typed.
    pub(super) fn type_key(&mut self, key: &crate::input::Key, m: crate::keymap::Mods) -> bool {
        use crate::input::Key;
        let text = match key {
            Key::Character(ch) if !m.ctrl && !m.sup && !m.alt => ch.as_str(),
            _ => return false,
        };
        text.chars().for_each(|c| self.append_char(c));
        true
    }
```

- [x] Run `cargo test --bin litty space_is_typed_into_the_query`; expect FAIL: `"' '" not typed` (Space dropped, the
  reported symptom).
- [x] Add the Space arm as the first arm of the `match key` in `type_key`:

```rust
            Key::Named(crate::input::NamedKey::Space) if !m.ctrl && !m.sup && !m.alt => " ",
```

- [x] Use it in `handle_history_search_key` (`src/app/search_ui.rs`):
  replace the arm
  `Key::Character(ch) if !m.sup && !m.alt => ch.chars().for_each(|c| hs.append_char(c)),`
  with `_ if hs.type_key(key, m) => {}` (keep it after the Ctrl and Alt+S
  arms, before `Key::Character(_) => return false`).
- [x] Run the test again; expect PASS. Run `cargo test` for the
  `history_ui` and `search_ui` modules.
- [x] Ready to commit: `src/app/history_ui.rs`, `src/app/search_ui.rs` —
  `fix(search): type space into the history search query`

### Task 2: Scanlines example keeps alpha (ISSUE-042)

Type: bugfix · Test level: unit (GPU readback through the existing
`shade` helper, skipped without a GPU) + e2e
Files: `examples/shaders/scanlines.glsl`,
`src/render/backend/linux_gpu/shader.rs` (tests module, line 133;
`shade` helper at line 218).

- [x] Add the failing test to the `tests` module of `shader.rs`:

```rust
    /// The shipped scanlines example darkens rows but keeps an opaque
    /// window opaque (`Blend::Replace` writes the shader's alpha as is).
    #[test]
    fn scanlines_example_keeps_alpha() {
        let src = include_str!("../../../../examples/shaders/scanlines.glsl");
        let Some(pixels) = shade(src, [0.2, 0.4, 0.6, 1.0], false) else { return };
        for (i, px) in pixels.chunks_exact(4).enumerate() {
            assert_eq!(px[3], 255, "pixel {i}: {px:?}");
        }
    }
```

- [x] Run `cargo test scanlines_example_keeps_alpha`; expect FAIL with an
  alpha byte below 255 (every row's `s` is below 1 at `iTime` 0: the
  reported translucency). If it prints `no GPU; skipping`, report that the
  RED could not run and rely on the Task 8 e2e.
- [x] Add to the `tests` module of `shader.rs`:

```rust
    #[test]
    fn example_shaders_compile() {
        for (name, src) in [
            ("invert", include_str!("../../../../examples/shaders/invert.glsl")),
            ("scanlines", include_str!("../../../../examples/shaders/scanlines.glsl")),
        ] {
            validate_postfx(&postfx::wrap(src)).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
```

- [x] Replace the body of `examples/shaders/scanlines.glsl` with:

```glsl
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float s = 0.85 + 0.15 * sin(fragCoord.y * 1.5 + iTime * 4.0);
    vec4 c = texture(iChannel0, uv);
    // Darken the color only: scaling alpha too would let the desktop show
    // through an opaque window.
    fragColor = vec4(c.rgb * s, c.a);
}
```

- [x] Run `cargo test -- example_shaders_compile scanlines_example_keeps_alpha`
  (Linux); expect PASS.
- [x] Ready to commit: `examples/shaders/scanlines.glsl`,
  `src/render/backend/linux_gpu/shader.rs` —
  `fix(render): keep alpha in the scanlines example shader`

### Task 3: Plain-text links use the OSC 8 schemes (ISSUE-041)

Type: bugfix · Test level: unit
Files: `src/terminal/grid/links.rs:51-87` (URL loop), `:469` (scheme
list); `src/terminal/grid/tests.rs` (after `url_detection`, line 1661).
Interfaces: Produces module consts `LINK_SCHEMES: [&str; 5]`,
`TEXT_LINK_PREFIXES: [&str; 5]` in `links.rs`.

- [x] Add the failing test to `src/terminal/grid/tests.rs`:

```rust
#[test]
fn plain_text_links_use_the_osc8_schemes() {
    let mut g = Grid::new(80, 3);
    feed(
        &mut g,
        "mail mailto:someone@example.com.\r\n\
         get ftp://ftp.example.com/file and ftps://x.example/f\r\n\
         bare mailto: here",
    );
    let mail = g.find_hyperlink_at(0, 10, None).expect("mailto link");
    assert_eq!((mail.url.as_str(), mail.start_col, mail.end_col, mail.is_path), ("mailto:someone@example.com", 5, 30, false));
    let ftp = g.find_hyperlink_at(1, 10, None).expect("ftp link");
    assert_eq!((ftp.url.as_str(), ftp.start_col, ftp.end_col, ftp.is_path), ("ftp://ftp.example.com/file", 4, 29, false));
    let ftps = g.find_hyperlink_at(1, 40, None).expect("ftps link");
    assert_eq!((ftps.url.as_str(), ftps.start_col, ftps.end_col), ("ftps://x.example/f", 35, 52));
    // A scheme with nothing after it is not a link (`mailto:` has no `/`,
    // so no path is found either).
    assert_eq!(g.find_hyperlink_at(2, 7, None), None);
}
```

- [x] Run `cargo test plain_text_links_use_the_osc8_schemes`; expect FAIL
  on `mailto link` (`None`: only http(s) is matched).
- [x] In `links.rs`, add at module level (after `NO_WITNESS`):

```rust
/// URI schemes Litty opens, from OSC 8 links and from plain text.
const LINK_SCHEMES: [&str; 5] = ["http", "https", "ftp", "ftps", "mailto"];
/// How a link in plain text starts: one of `LINK_SCHEMES` and its separator.
/// Longer prefixes first, so `https://` is not read as `http`.
const TEXT_LINK_PREFIXES: [&str; 5] = ["https://", "http://", "ftps://", "ftp://", "mailto:"];
```

- [x] Replace the URL loop body's prefix test and length check
  (`links.rs:53-73`) with:

```rust
            let starts_with = |pat: &str| pat.chars().enumerate().all(|(k, p)| chars.get(idx + k) == Some(&p));
            if let Some(prefix) = TEXT_LINK_PREFIXES.iter().find(|p| starts_with(p)) {
                let start = idx;
                let prefix_len = prefix.chars().count();
                let mut end = idx + prefix_len;
```

  keep the `while end < chars.len()` stop-character loop,
  `trim_trailing_punctuation` and the length check `end > start + 7`
  unchanged (it keeps http(s) as today and already rejects a bare
  `mailto:`, `ftp://` or `ftps://`).
- [x] In `osc8_target_on`, delete the local `const SCHEMES` and use
  `LINK_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme))`.
- [x] Run the new test, `url_detection`,
  `test_hyperlink_candidate_lock_free_resolution` and the `osc8_*` tests;
  expect PASS.
- [x] Update `docs/guide/features.md:11`: plain-text detection recognises
  `http(s)`, `ftp(s)` and `mailto` links (the same schemes as OSC 8).
- [x] Ready to commit: `src/terminal/grid/links.rs`,
  `src/terminal/grid/tests.rs`, `docs/guide/features.md` —
  `fix(grid): detect ftp and mailto links in plain text`

### Task 4: Links and paths across soft wraps (ISSUE-040)

Type: bugfix · Test level: unit
Files: `src/terminal/grid/links.rs:24-122` (`find_hyperlink_candidate_at`,
after the OSC 8 branch); `src/terminal/grid/tests.rs`.
Interfaces: Consumes `Grid::abs_line`, `line_cells`, `line_wrapped`
(`storage.rs:79-108`), `first_line` (`viewport.rs:113`), `cell_char`
(`clusters.rs:45`). Produces const `LINK_MAX_ROWS: usize = 64` in
`links.rs`. Signature of `find_hyperlink_candidate_at` unchanged.

- [x] Add the failing test to `src/terminal/grid/tests.rs`:

```rust
#[test]
fn soft_wrapped_links_are_found_whole_from_every_row() {
    let path = format!("/tmp/{}/file.txt", "d".repeat(60)); // 74 chars: rows 0-2
    let url = format!("https://example.com/{}", "u".repeat(50)); // 70 chars: rows 3-5
    let mut g = Grid::new(30, 8);
    feed(&mut g, &format!("{path}\r\n{url}\r\n/tmp/a\r\nb/c"));
    for (row, col, span) in [(0, 3, (0, 29)), (1, 10, (0, 29)), (2, 5, (0, path.len() - 61))] {
        match g.find_hyperlink_candidate_at(row, col) {
            Some(HyperlinkCandidate::ImplicitPath { row: r, start_col, end_col, token }) => {
                assert_eq!((r, start_col, end_col, token.as_str()), (row, span.0, span.1, path.as_str()), "row {row}");
            }
            other => panic!("row {row}: {other:?}"),
        }
    }
    for (row, col, span) in [(3, 0, (0, 29)), (4, 12, (0, 29)), (5, 4, (0, 9))] {
        let link = g.find_hyperlink_at(row, col, None).unwrap_or_else(|| panic!("url row {row}"));
        assert_eq!((link.row, link.start_col, link.end_col, link.url.as_str()), (row, span.0, span.1, url.as_str()));
    }
    // A hard line break still ends a path.
    match g.find_hyperlink_candidate_at(7, 0) {
        Some(HyperlinkCandidate::ImplicitPath { token, .. }) => assert_eq!(token, "b/c"),
        other => panic!("{other:?}"),
    }
}
```

- [x] Run it; expect FAIL on row 0: the token is `/tmp/` plus 25 `d`s, the
  path cut at the wrap (the reported symptom).
- [x] In `links.rs`, add after `TEXT_LINK_PREFIXES`:

```rust
/// Most rows a link detected in text may span (a 4096-byte path at 64
/// columns), so a pathological wrapped line costs a bounded scan.
const LINK_MAX_ROWS: usize = 64;
```

- [x] Replace `let chars: Vec<char> = r.iter().map(|c| self.cell_char(c)).collect();`
  with a scan of the logical line around the hovered row, and shift `col`
  into it:

```rust
        // The logical line the hovered row belongs to: soft-wrapped rows
        // before and after it, so a wrapped URL or path is read whole.
        let line = self.abs_line(row);
        let mut first = line;
        while first > self.first_line() && line - first < LINK_MAX_ROWS / 2 && self.line_wrapped(first - 1) {
            first -= 1;
        }
        let mut last = line;
        while last - first + 1 < LINK_MAX_ROWS && self.line_wrapped(last) && self.line_cells(last + 1).is_some() {
            last += 1;
        }
        let mut chars: Vec<char> = Vec::with_capacity((last - first + 1) * self.cols);
        for l in first..=last {
            match self.line_cells(l) {
                Some(cells) => chars.extend(cells.iter().map(|c| self.cell_char(c))),
                None => chars.extend(r.iter().map(|c| self.cell_char(c))),
            }
        }
        // Offset of the hovered row in `chars`; spans are reported on that row.
        let row_start = (line - first) * self.cols;
        let col = row_start + col;
        let on_row = |start: usize, end: usize| (start.max(row_start) - row_start, end.min(row_start + self.cols) - 1 - row_start);
```

  then, in the URL branch, build the result with
  `let (start_col, end_col) = on_row(start, end);` and use those fields;
  in the path branch likewise for `ImplicitPath`. (`end` is exclusive in
  both branches; both only return when `start <= col < end`, so the
  clipped span is non-empty.)
- [x] Run the new test, `url_detection`,
  `test_hyperlink_candidate_lock_free_resolution`,
  `double_click_selects_entire_soft_wrapped_path` and the pointer tests
  (`src/app/pointer.rs:267-287`); expect PASS.
- [x] Ready to commit: `src/terminal/grid/links.rs`,
  `src/terminal/grid/tests.rs` —
  `fix(grid): read links and paths across soft-wrapped rows`

### Task 5: bash titles the running command (ISSUE-037)

Type: bugfix · Test level: integration (real bash and zsh in a PTY)
Files: `src/shell/litty.bash` (`_litty_prompt_command` lines 28-50, PS0
block lines 52-62, DEBUG trap block lines 63-75, `_litty_yo_accept` and
the `\C-m` binding at the end); `tests/yo_shells.rs` (new helper and tests
at the end).

Design: bash ≥ 4 already binds Enter (`\C-m` → `\C-x\C-y\C-j`) to
`_litty_yo_accept`, which sees `READLINE_LINE`. It records the accepted
line as a ready title sequence; `PS0` (bash ≥ 4.4) prints it by plain
parameter expansion (no subshell). This titles commands that history
leaves out (`ignorespace`, `ignoredups` repeats, `set +o history`)
correctly. bash 3.2 (no `READLINE_LINE`, no `PS0`) uses `history 1` in
its DEBUG trap and skips the title when the history number did not
advance.

- [x] Add to `tests/yo_shells.rs`:

```rust
/// Position of `needle` in `data`, if any.
fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}

/// With the `title` feature the window title names each command while it
/// runs, whether or not history records it.
fn run_command_title(shell: &str) {
    let env = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("title"))];
    let Some((mut session, _)) = launch(shell, &env) else { return };
    let title: &[u8] = b"\x1b]2;echo litty-title-probe\x07";
    session.write(b"echo litty-title-probe\r");
    let output = session.read_command();
    let at = find(&output, title).unwrap_or_else(|| panic!("{shell}: no command title in {}", text(&output)));
    let done = find(&output, b"133;D").expect("completion mark");
    assert!(at < done, "{shell}: title after the command ended: {}", text(&output));

    // Commands history leaves out are titled too, never with an older one.
    let setup: &[u8] = if shell == "zsh" { b"setopt hist_ignore_space hist_ignore_dups\r" } else { b"HISTCONTROL=ignoreboth\r" };
    session.write(setup);
    session.read_command();
    session.write(b" echo litty-hidden-probe\r");
    let output = session.read_command();
    assert!(has(&output, b"echo litty-hidden-probe\x07"), "{shell}: hidden command untitled: {}", text(&output));
    assert!(find(&output, title).is_none(), "{shell}: stale title: {}", text(&output));
    for _ in 0..2 {
        session.write(b"echo litty-title-probe\r");
        let output = session.read_command();
        assert!(find(&output, title).is_some(), "{shell}: repeated command untitled: {}", text(&output));
    }
}

#[test]
fn command_title_bash() {
    run_command_title("bash");
}

#[test]
fn command_title_zsh() {
    run_command_title("zsh");
}
```

- [x] Run `cargo test --test yo_shells command_title`; expect
  `command_title_zsh` PASS and `command_title_bash` FAIL with
  `no command title` (bash titles only the cwd: the reported symptom).
- [x] In `src/shell/litty.bash`, after `_litty_has()` is defined, add:

```bash
# Title sequence for the command being run, set when Enter accepts a line
# (bash 4+) and printed by PS0; cleared at every prompt.
_litty_cmd_title=
# Record an accepted line (several for a multi-line command) as the title.
_litty_record_title() {
  [[ -n ${1//[[:space:]]/} ]] || return 0
  local line="${1//[[:cntrl:]]/ }"
  local prev="${_litty_cmd_title#$'\e]2;'}"
  prev="${prev%$'\a'}"
  builtin printf -v _litty_cmd_title '\e]2;%s\a' "${prev:+$prev }$line"
}
```

- [x] In `_litty_prompt_command`, clear it right after `_litty_armed=`:
  `_litty_cmd_title=`.
- [x] In `_litty_yo_accept`, record the line unless `yo` intercepts it:
  replace its first line `[[ -n $_litty_trigger ]] || return 0` with

```bash
  if [[ -z $_litty_trigger ]]; then
    _litty_has title && _litty_record_title "$READLINE_LINE"
    return 0
  fi
```

  and add a default case before `esac`:

```bash
    *)
      _litty_has title && _litty_record_title "$READLINE_LINE"
      ;;
```

- [x] In the bash ≥ 4.4 block, before the `if _litty_has cursor; then`
  line, add

```bash
  if _litty_has title; then
    PS0='${_litty_cmd_title}'"$PS0"
  fi
```

  so the final `PS0` reads `<133;C marks>${_litty_cmd_title}<user PS0>`.
- [x] bash 3.2 path: after the `elif [[ -z "$(trap -p DEBUG)" ]]; then`
  line, define

```bash
  # No READLINE_LINE or PS0: title from the newest history entry, skipped
  # when its number did not advance (the command was not recorded).
  _litty_histno=
  _litty_history_number() {
    local n="${1#"${1%%[![:space:]]*}"}"
    builtin printf '%s' "${n%%[!0-9]*}"
  }
  _litty_arm() {
    _litty_armed=1
    _litty_has title && _litty_histno=$(_litty_history_number "$(HISTTIMEFORMAT= builtin history 1)")
  }
  _litty_history_title() {
    local cmd
    cmd=$(HISTTIMEFORMAT= builtin history 1)
    [[ $(_litty_history_number "$cmd") != "$_litty_histno" ]] || return 0
    cmd="${cmd#"${cmd%%[![:space:]]*}"}"
    cmd="${cmd#*[0-9][* ] }"
    cmd="${cmd#"${cmd%%[![:space:]]*}"}"
    builtin printf '\e]2;%s\a' "${cmd//[[:cntrl:]]/}"
  }
```

  replacing the existing one-line `_litty_arm() { _litty_armed=1; }`, and
  in `_litty_debug` after `printf '\e]133;C\a'` add
  `_litty_has title && _litty_history_title`.
- [x] Run the test again; expect both PASS. Run the whole `yo_shells`
  test file (bash `yo` and renamed-trigger tests must still pass).
- [x] Ready to commit: `src/shell/litty.bash`, `tests/yo_shells.rs` —
  `fix(shell): title the running command in bash`

### Task 6: Find box follows streaming output (ISSUE-039)

Type: bugfix · Test level: unit (grid, search) + e2e
Files: `src/terminal/grid/mod.rs` (struct field near line 115, init near
line 205, `feed_bytes` line 545, `feed_byte` line 772);
`src/terminal/grid/selection.rs` (after `set_search_matches`, line 504);
`src/terminal/search.rs` (`SearchBar` lines 19-60, tests line 142);
`src/app/search_ui.rs:114-147`; `src/app/mod.rs:528-572`
(`about_to_wait` window loop).
Interfaces: Produces `pub output_seq: u64` on `Grid`;
`pub fn update_search_matches(&mut self, matches: Vec<Selection>)` on
`Grid`; `pub const LIVE_REFRESH_INTERVAL: Duration`,
`#[derive(Debug, PartialEq, Eq)] pub enum LiveRefresh { Idle, Now, At(Instant) }`,
`SearchBar::live_refresh(&self, output_seq: u64, now: Instant) -> LiveRefresh`,
`SearchBar::mark_refreshed(&mut self, output_seq: u64, now: Instant)` in
`search.rs`; `pub(super) fn refresh_search_on_output(s: &mut State, now: Instant) -> Option<Instant>`
in `search_ui.rs`.

- [x] Add failing tests to the `tests` module of `src/terminal/search.rs`:

```rust
    #[test]
    fn live_refresh_waits_for_new_output_and_throttles() {
        let t0 = std::time::Instant::now();
        let mut bar = SearchBar::new();
        assert_eq!(bar.live_refresh(1, t0), LiveRefresh::Idle, "closed box");
        bar.open();
        bar.mark_refreshed(1, t0);
        assert_eq!(bar.live_refresh(1, t0 + LIVE_REFRESH_INTERVAL * 5), LiveRefresh::Idle, "no new output");
        assert_eq!(bar.live_refresh(2, t0 + LIVE_REFRESH_INTERVAL / 2), LiveRefresh::At(t0 + LIVE_REFRESH_INTERVAL));
        assert_eq!(bar.live_refresh(2, t0 + LIVE_REFRESH_INTERVAL), LiveRefresh::Now);
        bar.close();
        bar.open();
        assert_eq!(bar.live_refresh(2, t0), LiveRefresh::Now, "reopened box has not searched yet");
    }

    #[test]
    fn live_update_keeps_the_focused_match_and_the_viewport() {
        let mut g = Grid::new(20, 3);
        for i in 0..10 {
            feed(&mut g, &format!("hit {i}\r\n"));
        }
        g.set_search_matches(search(&g, "hit", false));
        g.search_step(true);
        g.search_step(true);
        let (focused, total) = g.search_status();
        feed(&mut g, "hit 10\r\n");
        let offset = g.display_offset;
        g.update_search_matches(search(&g, "hit", false));
        assert_eq!(g.search_status(), (focused, total + 1));
        assert_eq!(g.display_offset, offset);
        // Without a focused match, the newest visible one is focused, in place.
        let mut g = Grid::new(20, 3);
        g.update_search_matches(Vec::new());
        feed(&mut g, "hit\r\n");
        g.update_search_matches(search(&g, "hit", false));
        assert_eq!(g.search_status(), (Some(0), 1));
        g.update_search_matches(Vec::new());
        assert_eq!(g.search_status(), (None, 0));
    }

    #[test]
    fn output_bumps_the_output_sequence() {
        let mut g = Grid::new(20, 2);
        let mut p = vte::Parser::new();
        let before = g.output_seq;
        g.feed_bytes(&mut p, b"hello");
        let after_batch = g.output_seq;
        assert_ne!(after_batch, before);
        g.feed_byte(&mut p, b'!');
        assert_ne!(g.output_seq, after_batch);
    }
```

- [x] Run `cargo test -- live_refresh output_bumps live_update`; expect
  compile errors for the missing symbols, then (after empty stubs that
  return `Idle` / do nothing / mirror `set_search_matches`) FAIL on
  `At(..)` and on the focused-match assertion — the symptom: nothing
  re-runs the query on output.
- [x] `Grid`: add the field with a doc comment
  (`/// Bumped by every byte batch fed from the PTY; the find box re-runs when it changes.`),
  init `output_seq: 0` in `Grid::new`, and make the first statement of
  both `feed_bytes` and `feed_byte`
  `self.output_seq = self.output_seq.wrapping_add(1);`.
- [x] `Grid::update_search_matches` in `selection.rs`:

```rust
    /// Replace the matches after new output: keep the focused match (same
    /// start) and the viewport where they are, unlike `set_search_matches`.
    pub fn update_search_matches(&mut self, matches: Vec<Selection>) {
        let focused = self.search_current.and_then(|i| self.search_matches.get(i)).map(|m| m.start);
        let bottom = if self.rows > 0 { self.abs_line(self.rows - 1) } else { 0 };
        self.search_current = match focused.and_then(|start| matches.iter().position(|m| m.start == start)) {
            Some(i) => Some(i),
            None if matches.is_empty() => None,
            None => Some(matches.partition_point(|m| m.start.0 <= bottom).saturating_sub(1)),
        };
        if !(matches.is_empty() && self.search_matches.is_empty()) {
            self.all_dirty = true;
        }
        self.search_matches = matches;
    }
```

- [x] `SearchBar` in `search.rs`: add fields
  `/// Grid output already searched (`Grid::output_seq`).` `seen_output: u64`
  and `/// When the query last ran, for the live refresh throttle.`
  `refreshed_at: Option<std::time::Instant>`; initialise to `0` / `None`
  in `new`; reset `refreshed_at = None` and `seen_output = u64::MAX` in
  `close` (so a reopened box counts as not searched); add:

```rust
/// Least time between two find refreshes while output streams: each copies
/// the scrollback under the grid lock.
pub const LIVE_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// What the open find box should do about the pane's output.
#[derive(Debug, PartialEq, Eq)]
pub enum LiveRefresh {
    /// Closed, or nothing new since the last search.
    Idle,
    Now,
    /// New output, but the last search was too recent: try again then.
    At(std::time::Instant),
}

impl SearchBar {
    pub fn live_refresh(&self, output_seq: u64, now: std::time::Instant) -> LiveRefresh {
        if !self.is_open || output_seq == self.seen_output {
            return LiveRefresh::Idle;
        }
        match self.refreshed_at.map(|t| t + LIVE_REFRESH_INTERVAL) {
            Some(due) if now < due => LiveRefresh::At(due),
            _ => LiveRefresh::Now,
        }
    }

    pub fn mark_refreshed(&mut self, output_seq: u64, now: std::time::Instant) {
        self.seen_output = output_seq;
        self.refreshed_at = Some(now);
    }
}
```

- [x] `search_ui.rs`: rename the body of `refresh_search` to
  `fn rerun_search(s: &mut State, live: bool)`, with `refresh_search(s)`
  calling `rerun_search(s, false)`. In `rerun_search`, read
  `grid.output_seq` under the same lock that copies the text (or a short
  lock when the query is empty), apply the matches with
  `if live { g.update_search_matches(matches) } else if matches.is_empty() { g.clear_search() } else { g.set_search_matches(matches) }`,
  and after the status update call
  `s.search.mark_refreshed(seq, std::time::Instant::now())`. Add:

```rust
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
```

- [x] `src/app/mod.rs` `about_to_wait`: the live refresh must also run
  while output keeps the waker queued (the `if self.waker.is_queued() {
  Poll; return; }` early return at `mod.rs:513-516` would skip it for the
  whole flood). Right before that early return, add:

```rust
        // The find box follows streaming output even while wake-ups keep
        // the loop polling (ISSUE-039).
        let now = std::time::Instant::now();
        let mut search_due: Option<std::time::Instant> = None;
        for s in self.windows.iter_mut().filter(|s| !s.occluded) {
            if let Some(at) = search_ui::refresh_search_on_output(s, now) {
                search_due = Some(search_due.map_or(at, |d| d.min(at)));
            }
        }
```

  then start with `let mut deadline: Option<std::time::Instant> = search_due;`
  and drop the later `let now = std::time::Instant::now();` (reuse this
  one). Import `search_ui` like the module's other `app` submodules.
- [x] Run the three tests and the whole `search` and `grid` test modules;
  expect PASS.
- [x] Ready to commit: `src/terminal/grid/mod.rs`,
  `src/terminal/grid/selection.rs`, `src/terminal/search.rs`,
  `src/app/search_ui.rs`, `src/app/mod.rs` —
  `fix(search): refresh find matches while output streams`

### Task 7: Initial window size counts the Linux title bar (ISSUE-032)

Type: bugfix · Test level: unit
Files: `src/app/window.rs:72-82` (`build_window`), new test module at the
end of `window.rs`.
Interfaces: Produces
`fn initial_inner_size(cfg: &config::Config, cell_pt: (f64, f64), own_frame: bool) -> LogicalSize<f64>`
and `const BAND_ROWS: f64 = 2.0;` in `window.rs`.

- [x] Add at the end of `src/app/window.rs`:

```rust
#[cfg(test)]
mod size_tests {
    use super::initial_inner_size;
    use crate::config::Config;

    fn sized(cols: u32, rows: u32) -> Config {
        Config { window_width: Some(cols), window_height: Some(rows), window_padding_x: 2.0, window_padding_y: 3.0, ..Config::default() }
    }

    #[test]
    fn window_size_in_cells_includes_the_title_bar_litty_draws() {
        let size = initial_inner_size(&sized(100, 30), (8.0, 16.0), true);
        assert_eq!((size.width, size.height), (100.0 * 8.0 + 4.0, 30.0 * 16.0 + 6.0 + 2.0 * 16.0));
    }

    #[test]
    fn a_native_title_bar_adds_nothing() {
        let size = initial_inner_size(&sized(100, 30), (8.0, 16.0), false);
        assert_eq!((size.width, size.height), (804.0, 486.0));
    }

    #[test]
    fn without_a_size_in_cells_the_default_window_is_used() {
        let size = initial_inner_size(&Config::default(), (8.0, 16.0), true);
        assert_eq!((size.width, size.height), (960.0, 600.0));
    }
}
```

- [x] Extract today's computation unchanged so the tests compile:

```rust
/// Rows of each band drawn above the grid (title bar, tab strip): see
/// `State::bands_for` and `Renderer::tab_strip_top`.
const BAND_ROWS: f64 = 2.0;

/// The window's first inner size: `window-width` × `window-height` cells
/// plus padding, or the default window.
fn initial_inner_size(cfg: &config::Config, (cw_pt, ch_pt): (f64, f64), own_frame: bool) -> LogicalSize<f64> {
    let _ = own_frame;
    match (cfg.window_width, cfg.window_height) {
        (Some(cols), Some(rows)) => LogicalSize::new(
            f64::from(cols) * cw_pt + 2.0 * f64::from(cfg.window_padding_x),
            f64::from(rows) * ch_pt + 2.0 * f64::from(cfg.window_padding_y),
        ),
        _ => LogicalSize::new(960.0, 600.0),
    }
}
```

  and in `build_window` move `let own_frame = cfg!(target_os = "linux");`
  above the size computation and use
  `let initial_inner_size = initial_inner_size(&cfg, atlas::Atlas::cell_size_pt(&font, font_pt), own_frame);`.
- [x] Run `cargo test size_tests`; expect
  `window_size_in_cells_includes_the_title_bar_litty_draws` FAIL
  (height 486 vs 518: the 2 missing rows), the other two PASS.
- [x] Replace `let _ = own_frame;` and the height term with
  `f64::from(rows) * ch_pt + 2.0 * f64::from(cfg.window_padding_y) + if own_frame { BAND_ROWS * ch_pt } else { 0.0 },`
  and a comment: Linux draws its title bar inside the window, above the
  grid.
- [x] Run `cargo test size_tests`; expect PASS.
- [x] Ready to commit: `src/app/window.rs` —
  `fix(linux): count the title bar in the initial window size`

### Task 8: Verification & Docs

Type: docs + verification

- [x] `docs/validation/2026-11-23-full-test-issues.md`: add `Status:`
  lines — ISSUE-034 "closed, not a bug (D6): EINVAL is sent when the
  command has i=/I=; the kitty spec sends no reply without them";
  ISSUE-033 "moved to its own ADR (shaping engine), not fixed in group
  5"; ISSUE-036 "open: needs a reproduction on a fractional-scale Wayland
  session"; ISSUE-038/-042/-041/-040/-037/-039/-032 "fixed on
  fix/search-links-render (`<commit>`), <e2e evidence>".
- [x] `docs/plans/2026-11-26-full-test-fix-backlog.md`: answer D6 and D7
  in Decisions; tick the fixed items with the branch and commit; mark
  ISSUE-034 closed, ISSUE-033 moved to an ADR, ISSUE-036 pending
  reproduction; add the Scope Map follow-ups (multi-row hover underline,
  SSD window size, bash-preexec title, nushell title check) as
  `Follow-up` items; update the Progress row.
- [x] `README.md:28`: say Cmd/Ctrl+Click opens web, `mailto:` and
  `ftp(s)` links, and links or paths that wrap onto several rows.
- [x] `docs/guide/configuration.md:49`: the `title` feature reports the
  directory at the prompt and the running command (zsh, bash, elvish).
- [x] Run the full verification list (Global Constraints) and quote each
  command's result; `cargo test` includes `tests/yo_shells.rs` (needs bash
  and zsh installed; a skipped shell prints `skipped (not installed)` and
  must be reported).
- [x] E2E on this Linux host (GNOME Wayland, also X11 via
  `WAYLAND_DISPLAY= ` if available), with a release or dev build of the
  branch, evidence as notes or screenshots kept outside the repo:
  - 038: Ctrl+R, type `zeta word` → the query shows the space.
  - 042: `custom-shader = examples/shaders/scanlines.glsl` → the window
    stays opaque.
  - 041: `printf 'mailto:someone@example.com ftp://ftp.example.com/file\n'`,
    Ctrl+Click each → the handler opens (or `xdg-open` is invoked).
  - 040: print a 160-character existing path that wraps, Ctrl+Click its
    second row → the whole path opens.
  - 037: bash with the default `title` feature, `sleep 5` → the tab title
    shows `sleep 5`, then the directory.
  - 039: Ctrl+Shift+F, type `stream-2500$`, run
    `for i in $(seq 1 3000); do echo stream-$i; done` → the count updates
    within a second; then `i=0; while :; do echo stream-$((i++)); sleep 0.01; done`
    with query `stream-` → the count keeps rising while output streams,
    not only after it stops; with `yes` flooding and the box open, input
    stays responsive on Wayland (X11 has the open ISSUE-043); afterwards
    idle CPU returns to 0%.
  - 037 on macOS (`/bin/bash` 3.2, DEBUG-trap path), if a Mac is
    available: `sleep 5` titles the tab; otherwise report the 3.2 path as
    unverified.
  - 032: `window-width = 100`, `window-height = 30` → `stty size` prints
    `30 100`.
- [x] Final gate (global `CLAUDE.md` "Before reporting done"): full diff
  read, self-review, `code-review-strict` for the branch.
- [x] CI: note whether CI runs `tests/yo_shells.rs` with bash and zsh
  installed; if not, the PR states the local run.

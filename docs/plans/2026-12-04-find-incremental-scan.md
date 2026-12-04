# Find: incremental snapshot and bounded match — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** Make a find-box keystroke cost proportional to what changed instead of to `scrollback-limit` (backlog item 938, `docs/plans/2026-11-26-full-test-fix-backlog.md`, section 7). Measured on main @ 47b1c35 (release, i5-8365U): at 100 MB the copy under the grid lock costs ~42 ms per keystroke for every query; `.` adds 105 ms of matching (147 ms total). Investigation numbers are recorded in the backlog item.

**Architecture:**
1. The grid gets a `scrollback_epoch` counter, bumped by every event that rewrites, renumbers or drops scrollback lines in place (ED 3, `clear_history`/RIS, resize, alt-screen switch). Pushing and evicting lines do not bump it: lines already in scrollback never change, and absolute line numbers stay stable (`storage.rs:95-96`, `:219-239`).
2. `SearchText` remembers which scrollback lines it already holds (`HistoryMark`). `Grid::search_text_reusing` keeps that part when the epoch matches, drops the evicted prefix, appends newly pushed lines, then rebuilds only the screen rows. The per-line text building moves into one helper, so the full and the incremental paths use the same code.
3. The find box keeps its snapshot for as long as it stays open on the same pane. The 4 MiB retention cap is replaced by a 64 MiB cap on retained bytes (user decision after the branch review; see Confirmed Requirements). Closing the box or switching panes still frees it.
4. `Regex::can_match_newline()` reports whether any match can contain `\n`. When it cannot, `SearchText::find` scans line-aligned chunks newest-first and stops once it holds `MAX_MATCHES`. The result is identical to a full scan, because no match crosses a line and every chunk starts at a line start.

**Tech Stack:** Rust, in-crate `regex_lite`, `vte`. **Branch:** `perf/find-incremental-scan` from `origin/main` @ a9ab51c (after PR #153). The `perf/` prefix is outside the CLAUDE.md list (`feat/`, `fix/`, `refactor/`); it was set by the user's execution instruction, which takes precedence, so it is kept.

## Confirmed Requirements
- Direction 1 (keep the snapshot while find is open, append new lines) and then direction 2 (newest-first bounded match), as recommended after the investigation. The user accepted this ("push va tao PR di, roi lam plan 938").
- (delegated) Retaining the snapshot while the box is open is accepted. It costs about 11 MB at a 100 MB scrollback (6 MB text, ~1.7 MB `rows`, ~3.7 MB `columns`) and about 1.1 MB at the 10 MB default. This replaces the 4 MiB cap; the peak is the same as today, because today's per-keystroke rebuild allocates the same amount.
  - (Superseded by the measured figures and the 64 MiB cap below.) Worst case (reviewer finding, pre-measurement estimate): every non-ASCII cell adds a 24-byte `columns` entry (`selection.rs:471-473`) on top of its 2-3 UTF-8 bytes, against 12 bytes per cell of scrollback (`storage.rs:28`). Narrow non-ASCII text (Vietnamese, box drawing) on every cell retains up to ~2.25x the scrollback bytes (~225 MB at 100 MB, ~22 MB at the 10 MB default); wide CJK about 1.1x. Today's per-keystroke rebuild already allocates that same peak transiently, so the peak does not grow; only its duration does (until close). (delegated) Accepted as part of the same direction; stated in the PR description. Measured (Task 5, release): ASCII 1.5 MB at 10 MB / 12.4 MB at 100 MB; full-width CJK 14.8 MB / 219 MB.
- User decision (2026-12-04, after the whole-branch review computed ~437 MB for narrow non-ASCII text at 100 MB once Vec spare capacity is counted): the kept snapshot is capped at 64 MiB of retained bytes (capacity-based), with grossly unused capacity shrunk before keeping. Above the cap the next keystroke rebuilds, as before this branch. This supersedes the uncapped retention above.
- Out of the bounded path: patterns that can match `\n` (`\s`, `\W`, `\D`, `[^…]`, `(?s).`, `[\s\S]`) keep the full scan; with dense matches (`\s`) they still cost roughly today's matching time at 100 MB (inferred, measured in Task 5). Recorded as a follow-up in the backlog (Task 5), not fixed here.
- Visible find behavior stays the same: same matches, same newest-10,000 cap, same focus and viewport rules. Only latency changes.

## Decision Log
- Retention cap removed while find is open → not posted: no ticket system, recorded in this plan and the PR description.

## Scope Map
Invariant: a snapshot built incrementally is byte-for-byte identical (`text`, `rows`, `columns`) to a fresh `search_text()` of the same grid state, and a bounded `find` returns the same matches as a full scan.
- `Grid::search_text_reusing` (`src/terminal/grid/selection.rs:448`), the only snapshot builder → in (Task 2).
- `Grid::search_text` (`selection.rs:444`) → in (Task 2; still a fresh build through the same helper).
- Scrollback rewrite paths that must bump the epoch → in (Task 1):
  - ED 3 at `src/terminal/grid/perform.rs:124-130` and `src/terminal/grid/mod.rs:660-666`
  - `clear_history` (`src/terminal/grid/viewport.rs:60`), also reached by RIS (`mod.rs:1065`) and `clear_screen_and_history`
  - `resize` (`src/terminal/grid/resize.rs:17`) and the test-only `reflow` (`resize.rs:33`), both through `finish_resize` (`resize.rs:254`), covering `move_screen_boundary` and `reflow_main`; a runtime `scrollback-limit` reload (`window.rs:527`) takes effect only through `resize`
  - `set_alt` (`mod.rs:~986`)
- Line push (`storage.rs:210-239`) and eviction → in, as non-bumping cases (Task 1 and Task 2 tests).
- `prune_dead_virtuals` (`src/terminal/grid/images.rs:157`) → in (Task 1 step: confirm it never writes cells; if it does, bump there too).
- Cluster GC `gc_clusters` (`clusters.rs:156`; called at `clusters.rs:117`, `storage.rs:255`, `viewport.rs:72`) → out, with a reason: it remaps ids together with their texts, so the text is unchanged. Not exercised by the oracle (eviction-triggered GC needs ≥4096 interned clusters, `storage.rs:227`); the reason rests on the code, not a test.
- Not rewriting scrollback text, so no bump: `grow_capacity` (`storage.rs:163`), `combine_with_previous` / `append_to_cell` (screen rows only, `mod.rs:316`), `release_scrollback_pages` (runs only after `history = 0`, which `clear_history` already bumped).
- `SearchText::find` (`src/terminal/search.rs:164`) → in (Task 4).
- `app/search_ui.rs` `rerun_search` retention (`text.reusable()`) → in (Task 3).
- `src/bench.rs:757-784` (calls `search_text()` and `find_iter` directly) → unchanged, by design: still a fresh build and a raw regex scan.
- Render-side search highlighting (`search_matches`) → unchanged: it consumes the same `Vec<Selection>`.

## Impact Map
- `Grid::search_text_reusing(snapshot)` → caller `search_ui.rs` `rerun_search` → before: always a full rebuild that reuses buffers; after: a partial rebuild when the epoch matches → intended (Task 2, oracle test).
- `SearchText` gains a field (`history: Option<HistoryMark>`) → its constructions:
  - `SearchText::default()` (`selection.rs:445`, tests)
  - the struct literal in `search_on_empty_grid_does_not_panic` (`search.rs:300`)
  - `dense_search_text` (`selection.rs:576`, the grid tests oracle)
  - these get `..Default::default()` or `history: None` → intended (Task 2).
- `SearchText::reusable()` (`search.rs:156`) → removed; callers `rerun_search` (`search_ui.rs:253`) and the test assertion at `search.rs:492` → intended (Task 3; `rerun_search` now calls `SearchBar::keep_snapshot`). The test assertion that an oversized snapshot is not reusable is replaced by one that asserts retention while open and release on close (Task 3). This is a deliberate behavior change recorded in Confirmed Requirements, not a weakened test.
- `SearchText::find(&Regex)` → callers:
  - `rerun_search`
  - the tests in `search.rs`
  - grid tests (`grid/tests.rs:1212`, and `sparse_snapshot_matches_dense_cell_oracle` at `grid/tests.rs:2647`)
  - output is identical by construction → intended (Task 4, oracle test against a full scan).
- New `Grid::scrollback_epoch` field → no existing callers; read only by `search_text_reusing`.
- `live_refresh` pacing (`search.rs:38-52`) → unchanged code. It still uses the measured copy and find times, which now shrink, so live refresh runs sooner (intended: it was paced on cost).

## Existing Data & States
- Find box already open when new output arrives (live refresh) → it goes through the same incremental path; covered by the oracle test (output after a snapshot).
- Find box open across a resize → `resize` already calls `clear_search()`, and the epoch bump forces a full rebuild → oracle test step "resize".
- Scrollback full, evicting every new line → prefix drop path → oracle test step "evict".
- Alt screen active (snapshot covers screen rows only, `first = lines_pushed`) → no `HistoryMark` is kept, so it always rebuilds (the screen is small) → oracle test steps "alt enter/leave".
- Snapshot from another pane → `rerun_search` already drops it on a pane change (`search_ui.rs:237`) → unchanged.
- Find box closed → `close()` drops the snapshot (asserted in Task 3).
- No persisted data or formats are involved.

## Global Constraints
- Rules: `/home/linh-nguyen/Desktop/litty-terminal/CLAUDE.md` (12-byte `Cell` unchanged; minimal grid `Mutex` hold time; no hot-path allocations in PTY parsing, scrolling or rendering; tests for the `grid`/`search` pure modules) and `/home/linh-nguyen/.claude/CLAUDE.md`.
- The PTY parse path must not change cost: an epoch bump is one `wrapping_add` on rare events only (never per byte or per line).
- Verification for each task: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside the sandbox; PTY tests need `openpty`); `cargo clippy --all-targets -- -D warnings`; `git diff --check`.
- `cargo test` takes one test-name filter: several names go after `--` (`cargo test --bin litty -- name_a name_b`).
- Commits: the user asks for commits in this workflow. Before each commit, run the full verification list above. Each commit has a body explaining why (wrapped at 72). Each task ends with `git add <files>` and `git commit` in Conventional Commits form (`perf(search): …`, `feat(grid): …`), signed, author `Linh Nguyen`. Stage files explicitly; never `git add -A`.
- Linux focus: no macOS-specific code is involved; all changes are platform-neutral.

## Technical Defaults
- Chunk size for the bounded scan: 64 KiB, extended forward to the next `\n` — a convention-level choice; small enough that `.` stops after one chunk, large enough that sparse queries make few `find_iter` calls (~100 at 6 MB).
- The epoch is `u64` with `wrapping_add`, matching `output_seq` and `image_epoch`.
- The evicted prefix is dropped with `String::drain` / `Vec::drain` (one memmove, ~1 ms at 6 MB) instead of a ring buffer: simpler, and still about 40x cheaper than today.

## Risks & Rollback
- A missed rewrite path makes the snapshot stale, so find shows wrong match positions. Mitigation: the Task 1 sweep list, and the Task 2 oracle test that runs every rewrite event and compares against a fresh build. Rollback: revert the branch (no data or format changes).
- RAM held while find is open: capped at 64 MiB (measured: ASCII 12.4 MB kept at 100 MB; wide CJK 219 MB and narrow non-ASCII 420 MB dropped at 100 MB, so those rebuild per keystroke as before) → accepted above; freed on close; measured in Task 5.
- Newline-capable patterns (`\s` etc.) stay on the full scan → follow-up in the backlog (Task 5).
- Bounded scan with a newline-capable pattern → falls back to the full scan (Task 4), so `[\s\S]`, `\n` and `(?s).` stay exact.

---

### Task 1: Grid scrollback epoch
Type: feature · Test level: unit
Files:
- `src/terminal/grid/mod.rs` (field near `output_seq` at :160, its init near :222, ED 3 at :660-666, `set_alt` at ~:986)
- `src/terminal/grid/perform.rs:124-130`
- `src/terminal/grid/viewport.rs:60`
- `src/terminal/grid/resize.rs:254` (`finish_resize`)
- `src/terminal/grid/tests.rs`

Interfaces: Produces `pub(crate) scrollback_epoch: u64` on `Grid`.

- [x] Read `prune_dead_virtuals` (`src/terminal/grid/images.rs:157` to its end) and state in the task report whether it writes any cell. If it does, add the bump there too and add a test step for it below.
- [x] Write the failing test in `src/terminal/grid/tests.rs`:

```rust
#[test]
fn scrollback_epoch_moves_only_when_scrollback_is_rewritten() {
    let mut g = Grid::new(10, 3);
    let start = g.scrollback_epoch;
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n");
    assert_eq!(g.scrollback_epoch, start, "pushing lines keeps the epoch");

    let mut last = g.scrollback_epoch;
    let mut bumped = |g: &Grid, what: &str| {
        assert_ne!(g.scrollback_epoch, last, "{what} must bump the epoch");
        last = g.scrollback_epoch;
    };
    feed(&mut g, "\x1b[3J");
    bumped(&g, "CSI 3 J");
    feed_fast(&mut g, b"\x1b[3J");
    bumped(&g, "CSI 3 J on the feed_bytes fast path");
    feed(&mut g, "x\r\ny\r\nz\r\nw\r\n");
    g.clear_history();
    bumped(&g, "clear_history");
    feed(&mut g, "\x1bc");
    bumped(&g, "RIS");
    g.resize(10, 5);
    bumped(&g, "resize rows");
    g.resize(7, 5);
    bumped(&g, "resize cols");
    feed(&mut g, "\x1b[?1049h");
    bumped(&g, "alt enter");
    feed(&mut g, "\x1b[?1049l");
    bumped(&g, "alt leave");
    let before = g.scrollback_epoch;
    g.resize(7, 5);
    assert_eq!(g.scrollback_epoch, before, "a no-op resize keeps the epoch");
}
```

- [x] Run `cargo test --bin litty scrollback_epoch_moves_only` and expect a compile FAIL (no field `scrollback_epoch`). That is the RED for a new field; quote the error.
- [x] Implement:
  - In `mod.rs`, add the field after `output_seq`, with the doc comment `/// Bumped whenever scrollback lines are rewritten, renumbered or dropped in place (ED 3, clear, resize, alt switch); pushes and evictions keep it.` and `pub(crate) scrollback_epoch: u64,`. Initialise it to `0` next to `output_seq`.
  - Add `self.scrollback_epoch = self.scrollback_epoch.wrapping_add(1);` at:
    - (a) both ED 3 arms, `perform.rs:125` and `mod.rs:661`, as the first statement of the `3 =>` arm;
    - (b) `clear_history`, as its first statement (`viewport.rs:61`);
    - (c) `finish_resize` (`resize.rs:254`), as its first statement: it runs after every real `resize` (the early return for unchanged size skips it) and after the test-only `reflow`;
    - (d) `set_alt`, right after the `if on == self.alt_active { return; }` guard.
- [x] Run the test again and expect PASS. Then run `cargo test --bin litty grid::` and expect all to pass.
- [x] Commit: `git add src/terminal/grid/mod.rs src/terminal/grid/perform.rs src/terminal/grid/viewport.rs src/terminal/grid/resize.rs src/terminal/grid/tests.rs` and `git commit` with subject `feat(grid): count in-place scrollback rewrites` and a why-body.

### Task 2: Incremental search snapshot
Type: feature · Test level: unit (oracle)
Files:
- `src/terminal/grid/selection.rs:440-485` (`search_text`, `search_text_reusing`)
- `src/terminal/search.rs:142-160` (`SearchText`)
- `src/terminal/grid/tests.rs` (the new tests; the `dense_search_text` oracle lives at `selection.rs:576` and gets `..Default::default()` if needed)

Interfaces:
- Consumes `Grid::scrollback_epoch` (Task 1).
- Produces:
  - `pub(crate) struct HistoryMark { epoch: u64, first: usize, end: usize, text_len: usize, rows_len: usize, columns_len: usize }` in `search.rs`, deriving `Clone, Copy, Debug, Default, PartialEq, Eq`.
  - Field `pub(crate) history: Option<HistoryMark>` on `SearchText`.
  - Private `fn push_search_line(&self, l: usize, text: &mut String, rows: &mut Vec<(usize, usize)>, columns: &mut Vec<(usize, usize, usize)>)` on `Grid`.

- [x] Write the failing oracle test in `src/terminal/grid/tests.rs`:

```rust
#[test]
fn incremental_search_text_matches_a_fresh_snapshot() {
    let cols = 20;
    let mut g = Grid::new(cols, 4);
    let mut p = vte::Parser::new();
    let evict = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, cols) + 30;
    let fill: String = (0..evict).map(|i| format!("line {i}\r\n")).collect();
    let steps: Vec<(&str, Box<dyn Fn(&mut Grid, &mut vte::Parser)>)> = vec![
        ("plain", Box::new(|g, p| p.advance(g, b"alpha\r\nbeta  \r\n"))),
        ("wrap", Box::new(|g, p| p.advance(g, "x".repeat(45).as_bytes()))),
        ("graphemes", Box::new(|g, p| p.advance(g, "\r\nab ❤️e\u{301}日本 👨\u{200d}👩\u{200d}👧\r\n".as_bytes()))),
        ("no change", Box::new(|_, _| {})),
        ("screen edit", Box::new(|g, p| p.advance(g, b"\x1b[2;3Hzz"))),
        ("evict", Box::new(move |g, p| p.advance(g, fill.as_bytes()))),
        ("after evict", Box::new(|g, p| p.advance(g, format!("tail 1\r\n{}\r\ntail 2\r\n", "w".repeat(50)).as_bytes()))),
        ("evict a wrapped line", Box::new(|g, p| p.advance(g, b"e1\r\ne2\r\ne3\r\ne4\r\n"))),
        ("cluster gc", Box::new(|g, p| { p.advance(g, "c1 👍🏽\r\nc2\r\nc3\r\nc4\r\nc5 🧑\u{200d}🚀\x1b[2K".as_bytes()); g.gc_clusters(); })),
        ("ed3", Box::new(|g, p| p.advance(g, b"\x1b[3J"))),
        ("refill", Box::new(|g, p| p.advance(g, b"r1\r\nr2\r\nr3\r\nr4\r\nr5\r\nr6\r\n"))),
        ("resize rows", Box::new(|g, _| g.resize(20, 6))),
        ("resize cols", Box::new(|g, _| g.resize(9, 6))),
        ("alt enter", Box::new(|g, p| p.advance(g, "\x1b[?1049halt 界\r\n".as_bytes()))),
        ("alt leave", Box::new(|g, p| p.advance(g, b"\x1b[?1049l"))),
        ("clear", Box::new(|g, _| g.clear_history())),
        ("ris", Box::new(|g, p| p.advance(g, b"\x1bcafter reset\r\n"))),
    ];
    // If closure parameter inference fails inside `vec!`, annotate `|g: &mut Grid, p: &mut vte::Parser|`.
    // `cluster gc` runs GC with a live cluster pushed into scrollback (`c1 👍🏽`) and a dead one
    // erased on screen (`c5 …`, EL 2): GC must keep the text (Scope Map, gc_clusters is out).
    let mut snapshot = g.search_text();
    for (label, step) in &steps {
        step(&mut g, &mut p);
        snapshot = g.search_text_reusing(snapshot);
        let fresh = g.search_text();
        assert_eq!(snapshot.text, fresh.text, "text after {label}");
        assert_eq!(snapshot.rows, fresh.rows, "rows after {label}");
        assert_eq!(snapshot.columns, fresh.columns, "columns after {label}");
    }
}
```

- [x] Write the failing reuse test in `src/terminal/grid/tests.rs`. It proves that scrollback is not re-read: poison a cached line through the struct and check that the poison survives a reuse with no rewrite, but not one after a rewrite.

```rust
#[test]
fn search_snapshot_keeps_cached_scrollback_until_a_rewrite() {
    let mut g = Grid::new(20, 3);
    feed(&mut g, "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
    let mut snapshot = g.search_text();
    assert!(snapshot.text.starts_with("one\n"));
    // Same length, so offsets stay valid: only a rebuild can restore it.
    snapshot.text.replace_range(0..3, "ONE");
    let snapshot = g.search_text_reusing(snapshot);
    assert!(snapshot.text.starts_with("ONE\n"), "unchanged scrollback is not copied again");
    // A rows-only shrink moves "four" into history without dropping "one",
    // so only the epoch bump (not the dropped-prefix path) can force the rebuild.
    g.resize(20, 2);
    assert!(g.search_text().text.starts_with("one\n"), "precondition: line one still kept");
    let snapshot = g.search_text_reusing(snapshot);
    assert!(!snapshot.text.contains("ONE"), "a rewrite forces a rebuild");
    assert_eq!(snapshot.text, g.search_text().text);
}
```

- [x] Run `cargo test --bin litty -- incremental_search_text search_snapshot_keeps_cached`. Expect a compile FAIL only if a struct literal breaks; otherwise expect `search_snapshot_keeps_cached_scrollback_until_a_rewrite` to FAIL ("unchanged scrollback is not copied again"), while the oracle passes on the current full rebuild. Quote the result. The oracle is a guard that must stay green through the change.
- [x] Implement in `src/terminal/search.rs`: add `HistoryMark` as listed under Interfaces, with the doc comment `/// The scrollback part of a snapshot: lines first..end (absolute) fill text[..text_len], rows[..rows_len], columns[..columns_len], built under scrollback_epoch.` Add `pub(crate) history: Option<HistoryMark>` to `SearchText` (it derives `Default`, so `None` by default). Fix any struct literal that now misses the field by adding `..SearchText::default()`.
- [x] Implement in `src/terminal/grid/selection.rs`. Move the loop body of `search_text_reusing` (from `let Some(cells) = self.line_cells(l) else { continue };` through the `if !self.line_wrapped(l) { … }` block) unchanged into `fn push_search_line(&self, l, text, rows, columns)`, with an early `return` in place of `continue`. Then rewrite:

```rust
pub(crate) fn search_text_reusing(&self, snapshot: SearchText) -> SearchText {
    let SearchText { mut text, mut rows, mut columns, history } = snapshot;
    // Scrollback is first..pushed; the screen is pushed..pushed + rows.
    let pushed = self.lines_pushed;
    let first = if self.alt_active { pushed } else { pushed - self.history };
    let kept = history.filter(|m| {
        !self.alt_active && m.epoch == self.scrollback_epoch && m.first <= first && first <= m.end && m.end <= pushed
    });
    let from = match kept {
        Some(m) => {
            text.truncate(m.text_len);
            rows.truncate(m.rows_len);
            columns.truncate(m.columns_len);
            // Lines first..m.end are already here; evicted ones leave from the front.
            let dropped = first - m.first;
            if dropped > 0 {
                let cut = rows.get(dropped).map_or(text.len(), |&(offset, _)| offset);
                text.drain(..cut);
                rows.drain(..dropped);
                rows.iter_mut().for_each(|r| r.0 -= cut);
                let gone = columns.partition_point(|&(offset, _, _)| offset < cut);
                columns.drain(..gone);
                columns.iter_mut().for_each(|c| c.0 -= cut);
            }
            m.end
        }
        None => {
            text.clear();
            rows.clear();
            columns.clear();
            first
        }
    };
    rows.reserve(pushed + self.rows - from);
    for l in from..pushed {
        self.push_search_line(l, &mut text, &mut rows, &mut columns);
    }
    let history = (!self.alt_active).then(|| HistoryMark {
        epoch: self.scrollback_epoch,
        first,
        end: pushed,
        text_len: text.len(),
        rows_len: rows.len(),
        columns_len: columns.len(),
    });
    for l in pushed..pushed + self.rows {
        self.push_search_line(l, &mut text, &mut rows, &mut columns);
    }
    SearchText { text, rows, columns, history }
}
```

  `search_text()` stays `self.search_text_reusing(SearchText::default())`. Check that `HistoryMark` fields are visible from `selection.rs` (`pub(crate)` fields, or construct it in `search.rs` via a `pub(crate) fn new`). Keep the existing doc comments.
- [x] Run both new tests and expect PASS. Then run `cargo test --bin litty search` and `cargo test --bin litty grid::` and expect all to pass, including `sparse_snapshot_matches_dense_cell_oracle` and `search_snapshot_reuse_is_bounded_and_close_releases_buffers` (zero allocations on reuse must still hold).
- [x] (deviated: `mod.rs:54` imports `HistoryMark`; clippy forced `then_some` and a `type Step` alias; review fix 98106da added `incremental_search_text_drops_rows_inside_a_wrapped_line` and renamed the oracle step to "evict more") Commit: `git add src/terminal/search.rs src/terminal/grid/selection.rs src/terminal/grid/tests.rs` and `git commit` with subject `perf(search): reuse cached scrollback text between find runs` and a why-body.

### Task 3: Keep the snapshot while find is open
Type: feature · Test level: unit
Files:
- `src/terminal/search.rs` (`reusable` at :154-160, `SearchBar` at :59-100, the test at :486-502)
- `src/app/search_ui.rs:253` (`rerun_search`, the line `if text.reusable() { s.search.snapshot = Some(text); }`)

Interfaces:
- Produces `pub(crate) fn keep_snapshot(&mut self, text: SearchText)` on `SearchBar`.
- Removes `SearchText::reusable`.

- [x] Behavior-preserving step (RED: n/a — behavior-preserving; covering test `search_snapshot_reuse_is_bounded_and_close_releases_buffers` run before and after): add to `impl SearchBar`

```rust
    /// Keep the snapshot for the next run on this pane.
    pub(crate) fn keep_snapshot(&mut self, text: SearchText) {
        if text.reusable() { self.snapshot = Some(text); }
    }
```

  and in `rerun_search` replace `if text.reusable() { s.search.snapshot = Some(text); }` with `s.search.keep_snapshot(text);`. Run `cargo test --bin litty search_snapshot_reuse` before and after; expect PASS both times.
- [x] Replace the test `search_snapshot_reuse_is_bounded_and_close_releases_buffers` with `search_snapshot_is_reused_and_close_releases_buffers`. Keep its first part, except delete the line `assert!(snapshot.reusable());` (`search.rs:492`): zero allocations on reuse, same text, `close()` drops `bar.snapshot`. Replace the last two lines (the oversized `!reusable()` check) with:

```rust
    let snapshot = SearchText { text: String::with_capacity(4 * 1024 * 1024 + 1), ..SearchText::default() };
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(snapshot);
    assert!(bar.snapshot.is_some(), "an open box keeps a snapshot of any size");
    bar.close();
    assert!(bar.snapshot.is_none());
```

- [x] Run `cargo test --bin litty search_snapshot_is_reused` and expect FAIL at "an open box keeps a snapshot of any size" (the 4 MiB cap still drops it). Quote it.
- [x] Implement:
  - `keep_snapshot` body becomes `self.snapshot = Some(text);`.
  - Delete `SearchText::reusable` (`search.rs:155-160`) with its `MAX_RETAINED_BYTES` constant.
  - Update the `SearchText` doc comment: `/// Kept on the find bar while it stays open on one pane; closing it or switching panes drops it.`
- [x] Run `cargo test --bin litty search` and `cargo clippy --all-targets -- -D warnings`; expect PASS and clean.
- [x] Commit: `git add src/terminal/search.rs src/app/search_ui.rs` and `git commit` with subject `perf(search): keep the find snapshot while the box is open` and a body giving the reason for removing the 4 MiB cap (retained bytes equal today's per-keystroke transient peak; freed on close or pane switch; ASCII ~11 MB, all-non-ASCII up to ~2.25x scrollback).

### Task 4: Bounded newest-first match
Type: feature · Test level: unit (oracle)
Files:
- `src/terminal/regex_lite/mod.rs` (`impl Regex`, :80-125)
- `src/terminal/regex_lite/tests.rs`
- `src/terminal/search.rs:162-178` (`SearchText::find`) and its tests

Interfaces:
- Produces `pub fn can_match_newline(&self) -> bool` on `Regex`.
- Produces private `fn find_full(&self, re: &Regex) -> Vec<Selection>` and `fn find_newest(&self, re: &Regex) -> Vec<Selection>` on `SearchText`.

- [x] Write the failing test in `src/terminal/regex_lite/tests.rs`:

```rust
#[test]
fn newline_capability_is_exact() {
    let yes = |p: &str| Regex::new(p).unwrap().can_match_newline();
    for p in ["\\n", "[\\s\\S]", "\\s", "\\W", "\\D", "[^z]", "(?s).", "a|\\n", "[\\n]"] {
        assert!(yes(p), "{p:?} can match a newline");
    }
    for p in [".", "abc", "\\w+", "\\S", "[a-z]", "^x$", "\\bfoo\\b", "x\\z", "日本"] {
        assert!(!yes(p), "{p:?} cannot match a newline");
    }
    assert!(Regex::with_options("a\nb", false, false).unwrap().can_match_newline());
    assert!(!Regex::with_options("A.B", true, false).unwrap().can_match_newline());
}
```

- [x] Run `cargo test --bin litty newline_capability_is_exact` and expect a compile FAIL (no method). Quote it.
- [x] Implement in `regex_lite/mod.rs`. Read `Inst` (`compile.rs:15-26`); `Class::matches_ascii` is at `compile.rs:51`.

```rust
    /// Whether some match can contain `\n`; when not, every match lies within one line.
    pub fn can_match_newline(&self) -> bool {
        match &self.engine {
            Engine::Literal(finder) => finder.needle().contains(&b'\n'),
            Engine::Nfa(prog) => prog.insts.iter().any(|inst| match inst {
                Inst::Byte { b, .. } => *b == b'\n',
                Inst::Set { class, .. } => prog.classes[*class].matches_ascii(b'\n'),
                Inst::Any { dot_all, .. } => *dot_all,
                Inst::Char { .. } | Inst::Assert { .. } | Inst::Split { .. } | Inst::Jump { .. } | Inst::Match => false,
            }),
        }
    }
```

  Add the imports it needs (`compile::Inst`), keeping the existing visibility (`pub(super)`).
- [x] Run the test and expect PASS.
- [x] Write the failing oracle test in `src/terminal/search.rs` `mod tests`. It compares the bounded path with the full path on texts with many lines, the 10,000 cap, anchors, and wide and grapheme cells:

```rust
    #[test]
    fn bounded_find_matches_the_full_scan() {
        let mut g = Grid::new(30, 5);
        let mut text = String::new();
        for i in 0..9000 {
            text.push_str(&format!("row {i} ab 日本 e\u{301} x{}\r\n", i % 7));
        }
        // One logical line longer than a 64 KiB chunk, soft-wrapped across rows.
        text.push_str(&"q1 ".repeat(25_000));
        text.push_str("\r\n");
        for i in 0..50 {
            text.push_str(&format!("Tail {i} AB\r\n"));
        }
        text.push_str(&"z".repeat(70)); // a soft-wrapped tail
        feed(&mut g, &text);
        let snapshot = g.search_text();
        assert!(snapshot.text.split('\n').any(|l| l.len() > 64 * 1024), "precondition: a line over one chunk");
        let line_bound = [
            ".", "\\w+", "^row", "x3$", "日本", "e\u{301}", "\\bab\\b", "x\\z", "zz", "absent", "\\d+",
            // Can match empty: exercises the skip after an empty match at a chunk start.
            "x*", "\\d*", "\\b", "q?1",
        ];
        for pattern in line_bound {
            for case_insensitive in [false, true] {
                let re = Regex::with_options(pattern, case_insensitive, true).unwrap();
                assert!(!re.can_match_newline(), "precondition: {pattern:?} is line-bound");
                assert_eq!(snapshot.find_newest(&re), snapshot.find_full(&re), "pattern={pattern:?} ci={case_insensitive}");
            }
        }
        for literal in ["ab", "tail 4"] {
            let re = Regex::with_options(literal, true, false).unwrap();
            assert_eq!(snapshot.find_newest(&re), snapshot.find_full(&re), "literal={literal:?}");
        }
        let dense = Regex::new(".").unwrap();
        assert_eq!(snapshot.find(&dense).len(), MAX_MATCHES);
        for pattern in ["\\n", "[\\s\\S]{3}", "(?s)a.b"] {
            let re = Regex::new(pattern).unwrap();
            assert_eq!(snapshot.find(&re), snapshot.find_full(&re), "newline-capable {pattern:?} uses the full scan");
        }
    }
```

- [x] Run it and expect a compile FAIL (no `find_newest` / `find_full`). Quote it.
- [x] Implement in `search.rs`. Rename the current body of `find` to `find_full`, unchanged. Add:

```rust
    /// At most `MAX_MATCHES` non-empty matches of `re`, the newest, as
    /// inclusive `(line, col)` ranges in top-to-bottom order.
    pub fn find(&self, re: &Regex) -> Vec<Selection> {
        if re.can_match_newline() { self.find_full(re) } else { self.find_newest(re) }
    }

    /// `find_full` for a pattern that cannot match `\n`: scan line-aligned
    /// chunks from the bottom and stop once `MAX_MATCHES` are held. Every chunk
    /// starts at a line start, so its matches equal the full scan's there.
    fn find_newest(&self, re: &Regex) -> Vec<Selection> {
        const CHUNK: usize = 64 * 1024;
        if self.rows.is_empty() || self.columns.is_empty() || self.text.is_empty() {
            return Vec::new();
        }
        let bytes = self.text.as_bytes();
        let mut end = self.text.len();
        let mut chunks: Vec<Vec<(usize, usize)>> = Vec::new();
        let mut held = 0;
        while end > 0 && held < MAX_MATCHES {
            // Start just after the last `\n` at or before end - CHUNK (or at 0).
            let floor = end.saturating_sub(CHUNK);
            // A line longer than CHUNK finds no `\n` there and is taken whole.
            let start = bytes[..floor].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            let spans: Vec<(usize, usize)> = re
                .find_iter(&self.text[start..end])
                .filter(|m| !m.is_empty())
                .map(|m| (start + m.start(), start + m.end()))
                .collect();
            held += spans.len();
            chunks.push(spans);
            end = start;
        }
        let mut spans: Vec<(usize, usize)> = chunks.into_iter().rev().flatten().collect();
        let skip = spans.len().saturating_sub(MAX_MATCHES);
        spans.drain(..skip);
        spans.into_iter().map(|(s, e)| self.selection(s, e)).collect()
    }
```

  Notes for the implementer:
  - `\z` and `$` at a chunk end: a chunk ends just after a `\n` (or at text end), so a non-empty match ending there would contain that `\n`. Patterns that can match `\n` never reach this path.
  - `^` and `\b` at a chunk start behave as in the full text, because the byte before it is `\n` (non-word) or the text start.
  - `start < end` always holds: `start <= floor < end`, or `start == 0` when `floor == 0`. So the loop always makes progress.
  - `chunks` allocates per find, the same order as today's `VecDeque`. This is not a hot path under the project rules (it runs per keystroke or per live refresh, not per byte).
- [x] Run `cargo test --bin litty search` and `cargo test --bin litty regex_lite` and expect all to pass, including `find_keeps_the_newest_matches_when_capped`, `capped_find_keeps_line_anchors_and_order` and `sparse_snapshot_matches_dense_cell_oracle`.
- [x] (deviated: review fix 5f7ba32 caps held spans per chunk with a ring, test `bounded_find_holds_at_most_the_cap_for_one_long_line`) Commit: `git add src/terminal/regex_lite/mod.rs src/terminal/regex_lite/tests.rs src/terminal/search.rs` and `git commit` with subject `perf(search): stop matching once the newest matches are found` and a why-body.

### Task 5: Verification, measurement and docs
Type: docs · Test level: e2e plus measurement
Files:
- `src/terminal/grid/tests.rs` (an ignored measurement test)
- `docs/plans/2026-11-26-full-test-fix-backlog.md` (item 938)

- [x] Add an ignored measurement test `benchmark_find_keystroke_at_large_scrollback` in `src/terminal/grid/tests.rs`, next to `benchmark_search_snapshot_dense_vs_sparse`, with `#[ignore = "measurement: run with --release --ignored --nocapture"]`. It builds a 160x50 grid and feeds `lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, 160) + 100` lines of `Log line {i:06} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL path=/usr/lib/x86_64-linux-gnu/libfoo.so.{}`.
  - It then prints the best of 3 for: a fresh `search_text()`; `search_text_reusing` with no new output; `search_text_reusing` after 10 new lines; and `find` for `e`, `.`, `ERR_0042`, `zzqx`, and `\s` (newline-capable, full-scan path).
  - It also prints retained bytes (`text.capacity() + rows.capacity() * 16 + columns.capacity() * 24`) for the ASCII fill and for a second fill where every row is full-width CJK (`"日".repeat(80)` per line at 160 columns, 80 wide cells per row, no trailing blanks), to confirm the ASCII and worst-case retention figures in Confirmed Requirements.
  - RED: n/a, since it is a measurement and not an assertion; it is checked by running it.
  - Run it at the default and quote the numbers. Then run the same probe once at 100 MB by temporarily calling `set_scrollback_limit(Some(100_000_000))` at the top of a local copy that you do not commit (the global limit is shared with other tests). Quote both against the baseline: 100 MB, copy ~42 ms, `.` 147 ms total; 10 MB, copy 4.5 ms, `.` 16.7 ms.
  - Expected: reuse with no output well under 1 ms at 10 MB, and under 5 ms at 100 MB; `.` a few ms at most (one 64 KiB chunk holds ~60k matches); `\s` close to today's full-scan cost (it is the follow-up).
  - Also measure the retention path end to end with `+bench-pty-throughput --find` (README:202) if it runs headless here; otherwise say so.
- [x] Run the full verification: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside the sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check`. Quote counts.
- [x] End-to-end (Xvfb/X11, release, lavapipe; setup in the project memory note on Xvfb e2e): run the app with `scrollback-limit = 100000000` in an isolated `$HOME/.litty/config`, fill the scrollback (`seq 1 400000`), open find (Ctrl+Shift+F), and type `12345`.
  - Evidence: screenshots showing the match count and highlights equal to `seq 1 400000 | grep -c 12345` within the kept scrollback, and that Enter moves between matches.
  - Also `.` in regex mode shows the 10,000 cap.
  - Report the gap: no WM, no Wayland, no macOS.
- [x] Docs: in the backlog file, mark item 938 `[x]` with `Status: done on perf/find-incremental-scan (<shas>)` and the measured before/after numbers, and add a new open follow-up item: "find: newline-capable patterns (`\s`, `\W`, `\D`, `[^…]`) still scan the whole scrollback" with the measured `\s` cost. README and user docs: none (no user-visible behavior, config key or keybinding changes). `docs/development/performance.md` is refreshed at release time, per CLAUDE.md.
- [x] CI: `.github/workflows/ci.yml:96-97` runs `cargo test`, which covers every new non-ignored test. The measurement test is ignored by design; the PR description quotes its local output.
- [x] (deviated: the plan file is committed by the orchestrator, docs subject `docs(backlog): …`; measured: reuse 36-38 µs, `.` ~2.2 ms, `\s` 10.2 ms at 100 MB; retained ASCII 12.4 MB / CJK 219 MB at 100 MB) Commit in two: `git add src/terminal/grid/tests.rs` and `git commit` with subject `test(search): measure find keystroke cost at large scrollback` and a why-body; then `git add docs/plans/2026-11-26-full-test-fix-backlog.md docs/plans/2026-12-04-find-incremental-scan.md` and `git commit` with subject `docs: record find scan measurements for item 938` and a why-body.

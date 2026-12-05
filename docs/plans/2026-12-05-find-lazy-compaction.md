# Find: lazy compaction of the retained snapshot — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** With find open and scrollback full, a live refresh must not memmove the retained snapshot under the grid lock. Today `Grid::search_text_reusing` (`src/terminal/grid/selection.rs:448-497`) drains the evicted prefix from `text`/`rows`/`columns` and re-offsets every remaining entry on each refresh: O(retained bytes) under the lock (backlog `docs/plans/2026-11-26-full-test-fix-backlog.md:977-982`).

**Architecture:**
1. `SearchText` gains a dead prefix `dead: DeadPrefix { text, rows, columns }`: the first `dead.text` bytes of `text`, `dead.rows` entries of `rows` and `dead.columns` entries of `columns` are evicted lines kept in place. Offsets stored in `rows`/`columns` stay buffer-absolute, so nothing is re-offset when lines leave.
2. `search_text_reusing` drops evicted lines by advancing `dead` (one `rows` index plus one `partition_point` over `columns`): O(log n) instead of O(retained bytes). A rebuild resets `dead` to zero. `HistoryMark` lengths stay buffer-absolute.
3. `find`, `find_full`, `find_newest` and `cell_at` work on the live part only (`text[dead.text..]`, `rows[dead.rows..]`, `columns[dead.columns..]`). The live text starts at a line start (`rows[dead.rows].0`), so `^` and every chunk boundary behave as in a fresh build.
4. `SearchText::compact()` drains the dead prefix and re-offsets (today's code, moved). `SearchBar::keep_snapshot` calls it once the dead text reaches half the live text, after the cap check and `release_spare_capacity`. `keep_snapshot` runs after the lock is released (`src/app/search_ui.rs:243-253`), so the memmove leaves the grid lock entirely and its cost is amortized: at most 2 bytes copied per evicted byte.

**Tech Stack:** Rust, in-crate `regex_lite`, `vte`. **Branch:** `refactor/find-lazy-compaction` from `origin/main` @ f682b07 (project `CLAUDE.md` branch prefixes). No ADR.

## Confirmed Requirements
- Direction from the user's request: base offset (dead prefix) plus lazy compaction, outside the lock where possible; `find` results and the oracle invariant unchanged; measure before and after with `benchmark_find_keystroke_at_large_scrollback` plus a new reuse-after-eviction probe at 10 MB and 100 MB, ASCII and narrow non-ASCII.
- (delegated) Review budget: no separate plan review; one review when the PR is ready (user: "review it thoi, chuan bi PR roi review, save token").
- (delegated) Linux only; no platform code is touched.

## Decision Log
none: no business decisions; technical choices are under Technical Defaults.

## Scope Map
Invariant: the live part of a snapshot built incrementally (text, rows and columns rebased by the dead prefix, and the history mark) equals a fresh `search_text()`, and `find` on it returns the same matches as `find` on a fresh build.
- `Grid::search_text_reusing` (`selection.rs:448`) → in (Task 2).
- `SearchText::find` / `find_full` / `find_newest` / `selection` / `cell_at` (`src/terminal/search.rs:214-286`) → in (Task 2).
- `SearchText::retained_bytes` (`search.rs:190`) → unchanged: capacity-based, already counts the dead prefix (it is held memory). Test pinned in Task 3.
- `SearchText::release_spare_capacity` (`search.rs:199`) → unchanged code; it now runs on the dead-inclusive length before compaction (Task 3).
- `SearchBar::keep_snapshot` (`search.rs:101`) → in (Task 3).
- `Grid::search_text` → unchanged: a fresh build has an empty dead prefix.
- `dense_search_text` (`selection.rs:617`, test oracle) → unchanged (fresh build, `..SearchText::default()`).
- `src/bench.rs:757-784` (reads `search_data.text` of a fresh `search_text()`) → unchanged: dead prefix is empty there.
- Public fields `text`/`rows`/`columns` now include the dead prefix for a reused snapshot. Readers outside the search module: only `bench.rs` (fresh build) → unchanged. Tests that compare a reused snapshot's raw fields → updated to compare the live view (Task 2).
- Render-side highlighting (`search_matches`) → unchanged: consumes the same `Vec<Selection>`.

## Impact Map
- `SearchText` gains `dead: DeadPrefix` → struct literals using `..SearchText::default()` (`search.rs` tests, `selection.rs:640`) → unchanged (default is zero).
- `search_text_reusing` → caller `rerun_search` (`search_ui.rs:247`) → before: drains under the lock; after: advances `dead`, same matches → intended (Task 2, oracle + find-equality tests).
- `SearchText::find` → callers `rerun_search`, `search.rs` tests, `grid/tests.rs` → same output → unchanged (Task 2 find-equality on dead-prefixed snapshots; existing `bounded_find_*` tests).
- `keep_snapshot` → caller `rerun_search` → before: keeps as is; after: may compact → intended (Task 3 tests).
- `incremental_search_text_matches_a_fresh_snapshot` / `incremental_search_text_drops_rows_inside_a_wrapped_line` / `search_snapshot_keeps_cached_scrollback_until_a_rewrite` (`grid/tests.rs:2901`, `:2958`, `:2938`) → their raw-field asserts become live-view asserts with the same strength, plus find equality and an assert that the dead-prefix path ran → intended (Task 2). Not a weakened test: the compared state is the same; only the dead bytes are excluded.

## Existing Data & States
- Snapshot kept from before the change → none: in-memory only, never persisted; a new process starts empty.
- Everything evicted (dropped ≥ all kept lines) → `dead` covers the whole old history; covered by the "evict" step of the oracle (fill > scrollback).
- Alt screen / rewrite (epoch bump) → rebuild path clears and resets `dead` → oracle steps "alt enter/leave", "ed3", "resize".
- Snapshot over the 64 MiB cap → dropped before compaction, as today → `keep_snapshot_drops_one_over_the_retention_cap` stays green.

## Global Constraints
- Rules: `/home/linh-nguyen/Desktop/litty-terminal/CLAUDE.md` (minimal grid `Mutex` hold time; no hot-path allocation; `grid` tests in `src/terminal/grid/tests.rs`) and `/home/linh-nguyen/.claude/CLAUDE.md`.
- `search_text_reusing` must stay allocation-free on reuse (`search_snapshot_is_reused_and_close_releases_buffers`, `search.rs:662`, asserts 0 allocations).
- Verification per commit: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside the sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check`.
- `cargo test` takes one filter; several names go after `--` (`cargo test --bin litty -- name_a name_b`).
- Commits: the user asked for a PR and merge, so each task commits. Conventional Commits (`perf(search): …`, `test(search): …`), why-body wrapped at 72, signed, author `Linh Nguyen`; stage files explicitly.

## Technical Defaults
- Compaction threshold: dead text ≥ half the live text. Amortized ≤ 2 bytes copied per evicted byte; buffer length ≤ 1.5x live, so retained capacity grows at most 1.5x (narrow non-ASCII at 10 MB: measured 27.3 MB today, ≤ ~41 MB, still under the 64 MiB cap). The user's example ("over half the buffer") would allow 2x and could push that case over the cap.
- Order in `keep_snapshot`: cap check → `release_spare_capacity` → compact. Releasing before compaction measures the dead-inclusive length, so steady-state growth slack is not shrunk and regrown under the lock on every cycle.
- Compaction lives in `keep_snapshot` (outside the lock), not in `search_text_reusing`: the only caller always passes the result through `keep_snapshot`.

## Risks & Rollback
- A missed dead-prefix offset in `find`/`cell_at` maps matches to wrong cells → find-equality asserts on dead-prefixed snapshots in both oracle tests (Task 2). Rollback: revert the PR (no data or format changes).
- Up to 1.5x more retained memory while find is open → bounded by the existing 64 MiB cap; measured in Task 4.
- One shrink-then-regrow of capacity may still happen once after a fresh build whose slack exceeds 2x; bounded, one event, not per refresh.

---

### Task 1: Reuse-after-eviction probe (baseline)
Type: refactor (measurement) · Test level: measurement
Files: `src/terminal/grid/tests.rs` (after `benchmark_find_keystroke_at_large_scrollback`, ~line 2765)
Interfaces: Consumes `Grid::search_text_reusing`, `SearchBar::keep_snapshot`, `storage::set_scrollback_limit`.

RED: n/a — measurement, checked by running it.

- [x] Add `#[test] #[ignore = "measurement: run alone with --release --ignored --nocapture"] fn benchmark_find_reuse_after_eviction()`. It mirrors `rerun_search`: for each `(limit, content)` in `[10_000_000, 100_000_000] × [ascii, narrow non-ASCII]`:
  - `crate::terminal::grid::storage::set_scrollback_limit(Some(limit))`, build `Grid::new(160, 50)`, feed `lines_for_bytes(limit, 160) + 100` lines (ASCII: the `Log line …` line of the existing benchmark; narrow non-ASCII: `"ơ".repeat(160)`), so the scrollback is full and evicting.
  - `let mut bar = SearchBar::new(); bar.open();` take a first `search_text()` through `bar.keep_snapshot`.
  - Run 200 refreshes: feed 10 new lines, then `let snap = bar.snapshot.take();`, time `match snap { Some(s) => grid.search_text_reusing(s), None => grid.search_text() }` (the lock-held copy), then time `bar.keep_snapshot(text)`.
  - Print per case: kept (yes/no), lock-held copy mean and max, `keep_snapshot` mean and max, final `retained_bytes()`.
  - Restore `set_scrollback_limit(None)` at the end. Doc comment: the limit is process-global, so run it alone by name.
- [x] Run on the current code: `cargo test --release --bin litty -- --ignored --nocapture benchmark_find_reuse_after_eviction` and `cargo test --release --bin litty -- --ignored --nocapture benchmark_find_keystroke_at_large_scrollback`. Record both outputs (baseline) under this task as a `Baseline:` note.
- [x] Verification list (Global Constraints), then `git add src/terminal/grid/tests.rs` and commit `test(search): probe find reuse after scrollback eviction`.

### Task 2: Dead prefix instead of draining under the lock
Type: refactor (performance) · Test level: unit (grid oracle)
Files: `src/terminal/search.rs` (struct at 167-186, `find`…`cell_at` 214-286), `src/terminal/grid/selection.rs:448-497`, `src/terminal/grid/tests.rs` (2901-2990)
Interfaces: Produces `pub(crate) struct DeadPrefix { pub(crate) text: usize, pub(crate) rows: usize, pub(crate) columns: usize }` (`Clone, Copy, Debug, Default, PartialEq, Eq`) and field `pub(crate) dead: DeadPrefix` on `SearchText`; `#[cfg(test)] pub(crate) fn live(&self) -> (String, Vec<(usize, usize)>, Vec<(usize, usize, usize)>)` returning the live part with offsets rebased by `dead.text`.

RED: n/a — behavior-preserving, covered by `incremental_search_text_matches_a_fresh_snapshot`, `incremental_search_text_drops_rows_inside_a_wrapped_line`, `search_snapshot_keeps_cached_scrollback_until_a_rewrite`, `bounded_find_*`, `search_snapshot_is_reused_and_close_releases_buffers`.

- [x] (deviated: `history` is compared rebased through a `live_history` helper, since raw lengths include the dead prefix; the "evict" step rebuilds, so `dead.text > 0` is asserted after "after evict"; test-only grid helpers `with_small_scrollback`/`history_rows` added in `selection.rs`) Strengthen the oracle tests first (they pass on the current code, where `dead` does not exist yet, so write them against `live()` added in the same step with `dead` all zero): in both `incremental_search_text_*` tests replace the three raw `assert_eq!(snapshot.text/rows/columns, fresh…)` with `assert_eq!(snapshot.live(), fresh.live(), "… after {label}")` and `assert_eq!(snapshot.history, fresh.history)`; add find equality for patterns `["^line", "e", ".", "\\s", "日", "w+$"]` (regex mode via `Regex::new`): `assert_eq!(snapshot.find(&re), fresh.find(&re), "{pattern} after {label}")`. In `search_snapshot_keeps_cached_scrollback_until_a_rewrite` compare `live().0` instead of `.text` where the snapshot is reused. Run: `cargo test --bin litty -- incremental_search_text search_snapshot bounded_find` → PASS.
- [x] Add `DeadPrefix` and `dead` as in Interfaces. `find`: return empty when the live part is empty. `find_full`: iterate `re.find_iter(&self.text[self.dead.text..])` and add `self.dead.text` to each span. `find_newest`: loop `while end > base` with `base = self.dead.text`, `floor = end.saturating_sub(CHUNK).max(base)`, `start = bytes[base..floor].iter().rposition(|&b| b == b'\n').map_or(base, |i| base + i + 1)`. `cell_at`: `partition_point` over `&self.rows[self.dead.rows..]` and `&self.columns[self.dead.columns..]` and index into those slices.
- [x] `search_text_reusing`: destructure `dead`. In the kept branch, after the truncates, replace the drain block with:
  ```rust
  let dropped = first - m.first;
  if dropped > 0 {
      let row = dead.rows + dropped;
      let cut = rows.get(row).map_or(text.len(), |&(offset, _)| offset);
      dead = DeadPrefix { text: cut, rows: row.min(rows.len()), columns: columns.partition_point(|&(offset, _, _)| offset < cut) };
  }
  ```
  In the rebuild branch set `dead = DeadPrefix::default()`. Return `SearchText { text, rows, columns, history, dead }`.
- [x] Add to `incremental_search_text_matches_a_fresh_snapshot`: after the "evict" step assert `snapshot.dead.text > 0` (the lazy path ran), and after "evict more" assert `snapshot.dead.rows` grew compared with the value after "after evict" (lines left by advancing the prefix, not by draining). In `incremental_search_text_drops_rows_inside_a_wrapped_line` assert `snapshot.dead.rows == steps + 1` at each step.
- [x] Run the tests from step 1 plus `cargo test --bin litty -- search` → PASS. Verification list, then `git add src/terminal/search.rs src/terminal/grid/selection.rs src/terminal/grid/tests.rs` and commit `perf(search): keep evicted snapshot lines as a dead prefix`.

### Task 3: Lazy compaction outside the lock
Type: refactor (performance) · Test level: unit
Files: `src/terminal/search.rs` (`keep_snapshot` 101-109, new `compact`, tests ~685-720)
Interfaces: Produces `fn compact(&mut self)` on `SearchText` (private to the module) and `fn should_compact(&self) -> bool` (`self.dead.text > 0 && self.dead.text * 2 >= self.text.len() - self.dead.text`).

RED: n/a for the pure move of the drain code; the new tests below pin the threshold and that compaction preserves `find` and the live view.

- [x] `compact`: if `dead == DeadPrefix::default()` return; `text.drain(..dead.text)`, `rows.drain(..dead.rows)` and subtract `dead.text` from each row offset, same for `columns`; subtract the three counts from `history`'s `text_len`/`rows_len`/`columns_len` when `Some`; reset `dead`. No allocation.
- [x] `keep_snapshot`: cap check (unchanged) → `release_spare_capacity()` → `if text.should_compact() { text.compact(); }` → keep. Update its doc comment.
- [x] Tests in `search.rs` (they build a real grid with a small ring like `incremental_search_text_drops_rows_inside_a_wrapped_line`: `g.scrollback = 8; g.cap = 11; g.cells.truncate(g.cap * cols)`):
  - `keep_snapshot_compacts_once_the_dead_prefix_reaches_half`: evict one line at a time, pass each reused snapshot through `bar.keep_snapshot`; assert `dead.text > 0` while `dead.text * 2 < live`, then `dead == DeadPrefix::default()` right after the refresh where it reaches half; after every refresh `live()` and `find` for `"s"` and `"^s1"` equal a fresh build's.
  - `compacted_snapshot_keeps_reusing`: after a compaction, one more eviction + `search_text_reusing` still takes the drop path (`history.first` advanced by 1, not a rebuild) and its `live()` equals a fresh build's.
  - `compaction_does_not_allocate`: `crate::test_alloc::allocations(|| snapshot.compact())` == 0 on a dead-prefixed snapshot.
  - Existing `keep_snapshot_drops_one_over_the_retention_cap` and `keep_snapshot_releases_capacity_left_by_a_larger_build` stay unchanged and green.
- [x] Run `cargo test --bin litty -- search keep_snapshot compact incremental_search_text` → PASS. Verification list, then `git add src/terminal/search.rs` and commit `perf(search): compact the find snapshot lazily outside the grid lock`.

### Task 4: Verification, measurement and docs
Type: docs · Test level: measurement plus full suite

- [x] (deviated: retained narrow non-ASCII at 10 MB rose 27.3 MB -> 54.7 MB (Vec growth, not the 1.5x Technical Defaults estimate), still kept; compaction 72 us-5.2 ms outside the lock; one 3.3 ms realloc under the lock at 100 MB ASCII; both recorded as a backlog follow-up) Rerun both measurement commands from Task 1 on the branch; put baseline vs after in the backlog item and the PR body. Expected: lock-held copy with 10 new lines independent of retained size (µs range) for every kept case; `keep_snapshot` max shows the amortized compaction spike, mean small. Cases dropped by the cap (narrow non-ASCII at 100 MB) still rebuild per refresh, as before; say so.
- [x] Full verification: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test`; `cargo clippy --all-targets -- -D warnings`; `git diff --check`. Quote counts.
- [x] End-to-end: no visible behavior change; the oracle and find-equality tests are the evidence. A GUI e2e is not run (gap: stated in the PR), since matches and focus are unchanged by construction and covered by unit tests.
- [x] Docs: in `docs/plans/2026-11-26-full-test-fix-backlog.md` mark the lazy-compaction follow-up (`:977`) `[x]` with `Status: done on refactor/find-lazy-compaction (<shas>)` and the numbers. README: none (no user-visible change). CI (`.github/workflows/ci.yml` runs `cargo test`) covers the new non-ignored tests; the probe is ignored and quoted in the PR.
- [x] (deviated: the plan file is committed by the orchestrator) `git add docs/plans/2026-11-26-full-test-fix-backlog.md docs/plans/2026-12-05-find-lazy-compaction.md` and commit `docs(backlog): record lazy find snapshot compaction`.

## Execution notes
- Review round 1 (opus): F1 Important (cap checked before compaction; Vec growth under the lock dropped a 20 MB narrow non-ASCII snapshot that main kept) fixed in 078db02 by compacting before the cap check, compacting when a buffer's spare < its dead part, and reserving headroom outside the lock; F2 Minor (no dead-prefix multi-chunk find test) fixed.
- Review round 2: Approved. Minor left open as a backlog follow-up (headroom target includes the dead prefix).

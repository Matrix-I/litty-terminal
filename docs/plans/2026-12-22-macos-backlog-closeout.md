# macOS Backlog Close-out Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** Finish every open, non-parked backlog item that can be done on macOS, and close with evidence the ones that turn out not to need a change.
**Architecture:** Independent small changes grouped by file ownership; no new boundary, no new dependency.
**Tech Stack:** Rust 1.100, objc FFI, Metal, WGSL/SPIR-V (`naga` 30 in a scratch crate only).
**Branch:** `main` (user decision 2026-12-22: commit directly on main; no push). Implementers work in throwaway worktrees; the orchestrator cherry-picks signed commits onto `main`.
**Plan review:** Approved, round 2; rejected: none

Sources: `ROADMAP.md` (Verification debt), the
[full-test backlog](2026-11-26-full-test-fix-backlog.md) ("backlog" below, by
line number at `aeedf4a`), the [compile-time plan](compile-time-optimization.md).

## Confirmed Requirements

- Do everything doable on macOS, leave the rest (user, 2026-12-22).
- Commit straight to `main` when done (user, 2026-12-22). No push.
- D8: macOS follows the display's real refresh rate, 120 Hz on ProMotion. Not answered by the user in words: the orchestrator announced it as the default when the goal was set; it is one revertable commit and is named in the final report.
- `litty -e` on macOS exits when its last window closes, whichever window that is. Orchestrator default: the backlog text covers only the case where the `-e` window is last; without this rule `litty -e` never returns to its caller when another window outlives it. Named in the final report.

## Decision Log

- D8 → not posted: recorded in the backlog file, there is no ticket.

## Scope Map

Invariant: an open, non-parked item that can be built and checked on macOS ends this plan either fixed with a test, or closed with recorded evidence.

- ROADMAP event-loop starvation; backlog 260, 314, 357, 432 → in (Task 1)
- backlog 458, 467, 847 → in (Task 2)
- backlog 989, 1034, 1042 → in (Task 3)
- backlog 1075, 1078, 1081 → in (Task 4)
- ROADMAP tab strip follow-ups; ROADMAP `shader.spv` (same as RV-07) → in (Task 5)
- backlog 661 (bash 3.2 title); compile-time Tasks 1–4 → in (Task 6)
- backlog 69 (D8), 1088, 1096, 1103 → in (Task 7)
- macOS closed-window footprint in `wayland-backend.md` 225 → in (Task 8, annotate only: the item also needs GPU-stall and hardware checks)
- stale batch table in `2026-12-18-review-fixes.md` → in (Task 8)
- `0.10.0.md` 237–242 → out (descoped 2026-11-12; it compares against the removed `winit` build)
- ROADMAP LLM assistant validation → out (descoped 2026-11-13)
- backlog 1084 (lavapipe container test) → out (needs the Linux container)
- Items marked "Parked until a user reports it" → out (user decision 2026-12-03)
- `0.16.0.md` Wayland acceptance (moved to `0.17.0.md` on 2026-12-23), Linux hardware checks → out (not possible on macOS)
- `2026-12-22-project-review-backlog.md` except RV-07 → out (follow-up: that file puts fixing on hold, maintainer 2026-12-22)
- `0.8.0.md` 27–28, 58 and `2026-11-08-performance-gaps.md` 337 → out (descoped or conditional by an earlier decision)

## Impact Map

- `process_window_requests` closing the last window (macOS) → normal runs stay in the Dock (unchanged, pinned by test); a `-e` run exits → intended (Task 1)
- `run_handlers_unpooled` → callers: the main loop and `LivePump` (live resize). Before: drains until empty; after: only events queued at the start → intended (Task 1); events sent meanwhile must still wake the next cycle
- `self_update_blocker_for` → callers: CLI update, background download, interactive install. New blocked case (user-writable package path) → intended for all three (Task 2)
- `tab_bar::span`, `slot_at`, `shifted_span` → callers: titles, hit test, drag, tear-off, both shaders → must agree column for column (Task 5)
- `Monitor::refresh_rate_millihertz` on macOS → readers: scroll bench header and GUI bench report: `0` → the real rate, intended (Task 7)
- `cpu_power_setting()` on macOS → readers: `src/bench.rs` (`cpu_power_note`, JSON), `src/bench_startup.rs`, `src/app/gui_bench.rs`: absent → Low Power Mode state, intended (Task 7); `cpu_power_note` must not print Linux advice on macOS
- `alert_choice` on Linux returns the last button when no dialog can be shown → Cancel stays last in the two-button form (Task 2)
- `tab_span` → `src/split.rs` test: unchanged, its widths start at 80

## Existing Data & States

- Two tabs with a 50/50 split: the tab boundary stays on the divider from 16 columns up (Task 5)
- `-e` run with other windows still open when the program exits: the app stays, and its exit status is still the program's (Task 1)
- Dev builds under `target/`: keep the existing `DevBuild` blocker (Task 2)
- Macs whose screen reports no `maximumFramesPerSecond`: rate stays unknown (`None`) (Task 7)

## Global Constraints

- Rules: `CLAUDE.md` and the maintainer's global coding rules. 12-byte `Cell`; no hot-path allocation; no blocking I/O under the grid lock; layering; both targets compile; platform functions keep a counterpart on Linux.
- Test first: show each new test failing without its change. An item marked "reproduce first" that does not reproduce gets no code change: report the method and the numbers.
- No new dependency or feature in `Cargo.toml`.
- Verification per commit: `cargo check`; Linux target check with the rustup toolchain (`TC=$(rustup run 1.100.1 rustc --print sysroot); RUSTC=$TC/bin/rustc $TC/bin/cargo check --offline --target x86_64-unknown-linux-gnu`); `cargo test` (outside the sandbox, PTY tests need `openpty`); `cargo clippy --all-targets -- -D warnings`; `git diff --check`.
- Tasks 1–6 may run in parallel worktrees, except that Task 2 starts after Task 1 is on `main` (shared files). Timing decisions (Task 1 starvation and pipe, Task 3 scan times, Task 6 build times) are made only from runs on a quiet machine, in the serial phase after the parallel tasks end.
- One commit per item, Conventional Commits, no attribution trailers. Never push.
- Do not edit `ROADMAP.md`, the backlog or this plan: the orchestrator records results there.
- Give every GUI or probe command an explicit timeout. Stop only processes you started, by pid: the user runs Litty and other Litty builds may be open.

## Technical Defaults

- Steps state behavior, files and test cases, not complete code (deviation from plan-core): the items are small and independent, and several start with a reproduction whose result decides the code.
- Last-tab width: when `cols < 8 * count`, tabs divide the strip (`cols - 2`) instead of the full width. The divider alignment is kept where the last tab still has 6 columns (enough for its close button); below that, tab widths differ by at most 1. Both the edges and the owner estimate for more than 16 tabs use the same effective width, in Rust and both shaders.
- Package-managed on macOS is decided by path (`Cellar`, `Caskroom`, `/nix/store`, `/opt/local`), like the Linux rule (user decision 2026-12-02: by path, no package query). Known limit: a Homebrew cask moves the app to `/Applications`, where the path does not show it.

## Risks & Rollback

- `shader.spv` cannot be drawn on this machine → validate the WGSL, compare the interface with the old module, record the Linux check as open → revert the commit.
- 120 Hz raises power use while scrolling → frames are still drawn on demand and idle CPU is re-measured → revert the commit.
- Updater blocks a path it should not → tests pin `/Applications` and `~/Applications` as updatable → revert the commit.

### Task 1: macOS lifecycle, exec status and event loop

Type: feature. Test level: unit, plus running the binary for `-e`.
Files: `src/app/state.rs`, `src/platform/macos/native/app.rs`, `src/platform/macos/app.rs`, `src/platform/macos/activation.rs`, `src/platform/macos/mod.rs`, `src/platform/linux/` counterpart, `src/platform/mod.rs`, `src/app/mod.rs`, `src/app/window.rs`, `src/app/user_event.rs`, `src/terminal/pty.rs`, `docs/guide/updates-and-cli.md`.

- [x] Quit after `-e` (backlog 260): on macOS, a process started with `-e` exits its loop when its last window closes, so `run_exec` returns the program's code; a normal run keeps waiting in the Dock. Pure decision function with tests: `-e` run, last window closed → exit; `-e` run with another window open → stay; that other window then closed → exit; normal run → stay. Check with the binary: `litty -e /bin/sh -c 'exit 3'` ends by itself with status 3.
- [x] Exit status through `terminate:` (backlog 314): a Dock Quit or logout exits inside `terminate:` and loses a recorded `-e` status. Let `applicationWillTerminate:` finish the process with the recorded non-zero code after `shutdown_notifications`, through a platform-owned value the app layer sets (explicit no-op on Linux). Test in a child process that sends `terminate:` after a recorded code; if no GUI session is available, say so.
- [x] Event-loop starvation (ROADMAP, ISSUE-043 variant), reproduce first: with temporary instrumentation, flood one pane and record how many user events one `run_handlers_unpooled` call delivers beyond those queued when it started, and the longest delay before AppKit events are read. If it exceeds what was queued, apply the Linux fix (`deliver_queued` in `src/platform/linux/native/app.rs`) with a reused buffer, shared by the main loop and `LivePump`, and the same regression test, and prove that an event sent during delivery starts the next cycle without waiting. Otherwise change nothing and report the numbers.
- [x] Exec-status pipe (backlog 357), reproduce first: stress `exec_status_pipe` spawns against concurrent `Command` spawns of a long-lived child for at most 60 s and count spawns that wait the full 2 s. If it happens, make the wait end on the child's exec itself (`kqueue` `EVFILT_PROC` `NOTE_EXEC`) as well as on pipe EOF. A past exec is not reported, so the child must be held before `execve` until the filter is registered (or the parent must check for a finished exec after registering), and `ESRCH` is handled; test with a duplicate write end held open and the exec forced before registration. Otherwise report the numbers.
- [x] Signal cleanup wiring (backlog 432): extract `start_activation_at(root, sink)` (start plus `register_signal_cleanup`), have `start_activation` call it, and test through it that a signal removes the endpoint. The test must fail when the registration call is removed.
- [x] Verify and commit one commit per item.

### Task 2: Updater and dialog

Type: feature. Test level: unit.
Files: `src/update/install.rs`, `src/update/mod.rs`, `src/app/user_event.rs`, `src/platform/macos/dialog.rs`, `src/platform/macos/mod.rs`, `docs/guide/updates-and-cli.md`.

- [x] Package installs (backlog 467): `self_update_blocker_for` returns `PackageManaged` for a target inside a `Cellar` or `Caskroom` directory, `/nix/store` or `/opt/local`, even when writable, with advice that names the right tool instead of `apt`/`dnf`. Resolve symlinks for the package check only (Homebrew's `bin/` holds links); the writable check stays on the unresolved target, which is what `apply_update` replaces. The package advice wins over `NotWritable` for these paths (a read-only `/nix/store`). Tests: each path blocked; `/Applications`, `~/Applications` and `/usr/local/bin` still allowed when writable; the `DevBuild` and Linux cases unchanged.
- [x] Dialog warning (backlog 458): when this install cannot update itself, the Update Available dialog states why (the blocker's hint) and offers only View Release and Cancel. Extract a pure function that returns the message and the buttons with the action each one means, so the button index cannot be misread; test blocked, unblocked and blocker-check-failed. The Linux dialog must handle the two-button form, with Cancel last.
- [x] Private `confirm` (backlog 847): make the macOS `confirm` private to `dialog.rs` (Type: refactor, covered by the build).
- [x] Verify and commit one commit per item.

### Task 3: Find performance and cap tests

Type: feature. Test level: unit, plus a measured benchmark.
Files: `src/terminal/search.rs`.

- [x] Headroom (backlog 1034): size the target as `len + live / 2`, so a dead prefix does not make every `keep_snapshot` reallocate. Test: with the project's test allocator, no reallocation in steady state (after capacity has settled) over repeated evictions; fails before the change. If `len + live / 2` still reallocates in steady state, report it with numbers instead of loosening the test.
- [x] Cap tests (backlog 1042): one case where only `rows` passes the 64 MiB cap, and the shrink boundary (`2*len+4097` shrinks, `2*len+4096` stays). Prove each by breaking the guarded code.
- [x] Newline-capable patterns (backlog 989): scan newest-first in chunks, stopping at `MAX_MATCHES`, only for patterns proven from the parsed syntax to match exactly one character with no assertion (`\s`, `\W`, `\D`, `[^a]`, `(?s).`), where every match is independent of where the scan starts. Everything else keeps `find_full`, because left-to-right pairing (`\s\s`, `[\s\S]{3}`) and assertions (`\b`, `$`) depend on the start of the scan. Randomized comparison with the whole-text scan (fixed seeds, small chunks, multi-byte text) over those patterns and over `\s\s`, `(?s)..`, `[\s\S]{3}`, `\b\W`, `\W$`, `a\s+b`; a test pins which ones take the chunked path. Report before/after times at 10 MB and 100 MB, ASCII and non-ASCII apart; no gain → change nothing and report why.
- [x] Verify and commit one commit per item.

### Task 4: History bar keys and IME tests

Type: feature. Test level: unit and offscreen render.
Files: `src/app/search_ui.rs`, `src/app/history_ui.rs`, `src/app/keyboard.rs`, `src/app/ime.rs`, `src/app/window.rs` (IME-area call only), `src/render/renderer/frame.rs` (tests next to `preedit_anchor`), `src/render/renderer/tests.rs`, `docs/guide/shortcuts.md` if it describes the old behavior.

- [x] Unbound chords (backlog 1075): while the history bar is open, a modified character key that is bound still runs its action exactly as today; an unbound one is consumed and sends nothing to the shell. Test at the decision function: `Alt+x` unbound, a bound `Alt`/`Cmd` chord, `Cmd+1`, and `Alt+s` (sort).
- [x] Shared predicate (backlog 1078): `history_bar_command` and `HistorySearch::type_key` use one predicate for "this key types text"; no ignored result.
- [x] Preedit tests (backlog 1081): an offscreen render test where the preedit in the bar changes pixels at its place and clearing it restores them, and a test of the IME-area decision (bar open → rectangle at the bar's cursor; closed → at the terminal cursor), extracted into a pure function if needed. Extend the existing `preedit_anchor` tests. On macOS `set_ime_cursor_area` is a no-op (RV-17), so this proves the decision, not the candidate window's position: say so. Prove each by breaking the guarded code.
- [x] Verify and commit one commit per item.

### Task 5: Tab strip geometry and Linux shader binary

Type: feature. Test level: unit and offscreen render.
Files: `src/render/renderer/ui/tab_bar.rs`, `src/render/renderer/mod.rs`, `src/app/tabs.rs`, `src/app/tab_tearoff.rs`, `src/app/tab_anim.rs`, `src/render/shaders/shader.wgsl`, `src/render/shaders/shader.metal`, `src/render/shaders/shader.spv`; new tests go in `tab_bar.rs` and `tab_anim.rs` (Task 4 owns `src/render/renderer/tests.rs`).

- [x] Naming: keep one name for `strip_columns` / `tab_strip_end` and remove the `tab_layout_cols` pass-through (Type: refactor, no behavior change).
- [x] Blank tab while dragging, reproduce first: `TabAnim` test at 80 columns with 10 tabs that moves tab n-2 to n-1, calls `step(0.008)` and asks for the displaced tab's `shifted_span` (the first `tick` from rest uses 1/60 s, not 8 ms). If it is `None`, clip the span to `0..strip` instead of rejecting it, in Rust and both shaders at both sites, owner search and pill geometry (return `None` only when nothing is left), and update the tests that pin the rejection.
- [x] Last-tab width: apply the rule in Technical Defaults to `span`, `slot_at` and both shaders. Tests: 80 columns with 16 tabs → widths differ by at most 1; 10 columns with 4 tabs → every tab at least 1 column and reachable through `slot_at`; 80 columns with 2 tabs unchanged; the more-than-16-tabs owner estimate in both shaders uses the effective width; `slot_at` matches `span` for every column over many sizes. Two pinned tests change on purpose: `shared_geometry_preserves_thresholds_and_uneven_spans` (`span(13, 3, 1)` becomes `(4, 7)`) and `slots_divide_the_whole_width_evenly...`, whose half-column bound then applies to the effective width.
- [x] Shader binary: build a scratch crate outside the repository with `naga` 30.0.2 (`wgsl-in`, `spv-out`, validation), offline from the cargo cache. First find options that reproduce the checked-in `shader.spv` from `shader.wgsl` at the commit that produced it, or show that entry points, bindings, capabilities, extensions and SPIR-V version match. Then rebuild `shader.spv` from the final WGSL. Report the exact options, and that it was not drawn on Linux.
- [x] Verify and commit one commit per item; `shader.spv` goes in the same commit as the last WGSL change or directly after it.

### Task 6: Shell title on bash 3.2 and compile-time leftovers

Type: docs. Test level: integration (`tests/yo_shells.rs`).
Files: `tests/yo_shells.rs`, `docs/development/building.md`, `docs/plans/compile-time-optimization.md`.

- [x] Bash 3.2 title (backlog 661): show that `command_title_bash` runs against `/bin/bash` 3.2 on macOS and passes (quote the version). If it is skipped or uses another bash, make it cover 3.2. If it fails, report the failure and do not fix it here.
- [x] Compile-time Tasks 1–2: `docs/development/building.md` states which profile to use, and its `--timings` section says to use a scratch `CARGO_TARGET_DIR`; add what is missing.
- [x] Compile-time Task 3: read at least 3 warm-cache CI runs without mold through `gh api` and record the median against 61 s. RED: n/a — no executable behavior, checked by the quoted API output.
- [x] Compile-time Task 4: re-check `cargo tree -i syn --target all`, then measure clean macOS builds with the derive and with manual impls in a scratch copy, in alternating runs. Under 3 s gain → record the numbers and drop the task; at 3 s or more → report, do not change `src/`.
- [x] Verify and commit one commit per item.

### Task 7: Refresh rate, power state and idle CPU

Type: feature. Test level: unit, plus measured runs on a quiet machine. Runs after Tasks 1–6 are on `main`.
Files: `src/platform/macos/native/window.rs`, `src/platform/macos/power.rs`, `src/render/backend/metal/surface.rs`, `src/render/frame_metrics.rs`, `src/bench.rs`, `src/app/mod.rs`, `docs/development/performance.md`.

- [x] Refresh rate (backlog 1096): report `NSScreen.maximumFramesPerSecond` as millihertz when the screen answers the selector, else `None`. Test the conversion and the live value.
- [x] 120 Hz (D8), measure first: record the attached display, its current rate and `+bench-scroll-fps`, and name the cause that holds scrolling at 60 fps with evidence. Report it with a proposed change, its test and its idle-CPU effect; the orchestrator approves the change before it is made. If the display or its settings cap the rate at 60 Hz, stop at the rate report. **Result (2026-12-22):** the only display was a 60 Hz TV and scrolling is held there by vsync (60.0 fps, main thread waiting in `nextDrawable`); no change made, the item stays open in the backlog (ISSUE-003).
- [x] Low Power Mode (backlog 1103): `cpu_power_setting()` returns the `NSProcessInfo.isLowPowerModeEnabled` state as `performance` when off and `low-power` when on; `cpu_power_note` prints macOS advice for it, never `powerprofilesctl`. Test the mapping and the printed note.
- [x] Idle CPU with blink off (ISSUE-010, backlog 1088), reproduce first: isolated `HOME`, `cursor-style-blink = false`, focused and unfocused, CPU time over 60 s three times each; if it grows, find the wake-up source (check `sync_pending`, `src/app/mod.rs:580`, first) with `sample` or temporary counters and fix it with a test. Otherwise close it with the numbers.
- [x] Verify and commit one commit per item.

### Task 8: Verification and Docs

Type: docs. RED: n/a — no executable behavior, checked by the quoted commands.
Files: `ROADMAP.md`, `docs/plans/2026-11-26-full-test-fix-backlog.md`, `docs/plans/2026-12-22-project-review-backlog.md` (RV-07 only), `docs/plans/2026-12-18-review-fixes.md` (stale batch table), `docs/plans/wayland-backend.md`, `docs/plans/0.16.0.md`, this plan.

- [x] Full verification list on `main` after the last code commit.
- [x] End-to-end on the release build: `-e` exit status, `+bench-ram`, `+bench-perf`, `+bench-stress`, `+bench-features`, idle CPU and closed-window footprint; annotate the macOS part of `wayland-backend.md` 225 with the footprint.
- [x] Whole-branch review of `aeedf4a..main`; fix or record its findings.
- [x] Tick and annotate every finished or closed item in its source file; list what stays open.
- [x] Commit the documentation.

## Results (2026-12-22)

- Verification on `main` after the last code commit: `cargo test` 1080 + 1 + 17
  passed, 0 failed, 19 ignored; `native_activation` PASS; `cargo check`, the
  Linux target check with `--all-targets`, clippy and `git diff --check` clean.
- Review: round 1 found 4 Important and several Minor issues; the Important ones
  and most Minor ones were fixed. Round 2 approved the whole change. The rest is
  recorded in the full-test backlog.
- Release build, Apple M6, 60 Hz external display, load 2-5:

| Check | Result |
|---|---|
| `-e` exit status | 3, 0, 7 and 143 returned, each run ended by itself |
| `+bench-perf`, `+bench-stress`, `+bench-features` | pass |
| `+bench-ram` footprint | 74 / 73 / 107 MB (budgets 85 / 95 / 145) |
| Footprint, all windows closed | 29 MB (budget 50) |
| Idle CPU, blink off, one window | 1.14 ms per 60 s (visibility not checked) |
| `+bench-input-latency`, 1000 samples | p50 6.8 ms, p95 15.8 ms; 6 of 9 attempts aborted because the window was covered |
| `+bench-scroll-fps` | 59.1-59.8 fps |
| Binary size | 2,454,704 bytes |

- Not verified: `shader.spv` on Linux, the Linux test suite at this commit,
  scrolling on a ProMotion display, a real Dock Quit or logout during an `-e`
  run, live resize under output, tabs dragged by hand, and key latency during a
  flood.

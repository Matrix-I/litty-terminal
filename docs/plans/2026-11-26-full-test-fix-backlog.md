# Full test run — fix backlog (2026-11-26)

Source: [issue note](../validation/2026-11-23-full-test-issues.md) of the
[2026-11-23 full test run](2026-11-23-full-test-plan.md). Issue IDs, steps
and evidence live in the issue note; this file only groups and orders the
open ones so they can be ticked off.

## How to use

- Work groups top to bottom, items top to bottom: both are sorted easiest
  first.
- Tick `[x]` when the fix is merged **and** verified (CLAUDE.md
  verification steps; e2e re-run where the issue came from a manual case).
  Also add a `Status:` line to the issue in the issue note.
- One branch per group (`fix/<group-topic>`), one commit per issue.
- Items marked **needs decision** wait for the matching entry in
  [Decisions](#decisions) first.
- Items marked **unconfirmed** come from source reading: reproduce first;
  if it does not reproduce, close it in the issue note instead of fixing.
- Items marked **Parked until a user reports it** stay `[ ]` but are not
  worked on: low user impact for their cost. Reopen one when a user
  reports it.

Effort: **L** low (one function or file, obvious fix) · **M** medium
(several files or a design choice inside one module) · **H** high
(cross-module, platform protocol work, or no root cause yet).
Severity S1–S4 as defined in the issue note.

## Progress

| # | Group | Effort | Items | Done |
| --- | --- | --- | --- | --- |
| 1 | Docs | L | 7 (+3 after decisions) | 7 (#105; ISSUE-026 on main) |
| 2 | Test tooling | L–M | 8 | 8 (#106; ISSUE-020 closed, not treated as a bug) |
| 3 | Lifecycle, config, CLI | L–M | 6 | 6 (#108) |
| 4 | Update and AI | L–M | 4 | 4 (#109) |
| 5 | Search, links, text, render | L–H | 10 | 8 (#110; ISSUE-033 to an ADR, ISSUE-036 not reproduced) |
| 6 | Linux input and IME | M–H | 7 | 7 (#112; ISSUE-031, -049, -050 not reproduced) |
| 7 | Windows, tabs, dialogs | M–H | 6 | 5 (#113; REV-09 verified; REV-02 verified except the RPM test; ISSUE-048, REV-01 closed, not treated as bugs) |
| 8 | Performance | M–H | 5 | 3 (ISSUE-001 on macOS; ISSUE-016 not reproduced; ISSUE-015 #115) |

## Decisions

Answer these before the items that depend on them.

- [x] **D1** — ISSUE-004: should `--version` / `--help` print and exit
  instead of opening a window? (blocks ISSUE-004)
  Answer: print and exit 0.
- [x] **D2** — ISSUE-006 / ISSUE-051: should `open_config` use `$EDITOR`
  (in a terminal tab) or keep `open -t` / `xdg-open` and fix the docs?
  Answer: keep `open -t` / `xdg-open`, docs fixed.
- [x] **D3** — ISSUE-022: is the default background `#000000` (fix docs)
  or `#121316` (fix code)?
  Answer: `#000000`, docs fixed.
- [x] **D4** — ISSUE-026: change the Linux pane shortcuts that clash with
  GNOME, or only document the clash? Answer (2026-12-01): document only.
- [x] **D5** — ISSUE-029: modified F1 as xterm `CSI 1;nP` or keep rxvt
  `CSI 11;n~`?
  Answer: xterm `CSI 1;nP` (2026-12-01).
- [x] **D6** — ISSUE-034: reply `EINVAL` to an unknown kitty delete
  selector, like kitty?
  Answer: no change; Litty already replies `EINVAL` when the command has
  `i=`/`I=`, and the kitty spec sends no reply without them. Closed as
  matching the spec (2026-11-30).
- [x] **D7** — ISSUE-042: fix the scanlines example to keep alpha, or force
  an opaque result in the post-process pass?
  Answer: fix the example shader; the post-process pass is unchanged
  (2026-11-30).
- [ ] **D8** — ISSUE-003 / ISSUE-015: should macOS drive ProMotion at
  120 Hz, and which `+bench-perf` / `+bench-stress` limits apply to Linux?
  Linux answer: Linux benches assume the performance profile and print the
  setting; stress floor 280,000 lines/s on Linux, other limits unchanged
  (2026-12-01). macOS part deferred.

## 1. Docs — `docs/<topic>`

- [x] **ISSUE-009** (S4, L) — install docs name the v0.8.0 packages
  (`README.md:42`, `docs/guide/installation.md`).
- [x] **ISSUE-005** (S4, L) — default shortcuts missing from
  `shortcuts.md`.
- [x] **ISSUE-008** (S4, L) — actions missing from
  `keybinding-actions.md`.
- [x] **ISSUE-007** (S4, L) — undocumented environment variables and config
  alias.
- [x] **ISSUE-022** (S4, L) — default background docs vs code. Needs
  decision D3.
- [x] **ISSUE-006 + ISSUE-051** (S4, L if docs only, M if code) —
  `open_config` and `$EDITOR`. Needs decision D2.
- [x] **ISSUE-026** (S3, L if docs only) — GNOME shortcut clash. Needs
  decision D4. (docs only, on main)
- [x] **Follow-up** (S4, L) — the install commands' globs
  (`./litty_*_amd64.deb`, `./litty-*.x86_64.rpm` in `README.md:42`,
  `docs/guide/installation.md`) match several files when older downloads
  are in the directory; say to use the downloaded file's name. Found in
  the `fix/docs-guide-sync` review. Done 2026-12-02 (docs, on main).
- [x] **Follow-up** (S4, L) — `docs/development/building.md:104-123`
  packaging examples still name `0.8.0`. Found with ISSUE-009. Done
  2026-12-02 (docs, on main).
- [x] **Follow-up** (S4, L) — `docs/guide/updates-and-cli.md`: a
  `GITHUB_TOKEN` that is not valid UTF-8 falls through to `GH_TOKEN`
  (`src/update/client.rs:167`, `env::var` returns `Err`); the docs do not
  say so. Found in the `fix/docs-guide-sync` review. Done 2026-12-02
  (docs, on main).

## 2. Test tooling — `fix/test-tooling`

Done first among the code groups: a failing `cargo test` on the host blocks
the verification of every later group.

- [x] **ISSUE-056** (S3, L) — two X11 tests fail with an ibus XIM; tests
  should clear `XMODIFIERS` or open no input context.
- [x] **ISSUE-002** (S4, L) — `poc_cwe22_macos_library_is_blocked` must
  create `~/Library/Caches` itself. Fixed in #106 (`7e87de9`; branch `5b6218e`);
  tick after a Mac run with a fresh `HOME`.
  Accepted on macOS arm64 (2026-12-13) at `21d818d`: passed with a fresh
  `HOME`.
- [x] **ISSUE-012** (S4, L) — PTY test depends on the user's `$SHELL` and
  `HOME`; pin a shell in the test.
- [x] **ISSUE-013** (S4, L) — `linux_xdg_open_dispatch_smoke` opens real
  apps on a desktop; gate it to the container.
- [x] **ISSUE-035** (S3, L) — `manual-test.sh img shm` segment name is
  refused by Litty's allowlist; align script or allowlist.
- [x] **ISSUE-011** (S4, L) — update plan steps need a build with a pinned
  key (plan/docs change; refusing is correct).
- [x] **ISSUE-019 / REV-10** (S4, M) — `scripts/manual-test.sh` assumes
  macOS (`pbpaste`, …).
- [x] **ISSUE-020** (S3, M) — `rounded_corners_fade_a_premultiplied_frame`
  is order-dependent in the container's full suite. Not reproduced on the
  host (lavapipe, full suite). Closed 2026-12-01 (user decision): not
  treated as a bug, won't fix.

- [x] **Follow-up** (S4, L) — `linux_xdg_open_dispatch_smoke` reports ok
  when skipped, and its skip text says "unset" for any value other than 1
  (`src/platform/process.rs`). Found in the `fix/test-tooling` review.
  Done in #120 (0c1fd93).
- [x] **Follow-up** (S4, L) — `XimContext::builtin_only` copies `new`'s
  struct literal (`src/platform/linux/native/xim.rs`); share a private
  constructor. Found in the `fix/test-tooling` review.
  Fixed in #128 (7a371af): private
  `XimContext::unopened`.
- [x] **Follow-up** (S4, L) — `scripts/manual-test.sh`: the Linux key note
  prints before argument handling (also for `-l`), does not name split down
  (Ctrl+Shift+E), and `clip()` gives no install hint when `wl-paste` or
  `xclip` is missing. Found in the `fix/test-tooling` review.
  Fixed in #128 (7a371af): the note
  prints just before the groups run; a missing tool is the `clip` output
  (and so the logged `got` value) and `clip` fails.
- [x] **Follow-up** (S4, L) — full test plan R-02 does not say to `cd
  ../litty-0.14.0` before building. Found in the `fix/test-tooling`
  review. Done 2026-12-02 (docs, on main).
- [x] **Follow-up** (S4, L) — `docs/guide/configuration.md:109` bell-audio
  example gives only the macOS sound path. Found in the `fix/test-tooling`
  review. Done 2026-12-02 (docs, on main).
- [x] **Follow-up** (S4, L) — the Task 3 PTY helper inherits `$ENV`; an
  interactive `sh` would source it (`src/terminal/pty.rs`
  `spawn_test_shell`). Found in the `fix/test-tooling` review.
  Done in #120 (0c1fd93).
- [x] **Follow-up** (S4, L) — CI (`.github/workflows/ci.yml`) never runs
  `scripts/linux/run.sh`, so the X11 tests (no DISPLAY) and the xdg-open
  smoke are not run in CI. Found in the `fix/test-tooling` review.
  Done in #120 (0c1fd93) (xdg-open smoke only; the Python
  smokes, the other X11 tests and a full Xvfb run stay out; pending the
  PR CI run).
- [x] **Follow-up** (S4, L) — grid test
  `test_kitty_apc_and_sixel_stream_ingestion` asserts a 100 ms wall-clock
  bound and fails about 1 run in 8 on main ("128KB Sixel took too long:
  104 ms"). Found in the `fix/linux-input` verification. Not reproduced
  2026-12-01 (0 of 40 alone, 0 of 72 under 3x CPU load, 0 of 7 full
  suites); defensive fix with user approval on `fix/sixel-test-determinism`:
  the test now asserts that each string ends at its ST and text after it
  prints; speed stays checked by `+bench-stress` (release, `src/bench.rs`).
- [x] **Follow-up** (S4, M) — `tests/yo_shells.rs` fails 9 of 17 when run
  from the main checkout ("timeout waiting for integration startup and
  prompt", host prompt shown) but passes from a `/tmp` worktree, on main
  too; cause not investigated. Found in the `fix/linux-input` verification.
  Cause (2026-12-01): a stale test binary, not a code bug. A worktree
  built into the main checkout's `target/`; cargo kept that binary for
  the main checkout (same unit hash, sources older than the binary), and
  its `env!("CARGO_MANIFEST_DIR")` still named the deleted worktree, so
  bash and zsh sourced a missing `litty.bash` / integration script
  (strace: `openat(".../scratchpad/wt/src/shell/litty.bash") = ENOENT`).
  After `touch tests/yo_shells.rs`: 17 passed. Build a worktree with its
  own target dir, never `--target-dir` of the main checkout.

Closed 2026-12-01 (user decision): not treated as a bug, won't fix;
reopen on a real user report: ISSUE-014, host heap corruption in
`cargo test`.

## 3. Lifecycle, config, CLI — `fix/lifecycle-config`

- [x] **ISSUE-023** (S3, L) — strip a UTF-8 BOM before parsing the config. (#108, 93aaf01; branch d93d0a5)
- [x] **ISSUE-055** (S3, L, unconfirmed) — cap OSC 0/2 titles in the grid
  (`src/terminal/grid/perform.rs:392`). (#108, 93aaf01; branch a093aa6)
- [x] **ISSUE-017** (S3, L–M) — missing `SHELL` exits silently; fall back
  to the passwd shell or `/bin/sh` and report errors. (#108, 93aaf01; branch 296d9b3, cb70cb7, 80272cc)
- [x] **ISSUE-004 / REV-08** (S4, M) — `--version` / `--help`. Needs
  decision D1. (#108, 93aaf01; branch 02e658f, a0c0df8)
- [x] **ISSUE-046** (S4, M) — SIGTERM / SIGHUP leave the reuse-registry
  entry; handle the signals and clean up on exit. (#108, 93aaf01; branch 9e44dbc)
- [x] **ISSUE-047** (S4, M) — Linux never withdraws a notification on
  focus; send `CloseNotification` (both platforms keep the same API).
  Fixed as withdraw on quit, like macOS (see the issue note). (#108, 93aaf01; branch 34ff716, 96ce932, 4440a78, 617fb9f)
- [x] **Follow-up** (S4, L) — other `$SHELL` readers
  (`src/terminal/history.rs`, `src/app/ai_bridge.rs`) read the raw value, not
  the shell that runs; with an unusable `$SHELL` history import picks no
  shell file and the AI context names the bad path. Found in the
  `fix/lifecycle-config` plan.
  Fixed in #129 (e84e610): both read the shell the
  last pane started (`pty::running_shell`).
- [ ] **Follow-up** (S4, L) — `pty::running_shell` is process-wide and
  holds the last spawn's shell, not each pane's; a transient exec failure
  in one pane (e.g. `ETXTBSY` during an upgrade) makes the `yo` context of
  every pane name that pane's fallback. Store the shell per pane. Found in
  the `fix/shell-readers` review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — the `fix/shell-readers` regression test maps
  a shell to its history file by exact name, history import by
  `ends_with` (`src/terminal/history.rs`); a passwd shell such as
  `/bin/rzsh` fails the test on correct code. Found in the
  `fix/shell-readers` review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — `resolve_shell` (`src/terminal/pty.rs`)
  takes any executable passwd shell, including `/usr/sbin/nologin`, before
  `/bin/bash`; with an unusable `$SHELL` the pane then exits at once.
  Pre-existing, found in the `fix/shell-readers` review.
  Fixed in #140 (a6f48c0): `resolve_shell` skips
  account-lock shells (`nologin`, `false`), a locked `$SHELL` is reported
  and still consults passwd.
- [x] **Follow-up** (S4, L) — the warning for a locked `$SHELL` says
  `SHELL=/usr/sbin/nologin cannot be executed`, though `nologin` can be
  executed; say it locks the account. Found in the `fix/linux-p1` review.
  Fixed in #145 (83d084d): the warning
  reads `SHELL=<value> locks the account; starting <shell>`.
- [x] **Follow-up** (S4, L) — `running_shell()` (`src/terminal/pty.rs`)
  falls back to the raw `$SHELL` before the first pane starts, so an
  account-lock `$SHELL` is still named there (read only, never started).
  Pre-existing, found in the `fix/linux-p1` review.
  Fixed in #145 (83d084d):
  `running_shell()` skips an account-lock `$SHELL` before the first pane
  starts.
- [x] **Follow-up** (S4, L) — the `SHELL=<value> cannot be executed`
  warning prints the user's `$SHELL` to stderr without escaping control
  characters. Pre-existing, found in the `fix/linux-p1` review.
  Fixed in #145 (83d084d): control
  characters in the value are escaped (`\u{1b}`) in the warning.
- [x] **Follow-up** (S4, L) — unknown CLI options still start the terminal
  (`src/cli.rs`); report them instead. Found in the `fix/lifecycle-config`
  plan.
  Fixed in #125 (438b82e): `litty: unknown option '<arg>'` (control
  characters escaped) and exit 2, no window; an empty argument counts as
  unknown; macOS ignores `-psn_*` (user decision 2026-12-02).
- [x] **Follow-up** (S4, M) — `litty -e <cmd>` (used by xdg-terminal-exec,
  gio and other launchers for a `TerminalEmulator`) now exits 2 instead of
  opening a shell that ignored the command. Add `-e` as a feature: run the
  command in the first pane (user decision 2026-12-02: keep exit 2 until
  then; mention it in the release notes).
  Fixed in #141 (52eb3d8): `litty -e PROGRAM [ARGS...]`
  runs the argv directly in the first pane; not found exits 127, found but
  not executable by `execve` exits 126, `-e` alone exits 2.
- [x] **Follow-up** (S4, L) — macOS: an exiting `-e` program leaves the app
  in the Dock with no window; quit instead when the `-e` window was the
  last (macOS deferred). Found in the feat/exec-arg plan.
  Fixed 2026-12-22: an `-e` run exits with its last window; a normal run
  still stays in the Dock.
- [ ] **Follow-up** (S4, L) — `+reuse -e PROGRAM`: `ActivationAction`
  carries only a cwd; forwarding a program needs a message format change.
  Found in the feat/exec-arg plan.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — Litty exits 0 whatever the `-e` program's
  status; propagate it (`waitpid` status is discarded in the reaper).
  Found in the feat/exec-arg plan.
  Fixed in #147 (04e26ff): Litty exits with the
  program's code, 128+signal when killed, 0 when the user ended it.
- [x] **Follow-up** (S4, L) — `std::env::args()` in `main` panics on a
  non-UTF-8 argument (pre-existing); use `args_os` so `-e` can take any
  file name. A non-UTF-8 launch directory makes `-e` run in `$HOME`
  (`into_string().ok()`) and fail a relative name with 127. Found in the
  feat/exec-arg plan.
  Fixed in #147 (04e26ff): `args_os` and byte
  paths; non-UTF-8 arguments and launch directories work.
- [x] **Follow-up** (S4, L) — desktop entry `X-TerminalArg*` keys (title,
  directory, app id) for launchers that support them. Found in the
  feat/exec-arg plan.
  Partly done in #147 (04e26ff):
  X-TerminalArgExec=-e added; title/dir/app id need new CLI options →
  follow-up below.
- [x] **Follow-up** (S4, L) — when the launch directory is gone, `-e`
  runs its program in `$HOME` without a warning (the shell-pane fallback);
  for a one-shot command such as `litty -e make clean` that silently
  changes its target. Warn, or refuse with an error. Found in the
  feat/exec-arg review.
  Fixed in #147 (04e26ff): `-e` refuses with
  `the launch directory is gone` and exits 1, no window.
- [x] **Follow-up** (S4, L) — glibc `execvp` (xterm, foot) re-runs a file
  without `#!` through `/bin/sh`; `litty -e` exits 126 instead. Add the
  fallback if launcher parity needs it. Found in the feat/exec-arg review.
  Fixed in #147 (04e26ff): ENOEXEC is retried
  through `/bin/sh`; other failures still exit 126.
- [ ] **Follow-up** (S4, L) — `X-TerminalArgTitle/AppId/Dir/Hold` in the
  desktop entry need `--title`, `--app-id`, `--dir` and `--hold` CLI
  options first. Found in the feat/exec-followups review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — a launch directory removed between main's
  check and the spawn still falls back to `$HOME`. The window spans
  event-loop, window and GPU initialisation (tens of ms, not measured).
  Suggested fix: open the directory in `main` (`O_PATH` / `StrictSetup`)
  and `fchdir` to it in the child. Found in the feat/exec-followups
  review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — `std::env::vars()` in
  `spawn_prepared_command` panics on a non-UTF-8 inherited environment
  variable, for every pane (pre-existing). Found in the
  feat/exec-followups review.
  Fixed in #147 (04e26ff): env built from
  `vars_os`.
- [x] **Follow-up** (S4, L) — macOS: `run_exec` reads the -e exit code
  after the event loop returns, but a `terminate:` path may exit without
  returning (`src/platform/macos/app.rs:48-50`). Unverified; macOS
  deferred. Found in the feat/exec-followups review.
  Fixed 2026-12-22: confirmed (AppKit exits inside `terminate:`); a
  recorded non-zero status now ends the process in
  `applicationWillTerminate:`. Tested with `terminate:` in a child process;
  a real Dock Quit and logout were not driven.
- [ ] **Follow-up** (S4, L) — every `current_dir()` error is worded "the
  launch directory is gone", including EACCES from getcwd. Found in the
  feat/exec-followups review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — test gaps: `on_child_exit` records the
  code only after finding the pane (ordering untested);
  `exec_no_directory_message` error escaping untested; the failed
  `/bin/sh` retry reporting the original ENOEXEC untested;
  `tests/exec_arg.rs`'s non-UTF-8 cwd test duplicates `run_gui` and does
  not assert Litty's exit status; the deleted-directory fixture has no
  drop guard; the desktop-entry test lives in the X11 test module. Found
  in the feat/exec-followups review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — `+check-update`, `+update` (`src/update/mod.rs`)
  and the benchmark reports still print with `println!`/`print!` and panic
  on a closed pipe, like `+list-themes` did. Found in the
  `fix/cli-followups` sweep.
  Fixed in #126 (314e12a).
- [x] **Follow-up** (S4, M) — exits by SIGTERM/SIGHUP/SIGINT do not withdraw
  Linux notifications (D-Bus is not async-signal-safe). Found in the
  `fix/lifecycle-config` review.
  Closed 2026-12-02 (user decision): won't fix. Matches the ISSUE-047
  decision (withdraw on a clean quit only); GNOME closes them itself when
  Litty exits.
- [x] **Follow-up** (S4, L) — `+list-themes` prints with `println!`
  (`src/main.rs`) and panics on a closed pipe
  (`litty +list-themes | head -1`); use `cli::print_text`. Pre-existing,
  found in the `fix/lifecycle-config` review.
  Fixed in #125 (438b82e).
- [x] **Follow-up** (S4, M) — shell spawns now wait for the exec status
  on the calling (UI) thread, up to 2 s (`src/terminal/pty.rs`
  `wait_exec`); a shell on a hung filesystem delays a new window or tab.
  On macOS `pipe()` is not atomically close-on-exec, so a concurrent
  helper fork can hold the write end and cause that delay. Found in the
  `fix/lifecycle-config` review.
  Closed 2026-12-02 (user decision): accepted trade-off, won't fix. The
  wait only delays a shell whose `execve` blocks (hung NFS/FUSE mount),
  keeps that shell on timeout, and is what lets an unusable `$SHELL` fall
  back (ISSUE-017). The macOS part moves to its own item below.
- [x] **Follow-up** (S4, L, macOS) — the exec-status `pipe()` in
  `src/terminal/pty.rs` is not atomically close-on-exec on macOS, so a
  concurrent helper fork can hold its write end and make a spawn wait
  the full 2 s. Split from the `wait_exec` item above.
  Fixed 2026-12-22: reproduced (1 full 2 s wait in 12,081 spawns against
  concurrent spawns); the parent also watches the child with kqueue
  (`NOTE_EXEC`/`NOTE_EXIT`).
- [x] **Follow-up** (S4, L) — the `ShellScript` test fixture in
  `src/terminal/pty.rs` writes to `/tmp`; on a `noexec` `/tmp` the
  exec-fallback tests fail on their precondition. Use
  `CARGO_TARGET_TMPDIR`. Found in the `fix/lifecycle-config` review.
  Done in #120 (0c1fd93).
- [x] **Follow-up** (S4, L) — `hung_helper.sh` in `src/security_poc.rs`
  (`poc_cwe400_hung_paste_helpers_are_killed_and_bounded`) execs from the
  temp dir, so it fails on a `noexec` `/tmp`. Found in the
  `fix/test-tooling-followups` review.
  Fixed in #131 (356742c): the script lives
  next to the test binary (`exec_fixture_path`).
- [x] **Follow-up** (S4, L) — `linux_xdg_open_dispatch_smoke`
  (`src/platform/process.rs`) writes its `$BROWSER` stub into the temp dir,
  so `xdg-open` cannot run it on a `noexec` `/tmp` and the smoke fails.
  Move it next to the test binary like the other exec fixtures; reproduce
  in the container (the smoke opens real apps on a desktop). Noted in
  `docs/plans/2026-12-02-test-tooling-followups.md` but never added here;
  found in the `fix/hung-helper-noexec` review.
  Fixed in #145 (83d084d): the stub
  lives next to the test binary.
- [ ] **Follow-up** (S4, L) — `linux_xdg_open_dispatch_smoke` fails on a
  live GNOME session: `xdg-open` takes the gio path and ignores
  `$BROWSER` unless the desktop variables are unset; consider unsetting
  them in the test. Found in the `fix/linux-dialog-shell-polish` review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — the login-shell tests in
  `src/terminal/pty.rs` (`shell_exec_fallback`, the `Pty::spawn_in` tests)
  still read a host `$ENV`. Found in the `fix/test-tooling-followups`
  review.
  Fixed in #133 (ca08d2b): these tests start
  a login `/bin/sh` with `ENV=""` and `HOME` set to a path that does not
  exist (a login `/bin/sh` also runs `$HOME/.profile`), instead of the
  host's `$SHELL`; `shell_spawn_closes_inherited_fds` now also checks the
  shell is still running.
- [x] **Follow-up** (S4, L) — three other hidden-window helpers and the
  RandR skip in the `src/platform/linux/native/x11.rs` tests still skip
  silently under `LITTY_REQUIRE_X11`; none is in the CI Xvfb step today.
  Found in the `fix/test-tooling-followups` review.
  Fixed in #134 (c96e81d): the three tests open
  their window through `hidden_test_window`, the RandR skip goes through
  `x11_skip`, and all four run in the CI Xvfb step. So does
  `loads_all_symbols_when_libx11_is_installed`, whose "libX11 not
  installed" skip now goes through `x11_skip` too (found in review).
  Left as is: the `rig()` skip in `render/backend/linux_gpu/surface.rs`
  also needs a GPU that presents to Xvfb, and GPU tests still skip in CI
  by design.
- [x] **Follow-up** (S4, L) — polish from the `fix/lifecycle-config`
  review: `wait_for_replies` busy-spins for < 1 ms (`as_millis`
  truncation, `notify_bus.rs`); stale doc comment on
  `Bus::withdraw_shown`; the quit-time `dbus_connection_flush` is
  unbounded; `exit_signals.rs` "retry" comment is wrong (the install error
  is cached); a signal in the slot CAS window leaves one tombstone (pruned
  on next start); `is_executable_file` runs twice on `$SHELL` and the
  `needs_passwd` rule is untested; the Shell section of
  `docs/guide/updates-and-cli.md` omits the passwd and `/bin/sh` fallback
  when the default shell is missing; the `+bench-pty-throughput` help
  line is misaligned; no macOS test of `register_signal_cleanup` wiring.
  Fixed in #135 (497dd00): sub-millisecond waits
  round up to 1 ms (`read_write_millis`), so `wait_for_replies` no
  longer spins; the `Bus::withdraw_shown` and `exit_signals.rs` comments
  are corrected; a test covers the `needs_passwd` rule; the Shell
  section documents the passwd and `/bin/sh` fallback for an unset
  `$SHELL`. The help line was already fixed in #119 (54d31d7): the
  description wraps to its own aligned line.
  Closed 2026-12-02 (user decision), won't fix: the unbounded quit-time
  flush (the plan accepted "flushed once, no reply awaited"; bounding it
  needs a non-blocking write loop); the tombstone left by a signal in
  the slot CAS window (a few instructions, only on re-registration,
  pruned on next start like a crash's); the second `is_executable_file`
  on `$SHELL` (one extra stat and access per pane, off the hot path).
  The macOS part moves to its own item below.
- [x] **Follow-up** (S4, L, macOS) — no macOS test of the
  `register_signal_cleanup` wiring. Split from the
  `fix/lifecycle-config` polish item above; macOS deferred.
  Done 2026-12-22: a child process starts the service and raises SIGTERM;
  the test fails without the registration.
- [x] **Follow-up** (S4, L) — the clipboard helper waits in
  `src/platform/clipboard.rs` (write, exit and read loops) truncate the
  time left with `as_millis`, so under 1 ms before the deadline they
  `poll` with 0 ms and spin until it; round up like `read_write_millis`
  in `notify_bus.rs`. Found in the `fix/lifecycle-polish` review.
  Fixed in #145 (83d084d): the helper
  waits round the time left up to whole milliseconds.

## 4. Update and AI — `fix/update-ai-errors`

- [x] **ISSUE-045** (S4, L) — AI transport error shows Rust `Debug`
  formatting (`curl exit Some(7)`). (#109, e3e05db)
- [x] **ISSUE-052** (S4, L) — `+update` from a cached download still says
  "Downloading". (#109, e3e05db)
- [x] **ISSUE-044** (S3, L–M) — `yo` retries a refused connection for
  4 minutes; do not retry non-transient curl errors. (#109, e3e05db)
- [x] **ISSUE-018** (S4, M) — `+update` on a package install downloads,
  then fails; detect a package-managed binary before downloading.
  (#109, e3e05db)
- [x] **Follow-up** (S4, L) — `auto-update = check` notification and
  `litty +check-update` could carry the same package-manager hint as
  `auto-update = download`.
  Parked until a user reports it (user decision 2026-12-03).
  Fixed 2026-12-22: both texts give the advice that works for this install.
- [x] **Follow-up** (S4, L) — the macOS Check for Updates dialog does not
  warn before offering Update Now when the install folder is not
  writable (the install itself now refuses before downloading).
  Fixed 2026-12-22: the dialog says why this copy cannot update itself and
  offers only View Release and Cancel.
- [x] **Follow-up** (S4, M) — a root-run `litty +update` on a package
  install is not detected as package-managed (root can write `/usr/bin`)
  and would overwrite the package's file.
  Fixed in #124 (e0474f2): a binary under `/usr`
  outside `/usr/local` is refused even when writable (user decision
  2026-12-02: by path, no dpkg/rpm query).
- [x] **Follow-up** (S4, M, macOS) — user-writable package installs (for
  example a Homebrew Cellar) pass the write check and are still replaced
  in place.
  Not reproducible on Linux (2026-12-02): Litty ships only `.deb`/`.rpm`
  (under `/usr`, refused since #124) and the tarball, and no Linuxbrew,
  Nix, Flatpak or Snap package. Deferred with the macOS work (user
  decision 2026-12-02).
  Fixed 2026-12-22: refused by path after resolving links (`Cellar`,
  `Caskroom`, `/nix/store`, MacPorts). A Homebrew cask in `/Applications`
  cannot be told apart and still updates itself.

## 5. Search, links, text, render — `fix/search-links-render`

- [x] **ISSUE-038** (S3, L) — history popup drops Space
  (`handle_history_search_key`, `src/app/search_ui.rs:14`).
  (#110, 85b612d; branch 77a5d64)
- [x] **ISSUE-034** (S4, L) — kitty delete with an unknown selector.
  Needs decision D6. Closed, not a bug: matches the kitty spec (D6).
- [x] **ISSUE-042** (S4, L) — scanlines example shader makes the window
  translucent. Needs decision D7. (#110, 85b612d; branch 24ef0ec)
- [x] **ISSUE-041** (S4, L–M) — plain-text links recognise only http(s);
  match the schemes OSC 8 accepts. (#110, 85b612d; branch 6df7e4c)
- [x] **ISSUE-037** (S4, L–M) — bash title shows only the cwd
  (`src/shell/litty.bash`); add the running command like zsh.
  (#110, 85b612d; branch ca113f9, 9d558ad)
- [x] **ISSUE-039** (S3, M) — find box does not refresh while output
  streams; refresh on grid change, not only on keys.
  (#110, 85b612d; branch 19fb3ab, 1a89ef0)
- [x] **ISSUE-040** (S4, M) — Ctrl+Click on a soft-wrapped path opens a
  prefix; join wrapped rows when extracting the path.
  (#110, 85b612d; branch 110791e)
- [x] **ISSUE-032** (S3, M) — `window-width` / `window-height` give 2 rows
  fewer on Linux (`src/app/window.rs:71` sizing vs decorations/padding).
  (#110, 85b612d; branch e8d9dac)
- [x] **ISSUE-036** (S4, M) — Unicode-placeholder images show 1 px seams
  between rows on Wayland (fractional scale). Closed 2026-12-02 (user
  decision): not reproduced on headless sway 1.11 at scales 1 to 2, on
  lavapipe and on the GPU (evidence in the issue note); reopen on a real
  user report. GNOME Shell, where it was seen, was not retried.
- [ ] **ISSUE-033** (S4, H) — Devanagari and some combining marks are not
  shaped (complex script shaping). Moved to its own ADR (shaping engine).
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, M) — multi-row hover underline: hover underlines
  only the hovered row of a wrapped link.
  Kept open (user decision 2026-12-02): cosmetic, the click already
  opens the whole link; a fix turns `Hyperlink` (one row) into a
  multi-row span across grid links, selection, the pointer cache and the
  renderer.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S3, M) — SSD window size (ISSUE-032): on compositors
  that force a frame on a client-sized window (sway floating with
  `border normal`) a new window opened 2 rows taller than configured,
  because the platform layer had no resize call. Fixed with a platform
  `request_inner_size` (Wayland; X11 and macOS explicit no-ops) and a
  correction when the compositor frames the window (branch
  fix/ssd-window-size, 862c614). e2e on sway 1.11 headless, floating,
  `border normal`, `stty size`: 7164c89 `32 100`, 862c614 exactly one
  line `30 100`. A KDE virtual KWin session does not reproduce the bug
  (`30 100` before the fix; likely because KWin keeps the client-side
  frame Litty asks for, not verified). X11 on the dev host (Xwayland)
  shows `30 94` both before and after the fix: unrelated, not
  investigated. Not covered: GNOME Wayland (CSD, unchanged by
  construction), macOS compile, `wayland_smoke.py` (weston) and
  `wayland_sway_smoke.py` (wtype/wlrctl missing), not run. User
  decisions 2026-11-30 and 2026-12-01 (Wayland only; once at creation):
  plan docs/plans/2026-12-01-ssd-window-size.md.
- [ ] **Follow-up** (S4, M) — SSD frame hand-back: a window corrected at
  creation is not resized when the compositor later hands the frame back
  (`ServerDecorations(false)`, `src/app/csd.rs` `set_server_decorations`):
  Litty's title band then costs 2 rows. Excluded by the 2026-12-01
  decision; reopen on a user report.
  Seen on headless sway, floating (2026-12-02, during the late-scale
  repro): decoration mode server, then client, so `30 100` became
  `28 100`. Still excluded; recorded as evidence only.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S3, M) — X11 column shortfall: on the dev host's X11
  (Xwayland, GNOME session) `window-width = 100`, `window-height = 30`
  gives `stty size` `30 94`, before and after fix/ssd-window-size; cause
  unknown, not investigated. ISSUE-032 measured `30 100` on headless
  GNOME X11.
  Root cause: the window size was computed from the cell measured at
  the point size, while the renderer measures at round(pt × scale) px;
  at scale 2 the cell is 17 px, not 16, so 1600 / 17 = 94 columns.
  Fixed in #121 (38c0910) (plan
  `docs/plans/2026-12-02-x11-hidpi-columns.md`): the size is recomputed
  from the renderer's grid after creation (logical size rounded up);
  X11 `request_inner_size` resizes the still-unmapped window and
  re-centres it. E2E 2026-12-02 on the dev host: X11 :0 (GNOME
  Xwayland, scale 2) `30 94` → `30 100`, window 1716x1072 centred at
  (678, 328) on 3072x1728; X11 :9 (scale 1) `30 100` unchanged; Wayland
  GNOME scale 2 `30 90` → `30 100`.
- [x] **Follow-up** (S4, M) — Wayland when the fractional scale arrives
  only after creation (`scale_factor()` 1.0 at creation): re-apply the
  config size on the first scale change; not reproduced on GNOME (scale
  known at creation there).
  Reproduced on headless sway, floating (2026-12-02): `window-width =
  100` gave 94 columns at scale 2 and 92 at 1.5, as sway reports the
  scale after creation. Fixed in #137 (b0f723b): a config-sized window
  keeps its size in cells across scale changes until something else
  resizes it, and a floating window's configure only suggests a size
  (xdg-shell: it binds when maximized, fullscreen, tiled or resizing),
  so the request wins; 100 columns at scales 1, 2 and 1.5, tiled sway
  and GNOME unchanged.
- [x] **Follow-up** (S4, L) — Wayland startup sends a SIGWINCH with an
  unchanged size (`stty size` printed twice, `30 100`, on GNOME Wayland
  scale 2; also on main `30 90` twice); harmless, found during the e2e
  of fix/x11-hidpi-columns.
  Closed 2026-12-02 (user decision): harmless, won't fix.
- [x] **Follow-up** (S4, M) — X11 after a runtime DPI change
  (`Xft.dpi`): `update_scale` keeps the logical size, so the column
  count may drift from the renderer's cell; not checked.
  Reproduced on Xvfb (2026-12-02): `Xft.dpi` 96 → 192 at runtime took a
  100-column window to 94. Fixed in #137 (b0f723b) by the same rule
  (the cached size now follows the X11 resize at once): 100 columns
  after the change.
- [ ] **Follow-up** (S4, L, unconfirmed) — X11 `Xft.dpi` change: the
  backend resizes to keep the logical size, then the app asks for the
  size in cells in the same pass; a late `ConfigureNotify` for the first
  resize may report it after the second, so the grid could reflow
  100 → 94 → 100 and the shell get two SIGWINCHes. Not seen on Xvfb.
  Found in the `fix/wayland-late-scale-size` review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — macOS pass for fix/x11-hidpi-columns:
  compile and clippy on a Mac; Retina has the same rounding,
  `request_inner_size` is a no-op there, so config-sized windows may
  still be short of columns. Same for fix/wayland-late-scale-size: a
  scale change keeps the size in cells only on Linux; on a Mac an
  untouched window moved to another backing scale keeps its logical
  size.
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean. The short-columns case did occur
  (100x30 gave 105 columns in another size) and was fixed in #160. Moving
  a window to a display with another scale was not tested.
- [ ] **Follow-up** (S4, L) — X11 pre-map resize and re-centre checked
  only under GNOME Xwayland and Xvfb; reparenting/tiling WMs (xfwm,
  KWin X11, i3) not checked.
  Kept open (user decision 2026-12-02): check with those WMs installed
  or on a user report.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — the test
  `an_unmapped_window_without_a_position_is_recentred_for_the_requested_size`
  queries the pointer twice; on a multi-monitor desktop DISPLAY a
  pointer move between the queries could fail it (CI Xvfb unaffected).
  Closed 2026-12-03, not reproducible here: the monitor comes from RandR
  CRTCs, and Xvfb has one CRTC even with two Xinerama screens; Xwayland
  does not track the pointer away from X surfaces, and no Xorg dummy
  driver is installed. Reopen if it fails on a multi-monitor host.
- [x] **Follow-up** (S4, S) — Wayland logical size rounding: the
  `LogicalSize` → `(u32, u32)` conversion (`.max(100.0).round()`) is
  copied in `WaylandWindow::create` and `request_inner_size`
  (`src/platform/linux/native/wayland.rs`); a shared helper keeps the
  initial size and a request from drifting apart. Review finding on
  fix/ssd-window-size, user decision 2026-12-01.
  Fixed in #138 (c0c962f): both use
  `surface_size` (minimum side `MIN_SURFACE_SIDE`), with a unit test.
- [ ] **Follow-up** (S4, L) — bash-preexec title: interplay with
  bash-preexec users.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — nushell title check (`src/shell/litty.nu`).
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — short plain-text links such as `ftp://a`
  (7 characters or fewer) are not detected.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, M) — wide (CJK) characters that wrap with
  padding split a path across rows.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — `+bench-pty-throughput` cannot open the find
  box, so live-find cost is measured manually only. Done: `--find QUERY`.
- [x] **Follow-up** (S4, L) — `--find` reports the raw query while the find
  box keeps only its first line without control characters
  (`SearchBar::append_str`), so a multi-line query is mislabeled.
  Fixed in #125 (438b82e): the bench uses and reports the query the
  box keeps.
- [x] **Follow-up** (S4, L) — `--find` with an invalid regex (e.g. `(`) runs
  with no live find but still names the query in the report.
  Fixed in #125 (438b82e): refused before anything runs.
- [x] **Follow-up** (S4, L) — `+bench-pty-throughput --find err 8` ignores
  `8` (the size is read only right after the command) and `--find --find`
  takes `--find` as the query.
  Fixed in #125 (438b82e): size and `--find QUERY` in any order; a
  `--find` followed by `--find` sets no query.
- [x] **Follow-up** (S4, M) — Wayland IME preedit is drawn at the shell
  cursor, not in the find box.
  Fixed in #150 (fd1b487): the preedit is drawn at
  the open find or history bar's query caret and the candidate window
  follows it (shared `Ime::Preedit` path). Verified on X11 under Xvfb
  with ibus + Unikey: the preedit `tiêng` is drawn in the find box and in
  the history query, in the light bar colour, and nothing reaches the
  shell; the first run showed the bar placeholder under the preedit,
  fixed by 2a489af (placeholder hidden while composing, re-run PASS).
  Unikey drew no candidate window, so the candidate position is
  unverified; Wayland was not run; macOS `set_ime_cursor_area` is a
  no-op, see the macOS follow-up below.
- [ ] **Follow-up** (S4, L) — the activation socket fails with "invalid
  input parameter" when `XDG_RUNTIME_DIR` is a long path; investigate
  whether it is a path-length limit.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — bash 3.2 (macOS DEBUG-trap) title path not
  verified at runtime (ISSUE-037).
  Verified 2026-12-22 on `/bin/bash` 3.2.57: `command_title_bash` passes and
  fails with that path disabled. The test takes `bash` from `PATH`, so a
  newer Homebrew bash first in `PATH` would replace this coverage.
- [ ] **Follow-up** (S4, M) — bash < 4.4: the DEBUG trap also fires for
  Litty's own key hooks (`bind -x` Enter on 4.0–4.3, the AI repaint chord
  on all < 4.4) and disarms early, so `133;C` comes too soon and on
  4.0–4.3 the running command is never titled (pre-existing; fix: skip
  `_litty_*` commands in `_litty_debug`).
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, M) — find keeps the oldest 10,000 matches
  (`MAX_MATCHES`), so a long live stream stops counting and highlighting
  new output; keep the newest when the cap is hit (pre-existing).
  Fixed in #150 (fd1b487): find keeps the newest
  10,000 matches when the cap is hit.
- [ ] **Follow-up** (S4, L) — zsh titles an ignorespace command with its
  leading space.
  Parked until a user reports it (user decision 2026-12-03).

## 6. Linux input and IME — `fix/linux-input`

- [x] **ISSUE-029** (S4, L) — modified F1 encoding. Decided D5: xterm `CSI 1;nP`.
  (#112, 2b7f1b9; branch 3ba6f68)
- [x] **ISSUE-027** (S4, L–M) — `keybind = ctrl++=…` parses but never
  matches; match it or report a config error. (#112, 2b7f1b9; branch ff709c9)
- [x] **ISSUE-031** (S3, M, rest) — X11 Shift+Click does not extend a
  selection; Ctrl+Shift+Up not re-tested (Shift snap already fixed).
  Not reproduced on main 2026-12-01 (no window manager; see issue note).
- [x] **ISSUE-054** (S3, M, unconfirmed) — AltGr (maybe Caps Lock, Hyper)
  clears the selection and scrolls to the bottom; same cause as ISSUE-030.
  (#112, 2b7f1b9; branch cf1ac04, 4275c91, df92053)
- [x] **ISSUE-053** (S3, M, unconfirmed) — Wayland without a keymap:
  F-keys and modifiers unnamed; name them like the X11 fix.
  (#112, 2b7f1b9; branch e4be7d2)
- [x] **ISSUE-049** (S3, M–H) — with an IME active, find box and history
  popup input goes to the shell; route preedit/commit to the open popup.
  Not reproduced on main 2026-12-01 (Wayland and X11; see issue note).
- [x] **ISSUE-050** (S2, H, unconfirmed) — keys stop after the XIM server
  is killed; reproduce needs a user decision (it rewrites dconf input
  sources). Not reproduced 2026-12-01, closed (see issue note).
- [x] **Follow-up** (S4, M) — macOS pass for `fix/linux-input` (Linux-only
  work for now): `cargo check --target aarch64-apple-darwin` with the new
  `NamedKey::AltGraph`; the shared `encode` change sends modified F1/F2/F4
  as `CSI 1;nP/Q/S` on macOS too; `cmd++` matching on Cmd+Shift+= is
  untested there.
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; modified F1/F2/F4 and `Cmd++` checked
  by hand.
- [ ] **Follow-up** (S4, L) — Kitty keyboard protocol: AltGr (`AltGraph`)
  has no functional code yet (Kitty uses 57453 for ISO_Level3_Shift).
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — `Mode_switch` and `ISO_Level5_Shift` are still
  unnamed keysyms, so pressed alone they are not modifier presses.
  Parked until a user reports it (user decision 2026-12-03).

## 7. Windows, tabs, dialogs — `fix/linux-windows-dialogs`

- [x] **REV-09** (S4, L, unconfirmed) — multi-line paste dialog overstates
  the line count (one line plus newline). Fixed in #113 (ff353c3; branch
  2d8e715); e2e 2026-12-02 on headless sway (see the issue note).
- [x] **REV-02** (S3, M) — Linux without zenity: multi-line paste is always
  cancelled; need a fallback. Decided 2026-12-01: zenity is a Recommends of
  the packages (#113, ff353c3; branch e7803d8). Fixed in
  #122 (f800a72): the cancel now shows a one-time
  notice, and `paste-confirm = false` pastes without asking; e2e 2026-12-02
  on X11/Xvfb (see the issue note).
- [x] `test-package-rpm.sh` not run yet (no rpmbuild on the Linux host).
  Done: the release workflow runs it in its Fedora job, which passed for v0.16.2.
- [x] **Follow-up** (S4, L) — macOS pass for `fix/paste-confirm-fallback`:
  compile, clippy, and check that `paste-confirm = false` skips the NSAlert
  (macOS not built on the Linux host).
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; `paste-confirm` checked by hand with
  both values.
- [x] **Follow-up** (S4, L) — Linux `confirm_close` closes without asking
  when zenity is missing (no notice).
  Fixed in #140 (a6f48c0): `confirm_close` goes through
  `platform::confirm_if_available` and shows a one-time notice (through
  `notice_once`) when no dialog can be shown.
- [x] **Follow-up** (S4, L) — a zenity that runs but fails (for example no
  display) cancels the multi-line paste without the notice.
  Fixed in #140 (a6f48c0): a zenity that cannot show a
  dialog (exit 1 with GTK's 'open display' error, another non-zero exit
  code, or a missing binary) counts as unavailable and shows the notice; a
  plain exit 1 is Cancel and a kill counts as Cancel.
- [x] **Follow-up** (S4, M) — an IME commit is written to the PTY raw
  (`src/app/ime.rs:33`): no multi-line paste confirmation and no ESC
  stripping, so an IME clipboard addon (e.g. Fcitx5) bypasses both. Found in
  the `fix/paste-confirm-fallback` review; pre-existing.
  Fixed in #123 (4b2bef7; branch 2947c90): a
  commit with LF, CR, ESC or a C1 control takes the paste path (user
  decision 2026-12-02). Confirmed and verified with the Fcitx5 5.1.19
  clipboard addon over XIM on Xvfb; Wayland text-input-v3 unit-tested only.
- [x] **Follow-up** (S4, L) — `paste_payload` (`src/paste.rs`) strips only
  ESC and U+009B; other C1 controls (U+009D OSC, U+0090 DCS) still reach
  the PTY on every paste path (pre-existing). Found in the
  `fix/ime-commit-paste` review.
  Fixed in #140 (a6f48c0): `paste_payload` strips every
  C1 control (U+0080 to U+009F) along with ESC.
- [x] **Follow-up** (S4, L) — a multi-line IME commit into the history
  bar keeps `\n` (`append_char` does not filter controls), and the search
  bar joins its lines while a clipboard paste keeps only the first line.
  Found in the `fix/ime-commit-paste` review; pre-existing.
  Fixed in #145 (83d084d): an IME
  commit into a bar becomes one clean line.
- [x] **Follow-up** (S4, L) — `A::Paste` (`src/app/actions.rs:171`)
  duplicates `paste_text`; a change to one can miss the other. Found in
  the `fix/ime-commit-paste` review.
  Fixed in #145 (83d084d): `A::Paste`
  goes through `paste_text`.
- [x] **Follow-up** (S4, L) — a clipboard paste while the history bar is
  open does nothing on Linux: `Ctrl+Shift+V` is swallowed by
  `handle_history_search_key` (`src/app/search_ui.rs`), while on macOS
  `A::Paste` reaches the pane. Found in the
  `fix/linux-dialog-shell-polish` review.
  Fixed in #150 (fd1b487): a clipboard paste
  (`Cmd+V` / `Ctrl+Shift+V` / `Super+V` / `Shift+Insert`) fills the history query.
- [x] **Follow-up** (S4, L, unconfirmed) — X11 backend with a reachable
  Wayland socket (`wayland-0` in `XDG_RUNTIME_DIR`, no `WAYLAND_DISPLAY`):
  the `wl-paste` fallback ran past the 450 ms paste deadline
  (`src/platform/clipboard.rs` `read_clipboard_with`), so `xclip` was never
  tried and the paste did nothing. Seen only in the `fix/paste-dialog-text`
  X11 test setup (Xvfb plus the host's GNOME session socket); check a real
  desktop session first.
  Not reproduced 2026-12-03 (GNOME Shell 50.1, wl-clipboard 2.2.1):
  `wl-paste -n` returns in 20–40 ms on the desktop and under Xvfb. In the
  Xvfb setup it reads the host's Wayland clipboard instead of the X11 one
  (first helper wins, even with empty output), so `xclip` is not tried;
  on a real session XWayland keeps both clipboards in sync. Not a bug
  (user decision 2026-12-03): only a separate X server shows it.
- [x] **ISSUE-025** (S3, M) — dropping a tab on another window's tab strip
  makes a new window instead of moving it there. X11 window position was
  cached at creation. (#113, ff353c3; branch bd21a1f)
- [x] **ISSUE-024** (S3, M–H) — tab tear-off unreliable on X11
  (straight-down drags never tear out). (#113, ff353c3; branch d088461)
- [x] **ISSUE-048** (S3, H) — a confirm dialog freezes every window
  (`zenity … .status()` on the main thread); make dialogs async.
  Closed 2026-12-01 (user decision): not treated as a bug, won't fix.
- [x] **REV-01** (S3, H) — file drag-and-drop only on Wayland; X11 needs
  XDND. Closed 2026-12-01 (user decision): not treated as a bug, won't
  fix.
- [x] **Follow-up** (S4, L) — CI runs `cargo test` without `DISPLAY`, so
  the ISSUE-025 test `root_position_follows_a_move_the_app_did_not_make`
  skips there; add it to the `LITTY_REQUIRE_X11` Xvfb step. Found in the
  `fix/linux-windows-dialogs` review.
  Done in #120 (0c1fd93).
- [ ] **Follow-up** (S4, L, unconfirmed) — under a reparenting window
  manager with server decorations, X11 `outer_position` is the client
  corner while `set_outer_position` places the frame, so cascaded new
  windows may also shift by the decoration size.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — the ISSUE-025 X11 test moves a
  managed window; under a window manager the move may land after
  `XTranslateCoordinates` (use override-redirect or poll). Confirmed
  2026-12-01 under GNOME Xwayland (fails 3 of 3; Mutter applies the move
  about 0.1 ms after the query); the test window is now override-redirect
  (#114, f0c3925).
- [x] **Follow-up** (S4, L) — `docs/development/building.md` does not name
  zenity as a runtime need of source builds. Done 2026-12-02 (docs, on
  main).
- [x] **Follow-up** (S4, L) — zenity `--text` is Pango markup
  (`src/platform/linux/dialog.rs`): a paste preview with `<` or `&` shows
  garbled or empty; pass `--no-markup` or escape it (pre-existing).
  Confirmed 2026-12-02 on sway (zenity 4.2.1 showed its default text);
  question and info dialogs pass `--no-markup` (#118,
  9a5c608).
- [x] **Follow-up** (S4, L) — `paste_preview` splits only on LF/CRLF; a
  lone-CR paste previews as one line (pre-existing). Fixed in
  #118 (9a5c608); reachable only through the xclip/xsel
  fallback, since the Wayland clipboard turns CR into LF.
- [ ] **Follow-up** (S4, L, unconfirmed) — `notify-send` bodies come from
  terminal text (`src/platform/process.rs` `show_notification`); many
  notification servers read a subset of markup there, so `<` or `&` may
  render oddly. Found in the `fix/paste-dialog-text` review.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L) — `confirm_close` (`src/app/tabs.rs:123`)
  runs zenity itself instead of `platform::confirm`, so it skips
  `--no-markup`; harmless while its text is static. Found in the
  `fix/paste-dialog-text` review.
  Fixed in #140 (a6f48c0): closed by `confirm_close`
  routing through `platform::confirm_if_available` (`--no-markup`); the
  unused `platform::confirm` export and Linux `confirm` were removed.
- [x] **Follow-up** (S4, L, macOS) — macOS pass for fix/linux-p1: compile
  and clippy `confirm_close` through `confirm_if_available` and the
  removal of the `platform::confirm` export (macOS not built on the Linux
  host).
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean.
- [x] **Follow-up** (S4, L, macOS) — macOS `confirm`
  (`src/platform/macos/dialog.rs`) is only used by
  `confirm_if_available`; make it private.
  Done 2026-12-22.
- [x] **Follow-up** (S4, L) — zenity reads `ZENITY_*`/`DIALOG_*`
  environment variables that change its exit codes (e.g.
  `DIALOG_CANCEL=255`); inherited by the dialog, a Cancel then reads as
  "no dialog" and a close goes ahead. Remove them from the dialog's
  environment in `run_choice` (`src/platform/linux/dialog.rs`). Found in
  the `fix/linux-p1` review.
  Fixed in #145 (83d084d): the dialog
  runs without the inherited `ZENITY_*`/`DIALOG_*` variables.
- [x] **Follow-up** (S4, L) — `alert_choice` (update dialog) resolves a
  zenity that cannot show its dialog to the last button without telling
  the user. Pre-existing, found in the `fix/linux-p1` review.
  Fixed in #145 (83d084d): a zenity
  that cannot show the update prompt is reported on stderr and by a
  desktop notification each time; other alerts notify once per title.
- [ ] **Follow-up** (S4, L) — the update prompt's no-dialog notification
  repeats the question ("Would you like to download and install…") and
  resolves to Cancel without saying so; add "No action was taken" and how
  to update (`litty +update`). Found in the `fix/linux-dialog-shell-polish`
  review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — `docs/guide/installation.md` (lines 29-30,
  77-80) describes the no-zenity behavior only for paste and close; add
  that other alerts go to stderr and a desktop notification. Found in the
  `fix/linux-dialog-shell-polish` review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L, unconfirmed) — Linux `alert` now waits with
  `.output()` (EOF on zenity's stdout/stderr) instead of `.status()`; a
  GTK/D-Bus helper that inherits the pipe and outlives zenity would block
  the event loop after OK. Check with `strace -f` on a session without a
  bus; if real, read only until zenity exits. Found in the
  `fix/linux-dialog-shell-polish` review.
  Not reproduced (2026-12-03, this host): under Xvfb, `strace -f -e
  trace=execve,clone,clone3,exit_group zenity --info --text hi --timeout=2
  2>&1 | cat` (`env -i` with and without `DBUS_SESSION_BUS_ADDRESS`)
  reached EOF on the pipe 2.3 s after start with a session bus and 2.9 s
  without one, no child outliving zenity (GLib's dbus-launch autolaunch
  fails: dbus-x11 not installed). No session bus + dbus-x11 is untested.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — no-dialog stderr lines keep the body's
  newlines, so a multi-line alert (curl error, release tag) prints extra
  lines that can look like separate `litty:` lines; indent continuation
  lines. Found in the `fix/linux-dialog-shell-polish` review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — the `$SHELL` warning picks the lock wording
  by basename, so a missing `SHELL=/home/u/bin/false` says "locks the
  account" instead of "cannot be executed" (wording only; `resolve_shell`
  classifies the same way). Found in the `fix/linux-dialog-shell-polish`
  review.
  Parked until a user reports it (user decision 2026-12-03).
- [ ] **Follow-up** (S4, L) — test gaps left by
  `fix/linux-dialog-shell-polish`: `report_no_dialog`'s stderr and
  notification plumbing, `running_shell()` calling `shell_from_env`, the
  `A::Paste` arm and the IME routing in `src/app/ime.rs` have no test of
  their own (their helpers do); the xdg-open smoke's `$BROWSER` now lives
  under `target/`, which `xdg-open` splits on spaces and `:`.
  Parked until a user reports it (user decision 2026-12-03).
- [x] **Follow-up** (S4, L, macOS) — macOS pass for
  `fix/linux-ux-polish`: compile and clippy; `Cmd+V` into the history
  query untested; `set_ime_cursor_area` is a no-op on macOS
  (`src/platform/macos/native/window.rs:586`), so the candidate window does
  not follow the bars.
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; `Cmd+V` into the history query checked
  by hand. The IME candidate window not following the bars remains a
  limitation.
- [x] **Follow-up** (S4, L) — the find box swallows `Shift+Insert`
  (`src/app/search_ui.rs` `handle_search_key`); the history bar pastes it.
  Status: done on `fix/linux-bar-followups` (843ad20, 036c8fb).
- [x] **Follow-up** (S4, L) — a user `keybind` mapping another chord to
  `paste` is swallowed while the history bar is open.
  Status: done on `fix/linux-bar-followups` (7e68a88, 036c8fb).
- [x] **Follow-up** (S4, L) — find's full scan scales with a large
  configured `scrollback-limit` (dense `.` takes about 130 ms at 100 MB,
  inferred, not measured end to end); live refresh pacing ignores find
  time. Even at the default scrollback, dense `.` takes 12.4–14.1 ms
  (release, i5-8365U) against the 16 ms budget, so little headroom.
  Status: done on `fix/linux-bar-followups` (714e42e: live refresh paced on copy + match time); the remaining scan scaling is recorded as a new follow-up below.
- [x] **Follow-up** (S4, L) — `is_paste_chord` uses the built-in key
  table, so a user who rebinds `Ctrl+Shift+V` still pastes in the history
  bar.
  Status: done on `fix/linux-bar-followups` (7e68a88).
- [x] **Follow-up** (S4, L) — no test pins the bar-vs-shell preedit colour
  choice (`src/render/renderer/frame.rs` `collect_overlays`, the `(fg, bg)` choice).
  Status: done on `fix/linux-bar-followups` (5285f8b).
- [x] **Follow-up** (S4, L) — the colour `0xF2F2_F780` is duplicated in
  `QUERY_FG` (twice) and `BAR_PREEDIT_FG`; share one constant.
  Status: done on `fix/linux-bar-followups` (580d3bd).
- [x] **Follow-up** (S4, L) — the bar query layouts reserve no room for
  the preedit: with a full query only 1–2 preedit cells show
  (`src/render/renderer/ui/search_box.rs:119,141`;
  `src/render/renderer/ui/history_popup.rs`, which also shows the head of
  a long query, not the tail).
  Status: done on `fix/linux-bar-followups` (a993c8b, cb5d133, 451358e).
- [x] **Follow-up** (S4, L) — if `acquire_frame` fails while a bar is
  open, `ime_bar_anchor` is `None` and the IME area jumps to the shell
  cursor for that frame (`src/render/renderer/frame.rs:107,135`).
  Status: done on `fix/linux-bar-followups` (5d81230).
- [x] **Follow-up** (S4, L) — the `warm_overlay_builders_do_not_allocate`
  GPU test, including its preedit and placeholder asserts, is not in CI's
  Xvfb/lavapipe list (`.github/workflows/ci.yml:114-133`).
  Status: done on `fix/linux-bar-followups` (1587f66).
- [x] **Follow-up** (S4, L) — the history-paste and bar-preedit call-site
  wiring (`src/app/search_ui.rs:33-36`, `src/render/renderer/frame.rs`
  `collect_overlays`, `src/app/window.rs:640`) is covered only by a manual
  Xvfb e2e; add those scenarios to an automated X11 smoke.
  Status: done on `fix/linux-bar-followups` (4354bad: Telex commit only; preedit pixels remain a follow-up below).
- [x] **Follow-up** (S4, H) — find's keystroke-triggered full scan still
  scales with `scrollback-limit` (~130 ms inferred at 100 MB); needs an
  incremental or bounded scan. Live refresh is now paced on copy + match
  time (fix/linux-bar-followups).
  Measured 2026-12-04 (release, i5-8365U, 47b1c35): at 100 MB the copy
  under the grid lock costs ~42 ms on every keystroke (also blocking the
  PTY reader); match adds 1–4 ms for ordinary queries and 105 ms for `.`
  (147 ms total). At the default 10 MB: copy 4.5 ms, `.` 16.7 ms total.
  Direction: keep the snapshot while find is open (rebuild on output,
  append new lines), then a newest-first bounded match.
  Status: done on `perf/find-incremental-scan` (5b5971e, 324f928,
  5a1fd70, 98106da, 3c9940e, 8904d51, 5f7ba32, 42c5aed, 74eb1a1, c0d2fef).
  Release, i5-8365U, 160 columns, same probe as above
  (`benchmark_find_keystroke_at_large_scrollback`, re-run after 5f7ba32):
  | | before (47b1c35) | after |
  | --- | --- | --- |
  | 100 MB, keystroke copy | ~42 ms | 44 us (no new output), 0.72 ms (10 new lines); a fresh build is 56 ms, once |
  | 100 MB, `.` | 147 ms total | 2.3 ms |
  | 100 MB, `e` / `ERR_0042` / `zzqx` | 1-4 ms + copy | 1.4 / 1.1 / 0.7 ms |
  | 10 MB, keystroke copy | 4.5 ms | 38 us (no new output), 77 us (10 new lines); fresh 4.9 ms |
  | 10 MB, `.` | 16.7 ms total | 2.1 ms |
  Retention while find is open is capped at 64 MiB (user decision): a
  larger snapshot is dropped and the next keystroke rebuilds it, as before.
  Retained bytes (kept at 10 MB, 100 MB):
  | content | 10 MB | 100 MB |
  | --- | --- | --- |
  | ASCII | 1.5 MB, kept | 12.4 MB, kept |
  | full-width CJK | 14.8 MB, kept | 219 MB, dropped |
  | narrow non-ASCII (every cell) | 27.3 MB, kept | 420 MB, dropped |
  Xvfb e2e (Linux, release, lavapipe, 100 MB, 119x32): `3456` over
  `seq 1 400000` shows 117/117 = `grep -c` of the kept tail, Enter walks up
  (115/117 after two), `12345` shows no matches (`grep -c` 0 in the kept
  tail), regex `.` shows `1/10000+`. No WM, no Wayland, no macOS.
- [x] **Follow-up** (S4, M) — find: newline-capable patterns (`\s`, `\W`,
  `\D`, `[^...]`, `(?s).`) still scan the whole scrollback on every
  keystroke (`SearchText::find_full`). Measured `\s` (dense matches): 11.2 ms
  at 100 MB, 2.1 ms at 10 MB; a sparse newline-capable pattern costs the
  whole-text scan (not measured). Needs a chunked scan that carries a
  match across a chunk boundary. Found in `perf/find-incremental-scan`.
  Fixed 2026-12-22 for patterns that match exactly one char without an
  assertion, which can be scanned in chunks from the bottom. Release build,
  best of 5, before -> after at a 100 MB limit: ASCII `\s` 3.9 -> 0.59 ms,
  `(?s).` 22.4 -> 0.77 ms; non-ASCII `\s` 11.4 -> 0.83 ms. No gain while
  matches stay under the cap (53 ms for one match in an unbroken non-ASCII
  line). Patterns such as `\s\s` or `\b\W` depend on where the scan starts
  and keep the full scan.
- [x] **Follow-up** (S4, M) — find: with find open and scrollback full,
  every live refresh drains and re-offsets the retained snapshot under the
  grid lock (O(retained bytes)); keep a base offset and compact lazily.
  Medium, not low: for non-ASCII scrollback near the 64 MiB cap each live
  refresh memmoves up to ~64 MiB under the grid lock (ASCII, ~12 MB at
  100 MB, is cheap). Found in `perf/find-incremental-scan`.
  Status: done on `refactor/find-lazy-compaction` (2207b73 probe, 8fd90a0
  dead prefix, 007a3e1 lazy compaction, 2a09d5b compaction probe, 078db02
  headroom and compact before the cap check). Evicted lines stay as a dead
  prefix (`SearchText::dead`) that `find` skips. `keep_snapshot`, outside
  the lock, compacts it once it reaches half the live text, when a buffer
  has less spare capacity than dead entries, or when the capacity is over
  the cap; then it trims, applies the 64 MiB cap and reserves 1.5x
  headroom (skipped if that would pass the cap), so a refresh under the
  lock does not grow a buffer in steady state.
  `benchmark_find_reuse_after_eviction` (10 new lines per refresh,
  scrollback full, run until one compaction; baseline f682b07 -> after;
  copy = lock-held copy; the 20 MB rows were run once locally with a
  temporary limit, not committed; the 20 MB baseline is the review
  repro, 2000 refreshes kept at 54.7 MB):

  | limit, content | kept | copy mean / max | `keep_snapshot` non-compacting mean / max | compacting | retained |
  |---|---|---|---|---|---|
  | 10 MB ASCII | yes -> yes | 88 us / 163 us -> 49 us / 101 us | 24 ns / 124 ns -> 13.6 us / 168 us | 70 us | 1.5 MB -> 1.7 MB |
  | 10 MB narrow non-ASCII | yes -> yes | 2.96 ms / 4.95 ms -> 84 us / 165 us | 117 ns / 525 ns -> 3.3 us / 512 us | 5.1 ms | 27.3 MB -> 33.2 MB |
  | 20 MB narrow non-ASCII | yes -> yes | n/a -> 84 us / 169 us | n/a -> 1.8 us / 453 us | 9.0 ms | 54.7 MB -> 67.1 MB (under the 64 MiB cap) |
  | 100 MB ASCII | yes -> yes | 686 us / 2.01 ms -> 47 us / 98 us | 55 ns / 438 ns -> 4.4 us / 4.5 ms | 1.8 ms | 12.4 MB -> 14.2 MB |
  | 100 MB narrow non-ASCII | no -> no | 127 ms / 150 ms -> 130 ms / 165 ms | 9.4 ms / 15.4 ms -> 10.8 ms / 15.0 ms | n/a | over the cap, rebuilt per refresh as before |

  The non-compacting `keep_snapshot` max is the headroom reserve
  (reallocation outside the lock, a few times per run); the copy under
  the lock no longer shows multi-ms outliers in any kept case.
  `benchmark_find_keystroke_at_large_scrollback` (10 MB, best of 3): reuse,
  no new output 49.9 us -> 41.7 us; reuse, 10 new lines 80.2 us -> 50.0 us.
- [x] **Follow-up** (S4, L) — find: retained snapshot capacity can double
  with a dead prefix (Vec growth); a near-cap snapshot is dropped sooner.
  Also a one-off 3 ms reallocation under the lock at 100 MB ASCII.
  Status: fixed on `refactor/find-lazy-compaction` (078db02): compaction
  before the cap check plus headroom reserved outside the lock.
- [x] **Follow-up** (S4, L) — find: `reserve_headroom` sizes its target
  from the buffer length including the dead prefix, so with a dead prefix
  nearly every `keep_snapshot` reallocates (outside the grid lock) and
  capacity creeps to ~2.25x live before `release_spare_capacity` shrinks
  it again (review repro: 3000/3000 keeps allocated at ~84 KB live).
  Fix: target `len + live / 2`; test: count allocations in
  `keep_snapshot` across evictions. Found in the
  `refactor/find-lazy-compaction` review.
  Fixed 2026-12-22 with that target: 0 reallocations in 2900 steady-state
  keeps (3100 in 3000 before).
- [x] **Follow-up** (S4, L) — find snapshot cap tests: no case sizes
  `rows` past the 64 MiB cap (dropping the `rows` term from
  `SearchText::retained_bytes` survives), and the shrink test checks the
  2x factor and the 4096 floor only loosely (a boundary case, capacity
  2*len+4097 shrinks and 2*len+4096 stays, would pin it). Found in the
  `perf/find-incremental-scan` branch review.
  Done 2026-12-22: both cases added, each shown failing with the guarded
  code broken.
- [x] **Follow-up** (S4, L, macOS) — macOS pass for
  perf/find-incremental-scan: the find e2e (find over a full 100 MB
  scrollback, Enter, regex `.` cap) was run on Linux only (macOS deferred).
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; find `.` over a large scrollback
  checked by hand.
- [x] **Follow-up** (S4, L) — (macOS) macOS pass for
  fix/linux-bar-followups: compile, clippy, `Cmd+V` into find and history
  bars.
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; `Cmd+V` into both bars checked by
  hand.
- [x] **Follow-up** (S4, L) — history bar and find box: chords the bar
  consumes (`search_ui.rs` Ctrl arms, `_ => return true`) never reach
  non-paste user keybinds.
  Status: done on `fix/bar-unhandled-chords` (949401d): chords a bar does
  not use run their effective binding and stay out of the shell; bar keys
  need no Ctrl/Alt/Super. Verified on Xvfb (Ctrl+2, Ctrl+=, Ctrl+1, a
  user `ctrl+e=new_tab` with no `^E` leak).
  Accepted on macOS arm64 (2026-12-13): history bar chords checked by
  hand.
- [x] **Follow-up** (S4, L, macOS) — macOS pass for
  fix/bar-unhandled-chords: Cmd+Up/Down in the history bar now run
  `Navigate` (switch split) instead of moving the selection; Alt+Up/Down/
  Home/End in the history bar now do nothing on both platforms.
  Accepted on macOS arm64 (2026-12-13): `Cmd+Up/Down` and
  `Alt+Up/Down/Home/End` in the history bar checked by hand.
- [x] **Follow-up** (S4, L) — history bar: an unbound Alt+<char> falls
  through to the shell as ESC+char while the bar is open
  (`keyboard.rs` `HistoryKey::Pass`; pre-existing).
  Fixed 2026-12-22: unbound chords are consumed; bound actions and `text:`
  bindings still work. On macOS this also drops characters composed with
  Option (such as `@` on a German layout), which never reached the query.
- [x] **Follow-up** (S4, L) — `search_ui.rs` `HistoryCmd::Type` repeats
  `HistorySearch::type_key`'s condition and ignores its result; share one
  predicate.
  Done 2026-12-22 (`history_ui::typed_text`).
- [x] **Follow-up** (S4, L) — bar preedit pixels and the
  `window.rs:640` IME-area wiring have no automated e2e (the X11 smoke
  checks the Telex commit only).
  Done 2026-12-22 with unit and offscreen drawing tests, not an e2e: they
  cover the decision and the pixels, not the candidate window on screen.
- [x] **Follow-up** (S4, L) — `render::renderer::tests::rounded_corners_fade_a_premultiplied_frame` fails inside the Linux test container (lavapipe) on origin/main too, while it passes on the host; `scripts/linux/run.sh` stops there, so the Wayland smokes do not run in the container. Found 2026-12-04 on fix/linux-bar-followups.
  Fixed 2026-12-24 in #317 (`e478f7c`, RV-76): the tests drew with atlases that were
  never written. They passed on arm64 Linux; x86-64 was not run.

## 8. Performance — `perf/<topic>`

- [x] **ISSUE-010** (S4, M) — idle CPU time grows with cursor blink off
  (macOS; check focus state first).
  Closed 2026-12-22: no steady growth on a plain prompt (12 runs of 60 s with
  blink off: 0.8-3.6 ms in 10, 19 and 65 ms in 2, in single steps when the
  frontmost app changed). One real source was found and fixed: a window
  covered while a synchronized update held its frame woke about 60 times a
  second (20-137 ms per 15-20 s, now 0.2-1.1 ms; RV-23). Not shown to be the
  original cause. A window that stays focused for the full 60 s was not
  measured.
- [x] **Follow-up** (S4, L, macOS) — with blink on, a window used 168 ms per
  60 s while another app was in front (one run); it should blink only while
  focused. Probable cause, not proven: `State` starts with `focused: true`
  (`src/app/window.rs`), and a window that never becomes key gets no event
  that clears it. Found 2026-12-22 while measuring ISSUE-010.
  Fixed 2026-12-26 (#356): the cause was as guessed. CPU not measured again.
- [x] **Follow-up** (S4, L) — held-frame and shader timers
  (`about_to_wait` in `src/app/mod.rs`) are set to now + 16 ms again on
  every loop cycle, so events arriving faster than that (mouse motion on a
  120 Hz display) keep pushing them back: a frame held by an unfinished
  DECSET 2026 can stay stale past its 150 ms cap, and a custom shader can
  stall. Traced, not reproduced. Fix: keep the deadline from when the hold
  starts. Found in the 2026-12-22 review.
  Fixed 2026-12-26 (#356), shown by a test of the deadline.
- [x] **Follow-up** (S4, L, macOS) — `event_wait` ignores window
  events and redraws still pending after an alert's nested loop, so they
  may wait for the next input event. Fix: treat them like leftover user
  events. Found in the 2026-12-22 review.
  Fixed 2026-12-26 (#356).
- [x] **Follow-up** (S4, L, macOS) — on a failed or aborted alert,
  `alert_choice` (`src/platform/macos/dialog.rs`) returns the first button,
  which is Update Now in the update dialog; Linux falls back to Cancel.
  Fixed 2026-12-24 (`fix/alert-fallback`).
- [x] **Follow-up** (S4, L, macOS) — characters composed with Option (such as
  `@` or `|` on a German layout) cannot be typed into the history bar, and
  its `Alt+S` and find's `Alt+R` never match, since Option composes another
  character. Related to RV-02.
  Typing into the history bar is fixed (#200). `Alt+S` and `Alt+R` need
  `macos-option-as-alt`, which the guide says since #357.
- [ ] **Follow-up** (S4, L) — review polish, 2026-12-22:
  `every_attached_screen_reports_its_refresh_rate` fails where a screen
  reports 0 Hz (possible on a CI VM); the child processes in
  `native_activation` may take 60 s in all under a 45 s watchdog; no test
  covers the live-resize pump waking for leftover events or the shell cursor
  staying put while a bar has a preedit; the doc comment of
  `handle_history_search_key` overlooks bound actions that write to the
  shell (`Cmd+K`).
- [x] **ISSUE-001** (S3, M) — benchmark worst frame stall sometimes > 3 ms
  (macOS; re-run on an idle Mac before treating as a bug). Not reproduced
  on Linux 2026-12-02 (idle, 12 of 12 `+bench-perf`, 3 of 3
  `+bench-stress 100000` pass); macOS part deferred.
  Accepted on macOS arm64 (2026-12-13): worst stall 1.10-2.11 ms across
  the benchmark and pre-release runs, under 3 ms.
- [ ] **ISSUE-003** (S3, M–H) — macOS reports no refresh rate, scroll at
  60 fps. Needs decision D8.
  2026-12-22: the refresh rate is reported (`monitor_millihz`). Scrolling is
  still open: the only display at hand was a 60 Hz TV, where 60.0 fps is the
  vsync limit. Next: `+bench-scroll-fps` on a ProMotion display. 120000 and
  about 120 fps, or 60000 (display setting), closes this; 120000 and about
  60 fps means trying 3 drawables and a preferred frame rate range. D8
  default: follow the display's rate.
- [x] **ISSUE-016** (S3, H) — native Wayland scroll misses every fifth
  frame on 60 Hz (frame pacing). Not reproduced 2026-12-01 on eDP or HDMI,
  scale 1.0 and 1.25, old and new builds; closed (see issue note).
- [x] **ISSUE-015** (S3, H) — Linux misses several `+bench-perf` /
  `+bench-stress` limits. (#115, bda838f; branch 3684fb7, 768e40d)
- [x] **Follow-up** (S4, L) — macOS: print the Low Power Mode state with the
  benchmark limits (the Linux power setting note has a no-op on macOS).
  Done 2026-12-22 (`low-power` / `performance`, macOS advice). Checked with
  the mode off only.
- [x] **Follow-up** (S4, L) — macOS pass for #115 (`perf/linux-bench-limits`):
  build and run `cargo clippy --all-targets -- -D warnings` and
  `cargo test bench::tests` on a Mac (`src/platform/macos/power.rs` and
  `macos_stress_floor_stays_350k` were never compiled; this Linux host
  cannot cross-compile, `build.rs` panics).
  Accepted on macOS arm64 (2026-12-13): `cargo clippy --all-targets -- -D
  warnings` and `cargo test` clean; `cargo test bench::tests` passed (8,
  including `macos_stress_floor_stays_350k`).
- [x] **Follow-up** (S4, L) — print the CPU power setting in the other
  benches (`+bench-dsr`, `+bench-input-latency`, `+bench-first-frame`,
  `+bench-pty-throughput`, `+bench-scroll-fps`, `+bench-ram`) if their
  results prove profile-sensitive.
  Done for the three sensitive benches; dsr, pty-throughput and ram measured
  insensitive (2026-12-02).
- [x] **Follow-up** (S4, L) — add a warm-up to the single-pass benches (file
  read, APC, Sixel, stress stall); they jump 3–5x under `balanced`,
  consistent with CPU frequency ramp-up.
  Closed, not reproduced (2026-12-02, Linux, this host): under `balanced` APC
  and Sixel moved < 10% and the file read only with a compositor running; what
  moved is sustained (`+bench-perf` stall 1.9 → 2.8–3.0 ms, throughput −13%),
  and a 300 ms busy loop before the run changed nothing, so a warm-up would
  not help. An in-process warm-up was not tried.
- [x] **Follow-up** (S4, L) — the `// SLAs:` comment in
  `run_render_stress_benchmark` (`src/bench.rs`) lists limits that no longer
  match the checks (stall 25 ms, probe 1 ms, scrollback 10,000). Fixed in
  #119 (54d31d7).

## Already fixed

- [x] **ISSUE-021** (S1) — long title kills Litty on Wayland (#103, `d3d9a2f`).
- [x] **ISSUE-028** (S2) — F1–F12 send no bytes on X11 (#103, `d3d9a2f`).
- [x] **ISSUE-030** (S2) — Copy leaves CLIPBOARD unchanged on X11
  (#103, `d3d9a2f`).
- [x] **ISSUE-043** (S2) — X11 input starves while a pane floods output
  (#104, `5a5ece5`).

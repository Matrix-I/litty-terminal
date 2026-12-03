# Linux dialog, shell and input polish Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close nine S4 follow-ups from
`docs/plans/2026-11-26-full-test-fix-backlog.md` (lines 222, 225, 229, 312,
368, 651, 655, 728, 734 on `efb6cbf`): zenity environment, silent Linux
alerts, clipboard sub-ms spin, three `$SHELL` warning/fallback items, the
xdg-open smoke on a noexec `/tmp`, IME commit into the history/search bars,
and the `A::Paste` duplicate.
**Architecture:** local fixes inside existing modules; no new module, no
format or API change. Root causes verified by reading the code on `efb6cbf`
(file:line in each task); plan reviewed twice; the round-2 Important
finding (per-title notices) was fixed after the round limit, not re-reviewed.
**Tech Stack:** Rust 2024, binary-only crate (no lib target: tests run with
`cargo test --bin litty <filter>`), libc, zenity 4.2.1 (Linux dialogs).
**Branch:** `fix/linux-dialog-shell-polish`

## Confirmed Requirements
- Work Linux only; macOS items stay deferred (user, memory "Linux focus").
- Take the recommended option for every open choice without asking (user,
  2026-12-03: "follow recommend, don't ask again") — marked `(delegated)`.
- One commit per task on the branch; open a PR and merge it (squash) once CI
  passes (user, 2026-12-03).

## Decision Log
none: no business rule changes; all choices are technical defaults (delegated).

## Scope Map
Invariants: (a) a Linux dialog's answer depends only on the user's click, not
on inherited `ZENITY_*`/`DIALOG_*` variables; (b) when no dialog can be shown
the user is told, never silently; (c) user- or terminal-supplied strings
printed to stderr cannot drive the terminal; (d) text entering the
history/search bars from any source holds no control characters and at most
one line.
- `run_choice` (dialog.rs:18) → in (task 1)
- `alert` (dialog.rs:88) zenity spawn → in (task 1, same env strip)
- `alert_choice` silent Cancel (dialog.rs:11) → in (task 2)
- `alert` silent failure, every Linux caller → in (task 2)
- `confirm_if_available` callers (paste actions.rs:244, close tabs.rs:111)
  → in for task 1's env strip only; they already show a notice
- clipboard waits clipboard.rs:139,149,218 → in (task 3)
- other `as_millis` poll waits → out: already rounded (wayland_data.rs:95,
  bench_dsr.rs:102, pty.rs:306,1819, notify_bus.rs:534)
- `$SHELL` warning pty.rs:519-521 → in (task 4)
- `cli::shown` (cli.rs:184; callers cli.rs:191, 198) → in (task 4, moved)
- `running_shell()` env fallback pty.rs:428-430 → in (task 5)
- per-pane running shell → out (follow-up already in backlog, M)
- xdg-open smoke stub process.rs:~280 → in (task 6)
- IME commit into history bar ime.rs:51 and search bar ime.rs:57 → in (task 7)
- history bar `type_key` (history_ui.rs:~139) → in (task 7, through `append_char`)
- clipboard paste while the history bar is open (Linux Ctrl+Shift+V
  swallowed by `handle_history_search_key`, search_ui.rs:15-60; on macOS
  `A::Paste` would reach the pane) → out (follow-up: add to backlog in task 9;
  outside requested scope)
- `A::Paste` duplicate actions.rs:171-183 → in (task 8)

## Impact Map
- `run_choice`/`alert` env → `alert_choice`, `confirm_if_available`, `alert`
  → before: zenity sees the full env; after: minus `ZENITY_*`/`DIALOG_*` →
  intended (task 1 tests). Display, locale, GTK vars unchanged.
- Linux `alert_choice` → user_event.rs:145 → returns the last button on no
  dialog as before; now also notifies → intended (task 2 tests).
- Linux `alert` → user_event.rs:131, 136, 153; app/mod.rs:470, 478;
  history_ui.rs:23, 30 (`show_error`, any history-store error);
  clipboard.rs:95 → before: nothing shown without zenity; after: a stderr
  line every time and one desktop notification per process (the first
  failure of each title; `alert_choice` notifies every time) → intended
  (task 2 tests). Signatures unchanged; macOS untouched.
- `cli::shown` → `unknown_message` cli.rs:191, `exec_not_found_message`
  cli.rs:198 → unchanged (cli.rs:378 test pins `unknown_message`; task 4 adds
  one for `exec_not_found_message`).
- pty warning text → tests pty.rs:1769 (lock shell: wording changes,
  intended, task 4 updates it), 1852, 1863 (exec failure: unchanged).
- `running_shell()` → ai_bridge.rs:134 (lock shell before the first pane: was
  `nologin`, now `unknown`), history.rs:344, 400, 723 (was a non-zsh name, now
  empty: same non-zsh branch) → intended / unchanged (task 5).
- History bar `append_char` → ime.rs:53 and `type_key` → control characters
  now dropped (type_key never produced them in practice) → intended (task 7).
- Search bar from IME (ime.rs:58) → a multi-line commit now keeps only its
  first line instead of joining all lines → intended (task 7 test), same as a
  clipboard paste into the search bar (search.rs:109-112).
- `paste_text` → gains caller `A::Paste` → unchanged (task 8; the fall-through
  after the `A::Paste` arm returns `true` at actions.rs:221, as `paste_text` does).

## Existing Data & States
none: no persisted data or format changes.

## Global Constraints
- Project rules: `CLAUDE.md` (layering via `src/layering_tests.rs`:
  `terminal` and `platform` use nothing outside themselves; verification
  list), global `~/.claude/CLAUDE.md`.
- `src/platform/` must not import `crate::terminal`, `crate::app` or
  `crate::cli`; `src/terminal/` must not import `crate::cli`.
- Exec fixtures in tests live next to the test binary, never in `temp_dir()`
  (convention: `security_poc.rs:23-28`, dialog.rs:176-200), each test with a
  unique file name (`litty-dialog-<test-name>-<pid>`), removed by a drop guard,
  and a `.ran` marker proving the script executed.
- No `std::env::set_var` in non-ignored tests; to test real environment
  inheritance, re-run the test binary as a child with `.env(..)` and an
  `#[ignore]`d child test (pattern: history.rs:1554-1590).
- **Before every commit** (CLAUDE.md "Verification"): `cargo check`,
  `cargo check --target x86_64-unknown-linux-gnu`, full `cargo test` (outside
  the sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
  During RED/GREEN use the filtered `cargo test --bin litty <filter>`.
- Commit format: `type(scope): summary`, scopes as in each task.

## Technical Defaults
- Env strip by prefix `ZENITY_` and `DIALOG_` via `Command::env_remove`
  (delegated) — zenity 4.2.1 reads both families for its exit codes.
- No-dialog notice for Linux `alert`/`alert_choice` (delegated): stderr line
  `litty: {title}: {body}` every time; a desktop notification
  (`platform::process::show_notification(title, body)`) always for
  `alert_choice` (the update prompt), and for `alert` once per distinct title
  per process (a `static Mutex<Vec<String>>` of titles already shown), so
  repeated history errors cannot spam but an earlier history or clipboard
  failure never silences a later update alert; body = dialog text, a blank line, then
  `Litty could not show a dialog (zenity is missing or cannot open a window).`
  Title and body are escaped for stderr with a private helper in dialog.rs
  (control characters other than `\n` escaped via `escape_default`), because
  `platform` cannot use `crate::terminal`.
- Lock-shell wording: `litty: SHELL={bad} locks the account; starting {shell}`;
  a lock shell is never exec'd (`resolve_shell` skips it), so any exec error
  is ignored in that wording (delegated).
- Escape helper `pub fn escape_controls(s: &str) -> String` in
  `src/terminal/mod.rs`; `cli.rs` drops its private `shown` and calls it
  (delegated) — `terminal` is the lower layer both may use.
- `running_shell()` env fallback skips account-lock shells (delegated).
- IME commit into either bar = first line, control characters dropped
  (delegated) — one rule for all text entering a bar.

## Risks & Rollback
- A user theming dialogs through `ZENITY_*` loses that → unlikely; revert task 1.
- Notification noise from `alert` callers → once per title per process;
  revert task 2.
- macOS not compiled on this host → no file under `src/platform/macos/`
  changes; shared files (`clipboard.rs`, `cli.rs`, `terminal/`, `app/`) are
  platform-neutral edits; the PR reports the macOS compile gap.
- Task 2 builds on task 1's `dialog_command`: revert 2 before 1. Tasks 3–8
  are independent of each other.

### Task 1: Strip ZENITY_/DIALOG_ variables from zenity's environment
Type: feature · Test level: process (fixture script, child test binary)
Files: `src/platform/linux/dialog.rs` (run_choice :18-27, alert :88-92, tests)
Interfaces: Produces (private) `fn dialog_command(bin: &str, args: Vec<String>) -> std::process::Command`
(creates the command, applies args, stdout piped, removes every inherited
`ZENITY_*`/`DIALOG_*` key) and `fn run_command(cmd: std::process::Command, buttons: &[&str]) -> Option<usize>`
(today's `run_choice` body after the command is built).

- [x] Write the failing tests in dialog.rs tests:
  `#[test] #[ignore = "run in a child process by inherited_dialog_exit_code_variables_do_not_reach_zenity"] fn inherited_dialog_env_child()`:
  starts with `let Some(path) = std::env::var_os("LITTY_DIALOG_FIXTURE") else { return };`
  (pattern history.rs:1559, so `--include-ignored` runs stay green), asserts
  `run_choice(&path, "t", "x", &["Paste", "Cancel"]) == Some(1)` (Cancel) and
  `std::env::var_os("DIALOG_CANCEL")` is set (proves the variable was inherited).
  `#[test] fn inherited_dialog_exit_code_variables_do_not_reach_zenity()`:
  writes a fixture next to the test binary named
  `litty-dialog-inherited-env-<pid>` (drop guard, `.ran` marker) with body
  `#!/bin/sh\n: > '<marker>'\nexit "${DIALOG_CANCEL:-${ZENITY_CANCEL:-1}}"\n`,
  chmod 755; runs `std::env::current_exe()` with
  `["--exact", "platform::linux::dialog::tests::inherited_dialog_env_child", "--ignored", "--nocapture", "--test-threads=1"]`,
  `.env("LITTY_DIALOG_FIXTURE", &path).env("DIALOG_CANCEL", "255").env("ZENITY_CANCEL", "255")`;
  asserts the child exited 0 and the marker exists. (Before the fix the
  fixture exits 255 → `None` → the child's assert fails.)
- [x] Run `cargo test --bin litty platform::linux::dialog`; expect FAIL in the
  parent test (child assertion `None != Some(1)`).
- [x] Implement `dialog_command` and `run_command`; `run_choice(bin, ..)` =
  `run_command(dialog_command(bin, zenity_args(..)), buttons)`; `alert` spawns
  `dialog_command(zenity_bin(), info_args(..))`. Key match on the `OsStr`
  bytes (`as_encoded_bytes().starts_with(b"ZENITY_") || …(b"DIALOG_")`) over
  `std::env::vars_os()`. Doc comment: zenity reads these for its exit codes,
  so an inherited `DIALOG_CANCEL=255` made a Cancel read as "no dialog".
- [x] Run the module tests; PASS. Run the full pre-commit list (Global Constraints).
- [x] Commit `fix(linux): keep inherited zenity exit-code variables out of dialogs`.

### Task 2: Tell the user when a Linux alert cannot be shown
Type: feature · Test level: unit + process (fixtures)
Files: `src/platform/linux/dialog.rs` (alert_choice :11-13, alert :88-92)
Interfaces: Produces (private) `fn no_dialog_notice(text: &str) -> String`,
`fn escape_for_stderr(s: &str) -> String`,
`fn alert_choice_with(bin: &str, title: &str, text: &str, buttons: &[&str], notify: impl FnOnce(&str, &str)) -> usize`,
`fn alert_with(bin: &str, title: &str, text: &str, notify: impl FnOnce(&str, &str))`,
`fn first_for_title(seen: &std::sync::Mutex<Vec<String>>, title: &str) -> bool`
(true the first time a title is seen, records it),
`fn report_no_dialog(title: &str, body: &str, always: bool)` (stderr every
time; notification when `always` or `first_for_title(&NOTIFIED_TITLES, title)`).
Consumes: `dialog_command`, `run_command`, `dialog_was_shown` (task 1 / existing).

- [x] Failing tests (each fixture uniquely named, e.g.
  `litty-dialog-alert-nodisplay-<pid>`, `litty-dialog-alert-cancel-<pid>`,
  `litty-dialog-alert-ok-<pid>`, all with `.ran` markers):
  (1) `alert_choice_with("/nonexistent/zenity", "T", "x", &UPDATE, notify)`
  returns 2 and `notify` was called exactly once with `("T", no_dialog_notice("x"))`;
  (2) the same on a fixture printing `Gtk-WARNING **: Failed to open display`
  to stderr and exiting 1;
  (3) a fixture exiting 1 with no stderr (a Cancel) returns 2 and `notify` is
  not called;
  (4) `alert_with` on `/nonexistent/zenity` calls `notify` once; on a fixture
  exiting 0 it does not;
  (5) `no_dialog_notice("x") == "x\n\nLitty could not show a dialog (zenity is missing or cannot open a window)."`;
  (6) `escape_for_stderr("a\x1b]0;p\x07\nb") == "a\\u{1b}]0;p\\u{7}\nb"`;
  (7) with a local `Mutex::new(Vec::new())`: `first_for_title(&m, "History")`
  is true, again false, `first_for_title(&m, "Update Check Failed")` true —
  the update title is not silenced by an earlier history failure.
  Use a `std::cell::Cell<usize>` / `RefCell<Vec<(String, String)>>` in the
  closure to record calls.
- [x] Run `cargo test --bin litty platform::linux::dialog`; expect FAIL.
- [x] Implement: `alert_choice_with` = `run_command(dialog_command(bin, zenity_args(..)), buttons)`,
  on `None` `notify(title, &no_dialog_notice(text))`, return the last button.
  `alert_with`: `.output()` on `dialog_command(bin, info_args(..))`; spawn
  error or `!dialog_was_shown(status, stderr)` → notify. `report_no_dialog`:
  `eprintln!("litty: {}: {}", escape_for_stderr(title), escape_for_stderr(body))`,
  then `show_notification(title, body)` if `always ||
  first_for_title(&NOTIFIED_TITLES, title)`. Public `alert_choice` calls
  `alert_choice_with(zenity_bin(), .., |t, b| report_no_dialog(t, b, true))`;
  public `alert` calls `alert_with(.., |t, b| report_no_dialog(t, b, false))`. Update both doc comments.
- [x] Run module tests (existing test at :200 still passes); full pre-commit list.
- [x] Commit `fix(linux): report alerts that zenity cannot show`.

### Task 3: Round clipboard helper waits up to whole milliseconds
Type: feature · Test level: unit
Files: `src/platform/clipboard.rs` (:139, :149, :218)
Interfaces: Produces (private) `fn poll_wait_millis(left: std::time::Duration) -> i32` (capped at 5).

- [x] Failing test `poll_waits_round_up_and_stay_capped`: `ZERO → 0`,
  `1ns → 1`, `999µs → 1`, `1ms → 1`, `1001µs → 2`, `1s → 5`.
- [x] Run `cargo test --bin litty platform::clipboard`; expect FAIL (fn missing).
- [x] Implement `left.as_nanos().div_ceil(1_000_000).min(5) as i32` with a doc
  comment (a sub-ms wait rounded down to 0 only polls and spins to the
  deadline; same rule as `read_write_millis`, notify_bus.rs:534); use it at
  the three sites.
- [x] Run tests; full pre-commit list.
- [x] Commit `fix(clipboard): round helper waits up to whole milliseconds`.

### Task 4: Escape `$SHELL` in the fallback warning and name a lock shell
Type: feature · Test level: unit
Files: `src/terminal/mod.rs` (new fn), `src/cli.rs` (:183-199, tests),
`src/terminal/pty.rs` (:518-522, test :1769)
Interfaces: Produces `pub fn escape_controls(s: &str) -> String` in
`crate::terminal`; (private) `fn rejected_shell_warning(bad: &str, shell: &str, error: Option<&str>) -> String` in pty.rs.

- [x] Failing tests in pty.rs:
  `rejected_shell_warning("/x\x1b]0;pwned\x07", "/bin/bash", None) == "litty: SHELL=/x\\u{1b}]0;pwned\\u{7} cannot be executed; starting /bin/bash"`;
  `rejected_shell_warning("/x", "/bin/bash", Some("Permission denied (os error 13)")) == "litty: SHELL=/x cannot be executed: Permission denied (os error 13); starting /bin/bash"`;
  `rejected_shell_warning("/usr/sbin/nologin", "/bin/bash", None) == "litty: SHELL=/usr/sbin/nologin locks the account; starting /bin/bash"`
  (also with `Some(..)`: same lock wording). Update the assertion at
  pty.rs:1769 to the lock wording. In cli.rs add a test that
  `exec_not_found_message("a\x1bb")` contains `a\\u{1b}b`.
- [x] Run `cargo test --bin litty terminal::pty`; expect FAIL.
- [x] Implement: move `shown`'s body to `terminal::escape_controls` (doc:
  control characters escaped so a message cannot drive the terminal); `cli.rs`
  uses it in `unknown_message` and `exec_not_found_message` and drops `shown`;
  `rejected_shell_warning` picks the lock wording when
  `is_account_lock_shell(bad)` and escapes `bad`, `shell` and `error`;
  pty.rs:519-522 calls it.
- [x] Run `cargo test --bin litty terminal::` and `cargo test --bin litty cli::`
  (cli.rs:378 still passes) and `cargo test --bin litty layering`; full
  pre-commit list.
- [x] Commit `fix(pty): escape $SHELL in the fallback warning and name lock shells`.

### Task 5: `running_shell()` never names an account-lock `$SHELL`
Type: feature · Test level: unit
Files: `src/terminal/pty.rs` (:425-430)
Interfaces: Produces (private) `fn shell_from_env(value: Option<String>) -> Option<String>`.

- [x] Failing test `env_fallback_skips_empty_and_lock_shells`:
  `Some("/usr/sbin/nologin")` → `None`, `Some("/bin/false")` → `None`,
  `Some("")` → `None`, `Some("/bin/zsh")` → `Some("/bin/zsh")`, `None` → `None`.
- [x] Run `cargo test --bin litty terminal::pty`; FAIL (fn missing).
- [x] Implement: `running_shell()` =
  `RUNNING_SHELL.lock().clone().or_else(|| shell_from_env(std::env::var("SHELL").ok()))`;
  `shell_from_env` filters empty and `is_account_lock_shell`; update the doc
  comment (callers then use their default: `unknown` in ai_bridge, the generic
  history list).
- [x] Run `cargo test --bin litty terminal::` (history test
  `unusable_shell_env_reads_the_running_shells_history` passes); full pre-commit list.
- [x] Commit `fix(pty): skip account-lock shells in the running shell fallback`.

### Task 6: Put the xdg-open smoke's exec fixtures next to the test binary
Type: feature (test tooling) · Test level: e2e smoke (ignored, opt-in)
Files: `src/platform/process.rs` (smoke at :261-325)

- [x] Reproduce: using the no-root noexec TMPDIR recipe in memory
  `noexec-repro-fuse-overlayfs`, run
  `TMPDIR=<noexec dir> LITTY_XDG_OPEN_SMOKE=1 cargo test --bin litty linux_xdg_open_dispatch_smoke -- --ignored --nocapture`;
  expect FAIL (stub not run, log empty → `seen` empty). If the recipe cannot
  run here, record why and continue, verifying on a normal `/tmp` only.
- [x] Implement: the smoke's directory is
  `current_exe().parent().join(format!("litty-xdg-open-{}", process::id()))`,
  removed by a drop guard (cleans up on a failed assert); the other files
  stay in it. Update the doc comment.
- [x] Re-run the smoke on the noexec TMPDIR and on a normal one; expect PASS
  both. Full pre-commit list.
- [x] Commit `test(linux): run the xdg-open smoke's stub from next to the test binary`.

### Task 7: IME commits into the history and search bars keep one clean line
Type: feature · Test level: unit
Files: `src/app/history_ui.rs` (:122-128, tests :238+), `src/app/ime.rs` (:50-60, tests :84+)
Interfaces: Produces `pub(super) fn append_str(&mut self, text: &str)` on the
history bar type in history_ui.rs (next to `append_char`).

- [x] Failing tests in history_ui.rs (build the bar as the existing tests at
  :238+ do): `append_str("ab\ncd")` → query `"ab"`; `append_str("a\x1bb")` →
  `"ab"`; `append_char('\n')` leaves the query unchanged; after setting
  `selected`/`scroll_offset` non-zero, `append_str("x")` leaves both 0 and the
  filtered list equals the list a fresh bar gets for the same query (end state).
- [x] Run `cargo test --bin litty app::history_ui`; FAIL.
- [x] Implement: `append_char` ignores `c.is_control()`; `append_str` pushes
  the first line's (`lines().next()`) non-control chars, resets selection and
  refilters. ime.rs: `HistorySearch` → `s.history_search.append_str(&text)`;
  `Search` → `s.search.append_str(&text)`; update the `commit_target` doc.
- [x] Run `cargo test --bin litty app::`; full pre-commit list.
- [x] Commit `fix(app): keep one clean line when an ime commit enters a bar`.

### Task 8: `A::Paste` goes through `paste_text`
Type: refactor · Test level: unit (existing) + reading
Files: `src/app/actions.rs` (:171-183, :221, :225-237)
RED: n/a — behavior-preserving, covered by the paste tests in `src/paste.rs`
and `src/app/actions.rs` (they cover `paste_payload`/`confirmed_paste`, not the
`A::Paste` arm itself; equivalence is by reading: both write
`paste_payload(text, bracketed)` after `confirmed_paste`, and the arm's
fall-through returns `true` at actions.rs:221 like `paste_text`).

- [x] List the paste tests (`grep -n "fn .*paste" src/paste.rs src/app/actions.rs`);
  run them; PASS.
- [x] Change: `A::Paste => { if let Some(text) = paste_from_clipboard().filter(|t| !t.is_empty()) { return paste_text(s, &text); } }`.
- [x] Re-run the same tests; full pre-commit list.
- [x] Commit `refactor(app): send the paste action through paste_text`.

### Task 9: Verification & Docs
Type: docs · RED: n/a — checked by the verification commands below

- [x] Full verification list (Global Constraints); quote results.
- [x] E2E on the Linux desktop, release or debug build:
  (a) `DIALOG_CANCEL=255 ZENITY_CANCEL=255 ./target/debug/litty`, run
  `sleep 100` in the pane, close the tab with its shortcut → the zenity
  confirm appears → Cancel → the tab stays open and no "closed without
  asking" notice (before the fix the close went ahead with that notice);
  (b) `SHELL=$'/x\e]0;pwned\a' ./target/debug/litty 2>err.txt` → `err.txt`
  holds the escaped value (`\u{1b}`) and the launching terminal's title is
  unchanged; (c) Task 2 and IME (task 7) are not scriptable here (zenity is
  found by a fixed path, IME needs an input method) — state "covered by unit
  tests only".
- [x] Backlog `docs/plans/2026-11-26-full-test-fix-backlog.md`: each of the
  nine items gets `Fixed on fix/linux-dialog-shell-polish, tick after merge: …`;
  add the out-of-scope follow-up (history bar clipboard paste). No README
  change (no keys, config or visible defaults change). Commit
  `docs: record the linux dialog and shell polish in the backlog`.
- [x] CI note for the PR: CI runs the xdg-open smoke with
  `LITTY_XDG_OPEN_SMOKE=1` (`.github/workflows/ci.yml:146-154`); also quote
  the local noexec run. `report_no_dialog`'s stderr/notification side is
  untested (only its parts are); macOS not compiled.

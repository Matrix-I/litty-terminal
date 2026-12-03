# `litty -e` follow-ups Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close five `litty -e` follow-ups from
`docs/plans/2026-11-26-full-test-fix-backlog.md` (section 3, the items after
"`litty -e <cmd>`"): non-UTF-8 arguments, a launch directory that is gone,
the `/bin/sh` retry for a file without `#!`, Litty's exit status, and the
desktop entry's `X-TerminalArgExec` key.
**Architecture:** no ADR; extends the #141 design
(`docs/plans/2026-12-03-exec-arg.md`): `cli::parse` → `main` pre-checks →
`app::run_exec` → take-once `FirstPaneCommand` → `Pty::spawn_exec`. Facts
read on `53089cc` (file:line in each task).
**Tech Stack:** Rust 2024, libc fork/execve, binary-only crate
(`cargo test --bin litty <filter>`; integration: `tests/exec_arg.rs`).
**Branch:** `feat/exec-followups`

## Confirmed Requirements
- Linux only; macOS gets parity compile only (standing user preference).
- Take the recommended option for every open choice (user, 2026-12-03:
  "follow recommend, don't ask again") — marked `(delegated)` below.
- One commit per task; PR merged (squash) once CI passes (user, 2026-12-03).
- Out, needs the user: `+reuse -e` (message format change; global rule asks
  before changing a message format). macOS Dock item stays deferred.

## Decision Log
none posted: no ticket tracker; the backlog items and the PR body carry the
delegated decisions below.

## Scope Map
Invariant: `litty -e PROGRAM [ARGS...]` runs exactly that argv once, in the
launch directory, like glibc `execvp` would, and Litty reports the program's
outcome through its own exit status.
- `std::env::args()` in `main` (src/main.rs:53) → in (task 1)
- `cli::parse` and `Command::Exec(Vec<String>)` (src/cli.rs:52, 208-219) → in (task 1)
- `resolve_program` (src/terminal/pty.rs:419-436), `app::run_exec`
  (src/app/mod.rs:606), `FirstPaneCommand` (src/app/window.rs:243-257),
  `Pty::spawn_exec` (pty.rs:574-607) → in (task 1, types)
- launch directory read (main.rs:84, 90) → in (tasks 1, 2)
- `$HOME` fallback in `spawn_prepared_command` (pty.rs:~632) → unchanged for
  shell panes; for `-e` it stays only as a race fallback (Risks)
- child exec (pty.rs:~829-833) → in (task 3, exec panes only)
- shell panes' ENOEXEC fallback (`resolve_shell`) → unchanged
- reaper `reap_child` (pty.rs:1225-1240), `ChildReaper` (:990-997),
  `spawn_reader` exit callback (:957-) → in (task 4)
- `AppEvent::ChildExit` (src/event.rs:19), `on_child_exit`
  (src/app/user_event.rs:21), `run_exec`, `main` Exec arm → in (task 4)
- resources/linux/litty.desktop → in (task 5)
- `X-TerminalArgTitle/AppId/Dir/Hold` → out (follow-up: Litty has no
  `--title`, `--app-id`, `--dir`, `--hold` options; the spec makes every one
  best effort, and xdg-terminal-exec does a `cd` itself when `Dir` is absent)
- `+reuse -e` → out (needs the user: message format change)
- macOS Dock behavior → out (deferred)

## Impact Map
- `cli::parse(&[String])` → `parse(&[OsString])`: callers main.rs:54, cli.rs
  tests, tests/native_activation.rs (includes cli.rs by path; must compile).
  Every UTF-8 argument parses as before (existing cli tests, converted); a
  non-UTF-8 argument used to panic in `main` → now `Unknown` (lossy, escaped,
  exit 2) or part of `-e`'s argv → intended (task 1 tests).
- `Command::Exec(Vec<String>)` → `Exec(Vec<OsString>)`; `exec_not_found_message`
  takes `&OsStr` (lossy + escaped) → intended (task 1).
- `resolve_program(&str, …) -> Option<String>` → `(&OsStr, Option<&OsStr>,
  Option<&Path>) -> Option<PathBuf>` → only caller main.rs:86 → intended;
  existing resolve tests converted, unchanged expectations.
- `run_exec`, `FirstPaneCommand`, `spawn_exec` take `PathBuf`/`OsString`/
  `Option<PathBuf>` → only the `-e` path → intended; shell spawns keep `&str`.
- `spawn_prepared_command` gains an exec-pane-only `/bin/sh` retry (task 3);
  shell and benchmark spawns pass "no retry" → unchanged (existing tests,
  including `a_shell_without_a_shebang_falls_back_when_exec_fails`).
- `an_exec_program_that_cannot_be_executed_is_an_error_not_a_pane`
  (pty.rs:2268) and `a_program_that_passes_the_check_but_cannot_exec_exits_126`
  (tests/exec_arg.rs) assert today's ENOEXEC error → intended change (task 3
  rewrites them: a no-`#!` file now runs through `sh`; the 126 path is kept
  for a missing interpreter, `#!/nonexistent`).
- `spawn_reader`'s exit callback gains the child's exit code → callers
  src/app/window.rs:287, src/bench_dsr.rs:225, pty.rs tests (:1399, 1619,
  1648, 1956, 1979, 2000, 2092) and `spawn_reader_using` callers (:1581,
  1678, 1721) → benchmark and tests ignore it → unchanged.
- `AppEvent::ChildExit` carries the code only for the `-e` pane; other panes
  close exactly as before → intended (task 4).
- `main`'s Exec arm exits with the recorded code; `the_program_runs_in_the_launch_directory_and_litty_exits_after_it`
  asserts success with a program exiting 0 → unchanged.

## Existing Data & States
none: no persisted data, config key or message format changes.

## Global Constraints
- Rules: `CLAUDE.md` (project; async-signal-safety after `fork`, layering via
  `src/layering_tests.rs`, platform parity, verification list) and
  `~/.claude/CLAUDE.md`.
- After `fork` only async-signal-safe calls; every CString/pointer array the
  child uses is built before `fork`.
- `terminal` must not import `app`/`cli`; `app`/`main` may use `terminal`.
- Exec fixtures in tests live next to the test binary (`current_exe()`'s
  directory, unique name, drop guard, `.ran` marker where a script must have
  run); never under `$TMPDIR`. Write fixtures through a child process or
  close them before any fork if ETXTBSY can bite (see `script_fixture` in
  src/platform/linux/dialog.rs tests).
- No `std::env::set_var` in non-ignored tests.
- **Before every commit:** `cargo check`, `cargo check --target
  x86_64-unknown-linux-gnu`, full `cargo test` (outside the sandbox),
  `cargo clippy --all-targets -- -D warnings`, `git diff --check`, and
  `xvfb-run -a -s "-screen 0 1280x800x24" cargo test --test exec_arg -- --include-ignored`.
- Commit bodies wrap at 72 columns; format `type(scope): summary`.

## Technical Defaults
- Non-UTF-8 non-`-e` argument → `Unknown` with `to_string_lossy`, escaped
  as today, exit 2 (delegated).
- Launch directory gone (`current_dir()` fails) → refuse before any window:
  `litty: cannot run '<name>': the launch directory is gone: <io error>`,
  escaped, exit 1 (delegated; a one-shot command must not silently run
  elsewhere; 1 as a failed `cd`). Linux `getcwd` on an unlinked cwd is
  expected to give ENOENT (inference; task 2's integration test proves it).
- ENOEXEC retry: the child of an exec pane whose `execve` fails with ENOEXEC
  runs `execve("/bin/sh", ["sh", path, argv[1..]...], envp)`, as glibc
  `execvp` does (delegated; launcher parity with xterm/foot).
- Exit status: when the `-e` program ends on its own, Litty later exits with
  its code: the exit code, or 128+signal for a signal, as shells report
  (delegated). If the user ends the program (closes its pane or window,
  quits), the code is 0 as today (delegated: the user ended it). With other
  windows open, the recorded code is used when Litty finally quits.
- ENOEXEC retry side effect: a foreign-architecture ELF also gets ENOEXEC,
  so it now runs through `sh` (which fails and closes the pane) and Litty
  exits with `sh`'s code, as `execvp` launchers do; the guide says so.
- Desktop entry: add only `X-TerminalArgExec=-e` (delegated). Source: the
  xdg-terminal-exec README (github.com/Vladimir-csp/xdg-terminal-exec, read
  2026-12-03): `TerminalArgExec=` is required since v0.11.0, keys keep the
  `X-` prefix while the spec is proposed, and every other option is "best
  effort"; when `X-TerminalArgDir=` is absent it changes directory before
  launching the terminal. The backlog item's title/dir/app-id keys need new
  Litty options → descoped to a follow-up (the item is ticked as partly
  done, naming the follow-up).

## Risks & Rollback
- Launch directory deleted between `main`'s check and the spawn → the
  existing `$HOME` fallback still applies (tiny race; documented in task 2's
  doc comment). Revert task 2.
- `/bin/sh` retry runs garbage as a script: `sh` reports it and exits non-0,
  which task 4 then propagates → same as glibc `execvp`. Revert task 3.
- Exit-code plumbing touches the reader thread's reap path; a mistake could
  leak a zombie or block → tests pin reaping (existing) plus the new status
  tests. Revert task 4 (independent of 1–3 apart from types).
- macOS not compiled locally (CI compiles it); no macOS file changes.

### Task 1: Accept non-UTF-8 arguments
Type: feature · Test level: unit + integration (headless)
Files: src/main.rs (:52-95), src/cli.rs (:52, 190-219, tests),
src/terminal/pty.rs (`resolve_program` :419-436, `spawn_exec` :574-607,
tests :2207-2290), src/app/mod.rs (`run_exec` :606), src/app/window.rs
(:243-271, test :1043-1055), tests/exec_arg.rs, tests/native_activation.rs
(compile only)
Interfaces: Produces `pub(crate) fn parse(args: &[std::ffi::OsString]) -> Command`;
`Command::Exec(Vec<OsString>)`; `pub(crate) fn exec_not_found_message(program: &OsStr) -> String`;
`pub(crate) fn resolve_program(name: &OsStr, path_var: Option<&OsStr>, cwd: Option<&Path>) -> Option<PathBuf>`;
`app::run_exec(program: PathBuf, argv: Vec<OsString>, cwd: Option<PathBuf>)`;
`FirstPaneCommand { program: PathBuf, argv: Vec<OsString>, cwd: Option<PathBuf> }`;
`Pty::spawn_exec(program: &Path, argv: &[OsString], cwd: Option<&Path>, …)`
(other parameters unchanged). Convert to `CString` with
`OsStrExt::as_bytes` via the existing `cstr`; `spawn_prepared_command` may
take the exec program/args/cwd as bytes or `&OsStr` — keep shell callers'
behavior identical.

- [x] Failing tests:
  cli.rs: `a_non_utf8_argument_is_an_unknown_option` —
  `parse(&[os("litty"), OsString::from_vec(b"\xffx".to_vec())])` is
  `Unknown(..)` whose `unknown_message` contains `\u{fffd}x`;
  `dash_e_keeps_non_utf8_arguments_verbatim` — `-e` followed by
  `b"prog"`, `b"\xff.txt"` gives `Exec` with those exact `OsString`s.
  Convert the existing cli tests to `OsString` inputs (same expectations).
  pty.rs: `a_program_with_a_non_utf8_name_is_resolved` — a fixture named
  `litty-exec-\xff-<pid>` next to the test binary (`std::fs::write`, chmod
  755; it is only resolved, never executed) resolves to its path; `an_exec_pane_passes_non_utf8_arguments_verbatim`
  — `spawn_exec` of `/bin/sh -c 'printf %s "$1" > <marker>' sh <\xff bytes>`
  writes exactly those bytes.
  tests/exec_arg.rs (headless, not ignored): `a_non_utf8_argument_does_not_panic`
  — `litty <\xff>` exits 2 with `unknown option` on stderr and no panic text;
  `a_non_utf8_program_that_is_not_found_exits_127` — `litty -e <\xff>` exits 127.
  pty.rs: `an_exec_pane_runs_in_a_non_utf8_directory` — `spawn_exec` of
  `/bin/sh -c 'pwd -P > <marker>'` with a cwd named `litty-exec-\xff-<pid>`
  (next to the test binary) writes that path byte-for-byte (today it runs
  in `$HOME`: `target_dir` is a `String`, pty.rs:629-632, `PWD=` :664).
- [x] Run `cargo test --bin litty cli::` and `terminal::pty` and
  `cargo test --test exec_arg`; expect FAIL (compile errors / panic exit 101).
- [x] Implement: `main` collects `std::env::args_os()`; `parse` handles
  `-e` on the `OsStr`s, and for every other command converts all arguments
  with `to_string_lossy` and keeps the existing `&[String]` helpers
  (`count_arg`, `throughput_args`) unchanged; the `Unknown` test uses a
  non-UTF-8 first argument; `PATH` is read with `std::env::var_os`;
  `spawn_prepared_command` builds the exec pane's directory and `PWD=` from
  bytes (shell callers unchanged); plumb the types above; `exec_not_found_message`
  uses `to_string_lossy` then `terminal::escape_controls`; main passes
  `current_dir().ok()` as `PathBuf` (no `into_string`).
- [x] Run the module tests and the integration tests (headless and xvfb);
  full pre-commit list.
- [x] Commit `fix(cli): accept non-utf8 arguments for -e and every command`.

### Task 2: Refuse `-e` when the launch directory is gone
Type: feature · Test level: unit + integration (headless)
Files: src/main.rs (Exec arm), src/cli.rs (message fn + test),
tests/exec_arg.rs
Interfaces: Produces `pub(crate) fn exec_no_directory_message(program: &OsStr, error: &std::io::Error) -> String`
in cli.rs returning
`litty: cannot run '<name>': the launch directory is gone: <error>\n`
with name and error escaped. Consumes task 1's types.

- [x] Failing tests: cli.rs `a_missing_launch_directory_is_named` (exact
  string for `prog` and `io::Error::from(io::ErrorKind::NotFound)`, plus an
  escaped control character in the name); tests/exec_arg.rs
  `a_program_run_from_a_deleted_directory_exits_1_without_running`: create a
  directory next to the test binary and spawn
  `/bin/sh -c 'cd "$1" && rmdir "$1" && exec "$2" -e sh -c "touch \"\$0\"" "$3"' sh <dir> <litty> <marker>`
  (paths passed as positional arguments, never interpolated) so litty
  starts in a deleted directory; assert exit 1, the exact stderr line, and
  that the marker was not created.
- [x] Run; expect FAIL on the stderr assertion only (the test is headless:
  today window creation fails and Litty exits 1 with
  `cannot create initial window`, so exit code and marker already hold).
- [x] Implement in main's Exec arm: `match std::env::current_dir()`;
  `Err(e)` → print the message, exit 1, before `resolve_program`. Update
  `spawn_exec`'s doc comment: `$HOME` remains only for a directory removed
  after this check.
- [x] Run tests; full pre-commit list.
- [x] Commit `fix(cli): refuse -e when the launch directory is gone`.

### Task 3: Run a `-e` file without `#!` through `/bin/sh`
Type: feature · Test level: unit (PTY) + integration (xvfb)
Files: src/terminal/pty.rs (`spawn_prepared_command` :609-, child exec
:~829-833, `spawn_exec`, `resolve_program` doc, tests :2268), tests/exec_arg.rs
Interfaces: `spawn_prepared_command` gains a parameter (or a field on its
existing setup argument) saying "retry ENOEXEC with /bin/sh"; only
`spawn_exec` sets it. The `sh` argv (`"sh"`, path, argv[1..], null) is built
before `fork`.

- [x] Failing tests: pty.rs — rewrite
  `an_exec_program_that_cannot_be_executed_is_an_error_not_a_pane` into
  `an_exec_file_without_a_shebang_runs_through_sh`: fixture (no `#!`, body
  `printf %s "$1" > '<marker>'`) run with arg `hi` → marker holds `hi`;
  add `an_exec_file_with_a_missing_interpreter_is_still_an_error`
  (`#!/nonexistent/interp`) → `spawn_exec` returns the exec error
  (`ProgramExecFailed`, errno ENOENT). Keep
  `a_shell_without_a_shebang_falls_back_when_exec_fails` passing unchanged.
  tests/exec_arg.rs — change the 126 test's fixture to `#!/nonexistent/interp`
  (still 126; update its stderr assertion from `Exec format error` to the
  ENOENT text, tests/exec_arg.rs:99); add ignored-under-xvfb `a_file_without_a_shebang_runs_through_sh`
  asserting its marker.
- [x] Run `cargo test --bin litty terminal::pty`; expect FAIL (ENOEXEC error).
- [x] Implement the child retry: the `sh` argv (`"sh"`, the existing `path`
  CString, `args[1..]` pointers, null) is built before `fork`. After
  `execve` fails, read errno at once with the cfg'd
  `__errno_location`/`__error` as `child_exec_failure` does (shared code
  must compile on macOS); if the retry flag is set and it is ENOEXEC,
  `execve("/bin/sh", sh_argv, envp)`; if that fails too, report the
  original ENOEXEC (not the retry's errno). Update `resolve_program`'s and `spawn_exec`'s doc
  comments (glibc `execvp` parity).
- [x] Run module + integration tests (xvfb); full pre-commit list.
- [x] Commit `feat(pty): run a -e file without a shebang through /bin/sh`.

### Task 4: Exit with the `-e` program's status
Type: feature · Test level: unit + integration (xvfb)
Files: src/terminal/pty.rs (`reap_child`, `ChildReaper`, `spawn_reader`,
`spawn_reader_using`, tests), src/event.rs (:19), src/app/window.rs (:287,
first-pane take), src/app/user_event.rs (`on_child_exit` :21-71),
src/app/mod.rs (`run_exec` :606), src/main.rs (Exec arm), src/bench_dsr.rs
(:225), tests/exec_arg.rs
Interfaces: Produces `pub fn exit_code_from_wait_status(status: libc::c_int) -> i32`
(pty.rs; WIFEXITED → code, WIFSIGNALED → 128 + signal);
`reap_child(pid) -> Option<libc::c_int>` (raw status, `None` when
`waitpid` failed); `spawn_reader`'s exit callback becomes
`FnOnce(Option<i32>)` (the exit code via `exit_code_from_wait_status`),
called after the reap; `AppEvent::ChildExit { pane: u64, exec_code: Option<i32> }`
(`exec_code` set only for the pane that took the `-e` command: the closure
in `spawn_pane_with_directory` knows `take_first_pane_command()` returned
`Some`, window.rs:271); `app::run_exec(..) -> i32` (the recorded code,
else 0). The code is `None` when the user ended the program: the reader
passes `None` when its loop ended through shutdown (pty.rs:~1003
`wait_ready` false) rather than EOF/EIO, and `reap_child` returns `None` on
its SIGKILL path; a reply-queue failure (`break 'read`, pty.rs:1040) also
passes `None`; report the original ENOEXEC in task 3 with
`child_setup_failure_code(fd, -libc::ENOEXEC)`; `on_child_exit` records only after it finds the pane
still present (after the early return at user_event.rs:23-29). Storage: a
process-global next to `FIRST_PANE_COMMAND` (window.rs:251) wrapping a
small `ExecExit` type whose logic is unit-tested on a local instance (an
`App` field cannot work: `App` is dropped inside `run_native` and
`platform::gui::run` returns `()`). `ChildReaper` gains `finish(self) ->
Option<c_int>` that disarms its Drop (e.g. `Option<pid>` field), so a panic
still reaps; the callback keeps firing after the reap
(pty.rs:1077-1080).

- [x] Failing tests: pty.rs `wait_statuses_map_to_shell_exit_codes`
  (`exit 0`→0, `exit 3`→3, killed by SIGKILL→137, by SIGTERM→143, using real
  statuses from `fork`ed children or `libc` W* macros on constructed values);
  `the_reader_reports_the_child_exit_code` (spawn `sh -c 'exit 7'` through
  `spawn_exec`, callback receives `Some(7)`); app: a unit test for the
  `ExecExit` type — only `Some(_)` is recorded, a later `None` does not
  clear it; pty.rs `a_reader_shut_down_by_drop_reports_no_exit_code` (drop
  the `Pty` while `sleep 30` runs → callback gets `None`).
  tests/exec_arg.rs (ignored, xvfb): `litty_exits_with_the_programs_status`
  (`-e sh -c 'exit 3'` → exit 3) and `a_program_killed_by_a_signal_exits_128_plus_signal`
  (`-e sh -c 'kill -TERM $$'` → 143).
- [x] Run; expect FAIL.
- [x] Implement per Interfaces; keep "the reader thread is the only waiter"
  (pty.rs:1224 comment) and the Drop ordering note (:95-96); bench_dsr and
  tests ignore the code. `main` calls `std::process::exit(code)` after
  `run_exec` when `code != 0`, keeping the `stdout_failed` check.
- [x] Run module + integration (xvfb) tests; full pre-commit list.
- [x] Commit `feat(app): exit with the -e program's status`.

### Task 5: Declare `X-TerminalArgExec` in the desktop entry
Type: feature · Test level: unit
Files: resources/linux/litty.desktop, src/platform/linux/native/x11.rs
(test near :1871 that `include_str!`s the entry)

- [x] Failing test: a new pure test `the_desktop_entry_declares_the_exec_argument`
  (`include_str!` the entry, assert a line exactly `X-TerminalArgExec=-e`);
  not inside `new_window_has_the_desktop_entry_wm_class`, which returns
  early without an X display (x11.rs:1870).
- [x] Run `cargo test --bin litty platform::linux::native::x11`; FAIL.
- [x] Add the key after `Categories=` with a comment line explaining it
  (xdg-terminal-exec passes the command after this argument).
- [x] Run tests; `desktop-file-validate resources/linux/litty.desktop` if
  installed (report if not); full pre-commit list.
- [x] Commit `feat(linux): declare the exec argument in the desktop entry`.

### Task 6: Verification & Docs
Type: docs · RED: n/a — checked by the verification list and a diff review

- [x] Full verification list (Global Constraints) including the xvfb
  integration run; quote results.
- [x] E2E on the desktop: `litty -e sh -c 'exit 5'; echo $?` → 5 (window
  opens and closes); from a deleted directory → exit 1 and the message; a
  no-`#!` script with `-e` runs; `litty $'\xff'` → exit 2.
- [x] Docs: `docs/guide/updates-and-cli.md` `-e` section — exit status
  (code, 128+signal, 0 when Litty is closed first), launch directory gone,
  `/bin/sh` retry (incl. the foreign-ELF note; replace updates-and-cli.md
  :63-66's 126 claim), non-UTF-8 arguments, recorded code used at final
  quit; README only if it documents `-e` exit behavior (check). Backlog:
  four items get `Fixed on feat/exec-followups, tick after merge: …`; the
  desktop-keys item gets "partly done: `X-TerminalArgExec`; title/dir/app
  id → follow-up"; add follow-ups for `X-TerminalArgTitle/AppId/Dir/Hold`
  (needs new CLI options), the task 2 race, and `std::env::vars()`
  panicking on a non-UTF-8 environment variable (pty.rs:~646,
  pre-existing). Commit `docs: record the -e follow-ups`.
- [x] PR body notes: macOS compiled by CI only; xvfb integration tests run
  in CI (`.github/workflows/ci.yml:138-144`).

# Lifecycle, config, CLI fixes (backlog group 3) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close the six group 3 items of
[the fix backlog](2026-11-26-full-test-fix-backlog.md): ISSUE-023, ISSUE-055,
ISSUE-017, ISSUE-004 / REV-08, ISSUE-046, ISSUE-047 (evidence in
[the issue note](../validation/2026-11-23-full-test-issues.md)).

**Architecture:** each fix stays inside the module that owns the behavior:
`config.rs` (BOM), `terminal/grid` (title cap), `terminal/pty.rs` (shell
choice), `cli.rs` + `main.rs` (version/help), a new shared POSIX module
`platform/exit_signals.rs` used by both `platform/{macos,linux}/activation.rs`
(signal cleanup), `platform/linux/{notifications.rs,native/notify_bus.rs,native/app.rs}`
(withdraw on quit). No new dependency.

**Tech Stack:** Rust 2024, `libc`, libdbus (dlopen'ed, existing `dbus.rs`).

**Branch:** `fix/lifecycle-config` (created).

## Confirmed Requirements

- D1 (backlog): `--version` / `--help` print and exit 0.
- ISSUE-004: spellings `--version`, `-V`, `+version` and `--help`, `-h`,
  `+help`. Help lists usage and the user-facing commands (`+reuse`,
  `+list-themes`, `+check-update`, `+update [--force|-f]`, the `+bench-*`
  commands); internal child flags are not listed. (user, 2026-11-26)
- ISSUE-046: clean up on SIGTERM, SIGHUP **and SIGINT**; the process still dies
  of the signal (same exit status). A signal that is ignored at startup
  (`nohup`) stays ignored. (user, 2026-11-26)
- ISSUE-047: **parity with macOS = withdraw on quit**. macOS does not withdraw
  on focus (`src/platform/macos/app.rs:40-47`, only
  `shutdown_notifications` withdraws, `notifications.m:277`), so the issue's
  "as on macOS, on focus" expectation is wrong; Linux sends
  `CloseNotification` for its shown notifications on a clean quit. Focus
  behavior unchanged on both platforms. (user, 2026-11-26)
- ISSUE-047 (during Task 6 review): at quit, while `Notify` calls are still
  unanswered, wait for their replies at most 100 ms so just-shown
  notifications are withdrawn too; an idle quit never waits. (user,
  2026-11-30)
- ISSUE-017 (whole-branch review): a `$SHELL` that passes the pre-check but
  fails at exec (ENOEXEC, missing interpreter, wrong architecture) is also
  reported on stderr and the next candidate is tried, using the existing
  exec-status pipe. (user, 2026-11-30)
- ISSUE-004 (whole-branch review): `--version` / `--help` ignore only a
  closed pipe (`BrokenPipe`, exit 0); any other stdout write error is
  printed to stderr and exits 1. (user, 2026-11-30)
- ISSUE-055: cap at **2048 bytes**, cut at a UTF-8 char boundary (same limit
  as the Wayland wire cap of ISSUE-021). (user, 2026-11-26)

## Decision Log

- D1 → recorded in the backlog Decisions section (already).
- ISSUE-046 signal set, ISSUE-047 scope, ISSUE-055 cap → not posted: no
  ticket system; recorded in this plan, in the issue note `Status:` lines
  (Task 7) and in the PR description lines below.
  - PR line: "ISSUE-047: Linux withdraws its notifications on quit like
    macOS; neither platform withdraws on focus (issue expectation corrected)."
  - PR line: "ISSUE-046: SIGTERM/SIGHUP/SIGINT remove the reuse endpoint, then
    the process dies of the signal."
  - PR line: "ISSUE-055: OSC 0/2 titles are capped at 2048 bytes in the grid."

## Scope Map

Invariants:
1. A config or theme file parses the same with or without a leading UTF-8 BOM.
2. Terminal-supplied title text held in memory is bounded.
3. A new pane always starts a working shell, and an unusable `$SHELL` is
   reported, never a silent exit.
4. `--version` / `--help` never start the GUI.
5. A Litty process that ends by TERM/HUP/INT leaves no reuse-registry entry.
6. A cleanly quitting Litty withdraws the notifications it showed, on both
   platforms.

Paths:
- `Config::parse` (`src/config.rs:289`, main config) → in (Task 1).
- `Config::apply_theme` theme files (`src/config.rs:688`) → in (Task 1).
- Bundled themes (`assets/themes.txt`) → none: generated file without BOM.
- OSC 0/2 title (`src/terminal/grid/perform.rs:392-409`) → in (Task 2).
- OSC 7 cwd (`perform.rs:411`) → out: bounded by `MAX_OSC_BYTES` and a path;
  follow-up note only if wanted (outside requested scope).
- OSC 9/777 notification, OSC 22 → none: already capped by `lossy_join`.
- Wayland title wire cap (`wayland.rs:576`) → unchanged; still applies.
- `Pty::spawn_shell` (`src/terminal/pty.rs:316`) → in (Task 3).
- Other `$SHELL` readers (`src/terminal/history.rs:344,400,723`,
  `src/app/ai_bridge.rs:134`) → out (follow-up: they still read the parent's
  raw `$SHELL`; with an invalid one, history import picks no shell file and
  the AI context says the bad path; outside requested scope).
- `cli::parse` + `main` (`src/cli.rs:41`, `src/main.rs:54`) → in (Task 4).
- Unknown arguments still start the terminal → out (follow-up: report
  unknown options; outside requested scope).
- Linux `ActivationServer` (`src/platform/linux/activation.rs:449-575`) → in (Task 5).
- macOS `ActivationServer` (`src/platform/macos/activation.rs:410-536`) → in (Task 5).
- Crash (SIGSEGV/SIGKILL) tombstones → out: cannot be handled; already pruned
  by `discover` at the next start (`linux/activation.rs:487`).
- Linux shutdown (`src/platform/linux/native/app.rs:431` cleanup) → in (Task 6).
- macOS shutdown → unchanged (already withdraws).
- Withdraw on focus → user excluded (ISSUE-047 decision).

## Impact Map

- `Config::parse` → callers `load_from` and tests → BOM line was an error;
  after: parsed → intended (Task 1 test).
- Grid `title` → readers: tab title rendering, `title_changed` consumers,
  Wayland/X11 title set → titles > 2048 bytes now arrive cut → intended
  (Task 2 test); shorter titles unchanged (Task 2 test pins equality).
- `Pty::spawn_shell` → `Pty::spawn`, `Pty::spawn_in` (all new panes) →
  before: `$SHELL` as given, else `/bin/zsh`/`/bin/bash`; after: `$SHELL`
  if an executable file; a set but unusable `$SHELL` falls back to the
  passwd login shell, then the platform default, then `/bin/sh`, with a
  warning. **Unset or empty `$SHELL` keeps today's order**: platform
  default, then passwd shell, then `/bin/sh` (identical whenever the
  default exists) → intended (Task 3 tests).
- `spawn_prepared_command` env filter → also drops inherited keys that
  `extra_env` sets → callers: `spawn_program` (all pass `&[]` today:
  `tab.rs:178`, `bench_dsr.rs:221`, `app/window.rs:261,733`, pty tests) →
  unchanged for them; `spawn_shell` uses it for `SHELL` → intended (Task 3
  test).
- `cli::Command` gains `Version`, `Help` → `main` match (exhaustive) →
  intended (Task 4 tests). `-V`/`-h`/`+version`/`+help` used to start the
  terminal → intended.
- `ActivationServer` gains a signal-cleanup field → `start_activation`
  (production) registers; `start_at`/`start_with_origin` (tests) do not →
  unit tests unchanged (reason: several servers run in parallel in tests;
  only one production server per process). The macOS
  `tests/native_activation.rs` runs the real `App` and so registers too:
  benign, since `activation.is_none()` allows one server at a time and
  `Drop` frees the slot first (CI `macos-latest` runs it).
- Process signal dispositions for TERM/HUP/INT → PTY child resets them to
  `SIG_DFL` after fork (`pty.rs:567`) and the handler checks the owner pid →
  shells unchanged; detached `Command` children reset handlers at exec →
  unchanged.
- `platform::shutdown_notifications` (Linux) was a no-op, now withdraws →
  callers: new call at Linux loop end only → intended (Task 6 test).

## Existing Data & States

- Existing tombstone entries from earlier kills → unchanged: still pruned
  by `discover` at the next start (existing tests).
- Config files saved with a BOM → now apply (Task 1 test).
- Users with an invalid `$SHELL` who saw the window close → now get a shell
  and a stderr warning (Task 3 unit tests for the choice, Task 3 A-03 e2e
  for the window and warning).
- Notifications shown before a `notify-send` fallback, or forgotten past
  `MAX_TRACKED` (32), or still awaiting their `Notify` reply at quit → not
  withdrawn (no id known); same bound behavior as macOS's 64-id set.

## Global Constraints

- Rules: `/home/linh-nguyen/Desktop/litty-terminal/CLAUDE.md`,
  `/home/linh-nguyen/.claude/CLAUDE.md`.
- Only async-signal-safe calls in the signal handler (`getpid`, `unlink`,
  `rmdir`, `signal`, `raise`, atomics); no allocation there.
- Platform parity: `exit_signals.rs` is shared POSIX code used by both
  activation implementations; `shutdown_notifications` keeps the same name
  on both platforms.
- No heap allocation added on the PTY parse hot path (Task 2 reuses the
  existing `title` buffer).
- Verification per task: `cargo test -- <filter> [<filter>…]` (several
  filters go after `--`); final: `cargo check`,
  `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside
  sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
  macOS target check cannot run on this Linux host (`build.rs:16` runs
  `xcrun`, so `cargo check --target aarch64-apple-darwin` panics in the
  build script, not in our code): report it as not run; CI's
  `macos-latest` job (`.github/workflows/ci.yml:82`) compiles and tests
  the macOS files.
- Commits: user asked for one commit per issue, but CLAUDE.md says commit
  only when asked → executor stops at `Ready to commit` checkpoints; the
  orchestrator proposes the six commits at the end.
- GUI e2e only through the headless GNOME harness (read
  `/home/linh-nguyen/.claude/projects/-home-thang-tran-Desktop-litty-terminal/memory/headless-gnome-testing.md`
  first), never the real desktop.

## Technical Defaults

- BOM stripped by one helper `config_text` used by config and theme parsing
  — one place for both invariant paths.
- Title cap constant `MAX_TITLE_BYTES = 2048` in `grid/control.rs` beside
  the other OSC limits.
- Shell warning printed once per process (`std::sync::Once`) — every new
  tab would repeat it otherwise.
- Executable test: absolute path, regular file, `access(X_OK) == 0` —
  `execve` does not search `PATH`, so a relative `$SHELL` cannot run.
- passwd lookup with `getpwuid_r` and a 4 KiB stack buffer (`ERANGE` →
  treated as no entry).
- Signal handler installed only over `SIG_DFL`, with `SA_RESETHAND`; the
  handler re-raises; paths stored as leaked `CString` pointers in
  `AtomicPtr`s, taken with `swap` so the handler and `Drop` never both own
  one.
- Help text lives in `cli.rs` as a `const`; version line is
  `litty <CARGO_PKG_VERSION>`; both go to stdout.

## Risks & Rollback

- Signal handler interferes with shells → mitigation: owner-pid check,
  child reset at `pty.rs:567`; Task 5 subprocess tests → revert Task 5's
  commit.
- A set but unusable `$SHELL` now starts the passwd shell instead of
  closing the window → only affects users whose window closed before;
  documented in Task 7 → revert Task 3's commit.
- `CloseNotification` blocking quit → messages are sent then flushed once,
  no reply awaited → revert Task 6's commit.
- No persisted data, API, or config format changes.

### Task 1: Ignore a UTF-8 BOM in config and theme files (ISSUE-023)

Type: feature (bug fix) · Test level: unit
Files: `src/config.rs:289-300` (`Config::parse`), `src/config.rs:688-694`
(`apply_theme`), tests module in `src/config.rs`.
Interfaces: Produces `fn config_text(text: &str) -> &str` (private).

- [x] Write failing tests in `src/config.rs` tests:
  ```rust
  #[test]
  fn a_leading_bom_is_ignored() {
      let (cfg, errors) = Config::parse("\u{feff}background\t=\t\"#405060\"\r\nforeground = \"#a0b0c0\"\r\n");
      assert!(errors.is_empty(), "{errors:?}");
      // Colors are stored as 0xRRGGBB00 (`parse_color`).
      assert_eq!(cfg.background, 0x4050_6000);
      assert_eq!(cfg.foreground, 0xA0B0_C000);
  }

  #[test]
  fn only_one_leading_bom_is_stripped() {
      assert_eq!(config_text("\u{feff}a = 1"), "a = 1");
      assert_eq!(config_text("a = 1"), "a = 1");
      // A BOM elsewhere is content, not an encoding mark.
      assert_eq!(config_text("a\u{feff} = 1"), "a\u{feff} = 1");
  }

  #[test]
  fn a_theme_body_with_a_bom_applies() {
      let mut cfg = Config::default();
      cfg.apply_theme_text("\u{feff}background = #405060\nforeground = #a0b0c0\n");
      assert_eq!(cfg.background, 0x4050_6000);
      assert_eq!(cfg.foreground, 0xA0B0_C000);
  }
  ```
- [x] Run `cargo test -- a_leading_bom_is_ignored only_one_leading_bom a_theme_body_with_a_bom` — expect
  FAIL (compile error: `config_text` / `apply_theme_text` missing; then `unknown option`).
- [x] Implement:
  ```rust
  /// Config text without a leading UTF-8 BOM, which Windows editors such as
  /// Notepad write by default (ISSUE-023).
  fn config_text(text: &str) -> &str {
      text.strip_prefix('\u{feff}').unwrap_or(text)
  }
  ```
  Use it in `Config::parse` (`for (i, raw) in config_text(text).lines()…`).
  Move the line loop of `apply_theme` into a seam that both the theme path
  and the test use:
  ```rust
  /// Apply the `key = value` lines of a theme body; unsupported keys are skipped.
  fn apply_theme_text(&mut self, text: &str) {
      for (key, value) in config_text(text).lines().filter_map(parse_line).filter_map(Result::ok) {
          let _ = self.set(key, value);
      }
  }
  ```
  and in `apply_theme`: `if let Some(text) = text { self.apply_theme_text(&text); return true; }`.
- [x] Run the three tests and `cargo test config::` — expect PASS.
- [x] Ready to commit: `src/config.rs` — "fix(config): ignore a utf-8 bom at the start of config files"

### Task 2: Cap OSC 0/2 titles in the grid (ISSUE-055)

Type: feature (bug fix) · Test level: unit
Files: `src/terminal/grid/control.rs` (constants, helper),
`src/terminal/grid/perform.rs:392-409`, `src/terminal/grid/tests.rs`.
Interfaces: Produces `pub(super) const MAX_TITLE_BYTES: usize = 2048;` and
`pub(super) fn cut_at_char(s: &str, max: usize) -> &str`.

- [x] Reproduce first (the issue is unconfirmed): write in
  `src/terminal/grid/tests.rs`, using the file's existing helper for feeding
  text to a grid (`feed(g: &mut Grid, s: &str)`, `tests.rs:13`):
  ```rust
  #[test]
  fn osc_titles_are_capped_at_a_char_boundary() {
      let mut g = Grid::new(80, 24);
      // 'ệ' is 3 bytes, so 2048 falls inside a character.
      let long = "ệ".repeat(1000);
      feed(&mut g, &format!("\x1b]2;{long}\x07"));
      assert_eq!(g.title.len(), 2046);
      assert!(long.starts_with(&g.title));
  }

  #[test]
  fn osc_titles_under_the_cap_are_kept_whole() {
      let mut g = Grid::new(80, 24);
      let title = "x".repeat(2048);
      feed(&mut g, &format!("\x1b]0;{title}\x07"));
      assert_eq!(g.title, title);
  }
  ```
- [x] Run `cargo test osc_titles_` — expect the first to FAIL with
  `left: 3000, right: 2046` (confirms ISSUE-055), the second to pass.
- [x] Implement in `control.rs`:
  ```rust
  /// Longest OSC 0/2 title kept, in bytes; the Wayland title request has the
  /// same limit (ISSUE-021, ISSUE-055).
  pub(super) const MAX_TITLE_BYTES: usize = 2048;

  /// The longest prefix of `s` of at most `max` bytes that ends on a char boundary.
  pub(super) fn cut_at_char(s: &str, max: usize) -> &str {
      if s.len() <= max { return s; }
      let mut end = max;
      while !s.is_char_boundary(end) { end -= 1; }
      &s[..end]
  }
  ```
  In `perform.rs` OSC 0/2: `let trimmed = cut_at_char(s.trim(), MAX_TITLE_BYTES).trim_end();`
  before the comparison/assignment (import both from `control`). Add to
  `tests.rs` (import `cut_at_char` via `super::control`):
  ```rust
  #[test]
  fn cut_at_char_keeps_whole_characters() {
      assert_eq!(cut_at_char("abc", 0), "");
      assert_eq!(cut_at_char("abc", 3), "abc");
      assert_eq!(cut_at_char("abc", 10), "abc");
      // '😀' is 4 bytes: any cut inside it drops the whole character.
      for max in 2..5 { assert_eq!(cut_at_char("a😀", max), "a"); }
      assert_eq!(cut_at_char("a😀", 5), "a😀");
  }
  ```
- [x] Run `cargo test -- osc_titles_ cut_at_char` and `cargo test terminal::grid` — expect PASS.
- [x] Ready to commit: `src/terminal/grid/control.rs src/terminal/grid/perform.rs src/terminal/grid/tests.rs` — "fix(grid): cap osc 0/2 titles at 2048 bytes"

### Task 3: Fall back from an unusable `$SHELL` (ISSUE-017)

Type: feature (bug fix) · Test level: unit + PTY integration
Files: `src/terminal/pty.rs:316-323` (`spawn_shell`),
`src/terminal/pty.rs:388-399` (env filter in `spawn_prepared_command`),
tests module in `src/terminal/pty.rs`.
Interfaces: Produces
`fn resolve_shell(env_shell: Option<&str>, passwd_shell: Option<&str>, executable: impl Fn(&str) -> bool) -> ShellChoice`,
`struct ShellChoice { path: String, rejected: Option<String> }`,
`fn passwd_shell() -> Option<String>`, `fn is_executable_file(path: &str) -> bool`.

- [x] Write failing tests:
  ```rust
  #[test]
  fn an_executable_shell_env_is_used_as_given() {
      let c = resolve_shell(Some("/usr/bin/fish"), Some("/bin/bash"), |_| true);
      assert_eq!(c.path, "/usr/bin/fish");
      assert_eq!(c.rejected, None);
  }

  #[test]
  fn an_unusable_shell_env_falls_back_to_the_login_shell_and_is_reported() {
      let ok = |p: &str| p != "/nonexistent/shell";
      let c = resolve_shell(Some("/nonexistent/shell"), Some("/bin/bash"), ok);
      assert_eq!(c.path, "/bin/bash");
      assert_eq!(c.rejected.as_deref(), Some("/nonexistent/shell"));
  }

  #[test]
  fn without_usable_shells_bin_sh_is_last() {
      let only_sh = |p: &str| p == "/bin/sh";
      let c = resolve_shell(Some("zsh"), Some("/missing"), only_sh);
      assert_eq!(c.path, "/bin/sh");
      assert_eq!(c.rejected.as_deref(), Some("zsh"));
  }

  #[test]
  fn an_unset_shell_env_keeps_the_platform_default_silently() {
      // Unchanged from before the fix: the default wins over passwd.
      let c = resolve_shell(None, Some("/usr/bin/zsh"), |_| true);
      assert_eq!(c.path, DEFAULT_SHELL);
      assert_eq!(c.rejected, None);
      let c = resolve_shell(Some(""), Some("/usr/bin/zsh"), |_| true);
      assert_eq!(c.path, DEFAULT_SHELL);
      assert_eq!(c.rejected, None);
      // Only a missing default falls through to the login shell.
      let c = resolve_shell(None, Some("/usr/bin/zsh"), |p| p != DEFAULT_SHELL);
      assert_eq!(c.path, "/usr/bin/zsh");
      assert_eq!(c.rejected, None);
  }

  #[test]
  fn executable_check_needs_an_absolute_runnable_file() {
      assert!(is_executable_file("/bin/sh"));
      assert!(!is_executable_file("sh"));
      assert!(!is_executable_file("/"));
      assert!(!is_executable_file("/nonexistent/shell"));
  }

  #[test]
  fn extra_env_replaces_an_inherited_variable() {
      // `/usr/bin/env` prints every copy (a shell would dedupe them), and
      // HOME is always inherited, so a missing filter shows two lines.
      // Upper bound on display rows: each variable takes one row per 200
      // columns (a tab expands to at most 8), plus one per embedded newline
      // (bash `BASH_FUNC_*%%` exports), plus slack for the trailing newline.
      let rows = 16 + std::env::vars().map(|(k, v)| {
          let width = k.len() + 1 + v.len() + 7 * v.matches('\t').count();
          1 + width / 200 + v.matches('\n').count()
      }).sum::<usize>();
      let rows = u16::try_from(rows).expect("environment fits a u16 grid");
      let pty = Pty::spawn_program("/usr/bin/env", &["env"], &[("HOME", "/litty-test-home")], (200, rows), (8, 16))
          .expect("spawn env");
      let grid = Arc::new(Mutex::new(Grid::new(200, rows as usize)));
      let (tx, rx) = std::sync::mpsc::channel();
      pty.spawn_reader(grid.clone(), || {}, move || { let _ = tx.send(()); }).expect("spawn reader");
      rx.recv_timeout(std::time::Duration::from_secs(10)).expect("env exits");
      let g = grid.lock();
      let rows: Vec<String> = (0..rows as usize).map(|r| g.display_row(r).iter()
          .map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect::<String>()
          .trim_end().to_string()).collect();
      let homes: Vec<&String> = rows.iter().filter(|r| r.starts_with("HOME=")).collect();
      assert_eq!(homes, vec!["HOME=/litty-test-home"], "{rows:#?}");
  }
  ```
  (Same read pattern as `output_after_enter_is_not_held_back_waiting_for_the_prompt`,
  `pty.rs:1269`. The grid is sized from the environment's content, so
  nothing scrolls into scrollback; wrapped continuation rows never start
  with `HOME=` because a variable line starts at column 0.)
- [x] Run `cargo test terminal::pty::tests` — expect FAIL (missing symbols;
  then the env test lists two `HOME=` lines).
- [x] Implement:
  ```rust
  const DEFAULT_SHELL: &str = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" };

  struct ShellChoice { path: String, rejected: Option<String> }

  /// The shell a new pane runs (ISSUE-017): `$SHELL` when it can be executed.
  /// A set but unusable `$SHELL` falls back to the passwd login shell, the
  /// platform default, then `/bin/sh`, and is returned in `rejected` to be
  /// reported. An unset `$SHELL` keeps the old order: default, passwd, `/bin/sh`.
  fn resolve_shell(env_shell: Option<&str>, passwd_shell: Option<&str>, executable: impl Fn(&str) -> bool) -> ShellChoice {
      let env_shell = env_shell.filter(|s| !s.is_empty());
      let passwd_shell = passwd_shell.filter(|s| !s.is_empty());
      let order = match env_shell {
          Some(env) => [Some(env), passwd_shell, Some(DEFAULT_SHELL)],
          None => [Some(DEFAULT_SHELL), passwd_shell, None],
      };
      let path = order.into_iter().flatten().find(|p| executable(p)).unwrap_or("/bin/sh").to_string();
      let rejected = env_shell.filter(|s| *s != path).map(String::from);
      ShellChoice { path, rejected }
  }

  /// `execve` does not search `PATH`, so only an absolute runnable file works.
  fn is_executable_file(path: &str) -> bool {
      let Ok(c) = CString::new(path) else { return false };
      path.starts_with('/') && std::fs::metadata(path).is_ok_and(|m| m.is_file())
          && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
  }

  /// The user's login shell from the passwd database.
  fn passwd_shell() -> Option<String> {
      let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
      let mut buf = [0 as libc::c_char; 4096];
      let mut out = std::ptr::null_mut();
      let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
      if rc != 0 || out.is_null() || pwd.pw_shell.is_null() { return None; }
      unsafe { std::ffi::CStr::from_ptr(pwd.pw_shell) }.to_str().ok().map(String::from)
  }
  ```
  `spawn_shell`: build `ShellChoice` from `std::env::var("SHELL").ok()`,
  the passwd shell, and `is_executable_file`. The passwd lookup (NSS,
  maybe LDAP/sssd) must not run per pane when `$SHELL` is fine: call
  `passwd_shell()` only when `is_executable_file(&env)` is false or
  `$SHELL` is unset and the default is missing (e.g. compute
  `let passwd = needs_fallback.then(passwd_shell).flatten();` first).
  Known edge: `$SHELL=/bin/sh` that is not executable yields `/bin/sh`
  with no warning (nothing better exists). if `rejected` is `Some(bad)`,
  print once (`static WARNED: std::sync::Once`)
  `litty: SHELL={bad} cannot be executed; starting {path}` and pass
  `&[("SHELL", path.as_str())]` as `extra_env`, else `&[]`.
  Env filter: add `&& !extra_env.iter().any(|(ek, _)| ek == k)`.
- [x] Run `cargo test terminal::pty` — expect PASS.
- [x] E2E (case A-03, headless GNOME harness): `SHELL=/nonexistent/shell
  target/debug/litty 2>stderr.log` → the process is still running after
  5 s, a window shows a working shell (`echo $SHELL` prints the fallback
  path), and `stderr.log` holds exactly one
  `litty: SHELL=/nonexistent/shell cannot be executed; starting …` line
  even after opening a second tab. Record the evidence.
- [x] Ready to commit: `src/terminal/pty.rs` — "fix(pty): fall back from an unusable shell and report it"

### Task 4: `--version` and `--help` print and exit (ISSUE-004 / REV-08)

Type: feature · Test level: unit + CLI e2e
Files: `src/cli.rs` (enum, `parse`, tests, `HELP`), `src/main.rs:54-140`.
Interfaces: Produces `Command::Version`, `Command::Help`,
`pub(crate) const VERSION_LINE: &str`, `pub(crate) const HELP: &str`.

- [x] Write failing tests in `src/cli.rs`:
  ```rust
  #[test]
  fn version_and_help_spellings() {
      for a in ["--version", "-V", "+version"] { assert_eq!(parse(&argv(&[a])), Command::Version, "{a}"); }
      for a in ["--help", "-h", "+help"] { assert_eq!(parse(&argv(&[a])), Command::Help, "{a}"); }
  }

  #[test]
  fn help_lists_every_user_command_and_each_parses() {
      for cmd in ["+reuse", "+list-themes", "+check-update", "+update", "+bench-ram", "+bench-all",
                  "+bench-perf", "+bench-stress", "+bench-features", "+bench-dsr", "+bench-input-latency",
                  "+bench-first-frame", "+bench-pty-throughput", "+bench-scroll-fps", "+version", "+help"] {
          assert!(HELP.contains(cmd), "help misses {cmd}");
          assert_ne!(parse(&argv(&[cmd])), parse(&argv(&[])), "{cmd} is not a command");
      }
      assert!(!HELP.contains("child"), "internal flags stay hidden");
  }

  #[test]
  fn version_line_names_the_crate_version() {
      assert_eq!(VERSION_LINE, concat!("litty ", env!("CARGO_PKG_VERSION")));
  }
  ```
- [x] Run `cargo test cli::` — expect FAIL (missing variants/constants).
- [x] Implement: variants `Version`, `Help` with doc comments; in `parse`,
  first branches `is(&["--version", "-V", "+version"])` → `Version`,
  `is(&["--help", "-h", "+help"])` → `Help`;
  ```rust
  pub(crate) const VERSION_LINE: &str = concat!("litty ", env!("CARGO_PKG_VERSION"));
  pub(crate) const HELP: &str = concat!("litty ", env!("CARGO_PKG_VERSION"), " — GPU terminal emulator

  Usage: litty [COMMAND]

  With no command, Litty opens a terminal window.

  Commands:
    +reuse                    Open a window in the newest running Litty, or start one
    +list-themes              List the bundled themes
    +check-update             Check whether a newer release is available
    +update [--force|-f]      Download and install the newest release
    +bench-ram                Measure idle memory with windows and tabs
    +bench-all                Run the latency, render and feature benchmarks, then +bench-ram
    +bench-perf               Run the latency, render and feature benchmarks
    +bench-stress [LINES]     Render stress benchmark
    +bench-features           Critical features benchmark
    +bench-dsr [N]            Device status report round trips
    +bench-input-latency [N]  Keystroke to GPU-completed frame
    +bench-first-frame [N]    Launch to first GPU-completed frame
    +bench-pty-throughput [MIB]  Bytes per second through PTY, parser and drawing
    +bench-scroll-fps         Scrolling frame rate in a window
    +version, -V              Print the version
    +help, -h                 Print this help

  Each +command can also be written --command.
  ");
  ```
  (Indentation in the literal must not carry the source indent; check the
  output by eye.) Verify each benchmark description against its doc comment
  in `cli.rs` / `main.rs` before writing it. `main.rs`:
  `cli::Command::Version => { let _ = writeln!(std::io::stdout(), "{}", cli::VERSION_LINE); }`
  `cli::Command::Help => { let _ = std::io::Write::write_all(&mut std::io::stdout(), cli::HELP.as_bytes()); }`
  (no panic when the reader closes the pipe early, e.g. `litty --help | head -1`;
  check that case in the e2e step).
- [x] Run `cargo test cli::` — expect PASS.
- [x] E2E: `cargo build && timeout 4 target/debug/litty --version; echo "exit=$?"`
  → `litty 0.14.1` (the `Cargo.toml` version), `exit=0`; same for `-h` (help text, `exit=0`) and for
  `+help`. Record the output.
- [x] Docs: `docs/guide/updates-and-cli.md` (add `litty --version` /
  `--help` to the CLI list), `docs/development/release.md:173` (drop "Do
  not run the binary with `--version`: it starts the GUI."; say a binary
  that runs on this machine prints its version with `--version`, and keep
  the inspection for the others).
- [x] Ready to commit: `src/cli.rs src/main.rs docs/guide/updates-and-cli.md docs/development/release.md` — "feat(cli): print the version and help and exit"

### Task 5: Remove the reuse endpoint on SIGTERM, SIGHUP, SIGINT (ISSUE-046)

Type: feature (bug fix) · Test level: unit + subprocess integration (real
signals) + GUI e2e
Files: new `src/platform/exit_signals.rs`; `src/platform/mod.rs` (`mod
exit_signals;` declared `pub(crate)`), `src/platform/linux/activation.rs`
(`ActivationServer`, `Drop`, `start_activation`),
`src/platform/macos/activation.rs` (same).
Interfaces: Produces
`pub(crate) fn remove_on_exit_signal(socket: &Path, dir: &Path) -> io::Result<ExitSignalCleanup>`,
`pub(crate) struct ExitSignalCleanup` (Drop forgets the paths).

- [x] Write failing tests in `src/platform/exit_signals.rs` that run this
  test binary as a child (`std::env::current_exe()`, args
  `["--exact", "platform::exit_signals::tests::child", "--ignored", "--nocapture"]`,
  env `LITTY_EXIT_SIGNAL_CHILD=<sig>` and `LITTY_EXIT_SIGNAL_DIR=<tmp dir>`):
  ```rust
  /// Runs only as the child of the tests below.
  #[test]
  #[ignore]
  fn child() {
      let (Ok(sig), Ok(dir)) = (std::env::var("LITTY_EXIT_SIGNAL_CHILD"), std::env::var("LITTY_EXIT_SIGNAL_DIR")) else { return };
      let dir = std::path::PathBuf::from(dir);
      let sig: libc::c_int = sig.parse().unwrap();
      // The parent's shell may have started `cargo test` with this signal
      // ignored (`nohup`, `cmd &`), and `Command` keeps an inherited SIG_IGN.
      let disposition = if std::env::var_os("LITTY_EXIT_SIGNAL_IGNORE").is_some() { libc::SIG_IGN } else { libc::SIG_DFL };
      unsafe { libc::signal(sig, disposition) };
      // Proves to the parent that this test body ran (libtest exits 0 when
      // `--exact` matches nothing).
      std::fs::write(dir.with_extension("ran"), b"1").unwrap();
      let _cleanup = remove_on_exit_signal(&dir.join("s"), &dir).expect("register exit-signal cleanup");
      unsafe { libc::raise(sig) };
      // Reached only when the signal is ignored.
  }

  /// Run `child` in a fresh process with endpoint stand-ins in a unique
  /// temp dir; asserts the child body really ran.
  fn run_child(sig: libc::c_int, ignore: bool) -> (std::process::ExitStatus, std::path::PathBuf) {
      static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
      let n = NEXT.fetch_add(1, Ordering::Relaxed);
      let dir = std::env::temp_dir().join(format!("litty-exit-signal-{}-{n}", std::process::id()));
      std::fs::create_dir(&dir).unwrap();
      std::fs::write(dir.join("s"), b"").unwrap();
      let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
      cmd.args(["--exact", "platform::exit_signals::tests::child", "--ignored", "--nocapture", "--test-threads=1"])
          .env("LITTY_EXIT_SIGNAL_CHILD", sig.to_string())
          .env("LITTY_EXIT_SIGNAL_DIR", &dir)
          .stdout(std::process::Stdio::null());
      if ignore { cmd.env("LITTY_EXIT_SIGNAL_IGNORE", "1"); }
      let status = cmd.status().unwrap();
      let marker = dir.with_extension("ran");
      assert!(marker.exists(), "child test did not run (wrong --exact path?)");
      std::fs::remove_file(marker).unwrap();
      (status, dir)
  }

  #[test]
  fn each_exit_signal_removes_the_endpoint_and_still_kills() {
      for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
          let (status, dir) = run_child(sig, false);
          assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(sig));
          assert!(!dir.exists(), "signal {sig} left {}", dir.display());
      }
  }

  #[test]
  fn an_ignored_signal_stays_ignored_and_keeps_the_endpoint() {
      let (status, dir) = run_child(libc::SIGHUP, true);
      assert!(status.success());
      assert!(dir.join("s").exists());
      std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn a_second_registration_is_refused_and_drop_frees_the_slot() {
      // Paths are only stored here; nothing is created or removed.
      let dir = std::env::temp_dir().join(format!("litty-exit-signals-{}", std::process::id()));
      let first = remove_on_exit_signal(&dir.join("s"), &dir).unwrap();
      assert_eq!(remove_on_exit_signal(&dir.join("s"), &dir).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
      drop(first);
      drop(remove_on_exit_signal(&dir.join("s"), &dir).unwrap());
  }
  ```
  (The "s" file in the child test is a plain file standing in for the
  socket; `unlink` treats both alike. The registration test runs in the
  test process: the handler is installed but no signal is raised.)
- [x] Run `cargo test platform::exit_signals` — expect FAIL (module missing).
- [x] Implement `src/platform/exit_signals.rs`:
  ```rust
  //! Remove this instance's activation endpoint when SIGTERM, SIGHUP or SIGINT
  //! ends the process (ISSUE-046); the process still dies of the signal.
  //! Crashes and SIGKILL leave a tombstone that the next start prunes.
  use std::ffi::CString;
  use std::io;
  use std::os::unix::ffi::OsStrExt;
  use std::path::Path;
  use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

  const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];
  static SOCKET: AtomicPtr<libc::c_char> = AtomicPtr::new(std::ptr::null_mut());
  static DIR: AtomicPtr<libc::c_char> = AtomicPtr::new(std::ptr::null_mut());
  /// Forked children (before exec) must not remove the parent's endpoint.
  static OWNER: AtomicI32 = AtomicI32::new(0);

  pub(crate) struct ExitSignalCleanup(());

  pub(crate) fn remove_on_exit_signal(socket: &Path, dir: &Path) -> io::Result<ExitSignalCleanup> {
      let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
      // Both conversions before any `into_raw`, so an error leaks nothing.
      let (socket, dir) = (c(socket)?, c(dir)?);
      let socket = socket.into_raw();
      if SOCKET.compare_exchange(std::ptr::null_mut(), socket, Ordering::SeqCst, Ordering::SeqCst).is_err() {
          unsafe { drop(CString::from_raw(socket)) };
          return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exit-signal cleanup already registered"));
      }
      DIR.store(dir.into_raw(), Ordering::SeqCst);
      OWNER.store(unsafe { libc::getpid() }, Ordering::SeqCst);
      let cleanup = ExitSignalCleanup(());
      // On failure `cleanup` drops here and frees both slots for a retry.
      install()?;
      Ok(cleanup)
  }

  impl Drop for ExitSignalCleanup {
      fn drop(&mut self) {
          // `swap` hands each path to one owner: a handler that took it first
          // keeps it (and the process dies), else it is freed here.
          for slot in [&DIR, &SOCKET] {
              let p = slot.swap(std::ptr::null_mut(), Ordering::SeqCst);
              if !p.is_null() { unsafe { drop(CString::from_raw(p)) } }
          }
      }
  }

  /// Install the handler once, only over the default action: a signal the
  /// launcher ignored (`nohup`) stays ignored.
  fn install() -> io::Result<()> {
      static ONCE: std::sync::OnceLock<Result<(), io::ErrorKind>> = std::sync::OnceLock::new();
      ONCE.get_or_init(|| {
          for sig in SIGNALS {
              unsafe {
                  let mut old: libc::sigaction = std::mem::zeroed();
                  if libc::sigaction(sig, std::ptr::null(), &mut old) != 0 { return Err(io::Error::last_os_error().kind()); }
                  if old.sa_sigaction != libc::SIG_DFL { continue; }
                  let mut new: libc::sigaction = std::mem::zeroed();
                  new.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                  new.sa_flags = libc::SA_RESETHAND;
                  libc::sigfillset(&mut new.sa_mask);
                  if libc::sigaction(sig, &new, std::ptr::null_mut()) != 0 { return Err(io::Error::last_os_error().kind()); }
              }
          }
          Ok(())
      }).map_err(io::Error::from)
  }

  /// Async-signal-safe only: atomics, getpid, unlink, rmdir, signal, raise.
  extern "C" fn on_signal(sig: libc::c_int) {
      unsafe {
          if libc::getpid() == OWNER.load(Ordering::SeqCst) {
              let socket = SOCKET.swap(std::ptr::null_mut(), Ordering::SeqCst);
              if !socket.is_null() { libc::unlink(socket); }
              let dir = DIR.swap(std::ptr::null_mut(), Ordering::SeqCst);
              if !dir.is_null() { libc::rmdir(dir); }
          }
          // SA_RESETHAND restored the default; the raised signal is blocked
          // until this returns, then ends the process with its own status.
          libc::signal(sig, libc::SIG_DFL);
          libc::raise(sig);
      }
  }
  ```
  Each `ActivationServer` (Linux and macOS) gets a field
  `signal_cleanup: Option<crate::platform::exit_signals::ExitSignalCleanup>`
  (`None` in `start_with_origin`). `start_activation` becomes:
  ```rust
  pub fn start_activation(sink: ActivationSink) -> io::Result<ActivationServer> {
      let mut server = start_at(root(true)?, sink)?;
      let dir = server.root.join(&server.origin.name);
      match crate::platform::exit_signals::remove_on_exit_signal(&dir.join("s"), &dir) {
          Ok(cleanup) => server.signal_cleanup = Some(cleanup),
          Err(e) => eprintln!("litty: activation signal cleanup unavailable: {}", e.kind()),
      }
      Ok(server)
  }
  ```
  `Drop` starts with `self.signal_cleanup.take();` (forget the paths before
  removing them). Confirm the macOS file has the same field names first
  (`root`, `origin`).
- [x] Add a wiring test in `src/platform/linux/activation.rs` tests: start
  a server with `start_at(<unique temp root>, sink)`, then call the same
  registration helper `start_activation` uses (factor it as
  `fn register_signal_cleanup(server: &mut ActivationServer)`), assert
  `remove_on_exit_signal(..)` now returns `AlreadyExists`, drop the server,
  assert a new `remove_on_exit_signal(..)` succeeds (drop it). Run it in
  under the shared slot lock: both this test and
  `a_second_registration_is_refused_and_drop_frees_the_slot` touch the one
  process-wide slot, so both hold
  `#[cfg(test)] pub(crate) static SLOT_TEST_LOCK: std::sync::Mutex<()>`
  (in `exit_signals`) from registration until the final drop, taken
  poison-tolerant: `SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())`.
- [x] Run `cargo test -- platform::exit_signals platform::linux::activation` — expect PASS.
- [x] macOS compile: not runnable on this Linux host (see Global
  Constraints); report as not run and rely on CI's `macos-latest` job.
- [x] GUI e2e (headless GNOME harness, both backends): start Litty, `ls
  $XDG_RUNTIME_DIR/litty-a1` shows one entry; `kill -TERM <pid>` → process
  status −15 and the entry is gone; repeat with `-HUP` and `-INT`; under
  `nohup` SIGHUP leaves Litty running.
- [x] Ready to commit: `src/platform/exit_signals.rs src/platform/mod.rs src/platform/linux/activation.rs src/platform/macos/activation.rs` — "fix(platform): remove the reuse endpoint on exit signals"

### Task 6: Withdraw Linux notifications on quit (ISSUE-047)

Type: feature (bug fix) · Test level: unit (+ private bus if feasible) + GUI e2e
Files: `src/platform/linux/native/notify_bus.rs` (Tracker, DBusLib, Bus,
module fns, tests), `src/platform/linux/notifications.rs:16-18`,
`src/platform/linux/native/app.rs:431` (loop cleanup).
Interfaces: Produces `Tracker::take_shown(&mut self) -> Vec<u32>`,
`unsafe fn close_call(&self, id: u32) -> *mut Msg`,
`pub(in crate::platform::linux) fn withdraw_shown()`.

- [x] Write failing tests in `notify_bus.rs` tests:
  ```rust
  #[test]
  fn shown_notifications_are_taken_once_for_withdrawal() {
      let mut tracker = Tracker::default();
      tracker.sent(1, route(5), "t".into(), "b".into());
      tracker.sent(2, route(6), "t".into(), "b".into());
      tracker.sent(3, route(7), "t".into(), "b".into());
      tracker.on(Incoming::Shown { serial: 1, id: 10 });
      tracker.on(Incoming::Shown { serial: 2, id: 11 });
      tracker.on(Incoming::Closed { id: 10 }); // closed by the user: nothing to withdraw
      assert_eq!(tracker.take_shown(), vec![11]);
      assert_eq!(tracker.take_shown(), Vec::<u32>::new());
      // A click after withdrawal no longer routes.
      assert_eq!(tracker.on(Incoming::Invoked { id: 11, action: "default".into() }), None);
  }

  #[test]
  fn close_calls_have_the_spec_signature() {
      let Some(lib) = lib() else { return };
      unsafe {
          let msg = lib.close_call(42);
          assert!(!msg.is_null());
          assert_eq!(CStr::from_ptr((lib.dbus_message_get_signature)(msg)), c"u");
          assert_eq!(CStr::from_ptr((lib.dbus_message_get_member)(msg)), c"CloseNotification");
          let mut iter = DBusMessageIter::new();
          (lib.dbus_message_iter_init)(msg, &mut iter);
          assert_eq!(lib.u32_at(&mut iter), Some(42));
          (lib.dbus_message_unref)(msg);
      }
  }
  ```
  `dbus_message_get_member` is not loaded today: add it to `dbus.rs`
  following the pattern of `dbus_message_get_signature`, gated
  `#[cfg(test)]` the same way (an unused production field fails clippy).
  No private-bus delivery test: `dbus.rs` has no `dbus_bus_request_name`
  to own `org.freedesktop.Notifications`; delivery is covered by the
  e2e step below — say so in the task report.
- [x] Run `cargo test notify_bus` — expect FAIL (missing symbols).
- [x] Implement:
  ```rust
  impl Tracker {
      /// Ids of the notifications still shown, forgetting them: their clicks no
      /// longer route once they are withdrawn.
      fn take_shown(&mut self) -> Vec<u32> {
          self.live.drain(..).map(|l| l.id).collect()
      }
  }
  impl DBusLib {
      /// `CloseNotification(u id)`.
      unsafe fn close_call(&self, id: u32) -> *mut Msg {
          unsafe {
              let msg = (self.dbus_message_new_method_call)(
                  NOTIFY_DEST.as_ptr(), NOTIFY_PATH.as_ptr(), NOTIFY_IFACE.as_ptr(), c"CloseNotification".as_ptr(),
              );
              if msg.is_null() {
                  return msg;
              }
              let mut args = DBusMessageIter::new();
              (self.dbus_message_iter_init_append)(msg, &mut args);
              if !self.append_u32(&mut args, id) {
                  (self.dbus_message_unref)(msg);
                  return std::ptr::null_mut();
              }
              msg
          }
      }
  }
  impl Bus {
      /// Ask the server to close every notification this process still shows,
      /// without waiting for replies, so quitting never blocks on the server.
      fn withdraw_shown(&mut self) {
          // `Notify` replies already on the socket carry ids of notifications
          // shown just now; read them first so those are withdrawn too.
          let mut ignored = Vec::new();
          if self.dispatch(&mut ignored).is_err() {
              return;
          }
          for id in self.tracker.take_shown() {
              unsafe {
                  let msg = self.lib.close_call(id);
                  if msg.is_null() { eprintln!("litty: notification withdrawal message could not be built"); continue; }
                  if (self.lib.dbus_connection_send)(self.conn, msg, std::ptr::null_mut()) == 0 {
                      eprintln!("litty: notification bus refused a withdrawal");
                  }
                  (self.lib.dbus_message_unref)(msg);
              }
          }
          unsafe { (self.lib.dbus_connection_flush)(self.conn) };
      }
  }
  /// Withdraw this process's shown notifications and close the bus, at quit.
  pub(in crate::platform::linux) fn withdraw_shown() {
      let mut state = BUS.lock();
      if let State::Open(bus) = &mut *state { bus.withdraw_shown(); }
      *state = State::Closed;
  }
  ```
  `notifications.rs`: `pub fn shutdown_notifications() { super::native::notify_bus::withdraw_shown() }`
  with its `#[allow(dead_code)]` removed and a doc comment ("withdraws on
  quit, like macOS"). `native/app.rs` cleanup block: call
  `crate::platform::shutdown_notifications();` before closing the fds
  (mirrors `macos/native/app.rs:465`). Check the visibility path
  (`pub(in crate::platform::linux)` reaches `notifications.rs`).
- [x] Run `cargo test -- notify_bus platform::linux::notifications` — expect PASS.
- [x] GUI e2e (headless GNOME, case T-16/O-09): `dbus-monitor
  "interface='org.freedesktop.Notifications'"` running; background window,
  OSC 9 notification, quit Litty with Ctrl+Shift+Q → a `CloseNotification`
  method call with the notification's id appears before Litty exits.
- [x] Ready to commit: `src/platform/linux/native/notify_bus.rs src/platform/linux/notifications.rs src/platform/linux/native/app.rs` (+ `dbus.rs` if changed) — "fix(linux): withdraw shown notifications on quit"

### Task 7: Verification & Docs

Type: docs + verification
Files: `docs/guide/notifications.md:35-37`, `docs/guide/updates-and-cli.md`,
`docs/plans/2026-11-26-full-test-fix-backlog.md` (group 3 ticks, Progress
row), `docs/validation/2026-11-23-full-test-issues.md` (`Status:` lines),
`ROADMAP.md` (only if one of these items is listed there).

- [x] Docs: `notifications.md` — clean quits withdraw the process's
  notifications on Linux too (bus notifications only; `notify-send`
  fallbacks cannot be withdrawn); `updates-and-cli.md` — a short
  "Shell" note: an unusable `$SHELL` falls back to the passwd login shell,
  then `/bin/bash` (`/bin/zsh` on macOS), then `/bin/sh`, with a warning on
  stderr. RED: n/a — no executable behavior, checked by a diff review
  against the code of Tasks 3 and 6.
- [x] Issue note: add `Status:` to ISSUE-023, -055 (confirmed by Task 2's
  failing test), -017, -004, -046, -047 (with the expectation correction);
  backlog: tick the six items and update the Progress row; add the Scope
  Map follow-ups (other `$SHELL` readers; unknown CLI options) as backlog
  follow-ups under group 3.
- [x] Final gate (CLAUDE.md): read the full diff incl. untracked files;
  `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`;
  macOS check reported as not run (Linux host; CI `macos-latest` covers it);
  `cargo test` outside the sandbox; `cargo clippy --all-targets -- -D warnings`;
  `git diff --check`. Quote results.
- [x] README: checked — it links the CLI guide from the `+reuse` line
  (`README.md:23`, `:65`); add `litty --version` / `--help` to the CLI
  guide row at `:65` if the table lists commands, else leave README as is
  and say so.
- [x] Re-run the e2e checks of Tasks 3–6 on the final build; config BOM
  e2e (H-16): BOM config with `background = "#405060"` → no error on
  stderr and the background applies (query with OSC 11).
  Ran on fda9f8f; the review fix round (a0c0df8..617fb9f) is covered
  by its unit and PTY tests, not by a new e2e run.
- [x] `code-review-strict` on the branch; address findings.
- [x] CI note: `.github/workflows/ci.yml` runs `cargo test`; the
  subprocess signal tests run there; the GUI e2e does not — the PR must
  say so and show the local harness runs.
- [x] Ready to commit (orchestrator proposes): one commit per task 1–6
  as listed, then `docs: record group 3 fixes in the backlog and issue note`
  for Task 7 files plus this plan.

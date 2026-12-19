# macOS "Last login" Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** On macOS, every pane that runs the user's default shell starts it through `/usr/bin/login`, so the pane prints `Last login: <date> on ttysNNN` the way Terminal.app and Ghostty do. That covers the first window, new windows, tabs, splits and the activation window. Four things must not regress: the shell fallback chain, the "is a program running" check, the pane's cwd lookup, and the guarantee that a shell ignoring SIGHUP never outlives its pane.

**Architecture:** All changes are in `src/terminal/pty.rs`.
- A new `LoginWrapper` rewrites the shell's argv before `fork()` into `login -flp <user> /bin/bash --noprofile --norc -c 'exec -a "$0" "$@"' <argv0> <shell> <args…>`.
  - `-f` skips authentication for the invoking user.
  - `-l` keeps the working directory.
  - `-p` keeps the environment.
  - bash's `exec -a` restores the shell's own argv[0] (`-zsh`, or the injected `bash --rcfile …`), so no shell command is ever built from a path.
- `login` stays alive as the shell's parent (verified), so `Pty.pid` becomes `login`'s PID.
- `login` is setuid root. The kernel therefore refuses `PROC_PIDTBSDINFO` and `PROC_PIDVNODEPATHINFO` on it with EPERM (verified), but `PROC_PIDT_SHORTBSDINFO`, `PROC_PIDUNIQIDENTIFIERINFO` and `proc_listchildpids` work on it (verified).
- So the plan makes three changes:
  - `has_running_process` also accepts a foreground group led by `login`'s direct child.
  - `cwd()` falls back to that child instead of `login`.
  - The pane records `login`'s children in `Pty::drop`, before the hangup. Each child is identified by its kernel unique ID, so the reaper can SIGKILL a shell that `login` orphaned.

No ADR: the design follows Ghostty, and the user accepted it in chat on 2026-12-19.

**Tech Stack:** Rust; `libc` 0.2.191 (`proc_pidinfo` with `PROC_PIDT_SHORTBSDINFO` and `proc_bsdshortinfo`, `proc_listchildpids`); a local `#[repr(C)]` copy of `proc_uniqidentifierinfo` (flavor 17, 56 bytes), which libc lacks; macOS `login(1)` and `/bin/bash` 3.2.

**Branch:** `feat/last-login`, in worktree `.claude/worktrees/last-login`, created from `origin/main` at 72bc851.

**Plan review:** user-decided: round 2 left 2 Important test-strength findings (cwd fallback wiring untested → added `the_cwd_of_a_pane_whose_foreground_is_login_reads_the_shell`; `kill_if_alive` guard test could pass when broken → it returns the signalled count), fixed after round 2 and accepted by the user without a third round (2026-12-19); rejected: none

> **Deviations after the whole-branch review (round 1, fixed; round 2 Approved):** the code differs from the task text below in three places, and the code is authoritative.
> 1. `is_mach_o` became `runs_natively` (a Mach-O slice for the host CPU, not on a `noexec` volume), called through `login_for`. The test `only_mach_o_files_count_as_native_binaries` became `only_binaries_with_a_slice_for_this_cpu_run_natively` plus `only_shells_that_run_natively_start_under_login`.
> 2. Reaping goes through `reap_login` (it lists login's shells, reaps, then applies the grace and SIGKILL) in `ReapOnDrop`, in `ChildReaper::finish`/`drop`, and at the three setup-failure sites. The separate post-`on_exit` kill block is gone, so `on_exit` now runs after the grace. Test: `reap_login_kills_a_shell_its_login_leaves_behind`.
> 3. The ROADMAP follow-up entry was removed because (2) fixes it. The guide's last sentence now says that foreign-architecture or `noexec` shells start directly, with the usual fallback.

## Confirmed Requirements
User decisions from chat on 2026-12-19 (the user accepted every recommendation):
1. Scope: only panes that run the default shell, which is every production path through `Pty::spawn_in` / `Pty::spawn_in_checked` → `spawn_shell`. `litty -e` (`spawn_exec`), `spawn_program` and `spawn_command` stay unchanged. Linux stays unchanged.
2. No config key. The user can hide the line with `~/.hushlogin`, which `login(1)` honours on its own.
3. Each pane writes a utmpx login record (visible in `who` and `last`) and keeps one `login` process as the shell's parent. Accepted; Terminal.app behaves the same way.
4. `login` resets `HOME`, `SHELL`, `USER` and `LOGNAME` from passwd (verified). `PATH`, `TERM`, `ZDOTDIR` and other variables pass through. Accepted, so on macOS a native fallback shell no longer gets a corrected `SHELL`.
5. The work happens on its own branch in a worktree, so it does not touch the staged work on `fix/tab-split-alignment`.

## Decision Log
- Not posted. The five decisions above have no ticket: the request came in through chat. Line for the PR description: "macOS panes start through login(1) (Ghostty-style) for the Last login line; opt out with ~/.hushlogin; login resets HOME/SHELL/USER/LOGNAME from passwd — accepted by the maintainer 2026-12-19."

## Scope Map
Invariant: *on macOS, every production pane that runs the user's default shell starts it under `login(1)` when that is safe. The pane keeps the semantics it had without `login`: the fallback chain, idle vs running, the cwd lookup, and the SIGKILL of a shell that ignores hangup.*

| Path | Status |
|---|---|
| `Pty::spawn_shell` → `spawn_first_shell` → `spawn_prepared_command`. This is every production default-shell pane: first window, `open_window`, new window with cwd, `open_fresh_tab`, `duplicate_active_tab`, `split_active_pane` (all through `src/app/window.rs` `spawn_pane_with_directory`) | in (Task 1) |
| Activation window: `create_activation_window` → `spawn_in_checked` (strict cwd) | in (Task 1, `an_activation_pane_under_login_starts_in_its_directory`; Task 3 e2e item 8) |
| `spawn_first_shell` fallback when the shell fails at exec | in (Task 1). A non-Mach-O shell is never wrapped, and a `login` that cannot exec falls back to a direct exec |
| `Pty::has_running_process` (callers `src/tab.rs:56`, `src/app/tabs.rs:137`, `src/app/inspector.rs:12`) | in (Task 1) |
| `Pty::cwd` (callers `src/tab.rs:47`, `src/app/tabs.rs:72,241`, `src/app/mod.rs:257`, `src/app/window.rs:354,467`, `src/app/pointer.rs:222`) | in (Task 1) |
| Reaping: `ReapOnDrop::drop`, the reader thread in `spawn_reader_using`, `reap_failed_reader` | in (Task 2) |
| Test and benchmark callers of `spawn_shell`: `src/tab.rs:200` (test), `src/terminal/history.rs:1589` (test child), `src/bench.rs:479` (`+bench` spawn latency) | in (Task 1). Tests keep the direct shell through `cfg!(test)`; the benchmark measures the production path including `login`, which is intended |
| Spawn-failure cleanups after a successful exec (`reap_child(pid)` when `pipe`, `dup_cloexec` or writer-thread creation fails in `spawn_prepared_command`) | out (follow-up recorded in `ROADMAP.md` by Task 3: only a pane whose setup fails from resource exhaustion can leave a SIGHUP-ignoring shell) |
| `litty -e` (`spawn_exec`), `spawn_program`, `spawn_command`, bench and test programs | out (user excluded, decision 1) |
| Linux spawn path | out (user excluded, decision 1; `LoginWrapper::for_current_user` returns `None`) |
| Tab tear-off / `create_window_for_tab` | none: these adopt an existing `Pty` and never spawn |
| `RUNNING_SHELL` / `running_shell()` | none: it records the resolved shell path, which does not change |

## Impact Map
| Changed symbol | Caller | Before → after | Status |
|---|---|---|---|
| `spawn_prepared_command` (new last parameter `login: Option<&LoginWrapper>`) | `spawn_first_shell` | Direct exec becomes exec under `login` for a Mach-O shell when a wrapper is given | intended (Task 1, `a_shell_under_login_is_a_login_shell_and_login_gets_flp_and_the_user`) |
| same | `spawn_exec`, `spawn_command`, the two `spawn_prepared_command` tests at pty.rs ~L2146 / ~L2160 | They pass `None` | unchanged (no wrapper given) |
| `spawn_first_shell` (new parameter `login: Option<&LoginWrapper>` before `warn`) | `spawn_shell` | Passes `LoginWrapper::for_current_user()` in production and `None` under `cfg(test)` | intended (Task 1; e2e in Task 3) |
| same | the 4 test call sites (pty.rs ~L1868 `an_account_lock_shell_env_still_consults_the_login_shell`, ~L1878 `spawn_hermetic_login_shell`, ~L1887 `shell_exec_fallback`, ~L1903 `the_passwd_shell_is_looked_up_only_when_the_first_choice_cannot_run`) | They pass `None` | unchanged (hermetic tests must not run the real `login`, which resets `HOME`) |
| `spawn_shell` | tests `src/tab.rs:200` and `src/terminal/history.rs:1589` (the `unusable_shell_env_*` child) | Under `cfg(test)` there is no wrapper, so they keep the direct shell and their temp `HOME` | unchanged (`cfg!(test)` in `spawn_shell`) |
| same | `src/bench.rs:479` (`+bench` spawn latency, a release-binary command) | The measurement now includes `login` (PAM, utmpx) | intended. It is the production path; Task 3 e2e item 9 reports the latency, and `performance.md` is refreshed at the next release per the project release rule |
| `Pty.pid` on macOS default-shell panes now means `login`, not the shell | `has_running_process` | An idle shell under `login` leads its own group (`pgrp != pid`), so without a change it would read as running and the close confirmation would fire wrongly. After: also idle when `pgrp`'s parent is `login` | intended (Task 1, `a_shell_under_login_at_its_prompt_is_not_running`) |
| same | `cwd()` | With an unreadable foreground (setuid, e.g. `sudo`), or a shell that is still in login's group, the fallback `pid_cwd(self.pid)` would read `login`, which gets EPERM or login's start directory. After: the fallback reads `login`'s child, the shell | intended (Task 1, `the_cwd_fallback_under_login_reads_the_shell_not_login`, `the_cwd_of_a_pane_whose_foreground_is_login_reads_the_shell`; e2e item 4) |
| same | `reap_child` / `ChildReaper` / `on_exit(status)` | `login` exits 0 whatever the shell's status (verified). The status only reaches `exec_code_for_pane` (`src/app/window.rs:295`), which ignores it for non-`-e` panes | unchanged for users (pinned by the existing `only_the_exec_pane_passes_on_its_exit_code`; shell panes never run `-e`) |
| same | the SIGKILL safety net in `reap_child` | `login` exits at once on hangup (verified), so the 2 s SIGKILL would reach only `login`. After: the shells recorded in `Pty::drop` get the same 2 s grace and then SIGKILL | intended (Task 2, `a_shell_under_login_that_ignores_hangup_is_killed_when_the_pane_closes`; e2e item 5) |
| same | `resignal_winch` | Signals the foreground group | unchanged (no PID comparison) |
| `Pty` gets an `impl Drop` | code that moves a field out of `Pty` | None found (`grep "let Pty {"` is empty); the compiler rejects such a move from a `Drop` type | unchanged |
| `SHELL` in the fallback shell's environment (macOS, native shell) | `docs/guide/updates-and-cli.md:39-40` | Corrected value → passwd value under `login` | intended (decision 4; doc updated in Task 3) |

## Existing Data & States
- **Panes already open at upgrade:** they keep their direct shell. `Pty` state lives per process and only new spawns change. Nothing persists, so there is nothing to test.
- **An existing `~/.hushlogin`:** `login` stays silent. Checked by e2e item 10, because `login(1)` cannot run hermetically.
- **A `$SHELL` script without `#!`, or with a missing interpreter:** it is never wrapped (`is_mach_o` is false), so today's exec-failure fallback stays. Covered by the existing `a_shell_without_a_shebang_falls_back_when_exec_fails` and `a_shell_with_a_missing_interpreter_falls_back_when_exec_fails`, and by the new `a_script_shell_starts_directly_even_with_login`.
- **A user who exports `BASH_ENV`:** the wrapper's `bash -c` sources it once before it execs the shell (verified, with and without `--posix`). Every non-interactive bash the user runs already does this, so it is accepted and documented in Task 3.

## Global Constraints
- Rules: `/Users/dev/Desktop/litty-terminal/CLAUDE.md` and `/Users/dev/.claude/CLAUDE.md`.
  - The project file's invariants apply: after `fork()` only async-signal-safe calls, with every allocation made before; no blocking I/O under the grid mutex; platform parity; the verification list.
  - The global file covers coding, testing and git.
- Everything the child needs, the login argv included, is built before `fork()`. The child code between `fork` and `execve` does not change.
- Linux CI runs `cargo clippy --all-targets -- -D warnings` (`.github/workflows/ci.yml:93`, matrix `macos-latest, ubuntu-latest`). Items that only macOS constructs carry `#[cfg_attr(not(target_os = "macos"), allow(dead_code))]` plus a comment that gives the reason. Test helpers used only by macOS tests are `#[cfg(target_os = "macos")]`.
- Tests that use `proc_*` APIs or rely on Mach-O are `#[cfg(target_os = "macos")]`.
- No test runs the real `/usr/bin/login`, which resets `HOME` and writes utmpx. `spawn_shell` passes no wrapper under `cfg(test)`. Tests use a fake `login` script (`FAKE_LOGIN`) that, like the real one, stays the shell's parent and dies on hangup. The real login's setuid behaviour, which the fake cannot reproduce, is covered by `process_identity` / `parent_pid` tests against launchd (PID 1, root) and by the e2e checks.
- Verification before each commit checkpoint, run from the worktree root:
  - `cargo check`
  - `cargo check --target x86_64-unknown-linux-gnu`
  - `cargo test` (outside the sandbox: PTY tests need `openpty`, and `proc_pidinfo` on PID 1 needs to be outside it)
  - `cargo clippy --all-targets -- -D warnings`
  - `git diff --check`
- Commits follow the project rule "Commit only when asked": checkpoints say `Ready to commit` and the executor does not run `git commit`. Tasks 1 and 2 form one commit, because Task 1 alone would let a SIGHUP-ignoring shell outlive its pane. Task 3's e2e item 5 runs before that commit is offered.

## Technical Defaults
- **Hardcoded paths:** `/usr/bin/login` and `/bin/bash` are absolute system paths on every supported macOS. `for_current_user` returns `None` when either one is not executable.
- **Only Mach-O shells are wrapped** (thin or universal magic). Under `login`, a failed shell exec happens inside bash, where Litty's exec-status pipe cannot see it.
- **`login` fails to exec:** Litty starts the same shell directly, with no warning.
- **User name:** read with `getpwuid_r(getuid())` (`pw_name`). If the lookup fails, Litty starts the shell directly.
- **Process identity:** the kernel's per-boot unique ID (`p_uniqueid`, `PROC_PIDUNIQIDENTIFIERINFO`) identifies a process. Litty checks it before signalling any process it did not fork, so a reused PID never matches. The start time is not used: `PROC_PIDTBSDINFO` is refused on setuid `login`.
- **Parent PID:** read with `PROC_PIDT_SHORTBSDINFO`, which also works on root-owned processes and uses a stack buffer with no allocation.
- **Allocation:** `child_pids` returns a `Vec`. It runs only in `Pty::drop` and in the `cwd()` fallback; `cwd` is throttled by `Tab::cwd` and is not a hot path.
- **`cfg!(test)` in `spawn_shell`:** the only switch that keeps unit tests off the real `login`. The real wrapper is tested through `for_current_user` and the e2e checks.

## Risks & Rollback
| Risk | Mitigation | Revert |
|---|---|---|
| A universal binary without the host architecture passes `is_mach_o`, fails inside bash, and the pane exits instead of falling back | Rare: system and Homebrew shells are native. Noted in Task 3 docs | revert the branch |
| `login` refuses `-f` at runtime (PAM or MDM policy), so every new pane shows login's error and exits | Verified working on Darwin 27.3; e2e item 1 is the check. Detecting it would need output parsing, so it is out of scope | revert the branch |
| `login` adds latency before the first prompt | e2e item 9 measures it against `main` | revert |
| A shell that ignores SIGHUP survives when pane setup fails after exec (`pipe`, `dup` or the thread) | Resource-exhaustion path only; ROADMAP follow-up (Task 3) | n/a |
| utmpx records per pane (`who` lists every pane) | Accepted (decision 3) | revert |
| No persisted data, API, config or message format changes | — | `git revert` of the commit |

### Task 1: Start default-shell panes under `login(1)` on macOS
Type: feature · Test level: unit + integration (real PTY, fake `login`, real launchd for setuid access)

Files:
- `src/terminal/pty.rs`
  - New items go after `passwd_shell` (~L475).
  - Existing code that changes: `spawn_shell` (~L497–512), `spawn_first_shell` (~L514–566), `spawn_prepared_command` (signature ~L627, argv ~L644–650, `Pty` literal ~L926–935), the `Pty` struct (~L83–101), `has_running_process` / `cwd` (~L942–955).
  - Callers that change: `spawn_exec` (~L597), `spawn_command` (~L620), and the tests at ~L1868, ~L1878, ~L1887, ~L1903, ~L2146 and ~L2160.

Interfaces:
- Produces:
  - `struct LoginWrapper { login: PathBuf, bash: PathBuf, user: OsString }`, with `fn for_current_user() -> Option<Self>` and `fn argv(&self, shell: &OsStr, args: &[CString]) -> Vec<CString>`.
  - `fn is_mach_o(path: &str) -> bool`, `fn parent_pid(pid: libc::pid_t) -> Option<libc::pid_t>`, `fn child_pids(parent: libc::pid_t) -> Vec<libc::pid_t>`.
  - `Pty.under_login: bool`, `fn Pty::shell_pid(&self) -> libc::pid_t`, `fn Pty::fallback_cwd(&self) -> Option<String>`.
- Changes:
  - `spawn_first_shell(…, strict: bool, login: Option<&LoginWrapper>, warn: impl FnOnce(String))`
  - `spawn_prepared_command(…, sh_on_enoexec: bool, login: Option<&LoginWrapper>)`

- [x] **RED: write the tests** at the end of the `tests` module in `src/terminal/pty.rs`. They use `exec_fixture`, `pty_output_contains` and `HERMETIC_LOGIN_ENV`, which already exist there:

```rust
    /// A stand-in for `login(1)`: reports its first two arguments, then runs
    /// the rest as a child and stays its parent, as the real one does. As a
    /// non-interactive `sh` it dies on hangup, also like the real one.
    /// `exit $?` keeps `"$@"` from being the last command, which an `sh`
    /// could exec in place instead of staying the parent.
    #[cfg(target_os = "macos")]
    const FAKE_LOGIN: &str = "#!/bin/sh\nprintf 'fake%s:%s:%s\\n' '-login' \"$1\" \"$2\"\nshift 2\n\"$@\"\nexit $?\n";

    #[cfg(target_os = "macos")]
    fn fake_login_wrapper(login: &std::path::Path) -> LoginWrapper {
        LoginWrapper { login: login.to_path_buf(), bash: "/bin/bash".into(), user: "litty-test-user".into() }
    }

    /// A hermetic login `/bin/sh` pane started under the fake `login`.
    #[cfg(target_os = "macos")]
    fn spawn_under_fake_login(login: &std::path::Path) -> Pty {
        let wrapper = fake_login_wrapper(login);
        let (pty, shell) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |_| {}).expect("spawn /bin/sh under login");
        assert_eq!(shell, "/bin/sh");
        pty
    }

    /// Polls `done` for up to 10 s.
    #[cfg(target_os = "macos")]
    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if done() { return true; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        done()
    }

    #[test]
    fn login_argv_runs_the_shell_through_bash_exec_a() {
        let wrapper = LoginWrapper { login: "/usr/bin/login".into(), bash: "/bin/bash".into(), user: "alice".into() };
        let text = |argv: Vec<CString>| argv.into_iter().map(|a| a.into_string().unwrap()).collect::<Vec<_>>();
        let prefix = ["/usr/bin/login", "-flp", "alice", "/bin/bash", "--noprofile", "--norc", "-c", r#"exec -a "$0" "$@""#];
        let login_shell = text(wrapper.argv(OsStr::new("/bin/zsh"), &[cstr("-zsh")]));
        assert_eq!(login_shell, [&prefix[..], &["-zsh", "/bin/zsh"]].concat());
        // Injected bash keeps its own argv[0] and its arguments after the path.
        let injected = text(wrapper.argv(OsStr::new("/bin/bash"), &[cstr("bash"), cstr("--rcfile"), cstr("/x/litty.bash")]));
        assert_eq!(injected, [&prefix[..], &["bash", "/bin/bash", "--rcfile", "/x/litty.bash"]].concat());
    }

    #[test]
    fn only_mach_o_files_count_as_native_binaries() {
        let (script, _script_cleanup) = exec_fixture("mach-o-script", "#!/bin/sh\nexit 0\n");
        let (empty, _empty_cleanup) = exec_fixture("mach-o-empty", "");
        assert!(!is_mach_o(script.to_str().unwrap()), "a script");
        assert!(!is_mach_o(empty.to_str().unwrap()), "an empty file");
        assert!(!is_mach_o("/nonexistent/litty-shell"), "a missing file");
        if cfg!(target_os = "macos") {
            assert!(is_mach_o("/bin/sh") && is_mach_o("/bin/zsh"), "system shells are Mach-O");
        }
    }

    /// `login` is setuid root: the parent lookup must work on a root-owned
    /// process, which `PROC_PIDTBSDINFO` refuses (EPERM). launchd is one.
    #[cfg(target_os = "macos")]
    #[test]
    fn parent_and_children_are_read_for_root_owned_processes_too() {
        assert_eq!(parent_pid(1), Some(0), "launchd (root) has parent 0");
        // A dedicated parent: the test process's own children are shared by parallel tests.
        // `sh` forks `sleep` (a second command keeps sh from exec'ing it).
        let mut parent = std::process::Command::new("/bin/sh").args(["-c", "/bin/sleep 30; :"]).spawn().expect("spawn sh");
        let sh = parent.id() as libc::pid_t;
        let listed = eventually(|| child_pids(sh).len() == 1);
        let kids = child_pids(sh);
        let parents: Vec<_> = kids.iter().map(|&kid| parent_pid(kid)).collect();
        for &kid in &kids { unsafe { libc::kill(kid, libc::SIGKILL); } }
        parent.kill().ok();
        parent.wait().ok();
        assert!(listed, "the child is listed under its parent");
        assert_eq!(parents, [Some(sh)]);
        assert!(child_pids(-1).is_empty() && parent_pid(-1).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_is_a_login_shell_and_login_gets_flp_and_the_user() {
        let (login, _cleanup) = exec_fixture("fake-login-argv", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        assert!(pty_output_contains(&pty, b"fake-login:-flp:litty-test-user"), "login ran with -flp and the user");
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'zero%s:%s:%s\\n' '' \"$0\" \"$PPID\"\r").ok();
        let expected = format!("zero:-sh:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "a login shell (argv[0] -sh) whose parent is login");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_activation_pane_under_login_starts_in_its_directory() {
        let (login, _cleanup) = exec_fixture("fake-login-strict", FAKE_LOGIN);
        let wrapper = fake_login_wrapper(&login);
        let dir = std::fs::canonicalize(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let (pty, _) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            Some(dir.to_str().unwrap()), None, true, Some(&wrapper), |_| {}).expect("strict spawn under login");
        pty.write(b"printf 'where%s:%s:%s\\n' '' \"$(pwd -P)\" \"$PPID\"\r").ok();
        let expected = format!("where:{}:{}", dir.display(), pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "the strict directory, under login");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_script_shell_starts_directly_even_with_login() {
        let (login, _login_cleanup) = exec_fixture("fake-login-script", FAKE_LOGIN);
        let (script, _script_cleanup) = exec_fixture("script-shell", "#!/bin/sh\nexec /bin/sh\n");
        let wrapper = fake_login_wrapper(&login);
        let (pty, shell) = Pty::spawn_first_shell(Some(script.to_str().unwrap()), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |_| {}).expect("spawn the script shell");
        assert_eq!(shell, script.to_str().unwrap());
        pty.write(b"printf 'self%s:%s\\n' '' \"$$\"\r").ok();
        let expected = format!("self:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "the shell is the pane's own child, not login's");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_login_that_cannot_exec_falls_back_to_the_shell_directly() {
        // Executable but without `#!`: execve fails with ENOEXEC.
        let (login, _cleanup) = exec_fixture("fake-login-noexec", "printf nope\n");
        let wrapper = fake_login_wrapper(&login);
        let mut warning = None;
        let (pty, shell) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |w| warning = Some(w)).expect("spawn /bin/sh directly");
        assert_eq!(shell, "/bin/sh", "the same shell, not the next fallback");
        assert_eq!(warning, None, "$SHELL itself was fine");
        pty.write(b"printf 'self%s:%s\\n' '' \"$$\"\r").ok();
        let expected = format!("self:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "started directly");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_at_its_prompt_is_not_running() {
        let (login, _cleanup) = exec_fixture("fake-login-running", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        pty.write(b"printf 'ready%s:\\n' ''\r").ok();
        assert!(pty_output_contains(&pty, b"ready:"));
        let foreground = unsafe { libc::tcgetpgrp(pty.master.as_raw_fd()) };
        assert_ne!(foreground, pty.pid, "precondition: the interactive shell leads its own group, not login's");
        assert!(!pty.has_running_process(), "an idle shell under login is not a running program");
        pty.write(b"sleep 30\r").ok();
        assert!(eventually(|| pty.has_running_process()), "a foreground job under the shell is a running program");
        pty.write(b"\x03exit\r").ok();
    }

    /// The cwd fallback (unreadable foreground, e.g. setuid `sudo`) reads
    /// the shell, not `login`, whose directory never follows `cd` and which
    /// the kernel refuses to inspect when it is the real setuid one.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cwd_fallback_under_login_reads_the_shell_not_login() {
        let (login, _cleanup) = exec_fixture("fake-login-cwd", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        pty.write(b"cd / && printf 'moved%s:%s\\n' '' \"$$\"\r").ok();
        let shell = eventually(|| pty_output_contains(&pty, b"moved:")).then(|| pty.shell_pid());
        assert_ne!(shell, Some(pty.pid), "precondition: the shell is login's child");
        assert_ne!(pid_cwd(pty.pid).as_deref(), Some("/"), "precondition: login itself did not move");
        assert_eq!(pty.fallback_cwd().as_deref(), Some("/"));
        assert_eq!(pty.cwd().as_deref(), Some("/"), "the foreground path agrees");
        pty.write(b"exit\r").ok();
    }

    /// Without job control the foreground group stays login's, so `cwd()`
    /// goes straight to its fallback: that must read the shell, not login.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cwd_of_a_pane_whose_foreground_is_login_reads_the_shell() {
        let (login, _cleanup) = exec_fixture("fake-login-fg", FAKE_LOGIN);
        let wrapper = fake_login_wrapper(&login);
        let args = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new("cd / && printf 'moved:' && exec /bin/cat")];
        let pty = Pty::spawn_prepared_command(OsStr::new("/bin/sh"), Some(&args), &[], 80, 24, 8, 16, None, None,
            Some(StrictSetup::exec_status().unwrap()), false, Some(&wrapper)).expect("spawn sh under login");
        assert!(pty_output_contains(&pty, b"moved:"));
        let foreground = unsafe { libc::tcgetpgrp(pty.master.as_raw_fd()) };
        assert_eq!(foreground, pty.pid, "precondition: without job control the foreground group is login's");
        assert_ne!(pid_cwd(pty.pid).as_deref(), Some("/"), "precondition: login itself did not move");
        assert_eq!(pty.cwd().as_deref(), Some("/"), "the shell's directory, not login's");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn panes_start_under_usr_bin_login_as_the_current_user() {
        let id = std::process::Command::new("/usr/bin/id").arg("-un").output().expect("run id -un");
        let user = OsStr::from_bytes(id.stdout.trim_ascii_end()).to_os_string();
        assert_eq!(LoginWrapper::for_current_user(),
            Some(LoginWrapper { login: "/usr/bin/login".into(), bash: "/bin/bash".into(), user }));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn panes_on_other_platforms_start_the_shell_directly() {
        assert_eq!(LoginWrapper::for_current_user(), None);
    }
```

  In the same step, add `None` as the new `login` argument just before the `warn` closure at each of the 4 existing `Pty::spawn_first_shell(` test calls (~L1868, ~L1878, ~L1887, ~L1903). Add `None` as the last argument to the 2 `Pty::spawn_prepared_command(` test calls (~L2146, ~L2160).

- [x] **Run, expect FAIL:** `cargo test --bin litty terminal::pty::tests 2>&1 | tail -20`. The new symbols do not exist yet (`LoginWrapper`, `is_mach_o`, `parent_pid`, `child_pids`, `shell_pid`, `fallback_cwd`), and the argument counts of `spawn_first_shell` / `spawn_prepared_command` do not match yet. The compile error is the RED; record its first lines.

- [x] **Implement: new items** after `passwd_shell` in `src/terminal/pty.rs`:

```rust
/// The script bash runs under `login`: exec the shell (`$1`, then its
/// arguments) with `$0` as its argv[0], so no command is built from a path.
const LOGIN_EXEC_SCRIPT: &str = r#"exec -a "$0" "$@""#;

/// `login(1)` starting a pane's shell (macOS), so the pane prints "Last
/// login" and records the session as Terminal.app does: `login -flp <user>
/// <bash> --noprofile --norc -c 'exec -a "$0" "$@"' <argv0> <shell> <args>`.
/// `-f` skips authentication for the invoking user, `-l` keeps the working
/// directory, `-p` the environment (login still resets HOME, SHELL, USER and
/// LOGNAME from passwd). `login` stays the shell's parent, so `Pty.pid` is
/// login's, and it is setuid root. `~/.hushlogin` silences the line.
// Only macOS constructs one; elsewhere `for_current_user` is `None`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoginWrapper {
    login: PathBuf,
    bash: PathBuf,
    user: OsString,
}

impl LoginWrapper {
    /// `/usr/bin/login` for the current user, when it and `/bin/bash` can run.
    #[cfg(target_os = "macos")]
    fn for_current_user() -> Option<Self> {
        let (login, bash) = ("/usr/bin/login", "/bin/bash");
        if !is_executable_file(login) || !is_executable_file(bash) {
            return None;
        }
        // Looked up once: the passwd lookup (NSS, maybe LDAP) must not run per pane.
        static USER: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
        let user = USER.get_or_init(passwd_user_name).clone()?;
        Some(Self { login: login.into(), bash: bash.into(), user })
    }

    #[cfg(not(target_os = "macos"))]
    fn for_current_user() -> Option<Self> {
        None
    }

    /// The argv that runs `shell` (with `args`, `args[0]` its argv[0]) under login.
    fn argv(&self, shell: &OsStr, args: &[CString]) -> Vec<CString> {
        let fixed = [self.login.as_os_str(), OsStr::new("-flp"), self.user.as_os_str(), self.bash.as_os_str(),
            OsStr::new("--noprofile"), OsStr::new("--norc"), OsStr::new("-c"), OsStr::new(LOGIN_EXEC_SCRIPT)];
        let mut argv: Vec<CString> = fixed.iter().map(|s| cstr(s.as_bytes())).collect();
        argv.extend(args.first().cloned());
        argv.push(cstr(shell.as_bytes()));
        argv.extend(args.iter().skip(1).cloned());
        argv
    }
}

/// The current user's name from the passwd database.
#[cfg(target_os = "macos")]
fn passwd_user_name() -> Option<OsString> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = [0 as libc::c_char; 4096];
    let mut out = std::ptr::null_mut();
    // SAFETY: valid buffers; the name is copied out before `buf` goes away.
    let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }.to_bytes();
    (!name.is_empty()).then(|| OsString::from_vec(name.to_vec()))
}

/// Whether `path` is a Mach-O binary (thin or universal), which the kernel
/// runs directly. Only those start under `login`: under it a failed exec
/// happens inside bash, where the exec-status pipe cannot report it, so a
/// script that may fail to exec keeps the direct exec and its fallback.
fn is_mach_o(path: &str) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).is_ok()
        && matches!(magic, [0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0xca, 0xfe, 0xba, 0xbf])
}

/// The parent of `pid`, `None` once it is gone. The short info also works
/// on root-owned processes such as the setuid `login`.
#[cfg(target_os = "macos")]
fn parent_pid(pid: libc::pid_t) -> Option<libc::pid_t> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: a zeroed plain-data struct the kernel fills.
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of `size` bytes.
    let ret = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&mut info as *mut libc::proc_bsdshortinfo).cast::<libc::c_void>(), size)
    };
    (ret == size).then_some(info.pbsi_ppid as libc::pid_t)
}

#[cfg(not(target_os = "macos"))]
fn parent_pid(_pid: libc::pid_t) -> Option<libc::pid_t> {
    None
}

/// The direct children of `parent` (also of the setuid `login`).
#[cfg(target_os = "macos")]
fn child_pids(parent: libc::pid_t) -> Vec<libc::pid_t> {
    // A pane's `login` has one child; the cap only bounds the buffer.
    const MAX_CHILDREN: usize = 64;
    if parent <= 0 {
        return Vec::new();
    }
    let mut pids = [0 as libc::pid_t; MAX_CHILDREN];
    let bytes = std::mem::size_of_val(&pids) as libc::c_int;
    // SAFETY: `pids` is a writable buffer of `bytes` bytes.
    let count = unsafe { libc::proc_listchildpids(parent, pids.as_mut_ptr().cast::<libc::c_void>(), bytes) };
    // Unused slots stay 0, so this is right whether `count` counts PIDs or bytes.
    pids.iter().take(usize::try_from(count).unwrap_or(0).min(MAX_CHILDREN)).copied().filter(|&pid| pid > 0).collect()
}

#[cfg(not(target_os = "macos"))]
fn child_pids(_parent: libc::pid_t) -> Vec<libc::pid_t> {
    Vec::new()
}
```

- [x] **Implement: `spawn_prepared_command`.**
  - Add the last parameter `login: Option<&LoginWrapper>`. Add to its doc comment: "`login`: run the shell under `LoginWrapper`; only `spawn_first_shell` passes one".
  - Directly after the `let args: Vec<CString> = match …;` statement, and before `let mut argv`, insert:

```rust
        // Under `login`, the shell's own argv follows the wrapper's.
        let (path, args) = match login {
            Some(login) => (cstr(login.login.as_os_str().as_bytes()), login.argv(shell, &args)),
            None => (path, args),
        };
```

  - Add this field to `Pty`, after `runs_command`:

```rust
    /// The shell runs under `login` (`LoginWrapper`): `pid` is login's, and
    /// the shell is its direct child.
    under_login: bool,
```

  - In the `Pty { … }` literal, add `under_login: login.is_some(),`.
  - In `spawn_exec` and `spawn_command`, pass `None` as the new last argument.

- [x] **Implement: `spawn_first_shell`.** Add the parameter `login: Option<&LoginWrapper>` after `strict: bool`, and add `let mut login = login;` before `loop`. Replace the head of the `match Self::spawn_prepared_command(…)` and add one arm before the existing exec-failure arm:

```rust
            let wrap = login.filter(|_| is_mach_o(shell));
            match Self::spawn_prepared_command(OsStr::new(shell), None, &extra_env, cols, rows, cell_w, cell_h, cwd.map(Path::new), integration.clone(), Some(setup), false, wrap) {
                Ok(pty) => { /* unchanged */ }
                // `login` itself could not run: start shells directly from now on.
                Err(error) if wrap.is_some() && is_exec_failure(&error) => login = None,
                Err(error) if is_exec_failure(&error) => { /* unchanged */ }
                Err(error) => return Err(error),
            }
```

  Add to its doc comment: "`login`, when given, starts a Mach-O shell under it (see `LoginWrapper`)".

- [x] **Implement: production wiring in `spawn_shell`.** Before the `spawn_first_shell` call, add the lines below, then pass `login.as_ref()` after `strict`:

```rust
        // Unit tests never run the real setuid `login`: it resets HOME and
        // records a session. Fake-login tests call `spawn_first_shell`.
        let login = if cfg!(test) { None } else { LoginWrapper::for_current_user() };
```

- [x] **Implement: `has_running_process`, `cwd` and helpers.** Replace those two bodies and add the helpers in `impl Pty`:

```rust
    pub fn has_running_process(&self) -> bool {
        // SAFETY: `tcgetpgrp` only reads the terminal's foreground group.
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        pgrp > 0 && (self.runs_command || !self.leads_foreground(pgrp))
    }

    pub fn cwd(&self) -> Option<String> {
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if pgrp > 0 && pgrp != self.pid
            && let Some(dir) = pid_cwd(pgrp) {
                return Some(dir);
            }
        self.fallback_cwd()
    }

    /// The pane's own process leads the foreground group `pgrp`: the shell,
    /// or under `login` the shell login started (its direct child; an
    /// interactive shell makes its own group).
    fn leads_foreground(&self, pgrp: libc::pid_t) -> bool {
        pgrp == self.pid || (self.under_login && parent_pid(pgrp) == Some(self.pid))
    }

    /// The shell's PID: under `login` its direct child (login's own PID until
    /// it has forked), else the pane's process.
    fn shell_pid(&self) -> libc::pid_t {
        if !self.under_login {
            return self.pid;
        }
        child_pids(self.pid).first().copied().unwrap_or(self.pid)
    }

    /// The shell's directory, for when the foreground program's cannot be read.
    fn fallback_cwd(&self) -> Option<String> {
        pid_cwd(self.shell_pid())
    }
```

- [x] **Run, expect PASS:** `cargo test --bin litty terminal::pty::tests`, run outside the sandbox. Every new test and every existing pty test passes. If the `precondition` assertion in `a_shell_under_login_at_its_prompt_is_not_running` fails, stop and report NEEDS_CONTEXT: the design assumes the interactive shell leads its own group.

- [x] **Check RED for wiring:** make each temporary revert below on its own, confirm the named test fails, then restore before the next:
  - Revert `leads_foreground` to `pgrp == self.pid`: `a_shell_under_login_at_its_prompt_is_not_running` must fail.
  - Revert `fallback_cwd` to `pid_cwd(self.pid)`: `the_cwd_fallback_under_login_reads_the_shell_not_login` must fail.
  - Revert `cwd()`'s last line to `pid_cwd(self.pid)`: `the_cwd_of_a_pane_whose_foreground_is_login_reads_the_shell` must fail.
  - Remove the new `Err(error) if wrap.is_some() …` arm: `a_login_that_cannot_exec_falls_back_to_the_shell_directly` must fail.

- [x] **Checkpoint:** none. Tasks 1 and 2 are one commit (see Global Constraints).

### Task 2: Kill a shell that `login` orphans when its pane closes
Type: feature · Test level: unit + integration (real PTY, fake `login`, real launchd)

Files: `src/terminal/pty.rs`
- `ReapOnDrop` struct and its `Drop` (~L104–128)
- a new `impl Drop for Pty`
- the reader closure in `spawn_reader_using` (~L1026–1134)
- the `ReapOnDrop` literal in `spawn_prepared_command`
- new helpers next to `child_pids` (Task 1)

Interfaces:
- Consumes (Task 1): `child_pids`, `Pty.under_login`.
- Produces:
  - `struct ProcessIdentity { pid: libc::pid_t, unique_id: u64 }`
  - `fn process_identity(pid) -> Option<ProcessIdentity>`
  - `fn shells_under(login: ProcessIdentity) -> Vec<ProcessIdentity>`
  - `fn kill_if_alive(shells: &[ProcessIdentity]) -> usize` (how many were signalled)
  - `fn kill_orphaned_shells(shells: &[ProcessIdentity])`
  - `struct LoginReap { identity: Option<ProcessIdentity>, shells: Arc<Mutex<Vec<ProcessIdentity>>> }`
  - `ReapOnDrop.login: Option<LoginReap>`

- [x] **RED: write the tests** in the `tests` module:

```rust
    #[cfg(target_os = "macos")]
    #[test]
    fn process_identities_work_for_root_owned_and_reaped_processes() {
        // launchd is root-owned like the setuid `login`: PROC_PIDTBSDINFO
        // is refused there, the unique-ID flavor is not.
        assert!(process_identity(1).is_some(), "a root-owned process has an identity");
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        let identity = process_identity(pid);
        child.kill().ok();
        child.wait().ok();
        let identity = identity.expect("a running child has an identity");
        assert_eq!(identity.pid, pid);
        assert_ne!(identity.unique_id, 0);
        assert_ne!(process_identity(pid), Some(identity), "a reaped child is gone, even if its PID is reused");
        assert_eq!(process_identity(-1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shells_under_lists_only_a_login_that_is_still_the_same_process() {
        // `sh` forks `sleep` (a second command keeps sh from exec'ing it).
        let mut parent = std::process::Command::new("/bin/sh").args(["-c", "/bin/sleep 30; :"]).spawn().expect("spawn sh");
        let pid = parent.id() as libc::pid_t;
        let identity = process_identity(pid).expect("sh is running");
        let found = eventually(|| shells_under(identity).len() == 1);
        let stale = shells_under(ProcessIdentity { pid, unique_id: identity.unique_id.wrapping_add(1) });
        for shell in shells_under(identity) { unsafe { libc::kill(shell.pid, libc::SIGKILL); } }
        parent.kill().ok();
        parent.wait().ok();
        assert!(found, "the live login's child is listed");
        assert!(stale.is_empty(), "a reused PID (another unique ID) lists nothing");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kill_if_alive_never_signals_a_process_with_another_unique_id() {
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        let identity = process_identity(pid).expect("sleep is running");
        let wrong = kill_if_alive(&[ProcessIdentity { pid, unique_id: identity.unique_id.wrapping_add(1) }]);
        let right = kill_if_alive(&[identity]);
        let status = child.wait().expect("wait");
        assert_eq!(wrong, 0, "another unique ID is a different process: not signalled");
        assert_eq!(right, 1);
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGKILL));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_that_ignores_hangup_is_killed_when_the_pane_closes() {
        for with_reader in [false, true] {
            let (login, _login_cleanup) = exec_fixture(&format!("fake-login-hup-{with_reader}"), FAKE_LOGIN);
            let marker = ascii_marker(&format!("hup-shell-{with_reader}"));
            let _marker_cleanup = RemoveOnDrop(marker.clone());
            let pty = spawn_under_fake_login(&login);
            if with_reader {
                pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, |_| {}).expect("spawn reader");
            }
            // `exec sleep` keeps the shell's PID, inherits the ignored SIGHUP
            // and never reads the tty, so it outlives the hangup.
            pty.write(format!("trap '' HUP; echo $$ > '{}'; exec /bin/sleep 60\r", marker.display()).as_bytes()).ok();
            let read_pid = || std::fs::read_to_string(&marker).ok().and_then(|s| s.trim().parse::<libc::pid_t>().ok());
            assert!(eventually(|| read_pid().is_some()), "the shell wrote its PID (reader: {with_reader})");
            let shell = read_pid().unwrap();
            assert_ne!(shell, pty.pid, "precondition: the shell runs under login");
            drop(pty);
            let gone = eventually(|| unsafe { libc::kill(shell, 0) } != 0);
            if !gone { unsafe { libc::kill(shell, libc::SIGKILL); } }
            assert!(gone, "the orphaned shell was killed (reader: {with_reader})");
        }
    }
```

- [x] **Run, expect FAIL:**
  1. Run `cargo test --bin litty terminal::pty::tests 2>&1 | tail -20`. It fails to compile because `ProcessIdentity`, `process_identity`, `shells_under` and `kill_if_alive` do not exist yet.
  2. Add the helpers below, but stub `kill_if_alive` and `kill_orphaned_shells` with empty bodies and `shells_under` with `Vec::new()`. Do the wiring step, then run again.
  3. `a_shell_under_login_that_ignores_hangup_is_killed_when_the_pane_closes` must fail with "the orphaned shell was killed". Record that output, then replace the stubs.

- [x] **Implement: helpers** next to `child_pids`:

```rust
/// `struct proc_uniqidentifierinfo` from `<sys/proc_info.h>` (flavor
/// `PROC_PIDUNIQIDENTIFIERINFO`), which libc does not bind. Unlike
/// `PROC_PIDTBSDINFO`, the kernel answers it for the setuid `login`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcUniqIdentifierInfo {
    p_uuid: [u8; 16],
    p_uniqueid: u64,
    p_puniqueid: u64,
    p_idversion: i32,
    p_orig_ppidversion: i32,
    p_reserve2: u64,
    p_reserve3: u64,
}

#[cfg(target_os = "macos")]
const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

/// A process told apart from a later one that reuses its PID by the kernel's
/// per-boot unique ID.
// Only macOS creates one (`process_identity` is `None` elsewhere).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: libc::pid_t,
    unique_id: u64,
}

#[cfg(target_os = "macos")]
fn process_identity(pid: libc::pid_t) -> Option<ProcessIdentity> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: a zeroed plain-data struct the kernel fills.
    let mut info: ProcUniqIdentifierInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<ProcUniqIdentifierInfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of `size` bytes.
    let ret = unsafe {
        libc::proc_pidinfo(pid, PROC_PIDUNIQIDENTIFIERINFO, 0, (&mut info as *mut ProcUniqIdentifierInfo).cast::<libc::c_void>(), size)
    };
    (ret == size).then_some(ProcessIdentity { pid, unique_id: info.p_uniqueid })
}

#[cfg(not(target_os = "macos"))]
fn process_identity(_pid: libc::pid_t) -> Option<ProcessIdentity> {
    None
}

/// The shells running under `login`, if it is still that same process.
fn shells_under(login: ProcessIdentity) -> Vec<ProcessIdentity> {
    if process_identity(login.pid) != Some(login) {
        return Vec::new();
    }
    child_pids(login.pid).into_iter().filter_map(process_identity).collect()
}

/// SIGKILL each of `shells` that is still the same process; returns how
/// many were signalled.
fn kill_if_alive(shells: &[ProcessIdentity]) -> usize {
    shells.iter()
        .filter(|shell| process_identity(shell.pid) == Some(**shell))
        // SAFETY: plain FFI. The unique-ID check above means a PID reused in
        // between would need a full wrap of the PID space.
        .filter(|shell| unsafe { libc::kill(shell.pid, libc::SIGKILL) } == 0)
        .count()
}

/// `reap_child`'s grace for shells `login` left behind: `login` exits on
/// hangup and orphans a shell that ignores SIGHUP. Wait up to 2 s for them,
/// then SIGKILL the rest.
fn kill_orphaned_shells(shells: &[ProcessIdentity]) {
    for _ in 0..40 {
        if !shells.iter().any(|shell| process_identity(shell.pid) == Some(*shell)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    kill_if_alive(shells);
}

/// What reaping needs to finish off shells that `login` leaves behind.
struct LoginReap {
    /// `login` right after it was forked; a reaped and reused PID never matches.
    identity: Option<ProcessIdentity>,
    /// Recorded by `Pty::drop` before the hangup, taken by whoever reaps.
    shells: Arc<Mutex<Vec<ProcessIdentity>>>,
}
```

  The `ProcUniqIdentifierInfo` fields other than `p_uniqueid` are never read. If clippy flags them, add `#[allow(dead_code)]` on the struct, with the comment "layout mirror of the kernel struct". Assert the size with `#[cfg(target_os = "macos")] const _: () = assert!(std::mem::size_of::<ProcUniqIdentifierInfo>() == 56);`, which is the size the kernel accepts (verified).

- [x] **Implement: wiring.**
  - `ReapOnDrop`: add the field `login: Option<LoginReap>`. In its `Drop`:
    - The failed-reader branch calls `kill_if_alive(&self.login_shells())` before `reap_failed_reader(…)`. There is no grace period: the failed path kills at once.
    - The normal branch calls `kill_orphaned_shells(&self.login_shells())` after `reap_child(self.pid)`.

    Add:

```rust
impl ReapOnDrop {
    fn login_shells(&self) -> Vec<ProcessIdentity> {
        self.login.as_ref().map(|login| std::mem::take(&mut *login.shells.lock())).unwrap_or_default()
    }
}
```

  - In `spawn_prepared_command`, in the `ReapOnDrop { … }` literal: `login: login.map(|_| LoginReap { identity: process_identity(pid), shells: Arc::default() }),`
  - Add `impl Drop for Pty` after `impl Pty`:

```rust
impl Drop for Pty {
    fn drop(&mut self) {
        // Runs before any field drops: the master is still open, so there is
        // no hangup yet and `login` still has its shell as a child.
        if let Some(LoginReap { identity: Some(login), shells }) = &self.reaper.login {
            *shells.lock() = shells_under(*login);
        }
    }
}
```

  - In `spawn_reader_using`, next to `let pid = self.pid;`, add `let login_shells = self.reaper.login.as_ref().map(|login| login.shells.clone());`. After `on_exit(…)` inside the closure, add:

```rust
                // Shells `login` orphaned on hangup get the same grace and SIGKILL.
                if let Some(shells) = login_shells {
                    let shells = std::mem::take(&mut *shells.lock());
                    kill_orphaned_shells(&shells);
                }
```

  - Update the `Pty` doc comment (~L79–82): under `login`, the orphaned shell is killed through `LoginReap`. Update the `reap_child` doc to point at `kill_orphaned_shells` for shells under `login`.

- [x] **Run, expect PASS:** `cargo test --bin litty terminal::pty::tests`, run outside the sandbox. All new and existing pty tests pass.

- [x] **Check RED for wiring:** do each temporary change on its own, confirm the failure, then restore before the next:
  - Remove the `kill_orphaned_shells` call from the reader closure. The `with_reader = true` iteration must fail.
  - Remove it from `ReapOnDrop::drop`. The `with_reader = false` iteration must fail.
  - Remove the body of `impl Drop for Pty`. Both iterations must fail.

- [x] **Verify** — deviated: see checkpoint 1 (homebrew `cargo` has no Linux target; `cargo check --target x86_64-unknown-linux-gnu --all-targets` ran with the rustup 1.100.1 toolchain, clean; Linux clippy is not installed locally, so CI is the first Linux clippy run): run every command in Global Constraints and quote each result. Do not offer the commit yet: Task 3's e2e items 1–5 run first, against the real setuid `login`, which the fake cannot reproduce.

### Task 3: Verification & Docs
Type: docs + verification · `RED: n/a — no executable behavior, checked by a diff review and the e2e check below`

Files: `docs/guide/updates-and-cli.md` (Shell section, L27–45), `README.md` (Highlights bullet "Tabs, windows and splits", L22), `ROADMAP.md` (follow-up entry).

- [x] **End-to-end** — deviated: run by the QA agent (QA 1, QA 2 notes below); GUI-only items stay NOT RUNNABLE and go to the user for a manual check. **(macOS, real app built from this worktree with `cargo run --release`)**. Each item lists its expected evidence:
  1. The first window, Cmd+T and a split each show `Last login: <date> on ttysNNN` above the first prompt.
  2. In a pane, `ps -o pid,ppid,comm -p $$,$PPID` shows `login` as the parent of `-zsh`, and `echo $0` prints `-zsh`.
  3. In a new pane, `echo $TERM_PROGRAM $ZDOTDIR` shows `litty`, and shell integration still works: after `cd /tmp`, a new tab opens in `/tmp`.
  4. Closing an idle tab asks for no confirmation; closing while `sleep 100` runs asks. With shell integration off (`shell-integration = none`), run `cd /tmp && sudo -k && sudo sleep 30` and wait at the password prompt, then split: the new pane opens in `/tmp`, not `$HOME`.
  5. Close a pane that runs `trap '' HUP; exec sleep 300`. Within 3 s, `pgrep -f 'sleep 300'` prints nothing. Note its `ttysNNN` first: after the close, `who` no longer lists that tty. If it still does, report it; that is not a blocker.
  6. `exit 3` in a pane: the pane closes as before, and the window stays open when other panes exist.
  7. `litty -e /bin/echo hi` shows no `Last login`.
  8. `cd /tmp && litty +reuse` from another terminal opens a window whose pane shows `Last login` and whose `pwd` is `/tmp`.
  9. Time from Cmd+T to the prompt, against `main`, 5 runs each. Report what was measured; there is no threshold, the user judges it.
  10. `touch ~/.hushlogin`, then a new tab shows no `Last login`. Afterwards run `rm ~/.hushlogin`, but only if the file did not exist before the check.

  User check 2026-12-19: the GUI-only e2e items (Last login in Cmd+T and split, close confirmation, HUP-ignoring pane close) were tested by the user in the real app and reported OK.
- [x] **Checkpoint for Tasks 1 + 2** (only after e2e items 1–5 pass): `Ready to commit: src/terminal/pty.rs — "feat(pty): start macos shells under login for the last login line"`. The body explains the wrapper, `~/.hushlogin`, the HOME/SHELL reset, the setuid-safe identity, and the orphan safety net.

- [x] **Docs:** in `docs/guide/updates-and-cli.md`, replace the sentence "The fallback shell also gets the corrected `SHELL` value." with "The fallback shell also gets the corrected `SHELL` value (except a native shell on macOS, see below)." Then, after the paragraph that ends "…not the unusable `$SHELL`.", add:

```markdown
On macOS, a new pane starts a native (Mach-O) shell through `login(1)`
(`/usr/bin/login -flp`), as Terminal.app and Ghostty do, so it prints
`Last login: …` and appears in `who` / `last`. Create `~/.hushlogin` to
hide the line. `login` sets `HOME`, `SHELL`, `USER` and `LOGNAME` from the
passwd database, so such a shell sees your passwd `SHELL`, and the short
`bash -c` that starts it reads `$BASH_ENV` if you export one. A shell
script set as `$SHELL`, and programs run with `litty -e`, start directly.
A native shell that cannot run on this Mac (a universal binary without its
architecture) makes the new pane exit instead of falling back.
```

  - `README.md`: in the "Tabs, windows and splits" bullet, change the first sentence to "**Tabs, windows and splits** that inherit the working directory; on macOS each new pane starts through `login(1)` and shows `Last login` (silence it with `~/.hushlogin`)."
  - `ROADMAP.md`: add a follow-up entry to its open-items list, matching the file's format: "pty: a shell under `login` that ignores SIGHUP is not killed when pane setup fails after exec (`pipe` / `dup` / writer thread) or when the reader stops on a reply failure while the pane lives (`reap_child` then SIGKILLs only `login`)".

- [x] **Final gate** (global `CLAUDE.md` "Before reporting done"): read the full `git diff`, untracked files included. Run `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings` and `git diff --check`, and quote each result.

- [x] **CI note** (goes into the PR description): the new tests are `#[cfg(target_os = "macos")]` and run in the `macos-latest` job of `.github/workflows/ci.yml` (`cargo test`). On Linux only `panes_on_other_platforms_start_the_shell_directly`, `login_argv_runs_the_shell_through_bash_exec_a` and `only_mach_o_files_count_as_native_binaries` run. Whether GitHub's macOS runners allow `proc_pidinfo` on PID 1 is not verified; the PR states this.

  QA 1 at 333fc57ff770f1decfcaeba89c465b8b73b3d6ef: PASS 3 / FAIL 0 / NOT RUNNABLE 7
  - NOT RUNNABLE 1, 4, 5, 6, 9 (and the GUI parts of 3, 10): the QA agent cannot see the screen or send keys (screencapture fails, TIOCSTI denied). Process-level evidence for 1, 3, 8: panes run `/usr/bin/login -flp dev … -zsh /bin/zsh` with `-zsh` as login's child and foreground group; `who` lists the ttys; the replica argv prints `Last login`.
  QA 2 at c111a780a6be2146293f6c9788f6fa58235c5d4a: PASS 5 / FAIL 0 / NOT RUNNABLE 1
  - NOT RUNNABLE 6 (GUI-only: visual Last login in Cmd+T/split, close confirmation, sudo cwd, HUP-ignoring pane close, exit 3, latency): no screen capture or key injection in this environment.
- [x] **Checkpoint:** `Ready to commit: docs/guide/updates-and-cli.md README.md ROADMAP.md docs/plans/2026-12-19-macos-last-login.md — "docs(pty): document the macos login wrapper and last login line"`.

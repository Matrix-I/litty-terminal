# Linux P1 Fixes Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close four Linux P1 items of the [full-test fix backlog](2026-11-26-full-test-fix-backlog.md): paste C1 filtering (line 533 on `origin/main`), dialog failure detection (523), confirm-close without a dialog (521, also closes 594), and account-lock passwd shells (215). Line numbers drift; find items by their text.
**Architecture:** no new module; changes stay in `src/paste.rs`, `src/platform/linux/dialog.rs`, `src/app/tabs.rs`, `src/terminal/pty.rs`. No ADR.
**Tech Stack:** Rust (edition per `Cargo.toml`), zenity as the Linux dialog tool.
**Branch:** `fix/linux-p1`, worktree `/home/linh-nguyen/Desktop/litty-linux-p1` from `origin/main` (`1fde115`).

## Confirmed Requirements
- 548: when no confirmation dialog can be shown (zenity missing, or it fails to open), the close/quit **goes ahead** and Litty shows a one-time-per-process notice. A zenity that ran and returned Cancel still blocks the close. (user, 2026-12-02)
- 560: it is a bug; `paste_payload` strips **every C1 control** U+0080..=U+009F (ESC already stripped). C0 controls other than ESC are kept (tab, Ctrl characters). (user, 2026-12-02)
- 550: a zenity that runs but cannot show its dialog counts as "no dialog" (same path as a missing zenity: paste cancelled with the existing one-time notice). (delegated: follows `paste_decision`'s contract, "`ask` returns `None` when no dialog can be shown")
- 215: account-lock shells (basename `nologin` or `false`) are never started in a pane, whether they come from passwd or `$SHELL`; a rejected `$SHELL` is reported as today. (delegated)
- Scope: `litty -e` (225) gets its own plan on `feat/exec-arg`; 571 (wl-paste deadline) is reproduce-first, not planned. (user, 2026-12-02)

## Decision Log
Not posted: no external ticket system; the backlog file is the tracker. Each decision goes in the backlog status line (Task 5) and the PR description:
- Close without a dialog → close + one-time notice (user, 2026-12-02).
- Paste → strip every C1, keep C0 (user, 2026-12-02).
- Failing zenity → no dialog, detected by GTK's stderr (delegated).
- Account-lock shells skipped by basename (delegated).
- Scope: `-e` separate plan, 571 reproduce first (user, 2026-12-02).

## Scope Map
Invariants:
1. Pasted text never reaches the PTY with an 8-bit C1 control or ESC.
2. A confirmation that cannot be shown never silently decides: paste cancels with a notice; close goes ahead with a notice.
3. A pane never starts an account-lock shell when another shell is usable.

| Path | In / out |
|---|---|
| Clipboard paste `A::Paste` (`src/app/actions.rs:171-184`) → `paste_payload` | in (Task 1) |
| `paste_text` (`actions.rs:224-238`: primary paste, IME `CommitTarget::Paste` in `src/app/ime.rs:61`) → `paste_payload` | in (Task 1) |
| Dropped file paths (`src/app/window_event.rs:115-122`) → `paste_payload` | in (Task 1): a file name with a C1 character loses it, as with ESC today |
| History insert (`search_ui.rs:27`, `window_event.rs:349`) → `history_insert_payload` | out: already strips every `is_control()` char, C1 included (`src/paste.rs:164`) |
| IME typed commit (`ime.rs:67`) | out: `ime_commit_is_paste` already routes any C1 to the paste path (`src/paste.rs:57`) |
| Keyboard input (`keyboard.rs:74`, `window_event.rs:531`, `actions.rs:98`) | out: the user's own key bytes, not pasted text |
| Multi-line paste confirm `confirmed_paste` → `platform::confirm_if_available` | in (Task 2) |
| Update dialog `alert_choice` (`src/app/user_event.rs:145`) → `run_choice` | in (Task 2, impact only): a failed zenity already resolves to the last button; unchanged |
| `confirm_close` callers: tab close `tabs.rs:175`, pane close `tabs.rs:268`, window close `window_event.rs:55` and `:397`, quit `src/app/mod.rs:248` | in (Task 3), all through the one function |
| macOS `confirm_close` path (`platform::confirm`, NSAlert) | out (follow-up: none needed; NSAlert always shows) |
| `resolve_shell` candidates and the `needs_passwd` pre-check in `Pty::spawn_first_shell` (`src/terminal/pty.rs:357-367`, `:440-446`) | in (Task 4) |
| `history.rs` / `ai_bridge.rs` shell readers (`pty::running_shell`) | out: they read the shell that actually started, so they follow Task 4 |
| Test helper `documented_fallback_shell` (`src/terminal/history.rs:1544-1552`) and the Shell section of `docs/guide/updates-and-cli.md:25-37` | in (Task 4): they restate the fallback rule |
| 571 wl-paste deadline | out (follow-up: reproduce on a real X11 session first) |
| 225 `litty -e` | out (follow-up: separate plan `feat/exec-arg`) |

## Impact Map
| Changed symbol | Caller | Before → after | Verdict |
|---|---|---|---|
| `paste_payload` (`src/paste.rs:24`) | `actions.rs:182`, `:235`, `window_event.rs:121` | C1 other than U+009B passed → stripped | intended (Task 1 test) |
| `paste_payload` | `src/bench.rs:813` paste-security check | input has no C1; result unchanged | unchanged (no C1 in its input) |
| `run_choice` (`src/platform/linux/dialog.rs:17`) | `confirm_if_available` → `confirmed_paste` | zenity exit 1 + "open display" on stderr: `Some(false)` (silent Cancel) → `None` (cancel + notice) | intended (Task 2 tests) |
| `run_choice` | `alert_choice` (update dialog) | failed display: index of last button → `None` → `unwrap_or(last)` = same | unchanged (same index; Task 2 test pins it) |
| `run_choice` | exit codes other than 0/1, or killed by a signal | Cancel → `None` | intended: no dialog decided |
| `confirm_close` (`src/app/tabs.rs:105`) | 5 callers above | Linux no zenity: close, silent → close + one notice; zenity failed to open: refuse (user stuck) → close + notice; real Cancel: refuse (unchanged) | intended (Task 3 tests) |
| `resolve_shell` (`src/terminal/pty.rs:357`) | `Pty::spawn_first_shell` loop (`pty.rs:452`) | passwd/`$SHELL` `nologin`/`false` chosen → skipped | intended (Task 4 tests) |
| fallback rule | `history.rs` test helper `documented_fallback_shell` | predicts `nologin` on a host whose passwd shell is locked → predicts the shell that runs | intended (Task 4 updates it) |
| Linux close dialog args | `confirm_close` → `zenity_args` | no `--no-markup`/`--cancel-label`, stderr inherited → `--no-markup`, `--cancel-label Cancel`, stderr captured | intended (side effect of reusing `confirm_if_available`; static text, no visible change) |
| Shared code on macOS | Tasks 1 and 4 (`paste.rs`, `pty.rs`) also build on macOS | same rule there | intended; compiled, linted and tested by the macOS CI job (`.github/workflows/ci.yml`), not on this host |

## Existing Data & States
- Configs with `paste-confirm` / `confirm-close-surface` set: no format change; behavior per Confirmed Requirements.
- Users whose `$SHELL` is an account-lock shell (e.g. `sudo -u svc litty`): previously a pane exited at once; now they get the passwd shell or `/bin/bash`, and the rejected `$SHELL` is reported (existing `rejected` path). Covered by Task 4 tests.
- No persisted data changes.

## Global Constraints
- Rules: `CLAUDE.md` in the worktree (project) and `~/.claude/CLAUDE.md` (global). Linux only; macOS items go to the backlog.
- Build in the worktree with its own `target/` (never `--target-dir` to the main checkout).
- Verification (project CLAUDE.md): `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
- Commit policy: commit only when the user asks. Each task ends with `Ready to commit: <files> — "<message>"`; one commit per backlog item.
- No new dependencies. No grid Mutex held across the new code (none of it touches the grid).

## Technical Defaults
- Dialog failure detection: zenity exits 1 for both Cancel and a display failure; only GTK's stderr tells them apart ("cannot open display" in GTK 3, "Failed to open display" in GTK 4, matched case-insensitively as `open display`). `Command::output` already captures stderr. Any exit code other than 0/1, or death by signal, also counts as no dialog. Reproduced 2026-12-02 with zenity 4.2.1: `env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR=/nonexistent zenity --question` prints `Gtk-WARNING **: Failed to open display`, exit 1.
- Account-lock shells by basename (`nologin`, `false`) rather than `/etc/shells`: `/etc/shells` often misses user-installed shells (e.g. a Nix fish), which would then be rejected.
- Close notice via `crate::platform::process::show_notification` (not `notify_pane`): the pane is about to be closed, so a click-through target would be gone.

## Risks & Rollback
- A localized or future GTK message without "open display" → falls back to today's behavior (Cancel), never worse. Revert: Task 2 commit.
- Pasting text that legitimately contains C1 characters (rare: mis-decoded Latin-1) now drops them. Accepted by the user. Revert: Task 1 commit.
- Close goes ahead without a dialog (documented change in `docs/guide/installation.md`). Revert: Task 3 commit.
- Each task is one commit; any can be reverted alone.

### Task 1: Strip every C1 control from pasted text (backlog: `paste_payload` strips only ESC)
Type: feature · Files: `src/paste.rs:1-4` (module doc), `:18-47` (`paste_payload`), tests at `:283-322` · Interfaces: `paste_payload(text: &str, bracketed: bool) -> Vec<u8>` unchanged signature · Test level: unit

- [x] Add to `mod tests` in `src/paste.rs`:
```rust
    #[test]
    fn paste_strips_every_c1_control() {
        for c in '\u{80}'..='\u{9f}' {
            let text = format!("a{c}b");
            assert_eq!(paste_payload(&text, false), b"ab", "U+{:04X}", c as u32);
            assert_eq!(paste_payload(&text, true), b"\x1b[200~ab\x1b[201~", "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn paste_keeps_unicode_next_to_the_c1_range() {
        // U+00A0 (NBSP) and U+007E are outside U+0080..=U+009F.
        assert_eq!(paste_payload("~\u{a0}é", false), "~\u{a0}é".as_bytes());
        // C0 other than ESC is kept: tab, Ctrl+C, DEL.
        assert_eq!(paste_payload("a\tb\x03c\x7f", false), b"a\tb\x03c\x7f");
    }
```
- [x] Run `cargo test paste_strips_every_c1_control` — expect FAIL at `U+0080` (left `[97, 194, 128, 98]`, right `[97, 98]`). `paste_keeps_unicode_next_to_the_c1_range` passes already (pins the range bound and that C0 is kept).
- [x] In `paste_payload` replace `'\x1b' | '\u{9b}' => {}` with `'\x1b' | '\u{80}'..='\u{9f}' => {}`. Update the doc comment: "ESC and every 8-bit C1 control (U+0080..=U+009F, CSI, OSC, DCS, …) are stripped so …", and the module doc line 3-4: "`paste_payload` strips ESC and C1 controls so pasted text cannot terminate bracketed paste (`\x1b[201~`) early or start an escape sequence."
- [x] Run `cargo test paste::` — expect PASS (all paste tests, including `paste_strips_escape_and_c1_csi_but_keeps_unicode`).
- [x] Ready to commit: `src/paste.rs` (without the `NO_DIALOG_BODY` hunk) — "fix(paste): strip every c1 control from pasted text"

### Task 2: Treat a zenity that cannot open a display as no dialog (backlog: a zenity that runs but fails)
Type: feature · Files: `src/platform/linux/dialog.rs:15-23` (`run_choice`), tests in the same file · Interfaces: Produces `fn dialog_was_shown(status: std::process::ExitStatus, stderr: &str) -> bool` (private); `run_choice` signature unchanged (`Option<usize>`) · Test level: unit + process (real child)

- [x] Add to `mod tests` in `src/platform/linux/dialog.rs`:
```rust
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_display_failure_is_not_a_cancel() {
        let exit1 = std::process::ExitStatus::from_raw(1 << 8);
        assert!(!dialog_was_shown(exit1, "(zenity:1): Gtk-WARNING **: 23:12:38.021: Failed to open display\n"));
        assert!(!dialog_was_shown(exit1, "Gtk-WARNING **: cannot open display: :9\n"));
        // GTK prints accessibility-bus noise even when the dialog was shown and cancelled.
        assert!(dialog_was_shown(exit1, "Gtk-CRITICAL **: Unable to connect to the accessibility bus\n"));
        assert!(dialog_was_shown(exit1, ""));
        assert!(dialog_was_shown(std::process::ExitStatus::from_raw(0), ""));
    }

    #[test]
    fn unexpected_exits_are_not_answers() {
        assert!(!dialog_was_shown(std::process::ExitStatus::from_raw(255 << 8), ""));
        assert!(!dialog_was_shown(std::process::ExitStatus::from_raw(libc::SIGKILL), ""));
    }

    #[test]
    fn a_dialog_tool_that_fails_to_open_is_reported_as_missing() {
        use std::os::unix::fs::PermissionsExt;
        // Next to the test binary: a `noexec` /tmp cannot stop it running.
        let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let path = dir.join(format!("litty-dialog-nodisplay-{}", std::process::id()));
        struct Remove(std::path::PathBuf);
        impl Drop for Remove { fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); } }
        let marker = dir.join(format!("litty-dialog-nodisplay-{}.ran", std::process::id()));
        let _remove_marker = Remove(marker.clone());
        // The marker proves the script ran: an exec failure (e.g. ETXTBSY) must not pass the test.
        std::fs::write(&path, format!("#!/bin/sh\n: > '{}'\necho 'Gtk-WARNING **: Failed to open display' >&2\nexit 1\n", marker.display())).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _remove = Remove(path.clone());
        assert_eq!(run_choice(path.to_str().unwrap(), "t", "x", &["Paste", "Cancel"]), None);
        assert!(marker.exists(), "the dialog script must have run");
        // The update dialog keeps resolving a failure to its last button.
        assert_eq!(run_choice(path.to_str().unwrap(), "t", "x", &UPDATE).unwrap_or(UPDATE.len() - 1), 2);
    }
```
- [x] Run `cargo test dialog::tests` — expect FAIL to compile (`dialog_was_shown` not found). Then add a stub `fn dialog_was_shown(_: std::process::ExitStatus, _: &str) -> bool { true }` and rerun: expect `a_display_failure_is_not_a_cancel` and `unexpected_exits_are_not_answers` to FAIL (`assertion failed: !dialog_was_shown(...)`) and `a_dialog_tool_that_fails_to_open_is_reported_as_missing` to FAIL (`left: Some(1), right: None`).
- [x] Replace the stub and update `run_choice` — deviated (checkpoint 1): a zenity killed by a signal counts as a shown Cancel, not as no dialog, so killing the dialog never closes a tab and the kill-to-cancel e2e case (docs/validation/2026-11-23-full-test-issues.md:156) holds; exit codes other than 0/1 stay "no dialog". Test renamed `unexpected_exit_codes_are_not_answers_but_a_kill_is_a_cancel`.
```rust
/// `None` when the dialog tool cannot be started at all (not installed or
/// not executable) or ran without showing its dialog, so a caller can tell
/// that apart from a Cancel.
fn run_choice(bin: &str, title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(zenity_args(title, text, buttons));
    cmd.stdout(std::process::Stdio::piped());
    let out = cmd.output().ok()?;
    if !dialog_was_shown(out.status, &String::from_utf8_lossy(&out.stderr)) {
        return None;
    }
    Some(choice_index(out.status.success(), &String::from_utf8_lossy(&out.stdout), buttons))
}

/// zenity exits 1 both for Cancel and when GTK cannot open a display; only
/// GTK's message on stderr tells them apart ("cannot open display" in GTK 3,
/// "Failed to open display" in GTK 4). Any other exit, or a signal, means no
/// answer was given.
fn dialog_was_shown(status: std::process::ExitStatus, stderr: &str) -> bool {
    match status.code() {
        Some(0) => true,
        Some(1) => !stderr.to_ascii_lowercase().contains("open display"),
        _ => false,
    }
}
```
- [x] Run `cargo test dialog::tests` — expect PASS, including the existing `a_dialog_tool_that_runs_returns_the_choice` (`/bin/false` exits 1 with empty stderr → `Some(1)`).
- [x] Ready to commit: `src/platform/linux/dialog.rs` (without the `confirm` removal and its doc-comment hunk) and the `NO_DIALOG_BODY` hunk of `src/paste.rs` — "fix(linux): treat a zenity that cannot open a display as no dialog" — deviated (whole-branch review): split by hunk so every commit builds

### Task 3: Close without a dialog goes ahead with a one-time notice (backlog: Linux `confirm_close` without zenity; `confirm_close` runs zenity itself)
Type: feature · Files: `src/app/tabs.rs:11-15` (imports), `:104-127` (`confirm_close`), tests in `mod tests` (`:417`); `docs/guide/installation.md:28-30`, `:76-80` · Interfaces: `confirm_close` signature unchanged; Produces `fn confirm_close_with<'a>(cfg: &config::Config, panes: impl Iterator<Item = &'a Pane>, what: &str, ask: impl FnOnce(&str, &str, &str) -> Option<bool>, on_no_dialog: impl FnOnce()) -> bool`; Consumes `platform::confirm_if_available` (Linux, Task 2), `crate::paste::take_once`, `crate::platform::process::show_notification` · Test level: unit

- [x] Add to `mod tests` in `src/app/tabs.rs`:
```rust
    fn always_ask() -> config::Config {
        config::Config { confirm_close_surface: config::ConfirmClose::Always, ..Default::default() }
    }

    #[test]
    fn close_goes_ahead_and_explains_when_no_dialog_can_be_shown() {
        let mut noticed = 0;
        assert!(confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| None, || noticed += 1));
        assert_eq!(noticed, 1);
    }

    #[test]
    fn a_shown_dialog_decides_and_no_notice_is_given() {
        let mut noticed = 0;
        assert!(!confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| Some(false), || noticed += 1));
        assert!(confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| Some(true), || noticed += 1));
        assert_eq!(noticed, 0);
    }

    #[test]
    fn close_dialog_names_what_is_closed() {
        let mut asked = None;
        confirm_close_with(&always_ask(), std::iter::empty(), "Litty", |t, x, b| { asked = Some((t.to_string(), x.to_string(), b.to_string())); Some(true) }, || {});
        assert_eq!(asked, Some(("Quit Litty?".into(), "The terminal will be closed.".into(), "Quit".into())));
    }
```
- [x] Run `cargo test tabs::tests` — expect FAIL to compile (`confirm_close_with` not found). Add a stub `confirm_close_with` with the signature below whose body is today's logic ending in `ask(&title, text, button).unwrap_or(false)` (no `on_no_dialog` call, i.e. today's failing-zenity behavior) and rerun: expect `close_goes_ahead_and_explains_when_no_dialog_can_be_shown` to FAIL (`assertion failed: confirm_close_with(...)`).
- [x] Replace `confirm_close` (`tabs.rs:104-127`) with — deviated (checkpoint 1): `platform::confirm_if_available` on both platforms (no cfg split; macOS already returns `Some(confirm(..))`), `notice_once(flag, show)` extracted with its own test, and the now-dead `platform::confirm` export (`src/platform/mod.rs`) plus the Linux `confirm` twin removed (macOS clippy would flag the unused import); after the whole-branch review both notice bodies say "could not show a confirmation dialog (zenity is missing or cannot open a window)" instead of "found no confirmation dialog (zenity)":
```rust
/// Title of the notice shown once when a close went ahead without a dialog.
const CLOSE_NO_DIALOG_TITLE: &str = "Closed without confirmation";
/// Body of that notice.
const CLOSE_NO_DIALOG_BODY: &str = "Litty found no confirmation dialog (zenity), so it closed without asking. Install zenity, or set `confirm-close-surface = false` in ~/.litty/config to close without asking.";
/// Set once the close notice was shown in this process.
static CLOSE_NO_DIALOG_NOTICE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ask before closing `panes` per `confirm-close-surface`; `true` = go ahead.
pub(super) fn confirm_close<'a>(cfg: &config::Config, panes: impl Iterator<Item = &'a Pane>, what: &str) -> bool {
    #[cfg(target_os = "macos")]
    let ask = |title: &str, text: &str, button: &str| Some(platform::confirm(title, text, button));
    #[cfg(not(target_os = "macos"))]
    let ask = platform::confirm_if_available;
    confirm_close_with(cfg, panes, what, ask, || {
        if crate::paste::take_once(&CLOSE_NO_DIALOG_NOTICE) {
            eprintln!("litty: {CLOSE_NO_DIALOG_TITLE}: {CLOSE_NO_DIALOG_BODY}");
            crate::platform::process::show_notification(CLOSE_NO_DIALOG_TITLE, CLOSE_NO_DIALOG_BODY);
        }
    })
}

/// `confirm_close` with the dialog and the notice injected. A dialog that
/// cannot be shown (`ask` returns `None`) never traps the user: the close
/// goes ahead and `on_no_dialog` explains it.
fn confirm_close_with<'a>(
    cfg: &config::Config, mut panes: impl Iterator<Item = &'a Pane>, what: &str,
    ask: impl FnOnce(&str, &str, &str) -> Option<bool>, on_no_dialog: impl FnOnce(),
) -> bool {
    use config::ConfirmClose;
    if cfg.confirm_close_surface == ConfirmClose::Never {
        return true;
    }
    let running = panes.any(|p| p.pty.has_running_process());
    if !running && cfg.confirm_close_surface == ConfirmClose::Running {
        return true;
    }
    let text = if running { "A program is still running. Closing will end it." } else { "The terminal will be closed." };
    let (title, button) = match what {
        "Litty" => ("Quit Litty?".to_string(), "Quit"),
        _ => (format!("Close {what}?"), "Close"),
    };
    match ask(&title, text, button) {
        Some(answer) => answer,
        None => {
            on_no_dialog();
            true
        }
    }
}
```
  Remove `#[cfg(target_os = "linux")] use crate::platform::process::system_bin;` (`tabs.rs:13-14`) if `grep -n system_bin src/app/tabs.rs` shows no other use (verified 2026-12-02: only line 123). `crate::paste::take_once` is `pub(crate)` (`src/paste.rs:140`). The macOS branch keeps today's NSAlert behavior; it is not compiled on this host (report as unverified).
- [x] Run `cargo test tabs::tests` — expect PASS.
- [x] Docs, `docs/guide/installation.md`:
  - Line 30: replace "Without it, a multi-line paste is cancelled and Litty says why once; `paste-confirm = false` pastes without asking." with "Without it, a multi-line paste is cancelled and closing a running program goes ahead without asking; Litty says why once for each. `paste-confirm = false` pastes without asking; `confirm-close-surface = false` closes without asking."
  - Lines 79-80: replace "and closing a running program does not ask first." with "and closing a running program goes ahead without asking (with a one-time notice; set `confirm-close-surface = false` to close without asking)."
  - Check: `grep -n 'does not ask first' docs/guide/installation.md` prints nothing; `git diff docs/guide/installation.md` reads correctly.
- [x] Ready to commit: `src/app/tabs.rs docs/guide/installation.md src/platform/mod.rs` and the `confirm` removal hunks of `src/platform/linux/dialog.rs` — "fix(linux): close with a one-time notice when no dialog can be shown"

### Task 4: Never start an account-lock shell in a pane (backlog: `resolve_shell` takes `nologin`)
Type: feature · Files: `src/terminal/pty.rs:353-367` (`resolve_shell`), `:440-446` (`needs_passwd` in `spawn_first_shell`), tests at `:1197-1240` and near `:1650`; `src/terminal/history.rs:1544-1552` (`documented_fallback_shell`); `docs/guide/updates-and-cli.md:27-37` · Interfaces: Produces `pub(super) fn is_account_lock_shell(path: &str) -> bool`; `resolve_shell` signature unchanged · Test level: unit + PTY integration + e2e (Task 5)

- [x] Add to `mod tests` in `src/terminal/pty.rs` (after `an_unset_shell_env_keeps_the_platform_default_silently`):
```rust
    #[test]
    fn an_account_lock_login_shell_is_skipped() {
        let ok = |p: &str| p != "/nonexistent/shell";
        for lock in ["/usr/sbin/nologin", "/sbin/nologin", "/bin/false", "/usr/bin/false"] {
            let c = resolve_shell(Some("/nonexistent/shell"), Some(lock), ok);
            assert_eq!(c.path, DEFAULT_SHELL, "{lock}");
            assert_eq!(c.rejected.as_deref(), Some("/nonexistent/shell"));
        }
    }

    #[test]
    fn an_account_lock_shell_env_is_rejected_and_reported() {
        let c = resolve_shell(Some("/usr/sbin/nologin"), Some("/usr/bin/zsh"), |_| true);
        assert_eq!(c.path, "/usr/bin/zsh");
        assert_eq!(c.rejected.as_deref(), Some("/usr/sbin/nologin"));
    }

    #[test]
    fn only_exact_account_lock_names_count() {
        assert!(is_account_lock_shell("/usr/sbin/nologin"));
        assert!(is_account_lock_shell("/bin/false"));
        assert!(!is_account_lock_shell("/usr/bin/falsehood"));
        assert!(!is_account_lock_shell("/opt/nologin-tools/bash"));
        assert!(!is_account_lock_shell("/bin/bash"));
    }
```
- [x] Add next to `shell_exec_fallback` — deviated (checkpoint 2): the passwd closure returns a distinct `login` fixture so the test also fails without `/bin/bash`; (after `HERMETIC_LOGIN_ENV`, `pty.rs:~1650`), so the `needs_passwd` pre-check is pinned with a real spawn:
```rust
    #[test]
    fn an_account_lock_shell_env_still_consults_the_login_shell() {
        use std::os::unix::fs::PermissionsExt;
        // An executable named `nologin` next to the test binary, so the
        // pre-check sees a runnable file whatever the host has installed.
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("litty-lock-{}", std::process::id()));
        struct RemoveDir(std::path::PathBuf);
        impl Drop for RemoveDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
        std::fs::create_dir_all(&dir).unwrap();
        let _remove = RemoveDir(dir.clone());
        let lock = dir.join("nologin");
        std::fs::write(&lock, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o755)).unwrap();
        let lock = lock.to_str().unwrap().to_string();
        let mut warning = None;
        let (pty, shell) = Pty::spawn_first_shell(Some(&lock), || Some("/bin/sh".into()), &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, |w| warning = Some(w)).expect("spawn a shell");
        pty.write(b"exit\r").ok();
        assert_eq!(shell, "/bin/sh", "the passwd shell must be consulted");
        assert_eq!(warning.as_deref(), Some(format!("litty: SHELL={lock} cannot be executed; starting /bin/sh").as_str()));
    }
```
- [x] Run `cargo test account_lock` — expect FAIL to compile (`is_account_lock_shell` not found); after a stub returning `false`, expect FAIL: `an_account_lock_login_shell_is_skipped` (`left: "/usr/sbin/nologin", right: "/bin/bash"`), `an_account_lock_shell_env_is_rejected_and_reported`, `only_exact_account_lock_names_count` (`assertion failed: is_account_lock_shell(...)`), and `an_account_lock_shell_env_still_consults_the_login_shell` (the `nologin` fixture exits 1 at once, so the spawn reports it or `shell` is not `/bin/sh`).
- [x] Implement:
```rust
/// Shells an administrator sets to lock an account: they exit at once, so a
/// pane must never start one while another shell is usable.
pub(super) fn is_account_lock_shell(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some("nologin" | "false"))
}
```
  In `resolve_shell`, change the search to `.find(|p| !is_account_lock_shell(p) && executable(p))`; add to its doc comment: "Account-lock shells (`nologin`, `false`) are never chosen." In `spawn_first_shell`, change the pre-check to `Some(env) => is_account_lock_shell(env) || !is_executable_file(env),` so a locked `$SHELL` still consults passwd.
- [x] Update the test helper `documented_fallback_shell` (`src/terminal/history.rs:1544-1552`): import `is_account_lock_shell` with the others and change the first line to `passwd_shell().filter(|p| !is_account_lock_shell(p) && is_executable_file(p))`.
- [x] Docs, `docs/guide/updates-and-cli.md` Shell section: add the sentence "Account-lock shells (`nologin`, `false`) are never started, whether `$SHELL` or passwd names them." placed right after the fallback-order sentence (ending "on stderr.").
- [x] Run `cargo test terminal::pty::tests` and `cargo test unusable_shell_env_reads_the_running_shells_history` — expect PASS (existing `resolve_shell` tests unchanged).
- [x] Ready to commit: `src/terminal/pty.rs src/terminal/history.rs docs/guide/updates-and-cli.md` — "fix(pty): never start an account-lock shell in a pane"

### Task 5: Verification & Docs
Type: docs · RED: n/a — no executable behavior, checked by the verification commands and the e2e evidence below · Files: `docs/plans/2026-11-26-full-test-fix-backlog.md` (the five items named in the task headings, found by text), this plan · Test level: e2e

- [x] Full verification in the worktree, quoting each result: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test` (outside the sandbox); `cargo clippy --all-targets -- -D warnings`; `git diff --check`. macOS is not built on this host: report the Task 3 macOS branch as unverified and add a backlog follow-up "macOS pass for fix/linux-p1: compile and clippy".
- [x] E2E (real app, `cargo run --release` in the worktree) — partly run: the shell step passed on Xvfb (`SHELL=/usr/sbin/nologin` → pane child `-zsh`, the passwd shell; stderr `litty: SHELL=/usr/sbin/nologin cannot be executed; starting /usr/bin/zsh`); the paste and close steps need input injection (GNOME on Wayland, no xdotool/wtype) and are listed as unverified in the PR:
  - Paste: copy U+009D with `printf 'a\302\235b' | xclip -selection clipboard` (or `| wl-copy` on Wayland), paste into `cat -v` in a pane with bracketed paste off → expect `ab`, not `aM-BM-^]b`.
  - Dialog failure: start Litty with `GDK_BACKEND=nonexistent` (Litty does not use GDK; zenity inherits it and exits 1 with `Failed to open display`, checked 2026-12-02; a `PATH` wrapper does not work because `system_bin` prefers `/usr/bin/zenity`); multi-line paste into `cat` → paste cancelled and the "Multi-line paste cancelled" notice appears once; close a tab running `sleep 100` → it closes and the "Closed without confirmation" notice appears once; a second close of a tab running `sleep 100` closes without a second notice.
  - Real Cancel: with the real zenity, close a tab running `sleep 100`, press Cancel → tab stays.
  - Shell: `SHELL=/usr/sbin/nologin ./target/release/litty` → the pane runs the passwd shell (or `/bin/bash`) and stderr reports the rejected `$SHELL`.
- [x] Backlog: leave the five items `[ ]` and add a status line "Fixed on fix/linux-p1, tick after merge: <one-line summary>" to each (the `confirm_close`-runs-zenity item: closed by Task 3, which routes it through `platform::confirm_if_available` with `--no-markup`), as earlier branches did; they are ticked after merge. Add the follow-up "macOS pass for fix/linux-p1: compile and clippy the Task 3 macOS branch". The main checkout has uncommitted backlog edits by another session: expect a textual conflict when either merges. Then run the final gate (global CLAUDE.md "Before reporting done") and `code-review-strict`.
- [x] CI note: these are plain unit tests run by `cargo test` in CI; the e2e steps are manual and their evidence goes in the PR description.
- [x] Ready to commit: `docs/plans/2026-11-26-full-test-fix-backlog.md docs/plans/2026-12-02-linux-p1-fixes.md` — "docs: record the linux p1 fixes in the backlog"

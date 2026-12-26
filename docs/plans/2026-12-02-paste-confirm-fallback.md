# Paste Confirm Fallback (REV-02) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** on Linux without a usable `zenity`, a multi-line paste into a program without bracketed paste is still cancelled (safe default). The user is now told why, once per process, and can opt out with a new config key `paste-confirm = false` (backlog REV-02, S3).
**Architecture:** no ADR. A new platform function, `confirm_if_available`, tells "no dialog tool" apart from "the user cancelled". A pure decision function in `src/paste.rs` maps (setting, bracketed, newlines, dialog answer) to Paste / Cancel / Cancel-and-explain. Both paste paths in `src/app/actions.rs` use it.
**Tech Stack:** Rust; `zenity` (Linux) and `NSAlert` (macOS) through `src/platform/{linux,macos}/dialog.rs`; notifications through `platform::notify_pane`.
**Branch:** `fix/paste-confirm-fallback`

## Confirmed Requirements

- Without a dialog, keep cancelling by default. Send a message once explaining "install zenity or set `paste-confirm = false`", and add the config key `paste-confirm` (user, 2026-12-02, recommended option "Báo + config opt-out").
- Linux focus, macOS deferred (standing decision). The key is cross-platform by nature (see Technical Defaults).
- "Once" means once per process (user, 2026-12-02) (a `static AtomicBool` in `src/paste.rs`; a fresh launch shows it again; nothing is persisted). Without a notification daemon the notice is stderr only; accepted (user, 2026-12-02).

## Decision Log

- Decision: keep the multi-line paste cancel as the default when no dialog exists; explain it once and offer `paste-confirm = false`. Reason: an unconfirmed multi-line paste into a non-bracketed program can execute commands. Decided by the maintainer, 2026-12-02.
  - Backlog/issue note: added in Task 3 to `docs/validation/2026-11-23-full-test-issues.md` (REV-02 status) and `docs/plans/2026-11-26-full-test-fix-backlog.md`. No external ticket: not posted, the project tracks REV-02 in-repo only.
  - PR line: "REV-02: without zenity a multi-line paste stays cancelled, now with a one-time notice; `paste-confirm = false` turns the confirmation off (maintainer decision 2026-12-02)."

## Scope Map

Invariant: a multi-line paste into a program without bracketed paste is sent only after the user confirmed it, or when the user turned confirmation off with `paste-confirm = false`. A cancel caused by a missing dialog is never silent.

- `A::Paste` (`src/app/actions.rs:168-181`) → in (Task 2)
- `paste_text` (`src/app/actions.rs:223-238`), reached by middle-click primary paste (`src/app/window_event.rs:311`) → in (Task 2)
- Search-bar paste (`A::Paste if s.search.is_open`, `actions.rs:162-167`) → out (unchanged: it fills the find query, not a pane)
- History insert (`paste::history_insert_payload`: history double-click `window_event.rs:348`, `search_ui.rs:27`, AI bridge `ai_bridge.rs:93`) → out (unchanged: explicit insert/run actions on a chosen entry, not a clipboard paste; with `run = false` and no bracketed paste, newlines are flattened, `paste.rs:112`)
- File drops (`window_event.rs:115-121`, shell-quoted paths plus a space, single line) → out (unchanged: never multi-line)
- `confirm_close` on Linux (`src/app/tabs.rs:121-126`, runs zenity itself and closes when it is missing) → out (follow-up: add to the backlog in Task 3; outside requested scope)
- `zenity` present but failing (e.g. no display, exit 255) → out (follow-up: treated as Cancel without a notice, as today; outside requested scope)
- macOS: `NSAlert` is always available, so `confirm_if_available` is always `Some`; `paste-confirm = false` skips the alert there too → in (Task 1 platform parity, Task 2 decision test); macOS compile not verified (Linux host)

## Impact Map

- New `platform::confirm_if_available` (Linux and macOS, exported in `src/platform/mod.rs:31`). New symbol, used only by Task 2.
- `alert_choice` (Linux, `dialog.rs:11-20`): reimplemented over a private `run_choice(bin, …) -> Option<usize>`. Its callers are `user_event.rs:145` (update dialog) and Linux `confirm` (callers `actions.rs:177,231`; `tabs.rs:120` is macOS-only):
  - before: a missing zenity returns the last button;
  - after: the same (`unwrap_or(cancel)`). Unchanged; the existing `choice_index` tests plus a new missing-binary test pin it.
- Linux `confirm` (`dialog.rs:54-56`): after Task 2 it has no Linux caller (its paste callers move to `confirm_if_available`; `tabs.rs:120` is `#[cfg(target_os = "macos")]`). It stays as the macOS twin: `#[allow(dead_code)]` with a parity comment, and its re-export moves to a `#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]` block in `src/platform/mod.rs`, as `set_window_represented_filename` does (`:38-41`). Behavior unchanged.
- `alert` (Linux, `dialog.rs:63-68`): now uses `system_bin("zenity")`. Callers `user_event.rs:130,135,153`, `history_ui.rs:23,30`, `mod.rs:465,473`, `clipboard.rs:95`: unchanged (same binary resolution, `src/platform/process.rs:14`).
- `Config` gains `paste_confirm: bool` (default `true`). The config format gains a key; unknown-key handling of old builds is unaffected (a new key only).
- The paste paths in `actions.rs`:
  - before: confirm → paste or silent cancel;
  - after: `paste-confirm = true` (default) behaves the same, except that a missing dialog now notifies once; `paste-confirm = false` pastes without asking. Intended (Task 2 tests).

## Existing Data & States

- Existing configs without `paste-confirm`: default `true`, same behavior as today plus the notice (Task 1 config test).
- Config reload while running replaces `s.config` (`src/app/window.rs:489`), so a changed `paste-confirm` applies to the next paste. No test (existing reload path).
- `paste-confirm =` with an empty value resets to the default, like `font-thicken` (`src/config.rs:512`) (Task 1 config test).

## Global Constraints

- Project rules: `CLAUDE.md` (platform parity: same `pub fn` in `src/platform/{macos,linux}/`, listed in `src/platform/mod.rs`; verification list; commit format; README update for config keys). Global: `~/.claude/CLAUDE.md`.
- The paste payload stays `paste::paste_payload` (ESC stripping, CLAUDE.md "Strip ESC" rule). Nothing in this plan builds bytes for the PTY.
- No blocking I/O while holding the grid `Mutex`: the dialog runs after the `bracketed` read releases the lock, as today.
- Commit only when asked: checkpoints print `Ready to commit: …`.
- Verification: `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `git diff --check`.

## Technical Defaults

- Key name `paste-confirm`, values `true`/`false` through `parse_bool` (the project's plain bool keys). Default `true`.
- The key applies on macOS as well: one config format for both platforms. macOS behavior changes only when a user sets it to `false`.
- "No dialog" means that spawning zenity failed (`Command::output` returned `Err`: not installed, not executable). A zenity that runs and exits non-zero is a Cancel, as today.
- The notice goes through `platform::notify_pane(None, pane.id, …)` at once (`notify-send` without click routing), and the same text is printed to stderr as `litty: <title>: <body>`. Known limit: without a notification daemon, `notify-send` starts but shows nothing, and the once-flag is spent; only stderr keeps the message (accepted by the user, see Confirmed Requirements).
- Notice text, title "Multi-line paste cancelled": "Litty found no confirmation dialog (zenity). Install zenity, or set `paste-confirm = false` in ~/.litty/config to paste without asking."

## Risks & Rollback

- A user sets `paste-confirm = false` → multi-line pastes can run commands. This is their explicit choice, and the docs say so. Revert: the branch's commits; an older build prints `paste-confirm: unknown option` on stderr, skips the line and starts normally (`src/config.rs:262`, `:621`).
- A notification flood → prevented: once per process.
- macOS untested → reported as a gap; the macOS function is one line over the existing `confirm`.

### Task 1: `paste-confirm` key and `confirm_if_available`

Type: feature · Test level: unit + process boundary (spawns real `/bin/true`, `/bin/false`) · Files: `src/config.rs` (struct `:128-131`, default `:207-209`, parser near `:512`, tests near `:1186`), `src/platform/linux/dialog.rs` (`:7-20`, tests), `src/platform/macos/dialog.rs` (after `confirm`, `:11`), `src/platform/mod.rs` (`:31`)
Interfaces: Produces `Config::paste_confirm: bool`; `pub fn confirm_if_available(title: &str, text: &str, button: &str) -> Option<bool>` on both platforms.

- [x] Write the failing tests. In `src/config.rs` tests:

```rust
    #[test]
    fn paste_confirm_defaults_on_and_parses_booleans() {
        assert!(Config::default().paste_confirm);
        assert!(!Config::parse("paste-confirm = false\n").0.paste_confirm);
        assert!(Config::parse("paste-confirm = false\npaste-confirm =\n").0.paste_confirm, "empty resets to the default");
        assert!(!Config::parse("paste-confirm = maybe\n").1.is_empty(), "invalid value is reported");
    }
```

  `Config::parse` returns `(Config, Vec<String>)` (`src/config.rs:289`); `.1` is the error list.

  In `src/platform/linux/dialog.rs` tests:

```rust
    #[test]
    fn a_dialog_tool_that_cannot_start_is_reported_as_missing() {
        assert_eq!(run_choice("/nonexistent/zenity", "t", "x", &["Paste", "Cancel"]), None);
    }

    #[test]
    fn a_dialog_tool_that_runs_returns_the_choice() {
        assert_eq!(run_choice("/bin/true", "t", "x", &["Paste", "Cancel"]), Some(0));
        assert_eq!(run_choice("/bin/false", "t", "x", &["Paste", "Cancel"]), Some(1));
    }
```

- [x] Run `cargo test --bin litty config::tests::paste_confirm` and `cargo test --bin litty platform::linux::dialog`. Expect a FAIL to compile (`paste_confirm`, `run_choice` missing).
- [x] Implement:
  - `src/config.rs`: field `/// Ask before a multi-line paste into a program without bracketed paste (default true).\n pub paste_confirm: bool,` after `clipboard_write`; default `paste_confirm: true,`; parser arm `"paste-confirm" => self.paste_confirm = if empty { d.paste_confirm } else { parse_bool(value)? },` next to `font-thicken`.
  - `src/platform/linux/dialog.rs`:

```rust
pub fn alert_choice(title: &str, text: &str, buttons: &[&str]) -> usize {
    run_choice(zenity_bin(), title, text, buttons).unwrap_or(buttons.len().saturating_sub(1))
}

/// `None` when the dialog tool cannot be started at all (not installed or
/// not executable), so a caller can tell that apart from a Cancel.
fn run_choice(bin: &str, title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(zenity_args(title, text, buttons));
    cmd.stdout(std::process::Stdio::piped());
    let out = cmd.output().ok()?;
    Some(choice_index(out.status.success(), &String::from_utf8_lossy(&out.stdout), buttons))
}

fn zenity_bin() -> &'static str {
    crate::platform::process::system_bin("zenity")
}

/// Like `confirm`, but `None` when no dialog can be shown.
pub fn confirm_if_available(title: &str, text: &str, button: &str) -> Option<bool> {
    run_choice(zenity_bin(), title, text, &[button, "Cancel"]).map(|i| i == 0)
}
```

    Use `zenity_bin()` in `alert` (`:64`) as well, replacing its inline copy (it now resolves the binary through `system_bin`, `src/platform/process.rs:6-14`, with the same result).
  - `src/platform/macos/dialog.rs`: `/// NSAlert is always available.\npub fn confirm_if_available(title: &str, text: &str, button: &str) -> Option<bool> { Some(confirm(title, text, button)) }`.
  - `src/platform/mod.rs:31`: add `confirm_if_available` to the exported names.
- [x] Run the two test commands again and expect PASS. Run `cargo test --bin litty platform::linux::dialog` in full; the existing `choice_index`/`zenity_args` tests must still pass.
- [x] No commit here: `paste_confirm` and `confirm_if_available` have no non-test caller until Task 2, so clippy `-D warnings` would fail on this commit alone (bin-only crate). Task 1 is committed together with Task 2.

### Task 2: Paste decision with a one-time notice

Type: feature · Test level: unit (pure decision) + e2e in Task 3 · Files: `src/paste.rs` (after `paste_confirm_message` `:85-93`, tests `:127+`), `src/app/actions.rs` (`:168-181`, `:222-238`), `src/platform/linux/dialog.rs` (`confirm` `:54-56`), `src/platform/mod.rs` (`:24-41`)
Interfaces: Produces `pub(crate) enum PasteDecision { Paste, Cancel, CancelNoDialog }`, `pub(crate) fn paste_decision(confirm: bool, bracketed: bool, text: &str, ask: impl FnOnce() -> Option<bool>) -> PasteDecision`, `pub(crate) fn take_once(flag: &AtomicBool) -> bool`, `pub(crate) static NO_DIALOG_NOTICE: AtomicBool`, `pub(crate) const NO_DIALOG_TITLE: &str`, `pub(crate) const NO_DIALOG_BODY: &str`, and in `actions.rs` `fn confirmed_paste(pane_id: u64, text: &str, bracketed: bool, confirm: bool) -> bool`.

- [x] Write the failing tests in `src/paste.rs` tests:

```rust
    #[test]
    fn multi_line_paste_without_bracketing_asks_and_follows_the_answer() {
        assert_eq!(paste_decision(true, false, "a\nb", || Some(true)), PasteDecision::Paste);
        assert_eq!(paste_decision(true, false, "a\rb", || Some(false)), PasteDecision::Cancel);
    }

    #[test]
    fn a_missing_dialog_cancels_and_asks_for_the_notice() {
        assert_eq!(paste_decision(true, false, "a\nb", || None), PasteDecision::CancelNoDialog);
    }

    #[test]
    fn no_question_when_not_needed_or_turned_off() {
        let never = || -> Option<bool> { panic!("must not ask") };
        assert_eq!(paste_decision(true, false, "abc", never), PasteDecision::Paste, "single line");
        assert_eq!(paste_decision(true, true, "a\nb", never), PasteDecision::Paste, "bracketed paste");
        assert_eq!(paste_decision(false, false, "a\nb", never), PasteDecision::Paste, "paste-confirm = false");
    }

    #[test]
    fn the_notice_flag_fires_once() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert!(take_once(&flag));
        assert!(!take_once(&flag));
    }
```

  Add the new names to the `use super::{…}` line at `:129`.
- [x] Run `cargo test --bin litty paste::tests` and expect a FAIL to compile.
- [x] Implement in `src/paste.rs`:

```rust
/// What to do with a paste into a pane.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasteDecision {
    Paste,
    Cancel,
    /// Cancelled because no confirmation dialog could be shown.
    CancelNoDialog,
}

/// A multi-line paste into a program without bracketed paste needs a yes
/// from `ask` unless `paste-confirm` is off. `ask` returns `None` when no
/// dialog can be shown; the paste is then cancelled, never sent unasked.
pub(crate) fn paste_decision(confirm: bool, bracketed: bool, text: &str, ask: impl FnOnce() -> Option<bool>) -> PasteDecision {
    let has_newlines = text.contains('\n') || text.contains('\r');
    if !confirm || bracketed || !has_newlines {
        return PasteDecision::Paste;
    }
    match ask() {
        Some(true) => PasteDecision::Paste,
        Some(false) => PasteDecision::Cancel,
        None => PasteDecision::CancelNoDialog,
    }
}

/// Set once the missing-dialog notice was shown in this process.
pub(crate) static NO_DIALOG_NOTICE: AtomicBool = AtomicBool::new(false);

/// True only for the first caller.
pub(crate) fn take_once(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::Relaxed)
}
```

  (`use std::sync::atomic::{AtomicBool, Ordering};` at the top of `src/paste.rs`.)
- [x] In `src/app/actions.rs`, add next to `paste_text`:

```rust
/// Asks before a multi-line paste where needed; explains a cancel caused
/// by a missing dialog once per process.
fn confirmed_paste(pane_id: u64, text: &str, bracketed: bool, confirm: bool) -> bool {
    let ask = || platform::confirm_if_available("Confirm Multi-Line Paste", &paste_confirm_message(text), "Paste");
    match paste_decision(confirm, bracketed, text, ask) {
        PasteDecision::Paste => true,
        PasteDecision::Cancel => false,
        PasteDecision::CancelNoDialog => {
            if take_once(&NO_DIALOG_NOTICE) {
                eprintln!("litty: {NO_DIALOG_TITLE}: {NO_DIALOG_BODY}");
                platform::notify_pane(None, pane_id, NO_DIALOG_TITLE, NO_DIALOG_BODY);
            }
            false
        }
    }
}
```

  Put the two `const` strings from Technical Defaults in `src/paste.rs`, as `pub(crate) const NO_DIALOG_TITLE: &str` and `NO_DIALOG_BODY`. Replace the two `has_newlines` + `platform::confirm` blocks (`:176-179` and `:230-233`) with `if !confirmed_paste(pane.id, &text, bracketed, s.config.paste_confirm) { return true; }`, keeping each path's existing `write_pane_input`/`request_redraw` lines. Extend the `use crate::paste::{…}` line (`:24`). `pane.id` is `u64` (`src/tab.rs:18`).
- [x] Keep the Linux `confirm` as the macOS twin: add `#[allow(dead_code)] // Only macOS calls confirm (tabs.rs); the Linux twin keeps the API symmetric.` above it in `src/platform/linux/dialog.rs`. In `src/platform/mod.rs` remove `confirm,` from the main list (`:31`) and add `#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]\npub(crate) use imp::confirm;` next to the `set_window_represented_filename` block (`:38-41`).
- [x] Run `cargo test --bin litty paste::tests` and expect PASS; then `cargo clippy --all-targets -- -D warnings` and expect zero warnings (this commit carries Task 1 too).
- [x] Ready to commit: `src/config.rs`, `src/platform/linux/dialog.rs`, `src/platform/macos/dialog.rs`, `src/platform/mod.rs`, `src/paste.rs`, `src/app/actions.rs` — "fix(app): add paste-confirm and explain a missing paste dialog"

### Task 3: Verification & Docs

Type: docs + verification · Files: `docs/guide/configuration.md` (table near `:47`, example near `:106`), `docs/guide/installation.md` (`:28-30`, `:78-80`), `README.md` (`:32`), `docs/validation/2026-11-23-full-test-issues.md` (`:106`, `:156`), `docs/plans/2026-11-26-full-test-fix-backlog.md` (`:402-406`)

- [x] E2E (Linux, as the REV-02 e2e of 2026-12-02) — deviated: run on X11 (private Xvfb, keys via XTEST, xclip) instead of headless sway (no `wtype` on the host), debug build; each case twice, identical. (a)–(e) all as expected; delivery not checked (no daemon/session bus), `notify-send` exec seen once via strace. Results in the validation doc: a release build in headless sway with `cat` (no bracketed paste) and `/usr/bin/zenity` hidden by `bwrap --bind /dev/null /usr/bin/zenity`. Expected evidence:
  - (a) paste `a\nb` with the default config: nothing reaches `cat`, and one notification titled "Multi-line paste cancelled" is delivered (run a notification daemon in the sway session, e.g. `mako`, and capture `Notify` with `dbus-monitor "interface='org.freedesktop.Notifications'"`), and stderr has the `litty: Multi-line paste cancelled: …` line;
  - (b) a second paste `a\nb`: still nothing, and no second notification;
  - (c) `paste-confirm = false`: `a\nb` arrives;
  - (d) `abc` arrives in every case;
  - (e) with zenity visible (no bwrap), the dialog still opens.

  No notification daemon is installed on the dev host (no mako, dunst or swaync, checked 2026-12-02); installing one needs the user's approval. Without one, record that delivery was not checked and capture what can be: the `Notify` method call in `dbus-monitor` (shown even with no owner of the name), or the `notify-send` exec in `strace -f -e execve`, plus the stderr line. If sway or bwrap is not available, say so and report which of (a)–(e) ran.
- [x] Docs:
  - `configuration.md`: table row `| | \`paste-confirm\` | \`true\`, \`false\` | \`true\` | Ask before a multi-line paste into a program without bracketed paste; \`false\` pastes without asking (it can run commands) |` after `clipboard-write`, and `# paste-confirm = true` after `# copy-on-select = true`.
  - `installation.md:29-30`: replace "(multi-line\npaste, closing a running program)." with "(multi-line\npaste, closing a running program). Without it, a multi-line paste is cancelled and Litty says why once; `paste-confirm = false` pastes without asking."
  - `installation.md:79-80`: replace "without it, a multi-line paste into a program that does not use bracketed\n   paste is cancelled," with "without it, a multi-line paste into a program that does not use bracketed\n   paste is cancelled (with a one-time notice; set `paste-confirm = false` to paste without asking),".
  - README `:32`: after "clipboard LF/CRLF line endings become terminal Enter bytes," insert "multi-line pastes into programs without bracketed paste ask first (`paste-confirm`),".
- [x] Mark REV-02 fixed in `docs/validation/2026-11-23-full-test-issues.md` (`:106` table, `:156` status, with the e2e results) and tick `docs/plans/2026-11-26-full-test-fix-backlog.md:402`. Keep the RPM note (`test-package-rpm.sh` not run) as its own open line. Add backlog follow-ups (`- [ ] **Follow-up** (S4, L)`): macOS pass for `fix/paste-confirm-fallback` (compile, clippy, `paste-confirm = false` skips the NSAlert); Linux `confirm_close` closes without asking when zenity is missing; a zenity that runs but fails (no display) cancels without the notice.
- [x] Full verification, quoting the results: `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `git diff --check`. macOS compile not run (Linux host): report it as a gap.
- [x] Final gate from `~/.claude/CLAUDE.md` (diff read, self-review, `code-review-strict`: the change touches a paste-safety path). — code-review-strict: batch 1–2 Approved (2 Minor), whole branch Approved in round 0 (3 Minor, 1 out of scope: IME commit path)
- [x] Ready to commit: the docs above and `docs/plans/2026-12-02-paste-confirm-fallback.md` — "docs: document paste-confirm and close rev-02" _(committed in #122)_

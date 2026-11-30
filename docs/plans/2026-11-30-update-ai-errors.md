# Update and AI error fixes (backlog group 4) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** close the four group 4 items of
[the fix backlog](2026-11-26-full-test-fix-backlog.md): ISSUE-045, ISSUE-052,
ISSUE-044, ISSUE-018 (evidence in
[the issue note](../validation/2026-11-23-full-test-issues.md)).

**Architecture:** each fix stays in the module that owns the behavior:
`curl_config.rs` gains one shared helper that turns a failed curl run into
readable text, used by `ai/http.rs` and `update/client.rs` (ISSUE-045);
`ai/http.rs` stops retrying curl exit 7 (ISSUE-044); `update/install.rs`
reports when it starts a real download (ISSUE-052) and gains a
self-update precondition checked before any download by `update/mod.rs`
(`+update`, background `auto-update = download`) and `install_release`
(the app's Install Update) (ISSUE-018). No new dependency.

**Tech Stack:** Rust 2024, `libc` (`access`), curl subprocess (existing).

**Branch:** `fix/update-ai-errors` (created).

## Confirmed Requirements

- ISSUE-044: curl exit 7 (any connect failure) is **not retried**. curl 8
  prints the same exit code and text for "refused" and "unreachable"
  (checked: curl 8.18.0, `127.0.0.1:9` → `(7) Failed to connect to
  127.0.0.1 port 9 after 0 ms: Could not connect to server`), so refused
  cannot be told apart. DNS (5, 6), timeout (28), TLS (35) and the other
  network codes are still retried; HTTP 408/429/5xx unchanged.
  (user, 2026-11-30)
- ISSUE-018: detect "cannot self-update" by **write permission**
  (`access(W_OK)`) on the directory the update replaces into (the binary's
  directory, or the `.app` bundle's parent on macOS); no `dpkg`/`rpm`
  subprocess. When that directory is under `/usr/` but not `/usr/local/`,
  the message names the package manager (`apt` / `dnf`). (user, 2026-11-30)
- ISSUE-018 scope: **all three update paths** check before downloading:
  `litty +update`, the app's Install Update (`install_release`), and
  background `auto-update = download` (`check_on_startup`). (user,
  2026-11-30)
- ISSUE-045: a readable error (issue note "Expected"). ISSUE-052: `+update`
  says when it installs from the cache (issue note "Expected").

## Decision Log

- ISSUE-044 exit 7, ISSUE-018 detection and scope → not posted: no ticket
  system; recorded here, in the issue note `Status:` lines (Task 5) and in
  these PR description lines:
  - PR line: "ISSUE-044: `yo` no longer retries curl exit 7 (connect
    failed); curl cannot tell refused from unreachable, so any connect
    failure is reported at once. Other network errors still retry."
  - PR line: "ISSUE-018: `+update`, Install Update and `auto-update =
    download` check that Litty's install directory is writable before
    downloading; package installs under /usr are told to use apt/dnf."

## Scope Map

Invariant A (ISSUE-045): a failed external command is reported with the
command's own error text or its exit status, never Rust `Debug` output.

- `src/ai/http.rs:140-144` AI curl failure → in (Task 1).
- `src/update/client.rs:58-66` update curl failure fallback → in (Task 1).
- `src/update/verify.rs:258` minisign, `src/update/verify.rs:284-288` GPG,
  `src/update/install.rs:305` codesign (`exit code {:?}`) → in (Task 1,
  same faulty pattern; found by `grep -rn 'code()' src | grep '{:?}'`).

Invariant B (ISSUE-044): only failures another attempt can fix are retried.

- `src/ai/http.rs:32-34` `transient_curl_exit` → in (Task 2).
- `src/update/client.rs` → none: the updater does not retry.

Invariant C (ISSUE-052): `+update` output describes what it actually does.

- `src/update/mod.rs:289` "Downloading..." printed before a cached reuse →
  in (Task 3).
- `install_release` / `prefetch_release` print nothing → none.

Invariant D (ISSUE-018): Litty never downloads an update it cannot install.

- `cli_update` (`src/update/mod.rs:259`) → in (Task 4).
- `install_release` (`src/update/install.rs:244-251`, app Install Update via
  `start_install_update`) → in (Task 4).
- `check_on_startup` `AutoUpdateMode::Download` (`src/update/mod.rs:221`)
  → in (Task 4, `download_step` test): falls back to the `check`
  notification.
- `apply_update`'s dev-build guard (`src/update/install.rs:266-271`) → in
  (Task 4): the same check moves into the shared precondition, so a dev
  build also refuses before downloading.
- `check_on_startup` `AutoUpdateMode::Check` notification text
  ("Run `litty +update` to install.") on a package install → out
  (follow-up: hint at the package manager; outside the three paths the
  user chose).
- The interactive Check for Updates dialog (`on_update_check_result`)
  still offers Install on a package install → out (follow-up; Install then
  fails at once with the Task 4 message, before any download).
- A package install run as root (`sudo litty +update`), or one the user
  can write (a Homebrew Cellar), is writable, so it self-updates over the
  package's file → out (follow-up; detection by write permission was
  chosen, not package ownership).

## Impact Map

- `curl_config::failure_reason` (new) → `ai::http::once`,
  `update::client::run_curl_with_stdin` (used by `client.rs:174`, `:190`,
  `:216`) → before: `AI transport failed (curl exit Some(7))` / `<what>
  failed: <whole stderr>` or `(curl exit code Some(n))`; after: `AI
  transport failed: (7) Failed to connect ...` / `<what> failed: (7) ...`
  (curl's error line, capped at 300 bytes) or `curl exit status: n` →
  intended (Task 1 tests `transport_failure_shows_curls_error`,
  `curl_failure_shows_curls_error_line`).
- `transient_curl_exit(Some(7))` → `ai::http::request` → before: 10
  attempts, ~242 s; after: one attempt → intended (Task 2 tests). The
  existing test `only_network_curl_exits_are_transient`
  (`src/ai/http.rs:362`) pins 7 as transient; it is updated to the new
  requirement (7 moves to the fatal list), not weakened.
- `download_and_verify_in` / `download_and_verify_with` gain an
  `on_download: impl FnOnce()` argument → callers `cli_update`
  (prints "Downloading" in it), `install_release`, `prefetch_release`,
  `security_poc.rs:73`, tests at `install.rs:484` and `install.rs:602`
  (pass `|| {}` or a counter) → returned value unchanged → intended (Task 3).
- `apply_update` dev-build guard replaced by `self_update_blocker()` →
  callers `cli_update`, `install_release` → same dev-build message, plus a
  new refusal for a non-writable directory (which failed later with
  `cannot copy binary: Permission denied` before) → intended (Task 4).
- `install_release` → `start_install_update` → app alert "Update Failed"
  now shows the Task 4 message before any download → intended (Task 4
  test of `install_release_in`).

## Existing Data & States

- A cached verified download in `~/.cache/litty/updates/<tag>` on a
  machine whose install directory is not writable (left by an earlier
  `auto-update = download`) → stays; `+update` refuses before reading it;
  the next prefetch is skipped, so `prune_other_releases` does not run
  either → no task: harmless, bounded to one release.
- `~/.cache/litty/updates/.lock` from earlier runs → unchanged: the
  refusal happens before `UpdateLock::acquire`.
- none else: no persisted format changes.

## Global Constraints

- Rules: `/home/linh-nguyen/Desktop/litty-terminal/CLAUDE.md`,
  `/home/linh-nguyen/.claude/CLAUDE.md`.
- No secrets in error text: curl gets headers and bodies through stdin
  (`src/ai/http.rs:1`); only curl's own error line is shown, capped at
  300 bytes.
- Platform parity: the new code is shared Unix code (`libc::access`,
  `ExitStatus` `Display`); no `#[cfg]` split besides the existing macOS
  bundle branch.
- Tests must not touch the real `$HOME` cache: use `update::temp_dir` and
  the `_in` / `_for` / `_with` variants.
- Verification per task: `cargo test -- <filter> [<filter>…]`; final:
  `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`,
  `cargo test` (outside sandbox), `cargo clippy --all-targets -- -D
  warnings`, `git diff --check`. macOS target check cannot run on this
  Linux host (`build.rs:16` runs `xcrun`): report it as not run; CI's
  `macos-latest` job compiles and tests it.
- Commits: one commit per issue, but CLAUDE.md says commit only when
  asked → executor stops at `Ready to commit` checkpoints; the
  orchestrator proposes the commits at the end.

## Technical Defaults

- `failure_reason` lives in `src/curl_config.rs` (the crate's shared curl
  module, already used by both callers) — avoids a new module.
- Fallback text uses `ExitStatus`'s `Display` (`exit status: 7`,
  `signal: 9 (SIGKILL)`) — readable and covers signals; no hand-written
  formatting.
- `+update` checks the precondition after the release check (so the
  available version is still printed) and before the lock and download;
  refusal exits 1 like every other `+update` error.
- `auto-update = download` with a blocker shows the same notification as
  `auto-update = check`, with the blocker's hint instead of
  `install_hint()`.
- Write check on the directory only: replacing uses `<exe>.new` + `rename`
  in that directory (`install.rs:284-309`) and the bundle staging + exchange
  in the bundle's parent (`install.rs:327-328`), neither needs write
  permission on the old file.

## Risks & Rollback

- A network blip that shows up as exit 7 is no longer retried → the user
  re-runs `yo`; documented in `docs/guide/ai-assistant.md` → revert
  Task 2's commit.
- `access()` disagrees with the real outcome (ACLs, read-only mount, NFS
  root squash) → a false "writable" fails later exactly as today; a false
  "not writable" refuses an update that would have worked, and the message
  names the directory → revert Task 4's commit.
- No persisted data, config or API format changes.

### Task 1: Readable curl and helper failure messages (ISSUE-045)

Type: feature · Test level: unit + integration (real curl against a
refused local port)

Files: `src/curl_config.rs`, `src/ai/http.rs:107-145`,
`src/update/client.rs:58-66`, `src/update/verify.rs:257-259`,
`src/update/verify.rs:283-289`, `src/update/install.rs:304-306`.

Interfaces: Produces `pub(crate) fn failure_reason(status:
std::process::ExitStatus, stderr: &[u8]) -> String` in
`crate::curl_config`.

- [x] Write the failing tests. In `src/curl_config.rs` `mod tests`, add:

```rust
    use super::failure_reason;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn failure_reason_uses_curls_error_line() {
        let status = ExitStatus::from_raw(7 << 8);
        let stderr = b"Warning: <stdin>:3: warning: 'x' uses unquoted whitespace\ncurl: (7) Failed to connect to h port 9 after 0 ms: Could not connect to server\n";
        assert_eq!(failure_reason(status, stderr), "(7) Failed to connect to h port 9 after 0 ms: Could not connect to server");
        // No `curl: (` line: the last non-empty line is the most specific.
        assert_eq!(failure_reason(status, b"first\nlast\n\n"), "last");
    }

    #[test]
    fn failure_reason_falls_back_to_the_exit_status() {
        assert_eq!(failure_reason(ExitStatus::from_raw(7 << 8), b""), "curl exit status: 7");
        assert_eq!(failure_reason(ExitStatus::from_raw(7 << 8), b"  \n"), "curl exit status: 7");
        let killed = failure_reason(ExitStatus::from_raw(9), b"");
        assert!(killed.starts_with("curl signal: 9"), "{killed}");
        assert!(!killed.contains("Some("), "{killed}");
    }

    #[test]
    fn failure_reason_caps_a_long_line_at_a_char_boundary() {
        let line = format!("curl: (1) {}", "é".repeat(1000));
        let reason = failure_reason(ExitStatus::from_raw(1 << 8), line.as_bytes());
        assert!(reason.len() <= 300, "{}", reason.len());
        assert!(reason.starts_with("(1) é"), "{reason}");
    }
```

  In `src/ai/http.rs` `mod retry_tests`, add a helper and a test:

```rust
    /// A local URL where nothing listens: connecting is refused at once.
    fn refused_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        url
    }

    #[test]
    fn transport_failure_shows_curls_error() {
        let cancel = Arc::new(AtomicBool::new(false));
        let message = once(&refused_url(), &[], None, &cancel).err().unwrap().message;
        assert!(message.starts_with("AI transport failed: (7) Failed to connect to 127.0.0.1"), "{message}");
        assert!(!message.contains("Some("), "{message}");
    }
```

  In `src/update/client.rs` add (or extend) `#[cfg(test)] mod tests` with
  `use super::*;`:

```rust
    #[test]
    fn curl_failure_shows_curls_error_line() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let error = run_curl(curl().arg(format!("https://127.0.0.1:{port}/")), "probe").unwrap_err();
        assert!(error.starts_with("probe failed: (7) Failed to connect to 127.0.0.1"), "{error}");
        assert!(!error.contains("curl: ") && !error.contains("Some("), "{error}");
    }
```

  Not testable here, reported as such in Task 5: the minisign and GPG
  failure text (test builds pin no minisign key; GPG needs a signed
  fixture) and the codesign text (macOS only). They are one-line format
  changes checked by diff review.
- [x] Run `cargo test -- failure_reason transport_failure_shows_curls_error curl_failure_shows_curls_error_line`;
  expect FAIL: `failure_reason` is not defined (compile error), and after
  stubbing, the AI message is `AI transport failed (curl exit Some(7))`.
- [x] Implement. In `src/curl_config.rs` (update the module doc to "Shared
  curl helpers: config escaping and failure text."), add:

```rust
/// Longest curl error line shown to the user.
const MAX_REASON: usize = 300;

/// Readable reason for a failed curl run: curl's own `--show-error` line
/// (`curl: (N) ...`, shown without `curl: `), else the last non-empty stderr
/// line (a `Warning:` may come first), else the exit status
/// (`curl exit status: 7`, `curl signal: 9 (SIGKILL)`).
pub(crate) fn failure_reason(status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = match lines.clone().find(|l| l.starts_with("curl: (")) {
        Some(error) => error.strip_prefix("curl: ").unwrap_or(error),
        None => match lines.next_back() {
            Some(last) => last,
            None => return format!("curl {status}"),
        },
    };
    let mut end = line.len().min(MAX_REASON);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}
```

  In `src/ai/http.rs`: import `use crate::curl_config::{failure_reason,
  quote};`; replace `let _ = errors.join();` (line 138) with
  `let errors = errors.join().ok().and_then(Result::ok).unwrap_or_default();`
  and the failure message (lines 141-144) with:

```rust
        // curl exiting 0 while its stdin config could not be written is not a curl error.
        let reason = if status.success() { "cannot send the request to curl".to_string() } else { failure_reason(status, &errors) };
        return Err(Failure {
            message: format!("AI transport failed: {reason}"),
            retry: transient_curl_exit(status.code()),
        });
```

  In `src/update/client.rs:58-66` replace the `stderr` / `reason` /
  `if reason.is_empty()` block with:

```rust
    Err(format!("{what} failed: {}", crate::curl_config::failure_reason(output.status, &output.stderr)))
```

  In `src/update/verify.rs:258`:
  `return Err(format!("minisign signature verification failed ({status})"));`
  In `src/update/verify.rs:284-288`: format string
  `"GPG signature verification failed ({}, pinned key {})"`, first argument
  `out.status` (was `out.status.code()`), keeping the
  `if pinned_ok { "matched" } else { "not matched" }` argument.
  In `src/update/install.rs:305`:
  `return Err(format!("codesign failed on {temp_dest:?} ({sign_status})"));`
  Then `grep -rn 'code()' src | grep '{:?}'` must print nothing, and
  `grep -rn "exit code" src/update` must show no test asserting the old text
  (fix any such assertion to the new text).
- [x] Run `cargo test -- failure_reason transport_failure_shows_curls_error curl_failure_shows_curls_error_line update::`;
  expect PASS.
- [x] Ready to commit: `src/curl_config.rs src/ai/http.rs src/update/client.rs src/update/verify.rs src/update/install.rs` — "fix(ai): show curl's own error instead of a debug exit code"

### Task 2: Do not retry a failed connect (ISSUE-044)

Type: feature · Test level: unit + integration (real curl, refused port)

Files: `src/ai/http.rs:27-34`, `src/ai/http.rs:361-371`.

Interfaces: Consumes `refused_url()` from Task 1.

- [x] Write the failing tests. In `mod retry_tests` add:

```rust
    #[test]
    fn refused_connection_is_not_retried() {
        let cancel = Arc::new(AtomicBool::new(false));
        let statuses = std::sync::Mutex::new(Vec::new());
        let mut last = String::new();
        let result = request(&refused_url(), &[], None, &cancel, &|text| {
            statuses.lock().unwrap().push(text);
            // A retry would back off for seconds; cancel so unfixed code fails fast.
            cancel.store(true, Ordering::Release);
        }, &mut last);
        let error = result.err().unwrap();
        assert!(error.starts_with("AI transport failed: (7) "), "{error}");
        assert!(statuses.lock().unwrap().is_empty(), "a retry was announced: {:?}", statuses.lock().unwrap());
    }
```

  In `only_network_curl_exits_are_transient`, remove `7` from the first
  list and add `Some(7)` to the second, with the comment line updated to
  "Success with a failed stdin write, unsupported protocol, malformed URL,
  connect failed (refused or unreachable: curl cannot tell them apart),
  write error, --max-filesize, killed by a signal."
- [x] Run `cargo test -- refused_connection_is_not_retried only_network_curl_exits_are_transient`;
  expect FAIL: the error is `Cancelled` and one `[attempt 2/10] Waiting...`
  status was announced; `transient_curl_exit(Some(7))` is true.
- [x] Implement: `fn transient_curl_exit` becomes
  `matches!(code, Some(5 | 6 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92))`,
  and its doc comment drops "connect (7)" and adds: "Connect failures (7)
  are not retried: curl reports a refused and an unreachable host the same
  way, and a refused one never recovers within the backoff."
- [x] Run `cargo test -- ai::http`; expect PASS.
- [x] Ready to commit: `src/ai/http.rs` — "fix(ai): stop retrying a failed connect"

### Task 3: Say when `+update` installs the cached download (ISSUE-052)

Type: feature · Test level: unit (download/verify with injected transport)

Files: `src/update/install.rs:161-221`, `src/update/install.rs:243-259`,
`src/update/install.rs:466-509`, `src/update/install.rs:593-603`,
`src/update/mod.rs:289-298`, `src/security_poc.rs:73`.

Interfaces: `pub(crate) fn download_and_verify_in(dir: &Path, release:
&ReleaseInfo, candidates: &[String], on_download: impl FnOnce()) ->
Result<(PathBuf, String), String>`; `download_and_verify_with` gains the
same `on_download: impl FnOnce()` after `candidates`. `on_download` runs
once, right before the first network download; never on a cache reuse.

- [x] Write the failing test. In `fresh_and_cached_downloads_enforce_signed_release_tag`
  add `let announced = Cell::new(0);`, pass
  `|| announced.set(announced.get() + 1)` as the new fourth argument of
  `download_and_verify_with`, and inside `if let Ok((path, name)) = result`
  add `assert_eq!(announced.get(), if cached { 0 } else { 1 });`. Pass
  `|| {}` at `install.rs:602` and `security_poc.rs:73`.
- [x] Run `cargo test -- fresh_and_cached_downloads_enforce_signed_release_tag`;
  expect FAIL: compile error, `download_and_verify_with` takes 5
  arguments.
- [x] Implement. Add the `on_download` parameter to both functions
  (`download_and_verify_in` forwards it); in `download_and_verify_with`
  call `on_download();` right before
  `fs::create_dir_all(&release_dir)` (after the unsigned-release refusal).
  Doc line on `download_and_verify_in`: "`on_download` runs once before
  the first network request; a verified cached copy skips it."
  `install_release` and `prefetch_release` pass `|| {}`. In
  `cli_update` replace lines 289-298 with:

```rust
    let downloaded = std::cell::Cell::new(false);
    let fetched = download_and_verify_in(&dir, &release, &platform_asset_candidates(), || {
        downloaded.set(true);
        println!("Downloading the {}/{} build...", std::env::consts::OS, std::env::consts::ARCH);
    });
    let (dest_file, name) = match fetched {
        Ok(res) => {
            if !downloaded.get() {
                println!("Using the v{} build downloaded earlier.", release.version);
            }
            println!("✓ `{}` ready. SHA-256 checksum verified.", res.1);
            res
        }
        Err(e) => {
            eprintln!("Error downloading/verifying update: {e}");
            std::process::exit(1);
        }
    };
```

- [x] Run `cargo test -- update:: poc_cwe494`; expect PASS.
- [x] Ready to commit: `src/update/install.rs src/update/mod.rs src/security_poc.rs` — "fix(update): say when +update installs the cached download"

### Task 4: Refuse a self-update that cannot be installed, before downloading (ISSUE-018)

Type: feature · Test level: unit (pure precondition, real `access` on a
temp dir, `install_release_in` on a temp updates dir)

Files: `src/update/install.rs:243-251` (`install_release`),
`src/update/install.rs:262-271` (`apply_update` guard),
`src/update/install.rs` tests module, `src/update/mod.rs:14`,
`src/update/mod.rs:198-229` (`check_on_startup`),
`src/update/mod.rs:276-287` (`cli_update`).

Interfaces: Produces in `src/update/install.rs`:

```rust
#[derive(Debug, PartialEq)]
pub(super) enum SelfUpdateBlocker {
    /// Running from a `cargo` target directory.
    DevBuild(PathBuf),
    /// `dir` (where `target` is replaced) is not writable by this user.
    NotWritable { target: PathBuf, dir: PathBuf },
}
impl SelfUpdateBlocker { pub(super) fn hint(&self) -> &'static str; fn package_managed(&self) -> bool; }
impl std::fmt::Display for SelfUpdateBlocker;
pub(super) fn self_update_blocker() -> Result<Option<SelfUpdateBlocker>, String>;
fn self_update_blocker_for(exe: &Path, bundle: Option<&Path>, writable: impl Fn(&Path) -> bool) -> Option<SelfUpdateBlocker>;
fn dir_writable(dir: &Path) -> bool;
fn install_release_in(dir: &Path, release: &ReleaseInfo, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<(), String>;
// src/update/mod.rs:
enum DownloadStep { Notify(String), Prefetch }
fn download_step(version: &Version, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<DownloadStep, String>;
```

- [x] Write the failing tests in `src/update/install.rs` `mod tests`:

```rust
    #[test]
    fn self_update_blocker_names_the_reason() {
        let never = |_: &Path| -> bool { panic!("dev builds are refused before any access check") };
        assert_eq!(
            self_update_blocker_for(Path::new("/src/litty/target/release/litty"), None, never),
            Some(SelfUpdateBlocker::DevBuild("/src/litty/target/release/litty".into()))
        );

        let package = self_update_blocker_for(Path::new("/usr/bin/litty"), None, |_| false).unwrap();
        assert_eq!(package, SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() });
        let text = package.to_string();
        assert!(text.contains("/usr/bin is not writable") && text.contains("package manager") && text.contains("apt"), "{text}");
        assert_eq!(package.hint(), "Update it with your package manager.");

        let local = self_update_blocker_for(Path::new("/usr/local/bin/litty"), None, |_| false).unwrap();
        assert!(!local.to_string().contains("package manager"), "{local}");

        let checked = std::cell::RefCell::new(Vec::new());
        assert_eq!(self_update_blocker_for(Path::new("/home/u/.local/bin/litty"), None, |d| {
            checked.borrow_mut().push(d.to_path_buf());
            true
        }), None);
        assert_eq!(*checked.borrow(), [PathBuf::from("/home/u/.local/bin")]);

        let bundle = Path::new("/Applications/Litty.app");
        let blocked = self_update_blocker_for(&bundle.join("Contents/MacOS/litty"), Some(bundle), |d| d != Path::new("/Applications"));
        assert_eq!(blocked, Some(SelfUpdateBlocker::NotWritable { target: bundle.into(), dir: "/Applications".into() }));
    }

    #[test]
    fn dir_writable_follows_the_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("writable");
        assert!(dir_writable(&dir));
        let locked = dir.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        // root bypasses permission bits, so the expectation follows the user.
        let locked_writable = dir_writable(&locked);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: geteuid has no preconditions.
        assert_eq!(locked_writable, unsafe { libc::geteuid() } == 0);
        assert!(!dir_writable(&dir.join("missing")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn blocked_install_downloads_nothing() {
        let dir = temp_dir("blocked-install");
        let updates = dir.join("updates");
        let r = release("v9.9.9", &["litty-linux-x86_64", SUMS_NAME, "SHA256SUMS.txt.minisig"]);
        let blocker = SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() };
        let error = install_release_in(&updates, &r, Ok(Some(blocker))).unwrap_err();
        assert!(error.contains("/usr/bin is not writable"), "{error}");
        assert!(!updates.exists(), "the refusal must come before the lock and the download");
        assert_eq!(install_release_in(&updates, &r, Err("cannot determine current executable: x".into())).unwrap_err(), "cannot determine current executable: x");
        assert!(!updates.exists());
        fs::remove_dir_all(dir).unwrap();
    }
```

  In `src/update/mod.rs` `mod tests`:

```rust
    #[test]
    fn blocked_background_download_only_announces() {
        let v = Version::parse("v9.9.9").unwrap();
        let blocker = install::SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() };
        match download_step(&v, Ok(Some(blocker))) {
            Ok(DownloadStep::Notify(text)) => assert_eq!(text, "v9.9.9 is available. Update it with your package manager."),
            _ => panic!("a blocked install must not prefetch"),
        }
        assert!(matches!(download_step(&v, Ok(None)), Ok(DownloadStep::Prefetch)));
        assert!(matches!(download_step(&v, Err("x".into())), Err(e) if e == "x"));
    }
```

- [x] Run `cargo test -- self_update_blocker dir_writable blocked_install_downloads_nothing blocked_background_download_only_announces`;
  expect FAIL: compile error, `SelfUpdateBlocker`, `self_update_blocker_for`,
  `dir_writable`, `install_release_in`, `download_step` are not defined.
- [x] Implement in `src/update/install.rs`:

```rust
/// Why this Litty cannot replace itself. Checked before anything is
/// downloaded, so a refused update leaves nothing behind (ISSUE-018).
#[derive(Debug, PartialEq)]
pub(super) enum SelfUpdateBlocker {
    /// Running from a `cargo` target directory.
    DevBuild(PathBuf),
    /// `dir` (where `target` is replaced) is not writable by this user.
    NotWritable { target: PathBuf, dir: PathBuf },
}

impl SelfUpdateBlocker {
    /// `/usr` outside `/usr/local` belongs to the system package manager.
    fn package_managed(&self) -> bool {
        matches!(self, Self::NotWritable { dir, .. } if dir.starts_with("/usr") && !dir.starts_with("/usr/local"))
    }

    /// Short advice for a notification.
    pub(super) fn hint(&self) -> &'static str {
        match self {
            Self::DevBuild(_) => "Rebuild it from source.",
            Self::NotWritable { .. } if self.package_managed() => "Update it with your package manager.",
            Self::NotWritable { .. } => "Its install folder is not writable; update it manually.",
        }
    }
}

impl std::fmt::Display for SelfUpdateBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DevBuild(exe) => write!(
                f,
                "Litty is running from a build target ({}).\nSelf-update is disabled for dev builds. Run `cargo build --release` instead.",
                exe.display()
            ),
            Self::NotWritable { target, dir } => {
                write!(f, "Litty at {} cannot update itself: {} is not writable by this user.", target.display(), dir.display())?;
                if self.package_managed() {
                    write!(f, "\nIt looks installed by a package manager; update it with that instead (for example `sudo apt upgrade litty` or `sudo dnf upgrade litty`).")?;
                }
                Ok(())
            }
        }
    }
}

/// The blocker for the running executable, if any.
pub(super) fn self_update_blocker() -> Result<Option<SelfUpdateBlocker>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot determine current executable: {e}"))?;
    #[cfg(target_os = "macos")]
    let bundle = find_macos_app_bundle();
    #[cfg(not(target_os = "macos"))]
    let bundle: Option<PathBuf> = None;
    Ok(self_update_blocker_for(&exe, bundle.as_deref(), dir_writable))
}

/// `bundle` is the `.app` that replaces as a whole (macOS); else `exe` is
/// replaced through `<exe>.new` + `rename` in its own directory.
fn self_update_blocker_for(exe: &Path, bundle: Option<&Path>, writable: impl Fn(&Path) -> bool) -> Option<SelfUpdateBlocker> {
    let exe_str = exe.to_string_lossy();
    if exe_str.contains("/target/debug/") || exe_str.contains("/target/release/") {
        return Some(SelfUpdateBlocker::DevBuild(exe.to_path_buf()));
    }
    let target = bundle.unwrap_or(exe);
    let dir = target.parent()?;
    (!writable(dir)).then(|| SelfUpdateBlocker::NotWritable { target: target.to_path_buf(), dir: dir.to_path_buf() })
}

/// Whether this user may create and rename entries in `dir`.
fn dir_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the whole call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}
```

  Replace `install_release` with:

```rust
/// Download, verify and install `release`, then drop its cached download.
pub(super) fn install_release(release: &ReleaseInfo) -> Result<(), String> {
    install_release_in(&updates_dir(), release, self_update_blocker())
}

fn install_release_in(dir: &Path, release: &ReleaseInfo, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<(), String> {
    if let Some(blocker) = blocker? {
        return Err(blocker.to_string());
    }
    let _lock = UpdateLock::acquire(dir)?;
    let (file, name) = download_and_verify_in(dir, release, &platform_asset_candidates(), || {})?;
    apply_update(&file, &name)?;
    let _ = fs::remove_dir_all(dir.join(&release.tag_name));
    Ok(())
}
```

  In `apply_update`, replace the dev-build block (lines 266-271) with:

```rust
    if let Some(blocker) = self_update_blocker()? {
        return Err(blocker.to_string());
    }
```

  keeping `current_exe` and `exe_str` (used by the rename error).

  In `src/update/mod.rs`: add `self_update_blocker` to the `use install::{…}`
  line. In `cli_update`, right after the `release.version <= current &&
  !force` block and before `let dir = updates_dir();`:

```rust
    match self_update_blocker() {
        Ok(None) => {}
        Ok(Some(blocker)) => {
            eprintln!("Error: {blocker}");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
```

  In `src/update/mod.rs` add (near `install_hint`):

```rust
/// What `auto-update = download` does with an available update.
enum DownloadStep {
    /// Only announce it, like `check`: this Litty cannot replace itself (ISSUE-018).
    Notify(String),
    Prefetch,
}

fn download_step(version: &Version, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<DownloadStep, String> {
    Ok(match blocker? {
        Some(blocker) => DownloadStep::Notify(format!("v{version} is available. {}", blocker.hint())),
        None => DownloadStep::Prefetch,
    })
}
```

  and add `SelfUpdateBlocker` to the `use install::{…}` line. In
  `check_on_startup`, replace the `AutoUpdateMode::Download` arm with:

```rust
            AutoUpdateMode::Download => match download_step(&release.version, self_update_blocker()) {
                Ok(DownloadStep::Notify(text)) => {
                    crate::platform::process::show_notification("Litty Update Available", &text);
                }
                Ok(DownloadStep::Prefetch) => match prefetch_release(&release) {
                    Ok(()) => crate::platform::process::show_notification(
                        "Litty Update Ready",
                        &format!("v{} has been downloaded and verified. {}", release.version, install_hint()),
                    ),
                    Err(e) => eprintln!("litty: background update download failed: {e}"),
                },
                Err(e) => eprintln!("litty: background update download failed: {e}"),
            },
```

- [x] Run `cargo test -- update::`; expect PASS (including the existing
  macOS-only bundle test on CI). The `check_on_startup` glue (thread,
  notification call) stays untested beyond `download_step`; Task 5 reports
  it unless the headless harness R-11 is re-run.
- [x] Ready to commit: `src/update/install.rs src/update/mod.rs` — "fix(update): refuse a self-update it cannot install before downloading"

### Task 5: Verification & Docs

Type: docs + verification · RED: n/a — no executable behavior, checked by
the commands and e2e evidence below.

Files: `docs/guide/ai-assistant.md`, `docs/guide/updates-and-cli.md:8-16`,
`docs/validation/2026-11-23-full-test-issues.md` (ISSUE-044, -045, -052,
-018), `docs/plans/2026-11-26-full-test-fix-backlog.md` (group 3 and 4
progress rows, group 4 items).

- [x] Docs: in `docs/guide/ai-assistant.md` add one sentence where
  requests/errors are described (or at the end of the provider/endpoint
  section): "Network errors such as a failed name lookup, a timeout or a
  dropped connection are retried with backoff (10 attempts in all); when
  the endpoint cannot be connected to at all (for example nothing listens
  on that port), `yo` fails at once with curl's own error." In `docs/guide/updates-and-cli.md`
  after line 11 add: "If Litty's install folder is not writable by you
  (for example a `.deb` / `.rpm` install in `/usr/bin`), `litty +update`
  and **Update Now** refuse before downloading and point to your
  package manager, and `auto-update = download` only notifies." README
  needs no change (no config key or keybinding changes): confirm with
  `grep -n "auto-update\|+update" README.md`.
- [x] Final gate commands, quote results: `cargo check`,
  `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside
  sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
  Report `cargo check --target aarch64-apple-darwin` as not run (host
  limitation, see Global Constraints).
- [x] E2E ISSUE-044/045 (CLI-level, no GUI needed) — deviated: headless GNOME harness re-run skipped (orchestrator decision); the cargo tests passed. Run
  `cargo test -- refused_connection_is_not_retried transport_failure_shows_curls_error --nocapture`
  and quote the message; optionally re-run W-04 in the headless GNOME
  harness (`yo hello` with `ai-base-url = "http://127.0.0.1:9/v1"`):
  expect the error within a second and no `[attempt` status.
- [x] E2E ISSUE-018: `cargo build --release` (`Cargo.toml` is already the
  latest release, so every run uses `--force` to get past "already up to
  date"); copy `target/release/litty`
  to `$S/ro/litty` where `S` is a fresh scratch dir; `chmod 555 $S/ro`;
  run `HOME=$S/home $S/ro/litty +update --force; echo exit=$?`. Expect
  "cannot update itself: …/ro is not writable by this user.", exit 1, and
  `$S/home/.cache/litty/updates` absent (no lock, no download). Run
  `HOME=$S/home ./target/release/litty +update --force` and expect the dev-build
  message with no `$S/home/.cache/litty/updates`. Restore `chmod 755` and
  delete `$S`. Needs network for the release check; if offline, report it.
- [x] E2E ISSUE-052 (downloads release assets from GitHub: the orchestrator
  asks the user first) — deviated: run by the orchestrator after the user approved; cached run printed "Using the v0.14.1 build downloaded earlier.", fresh run printed "Downloading the linux/x86_64 build...", both exit 0: build with the pinned key, as `bundle_linux.sh`
  does, so the cached signature verifies:
  `LITTY_MINISIGN_PUBKEY="$(tail -n 1 resources/minisign.pub)" cargo build --release`.
  In a fresh scratch dir `$S2`, copy `target/release/litty` to a writable `$S2/bin/litty`. Get the latest
  tag `T` from `$S2/bin/litty +check-update`. Pre-fill the cache the way
  `auto-update = download` leaves it: `curl -fL` the release's
  `SHA256SUMS.txt`, its signature asset and `litty-linux-x86_64` from
  `https://github.com/Matrix-I/litty-terminal/releases/download/$T/`
  (`WEB_DOWNLOAD_PREFIX`, `src/update/client.rs:16`) into
  `$S2/home/.cache/litty/updates/$T/`. Run
  `HOME=$S2/home $S2/bin/litty +update --force`. Expect "Using the v…
  build downloaded earlier.", no "Downloading", and success. Run it again
  with the cache dir removed and expect "Downloading the linux/x86_64
  build...". Delete `$S2`. Needs network; if offline, report it as not
  run (Task 3's unit test still covers the logic).
- [x] Issue note — deviated: Status lines written without commit hashes (no commits yet). Add `Status: fixed on fix/update-ai-errors (<commit>)`
  lines to ISSUE-044, -045, -052, -018, with the decisions from Confirmed
  Requirements for -044 and -018. Backlog: tick the four group 4 items
  with `(fix/update-ai-errors, <commit>)`, set the group 4 progress row to
  `4 (`fix/update-ai-errors`)`, set the group 3 row to `6 (#108)`, and add
  the Scope Map "out" follow-ups (Check-mode hint, Check for Updates
  dialog, root-run package install, user-writable package installs such as
  a Homebrew Cellar) as `Follow-up` items under group 4.
- [x] Report as not verified: minisign / GPG / codesign failure text
  (Task 1), the `check_on_startup` glue beyond `download_step` (Task 4)
  unless R-11 was re-run, and the macOS target check.
- [x] CI: `.github/workflows/ci.yml` runs `cargo test` on Linux and macOS,
  so the new unit tests run in CI; the e2e steps are local only — the PR
  says so.
- [x] Ready to commit (orchestrator proposes): one commit per task 1–4;
  docs and plan in "docs: record group 4 update and ai fixes".

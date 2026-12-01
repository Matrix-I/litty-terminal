# SSD Window Size Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** A new window sized by `window-width` / `window-height` gets
exactly that many rows when a Wayland compositor draws the frame itself
(server-side decorations, e.g. KDE), instead of 2 rows more. Backlog
follow-up "SSD window size (ISSUE-032)" in
`docs/plans/2026-11-26-full-test-fix-backlog.md`.

**Architecture:** `initial_inner_size` (`src/app/window.rs:679`) adds
`BAND_ROWS` for the title bar Litty draws on Linux. Wayland's
`WaylandWindow::create` (`src/platform/linux/native/wayland.rs:586`) round
trips to the first configure, so right after `create_window` the app
knows whether the compositor frames the window
(`window.server_decorations()`, `src/app/window.rs:92`). A new platform
call `Window::request_inner_size(LogicalSize<f64>)` lets the app shrink
the window before its first frame. On Wayland it replaces the client-chosen
logical size when the compositor left the size to the client; X11 and
macOS are explicit no-ops (X11 never reports server decorations).

**Tech Stack:** Rust, smithay-client-toolkit (Wayland), project-native
platform layer. **Branch:** `fix/ssd-window-size`.

## Confirmed Requirements

1. Wayland only: X11 and macOS get an explicit no-op `request_inner_size`
   (user, 2026-12-01, recommendation 1a). X11 has no path that reports
   server decorations (`ServerDecorations` is only emitted by
   `wayland.rs:283`).
2. Shrink only a window created from `window-width` + `window-height`
   (not a torn-off tab, not the 960x600 default), once, at creation, before
   the user can resize it. Later frame switches (sway float/tile) are not
   resized (user, 2026-12-01, recommendation 2a).
3. End-to-end check on a virtual KDE session (`kwin_wayland --virtual`,
   installed on the dev host): `stty size` prints `30 100` for
   `window-width = 100`, `window-height = 30` (user, 2026-12-01,
   recommendation 3a).

## Decision Log

The three decisions above → not posted: the project has no ticket system;
the PR description carries them ("SSD window size: Wayland only, initial
config size only, KDE virtual e2e; decided by the maintainer 2026-12-01").

## Scope Map

Invariant: a window created from `window-width` x `window-height` shows
exactly that many grid columns and rows, whoever draws its frame.

| Path | In / out |
| --- | --- |
| New window from config size, Wayland, compositor frames it (KDE) | in (Task 1, Task 2, Task 3) |
| New window from config size, Wayland, Litty frames it (GNOME) | in (Task 3 test: no request when `csd`) |
| New window from config size, X11 | in (Task 2: no-op; Task 4 e2e regression check on X11) |
| Torn-off tab (`adopt`) | out (user excluded, requirement 2: keeps its old window's size) |
| Default 960x600 window (no `window-width`/`window-height`) | out (user excluded, requirement 2) |
| Compositor dictates the size (tiled, maximized, fullscreen) | in (Task 1: request ignored when the last configure fixed that axis) |
| Frame handed over or back later (sway float/tile, `set_server_decorations`, `src/app/csd.rs:107`) | out (user excluded, requirement 2) |
| macOS | in (Task 2: no-op; compile check only, macOS deferred) |

## Impact Map

| Changed symbol | Caller / consumer | Before → after | Status |
| --- | --- | --- | --- |
| new `Reported::request` (`wayland.rs`) | `WaylandWindow::request_inner_size` | — → sets logical size when client-sized | intended (Task 1 tests) |
| new `Reported.client_sized` field, set in `Reported::apply` | `Reported::request` | — → per-axis flag | intended (Task 1 tests) |
| `Reported::apply` (`wayland.rs:269`) | configure handler `wayland.rs:907` | unchanged events; also records which axes the compositor fixed | unchanged events: existing tests `unsized_configure_keeps_the_requested_size`, `configure_resizes_per_axis`, `forced_server_decorations_are_reported_on_change` stay green |
| new `NativeWindow::request_inner_size` (linux `native/window.rs`, macOS `native/window.rs`) | `gui::Window::request_inner_size` | — | intended (Task 2) |
| new `gui::Window::request_inner_size` (`src/platform/gui.rs`) | `build_window` (`src/app/window.rs`) | — | intended (Task 3) |
| linux `NativeWindow` cached `inner_size` (`native/window.rs:22`, read by `inner_size` `:221`, otherwise refreshed only in `observe` `:187`) | `build_window`'s `let sz = window.inner_size()` and the first PTY spawn | would stay 2 rows taller until the queued `Resized` is observed (a startup SIGWINCH) → refreshed inside `request_inner_size` | intended (Task 2 code, Task 4 e2e: one `stty size` line, no SIGWINCH) |
| `Reported::apply` events | `scripts/linux/wayland_smoke.py`, `scripts/linux/wayland_sway_smoke.py` (row counts across tile/float) | unchanged | unchanged: run both in Task 4 where weston/sway exist; otherwise reported as not run |
| `build_window` (`src/app/window.rs:60-222`) | every new window | config-sized Wayland+SSD: 2 rows taller → exact; all else unchanged | intended (Task 3 unit test, Task 4 e2e) |

## Existing Data & States

none: no persisted data; the change only affects windows at creation.

## Global Constraints

- Project rules: `CLAUDE.md` (layering, platform parity: same `pub fn` in
  `src/platform/macos/` and `src/platform/linux/`, explicit no-op allowed;
  0% idle CPU; no blocking I/O under the grid mutex) and
  `~/.claude/CLAUDE.md` (tests first, final gate).
- Lock order in Wayland: dispatch queue first, then `SharedState`
  (`wayland.rs:288-289` doc).
- Verification at Task 3 (the first point where Tasks 1-3 build without
  dead code) and in Task 4: `cargo check`,
  `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside
  sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
- Commits: only when the user asks (project `CLAUDE.md`). The crate is
  bin-only, so `Reported::request` and `request_inner_size` are dead code
  (clippy `-D warnings` fails) until Task 3 calls them: Tasks 1-3 are one
  logical change with one commit checkpoint at the end of Task 3, and
  clippy runs there, not in Tasks 1-2.

## Technical Defaults

- `request_inner_size` takes `LogicalSize<f64>` like `WindowSpec::inner_size`
  — same unit as the initial size it corrects.
- Per-axis `client_sized`: mirrors `Reported::apply`, which already takes
  each axis separately (`configure_resizes_per_axis`).
- Before any configure, both axes are client-sized (the spec's size is the
  client's choice).
- The request rounds like `WaylandWindow::create` (`.max(100.0).round()`).
- The Resized event the request produces goes through
  `SharedState::events` and `super::app::wakeup_main_loop()`, as configure
  events do, so the app lays out once more at the same size (idempotent).

## Risks & Rollback

- Compositor sends a sized configure later anyway → it wins by protocol;
  the request only affects client-sized axes. Revert: drop the
  `build_window` call (Task 3); platform API stays harmless.
- macOS no-op compiles only when checked on a Mac → reported as a gap
  (macOS deferred, memory `linux-focus-macos-deferred`).
- No configure within `CONFIGURE_ROUNDTRIPS` (`wayland.rs:60`): the app
  sees `server_decorations() == false`, makes no correction, and a later
  server-side configure leaves the window 2 rows taller. Consistent with
  "once at creation" (requirement 2); stated, not fixed.
- No persisted data, API, or format changes.

### Task 1: Wayland client-sized request on `Reported`

Type: feature · Test level: unit · Files:
`src/platform/linux/native/wayland.rs` (`Reported` struct `:205-216`,
`Reported::new` `:220`, `Reported::apply` `:269-285`, tests module from
`:1029`).

Interfaces — Produces:
`fn request(&mut self, logical: (u32, u32), out: &mut Vec<WindowEvent>)`
on `Reported`; field `client_sized: (bool, bool)` on `Reported`.

- [x] Write the failing tests in the `wayland.rs` tests module:

```rust
/// A request before any sized configure sets the window's own size and
/// reports it once.
#[test]
fn request_sets_a_client_sized_window() {
    let mut r = reported(968, 652);
    let mut out = Vec::new();
    r.request((968, 620), &mut out);
    assert!(matches!(out[..], [WindowEvent::Resized(s)] if s == PhysicalSize::new(968, 620)), "{out:?}");
    assert_eq!(r.logical, (968, 620));
    out.clear();
    r.request((968, 620), &mut out);
    assert!(out.is_empty(), "same size again: nothing to report: {out:?}");
}

/// An axis the compositor fixed (tiled, maximized) keeps its size.
#[test]
fn request_keeps_an_axis_the_compositor_fixed() {
    let mut r = reported(968, 652);
    let mut out = Vec::new();
    r.apply(configure(None, Some(700)), &mut out);
    out.clear();
    r.request((900, 620), &mut out);
    assert_eq!(r.logical, (900, 700));
    assert!(matches!(out[..], [WindowEvent::Resized(s)] if s == PhysicalSize::new(900, 700)), "{out:?}");
}

/// An unsized configure after a sized one hands the size back to the client.
#[test]
fn unsized_configure_makes_the_window_client_sized_again() {
    let mut r = reported(968, 652);
    let mut out = Vec::new();
    r.apply(configure(Some(800), Some(700)), &mut out);
    r.apply(configure(None, None), &mut out);
    out.clear();
    r.request((968, 620), &mut out);
    assert_eq!(r.logical, (968, 620));
}
```

- [x] Run `cargo test --locked -- request_ unsized_configure_makes` —
  expect compile FAIL: no method `request` on `Reported`.
- [x] Implement: add to `Reported`

```rust
    /// Per axis, whether the last configure left the size to the client
    /// (no configure yet counts as left). Only those axes may be requested.
    client_sized: (bool, bool),
```

  initialise `client_sized: (true, true)` in `Reported::new`; first line of
  `apply` becomes

```rust
        self.client_sized = (c.width.is_none(), c.height.is_none());
        self.logical = (c.width.unwrap_or(self.logical.0), c.height.unwrap_or(self.logical.1));
```

  and add

```rust
    /// The app asks for a size (logical pixels). Only the axes the
    /// compositor left to the client change; a new size is reported.
    fn request(&mut self, logical: (u32, u32), out: &mut Vec<WindowEvent>) {
        let (w, h) = self.client_sized;
        self.logical = (if w { logical.0 } else { self.logical.0 }, if h { logical.1 } else { self.logical.1 });
        self.rescale(out, false);
    }
```

- [x] Run `cargo test --locked platform::linux::native::wayland` — expect
  PASS, including the existing `Reported` tests unchanged.
- [x] No commit here: Task 3 commits Tasks 1-3 together (dead code
  until then, see Global Constraints).

### Task 2: Platform `request_inner_size` (Wayland real, X11 and macOS no-op)

Type: feature · Test level: unit · Files:
`src/platform/linux/native/wayland.rs` (`impl WaylandWindow`, next to
`set_maximized` `:755`), `src/platform/linux/native/window.rs`
(`impl NativeWindow`, next to `set_maximized` `:308`; tests module with
`detached` `:555`), `src/platform/macos/native/window.rs`
(`impl NativeWindow` `:287`), `src/platform/gui.rs` (`impl Window`, next to
`set_maximized` `:450`).

Interfaces — Consumes: `Reported::request` (Task 1). Produces:
`pub fn request_inner_size(&self, size: LogicalSize<f64>)` on
`WaylandWindow`, linux `NativeWindow`, macOS `NativeWindow`, and
`gui::Window`.

- [x] Write the failing test in the linux `native/window.rs` tests module
  (a detached window has no backend; the call must be a no-op that keeps
  the size):

```rust
#[test]
fn a_size_request_without_a_wayland_backend_changes_nothing() {
    let win = detached(800, 600);
    win.request_inner_size(LogicalSize::new(640.0, 480.0));
    assert_eq!(win.inner_size(), PhysicalSize::new(800, 600));
}
```

- [x] Run `cargo test --locked a_size_request_without` — expect compile
  FAIL: no method `request_inner_size`.
- [x] Implement `WaylandWindow::request_inner_size`:

```rust
    /// Ask for a logical size. The compositor's size wins on any axis its
    /// last configure fixed; the change is reported like a configure's.
    pub fn request_inner_size(&self, size: LogicalSize<f64>) {
        let logical = (size.width.max(100.0).round() as u32, size.height.max(100.0).round() as u32);
        {
            let mut st = self.0.shared.state.lock();
            let SharedState { events, reported, .. } = &mut *st;
            reported.request(logical, events);
        }
        super::app::wakeup_main_loop();
    }
```

  linux `NativeWindow::request_inner_size`:

```rust
    /// Wayland only: X11 never reports a compositor-drawn frame, so there is
    /// nothing to correct there (explicit no-op). The cached size follows
    /// at once, so the caller's next `inner_size` (the first layout and
    /// the shell's first size) already has it; the queued `Resized` then
    /// changes nothing. Lock order as in `observe`: this window, then the
    /// Wayland state.
    pub fn request_inner_size(&self, size: LogicalSize<f64>) {
        let mut guard = self.inner.lock();
        let wl = match &guard.backend {
            Some(Backend::Wayland(wl)) => wl.clone(),
            _ => return,
        };
        wl.request_inner_size(size);
        guard.inner_size = wl.inner_size();
    }
```

  macOS `NativeWindow::request_inner_size`:

```rust
    /// No-op: macOS sizes the window from `WindowSpec` with its native
    /// title bar, which never changes the content rows.
    pub fn request_inner_size(&self, _size: LogicalSize<f64>) {}
```

  `gui::Window::request_inner_size` dispatching like `set_maximized`
  (`gui.rs:450-457`). Add `LogicalSize` to the `crate::platform::gui`
  imports of linux `native/window.rs` (`:7-10`), macOS
  `native/window.rs` (`:8-10`) and `wayland.rs` (wherever it imports from
  `crate::platform::gui`), as each needs it.
- [x] Run `cargo test --locked a_size_request_without` — expect PASS.
  This unit test covers only the no-backend (X11) no-op; the Wayland
  forwarding and the cache refresh are covered by the Task 4 KDE e2e
  (one `stty size` line, no SIGWINCH), which no unit test can reach
  without a compositor.
- [x] No commit here: Task 3 commits Tasks 1-3 together.

### Task 3: Shrink a config-sized window the compositor frames

Type: feature · Test level: unit · Files: `src/app/window.rs`
(`build_window` `:60-222`, `initial_inner_size` `:679-689`, `size_tests`
module at the end of the file).

Interfaces — Consumes: `gui::Window::request_inner_size` (Task 2).
Produces: `fn framed_size_correction(cfg: &config::Config, cell: (f64, f64), own_frame: bool, csd: bool, adopted: bool) -> Option<LogicalSize<f64>>`.

- [x] Write the failing tests in `size_tests` (reuse its `sized` helper):

```rust
#[test]
fn a_config_sized_window_the_compositor_frames_drops_the_title_rows() {
    let size = framed_size_correction(&sized(100, 30), (8.0, 16.0), true, false, false).expect("a correction");
    assert_eq!((size.width, size.height), (100.0 * 8.0 + 4.0, 30.0 * 16.0 + 6.0));
}

#[test]
fn no_correction_when_litty_draws_the_frame_or_the_size_is_not_from_config() {
    let cell = (8.0, 16.0);
    assert_eq!(framed_size_correction(&sized(100, 30), cell, true, true, false), None, "Litty's own title bar");
    assert_eq!(framed_size_correction(&sized(100, 30), cell, false, false, false), None, "no own frame (macOS)");
    assert_eq!(framed_size_correction(&sized(100, 30), cell, true, false, true), None, "torn-off tab keeps its size");
    assert_eq!(framed_size_correction(&Config::default(), cell, true, false, false), None, "default size");
}
```

- [x] Change the `size_tests` import to
  `use super::{framed_size_correction, initial_inner_size};`.
- [x] Run `cargo test --locked size_tests` — expect compile FAIL: no
  function `framed_size_correction`.
- [x] Implement next to `initial_inner_size`:

```rust
/// The size a config-sized window needs once the compositor turned out to
/// draw its frame: `initial_inner_size` counted Litty's title bar, which
/// is then not drawn. `None` when nothing needs correcting.
fn framed_size_correction(cfg: &config::Config, cell: (f64, f64), own_frame: bool, csd: bool, adopted: bool) -> Option<LogicalSize<f64>> {
    let sized = cfg.window_width.is_some() && cfg.window_height.is_some();
    (sized && own_frame && !csd && !adopted).then(|| initial_inner_size(cfg, cell, false))
}
```

  In `build_window`, bind the cell size once where `initial_inner_size`
  is computed (`:75`): `let cell_pt = atlas::Atlas::cell_size_pt(&font, font_pt);`
  and pass `cell_pt` there; then, right after
  `let csd = own_frame && !window.server_decorations();`:

```rust
    if let Some(size) = framed_size_correction(&cfg, cell_pt, own_frame, csd, adopt.is_some()) {
        window.request_inner_size(size);
    }
```

  (before `let sz = window.inner_size();`, so the first layout and the
  shell's first size already use it).
- [x] Run `cargo test --locked size_tests` — expect PASS; then
  `cargo clippy --locked --all-targets -- -D warnings` — expect no
  warnings (the Task 1-2 symbols now have a caller).
- [x] Ready to commit: `src/platform/linux/native/wayland.rs`,
  `src/platform/linux/native/window.rs`, `src/platform/macos/native/window.rs`,
  `src/platform/gui.rs`, `src/app/window.rs` — "fix(linux): drop the title
  rows when the compositor frames a config-sized window"

### Task 4: Verification & Docs

Type: docs · Test level: e2e · Files:
`docs/plans/2026-11-26-full-test-fix-backlog.md` (the "SSD window size"
follow-up), `docs/validation/2026-11-23-full-test-issues.md` (ISSUE-032
`Status`).

- [x] Run the project verification list (Global Constraints) and quote
  each result. — 976 passed/18 ignored; check, linux check, clippy, diff --check clean
- [x] E2E, KDE virtual Wayland: in a temp `HOME` with
  `~/.litty/config` (`config::litty_config_path`, `src/config.rs:233`)
 holding `window-width = 100`,
  `window-height = 30`, `auto-update = off`, `shell-integration = none`,
  `confirm-close-surface = false` (as `scripts/linux/wayland_sway_smoke.py:60`),
  a private `XDG_RUNTIME_DIR` (mode 700), and `SHELL` set to a bash
  script that runs `trap 'stty size >> "$OUT"' WINCH; stty size >> "$OUT"; while :; do sleep 1; done`,
  start `kwin_wayland --virtual --width 1920 --height 1080 --socket litty-kde`
  and run `WAYLAND_DISPLAY=litty-kde LITTY_BACKEND=wayland target/debug/litty`;
  wait 5 s, then stop both. Expected `$OUT`: exactly one line, `30 100`
  (a second line would be a startup SIGWINCH from a stale size). Before
  the fix (`git stash`) expected first line `32 100`, which also confirms
  KWin frames a client that asked for its own frame; if it does not, the
  bug does not reproduce on KWin: stop and report. — deviated: KWin virtual does not reproduce (pre-fix `30 100`); user installed sway, e2e run on sway 1.11 headless floating `border normal`: 7164c89 `32 100`, 862c614 one line `30 100` (re-run by orchestrator); pre-fix binary built in a scratch worktree instead of `git stash`
- [x] E2E regression, X11 (host session): same config,
  `LITTY_BACKEND=x11`; expected one line `30 100`. — deviated: `30 94` before and after the fix (unrelated, pre-existing; follow-up)
- [x] Wayland smoke checks (they cover `Reported::apply`):
  `python3 scripts/linux/wayland_smoke.py target/debug/litty` and
  `python3 scripts/linux/wayland_sway_smoke.py target/debug/litty`. They
  need weston and sway, not installed on the dev host and the container
  does not start there (no subuid range): run them if available,
  otherwise report them as not run. — not run: no weston; sway smoke SKIP (wtype/wlrctl missing)
- [x] Not covered: GNOME Wayland (CSD) is unchanged by construction
  (Task 3 test); macOS compile not run (deferred) — report both.
- [x] Docs: tick the backlog follow-up with branch and evidence; add to the
  ISSUE-032 `Status` that compositor-framed Wayland windows are now exact.
  README unchanged (no new key or binding).
- [x] Final gate per `~/.claude/CLAUDE.md` (diff review,
  `code-review-strict`).
- [x] Ready to commit: the two docs — "docs: record the ssd window size
  fix in the backlog and issue note" — committed; the plan file in its own commit

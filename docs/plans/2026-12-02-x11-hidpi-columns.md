# X11 HiDPI Column Shortfall Fix Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** a config-sized window (`window-width = 100`, `window-height = 30`) opens with exactly 100 columns × 30 rows at any scale factor, not `30 94` at scale 2 (backlog `docs/plans/2026-11-26-full-test-fix-backlog.md`, "X11 column shortfall", S3).
**Architecture:** no ADR. `build_window` (`src/app/window.rs`) sizes the window from the cell measured at the font's point size, while the renderer measures the cell at `round(pt × scale)` pixels; both round the advance, so at scale 2 the renderer's cell can be one pixel wider than twice the sizing cell. After the window exists and its scale is known, the app recomputes the config size in physical pixels, exactly as the renderer lays out the grid: `cols·cell_w + 2·round(pad_x·s)` by `(rows + band)·cell_h + 2·round(pad_y·s)` (`renderer/mod.rs:506-509`, `extent.rs:44-48`, `:512-521`). It converts that to logical pixels with `ceil` and asks for it with `request_inner_size`, which X11 now honours (today an explicit no-op). On Linux the window is created unmapped and mapped after the correction (`build_window` already calls `set_visible(true)`), so the WM never sees the old size.
**Tech Stack:** Rust, Xlib through `X11Lib` (`src/platform/linux/native/x11.rs`).
**Branch:** `fix/x11-hidpi-columns`

## Root cause (from bugfix-strict, 2026-12-02)

- Repro (host session, `0c1fd93`): Ubuntu GNOME on Wayland, Xwayland `:0`, `Xft.dpi: 192` (scale 2.0), 3072x1728 screen. Temp `HOME` with `~/.litty/config` = `window-width = 100`, `window-height = 30`, `auto-update = off`, `shell-integration = none`, `confirm-close-surface = false`; `SHELL` = a bash script that appends `stty size` to a file at start and on `WINCH`; `LITTY_BACKEND=x11 target/debug/litty`; read after 5 s.
  - `:0` (scale 2): `30 94`; `xwininfo` 1616x1104.
  - `:9` (headless Xwayland, scale 1): `30 100`; `xwininfo` 808x552.
  - The window is exactly twice as large at scale 2, yet 6 columns are missing.
- Expected behavior is documented: `docs/guide/configuration.md:17` — `window-width` is the "initial terminal width in grid columns".
- Cause:
  - `src/app/window.rs:75-76` sizes the window with `Atlas::cell_size_pt(&font, font_pt)`; `cell_size_pt` rounds the advance of `M` at the point size (`src/render/atlas/mod.rs:241`).
  - The renderer gets `font_px = round(font_pt × scale)` (`src/app/window.rs:115`) and measures the cell with the same formula at `px` (`src/render/atlas/mod.rs:266-269`).
  - `round(2a)` can be `2·round(a) + 1`. Here the 1x cell is 8 px wide, but at 2x it is 17 px, not 16. The 2x window has `1616 − 2·8 = 1600` px for the grid, and `⌊1600 / 17⌋ = 94`.
  - Heights use `ceil`, so rows can only gain space (`ceil(2h) ≤ 2·ceil(h)`), never lose it; with enough rows the row count can overshoot.
  - X11 converts the logical size to pixels at the scale it reads itself (`x11.rs:838-843`), so the app cannot correct the size before the window exists.
- Not a regression: the sizing has measured the cell at the point size since config sizing existed. `fix/ssd-window-size` saw `30 94` before and after its change (`docs/plans/2026-12-01-ssd-window-size.md:385-386`).
- Data impact: none (nothing persisted).

## Confirmed Requirements

- Close the S3 "X11 column shortfall" (user, 2026-12-02); Linux focus, macOS deferred (standing decision).
- Run bugfix-strict to root cause, then plan (user, 2026-12-02).

## Decision Log

- none: no business decision. The fix restores documented behavior.

## Scope Map

Invariant: a window opened from `window-width`/`window-height` shows exactly that many columns and rows on the renderer's cell grid at the scale it opens with.

- X11 new window from config size at scale ≠ 1 → in (Task 1 sizing, Task 2 X11 resize, Task 3 e2e)
- X11 at scale 1 → in (Task 1 test: no correction when the cells agree; Task 3 e2e on `:9`)
- Wayland new window (CSD or SSD) → in (Task 1 shared sizing; Wayland `request_inner_size` already applies sizes; Task 3 e2e at the host's scale 2, report the result)
- Wayland when the fractional scale arrives only after creation (`scale_factor()` 1.0 at creation) → out (follow-up: re-apply the config size on the first scale change; not reproduced, outside requested scope)
- X11 runtime scale change (`Xft.dpi` changes, `x11.rs` `ScaleFactorChanged` path keeps the logical size) → out (follow-up: column count may drift after a DPI change; outside requested scope)
- macOS Retina → out (follow-up: same rounding, macOS `request_inner_size` stays a no-op, `src/platform/macos/native/window.rs:521`; macOS deferred)
- Fractional scales (X11 `Xft.dpi` 144 = 1.5; Wayland rounds a logical size to an integer, `wayland.rs:780`, backlog follow-up `:325`) → in (Task 1 test at s = 1.5, padding 3: the `ceil` keeps the physical size ≥ the grid's need)
- Scale 1 with a fractional `font-size` (cell at 13.5 pt ≠ cell at round(13.5) = 14 px) → in (now corrected as well, which is the documented behavior; Task 1 test)
- Torn-off tab (`adopt`) → in (Task 1 test: keeps its old size, no correction)
- Default size (no `window-width`/`window-height`) → in (Task 1 test: no correction)

## Impact Map

- `framed_size_correction` (`src/app/window.rs:697`) → replaced by `config_size_correction`. Caller `build_window` (`:94`):
  - before: corrects only an SSD-framed Wayland window;
  - after: also corrects any window whose renderer grid would not hold the configured cells: X11 and Wayland at scale ≠ 1, and a fractional `font-size` at scale 1. On macOS it may now return `Some`, which is harmless: macOS `request_inner_size` is a no-op (`macos/native/window.rs:521`). Intended (Task 1).
  - The existing tests (`size_tests`, `:833-846`) are kept and adapted to the new signature.
- `WindowSpec.visible` in `build_window` (`:82-89`): `!own_frame`. On Linux the window is created unmapped; X11 maps it in `set_visible(true)` (`:99`, `x11.rs:1062-1066`). Wayland only caches the flag (`linux/native/window.rs:120`), so nothing changes there. macOS is unchanged (`own_frame` is false). Intended (Task 2, e2e Task 3).
- `NativeWindow::request_inner_size` (`src/platform/linux/native/window.rs:324`):
  - before: X11 no-op;
  - after: X11 resizes and the cached `inner_size` follows at once. Intended (Task 2).
  - Only caller: `build_window`.
- `X11Window` gains `request_inner_size`. New symbol, no other callers.
- `initial_inner_size` (`src/app/window.rs:683`): signature unchanged. It is now also called with a logical cell derived from pixels. Unchanged for the call at `:76`.

## Existing Data & States

- Open windows: unaffected; sizing runs only in `build_window`.
- Users' configs without `window-width`/`window-height`: unchanged (Task 1 test).

## Global Constraints

- Project rules: `CLAUDE.md` (layering, platform parity, verification list, commit format). Global rules: `~/.claude/CLAUDE.md`.
- `src/platform/linux/native/window.rs` and `src/platform/macos/native/window.rs` keep the same `request_inner_size` signature; macOS stays an explicit no-op.
- Commit only when asked: commit checkpoints print `Ready to commit: …`.
- Verification: `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `git diff --check`.

## Technical Defaults

- Correct the size after creation rather than predicting the scale before it: X11 reads `Xft.dpi` inside `X11Window::create`, and Wayland knows the scale only from the surface. A pre-creation guess would duplicate that logic per backend.
- Create unmapped on Linux (`visible: !own_frame`) so the resize reaches the X server before the MapRequest. A reparenting WM (Mutter) would otherwise send a ConfigureNotify with the old size after the resize, which `observe_size` (`x11.rs:1352`) would cache and the app would turn into a SIGWINCH to the short grid.
- Logical size = `ceil(physical ÷ scale)`, never round: one extra physical pixel is invisible (less than a cell), one missing pixel costs a column.
- A window created without a position and still unmapped is re-centred for the corrected size (`XMoveResizeWindow` plus the same `US_POSITION` hint as create). Explicit positions (torn-off tabs) and mapped windows only resize. Changed after review: the original "accept off-centre" was ~46 px at scale 2 and could overflow the monitor; the user chose to fix it (2026-12-02).
- Renderer cell = `Atlas::cell_size_pt(&font, font_px)`: the renderer's own formula with the same `CELL_ADJUST` (`atlas/mod.rs:238-245` vs `:264-269`). It is called with the pixel size instead of adding a new function, and its doc comment is updated to say it takes any font size (points or pixels).


## Risks & Rollback

- A WM may grant another size than the one requested → its ConfigureNotify updates the geometry (`x11.rs:1352`) and the app resizes the grid, as it does today. Revert: the branch's commits.
- Creating the window unmapped could change startup on Linux → `build_window` maps it a few lines later (`:99`), before any frame; the Task 3 e2e checks that it opens, and checks the `stty` line count. Wayland ignores the flag.
- A startup SIGWINCH → the cached `inner_size` follows the request at once (as on Wayland), and the window is unmapped while it is resized. Task 3 checks that `$OUT` has exactly one line.
- Scale 1 with an integer `font-size` must not change → Task 1 test, plus the e2e on `:9`.

### Task 1: Size config windows from the renderer's grid

Type: feature · Test level: unit · Files: `src/app/window.rs` (`:74-96`, `:113-116`, `:683-700`, `mod size_tests` `:807-846`), `src/render/atlas/mod.rs` (doc comment of `cell_size_pt`, `:237`)
Interfaces: Produces `fn config_size_correction(cfg: &config::Config, cell_px: (f64, f64), scale: f64, own_frame: bool, csd: bool, adopted: bool, initial: LogicalSize<f64>) -> Option<LogicalSize<f64>>`; Consumes `initial_inner_size`, `BAND_ROWS`, `atlas::Atlas::cell_size_pt`.

- [x] Write the failing tests in `mod size_tests` of `src/app/window.rs`.
  - Change its `use super::{…}` line (`:808`) to `use super::{config_size_correction, initial_inner_size, LogicalSize};`.
  - Replace the two `framed_size_correction` tests (`:833-846`) with the tests below.
  - The three `initial_inner_size` tests stay unchanged.
  - `sized` (`:811`) pads 2.0 × 3.0, and `BAND_ROWS` is 2.0 (`:679`).
  - Rust's `f64::round` rounds half away from zero (4.5 → 5), like the renderer's `update_pad` (`render/renderer/mod.rs:506-509`).

```rust
    fn logical(w: f64, h: f64) -> LogicalSize<f64> {
        LogicalSize::new(w, h)
    }

    #[test]
    fn hidpi_cell_rounding_corrects_the_config_size() {
        // Scale 2 on the dev host (2026-12-02, `30 94`): the sizing cell at the
        // point size is 8 px, the renderer's cell at round(2·pt) px is 17 px.
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), false);
        // 100·17 + 2·4 = 1708 px wide, 30·32 + 2·6 = 972 px high.
        assert_eq!(config_size_correction(&cfg, (17.0, 32.0), 2.0, false, false, false, initial), Some(logical(854.0, 486.0)));
    }

    #[test]
    fn fractional_scale_never_leaves_the_grid_a_pixel_short() {
        // s = 1.5, padding 3 → round(4.5) = 5 px per side: the grid needs
        // 100·12 + 10 = 1210 × 30·24 + 10 = 730 px. ceil(1210 / 1.5) = 807, which
        // X11 turns into round(1210.5) = 1211 px, enough for 100 columns.
        let cfg = Config { window_padding_x: 3.0, window_padding_y: 3.0, ..sized(100, 30) };
        let size = config_size_correction(&cfg, (12.0, 24.0), 1.5, false, false, false, logical(804.0, 486.0)).expect("a correction");
        assert_eq!(size, logical(807.0, 487.0));
        assert!((size.width * 1.5).round() >= 1210.0 && (size.height * 1.5).round() >= 730.0);
    }

    #[test]
    fn fractional_font_size_at_scale_1_is_corrected() {
        // Illustrative cells: e.g. 13.5 pt measures 8 × 16, the renderer draws at round(13.5) = 14 px → 9 × 17.
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), false);
        assert_eq!(config_size_correction(&cfg, (9.0, 17.0), 1.0, false, false, false, initial), Some(logical(904.0, 516.0)));
    }

    #[test]
    fn a_config_sized_window_the_compositor_frames_drops_the_title_rows() {
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), true);
        assert_eq!(config_size_correction(&cfg, (8.0, 16.0), 1.0, true, false, false, initial), Some(logical(804.0, 486.0)));
    }

    #[test]
    fn no_correction_when_litty_draws_the_frame_or_the_size_is_not_from_config() {
        let cfg = sized(100, 30);
        let cell = (8.0, 16.0);
        let own = initial_inner_size(&cfg, cell, true);
        assert_eq!(config_size_correction(&cfg, cell, 1.0, true, true, false, own), None, "Litty's own title bar, scale 1");
        let native = initial_inner_size(&cfg, cell, false);
        assert_eq!(config_size_correction(&cfg, cell, 1.0, false, false, false, native), None, "no own frame (macOS), scale 1");
        assert_eq!(config_size_correction(&cfg, (17.0, 32.0), 2.0, true, true, true, own), None, "torn-off tab keeps its size");
        assert_eq!(config_size_correction(&Config::default(), (17.0, 32.0), 2.0, true, true, false, logical(960.0, 600.0)), None, "default size");
    }
```

- [x] Run `cargo test --bin litty app::window::size_tests`. Expect a FAIL to compile: `config_size_correction` does not exist yet.
- [x] Replace `framed_size_correction` (`:694-700`) with:

```rust
/// The size a config-sized window needs once the window exists and its
/// scale is known: the grid exactly as the renderer lays it out (cells of
/// `cell_px` measured at `round(pt × scale)` px, padding `round(pad × scale)`
/// per side, plus Litty's title band when it draws one), in logical pixels
/// rounded up so the backend's own rounding never loses a column. `None`
/// when the initial size already is that size.
fn config_size_correction(
    cfg: &config::Config,
    cell_px: (f64, f64),
    scale: f64,
    own_frame: bool,
    csd: bool,
    adopted: bool,
    initial: LogicalSize<f64>,
) -> Option<LogicalSize<f64>> {
    let (Some(cols), Some(rows)) = (cfg.window_width, cfg.window_height) else { return None };
    if adopted {
        return None;
    }
    let pad = |pt: f32| (f64::from(pt) * scale).round().max(0.0);
    let band = if own_frame && csd { BAND_ROWS } else { 0.0 };
    let width = f64::from(cols) * cell_px.0 + 2.0 * pad(cfg.window_padding_x);
    let height = (f64::from(rows) + band) * cell_px.1 + 2.0 * pad(cfg.window_padding_y);
    let wanted = LogicalSize::new((width / scale).ceil(), (height / scale).ceil());
    (wanted != initial).then_some(wanted)
}
```

- [x] In `build_window`, right after `let csd = …` (`:93`), compute the scale and `font_px` once. Use them for the correction and for the renderer, and remove the later `let font_px` (`:116`):

```rust
    let scale = window.scale_factor();
    let font_px = (font_pt * scale as f32).round();
    // The renderer's cell: the grid is laid out on it, not on `cell_pt`.
    let cell_px = atlas::Atlas::cell_size_pt(&font, font_px);
    if let Some(size) = config_size_correction(&cfg, cell_px, scale, own_frame, csd, adopt.is_some(), inner_size) {
        window.request_inner_size(size);
    }
```

  `inner_size` is the size the window was created with (`:77-81`). No event is processed between creation and the old `:116`, so the renderer keeps the same `font_px`.
- [x] Change the doc comment of `Atlas::cell_size_pt` (`src/render/atlas/mod.rs:237`) to say that it measures the cell at any font size, in the same unit as the size given (points for layout, pixels for the renderer's cell).
- [x] Run `cargo test --bin litty app::window::size_tests`; expect PASS, 8 tests (3 kept, 5 new). — deviated: 9 tests, fix round 1 added `hidpi_title_band_uses_the_renderer_cell` (review Minor: CSD band at scale 2)
- [x] Ready to commit: `src/app/window.rs`, `src/render/atlas/mod.rs` — "fix(app): size config windows from the renderer's grid"

### Task 2: Honour `request_inner_size` on X11, before mapping

Type: feature · Test level: unit + integration against a real X server (`hidden_test_window_with`, `x11.rs:1531`; added to the Xvfb step's `--exact` list in `.github/workflows/ci.yml:112-117`, where `LITTY_REQUIRE_X11` turns a skip into a failure) · Files: `src/platform/linux/native/x11.rs` (`WindowGeometry` `:755-775`, `impl X11Window` near `:1062`, tests near `:1531-1625`), `src/platform/linux/native/window.rs` (`:318-331`), `src/app/window.rs` (`WindowSpec` `:82-89`), `.github/workflows/ci.yml` (`:112-117`)
Interfaces: Produces `X11Window::request_inner_size(&self, size: LogicalSize<f64>) -> PhysicalSize<u32>`, `WindowGeometry::request(&mut self, logical: LogicalSize<f64>) -> Option<PhysicalSize<u32>>`.

- [x] Write the failing tests in the `tests` module of `x11.rs`:

```rust
    #[test]
    fn requested_size_is_kept_in_logical_pixels_at_the_window_scale() {
        let mut g = WindowGeometry { logical: LogicalSize::new(808.0, 552.0), size: PhysicalSize::new(1616, 1104), scale: 2.0 };
        assert_eq!(g.request(LogicalSize::new(854.0, 486.0)), Some(PhysicalSize::new(1708, 972)));
        assert_eq!((g.logical, g.size), (LogicalSize::new(854.0, 486.0), PhysicalSize::new(1708, 972)));
        assert_eq!(g.request(LogicalSize::new(854.0, 486.0)), None, "same size: no resize");
    }

    #[test]
    fn request_inner_size_resizes_the_server_window() {
        const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;
        let Some(win) = hidden_test_window_with("litty size request", false) else { return };
        // Under a window manager (GNOME's Xwayland) the resize would become a
        // ConfigureRequest applied after the query below; override-redirect
        // makes the server apply it at once (as `root_position_follows_…`).
        let mut attrs = XSetWindowAttributes { override_redirect: 1, ..Default::default() };
        unsafe { (win.0.lib.XChangeWindowAttributes)(win.0.display, win.0.window, CW_OVERRIDE_REDIRECT, &mut attrs) };
        let scale = win.0.geometry.lock().scale;
        let want = ((300.0 * scale).round() as c_int, (150.0 * scale).round() as c_int);
        let granted = win.request_inner_size(LogicalSize::new(300.0, 150.0));
        // XGetWindowAttributes waits for a reply, so the resize was processed.
        let attrs = window_attributes(&win);
        assert_eq!((attrs.width, attrs.height), want);
        assert_eq!((granted.width as c_int, granted.height as c_int), want);
    }
```

  Override-redirect follows the existing test at `x11.rs:1970-1983`; without it a WM applies the resize asynchronously.
- [x] Run `DISPLAY=:9 cargo test --bin litty platform::linux::native::x11::tests::request`. If `:9` is gone, use any X server or `Xvfb :99`. Expect a FAIL to compile (`request` and `request_inner_size` are missing).
- [x] Add to `impl WindowGeometry`:

```rust
    /// Records a size the app asks for; the physical size to request from
    /// the X server, or `None` when it would not change.
    fn request(&mut self, logical: LogicalSize<f64>) -> Option<PhysicalSize<u32>> {
        self.logical = logical;
        let size = Self::pixels(logical, self.scale);
        (size != self.size).then(|| {
            self.size = size;
            size
        })
    }
```

  Add to `impl X11Window`:

```rust
    /// Resize to a logical size at the window's scale. The WM may grant
    /// another size; its `ConfigureNotify` then updates the geometry.
    pub fn request_inner_size(&self, size: LogicalSize<f64>) -> PhysicalSize<u32> {
        let w = &self.0;
        let mut geometry = w.geometry.lock();
        if let Some(px) = geometry.request(size) {
            unsafe {
                (w.lib.XResizeWindow)(w.display, w.window, px.width, px.height);
                (w.lib.XFlush)(w.display);
            }
        }
        geometry.size
    }
```

  Holding the geometry lock across `XResizeWindow` matches the scale-change path (`x11.rs:1270-1287`). It is not the grid `Mutex`.
- [x] In `NativeWindow::request_inner_size` (`linux/native/window.rs:318-331`), change the doc comment's first sentence to "X11 and Wayland apply the size; the cached size follows at once". Then dispatch per backend:

```rust
        let mut guard = self.inner.lock();
        match &guard.backend {
            Some(Backend::Wayland(wl)) => {
                let wl = wl.clone();
                wl.request_inner_size(size);
                guard.inner_size = wl.inner_size();
            }
            Some(Backend::X11(x11)) => {
                let x11 = x11.clone();
                guard.inner_size = x11.request_inner_size(size);
            }
            None => {}
        }
```

  Keep the lock-order comment. Keep the existing no-backend unit test.
- [x] Add `platform::linux::native::x11::tests::request_inner_size_resizes_the_server_window` to the Xvfb step's test list in `.github/workflows/ci.yml` (before `--exact`, `:116-117`).
- [x] In `build_window` (`src/app/window.rs:82-89`), set `visible: !own_frame,` with the comment `// Linux maps the window below, after a config-size correction, so the WM never sees the old size; macOS is unchanged.` The `window.set_visible(true)` at `:99` already maps it.
- [x] Run `DISPLAY=:9 cargo test --bin litty platform::linux` and `cargo test --bin litty app::window::size_tests`. Expect PASS.
- [x] Ready to commit: `src/platform/linux/native/x11.rs`, `src/platform/linux/native/window.rs`, `src/app/window.rs`, `.github/workflows/ci.yml` — "fix(linux): apply requested inner sizes on x11 before mapping" — deviated: fix rounds 2–3 (user-approved) added the pre-map re-centre (`recentre_on_resize` AtomicBool, cleared by `set_visible(true)`), three real-X tests (recentre, explicit position, mapped; CI Xvfb step now `--include-ignored`), and an `origin` doc note; whole-branch review round 1 added `window_spec` (pure, tested), released the window lock around the backend call, a 100-logical-px floor on X11 requests, and the real-X test `an_x11_size_request_updates_the_cached_inner_size` (CI Xvfb list)

### Task 3: Verification & Docs

Type: docs + verification · Files: `docs/plans/2026-11-26-full-test-fix-backlog.md` (`:320-324`)

- [x] E2E on the host session, with the repro in "Root cause".
  - Script: `/tmp/claude-1000/-home-linh-nguyen-Desktop-litty-terminal/013ed282-b819-4950-a972-832e4730f082/scratchpad/x11size/repro.sh <binary> <display> [xauthority]`. If the scratchpad was cleared, recreate it from the steps above.
  - Each `$OUT` must have exactly one line:
    - X11 `:0` (scale 2, Xauthority `/run/user/1000/.mutter-Xwaylandauth.*`): expect `30 100`. Before the fix it was `30 94`.
    - X11 `:9` (headless Xwayland, scale 1, if still running; otherwise any scale-1 Xvfb): expect `30 100`.
    - Wayland `WAYLAND_DISPLAY=wayland-0 LITTY_BACKEND=wayland` (GNOME, scale 2): expect `30 100`.
  - The `:0` run is the evidence that Mutter applies the resize of the unmapped window before the map (inferred, not verified at planning); the one-line check stays strict.
  - Report the before/after. If the Wayland scale arrives late and the result is not `30 100`, record it under the Wayland follow-up in the Scope Map rather than widening this task.
  - Also check that each window appears, and record the result.
  - Result (orchestrator, 2026-12-02): X11 :0 `30 94` → one line `30 100`, window 1716x1072 at (678, 328), centred on 3072x1728; :9 one line `30 100`; Wayland `30 90` ×2 → `30 100` ×2 — deviated: Wayland prints two identical lines before and after the fix (pre-existing same-size SIGWINCH, backlog follow-up). :9 proved unstable (another process toggles its height); X11 tests re-run on a private Xvfb: 31 passed ×3.
- [x] Full verification, quoting the results: `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `git diff --check`. macOS compile not run (Linux host): report it as a gap.
- [x] Tick the backlog item at `docs/plans/2026-11-26-full-test-fix-backlog.md:320` with the root cause, the PR and the e2e numbers. Add `- [ ] **Follow-up** (S4, …)` entries under the same section for:
  - Wayland when the scale arrives late;
  - X11 after a runtime DPI change;
  - a macOS pass (Retina rounding; `request_inner_size` is a no-op there).
- [x] Final gate from `~/.claude/CLAUDE.md` (diff read, self-review, `code-review-strict`). — code-review-strict: Needs fixes (1 Important, 5 Minor) → fixed → Approved in re-review round 1; e2e re-run after the fixes: :0 `30 100` centred (678, 328), Wayland `30 100`
- [x] Ready to commit: `docs/plans/2026-11-26-full-test-fix-backlog.md`, `docs/plans/2026-12-02-x11-hidpi-columns.md` — "docs: close the x11 hidpi column shortfall" _(committed in #121)_

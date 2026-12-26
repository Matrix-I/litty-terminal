# Litty Roadmap

Release plans and historical records live in `docs/plans/<version>.md`. Completed
items, original evidence, and validation limits are preserved in those files.
Fix items record execution evidence and its limits. Maintenance proposals and
optimization candidates are identified separately from reproduced failures.

## Release index

| Version | Record |
| --- | --- |
| [v0.18.0](./docs/plans/0.18.0.md) | Planned — Linux/Wayland desktop acceptance carried from v0.14.0; unscheduled |
| [v0.17.0](./docs/plans/0.17.0.md) | Release record (2026-12-26) — MINOR: macOS custom shaders translated by naga, with limits and errors in the window; history deletion keeps what shells save meanwhile; more passwords hidden from the AI provider; marks, selection and links move with their text; whole italic glyphs |
| [v0.16.2](./docs/plans/0.16.2.md) | Release record (2026-12-26) — PATCH: current AI models, the assistant and the history popup follow only the shell's own prompt, more secrets hidden from the AI provider, words in composition stay in their pane, memory of closed panes given back |
| [v0.16.1](./docs/plans/0.16.1.md) | Release record (2026-12-25) — PATCH: `yo` lines never run by the shell, more secrets hidden from the AI provider, safer history popup, no freeze on a dead network mount, image, find and escape sequence fixes |
| [v0.16.0](./docs/plans/0.16.0.md) | Release record (2026-12-24) — MINOR: non-US keyboard fixes and `macos-option-as-alt`, `toggle_fullscreen`, config problems shown in the window, links across rows, safer history deletion and AI redaction, macOS custom shaders |
| [v0.15.2](./docs/plans/0.15.2.md) | Release record (2026-12-19) — PATCH: tab boundaries aligned with split dividers, macOS "Last login" line, one-cell split resize with a size overlay |
| [v0.15.1](./docs/plans/0.15.1.md) | Release record (2026-12-19) — PATCH: fixes from the 2026-12-18 full-codebase review (history search crash, macOS dialog hooks, paste control characters, Kitty file media refused, font work off the grid lock) |
| [v0.15.0](./docs/plans/0.15.0.md) | Release record (2026-12-13) — `litty -e`, window border and `paste-confirm` keys, full test run fixes |
| [v0.14.1](./docs/plans/0.14.1.md) | Release record (2026-11-21) — PATCH: `background-opacity` on X11 and default cells, premultiplied translucent frames, macOS cursor blink, lone-tab first-row clicks |
| [v0.14.0](./docs/plans/0.14.0.md) | Release record (2026-11-18) — macOS reliability (covered-window benchmark, render/platform edge removal, activation acceptance), Linux `+reuse` and notification click-through over D-Bus, Kitty shared-memory and emoji fixes |
| [v0.13.0](./docs/plans/0.13.0.md) | Release record (2026-11-16, UTC+07) — Wayland preview, Linux shaders, macOS reuse/notifications, selection and atlas fixes |
| [v0.12.0](./docs/plans/0.12.0.md) | Release record (2026-11-13) — Linux Vulkan robustness and X11 integration (IME, monitors, theme, fullscreen, titles), security and robustness fixes, 10 MB scrollback default, alt-screen and non-ASCII parser speedups |
| [v0.11.1](./docs/plans/0.11.1.md) | Release record (2026-11-11) — source review fixes (click-to-move panic, RIS, OSC titles, scroll margins), OSC 8 file-link hardening, faster OSC 8 interning and rows-only resize, SIGWINCH after resize bursts, macOS live-resize and window fixes |
| [v0.11.0](./docs/plans/0.11.0.md) | Release record (2026-11-09) — ships the performance gap plan: new latency, startup and PTY throughput benchmarks, shaping cache, faster OSC 8 / Unicode paths, overlapped startup and lower idle memory; T1 and emoji interning carry over |
| [v0.10.1](./docs/plans/0.10.1.md) | Release record (2026-11-08) — macOS pointer-hide, key-window and Kitty function-key fixes; first release built by the tag-triggered CI workflow |
| [v0.10.0](./docs/plans/0.10.0.md) | Release record (2026-11-08) — ships the direct Metal/Vulkan renderer, native AppKit/X11 windowing, native OS font/image engines and the SIMD VT/search core; native Wayland, the macOS `winit` benchmark and the size/RAM targets carry over (listed in the record) |
| [v0.9.0](./docs/plans/0.9.0.md) | Release record (2026-11-05) — ships the v0.8.1 fixes, tab drag-and-drop and the Linux title bar |
| [v0.8.1](./docs/plans/0.8.1.md) | Historical record — shipped in v0.9.0 (never tagged) |
| [v0.8.0](./docs/plans/0.8.0.md) | Release record (2026-11-04) — ships the v0.7.3 and v0.7.4 items; open follow-ups are listed in the record |
| [v0.7.4](./docs/plans/0.7.4.md) | Historical record — items 2.1–2.8 shipped in v0.8.0 (never tagged); Linux feature validation confirmed; historical measurement limits retained |
| [v0.7.3](./docs/plans/0.7.3.md) | Historical record — 6/6 shipped in v0.8.0 (never tagged); Linux feature validation confirmed; macOS UI verified by the user (2026-11-12) |
| [v0.7.2](./docs/plans/0.7.2.md) | Release record — runtime-confirmed bug, security and platform fixes |
| [v0.7.1](./docs/plans/0.7.1.md) | Historical release record |
| [v0.7.0](./docs/plans/0.7.0.md) | Historical release record |
| [v0.6.0](./docs/plans/0.6.0.md) | Historical release record |
| [v0.5.0](./docs/plans/0.5.0.md) | Historical release record |
| [v0.4.1](./docs/plans/0.4.1.md) | Historical release record |
| [v0.4.0](./docs/plans/0.4.0.md) | Historical release record |
| [v0.3.0](./docs/plans/0.3.0.md) | Tag record; no roadmap at this release |
| [v0.2.0](./docs/plans/0.2.0.md) | Tag record; no roadmap at this release |
| [v0.1.0](./docs/plans/0.1.0.md) | Tag record; no roadmap at this release |

The unversioned feature and manual-test catalog is filed under v0.4.0, where a
roadmap first exists in the local release tags. The unversioned memory audit is
filed under v0.4.1, where that section first appears. These groupings do not
assert exact introduction versions for every individual item.

Detailed structural refactor plans and the Yosh implementation plan remain in
`docs/plans/` and are linked from their release records. Outstanding structural
follow-ups are in v0.8.0; shipped refactor results are in v0.7.1.

## macOS app activation

Merged reuse and native notification integration ship in v0.13.0 with explicit
limits. Real app-ID delivery, exact-pane routing, cold relaunch, window-state
and quit-path checks are recorded in the
[validation report](./docs/validation/macos-app-activation-2026-11-15.md).
Remaining acceptance, cross-process foreground activation, older macOS and
cross-UID runtime checks move to [v0.14.0](./docs/plans/0.14.0.md#macos-app-activation-acceptance).

## Current platform priority (2026-11-16)

macOS is the primary usage platform and the active v0.14.0 focus. The
maintainer reports Linux is not yet stable; Linux-specific fixes and remaining
Wayland acceptance/integration are deferred and unscheduled in the
[v0.18.0 backlog](./docs/plans/0.18.0.md).
Historical Linux results below describe their original tested scope and do
not establish current Linux stability. Shared-code changes still follow the
project's platform compatibility and verification rules.

## macOS APC buffer retention (2026-11-16)

- [x] Optional v0.14.0 retention investigation: keep the existing <=64 KiB
  per-grid reuse policy. Native parser/Kitty probe and grid tests confirm reuse
  and reset/clear release; no production-code change or app-level performance
  improvement is claimed. See the
  [evidence and limits](./docs/validation/2026-11-16-macos-apc-retention.md).

## Release tooling

- [x] **Do not depend on `ziglang.org` in the release workflow** (planned for the release after v0.16.0)
  - `release.yml` now tries `ziglang.freetls.fastly.net` and `pkg.hexops.org/zig` before `ziglang.org`, drops a source that is slow or fails the pinned SHA-256, and moves on. Checked locally against a stub server; the real release job has not run with it.

## Verification debt

- [x] **Linux: regenerate `shader.spv` for the full-width tab slots**
  - Found 2026-12-19 while aligning the two-tab boundary with the 50/50 split divider (`fix/tab-split-alignment`): `shader.metal` and `shader.wgsl` now place tab pills with `tab_start`/`tab_end` over the full grid width, but `src/render/shaders/shader.spv` (loaded at `src/render/backend/linux_gpu/device.rs:9`) was not rebuilt (no WGSL-to-SPIR-V toolchain on the machine) and still splits `cols - 2` by floor.
  - Until it is rebuilt, Linux draws the pills one or two columns off the titles, hit test and drag, which use the new math. The edited WGSL is also unvalidated: nothing in the build parses it.
  - Fix: compile `shader.wgsl` to SPIR-V (validating it), replace `shader.spv`, then check two tabs plus a vertical split on Linux.
  - Rebuilt 2026-12-22 (naga 30.0.2, SPIR-V 1.0; 48,808 bytes against 47,208, inside the Linux binary budget). The WGSL translated to Metal passes the offscreen tab tests, and the interface matches the old module. Drawn on Linux 2026-12-24 (X11 under Xvfb with software Vulkan): with two tabs and a vertical split, and with ten tabs at 80 columns, each pill is on its own title and the tab boundary on the divider. Not checked on Wayland, a real GPU or a fractional scale.

- [x] **Tab strip follow-ups from the full-width tab slots review (2026-12-19, #195)**
  - Narrow last tab: the last tab gives up the New Tab button's two columns, so with many tabs it drops its title first (80 cols, 16 tabs: 3 columns against 5), and in very narrow windows it can reach zero width and stop being clickable (10 cols, 4 tabs: `(8, 8)` from `tab_bar::span`). Consider a minimum width for the last tab.
  - Possible one-frame blank tab while dragging: when a tab is dropped into the last slot, the displaced tab moves to slot n-2 with its full width, so `tab_bar::shifted_span` returns `None` until its shift decays about two columns (`src/app/tab_anim.rs`). Not reproduced; settle it with a `TabAnim` test (move n-2 to n-1, one 8 ms tick, then `shifted_span(..).is_some()`), and if that fails, clip the span to the strip end instead of rejecting it, in Rust and both shaders.
  - Naming: `strip_columns` is re-exported as `tab_strip_end`, and `Renderer::tab_layout_cols()` only returns `grid_size().0`; keep one name and drop the pass-through.
  - Fixed 2026-12-22: below 8 columns per tab the tabs share the strip evenly (widths differ by at most one); the blank tab was reproduced (80 columns, 10 tabs) and a sliding tab is now clipped in Rust and both shaders; `strip_columns` is the only name. Tabs were not dragged in the running app.

- [x] **macOS event loop may starve window events while a pane floods output (ISSUE-043 variant)**
  - Found 2026-11-26 while fixing ISSUE-043 on Linux: `run_handlers_unpooled` in `src/platform/macos/native/app.rs` drains user events with `while let Ok(..) = rx.try_recv()`, the pattern that starved X11 input (each `WakeUp` re-arms the waker and renders; output arriving during the render queues the next `WakeUp`, so the drain never ends while output streams).
  - Not reproduced on macOS: whether a render there blocks long enough to re-queue a `WakeUp` is unknown. Verify first (V-04 on macOS: flood one pane, type into another, Ctrl+C in the flooding one), then apply the Linux fix (deliver only the events queued when the cycle starts) with its regression test.
  - Manual run on macOS (2026-12-13, v0.15.0 acceptance): with `yes` flooding one split, typing in the other and Ctrl+C responded. One run; not reproduced, so no fix was made and the item stays open.
  - Reproduced and fixed 2026-12-22: under output one cycle delivered up to 86 events queued after it started (longest drain 1446 ms); a cycle now delivers only what was queued when it began (34 ms, 0 late events), as on Linux.

- [x] Manually test Kitty keys in the real app: letters, `Ctrl`/`Alt`+letter, `Esc`, `Tab` vs `Ctrl+I`, key repeat (verify `key_without_modifiers()` on macOS)
- [x] Manually test OSC 8 hover (`Cmd`/`Ctrl` + mouse move underlines the link, preview pill shows the URI)
- [x] **Historical Linux feature and stability validation** (user-confirmed, 2026-11-04)
  - At that checkpoint, the maintainer reported the tested Linux features stable. Superseded as a current stability assessment by the 2026-11-16 scope decision above; newer outstanding Linux/Wayland checks remain deferred.
  - This supersedes the outstanding Kitty lock modifier, Quick Terminal (X11/Wayland), real `xdg-open`, and fish-on-Linux checks. See the [validation status](./docs/validation/linux-status-2026-11-04.md) for evidence scope.

- [x] **Intermittent 47 MB footprint with all windows closed (macOS)**
  - Closed as not reproduced (2026-11-12): 20 more runs at `a307298` under load 10–26 gave 31 MB (16), 33 MB (2) and 40 MB (2, at the two highest loads), never 47 MB; all under the 50 MB budget. Reopen if a 0-window run exceeds 50 MB. See the [close-out report](./docs/validation/2026-11-12-macos-closeout.md).
  - During v0.11.1 validation (2026-11-11) the 0-window footprint stayed at 47 MB in 7 of 18 runs of the release build, the level from before the drawable fix `79d44ef`; v0.11.0 gave 28–32 MB in 8 alternating runs. 78 later runs (v0.11.0, `15bca71`, `d37a085`, `a0f7ebc`, `86967b8` and the release build) never showed it, so it is not reproduced and no fix was made. Suspected timing under system load. Method and data: [validation report](./docs/validation/release-0.11.1.md).

- [x] **Occlusion events are never emitted (macOS and Linux)**
  - Scheduled for [v0.13.0](./docs/plans/0.13.0.md).
  - Found in the 2026-11-11 performance review: no platform sends `WindowEvent::Occluded`, so `State::occluded` is always `false`. Covered or minimized windows keep rendering on PTY output and their drawables are never shrunk. Needs an emitter in `src/platform/{macos,linux}/` and its own plan. See [finding 2](./docs/validation/2026-11-11-perf-review.md).
  - macOS fixed (2026-11-12): the window delegate handles `windowDidChangeOcclusionState:` and reports `Occluded` when `occlusionState` loses `NSWindowOcclusionStateVisible` (covered, minimized, hidden, other Space). A hidden window keeps its grid size while its drawables are shrunk (`render/renderer/extent.rs`) and is not drawn on PTY output. Unit-tested; the running app (minimize, cover, switch Space, native tabs, Quick Terminal, a minimized `vim` across a config reload) was checked by the user on 2026-11-12.
  - Linux fixed (2026-11-13): X11 map/unmap, `_NET_WM_STATE_HIDDEN` and `VisibilityNotify` (`FullyObscured`) report `Occluded`; a minimized window under GNOME (XWayland) went from 34–35 to 3 CPU ticks per 5 s with a shell printing ~100 lines/s. Covering by another window was not checked (the compositor reports `Unobscured`). See [v0.13.0](./docs/plans/0.13.0.md).

- [x] **Plans B and C of the 2026-11-11 review (Vulkan) need a run on real Linux hardware**
  - Closed (2026-11-13): the maintainer confirms every `fix(linux)` commit shipped in v0.12.0 was verified on real Linux hardware.
  - The code is done and passes in an x86_64 container (lavapipe, Xvfb, validation layers); the manual checklists in [plan B](./docs/plans/2026-11-11-review-fixes-b-vulkan-robustness.md) and [plan C](./docs/plans/2026-11-11-review-fixes-c-vulkan-images.md) are open. The macOS GUI runs of the perf plan's Step 3 items 1–4 and plan A's Task 5 Step 5 were checked by the user on 2026-11-12 and pass.

- [ ] **LLM assistant release validation on additional environments**
  - Not scheduled: descoped from [v0.13.0](./docs/plans/0.13.0.md#deferred) on 2026-11-13 as nice to have; planned again only if an issue is opened.
  - Implementation is complete (see [implementation record](./docs/plans/yosh_implementation_plan.md#implementation-record-2026-11-01)); mock provider/tool/continuation/cancellation/compaction tests and isolated zsh/Bash 3.2 smoke tests pass.
  - Linux feature validation is complete per the user confirmation above. Separate provider/version coverage and quantitative memory measurements remain in the v0.8.0 follow-ups. These are release validation, not unimplemented assistant features.
  - Anthropic live-provider smoke test **passed** (2026-11-01, `LITTY_AI_LIVE_MODEL=claude-haiku-5-5`, `bash scripts/test-ai-live.sh`, 1 passed in 9.57s): docs + scrollback tool round trips + chat; pending suggestion + edited execution + continuation; context compaction + post-compaction request; transport cancellation in 221 ms. See [scope](./docs/validation/ai-live-validation.md). Other providers (OpenAI, OpenRouter, etc.) were not live-tested.
  - Nushell 0.116.1 (aarch64 Linux container, official GitHub release binary, checksum not verified: no SHA file published at the tried URL) **passed** `python3 scripts/test-yo-shells.py` after a fix: `src/shell/litty.nu` used `char escape`, which no longer exists, so the script errored on load and never emitted `778;init;direct` (`yo` was dead on current Nushell). Now uses `char -i 27`. The harness also answers `ESC[6n` cursor queries and waits longer for Nushell's first start. Older Nushell versions (header claims 0.101+) were not tested.
  - Idle profile, macOS arm64 release build, 1 window/1 tab, no `yo` used (2026-11-01): CPU **0.0%** (CPU time flat at 0.49 s over 60 s, matches `ControlFlow::Wait`); RSS ~113 MB; `footprint` **84 MB**, of which 45 MB is IOSurface (window swapchain), ~11 MB Malloc Small, ~7 MB IOAccelerator. Meets the 85 MB `+bench-ram` budget but **not** the <50 MB invariant in `CLAUDE.md` if GPU surfaces are counted; heap alone is ~12 MB. The invariant needs a decision on what it measures. Per-session memory after `yo` is not measured.
  - Real-app keyboard checks (Ctrl+C, queued Enter, prompt repaint, editable prefill) were done by hand in a real GPU window (2026-11-02, v0.7.1). Linux feature checks are now complete per user confirmation (2026-11-04).

## Atlas safety (2026-11-15)

- [x] Extreme cell adjustments clamp to 1–2048 before atlas sizing, preventing
  zero-slot division and scratch-size overflow. See the
  [implementation and verification record](./docs/plans/2026-11-15-atlas-cell-bounds.md).

## Review follow-ups (2026-11-11)

From [the 2026-11-11 review](./docs/reviews/2026-11-11-linux-history-ai-graphics.md). Not scheduled.

- [x] **Linux: native Wayland backend preview.** All seven backend phases are implemented and merged (`129dc36`); opt in with `LITTY_BACKEND=wayland`. X11 remains the default.
  - Moved to its own plan and branch (decided 2026-11-13): [Wayland backend](./docs/plans/wayland-backend.md). The merged preview ships in v0.13.0; unfinished acceptance is deferred in the [v0.18.0 backlog](./docs/plans/0.18.0.md).
  - [x] Phase 1 (window and surface) done on `feat/wayland-window` (2026-11-13), opt-in with `LITTY_BACKEND=wayland`: an `xdg_toplevel` (app id `litty`) on one shared connection, Vulkan surface, configure, resize, title, close, and redraws paced by frame callbacks. Checked on Ubuntu GNOME (mutter): the window opens and draws, idle costs 1 CPU tick per 5 s (cursor blink), and a headless Weston smoke test (`scripts/linux/wayland_smoke.py`) checks open, a compositor-driven resize, frame callbacks and close. Terminal output is paced too: `yes` in the window presents ~60 frames/s, each after its frame callback. Known cost: each presented frame allocates the `wl_callback` proxy wayland-rs creates for the frame request (no way to reuse one). The remaining backend phases have since landed; X11 stays the default.
  - [x] Phase 2 (input) done on `feat/wayland-input` (2026-11-14): keyboard through the compositor's xkb keymap (libxkbcommon loaded at run time with `xkbcommon-dl`, so the binary still links only libc), keys named by keysym so remaps such as `caps:escape` apply, client key repeat on a timerfd (and the compositor's own, `wl_keyboard` v10), pointer motion, buttons and wheel/touchpad scroll, and cursors through `wp_cursor_shape_v1` with a cursor-theme fallback. Checked on Ubuntu GNOME (mutter): the keymap compiles and the cursor shape is set on enter; a headless sway smoke test (`scripts/linux/wayland_sway_smoke.py`, `wtype`/`wlrctl`) checks shifted text, Ctrl, client key repeat and cursor-shape binding. Dead keys and Compose landed in phase 5; horizontal scroll remains unsupported.
  - [x] Phase 3 (scale and outputs) done on `feat/wayland-scale` (2026-11-14): `wp_fractional_scale_v1` through a `wp_viewport` (integer scale as the fallback, scale 1 without a viewporter), pointer and touchpad positions in buffer pixels, and `current_monitor` from the output the window is on (current mode size and refresh rate). Checked on Ubuntu GNOME at 125%: a 968x620 window draws a 1210x775 buffer and reports 60 Hz; the sway smoke test checks a 150% output (682x426 logical, 1023x639 buffer). Integrated checks passed scale changes 100–200% and moves between virtual sway outputs at 200% and 125%, plus KWin startup scales 100–200%. Live KDE 6.6.6 scale changes 100–200% also passed on the physical panel; physical mixed-DPI moves remain unchecked.
  - [x] Phase 4 (decorations) done on `feat/wayland-decorations` (2026-11-14): Litty's own title bar on Wayland as on X11 (decided 2026-11-14), moved and resized through `xdg_toplevel.move`/`resize`; where the compositor frames the window anyway (sway, tiled windows) the title band, rounded corners and resize edges go away and come back when the frame is handed back. Checked by the sway smoke test (25 rows tiled, 23 floating, 25 again). Live KDE title-bar move and resize-edge pointer gestures passed; human-operated physical pointer/touchpad checks remain open.
  - [x] Phase 5 (text input) done on `feat/wayland-text-input` (2026-11-14): optional text-input-v3 per seat, preedit/commit at `done`, focus/enable lifecycle and candidate rectangles in logical pixels; locale-based dead keys/Compose through libxkbcommon. GNOME protocol smoke passed (bind, enter, enable, candidate rectangle, done, leave); the live Telex test (`scripts/linux/wayland_text_input_smoke.py --telex`) sends `tieengs vieetj` through IBus Unikey and checks `tiếng việt` at the PTY. Unicode composition, event ordering and candidate updates after geometry changes have unit tests. Live KDE also passed Telex and stable-keycode dead keys/Compose. A follow-up fix preserves Compose state across keymap swaps: four regression tests and the exact KDE portal keysym reproduction pass (`é`, `©`). Candidate popup appearance and live wlroots IME remain open.
  - [x] Phase 6 (clipboard and file drops) done on `feat/wayland-clipboard` (2026-11-14): clipboard and primary selection use the existing connection; a small local patch to smithay-clipboard 0.7.3 hands file drops from the same data device to bounded readers, since a second device loses events on GNOME. Local file URI lists paste shell-quoted paths; transfer size, time and concurrency are bounded. Checked with a GTK4 peer on GNOME: clipboard and primary both ways, and consecutive multi-file drops with spaces, quotes and Vietnamese names, with Copy completion and no protocol errors. See `scripts/linux/wayland_data_smoke.py`. Live KDE also passed clipboard/primary payload round trips, GTK4 drops and two real Dolphin multi-file drops. Live wlroots data transfer remains unchecked.
  - [x] Phase 7 backend (occlusion and activation) implemented on `feat/wayland-activation` (2026-11-14): a one-shot 500 ms frame watchdog reports advisory occlusion and callbacks restore rendering; visual timers stop while hidden. Optional xdg-activation uses recent input grants for focus and consumes launcher tokens once before spawning shells. GNOME live test checks launch, hidden animation/CPU, asynchronous bell attention, restoration and a keyboard-triggered new-window focus request. Notification click callbacks and single-instance token forwarding are app-level follow-ups (no such callback/IPC exists today). Headless KWin also passed minimize/workspace rendering stop and recovery, hidden bell activation and clean close; live KDE also passed minimize and workspace relocation/recovery. Broader focus policy, live sway and GPU stalls remain unchecked.
- [x] **Wayland preview phase closed (2026-11-15, maintainer scope decision).** GNOME and KDE live tests, Weston/sway/KWin headless, merged-main regression checks and Linux RAM/CPU probes passed. KDE includes Telex, data transfer/Dolphin drops, pointer move/resize, minimize/workspace recovery and live scaling; see the [KDE report](./docs/validation/wayland-kde-2026-11-15.md). Broader desktop acceptance and app integration are deferred beyond this completed preview phase: live sway IME/data transfer, candidate popup visuals, physical input/mixed-DPI monitors, GPU stalls, notification click-through and single-instance token forwarding. Remaining checks stay unverified in the [acceptance checklist](./docs/plans/wayland-backend.md#acceptance-checklist); see the [integrated test report](./docs/validation/wayland-integrated-2026-11-14.md) for existing evidence. X11 remains the default. Notification click-through and single-instance token forwarding were completed later in [v0.14.0](./docs/plans/0.14.0.md).
- [x] **Linux: IME and dead keys.** `set_ime_allowed` is a no-op and X11 text comes from `XLookupString` without XIM.
  - Fixed on X11 (2026-11-12): windows connect to the XIM server `XMODIFIERS` names (on-the-spot preedit, candidate window at the cursor) and fall back to Xlib's built-in method for dead keys and Compose; a server that starts late or restarts is picked up. Checked in the real app under XWayland (GNOME) with synthetic keys: IBus Unikey Telex `tieengs vieetj` commits `tiếng việt` with preedit `a`→`â` (`main`: raw letters), `dead_acute e` gives `é` and `Multi_key o c` gives `©` (`main`: `e`, `oc`); late start, crash and restart of `ibus-x11` all recover, in every open window (2026-11-12, two windows: `tiếng`/`việt` after a late start, `aé` while it is down, `đâ` after a restart). Xlib's input method calls are serialised process-wide (parallel tests crashed in libX11), the candidate-window spot is sent from the event loop rather than while rendering, and keycode-0 presses another client sends are not looked up (libX11's built-in method reads an uninitialised compose-tree entry for them). Since then dead keys and Compose typed with `XSendEvent` no longer compose (the `é`/`©` check above used them; hardware keys and XTEST are unaffected but could not be injected here under GNOME on Wayland). Not supported (descoped 2026-11-13): Xlib returns the composed text of a sent key as a sent keycode-0 press, which cannot be told from a forged one, and looking those up would bring back the libX11 crash; real keyboards and XTEST-based tools are expected to compose (not checked, see above). The settings portal is reached only at `DBUS_SESSION_BUS_ADDRESS` or `$XDG_RUNTIME_DIR/bus`, never through D-Bus autolaunch. GNOME on Wayland does not run `ibus-x11`, so there IBus reaches Litty only once it is started by hand or through the Wayland backend (text-input), which is part of the item above.
- [x] **Linux: `_NET_WM_NAME` and `WM_CLASS`.** Non-ASCII titles are garbled and desktops cannot match the window to its `.desktop` entry.
  - Fixed (2026-11-12): `WM_CLASS` is `litty`, `litty` (`91de8c7`); titles are also set as `_NET_WM_NAME` (`UTF8_STRING`) on creation and on every title change. Checked with `xprop` on the real app under XWayland (GNOME): an OSC 2 title `litty e2e — Tiếng Việt ✓ 日本語` is read back unchanged; on `main` the property is missing. `WM_NAME` is now encoded per ICCCM (2026-11-13): `STRING` when Latin-1 holds the title, `COMPOUND_TEXT` otherwise, so window managers that ignore EWMH show it too (read back under Xvfb; a real non-EWMH window manager is still to be checked on Linux).
- [x] **Linux: per-window Vulkan frame state.** One command buffer, two descriptor sets and the uniform buffers are shared by all windows. The validation layers report the command buffer being reset, begun and submitted while still pending (`VUID-vkResetCommandBuffer-commandBuffer-00045`, `-00049`, `-00071`) when a second window opens (2026-11-12, lavapipe).
  - Fixed (2026-11-12) by waiting instead of duplicating the state: a frame or upload first waits for the last frame submitted by any window (`VulkanCore::wait_for_last_frame`). With one window that fence was already waited for when the image was acquired, so nothing changes; with several, a window's recording waits for the other window's GPU work. Reproduced on an Intel UHD 620 (Mesa, XWayland, Khronos validation layer 1.4.341): opening a second window on `main` gave 10 each of `-00045`, `-00049`, `-00071` and 2 of `VUID-VkPresentInfoKHR-pImageIndices-01430`; on the fix, none in three runs. Per-window state would let windows record while another's frame runs; not needed for a terminal's frame times.
- [x] **Linux: one `render_done` semaphore per surface.** It is signaled again while the presentation engine may still wait on it (`VUID-vkQueueSubmit-pSignalSemaphores-00067`, with one window too; 2026-11-12, Intel UHD 620). Needs one semaphore per swapchain image.
  - Fixed (2026-11-12, `bb2a680`): one semaphore per swapchain image, picked by the acquired image index. Two windows under the validation layer on `main` gave 8 of `-00067`; on the fix, none.
- [x] **Linux: check `vkQueueSubmit` and creation results**; pick the physical device by present support and device type.
  - Fixed (2026-11-12, `5ba9871`, `702148d`): every creation, submit and present result is checked; a failed setup step falls back or skips the draw with a `litty: ... failed (VkResult n)` line instead of using a null handle. The device is the first non-CPU one with a graphics queue, swapchain support and SPIR-V 1.1 (or the storage-buffer extension), software renderers last. The device is picked before any window exists, so present support is checked when a window's surface is created. Fault-injection tests cover setup, buffers, textures, swapchains and every frame step (2026-11-13, see [v0.13.0](./docs/plans/0.13.0.md)).
- [x] **macOS: custom shaders beyond simple ones.** The GLSL is turned into Metal by text replacement, so many ordinary Shadertoy shaders do not compile: helpers that use `iTime`, `iResolution` or `iChannel0`, `mod`, `atan(y, x)`, global `const`, `in`/`out`/`inout` of other types; `check` also refuses `float a = 1.0, b = 0.5;`.
  - Found while fixing RV-94 (2026-12-23), which made simple shaders and both files in `examples/shaders/` work again; they had failed since v0.10.0.
  - Fixed (2026-12-26, #363): translated with `naga`, as on Linux, in a short-lived child process on both, since a bad shader can make `naga` panic. Not supported: sampler parameters and `iChannelResolution`.
  - Small faults left: an undeclared `sample`, `buffer` or `shared` is reported without the user's line; a `#define` of such a name inside `#if 0` makes a variable of that name fail; if another process inherits the translator's stdin, a good shader can time out (1 of 4,500 stress runs) and stays off until a config reload. macOS cannot cap the translator's memory, only its time.
- [x] **Linux: custom shaders** (GLSL to SPIR-V, offscreen targets).
  - Done (2026-11-13): the Shadertoy snippet is wrapped as GLSL 450 (uniforms as push constants, `iChannel0` the previous pass's render target) and compiled to SPIR-V with `naga` when the config loads; compile errors name the line in the user's file. Render targets end their pass ready to be sampled, and every pass orders its drawing against the sampling around it. Checked in the real app (XWayland, GNOME): an invert shader turned the window from mean RGB (1, 1, 1) to (254, 254, 254), right side up. See [v0.13.0](./docs/plans/0.13.0.md).
- [x] **Linux: batch glyph uploads** into one submission per frame. A new sampled texture also costs two submissions (layout transition, then the first upload).
  - Fixed (2026-11-12, `fe5fd57`): uploads and layout transitions record into a batch submitted with the frame. `glyph_upload_cost` (release, Intel UHD 620): 64 new glyphs 8.1 ms to 1.2 ms, 1024 new glyphs 131 ms to 8 ms.
- [x] **Linux: `shader.spv` needs Vulkan 1.1.** It declares `SPV_KHR_storage_buffer_storage_class` while the instance asks for Vulkan 1.0 without that extension (`VUID-VkShaderModuleCreateInfo-pCode-08742`).
  - Fixed (2026-11-12, `5ba9871`): the instance asks for Vulkan 1.1 when the loader has it, and a 1.0 device enables `VK_KHR_storage_buffer_storage_class`. `main` gave 2 of `-08742` with two windows; the fix, none.
- [x] **Linux: `precise_scroll_gpu_pixels` crashes.** The ignored GPU test passes a texture view as a framebuffer and segfaults with a real Vulkan device.
  - Fixed (2026-11-12, `aa1b7b9`): render-target textures own a framebuffer with offscreen render passes, and an unknown target records no pass. The test segfaulted on `main` and now passes with its pixel checks and no validation errors.
- [x] **Linux: `custom-shader` warning.** It is printed once per window and worded as a compile error; say once that the key is unsupported.
  - Fixed (2026-11-12, `ab2de85`): one `custom-shader is not supported on Linux yet` line per process, however many windows open. Gone since custom shaders run on Linux (2026-11-13).
- [x] **Graphics: unsupported Kitty `a=d` selectors** return an error without changing image data or placements (2026-11-12). Alternate-screen scoping done 2026-11-13: deletions touch only the active screen's placements, and `A`/`I` free only unused images transmitted on that screen; `d=I` with `p=` removes only that placement; same-id placements on the two screens no longer replace each other (see [v0.13.0](./docs/plans/0.13.0.md#graphics)).
- [x] **Graphics: `t=f`/`t=t` failure replies** use the same `EPERM` for read, decompression and image-decoding failures (2026-11-12). Superseded by "Kitty file and shared-memory media refused" below (2026-12-18).
- [x] **Graphics: Kitty file and shared-memory media refused** (CWE-200, 2026-12-18): `t=f`, `t=t` and `t=s` name local objects chosen by whatever prints to the terminal, also a remote SSH host, and the `OK`/`EPERM` reply told it which files exist and their minimum size. They are now refused with one `EINVAL:unsupported transmission medium` before any filesystem or shared-memory access; direct (`t=d`) transmission is unchanged.
- [x] **Graphics: `I=` replies and APNG fallback**: numbered transmissions reply with the assigned id; valid APNGs with later partial frames show the full default image while malformed default images remain rejected (2026-11-12).
- [x] **History: background reload and bounded deletes**: history reloads offload to a background worker; deletions are queued and processed sequentially without silent drops or corrupting rewrites (2026-11-12).
- [x] **Linux: window stubs.** `current_monitor` reports 1920x1080 at 60 Hz, `theme` is always dark, `set_fullscreen` only stores a flag.
  - Partly fixed (2026-11-12): the X11 window now shows the requested cursor icon (`23ba626`) and hides the pointer while typing (`e30ab0f`); maximize and fullscreen changes made by the window manager are read from `_NET_WM_STATE` (`7652831`).
  - Fixed (2026-11-12): `current_monitor` reads RandR (the monitor under the window centre; a 3072x1728 panel reports 59941 mHz where `main` reported 60000). `theme` and `system_dark` follow the XDG settings portal `color-scheme` (no preference, like a missing portal, keeps the dark default), and light/dark switches reach the app live: switching GNOME to Light and back sends `CSI ?997;2n` then `;1n` to a pane in mode 2031 (`main`: nothing). `set_fullscreen` asks the WM through `_NET_WM_STATE` (checked against mutter by an ignored test); the `toggle_fullscreen` action calls it (F11 on Linux).
- [x] **AI: stable system prefix and cancellation**: exit status travels in changing user context, and cancellation records a skipped command only once when a suggestion existed (2026-11-12).

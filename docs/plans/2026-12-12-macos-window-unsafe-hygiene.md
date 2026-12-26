# macOS native window: unsafe hygiene Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** every `unsafe` in `src/platform/macos/native/window.rs` is either removed or carries a `// SAFETY:` comment that states the invariant it relies on, enforced by clippy; the `NSWindow` allocated in `NativeWindow::create` is owned by an RAII guard so no early return or panic leaks it.
**Architecture:** no ADR. A private owned-reference guard (`OwnedId`) local to `window.rs`; a module-level `#![deny(clippy::undocumented_unsafe_blocks)]`.
**Tech Stack:** Rust 2024, raw Objective-C runtime via `crate::platform::macos::objc` (`msg_send!`, `class`, `Id`).
**Branch:** `refactor/macos-window-unsafe`, cut from `main` (not from `feat/window-border`).
**Plan review:** Approved, round 2; rejected: none

This is phase 1 of the tech-debt series the user asked for; later phases are listed as follow-ups in the Scope Map.

## Confirmed Requirements
- Start with `src/platform/macos/native/window.rs`: SAFETY comments and an RAII guard (user request, 2026-12-12).

## Decision Log
none: no business decision; the choices below are technical.

## Scope Map
Invariant: *no `unsafe` block, `unsafe impl` or `unsafe fn` in `macos/native/window.rs` without a stated safety invariant, and no Objective-C object allocated in `NativeWindow::create` outlives a failed or panicking `create`.*

| Path | Decision |
|---|---|
| `NativeWindow::create` — `NSWindow` from `alloc`/`initWithContentRect:…` leaked when `class(c"LittyView")` returns `None` (`?` at window.rs:346, after alloc at :321) | in (Task 2) |
| `NativeWindow::create` — `LittyView` instance (alloc :347, released :359; no early return between) | in (Task 2: stays as is, comment only, no guard needed) |
| `NSTrackingArea` in `create` (alloc :371, released :383; null-checked) | in (Task 3: comment only) |
| `allocate_window_id` — `transmute::<u64, WindowId>` (:663) | in (Task 1: replaced by `WindowId::from_raw`, removing the `unsafe`) |
| `pub fn NativeWindow::new` (:288) takes any pointer that `Drop` later releases | in (Task 2: private `unsafe fn` with `# Safety`) |
| `unsafe impl Send/Sync for NativeWindowInner` (:200–201) | in (Task 3; its SAFETY claim must first be verified, see Task 3 step 1) |
| Delegate class registration + callbacks, `Drop`, getters/setters, `hand_key_to_frontmost_window`, `primary_screen_height`, `center_on_main_screen`, `modifierFlags` read (:41) | in (Task 3) |
| `initWithFrame:` returning nil for `LittyView` is not checked (:348) | out (follow-up: return `Err`; behavior change on a path not reachable in practice) |
| `static mut SHARED_DELEGATE` → `AtomicPtr` or `OnceLock` | out (follow-up: structural change, separate refactor) |
| Merge `OwnedId` with `Retained` in `src/platform/macos/app.rs:258` | out (follow-up: shared owned-reference type in `objc.rs`) |
| `src/platform/linux/native/window.rs` `unsafe impl Send/Sync` (:71–72) | out (follow-up phase: needs its own soundness check of `RawHandle`/`Backend`) |
| Other macOS files short of SAFETY comments: `native/view.rs` (25 unsafe / 0 SAFETY), `native/events.rs` (8/0), `notifications.rs` (13/0), `native/app.rs` (20/5), `activation.rs` (18/5), `macos/window.rs` (16/3), `macos/app.rs` (19/13), `tabs.rs` (3/2), `objc.rs` (17/6), `native_clipboard.rs` (2/0), `dialog.rs` (6/1), `input.rs` (6/3) | out (follow-up phases, one plan per file group, same pattern as this plan) |

## Impact Map
| Changed symbol | Caller | Before / after | Status |
|---|---|---|---|
| `allocate_window_id` (body only) | `NativeWindow::create` (window.rs:300), any other caller found by `grep -rn allocate_window_id src` | ids 1, 2, 3… / same | unchanged — pinned by Task 1 test |
| `NativeWindow::new` (`pub fn` → private `unsafe fn`) | `NativeWindow::create` (window.rs:403), the only caller (`grep -rn "NativeWindow::new" src tests`) | safe call / call inside `create`'s `unsafe` block | unchanged — compiles only if no other caller exists |
| `NativeWindow::create` (internal ownership only; signature unchanged) | `src/platform/gui.rs:743` | success: same `NativeWindow`; error: `Err` + leaked NSWindow / `Err`, NSWindow released | success unchanged (e2e check, Task 4); error path intended (Task 2) |

## Existing Data & States
none: no persisted change; windows are created fresh per process.

## Global Constraints
- Project rules: `CLAUDE.md` (verification list, commit format, platform parity). Global rules: `~/.claude/CLAUDE.md`.
- macOS-only file: every change stays inside `#[cfg(target_os = "macos")]` code; the Linux target must still compile (`cargo check --target x86_64-unknown-linux-gnu`).
- No `Cell` size, hot-path, or locking change.
- Verification per task: `cargo test --bin litty platform::macos::native::window` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`.
- Commits: only when the user asks. Each task ends with a `Ready to commit` checkpoint.

## Technical Defaults
- Guard local to `window.rs` (`OwnedId`), not a shared type — keeps scope to one file; merging with `Retained` is a follow-up.
- Enforcement by `#![deny(clippy::undocumented_unsafe_blocks)]` as the first inner attribute of `window.rs` — scoped to this file so other files are not broken before their phase. `unsafe fn` gets a `/// # Safety` doc section (not checked by that lint for private fns; checked in review).
- An `unsafe` replaceable by a safe API is removed instead of documented (`transmute` → `WindowId::from_raw`).
- Guard tests observe deallocation through an Objective-C weak reference (`objc_initWeak` / `objc_loadWeakRetained`), the same technique as `survives` in `src/platform/macos/native/app.rs:481`.

## Risks & Rollback
| Risk | Mitigation | Revert |
|---|---|---|
| `into_raw` forgotten on the success path → window released twice (crash on close) | Task 2 code shows `into_raw()` at the single `Ok`; e2e open/close check in Task 4 | revert Task 2 commit |
| SAFETY comment states an invariant that is false (e.g. Send/Sync used off the main thread) | Task 3 step 1 verifies thread use before writing it; if false, stop and route to `bugfix-strict` | n/a (comment only) |
| clippy lint needs the comment placed differently than expected (`unsafe fn … { unsafe {` on one line) | Task 3 splits such blocks onto their own line | revert Task 3 commit |

### Task 1: Replace the transmute in `allocate_window_id`
**Type:** refactor · **Test level:** unit
**Files:** `src/platform/macos/native/window.rs:661-664` and its `mod tests` (:667)
**Interfaces:** Consumes `WindowId::from_raw(u64) -> WindowId`, `WindowId::raw(&self) -> u64` (`src/platform/gui.rs:17,22`). Produces `pub fn allocate_window_id() -> WindowId` (signature unchanged).
RED: n/a — behavior-preserving, covered by the characterization test below.

- [x] Add the characterization test to `mod tests` in `window.rs`:
```rust
    #[test]
    fn window_ids_are_allocated_in_increasing_order() {
        let first = allocate_window_id().raw();
        let second = allocate_window_id().raw();
        assert!(first >= 1, "ids start at 1, got {first}");
        assert!(second > first, "{second} follows {first}");
    }
```
- [x] Run `cargo test --bin litty platform::macos::native::window::tests::window_ids_are_allocated_in_increasing_order` — expect PASS on the current code.
- [x] Replace the body:
```rust
pub fn allocate_window_id() -> WindowId {
    WindowId::from_raw(NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed))
}
```
- [x] Run the same test — expect PASS. Run `cargo clippy --all-targets -- -D warnings` — expect no warnings.
- [x] Ready to commit: `src/platform/macos/native/window.rs` — "refactor(macos): build window ids with WindowId::from_raw"

### Task 2: Own the NSWindow in `create` with an RAII guard
**Type:** feature (fixes a latent leak on the error path) · **Test level:** unit (guard) + e2e (wiring, Task 4)
**Files:** `src/platform/macos/native/window.rs` — new `OwnedId` above `impl NativeWindow` (~:285); `create` :296-405; `mod tests`
**Interfaces:** Produces (private) `struct OwnedId(Id)`, `unsafe fn OwnedId::new(id: Id) -> Self`, `fn OwnedId::get(&self) -> Id`, `fn OwnedId::into_raw(self) -> Id`, `impl Drop for OwnedId`; changes `NativeWindow::new` to private `unsafe fn new(id: WindowId, ns_window: Id, ns_view: Id) -> Self`. Consumes `msg_send!`, `class`, `autoreleasepool` from `crate::platform::macos::objc`.

- [x] RED — add to `mod tests` (the guard does not exist yet, so this fails to compile):
```rust
    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn objc_initWeak(location: *mut Id, value: Id) -> Id;
        fn objc_loadWeakRetained(location: *mut Id) -> Id;
        fn objc_destroyWeak(location: *mut Id);
    }

    /// A fresh `NSObject` the caller owns (+1), with a weak slot watching it.
    fn watched_object(weak: &mut Id) -> Id {
        // SAFETY: `NSObject new` returns an owned object; `weak` is a fresh slot.
        unsafe {
            let obj = msg_send!(class(c"NSObject").unwrap(), c"new"; -> Id);
            objc_initWeak(weak, obj);
            obj
        }
    }

    /// Whether the object watched by `weak` is still alive. Never touches the
    /// object itself, so it is safe to call after the object was freed.
    fn is_alive(weak: &mut Id) -> bool {
        // SAFETY: `weak` was initialised by `objc_initWeak` in `watched_object`
        // and is not yet destroyed; loading a weak slot to a freed object yields nil.
        unsafe {
            let alive = objc_loadWeakRetained(weak);
            if !alive.is_null() {
                msg_send!(alive, c"release");
            }
            !alive.is_null()
        }
    }

    fn destroy_weak(weak: &mut Id) {
        // SAFETY: `weak` was initialised by `objc_initWeak` and is destroyed once.
        unsafe { objc_destroyWeak(weak) }
    }

    #[test]
    fn an_owned_object_is_released_when_its_guard_drops() {
        autoreleasepool(|| {
            let mut weak: Id = std::ptr::null_mut();
            // SAFETY: `watched_object` hands over one owned reference.
            let guard = unsafe { OwnedId::new(watched_object(&mut weak)) };
            assert!(is_alive(&mut weak), "alive while guarded");
            drop(guard);
            assert!(!is_alive(&mut weak), "the guard released its reference");
            destroy_weak(&mut weak);
        });
    }

    #[test]
    fn an_object_taken_out_of_its_guard_stays_alive() {
        autoreleasepool(|| {
            let mut weak: Id = std::ptr::null_mut();
            // SAFETY: `watched_object` hands over one owned reference.
            let guard = unsafe { OwnedId::new(watched_object(&mut weak)) };
            let raw = guard.into_raw();
            // Checked through the weak slot only: if `into_raw` let the guard
            // release, `raw` is dangling and must not be messaged.
            let kept = is_alive(&mut weak);
            if kept {
                // SAFETY: balances the reference `into_raw` handed back.
                unsafe { msg_send!(raw, c"release") };
            }
            assert!(kept, "into_raw keeps the reference");
            assert!(!is_alive(&mut weak), "freed once the caller releases it");
            destroy_weak(&mut weak);
        });
    }
```
- [x] Run `cargo test --bin litty platform::macos::native::window::tests` — expect a compile error naming `OwnedId` (RED).
- [x] Add the guard above `impl NativeWindow`:
```rust
/// One owned (+1) Objective-C reference, released on drop unless taken back
/// with `into_raw`. Lets `NativeWindow::create` return early or unwind
/// without leaking what it allocated.
struct OwnedId(Id);

impl OwnedId {
    /// # Safety
    /// `id` is null or an object the caller owns exactly one reference to,
    /// which passes to the guard.
    unsafe fn new(id: Id) -> Self {
        Self(id)
    }

    fn get(&self) -> Id {
        self.0
    }

    /// Hand the owned reference back to the caller, who must release it.
    fn into_raw(self) -> Id {
        let id = self.0;
        std::mem::forget(self);
        id
    }
}

impl Drop for OwnedId {
    fn drop(&mut self) {
        // No test for this null check: a message to nil is a no-op in
        // Objective-C, so no test could tell it apart; it only skips a call.
        if !self.0.is_null() {
            // SAFETY: `new`'s contract gives the guard one reference, and
            // `into_raw` forgets the guard, so this releases it exactly once.
            unsafe { msg_send!(self.0, c"release") }
        }
    }
}
```
- [x] In `create`, wrap the window right after `initWithContentRect:…` and use the guard (only these lines change; everything else in `create` stays):
```rust
            // `init…` consumes the `alloc` reference and returns an owned one (or nil).
            let ns_window = OwnedId::new(msg_send!(
                ns_window,
                c"initWithContentRect:styleMask:backing:defer:",
                rect => NSRect,
                style_mask => usize,
                2usize => usize, // NSBackingStoreBuffered
                false => bool
                ; -> Id
            ));

            if ns_window.get().is_null() {
                return Err(std::io::Error::other("failed to create NSWindow"));
            }
```
  then replace every later `ns_window` argument/receiver in `create` with `ns_window.get()` (setReleasedWhenClosed, setTabbingMode, setContentView, setDelegate, setTitle, setAcceptsMouseMovedEvents, `center_on_main_screen(ns_window.get())`, makeKeyAndOrderFront), and the last line with:
```rust
            Ok(NativeWindow::new(id, ns_window.into_raw(), ns_view))
```
- [x] Make `NativeWindow::new` (window.rs:288) a private `unsafe fn`, since its `Drop` releases whatever pointer it is given (only caller: window.rs:403, `grep -rn "NativeWindow::new" src tests` must show no other):
```rust
    /// # Safety
    /// `ns_window` is an NSWindow the caller owns one reference to, which
    /// passes to the returned window (released in `NativeWindowInner::drop`);
    /// `ns_view` is its content view, kept alive by the window.
    unsafe fn new(id: WindowId, ns_window: Id, ns_view: Id) -> Self {
```
  The call in `create` is already inside its `unsafe` block, so no other change is needed.
- [x] Run `cargo test --bin litty platform::macos::native::window::tests` — expect PASS (all, including the 16 existing tests at window.rs:670-803; 19 after Tasks 1–2). Run `cargo clippy --all-targets -- -D warnings` — expect no warnings.
- [x] Ready to commit: `src/platform/macos/native/window.rs` — "fix(macos): release the NSWindow when window creation fails"

### Task 3: SAFETY comments for every unsafe in `macos/native/window.rs`, enforced by clippy
**Type:** refactor (comments + lint attribute; no code path changes except splitting `{ unsafe {` onto its own line) · **Test level:** n/a
**Files:** `src/platform/macos/native/window.rs` (whole file)
**Interfaces:** none changed.
RED: n/a — no executable behavior, checked by `cargo clippy --all-targets -- -D warnings` with the new `deny` lint, and by the existing tests staying green.

- [x] Verify the Send/Sync claim before writing it: list every place a `NativeWindow`, `gui::Window` (`src/platform/gui.rs:276`) or `Arc<dyn RenderWindow>` (`src/render/window.rs:15`) is moved into or used from a non-main thread (`grep -rn "thread::spawn\|thread::Builder" src` and follow what each closure captures; `src/render/renderer/mod.rs:236`, `src/app/state.rs:23`, `src/app/window.rs:119`). Also find where the last `Arc<NativeWindowInner>` clone can be dropped (its `Drop` runs `close` and `release`): it must be the main thread. Record the result (file:line per site) in this plan under the task. If any site touches the window off the main thread, stop the task and report it for `bugfix-strict`; do not write a SAFETY comment that the code does not uphold.
  - Result (batch 1, checkpoint 1): no off-main-thread access. Windows created via `src/platform/gui.rs:739-743` from `src/app/window.rs:83` inside the event loop; `Arc<Window>` held by `State` (`src/app/state.rs:23`) in `App::windows` (`src/app/mod.rs:59-66`); the renderer keeps only a `Weak` (`src/render/renderer/mod.rs:266`), upgraded only in `src/render/renderer/frame.rs:643` on the main thread, so the last strong `Arc` drops there. No production `thread::spawn`/`Builder` captures a window. Evidence (fix round 1):
    - `src/main.rs:178` — `app::run` called from `main()`, not a spawned thread.
    - `src/app/mod.rs:637` — `platform::gui::run` starts the event loop -> `src/platform/gui.rs:765` -> `macos::native::app::run_native`.
    - `src/platform/gui.rs:739-743` — `LoopCtx::create_window` is the only caller of `NativeWindow::create`.
    - `src/app/window.rs:83` — `Arc::new(event_loop.create_window(&spec)?)`, inside the event loop.
    - `src/app/state.rs:23` — `State::window: Arc<Window>`; `State` is stored in `App::windows: Vec<State>` (`src/app/mod.rs:59-66`), owned by the event-loop handler. Push/remove: `src/app/mod.rs:103,130,203,281,300,336`, `src/app/activation.rs:48`, `src/app/user_event.rs:192`, `src/app/native_activation_test.rs:110,148`.
    - `src/app/window.rs:119` — `window.clone()` passed to `Renderer::new` (`src/render/renderer/mod.rs:236`), which keeps only `Arc::downgrade` (`mod.rs:266`, field `Weak<dyn RenderWindow>` at `mod.rs:134`).
    - `src/render/renderer/frame.rs:643` — the only `Weak::upgrade`, a local dropped at the end of the frame fn on the main thread. So the last strong `Arc<NativeWindowInner>` drops on the main thread.
    - `src/app/prewarm.rs:18` — font families only.
    - `src/app/prewarm.rs:24` — `Renderer::prewarm_device` (GPU device, no window).
    - `src/bench.rs:198` — `EventProxy` only.
    - `src/bench_startup.rs:165` — benchmark child process I/O, no window.
    - `src/update/mod.rs:188`, `:204`, `:218` — update checks, no window.
    - `src/platform/macos/activation.rs:480`, `:682` — activation service workers, no window.
    - `src/platform/process.rs:81` — detached child reaper, no window.
    - `src/platform/clipboard.rs:71`, `:247` — clipboard workers, no window.
    - `src/terminal/history.rs:271` — history service, no window.
    - `src/terminal/pty.rs:909`, `:1003`, `:1044`, `:1239` — PTY reader/reaper threads: grid and `Waker` (`EventProxy` + `AtomicBool`, `src/event.rs:72`), no window.
    - `src/ai/mod.rs:212` — `ai::Task` fields: grid, cancel flag, proxy, strings; no window.
    - Test-only spawns (`src/app/native_activation_test.rs:177` watchdog, `src/platform/macos/native/app.rs:591`, `src/render/atlas/tests.rs:88`, pty/ai/http tests) hold no NativeWindow.
    - Scope of the search (inference): `thread::spawn` / `thread::Builder` plus holders of `Arc<Window>`, `dyn RenderWindow`, `NativeWindow`; no rayon or other executor in `src`.
- [x] Add as the first line of the file, above the existing `use` lines:
```rust
#![deny(clippy::undocumented_unsafe_blocks)]
```
- [x] Add a `// SAFETY:` comment for each item, with this text (adapt only the object named; keep the invariant). Placement rules (verified against clippy by the plan reviewer):
  - `unsafe impl Send` and `unsafe impl Sync` each get their own comment line directly above them.
  - In `extern "C" fn` callbacks the comment goes inside the body, directly above `unsafe {`, not above the `fn` header.
  - For `let … = …map_or(0, |cls| unsafe {` and `autoreleasepool(|| unsafe {`, the comment goes on the line above the statement (next to any existing comment).
  - `unsafe fn … { unsafe {` is split: the inner `unsafe {` on its own line with the comment above it.
  - The test module's `unsafe extern` block needs none.

| Site (current lines) | SAFETY text |
|---|---|
| :41 `modifierFlags` | `// SAFETY: class method on NSEvent with no arguments, returning NSUInteger.` |
| :49 delegate class registration block | `// SAFETY: every caller of this fn and every reader of SHARED_DELEGATE runs on one thread: the main thread in production (`create` runs in the event loop), and in the unit-test binary only `the_window_delegate_reports_occlusion_changes` calls it. Because callers are serialized, the write to SHARED_DELEGATE below completes before any reader can see the flag set; the swap alone would not ensure that. Each method's type encoding matches its extern "C" fn signature.` (revised in review round 1: the swap guard alone does not rule out a race) |
| :56, :74, :92, :127, :146 delegate callbacks | `// SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.` |
| :165 `windowShouldClose:` callback | `// SAFETY: AppKit calls this on the main thread with the closing NSWindow as sender; nil content view is checked.` |
| :200 `unsafe impl Send` / :201 `unsafe impl Sync` | text from the verification step, e.g. `// SAFETY: the pointers are only messaged and dropped on the main thread (<sites from step 1>); the bound exists only to satisfy RenderWindow: Send + Sync.` |
| :205 `Drop` | `// SAFETY: ns_window is the owned reference passed to the unsafe NativeWindow::new (only from create's into_raw) and released here once, on the main thread (Task 3 step 1); close precedes release so AppKit stops using it.` |
| :241 `unsafe fn hand_key_to_frontmost_window` | add `/// # Safety` doc: `` /// `closing` is a live NSWindow and the caller is on the main thread. `` and above the `autoreleasepool(\|\| unsafe {` statement: `// SAFETY: main thread per this fn's contract; orderedWindows' elements are live for the pool's scope.` |
| :269 `primary_screen_height` | `// SAFETY: NSScreen class messages; nil arrays and elements are checked before use.` |
| :302 `create` body | `// SAFETY: main thread (window creation runs in the event loop); ns_window is checked non-nil and owned by OwnedId; SHARED_DELEGATE is read on the same thread that wrote it in ensure_window_delegate_class (called just above), so the read cannot race the write; other objects are created inside this block, and a message to a nil one (e.g. an unchecked initWithFrame: result) is a no-op.` (revised in review round 1) |
| :423–:615 methods on `self.inner` | `// SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.` (one comment per block) |
| :549 cursor, :573 hidden-until-moves, :589 requestUserAttention, :598 performWindowDrag, :615 current_monitor | as above, plus `class/app lookups are checked before use.` |
| :643 `unsafe fn center_on_main_screen` | add `/// # Safety` doc: `` /// `ns_window` is a live NSWindow and the caller is on the main thread. ``; move the inner `unsafe {` to its own line with `// SAFETY: main thread per this fn's contract; mainScreen nil is checked.` |
| :675 test | already has a SAFETY comment; keep it |

- [x] Run `cargo clippy --all-targets -- -D warnings` — expect no warnings. If the lint fires on a site, move the comment to the line clippy names; do not add `allow`.
- [x] Check every `unsafe fn` in the file has a `/// # Safety` section: `grep -n "unsafe fn" src/platform/macos/native/window.rs` lists `OwnedId::new`, `NativeWindow::new`, `hand_key_to_frontmost_window`, `center_on_main_screen`; read each doc comment. (Blocks and impls are covered by clippy; the deny lint also applies where `tests/native_activation.rs:27` compiles this file via `#[path]`, and `--all-targets` checks it there.)
- [x] Run `cargo test --bin litty platform::macos::native::window::tests` — expect PASS.
- [x] Ready to commit: `src/platform/macos/native/window.rs` — "refactor(macos): document every unsafe block in the native window"

### Task 4: Verification & docs
**Type:** docs · **Test level:** full suite + e2e
**Files:** this plan; `ROADMAP.md` only if it lists this debt (check with `grep -n -i "safety\|unsafe" ROADMAP.md`)
RED: n/a — verification task.

- [x] Run, outside the sandbox, and quote results: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test`; `cargo clippy --all-targets -- -D warnings`; `git diff --check`.
  - Result: `cargo check` clean; `cargo test` 929 unit passed / 16 ignored, bench_dsr 1, yo_shells 17, native_activation passed; clippy clean; `git diff --check` clean. `cargo check --target x86_64-unknown-linux-gnu` deviated: not runnable locally (E0463, no Linux std in the Homebrew toolchain); CI `.github/workflows/ci.yml:77-97` builds and tests on ubuntu-latest.
- [ ] E2E (wiring of Task 2, not unit-testable because `LittyView` is always registered): `cargo run --release`, open 3 windows (Cmd+N), close them one by one (Cmd+W), quit (Cmd+Q). Expected: no crash or AppKit over-release message in the terminal running it; windows open and close as before. Then idle RAM with all windows closed under 50 MB (`footprint <pid>`). Report the footprint number. If the executing agent cannot drive the GUI, it reports this step NOT RUN and hands it to the user with these exact steps; the branch is not reported done until it is run.
  - NOT RUN (QA, checkpoint 2): the GUI could not be driven safely, since computer-use targets the shared bundle id `com.litty.terminal` and other litty instances were running (`/Applications/Litty.app` and a foreign `target/release/litty`). Handed to the user with the steps above. The success path (`into_raw` + `Drop`) was exercised by `tests/native_activation.rs` in `cargo test`.
  - 2026-12-26: still open for the windows and the quit. The footprint part is covered: 35 MB with all windows closed in [v0.16.2](../validation/release-0.16.2.md).
- [x] State the gap: the `create` error path (`LittyView` class missing) is not exercised end-to-end; it is covered only by the guard's unit tests and by reading `create`.
- [x] If `ROADMAP.md` lists this debt, mark it done; no README change (no user-visible behavior change). — checked: ROADMAP.md lists no such item (only "Atlas safety", unrelated).
- [x] Final gate per `~/.claude/CLAUDE.md` "Before reporting done", including `code-review-strict` on the branch.
  - `code-review-strict`: round 1 Needs fixes (2 Important: public `NativeWindowInner` fields; :49 SAFETY reasoning. 2 Minor) → all fixed; round 2 Approved (2 Minor on this plan's text, fixed). QA: criteria 1–4 PASS, e2e NOT RUNNABLE (see step above).
- [x] Commit plan file progress — "docs(macos): record unsafe-hygiene phase 1"

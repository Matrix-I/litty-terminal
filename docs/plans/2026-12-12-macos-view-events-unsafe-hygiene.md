# macOS native view and events: unsafe hygiene Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** every `unsafe` in `src/platform/macos/native/view.rs` and `src/platform/macos/native/events.rs` is either removed or carries a `// SAFETY:` comment stating the invariant it relies on, enforced per file by clippy; every `unsafe fn` in them has a `/// # Safety` section; the unsound `static mut GLOBAL_EVENT_SINK` (written by a safe `pub fn`) is replaced by a safe set-once cell.
**Architecture:** no ADR. A private `EventSink` (over `std::sync::OnceLock`) local to `view.rs`; a module-level `#![deny(clippy::undocumented_unsafe_blocks)]` in each of the two files. Same pattern as phase 1 (`docs/plans/2026-12-12-macos-window-unsafe-hygiene.md`, PR #157).
**Tech Stack:** Rust 2024, raw Objective-C runtime via `crate::platform::macos::objc` (`msg_send!`, `class`, `sel`, `Id`).
**Branch:** `refactor/macos-view-events-unsafe`, cut from `origin/refactor/macos-window-unsafe` (PR #157 not merged on 2026-12-12). #157 was squash-merged (88fba18) the same day; the branch was rebased onto `origin/main` with no conflicts.
**Plan review:** Approved, round 2; rejected: none

This is phase 2 of the macOS unsafe tech-debt series; phase 1 covered `native/window.rs`.

## Confirmed Requirements
- Scope is `native/view.rs` (25 unsafe / 0 SAFETY) and `native/events.rs` (8 / 0) (task brief from the phase 1 session, 2026-12-12).
- Per `unsafe` block or impl: remove it when a safe API exists, otherwise add a true `// SAFETY:` comment; `/// # Safety` on each `unsafe fn`; enforce per file with `#![deny(clippy::undocumented_unsafe_blocks)]`; look for RAII gaps (same brief).

## Decision Log
none: no business decision; the choices below are technical.

## Scope Map
Invariant: *no `unsafe` block or `unsafe fn` in `macos/native/view.rs` or `macos/native/events.rs` without a stated safety invariant that its callers actually uphold, and no safe function in them that can cause undefined behavior.*

Current inventory (`grep -n unsafe`): `view.rs` — 5 `unsafe fn` (:38, :42, :46, :52, :65) with 5 inner blocks; 2 blocks on `GLOBAL_EVENT_SINK` (:89, :95); the class-registration block (:108); 12 blocks in `extern "C"` callbacks (:140, :175, :208, :215, :225, :231, :240, :249, :259, :270, :295, :316). `events.rs` — 4 `unsafe fn` (:15, :34, :127, :223) with 4 inner blocks.

| Path | Decision |
|---|---|
| `static mut GLOBAL_EVENT_SINK` (view.rs:83) written by the safe `pub fn set_event_callback` (:85-92) and read by `emit_event` (:94-100): any safe caller on another thread races the reader | in (Task 1: replaced by `EventSink` over `OnceLock`, removing both `unsafe` blocks) |
| The 5 `unsafe fn` helpers in view.rs (`view_window_id`, `marked_len`, `set_marked_len`, `input_text`, `utf16_len`) | in (Task 3: `# Safety` docs + SAFETY on inner blocks; they take raw object pointers, so they stay `unsafe`) |
| `ensure_litty_view_class` registration block (view.rs:108) incl. every method type encoding | in (Task 3; Task 3 step 1 checks each encoding against its `extern "C" fn` signature) |
| 12 `extern "C"` callbacks of `LittyView` (view.rs:139-325): safe `extern "C" fn`s that dereference `this`, `event` and `string` | in (Task 3). They stay safe fns: they are items local to `ensure_litty_view_class`, so no Rust code outside it can name them, and inside it they are only registered, never called; only the Objective-C runtime calls them, as method implementations, which is what their "AppKit sends…" SAFETY lines rely on (same pattern as phase 1's delegate callbacks, window.rs:58-152) Superseded: Task 8 (user request). |
| `location_in_view`, `process_ns_event`, `convert_ns_event`, `convert_key_event` (events.rs) | in (Task 2; Task 2 step 1 checks every caller meets the stated contract) |
| RAII gaps in both files | none found: every object they obtain is +0 (`arrayWithObject:`, `array`, `characters`, `string`, `window`) and is only passed on, never retained or released; no `alloc`/`new`/`copy` result is held. `objc_allocateClassPair` (view.rs:110) is followed by `assert!(!cls.is_null())`, which fails only when nothing was allocated, so it leaks nothing |
| `convert_ns_event` (events.rs:126-135) is dead code (`#[allow(dead_code)]`, no caller: `grep -rn convert_ns_event src tests`) | out (follow-up: delete it; deleting code needs the user's OK. Task 2 documents it meanwhile) Superseded: Task 5 (user request). |
| Narrowing the large `unsafe` bodies (e.g. `convert_key_event`'s key tables at events.rs:238-319) to just the message sends | out (follow-up: restructure; outside a comments-and-soundness pass) |
| Panics inside `extern "C"` callbacks abort the process (`class(c"NSArray").unwrap()` view.rs:296, `RefCell` borrows of `KEY_DOWN`) | out (follow-up: not an `unsafe`-documentation issue) |
| `CLASS_REGISTERED.swap` set before registration finishes (view.rs:104): a concurrent caller would see no `LittyView` class | out (both callers run on the main thread: `native/app.rs:370`, `native/window.rs:355`; same pattern as phase 1's delegate; follow-up with `static mut SHARED_DELEGATE`) Superseded: Task 7 (user request). |
| Callers' own `unsafe` blocks in `native/app.rs` (:316, :326, :386) | out (follow-up phase: `native/app.rs` is its own file group) |
| Other macOS files short of SAFETY comments (`notifications.rs`, `native/app.rs`, `activation.rs`, `macos/window.rs`, `macos/app.rs`, `tabs.rs`, `objc.rs`, `native_clipboard.rs`, `dialog.rs`, `input.rs`), Linux `native/window.rs` Send/Sync, `static mut SHARED_DELEGATE`, nil `initWithFrame:` check, merging `OwnedId` with `Retained` | out (follow-up phases listed in phase 1's Scope Map) |

## Impact Map
| Changed symbol | Caller | Before / after | Status |
|---|---|---|---|
| `set_event_callback` (body; signature unchanged) | `run_native` (`native/app.rs:386`), the only caller (`grep -rn set_event_callback src tests`); `run_native` runs once per process (`gui::run`, `platform/gui.rs:768`, called once from `app/mod.rs:637` or `app/native_activation_test.rs:185`) | stores the callback, a second call replaces it / stores it, a second call panics | first call unchanged (Task 1 tests + e2e Task 4); second call intended, never reached (Task 1 test `a_second_event_callback_is_refused`) |
| `emit_event` (body; signature unchanged) | `native/window.rs:68,87,111,143,163,180` and the view callbacks (view.rs:145-287) | calls the callback if set, else drops the event / same | unchanged — pinned by Task 1 tests on `EventSink` and e2e Task 4 |
| `unsafe fn`s in both files | — | doc comments only | unchanged (no code change) |
| Every file that compiles these modules: `src/main.rs` (bin), `tests/native_activation.rs:27` via `#[path = "../src/platform/mod.rs"]` | — | the new `deny` lint applies in both | unchanged — `cargo clippy --all-targets` checks both |

## Existing Data & States
none: no persisted change; the event sink is set per process at start-up.

## Global Constraints
- Project rules: `CLAUDE.md` (verification list, commit format, platform parity). Global rules: `~/.claude/CLAUDE.md`.
- macOS-only files: every change stays in `#[cfg(target_os = "macos")]` code; the Linux target must still compile (`cargo check --target x86_64-unknown-linux-gnu`; phase 1 found it not runnable locally, CI `.github/workflows/ci.yml` covers it).
- Hot path: `emit_event` runs per input event. After Task 1 it does one `OnceLock::get` (an acquire load) and no allocation; no lock is added.
- No `Cell` size, grid locking, or keybinding change.
- SAFETY comments state an invariant the callers uphold, verified by reading the callers (Task 2/3 step 1); never a comment the code does not uphold. If a caller breaks a stated contract, stop and report it for `bugfix-strict`.
- Clippy placement rules (from phase 1 Task 3, verified there): `unsafe impl` → own comment line above; in `extern "C" fn` callbacks the comment goes inside the body directly above `unsafe {`; for an `unsafe { … }` inside a statement or expression (`match unsafe {`, `let x = … unsafe {`, a tail `unsafe { … }`) the comment goes on the line above that statement; `unsafe fn … { unsafe {` on one line is split so the inner `unsafe {` has its own line with the comment above it. If the lint still fires, move the comment to the line clippy names; never add `allow`.
- Verification per task: `cargo test --bin litty platform::macos::native` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`.
- Commits: only when the user asks. Each task ends with a `Ready to commit` checkpoint.

## Technical Defaults
- `OnceLock` (std) over `Mutex`/`RwLock` for the sink: it is set once before any window exists, so no lock is needed on the per-event read; and over a `thread_local!`, which would silently drop events emitted from a thread that never set it.
- A second `set_event_callback` panics instead of replacing or being ignored: one event loop per process, so a second call is a bug that should be loud, not swallowed.
- The sink logic lives in a private `EventSink` type so unit tests use their own instance; touching the global from a test would leak a callback into every other test in the binary.
- Enforcement by `#![deny(clippy::undocumented_unsafe_blocks)]` in each file, after the `//!` module docs and before the first `use`, scoped so other files are not broken before their phase. Phase 1 put it above the `//!` line (window.rs:1-2); both orders are valid (verified by the plan reviewer); here it goes after the docs so they stay first. `/// # Safety` on `unsafe fn` is checked by review (the lint does not cover them; `clippy::missing_safety_doc` does not fire for these non-exported fns).
- `unsafe fn`s stay `unsafe`: each takes raw object pointers whose liveness the caller must guarantee.

## Risks & Rollback
| Risk | Mitigation | Revert |
|---|---|---|
| A second `run_native` in one process (none today) would now panic at start-up | Impact Map shows one call per process; Task 1 test pins the panic message | revert Task 1 commit |
| A SAFETY comment states an invariant some caller breaks (e.g. `convert_key_event` on a non-key event raises an Objective-C exception) | Task 2/3 step 1 read each caller first; stop and route to `bugfix-strict` if one breaks it | n/a (comment only) |
| clippy wants a comment placed differently | Global Constraints placement rules; move to the line clippy names | revert Task 2/3 commit |
| Branch based on unmerged PR #157 | after #157 merges: `git fetch`, `git rebase origin/main` (the #157 commits drop as already applied), rerun Task 4's verification | n/a |

### Task 1: Replace `static mut GLOBAL_EVENT_SINK` with a set-once `EventSink`
**Type:** feature (removes undefined behavior reachable from a safe fn; a second set now panics instead of replacing) · **Test level:** unit (sink) + e2e (wiring, Task 4)
**Files:** `src/platform/macos/native/view.rs:4-10` (imports), `:83-100` (sink); new `#[cfg(test)] mod tests` at the end of the file
**Interfaces:** Produces (private) `type EventCallback = Box<dyn Fn(WindowId, WindowEvent) + Send + Sync>`, `struct EventSink(OnceLock<EventCallback>)`, `const fn EventSink::new() -> Self`, `fn EventSink::set(&self, cb: EventCallback)`, `fn EventSink::emit(&self, id: WindowId, event: WindowEvent)`. Keeps `pub fn set_event_callback<F>(cb: F) where F: Fn(WindowId, WindowEvent) + Send + Sync + 'static` and `pub(super) fn emit_event(id: WindowId, event: WindowEvent)`. Consumes `WindowId::from_raw` (`platform/gui.rs:17`), `WindowEvent::{CloseRequested, Focused}` (`gui.rs:657,669`).

- [x] RED — add at the end of `view.rs` (`EventSink` does not exist yet, so this fails to compile):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(WindowId, WindowEvent)>>>;

    /// A sink whose callback records every event it receives.
    fn recording_sink(sink: &EventSink) -> Seen {
        let seen: Seen = Arc::default();
        let log = Arc::clone(&seen);
        sink.set(Box::new(move |id, event| log.lock().unwrap().push((id, event))));
        seen
    }

    #[test]
    fn the_callback_receives_each_event_with_its_window_in_order() {
        let sink = EventSink::new();
        let seen = recording_sink(&sink);
        sink.emit(WindowId::from_raw(3), WindowEvent::Focused(true));
        sink.emit(WindowId::from_raw(4), WindowEvent::CloseRequested);
        let seen = seen.lock().unwrap();
        assert!(
            matches!(
                seen.as_slice(),
                [(a, WindowEvent::Focused(true)), (b, WindowEvent::CloseRequested)]
                    if *a == WindowId::from_raw(3) && *b == WindowId::from_raw(4)
            ),
            "{seen:?}"
        );
    }

    #[test]
    fn events_emitted_before_the_callback_is_set_are_dropped() {
        // Unit tests and start-up emit before `run_native` sets the callback.
        let sink = EventSink::new();
        sink.emit(WindowId::from_raw(1), WindowEvent::CloseRequested);
        let seen = recording_sink(&sink);
        sink.emit(WindowId::from_raw(2), WindowEvent::Focused(false));
        let seen = seen.lock().unwrap();
        assert!(
            matches!(seen.as_slice(), [(id, WindowEvent::Focused(false))] if *id == WindowId::from_raw(2)),
            "{seen:?}"
        );
    }

    #[test]
    #[should_panic(expected = "the event callback is set once")]
    fn a_second_event_callback_is_refused() {
        let sink = EventSink::new();
        sink.set(Box::new(|_, _| {}));
        sink.set(Box::new(|_, _| {}));
    }
}
```
- [x] Run `cargo test --bin litty platform::macos::native::view::tests` — expect a compile error naming `EventSink` (RED).
- [x] Add `use std::sync::OnceLock;` next to the existing `std::sync::atomic` import (view.rs:6), and replace view.rs:83-100 (`static mut GLOBAL_EVENT_SINK` … end of `emit_event`) with:
```rust
type EventCallback = Box<dyn Fn(WindowId, WindowEvent) + Send + Sync>;

/// Where `LittyView` and the window delegate send their events: the loop's
/// queue, set once by `run_native` before any window exists.
struct EventSink(OnceLock<EventCallback>);

impl EventSink {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// # Panics
    /// If a callback is already set: there is one event loop per process.
    fn set(&self, cb: EventCallback) {
        if self.0.set(cb).is_err() {
            panic!("the event callback is set once, by run_native");
        }
    }

    // Deviated (fix round 2): the source says "dropped while none is set." — no emit-before-set path exists.
    /// Deliver `event` to the callback; dropped while none is set (unit tests).
    fn emit(&self, id: WindowId, event: WindowEvent) {
        if let Some(callback) = self.0.get() {
            callback(id, event);
        }
    }
}

static GLOBAL_EVENT_SINK: EventSink = EventSink::new();

pub fn set_event_callback<F>(cb: F)
where
    F: Fn(WindowId, WindowEvent) + Send + Sync + 'static,
{
    GLOBAL_EVENT_SINK.set(Box::new(cb));
}

pub(super) fn emit_event(id: WindowId, event: WindowEvent) {
    GLOBAL_EVENT_SINK.emit(id, event);
}
```
- [x] Run `cargo test --bin litty platform::macos::native` — expect PASS (the 3 new tests plus all existing ones). Run `cargo clippy --all-targets -- -D warnings` — expect no warnings. `grep -n "static mut" src/platform/macos/native/view.rs` — expect no output.
- [x] The wiring (`set_event_callback` → `GLOBAL_EVENT_SINK.set`, `emit_event` → `GLOBAL_EVENT_SINK.emit`) has no unit test: the global may be set only once per test binary, and a callback set from one test would leak into all others. It is checked end-to-end in Task 4 (typed text and window resizes reach the app only through `emit_event`).
- [x] Ready to commit: `src/platform/macos/native/view.rs` — "fix(macos): replace the static mut event sink with a OnceLock"

### Task 2: SAFETY comments for every unsafe in `macos/native/events.rs`, enforced by clippy
**Type:** refactor (comments + lint attribute; no code path changes) · **Test level:** n/a
**Files:** `src/platform/macos/native/events.rs` (whole file)
**Interfaces:** none changed.
RED: n/a — no executable behavior, checked by `cargo clippy --all-targets -- -D warnings` with the new `deny` lint, and by the existing tests in `events.rs` (`mod tests`, :333-446) staying green.

- [x] Verify the contracts below against every caller before writing them, and record the result (file:line per caller) in this plan under this step. Callers: `grep -rn "location_in_view\|process_ns_event\|convert_ns_event\|convert_key_event" src tests`. Expected today: `convert_key_event` from `view.rs:145,166` (inside `keyDown:`), `view.rs:176` (inside `keyUp:`), `native/app.rs:316` (guarded by `event_type == NS_EVENT_KEY_UP`); `process_ns_event` from `native/app.rs:326` (`win` from `litty_window_id`, `view` its `contentView`, inside the main-thread `dispatch_event`) and `events.rs:130`; `location_in_view` only from `process_ns_event` for mouse and scroll types. If a caller can pass a non-key event to `convert_key_event`, or call from a non-main thread, stop and report it for `bugfix-strict`.
  - Result (batch 1): holds. `convert_key_event` ← `view.rs:167,188` (`keyDown:`, pressed), `view.rs:198` (`keyUp:`), `native/app.rs:316` (guarded by `event_type == NS_EVENT_KEY_UP`, `app.rs:313`); `process_ns_event` ← `native/app.rs:326` (`dispatch_event`, non-key events, `win` via `event_window` + `litty_window_id`, `view` its `contentView`; called from the `run_native` loop, `app.rs:459`) and `events.rs:145` (nil win/view); `location_in_view` ← only `events.rs:55,68,81,87`, in the mouse and scroll arms. Line numbers are after the change.
- [x] Add after the `//!` line (events.rs:1) and before `use std::ffi::c_void;`:
```rust
#![deny(clippy::undocumented_unsafe_blocks)]
```
- [x] Add the doc sections and comments below. Each inner `unsafe {` already sits on its own line, so the `// SAFETY:` line goes directly above it.

| Site (current lines) | Text |
|---|---|
| :15 `unsafe fn location_in_view` — append to its doc comment | `/// # Safety` / `` /// `event` is a live mouse or scroll `NSEvent`; `win` is nil or a live `NSWindow`; `view` is nil or a live `NSView` in `win`. Called on the main thread (view coordinate conversion is main-thread only). `` |
| :16 inner block | `// SAFETY: receivers are live or nil per this fn's contract; nil view returns before converting, and win is messaged only when non-nil; each selector's signature matches (NSPoint in and out, nil fromView: means window coordinates).` |
| :34 `pub unsafe fn process_ns_event` — append to its doc comment | `/// # Safety` / `` /// `event` is a live `NSEvent`; `win` is nil or the live `NSWindow` it is delivered to, and `view` is nil or that window's content view. Called on the main thread. `` |
| :41 inner block | `// SAFETY: receivers live per this fn's contract; type-specific selectors (scrollingDeltaY, hasPreciseScrollingDeltas, phase, momentumPhase) are sent only for scroll events, and location_in_view is called only for mouse and scroll types, meeting its contract; hasPreciseScrollingDeltas returns exactly YES or NO, so reading the BOOL (a signed char on x86_64) as bool is valid.` — deviated (fix round 2, review finding): reworded to state reading the BOOL as `bool` as an assumption (exactly YES/NO; true on arm64, AppKit practice on x86_64, undocumented); see the source for the final text |
| :127 `pub unsafe fn convert_ns_event` — add a doc comment above `#[allow(dead_code)]` | `/// The last `WindowEvent` that `process_ns_event` makes of `event`, ignoring its window.` / `///` / `/// # Safety` / `` /// `event` is a live `NSEvent`; called on the main thread. `` |
| :129 inner block | `// SAFETY: forwards this fn's contract to process_ns_event with a nil window and view, which its contract allows.` |
| :223 `pub(super) unsafe fn convert_key_event` — add a doc comment | `/// The `KeyInput` for a key-down (`pressed`) or key-up `event`.` / `///` / `/// # Safety` / `` /// `event` is a live key-down or key-up `NSEvent`: `keyCode`, `isARepeat` and `characters` raise an Objective-C exception on other event types, which cannot unwind through Rust. `` |
| :224 inner block | `// SAFETY: event is a live key event per this fn's contract, so keyCode, isARepeat (sent only when pressed; it returns exactly YES or NO, so reading the BOOL as bool is valid) and both characters selectors are valid; a nil string gives None in ns_string_to_string.` — deviated (fix round 2, review finding): reworded to state reading the BOOL as `bool` as an assumption (exactly YES/NO; true on arm64, AppKit practice on x86_64, undocumented); see the source for the final text |

- [x] Run `cargo clippy --all-targets -- -D warnings` — expect no warnings. If the lint fires, move the comment to the line clippy names; do not add `allow`.
- [x] `grep -n "unsafe fn" src/platform/macos/native/events.rs` lists 4 fns; read each doc comment and confirm it has a `# Safety` section.
- [x] Run `cargo test --bin litty platform::macos::native::events` — expect PASS (11 tests).
- [x] Ready to commit: `src/platform/macos/native/events.rs` — "refactor(macos): document every unsafe block in native events"

### Task 3: SAFETY comments for every unsafe in `macos/native/view.rs`, enforced by clippy
**Type:** refactor (comments + lint attribute; no code path changes) · **Test level:** n/a
**Files:** `src/platform/macos/native/view.rs` (whole file; line numbers below are from before Task 1, which shifts everything after :83 — find sites by name)
**Interfaces:** none changed. Depends on Task 1 (same file; the two `GLOBAL_EVENT_SINK` blocks are gone) and Task 2 (the callbacks rely on `convert_key_event`'s documented contract).
RED: n/a — no executable behavior, checked by `cargo clippy --all-targets -- -D warnings` with the new `deny` lint, and by Task 1's tests staying green.

- [x] Verify before writing: (a) every method type encoding in `ensure_litty_view_class` matches its `extern "C" fn` signature — `B@:` → `(Id, Id) -> bool`; `v@:@` → `(Id, Id, Id)`; `v@::` → `(Id, Id, Id)` with a `SEL` argument; `q@:` → `-> usize` (NSInteger, same size); `v@:q` → `(Id, Id, usize)`; `{_NSRange=QQ}` ↔ `#[repr(C)] NSRange` (two `usize`); `{CGPoint=dd}` ↔ `NSPoint`; `{CGRect={CGPoint=dd}{CGSize=dd}}` ↔ `NSRect` (four `f64`, `objc.rs:11-16`); `@` return ↔ `Id`; `^v` ↔ `*mut c_void`. (b) the helpers' callers: `view_window_id`, `marked_len`, `set_marked_len`, `input_text`, `utf16_len` are called only from the callbacks in this file with `this` (the receiving `LittyView`) or the input method's `string` argument (`grep -n "view_window_id\|marked_len\|input_text\|utf16_len" src/platform/macos/native/view.rs`). (c) `ensure_litty_view_class` callers run on the main thread: `native/app.rs:370` (`run_native`), `native/window.rs:355` (`create`, inside the event loop). Record the result under this step. If any check fails, stop and report it for `bugfix-strict`.
  - Result (batch 1): (a) all encodings match, including `Q@:{CGPoint=dd}` → `character_index_for_point`; `NSRect`/`NSPoint` are `#[repr(C)]` (`objc.rs:9-23`), `NSRect` (32 bytes) goes through `objc_msgSend_stret` on x86_64 (`objc.rs:76-93`). (b) the 5 helpers are called only from this file's callbacks with `this` or the input method's `string`. (c) `ensure_litty_view_class` ← `native/app.rs:370` (`run_native`), `native/window.rs:355` (`create`, event loop). Lint checked by removing one comment: clippy failed, then restored (same for events.rs).
- [x] Add after the `//!` lines (view.rs:1-2) and before `use std::cell::RefCell;`:
```rust
#![deny(clippy::undocumented_unsafe_blocks)]
```
- [x] Add the doc sections and comments below (placement per Global Constraints).

| Site (pre-Task-1 lines) | Text |
|---|---|
| :38 `unsafe fn view_window_id` — add doc | `/// The id of the window `view` belongs to, stored in its `tag` by `NativeWindow::create`.` / `///` / `/// # Safety` / `` /// `view` is a live `LittyView`. `` |
| :39 inner block (one line: put the comment on the line above it) | `// SAFETY: view is a live LittyView per this fn's contract; its tag method returns NSInteger (q), read as usize of the same size.` |
| :42 `unsafe fn marked_len` — add doc | `/// Length (UTF-16 units) of `view`'s marked text; 0 when none.` / `///` / `/// # Safety` / `` /// `view` is a live Objective-C object. `` |
| :43 inner block | `// SAFETY: view is live per this fn's contract; the key is a static's address, valid for the whole program; the stored value is a plain integer (see set_marked_len), never dereferenced.` |
| :46 `unsafe fn set_marked_len` — add doc | `/// # Safety` / `` /// `view` is a live Objective-C object. `` |
| :48 inner block (comment goes above the existing `OBJC_ASSOCIATION_ASSIGN` comment line) | `// SAFETY: view is live per this fn's contract; the key is a static's address; ASSIGN stores the integer without retaining it, so it is never treated as an object.` |
| :52 `unsafe fn input_text` — append to doc | `///` / `/// # Safety` / `` /// `string` is nil, or a live `NSString` or `NSAttributedString`. `` |
| :53 inner block | `// SAFETY: nil returns early; respondsToSelector: returns exactly YES or NO, so its BOOL reads as bool; a live NSAttributedString answers string with an NSString, and an NSString is passed as is to ns_string_to_string.` — deviated (fix round 2, review finding): reworded to state reading the BOOL as `bool` as an assumption (exactly YES/NO; true on arm64, AppKit practice on x86_64, undocumented); see the source for the final text |
| :65 `unsafe fn utf16_len` — add doc | `/// Length of `string` in UTF-16 units; 0 for nil.` / `///` / `/// # Safety` / `` /// `string` is nil, or a live `NSString` or `NSAttributedString` (both answer `length`). `` |
| :66 inner block | `// SAFETY: nil returns early; length returns NSUInteger on both classes.` |
| :108 registration block | `// SAFETY: the CLASS_REGISTERED swap lets only the first call allocate and register LittyView (the runtime functions are themselves thread-safe); cls is checked non-null; each method's type encoding matches its extern "C" fn signature (checked in Task 3 step 1); a nil NSTextInputClient protocol is checked.` — deviated (checkpoint 1): the source comment must not cite the plan; the parenthetical became `(tag's q is read as usize of the same size; NSRange, NSPoint and NSRect are #[repr(C)] like their encodings)` |
| :140 `key_down` | `// SAFETY: AppKit sends keyDown: on the main thread to a live LittyView with a live key-down NSEvent, meeting the contracts of view_window_id, marked_len and convert_key_event; the NSArray from arrayWithObject: is autoreleased (+0) and only passed on; a nil characters string gives None.` |
| :175 `key_up` | `// SAFETY: AppKit sends keyUp: on the main thread to a live LittyView with a live key-up NSEvent, meeting view_window_id's and convert_key_event's contracts.` |
| :208 `view_tag` / :215 `view_set_tag` (one comment each) | `// SAFETY: this is a live LittyView (the receiver of the message); the key is a static's address; ASSIGN stores the tag as a plain integer, never retained or dereferenced.` |
| :225 `has_marked_text`, :231 `marked_range`, :240 `selected_range` (comment on the line above the `unsafe { … }` / `match unsafe { … } {` statement) | `// SAFETY: the input system sends NSTextInputClient messages on the main thread to a live LittyView, meeting marked_len's contract.` |
| :249 `set_marked_text` | `// SAFETY: sent on the main thread to a live LittyView; string is nil, an NSString or an NSAttributedString (NSTextInputClient contract), meeting input_text's and utf16_len's contracts.` |
| :259 `unmark_text` | `// SAFETY: sent on the main thread to a live LittyView, meeting marked_len's, set_marked_len's and view_window_id's contracts.` |
| :270 `insert_text` | `// SAFETY: sent on the main thread to a live LittyView; string is nil, an NSString or an NSAttributedString (NSTextInputClient contract), meeting input_text's contract.` |
| :295 `valid_attributes` | `// SAFETY: NSArray's array takes no arguments and returns an autoreleased (+0) empty array, which this method's convention requires.` |
| :316 `first_rect_for_character_range` | `// SAFETY: this is a live LittyView; a nil window is checked; frame returns an NSRect, which msg_send! routes through objc_msgSend_stret on x86_64.` |

- [x] Run `cargo clippy --all-targets -- -D warnings` — expect no warnings. If the lint fires, move the comment to the line clippy names; do not add `allow`.
- [x] `grep -n "unsafe" src/platform/macos/native/view.rs` — every block has a `// SAFETY:` on a line above it; `grep -n "unsafe fn" src/platform/macos/native/view.rs` lists 5 fns, each with a `# Safety` doc section; `grep -n "unsafe {" src/platform/macos/native/view.rs` lists 18 blocks (20 before Task 1, minus its two).
- [x] Run `cargo test --bin litty platform::macos::native` — expect PASS.
- [x] Ready to commit: `src/platform/macos/native/view.rs` — "refactor(macos): document every unsafe block in the native view"

### Task 4: Verification & docs
**Type:** docs · **Test level:** full suite + e2e
**Files:** this plan; `ROADMAP.md` only if it lists this debt (phase 1 found none: `grep -n -i "safety\|unsafe" ROADMAP.md` shows only "Atlas safety", unrelated)
RED: n/a — verification task.

- [x] Run, outside the sandbox, and quote results: `cargo check`; `cargo check --target x86_64-unknown-linux-gnu`; `cargo test`; `cargo clippy --all-targets -- -D warnings`; `git diff --check`. If the Linux check is not runnable locally (phase 1: E0463, no Linux std), say so and point at CI.
  - Result: `cargo check` clean; `cargo test` bin 932 passed / 0 failed / 16 ignored, other targets 1 + 17 passed; clippy clean (also re-run fresh after touching both files); `git diff --cached --check` clean. `cargo check --target x86_64-unknown-linux-gnu` deviated: not runnable locally (E0463, target not installed); CI `.github/workflows/ci.yml:83-97` runs clippy and `cargo test` on macos-latest and ubuntu-latest.
- [x] E2E (wiring of Task 1 and unchanged view/event behavior; not unit-testable because it needs AppKit's event loop and an input method): `cargo run --release`, then in the window: type `echo hi` + Enter (expected: the shell prints `hi`); with the macOS Vietnamese Telex input source, type `aa` then space (expected: `â ` committed, a preedit shown while composing); press Cmd+N then Cmd+W (expected: a window opens and closes); resize the window by dragging its corner (expected: the grid reflows); scroll the wheel over scrollback and click in the grid (expected: scrolls, cursor/selection as before). Expected overall: no crash, no panic message in the launching terminal. If the executing agent cannot drive the GUI, it reports this step NOT RUN and hands it to the user with these exact steps; the branch is not reported done until it is run.
  - NOT RUN (QA, checkpoint 2): two `/Applications/Litty.app` instances were running and computer-use targets the shared bundle id `com.litty.terminal`, so QA could not be sure to drive only its own instance. Handed to the user with the steps above. QA criteria 1–4 (no `static mut`, SAFETY on every block, `# Safety` on every unsafe fn, native tests 38 passed) PASS.
  - Run 2026-12-12 on the host, release build of 25df5e6 packaged as a separate bundle id (com.litty.terminal.dev) so computer-use could target it: `echo hi` → `hi`; Cmd+N/Cmd+W → window opened and closed; `seq 1 200`, wheel scroll, corner resize (grid reflowed), drag selection → all as expected; log empty, no panic. Telex: synthetic key events bypass the input method (gave `aa`), so the user typed it by hand and saw `â`. Step screenshots stitched into .sdd/e2e/phase2-gui.mp4 (no live capture: no Screen Recording permission). User verdict: PASS.
- [x] State the gaps: `set_event_callback`'s second-call panic and the SAFETY contracts are covered only by Task 1's unit test and by reading the callers; no automated test drives `LittyView`'s callbacks.
- [x] No README change (no user-visible behavior change). ROADMAP per the check above.
- [x] Final gate per `~/.claude/CLAUDE.md` "Before reporting done", including `code-review-strict` on the branch.
  - `code-review-strict`: round 1 Approved (no Critical/Important). 4 Minor: BOOL comments (events.rs:50,243, view.rs:72) → fixed, reworded as an assumption (reading as `i8` on x86_64 is a follow-up, with `objc.rs:128`); emit-before-set wording (view.rs:127,431) → fixed; view.rs mixed fix and refactor → fixed, split into `63f5406` (fix) and `25df5e6` (refactor), `63f5406` verified alone (clippy clean, cargo test 932 passed); callbacks as `unsafe extern "C" fn` → rejected, the Scope Map keeps them safe by decision. Round 2 Approved; its 2 Minor (commit body over 72 chars, stale plan notes) fixed. QA: criteria 1–4 PASS, e2e NOT RUNNABLE.
- [x] Ready to commit: this plan file with its progress — "docs(macos): record unsafe-hygiene phase 2"

## Follow-up tasks (added 2026-12-12 at the user's request, same branch)

The review's out-of-scope items, fixed here instead of deferred. Each task leaves its diff as `.sdd/task-<N>.patch` so it can be committed on its own.

### Task 5: Remove the unused convert_ns_event

**Files:** `src/platform/macos/native/events.rs`

- [x] Delete `convert_ns_event` (events.rs, `#[allow(dead_code)]`, no caller: `grep -rn convert_ns_event src` finds only its definition) with its doc and SAFETY comment; nothing else.
- [x] Verify: `cargo clippy --all-targets -- -D warnings` clean; `cargo test --bin litty platform::macos::native` passes.
- [x] Ready to commit: "refactor(macos): remove the unused convert_ns_event"

### Task 6: Read Objective-C BOOL returns as a signed char

**Files:** `src/platform/macos/objc.rs` (macro, helper, tests), SAFETY texts that state the assumption (`native/events.rs`, `native/view.rs`)

Why: on x86_64 `BOOL` is a `signed char`; reading the return register as Rust `bool` is undefined behavior if a method returns any value other than 0 or 1. On arm64 `BOOL` is C `bool` (always 0 or 1), so reading one byte as `i8` and testing `!= 0` is correct on both.

- [x] RED: in `objc.rs` tests, a test that `objc_bool(0)` is false and `objc_bool(1)`, `objc_bool(2)`, `objc_bool(-1)` are true, plus a runtime test that `responds_to` is true for a selector `NSObject` implements (`description`) and false for one it does not; fails to compile before the helper exists.
- [x] GREEN: add `pub(super) const fn objc_bool(raw: i8) -> bool { raw != 0 }`; in both `msg_send!` macros add an arm before the generic one that matches the literal `; -> bool` return, sends with an `i8` return type, and yields `objc_bool(..)`. Every `msg_send!(..; -> bool)` site in `src/platform/macos` then goes through it with no call-site change. Leave `extern` declarations and callbacks that *return* bool to the runtime unchanged (writing 0/1 is valid for both representations).
- [x] Update the SAFETY comments that call reading the BOOL as bool an assumption (events.rs hasPreciseScrollingDeltas and isARepeat, view.rs respondsToSelector:) to say the macro reads it as a signed char, so any non-zero value is YES.
- [x] Verify: clippy clean; `cargo test --bin litty platform::macos` passes.
- [x] Ready to commit: "fix(macos): read objective-c BOOL returns as a signed char"

### Task 7: Register the native classes once, under a Once

**Files:** `src/platform/macos/native/view.rs` (`CLASS_REGISTERED`), `src/platform/macos/native/window.rs` (`DELEGATE_CLASS_REGISTERED`, the same pattern)

Why: `swap(true)` marks the class registered before `objc_registerClassPair` runs, so a second concurrent caller would return and use a class that does not exist yet. `std::sync::Once::call_once` blocks other callers until the first finishes.

- [x] RED: a test per file that calls the ensure function from several threads at once and then checks `objc_getClass` finds the class (fails or is flaky only under the race; if it cannot fail deterministically, say so in the report and keep it as a regression guard).
- [x] GREEN: replace each `AtomicBool` flag and its `swap` with a `static ...: Once` and `call_once`; update the SAFETY comments to cite `Once`; remove imports made unused.
- [x] Verify: clippy clean; native tests pass.
- [x] Ready to commit: "fix(macos): register the native classes under a once"

### Task 8: Make the LittyView callbacks unsafe extern "C"

**Files:** `src/platform/macos/native/view.rs`

Why: the callbacks are only sound when the Objective-C runtime calls them with a live `self` of the class; `unsafe extern "C" fn` says so to any Rust caller. Overrides the Scope Map decision to keep them safe (user request, 2026-12-12).

- [x] Change every `extern "C" fn` registered in `ensure_litty_view_class` to `unsafe extern "C" fn`, each with a one-line `/// # Safety` (called by the runtime with a live receiver of class LittyView and its documented arguments); keep each body's SAFETY comment and `unsafe {}` blocks as required by `unsafe_op_in_unsafe_fn`; registration casts stay `as *const ()`.
- [x] Verify: clippy clean; native tests pass; `cargo test` full suite passes.
- [x] Ready to commit: "refactor(macos): mark the litty view callbacks unsafe"

- Audit and review (2026-12-12): implementer (opus) DONE for Tasks 5–8; main session re-ran `cargo clippy --all-targets -- -D warnings` (clean), `cargo test` (936 + 1 + 17 passed, 0 failed, 16 ignored; native_activation PASS), `cargo test --bin litty concurrent_callers` (2 passed, 3 runs), `git diff --check` (clean). Task 7 RED (implementer): `cargo test --bin litty concurrent_callers` on the old swap code failed 5/5 runs, 7 of 8 threads panicking; in the full suite the window test can pass trivially when `the_window_delegate_reports_occlusion_changes` registers the class first, so it is a regression guard there. A registration that panics now poisons the `Once`, so later callers panic too instead of silently running without the class (unreachable in practice; louder is intended). Task 6 covers message sends only: the `class_addMethod`/`class_addProtocol` externs (objc.rs:35,44) still declare `-> bool`, as Task 6 says; objc4 returns 0/1 there and every call site ignores the result. The x86_64 `msg_send!` arm is not compiled locally, in CI (ci.yml:83, macos-latest is arm64) or in the release (release.yml:57, aarch64 only).
- `code-review-strict` round 3 (whole branch, base 88fba18): Approved, 5 Minor: extern BOOL claim narrowed (above); x86_64 arm uncompiled (above, open for the user); concurrency test strength recorded (above); Once poisoning recorded (above); stale plan text updated (branch line, Scope Map rows, commit ids, ticks).

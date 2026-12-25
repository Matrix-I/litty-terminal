#![deny(clippy::undocumented_unsafe_blocks)]
//! Native AppKit window & view types for macOS (replaces winit on macOS).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};

use crate::platform::macos::objc::*;
use crate::platform::gui::{
    CursorIcon, LogicalPosition, LogicalSize, Monitor, PhysicalPosition, PhysicalSize,
    RawHandle, ResizeDirection, Theme, Unsupported, WindowEvent, WindowId, WindowSpec,
};
use super::view::{discard_marked_text, ensure_litty_view_class, set_ime_area};

static DELEGATE_CLASS_REGISTERED: Once = Once::new();
static mut SHARED_DELEGATE: Id = std::ptr::null_mut();

/// What a window reports when it becomes or stops being the key window. Losing
/// key first releases every modifier: a modifier let go while no window of ours
/// is key (e.g. Cmd after Cmd+W hid the window) never reaches us, and would
/// otherwise stay held when the window comes back (`d` acting as Cmd+D).
/// Gaining key reports the modifiers `held` right now: one kept down across
/// Cmd+N / Cmd+W sends no flagsChanged to the window that becomes key, which
/// would otherwise type the next `n` / `w` as text.
fn focus_events(focused: bool, held: crate::platform::input::Mods) -> impl Iterator<Item = WindowEvent> {
    let mods = if focused { held } else { Default::default() };
    [WindowEvent::ModifiersChanged(mods), WindowEvent::Focused(focused)].into_iter()
}

/// `NSWindowOcclusionStateVisible`: some part of the window is visible on screen.
const OCCLUSION_STATE_VISIBLE: usize = 1 << 1;

const NS_FLOATING_WINDOW_LEVEL: isize = 3;

/// What a window reports when its `occlusionState` changes. A covered,
/// minimized or hidden window, or one on another Space, has no visible bit; the
/// app then stops drawing it and releases its drawables.
fn occlusion_event(state: usize) -> WindowEvent {
    WindowEvent::Occluded(state & OCCLUSION_STATE_VISIBLE == 0)
}

/// Modifiers physically held right now, whichever window has key.
fn held_modifiers() -> crate::platform::input::Mods {
    // SAFETY: class method on NSEvent with no arguments, returning NSUInteger.
    let flags = class(c"NSEvent").map_or(0, |cls| unsafe { msg_send!(cls, c"modifierFlags"; -> usize) });
    super::events::convert_modifier_flags(flags)
}

pub fn ensure_window_delegate_class() {
    DELEGATE_CLASS_REGISTERED.call_once(register_window_delegate_class);
}

/// Only called through `DELEGATE_CLASS_REGISTERED`, which runs it once.
fn register_window_delegate_class() {
    // SAFETY: DELEGATE_CLASS_REGISTERED's Once runs this fn once and blocks every other caller until it returns, so only one call allocates and registers LittyWindowDelegate and writes SHARED_DELEGATE, and that write happens before any call_once returns; every reader of SHARED_DELEGATE calls ensure_window_delegate_class first. Each method's type encoding matches its extern "C" fn signature.
    unsafe {
        let superclass = class(c"NSObject").expect("NSObject class exists");
        let cls = objc_allocateClassPair(superclass, c"LittyWindowDelegate".as_ptr(), 0);
        assert!(!cls.is_null(), "failed to allocate LittyWindowDelegate class");

        // windowDidBecomeKey:
        extern "C" fn window_did_become_key(_this: Id, _cmd: Id, notification: Id) {
            // SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.
            unsafe {
                let win = msg_send!(notification, c"object"; -> Id);
                if !win.is_null() {
                    let view = msg_send!(win, c"contentView"; -> Id);
                    if !view.is_null() {
                        let tag = msg_send!(view, c"tag"; -> usize);
                        if tag != 0 {
                            let id = WindowId::from_raw(tag as u64);
                            focus_events(true, held_modifiers()).for_each(|ev| super::view::emit_event(id, ev));
                        }
                    }
                }
            }
        }
        class_addMethod(cls, sel(c"windowDidBecomeKey:"), window_did_become_key as *const (), c"v@:@".as_ptr() as *const _);

        // windowDidResignKey:
        extern "C" fn window_did_resign_key(_this: Id, _cmd: Id, notification: Id) {
            // SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.
            unsafe {
                let win = msg_send!(notification, c"object"; -> Id);
                if !win.is_null() {
                    let view = msg_send!(win, c"contentView"; -> Id);
                    if !view.is_null() {
                        let tag = msg_send!(view, c"tag"; -> usize);
                        if tag != 0 {
                            let id = WindowId::from_raw(tag as u64);
                            focus_events(false, Default::default()).for_each(|ev| super::view::emit_event(id, ev));
                        }
                    }
                }
            }
        }
        class_addMethod(cls, sel(c"windowDidResignKey:"), window_did_resign_key as *const (), c"v@:@".as_ptr() as *const _);

        // windowDidResize:
        extern "C" fn window_did_resize(_this: Id, _cmd: Id, notification: Id) {
            // SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.
            unsafe {
                let win = msg_send!(notification, c"object"; -> Id);
                if !win.is_null() {
                    let view = msg_send!(win, c"contentView"; -> Id);
                    if !view.is_null() {
                        let tag = msg_send!(view, c"tag"; -> usize);
                        if tag != 0 {
                            let id = WindowId::from_raw(tag as u64);
                            let frame = msg_send!(view, c"frame"; -> NSRect);
                            let scale = msg_send!(win, c"backingScaleFactor"; -> f64);
                            let w = (frame.w * scale).round() as u32;
                            let h = (frame.h * scale).round() as u32;
                            if w > 0 && h > 0 {
                                super::view::emit_event(id, WindowEvent::Resized(PhysicalSize::new(w, h)));
                            }
                        }
                    }
                }
            }
        }
        class_addMethod(cls, sel(c"windowDidResize:"), window_did_resize as *const (), c"v@:@".as_ptr() as *const _);

        // windowWillStartLiveResize: / windowDidEndLiveResize: let the loop keep
        // handling events while AppKit's resize tracking loop holds it.
        extern "C" fn window_will_start_live_resize(_this: Id, _cmd: Id, _notification: Id) {
            super::app::live_resize_started();
        }
        class_addMethod(cls, sel(c"windowWillStartLiveResize:"), window_will_start_live_resize as *const (), c"v@:@".as_ptr() as *const _);
        extern "C" fn window_did_end_live_resize(_this: Id, _cmd: Id, _notification: Id) {
            super::app::live_resize_ended();
        }
        class_addMethod(cls, sel(c"windowDidEndLiveResize:"), window_did_end_live_resize as *const (), c"v@:@".as_ptr() as *const _);

        // windowDidChangeBackingProperties:
        extern "C" fn window_did_change_backing_properties(_this: Id, _cmd: Id, notification: Id) {
            // SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.
            unsafe {
                let win = msg_send!(notification, c"object"; -> Id);
                if !win.is_null() {
                    let view = msg_send!(win, c"contentView"; -> Id);
                    if !view.is_null() {
                        let tag = msg_send!(view, c"tag"; -> usize);
                        if tag != 0 {
                            let id = WindowId::from_raw(tag as u64);
                            let scale = msg_send!(win, c"backingScaleFactor"; -> f64);
                            super::view::emit_event(id, WindowEvent::ScaleFactorChanged(scale));
                        }
                    }
                }
            }
        }
        class_addMethod(cls, sel(c"windowDidChangeBackingProperties:"), window_did_change_backing_properties as *const (), c"v@:@".as_ptr() as *const _);

        // windowDidChangeOcclusionState:
        extern "C" fn window_did_change_occlusion_state(_this: Id, _cmd: Id, notification: Id) {
            // SAFETY: AppKit calls this on the main thread with an NSNotification whose object is the NSWindow; nil results are checked before use.
            unsafe {
                let win = msg_send!(notification, c"object"; -> Id);
                if !win.is_null() {
                    let view = msg_send!(win, c"contentView"; -> Id);
                    if !view.is_null() {
                        let tag = msg_send!(view, c"tag"; -> usize);
                        if tag != 0 {
                            let id = WindowId::from_raw(tag as u64);
                            let state = msg_send!(win, c"occlusionState"; -> usize);
                            super::view::emit_event(id, occlusion_event(state));
                        }
                    }
                }
            }
        }
        class_addMethod(cls, sel(c"windowDidChangeOcclusionState:"), window_did_change_occlusion_state as *const (), c"v@:@".as_ptr() as *const _);

        // windowShouldClose:
        extern "C" fn window_should_close(_this: Id, _cmd: Id, sender: Id) -> bool {
            // SAFETY: AppKit calls this on the main thread with the closing NSWindow as sender; nil content view is checked.
            unsafe {
                let view = msg_send!(sender, c"contentView"; -> Id);
                if !view.is_null() {
                    let tag = msg_send!(view, c"tag"; -> usize);
                    if tag != 0 {
                        let id = WindowId::from_raw(tag as u64);
                        super::view::emit_event(id, WindowEvent::CloseRequested);
                    }
                }
                false
            }
        }
        class_addMethod(cls, sel(c"windowShouldClose:"), window_should_close as *const (), c"B@:@".as_ptr() as *const _);

        objc_registerClassPair(cls);

        let instance = msg_send!(cls, c"new"; -> Id);
        SHARED_DELEGATE = instance;
    }
}

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

/// Native macOS Window wrapping `NSWindow` and our custom `LittyView`.
#[derive(Clone)]
pub struct NativeWindow {
    id: WindowId,
    inner: Arc<NativeWindowInner>,
}

pub struct NativeWindowInner {
    ns_window: Id,
    ns_view: Id,
}

// SAFETY: the pointers are only messaged and dropped on the main thread: windows are created by NativeWindow::create in the event loop (gui.rs LoopCtx::create_window) and held by State in App::windows, also only on the event loop; no spawned thread captures a NativeWindow, gui::Window or Arc<dyn RenderWindow>. The bound exists only to satisfy RenderWindow: Send + Sync.
unsafe impl Send for NativeWindowInner {}
// SAFETY: as for Send above: every access to the pointers happens on the main thread; the bound exists only to satisfy RenderWindow: Send + Sync.
unsafe impl Sync for NativeWindowInner {}

impl Drop for NativeWindowInner {
    fn drop(&mut self) {
        // SAFETY: ns_window is the owned reference passed to the unsafe NativeWindow::new (only from create's into_raw) and released here once, on the main thread (the last Arc clone lives in App::windows' State on the event loop); close precedes release so AppKit stops using it.
        unsafe {
            if !self.ns_window.is_null() {
                crate::platform::macos::app::forget_deferred_restore(self.ns_window);
                let was_key = msg_send!(self.ns_window, c"isKeyWindow"; -> bool);
                msg_send!(self.ns_window, c"close");
                if was_key {
                    hand_key_to_frontmost_window(self.ns_window);
                }
                msg_send!(self.ns_window, c"release");
            }
        }
    }
}

/// A window AppKit could make key after another closes, in front-to-back order.
#[derive(Clone, Copy)]
struct KeyCandidate {
    closing: bool,
    visible: bool,
    can_become_key: bool,
    on_active_space: bool,
}

/// Index of the window that should become key once the key window closes:
/// the frontmost visible one on the current Space that can take it.
fn next_key_window(front_to_back: impl IntoIterator<Item = KeyCandidate>) -> Option<usize> {
    front_to_back
        .into_iter()
        .position(|c| !c.closing && c.visible && c.can_become_key && c.on_active_space)
}

/// Make the frontmost remaining window key after `closing`, the key window,
/// was closed by us (`windowShouldClose:` defers closing to the app). AppKit
/// leaves the app with no key window then, so keystrokes and Cmd+W reach no
/// window until the user clicks one or reactivates the app. Where AppKit did
/// pick one (e.g. a sibling native tab), it is left alone.
///
/// # Safety
/// `closing` is a live NSWindow and the caller is on the main thread.
unsafe fn hand_key_to_frontmost_window(closing: Id) {
    // Drop can run outside the event loop's pools (e.g. at exit).
    // SAFETY: main thread per this fn's contract; orderedWindows' elements are live for the pool's scope.
    autoreleasepool(|| unsafe {
        let Some(app) = shared_application() else { return };
        if let Some(key) = send_id(app, c"keyWindow")
            && key != closing
        {
            return;
        }
        let Some(windows) = send_id(app, c"orderedWindows") else { return };
        let count = msg_send!(windows, c"count"; -> usize);
        let window_at = |i: usize| msg_send!(windows, c"objectAtIndex:", i => usize; -> Id);
        let candidates = (0..count).map(|i| {
            let w = window_at(i);
            KeyCandidate {
                closing: w == closing,
                visible: msg_send!(w, c"isVisible"; -> bool),
                can_become_key: msg_send!(w, c"canBecomeKeyWindow"; -> bool),
                on_active_space: msg_send!(w, c"isOnActiveSpace"; -> bool),
            }
        });
        if let Some(i) = next_key_window(candidates) {
            msg_send!(window_at(i), c"makeKeyWindow");
        }
    })
}

fn primary_screen_height() -> f64 {
    // SAFETY: NSScreen class messages; nil arrays and elements are checked before use.
    unsafe {
        if let Some(screen_cls) = class(c"NSScreen") {
            let screens = msg_send!(screen_cls, c"screens"; -> Id);
            if !screens.is_null() {
                let count = msg_send!(screens, c"count"; -> usize);
                if count > 0 {
                    let primary = msg_send!(screens, c"objectAtIndex:", 0usize => usize; -> Id);
                    if !primary.is_null() {
                        let frame = msg_send!(primary, c"frame"; -> NSRect);
                        return frame.h;
                    }
                }
            }
        }
        900.0
    }
}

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

impl NativeWindow {
    /// # Safety
    /// `ns_window` is an NSWindow the caller owns one reference to, which
    /// passes to the returned window (released in `NativeWindowInner::drop`);
    /// `ns_view` is its content view, kept alive by the window.
    unsafe fn new(id: WindowId, ns_window: Id, ns_view: Id) -> Self {
        Self {
            id,
            inner: Arc::new(NativeWindowInner { ns_window, ns_view }),
        }
    }

    /// Create an NSWindow and embed our custom LittyView.
    pub fn create(spec: &WindowSpec) -> Result<Self, std::io::Error> {
        ensure_litty_view_class();
        ensure_window_delegate_class();
        crate::platform::macos::window::ensure_litty_window_class();

        let id = allocate_window_id();

        // SAFETY: main thread (window creation runs in the event loop); ns_window is checked non-nil and owned by OwnedId; LittyWindow is registered by ensure_litty_window_class (called just above); SHARED_DELEGATE is written only inside ensure_window_delegate_class's Once (called just above), whose call_once orders that write before this read; other objects are created inside this block, and a message to a nil one (e.g. an unchecked initWithFrame: result) is a no-op.
        unsafe {
            let width = spec.inner_size.width;
            let height = spec.inner_size.height;
            let screen_h = primary_screen_height();
            let (x, y) = if let Some(pos) = spec.position {
                (pos.x, (screen_h - pos.y - height).max(0.0))
            } else {
                (100.0, (screen_h - 100.0 - height).max(0.0))
            };
            let rect = NSRect { x, y, w: width, h: height };

            // NSWindowStyleMask: Titled (1) | Closable (2) | Miniaturizable (4) | Resizable (8)
            let style_mask: usize = if spec.decorations {
                1 | 2 | 4 | 8
            } else {
                0
            };

            // LittyWindow (an NSWindow subclass) carries the title-bar zoom behavior.
            let win_cls = class(c"LittyWindow").ok_or_else(|| std::io::Error::other("no LittyWindow class"))?;
            let ns_window = msg_send!(
                win_cls,
                c"alloc" ; -> Id
            );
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

            // Do NOT let AppKit auto-release NSWindow when closed (Rust manages lifetime)
            msg_send!(ns_window.get(), c"setReleasedWhenClosed:", false => bool);

            // Disallow native AppKit tab auto-grouping by default
            msg_send!(ns_window.get(), c"setTabbingMode:", 2isize => isize); // NSWindowTabbingModeDisallowed

            // Create LittyView
            let view_cls = class(c"LittyView").ok_or_else(|| std::io::Error::other("no LittyView class"))?;
            let ns_view = msg_send!(view_cls, c"alloc" ; -> Id);
            let ns_view = msg_send!(ns_view, c"initWithFrame:", rect => NSRect ; -> Id);

            // Tag view with WindowId so delegate callbacks know which window fired
            let tag: usize = id.raw() as usize;
            msg_send!(ns_view, c"setTag:", tag => usize);

            // Make view layer-backed
            msg_send!(ns_view, c"setWantsLayer:", true => bool);

            // Set content view (retains ns_view, so release our alloc retain)
            msg_send!(ns_window.get(), c"setContentView:", ns_view => Id);
            msg_send!(ns_view, c"release");

            // Attach window delegate for focus, resize, close notifications
            if !SHARED_DELEGATE.is_null() {
                msg_send!(ns_window.get(), c"setDelegate:", SHARED_DELEGATE => Id);
            }

            // Add tracking area for mouse move, hover, and enter/leave tracking
            if let Some(tracking_cls) = class(c"NSTrackingArea") {
                // NSTrackingMouseEnteredAndExited (0x01) | NSTrackingMouseMoved (0x02) | NSTrackingActiveAlways (0x80) | NSTrackingInVisibleRect (0x200)
                let opts: usize = 0x01 | 0x02 | 0x80 | 0x200;
                let zero_rect = NSRect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
                let area = msg_send!(tracking_cls, c"alloc"; -> Id);
                let area = msg_send!(
                    area,
                    c"initWithRect:options:owner:userInfo:",
                    zero_rect => NSRect,
                    opts => usize,
                    ns_view => Id,
                    std::ptr::null_mut::<c_void>() => Id
                    ; -> Id
                );
                if !area.is_null() {
                    msg_send!(ns_view, c"addTrackingArea:", area => Id);
                    msg_send!(area, c"release");
                }
            }

            // Title
            if let Some(ns_title) = ns_string(spec.title) {
                msg_send!(ns_window.get(), c"setTitle:", ns_title => Id);
            }

            // Window configuration
            msg_send!(ns_window.get(), c"setAcceptsMouseMovedEvents:", true => bool);

            if spec.position.is_none() {
                center_on_main_screen(ns_window.get());
            }

            if spec.visible {
                msg_send!(ns_window.get(), c"makeKeyAndOrderFront:", std::ptr::null_mut::<c_void>() => Id);
            }

            Ok(NativeWindow::new(id, ns_window.into_raw(), ns_view))
        }
    }

    pub fn id(&self) -> WindowId {
        self.id
    }

    #[allow(dead_code)]
    pub fn ns_window(&self) -> Id {
        self.inner.ns_window
    }

    #[allow(dead_code)]
    pub fn ns_view(&self) -> Id {
        self.inner.ns_view
    }

    pub fn request_redraw(&self) {
        super::app::request_redraw(self.id());
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_view, c"setNeedsDisplay:", true => bool);
        }
    }

    pub fn scale_factor(&self) -> f64 {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"backingScaleFactor"; -> f64)
        }
    }

    pub fn inner_size(&self) -> PhysicalSize<u32> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let frame = msg_send!(self.inner.ns_view, c"frame"; -> NSRect);
            let scale = self.scale_factor();
            PhysicalSize::new((frame.w * scale).round() as u32, (frame.h * scale).round() as u32)
        }
    }

    pub fn outer_position(&self) -> Result<PhysicalPosition<i32>, Unsupported> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let frame = msg_send!(self.inner.ns_window, c"frame"; -> NSRect);
            Ok(top_left_on_screen(frame, primary_screen_height(), self.scale_factor()))
        }
    }

    /// Top-left corner of the content view (below the title bar) on the screen,
    /// the origin pointer positions are relative to.
    pub fn inner_position(&self) -> Result<PhysicalPosition<i32>, Unsupported> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let frame = msg_send!(self.inner.ns_window, c"frame"; -> NSRect);
            let content = msg_send!(self.inner.ns_window, c"contentRectForFrameRect:", frame => NSRect; -> NSRect);
            Ok(top_left_on_screen(content, primary_screen_height(), self.scale_factor()))
        }
    }

    pub fn set_outer_position(&self, position: LogicalPosition<f64>) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let frame = msg_send!(self.inner.ns_window, c"frame"; -> NSRect);
            let screen_h = primary_screen_height();
            let cocoa_y = screen_h - position.y - frame.h;
            msg_send!(self.inner.ns_window, c"setFrameOrigin:", NSPoint { x: position.x, y: cocoa_y } => NSPoint);
        }
    }

    /// Move the top-left to `position` in physical pixels, the unit
    /// `outer_position` reports; AppKit frames are in points.
    pub fn set_outer_position_physical(&self, position: PhysicalPosition<i32>) {
        self.set_outer_position(position.to_logical(self.scale_factor()));
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"isVisible"; -> bool)
        }
    }

    pub fn set_visible(&self, visible: bool) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            if visible {
                msg_send!(self.inner.ns_window, c"makeKeyAndOrderFront:", std::ptr::null_mut::<c_void>() => Id);
            } else {
                msg_send!(self.inner.ns_window, c"orderOut:", std::ptr::null_mut::<c_void>() => Id);
            }
        }
    }

    pub fn is_minimized(&self) -> Option<bool> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let is_mini = msg_send!(self.inner.ns_window, c"isMiniaturized"; -> bool);
            Some(is_mini)
        }
    }

    pub fn set_minimized(&self, minimized: bool) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            if minimized {
                msg_send!(self.inner.ns_window, c"miniaturize:", std::ptr::null_mut::<c_void>() => Id);
            } else {
                msg_send!(self.inner.ns_window, c"deminiaturize:", std::ptr::null_mut::<c_void>() => Id);
            }
        }
    }

    pub fn is_maximized(&self) -> bool {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"isZoomed"; -> bool)
        }
    }

    pub fn set_maximized(&self, _maximized: bool) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"zoom:", std::ptr::null_mut::<c_void>() => Id);
        }
    }

    /// Resize the content area to `size` and center the window again, as its
    /// creation did. A size larger than the screen is cut to its visible
    /// frame, as AppKit does when it orders a window in.
    pub fn request_inner_size(&self, size: LogicalSize<f64>) {
        let content = NSRect { x: 0.0, y: 0.0, w: size.width, h: size.height };
        // SAFETY: self.inner holds a live NSWindow (released only in Drop), messaged on the main thread; the NSRect arguments and returns match the selectors' signatures; mainScreen nil is checked.
        unsafe {
            let window = self.inner.ns_window;
            let current = msg_send!(window, c"frame"; -> NSRect);
            let mut frame = msg_send!(window, c"frameRectForContentRect:", content => NSRect; -> NSRect);
            // The top-left stays put until the window is centered below.
            frame.x = current.x;
            frame.y = current.y + current.h - frame.h;
            if let Some(screen) = class(c"NSScreen").and_then(|cls| send_id(cls, c"mainScreen")) {
                // AppKit's constraint limits the height only.
                frame = msg_send!(window, c"constrainFrameRect:toScreen:", frame => NSRect, screen => Id; -> NSRect);
                frame.w = frame.w.min(msg_send!(screen, c"visibleFrame"; -> NSRect).w);
            }
            msg_send!(window, c"setFrame:display:", frame => NSRect, true => bool);
            center_on_main_screen(window);
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            let style = msg_send!(self.inner.ns_window, c"styleMask"; -> usize);
            (style & (1 << 14)) != 0 // NSWindowStyleMaskFullScreen
        }
    }

    /// AppKit only has a toggle, so ask for it when the state differs.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        if self.is_fullscreen() == fullscreen {
            return;
        }
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"toggleFullScreen:", std::ptr::null_mut::<c_void>() => Id);
        }
    }

    pub fn set_title(&self, title: &str) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            if let Some(ns_title) = ns_string(title) {
                msg_send!(self.inner.ns_window, c"setTitle:", ns_title => Id);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn title_for_test(&self) -> String {
        // SAFETY: self.inner holds a live NSWindow, messaged on the main thread; its title is a live NSString.
        unsafe {
            let title = msg_send!(self.inner.ns_window, c"title"; -> Id);
            std::ffi::CStr::from_ptr(msg_send!(title, c"UTF8String"; -> *const std::ffi::c_char)).to_string_lossy().into_owned()
        }
    }

    pub fn restore_and_focus(&self) {
        crate::platform::macos::app::restore_and_focus(self.inner.ns_window);
    }

    pub fn focus_window(&self) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"makeKeyAndOrderFront:", std::ptr::null_mut::<c_void>() => Id);
        }
    }

    /// Keep the window above the normal windows of every app, the active one
    /// too, and let the pointer through to them.
    pub fn float_above(&self) {
        // SAFETY: self.inner holds a live NSWindow (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"setLevel:", NS_FLOATING_WINDOW_LEVEL => isize);
            msg_send!(self.inner.ns_window, c"setIgnoresMouseEvents:", true => bool);
            msg_send!(self.inner.ns_window, c"orderFrontRegardless");
        }
    }

    pub fn set_cursor(&self, icon: CursorIcon) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread; class/app lookups are checked before use.
        unsafe {
            let sel_name = match icon {
                CursorIcon::Pointer => c"pointingHandCursor",
                CursorIcon::Text => c"IBeamCursor",
                CursorIcon::Crosshair => c"crosshairCursor",
                CursorIcon::ColResize | CursorIcon::EwResize => c"resizeLeftRightCursor",
                CursorIcon::RowResize | CursorIcon::NsResize => c"resizeUpDownCursor",
                _ => c"arrowCursor",
            };
            if let Some(cursor_cls) = class(c"NSCursor")
                && let Some(cursor) = send_id(cursor_cls, sel_name) {
                msg_send!(cursor, c"set");
            }
        }
    }

    /// Hide the pointer until it next moves, or show it again.
    ///
    /// `NSCursor hide`/`unhide` keep one process-wide counter, while the app
    /// tracks "hidden" per window: a window closed or left after hiding never
    /// balanced it, and the pointer stayed hidden over every later window.
    /// `setHiddenUntilMouseMoves:` has no counter, and AppKit shows the pointer
    /// on the next movement whichever window it is over.
    pub fn set_cursor_visible(&self, visible: bool) {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread; class/app lookups are checked before use.
        unsafe {
            if let Some(cursor_cls) = class(c"NSCursor") {
                msg_send!(cursor_cls, c"setHiddenUntilMouseMoves:", !visible => bool);
            }
        }
    }

    pub fn theme(&self) -> Option<Theme> {
        Some(if crate::platform::system_dark() { Theme::Dark } else { Theme::Light })
    }

    pub fn set_ime_allowed(&self, _allowed: bool) {}

    /// `position` and `size` are the text cursor's cell in buffer pixels, top-left
    /// origin of the content view.
    pub fn set_ime_cursor_area(&self, position: PhysicalPosition<f64>, size: PhysicalSize<f64>) {
        let area = ime_area_in_points(position, size, self.scale_factor());
        // SAFETY: self.inner.ns_view is the live LittyView (released only in Drop), messaged on the main thread.
        unsafe { set_ime_area(self.inner.ns_view, area) }
    }

    /// End the composition without a commit: the app takes the text itself.
    /// Returns whether text was being composed.
    pub fn end_composition(&self) -> bool {
        // SAFETY: self.inner.ns_view is the live LittyView (released only in Drop), messaged on the main thread.
        unsafe { discard_marked_text(self.inner.ns_view) }
    }

    /// Compose `text` in the view, as an input method does.
    #[cfg(test)]
    pub(crate) fn compose_for_test(&self, text: &str) {
        let range = super::view::NSRange { location: 0, length: 0 };
        // SAFETY: self.inner.ns_view is the live LittyView (released only in Drop), messaged on the main thread; the signature matches the method.
        unsafe {
            msg_send!(self.inner.ns_view, c"setMarkedText:selectedRange:replacementRange:", ns_string(text).expect("text") => Id, range => super::view::NSRange, range => super::view::NSRange);
        }
    }

    pub fn request_attention(&self, requested: bool) {
        let Some(kind) = attention_request_kind(requested) else { return };
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread; class/app lookups are checked before use.
        unsafe {
            if let Some(app) = shared_application() {
                msg_send!(app, c"requestUserAttention:", kind => usize);
            }
        }
    }

    pub fn drag_window(&self) -> Result<(), Unsupported> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread; class/app lookups are checked before use.
        unsafe {
            if let Some(app) = shared_application() {
                let event = msg_send!(app, c"currentEvent"; -> Id);
                if !event.is_null() {
                    msg_send!(self.inner.ns_window, c"performWindowDragWithEvent:", event => Id);
                    return Ok(());
                }
            }
        }
        Err(Unsupported)
    }

    pub fn drag_resize_window(&self, _direction: ResizeDirection) -> Result<(), Unsupported> {
        Err(Unsupported)
    }

    pub fn current_monitor(&self) -> Option<Monitor> {
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread; class/app lookups are checked before use.
        unsafe {
            let screen = send_id(self.inner.ns_window, c"screen")?;
            let frame = msg_send!(screen, c"frame"; -> NSRect);
            let scale = self.scale_factor();
            Some(Monitor {
                position: PhysicalPosition::new((frame.x * scale) as i32, (frame.y * scale) as i32),
                size: PhysicalSize::new((frame.w * scale) as u32, (frame.h * scale) as u32),
                refresh_rate_millihertz: screen_refresh_rate(screen),
            })
        }
    }

    pub fn raw_handle(&self) -> Option<RawHandle> {
        Some(RawHandle::AppKit { ns_view: self.inner.ns_view })
    }
}

/// The highest refresh rate `screen` supports, in millihertz. `None` when the
/// screen does not answer the selector.
///
/// # Safety
/// `screen` is a live Objective-C object.
unsafe fn screen_refresh_rate(screen: Id) -> Option<u32> {
    // SAFETY: the caller passes a live object; the selector is sent only when it answers it.
    unsafe {
        if !responds_to(screen, c"maximumFramesPerSecond") {
            return None;
        }
        millihertz(msg_send!(screen, c"maximumFramesPerSecond"; -> isize))
    }
}

/// `NSScreen.maximumFramesPerSecond` as millihertz; `None` for a rate that is
/// not positive or does not fit.
fn millihertz(frames_per_second: isize) -> Option<u32> {
    u32::try_from(frames_per_second).ok().filter(|&fps| fps > 0)?.checked_mul(1000)
}

/// Top-left corner of `rect` (Cocoa screen coordinates: points, origin at the
/// bottom-left of the primary screen of height `screen_h`) in physical pixels
/// from the top-left of the primary screen.
fn top_left_on_screen(rect: NSRect, screen_h: f64, scale: f64) -> PhysicalPosition<i32> {
    let top = screen_h - (rect.y + rect.h);
    PhysicalPosition::new((rect.x * scale).round() as i32, (top * scale).round() as i32)
}

/// Center `ns_window` on the screen the user is working on: `mainScreen` is the
/// screen of the key window, or the one with the active menu bar when no window
/// is key (app launch, Dock reopen). AppKit's own `center` sits above center.
///
/// # Safety
/// `ns_window` is a live NSWindow and the caller is on the main thread.
unsafe fn center_on_main_screen(ns_window: Id) {
    // SAFETY: main thread per this fn's contract; mainScreen nil is checked.
    unsafe {
        let Some(screen) = class(c"NSScreen").and_then(|cls| send_id(cls, c"mainScreen")) else { return };
        let visible = msg_send!(screen, c"visibleFrame"; -> NSRect);
        let frame = msg_send!(ns_window, c"frame"; -> NSRect);
        let origin = centered_origin(visible, frame.w, frame.h);
        msg_send!(ns_window, c"setFrameOrigin:", origin => NSPoint);
    }
}

/// Bottom-left origin (Cocoa coordinates) that centers a `w` x `h` pt window
/// frame in `visible`. A frame larger than `visible` is pinned to its top-left
/// so the title bar and traffic lights stay reachable.
fn centered_origin(visible: NSRect, w: f64, h: f64) -> NSPoint {
    let x = visible.x + ((visible.w - w) / 2.0).round().max(0.0);
    let top = visible.y + visible.h;
    let y = (visible.y + ((visible.h - h) / 2.0).round()).min(top - h);
    NSPoint { x, y }
}

/// `NSRequestUserAttentionType`: critical bounces the Dock icon until the app
/// is activated, informational bounces it once.
const NS_INFORMATIONAL_REQUEST: usize = 10;

/// The request type to send, or `None` when nothing is requested. An
/// informational request ends on its own, so `false` has nothing to cancel.
fn attention_request_kind(requested: bool) -> Option<usize> {
    requested.then_some(NS_INFORMATIONAL_REQUEST)
}

pub fn allocate_window_id() -> WindowId {
    WindowId::from_raw(NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed))
}

/// Buffer pixels to view points; `LittyView` is flipped, so the origin stays top-left.
fn ime_area_in_points(position: PhysicalPosition<f64>, size: PhysicalSize<f64>, scale: f64) -> NSRect {
    NSRect { x: position.x / scale, y: position.y / scale, w: size.width / scale, h: size.height / scale }
}

/// Run by the `native_activation` executable: `NSWindow` needs the main thread.
/// The window is never shown.
#[cfg(test)]
pub(crate) fn assert_the_ime_candidate_rect_follows_the_cursor() {
    use super::view::{NSRange, NS_NOT_FOUND};
    // SAFETY: main thread per the harness; sharedApplication takes no arguments.
    unsafe { shared_application() }.expect("NSApplication");
    let window = NativeWindow::create(&WindowSpec {
        title: "ime",
        decorations: true,
        visible: false,
        transparent: false,
        inner_size: LogicalSize::new(600.0, 400.0),
        position: Some(LogicalPosition::new(120.0, 90.0)),
    })
    .expect("window");
    let scale = window.scale_factor();
    let (ns_window, ns_view) = (window.inner.ns_window, window.inner.ns_view);
    let first_rect = |view: Id, actual: *mut NSRange| {
        // SAFETY: the view is a live LittyView, on the main thread; the signature matches its method, and `actual` is NULL or a range that outlives the call.
        unsafe {
            msg_send!(
                view,
                c"firstRectForCharacterRange:actualRange:",
                NSRange { location: 3, length: 2 } => NSRange,
                actual => *mut NSRange
                ; -> NSRect
            )
        }
    };
    let frame = || {
        // SAFETY: the window is live, on the main thread.
        unsafe { msg_send!(ns_window, c"frame"; -> NSRect) }
    };
    let assert_rect = |when: &str, want: NSRect, got: NSRect| {
        let want = [want.x, want.y, want.w, want.h];
        let got = [got.x, got.y, got.w, got.h];
        assert!(
            want.iter().zip(got).all(|(a, b)| (a - b).abs() < 0.01),
            "IME candidate rect {when} (scale {scale}): want [x, y, w, h] {want:?}, got {got:?}"
        );
    };
    assert_rect("before any area is set", frame(), first_rect(ns_view, std::ptr::null_mut()));

    // A cell in buffer pixels, top-left origin, as `render_active` passes it.
    let check = |when: &str, (x, y, w, h): (f64, f64, f64, f64)| {
        // SAFETY: the window is live, on the main thread; the signature matches AppKit's.
        let content = unsafe { msg_send!(ns_window, c"contentRectForFrameRect:", frame() => NSRect; -> NSRect) };
        // Screen coordinates are in points with a bottom-left origin.
        let want = NSRect { x: content.x + x / scale, y: content.y + content.h - (y + h) / scale, w: w / scale, h: h / scale };
        let mut actual = NSRange { location: NS_NOT_FOUND, length: 0 };
        assert_rect(when, want, first_rect(ns_view, &mut actual));
        assert_eq!((actual.location, actual.length), (3, 2), "actualRange {when}");
        assert_rect(when, want, first_rect(ns_view, std::ptr::null_mut()));
    };
    let set = |(x, y, w, h): (f64, f64, f64, f64)| {
        window.set_ime_cursor_area(PhysicalPosition::new(x, y), PhysicalSize::new(w, h));
    };
    let first = (36.0, 74.0, 18.0, 36.0);
    set(first);
    check("after set_ime_cursor_area", first);
    let second = (90.0, 146.0, 36.0, 36.0);
    set(second);
    check("after the cursor moved", second);
    // SAFETY: the window is live, on the main thread.
    unsafe { msg_send!(ns_window, c"setFrameOrigin:", NSPoint { x: 200.0, y: 150.0 } => NSPoint) };
    check("after the window moved", second);

    // A view in no window has no place on the screen.
    // SAFETY: LittyView is registered (NativeWindow::create); alloc/init gives an owned view, released once after its last use.
    unsafe {
        let detached = msg_send!(msg_send!(class(c"LittyView").expect("LittyView"), c"alloc"; -> Id), c"init"; -> Id);
        assert_rect("without a window", NSRect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, first_rect(detached, std::ptr::null_mut()));
        msg_send!(detached, c"release");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ime_area_is_converted_from_pixels_to_points() {
        for scale in [1.0, 1.5, 2.0] {
            let got = ime_area_in_points(PhysicalPosition::new(36.0, 75.0), PhysicalSize::new(18.0, 36.0), scale);
            assert_eq!(
                (got.x, got.y, got.w, got.h),
                (36.0 / scale, 75.0 / scale, 18.0 / scale, 36.0 / scale),
                "scale {scale}"
            );
        }
    }

    #[test]
    fn concurrent_callers_all_see_the_window_delegate_registered() {
        // A caller that returns before registration finishes would hand out a class
        // objc_getClass cannot find yet.
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    start.wait();
                    ensure_window_delegate_class();
                    assert!(class(c"LittyWindowDelegate").is_some(), "LittyWindowDelegate used before it was registered");
                });
            }
        });
    }

    #[test]
    fn attention_requests_are_informational_not_critical() {
        // NSApplication.h: NSCriticalRequest = 0 (bounces until activated),
        // NSInformationalRequest = 10 (bounces once). Cannot observe the Dock here.
        assert_eq!(attention_request_kind(true), Some(10));
        assert_eq!(attention_request_kind(false), None);
    }

    #[test]
    fn the_window_delegate_reports_occlusion_changes() {
        // Without this callback a covered or minimized window keeps rendering.
        ensure_window_delegate_class();
        // SAFETY: the delegate instance is created above and never freed.
        let handles = unsafe { responds_to(SHARED_DELEGATE, c"windowDidChangeOcclusionState:") };
        assert!(handles, "LittyWindowDelegate ignores windowDidChangeOcclusionState:");
    }

    #[test]
    fn a_window_without_the_visible_bit_is_occluded() {
        assert!(matches!(occlusion_event(0), WindowEvent::Occluded(true)));
        // Bits other than NSWindowOcclusionStateVisible do not count as visible.
        assert!(matches!(occlusion_event(!OCCLUSION_STATE_VISIBLE), WindowEvent::Occluded(true)));
    }

    #[test]
    fn a_window_with_the_visible_bit_is_not_occluded() {
        assert!(matches!(occlusion_event(OCCLUSION_STATE_VISIBLE), WindowEvent::Occluded(false)));
        assert!(matches!(occlusion_event(usize::MAX), WindowEvent::Occluded(false)));
    }

    #[test]
    fn losing_key_releases_held_modifiers() {
        // Cmd+W hides the window before Cmd is released; that release reaches no
        // window of ours, so the app must not keep treating Cmd as held.
        let events: Vec<_> = focus_events(false, Default::default()).collect();
        assert!(
            matches!(events.as_slice(), [WindowEvent::ModifiersChanged(m), WindowEvent::Focused(false)] if *m == crate::platform::input::Mods::default()),
            "{events:?}"
        );
    }

    const OPEN: KeyCandidate = KeyCandidate { closing: false, visible: true, can_become_key: true, on_active_space: true };
    const CLOSING: KeyCandidate = KeyCandidate { closing: true, ..OPEN };

    #[test]
    fn closing_the_key_window_hands_key_to_the_frontmost_remaining_one() {
        // Front to back: the closing window, then two open ones.
        assert_eq!(next_key_window([CLOSING, OPEN, OPEN]), Some(1));
    }

    #[test]
    fn hidden_and_non_key_windows_are_skipped() {
        let hidden = KeyCandidate { visible: false, ..OPEN };
        let panel = KeyCandidate { can_become_key: false, ..OPEN };
        assert_eq!(next_key_window([hidden, panel, OPEN]), Some(2));
    }

    #[test]
    fn windows_on_other_spaces_are_skipped() {
        // Keystrokes must not go to a terminal the user cannot see.
        let elsewhere = KeyCandidate { on_active_space: false, ..OPEN };
        assert_eq!(next_key_window([CLOSING, elsewhere, OPEN]), Some(2));
        assert_eq!(next_key_window([CLOSING, elsewhere]), None);
    }

    #[test]
    fn closing_the_last_window_hands_key_to_none() {
        assert_eq!(next_key_window([CLOSING]), None);
        assert_eq!(next_key_window([]), None);
    }

    const CMD: crate::platform::input::Mods = crate::platform::input::Mods { ctrl: false, alt: false, shift: false, sup: true };

    #[test]
    fn gaining_key_reports_the_modifiers_still_held() {
        // Cmd held through Cmd+N / Cmd+W: the window that becomes key gets no
        // flagsChanged, so without this the next `n` / `w` is typed as text.
        let events: Vec<_> = focus_events(true, CMD).collect();
        assert!(
            matches!(events.as_slice(), [WindowEvent::ModifiersChanged(m), WindowEvent::Focused(true)] if *m == CMD),
            "{events:?}"
        );
    }

    #[test]
    fn losing_key_ignores_the_modifiers_still_held() {
        let events: Vec<_> = focus_events(false, CMD).collect();
        assert!(
            matches!(events.as_slice(), [WindowEvent::ModifiersChanged(m), WindowEvent::Focused(false)] if *m == crate::platform::input::Mods::default()),
            "{events:?}"
        );
    }

    #[test]
    fn frames_per_second_are_reported_as_millihertz() {
        assert_eq!(millihertz(60), Some(60_000));
        assert_eq!(millihertz(120), Some(120_000));
        for unusable in [0, -1, isize::MIN, isize::MAX] {
            assert_eq!(millihertz(unusable), None, "{unusable}");
        }
    }

    #[test]
    fn every_attached_screen_reports_its_refresh_rate() {
        autoreleasepool(|| {
            // SAFETY: NSScreen.screens returns an NSArray of live NSScreens, kept by the pool.
            unsafe {
                // No screen is attached on a headless machine: nothing to check there.
                let screens = msg_send!(class(c"NSScreen").unwrap(), c"screens"; -> Id);
                for_each_in_array(screens, |screen| {
                    let rate = screen_refresh_rate(screen);
                    assert!(rate.is_some_and(|hz| (24_000..=1_000_000).contains(&hz)), "{rate:?}");
                });
            }
        });
    }

    #[test]
    fn an_object_without_the_selector_has_no_refresh_rate() {
        // SAFETY: NSObject (a class object) is live and answers respondsToSelector:.
        assert_eq!(unsafe { screen_refresh_rate(class(c"NSObject").unwrap()) }, None);
    }

    #[test]
    fn positions_are_measured_from_the_top_left_of_the_primary_screen() {
        let frame = NSRect { x: 100.0, y: 323.0, w: 1295.0, h: 778.0 };
        let at = top_left_on_screen(frame, 1117.0, 2.0);
        assert_eq!((at.x, at.y), (200, 32));
    }

    #[test]
    fn a_new_window_is_centered_in_the_visible_frame() {
        // 1512x982 pt screen, 25 pt menu bar on top, 70 pt Dock at the bottom.
        let visible = NSRect { x: 0.0, y: 70.0, w: 1512.0, h: 887.0 };
        let at = centered_origin(visible, 960.0, 628.0);
        assert_eq!((at.x, at.y), (276.0, 200.0));
    }

    #[test]
    fn centering_uses_the_offset_of_a_secondary_screen() {
        // A screen to the left of and below the primary one has negative origins.
        let visible = NSRect { x: -1920.0, y: -300.0, w: 1920.0, h: 1080.0 };
        let at = centered_origin(visible, 960.0, 600.0);
        assert_eq!((at.x, at.y), (-1440.0, -60.0));
    }

    #[test]
    fn a_window_larger_than_the_screen_keeps_its_title_bar_on_screen() {
        let visible = NSRect { x: 0.0, y: 70.0, w: 800.0, h: 500.0 };
        let at = centered_origin(visible, 960.0, 628.0);
        // Left edge and top edge are pinned to the visible frame.
        assert_eq!(at.x, 0.0);
        assert_eq!(at.y + 628.0, 570.0);
    }

    #[test]
    fn centered_origins_are_whole_points() {
        let visible = NSRect { x: 0.0, y: 0.0, w: 1001.0, h: 701.0 };
        let at = centered_origin(visible, 500.0, 300.0);
        assert_eq!((at.x, at.y), (251.0, 201.0));
    }

    #[test]
    fn the_content_area_starts_below_the_title_bar() {
        // Same window as above with a 28 pt title bar: the content rect is 28 pt shorter.
        let frame = NSRect { x: 100.0, y: 323.0, w: 1295.0, h: 778.0 };
        let content = NSRect { h: 750.0, ..frame };
        let outer = top_left_on_screen(frame, 1117.0, 2.0);
        let inner = top_left_on_screen(content, 1117.0, 2.0);
        assert_eq!(inner.x, outer.x);
        assert_eq!(inner.y - outer.y, 56, "28 pt at scale 2");
    }

    #[test]
    fn window_ids_are_allocated_in_increasing_order() {
        let first = allocate_window_id().raw();
        let second = allocate_window_id().raw();
        assert!(first >= 1, "ids start at 1, got {first}");
        assert!(second > first, "{second} follows {first}");
    }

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
}

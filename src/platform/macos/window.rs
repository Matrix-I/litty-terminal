//! Window look and behavior: vibrancy, blur, color space, title-bar zoom.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Once;

use crate::platform::gui::Window;

use crate::platform::{ColorSpace, OptionAsAlt, WindowBorderStyle, WindowLook};

use super::native::events::current_event_is_key_repeat;
use super::objc::*;

pub fn apply_window_config(window: &Window, look: &WindowLook) {
    let Some((ns_view, ns_window)) = ns_window_of(window) else { return };
    // SAFETY: every message below is sent to live AppKit objects with the
    // signature documented by Apple for that selector.
    unsafe {
        apply_color_space(ns_view, ns_window, look.colorspace);

        // Seamless titlebar (Ghostty-style): transparent, no separator line.
        msg_send!(ns_window, c"setTitlebarAppearsTransparent:", true => bool);
        if responds_to(ns_window, c"setTitlebarSeparatorStyle:") {
            // NSTitlebarSeparatorStyleNone = 1
            msg_send!(ns_window, c"setTitlebarSeparatorStyle:", 1 => i64);
        }

        let channel = |shift: u32| ((look.background >> shift) & 0xFF) as f64 / 255.0;
        let (r, g, b) = (channel(24), channel(16), channel(8));
        let a = look.background_opacity as f64;

        // Dark/light appearance so title text and window controls contrast cleanly.
        let luminance = 0.299 * r + 0.587 * g + 0.114 * b;
        let name = if luminance > 0.5 { "NSAppearanceNameAqua" } else { "NSAppearanceNameDarkAqua" };
        if let (Some(cls), Some(name)) = (class(c"NSAppearance"), ns_string(name)) {
            let appearance = msg_send!(cls, c"appearanceNamed:", name => Id; -> Id);
            if !appearance.is_null() {
                msg_send!(ns_window, c"setAppearance:", appearance => Id);
            }
        }

        // Window background exactly matching the terminal background.
        if let Some(cls) = class(c"NSColor") {
            let color = msg_send!(
                cls, c"colorWithSRGBRed:green:blue:alpha:", r => f64, g => f64, b => f64, a => f64; -> Id
            );
            if !color.is_null() {
                msg_send!(ns_window, c"setBackgroundColor:", color => Id);
            }
        }

        msg_send!(ns_window, c"setOpaque:", look.background_opacity >= 1.0 => bool);

        if look.background_blur > 0 && look.background_opacity < 1.0 {
            setup_visual_effect_view(ns_window);
        } else {
            remove_visual_effect_view(ns_window);
        }

        apply_border(ns_window, look);
    }
}

/// Apply `macos-option-as-alt` to the key presses that follow.
pub fn set_option_as_alt(setting: OptionAsAlt) {
    super::native::events::set_option_as_alt(setting);
}

/// Corner radius (points) of the border overlay, matched to the window shape.
const BORDER_CORNER_RADIUS: f64 = 12.0;

/// Border overlay layer per NSWindow (address of the window -> address of the
/// layer), so reloads update it in place instead of stacking layers.
static BORDER_LAYERS: parking_lot::Mutex<Option<std::collections::HashMap<usize, usize>>> =
    parking_lot::Mutex::new(None);

/// Draw (or clear) the window border as an overlay layer on the window's frame
/// view, so it follows the outer window edge (titlebar included) and survives
/// the renderer replacing the content view's layer with its `CAMetalLayer`.
unsafe fn apply_border(ns_window: Id, look: &WindowLook) { unsafe {
    let width = match look.border_style {
        WindowBorderStyle::Visible => look.border_thickness as f64,
        WindowBorderStyle::None => 0.0,
    };
    let key = ns_window as usize;
    let mut layers = BORDER_LAYERS.lock();
    let layers = layers.get_or_insert_with(Default::default);
    if width <= 0.0 {
        if let Some(layer) = layers.remove(&key) {
            remove_border_layer(layer as Id);
        }
        return;
    }
    let Some(frame_view) = send_id(ns_window, c"contentView").and_then(|v| send_id(v, c"superview")) else {
        return;
    };
    msg_send!(frame_view, c"setWantsLayer:", true => bool);
    let Some(host) = send_id(frame_view, c"layer") else { return };
    let layer = match layers.get(&key) {
        Some(&l) => l as Id,
        None => {
            let Some(cls) = class(c"CALayer") else { return };
            let l = msg_send!(cls, c"new"; -> Id);
            if l.is_null() {
                return;
            }
            let bounds = msg_send!(host, c"bounds"; -> NSRect);
            msg_send!(l, c"setFrame:", bounds => NSRect);
            // kCALayerWidthSizable | kCALayerHeightSizable
            msg_send!(l, c"setAutoresizingMask:", 18u32 => u32);
            msg_send!(l, c"setZPosition:", 1000.0 => f64);
            msg_send!(l, c"setCornerRadius:", BORDER_CORNER_RADIUS => f64);
            msg_send!(host, c"addSublayer:", l => Id);
            layers.insert(key, l as usize);
            l
        }
    };
    msg_send!(layer, c"setBorderWidth:", width => f64);
    if let Some(cls) = class(c"NSColor") {
        let color = msg_send!(cls, c"grayColor"; -> Id);
        if !color.is_null() {
            let cg = msg_send!(color, c"CGColor"; -> Id);
            msg_send!(layer, c"setBorderColor:", cg => Id);
        }
    }
}}

unsafe fn remove_border_layer(layer: Id) { unsafe {
    msg_send!(layer, c"removeFromSuperlayer");
    msg_send!(layer, c"release");
}}

/// Remove any saved zoom frame associated with `window` when the window closes.
pub fn cleanup_window(window: &Window) {
    let Some((_, ns_window)) = ns_window_of(window) else { return };
    if let Some(map) = SAVED_FRAMES.lock().as_mut() {
        map.remove(&(ns_window as usize));
    }
    if let Some(layer) = BORDER_LAYERS.lock().as_mut().and_then(|m| m.remove(&(ns_window as usize))) {
        // SAFETY: the layer was created by `apply_border` and is owned by this map.
        unsafe { remove_border_layer(layer as Id) };
    }
}

static LITTY_WINDOW_CLASS_REGISTERED: Once = Once::new();

/// `NSWindow`, the superclass `LittyWindow` chains unhandled events to; set
/// once, before the class (and so any instance of it) exists.
static WINDOW_SUPERCLASS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

static SAVED_FRAMES: parking_lot::Mutex<Option<std::collections::HashMap<usize, NSRect>>> =
    parking_lot::Mutex::new(None);

fn default_unzoomed_frame(vis: NSRect) -> NSRect {
    let w = (vis.w * 0.70).round().max(600.0).min(vis.w);
    let h = (vis.h * 0.70).round().max(400.0).min(vis.h);
    let x = vis.x + ((vis.w - w) / 2.0).round();
    let y = vis.y + ((vis.h - h) / 2.0).round();
    NSRect { x, y, w, h }
}

unsafe fn toggle_window_zoom(this: Id) { unsafe {
    let screen = send_id(this, c"screen").or_else(|| {
        let sc_cls = class(c"NSScreen")?;
        send_id(sc_cls, c"mainScreen")
    });
    let Some(screen) = screen else { return };

    let visible_frame = msg_send!(screen, c"visibleFrame"; -> NSRect);
    let curr_frame = msg_send!(this, c"frame"; -> NSRect);

    let is_at_visible = (curr_frame.x - visible_frame.x).abs() < 5.0
        && (curr_frame.y - visible_frame.y).abs() < 5.0
        && (curr_frame.w - visible_frame.w).abs() < 5.0
        && (curr_frame.h - visible_frame.h).abs() < 5.0;
    let is_appkit_zoomed = msg_send!(this, c"isZoomed"; -> bool);
    let is_zoomed = is_at_visible || is_appkit_zoomed;

    let mut lock = SAVED_FRAMES.lock();
    let map = lock.get_or_insert_with(std::collections::HashMap::new);
    let key = this as usize;

    if is_zoomed {
        let target = if let Some(saved) = map.remove(&key) {
            let is_saved_zoomed =
                (saved.w - visible_frame.w).abs() < 5.0 && (saved.h - visible_frame.h).abs() < 5.0;
            if saved.w > 100.0 && saved.h > 100.0 && !is_saved_zoomed {
                saved
            } else {
                default_unzoomed_frame(visible_frame)
            }
        } else {
            default_unzoomed_frame(visible_frame)
        };
        msg_send!(this, c"setFrame:display:animate:", target => NSRect, true => bool, true => bool);
    } else {
        map.insert(key, curr_frame);
        msg_send!(this, c"setFrame:display:animate:", visible_frame => NSRect, true => bool, true => bool);
    }
}}

unsafe fn is_in_window_header(this: Id, event: Id) -> bool { unsafe {
    let loc = msg_send!(event, c"locationInWindow"; -> NSPoint);
    let frame = msg_send!(this, c"frame"; -> NSRect);

    // Don't intercept when in native full screen mode (NSWindowStyleMaskFullScreen = 1 << 14)
    let style_mask = msg_send!(this, c"styleMask"; -> u64);
    if (style_mask & (1 << 14)) != 0 {
        return false;
    }

    // Left traffic-light buttons (close, minimize, zoom) are within x < 75.0
    if loc.x < 75.0 || loc.x > frame.w {
        return false;
    }

    let content_rect = msg_send!(this, c"contentRectForFrameRect:", frame => NSRect; -> NSRect);
    let header_bottom = if frame.h > content_rect.h {
        content_rect.h - 2.0
    } else {
        frame.h - 38.0
    };

    loc.y >= header_bottom && loc.y <= frame.h + 10.0
}}

extern "C" fn custom_zoom(this: Id, _cmd: Id, _sender: Id) {
    unsafe {
        toggle_window_zoom(this);
    }
}

extern "C" fn custom_send_event(this: Id, cmd: Id, event: Id) {
    if !event.is_null() {
        let is_header_double_click = unsafe {
            // NSEventTypeLeftMouseDown = 1
            let ev_type = msg_send!(event, c"type"; -> usize);
            if ev_type == 1 {
                let click_count = msg_send!(event, c"clickCount"; -> isize);
                if click_count == 2 {
                    let modifiers = msg_send!(event, c"modifierFlags"; -> usize);
                    // Ignore if Command (1 << 20) or Control (1 << 18) is held
                    if (modifiers & ((1 << 20) | (1 << 18))) == 0 {
                        is_in_window_header(this, event)
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        };

        if is_header_double_click {
            unsafe {
                toggle_window_zoom(this);
            }
            return;
        }
    }

    let superclass = WINDOW_SUPERCLASS.load(Ordering::Acquire);
    // SAFETY: only `LittyWindow` instances run this method, and they exist only
    // after `register_litty_window_class` stored NSWindow here; the runtime
    // returns NSWindow's current `sendEvent:` (`v@:@`, matching `f`), which we
    // call like `[super sendEvent:event]`.
    unsafe {
        let f: extern "C" fn(Id, Id, Id) = std::mem::transmute(class_getMethodImplementation(superclass, cmd));
        f(this, cmd, event);
    }
}

/// A held Ctrl+Cmd+F (or Globe+F) reaches the window from the menu once per key
/// repeat, which would flip full screen until the key is released. Litty's own
/// `set_fullscreen` passes no sender and is never dropped.
extern "C" fn custom_toggle_full_screen(this: Id, cmd: Id, sender: Id) {
    // SAFETY: AppKit and `set_fullscreen` send this on the main thread.
    if !sender.is_null() && unsafe { current_event_is_key_repeat() } {
        return;
    }
    let superclass = WINDOW_SUPERCLASS.load(Ordering::Acquire);
    // SAFETY: only `LittyWindow` instances run this method, after
    // `register_litty_window_class` stored NSWindow here, whose
    // `toggleFullScreen:` is `v@:@`, matching `f`.
    unsafe {
        let f: extern "C" fn(Id, Id, Id) = std::mem::transmute(class_getMethodImplementation(superclass, cmd));
        f(this, cmd, sender);
    }
}

/// Register `LittyWindow`, the `NSWindow` subclass every Litty window is
/// created from: its `sendEvent:` turns a header double-click into a zoom and
/// its `zoom:` runs Litty's toggle and its `toggleFullScreen:` ignores key
/// repeats. Overriding in a subclass, not swizzling
/// NSWindow, keeps AppKit's own windows (alerts, open/save panels) untouched.
pub(super) fn ensure_litty_window_class() {
    LITTY_WINDOW_CLASS_REGISTERED.call_once(register_litty_window_class);
}

/// Only called through `LITTY_WINDOW_CLASS_REGISTERED`, which runs it once.
fn register_litty_window_class() {
    // SAFETY: the Once runs this fn once and blocks other callers until it
    // returns, so LittyWindow is allocated and registered once and nobody
    // instantiates it before `objc_registerClassPair`; WINDOW_SUPERCLASS is
    // stored before the class exists. `cls` is checked non-null; the methods'
    // `v@:@` encoding matches their `extern "C" fn(Id, Id, Id)` signature.
    unsafe {
        let superclass = class(c"NSWindow").expect("NSWindow class exists");
        WINDOW_SUPERCLASS.store(superclass, Ordering::Release);
        let cls = objc_allocateClassPair(superclass, c"LittyWindow".as_ptr(), 0);
        assert!(!cls.is_null(), "failed to allocate LittyWindow class");
        let methods: [(&std::ffi::CStr, *const ()); 3] = [
            (c"sendEvent:", custom_send_event as *const ()),
            (c"zoom:", custom_zoom as *const ()),
            (c"toggleFullScreen:", custom_toggle_full_screen as *const ()),
        ];
        for (name, imp) in methods {
            // A fresh subclass has no methods of its own, so adding cannot fail.
            assert!(class_addMethod(cls, sel(name), imp, c"v@:@".as_ptr()), "LittyWindow already has {name:?}");
        }
        objc_registerClassPair(cls);
    }
}

/// Set the window and CAMetalLayer color space so Metal outputs sRGB or Display P3.
unsafe fn apply_color_space(ns_view: Id, ns_window: Id, space: ColorSpace) { unsafe {
    let Some(cls) = class(c"NSColorSpace") else { return };
    let ctor = match space {
        ColorSpace::DisplayP3 => c"displayP3ColorSpace",
        ColorSpace::Srgb => c"sRGBColorSpace",
    };
    let Some(cs) = send_id(cls, ctor) else { return };
    msg_send!(ns_window, c"setColorSpace:", cs => Id);

    let Some(cg_cs) = send_id(cs, c"CGColorSpace") else { return };
    if let Some(layer) = send_id(ns_view, c"layer") {
        apply_layer_colorspace(layer, cg_cs);
    }
    if let Some(content_view) = send_id(ns_window, c"contentView").filter(|&v| v != ns_view)
        && let Some(layer) = send_id(content_view, c"layer") {
            apply_layer_colorspace(layer, cg_cs);
        }
    if let Some(subviews) = send_id(ns_view, c"subviews") {
        for_each_in_array(subviews, |sv| {
            if let Some(layer) = send_id(sv, c"layer") {
                apply_layer_colorspace(layer, cg_cs);
            }
        });
    }
}}

unsafe fn apply_layer_colorspace(layer: Id, cg_cs: Id) { unsafe {
    for setter in [c"setColorspace:", c"setColorSpace:"] {
        if responds_to(layer, setter) {
            msg_send!(layer, setter, cg_cs => Id);
        }
    }
    if let Some(sublayers) = send_id(layer, c"sublayers") {
        for_each_in_array(sublayers, |sub| apply_layer_colorspace(sub, cg_cs));
    }
}}

/// Background blur: an NSVisualEffectView behind the window content.
unsafe fn setup_visual_effect_view(ns_window: Id) { unsafe {
    let Some(content_view) = send_id(ns_window, c"contentView") else { return };
    // Avoid duplicate effect views if config is re-applied to the same window
    if let Some(effect_cls) = class(c"NSVisualEffectView") {
        let mut already_has_blur = false;
        if let Some(subviews) = send_id(content_view, c"subviews") {
            for_each_in_array(subviews, |subview| {
                if msg_send!(subview, c"isKindOfClass:", effect_cls => Id; -> bool) {
                    already_has_blur = true;
                }
            });
        }
        if already_has_blur {
            return;
        }
    }
    let Some(alloc) = class(c"NSVisualEffectView").and_then(|cls| send_id(cls, c"alloc")) else { return };

    let bounds = msg_send!(content_view, c"bounds"; -> NSRect);
    let effect_view = msg_send!(alloc, c"initWithFrame:", bounds => NSRect; -> Id);
    if effect_view.is_null() {
        return;
    }
    // NSViewWidthSizable (2) | NSViewHeightSizable (16)
    msg_send!(effect_view, c"setAutoresizingMask:", 18 => u64);
    // NSVisualEffectMaterialUnderWindowBackground
    msg_send!(effect_view, c"setMaterial:", 11 => i64);
    // NSVisualEffectBlendingModeBehindWindow
    msg_send!(effect_view, c"setBlendingMode:", 0 => i64);
    // NSVisualEffectStateActive
    msg_send!(effect_view, c"setState:", 1 => i64);
    // [contentView addSubview:effect_view positioned:NSWindowBelow relativeTo:nil]
    msg_send!(
        content_view, c"addSubview:positioned:relativeTo:",
        effect_view => Id, -1 => i64, std::ptr::null_mut() => Id
    );
    msg_send!(effect_view, c"release");
}}

/// Remove any attached NSVisualEffectView when blur is disabled or opacity is 1.0.
unsafe fn remove_visual_effect_view(ns_window: Id) { unsafe {
    let Some(content_view) = send_id(ns_window, c"contentView") else { return };
    let Some(effect_cls) = class(c"NSVisualEffectView") else { return };
    let mut to_remove: Vec<Id> = Vec::new();
    if let Some(subviews) = send_id(content_view, c"subviews") {
        for_each_in_array(subviews, |subview| {
            if msg_send!(subview, c"isKindOfClass:", effect_cls => Id; -> bool) {
                to_remove.push(subview);
            }
        });
    }
    for view in to_remove {
        msg_send!(view, c"removeFromSuperview");
    }
}}

/// Show the shell's working directory as the window's proxy icon.
pub fn set_window_represented_filename(window: &Window, path: &str) {
    let Some((_, ns_window)) = ns_window_of(window) else { return };
    // SAFETY: NSWindow.setRepresentedFilename: takes an NSString.
    unsafe {
        if let Some(path) = ns_string(path) {
            msg_send!(ns_window, c"setRepresentedFilename:", path => Id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The implementation `cls` instances run for `selector`.
    fn imp(cls: Id, selector: &std::ffi::CStr) -> *const () {
        // SAFETY: `cls` is a registered class and `sel` returns a registered
        // selector; the lookup only reads the runtime's method tables.
        unsafe { class_getMethodImplementation(cls, sel(selector)) }
    }

    #[test]
    fn header_zoom_hooks_stay_off_appkit_window_classes() {
        let ns_window = class(c"NSWindow").expect("NSWindow class exists");
        let ns_panel = class(c"NSPanel").expect("NSPanel class exists");
        let hooked = [(ns_window, c"sendEvent:"), (ns_window, c"zoom:"), (ns_panel, c"sendEvent:"), (ns_panel, c"zoom:"),
            (ns_window, c"toggleFullScreen:")];
        let before = hooked.map(|(cls, s)| imp(cls, s));

        ensure_litty_window_class();

        assert_eq!(hooked.map(|(cls, s)| imp(cls, s)), before, "AppKit's own window methods were replaced");
        // Order-independent: holds even if an earlier test registered the class
        // before `before` was taken.
        for (cls, s) in hooked {
            let current = imp(cls, s);
            assert_ne!(current, custom_send_event as *const (), "{s:?} on an AppKit class runs custom_send_event");
            assert_ne!(current, custom_zoom as *const (), "{s:?} on an AppKit class runs custom_zoom");
            assert_ne!(current, custom_toggle_full_screen as *const (), "{s:?} on an AppKit class");
        }
        let litty = class(c"LittyWindow").expect("LittyWindow is registered");
        assert_eq!(imp(litty, c"sendEvent:"), custom_send_event as *const ());
        assert_eq!(imp(litty, c"zoom:"), custom_zoom as *const ());
        assert_eq!(imp(litty, c"toggleFullScreen:"), custom_toggle_full_screen as *const ());
    }

    #[test]
    fn test_default_unzoomed_frame() {
        let vis = NSRect { x: 0.0, y: 25.0, w: 1512.0, h: 957.0 };
        let unzoomed = default_unzoomed_frame(vis);
        assert!(unzoomed.w >= 600.0 && unzoomed.w <= vis.w);
        assert!(unzoomed.h >= 400.0 && unzoomed.h <= vis.h);
        assert!(unzoomed.x >= vis.x);
        assert!(unzoomed.y >= vis.y);
    }

    #[test]
    fn test_saved_frames_cycle() {
        let mut lock = SAVED_FRAMES.lock();
        let map = lock.get_or_insert_with(std::collections::HashMap::new);
        let test_id = 0x12345usize;
        let original_frame = NSRect { x: 100.0, y: 100.0, w: 900.0, h: 600.0 };

        // Save frame on zoom
        map.insert(test_id, original_frame);
        assert_eq!(map.len(), 1);

        // Pop frame on unzoom
        let restored = map.remove(&test_id).unwrap();
        assert_eq!(restored.x, 100.0);
        assert_eq!(restored.y, 100.0);
        assert_eq!(restored.w, 900.0);
        assert_eq!(restored.h, 600.0);
        assert!(map.get(&test_id).is_none());
    }
}

//! Native X11 window backend via dynamically loaded `libX11.so.6`.

use std::ffi::{c_char, c_int, c_long, c_ulong, c_void, CStr, CString};
use std::sync::Arc;

use crate::platform::gui::{CursorIcon, Ime, LogicalSize, PhysicalPosition, PhysicalSize, RawHandle, WindowEvent, WindowSpec};
use super::sym;
use super::xim::{with_xlib_locale, XimContext};
use super::events::{wm_state_event, wm_state_hidden, OcclusionTracker, WmStateAtoms, convert_linux_key, keysym_char, types_ascii_punctuation, mods_after_key, mods_from_state, x11_button_event, HeldKeys};
use crate::platform::input::{Key, KeyInput, KeyLocation, Mods, NamedKey};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Once, OnceLock};

/// Xlib's `XTextProperty`: a property value with its type and format.
#[repr(C)]
pub struct XTextProperty {
    pub value: *mut u8,
    pub encoding: c_ulong,
    pub format: c_int,
    pub nitems: c_ulong,
}

#[repr(C)]
pub struct XEvent {
    pub type_: c_int,
    pub pad: [c_long; 24],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XKeyEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub root: c_ulong,
    pub subwindow: c_ulong,
    pub time: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub x_root: c_int,
    pub y_root: c_int,
    pub state: c_int,
    pub keycode: c_int,
    pub same_screen: c_int,
}

#[repr(C)]
pub struct XButtonEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub root: c_ulong,
    pub subwindow: c_ulong,
    pub time: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub x_root: c_int,
    pub y_root: c_int,
    pub state: c_int,
    pub button: c_int,
    pub same_screen: c_int,
}

#[repr(C)]
pub struct XMotionEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub root: c_ulong,
    pub subwindow: c_ulong,
    pub time: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub x_root: c_int,
    pub y_root: c_int,
    pub state: c_int,
    pub is_hint: c_char,
    pub same_screen: c_int,
}

#[repr(C)]
pub struct XKeymapEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub key_vector: [u8; 32],
}

#[repr(C)]
pub struct XConfigureEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub event: c_ulong,
    pub window: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
    pub border_width: c_int,
    pub above: c_ulong,
    pub override_redirect: c_int,
}

#[repr(C)]
pub struct XClientMessageEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub message_type: c_ulong,
    pub format: c_int,
    pub data: [c_long; 5],
}

#[repr(C)]
pub struct XVisibilityEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub state: c_int,
}

#[repr(C)]
pub struct XPropertyEvent {
    pub type_: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub atom: c_ulong,
    pub time: c_ulong,
    pub state: c_int,
}

#[repr(C)]
pub struct XErrorEvent {
    pub type_: c_int,
    pub display: *mut c_void,
    pub resourceid: c_ulong,
    pub serial: c_ulong,
    pub error_code: u8,
    pub request_code: u8,
    pub minor_code: u8,
}

/// `PropModeReplace` for `XChangeProperty`.
const PROP_MODE_REPLACE: c_int = 0;
/// Predefined `CARDINAL` atom.
const XA_CARDINAL: c_ulong = 6;
/// Predefined atom for the screen-zero resource database.
const XA_RESOURCE_MANAGER: c_ulong = 23;
/// Predefined `STRING` atom.
const XA_STRING: c_ulong = 31;
/// Predefined atom `WM_NAME`.
const XA_WM_NAME: c_ulong = 39;
/// `XStdICCTextStyle`: `STRING` when Latin-1 holds the text, else
/// `COMPOUND_TEXT`.
const X_STD_ICC_TEXT_STYLE: c_int = 3;
/// Predefined `WM_NORMAL_HINTS` atom and its `WM_SIZE_HINTS` type.
const XA_WM_NORMAL_HINTS: c_ulong = 40;
const XA_WM_SIZE_HINTS: c_ulong = 41;
/// `USPosition`: the position in `WM_NORMAL_HINTS` was chosen by the user
/// (here: by the app), so window managers keep it instead of placing the
/// window themselves.
const US_POSITION: c_long = 1;
/// Predefined `WM_CLASS` atom.
const XA_WM_CLASS: c_ulong = 67;
/// `WM_CLASS` value (instance and class, each NUL-terminated). Must match
/// `StartupWMClass` and `Icon` in `litty.desktop`, or the desktop cannot
/// tie the window to the launcher and shows a generic icon.
const WM_CLASS: &[u8] = b"litty\0litty\0";
/// Predefined `ATOM` atom (property type of `_NET_WM_STATE`).
const XA_ATOM: c_ulong = 4;
/// `_NET_WM_STATE` holds a handful of atoms; more than this is not a real WM.
const WM_STATE_MAX_ATOMS: c_long = 64;

// X core cursor font shapes (`<X11/cursorfont.h>`). Xlib draws them from the
// desktop's cursor theme when libXcursor is installed.
const XC_NUM_GLYPHS: u32 = 154;
const XC_X_CURSOR: u32 = 0;
const XC_BOTTOM_LEFT_CORNER: u32 = 12;
const XC_BOTTOM_RIGHT_CORNER: u32 = 14;
const XC_BOTTOM_SIDE: u32 = 16;
const XC_CROSSHAIR: u32 = 34;
const XC_FLEUR: u32 = 52;
const XC_HAND1: u32 = 58;
const XC_HAND2: u32 = 60;
const XC_LEFT_PTR: u32 = 68;
const XC_LEFT_SIDE: u32 = 70;
const XC_PLUS: u32 = 90;
const XC_QUESTION_ARROW: u32 = 92;
const XC_RIGHT_SIDE: u32 = 96;
const XC_SB_H_DOUBLE_ARROW: u32 = 108;
const XC_SB_V_DOUBLE_ARROW: u32 = 116;
const XC_TOP_LEFT_CORNER: u32 = 134;
const XC_TOP_RIGHT_CORNER: u32 = 136;
const XC_TOP_SIDE: u32 = 138;
const XC_WATCH: u32 = 150;
const XC_XTERM: u32 = 152;
/// Shapes are even numbers below `XC_NUM_GLYPHS`, one cache slot each.
const CURSOR_SLOTS: usize = (XC_NUM_GLYPHS / 2) as usize;
/// `NorthWestGravity`: on resize the X server keeps the window's pixels
/// anchored top-left instead of discarding them (`ForgetGravity`, the
/// default), so the old frame stays up until the new one is presented.
const NORTH_WEST_GRAVITY: c_int = 1;
/// `CWBitGravity` value mask bit for `XChangeWindowAttributes`.
const CW_BIT_GRAVITY: c_ulong = 1 << 4;
/// `CWBackPixel`, `CWBorderPixel` and `CWColormap` value mask bits: a
/// window whose visual differs from its parent's must set all three, or
/// `XCreateWindow` fails with `BadMatch`.
const CW_BACK_PIXEL: c_ulong = 1 << 1;
const CW_BORDER_PIXEL: c_ulong = 1 << 3;
const CW_COLORMAP: c_ulong = 1 << 13;
/// Depth of the ARGB visual a compositor blends by its alpha channel.
const ARGB_DEPTH: c_int = 32;
/// Xlib `TrueColor` visual class, `InputOutput` window class, `AllocNone`.
const TRUE_COLOR: c_int = 4;
const INPUT_OUTPUT: std::ffi::c_uint = 1;
const ALLOC_NONE: c_int = 0;

/// Xlib `XVisualInfo`, filled by `XMatchVisualInfo`.
#[repr(C)]
pub struct XVisualInfo {
    visual: *mut c_void,
    visualid: c_ulong,
    screen: c_int,
    depth: c_int,
    class: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    colormap_size: c_int,
    bits_per_rgb: c_int,
}

/// Events every window selects: KeyPress (1), KeyRelease (2), ButtonPress
/// (4), ButtonRelease (8), PointerMotion (64), Exposure (32768),
/// VisibilityChange (65536, whether another window covers this one),
/// StructureNotify (131072, which includes map and unmap), KeymapState
/// (16384, the keys held at `FocusIn`), FocusChange (2097152) and
/// PropertyChange (4194304) for the WM's `_NET_WM_STATE`.
const PROPERTY_CHANGE_MASK: c_long = 1 << 22;
const BASE_EVENT_MASK: c_long = 1 | 2 | 4 | 8 | 64 | 16384 | 32768 | 65536 | 131072 | 2097152 | PROPERTY_CHANGE_MASK;

/// Pseudo shape for the invisible cursor (outside the cursor font).
const BLANK_CURSOR: u32 = XC_NUM_GLYPHS;

/// Xlib `XColor`, only passed to `XCreatePixmapCursor`.
#[repr(C)]
#[derive(Default)]
pub struct XColor {
    pixel: c_ulong,
    red: u16,
    green: u16,
    blue: u16,
    flags: c_char,
    pad: c_char,
}

/// Xlib `XSetWindowAttributes`; only the fields named by the value mask are read.
#[repr(C)]
#[derive(Default)]
pub struct XSetWindowAttributes {
    background_pixmap: c_ulong,
    background_pixel: c_ulong,
    border_pixmap: c_ulong,
    border_pixel: c_ulong,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    event_mask: c_long,
    do_not_propagate_mask: c_long,
    override_redirect: c_int,
    colormap: c_ulong,
    cursor: c_ulong,
}

/// Cursors this window created; 0 = not yet created.
pub struct CursorCache {
    font: [c_ulong; CURSOR_SLOTS],
    blank: c_ulong,
}

/// Core cursor font shape for a CSS cursor name; the core font has no
/// diagonal double arrows, so those use the matching corner.
fn font_cursor_shape(icon: CursorIcon) -> u32 {
    use CursorIcon::*;
    match icon {
        Default | ContextMenu | Alias | Copy | ZoomIn | ZoomOut => XC_LEFT_PTR,
        Help => XC_QUESTION_ARROW,
        Pointer => XC_HAND2,
        Progress | Wait => XC_WATCH,
        Cell => XC_PLUS,
        Crosshair => XC_CROSSHAIR,
        Text | VerticalText => XC_XTERM,
        Move | AllScroll | Grabbing => XC_FLEUR,
        Grab => XC_HAND1,
        NoDrop | NotAllowed => XC_X_CURSOR,
        EResize => XC_RIGHT_SIDE,
        WResize => XC_LEFT_SIDE,
        NResize => XC_TOP_SIDE,
        SResize => XC_BOTTOM_SIDE,
        NeResize => XC_TOP_RIGHT_CORNER,
        NwResize | NwseResize => XC_TOP_LEFT_CORNER,
        SeResize => XC_BOTTOM_RIGHT_CORNER,
        SwResize | NeswResize => XC_BOTTOM_LEFT_CORNER,
        EwResize | ColResize => XC_SB_H_DOUBLE_ARROW,
        NsResize | RowResize => XC_SB_V_DOUBLE_ARROW,
    }
}

type XErrorHandler = unsafe extern "C" fn(*mut c_void, *mut XErrorEvent) -> c_int;
type XIOErrorHandler = unsafe extern "C" fn(*mut c_void) -> c_int;

/// Xlib's default handler calls `exit()` on any protocol error (e.g. a
/// `BadWindow` racing teardown); log it and keep running instead.
unsafe extern "C" fn log_x_error(_display: *mut c_void, event: *mut XErrorEvent) -> c_int {
    // SAFETY: Xlib passes a valid event for the duration of the call.
    let e = unsafe { &*event };
    eprintln!(
        "litty: X11 error {} (request {}.{}, resource {:#x})",
        e.error_code, e.request_code, e.minor_code, e.resourceid
    );
    0
}

/// The server connection is gone; Xlib exits once this returns, so leave a
/// reason in the log rather than a silent exit.
unsafe extern "C" fn log_x_io_error(_display: *mut c_void) -> c_int {
    eprintln!("litty: lost the connection to the X server");
    0
}

/// `xkb_keysym_to_utf8` from libxkbcommon, when installed: maps every
/// legacy keysym (Cyrillic, Greek, Latin-2, ...) to text.
fn xkb_keysym_to_utf8() -> Option<unsafe extern "C" fn(u32, *mut c_char, usize) -> c_int> {
    static SYM: OnceLock<Option<unsafe extern "C" fn(u32, *mut c_char, usize) -> c_int>> = OnceLock::new();
    *SYM.get_or_init(|| unsafe {
        let handle = libc::dlopen(c"libxkbcommon.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if handle.is_null() {
            return None;
        }
        let p = libc::dlsym(handle, c"xkb_keysym_to_utf8".as_ptr());
        (!p.is_null()).then(|| std::mem::transmute_copy(&p))
    })
}

/// Ctrl, Alt and Super select no level in standard layouts; leaving them out
/// of the lookup keeps the printable character the keymap matches against.
const CTRL_ALT_SUPER: u32 = 4 | 8 | 64;
const CTRL_SUPER: u32 = 4 | 64;
/// The C key (evdev code 46), whose character tells the script of a layout.
const X11_KEYCODE_C: c_int = 46 + 8;

/// The key event for an X11 key press or release. `lookup(state)` is
/// `XLookupString` under `state`: the keysym and the text it types.
fn x11_key_input(evdev: u32, state: u32, pressed: bool, repeat: bool, lookup: impl Fn(u32) -> (u32, Option<String>)) -> KeyInput {
    let mut key_input = convert_linux_key(evdev, state, pressed, repeat);
    let (sym, text) = lookup(state & !CTRL_ALT_SUPER);
    // The keysym decides the logical key of a named key, as on Wayland
    // (`Keymap::key`): a remapped key (Caps Lock as Escape) means what it
    // produces. Keypad keys keep `keypad_key`'s Num Lock rules.
    if key_input.location != KeyLocation::Numpad
        && let Some((name, location)) = super::xkb::named_key(sym)
    {
        key_input.logical = Key::Named(name);
        key_input.unshifted = Key::Named(name);
        key_input.text = None;
        key_input.location = location.unwrap_or(key_input.location);
        return key_input;
    }
    // The evdev table names F-keys and modifiers only for Wayland without a
    // keymap; here an unnamed keysym (Right Alt as Compose, an F-key remapped
    // to text) means the key is not one.
    if matches!(
        key_input.logical,
        Key::Named(
            NamedKey::F1 | NamedKey::F2 | NamedKey::F3 | NamedKey::F4 | NamedKey::F5 | NamedKey::F6 | NamedKey::F7
                | NamedKey::F8 | NamedKey::F9 | NamedKey::F10 | NamedKey::F11 | NamedKey::F12
                | NamedKey::Control | NamedKey::Shift | NamedKey::Alt | NamedKey::Super
        )
    ) {
        key_input.logical = Key::Unidentified;
        key_input.unshifted = Key::Unidentified;
        key_input.location = KeyLocation::Standard;
    }
    // Keys outside the evdev table (other layouts' extra keys, remapped
    // keycodes) still produce layout text, Shift and AltGr applied. This keeps
    // a layout's own keypad symbols (KP_Separator).
    if !matches!(key_input.logical, Key::Named(_)) {
        if let Some(c) = text {
            key_input.logical = Key::Character(c.clone());
            key_input.text = Some(c);
        }
        // A keypad key's base key is its Num Lock one, not the navigation
        // key `state` 0 would give.
        if key_input.location != KeyLocation::Numpad
            && let (_, Some(c)) = lookup(0)
        {
            key_input.unshifted = Key::Character(c);
        }
    }
    key_input
}

/// Text a keysym produces, or `None` for function keys and control codes.
fn keysym_text(keysym: c_ulong) -> Option<String> {
    let keysym = u32::try_from(keysym).ok()?;
    let text = match xkb_keysym_to_utf8() {
        Some(to_utf8) => {
            let mut buf = [0u8; 8];
            // Returns bytes written including the NUL, 0 when there is no text.
            let n = unsafe { to_utf8(keysym, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 1 {
                return None;
            }
            std::str::from_utf8(&buf[..n as usize - 1]).ok()?.to_owned()
        }
        None => keysym_char(keysym)?.to_string(),
    };
    Some(text).filter(|t| t.chars().all(|c| !c.is_control()))
}

#[allow(non_snake_case)]
pub struct X11Lib {
    _handle: *mut c_void,
    pub XOpenDisplay: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub XCloseDisplay: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XDefaultScreen: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XRootWindow: unsafe extern "C" fn(*mut c_void, c_int) -> c_ulong,
    pub XCreateSimpleWindow: unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_int, c_int, c_ulong, c_ulong) -> c_ulong,
    pub XDestroyWindow: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XMapWindow: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XMapRaised: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XWithdrawWindow: unsafe extern "C" fn(*mut c_void, c_ulong, c_int) -> c_int,
    pub XMoveWindow: unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int) -> c_int,
    pub XMoveResizeWindow: unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, u32, u32) -> c_int,
    pub XRaiseWindow: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XSetErrorHandler: unsafe extern "C" fn(Option<XErrorHandler>) -> Option<XErrorHandler>,
    pub XSetIOErrorHandler: unsafe extern "C" fn(Option<XIOErrorHandler>) -> Option<XIOErrorHandler>,
    pub XkbSetDetectableAutoRepeat: unsafe extern "C" fn(*mut c_void, c_int, *mut c_int) -> c_int,
    pub XSelectInput: unsafe extern "C" fn(*mut c_void, c_ulong, c_long) -> c_int,
    pub XFlush: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XConnectionNumber: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XPending: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XNextEvent: unsafe extern "C" fn(*mut c_void, *mut XEvent) -> c_int,
    pub Xutf8TextListToTextProperty: unsafe extern "C" fn(*mut c_void, *mut *mut c_char, c_int, c_int, *mut XTextProperty) -> c_int,
    pub XSetWMName: unsafe extern "C" fn(*mut c_void, c_ulong, *mut XTextProperty),
    pub XInternAtom: unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong,
    pub XSetWMProtocols: unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_ulong, c_int) -> c_int,
    pub XChangeProperty: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int,
    pub XSendEvent: unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_long, *mut XEvent) -> c_int,
    pub XIconifyWindow: unsafe extern "C" fn(*mut c_void, c_ulong, c_int) -> c_int,
    pub XUngrabPointer: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XResizeWindow: unsafe extern "C" fn(*mut c_void, c_ulong, u32, u32) -> c_int,
    pub XLookupString: unsafe extern "C" fn(*mut XKeyEvent, *mut c_char, c_int, *mut c_ulong, *mut c_void) -> c_int,
    pub XRefreshKeyboardMapping: unsafe extern "C" fn(*mut XEvent) -> c_int,
    #[allow(clippy::type_complexity)]
    pub XGetWindowProperty: unsafe extern "C" fn(
        *mut c_void, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong,
        *mut c_ulong, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut u8,
    ) -> c_int,
    pub XFree: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub XCreateFontCursor: unsafe extern "C" fn(*mut c_void, std::ffi::c_uint) -> c_ulong,
    pub XDefineCursor: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong) -> c_int,
    pub XFreeCursor: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XCreateBitmapFromData: unsafe extern "C" fn(*mut c_void, c_ulong, *const c_char, std::ffi::c_uint, std::ffi::c_uint) -> c_ulong,
    #[allow(clippy::type_complexity)]
    pub XCreatePixmapCursor: unsafe extern "C" fn(
        *mut c_void, c_ulong, c_ulong, *mut XColor, *mut XColor, std::ffi::c_uint, std::ffi::c_uint,
    ) -> c_ulong,
    pub XFreePixmap: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    pub XChangeWindowAttributes: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong, *mut XSetWindowAttributes) -> c_int,
    pub XMatchVisualInfo: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, *mut XVisualInfo) -> c_int,
    pub XCreateColormap: unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_void, c_int) -> c_ulong,
    pub XFreeColormap: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    #[allow(clippy::type_complexity)]
    pub XCreateWindow: unsafe extern "C" fn(
        *mut c_void, c_ulong, c_int, c_int, std::ffi::c_uint, std::ffi::c_uint, std::ffi::c_uint,
        c_int, std::ffi::c_uint, *mut c_void, c_ulong, *mut XSetWindowAttributes,
    ) -> c_ulong,
    #[allow(clippy::type_complexity)]
    pub XTranslateCoordinates: unsafe extern "C" fn(
        *mut c_void, c_ulong, c_ulong, c_int, c_int, *mut c_int, *mut c_int, *mut c_ulong,
    ) -> c_int,
    #[allow(clippy::type_complexity)]
    pub XQueryPointer: unsafe extern "C" fn(
        *mut c_void, c_ulong, *mut c_ulong, *mut c_ulong,
        *mut c_int, *mut c_int, *mut c_int, *mut c_int, *mut std::ffi::c_uint,
    ) -> c_int,
}

unsafe impl Send for X11Lib {}
unsafe impl Sync for X11Lib {}

impl X11Lib {
    pub fn load() -> Option<Self> {
        let names = [c"libX11.so.6", c"libX11.so"];
        let mut handle = std::ptr::null_mut();
        for name in &names {
            handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return None;
        }

        unsafe {
            Some(Self {
                _handle: handle,
                XOpenDisplay: sym(handle, c"XOpenDisplay")?,
                XCloseDisplay: sym(handle, c"XCloseDisplay")?,
                XDefaultScreen: sym(handle, c"XDefaultScreen")?,
                XRootWindow: sym(handle, c"XRootWindow")?,
                XCreateSimpleWindow: sym(handle, c"XCreateSimpleWindow")?,
                XDestroyWindow: sym(handle, c"XDestroyWindow")?,
                XMapWindow: sym(handle, c"XMapWindow")?,
                XMapRaised: sym(handle, c"XMapRaised")?,
                XWithdrawWindow: sym(handle, c"XWithdrawWindow")?,
                XMoveWindow: sym(handle, c"XMoveWindow")?,
                XMoveResizeWindow: sym(handle, c"XMoveResizeWindow")?,
                XRaiseWindow: sym(handle, c"XRaiseWindow")?,
                XSetErrorHandler: sym(handle, c"XSetErrorHandler")?,
                XSetIOErrorHandler: sym(handle, c"XSetIOErrorHandler")?,
                XkbSetDetectableAutoRepeat: sym(handle, c"XkbSetDetectableAutoRepeat")?,
                XSelectInput: sym(handle, c"XSelectInput")?,
                XFlush: sym(handle, c"XFlush")?,
                XConnectionNumber: sym(handle, c"XConnectionNumber")?,
                XPending: sym(handle, c"XPending")?,
                XNextEvent: sym(handle, c"XNextEvent")?,
                Xutf8TextListToTextProperty: sym(handle, c"Xutf8TextListToTextProperty")?,
                XSetWMName: sym(handle, c"XSetWMName")?,
                XInternAtom: sym(handle, c"XInternAtom")?,
                XSetWMProtocols: sym(handle, c"XSetWMProtocols")?,
                XChangeProperty: sym(handle, c"XChangeProperty")?,
                XSendEvent: sym(handle, c"XSendEvent")?,
                XIconifyWindow: sym(handle, c"XIconifyWindow")?,
                XUngrabPointer: sym(handle, c"XUngrabPointer")?,
                XQueryPointer: sym(handle, c"XQueryPointer")?,
                XTranslateCoordinates: sym(handle, c"XTranslateCoordinates")?,
                XResizeWindow: sym(handle, c"XResizeWindow")?,
                XLookupString: sym(handle, c"XLookupString")?,
                XRefreshKeyboardMapping: sym(handle, c"XRefreshKeyboardMapping")?,
                XGetWindowProperty: sym(handle, c"XGetWindowProperty")?,
                XFree: sym(handle, c"XFree")?,
                XCreateFontCursor: sym(handle, c"XCreateFontCursor")?,
                XDefineCursor: sym(handle, c"XDefineCursor")?,
                XFreeCursor: sym(handle, c"XFreeCursor")?,
                XCreateBitmapFromData: sym(handle, c"XCreateBitmapFromData")?,
                XCreatePixmapCursor: sym(handle, c"XCreatePixmapCursor")?,
                XFreePixmap: sym(handle, c"XFreePixmap")?,
                XChangeWindowAttributes: sym(handle, c"XChangeWindowAttributes")?,
                XMatchVisualInfo: sym(handle, c"XMatchVisualInfo")?,
                XCreateColormap: sym(handle, c"XCreateColormap")?,
                XFreeColormap: sym(handle, c"XFreeColormap")?,
                XCreateWindow: sym(handle, c"XCreateWindow")?,
            })
        }
    }
}

pub struct X11WindowInner {
    pub lib: Arc<X11Lib>,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub fd: i32,
    pub wm_delete_window: c_ulong,
    /// `_NET_WM_NAME` and `UTF8_STRING`, interned once: `set_title` runs on
    /// every OSC title change and interning is a server round trip.
    pub net_wm_name: c_ulong,
    pub utf8_string: c_ulong,
    /// `_NET_WM_STATE`, whose changes report WM-driven maximize/fullscreen.
    pub net_wm_state: c_ulong,
    pub wm_state_atoms: WmStateAtoms,
    /// Map, `_NET_WM_STATE_HIDDEN` and visibility events folded into the
    /// app's one `Occluded` flag.
    pub occlusion: parking_lot::Mutex<OcclusionTracker>,
    pub root: c_ulong,
    pub screen: c_int,
    /// Colormap of the ARGB visual, freed with the window; 0 for the default.
    pub colormap: c_ulong,
    resources_root: c_ulong,
    geometry: parking_lot::Mutex<WindowGeometry>,
    /// Where the window was created, in root coordinates: the creation
    /// origin, before any pre-map re-centre by `request_inner_size`.
    /// `NativeWindow::outer_position` asks the server first and falls
    /// back to it only when that query fails.
    pub origin: PhysicalPosition<i32>,
    /// Created hidden and centred by `create` (no position in the spec):
    /// a size request re-centres it until it is first shown.
    recentre_on_resize: AtomicBool,
    /// Last modifiers reported to the app, packed by `pack_mods`.
    pub mods: AtomicU8,
    /// Keys held down, to flag auto-repeat presses.
    pub held: HeldKeys,
    /// Keys that were down as the window got the focus and have sent nothing
    /// since.
    held_at_focus: HeldKeys,
    /// A `FocusIn` whose `KeymapNotify` has not arrived yet.
    keymap_due: AtomicBool,
    pub cursors: parking_lot::Mutex<CursorCache>,
    /// Shape + 1 of the cursor defined on the window (`BLANK_CURSOR` when
    /// hidden), 0 for none.
    pub defined_cursor: AtomicU32,
    /// Shape the app asked for, shown again when the pointer is unhidden.
    pub wanted_cursor: AtomicU32,
    pub cursor_hidden: AtomicBool,
    /// Input method connection; `None` only while the window is dropped.
    pub xim: parking_lot::Mutex<Option<XimContext>>,
}

unsafe impl Send for X11WindowInner {}
unsafe impl Sync for X11WindowInner {}

impl Drop for X11WindowInner {
    fn drop(&mut self) {
        super::app::deregister_display_fd(self.fd);
        // The input context belongs to the window and the display.
        drop(self.xim.get_mut().take());
        unsafe {
            let cache = self.cursors.get_mut();
            for &cursor in cache.font.iter().chain([&cache.blank]).filter(|&&c| c != 0) {
                (self.lib.XFreeCursor)(self.display, cursor);
            }
            (self.lib.XDestroyWindow)(self.display, self.window);
            if self.colormap != 0 {
                (self.lib.XFreeColormap)(self.display, self.colormap);
            }
            close_display(&self.lib, self.display);
        }
    }
}

/// Close `display` under `EXTENSION_DISPLAYS`: its extension hooks unlink
/// it from lists every display shares.
///
/// # Safety
/// `display` must be a live handle from `lib`, not used afterwards.
unsafe fn close_display(lib: &X11Lib, display: *mut c_void) {
    let _displays = super::monitor::EXTENSION_DISPLAYS.lock();
    unsafe { (lib.XCloseDisplay)(display) };
}

/// Publish `title` as `WM_NAME` and as `_NET_WM_NAME`. EWMH window
/// managers read the latter as UTF-8. `WM_NAME` is for the others: ICCCM
/// types it `STRING` (Latin-1) or `COMPOUND_TEXT`, so Xlib converts the
/// title to the first that holds it instead of mislabelling UTF-8 bytes.
///
/// # Safety
/// `display` and `window` must be live handles from `lib`.
unsafe fn store_title(lib: &X11Lib, display: *mut c_void, window: c_ulong, net_wm_name: c_ulong, utf8_string: c_ulong, title: &str) {
    let Ok(c_title) = CString::new(title) else {
        return;
    };
    let Ok(len) = c_int::try_from(title.len()) else {
        return;
    };
    unsafe {
        let mut list = [c_title.as_ptr().cast_mut()];
        let mut prop = XTextProperty { value: std::ptr::null_mut(), encoding: 0, format: 0, nitems: 0 };
        // Converting goes through Xlib's locale layer, process-wide and
        // unlocked (no `XInitThreads`), which input method calls on other
        // windows' threads use too.
        let converted = with_xlib_locale(|| {
            (lib.Xutf8TextListToTextProperty)(display, list.as_mut_ptr(), 1, X_STD_ICC_TEXT_STYLE, &mut prop)
        });
        // A positive result counts characters no encoding holds (shown as
        // a default character); only a negative one means no property.
        if converted >= 0 {
            (lib.XSetWMName)(display, window, &mut prop);
            (lib.XFree)(prop.value.cast());
        } else {
            let latin1 = latin1_lossy(title);
            // At most `len`: one byte per character.
            let latin1_len = c_int::try_from(latin1.len()).unwrap_or(len);
            (lib.XChangeProperty)(display, window, XA_WM_NAME, XA_STRING, 8, PROP_MODE_REPLACE, latin1.as_ptr(), latin1_len);
        }
        (lib.XChangeProperty)(display, window, net_wm_name, utf8_string, 8, PROP_MODE_REPLACE, title.as_ptr(), len);
    }
}

/// Where a new window of `width` x `height` goes: centered on the monitor
/// under the pointer, which is where the user is working (X11 has no
/// "focused monitor"; GTK and mutter use the pointer the same way). Without
/// RandR, the corner the window always opened at.
///
/// # Safety
/// `display` and `root` must be live handles from `lib`.
unsafe fn centered_on_pointer_monitor(lib: &X11Lib, display: *mut c_void, root: c_ulong, width: u32, height: u32) -> PhysicalPosition<i32> {
    const FALLBACK: PhysicalPosition<i32> = PhysicalPosition::new(100, 100);
    let (mut root_ret, mut child) = (0, 0);
    let (mut root_x, mut root_y, mut win_x, mut win_y) = (0, 0, 0, 0);
    let mut mask = 0;
    unsafe {
        let on_screen = (lib.XQueryPointer)(display, root, &mut root_ret, &mut child, &mut root_x, &mut root_y, &mut win_x, &mut win_y, &mut mask);
        if on_screen == 0 {
            return FALLBACK;
        }
        super::monitor::monitor_for_point(display, root, PhysicalPosition::new(root_x, root_y))
            .map_or(FALLBACK, |monitor| super::monitor::centered_origin(&monitor, width, height))
    }
}

/// Mark `(x, y)` as a position the app chose (`WM_NORMAL_HINTS`), so the
/// window manager does not override it with its own placement.
///
/// # Safety
/// `display` and `window` must be live handles from `lib`.
unsafe fn set_position_hint(lib: &X11Lib, display: *mut c_void, window: c_ulong, x: c_int, y: c_int) {
    // XSizeHints is 18 longs: flags, x, y, then the size fields (unused).
    let mut hints = [0 as c_long; 18];
    hints[0] = US_POSITION;
    hints[1] = c_long::from(x);
    hints[2] = c_long::from(y);
    unsafe {
        (lib.XChangeProperty)(display, window, XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, 32, PROP_MODE_REPLACE, hints.as_ptr().cast(), hints.len() as c_int);
    }
}

/// `title` as Latin-1, `?` for characters outside it: the `STRING` that
/// `WM_NAME` falls back to when Xlib has no converter for the locale.
fn latin1_lossy(title: &str) -> Vec<u8> {
    title.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect()
}

/// `_NET_WM_STATE` client message data adding or removing up to two state
/// atoms (0 for none), from a normal application (source 1).
fn wm_state_request(add: bool, first: c_long, second: c_long) -> [c_long; 5] {
    // _NET_WM_STATE_REMOVE = 0, _NET_WM_STATE_ADD = 1
    [c_long::from(add), first, second, 1, 0]
}

/// Bounds for the scale taken from `Xft.dpi` (24..=768 dpi). The property
/// is writable by any client of the same user, and an unbounded scale
/// reaches window creation (CARD16 sizes) and the grid allocation. 8x
/// covers the largest real HiDPI setups (e.g. 8K at 400%).
const MIN_SCALE: f64 = 0.25;
const MAX_SCALE: f64 = 8.0;

/// Scale factor from the `Xft.dpi` X resource (96 dpi = 1.0), as GNOME,
/// KDE and XWayland's native scaling publish it; 1.0 when unset or invalid,
/// clamped to `MIN_SCALE..=MAX_SCALE`.
fn scale_from_resources(resources: &str) -> f64 {
    resources
        .lines()
        .find_map(|line| line.strip_prefix("Xft.dpi:"))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|dpi| dpi.is_finite() && *dpi > 0.0)
        .map_or(1.0, |dpi| (dpi / 96.0).clamp(MIN_SCALE, MAX_SCALE))
}

/// Read the root property directly: XResourceManagerString is a snapshot
/// from when XOpenDisplay connected.
///
/// # Safety
/// `display` is open and `root` is its screen-zero root window.
unsafe fn read_scale(lib: &X11Lib, display: *mut c_void, root: c_ulong) -> f64 {
    const MAX_RESOURCE_WORDS: c_long = 256 * 1024;
    let (mut actual_type, mut format, mut count, mut after) = (0, 0, 0, 0);
    let mut data: *mut u8 = std::ptr::null_mut();
    unsafe {
        let status = (lib.XGetWindowProperty)(
            display, root, XA_RESOURCE_MANAGER, 0, MAX_RESOURCE_WORDS, 0, XA_STRING,
            &mut actual_type, &mut format, &mut count, &mut after, &mut data,
        );
        if data.is_null() {
            return 1.0;
        }
        let scale = if status == 0 && actual_type == XA_STRING && format == 8 && after == 0 {
            let resources = std::slice::from_raw_parts(data, count as usize);
            scale_from_resources(&String::from_utf8_lossy(resources))
        } else {
            1.0
        };
        (lib.XFree)(data.cast());
        scale
    }
}

/// Keep the logical size across DPI changes, including successive changes
/// before the server reports the new physical size back.
struct WindowGeometry {
    logical: LogicalSize<f64>,
    size: PhysicalSize<u32>,
    scale: f64,
}

impl WindowGeometry {
    fn pixels(logical: LogicalSize<f64>, scale: f64) -> PhysicalSize<u32> {
        PhysicalSize::new(
            (logical.width * scale).round().max(1.0) as u32,
            (logical.height * scale).round().max(1.0) as u32,
        )
    }

    fn observe_size(&mut self, size: PhysicalSize<u32>) {
        if size != self.size {
            self.size = size;
            self.logical = size.to_logical(self.scale);
        }
    }

    /// Records a size the app asks for, at least 100 logical px per axis
    /// as `create` and Wayland's request floor it; the physical size to
    /// request from the X server, or `None` when it would not change.
    fn request(&mut self, logical: LogicalSize<f64>) -> Option<PhysicalSize<u32>> {
        let logical = LogicalSize::new(logical.width.max(100.0), logical.height.max(100.0));
        self.logical = logical;
        let size = Self::pixels(logical, self.scale);
        (size != self.size).then(|| {
            self.size = size;
            size
        })
    }
}

/// The screen's 32-bit TrueColor visual, if it has one (any compositing
/// X server, XWayland included). Only a window of this visual carries the
/// alpha the renderer writes for `background-opacity` and rounded corners.
unsafe fn argb_visual(lib: &X11Lib, display: *mut c_void, screen: c_int) -> Option<*mut c_void> {
    let mut info = std::mem::MaybeUninit::<XVisualInfo>::zeroed();
    // SAFETY: `display` is open; `XMatchVisualInfo` fills `info` on success.
    let found = unsafe { (lib.XMatchVisualInfo)(display, screen, ARGB_DEPTH, TRUE_COLOR, info.as_mut_ptr()) };
    if found == 0 {
        return None;
    }
    // SAFETY: filled above; zeroed is a valid `XVisualInfo` either way.
    let visual = unsafe { info.assume_init() }.visual;
    (!visual.is_null()).then_some(visual)
}

/// Create a top-level window of the ARGB `visual` with a colormap of its
/// own, returning (window, colormap); (0, 0) on failure.
unsafe fn create_argb_window(
    lib: &X11Lib, display: *mut c_void, root: c_ulong, visual: *mut c_void,
    (x, y, width, height): (c_int, c_int, c_int, c_int),
) -> (c_ulong, c_ulong) {
    // SAFETY: `display` is open and `visual` belongs to its screen.
    unsafe {
        let colormap = (lib.XCreateColormap)(display, root, visual, ALLOC_NONE);
        // Transparent black until the first frame is presented.
        let mut attrs = XSetWindowAttributes { colormap, ..Default::default() };
        let window = (lib.XCreateWindow)(
            display, root, x, y, width as std::ffi::c_uint, height as std::ffi::c_uint, 0,
            ARGB_DEPTH, INPUT_OUTPUT, visual, CW_BACK_PIXEL | CW_BORDER_PIXEL | CW_COLORMAP, &mut attrs,
        );
        if window == 0 {
            (lib.XFreeColormap)(display, colormap);
            return (0, 0);
        }
        (window, colormap)
    }
}

#[derive(Clone)]
pub struct X11Window(pub Arc<X11WindowInner>);

impl X11Window {
    pub fn create(spec: &WindowSpec) -> Option<Self> {
        let lib = Arc::new(X11Lib::load()?);
        static ERROR_HANDLERS: Once = Once::new();
        ERROR_HANDLERS.call_once(|| unsafe {
            (lib.XSetErrorHandler)(Some(log_x_error));
            (lib.XSetIOErrorHandler)(Some(log_x_io_error));
        });
        unsafe {
            let display = (lib.XOpenDisplay)(std::ptr::null());
            if display.is_null() {
                return None;
            }
            let screen = (lib.XDefaultScreen)(display);
            let root = (lib.XRootWindow)(display, screen);

            // Select before reading so a desktop that sets DPI during
            // startup cannot slip an update between the read and the watch.
            let resources_root = (lib.XRootWindow)(display, 0);
            (lib.XSelectInput)(display, resources_root, PROPERTY_CHANGE_MASK);
            let scale = read_scale(&lib, display, resources_root);

            // The spec is in logical pixels; X11 windows are physical.
            let logical = LogicalSize::new(spec.inner_size.width.max(100.0), spec.inner_size.height.max(100.0));
            let size = WindowGeometry::pixels(logical, scale);
            let (width, height) = (size.width as c_int, size.height as c_int);
            let (x, y) = match spec.position {
                Some(p) => ((p.x * scale).round() as c_int, (p.y * scale).round() as c_int),
                None => {
                    let origin = centered_on_pointer_monitor(&lib, display, root, width as u32, height as u32);
                    (origin.x, origin.y)
                }
            };

            let (window, colormap) = match spec.transparent.then(|| argb_visual(&lib, display, screen)).flatten() {
                Some(visual) => create_argb_window(&lib, display, root, visual, (x, y, width, height)),
                None => ((lib.XCreateSimpleWindow)(display, root, x, y, width, height, 0, 0, 0), 0),
            };
            if window == 0 {
                close_display(&lib, display);
                return None;
            }

            // Plus whatever the input method needs to see.
            let mut xim = XimContext::new(display, window);
            (lib.XSelectInput)(display, window, BASE_EVENT_MASK | xim.filter_events());

            // Keep the last frame while the window is resized; the default
            // `ForgetGravity` blanks it until Vulkan presents the next one.
            let mut attrs = XSetWindowAttributes { bit_gravity: NORTH_WEST_GRAVITY, ..Default::default() };
            (lib.XChangeWindowAttributes)(display, window, CW_BIT_GRAVITY, &mut attrs);

            let net_wm_name = (lib.XInternAtom)(display, c"_NET_WM_NAME".as_ptr(), 0);
            let utf8_string = (lib.XInternAtom)(display, c"UTF8_STRING".as_ptr(), 0);
            store_title(&lib, display, window, net_wm_name, utf8_string, spec.title);

            // Enable graceful close via WM_DELETE_WINDOW
            let wm_delete_window = (lib.XInternAtom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0);
            let mut protocols = [wm_delete_window];
            let atom = |name: &CStr| (lib.XInternAtom)(display, name.as_ptr(), 0);
            let net_wm_state = atom(c"_NET_WM_STATE");
            let wm_state_atoms = WmStateAtoms {
                max_vert: atom(c"_NET_WM_STATE_MAXIMIZED_VERT"),
                max_horz: atom(c"_NET_WM_STATE_MAXIMIZED_HORZ"),
                fullscreen: atom(c"_NET_WM_STATE_FULLSCREEN"),
                hidden: atom(c"_NET_WM_STATE_HIDDEN"),
            };
            (lib.XSetWMProtocols)(display, window, protocols.as_mut_ptr(), 1);

            // Without server decorations the app draws its own title bar
            // (CSD); leaving them on shows two title bars.
            if !spec.decorations {
                let hints = c"_MOTIF_WM_HINTS".as_ptr();
                let atom = (lib.XInternAtom)(display, hints, 0);
                // flags = MWM_HINTS_DECORATIONS, decorations = 0
                let data: [c_long; 5] = [2, 0, 0, 0, 0];
                (lib.XChangeProperty)(display, window, atom, atom, 32, PROP_MODE_REPLACE, data.as_ptr().cast(), 5);
            }

            // `_NET_WM_PID`: lets window managers and tools (xdotool) map
            // the window to this process, as winit did.
            let pid_atom = (lib.XInternAtom)(display, c"_NET_WM_PID".as_ptr(), 0);
            let pid = [c_long::from(libc::getpid())];
            (lib.XChangeProperty)(display, window, pid_atom, XA_CARDINAL, 32, PROP_MODE_REPLACE, pid.as_ptr().cast(), 1);

            if spec.position.is_none() {
                set_position_hint(&lib, display, window, x, y);
            }

            (lib.XChangeProperty)(
                display, window, XA_WM_CLASS, XA_STRING, 8, PROP_MODE_REPLACE,
                WM_CLASS.as_ptr(), WM_CLASS.len() as c_int,
            );

            // Auto-repeat as press, press, ..., release (no fake releases),
            // so repeats are detectable and Kitty sees no spurious releases.
            let mut supported = 0;
            (lib.XkbSetDetectableAutoRepeat)(display, 1, &mut supported);

            if spec.visible {
                (lib.XMapWindow)(display, window);
            }
            (lib.XFlush)(display);

            let fd = (lib.XConnectionNumber)(display);

            let win = Self(Arc::new(X11WindowInner {
                lib,
                display,
                window,
                fd,
                wm_delete_window,
                net_wm_name,
                utf8_string,
                net_wm_state,
                wm_state_atoms,
                occlusion: parking_lot::Mutex::new(OcclusionTracker::default()),
                root,
                screen,
                colormap,
                resources_root,
                geometry: parking_lot::Mutex::new(WindowGeometry { logical, size, scale }),
                origin: PhysicalPosition::new(x, y),
                recentre_on_resize: AtomicBool::new(spec.position.is_none() && !spec.visible),
                mods: AtomicU8::new(0),
                held: HeldKeys::default(),
                held_at_focus: HeldKeys::default(),
                keymap_due: AtomicBool::new(false),
                cursors: parking_lot::Mutex::new(CursorCache { font: [0; CURSOR_SLOTS], blank: 0 }),
                defined_cursor: AtomicU32::new(0),
                wanted_cursor: AtomicU32::new(XC_LEFT_PTR),
                cursor_hidden: AtomicBool::new(false),
                xim: parking_lot::Mutex::new(Some(xim)),
            }));

            Some(win)
        }
    }

    pub fn geometry(&self) -> (PhysicalSize<u32>, f64) {
        let geometry = self.0.geometry.lock();
        (geometry.size, geometry.scale)
    }

    /// Where the window was created, in root coordinates.
    pub fn origin(&self) -> PhysicalPosition<i32> {
        self.0.origin
    }

    /// Where the window is now, in root coordinates, asked from the server:
    /// the window manager or the user may have moved it since it was created.
    /// `None` if the server cannot translate (the window is on another screen).
    pub fn root_position(&self) -> Option<PhysicalPosition<i32>> {
        let (mut x, mut y, mut child) = (0, 0, 0);
        // SAFETY: `display`, `window` and `root` are live for `self`'s lifetime.
        let ok = unsafe {
            (self.0.lib.XTranslateCoordinates)(self.0.display, self.0.window, self.0.root, 0, 0, &mut x, &mut y, &mut child)
        };
        (ok != 0).then(|| PhysicalPosition::new(x, y))
    }

    pub fn fd(&self) -> i32 {
        self.0.fd
    }

    pub fn pending(&self) -> bool {
        unsafe { (self.0.lib.XPending)(self.0.display) > 0 }
    }

    pub fn set_title(&self, title: &str) {
        let w = &self.0;
        unsafe {
            store_title(&w.lib, w.display, w.window, w.net_wm_name, w.utf8_string, title);
            (w.lib.XFlush)(w.display);
        }
    }

    /// Send an EWMH client message about this window to the root window.
    fn send_wm_message(&self, message_type: &CStr, data: [c_long; 5]) {
        // SubstructureNotifyMask | SubstructureRedirectMask
        const MASK: c_long = (1 << 19) | (1 << 20);
        unsafe {
            let lib = &self.0.lib;
            let mut xev: XEvent = std::mem::zeroed();
            let cm = &mut *(&mut xev as *mut XEvent).cast::<XClientMessageEvent>();
            cm.type_ = 33; // ClientMessage
            cm.send_event = 1;
            cm.display = self.0.display;
            cm.window = self.0.window;
            cm.message_type = (lib.XInternAtom)(self.0.display, message_type.as_ptr(), 0);
            cm.format = 32;
            cm.data = data;
            (lib.XSendEvent)(self.0.display, self.0.root, 0, MASK, &mut xev);
            (lib.XFlush)(self.0.display);
        }
    }

    /// Hand an interactive move (`direction == 8`) or edge resize to the
    /// window manager (`_NET_WM_MOVERESIZE`), as the left button is down.
    pub fn begin_move_resize(&self, direction: c_long) {
        unsafe {
            let lib = &self.0.lib;
            let (mut root_ret, mut child) = (0, 0);
            let (mut rx, mut ry, mut wx, mut wy) = (0, 0, 0, 0);
            let mut mask = 0;
            (lib.XQueryPointer)(
                self.0.display, self.0.window, &mut root_ret, &mut child,
                &mut rx, &mut ry, &mut wx, &mut wy, &mut mask,
            );
            // The press holds an implicit pointer grab the WM needs.
            (lib.XUngrabPointer)(self.0.display, 0);
            self.send_wm_message(c"_NET_WM_MOVERESIZE", [rx as c_long, ry as c_long, direction, 1, 1]);
        }
    }

    /// Ask the window manager to enter or leave fullscreen
    /// (`_NET_WM_STATE_FULLSCREEN`); the resulting state comes back as
    /// `StateChanged`.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        let atom = self.0.wm_state_atoms.fullscreen as c_long;
        self.send_wm_message(c"_NET_WM_STATE", wm_state_request(fullscreen, atom, 0));
    }

    /// The monitor under the window's centre, `None` without RandR.
    /// `size` is the window's current inner size.
    pub fn current_monitor(&self, size: PhysicalSize<u32>) -> Option<crate::platform::gui::Monitor> {
        let (mut x, mut y, mut child) = (0, 0, 0);
        let half = |v: u32| c_int::try_from(v / 2).unwrap_or(c_int::MAX);
        unsafe {
            let ok = (self.0.lib.XTranslateCoordinates)(
                self.0.display, self.0.window, self.0.root, half(size.width), half(size.height), &mut x, &mut y, &mut child,
            );
            if ok == 0 {
                return None;
            }
            super::monitor::monitor_for_point(self.0.display, self.0.root, PhysicalPosition::new(x, y))
        }
    }

    pub fn set_maximized(&self, maximized: bool) {
        let atom = |name: &CStr| unsafe { (self.0.lib.XInternAtom)(self.0.display, name.as_ptr(), 0) as c_long };
        let vert = atom(c"_NET_WM_STATE_MAXIMIZED_VERT");
        let horz = atom(c"_NET_WM_STATE_MAXIMIZED_HORZ");
        self.send_wm_message(c"_NET_WM_STATE", [c_long::from(maximized), vert, horz, 1, 0]);
    }

    /// The size last requested or reported, in pixels: ahead of the
    /// `ConfigureNotify` for a resize Litty made itself.
    pub fn inner_size(&self) -> PhysicalSize<u32> {
        self.0.geometry.lock().size
    }

    /// Resize to a logical size at the window's scale. The WM may grant
    /// another size; its `ConfigureNotify` then updates the geometry.
    /// Before the first map, a window `create` centred moves with it, so
    /// it opens centred (and inside the monitor) at the new size.
    pub fn request_inner_size(&self, size: LogicalSize<f64>) -> PhysicalSize<u32> {
        let w = &self.0;
        let mut geometry = w.geometry.lock();
        let Some(px) = geometry.request(size) else { return geometry.size };
        if !w.recentre_on_resize.load(Ordering::Relaxed) {
            unsafe {
                (w.lib.XResizeWindow)(w.display, w.window, px.width, px.height);
                (w.lib.XFlush)(w.display);
            }
            return px;
        }
        // The pointer and RandR queries are server round trips: not under the lock.
        drop(geometry);
        unsafe {
            let origin = centered_on_pointer_monitor(&w.lib, w.display, w.root, px.width, px.height);
            (w.lib.XMoveResizeWindow)(w.display, w.window, origin.x, origin.y, px.width, px.height);
            set_position_hint(&w.lib, w.display, w.window, origin.x, origin.y);
            (w.lib.XFlush)(w.display);
        }
        px
    }

    /// Show (mapped and raised) or withdraw the window.
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            if visible {
                // Shown where it is: from now on only the user or the WM places it.
                self.0.recentre_on_resize.store(false, Ordering::Relaxed);
                (self.0.lib.XMapRaised)(self.0.display, self.0.window);
            } else {
                (self.0.lib.XWithdrawWindow)(self.0.display, self.0.window, self.0.screen);
            }
            (self.0.lib.XFlush)(self.0.display);
        }
    }

    /// Move the window's top-left corner to physical `(x, y)`.
    pub fn move_to(&self, x: i32, y: i32) {
        unsafe {
            (self.0.lib.XMoveWindow)(self.0.display, self.0.window, x, y);
            (self.0.lib.XFlush)(self.0.display);
        }
    }

    /// Raise and ask the window manager to activate the window.
    pub fn focus(&self) {
        unsafe {
            (self.0.lib.XRaiseWindow)(self.0.display, self.0.window);
        }
        // Source 1: a normal application request; time 0 = CurrentTime.
        self.send_wm_message(c"_NET_ACTIVE_WINDOW", [1, 0, 0, 0, 0]);
    }

    /// Set or clear the urgency (`_NET_WM_STATE_DEMANDS_ATTENTION`) hint.
    pub fn request_attention(&self, requested: bool) {
        let atom = unsafe {
            (self.0.lib.XInternAtom)(self.0.display, c"_NET_WM_STATE_DEMANDS_ATTENTION".as_ptr(), 0) as c_long
        };
        self.send_wm_message(c"_NET_WM_STATE", [c_long::from(requested), atom, 0, 1, 0]);
    }

    pub fn iconify(&self) {
        unsafe {
            (self.0.lib.XIconifyWindow)(self.0.display, self.0.window, self.0.screen);
            (self.0.lib.XFlush)(self.0.display);
        }
    }

    /// Run `f` on the input method, then select the events a method it
    /// reconnected to needs: every call into it may reconnect, not only
    /// filtering. Reading the new mask can itself reconnect, hence the loop.
    fn with_xim<R>(&self, f: impl FnOnce(&mut XimContext) -> R) -> Option<R> {
        let mut guard = self.0.xim.lock();
        let xim = guard.as_mut()?;
        let result = f(xim);
        while xim.take_reopened() {
            let mask = BASE_EVENT_MASK | xim.filter_events();
            unsafe { (self.0.lib.XSelectInput)(self.0.display, self.0.window, mask) };
        }
        Some(result)
    }

    /// Let the input method compose text while the app allows it.
    pub fn set_ime_allowed(&self, allowed: bool) {
        self.with_xim(|xim| xim.set_allowed(allowed));
    }

    /// Place the input method's candidate window under the text cursor cell.
    pub fn set_ime_cursor_area(&self, position: PhysicalPosition<f64>, size: PhysicalSize<f64>) {
        self.with_xim(|xim| xim.set_cursor_area(position.x, position.y, size.height));
    }

    /// Give `xev` to the input method; `true` when it consumed the event.
    /// Preedit changes its callbacks made are queued on `events`.
    fn filter_for_ime(&self, xev: &mut XEvent, events: &mut Vec<WindowEvent>) -> bool {
        self.with_xim(|xim| {
            let consumed = xim.filter(xev);
            xim.shared().drain_into(events);
            consumed
        })
        .unwrap_or(false)
    }

    /// Text the input method committed with a keycode-0 `KeyPress`.
    fn ime_commit(&self, kev: &XKeyEvent) -> Option<String> {
        let mut key = *kev;
        self.with_xim(|xim| xim.committed_text(&mut key)).flatten()
    }

    /// Queue `ModifiersChanged` when the held modifiers differ from the last report.
    fn report_mods(&self, mods: Mods, events: &mut Vec<WindowEvent>) {
        let packed = u8::from(mods.ctrl) | u8::from(mods.alt) << 1 | u8::from(mods.shift) << 2 | u8::from(mods.sup) << 3;
        if self.0.mods.swap(packed, Ordering::Relaxed) != packed {
            events.push(WindowEvent::ModifiersChanged(mods));
        }
    }

    /// The keysym and the text the key produces under `state`, through the X
    /// keyboard layout.
    fn lookup(&self, kev: &XKeyEvent, state: u32) -> (u32, Option<String>) {
        let mut ev = XKeyEvent { state: state as c_int, ..*kev };
        let mut buf = [0 as c_char; 16];
        let mut keysym: c_ulong = 0;
        unsafe {
            (self.0.lib.XLookupString)(&mut ev, buf.as_mut_ptr(), buf.len() as c_int, &mut keysym, std::ptr::null_mut());
        }
        // The returned bytes are Latin-1 only; the keysym covers every layout.
        (u32::try_from(keysym).unwrap_or(0), keysym_text(keysym))
    }

    /// Current `_NET_WM_STATE` as a `StateChanged` event and whether it
    /// lists the window as hidden; a missing or unreadable property reads
    /// as a plain, restored, visible window.
    fn read_wm_state(&self) -> (WindowEvent, bool) {
        let (mut actual_type, mut format, mut count, mut after) = (0, 0, 0, 0);
        let mut data: *mut u8 = std::ptr::null_mut();
        let status = unsafe {
            (self.0.lib.XGetWindowProperty)(
                self.0.display, self.0.window, self.0.net_wm_state, 0, WM_STATE_MAX_ATOMS, 0, XA_ATOM,
                &mut actual_type, &mut format, &mut count, &mut after, &mut data,
            )
        };
        // Format-32 properties come back as an array of C longs.
        let atoms: &[c_ulong] = if status == 0 && !data.is_null() && actual_type == XA_ATOM && format == 32 {
            unsafe { std::slice::from_raw_parts(data.cast(), count as usize) }
        } else {
            &[]
        };
        let state = (wm_state_event(atoms, self.0.wm_state_atoms), wm_state_hidden(atoms, self.0.wm_state_atoms));
        if !data.is_null() {
            unsafe { (self.0.lib.XFree)(data.cast()) };
        }
        state
    }

    /// Show `icon` over this window; while the pointer is hidden it shows
    /// once unhidden. Pointer motion repeats the same icon, so an unchanged
    /// one costs no X request.
    pub fn set_cursor(&self, icon: CursorIcon) {
        let shape = font_cursor_shape(icon);
        self.0.wanted_cursor.store(shape, Ordering::Relaxed);
        if !self.0.cursor_hidden.load(Ordering::Relaxed) {
            self.define_cursor(shape);
        }
    }

    /// Hide the pointer over this window (`mouse_hide_while_typing`) or
    /// bring back the last requested icon.
    pub fn set_cursor_visible(&self, visible: bool) {
        self.0.cursor_hidden.store(!visible, Ordering::Relaxed);
        let shape = if visible { self.0.wanted_cursor.load(Ordering::Relaxed) } else { BLANK_CURSOR };
        self.define_cursor(shape);
    }

    fn define_cursor(&self, shape: u32) {
        if self.0.defined_cursor.swap(shape + 1, Ordering::Relaxed) == shape + 1 {
            return;
        }
        let cursor = self.cached_cursor(shape);
        if cursor == 0 {
            // Nothing defined: a later call retries.
            self.0.defined_cursor.store(0, Ordering::Relaxed);
            return;
        }
        unsafe {
            (self.0.lib.XDefineCursor)(self.0.display, self.0.window, cursor);
            (self.0.lib.XFlush)(self.0.display);
        }
    }

    /// The cursor for `shape`, created on first use; 0 if X refused it.
    fn cached_cursor(&self, shape: u32) -> c_ulong {
        let mut cache = self.0.cursors.lock();
        let slot = if shape == BLANK_CURSOR { &mut cache.blank } else { &mut cache.font[(shape / 2) as usize] };
        if *slot == 0 {
            *slot = if shape == BLANK_CURSOR { self.create_blank_cursor() } else {
                unsafe { (self.0.lib.XCreateFontCursor)(self.0.display, shape) }
            };
        }
        *slot
    }

    /// A 1x1 cursor whose mask hides every pixel.
    fn create_blank_cursor(&self) -> c_ulong {
        let lib = &self.0.lib;
        let bits: [c_char; 1] = [0];
        unsafe {
            let pixmap = (lib.XCreateBitmapFromData)(self.0.display, self.0.window, bits.as_ptr(), 1, 1);
            if pixmap == 0 {
                return 0;
            }
            let mut color = XColor::default();
            let color_ptr: *mut XColor = &mut color;
            let cursor = (lib.XCreatePixmapCursor)(self.0.display, pixmap, pixmap, color_ptr, color_ptr, 0, 0);
            (lib.XFreePixmap)(self.0.display, pixmap);
            cursor
        }
    }

    #[cfg(test)]
    fn defined_cursor_shape(&self) -> Option<u32> {
        self.0.defined_cursor.load(Ordering::Relaxed).checked_sub(1)
    }

    pub fn raw_handle(&self) -> RawHandle {
        RawHandle::Xlib {
            display: self.0.display,
            window: self.0.window,
        }
    }

    fn update_scale(&self, events: &mut Vec<WindowEvent>) {
        let w = &self.0;
        let scale = unsafe { read_scale(&w.lib, w.display, w.resources_root) };
        self.apply_scale(scale, events);
    }

    /// Take `scale` (from `Xft.dpi`), keeping the logical size.
    fn apply_scale(&self, scale: f64, events: &mut Vec<WindowEvent>) {
        let w = &self.0;
        let mut geometry = w.geometry.lock();
        if scale == geometry.scale {
            return;
        }
        geometry.scale = scale;
        let (state, _) = self.read_wm_state();
        if matches!(state, WindowEvent::StateChanged { maximized: true, .. } | WindowEvent::StateChanged { fullscreen: true, .. }) {
            geometry.logical = geometry.size.to_logical(scale);
        } else {
            let size = WindowGeometry::pixels(geometry.logical, scale);
            if size != geometry.size {
                geometry.size = size;
                unsafe {
                    (w.lib.XResizeWindow)(w.display, w.window, size.width, size.height);
                    (w.lib.XFlush)(w.display);
                }
            }
        }
        // The normal ConfigureNotify reports the size the WM grants.
        events.push(WindowEvent::ScaleFactorChanged(scale));
    }

    /// Append this connection's queued events to `events`.
    pub fn poll_events(&self, events: &mut Vec<WindowEvent>) {
        let mut resources_changed = false;
        unsafe {
            while (self.0.lib.XPending)(self.0.display) > 0 {
                let mut xev: XEvent = std::mem::zeroed();
                (self.0.lib.XNextEvent)(self.0.display, &mut xev);
                if self.filter_for_ime(&mut xev, events) {
                    continue;
                }

                match xev.type_ {
                    // KeyPress = 2, KeyRelease = 3
                    2 | 3 => {
                        let kev: &XKeyEvent = std::mem::transmute(&xev);
                        // Keycode 0 is no key: Xlib queues it to deliver
                        // text the input method composed.
                        if kev.keycode == 0 {
                            if let Some(text) = self.ime_commit(kev) {
                                events.push(WindowEvent::Ime(Ime::Commit(text)));
                            }
                            continue;
                        }
                        let pressed = xev.type_ == 2;
                        // X11 keycodes on Linux are evdev scancode + 8
                        let evdev_code = (kev.keycode as u32).saturating_sub(8);
                        let state = kev.state as u32;
                        self.report_mods(mods_after_key(state, evdev_code, pressed), events);
                        let was_held = self.0.held.update(kev.keycode as u8, pressed);
                        let held_since_focus = self.0.held_at_focus.update(kev.keycode as u8, false);
                        // No press was reported (the input method consumed
                        // it, or it came before focus): nothing to release.
                        if !pressed && !was_held {
                            continue;
                        }
                        let repeat = pressed && was_held;
                        let mut key_input = x11_key_input(evdev_code, state, pressed, repeat, |s| self.lookup(kev, s));
                        // Chords only: the lookup allocates.
                        if state & CTRL_SUPER != 0 && types_ascii_punctuation(&key_input) {
                            let c_key = XKeyEvent { keycode: X11_KEYCODE_C, ..*kev };
                            key_input.layout_c = self.lookup(&c_key, state & !CTRL_ALT_SUPER).1.and_then(|s| s.chars().next());
                        }
                        if pressed && !was_held && held_since_focus {
                            events.push(WindowEvent::KeyHeldSinceFocus(key_input.physical));
                        }
                        events.push(WindowEvent::Key(key_input));
                    }
                    // ButtonPress = 4, ButtonRelease = 5
                    4 | 5 => {
                        let bev: &XButtonEvent = std::mem::transmute(&xev);
                        self.report_mods(mods_from_state(bev.state as u32), events);
                        if let Some(ev) = x11_button_event(bev.button as u32, xev.type_ == 4) {
                            events.push(ev);
                        }
                    }
                    // MotionNotify = 6
                    6 => {
                        let mev: &XMotionEvent = std::mem::transmute(&xev);
                        events.push(WindowEvent::CursorMoved(PhysicalPosition::new(mev.x as f64, mev.y as f64)));
                    }
                    // Expose = 12
                    12 => {
                        events.push(WindowEvent::RedrawRequested);
                    }
                    // ConfigureNotify = 22
                    22 => {
                        let cev: &XConfigureEvent = std::mem::transmute(&xev);
                        let size = PhysicalSize::new(cev.width as u32, cev.height as u32);
                        self.0.geometry.lock().observe_size(size);
                        events.push(WindowEvent::Resized(size));
                    }
                    // FocusIn = 9, FocusOut = 10
                    9 | 10 => {
                        // Keys released while unfocused never report a release.
                        self.0.held.clear();
                        self.0.held_at_focus.clear();
                        self.0.keymap_due.store(xev.type_ == 9, Ordering::Relaxed);
                        self.with_xim(|xim| xim.set_focused(xev.type_ == 9));
                        events.push(WindowEvent::Focused(xev.type_ == 9));
                    }
                    // KeymapNotify = 11: sent right after `FocusIn` (and
                    // after an `EnterNotify`, which says nothing new here).
                    11 => {
                        if self.0.keymap_due.swap(false, Ordering::Relaxed) {
                            let kev: &XKeymapEvent = std::mem::transmute(&xev);
                            self.0.held_at_focus.set_all(&kev.key_vector);
                        }
                    }
                    // PropertyNotify = 28
                    28 => {
                        let pev: &XPropertyEvent = std::mem::transmute(&xev);
                        if pev.window == self.0.resources_root && pev.atom == XA_RESOURCE_MANAGER {
                            resources_changed = true;
                        } else if pev.window == self.0.window && pev.atom == self.0.net_wm_state {
                            let (state, hidden) = self.read_wm_state();
                            events.push(state);
                            events.extend(self.0.occlusion.lock().set_hidden(hidden));
                        }
                    }
                    // VisibilityNotify = 15: another window now covers this
                    // one entirely, or no longer does.
                    15 => {
                        let vev: &XVisibilityEvent = std::mem::transmute(&xev);
                        events.extend(self.0.occlusion.lock().set_visibility(vev.state));
                    }
                    // UnmapNotify = 18, MapNotify = 19: minimized, withdrawn
                    // or on another workspace, and back.
                    18 | 19 => {
                        events.extend(self.0.occlusion.lock().set_mapped(xev.type_ == 19));
                    }
                    // MappingNotify = 34: the layout changed; without this
                    // `XLookupString` keeps resolving keysyms from the old map.
                    34 => {
                        (self.0.lib.XRefreshKeyboardMapping)(&mut xev);
                    }
                    // ClientMessage = 33
                    33 => {
                        let cmev: &XClientMessageEvent = std::mem::transmute(&xev);
                        if cmev.data[0] as c_ulong == self.0.wm_delete_window {
                            events.push(WindowEvent::CloseRequested);
                        }
                    }
                    _ => {}
                }
            }
        }
        if resources_changed {
            self.update_scale(events);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Text keys take the layout's text under Shift (Ctrl/Alt/Super left out)
    /// and their first level as base key; evdev-named keys keep their name.
    #[test]
    fn x11_text_keys_take_layout_text_and_named_keys_keep_their_name() {
        use crate::platform::input::NamedKey;
        const SHIFT: u32 = 1;
        const CTRL: u32 = 4;
        let layout = |state: u32| {
            assert_eq!(state & CTRL, 0, "Ctrl is left out of the lookup");
            if state & SHIFT != 0 { (0x43, Some("C".to_string())) } else { (0x63, Some("c".to_string())) }
        };
        let c = x11_key_input(46, SHIFT | CTRL, true, false, layout);
        assert_eq!(c.logical, Key::Character("C".into()));
        assert_eq!(c.text.as_deref(), Some("C"));
        assert_eq!(c.unshifted, Key::Character("c".into()));
        let home = x11_key_input(102, 0, true, false, |_| (0xff50, None));
        assert_eq!(home.logical, Key::Named(NamedKey::Home));
    }

    /// The evdev table's F-key and modifier names are only a fallback for
    /// Wayland without a keymap: on X11 the keysym decides, so Right Alt as
    /// Compose (`compose:ralt`) is not Alt, and an F-key remapped to text types it.
    #[test]
    fn x11_remapped_function_and_modifier_keys_follow_the_keysym() {
        use xkbcommon_dl::keysyms as k;
        let compose = x11_key_input(100, 0, true, false, |_| (k::Multi_key, None));
        assert_eq!((compose.logical, compose.unshifted), (Key::Unidentified, Key::Unidentified));
        let f1 = x11_key_input(59, 0, true, false, |_| (0x61, Some("a".to_string())));
        assert_eq!((f1.logical, f1.text.as_deref(), f1.unshifted), (Key::Character("a".into()), Some("a"), Key::Character("a".into())));
    }

    /// F-keys and modifiers take their name from the keysym; before, on X11
    /// they were `Unidentified`, so F1–F12 sent nothing (ISSUE-028) and a Shift
    /// or Ctrl press cleared the selection before Copy (ISSUE-030).
    #[test]
    fn x11_function_and_modifier_keys_take_their_name_from_the_keysym() {
        use crate::platform::input::NamedKey;
        use xkbcommon_dl::keysyms as k;
        let key = |evdev: u32, sym: u32| x11_key_input(evdev, 0, true, false, move |_| (sym, None));
        assert_eq!(key(59, k::F1).logical, Key::Named(NamedKey::F1));
        assert_eq!(key(88, k::F12).logical, Key::Named(NamedKey::F12));
        let shift = key(42, k::Shift_L);
        assert_eq!((shift.logical, shift.location), (Key::Named(NamedKey::Shift), KeyLocation::Left));
        let ctrl = key(97, k::Control_R);
        assert_eq!((ctrl.logical, ctrl.location), (Key::Named(NamedKey::Control), KeyLocation::Right));
        // A remapped key means what it produces, as on Wayland: Caps Lock as Escape.
        let caps = key(58, k::Escape);
        assert_eq!((caps.logical, caps.text, caps.unshifted), (Key::Named(NamedKey::Escape), None, Key::Named(NamedKey::Escape)));
        // Ctrl+Alt+F1 is still F1: the lookup leaves Ctrl and Alt out.
        let vt = x11_key_input(59, 4 | 8, true, false, |state| {
            assert_eq!(state & (4 | 8), 0);
            (k::F1, None)
        });
        assert_eq!(vt.logical, Key::Named(NamedKey::F1));
        // Keypad keys keep the Num Lock rules of `keypad_key`.
        let kp_home = x11_key_input(71, 0, true, false, |_| (k::KP_Home, None));
        assert_eq!((kp_home.logical, kp_home.location), (Key::Named(NamedKey::Home), KeyLocation::Numpad));
        // Num Lock (16) + Shift (1): the keysym is KP_Home, but the key's base is
        // its Num Lock digit, so the keysym must not rename `unshifted`.
        let kp_shift = x11_key_input(71, 16 | 1, true, false, |_| (k::KP_Home, None));
        assert_eq!(
            (kp_shift.logical, kp_shift.unshifted, kp_shift.location),
            (Key::Named(NamedKey::Home), Key::Character("7".into()), KeyLocation::Numpad)
        );
    }

    /// The resize edges must show resize arrows, not the default pointer.
    #[test]
    fn resize_edges_map_to_their_side_and_corner_cursors() {
        use crate::platform::gui::CursorIcon::*;
        assert_eq!(font_cursor_shape(NResize), XC_TOP_SIDE);
        assert_eq!(font_cursor_shape(SResize), XC_BOTTOM_SIDE);
        assert_eq!(font_cursor_shape(EResize), XC_RIGHT_SIDE);
        assert_eq!(font_cursor_shape(WResize), XC_LEFT_SIDE);
        assert_eq!(font_cursor_shape(NeResize), XC_TOP_RIGHT_CORNER);
        assert_eq!(font_cursor_shape(NwResize), XC_TOP_LEFT_CORNER);
        assert_eq!(font_cursor_shape(SeResize), XC_BOTTOM_RIGHT_CORNER);
        assert_eq!(font_cursor_shape(SwResize), XC_BOTTOM_LEFT_CORNER);
    }

    #[test]
    fn common_cursors_map_to_their_x_shapes() {
        use crate::platform::gui::CursorIcon::*;
        assert_eq!(font_cursor_shape(Default), XC_LEFT_PTR);
        assert_eq!(font_cursor_shape(Text), XC_XTERM);
        assert_eq!(font_cursor_shape(Pointer), XC_HAND2);
    }

    fn hidden_test_window(title: &'static str) -> Option<X11Window> {
        hidden_test_window_with(title, false)
    }

    /// A hidden window on Xlib's built-in input method, whatever method the
    /// host runs: key-injection tests must not see its preedit.
    fn hidden_test_window_builtin_im(title: &'static str) -> Option<X11Window> {
        let win = hidden_test_window(title)?;
        let mut xim = unsafe { XimContext::builtin_only(win.0.display, win.0.window) };
        unsafe { (win.0.lib.XSelectInput)(win.0.display, win.0.window, BASE_EVENT_MASK | xim.filter_events()) };
        // Drops the host-method context the window was created with.
        *win.0.xim.lock() = Some(xim);
        assert!(win.0.xim.lock().as_ref().is_some_and(XimContext::has_context), "Xlib's built-in input method did not open");
        Some(win)
    }

    /// Skip an X11 test, unless CI requires X11 (`LITTY_REQUIRE_X11`, set by
    /// its Xvfb step), where a skip would pass unnoticed. Mirrors
    /// `skip_x11_test` in `render/renderer/tests.rs` (layering keeps them apart).
    fn x11_skip(require: Option<&std::ffi::OsStr>, reason: &str) {
        assert!(require.is_none(), "LITTY_REQUIRE_X11 is set, but {reason}");
        eprintln!("{reason}; skipping");
    }

    #[test]
    fn x11_skip_fails_when_ci_requires_x11() {
        x11_skip(None, "no X display");
        let required = std::panic::catch_unwind(|| x11_skip(Some(std::ffi::OsStr::new("1")), "no X display"));
        let message = required.expect_err("a required X11 test must not skip");
        let text = message.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains("LITTY_REQUIRE_X11 is set, but no X display"), "{text}");
    }

    fn hidden_test_window_with(title: &'static str, transparent: bool) -> Option<X11Window> {
        let spec = WindowSpec {
            title,
            decorations: true,
            visible: false,
            transparent,
            inner_size: crate::platform::gui::LogicalSize::new(200.0, 100.0),
            position: None,
        };
        test_window_from(&spec)
    }

    /// `Xft.dpi` changed to `scale`, without touching the shared display's
    /// resources that parallel tests read.
    pub(in crate::platform::linux::native) fn apply_scale(win: &X11Window, scale: f64, events: &mut Vec<WindowEvent>) {
        win.apply_scale(scale, events);
    }

    /// A window of `spec`, or `None` (a skip) without a usable X display.
    pub(in crate::platform::linux::native) fn test_window_from(spec: &WindowSpec) -> Option<X11Window> {
        if std::env::var_os("DISPLAY").is_none() {
            x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "no X display");
            return None;
        }
        let win = X11Window::create(spec);
        if win.is_none() {
            x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "X display unavailable");
        }
        win
    }

    /// `mouse_hide_while_typing`: hiding defines a blank cursor, showing
    /// brings back the icon the app asked for.
    #[test]
    fn hiding_the_cursor_defines_a_blank_one_until_shown() {
        use crate::platform::gui::CursorIcon;
        let Some(win) = hidden_test_window("litty-hide-cursor-test") else { return };
        win.set_cursor(CursorIcon::Text);
        win.set_cursor_visible(false);
        assert_eq!(win.defined_cursor_shape(), Some(BLANK_CURSOR));
        win.set_cursor_visible(true);
        assert_eq!(win.defined_cursor_shape(), Some(XC_XTERM));
    }

    /// Hover updates while typing must not reveal the hidden pointer; the
    /// latest icon shows once the pointer moves again.
    #[test]
    fn icon_changes_while_hidden_wait_for_show() {
        use crate::platform::gui::CursorIcon;
        let Some(win) = hidden_test_window("litty-hidden-icon-test") else { return };
        win.set_cursor_visible(false);
        win.set_cursor(CursorIcon::Pointer);
        assert_eq!(win.defined_cursor_shape(), Some(BLANK_CURSOR));
        win.set_cursor_visible(true);
        assert_eq!(win.defined_cursor_shape(), Some(XC_HAND2));
    }

    /// Resizing must keep the last frame instead of blanking the window
    /// until the next one is presented (`ForgetGravity` flickers).
    #[test]
    fn new_window_keeps_its_contents_while_resized() {
        let Some(win) = hidden_test_window("litty-gravity-test") else { return };
        assert_eq!(window_attributes(&win).bit_gravity, NORTH_WEST_GRAVITY);
    }

    /// `background-opacity` and the rounded title bar corners need a
    /// window with alpha: the default 24-bit visual has none, so the
    /// compositor drew it opaque whatever the renderer wrote.
    #[test]
    fn a_transparent_window_has_an_alpha_channel() {
        let Some(win) = hidden_test_window_with("litty-argb-test", true) else { return };
        let attrs = window_attributes(&win);
        assert_eq!(attrs.depth, 32);
        assert_ne!(attrs.colormap, 0, "a 32-bit visual needs its own colormap");
    }

    #[test]
    fn an_opaque_window_keeps_the_default_visual() {
        let Some(win) = hidden_test_window_with("litty-opaque-test", false) else { return };
        // XWayland and Xorg default to a 24-bit TrueColor visual.
        assert_eq!(window_attributes(&win).depth, 24);
    }

    #[test]
    fn requested_size_is_kept_in_logical_pixels_at_the_window_scale() {
        let mut g = WindowGeometry { logical: LogicalSize::new(808.0, 552.0), size: PhysicalSize::new(1616, 1104), scale: 2.0 };
        assert_eq!(g.request(LogicalSize::new(854.0, 486.0)), Some(PhysicalSize::new(1708, 972)));
        assert_eq!((g.logical, g.size), (LogicalSize::new(854.0, 486.0), PhysicalSize::new(1708, 972)));
        assert_eq!(g.request(LogicalSize::new(854.0, 486.0)), None, "same size: no resize");
        // The same 100-logical-px floor as `create` and Wayland's request.
        assert_eq!(g.request(LogicalSize::new(50.0, 40.0)), Some(PhysicalSize::new(200, 200)));
        assert_eq!(g.logical, LogicalSize::new(100.0, 100.0));
    }

    #[test]
    fn request_inner_size_resizes_the_server_window() {
        let Some(win) = hidden_test_window_with("litty size request", false) else { return };
        apply_configures_at_once(&win);
        let scale = win.0.geometry.lock().scale;
        let want = ((300.0 * scale).round() as c_int, (150.0 * scale).round() as c_int);
        let granted = win.request_inner_size(LogicalSize::new(300.0, 150.0));
        // XGetWindowAttributes waits for a reply, so the resize was processed.
        let attrs = window_attributes(&win);
        assert_eq!((attrs.width, attrs.height), want);
        assert_eq!((granted.width as c_int, granted.height as c_int), want);
    }

    /// `CWOverrideRedirect` makes the server apply a move or resize at once:
    /// under a window manager it would arrive after the test's query.
    pub(in crate::platform::linux::native) fn apply_configures_at_once(win: &X11Window) {
        const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;
        let mut attrs = XSetWindowAttributes { override_redirect: 1, ..Default::default() };
        unsafe { (win.0.lib.XChangeWindowAttributes)(win.0.display, win.0.window, CW_OVERRIDE_REDIRECT, &mut attrs) };
    }

    /// The window's size as the X server reports it.
    pub(in crate::platform::linux::native) fn server_size(win: &X11Window) -> PhysicalSize<u32> {
        let attrs = window_attributes(win);
        PhysicalSize::new(attrs.width as u32, attrs.height as u32)
    }

    /// The `(x, y)` of the window's `WM_NORMAL_HINTS`.
    fn position_hint(win: &X11Window) -> (c_long, c_long) {
        let inner = &win.0;
        let (mut actual_type, mut format, mut count, mut after) = (0, 0, 0, 0);
        let mut data: *mut u8 = std::ptr::null_mut();
        unsafe {
            let status = (inner.lib.XGetWindowProperty)(
                inner.display, inner.window, XA_WM_NORMAL_HINTS, 0, 18, 0, XA_WM_SIZE_HINTS,
                &mut actual_type, &mut format, &mut count, &mut after, &mut data,
            );
            assert_eq!(status, 0);
            assert!(!data.is_null() && format == 32 && count >= 3, "no WM_NORMAL_HINTS");
            let longs = std::slice::from_raw_parts(data.cast::<c_long>(), count as usize);
            let xy = (longs[1], longs[2]);
            (inner.lib.XFree)(data.cast());
            xy
        }
    }

    /// A config-size correction before the first map keeps the window
    /// centred where `create` put it, for the new size, hint included.
    #[test]
    fn an_unmapped_window_without_a_position_is_recentred_for_the_requested_size() {
        let Some(win) = hidden_test_window("litty-recentre-test") else { return };
        apply_configures_at_once(&win);
        let created = window_attributes(&win);
        let granted = win.request_inner_size(LogicalSize::new(600.0, 400.0));
        let attrs = window_attributes(&win);
        assert_eq!((attrs.width as u32, attrs.height as u32), (granted.width, granted.height));
        let inner = &win.0;
        let want = unsafe { centered_on_pointer_monitor(&inner.lib, inner.display, inner.root, granted.width, granted.height) };
        assert_eq!((attrs.x, attrs.y), (want.x, want.y));
        assert_eq!(position_hint(&win), (c_long::from(want.x), c_long::from(want.y)));
        if win.current_monitor(granted).is_some_and(|m| m.size.width >= granted.width && m.size.height >= granted.height) {
            assert_ne!((attrs.x, attrs.y), (created.x, created.y), "a bigger window moves up and left");
        }
    }

    #[test]
    fn a_window_with_an_explicit_position_keeps_it_when_resized() {
        let spec = WindowSpec {
            title: "litty-explicit-position-test",
            decorations: true,
            visible: false,
            transparent: false,
            inner_size: LogicalSize::new(200.0, 100.0),
            position: Some(crate::platform::gui::LogicalPosition::new(30.0, 40.0)),
        };
        let Some(win) = test_window_from(&spec) else { return };
        apply_configures_at_once(&win);
        let created = window_attributes(&win);
        win.request_inner_size(LogicalSize::new(600.0, 400.0));
        let attrs = window_attributes(&win);
        assert_eq!((attrs.x, attrs.y), (created.x, created.y));
    }

    /// Shows a window for a moment, so it only runs on request:
    /// `cargo test a_mapped_window -- --ignored`.
    #[test]
    #[ignore]
    fn a_mapped_window_keeps_its_origin_when_resized() {
        let Some(win) = hidden_test_window("litty-mapped-resize-test") else { return };
        apply_configures_at_once(&win);
        win.set_visible(true);
        let created = window_attributes(&win);
        win.request_inner_size(LogicalSize::new(600.0, 400.0));
        let attrs = window_attributes(&win);
        assert_eq!((attrs.x, attrs.y), (created.x, created.y));
    }

    #[repr(C)]
    struct XWindowAttributes {
        x: c_int, y: c_int, width: c_int, height: c_int, border_width: c_int, depth: c_int,
        visual: *mut c_void, root: c_ulong, class: c_int, bit_gravity: c_int, win_gravity: c_int,
        backing_store: c_int, backing_planes: c_ulong, backing_pixel: c_ulong, save_under: c_int,
        colormap: c_ulong, map_installed: c_int, map_state: c_int, all_event_masks: c_long,
        your_event_mask: c_long, do_not_propagate_mask: c_long, override_redirect: c_int, screen: *mut c_void,
    }

    /// `XGetWindowAttributes` of the test window, read from the server.
    fn window_attributes(win: &X11Window) -> XWindowAttributes {
        let inner = &win.0;
        unsafe {
            let h = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            assert!(!h.is_null());
            let get_sym = libc::dlsym(h, c"XGetWindowAttributes".as_ptr());
            assert!(!get_sym.is_null(), "XGetWindowAttributes missing");
            let get: unsafe extern "C" fn(*mut c_void, c_ulong, *mut XWindowAttributes) -> c_int =
                std::mem::transmute(get_sym);
            let mut attrs: XWindowAttributes = std::mem::zeroed();
            assert_ne!(get(inner.display, inner.window, &mut attrs), 0);
            attrs
        }
    }

    /// Setting a cursor must reach the X server: the window's cursor is
    /// the requested shape, and a repeat costs no new cursor.
    #[test]
    fn set_cursor_defines_the_window_cursor() {
        use crate::platform::gui::CursorIcon;
        let Some(win) = hidden_test_window("litty-cursor-test") else { return };
        assert_eq!(win.defined_cursor_shape(), None);
        win.set_cursor(CursorIcon::EResize);
        assert_eq!(win.defined_cursor_shape(), Some(XC_RIGHT_SIDE));
        let cursor = win.cached_cursor(XC_RIGHT_SIDE);
        assert_ne!(cursor, 0, "XCreateFontCursor failed");
        win.set_cursor(CursorIcon::Text);
        win.set_cursor(CursorIcon::EResize);
        assert_eq!(win.cached_cursor(XC_RIGHT_SIDE), cursor, "cursors are created once");
        assert_eq!(win.defined_cursor_shape(), Some(XC_RIGHT_SIDE));
    }

    #[test]
    fn scale_comes_from_xft_dpi() {
        assert_eq!(scale_from_resources("Xcursor.size:\t24\nXft.dpi:\t192\n"), 2.0);
        assert_eq!(scale_from_resources("Xft.dpi: 144"), 1.5);
        assert_eq!(scale_from_resources("Xft.antialias:\t1\n"), 1.0);
        assert_eq!(scale_from_resources("Xft.dpi:\tjunk\n"), 1.0);
        assert_eq!(scale_from_resources("Xft.dpi:\t0\n"), 1.0);
    }

    /// `Xft.dpi` lives in a root property any same-user X client can write:
    /// an absurd value must not become an absurd window and grid size.
    #[test]
    fn scale_from_xft_dpi_is_bounded() {
        assert_eq!(scale_from_resources("Xft.dpi: 1000000000"), MAX_SCALE);
        assert_eq!(scale_from_resources("Xft.dpi: 1e300"), MAX_SCALE);
        assert_eq!(scale_from_resources("Xft.dpi: 0.001"), MIN_SCALE);
        assert_eq!(scale_from_resources("Xft.dpi: inf"), 1.0);
        assert_eq!(scale_from_resources("Xft.dpi: NaN"), 1.0);
        assert_eq!(scale_from_resources("Xft.dpi: 768"), MAX_SCALE);
    }

    /// Every symbol `X11Lib` resolves must be a real libX11 export: one
    /// missing name (e.g. the `ConnectionNumber` macro) makes `load` return
    /// `None` and the app runs with no window at all.
    #[test]
    fn loads_all_symbols_when_libx11_is_installed() {
        let present = [c"libX11.so.6", c"libX11.so"].iter().any(|name| unsafe {
            let h = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            !h.is_null()
        });
        if !present {
            x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "libX11 not installed");
            return;
        }
        assert!(X11Lib::load().is_some(), "libX11 is installed but a symbol failed to resolve");
    }

    /// The desktop shows `litty.desktop`'s icon only for windows whose
    /// `WM_CLASS` matches its `StartupWMClass` (GNOME, KDE, XWayland).
    #[test]
    fn new_window_has_the_desktop_entry_wm_class() {
        #[repr(C)]
        struct XClassHint {
            res_name: *mut c_char,
            res_class: *mut c_char,
        }
        let Some(win) = hidden_test_window("litty-wm-class-test") else { return };
        let expected = include_str!("../../../../resources/linux/litty.desktop")
            .lines()
            .find_map(|l| l.strip_prefix("StartupWMClass="))
            .expect("litty.desktop sets StartupWMClass");
        let inner = &win.0;
        let (name, class) = unsafe {
            let h = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            assert!(!h.is_null());
            let get: unsafe extern "C" fn(*mut c_void, c_ulong, *mut XClassHint) -> c_int =
                std::mem::transmute(libc::dlsym(h, c"XGetClassHint".as_ptr()));
            let free: unsafe extern "C" fn(*mut c_void) -> c_int =
                std::mem::transmute(libc::dlsym(h, c"XFree".as_ptr()));
            let mut hint = XClassHint { res_name: std::ptr::null_mut(), res_class: std::ptr::null_mut() };
            let found = get(inner.display, inner.window, &mut hint) != 0;
            let read = |p: *mut c_char| {
                if p.is_null() {
                    return None;
                }
                let s = CStr::from_ptr(p).to_string_lossy().into_owned();
                free(p.cast());
                Some(s)
            };
            let (name, class) = (read(hint.res_name), read(hint.res_class));
            assert!(found, "window has no WM_CLASS");
            (name, class)
        };
        assert_eq!(name.as_deref(), Some(expected));
        assert_eq!(class.as_deref(), Some(expected));
    }

    /// xdg-terminal-exec launchers read `X-TerminalArgExec` to learn which
    /// argument precedes the command to run; litty takes it as `-e`.
    #[test]
    fn the_desktop_entry_declares_the_exec_argument() {
        let entry = include_str!("../../../../resources/linux/litty.desktop");
        assert!(entry.lines().any(|l| l == "X-TerminalArgExec=-e"), "missing X-TerminalArgExec=-e");
    }

    /// `_NET_WM_NAME` of `win` as a `UTF8_STRING`, or `None` when unset.
    fn net_wm_name(win: &X11Window) -> Option<String> {
        type GetProperty = unsafe extern "C" fn(
            *mut c_void, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong,
            *mut c_ulong, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut u8,
        ) -> c_int;
        let inner = &win.0;
        unsafe {
            let h = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            assert!(!h.is_null());
            let get: GetProperty = std::mem::transmute(libc::dlsym(h, c"XGetWindowProperty".as_ptr()));
            let free: unsafe extern "C" fn(*mut c_void) -> c_int =
                std::mem::transmute(libc::dlsym(h, c"XFree".as_ptr()));
            let name = (inner.lib.XInternAtom)(inner.display, c"_NET_WM_NAME".as_ptr(), 0);
            let utf8 = (inner.lib.XInternAtom)(inner.display, c"UTF8_STRING".as_ptr(), 0);
            let (mut actual_type, mut format, mut items, mut after) = (0, 0, 0, 0);
            let mut data: *mut u8 = std::ptr::null_mut();
            let status = get(
                inner.display, inner.window, name, 0, 1024, 0, utf8,
                &mut actual_type, &mut format, &mut items, &mut after, &mut data,
            );
            assert_eq!(status, 0, "XGetWindowProperty failed");
            if data.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(data, items as usize).to_vec();
            free(data.cast());
            assert_eq!(actual_type, utf8, "_NET_WM_NAME is not a UTF8_STRING");
            assert_eq!(format, 8);
            Some(String::from_utf8(bytes).expect("_NET_WM_NAME is valid UTF-8"))
        }
    }

    /// Window managers read non-ASCII titles from `_NET_WM_NAME`
    /// (`UTF8_STRING`); `WM_NAME` alone is Latin-1 and garbles them.
    #[test]
    fn titles_are_published_as_utf8_net_wm_name() {
        let Some(win) = hidden_test_window("litty — Tiếng Việt ✓") else { return };
        assert_eq!(net_wm_name(&win).as_deref(), Some("litty — Tiếng Việt ✓"));

        win.set_title("vim ~/日本語.txt");
        assert_eq!(net_wm_name(&win).as_deref(), Some("vim ~/日本語.txt"));
    }

    /// `WM_NAME` of `win` decoded to UTF-8, with the atom name of its type.
    fn wm_name(win: &X11Window) -> Option<(String, String)> {
        type GetWmName = unsafe extern "C" fn(*mut c_void, c_ulong, *mut XTextProperty) -> c_int;
        type ToList = unsafe extern "C" fn(*mut c_void, *const XTextProperty, *mut *mut *mut c_char, *mut c_int) -> c_int;
        type FreeList = unsafe extern "C" fn(*mut *mut c_char);
        type AtomName = unsafe extern "C" fn(*mut c_void, c_ulong) -> *mut c_char;
        let inner = &win.0;
        unsafe {
            let h = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            assert!(!h.is_null());
            let find = |name: &CStr| {
                let f = libc::dlsym(h, name.as_ptr());
                assert!(!f.is_null(), "libX11 has no {name:?}");
                f
            };
            let get: GetWmName = std::mem::transmute(find(c"XGetWMName"));
            let to_list: ToList = std::mem::transmute(find(c"Xutf8TextPropertyToTextList"));
            let free_list: FreeList = std::mem::transmute(find(c"XFreeStringList"));
            let atom_name: AtomName = std::mem::transmute(find(c"XGetAtomName"));
            let mut prop = XTextProperty { value: std::ptr::null_mut(), encoding: 0, format: 0, nitems: 0 };
            if get(inner.display, inner.window, &mut prop) == 0 {
                return None;
            }
            let name = atom_name(inner.display, prop.encoding);
            assert!(!name.is_null(), "WM_NAME has no type");
            let encoding = CStr::from_ptr(name).to_string_lossy().into_owned();
            (inner.lib.XFree)(name.cast());
            let (mut list, mut count) = (std::ptr::null_mut(), 0);
            let status = with_xlib_locale(|| to_list(inner.display, &prop, &mut list, &mut count));
            (inner.lib.XFree)(prop.value.cast());
            assert_eq!(status, 0, "WM_NAME ({encoding}) did not decode");
            assert_eq!(count, 1);
            let text = CStr::from_ptr(*list).to_str().expect("decoded WM_NAME is UTF-8").to_owned();
            free_list(list);
            Some((text, encoding))
        }
    }

    /// A window without a requested position opens centered on a monitor,
    /// and says so in `WM_NORMAL_HINTS` so the window manager keeps it there.
    #[test]
    fn a_new_window_is_centered_and_marks_its_position_as_chosen() {
        let Some(win) = hidden_test_window("litty-center-test") else { return };
        let inner = &win.0;
        let (mut actual_type, mut format, mut count, mut after) = (0, 0, 0, 0);
        let mut data: *mut u8 = std::ptr::null_mut();
        let hints = unsafe {
            let status = (inner.lib.XGetWindowProperty)(
                inner.display, inner.window, XA_WM_NORMAL_HINTS, 0, 18, 0, XA_WM_SIZE_HINTS,
                &mut actual_type, &mut format, &mut count, &mut after, &mut data,
            );
            assert_eq!(status, 0);
            assert!(!data.is_null() && format == 32 && count >= 3, "no WM_NORMAL_HINTS");
            let longs: Vec<c_long> = std::slice::from_raw_parts(data.cast::<c_long>(), count as usize).to_vec();
            (inner.lib.XFree)(data.cast());
            longs
        };
        assert_eq!(hints[0] & US_POSITION, US_POSITION);
        let origin = win.origin();
        assert_eq!((hints[1], hints[2]), (c_long::from(origin.x), c_long::from(origin.y)));
        // Centered, when RandR names a monitor to center on: the window's
        // centre is the monitor's centre (to the pixel the halving rounds).
        let (size, _) = win.geometry();
        let (width, height) = (size.width, size.height);
        if let Some(monitor) = win.current_monitor(PhysicalSize::new(width, height)) {
            let (cx, cy) = (origin.x + width as i32 / 2, origin.y + height as i32 / 2);
            let (mx, my) = (monitor.position.x + monitor.size.width as i32 / 2, monitor.position.y + monitor.size.height as i32 / 2);
            assert!((cx - mx).abs() <= 1 && (cy - my).abs() <= 1, "window centre ({cx}, {cy}) vs monitor centre ({mx}, {my})");
        }
    }

    /// The `Occluded` state the window reports next, waiting up to two
    /// seconds on its connection for the server's map and unmap events.
    fn next_occlusion(win: &X11Window) -> Option<bool> {
        for _ in 0..20 {
            let mut events = Vec::new();
            win.poll_events(&mut events);
            if let Some(occluded) = events.iter().find_map(|e| match e {
                WindowEvent::Occluded(o) => Some(*o),
                _ => None,
            }) {
                return Some(occluded);
            }
            let mut fd = libc::pollfd { fd: win.fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut fd, 1, 100) };
        }
        None
    }

    /// Withdrawing the window (what minimizing does for window managers
    /// that unmap) stops it drawing; showing it again resumes.
    #[test]
    fn unmapping_the_window_reports_it_occluded_until_it_is_mapped_again() {
        let Some(win) = hidden_test_window("litty-occlusion-test") else { return };
        win.set_visible(true);
        // Visible from the start: mapping is not news. Wait until the
        // window manager has really mapped it, so its MapNotify was read.
        const IS_VIEWABLE: c_int = 2;
        let mut seen = Vec::new();
        for _ in 0..50 {
            win.poll_events(&mut seen);
            if window_attributes(&win).map_state == IS_VIEWABLE {
                break;
            }
            let mut fd = libc::pollfd { fd: win.fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut fd, 1, 100) };
        }
        assert_eq!(window_attributes(&win).map_state, IS_VIEWABLE, "the window was mapped");
        // The MapNotify was sent before the attributes reply; this reads it.
        win.poll_events(&mut seen);
        assert!(!seen.iter().any(|e| matches!(e, WindowEvent::Occluded(_))), "{seen:?}");
        win.set_visible(false);
        assert_eq!(next_occlusion(&win), Some(true));
        win.set_visible(true);
        assert_eq!(next_occlusion(&win), Some(false));
    }

    /// Window managers without EWMH read `WM_NAME` only: it must carry the
    /// title in an ICCCM encoding (`STRING` is Latin-1, `COMPOUND_TEXT`
    /// covers the rest), never raw UTF-8 bytes labelled `STRING`.
    #[test]
    fn titles_are_published_as_icccm_wm_name() {
        let Some(win) = hidden_test_window("café") else { return };
        assert_eq!(wm_name(&win), Some(("café".into(), "STRING".into())), "Latin-1 titles stay plain STRING");

        win.set_title("litty — Tiếng Việt ✓");
        let (text, encoding) = wm_name(&win).expect("WM_NAME is set");
        assert_eq!(text, "litty — Tiếng Việt ✓");
        assert_eq!(encoding, "COMPOUND_TEXT");

        win.set_title("vim ~/日本語.txt");
        assert_eq!(wm_name(&win).map(|(t, _)| t).as_deref(), Some("vim ~/日本語.txt"));
    }

    #[test]
    fn latin1_fallback_keeps_latin1_and_marks_the_rest() {
        assert_eq!(latin1_lossy("café ÿ"), b"caf\xe9 \xff");
        assert_eq!(latin1_lossy("Việt ✓"), b"Vi?t ?");
        assert_eq!(latin1_lossy(""), b"");
    }

    #[test]
    fn wm_state_requests_add_or_remove_the_atoms() {
        assert_eq!(wm_state_request(true, 303, 0), [1, 303, 0, 1, 0]);
        assert_eq!(wm_state_request(false, 303, 0), [0, 303, 0, 1, 0]);
    }

    /// The monitor is read from RandR: it holds the window, and its refresh
    /// rate comes from the mode (it was hard-coded to 1920x1080 at 60 Hz).
    #[test]
    fn current_monitor_holds_the_window() {
        let Some(win) = hidden_test_window("litty-monitor-test") else { return };
        let Some(monitor) = win.current_monitor(PhysicalSize::new(200, 100)) else {
            x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "no RandR on this X server");
            return;
        };
        let origin = win.origin();
        let (x, y) = (origin.x + 100, origin.y + 50);
        assert!(monitor.position.x <= x && x < monitor.position.x + monitor.size.width as i32, "{monitor:?}");
        assert!(monitor.position.y <= y && y < monitor.position.y + monitor.size.height as i32, "{monitor:?}");
        // Xvfb's only mode has no timings (dot clock 0), so no rate is
        // reported there; `monitor.rs` tests the timing math.
        assert!(monitor.refresh_rate_millihertz.is_none_or(|hz| hz > 0), "{monitor:?}");
    }

    /// Windows of several threads (tests run in parallel) query RandR while
    /// others close their displays. libXext keeps one process-wide record
    /// of displays per extension, so without the shared lock this corrupted
    /// the heap (`malloc(): smallbin double linked list corrupted`) in CI.
    #[test]
    fn monitors_are_queried_while_other_threads_close_their_displays() {
        const THREADS: usize = 8;
        const WINDOWS_PER_THREAD: usize = 40;
        let Some(probe) = hidden_test_window("litty-randr-race-probe") else { return };
        if probe.current_monitor(PhysicalSize::new(200, 100)).is_none() {
            x11_skip(std::env::var_os("LITTY_REQUIRE_X11").as_deref(), "no RandR on this X server");
            return;
        }
        drop(probe);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..WINDOWS_PER_THREAD {
                        let win = hidden_test_window("litty-randr-race-test").expect("X display went away");
                        assert!(win.current_monitor(PhysicalSize::new(200, 100)).is_some(), "no RandR monitor");
                    }
                });
            }
        });
    }

    /// ISSUE-025: a window moved by someone else (the window manager, or the
    /// user dragging its frame) must report where it is now, not where it
    /// was created, or a tab dropped on its tab bar misses it.
    #[test]
    fn root_position_follows_a_move_the_app_did_not_make() {
        /// `CWOverrideRedirect` value mask bit for `XChangeWindowAttributes`.
        const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;
        let Some(win) = hidden_test_window("litty-position-test") else { return };
        let created = win.origin();
        let (x, y) = (created.x + 37, created.y + 23);
        // Under a window manager (GNOME's Xwayland) the move would become a
        // ConfigureRequest that the manager applies after the query below;
        // override-redirect makes the server apply it at once, so the test
        // sees a finished move by "someone else" with or without a manager.
        let mut attrs = XSetWindowAttributes { override_redirect: 1, ..Default::default() };
        unsafe {
            (win.0.lib.XChangeWindowAttributes)(win.0.display, win.0.window, CW_OVERRIDE_REDIRECT, &mut attrs);
            (win.0.lib.XMoveWindow)(win.0.display, win.0.window, x, y);
        }
        assert_eq!(win.root_position(), Some(PhysicalPosition::new(x, y)));
    }

    /// Needs a window manager and shows a fullscreen window for a moment,
    /// so it only runs on request: `cargo test fullscreen -- --ignored`.
    #[test]
    #[ignore]
    fn set_fullscreen_is_reported_back_by_the_window_manager() {
        let Some(win) = hidden_test_window("litty-fullscreen-test") else { return };
        win.set_visible(true);
        let wait_for = |want: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut events = Vec::new();
            while std::time::Instant::now() < deadline {
                win.poll_events(&mut events);
                if events.iter().any(|e| matches!(e, WindowEvent::StateChanged { fullscreen, .. } if *fullscreen == want)) {
                    return true;
                }
                events.clear();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        };
        // Give the WM time to manage the new window before asking.
        std::thread::sleep(std::time::Duration::from_millis(300));
        win.set_fullscreen(true);
        assert!(wait_for(true), "window manager never reported fullscreen");
        win.set_fullscreen(false);
        assert!(wait_for(false), "window manager never left fullscreen");
    }

    /// Every window gets an input context: the one `XMODIFIERS` names, or
    /// Xlib's built-in one for dead keys and Compose.
    #[test]
    fn new_window_has_an_input_context() {
        let Some(win) = hidden_test_window("litty-xim-test") else { return };
        assert!(win.0.xim.lock().as_ref().is_some_and(XimContext::has_context));
    }

    /// Every call into the input method may reconnect it, not only
    /// filtering: the new context's events must be selected right away, or
    /// the first key reaches it without the events it asked for.
    #[test]
    fn a_reconnect_outside_filtering_selects_the_new_methods_events() {
        let Some(win) = hidden_test_window("litty-xim-reselect-test") else { return };
        let reopened = |win: &X11Window| win.0.xim.lock().as_mut().is_some_and(XimContext::take_reopened);
        win.0.xim.lock().as_mut().unwrap().mark_reopened();
        win.set_ime_allowed(true);
        assert!(!reopened(&win), "set_ime_allowed left the reconnect unselected");
        win.0.xim.lock().as_mut().unwrap().mark_reopened();
        let key: XKeyEvent = unsafe { std::mem::zeroed() };
        win.ime_commit(&key);
        assert!(!reopened(&win), "ime_commit left the reconnect unselected");
    }

    /// Keycode 0 carries input-method text, never a key: without composed
    /// text it is dropped instead of reaching the keymap as a bogus key.
    /// Pins Xlib's built-in method so the host's (e.g. ibus) cannot turn the
    /// injected press into preedit.
    #[test]
    fn keycode_zero_presses_are_not_keys() {
        let Some(win) = hidden_test_window_builtin_im("litty-keycode-zero-test") else { return };
        assert_keycode_zero_is_not_a_key(&win);
    }

    /// A keycode-0 press another client sends is not looked up. Xlib's
    /// built-in method would read a compose-tree entry it never initialised;
    /// the first window's tree sits in fresh zeroed pages, so the second
    /// window's, on reused heap, is the one that crashes. Both windows pin
    /// Xlib's built-in method, whatever method the host runs.
    #[test]
    fn a_window_after_a_closed_one_still_looks_up_text() {
        let Some(first) = hidden_test_window_builtin_im("litty-xim-first") else { return };
        drop(first);
        let Some(win) = hidden_test_window_builtin_im("litty-xim-second") else { return };
        assert_keycode_zero_is_not_a_key(&win);
    }

    /// A synthetic keycode-0 press reaches `Xutf8LookupString` and is no key;
    /// the press of keycode 38 after it is.
    fn assert_keycode_zero_is_not_a_key(win: &X11Window) {
        let lib = &win.0.lib;
        let send = |keycode: c_int| unsafe {
            let mut xev: XEvent = std::mem::zeroed();
            let key = &mut *(&mut xev as *mut XEvent).cast::<XKeyEvent>();
            key.type_ = 2; // KeyPress
            key.display = win.0.display;
            key.window = win.0.window;
            key.root = win.0.root;
            key.keycode = keycode;
            key.same_screen = 1;
            (lib.XSendEvent)(win.0.display, win.0.window, 1, 1, &mut xev); // KeyPressMask
        };
        // evdev KEY_A (30) + 8 marks the end of what was sent.
        send(0);
        send(38);
        unsafe { (lib.XFlush)(win.0.display) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut events = Vec::new();
        while !events.iter().any(|e| matches!(e, WindowEvent::Key(_))) && std::time::Instant::now() < deadline {
            win.poll_events(&mut events);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let keys: Vec<_> = events.iter().filter_map(|e| match e { WindowEvent::Key(k) => Some(k.physical), _ => None }).collect();
        assert_eq!(keys.len(), 1, "{events:?}");
    }
}

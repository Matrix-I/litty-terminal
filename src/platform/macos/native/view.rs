//! Native NSView subclass (`LittyView`) implementing `NSTextInputClient`
//! for full Vietnamese Telex/VNI and CJK IME support.

#![deny(clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::{Once, OnceLock};

use crate::platform::macos::objc::*;
use crate::platform::gui::{Ime, WindowEvent, WindowId};
use super::events::{convert_key_event, key_down_outcome, key_route, option_as_alt, KeyDownOutcome, KeyRoute};

static CLASS_REGISTERED: Once = Once::new();
static TAG_KEY: u8 = 0;
/// Length (UTF-16 units) of the view's marked text; 0 when nothing is being composed.
static MARKED_LEN_KEY: u8 = 0;
/// The text cursor's rect in view points, in an `NSMutableData` the view owns
/// (released with it); absent until `set_ime_area`.
static IME_AREA_KEY: u8 = 0;

/// What the input method did while `keyDown:` ran `interpretKeyEvents:`.
#[derive(Default)]
struct KeyDownState {
    /// `keyDown:` is running; `insertText:` outside it always comes from the input method.
    active: bool,
    /// There was marked text when the key arrived.
    composing_before: bool,
    /// Text inserted while nothing was being composed.
    inserted: Option<String>,
    /// `doCommandBySelector:` was called.
    command: bool,
    /// The input method committed a composition (started within this key or before it).
    committed: bool,
}

thread_local! {
    // AppKit sends every NSResponder / NSTextInputClient message on the main thread.
    static KEY_DOWN: RefCell<KeyDownState> = RefCell::new(KeyDownState::default());
}

/// The id of the window `view` belongs to, stored in its `tag` by `NativeWindow::create`.
///
/// # Safety
/// `view` is a live `LittyView`.
unsafe fn view_window_id(view: Id) -> WindowId {
    // SAFETY: view is a live LittyView per this fn's contract; its tag method returns NSInteger (q), read as usize of the same size.
    unsafe { WindowId::from_raw(msg_send!(view, c"tag"; -> usize) as u64) }
}

/// Length (UTF-16 units) of `view`'s marked text; 0 when none.
///
/// # Safety
/// `view` is a live Objective-C object.
unsafe fn marked_len(view: Id) -> usize {
    // SAFETY: view is live per this fn's contract; the key is a static's address, valid for the whole program; the stored value is a plain integer (see set_marked_len), never dereferenced.
    unsafe { objc_getAssociatedObject(view, &MARKED_LEN_KEY as *const u8 as *const c_void) as usize }
}

/// # Safety
/// `view` is a live Objective-C object.
unsafe fn set_marked_len(view: Id, len: usize) {
    // SAFETY: view is live per this fn's contract; the key is a static's address; ASSIGN stores the integer without retaining it, so it is never treated as an object.
    // OBJC_ASSOCIATION_ASSIGN (0): the value is a plain integer, not an object.
    unsafe { objc_setAssociatedObject(view, &MARKED_LEN_KEY as *const u8 as *const c_void, len as Id, 0) }
}

/// The rect last given to `set_ime_area`.
///
/// # Safety
/// `view` is a live Objective-C object.
unsafe fn ime_area(view: Id) -> Option<NSRect> {
    // SAFETY: view is live per this fn's contract; the key is a static's address; the only value stored under it is set_ime_area's NSMutableData of size_of::<NSRect>() bytes, read unaligned.
    unsafe {
        let data = objc_getAssociatedObject(view, &IME_AREA_KEY as *const u8 as *const c_void);
        if data.is_null() {
            return None;
        }
        Some(msg_send!(data, c"bytes"; -> *const NSRect).read_unaligned())
    }
}

/// Where the input method shows its candidates: `area` is the text cursor's
/// rect in `view`'s coordinates.
///
/// # Safety
/// `view` is a live `LittyView`, on the main thread.
pub(super) unsafe fn set_ime_area(view: Id, area: NSRect) {
    // SAFETY: view is live on the main thread per this fn's contract, which also meets marked_len's; dataWithLength: returns nil (checked) or an autoreleased NSMutableData of that many bytes, which RETAIN_NONATOMIC keeps until the view is freed, so mutableBytes has room for one NSRect (written unaligned); inputContext returns nil (checked) or a live NSTextInputContext, whose invalidateCharacterCoordinates takes no arguments and returns nothing.
    unsafe {
        let key = &IME_AREA_KEY as *const u8 as *const c_void;
        // The buffer is reused: this runs from the render loop on every cursor move.
        let mut data = objc_getAssociatedObject(view, key);
        if data.is_null() {
            let Some(data_cls) = class(c"NSMutableData") else { return };
            data = msg_send!(data_cls, c"dataWithLength:", std::mem::size_of::<NSRect>() => usize; -> Id);
            if data.is_null() {
                return;
            }
            // OBJC_ASSOCIATION_RETAIN_NONATOMIC (1): only the main thread touches it.
            objc_setAssociatedObject(view, key, data, 1);
        }
        msg_send!(data, c"mutableBytes"; -> *mut NSRect).write_unaligned(area);
        // The input method asks for the rect when a composition starts, so only
        // one already going on has to be told that it moved. AppKit allocates in
        // this call, and the cursor moves all the time in the render loop.
        if marked_len(view) == 0 {
            return;
        }
        let context = msg_send!(view, c"inputContext"; -> Id);
        if !context.is_null() {
            msg_send!(context, c"invalidateCharacterCoordinates");
        }
    }
}

/// Accept the text being composed in `view` as it is, and make the input method
/// forget it.
///
/// # Safety
/// `view` is a live `LittyView`, on the main thread.
unsafe fn accept_marked_text(view: Id) {
    // SAFETY: view is a live LittyView on the main thread per this fn's contract, which meets the contracts of view_window_id and discard_marked_text.
    unsafe {
        // The input method may answer the discard by calling the view back, so the
        // word is accepted first: a `setMarkedText:` with no text would empty the
        // preedit.
        emit_event(view_window_id(view), WindowEvent::Ime(Ime::Accept));
        discard_marked_text(view);
    }
}

/// Make the input method forget the text being composed in `view`, which the app
/// has taken or drops. Returns whether any was being composed.
///
/// # Safety
/// `view` is a live `LittyView`, on the main thread.
pub(super) unsafe fn discard_marked_text(view: Id) -> bool {
    // SAFETY: view is a live LittyView on the main thread per this fn's contract, meeting marked_len's and set_marked_len's contracts; inputContext returns nil (checked) or a live NSTextInputContext, whose discardMarkedText takes no arguments and returns nothing.
    unsafe {
        if marked_len(view) == 0 {
            return false;
        }
        // With no marked text left, an `unmarkText` in answer does nothing.
        set_marked_len(view, 0);
        let context = msg_send!(view, c"inputContext"; -> Id);
        if !context.is_null() {
            // As within a key press, `insertText:` then stores its text instead of
            // sending it; dropped here, or the word would be typed twice.
            KEY_DOWN.set(KeyDownState { active: true, ..KeyDownState::default() });
            msg_send!(context, c"discardMarkedText");
            KEY_DOWN.take();
        }
        true
    }
}

/// The text of an `NSString` or `NSAttributedString` passed by the input method.
///
/// # Safety
/// `string` is nil, or a live `NSString` or `NSAttributedString`.
unsafe fn input_text(string: Id) -> Option<String> {
    // SAFETY: nil returns early; responds_to reads respondsToSelector:'s BOOL through msg_send! as a signed char, so any non-zero value is YES; a live NSAttributedString answers string with an NSString, and an NSString is passed as is to ns_string_to_string.
    unsafe {
        if string.is_null() {
            return None;
        }
        if responds_to(string, c"string") {
            ns_string_to_string(msg_send!(string, c"string"; -> Id))
        } else {
            ns_string_to_string(string)
        }
    }
}

/// Length of `string` in UTF-16 units; 0 for nil.
///
/// # Safety
/// `string` is nil, or a live `NSString` or `NSAttributedString` (both answer `length`).
unsafe fn utf16_len(string: Id) -> usize {
    // SAFETY: nil returns early; length returns NSUInteger on both classes.
    unsafe {
        if string.is_null() {
            return 0;
        }
        msg_send!(string, c"length"; -> usize)
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct NSRange {
    pub location: usize,
    pub length: usize,
}

// `NSNotFound` is `NSIntegerMax`, also where it travels as an `NSUInteger`.
pub const NS_NOT_FOUND: usize = isize::MAX as usize;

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

    /// Deliver `event` to the callback; dropped while none is set.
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

/// Register `LittyView` subclass of `NSView` conforming to `NSTextInputClient`.
pub fn ensure_litty_view_class() {
    CLASS_REGISTERED.call_once(register_litty_view_class);
}

/// Only called through `CLASS_REGISTERED`, which runs it once.
fn register_litty_view_class() {
    // SAFETY: CLASS_REGISTERED's Once runs this fn once and blocks every other caller until it returns, so only one call allocates and registers LittyView and none uses it before objc_registerClassPair (the runtime functions are themselves thread-safe); cls is checked non-null; each method's type encoding matches its extern "C" fn signature (tag's q is read as usize of the same size; NSRange, NSPoint and NSRect are #[repr(C)] like their encodings); a nil NSTextInputClient protocol is checked.
    unsafe {
        let superclass = class(c"NSView").expect("NSView class exists");
        let cls = objc_allocateClassPair(superclass, c"LittyView".as_ptr(), 0);
        assert!(!cls.is_null(), "failed to allocate LittyView class");

        // acceptsFirstResponder -> YES
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn accepts_first_responder(_this: Id, _cmd: Id) -> bool {
            true
        }
        class_addMethod(cls, sel(c"acceptsFirstResponder"), accepts_first_responder as *const (), c"B@:".as_ptr() as *const _);

        // wantsUpdateLayer -> YES
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn wants_update_layer(_this: Id, _cmd: Id) -> bool {
            true
        }
        class_addMethod(cls, sel(c"wantsUpdateLayer"), wants_update_layer as *const (), c"B@:".as_ptr() as *const _);

        // isFlipped -> YES
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn is_flipped(_this: Id, _cmd: Id) -> bool {
            true
        }
        class_addMethod(cls, sel(c"isFlipped"), is_flipped as *const (), c"B@:".as_ptr() as *const _);

        // acceptsFirstMouse: -> YES (click-through on inactive window)
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn accepts_first_mouse(_this: Id, _cmd: Id, _event: Id) -> bool {
            true
        }
        class_addMethod(cls, sel(c"acceptsFirstMouse:"), accepts_first_mouse as *const (), c"B@:@".as_ptr() as *const _);

        // keyDown: runs the key through the input method (Telex, VNI, CJK, dead keys)
        // first; only a key it does not use reaches the terminal as `WindowEvent::Key`.
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn key_down(this: Id, _cmd: Id, event: Id) {
            // SAFETY: AppKit sends keyDown: on the main thread to a live LittyView with a live key-down NSEvent, meeting the contracts of view_window_id, marked_len, accept_marked_text and convert_key_event; the NSArray from arrayWithObject: is autoreleased (+0) and only passed on; a nil characters string gives None.
            unsafe {
                let id = view_window_id(this);
                let flags = msg_send!(event, c"modifierFlags"; -> usize);
                let composing_before = marked_len(this) > 0;
                let route = key_route(flags, option_as_alt(), composing_before);
                if route == KeyRoute::CommitThenDirect {
                    accept_marked_text(this);
                }
                if route != KeyRoute::InputMethod {
                    emit_event(id, WindowEvent::Key(convert_key_event(event, true)));
                    return;
                }
                KEY_DOWN.with(|k| {
                    *k.borrow_mut() = KeyDownState { active: true, composing_before, ..KeyDownState::default() };
                });
                if let Some(array_cls) = class(c"NSArray") {
                    let events = msg_send!(array_cls, c"arrayWithObject:", event => Id; -> Id);
                    msg_send!(this, c"interpretKeyEvents:", events => Id);
                }
                let state = KEY_DOWN.with(|k| std::mem::take(&mut *k.borrow_mut()));
                let characters = ns_string_to_string(msg_send!(event, c"characters"; -> Id));
                match key_down_outcome(
                    // A composition committed by this very key counts as one going on.
                    state.composing_before || state.committed,
                    marked_len(this) > 0,
                    state.inserted,
                    characters.as_deref(),
                    state.command,
                ) {
                    KeyDownOutcome::Key => emit_event(id, WindowEvent::Key(convert_key_event(event, true))),
                    KeyDownOutcome::Commit(text) => emit_event(id, WindowEvent::Ime(Ime::Commit(text))),
                    KeyDownOutcome::Nothing => {}
                }
            }
        }
        class_addMethod(cls, sel(c"keyDown:"), key_down as *const (), c"v@:@".as_ptr() as *const _);

        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn key_up(this: Id, _cmd: Id, event: Id) {
            // SAFETY: AppKit sends keyUp: on the main thread to a live LittyView with a live key-up NSEvent, meeting view_window_id's and convert_key_event's contracts.
            unsafe {
                emit_event(view_window_id(this), WindowEvent::Key(convert_key_event(event, false)));
            }
        }
        class_addMethod(cls, sel(c"keyUp:"), key_up as *const (), c"v@:@".as_ptr() as *const _);

        // - (void)doCommandBySelector:(SEL)selector: the key is an editing command, not
        // text. Implemented so NSResponder does not NSBeep() for unhandled commands.
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn do_command_by_selector(_this: Id, _cmd: Id, _selector: Id) {
            KEY_DOWN.with(|k| k.borrow_mut().command = true);
        }
        class_addMethod(cls, sel(c"doCommandBySelector:"), do_command_by_selector as *const (), c"v@::".as_ptr() as *const _);

        // Mouse responder stubs so AppKit delivers drags and clicks without beeping
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn mouse_event_stub(_this: Id, _cmd: Id, _event: Id) {}
        for sel_name in &[
            c"mouseDown:",
            c"mouseUp:",
            c"mouseMoved:",
            c"mouseDragged:",
            c"rightMouseDown:",
            c"rightMouseUp:",
            c"rightMouseDragged:",
            c"otherMouseDown:",
            c"otherMouseUp:",
            c"otherMouseDragged:",
            c"scrollWheel:",
        ] {
            class_addMethod(cls, sel(sel_name), mouse_event_stub as *const (), c"v@:@".as_ptr() as *const _);
        }

        // tag and setTag:
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn view_tag(this: Id, _cmd: Id) -> usize {
            // SAFETY: this is a live LittyView (the receiver of the message); the key is a static's address; ASSIGN stores the tag as a plain integer, never retained or dereferenced.
            unsafe {
                objc_getAssociatedObject(this, &TAG_KEY as *const u8 as *const std::ffi::c_void) as usize
            }
        }
        class_addMethod(cls, sel(c"tag"), view_tag as *const (), c"q@:".as_ptr() as *const _);

        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn view_set_tag(this: Id, _cmd: Id, tag: usize) {
            // SAFETY: this is a live LittyView (the receiver of the message); the key is a static's address; ASSIGN stores the tag as a plain integer, never retained or dereferenced.
            unsafe {
                objc_setAssociatedObject(this, &TAG_KEY as *const u8 as *const std::ffi::c_void, tag as Id, 0);
            }
        }
        class_addMethod(cls, sel(c"setTag:"), view_set_tag as *const (), c"v@:q".as_ptr() as *const _);

        // ---------------- NSTextInputClient protocol ----------------

        // - (BOOL)hasMarkedText
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn has_marked_text(this: Id, _cmd: Id) -> bool {
            // SAFETY: the input system sends NSTextInputClient messages on the main thread to a live LittyView, meeting marked_len's contract.
            unsafe { marked_len(this) > 0 }
        }
        class_addMethod(cls, sel(c"hasMarkedText"), has_marked_text as *const (), c"B@:".as_ptr() as *const _);

        // - (NSRange)markedRange
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn marked_range(this: Id, _cmd: Id) -> NSRange {
            // SAFETY: the input system sends NSTextInputClient messages on the main thread to a live LittyView, meeting marked_len's contract.
            match unsafe { marked_len(this) } {
                0 => NSRange { location: NS_NOT_FOUND, length: 0 },
                length => NSRange { location: 0, length },
            }
        }
        class_addMethod(cls, sel(c"markedRange"), marked_range as *const (), c"{_NSRange=QQ}@:".as_ptr() as *const _);

        // - (NSRange)selectedRange: the caret sits at the end of the marked text.
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn selected_range(this: Id, _cmd: Id) -> NSRange {
            // SAFETY: the input system sends NSTextInputClient messages on the main thread to a live LittyView, meeting marked_len's contract.
            match unsafe { marked_len(this) } {
                0 => NSRange { location: NS_NOT_FOUND, length: 0 },
                length => NSRange { location: length, length: 0 },
            }
        }
        class_addMethod(cls, sel(c"selectedRange"), selected_range as *const (), c"{_NSRange=QQ}@:".as_ptr() as *const _);

        // - (void)setMarkedText:(id)string selectedRange:(NSRange)selRange replacementRange:(NSRange)replacementRange
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn set_marked_text(this: Id, _cmd: Id, string: Id, _sel_range: NSRange, _replacement_range: NSRange) {
            // SAFETY: sent on the main thread to a live LittyView; string is nil, an NSString or an NSAttributedString (NSTextInputClient contract), meeting input_text's and utf16_len's contracts.
            unsafe {
                let text = input_text(string).unwrap_or_default();
                set_marked_len(this, if text.is_empty() { 0 } else { utf16_len(string) });
                emit_event(view_window_id(this), WindowEvent::Ime(Ime::Preedit(text)));
            }
        }
        class_addMethod(cls, sel(c"setMarkedText:selectedRange:replacementRange:"), set_marked_text as *const (), c"v@:@{_NSRange=QQ}{_NSRange=QQ}".as_ptr() as *const _);

        // - (void)unmarkText: the marked text is taken as if it had been inserted. An
        // input method that cancels a word empties the marked text first.
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn unmark_text(this: Id, _cmd: Id) {
            // SAFETY: sent on the main thread to a live LittyView, meeting marked_len's, set_marked_len's and view_window_id's contracts.
            unsafe {
                if marked_len(this) > 0 {
                    set_marked_len(this, 0);
                    // The key that did this is used up, like one that commits.
                    KEY_DOWN.with(|k| k.borrow_mut().committed = true);
                    emit_event(view_window_id(this), WindowEvent::Ime(Ime::Accept));
                }
            }
        }
        class_addMethod(cls, sel(c"unmarkText"), unmark_text as *const (), c"v@:".as_ptr() as *const _);

        // - (void)insertText:(id)string replacementRange:(NSRange)replacementRange
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn insert_text(this: Id, _cmd: Id, string: Id, _replacement_range: NSRange) {
            // SAFETY: sent on the main thread to a live LittyView; string is nil, an NSString or an NSAttributedString (NSTextInputClient contract), meeting input_text's contract.
            unsafe {
                let composing = marked_len(this) > 0;
                set_marked_len(this, 0);
                let Some(text) = input_text(string) else { return };
                // Typed text with no composition going on: `keyDown:` decides whether
                // it is the key's own text (a plain key) or a replacement.
                let plain = KEY_DOWN.with(|k| {
                    let mut k = k.borrow_mut();
                    let plain = k.active && !k.composing_before && !k.committed && !composing;
                    if plain {
                        k.inserted.get_or_insert_with(String::new).push_str(&text);
                    } else {
                        k.committed = true;
                    }
                    plain
                });
                if !plain {
                    emit_event(view_window_id(this), WindowEvent::Ime(Ime::Commit(text)));
                }
            }
        }
        class_addMethod(cls, sel(c"insertText:replacementRange:"), insert_text as *const (), c"v@:@{_NSRange=QQ}".as_ptr() as *const _);

        // - (NSArray *)validAttributesForMarkedText
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn valid_attributes(_this: Id, _cmd: Id) -> Id {
            // SAFETY: NSArray's array takes no arguments and returns an autoreleased (+0) empty array, which this method's convention requires.
            unsafe {
                let arr_cls = class(c"NSArray").unwrap();
                msg_send!(arr_cls, c"array"; -> Id)
            }
        }
        class_addMethod(cls, sel(c"validAttributesForMarkedText"), valid_attributes as *const (), c"@@:".as_ptr() as *const _);

        // - (NSAttributedString *)attributedSubstringForProposedRange:(NSRange)range actualRange:(NSRangePointer)actualRange
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn attributed_substring(_this: Id, _cmd: Id, _range: NSRange, _actual: *mut c_void) -> Id {
            std::ptr::null_mut()
        }
        class_addMethod(cls, sel(c"attributedSubstringForProposedRange:actualRange:"), attributed_substring as *const (), c"@@:{_NSRange=QQ}^v".as_ptr() as *const _);

        // - (NSUInteger)characterIndexForPoint:(NSPoint)point
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn character_index_for_point(_this: Id, _cmd: Id, _point: NSPoint) -> usize {
            NS_NOT_FOUND
        }
        class_addMethod(cls, sel(c"characterIndexForPoint:"), character_index_for_point as *const (), c"Q@:{CGPoint=dd}".as_ptr() as *const _);

        // - (NSRect)firstRectForCharacterRange:(NSRange)range actualRange:(NSRangePointer)actualRange
        // In screen coordinates. A terminal has one place where input goes, so every
        // range maps to the text cursor's cell; the window frame until one is set.
        /// # Safety
        /// Called by the Objective-C runtime on the main thread with a live `LittyView` receiver and the arguments its selector documents.
        unsafe extern "C" fn first_rect_for_character_range(this: Id, _cmd: Id, range: NSRange, actual: *mut NSRange) -> NSRect {
            // SAFETY: this is a live LittyView, meeting ime_area's contract; actual is NULL (checked by as_mut) or a writable NSRange (NSTextInputClient contract); a nil window is checked; frame, convertRect:toView: and convertRectToScreen: take and return NSRect, which msg_send! routes through objc_msgSend_stret on x86_64.
            unsafe {
                if let Some(actual) = actual.as_mut() {
                    *actual = range;
                }
                let win = msg_send!(this, c"window"; -> Id);
                if win.is_null() {
                    return NSRect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
                }
                let Some(area) = ime_area(this) else {
                    return msg_send!(win, c"frame"; -> NSRect);
                };
                // A nil view means window coordinates; AppKit handles the flipped axis.
                let in_window = msg_send!(this, c"convertRect:toView:", area => NSRect, std::ptr::null_mut() => Id; -> NSRect);
                msg_send!(win, c"convertRectToScreen:", in_window => NSRect; -> NSRect)
            }
        }
        class_addMethod(cls, sel(c"firstRectForCharacterRange:actualRange:"), first_rect_for_character_range as *const (), c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^v".as_ptr() as *const _);

        // Declaring the protocol is what makes `-[NSView inputContext]` create an
        // NSTextInputContext, so `interpretKeyEvents:` reaches the input method.
        let protocol = objc_getProtocol(c"NSTextInputClient".as_ptr());
        if !protocol.is_null() {
            class_addProtocol(cls, protocol);
        }

        objc_registerClassPair(cls);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn concurrent_callers_all_see_litty_view_registered() {
        // A caller that returns before registration finishes would hand out a class
        // objc_getClass cannot find yet.
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    start.wait();
                    ensure_litty_view_class();
                    assert!(class(c"LittyView").is_some(), "LittyView used before it was registered");
                });
            }
        });
    }

    type Seen = Arc<Mutex<Vec<(WindowId, WindowEvent)>>>;

    /// What the views of the tests send to the process-wide callback, which
    /// only one of them can set.
    fn sent_by_views() -> &'static Seen {
        static SEEN: OnceLock<Seen> = OnceLock::new();
        SEEN.get_or_init(|| recording_sink(&GLOBAL_EVENT_SINK))
    }

    /// The events of the view tagged `id`, as short names.
    fn sent_by(id: u64) -> Vec<String> {
        let seen = sent_by_views().lock().unwrap();
        let of_view = seen.iter().filter(|(window, _)| *window == WindowId::from_raw(id));
        of_view
            .map(|(_, event)| match event {
                WindowEvent::Ime(ime) => format!("{ime:?}"),
                WindowEvent::Key(key) => format!("Key({:?})", key.logical),
                other => format!("{other:?}"),
            })
            .collect()
    }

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
        // An event emitted while no callback is set is dropped, not kept for later.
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

    /// `discardMarkedText` of an input method that calls back into the view in
    /// every way that could lose the word or type it twice.
    unsafe extern "C" fn discard_with_callbacks(this: Id, _cmd: Id) {
        const NONE: NSRange = NSRange { location: NS_NOT_FOUND, length: 0 };
        // SAFETY: this is the LittyView subclass instance of the test, which implements the three selectors with these signatures; the strings are live autoreleased NSStrings.
        unsafe {
            msg_send!(this, c"unmarkText");
            msg_send!(this, c"insertText:replacementRange:", ns_string("chào").unwrap() => Id, NONE => NSRange);
            msg_send!(this, c"setMarkedText:selectedRange:replacementRange:", ns_string("").unwrap() => Id, NONE => NSRange, NONE => NSRange);
        }
    }

    /// `NSNotFound` is `NSIntegerMax` (NSObjCRuntime.h), not `NSUIntegerMax`.
    #[test]
    fn a_view_with_no_marked_text_answers_ns_not_found() {
        ensure_litty_view_class();
        let not_found = isize::MAX as usize;
        autoreleasepool(|| {
            // SAFETY: the class pair is registered once, by this test only; the instance is never initialized as an NSView, only receives messages that read no NSView state, and is never released. The return types match the methods' type encodings.
            unsafe {
                let cls = objc_allocateClassPair(class(c"LittyView").unwrap(), c"LittyViewWithoutText".as_ptr(), 0);
                objc_registerClassPair(cls);
                let view = msg_send!(cls, c"alloc"; -> Id);
                assert_eq!(msg_send!(view, c"markedRange"; -> NSRange).location, not_found, "markedRange");
                assert_eq!(msg_send!(view, c"selectedRange"; -> NSRange).location, not_found, "selectedRange");
                let index = msg_send!(view, c"characterIndexForPoint:", NSPoint { x: 0.0, y: 0.0 } => NSPoint; -> usize);
                assert_eq!(index, not_found, "characterIndexForPoint:");
            }
        });
    }

    unsafe extern "C" fn own_input_context(this: Id, _cmd: Id) -> Id {
        this
    }

    /// An instance, tagged `id`, of a new `LittyView` subclass `name` that is its
    /// own input context and answers its discard as `discard_with_callbacks`.
    ///
    /// # Safety
    /// `name` is used once per process. The instance stands in for a view: it is
    /// never initialized as an NSView, so it takes only messages LittyView or the
    /// subclass implement without touching NSView state, and is never released.
    unsafe fn view_answering_discard(name: &std::ffi::CStr, id: usize) -> Id {
        ensure_litty_view_class();
        // SAFETY: the class pair is registered once per this fn's contract; each method has the C signature of its type encoding; setTag: only sets an associated object.
        unsafe {
            let cls = objc_allocateClassPair(class(c"LittyView").unwrap(), name.as_ptr(), 0);
            class_addMethod(cls, sel(c"inputContext"), own_input_context as *const (), c"@@:".as_ptr() as *const _);
            class_addMethod(cls, sel(c"discardMarkedText"), discard_with_callbacks as *const (), c"v@:".as_ptr() as *const _);
            objc_registerClassPair(cls);
            let view = msg_send!(cls, c"alloc"; -> Id);
            msg_send!(view, c"setTag:", id => usize);
            view
        }
    }

    /// Compose "chào" in `view`, as Telex does.
    ///
    /// # Safety
    /// `view` is a live `LittyView`.
    unsafe fn compose(view: Id) {
        let range = NSRange { location: 0, length: 0 };
        // SAFETY: view is live per this fn's contract; the signature matches the method.
        unsafe {
            msg_send!(view, c"setMarkedText:selectedRange:replacementRange:", ns_string("chào").unwrap() => Id, range => NSRange, range => NSRange);
        }
    }

    #[test]
    fn accepting_a_composition_survives_an_input_method_that_answers_the_discard() {
        sent_by_views();
        autoreleasepool(|| {
            // SAFETY: the name is used by this test only; the view is live.
            unsafe {
                let view = view_answering_discard(c"LittyViewAnsweringDiscard", 101);
                compose(view);
                accept_marked_text(view);
                assert_eq!(marked_len(view), 0);
            }
        });
        assert_eq!(sent_by(101), ["Preedit(\"chào\")", "Accept", "Preedit(\"\")"]);
        assert!(KEY_DOWN.with(|k| !k.borrow().active && k.borrow().inserted.is_none()), "the guard is dropped");
    }

    /// An autoreleased key-down event.
    fn key_down_event(flags: usize, text: &str, key_code: u16) -> Id {
        // SAFETY: the selector has the signature Apple documents, its strings are live autoreleased NSStrings and a nil context is allowed.
        let event = unsafe {
            msg_send!(
                class(c"NSEvent").unwrap(),
                c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                10usize => usize, // NSEventTypeKeyDown
                NSPoint { x: 0.0, y: 0.0 } => NSPoint,
                flags => usize,
                0.0f64 => f64,
                0isize => isize,
                std::ptr::null_mut::<c_void>() => Id,
                ns_string(text).unwrap() => Id,
                ns_string(text).unwrap() => Id,
                0i8 => i8,
                key_code => u16
                ; -> Id
            )
        };
        assert!(!event.is_null(), "AppKit built no key event");
        event
    }

    /// Send `insertText:` with `text` to `view`.
    ///
    /// # Safety
    /// `view` is a live `LittyView`.
    unsafe fn insert(view: Id, text: &str) {
        let range = NSRange { location: NS_NOT_FOUND, length: 0 };
        // SAFETY: view is live per this fn's contract; the signature matches the method.
        unsafe { msg_send!(view, c"insertText:replacementRange:", ns_string(text).unwrap() => Id, range => NSRange) }
    }

    /// `unmarkText` takes the marked text as if it had been inserted
    /// (NSTextInputClient), but only text that is still marked.
    #[test]
    fn unmark_text_accepts_the_marked_text_once() {
        const WORD: &str = "Preedit(\"chào\")";
        sent_by_views();
        autoreleasepool(|| {
            // SAFETY: the name is used by this test only; the view is live, and every message is one LittyView or the subclass implements.
            unsafe {
                let view = view_answering_discard(c"LittyViewUnmarking", 103);
                let sent = |act: &dyn Fn()| {
                    let before = sent_by(103).len();
                    act();
                    msg_send!(view, c"unmarkText");
                    assert_eq!(marked_len(view), 0);
                    sent_by(103).split_off(before)
                };
                assert_eq!(sent(&|| ()), [""; 0], "nothing marked");
                assert_eq!(sent(&|| compose(view)), [WORD, "Accept"]);
                assert_eq!(sent(&|| ()), [""; 0], "a second unmarkText");
                let inserted = sent(&|| {
                    compose(view);
                    insert(view, "chào");
                });
                assert_eq!(inserted, [WORD, "Commit(\"chào\")"], "insertText: took the word");
                let cancelled = sent(&|| {
                    compose(view);
                    let range = NSRange { location: 0, length: 0 };
                    msg_send!(view, c"setMarkedText:selectedRange:replacementRange:", ns_string("").unwrap() => Id, range => NSRange, range => NSRange);
                });
                assert_eq!(cancelled, [WORD, "Preedit(\"\")"], "Escape or backspace emptied the word");
                let discarded = sent(&|| {
                    compose(view);
                    assert!(discard_marked_text(view));
                });
                assert_eq!(discarded, [WORD, "Preedit(\"\")"], "the app took or dropped the word");
            }
        });
    }

    /// `interpretKeyEvents:` of an input method that composes and unmarks a word
    /// within one key, then inserts what the key itself types: "." only.
    unsafe extern "C" fn compose_and_unmark(this: Id, _cmd: Id, events: Id) {
        // SAFETY: this is the LittyView subclass instance of the test; events is the live, non-empty NSArray of keyDown:.
        unsafe {
            compose(this);
            msg_send!(this, c"unmarkText");
            let event = msg_send!(events, c"objectAtIndex:", 0usize => usize; -> Id);
            if ns_string_to_string(msg_send!(event, c"characters"; -> Id)).as_deref() == Some(".") {
                insert(this, ".");
            }
        }
    }

    #[test]
    fn a_word_unmarked_within_its_first_key_is_not_followed_by_the_key() {
        sent_by_views();
        autoreleasepool(|| {
            ensure_litty_view_class();
            // SAFETY: the class pair is registered once, by this test only; the method has the C signature of its type encoding. The instance stands in for a view as in view_answering_discard.
            unsafe {
                let cls = objc_allocateClassPair(class(c"LittyView").unwrap(), c"LittyViewUnmarkingInKey".as_ptr(), 0);
                class_addMethod(cls, sel(c"interpretKeyEvents:"), compose_and_unmark as *const (), c"v@:@".as_ptr() as *const _);
                objc_registerClassPair(cls);
                let view = msg_send!(cls, c"alloc"; -> Id);
                msg_send!(view, c"setTag:", 104usize => usize);
                msg_send!(view, c"keyDown:", key_down_event(0, "o", 31) => Id);
                assert_eq!(sent_by(104), ["Preedit(\"chào\")", "Accept"]);
                msg_send!(view, c"keyDown:", key_down_event(0, ".", 47) => Id);
                assert_eq!(sent_by(104)[2..], ["Preedit(\"chào\")", "Accept", "Commit(\".\")"]);
            }
        });
    }

    /// The word goes out once, before the paste.
    #[test]
    fn cmd_v_while_composing_accepts_the_word_then_sends_the_key() {
        sent_by_views();
        autoreleasepool(|| {
            // SAFETY: the name is used by this test only; the view and the event are live.
            unsafe {
                let view = view_answering_discard(c"LittyViewTakingCmdV", 102);
                compose(view);
                let event = key_down_event(super::super::events::MODIFIER_COMMAND, "v", 9);
                msg_send!(view, c"keyDown:", event => Id);
            }
        });
        assert_eq!(sent_by(102), ["Preedit(\"chào\")", "Accept", "Preedit(\"\")", "Key(Character(\"v\"))"]);
    }

    static INVALIDATIONS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn count_invalidation(_this: Id, _cmd: Id) {
        INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn the_input_method_is_told_about_a_new_area_only_while_composing() {
        ensure_litty_view_class();
        autoreleasepool(|| {
            // SAFETY: the class pair is registered once, by this test only; each method has the C signature of its type encoding. The instance stands in for a view: it is never initialized as an NSView, only receives messages this subclass implements and carries associated objects, and is never released. Marked text is set directly, so no event reaches the process-wide callback.
            unsafe {
                let cls = objc_allocateClassPair(class(c"LittyView").unwrap(), c"LittyViewCountingInvalidations".as_ptr(), 0);
                class_addMethod(cls, sel(c"inputContext"), own_input_context as *const (), c"@@:".as_ptr() as *const _);
                class_addMethod(cls, sel(c"invalidateCharacterCoordinates"), count_invalidation as *const (), c"v@:".as_ptr() as *const _);
                objc_registerClassPair(cls);
                let view = msg_send!(cls, c"alloc"; -> Id);
                let count = || INVALIDATIONS.load(Ordering::Relaxed);
                let area = |x| NSRect { x, y: 2.0, w: 9.0, h: 18.0 };

                set_ime_area(view, area(1.0));
                assert_eq!(count(), 0, "nothing is being composed");
                assert_eq!(ime_area(view).map(|a| a.x), Some(1.0), "stored all the same");

                set_marked_len(view, 2);
                set_ime_area(view, area(10.0));
                assert_eq!(count(), 1);
                set_ime_area(view, area(19.0));
                assert_eq!(count(), 2);
                assert_eq!(ime_area(view).map(|a| a.x), Some(19.0));

                set_marked_len(view, 0);
                set_ime_area(view, area(28.0));
                assert_eq!(count(), 2, "the composition ended");
            }
        });
    }
}

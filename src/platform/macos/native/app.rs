//! Native macOS Application and Event Loop implementation.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

use parking_lot::Mutex;

use crate::platform::gui::{EventHandler, EventProxy, Flow, LoopCtx, WindowEvent, WindowId};
use crate::platform::macos::objc::*;
use super::events::{convert_key_event, process_ns_event, MODIFIER_COMMAND};
use super::view::{ensure_litty_view_class, set_event_callback};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopWakeUp(rl: *mut c_void);
    fn CFRunLoopObserverCreate(
        allocator: *const c_void,
        activities: usize,
        repeats: bool,
        order: isize,
        callout: unsafe extern "C" fn(*mut c_void, usize, *mut c_void),
        context: *mut CFRunLoopObserverContext,
    ) -> *mut c_void;
    fn CFRunLoopAddObserver(rl: *mut c_void, observer: *mut c_void, mode: *const c_void);
    fn CFRunLoopObserverInvalidate(observer: *mut c_void);
    fn CFRelease(cf: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

#[repr(C)]
struct CFRunLoopObserverContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

/// `kCFRunLoopBeforeWaiting`: the run loop has handled its sources and is about to sleep.
const CF_RUN_LOOP_BEFORE_WAITING: usize = 1 << 5;

thread_local! {
    /// Windows of ours in a live resize. AppKit runs the drag in a tracking loop
    /// nested inside `sendEvent:`, so our loop does not cycle until the mouse is
    /// released; while this is non-zero a run-loop observer runs the handlers.
    static LIVE_RESIZES: Cell<u32> = const { Cell::new(0) };
}

/// A window began a live resize (`windowWillStartLiveResize:`).
pub fn live_resize_started() {
    LIVE_RESIZES.with(|n| n.set(n.get() + 1));
}

/// A window ended a live resize (`windowDidEndLiveResize:`).
pub fn live_resize_ended() {
    LIVE_RESIZES.with(|n| n.set(n.get().saturating_sub(1)));
}

/// Run `f` on the handler when a live resize holds our loop inside AppKit's
/// tracking loop and no handler call is already in progress (the observer can
/// fire while a handler call spins the run loop). Returns whether it ran.
fn pump_live<H>(handler: &RefCell<H>, f: impl FnOnce(&mut H)) -> bool {
    if LIVE_RESIZES.with(Cell::get) == 0 {
        return false;
    }
    let Ok(mut h) = handler.try_borrow_mut() else { return false };
    f(&mut h);
    true
}

/// A function and the handler it takes, for `terminate:`.
type TerminateHook = (unsafe fn(*const c_void), *const c_void);

thread_local! {
    /// Set while `run_native` owns the handler.
    static TERMINATE_HOOK: Cell<Option<TerminateHook>> = const { Cell::new(None) };
}

/// Call the handler's `exiting` for a `terminate:`, which ends the process
/// without returning to `run_native`. Skipped while a handler call is running.
pub(crate) fn run_terminate_hook() {
    if let Some((hook, handler)) = TERMINATE_HOOK.take() {
        // SAFETY: `run_native` clears the hook before it drops the handler.
        unsafe { hook(handler) }
    }
}

/// # Safety
/// `handler` must point to a live `RefCell<H>`.
unsafe fn exit_handler<T: 'static, H: EventHandler<T>>(handler: *const c_void) {
    // SAFETY: the caller's contract.
    let handler = unsafe { &*(handler as *const RefCell<H>) };
    if let Ok(mut h) = handler.try_borrow_mut() {
        h.exiting();
    }
}

/// What the live-resize observer needs to run the handlers; lives on
/// `run_native`'s stack for as long as the observer is registered.
struct LivePump<'a, 'b, T, H> {
    handler: &'a RefCell<H>,
    loop_ctx: &'a LoopCtx<'b>,
    events: &'a UserEvents<T>,
}

unsafe extern "C" fn live_pump_callout<T: 'static, H: EventHandler<T>>(_observer: *mut c_void, _activity: usize, info: *mut c_void) {
    // SAFETY: `info` is the `LivePump` registered by `LiveResizeObserver::add`,
    // which outlives the observer.
    let pump = unsafe { &*(info as *const LivePump<'_, '_, T, H>) };
    // AppKit's resize tracking loop, not our wait, woke this cycle.
    pump_live(pump.handler, |h| {
        if run_handlers(h, pump.loop_ctx, pump.events, false) {
            // The tracking loop is about to sleep: have it cycle again.
            wakeup_main_loop();
        }
    });
}

/// The registered live-resize observer; invalidated and released on drop.
struct LiveResizeObserver(*mut c_void);

impl LiveResizeObserver {
    /// # Safety
    /// `pump` must outlive the returned observer.
    unsafe fn add<T: 'static, H: EventHandler<T>>(pump: &LivePump<'_, '_, T, H>) -> Option<Self> {
        let mut context = CFRunLoopObserverContext {
            version: 0,
            info: pump as *const LivePump<'_, '_, T, H> as *mut c_void,
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        unsafe {
            let observer = CFRunLoopObserverCreate(
                std::ptr::null(),
                CF_RUN_LOOP_BEFORE_WAITING,
                true,
                0,
                live_pump_callout::<T, H>,
                &mut context,
            );
            if observer.is_null() {
                return None;
            }
            // Common modes include the event-tracking mode AppKit's resize loop runs in.
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, kCFRunLoopCommonModes);
            Some(Self(observer))
        }
    }
}

impl Drop for LiveResizeObserver {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live observer this value owns.
        unsafe {
            CFRunLoopObserverInvalidate(self.0);
            CFRelease(self.0);
        }
    }
}

/// Wake the main loop. Called from PTY reader threads through
/// `EventProxy::send_event`, so the autoreleased wake-up event needs a pool
/// of its own (TD-6).
pub fn wakeup_main_loop() {
    autoreleasepool(|| unsafe {
        if let Some(app) = shared_application()
            && let Some(dummy) = wakeup_event() {
            msg_send!(app, c"postEvent:atStart:", dummy => Id, false => bool);
        }
        let main_loop = CFRunLoopGetMain();
        if !main_loop.is_null() {
            CFRunLoopWakeUp(main_loop);
        }
    })
}

/// An autoreleased `NSEventTypeApplicationDefined` event.
fn wakeup_event() -> Option<Id> {
    // SAFETY: the selector's signature matches the arguments sent.
    unsafe {
        let dummy = msg_send!(
            class(c"NSEvent")?,
            c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
            15usize => usize, // NSEventTypeApplicationDefined
            NSPoint { x: 0.0, y: 0.0 } => NSPoint,
            0usize => usize,
            0.0f64 => f64,
            0isize => isize,
            std::ptr::null_mut::<c_void>() => Id,
            0isize => isize,
            0isize => isize,
            0isize => isize
            ; -> Id
        );
        (!dummy.is_null()).then_some(dummy)
    }
}

static PENDING_REDRAWS: Mutex<Vec<WindowId>> = Mutex::new(Vec::new());
static PENDING_EVENTS: Mutex<Vec<(WindowId, WindowEvent)>> = Mutex::new(Vec::new());

pub fn request_redraw(id: WindowId) {
    let mut guard = PENDING_REDRAWS.lock();
    if !guard.contains(&id) {
        guard.push(id);
    }
    drop(guard);
    wakeup_main_loop();
}

pub fn queue_event(id: WindowId, event: WindowEvent) {
    PENDING_EVENTS.lock().push((id, event));
    wakeup_main_loop();
}

pub struct NativeLoopCtx {
    exit_flag: AtomicBool,
    flow_mode: AtomicU8, // FLOW_WAIT, FLOW_POLL or FLOW_WAIT_UNTIL
    until_instant: Mutex<Option<Instant>>,
}

impl NativeLoopCtx {
    pub fn new() -> Self {
        Self {
            exit_flag: AtomicBool::new(false),
            flow_mode: AtomicU8::new(0),
            until_instant: Mutex::new(None),
        }
    }

    pub fn exit(&self) {
        self.exit_flag.store(true, Ordering::SeqCst);
        wakeup_main_loop();
    }

    pub fn set_flow(&self, flow: Flow) {
        match flow {
            Flow::Wait => {
                self.flow_mode.store(FLOW_WAIT, Ordering::SeqCst);
                *self.until_instant.lock() = None;
            }
            Flow::Poll => {
                self.flow_mode.store(FLOW_POLL, Ordering::SeqCst);
                *self.until_instant.lock() = None;
            }
            Flow::WaitUntil(t) => {
                self.flow_mode.store(FLOW_WAIT_UNTIL, Ordering::SeqCst);
                *self.until_instant.lock() = Some(t);
            }
        }
    }
}

/// `NativeLoopCtx::flow_mode` values, one per `Flow`.
const FLOW_WAIT: u8 = 0;
const FLOW_POLL: u8 = 1;
const FLOW_WAIT_UNTIL: u8 = 2;

/// Whether the wait that just ended reached its `Flow::WaitUntil` deadline,
/// which the next cycle reports as `timer_fired` (cursor blink, settles).
fn deadline_reached(flow_mode: u8, deadline: Option<Instant>, now: Instant) -> bool {
    flow_mode == FLOW_WAIT_UNTIL && deadline.is_some_and(|t| t <= now)
}

/// How long the loop waits for the next AppKit event.
#[derive(Debug, PartialEq)]
enum EventWait {
    /// Take only what is already there.
    No,
    Until(Instant),
    Forever,
}

/// The wait after a cycle's handlers ran. `leftover` work (user events, view
/// events, redraws) starts the next cycle at once, and so does `exiting`: a
/// nested AppKit loop (an alert) may have consumed the wake-up event any of
/// them posted, and an exit that waits leaves the caller of `litty -e` without
/// its status.
fn event_wait(flow_mode: u8, deadline: Option<Instant>, leftover: bool, exiting: bool, now: Instant) -> EventWait {
    if leftover || exiting {
        return EventWait::No;
    }
    match (flow_mode, deadline) {
        (FLOW_POLL, _) => EventWait::No,
        (FLOW_WAIT_UNTIL, Some(t)) if t <= now => EventWait::No,
        (FLOW_WAIT_UNTIL, Some(t)) => EventWait::Until(t),
        _ => EventWait::Forever,
    }
}

/// NSEventType values used by the loop.
const NS_EVENT_LEFT_MOUSE_DOWN: usize = 1;
const NS_EVENT_RIGHT_MOUSE_DRAGGED: usize = 7;
const NS_EVENT_OTHER_MOUSE_DRAGGED: usize = 27;
const NS_EVENT_KEY_DOWN: usize = 10;
const NS_EVENT_KEY_UP: usize = 11;
const NS_EVENT_APPLICATION_DEFINED: usize = 15;

/// Hand `WindowEvent`s queued by view and window-delegate callbacks to `handler`,
/// keeping the queue's buffer so steady input does not allocate.
fn deliver_pending_events<T: 'static, H: EventHandler<T>>(handler: &mut H, loop_ctx: &LoopCtx) {
    let mut batch = std::mem::take(&mut *PENDING_EVENTS.lock());
    if batch.is_empty() {
        return;
    }
    for (id, ev) in batch.drain(..) {
        handler.window_event(loop_ctx, id, ev);
    }
    let mut queue = PENDING_EVENTS.lock();
    if queue.is_empty() {
        *queue = batch;
    }
}

/// The window an event belongs to: its own, or for a pointer event generated over
/// no window of ours (e.g. `mouseMoved` outside the key window), the window under it.
unsafe fn event_window(app: Id, event: Id, event_type: usize) -> Id {
    unsafe {
        let win = msg_send!(event, c"window"; -> Id);
        // LeftMouseDown (1) through RightMouseDragged (7) include MouseMoved (5).
        let is_pointer = (NS_EVENT_LEFT_MOUSE_DOWN..=NS_EVENT_RIGHT_MOUSE_DRAGGED).contains(&event_type)
            || event_type == NS_EVENT_OTHER_MOUSE_DRAGGED;
        if !win.is_null() || !is_pointer {
            return win;
        }
        let Some(win_cls) = class(c"NSWindow") else { return win };
        // Windowless events carry screen coordinates in `locationInWindow`.
        let loc = msg_send!(event, c"locationInWindow"; -> NSPoint);
        let number = msg_send!(win_cls, c"windowNumberAtPoint:belowWindowWithWindowNumber:", loc => NSPoint, 0isize => isize; -> isize);
        if number <= 0 {
            return win;
        }
        msg_send!(app, c"windowWithWindowNumber:", number => isize; -> Id)
    }
}

/// The id of `win` when it is one of ours (its content view is a tagged `LittyView`).
unsafe fn litty_window_id(win: Id) -> Option<WindowId> {
    unsafe {
        if win.is_null() {
            return None;
        }
        let view = msg_send!(win, c"contentView"; -> Id);
        if view.is_null() {
            return None;
        }
        let tag = msg_send!(view, c"tag"; -> usize);
        (tag != 0).then(|| WindowId::from_raw(tag as u64))
    }
}

/// Deliver one `NSEvent`: pointer and modifier events go straight to `handler`;
/// every event then goes through AppKit, which runs key events through the menu's
/// key equivalents and `LittyView`'s input method. Whatever the view and delegate
/// queued is delivered before the next event, so input keeps its order.
/// The handler is borrowed only around each call into it, never across `sendEvent:`,
/// which may run a live resize whose observer borrows it.
unsafe fn dispatch_event<T: 'static, H: EventHandler<T>>(app: Id, event: Id, handler: &RefCell<H>, loop_ctx: &LoopCtx) {
    unsafe {
        let event_type = msg_send!(event, c"type"; -> usize);
        if event_type == NS_EVENT_APPLICATION_DEFINED {
            // Wake-up only: the loop then delivers redraws and user events.
            return;
        }
        if event_type == NS_EVENT_KEY_UP && msg_send!(event, c"modifierFlags"; -> usize) & MODIFIER_COMMAND != 0 {
            // NSApplication never forwards a Cmd key-up to the key window.
            let win = msg_send!(event, c"window"; -> Id);
            if let Some(id) = litty_window_id(win) {
                handler.borrow_mut().window_event(loop_ctx, id, WindowEvent::Key(convert_key_event(event, false)));
            }
            return;
        }
        if event_type != NS_EVENT_KEY_DOWN && event_type != NS_EVENT_KEY_UP {
            // What the input method did while the loop waited comes first: its
            // commit must not land in the pane this event is about to select.
            deliver_pending_events(&mut *handler.borrow_mut(), loop_ctx);
            let win = event_window(app, event, event_type);
            if let Some(id) = litty_window_id(win) {
                let view = msg_send!(win, c"contentView"; -> Id);
                let scale = msg_send!(win, c"backingScaleFactor"; -> f64);
                let mut h = handler.borrow_mut();
                process_ns_event(event, win, view, scale, |wev| {
                    h.window_event(loop_ctx, id, wev);
                });
            }
        }
        msg_send!(app, c"sendEvent:", event => Id);
        msg_send!(app, c"updateWindows");
        deliver_pending_events(&mut *handler.borrow_mut(), loop_ctx);
    }
}

/// The user events sent through the `EventProxy`.
struct UserEvents<T> {
    rx: Receiver<T>,
    /// Taken from `rx` but not delivered yet; its buffer is reused, so a
    /// cycle does not allocate. Borrowed only while the handler is, which
    /// keeps the live-resize pump out.
    queued: RefCell<Vec<T>>,
}

impl<T> UserEvents<T> {
    fn new(rx: Receiver<T>) -> Self {
        Self { rx, queued: RefCell::new(Vec::new()) }
    }

    /// Deliver the user events queued when the cycle starts; ones sent while
    /// they run wait for the next cycle. A PTY wake-up re-arms its waker
    /// before rendering, and output during the render queues another:
    /// draining until the channel was empty rendered back to back while a
    /// pane streamed output, and AppKit's events (keys, Ctrl+C) waited.
    fn deliver_queued(&self, mut deliver: impl FnMut(T)) {
        let mut queued = self.queued.borrow_mut();
        queued.extend(self.rx.try_iter());
        for event in queued.drain(..) {
            deliver(event);
        }
    }

    /// Whether events were sent since the last `deliver_queued`.
    fn has_queued(&self) -> bool {
        let mut queued = self.queued.borrow_mut();
        queued.extend(self.rx.try_iter());
        !queued.is_empty()
    }
}

/// Deliver the redraws requested so far; ones requested while they run wait for
/// the next cycle.
fn deliver_redraws(pending: &Mutex<Vec<WindowId>>, mut deliver: impl FnMut(WindowId)) {
    // Kept between cycles, so a frame does not allocate; at most one id per
    // window. Taken out while in use: a nested call would get an empty one.
    thread_local! {
        static BATCH: std::cell::Cell<Vec<WindowId>> = const { std::cell::Cell::new(Vec::new()) };
    }
    let mut batch = BATCH.take();
    batch.append(&mut pending.lock());
    for id in batch.drain(..) {
        deliver(id);
    }
    BATCH.set(batch);
}

/// One loop cycle's handler work, before the loop waits for the next event.
/// It has a pool of its own: what it autoreleases (a closed window's view and
/// layer, which pin its last full-size drawable) would otherwise live in the
/// cycle pool until the next event, and with no window left that may never come.
/// `timer_fired` when the wait before this cycle reached its deadline.
/// Returns whether user events, view events or redraws are left for the next
/// cycle, which must then start without waiting: a handler that ran a nested
/// AppKit loop (an alert) may have consumed their wake-up event there. This
/// cannot spin on a covered window: its redraw is taken from the queue and
/// dropped, not asked for again.
#[must_use]
fn run_handlers<T: 'static, H: EventHandler<T>>(handler: &mut H, loop_ctx: &LoopCtx, events: &UserEvents<T>, timer_fired: bool) -> bool {
    let mut more = false;
    autoreleasepool(|| more = run_handlers_unpooled(handler, loop_ctx, events, timer_fired));
    more
}

fn run_handlers_unpooled<T: 'static, H: EventHandler<T>>(handler: &mut H, loop_ctx: &LoopCtx, events: &UserEvents<T>, timer_fired: bool) -> bool {
    // 1. Deliver pending view/window events: a commit that the input method sent
    // while the loop waited must not land in the pane a user event selects.
    deliver_pending_events(handler, loop_ctx);

    // 2. Process user events from proxy, then the view/window events they caused
    events.deliver_queued(|user_ev| handler.user_event(loop_ctx, user_ev));
    deliver_pending_events(handler, loop_ctx);

    handler.cycle_started(timer_fired);

    // 3. Deliver pending redraws
    deliver_redraws(&PENDING_REDRAWS, |id| handler.window_event(loop_ctx, id, WindowEvent::RedrawRequested));

    handler.about_to_wait(loop_ctx);

    events.has_queued() || !PENDING_EVENTS.lock().is_empty() || !PENDING_REDRAWS.lock().is_empty()
}

pub fn run_native<T: 'static, H: EventHandler<T>>(make: impl FnOnce(EventProxy<T>) -> H) {
    ensure_litty_view_class();

    unsafe {
        let app = shared_application().expect("NSApplication");
        // Set activation policy to Regular (dock icon, window focus)
        msg_send!(app, c"setActivationPolicy:", 0isize => isize);
        if let Err(error) = crate::platform::init_notifications()
            && error.kind() != std::io::ErrorKind::Unsupported {
            eprintln!("litty: native notification setup failed: {}", error.kind());
        }

        let (tx, rx): (Sender<T>, Receiver<T>) = channel();
        let proxy = EventProxy::from_native(tx);
        let events = UserEvents::new(rx);
        let handler = RefCell::new(make(proxy));
        TERMINATE_HOOK.set(Some((exit_handler::<T, H>, &handler as *const RefCell<H> as *const c_void)));
        msg_send!(app, c"finishLaunching");

        set_event_callback(|id, ev| {
            queue_event(id, ev);
        });

        let native_ctx = NativeLoopCtx::new();
        let loop_ctx = LoopCtx::from_native(&native_ctx);
        // `resumed` creates the first window outside the loop's per-cycle pools:
        // without a pool of its own, everything it autoreleases leaks, leaving
        // that NSWindow with hundreds of retains it can never shed.
        autoreleasepool(|| handler.borrow_mut().resumed(&loop_ctx));
        // Bring the first window to the front with keyboard focus, as winit did:
        // launched from a shell, the app is otherwise left behind it.
        if !crate::platform::startup_is_notification() {
            crate::platform::macos::app::activate_app();
        }

        let date_cls = class(c"NSDate").expect("NSDate");
        let default_run_loop_mode = ns_string("kCFRunLoopDefaultMode").expect("NSDefaultRunLoopMode");

        let live_pump = LivePump { handler: &handler, loop_ctx: &loop_ctx, events: &events };
        // Declared after `live_pump` so it is removed before the pump is dropped.
        let _live_resize_observer = LiveResizeObserver::add(&live_pump);

        let mut timer_fired = false;
        while !native_ctx.exit_flag.load(Ordering::SeqCst) {
            let pool = msg_send!(class(c"NSAutoreleasePool").unwrap(), c"new"; -> Id);

            let more = run_handlers(&mut *handler.borrow_mut(), &loop_ctx, &events, timer_fired);

            // 4. Wait / poll for Cocoa events
            let flow_mode = native_ctx.flow_mode.load(Ordering::SeqCst);
            let deadline = *native_ctx.until_instant.lock();
            let exiting = native_ctx.exit_flag.load(Ordering::SeqCst);
            let now = Instant::now();
            let until_date = match event_wait(flow_mode, deadline, more, exiting, now) {
                EventWait::No => msg_send!(date_cls, c"distantPast"; -> Id),
                EventWait::Forever => msg_send!(date_cls, c"distantFuture"; -> Id),
                EventWait::Until(t) => {
                    let secs = (t - now).as_secs_f64();
                    msg_send!(date_cls, c"dateWithTimeIntervalSinceNow:", secs => f64 ; -> Id)
                }
            };

            // Block (per the flow mode) for the first event, then drain the queue.
            let mut until = until_date;
            loop {
                let event = msg_send!(
                    app,
                    c"nextEventMatchingMask:untilDate:inMode:dequeue:",
                    usize::MAX => usize,
                    until => Id,
                    default_run_loop_mode => Id,
                    true => bool
                    ; -> Id
                );
                if event.is_null() {
                    break;
                }
                until = std::ptr::null_mut();
                dispatch_event(app, event, &handler, &loop_ctx);
            }
            timer_fired = deadline_reached(flow_mode, deadline, Instant::now());

            msg_send!(pool, c"drain");
        }
        TERMINATE_HOOK.set(None);
        handler.borrow_mut().exiting();
        crate::platform::shutdown_notifications();
    }
}

/// A handler that records the pointer and input method events it gets.
#[cfg(test)]
#[derive(Default)]
struct RecordsInput(Vec<WindowEvent>);

#[cfg(test)]
impl EventHandler<()> for RecordsInput {
    fn cycle_started(&mut self, _timer_fired: bool) {}
    fn resumed(&mut self, _ctx: &LoopCtx) {}
    fn user_event(&mut self, _ctx: &LoopCtx, _event: ()) {}
    fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::MouseInput { .. } | WindowEvent::Ime(_)) {
            self.0.push(event);
        }
    }
    fn about_to_wait(&mut self, _ctx: &LoopCtx) {}
}

/// Run by the `native_activation` executable: `NSWindow` needs the main thread.
/// The window is never shown. The input method can commit while the loop waits
/// for the click; the click may select another pane, so the commit goes first.
#[cfg(test)]
pub(crate) fn assert_a_commit_precedes_the_click_that_follows_it() {
    use crate::platform::gui::{Ime, LogicalSize, WindowSpec};
    use crate::platform::macos::native::window::NativeWindow;
    ensure_litty_view_class();
    // SAFETY: main thread per the harness; the event's selector has the signature Apple documents and a nil context is allowed; the window outlives the call.
    unsafe {
        let app = shared_application().expect("NSApplication");
        let window = NativeWindow::create(&WindowSpec {
            title: "order", decorations: true, visible: false, transparent: false,
            inner_size: LogicalSize::new(600.0, 400.0), position: None,
        })
        .expect("window");
        let native_ctx = NativeLoopCtx::new();
        let handler = RefCell::new(RecordsInput::default());
        queue_event(window.id(), WindowEvent::Ime(Ime::Commit("word".into())));
        let click = msg_send!(
            class(c"NSEvent").unwrap(),
            c"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
            3usize => usize, // NSEventTypeRightMouseDown
            NSPoint { x: 100.0, y: 100.0 } => NSPoint,
            0usize => usize,
            0.0f64 => f64,
            msg_send!(window.ns_window(), c"windowNumber"; -> isize) => isize,
            std::ptr::null_mut::<c_void>() => Id,
            0isize => isize,
            1isize => isize,
            1.0f32 => f32
            ; -> Id
        );
        dispatch_event(app, click, &handler, &LoopCtx::from_native(&native_ctx));
        let seen = &handler.borrow().0;
        assert!(matches!(seen[..], [WindowEvent::Ime(Ime::Commit(_)), WindowEvent::MouseInput { .. }]), "{seen:?}");
    }
}

/// Records commits and user events; each user event queues a view event, as one
/// that opens or resizes a window does.
#[cfg(test)]
#[derive(Default)]
struct RecordsOrder(Vec<&'static str>);

#[cfg(test)]
impl EventHandler<()> for RecordsOrder {
    fn cycle_started(&mut self, _timer_fired: bool) {
        self.0.push("cycle");
    }
    fn resumed(&mut self, _ctx: &LoopCtx) {}
    fn user_event(&mut self, _ctx: &LoopCtx, _event: ()) {
        self.0.push("user event");
        queue_event(WindowId::from_raw(1), WindowEvent::Focused(true));
    }
    fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::Ime(_) => self.0.push("commit"),
            WindowEvent::Focused(_) => self.0.push("focused"),
            _ => {}
        }
    }
    fn about_to_wait(&mut self, _ctx: &LoopCtx) {}
}

/// Run by the `native_activation` executable: the queue of view events is
/// process-wide, and unit tests on other threads drain it. A menu item, a
/// notification click or the exit of a child may select another pane, so a
/// commit from before it goes first.
#[cfg(test)]
pub(crate) fn assert_a_commit_precedes_the_user_event_of_its_cycle() {
    let native_ctx = NativeLoopCtx::new();
    let (tx, rx) = channel();
    let events = UserEvents::new(rx);
    let mut handler = RecordsOrder::default();
    tx.send(()).unwrap();
    queue_event(WindowId::from_raw(1), WindowEvent::Ime(crate::platform::gui::Ime::Commit("word".into())));
    let more = run_handlers(&mut handler, &LoopCtx::from_native(&native_ctx), &events, false);
    assert!(!more);
    // What the user event caused must not wait for the next event either.
    assert_eq!(handler.0, ["commit", "user event", "focused", "cycle"]);
}

/// Asks for a redraw, or queues a view event, as the loop is about to wait, as
/// AppKit does under an alert opened from there.
#[cfg(test)]
struct LeavesPending(Option<WindowEvent>);

#[cfg(test)]
impl EventHandler<()> for LeavesPending {
    fn cycle_started(&mut self, _timer_fired: bool) {}
    fn resumed(&mut self, _ctx: &LoopCtx) {}
    fn user_event(&mut self, _ctx: &LoopCtx, _event: ()) {}
    fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, _event: WindowEvent) {}
    fn about_to_wait(&mut self, _ctx: &LoopCtx) {
        match self.0.take() {
            Some(WindowEvent::RedrawRequested) => request_redraw(WindowId::from_raw(1)),
            Some(event) => queue_event(WindowId::from_raw(1), event),
            None => {}
        }
    }
}

/// Run by the `native_activation` executable, as
/// `assert_a_commit_precedes_the_user_event_of_its_cycle`.
#[cfg(test)]
pub(crate) fn assert_what_is_left_pending_starts_the_next_cycle() {
    let native_ctx = NativeLoopCtx::new();
    let loop_ctx = LoopCtx::from_native(&native_ctx);
    let (_tx, rx) = channel();
    let events = UserEvents::new(rx);
    for left in [WindowEvent::RedrawRequested, WindowEvent::Focused(true)] {
        let what = format!("{left:?}");
        let mut handler = LeavesPending(Some(left));
        assert!(run_handlers(&mut handler, &loop_ctx, &events, false), "{what} is pending: do not wait");
        assert!(!run_handlers(&mut handler, &loop_ctx, &events, false), "{what} was delivered: wait");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn objc_initWeak(location: *mut Id, value: Id) -> Id;
        fn objc_loadWeakRetained(location: *mut Id) -> Id;
        fn objc_destroyWeak(location: *mut Id);
    }

    /// Whether the event created by `make` is still alive once it returns.
    fn survives(make: impl FnOnce(&mut Id)) -> bool {
        let mut weak: Id = std::ptr::null_mut();
        make(&mut weak);
        // SAFETY: `weak` was initialised by `objc_initWeak` in `make`.
        unsafe {
            let alive = objc_loadWeakRetained(&mut weak);
            if !alive.is_null() {
                msg_send!(alive, c"release");
            }
            objc_destroyWeak(&mut weak);
            !alive.is_null()
        }
    }

    /// A handler that autoreleases one object when the loop is about to wait.
    struct AutoreleasesOnWait(*mut Id);

    impl EventHandler<()> for AutoreleasesOnWait {
        fn cycle_started(&mut self, _timer_fired: bool) {}
        fn resumed(&mut self, _ctx: &LoopCtx) {}
        fn user_event(&mut self, _ctx: &LoopCtx, _event: ()) {}
        fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, _event: WindowEvent) {}
        fn about_to_wait(&mut self, _ctx: &LoopCtx) {
            // SAFETY: `self.0` is the weak slot `survives` hands out.
            unsafe {
                let obj = msg_send!(class(c"NSObject").unwrap(), c"new"; -> Id);
                objc_initWeak(self.0, obj);
                msg_send!(obj, c"autorelease"; -> Id);
            }
        }
    }

    /// The cycle pool is drained only after the wait for the next event, so
    /// what the handlers autoreleased (a closed window's view and layer,
    /// pinning its last full-size drawable) must be freed before that wait:
    /// with no window left, the next event may never come.
    #[test]
    fn handler_autoreleases_are_freed_before_the_loop_waits() {
        // Stands in for the cycle pool, still open while the loop waits.
        autoreleasepool(|| {
            let native_ctx = NativeLoopCtx::new();
            let loop_ctx = LoopCtx::from_native(&native_ctx);
            let events = UserEvents::new(channel::<()>().1);
            let run = |weak: &mut Id| assert!(!run_handlers(&mut AutoreleasesOnWait(weak), &loop_ctx, &events, false));
            assert!(!survives(run), "freed when the handlers return");
        });
    }

    #[test]
    fn live_pump_runs_only_during_a_live_resize_with_the_handler_free() {
        let handler = std::cell::RefCell::new(0u32);
        let pump = || pump_live(&handler, |n| *n += 1);
        assert!(!pump(), "no live resize: the loop itself runs the handlers");
        live_resize_started();
        assert!(pump(), "inside AppKit's resize tracking loop");
        {
            let _busy = handler.borrow_mut();
            assert!(!pump(), "a handler call already in progress is not re-entered");
        }
        live_resize_ended();
        assert!(!pump());
        live_resize_ended();
        assert!(!pump(), "an unmatched end does not underflow into a live resize");
        assert_eq!(*handler.borrow(), 1);
    }

    /// Records the `timer_fired` of each cycle the loop starts.
    #[derive(Default)]
    struct RecordsCycles(Vec<bool>);

    impl EventHandler<()> for RecordsCycles {
        fn cycle_started(&mut self, timer_fired: bool) {
            self.0.push(timer_fired);
        }
        fn resumed(&mut self, _ctx: &LoopCtx) {}
        fn user_event(&mut self, _ctx: &LoopCtx, _event: ()) {}
        fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, _event: WindowEvent) {}
        fn about_to_wait(&mut self, _ctx: &LoopCtx) {}
    }

    /// The cursor blinks (and other `WaitUntil` work runs) only when the
    /// cycle after a reached deadline says so: it used to always say `false`.
    #[test]
    fn a_cycle_after_a_reached_deadline_reports_the_timer() {
        let native_ctx = NativeLoopCtx::new();
        let loop_ctx = LoopCtx::from_native(&native_ctx);
        let events = UserEvents::new(channel::<()>().1);
        let mut handler = RecordsCycles::default();
        assert!(!run_handlers(&mut handler, &loop_ctx, &events, true));
        assert!(!run_handlers(&mut handler, &loop_ctx, &events, false));
        assert_eq!(handler.0, [true, false]);
    }

    /// Sends another event for each one it gets, as a PTY wake-up does when
    /// output arrives during its render. Raw sends wake nothing, like ones
    /// whose wake-up event a nested AppKit loop consumed.
    struct Resends {
        tx: Sender<u32>,
        delivered: Vec<u32>,
    }

    impl EventHandler<u32> for Resends {
        fn cycle_started(&mut self, _timer_fired: bool) {}
        fn resumed(&mut self, _ctx: &LoopCtx) {}
        fn user_event(&mut self, _ctx: &LoopCtx, n: u32) {
            self.delivered.push(n);
            // Bounded, so the drain-until-empty bug fails instead of hanging.
            if n < 4 {
                self.tx.send(n + 2).unwrap();
            }
        }
        fn window_event(&mut self, _ctx: &LoopCtx, _id: WindowId, _event: WindowEvent) {}
        fn about_to_wait(&mut self, _ctx: &LoopCtx) {}
    }

    /// Draining until the channel was empty rendered back to back while a
    /// pane streamed output; AppKit events waited for over a second. What is
    /// left over must start the next cycle by itself.
    #[test]
    fn events_sent_while_delivering_start_the_next_cycle_without_waiting() {
        let native_ctx = NativeLoopCtx::new();
        let loop_ctx = LoopCtx::from_native(&native_ctx);
        let (tx, rx) = channel();
        tx.send(0).unwrap();
        tx.send(1).unwrap();
        let events = UserEvents::new(rx);
        let mut handler = Resends { tx, delivered: Vec::new() };
        assert!(run_handlers(&mut handler, &loop_ctx, &events, false), "events are left: do not wait");
        assert_eq!(handler.delivered, [0, 1], "events sent during delivery ran in the same cycle");
        assert!(run_handlers(&mut handler, &loop_ctx, &events, false));
        assert_eq!(handler.delivered, [0, 1, 2, 3], "kept for the next cycle, in order");
        assert!(!run_handlers(&mut handler, &loop_ctx, &events, false), "nothing left: wait");
        assert_eq!(handler.delivered, [0, 1, 2, 3, 4, 5]);
    }

    /// Every frame goes through here, so a warm cycle must not allocate.
    #[test]
    fn delivering_redraws_keeps_order_without_allocating() {
        let pending = Mutex::new(Vec::new());
        let ids = [WindowId::from_raw(1), WindowId::from_raw(2)];
        let mut delivered = Vec::with_capacity(8);
        let cycle = |delivered: &mut Vec<WindowId>| {
            delivered.clear();
            pending.lock().extend(ids);
            deliver_redraws(&pending, |id| {
                delivered.push(id);
                // Requested while delivering: left for the next cycle.
                if id == ids[1] {
                    pending.lock().push(ids[0]);
                }
            });
        };
        cycle(&mut delivered);
        assert_eq!(delivered, ids);
        cycle(&mut delivered);
        assert_eq!(delivered, [ids[0], ids[0], ids[1]]);
        cycle(&mut delivered);
        assert_eq!(crate::test_alloc::allocations(|| cycle(&mut delivered)), 0);
        assert_eq!(delivered, [ids[0], ids[0], ids[1]]);
    }

    #[test]
    fn only_a_reached_wait_until_deadline_counts_as_the_timer() {
        let now = Instant::now();
        let past = now - std::time::Duration::from_millis(1);
        let later = now + std::time::Duration::from_millis(500);
        assert!(deadline_reached(FLOW_WAIT_UNTIL, Some(past), now));
        assert!(deadline_reached(FLOW_WAIT_UNTIL, Some(now), now), "exactly on time");
        assert!(!deadline_reached(FLOW_WAIT_UNTIL, Some(later), now), "woken early by an event");
        assert!(!deadline_reached(FLOW_WAIT_UNTIL, None, now));
        assert!(!deadline_reached(FLOW_WAIT, Some(past), now), "Wait has no timer");
        assert!(!deadline_reached(FLOW_POLL, Some(past), now), "Poll has no timer");
    }

    #[test]
    fn the_wait_follows_the_flow() {
        let now = Instant::now();
        let past = now - std::time::Duration::from_millis(1);
        let later = now + std::time::Duration::from_millis(500);
        let wait = |flow_mode, deadline| event_wait(flow_mode, deadline, false, false, now);
        assert_eq!(wait(FLOW_WAIT, None), EventWait::Forever);
        assert_eq!(wait(FLOW_POLL, None), EventWait::No);
        assert_eq!(wait(FLOW_WAIT_UNTIL, Some(later)), EventWait::Until(later));
        assert_eq!(wait(FLOW_WAIT_UNTIL, Some(now)), EventWait::No, "exactly due");
        assert_eq!(wait(FLOW_WAIT_UNTIL, Some(past)), EventWait::No, "overdue");
        assert_eq!(wait(FLOW_WAIT_UNTIL, None), EventWait::Forever);
    }

    /// An alert's nested loop may have consumed the wake-up event that either
    /// one posted, so waiting could last until the user touches the app.
    #[test]
    fn leftover_events_and_an_exit_do_not_wait() {
        let now = Instant::now();
        let later = Some(now + std::time::Duration::from_secs(3600));
        for (flow_mode, deadline) in [(FLOW_WAIT, None), (FLOW_POLL, None), (FLOW_WAIT_UNTIL, later)] {
            assert_eq!(event_wait(flow_mode, deadline, true, false, now), EventWait::No, "leftover, flow {flow_mode}");
            assert_eq!(event_wait(flow_mode, deadline, false, true, now), EventWait::No, "exit, flow {flow_mode}");
        }
    }

    /// Wake-up events are created on PTY reader threads, which have no run
    /// loop: without a pool each one lived until the pane closed.
    #[test]
    fn wakeup_events_from_background_threads_are_freed() {
        std::thread::spawn(|| {
            let track = |weak: &mut Id| unsafe {
                objc_initWeak(weak, wakeup_event().expect("NSEvent"));
            };
            assert!(survives(|weak| track(weak)), "unpooled: kept until the thread exits");
            assert!(!survives(|weak| autoreleasepool(|| track(weak))), "pooled: freed on return");
        })
        .join()
        .unwrap();
    }
}

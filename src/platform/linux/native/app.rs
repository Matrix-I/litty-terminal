//! Native Linux single-epoll event loop (Milestone 3 / Phase 4.2).

use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

use parking_lot::Mutex;

use crate::platform::gui::{EventHandler, EventProxy, Flow, LoopCtx, WindowEvent, WindowId};
use super::window::{NativeWindow, WeakNativeWindow};

static PENDING_REDRAWS: Mutex<Vec<WindowId>> = Mutex::new(Vec::new());
static PENDING_EVENTS: Mutex<Vec<(WindowId, WindowEvent)>> = Mutex::new(Vec::new());
/// Weak, so dropping a window's last `NativeWindow` destroys it (TD-1).
static WINDOWS: Mutex<Vec<WeakNativeWindow>> = Mutex::new(Vec::new());
static WAKE_EVENTFD: Mutex<Option<RawFd>> = Mutex::new(None);
static DISPLAY_FD: Mutex<Option<RawFd>> = Mutex::new(None);
/// The process-wide Wayland connection's socket, once one is open.
static WAYLAND_FD: Mutex<Option<RawFd>> = Mutex::new(None);
/// The Wayland key repeat timer, opened with the connection and never closed.
static KEY_REPEAT_FD: Mutex<Option<RawFd>> = Mutex::new(None);
static EPOLL_FD: Mutex<Option<RawFd>> = Mutex::new(None);

pub fn register_window(win: &NativeWindow) {
    WINDOWS.lock().push(win.downgrade());
}

/// Replace `out` with the windows the app still holds, pruning closed ones.
fn live_windows(out: &mut Vec<NativeWindow>) {
    out.clear();
    WINDOWS.lock().retain(|weak| weak.upgrade().map(|win| out.push(win)).is_some());
}

pub fn register_display_fd(fd: RawFd) {
    *DISPLAY_FD.lock() = Some(fd);
    if let Some(epoll) = *EPOLL_FD.lock() {
        let mut ev = libc::epoll_event {
            events: (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP) as u32,
            u64: 3,
        };
        unsafe {
            libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, fd, &mut ev);
        }
    }
}

/// Watch the Wayland socket (event 5). It is opened once and never closed.
pub fn register_wayland_fd(fd: RawFd) {
    *WAYLAND_FD.lock() = Some(fd);
    if let Some(epoll) = *EPOLL_FD.lock() {
        watch_wayland(epoll, fd);
    }
}

/// Watch the Wayland key repeat timer (event 6).
pub fn register_key_repeat_fd(fd: RawFd) {
    *KEY_REPEAT_FD.lock() = Some(fd);
    if let Some(epoll) = *EPOLL_FD.lock() {
        watch_key_repeat(epoll, fd);
    }
}

/// Watch the notification bus socket (event 7); `false` when it cannot be
/// watched, so the caller closes the bus rather than leave replies unread.
pub fn watch_notification_bus(fd: RawFd) -> bool {
    watch_bus_fd(*EPOLL_FD.lock(), fd)
}

/// Watch the settings portal's bus socket (event 4), from the portal's
/// opener thread; `false` when it cannot be watched, so the portal closes
/// instead of letting its signals pile up unread. Adding a socket while the
/// loop waits in `epoll_wait` is safe, and one already readable wakes it.
pub fn watch_settings_portal(fd: RawFd) -> bool {
    watch_portal_fd(*EPOLL_FD.lock(), fd)
}

fn watch_portal_fd(epoll: Option<RawFd>, fd: RawFd) -> bool {
    let Some(epoll) = epoll else { return false };
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: 4 };
    if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, fd, &mut ev) } == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    eprintln!("litty: cannot watch the settings portal ({err}); light/dark switches are not followed");
    false
}

fn watch_bus_fd(epoll: Option<RawFd>, fd: RawFd) -> bool {
    let Some(epoll) = epoll else { return false };
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: 7 };
    if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, fd, &mut ev) } == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    eprintln!("litty: cannot watch the notification bus ({err}); notifications use notify-send");
    false
}

fn watch_key_repeat(epoll: RawFd, fd: RawFd) {
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: 6 };
    if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, fd, &mut ev) } != 0 {
        // Unwatched, a held key would repeat only when something else wakes the loop.
        let err = std::io::Error::last_os_error();
        eprintln!("litty: cannot watch the key repeat timer ({err}); keys do not repeat");
    }
}

/// `EPOLLOUT` is on the Wayland socket's watch.
static WAYLAND_WRITABLE: AtomicBool = AtomicBool::new(false);

fn wayland_events(writable: bool) -> u32 {
    let base = libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP;
    (if writable { base | libc::EPOLLOUT } else { base }) as u32
}

fn watch_wayland(epoll: RawFd, fd: RawFd) {
    let mut ev = libc::epoll_event { events: wayland_events(WAYLAND_WRITABLE.load(Ordering::Relaxed)), u64: 5 };
    if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, fd, &mut ev) } != 0 {
        // Unwatched, its events would only be read while something else wakes the loop.
        let err = std::io::Error::last_os_error();
        eprintln!("litty: cannot watch the Wayland connection ({err})");
        std::process::exit(1);
    }
}

/// Also wake when the Wayland socket can take more requests (`writable`),
/// while a flush could not send them all. Only a change costs a syscall.
pub fn watch_wayland_writable(writable: bool) {
    if WAYLAND_WRITABLE.swap(writable, Ordering::Relaxed) == writable {
        return;
    }
    let (Some(epoll), Some(fd)) = (*EPOLL_FD.lock(), *WAYLAND_FD.lock()) else { return };
    let mut ev = libc::epoll_event { events: wayland_events(writable), u64: 5 };
    if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_MOD, fd, &mut ev) } != 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("litty: cannot watch the Wayland connection ({err})");
        std::process::exit(1);
    }
}

/// Stop watching a display connection that is about to close.
pub fn deregister_display_fd(fd: RawFd) {
    let mut display = DISPLAY_FD.lock();
    if *display == Some(fd) {
        *display = None;
    }
    if let Some(epoll) = *EPOLL_FD.lock() {
        unsafe {
            libc::epoll_ctl(epoll, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut());
        }
    }
}

pub fn wakeup_main_loop() {
    if let Some(fd) = *WAKE_EVENTFD.lock() {
        let val: u64 = 1;
        unsafe {
            libc::write(fd, &val as *const _ as *const std::ffi::c_void, 8);
        }
    }
}

pub fn request_redraw(id: WindowId) {
    let mut guard = PENDING_REDRAWS.lock();
    if !guard.contains(&id) {
        guard.push(id);
    }
    drop(guard);
    wakeup_main_loop();
}

#[allow(dead_code)]
pub fn queue_event(id: WindowId, event: WindowEvent) {
    PENDING_EVENTS.lock().push((id, event));
    wakeup_main_loop();
}

pub struct LinuxProxy<T: 'static> {
    sender: Sender<T>,
    event_fd: RawFd,
}

impl<T: 'static> Clone for LinuxProxy<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            event_fd: self.event_fd,
        }
    }
}

impl<T: 'static> LinuxProxy<T> {
    pub fn new(sender: Sender<T>, event_fd: RawFd) -> Self {
        Self { sender, event_fd }
    }

    pub fn send(&self, event: T) -> Result<(), T> {
        let res = self.sender.send(event).map_err(|e| e.0);
        if res.is_ok() {
            let val: u64 = 1;
            unsafe {
                libc::write(self.event_fd, &val as *const _ as *const std::ffi::c_void, 8);
            }
        }
        res
    }
}

pub struct NativeLoopCtx {
    pub(crate) exit_flag: AtomicBool,
    pub(crate) flow_mode: AtomicU8, // 0 = Wait, 1 = Poll, 2 = WaitUntil
    pub(crate) timerfd: RawFd,
    pub(crate) until_instant: Mutex<Option<Instant>>,
}

impl NativeLoopCtx {
    pub fn new(timerfd: RawFd) -> Self {
        Self {
            exit_flag: AtomicBool::new(false),
            flow_mode: AtomicU8::new(0),
            timerfd,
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
                self.flow_mode.store(0, Ordering::SeqCst);
                *self.until_instant.lock() = None;
                self.disarm_timer();
            }
            Flow::Poll => {
                self.flow_mode.store(1, Ordering::SeqCst);
                *self.until_instant.lock() = None;
                self.disarm_timer();
            }
            Flow::WaitUntil(t) => {
                self.flow_mode.store(2, Ordering::SeqCst);
                *self.until_instant.lock() = Some(t);
                self.arm_timer(t);
            }
        }
    }

    fn disarm_timer(&self) {
        unsafe {
            let zero = libc::itimerspec {
                it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
                it_value: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            };
            libc::timerfd_settime(self.timerfd, 0, &zero, std::ptr::null_mut());
        }
    }

    fn arm_timer(&self, target: Instant) {
        let now = Instant::now();
        let dur = target.saturating_duration_since(now);
        let sec = dur.as_secs() as libc::time_t;
        let nsec = dur.subsec_nanos() as libc::c_long;
        // Avoid 0 sec and 0 nsec which disarms the timer
        let nsec = if sec == 0 && nsec == 0 { 1 } else { nsec };

        unsafe {
            let spec = libc::itimerspec {
                it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
                it_value: libc::timespec { tv_sec: sec, tv_nsec: nsec },
            };
            libc::timerfd_settime(self.timerfd, 0, &spec, std::ptr::null_mut());
        }
    }
}

pub fn run_native<T: 'static, H: EventHandler<T>>(make: impl FnOnce(EventProxy<T>) -> H) {
    unsafe {
        let epoll_fd = libc::epoll_create1(libc::EPOLL_CLOEXEC);
        if epoll_fd < 0 {
            panic!("failed to create epoll instance");
        }
        *EPOLL_FD.lock() = Some(epoll_fd);

        let event_fd = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
        if event_fd < 0 {
            libc::close(epoll_fd);
            panic!("failed to create eventfd");
        }

        let timer_fd = libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC);
        if timer_fd < 0 {
            libc::close(event_fd);
            libc::close(epoll_fd);
            panic!("failed to create timerfd");
        }

        // Register event_fd (user event 1)
        let mut ev_eventfd = libc::epoll_event {
            events: libc::EPOLLIN as u32,
            u64: 1,
        };
        libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, event_fd, &mut ev_eventfd);

        // Register timer_fd (timer event 2)
        let mut ev_timerfd = libc::epoll_event {
            events: libc::EPOLLIN as u32,
            u64: 2,
        };
        libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, timer_fd, &mut ev_timerfd);

        // If a display_fd was already registered, add it to epoll (display event 3)
        if let Some(dfd) = *DISPLAY_FD.lock() {
            let mut ev_display = libc::epoll_event {
                events: (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP) as u32,
                u64: 3,
            };
            libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, dfd, &mut ev_display);
        }
        if let Some(wfd) = *WAYLAND_FD.lock() {
            watch_wayland(epoll_fd, wfd);
        }
        if let Some(rfd) = *KEY_REPEAT_FD.lock() {
            watch_key_repeat(epoll_fd, rfd);
        }

        *WAKE_EVENTFD.lock() = Some(event_fd);

        // Settings portal: opened before the first window, so its theme
        // answer arrives while the app starts up; a hung bus delays startup
        // only by the portal's bounded startup wait.
        super::portal::start();

        let (tx, rx): (Sender<T>, Receiver<T>) = channel();
        let proxy = EventProxy::from_native_linux(tx, event_fd);
        let mut handler = make(proxy);

        let native_ctx = NativeLoopCtx::new(timer_fd);
        let loop_ctx = LoopCtx::from_native_linux(&native_ctx);
        handler.resumed(&loop_ctx);

        let mut events: [libc::epoll_event; 32] = std::mem::zeroed();
        let mut timer_fired = false;
        // Reused every cycle: the idle loop must not allocate (TD-10).
        let mut user_events: Vec<T> = Vec::new();
        let mut wins: Vec<NativeWindow> = Vec::new();
        let mut window_events: Vec<WindowEvent> = Vec::new();
        let mut pending: Vec<(WindowId, WindowEvent)> = Vec::new();
        let mut redraws: Vec<WindowId> = Vec::new();
        let mut notification_effects: Vec<super::notify_bus::Effect> = Vec::new();

        while !native_ctx.exit_flag.load(Ordering::SeqCst) {
            // 1. Process user events from proxy
            deliver_queued(&rx, &mut user_events, |user_ev| handler.user_event(&loop_ctx, user_ev));

            // 2. Poll each window's connection: its own for X11, the
            //    shared one (dispatched once here) for Wayland
            super::wayland::dispatch();
            super::wayland::visibility_deadline();
            live_windows(&mut wins);
            for win in &wins {
                let Some(backend) = win.backend() else { continue };
                backend.poll_events(&mut window_events);
                for ev in window_events.drain(..) {
                    win.observe(&ev);
                    handler.window_event(&loop_ctx, win.id(), ev);
                }
            }
            // Release our references so a window the app just closed drops now.
            wins.clear();

            // 3. Deliver pending window events
            std::mem::swap(&mut *PENDING_EVENTS.lock(), &mut pending);
            for (id, ev) in pending.drain(..) {
                handler.window_event(&loop_ctx, id, ev);
            }

            handler.cycle_started(timer_fired);
            timer_fired = false;

            // 4. Deliver pending redraws
            std::mem::swap(&mut *PENDING_REDRAWS.lock(), &mut redraws);
            for id in redraws.drain(..) {
                handler.window_event(&loop_ctx, id, WindowEvent::RedrawRequested);
            }

            handler.about_to_wait(&loop_ctx);

            // 5. Determine epoll_wait timeout
            let flow_mode = native_ctx.flow_mode.load(Ordering::SeqCst);
            live_windows(&mut wins);
            let has_x11_pending = wins.iter().any(|w| w.backend().is_some_and(|b| b.pending()));
            wins.clear();
            // Prepared last, right before blocking; dropped (cancelled) unless read.
            let mut wayland = super::wayland::prepare_wait();
            let wayland_busy = matches!(wayland, super::wayland::Wait::Busy);
            let timeout = if has_x11_pending || wayland_busy || flow_mode == 1 {
                0 // Non-blocking poll if events are pending or poll requested
            } else {
                // A single bounded wait for an outstanding Wayland frame;
                // no periodic polling after it is declared occluded.
                super::wayland::visibility_deadline().map_or(-1, |at| {
                    at.saturating_duration_since(Instant::now()).as_millis().saturating_add(1).min(i32::MAX as u128) as i32
                })
            };

            let n = libc::epoll_wait(epoll_fd, events.as_mut_ptr(), events.len() as i32, timeout);
            let mut key_repeat_due = false;
            if n > 0 {
                for ev in events.iter().take(n as usize) {
                    let tag = ev.u64;
                    if tag == 1 {
                        // eventfd readable: drain 8 bytes
                        let mut buf: u64 = 0;
                        libc::read(event_fd, &mut buf as *mut _ as *mut std::ffi::c_void, 8);
                    } else if tag == 2 {
                        // timerfd readable: drain 8 bytes
                        let mut buf: u64 = 0;
                        libc::read(timer_fd, &mut buf as *mut _ as *mut std::ffi::c_void, 8);
                        timer_fired = true;
                    } else if tag == 3 {
                        // X11 display socket readable: events will be drained on the next loop cycle
                    } else if tag == 4 {
                        portal_readable(epoll_fd);
                    } else if tag == 5 {
                        // Wayland socket readable (or writable again: the read then
                        // finds nothing, and the next cycle flushes): read now,
                        // dispatched on the next cycle.
                        if let super::wayland::Wait::Read(guard) =
                            std::mem::replace(&mut wayland, super::wayland::Wait::Disconnected)
                        {
                            super::wayland::read(guard);
                        }
                    } else if tag == 6 {
                        key_repeat_due = true;
                    } else if tag == 7 {
                        notification_bus_readable(epoll_fd, &mut notification_effects);
                    }
                }
            }
            // After the socket read above, so a release read in the same
            // wakeup cancels the repeat instead of following it.
            if key_repeat_due {
                super::wayland::key_repeat_due();
            }
        }

        handler.exiting();

        // Cleanup
        crate::platform::shutdown_notifications();
        *WAKE_EVENTFD.lock() = None;
        *EPOLL_FD.lock() = None;
        libc::close(timer_fd);
        libc::close(event_fd);
        libc::close(epoll_fd);
    }
}

/// Deliver the user events queued when the cycle starts; ones sent while
/// they run wait for the next cycle (their send already woke the eventfd,
/// so it starts at once). A PTY wake-up re-arms its waker before rendering,
/// and output during the render queues another: draining until the channel
/// was empty rendered back to back while a pane streamed output, and the
/// windows were not polled, so X11 keys waited (ISSUE-043). `queued` is the
/// loop's reused buffer, so a cycle does not allocate.
fn deliver_queued<T>(rx: &Receiver<T>, queued: &mut Vec<T>, mut deliver: impl FnMut(T)) {
    queued.extend(rx.try_iter());
    for event in queued.drain(..) {
        deliver(event);
    }
}

/// Read the settings portal's bus traffic (it reports a light/dark switch
/// itself); stop watching a bus that went away, or `EPOLLHUP` would spin
/// the loop.
fn portal_readable(epoll_fd: RawFd) {
    if super::portal::dispatch().is_err() {
        // Deregister before the socket closes, so a reused fd number is never removed.
        if let Some(fd) = super::portal::watch_fd() {
            unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
        }
        super::portal::close();
    }
}

/// Read the notification bus: show refused notifications with the helper
/// and route clicks to their pane. Stop watching a bus that went away, or
/// `EPOLLHUP` would spin the loop.
fn notification_bus_readable(epoll_fd: RawFd, effects: &mut Vec<super::notify_bus::Effect>) {
    if super::notify_bus::dispatch(effects).is_err() {
        // Deregister before the socket closes, so a reused fd number is never removed.
        if let Some(fd) = super::notify_bus::watch_fd() {
            unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
        }
        super::notify_bus::close(effects);
    }
    for effect in effects.drain(..) {
        apply_notification_effect(effect);
    }
}

/// Show a refused notification with the helper, or hand a click (and the
/// token the server sent with it) on to the notification router.
pub(super) fn apply_notification_effect(effect: super::notify_bus::Effect) {
    match effect {
        super::notify_bus::Effect::Fallback { title, body } => {
            crate::platform::process::show_notification(&title, &body);
        }
        super::notify_bus::Effect::Click { origin, pane, token } => {
            if let Some(token) = token {
                super::wayland_activation::offer_activation_token(&token);
            }
            crate::platform::linux::deliver_notification_click(origin, pane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::linux::native::window::detached;

    /// A click offers the server's token for the focus it triggers, then
    /// reaches the router with its pane.
    #[test]
    fn a_click_offers_its_token_and_reaches_the_router() {
        use super::super::wayland_activation::{take_external_token, tests::TOKEN_TESTS};
        let _serial = TOKEN_TESTS.lock();
        take_external_token();
        let (sent, received) = std::sync::mpsc::channel();
        crate::platform::linux::set_notification_handler(Some(std::sync::Arc::new(move |origin, pane| {
            sent.send((origin, pane)).unwrap();
        })));
        apply_notification_effect(super::super::notify_bus::Effect::Click {
            origin: "o".into(),
            pane: 3,
            token: Some("click-token".into()),
        });
        crate::platform::linux::set_notification_handler(None);
        assert_eq!(received.try_recv().unwrap(), ("o".to_owned(), 3));
        assert_eq!(take_external_token().as_deref(), Some("click-token"));
    }

    /// A bus socket epoll refuses is reported, so the bus is closed and
    /// notifications fall back instead of their replies going unread.
    #[test]
    fn notification_bus_sockets_are_watched_only_when_epoll_accepts_them() {
        assert!(!watch_bus_fd(None, 0), "no event loop");
        let epoll = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        assert!(epoll >= 0);
        assert!(!watch_bus_fd(Some(epoll), -1));
        let mut pipe = [0; 2];
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        assert!(watch_bus_fd(Some(epoll), pipe[0]));
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
            libc::close(epoll);
        }
    }

    /// A portal socket epoll refuses is reported, so the portal closes
    /// (its opener sees `false`) instead of its signals piling up unread.
    #[test]
    fn portal_sockets_are_watched_only_when_epoll_accepts_them() {
        assert!(!watch_portal_fd(None, 0), "no event loop");
        let epoll = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        assert!(epoll >= 0);
        assert!(!watch_portal_fd(Some(epoll), -1));
        let mut pipe = [0; 2];
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        // A late portal's answer may be on its socket before it is watched.
        assert_eq!(unsafe { libc::write(pipe[1], [1u8].as_ptr().cast(), 1) }, 1);
        assert!(watch_portal_fd(Some(epoll), pipe[0]));
        let mut events: [libc::epoll_event; 1] = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::epoll_wait(epoll, events.as_mut_ptr(), 1, 0) }, 1, "already readable wakes the loop");
        let token = events[0].u64;
        assert_eq!(token, 4, "the portal's event");
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
            libc::close(epoll);
        }
    }

    /// A PTY wake-up re-arms its waker and renders; output arriving during
    /// the render queues the next wake-up. Draining until the channel was
    /// empty then rendered back to back while a pane streamed output, and
    /// window input (X11 keys, Ctrl+C) waited for the flood (ISSUE-043).
    #[test]
    fn events_queued_while_delivering_wait_for_the_next_cycle() {
        let (tx, rx) = channel();
        tx.send(0).unwrap();
        tx.send(1).unwrap();
        let mut queued = Vec::new();
        let mut delivered = Vec::new();
        deliver_queued(&rx, &mut queued, |n: u32| {
            delivered.push(n);
            // Bounded, so the drain-until-empty bug fails instead of hanging.
            if n < 100 {
                tx.send(n + 2).unwrap();
            }
        });
        assert_eq!(delivered, [0, 1], "events sent during delivery ran in the same cycle");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [2, 3], "re-queued events kept for the next cycle, in order");
        assert!(queued.is_empty());
    }

    /// The registry must not keep a window alive: its strong reference kept
    /// closed X11 windows mapped and their connections open (TD-1).
    #[test]
    fn dropped_windows_leave_the_registry() {
        let (kept, dropped) = (detached(10, 10), detached(10, 10));
        register_window(&kept);
        register_window(&dropped);
        let dropped_id = dropped.id();
        drop(dropped);
        let mut live = Vec::new();
        live_windows(&mut live);
        let ids: Vec<_> = live.iter().map(NativeWindow::id).collect();
        assert!(ids.contains(&kept.id()));
        assert!(!ids.contains(&dropped_id), "a window the app dropped is still polled");
        assert!(WINDOWS.lock().iter().all(|w| w.upgrade().is_some()), "dead entry not pruned");
    }
}

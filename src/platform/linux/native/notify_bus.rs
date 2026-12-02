//! Desktop notifications through `org.freedesktop.Notifications` on the
//! session bus, so a click can select the pane that sent it. The bus opens
//! with the first notification; without one, `show` reports `Unsupported`
//! and the caller uses `notify-send`.

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::dbus::{
    self, Conn, DBusLib, DBusMessageIter, Msg, DBUS_MESSAGE_TYPE_ERROR, DBUS_MESSAGE_TYPE_METHOD_RETURN,
    DBUS_MESSAGE_TYPE_SIGNAL, DBUS_TYPE_ARRAY, DBUS_TYPE_DICT_ENTRY, DBUS_TYPE_INT32, DBUS_TYPE_STRING,
    DBUS_TYPE_UINT32, DBUS_TYPE_VARIANT,
};

const NOTIFY_DEST: &CStr = c"org.freedesktop.Notifications";
/// How long quitting waits for a `Notify` reply still on its way, so the
/// notification it shows can be withdrawn too. Short enough that a missing
/// or hung server never makes quitting feel stuck; a reply normally takes
/// well under a millisecond.
const WITHDRAW_REPLY_WAIT: Duration = Duration::from_millis(100);

const NOTIFY_PATH: &CStr = c"/org/freedesktop/Notifications";
const NOTIFY_IFACE: &CStr = c"org.freedesktop.Notifications";
/// Only the notification server's own broadcasts are routed here.
const SIGNAL_MATCH: &CStr = c"type='signal',sender='org.freedesktop.Notifications',\
interface='org.freedesktop.Notifications',path='/org/freedesktop/Notifications'";
const APP_NAME: &CStr = c"Litty";
/// The desktop entry (`resources/linux/litty.desktop`) gives the icon and name.
const DESKTOP_ENTRY: &CStr = c"litty";
/// The action servers invoke when the notification itself is clicked.
const DEFAULT_ACTION: &CStr = c"default";
/// Notifications remembered at once, both waiting for their `Notify` reply
/// and while shown; the oldest is forgotten first, losing only its click.
const MAX_TRACKED: usize = 32;

/// The pane a notification's click selects.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Route {
    origin: String,
    pane: u64,
}

/// A `Notify` call awaiting its reply; the text is kept for the fallback.
struct Sent {
    serial: u32,
    route: Route,
    title: String,
    body: String,
}

/// A notification the server shows, with the token it sent for it.
struct Live {
    id: u32,
    route: Route,
    token: Option<String>,
}

/// A message from the bus, as far as notifications are concerned.
#[derive(Debug, PartialEq, Eq)]
enum Incoming {
    /// `Notify` answered with the notification's id.
    Shown { serial: u32, id: u32 },
    /// `Notify` answered with an error (or no id).
    Failed { serial: u32 },
    /// `ActivationToken`: sent just before `ActionInvoked`.
    Token { id: u32, token: String },
    Invoked { id: u32, action: String },
    Closed { id: u32 },
    Other,
}

/// What the event loop does after reading the bus.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// The server refused the notification: show it with `notify-send`.
    Fallback { title: String, body: String },
    /// The user clicked it: select `pane`, focusing with `token`.
    Click { origin: String, pane: u64, token: Option<String> },
}

/// Which notifications this process sent, and what their events mean.
#[derive(Default)]
struct Tracker {
    sent: VecDeque<Sent>,
    live: VecDeque<Live>,
}

impl Tracker {
    fn sent(&mut self, serial: u32, route: Route, title: String, body: String) {
        if self.sent.len() == MAX_TRACKED {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent { serial, route, title, body });
    }

    /// The bus went away: every call it never answered falls back.
    fn abandon(&mut self, effects: &mut Vec<Effect>) {
        effects.extend(self.sent.drain(..).map(|sent| Effect::Fallback { title: sent.title, body: sent.body }));
        self.live.clear();
    }

    /// Whether a `Notify` call has not been answered yet.
    fn has_unanswered(&self) -> bool {
        !self.sent.is_empty()
    }

    /// Ids of the notifications still shown, forgetting them: their clicks no
    /// longer route once they are withdrawn.
    fn take_shown(&mut self) -> Vec<u32> {
        self.live.drain(..).map(|l| l.id).collect()
    }

    fn take_sent(&mut self, serial: u32) -> Option<Sent> {
        let at = self.sent.iter().position(|s| s.serial == serial)?;
        self.sent.remove(at)
    }

    fn take_live(&mut self, id: u32) -> Option<Live> {
        let at = self.live.iter().position(|l| l.id == id)?;
        self.live.remove(at)
    }

    fn on(&mut self, incoming: Incoming) -> Option<Effect> {
        match incoming {
            Incoming::Shown { serial, id } => {
                let sent = self.take_sent(serial)?;
                if self.live.len() == MAX_TRACKED {
                    self.live.pop_front();
                }
                self.live.push_back(Live { id, route: sent.route, token: None });
                None
            }
            Incoming::Failed { serial } => {
                let sent = self.take_sent(serial)?;
                Some(Effect::Fallback { title: sent.title, body: sent.body })
            }
            Incoming::Token { id, token } => {
                if let Some(live) = self.live.iter_mut().find(|l| l.id == id) {
                    live.token = Some(token);
                }
                None
            }
            Incoming::Invoked { id, action } => {
                if action.as_bytes() != DEFAULT_ACTION.to_bytes() {
                    return None;
                }
                let live = self.take_live(id)?;
                Some(Effect::Click { origin: live.route.origin, pane: live.route.pane, token: live.token })
            }
            Incoming::Closed { id } => {
                self.take_live(id);
                None
            }
            Incoming::Other => None,
        }
    }
}

impl DBusLib {
    unsafe fn append_str(&self, iter: &mut DBusMessageIter, s: &CStr) -> bool {
        let ptr = s.as_ptr();
        unsafe { (self.dbus_message_iter_append_basic)(iter, DBUS_TYPE_STRING, (&ptr as *const *const std::ffi::c_char).cast()) != 0 }
    }

    unsafe fn append_u32(&self, iter: &mut DBusMessageIter, value: u32) -> bool {
        unsafe { (self.dbus_message_iter_append_basic)(iter, DBUS_TYPE_UINT32, (&value as *const u32).cast()) != 0 }
    }

    unsafe fn append_i32(&self, iter: &mut DBusMessageIter, value: i32) -> bool {
        unsafe { (self.dbus_message_iter_append_basic)(iter, DBUS_TYPE_INT32, (&value as *const i32).cast()) != 0 }
    }

    /// `as`: the default action, labelled for servers that show buttons.
    unsafe fn append_actions(&self, args: &mut DBusMessageIter) -> bool {
        let mut actions = DBusMessageIter::new();
        unsafe {
            (self.dbus_message_iter_open_container)(args, DBUS_TYPE_ARRAY, c"s".as_ptr(), &mut actions) != 0
                && self.append_str(&mut actions, DEFAULT_ACTION)
                && self.append_str(&mut actions, c"Open")
                && (self.dbus_message_iter_close_container)(args, &mut actions) != 0
        }
    }

    /// `a{sv}`: `desktop-entry`, so the server shows Litty's icon and name.
    unsafe fn append_hints(&self, args: &mut DBusMessageIter) -> bool {
        let (mut hints, mut entry, mut value) = (DBusMessageIter::new(), DBusMessageIter::new(), DBusMessageIter::new());
        unsafe {
            (self.dbus_message_iter_open_container)(args, DBUS_TYPE_ARRAY, c"{sv}".as_ptr(), &mut hints) != 0
                && (self.dbus_message_iter_open_container)(&mut hints, DBUS_TYPE_DICT_ENTRY, std::ptr::null(), &mut entry) != 0
                && self.append_str(&mut entry, c"desktop-entry")
                && (self.dbus_message_iter_open_container)(&mut entry, DBUS_TYPE_VARIANT, c"s".as_ptr(), &mut value) != 0
                && self.append_str(&mut value, DESKTOP_ENTRY)
                && (self.dbus_message_iter_close_container)(&mut entry, &mut value) != 0
                && (self.dbus_message_iter_close_container)(&mut hints, &mut entry) != 0
                && (self.dbus_message_iter_close_container)(args, &mut hints) != 0
        }
    }

    /// A `Notify` call for `title` and `body`; null when libdbus runs out
    /// of memory (its only reason to refuse an append).
    unsafe fn notify_call(&self, title: &CStr, body: &CStr) -> *mut Msg {
        unsafe {
            let msg = (self.dbus_message_new_method_call)(
                NOTIFY_DEST.as_ptr(), NOTIFY_PATH.as_ptr(), NOTIFY_IFACE.as_ptr(), c"Notify".as_ptr(),
            );
            if msg.is_null() {
                return msg;
            }
            let mut args = DBusMessageIter::new();
            (self.dbus_message_iter_init_append)(msg, &mut args);
            let complete = self.append_str(&mut args, APP_NAME)
                && self.append_u32(&mut args, 0) // replaces_id: a new notification
                && self.append_str(&mut args, c"") // app_icon: the desktop entry's
                && self.append_str(&mut args, title)
                && self.append_str(&mut args, body)
                && self.append_actions(&mut args)
                && self.append_hints(&mut args)
                && self.append_i32(&mut args, -1); // expire_timeout: the server's default
            if !complete {
                (self.dbus_message_unref)(msg);
                return std::ptr::null_mut();
            }
            msg
        }
    }

    /// `CloseNotification(u id)`; null when libdbus runs out of memory.
    unsafe fn close_call(&self, id: u32) -> *mut Msg {
        unsafe {
            let msg = (self.dbus_message_new_method_call)(
                NOTIFY_DEST.as_ptr(), NOTIFY_PATH.as_ptr(), NOTIFY_IFACE.as_ptr(), c"CloseNotification".as_ptr(),
            );
            if msg.is_null() {
                return msg;
            }
            let mut args = DBusMessageIter::new();
            (self.dbus_message_iter_init_append)(msg, &mut args);
            if !self.append_u32(&mut args, id) {
                (self.dbus_message_unref)(msg);
                return std::ptr::null_mut();
            }
            msg
        }
    }

    /// The `u32` at `iter`, if it holds one.
    ///
    /// # Safety
    /// `iter` must be a valid iterator into a live message.
    unsafe fn u32_at(&self, iter: &mut DBusMessageIter) -> Option<u32> {
        unsafe {
            if (self.dbus_message_iter_get_arg_type)(iter) != DBUS_TYPE_UINT32 {
                return None;
            }
            let mut value = 0u32;
            (self.dbus_message_iter_get_basic)(iter, (&mut value as *mut u32).cast());
            Some(value)
        }
    }

    /// What `msg` means for the notifications this connection sent.
    ///
    /// # Safety
    /// `msg` must be a live message.
    unsafe fn notification_incoming(&self, msg: *mut Msg) -> Incoming {
        unsafe {
            let kind = (self.dbus_message_get_type)(msg);
            if kind == DBUS_MESSAGE_TYPE_SIGNAL {
                return self.notification_signal(msg);
            }
            if !matches!(kind, DBUS_MESSAGE_TYPE_METHOD_RETURN | DBUS_MESSAGE_TYPE_ERROR) {
                return Incoming::Other;
            }
            let serial = (self.dbus_message_get_reply_serial)(msg);
            let mut iter = DBusMessageIter::new();
            if kind == DBUS_MESSAGE_TYPE_METHOD_RETURN
                && (self.dbus_message_iter_init)(msg, &mut iter) != 0
                && let Some(id) = self.u32_at(&mut iter)
            {
                return Incoming::Shown { serial, id };
            }
            Incoming::Failed { serial }
        }
    }

    /// `ActionInvoked(u, s)`, `ActivationToken(u, s)` or `NotificationClosed(u, u)`.
    ///
    /// # Safety
    /// `msg` must be a live signal.
    unsafe fn notification_signal(&self, msg: *mut Msg) -> Incoming {
        unsafe {
            let is = |member: &CStr| (self.dbus_message_is_signal)(msg, NOTIFY_IFACE.as_ptr(), member.as_ptr()) != 0;
            let mut iter = DBusMessageIter::new();
            if (self.dbus_message_iter_init)(msg, &mut iter) == 0 {
                return Incoming::Other;
            }
            let Some(id) = self.u32_at(&mut iter) else { return Incoming::Other };
            if is(c"NotificationClosed") {
                return Incoming::Closed { id };
            }
            if (self.dbus_message_iter_next)(&mut iter) == 0 {
                return Incoming::Other;
            }
            let Some(text) = self.string_at(&mut iter).and_then(|s| s.to_str().ok()) else {
                return Incoming::Other;
            };
            if is(c"ActionInvoked") {
                Incoming::Invoked { id, action: text.to_owned() }
            } else if is(c"ActivationToken") {
                Incoming::Token { id, token: text.to_owned() }
            } else {
                Incoming::Other
            }
        }
    }
}

struct Bus {
    lib: DBusLib,
    conn: *mut Conn,
    fd: RawFd,
    tracker: Tracker,
}

// The connection is only used under `BUS`'s lock.
unsafe impl Send for Bus {}

impl Bus {
    fn open() -> Option<Self> {
        Self::open_at(&dbus::session_address()?)
    }

    fn open_at(address: &CStr) -> Option<Self> {
        let lib = DBusLib::load()?;
        let (conn, fd) = dbus::open_session(&lib, address)?;
        // No error out-parameter: the match is sent without waiting for the reply.
        unsafe { (lib.dbus_bus_add_match)(conn, SIGNAL_MATCH.as_ptr(), std::ptr::null_mut()) };
        Some(Self { lib, conn, fd, tracker: Tracker::default() })
    }

    /// Send `Notify` without waiting; the reply arrives through `dispatch`.
    fn send(&mut self, route: Route, title: &str, body: &str, c_title: &CStr, c_body: &CStr) -> io::Result<()> {
        let lib = &self.lib;
        let mut serial = 0u32;
        unsafe {
            let msg = lib.notify_call(c_title, c_body);
            if msg.is_null() {
                return Err(unavailable("notification message could not be built"));
            }
            let sent = (lib.dbus_connection_send)(self.conn, msg, &mut serial) != 0;
            (lib.dbus_message_unref)(msg);
            if !sent {
                return Err(unavailable("notification bus refused the message"));
            }
            // Flushing may also read incoming messages into libdbus's queue
            // without waking epoll; they are popped with the `Notify` reply,
            // which always follows on the socket.
            (lib.dbus_connection_flush)(self.conn);
        }
        // libdbus accepts messages on a lost connection and drops them; a
        // loss found while writing also closes the socket, so the event loop
        // never hears of it.
        if !self.connected() {
            return Err(unavailable("notification bus disconnected"));
        }
        self.tracker.sent(serial, route, title.to_owned(), body.to_owned());
        Ok(())
    }

    fn dispatch(&mut self, effects: &mut Vec<Effect>) -> Result<(), Disconnected> {
        self.dispatch_within(Duration::ZERO, effects)
    }

    /// Like `dispatch`, but waits up to `timeout` for the socket to be readable.
    fn dispatch_within(&mut self, timeout: Duration, effects: &mut Vec<Effect>) -> Result<(), Disconnected> {
        unsafe { (self.lib.dbus_connection_read_write)(self.conn, read_write_millis(timeout)) };
        loop {
            let msg = unsafe { (self.lib.dbus_connection_pop_message)(self.conn) };
            if msg.is_null() {
                break;
            }
            let incoming = unsafe { self.lib.notification_incoming(msg) };
            unsafe { (self.lib.dbus_message_unref)(msg) };
            effects.extend(self.tracker.on(incoming));
        }
        if !self.connected() {
            return Err(Disconnected);
        }
        Ok(())
    }

    /// Ask the server to close every notification this process still shows.
    /// Only `Notify` replies still on their way are waited for, up to
    /// `window`; `CloseNotification` replies are not awaited.
    fn withdraw_shown(&mut self, window: Duration) {
        // Effects are dropped: a click routed or a `notify-send` fallback
        // started after quit would outlive this process.
        let mut ignored = Vec::new();
        // `Notify` replies already on the socket, or still on their way,
        // carry ids of notifications shown just now: read them first so
        // those are withdrawn too.
        let started = Instant::now();
        let pending = self.dispatch(&mut ignored).map(|()| self.tracker.has_unanswered());
        let waited = pending.and_then(|pending| {
            wait_for_replies(
                window,
                pending,
                |timeout| {
                    self.dispatch_within(timeout, &mut ignored)?;
                    Ok(self.tracker.has_unanswered())
                },
                || started.elapsed(),
            )
        });
        if waited.is_err() {
            eprintln!("litty: notification withdrawal skipped: the notification bus is gone");
            return;
        }
        for id in self.tracker.take_shown() {
            unsafe {
                let msg = self.lib.close_call(id);
                if msg.is_null() {
                    eprintln!("litty: notification withdrawal message could not be built");
                    continue;
                }
                if (self.lib.dbus_connection_send)(self.conn, msg, std::ptr::null_mut()) == 0 {
                    eprintln!("litty: notification bus refused a withdrawal");
                }
                (self.lib.dbus_message_unref)(msg);
            }
        }
        unsafe { (self.lib.dbus_connection_flush)(self.conn) };
    }

    fn connected(&self) -> bool {
        unsafe { (self.lib.dbus_connection_get_is_connected)(self.conn) != 0 }
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        unsafe {
            (self.lib.dbus_connection_close)(self.conn);
            (self.lib.dbus_connection_unref)(self.conn);
        }
    }
}

fn unavailable(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, why)
}

/// The notification bus connection closed.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Disconnected;

enum State {
    Unopened,
    Open(Box<Bus>),
    /// No bus, no watch, or the bus went away: `notify-send` from now on.
    Closed,
}

static BUS: Mutex<State> = Mutex::new(State::Unopened);

/// Show a notification whose click selects `pane` in the instance `origin`.
/// `Unsupported` when the session bus cannot carry it (the caller falls back
/// to `notify-send`); `InvalidInput` for text libdbus cannot take.
pub(in crate::platform::linux) fn show(origin: &str, pane: u64, title: &str, body: &str) -> io::Result<()> {
    let text = |s: &str| CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "notification contains NUL"));
    let (c_title, c_body) = (text(title)?, text(body)?);
    let mut state = BUS.lock();
    if matches!(*state, State::Unopened) {
        *state = match Bus::open() {
            Some(bus) if super::app::watch_notification_bus(bus.fd) => State::Open(Box::new(bus)),
            _ => State::Closed,
        };
    }
    let mut effects = Vec::new();
    let sent = send_on(&mut state, Route { origin: origin.to_owned(), pane }, title, body, &c_title, &c_body, &mut effects);
    drop(state);
    for effect in effects {
        super::app::apply_notification_effect(effect);
    }
    sent
}

/// Send on the open bus in `state`. A bus found lost on the way closes, and
/// calls it never answered become `Fallback` effects in `effects`.
fn send_on(
    state: &mut State,
    route: Route,
    title: &str,
    body: &str,
    c_title: &CStr,
    c_body: &CStr,
    effects: &mut Vec<Effect>,
) -> io::Result<()> {
    let State::Open(bus) = state else {
        return Err(unavailable("no notification bus"));
    };
    let sent = bus.send(route, title, body, c_title, c_body);
    if !bus.connected() {
        bus.tracker.abandon(effects);
        *state = State::Closed;
    }
    sent
}

/// The bus socket the event loop watches, while the bus is open.
pub(super) fn watch_fd() -> Option<RawFd> {
    match &*BUS.lock() {
        State::Open(bus) => Some(bus.fd),
        _ => None,
    }
}

/// Read what the bus sent, adding what to do to `effects`. `Err` once the
/// bus is gone: the caller stops watching the socket, then calls `close`.
pub(super) fn dispatch(effects: &mut Vec<Effect>) -> Result<(), Disconnected> {
    match &mut *BUS.lock() {
        State::Open(bus) => bus.dispatch(effects),
        _ => Err(Disconnected),
    }
}

/// `timeout` in the whole milliseconds `dbus_connection_read_write` takes,
/// rounded up: a sub-millisecond wait rounded down to 0 would only poll.
fn read_write_millis(timeout: Duration) -> std::ffi::c_int {
    timeout.as_nanos().div_ceil(1_000_000).min(std::ffi::c_int::MAX as u128) as std::ffi::c_int
}

/// Keep reading while a call is unanswered, until its reply arrives or
/// `window` has passed on `elapsed`. `pending` is whether a
/// call is unanswered now; `read` waits up to the given time for the bus and
/// returns whether one still is. Never reads when nothing is pending.
fn wait_for_replies(
    window: Duration,
    mut pending: bool,
    mut read: impl FnMut(Duration) -> Result<bool, Disconnected>,
    mut elapsed: impl FnMut() -> Duration,
) -> Result<(), Disconnected> {
    while pending {
        let Some(left) = window.checked_sub(elapsed()).filter(|left| !left.is_zero()) else {
            break;
        };
        pending = read(left)?;
    }
    Ok(())
}

/// Withdraw this process's shown notifications and close the bus, at quit.
pub(in crate::platform::linux) fn withdraw_shown() {
    withdraw_in(&mut BUS.lock(), WITHDRAW_REPLY_WAIT);
}

/// `window` bounds the wait for unanswered `Notify` calls (see `Bus::withdraw_shown`).
fn withdraw_in(state: &mut State, window: Duration) {
    if let State::Open(bus) = state {
        bus.withdraw_shown(window);
    }
    *state = State::Closed;
}

/// Drop the connection; later notifications use `notify-send`. Calls the
/// server never answered become `Fallback` effects, so they are still shown.
pub(super) fn close(effects: &mut Vec<Effect>) {
    let mut state = BUS.lock();
    if let State::Open(bus) = &mut *state {
        bus.tracker.abandon(effects);
    }
    *state = State::Closed;
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_char;
    use std::sync::mpsc;

    const ORIGIN: &str = "0000000000000001-1-00000000000000000000000000000001";

    fn route(pane: u64) -> Route {
        Route { origin: ORIGIN.to_owned(), pane }
    }

    #[test]
    fn a_click_selects_the_pane_with_the_servers_token() {
        let mut tracker = Tracker::default();
        tracker.sent(5, route(9), "title".into(), "body".into());
        assert_eq!(tracker.on(Incoming::Shown { serial: 5, id: 77 }), None);
        assert_eq!(tracker.on(Incoming::Token { id: 77, token: "tok".into() }), None);
        assert_eq!(
            tracker.on(Incoming::Invoked { id: 77, action: "default".into() }),
            Some(Effect::Click { origin: ORIGIN.into(), pane: 9, token: Some("tok".into()) })
        );
        assert_eq!(tracker.on(Incoming::Invoked { id: 77, action: "default".into() }), None, "one click per notification");
    }

    #[test]
    fn a_click_without_a_token_still_selects_the_pane() {
        let mut tracker = Tracker::default();
        tracker.sent(5, route(9), "t".into(), "b".into());
        tracker.on(Incoming::Shown { serial: 5, id: 77 });
        assert_eq!(
            tracker.on(Incoming::Invoked { id: 77, action: "default".into() }),
            Some(Effect::Click { origin: ORIGIN.into(), pane: 9, token: None })
        );
    }

    #[test]
    fn a_refused_notify_falls_back_to_the_helper_once() {
        let mut tracker = Tracker::default();
        tracker.sent(5, route(9), "title".into(), "body".into());
        assert_eq!(tracker.on(Incoming::Failed { serial: 5 }), Some(Effect::Fallback { title: "title".into(), body: "body".into() }));
        assert_eq!(tracker.on(Incoming::Failed { serial: 5 }), None);
    }

    #[test]
    fn unrelated_messages_change_nothing() {
        let mut tracker = Tracker::default();
        // Replies to other calls (AddMatch) and signals for other clients.
        assert_eq!(tracker.on(Incoming::Failed { serial: 1 }), None);
        assert_eq!(tracker.on(Incoming::Shown { serial: 1, id: 3 }), None);
        assert_eq!(tracker.on(Incoming::Invoked { id: 3, action: "default".into() }), None);
        assert_eq!(tracker.on(Incoming::Token { id: 3, token: "t".into() }), None);
        assert_eq!(tracker.on(Incoming::Other), None);
        tracker.sent(5, route(9), "t".into(), "b".into());
        tracker.on(Incoming::Shown { serial: 5, id: 77 });
        assert_eq!(tracker.on(Incoming::Invoked { id: 77, action: "snooze".into() }), None, "only the default action clicks");
        assert_eq!(tracker.on(Incoming::Closed { id: 77 }), None);
        assert_eq!(tracker.on(Incoming::Invoked { id: 77, action: "default".into() }), None, "closed is forgotten");
    }

    #[test]
    fn a_lost_bus_falls_back_for_unanswered_calls_only() {
        let mut tracker = Tracker::default();
        tracker.sent(5, route(9), "shown".into(), "b".into());
        tracker.on(Incoming::Shown { serial: 5, id: 77 });
        tracker.sent(6, route(9), "waiting".into(), "b".into());
        let mut effects = Vec::new();
        tracker.abandon(&mut effects);
        assert_eq!(effects, [Effect::Fallback { title: "waiting".into(), body: "b".into() }]);
        assert_eq!(tracker.on(Incoming::Invoked { id: 77, action: "default".into() }), None, "nothing tracked after");
    }

    #[test]
    fn tracking_is_bounded() {
        let mut tracker = Tracker::default();
        for serial in 0..=MAX_TRACKED as u32 {
            tracker.sent(serial, route(1), String::new(), String::new());
        }
        assert_eq!(tracker.on(Incoming::Failed { serial: 0 }), None, "the oldest unanswered call was forgotten");
        for serial in 1..=MAX_TRACKED as u32 {
            tracker.on(Incoming::Shown { serial, id: serial + 100 });
        }
        tracker.sent(99, route(2), String::new(), String::new());
        tracker.on(Incoming::Shown { serial: 99, id: 999 });
        assert_eq!(tracker.on(Incoming::Invoked { id: 101, action: "default".into() }), None, "the oldest shown one was forgotten");
        assert!(tracker.on(Incoming::Invoked { id: 999, action: "default".into() }).is_some());
    }

    #[test]
    fn without_an_event_loop_notifications_are_unsupported() {
        // No unit test runs the event loop, so the bus socket cannot be
        // watched and nothing is left open.
        *BUS.lock() = State::Unopened;
        assert_eq!(show(ORIGIN, 1, "t", "b").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert!(watch_fd().is_none());
        assert_eq!(show(ORIGIN, 1, "t\0", "b").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        *BUS.lock() = State::Unopened;
    }

    /// A private `dbus-daemon`, so a test can take the bus away.
    struct PrivateBus {
        daemon: std::process::Child,
        address: CString,
        /// Holds the socket, which a killed daemon leaves behind.
        dir: std::path::PathBuf,
    }

    impl PrivateBus {
        fn start() -> Option<Self> {
            use std::io::BufRead;
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir()
                .join(format!("litty-bus-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&dir).unwrap();
            let spawned = std::process::Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .arg(format!("--address=unix:dir={}", dir.display()))
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let mut daemon = match spawned {
                Ok(daemon) => daemon,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    eprintln!("dbus-daemon not installed; skipping");
                    std::fs::remove_dir(&dir).unwrap();
                    return None;
                }
                Err(error) => panic!("dbus-daemon did not start: {error}"),
            };
            let mut line = String::new();
            let stdout = daemon.stdout.take().unwrap();
            std::io::BufReader::new(stdout).read_line(&mut line).unwrap();
            let address = CString::new(line.trim()).unwrap();
            Some(Self { daemon, address, dir })
        }

        /// Kill the daemon and wait until its end of every connection is closed.
        fn stop(&mut self) {
            self.daemon.kill().unwrap();
            self.daemon.wait().unwrap();
        }
    }

    // Reports instead of panicking: a panic while a failed test unwinds aborts.
    impl Drop for PrivateBus {
        fn drop(&mut self) {
            if let Ok(None) = self.daemon.try_wait()
                && let Err(error) = self.daemon.kill().and_then(|()| self.daemon.wait().map(drop))
            {
                eprintln!("dbus-daemon {} left running: {error}", self.daemon.id());
            }
            if let Err(error) = std::fs::remove_dir_all(&self.dir) {
                eprintln!("{} left behind: {error}", self.dir.display());
            }
        }
    }

    /// A bus that goes away before the event loop sees its hangup is noticed
    /// by the next send: the bus closes, the notification is refused so the
    /// caller uses `notify-send`, and calls the server never answered fall back.
    #[test]
    fn a_bus_lost_before_a_send_closes_and_falls_back() {
        if lib().is_none() {
            return;
        }
        let Some(mut daemon) = PrivateBus::start() else { return };
        let mut bus = Bus::open_at(&daemon.address).expect("private bus");
        bus.tracker.sent(1000, route(1), "earlier".into(), "unanswered".into());
        let mut state = State::Open(Box::new(bus));
        daemon.stop();

        let mut effects = Vec::new();
        let sent = send_on(&mut state, route(2), "now", "body", c"now", c"body", &mut effects);

        assert_eq!(sent.map_err(|e| e.kind()), Err(io::ErrorKind::Unsupported));
        assert_eq!(effects, [Effect::Fallback { title: "earlier".into(), body: "unanswered".into() }]);
        assert!(matches!(state, State::Closed));
    }

    #[test]
    fn shown_notifications_are_taken_once_for_withdrawal() {
        let mut tracker = Tracker::default();
        tracker.sent(1, route(5), "t".into(), "b".into());
        tracker.sent(2, route(6), "t".into(), "b".into());
        tracker.sent(3, route(7), "t".into(), "b".into());
        tracker.on(Incoming::Shown { serial: 1, id: 10 });
        tracker.on(Incoming::Shown { serial: 2, id: 11 });
        tracker.on(Incoming::Closed { id: 10 }); // closed by the user: nothing to withdraw
        assert_eq!(tracker.take_shown(), vec![11]);
        assert_eq!(tracker.take_shown(), Vec::<u32>::new());
        // A click after withdrawal no longer routes.
        assert_eq!(tracker.on(Incoming::Invoked { id: 11, action: "default".into() }), None);
    }

    #[test]
    fn close_calls_have_the_spec_signature() {
        let Some(lib) = lib() else { return };
        unsafe {
            let msg = lib.close_call(42);
            assert!(!msg.is_null());
            assert_eq!(CStr::from_ptr((lib.dbus_message_get_signature)(msg)), c"u");
            assert_eq!(CStr::from_ptr((lib.dbus_message_get_member)(msg)), c"CloseNotification");
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init)(msg, &mut iter);
            assert_eq!(lib.u32_at(&mut iter), Some(42));
            (lib.dbus_message_unref)(msg);
        }
    }

    #[test]
    fn an_idle_quit_does_not_wait_for_replies() {
        let mut reads = 0;
        let waited = wait_for_replies(WITHDRAW_REPLY_WAIT, false, |_| { reads += 1; Ok(false) }, || Duration::ZERO);
        assert_eq!((waited, reads), (Ok(()), 0));
    }

    #[test]
    fn waiting_stops_when_the_reply_arrives() {
        let mut reads = Vec::new();
        let mut now = Duration::ZERO;
        let waited = wait_for_replies(
            WITHDRAW_REPLY_WAIT,
            true,
            |timeout| { reads.push(timeout); Ok(reads.len() < 2) },
            || { now += Duration::from_millis(10); now },
        );
        assert_eq!(waited, Ok(()));
        assert_eq!(reads, [WITHDRAW_REPLY_WAIT - Duration::from_millis(10), WITHDRAW_REPLY_WAIT - Duration::from_millis(20)]);
    }

    #[test]
    fn waiting_stops_at_the_deadline() {
        let mut reads = 0;
        let mut now = Duration::ZERO;
        let waited = wait_for_replies(
            WITHDRAW_REPLY_WAIT,
            true,
            |timeout| { reads += 1; assert!(timeout <= WITHDRAW_REPLY_WAIT); Ok(true) },
            || { now += WITHDRAW_REPLY_WAIT / 4; now },
        );
        assert_eq!((waited, reads), (Ok(()), 3));
    }

    /// A wait shorter than 1 ms must block for 1 ms, not poll: rounding it
    /// down to 0 made `wait_for_replies` spin until its deadline.
    #[test]
    fn read_write_timeouts_round_up_to_whole_milliseconds() {
        assert_eq!(read_write_millis(Duration::ZERO), 0, "a zero wait still polls");
        assert_eq!(read_write_millis(Duration::from_nanos(1)), 1);
        assert_eq!(read_write_millis(Duration::from_micros(999)), 1);
        assert_eq!(read_write_millis(Duration::from_millis(1)), 1);
        assert_eq!(read_write_millis(Duration::from_micros(1_001)), 2);
        assert_eq!(read_write_millis(Duration::MAX), std::ffi::c_int::MAX);
    }

    #[test]
    fn waiting_reports_a_lost_bus() {
        assert_eq!(wait_for_replies(WITHDRAW_REPLY_WAIT, true, |_| Err(Disconnected), || Duration::ZERO), Err(Disconnected));
    }

    /// Quitting after the bus went away skips the withdrawal, leaves the
    /// state closed, and does not panic.
    #[test]
    fn withdrawing_on_a_lost_bus_closes_it() {
        if lib().is_none() {
            return;
        }
        let Some(mut daemon) = PrivateBus::start() else { return };
        let mut bus = Bus::open_at(&daemon.address).expect("private bus");
        bus.tracker.sent(1000, route(1), "unanswered".into(), "b".into());
        let mut state = State::Open(Box::new(bus));
        daemon.stop();

        withdraw_in(&mut state, WITHDRAW_REPLY_WAIT);

        assert!(matches!(state, State::Closed));
    }

    /// When the fake server answers `Notify`.
    #[derive(Clone, Copy)]
    enum Reply {
        /// No notification is sent.
        Idle,
        /// Answered and read before quitting.
        BeforeQuit,
        /// Answered only after quitting has begun, still within the wait.
        Late,
    }

    /// The id the fake server gives the notification.
    const SHOWN_ID: u32 = 7;
    /// The reply wait these tests quit with: generous, so a slow machine
    /// cannot push the `Late` reply past it.
    const TEST_WINDOW: Duration = Duration::from_secs(5);
    /// How late a `Late` reply is: past the first, non-blocking read of the
    /// bus and well inside `TEST_WINDOW`.
    const LATE_REPLY: Duration = Duration::from_millis(200);
    /// Bound for every test-side wait on the bus, beyond `TEST_WINDOW`.
    const TEST_DEADLINE: Duration = Duration::from_secs(10);

    /// The next message on `conn` before `deadline`; `None` on timeout or loss.
    unsafe fn next_message(lib: &DBusLib, conn: *mut Conn, deadline: Instant) -> Option<*mut Msg> {
        loop {
            let msg = unsafe { (lib.dbus_connection_pop_message)(conn) };
            if !msg.is_null() {
                return Some(msg);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            let millis = left.as_millis().clamp(1, i32::MAX as u128) as std::ffi::c_int;
            if unsafe { (lib.dbus_connection_read_write)(conn, millis) } == 0 {
                return None;
            }
        }
    }

    /// A fake `org.freedesktop.Notifications` on its own thread: it answers
    /// `Notify` with `SHOWN_ID` as `reply` says, then returns the ids of the
    /// `CloseNotification` calls `client` (a unique bus name) made before it
    /// left the bus. `ready` fires once it owns the name.
    fn fake_server(address: CString, client: CString, reply: Reply, ready: mpsc::SyncSender<()>) -> std::thread::JoinHandle<Vec<u32>> {
        std::thread::spawn(move || unsafe {
            let lib = DBusLib::load().expect("libdbus-1");
            let (conn, _) = dbus::open_session(&lib, &address).expect("private bus");
            // The client leaving is the barrier: the daemon delivers its
            // messages before announcing that its name is gone.
            let rule = CString::new(format!(
                "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{}'",
                client.to_str().unwrap(),
            )).unwrap();
            (lib.dbus_bus_add_match)(conn, rule.as_ptr(), std::ptr::null_mut());
            // Blocks for the reply, so the match above is in place too.
            const DO_NOT_QUEUE: u32 = 4;
            const PRIMARY_OWNER: std::ffi::c_int = 1;
            let owned = (lib.dbus_bus_request_name)(conn, NOTIFY_DEST.as_ptr(), DO_NOT_QUEUE, std::ptr::null_mut());
            assert_eq!(owned, PRIMARY_OWNER, "fake server owns the name");
            ready.send(()).unwrap();
            let deadline = Instant::now() + TEST_DEADLINE;
            let mut closed = Vec::new();
            while let Some(msg) = next_message(&lib, conn, deadline) {
                let member = (lib.dbus_message_get_member)(msg);
                let member = (!member.is_null()).then(|| CStr::from_ptr(member).to_owned());
                if (lib.dbus_message_is_signal)(msg, c"org.freedesktop.DBus".as_ptr(), c"NameOwnerChanged".as_ptr()) != 0 {
                    (lib.dbus_message_unref)(msg);
                    break;
                }
                match member.as_deref() {
                    Some(m) if m == c"Notify" && !matches!(reply, Reply::Idle) => {
                        if matches!(reply, Reply::Late) {
                            // Lateness is what this case tests, not a synchronization point.
                            std::thread::sleep(LATE_REPLY);
                        }
                        let answer = (lib.dbus_message_new_method_return)(msg);
                        let mut iter = DBusMessageIter::new();
                        (lib.dbus_message_iter_init_append)(answer, &mut iter);
                        assert!(lib.append_u32(&mut iter, SHOWN_ID));
                        assert!((lib.dbus_connection_send)(conn, answer, std::ptr::null_mut()) != 0);
                        (lib.dbus_message_unref)(answer);
                        (lib.dbus_connection_flush)(conn);
                    }
                    Some(m) if m == c"CloseNotification" => {
                        let mut iter = DBusMessageIter::new();
                        (lib.dbus_message_iter_init)(msg, &mut iter);
                        closed.push(lib.u32_at(&mut iter).expect("CloseNotification id"));
                    }
                    _ => {}
                }
                (lib.dbus_message_unref)(msg);
            }
            (lib.dbus_connection_close)(conn);
            (lib.dbus_connection_unref)(conn);
            closed
        })
    }

    /// Quits with a notification answered as `reply` says, through a fake
    /// server on a private bus. Returns the ids the server was asked to
    /// close and how long `withdraw_in` took; `None` without dbus.
    fn withdraw_with_server(reply: Reply) -> Option<(Vec<u32>, Duration)> {
        lib()?;
        let daemon = PrivateBus::start()?;
        let mut bus = Bus::open_at(&daemon.address).expect("private bus");
        let client = unsafe { CStr::from_ptr((bus.lib.dbus_bus_get_unique_name)(bus.conn)) }.to_owned();
        let (ready, started) = mpsc::sync_channel(1);
        let server = fake_server(daemon.address.clone(), client, reply, ready);
        started.recv_timeout(TEST_DEADLINE).expect("fake server ready");
        if !matches!(reply, Reply::Idle) {
            bus.send(route(1), "t", "b", c"t", c"b").expect("notify sent");
        }
        if matches!(reply, Reply::BeforeQuit) {
            let deadline = Instant::now() + TEST_DEADLINE;
            let mut effects = Vec::new();
            while bus.tracker.has_unanswered() {
                let left = deadline.checked_duration_since(Instant::now()).expect("Notify answered in time");
                bus.dispatch_within(left, &mut effects).expect("bus stays up");
            }
            assert!(effects.is_empty());
        }
        let mut state = State::Open(Box::new(bus));
        let started = Instant::now();
        withdraw_in(&mut state, TEST_WINDOW);
        let took = started.elapsed();
        assert!(matches!(state, State::Closed));
        Some((server.join().expect("fake server"), took))
    }

    #[test]
    fn quitting_closes_a_shown_notification_by_its_id() {
        let Some((closed, _)) = withdraw_with_server(Reply::BeforeQuit) else { return };
        assert_eq!(closed, [SHOWN_ID]);
    }

    #[test]
    fn quitting_closes_a_notification_whose_reply_is_late() {
        let Some((closed, _)) = withdraw_with_server(Reply::Late) else { return };
        assert_eq!(closed, [SHOWN_ID], "a reply within the wait is still withdrawn");
    }

    #[test]
    fn quitting_without_notifications_closes_nothing_and_does_not_wait() {
        let Some((closed, took)) = withdraw_with_server(Reply::Idle) else { return };
        assert_eq!(closed, Vec::<u32>::new());
        assert!(took < TEST_WINDOW / 5, "an idle quit waited {took:?}");
    }

    fn lib() -> Option<DBusLib> {
        let lib = DBusLib::load();
        if lib.is_none() {
            eprintln!("libdbus-1 not installed; skipping");
        }
        lib
    }

    unsafe fn append_text(lib: &DBusLib, iter: &mut DBusMessageIter, s: &CStr) {
        let ptr = s.as_ptr();
        unsafe { (lib.dbus_message_iter_append_basic)(iter, DBUS_TYPE_STRING, (&ptr as *const *const c_char).cast()) };
    }

    unsafe fn signal(lib: &DBusLib, member: &CStr, id: u32, text: Option<&CStr>) -> *mut Msg {
        unsafe {
            let msg = (lib.dbus_message_new_signal)(NOTIFY_PATH.as_ptr(), NOTIFY_IFACE.as_ptr(), member.as_ptr());
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(msg, &mut iter);
            (lib.dbus_message_iter_append_basic)(&mut iter, DBUS_TYPE_UINT32, (&id as *const u32).cast());
            match text {
                Some(text) => append_text(lib, &mut iter, text),
                None => {
                    let reason = 2u32;
                    (lib.dbus_message_iter_append_basic)(&mut iter, DBUS_TYPE_UINT32, (&reason as *const u32).cast());
                }
            }
            msg
        }
    }

    /// The call matches the specification's `Notify(susssasa{sv}i)` with
    /// one default action, so servers accept it and send `ActionInvoked`.
    #[test]
    fn notify_calls_have_the_spec_signature_and_a_default_action() {
        let Some(lib) = lib() else { return };
        unsafe {
            let msg = lib.notify_call(c"title", c"body");
            assert!(!msg.is_null());
            assert_eq!(CStr::from_ptr((lib.dbus_message_get_signature)(msg)), c"susssasa{sv}i");
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init)(msg, &mut iter);
            assert_eq!(lib.string_at(&mut iter), Some(APP_NAME));
            for _ in 0..5 {
                (lib.dbus_message_iter_next)(&mut iter);
            }
            let mut actions = DBusMessageIter::new();
            (lib.dbus_message_iter_recurse)(&mut iter, &mut actions);
            assert_eq!(lib.string_at(&mut actions), Some(DEFAULT_ACTION));
            (lib.dbus_message_iter_next)(&mut actions);
            assert_eq!(lib.string_at(&mut actions), Some(c"Open"));
            (lib.dbus_message_unref)(msg);
        }
    }

    #[test]
    fn replies_and_signals_are_classified() {
        let Some(lib) = lib() else { return };
        unsafe {
            let call = lib.notify_call(c"t", c"b");
            (lib.dbus_message_set_serial)(call, 7);
            let reply = (lib.dbus_message_new_method_return)(call);
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(reply, &mut iter);
            let id = 42u32;
            (lib.dbus_message_iter_append_basic)(&mut iter, DBUS_TYPE_UINT32, (&id as *const u32).cast());
            assert_eq!(lib.notification_incoming(reply), Incoming::Shown { serial: 7, id: 42 });
            (lib.dbus_message_unref)(reply);

            let empty = (lib.dbus_message_new_method_return)(call);
            assert_eq!(lib.notification_incoming(empty), Incoming::Failed { serial: 7 });
            (lib.dbus_message_unref)(empty);

            let error = (lib.dbus_message_new_error)(call, c"org.freedesktop.DBus.Error.ServiceUnknown".as_ptr(), c"no".as_ptr());
            assert_eq!(lib.notification_incoming(error), Incoming::Failed { serial: 7 });
            (lib.dbus_message_unref)(error);
            (lib.dbus_message_unref)(call);

            for (member, text, expected) in [
                (c"ActionInvoked", Some(c"default"), Incoming::Invoked { id: 42, action: "default".into() }),
                (c"ActivationToken", Some(c"tok"), Incoming::Token { id: 42, token: "tok".into() }),
                (c"NotificationClosed", None, Incoming::Closed { id: 42 }),
            ] {
                let msg = signal(&lib, member, 42, text);
                assert_eq!(lib.notification_incoming(msg), expected, "{member:?}");
                (lib.dbus_message_unref)(msg);
            }
            let other = (lib.dbus_message_new_signal)(NOTIFY_PATH.as_ptr(), c"org.example.Other".as_ptr(), c"ActionInvoked".as_ptr());
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(other, &mut iter);
            (lib.dbus_message_iter_append_basic)(&mut iter, DBUS_TYPE_UINT32, (&id as *const u32).cast());
            append_text(&lib, &mut iter, c"default");
            assert_eq!(lib.notification_incoming(other), Incoming::Other);
            (lib.dbus_message_unref)(other);
        }
    }
}

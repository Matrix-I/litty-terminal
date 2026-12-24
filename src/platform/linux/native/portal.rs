//! System light/dark preference from the XDG desktop portal
//! (`org.freedesktop.appearance` `color-scheme`), through a dynamically
//! loaded `libdbus-1.so.3`. GNOME, KDE and the other desktops that ship a
//! settings portal publish it on X11 and Wayland alike.

use std::ffi::{c_char, c_int, CStr, CString};
use std::io;
use std::os::fd::RawFd;
use std::sync::mpsc;
use std::time::Duration;

use parking_lot::Mutex;

use crate::platform::gui::Theme;
use super::dbus::{
    self, Conn, DBusLib, DBusMessageIter, Msg, DBUS_MESSAGE_TYPE_ERROR, DBUS_MESSAGE_TYPE_METHOD_RETURN,
    DBUS_TYPE_STRING,
};

const PORTAL_DEST: &CStr = c"org.freedesktop.portal.Desktop";
const PORTAL_PATH: &CStr = c"/org/freedesktop/portal/desktop";
const SETTINGS_IFACE: &CStr = c"org.freedesktop.portal.Settings";
const SETTING_CHANGED: &CStr = c"SettingChanged";
const APPEARANCE_NS: &CStr = c"org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &CStr = c"color-scheme";
const CHANGE_MATCH: &CStr = c"type='signal',interface='org.freedesktop.portal.Settings',\
member='SettingChanged',path='/org/freedesktop/portal/desktop',arg0='org.freedesktop.appearance'";
/// The bus driver: the only sender of `NameOwnerChanged` and of the
/// `GetNameOwner` reply.
const BUS_DRIVER: &CStr = c"org.freedesktop.DBus";
const BUS_DRIVER_PATH: &CStr = c"/org/freedesktop/DBus";
const GET_NAME_OWNER: &CStr = c"GetNameOwner";
const NAME_OWNER_CHANGED: &CStr = c"NameOwnerChanged";
const OWNER_MATCH: &CStr = c"type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
member='NameOwnerChanged',arg0='org.freedesktop.portal.Desktop'";
/// The first window waits up to this long after the portal was opened for
/// its first answer, so it opens in the right theme; a later answer still
/// applies, as a theme change.
const FIRST_READ_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// How long the event loop's startup (and so the first window) waits for
/// the portal's bus to open on the opener thread. The bus normally opens
/// in a few milliseconds, so the first window still gets the real theme
/// (then `FIRST_READ_WAIT` for its answer); a hung bus delays startup by
/// no more than this, the window opens in the dark default, and a portal
/// that opens later switches it with a `SystemAppearance` event.
const STARTUP_WAIT: Duration = Duration::from_millis(200);
/// How long the opener thread waits for the bus to open before it gives up
/// (`Closed`, never retried). Past libdbus's default 25 s wait for the
/// `Hello` reply, so it only ends an open that hangs where libdbus sets no
/// timeout (a blocking `connect`, such as a `tcp:` address to an
/// unreachable host or a full socket backlog).
const OPEN_DEADLINE: Duration = Duration::from_secs(30);

/// What is left of `FIRST_READ_WAIT` once `elapsed` passed since opening.
fn first_read_wait_left(elapsed: std::time::Duration) -> std::time::Duration {
    FIRST_READ_WAIT.saturating_sub(elapsed)
}

impl DBusLib {
    /// `color-scheme` from a `Read`/`ReadOne` reply.
    ///
    /// # Safety
    /// `reply` must be a live message.
    unsafe fn scheme_in_reply(&self, reply: *mut Msg) -> Option<u32> {
        let mut iter = DBusMessageIter::new();
        unsafe {
            if (self.dbus_message_iter_init)(reply, &mut iter) == 0 {
                return None;
            }
            self.uint_in_variants(&mut iter)
        }
    }

    /// `color-scheme` from a `SettingChanged(namespace, key, value)` signal,
    /// or `None` for any other setting.
    ///
    /// # Safety
    /// `signal` must be a live message.
    unsafe fn scheme_in_signal(&self, signal: *mut Msg) -> Option<u32> {
        let mut iter = DBusMessageIter::new();
        unsafe {
            if (self.dbus_message_is_signal)(signal, SETTINGS_IFACE.as_ptr(), SETTING_CHANGED.as_ptr()) == 0
                || (self.dbus_message_iter_init)(signal, &mut iter) == 0
                || self.string_at(&mut iter)? != APPEARANCE_NS
                || (self.dbus_message_iter_next)(&mut iter) == 0
                || self.string_at(&mut iter)? != COLOR_SCHEME_KEY
                || (self.dbus_message_iter_next)(&mut iter) == 0
            {
                return None;
            }
            self.uint_in_variants(&mut iter)
        }
    }

    /// The new owner of `org.freedesktop.portal.Desktop` from a
    /// `NameOwnerChanged(name, old, new)` signal (`None` when the name was
    /// released); `None` for any other message. The sender is not checked
    /// here: `Tracker::apply` takes it only from the bus driver.
    ///
    /// # Safety
    /// `msg` must be a live message.
    unsafe fn portal_owner_change(&self, msg: *mut Msg) -> Option<Option<CString>> {
        let mut iter = DBusMessageIter::new();
        unsafe {
            if (self.dbus_message_is_signal)(msg, BUS_DRIVER.as_ptr(), NAME_OWNER_CHANGED.as_ptr()) == 0
                || (self.dbus_message_iter_init)(msg, &mut iter) == 0
                || self.string_at(&mut iter)? != PORTAL_DEST
                || (self.dbus_message_iter_next)(&mut iter) == 0
                || (self.dbus_message_iter_next)(&mut iter) == 0
            {
                return None;
            }
            let owner = self.string_at(&mut iter)?;
            Some((!owner.is_empty()).then(|| owner.to_owned()))
        }
    }

    /// The portal name's owner from the reply to `GetNameOwner` call
    /// `query` (`None` from an error: no owner); `None` for any other
    /// message. The sender is not checked here: `Tracker::apply` takes it
    /// only from the bus driver.
    ///
    /// # Safety
    /// `msg` must be a live message.
    unsafe fn portal_owner_reply(&self, msg: *mut Msg, query: Option<u32>) -> Option<Option<CString>> {
        unsafe {
            let kind = (self.dbus_message_get_type)(msg);
            if !matches!(kind, DBUS_MESSAGE_TYPE_METHOD_RETURN | DBUS_MESSAGE_TYPE_ERROR)
                || query != Some((self.dbus_message_get_reply_serial)(msg))
            {
                return None;
            }
            if kind == DBUS_MESSAGE_TYPE_ERROR {
                return Some(None);
            }
            let mut iter = DBusMessageIter::new();
            if (self.dbus_message_iter_init)(msg, &mut iter) == 0 {
                return Some(None);
            }
            Some(self.string_at(&mut iter).filter(|owner| !owner.is_empty()).map(CStr::to_owned))
        }
    }

    /// The unique name that sent `msg`, if it names one.
    ///
    /// # Safety
    /// `msg` must be a live message; the name lives as long as it does.
    unsafe fn portal_msg_sender<'a>(&self, msg: *mut Msg) -> Option<&'a CStr> {
        unsafe {
            let sender = (self.dbus_message_get_sender)(msg);
            (!sender.is_null()).then(|| CStr::from_ptr(sender))
        }
    }

    /// What `msg` means for the read awaiting the reply `pending`.
    ///
    /// # Safety
    /// `msg` must be a live message.
    unsafe fn classify(&self, msg: *mut Msg, pending: Option<u32>) -> Incoming {
        unsafe {
            let kind = (self.dbus_message_get_type)(msg);
            let answers_read = matches!(kind, DBUS_MESSAGE_TYPE_METHOD_RETURN | DBUS_MESSAGE_TYPE_ERROR)
                && pending == Some((self.dbus_message_get_reply_serial)(msg));
            if answers_read {
                return match (kind, self.scheme_in_reply(msg)) {
                    (DBUS_MESSAGE_TYPE_METHOD_RETURN, Some(scheme)) => Incoming::Answer(scheme),
                    _ => Incoming::ReadFailed,
                };
            }
            if let Some(owner) = self.portal_owner_change(msg) {
                return Incoming::OwnerChanged(owner);
            }
            self.scheme_in_signal(msg).map_or(Incoming::Other, Incoming::Changed)
        }
    }
}

/// A message from the bus, as far as the theme is concerned.
#[derive(Debug, PartialEq, Eq)]
enum Incoming {
    /// The read's answer.
    Answer(u32),
    /// A `SettingChanged` signal for `color-scheme`.
    Changed(u32),
    /// The read failed: an error reply, or a value that is no `u32`.
    ReadFailed,
    /// `NameOwnerChanged` for the portal's name: its new owner, if any.
    OwnerChanged(Option<CString>),
    /// The reply to our `GetNameOwner`: the portal name's owner, if any.
    OwnerReply(Option<CString>),
    Other,
}

/// What a message did to the `Tracker`.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Not believed (a forged sender), or nothing the tracker follows.
    Ignored,
    /// Believed; the theme stays.
    Kept,
    /// Believed; the new theme.
    Changed(Theme),
    /// The bus driver says a (restarted) portal took the name: read its
    /// current theme.
    Reread,
}

/// Whether a `SettingChanged` or a read's answer from `sender` comes from
/// the portal, whose unique name is `owner`. Any client on the session bus
/// can send the signal straight to us (a unicast signal skips match rules),
/// so only the owner's is believed; none is before the owner is known.
fn from_portal(owner: Option<&CStr>, sender: Option<&CStr>) -> bool {
    owner.is_some() && owner == sender
}

/// The theme the portal reported, and who the portal is: the owner of
/// `org.freedesktop.portal.Desktop` as only the bus driver tells it (the
/// `GetNameOwner` reply, then `NameOwnerChanged`, which also covers a
/// portal activated by our read). A reply's own sender never sets it.
#[derive(Default)]
struct Tracker {
    theme: Option<Theme>,
    owner: Option<CString>,
}

impl Tracker {
    /// Apply `incoming`, sent by `sender`. A theme change is dark again
    /// when the portal no longer states a preference.
    fn apply(&mut self, incoming: Incoming, sender: Option<&CStr>) -> Outcome {
        let from_driver = sender == Some(BUS_DRIVER);
        let scheme = match incoming {
            Incoming::OwnerReply(owner) if from_driver => {
                self.owner = owner;
                return Outcome::Kept;
            }
            Incoming::OwnerChanged(owner) if from_driver => {
                let reread = owner.is_some();
                self.owner = owner;
                return if reread { Outcome::Reread } else { Outcome::Kept };
            }
            Incoming::Answer(scheme) | Incoming::Changed(scheme) if from_portal(self.owner.as_deref(), sender) => scheme,
            _ => return Outcome::Ignored,
        };
        let theme = theme_from_scheme(scheme);
        if theme == self.theme {
            return Outcome::Kept;
        }
        self.theme = theme;
        Outcome::Changed(theme.unwrap_or(Theme::Dark))
    }
}

/// The portal's two methods for one setting: `ReadOne` (portal version 2),
/// then the deprecated `Read` older portals still answer.
const READ_METHODS: [&CStr; 2] = [c"ReadOne", c"Read"];

/// Theme for a portal `color-scheme` value: 1 prefers dark, 2 prefers
/// light. 0 is no preference, where the app keeps its own (dark) default,
/// as the portal specification asks; unknown future values likewise.
fn theme_from_scheme(scheme: u32) -> Option<Theme> {
    match scheme {
        1 => Some(Theme::Dark),
        2 => Some(Theme::Light),
        _ => None,
    }
}

struct Portal {
    lib: DBusLib,
    conn: *mut Conn,
    fd: RawFd,
    tracker: Tracker,
    /// The read awaiting its reply: the call's serial and its index in
    /// `READ_METHODS`.
    pending: Option<(u32, usize)>,
    /// Our `GetNameOwner` call awaiting the bus driver's reply.
    owner_query: Option<u32>,
    /// When the first read was sent (`FIRST_READ_WAIT`).
    opened_at: std::time::Instant,
}

// The connection is used by one thread at a time: the opener's inner
// thread until it hands the portal over, then only under `PORTAL`'s lock.
unsafe impl Send for Portal {}

impl Portal {
    /// Blocks until the bus answers `Hello` (libdbus waits up to its default
    /// 25 s), so it runs on the opener thread, never the event loop's.
    fn open() -> Option<Self> {
        Self::open_at(&dbus::session_address()?)
    }

    fn open_at(address: &CStr) -> Option<Self> {
        let lib = DBusLib::load()?;
        let (conn, fd) = dbus::open_session(&lib, address)?;
        // Subscribe before reading, so a switch in between is not lost.
        // No error out-parameter: the match is sent without waiting for the reply.
        unsafe {
            (lib.dbus_bus_add_match)(conn, CHANGE_MATCH.as_ptr(), std::ptr::null_mut());
            (lib.dbus_bus_add_match)(conn, OWNER_MATCH.as_ptr(), std::ptr::null_mut());
        }
        let mut portal = Self {
            lib,
            conn,
            fd,
            tracker: Tracker::default(),
            pending: None,
            owner_query: None,
            opened_at: std::time::Instant::now(),
        };
        // Who the portal is, before the read it answers. Neither is waited
        // for here: the answers come while the app starts up.
        portal.send_owner_query();
        portal.send_read(0);
        Some(portal)
    }

    /// Ask the bus driver who owns the portal's name, without waiting: the
    /// reply arrives through `dispatch` (flushed with the read after it).
    fn send_owner_query(&mut self) {
        let lib = &self.lib;
        unsafe {
            let msg = (lib.dbus_message_new_method_call)(
                BUS_DRIVER.as_ptr(), BUS_DRIVER_PATH.as_ptr(), BUS_DRIVER.as_ptr(), GET_NAME_OWNER.as_ptr(),
            );
            if msg.is_null() {
                return;
            }
            let mut args = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(msg, &mut args);
            let ptr = PORTAL_DEST.as_ptr();
            let mut serial = 0u32;
            if (lib.dbus_message_iter_append_basic)(&mut args, DBUS_TYPE_STRING, (&ptr as *const *const c_char).cast()) != 0
                && (lib.dbus_connection_send)(self.conn, msg, &mut serial) != 0
            {
                self.owner_query = Some(serial);
            }
            (lib.dbus_message_unref)(msg);
        }
    }

    /// Ask for `color-scheme` with `READ_METHODS[method]`, without waiting:
    /// the reply arrives through `dispatch`.
    fn send_read(&mut self, method: usize) {
        self.pending = None;
        let Some(name) = READ_METHODS.get(method) else { return };
        let lib = &self.lib;
        unsafe {
            let msg = (lib.dbus_message_new_method_call)(
                PORTAL_DEST.as_ptr(), PORTAL_PATH.as_ptr(), SETTINGS_IFACE.as_ptr(), name.as_ptr(),
            );
            if msg.is_null() {
                return;
            }
            let mut args = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(msg, &mut args);
            for arg in [APPEARANCE_NS, COLOR_SCHEME_KEY] {
                let ptr = arg.as_ptr();
                (lib.dbus_message_iter_append_basic)(&mut args, DBUS_TYPE_STRING, (&ptr as *const *const c_char).cast());
            }
            let mut serial = 0u32;
            if (lib.dbus_connection_send)(self.conn, msg, &mut serial) != 0 {
                self.pending = Some((serial, method));
            }
            (lib.dbus_message_unref)(msg);
            (lib.dbus_connection_flush)(self.conn);
        }
    }

    /// Take an answer already sent, then wait for one for what is left of
    /// `FIRST_READ_WAIT`; the new theme when it changed.
    fn wait_for_first_answer(&mut self) -> Option<Theme> {
        let mut changed = None;
        if self.pending.is_some() {
            unsafe { (self.lib.dbus_connection_read_write)(self.conn, 0) };
            changed = self.drain();
        }
        let left = first_read_wait_left(self.opened_at.elapsed());
        if !left.is_zero() {
            changed = self.wait_for_read(left).or(changed);
        }
        changed
    }

    /// Process bus traffic until the pending read is answered or `limit`
    /// passed; a missing portal answers with an error at once, so this
    /// only bounds a hung or slow-starting one. The new theme when it
    /// changed.
    fn wait_for_read(&mut self, limit: std::time::Duration) -> Option<Theme> {
        let deadline = std::time::Instant::now() + limit;
        let mut changed = None;
        while self.pending.is_some() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let millis = c_int::try_from(left.as_millis().max(1)).unwrap_or(c_int::MAX);
            if unsafe { (self.lib.dbus_connection_read_write)(self.conn, millis) } == 0 {
                break;
            }
            changed = self.drain().or(changed);
        }
        changed
    }

    /// Handle every queued message; the new theme when it changed.
    fn drain(&mut self) -> Option<Theme> {
        let mut changed = None;
        loop {
            let msg = unsafe { (self.lib.dbus_connection_pop_message)(self.conn) };
            if msg.is_null() {
                return changed;
            }
            let incoming = match unsafe { self.lib.portal_owner_reply(msg, self.owner_query) } {
                Some(owner) => Incoming::OwnerReply(owner),
                None => unsafe { self.lib.classify(msg, self.pending.map(|(serial, _)| serial)) },
            };
            // The sender lives in `msg`: used before it is released.
            let sender = unsafe { self.lib.portal_msg_sender(msg) };
            match incoming {
                // An error from the portal (no `ReadOne` on an old one) or
                // from the bus driver (no portal); not from anyone else.
                Incoming::ReadFailed => {
                    if from_portal(self.tracker.owner.as_deref(), sender) || sender == Some(BUS_DRIVER) {
                        let next = self.pending.map_or(READ_METHODS.len(), |(_, method)| method + 1);
                        self.send_read(next);
                    }
                }
                incoming => {
                    let answer = matches!(incoming, Incoming::Answer(_));
                    let owner_reply = matches!(incoming, Incoming::OwnerReply(_));
                    let outcome = self.tracker.apply(incoming, sender);
                    if outcome != Outcome::Ignored {
                        if answer {
                            self.pending = None;
                        }
                        if owner_reply {
                            self.owner_query = None;
                        }
                    }
                    match outcome {
                        Outcome::Changed(theme) => changed = Some(theme),
                        Outcome::Reread => self.send_read(0),
                        Outcome::Ignored | Outcome::Kept => {}
                    }
                }
            }
            unsafe { (self.lib.dbus_message_unref)(msg) };
        }
    }

    /// Read what the bus sent; `Err` once the connection is gone.
    fn dispatch(&mut self) -> Result<Option<Theme>, Disconnected> {
        unsafe { (self.lib.dbus_connection_read_write)(self.conn, 0) };
        let changed = self.drain();
        if unsafe { (self.lib.dbus_connection_get_is_connected)(self.conn) } == 0 {
            return Err(Disconnected);
        }
        Ok(changed)
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        unsafe {
            (self.lib.dbus_connection_close)(self.conn);
            (self.lib.dbus_connection_unref)(self.conn);
        }
    }
}

/// The session bus connection closed.
#[derive(Debug, PartialEq, Eq)]
pub struct Disconnected;

/// What the opener and the event loop need from the portal connection; the
/// tests stand in a connection that needs no D-Bus.
trait Connection: Send + 'static {
    /// The bus socket the event loop watches.
    fn fd(&self) -> RawFd;
    /// The last theme the portal reported.
    fn theme(&self) -> Option<Theme>;
    /// Wait (briefly) for the first read's answer; the new theme when it changed.
    fn first_answer(&mut self) -> Option<Theme>;
    /// Read what the bus sent; the new theme when it changed.
    fn dispatch(&mut self) -> Result<Option<Theme>, Disconnected>;
}

impl Connection for Portal {
    fn fd(&self) -> RawFd {
        self.fd
    }

    fn theme(&self) -> Option<Theme> {
        self.tracker.theme
    }

    fn first_answer(&mut self) -> Option<Theme> {
        self.wait_for_first_answer()
    }

    fn dispatch(&mut self) -> Result<Option<Theme>, Disconnected> {
        Portal::dispatch(self)
    }
}

enum State<P> {
    Unopened,
    /// The opener thread is opening the bus. `announce` once startup
    /// stopped waiting for it: the first window then opened in the dark
    /// default, so the theme the portal reports is sent as an event.
    Opening { announce: bool },
    Open { portal: Box<P>, announce: bool },
    /// No portal, or its bus went away: the last theme it reported stays.
    Closed(Option<Theme>),
}

static PORTAL: Mutex<State<Portal>> = Mutex::new(State::Unopened);

/// A job for the opener thread.
type Job = Box<dyn FnOnce() + Send>;

/// How the portal is opened and watched, and where theme changes go: the
/// app's event loop, or a test's stand-ins.
struct Hooks<P> {
    /// Opens the bus; may block, so it runs on a thread `spawn` starts.
    open: fn() -> Option<P>,
    spawn: fn(Job) -> io::Result<()>,
    /// Watches the bus socket; `false` closes the portal.
    watch: fn(RawFd) -> bool,
    /// Reports a theme change to the app.
    emit: fn(Theme),
    /// How long startup waits for the open (`STARTUP_WAIT` in the app).
    startup_wait: Duration,
    /// How long the bus may take to open (`OPEN_DEADLINE` in the app).
    deadline: Duration,
}

impl<P> Clone for Hooks<P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for Hooks<P> {}

fn spawn_opener(job: Job) -> io::Result<()> {
    std::thread::Builder::new().name("litty-portal".into()).spawn(job).map(drop)
}

fn emit_appearance(theme: Theme) {
    crate::platform::linux::EVENTS
        .emit(crate::platform::PlatformEvent::SystemAppearance { dark: theme == Theme::Dark });
}

const APP_HOOKS: Hooks<Portal> = Hooks {
    open: Portal::open,
    spawn: spawn_opener,
    watch: super::app::watch_settings_portal,
    emit: emit_appearance,
    startup_wait: STARTUP_WAIT,
    deadline: OPEN_DEADLINE,
};

/// Open the portal on the opener thread (once per process), and wait for
/// it at most `STARTUP_WAIT`, so a hung session bus never holds up the
/// event loop's startup and the first window. Called by the event loop
/// before the first window, so the theme answer arrives while the app
/// starts up; the opener watches the bus socket itself.
pub fn start() {
    start_in(&PORTAL, APP_HOOKS);
}

fn start_in<P: Connection>(slot: &'static Mutex<State<P>>, hooks: Hooks<P>) {
    let (done, finished) = mpsc::sync_channel(1);
    {
        let mut state = slot.lock();
        if !matches!(*state, State::Unopened) {
            return;
        }
        // The opener takes the lock only once the bus is open, after this
        // has set `Opening` and let go of it.
        match (hooks.spawn)(Box::new(move || finish_open(slot, hooks, done))) {
            Ok(()) => *state = State::Opening { announce: false },
            Err(error) => {
                eprintln!("litty: cannot open the settings portal ({error}); light/dark switches are not followed");
                *state = State::Closed(None);
                return;
            }
        }
    }
    if finished.recv_timeout(hooks.startup_wait).is_err()
        && let State::Opening { announce } = &mut *slot.lock()
    {
        *announce = true;
    }
}

/// The opener thread: open the bus on an inner thread and wait for it at
/// most `hooks.deadline`, so one that never returns strands only that
/// thread; then watch its socket and hand it over to `slot`. No bus, or
/// none in time, closes the portal for good. A bus opened after the wait
/// ended, or after the portal was closed meanwhile, is closed unused.
fn finish_open<P: Connection>(slot: &Mutex<State<P>>, hooks: Hooks<P>, done: mpsc::SyncSender<()>) {
    let (sent, received) = mpsc::sync_channel(1);
    let open = hooks.open;
    // A bus that opens after the wait finds the receiver gone, and the
    // failed send drops (closes) it.
    let opened = match (hooks.spawn)(Box::new(move || drop(sent.send(open())))) {
        Ok(()) => match received.recv_timeout(hooks.deadline) {
            Ok(opened) => opened,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("litty: the settings portal did not open in time; light/dark switches are not followed");
                None
            }
            // The open panicked.
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
        },
        Err(error) => {
            eprintln!("litty: cannot open the settings portal ({error}); light/dark switches are not followed");
            None
        }
    };
    let mut state = slot.lock();
    let State::Opening { announce } = *state else {
        drop(state);
        drop(opened);
        return;
    };
    // Watched under the lock: the event loop's read of a socket already
    // readable then finds the portal open, not still opening.
    *state = match opened {
        Some(portal) if (hooks.watch)(portal.fd()) => State::Open { portal: Box::new(portal), announce },
        _ => State::Closed(None),
    };
    drop(state);
    // Startup may have stopped waiting already.
    let _ = done.send(());
}

/// The desktop's light/dark preference; `None` without a settings portal,
/// while it is still opening, before its first answer, or when it states
/// no preference.
pub fn system_theme() -> Option<Theme> {
    system_theme_in(&PORTAL, APP_HOOKS)
}

fn system_theme_in<P: Connection>(slot: &'static Mutex<State<P>>, hooks: Hooks<P>) -> Option<Theme> {
    start_in(slot, hooks);
    let mut state = slot.lock();
    let (theme, changed) = match &mut *state {
        State::Open { portal, announce } => {
            let changed = portal.first_answer();
            // A late portal's first answer taken here would otherwise never
            // reach the windows that opened in the default.
            (portal.theme(), changed.filter(|_| *announce))
        }
        State::Closed(theme) => (*theme, None),
        State::Unopened | State::Opening { .. } => (None, None),
    };
    drop(state);
    if let Some(theme) = changed {
        (hooks.emit)(theme);
    }
    theme
}

/// The bus socket the event loop watches, while the portal is open.
pub fn watch_fd() -> Option<RawFd> {
    watch_fd_in(&PORTAL)
}

fn watch_fd_in<P: Connection>(slot: &Mutex<State<P>>) -> Option<RawFd> {
    match &*slot.lock() {
        State::Open { portal, .. } => Some(portal.fd()),
        _ => None,
    }
}

/// Handle bus traffic after `watch_fd` became readable, and report a
/// light/dark switch to the app (dark again when the portal no longer
/// states a preference), the portal's first answer included. `Err` once
/// the bus is gone: the caller stops watching the socket, then calls
/// `close`.
pub fn dispatch() -> Result<(), Disconnected> {
    dispatch_in(&PORTAL, APP_HOOKS)
}

fn dispatch_in<P: Connection>(slot: &Mutex<State<P>>, hooks: Hooks<P>) -> Result<(), Disconnected> {
    let changed = match &mut *slot.lock() {
        State::Open { portal, .. } => portal.dispatch()?,
        _ => return Err(Disconnected),
    };
    if let Some(theme) = changed {
        (hooks.emit)(theme);
    }
    Ok(())
}

/// Drop the connection (and its socket), keeping the last known theme. A
/// portal still opening is closed unused once it opens.
pub fn close() {
    close_in(&PORTAL);
}

fn close_in<P: Connection>(slot: &Mutex<State<P>>) {
    let mut state = slot.lock();
    let theme = match &*state {
        State::Open { portal, .. } => portal.theme(),
        State::Closed(theme) => *theme,
        State::Unopened | State::Opening { .. } => None,
    };
    *state = State::Closed(theme);
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use super::super::dbus::{DBUS_TYPE_UINT32, DBUS_TYPE_VARIANT};

    #[test]
    fn color_scheme_values_map_to_themes() {
        assert_eq!(theme_from_scheme(1), Some(Theme::Dark));
        assert_eq!(theme_from_scheme(2), Some(Theme::Light));
        // No preference keeps the app's dark default (the portal-gtk
        // default on non-GNOME desktops, and GNOME's "Default" appearance).
        assert_eq!(theme_from_scheme(0), None);
        assert_eq!(theme_from_scheme(3), None);
    }

    fn lib() -> Option<DBusLib> {
        let lib = DBusLib::load();
        if lib.is_none() {
            eprintln!("libdbus-1 not installed; skipping");
        }
        lib
    }

    /// Append a `u32` wrapped in `depth` variants.
    unsafe fn append_scheme(lib: &DBusLib, iter: &mut DBusMessageIter, depth: usize, value: u32) {
        unsafe {
            if depth == 0 {
                (lib.dbus_message_iter_append_basic)(iter, DBUS_TYPE_UINT32, (&value as *const u32).cast());
                return;
            }
            let sig = if depth == 1 { c"u" } else { c"v" };
            let mut sub = DBusMessageIter::new();
            (lib.dbus_message_iter_open_container)(iter, DBUS_TYPE_VARIANT, sig.as_ptr(), &mut sub);
            append_scheme(lib, &mut sub, depth - 1, value);
            (lib.dbus_message_iter_close_container)(iter, &mut sub);
        }
    }

    unsafe fn append_str(lib: &DBusLib, iter: &mut DBusMessageIter, s: &CStr) {
        let ptr = s.as_ptr();
        unsafe { (lib.dbus_message_iter_append_basic)(iter, DBUS_TYPE_STRING, (&ptr as *const *const c_char).cast()) };
    }

    unsafe fn setting_changed(lib: &DBusLib, namespace: &CStr, key: &CStr, value: u32) -> *mut Msg {
        unsafe {
            let msg = (lib.dbus_message_new_signal)(PORTAL_PATH.as_ptr(), SETTINGS_IFACE.as_ptr(), SETTING_CHANGED.as_ptr());
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(msg, &mut iter);
            append_str(lib, &mut iter, namespace);
            append_str(lib, &mut iter, key);
            append_scheme(lib, &mut iter, 1, value);
            msg
        }
    }

    /// `ReadOne` replies `v(u)`, the older `Read` replies `v(v(u))`.
    #[test]
    fn replies_are_read_through_one_or_two_variants() {
        let Some(lib) = lib() else { return };
        unsafe {
            let call = (lib.dbus_message_new_method_call)(
                PORTAL_DEST.as_ptr(), PORTAL_PATH.as_ptr(), SETTINGS_IFACE.as_ptr(), c"Read".as_ptr(),
            );
            // A reply needs the serial the bus would have given the call.
            (lib.dbus_message_set_serial)(call, 1);
            for (depth, value) in [(1, 1), (2, 2)] {
                let reply = (lib.dbus_message_new_method_return)(call);
                let mut iter = DBusMessageIter::new();
                (lib.dbus_message_iter_init_append)(reply, &mut iter);
                append_scheme(&lib, &mut iter, depth, value);
                assert_eq!(lib.scheme_in_reply(reply), Some(value), "depth {depth}");
                (lib.dbus_message_unref)(reply);
            }
            let empty = (lib.dbus_message_new_method_return)(call);
            assert_eq!(lib.scheme_in_reply(empty), None);
            (lib.dbus_message_unref)(empty);
            (lib.dbus_message_unref)(call);
        }
    }

    /// Only `org.freedesktop.appearance` `color-scheme` changes the theme;
    /// the portal also signals accent colours, fonts and other namespaces.
    #[test]
    fn only_color_scheme_signals_are_read() {
        let Some(lib) = lib() else { return };
        unsafe {
            let scheme = setting_changed(&lib, APPEARANCE_NS, COLOR_SCHEME_KEY, 1);
            assert_eq!(lib.scheme_in_signal(scheme), Some(1));
            (lib.dbus_message_unref)(scheme);

            let accent = setting_changed(&lib, APPEARANCE_NS, c"contrast", 1);
            assert_eq!(lib.scheme_in_signal(accent), None);
            (lib.dbus_message_unref)(accent);

            let other = setting_changed(&lib, c"org.gnome.desktop.interface", COLOR_SCHEME_KEY, 1);
            assert_eq!(lib.scheme_in_signal(other), None);
            (lib.dbus_message_unref)(other);
        }
    }

    /// A method call with the serial the bus would have given it.
    unsafe fn read_call(lib: &DBusLib, serial: u32) -> *mut Msg {
        unsafe {
            let call = (lib.dbus_message_new_method_call)(
                PORTAL_DEST.as_ptr(), PORTAL_PATH.as_ptr(), SETTINGS_IFACE.as_ptr(), c"ReadOne".as_ptr(),
            );
            (lib.dbus_message_set_serial)(call, serial);
            call
        }
    }

    /// Only the reply to the pending read answers it; an error reply (no
    /// `ReadOne` on an old portal) or a malformed value fails the read, so
    /// the next method is tried.
    #[test]
    fn replies_answer_only_the_pending_read() {
        let Some(lib) = lib() else { return };
        unsafe {
            let call = read_call(&lib, 7);
            let reply = (lib.dbus_message_new_method_return)(call);
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(reply, &mut iter);
            append_scheme(&lib, &mut iter, 1, 2);
            assert_eq!(lib.classify(reply, Some(7)), Incoming::Answer(2));
            assert_eq!(lib.classify(reply, Some(8)), Incoming::Other, "a reply to another call");
            assert_eq!(lib.classify(reply, None), Incoming::Other);
            (lib.dbus_message_unref)(reply);

            let error = (lib.dbus_message_new_error)(call, c"org.freedesktop.DBus.Error.UnknownMethod".as_ptr(), c"no".as_ptr());
            assert_eq!(lib.classify(error, Some(7)), Incoming::ReadFailed);
            (lib.dbus_message_unref)(error);

            let wrong = (lib.dbus_message_new_method_return)(call);
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(wrong, &mut iter);
            append_str(&lib, &mut iter, c"dark");
            assert_eq!(lib.classify(wrong, Some(7)), Incoming::ReadFailed);
            (lib.dbus_message_unref)(wrong);
            (lib.dbus_message_unref)(call);

            let signal = setting_changed(&lib, APPEARANCE_NS, COLOR_SCHEME_KEY, 1);
            assert_eq!(lib.classify(signal, Some(7)), Incoming::Changed(1));
            (lib.dbus_message_unref)(signal);
        }
    }

    /// Only the portal's own unique name is believed, and only once known.
    #[test]
    fn setting_changes_count_only_from_the_portals_unique_name() {
        assert!(from_portal(Some(c":1.7"), Some(c":1.7")));
        assert!(!from_portal(Some(c":1.7"), Some(c":1.9")), "another client");
        assert!(!from_portal(Some(c":1.7"), None), "no sender");
        assert!(!from_portal(None, Some(c":1.7")), "owner not known yet");
        assert!(!from_portal(None, None));
    }

    /// Regression: any client on the session bus could send `SettingChanged`
    /// straight to us (unicast signals skip match rules) and flip every
    /// window's theme. Only the owner of the portal's name, as the bus
    /// driver tells it, is now believed; a forged read reply cannot claim
    /// the name either.
    #[test]
    fn a_forged_setting_change_changes_nothing() {
        use Outcome::*;
        let mut tracker = Tracker::default();
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.66")), Ignored, "before the owner is known");
        assert_eq!(tracker.apply(Incoming::Answer(2), Some(c":1.66")), Ignored, "a forged read reply");
        assert_eq!(tracker.owner, None, "a reply's sender never becomes the owner");
        assert_eq!(tracker.apply(Incoming::OwnerReply(Some(c":1.66".to_owned())), Some(c":1.66")), Ignored, "a forged owner reply");
        assert_eq!(tracker.owner, None);

        assert_eq!(tracker.apply(Incoming::OwnerReply(Some(c":1.7".to_owned())), Some(BUS_DRIVER)), Kept);
        assert_eq!(tracker.apply(Incoming::Answer(1), Some(c":1.66")), Ignored, "a forged read reply");
        assert_eq!(tracker.apply(Incoming::Answer(1), Some(c":1.7")), Changed(Theme::Dark));
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.66")), Ignored, "a forged sender");
        assert_eq!(tracker.theme, Some(Theme::Dark));
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.7")), Changed(Theme::Light), "the portal");
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.7")), Kept, "no change");

        // A forged NameOwnerChanged cannot hand the portal's name over.
        assert_eq!(tracker.apply(Incoming::OwnerChanged(Some(c":1.66".to_owned())), Some(c":1.66")), Ignored);
        assert_eq!(tracker.apply(Incoming::Changed(1), Some(c":1.66")), Ignored);
        assert_eq!(tracker.theme, Some(Theme::Light));

        // A restarted portal, announced by the bus driver, is believed and read.
        assert_eq!(tracker.apply(Incoming::OwnerChanged(Some(c":1.80".to_owned())), Some(BUS_DRIVER)), Reread);
        assert_eq!(tracker.apply(Incoming::Changed(1), Some(c":1.7")), Ignored, "the old portal is gone");
        assert_eq!(tracker.apply(Incoming::Changed(1), Some(c":1.80")), Changed(Theme::Dark));
        // The portal went away: nobody is believed until one takes the name.
        assert_eq!(tracker.apply(Incoming::OwnerChanged(None), Some(BUS_DRIVER)), Kept);
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.80")), Ignored);
    }

    /// A portal that answers the reads with an error (its backend not ready
    /// yet at login) is still the owner the bus driver named, so its later
    /// `SettingChanged` signals are believed.
    #[test]
    fn a_portal_whose_reads_failed_still_reports_changes() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.apply(Incoming::OwnerReply(Some(c":1.7".to_owned())), Some(BUS_DRIVER)), Outcome::Kept);
        // The reads' errors leave the tracker alone (`drain` moves to the next method).
        assert_eq!(tracker.apply(Incoming::ReadFailed, Some(c":1.7")), Outcome::Ignored);
        assert_eq!(tracker.apply(Incoming::Changed(2), Some(c":1.7")), Outcome::Changed(Theme::Light));
    }

    /// The bus driver's reply to our `GetNameOwner` names the portal's
    /// owner; its error reply (no owner) names none; replies to other calls
    /// are not taken for it.
    #[test]
    fn the_owner_query_reply_is_read() {
        let Some(lib) = lib() else { return };
        unsafe {
            let call = read_call(&lib, 5);
            let reply = (lib.dbus_message_new_method_return)(call);
            let mut iter = DBusMessageIter::new();
            (lib.dbus_message_iter_init_append)(reply, &mut iter);
            append_str(&lib, &mut iter, c":1.80");
            assert_eq!(lib.portal_owner_reply(reply, Some(5)), Some(Some(c":1.80".to_owned())));
            assert_eq!(lib.portal_owner_reply(reply, Some(6)), None, "a reply to another call");
            assert_eq!(lib.portal_owner_reply(reply, None), None);
            (lib.dbus_message_unref)(reply);

            let error = (lib.dbus_message_new_error)(call, c"org.freedesktop.DBus.Error.NameHasNoOwner".as_ptr(), c"no".as_ptr());
            assert_eq!(lib.portal_owner_reply(error, Some(5)), Some(None));
            (lib.dbus_message_unref)(error);

            let signal = setting_changed(&lib, APPEARANCE_NS, COLOR_SCHEME_KEY, 1);
            assert_eq!(lib.portal_owner_reply(signal, Some(5)), None);
            (lib.dbus_message_unref)(signal);
            (lib.dbus_message_unref)(call);
        }
    }

    /// `NameOwnerChanged` for the portal's name is read as its new owner
    /// (none when released); other names are not.
    #[test]
    fn owner_changes_of_the_portals_name_are_read() {
        let Some(lib) = lib() else { return };
        unsafe fn owner_changed(lib: &DBusLib, name: &CStr, old: &CStr, new: &CStr) -> *mut Msg {
            unsafe {
                let msg = (lib.dbus_message_new_signal)(c"/org/freedesktop/DBus".as_ptr(), BUS_DRIVER.as_ptr(), NAME_OWNER_CHANGED.as_ptr());
                let mut iter = DBusMessageIter::new();
                (lib.dbus_message_iter_init_append)(msg, &mut iter);
                for arg in [name, old, new] {
                    append_str(lib, &mut iter, arg);
                }
                msg
            }
        }
        unsafe {
            let taken = owner_changed(&lib, PORTAL_DEST, c"", c":1.80");
            assert_eq!(lib.classify(taken, None), Incoming::OwnerChanged(Some(c":1.80".to_owned())));
            (lib.dbus_message_unref)(taken);

            let released = owner_changed(&lib, PORTAL_DEST, c":1.80", c"");
            assert_eq!(lib.classify(released, None), Incoming::OwnerChanged(None));
            (lib.dbus_message_unref)(released);

            let other = owner_changed(&lib, c"org.example.Other", c"", c":1.81");
            assert_eq!(lib.classify(other, None), Incoming::Other);
            (lib.dbus_message_unref)(other);
        }
    }

    /// Tests that swap the process-wide `PORTAL` state run one at a time.
    pub(in crate::platform::linux::native) static STATE_TESTS: Mutex<()> = Mutex::new(());

    /// A bus that went away keeps the theme it last reported instead of
    /// flipping the windows back to dark.
    #[test]
    fn closing_keeps_the_last_theme() {
        let _serial = STATE_TESTS.lock();
        let saved = std::mem::replace(&mut *PORTAL.lock(), State::Closed(Some(Theme::Light)));
        close();
        assert_eq!(system_theme(), Some(Theme::Light));
        assert_eq!(dispatch(), Err(Disconnected));
        *PORTAL.lock() = saved;
    }

    /// Bound for every test-side wait on the opener thread.
    const OPENER_DEADLINE: Duration = Duration::from_secs(10);

    /// Starts an opener thread (the opener, or its inner open) whose handle
    /// `join_openers` takes, so a test can wait for it without sleeping.
    fn spawn_joinable(job: Job, handles: &Mutex<Vec<std::thread::JoinHandle<()>>>) -> io::Result<()> {
        handles.lock().push(std::thread::Builder::new().spawn(job)?);
        Ok(())
    }

    /// Joins every opener thread, including the inner open each one starts.
    fn join_openers(handles: &Mutex<Vec<std::thread::JoinHandle<()>>>) {
        // Popped outside the join: the opener pushes its inner thread meanwhile.
        loop {
            let next = handles.lock().pop();
            let Some(handle) = next else { break };
            handle.join().expect("opener thread");
        }
    }

    /// Runs `f` on its own thread and returns its result, or `None` when it
    /// has not returned within `OPENER_DEADLINE`.
    fn within<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            // The receiver is gone only when the test already failed.
            let _ = done.send(f());
        });
        result.recv_timeout(OPENER_DEADLINE).ok()
    }

    /// A portal connection without D-Bus: `answer` is the first read's
    /// answer, already on its socket.
    struct Fake {
        fd: RawFd,
        theme: Option<Theme>,
        answer: Option<Option<Theme>>,
        dropped: &'static std::sync::atomic::AtomicUsize,
    }

    impl Fake {
        fn answering(answer: Option<Theme>, dropped: &'static std::sync::atomic::AtomicUsize) -> Self {
            Self { fd: 42, theme: None, answer: Some(answer), dropped }
        }

        /// Take the answer, as `drain` does: the new theme when it changed.
        fn take_answer(&mut self) -> Option<Theme> {
            let theme = self.answer.take()?;
            (theme != self.theme).then(|| {
                self.theme = theme;
                theme.unwrap_or(Theme::Dark)
            })
        }
    }

    impl Connection for Fake {
        fn fd(&self) -> RawFd {
            self.fd
        }

        fn theme(&self) -> Option<Theme> {
            self.theme
        }

        fn first_answer(&mut self) -> Option<Theme> {
            self.take_answer()
        }

        fn dispatch(&mut self) -> Result<Option<Theme>, Disconnected> {
            Ok(self.take_answer())
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Blocks like a bus that does not answer `Hello`, until the test lets
    /// go of `release`.
    fn hang(release: &Mutex<Option<mpsc::Receiver<()>>>) {
        let released = release.lock().take().expect("opened once");
        let _ = released.recv_timeout(OPENER_DEADLINE);
    }

    /// Regression: the event loop opened the portal's session bus itself,
    /// under `PORTAL`, before the first window, so a bus that did not
    /// answer `Hello` held up startup (no window) for up to libdbus's 25 s.
    /// Startup now waits for the opener thread only `startup_wait`, the
    /// first window gets the dark default without blocking, and no socket
    /// is watched while the bus is still opening.
    #[test]
    fn a_hung_bus_never_holds_up_startup() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        let (release, released) = mpsc::channel();
        *RELEASE.lock() = Some(released);
        let hooks = Hooks {
            open: || {
                hang(&RELEASE);
                None
            },
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| panic!("no bus to watch"),
            emit: |theme| panic!("nothing to report: {theme:?}"),
            startup_wait: Duration::from_millis(20),
            deadline: OPENER_DEADLINE,
        };

        let started = within(move || start_in(&SLOT, hooks));
        let theme = started.is_some().then(|| within(move || system_theme_in(&SLOT, hooks))).flatten();
        // Let the opener go before asserting, so a failure leaks no thread.
        let _ = release.send(());
        assert!(started.is_some(), "startup blocked while the bus opened");
        assert_eq!(theme.expect("the first window blocked while the bus opened"), None, "dark default");
        join_openers(&OPENERS);
        assert!(matches!(*SLOT.lock(), State::Closed(None)), "no bus: closed");
        assert_eq!(watch_fd_in(&SLOT), None);
        assert_eq!(dispatch_in(&SLOT, hooks), Err(Disconnected));
        assert_eq!(system_theme_in(&SLOT, hooks), None);
        assert!(OPENERS.lock().is_empty(), "a failed portal is not opened again");
    }

    /// An open that never returns gives up by itself at the deadline: the
    /// portal closes for good (no retry), and the bus that opens after all
    /// is closed unused.
    #[test]
    fn a_hung_open_falls_back_by_itself_at_the_deadline() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (release, released) = mpsc::channel();
        *RELEASE.lock() = Some(released);
        let hooks = Hooks {
            open: || {
                hang(&RELEASE);
                Some(Fake::answering(Some(Theme::Light), &DROPPED))
            },
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| panic!("a bus past the deadline is not watched"),
            emit: |theme| panic!("nothing to report: {theme:?}"),
            // Startup waits for the opener's verdict, which the deadline gives.
            startup_wait: OPENER_DEADLINE,
            deadline: Duration::ZERO,
        };

        let started = within(move || start_in(&SLOT, hooks));
        let state_closed = matches!(*SLOT.lock(), State::Closed(None));
        let _ = release.send(());
        assert!(started.is_some(), "startup blocked while the bus opened");
        assert!(state_closed, "the opener gave up at the deadline, before the open returned");
        join_openers(&OPENERS);
        assert_eq!(DROPPED.load(std::sync::atomic::Ordering::SeqCst), 1, "the late bus is closed");
        assert_eq!(system_theme_in(&SLOT, hooks), None);
        assert_eq!(watch_fd_in(&SLOT), None);
        assert!(OPENERS.lock().is_empty(), "not opened again");
    }

    /// A portal that opens after startup stopped waiting is watched by the
    /// opener, and its first answer reaches the app as a theme change when
    /// the event loop reads it: the first window opened in the dark
    /// default, so no later `SettingChanged` is needed to switch it.
    #[test]
    fn a_late_portal_is_watched_and_reports_its_first_theme() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static WATCHED: Mutex<Vec<RawFd>> = Mutex::new(Vec::new());
        static EMITTED: Mutex<Vec<Theme>> = Mutex::new(Vec::new());
        let (release, released) = mpsc::channel();
        *RELEASE.lock() = Some(released);
        let hooks = Hooks {
            open: || {
                hang(&RELEASE);
                Some(Fake::answering(Some(Theme::Light), &DROPPED))
            },
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |fd| {
                WATCHED.lock().push(fd);
                true
            },
            emit: |theme| EMITTED.lock().push(theme),
            startup_wait: Duration::ZERO,
            deadline: OPENER_DEADLINE,
        };

        let first_window = within(move || {
            start_in(&SLOT, hooks);
            system_theme_in(&SLOT, hooks)
        });
        let _ = release.send(());
        let first_window = first_window.expect("startup blocked while the bus opened");
        assert_eq!(first_window, None, "dark default");
        join_openers(&OPENERS);
        assert_eq!(*WATCHED.lock(), [42], "the opener watches the late socket");
        assert_eq!(watch_fd_in(&SLOT), Some(42));
        assert!(EMITTED.lock().is_empty(), "nothing read yet");
        assert_eq!(dispatch_in(&SLOT, hooks), Ok(()));
        assert_eq!(*EMITTED.lock(), [Theme::Light], "the first answer switches the windows");
        assert_ne!(Some(Theme::Light), first_window, "it differs from the theme the first window opened in");
        assert_eq!(system_theme_in(&SLOT, hooks), Some(Theme::Light), "later windows open light");
        assert_eq!(*EMITTED.lock(), [Theme::Light], "reported once");
        close_in(&SLOT);
        assert_eq!(DROPPED.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A window that asks a late portal before the event loop read its
    /// first answer takes the answer itself; it is still reported, so the
    /// windows that opened in the dark default switch too.
    #[test]
    fn a_late_portals_first_answer_taken_by_a_window_is_still_reported() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static EMITTED: Mutex<Vec<Theme>> = Mutex::new(Vec::new());
        let (release, released) = mpsc::channel();
        *RELEASE.lock() = Some(released);
        let hooks = Hooks {
            open: || {
                hang(&RELEASE);
                Some(Fake::answering(Some(Theme::Light), &DROPPED))
            },
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| true,
            emit: |theme| EMITTED.lock().push(theme),
            startup_wait: Duration::ZERO,
            deadline: OPENER_DEADLINE,
        };

        let first_window = within(move || {
            start_in(&SLOT, hooks);
            system_theme_in(&SLOT, hooks)
        });
        let _ = release.send(());
        let first_window = first_window.expect("startup blocked while the bus opened");
        assert_eq!(first_window, None, "window 1 opens in the dark default");
        join_openers(&OPENERS);
        // Window 2 takes the answer before the event loop reads it.
        assert_eq!(system_theme_in(&SLOT, hooks), Some(Theme::Light));
        // Window 1 is switched by the event (`switch_system_appearance`
        // compares per window, so window 2 having set the scheme does not
        // hide it).
        assert_eq!(*EMITTED.lock(), [Theme::Light], "window 1 is told");
        assert_ne!(Some(Theme::Light), first_window);
        assert_eq!(dispatch_in(&SLOT, hooks), Ok(()));
        assert_eq!(*EMITTED.lock(), [Theme::Light], "reported once");
        close_in(&SLOT);
    }

    /// A bus that opens within the startup wait behaves as before: the
    /// first window gets the portal's theme synchronously, and no event is
    /// sent for the theme it opened in.
    #[test]
    fn a_fast_open_keeps_the_synchronous_first_theme() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        static EMITTED: Mutex<Vec<Theme>> = Mutex::new(Vec::new());
        let hooks = Hooks {
            open: || Some(Fake::answering(Some(Theme::Light), &DROPPED)),
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| true,
            emit: |theme| EMITTED.lock().push(theme),
            // Returns as soon as the opener is done.
            startup_wait: OPENER_DEADLINE,
            deadline: OPENER_DEADLINE,
        };

        let first_window = within(move || {
            start_in(&SLOT, hooks);
            system_theme_in(&SLOT, hooks)
        });
        join_openers(&OPENERS);
        assert_eq!(first_window.expect("startup returned"), Some(Theme::Light));
        assert!(matches!(*SLOT.lock(), State::Open { announce: false, .. }));
        assert_eq!(dispatch_in(&SLOT, hooks), Ok(()));
        assert!(EMITTED.lock().is_empty(), "the window opened in the theme already: {:?}", EMITTED.lock());
        close_in(&SLOT);
    }

    /// A socket the event loop cannot watch (no loop, or epoll refuses it)
    /// closes the portal, so its signals do not pile up unread; so does an
    /// opener thread that cannot start.
    #[test]
    fn an_unwatched_portal_or_no_opener_thread_means_no_portal() {
        static SLOT: Mutex<State<Fake>> = Mutex::new(State::Unopened);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let hooks = Hooks {
            open: || Some(Fake::answering(Some(Theme::Light), &DROPPED)),
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| false,
            emit: |theme| panic!("nothing to report: {theme:?}"),
            startup_wait: OPENER_DEADLINE,
            deadline: OPENER_DEADLINE,
        };
        start_in(&SLOT, hooks);
        join_openers(&OPENERS);
        assert!(matches!(*SLOT.lock(), State::Closed(None)));
        assert_eq!(DROPPED.load(std::sync::atomic::Ordering::SeqCst), 1, "the unwatched bus is closed");

        *SLOT.lock() = State::Unopened;
        let no_thread = Hooks { spawn: |_| Err(io::Error::from(io::ErrorKind::WouldBlock)), ..hooks };
        assert_eq!(system_theme_in(&SLOT, no_thread), None);
        assert!(matches!(*SLOT.lock(), State::Closed(None)));
    }

    /// A window that asks after the first wait ran out still gets the
    /// answer already on the socket, instead of opening in the dark default
    /// and flipping when the event loop reads it (on the real session bus).
    #[test]
    fn a_late_first_read_takes_the_answer_already_sent() {
        static SLOT: Mutex<State<Portal>> = Mutex::new(State::Unopened);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        let hooks = Hooks {
            open: Portal::open,
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |_| true,
            emit: |_| {},
            startup_wait: OPENER_DEADLINE,
            deadline: OPENER_DEADLINE,
        };
        let answered = system_theme_in(&SLOT, hooks);
        join_openers(&OPENERS);
        *SLOT.lock() = State::Unopened;
        start_in(&SLOT, hooks);
        join_openers(&OPENERS);
        if watch_fd_in(&SLOT).is_none() {
            eprintln!("no settings portal bus; skipping");
            return;
        }
        std::thread::sleep(FIRST_READ_WAIT * 3);
        assert_eq!(system_theme_in(&SLOT, hooks), answered);
        close_in(&SLOT);
    }

    /// A bus with no service directories, so nothing (no desktop's
    /// xdg-desktop-portal) can be activated on it.
    const PRIVATE_BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=DIR</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

    /// A private `dbus-daemon` (no portal service on it).
    struct PrivateBus {
        daemon: std::process::Child,
        address: std::ffi::CString,
        /// Removed once `drop` has stopped the daemon.
        _dir: BusDir,
    }

    /// The directory of one [`PrivateBus`], removed however `start` ends.
    struct BusDir(std::path::PathBuf);

    impl BusDir {
        /// A directory of its own for each start: tests of one process
        /// share its id and run at the same time.
        fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir()
                .join(format!("litty-portal-bus-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for BusDir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("{} left behind: {error}", self.0.display());
            }
        }
    }

    impl PrivateBus {
        fn start() -> Option<Self> {
            use std::io::BufRead;
            let dir = BusDir::new();
            let config = dir.0.join("bus.conf");
            std::fs::write(&config, PRIVATE_BUS_CONFIG.replace("DIR", &dir.0.display().to_string())).unwrap();
            let spawned = std::process::Command::new("dbus-daemon")
                .args(["--nofork", "--print-address=1"])
                .arg(format!("--config-file={}", config.display()))
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let daemon = match spawned {
                Ok(daemon) => daemon,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    eprintln!("dbus-daemon not installed; skipping");
                    return None;
                }
                Err(error) => panic!("dbus-daemon did not start: {error}"),
            };
            // Owned from here on, so that a panic below stops the daemon.
            let mut bus = Self { daemon, address: Default::default(), _dir: dir };
            let mut line = String::new();
            let stdout = bus.daemon.stdout.take().unwrap();
            std::io::BufReader::new(stdout).read_line(&mut line).unwrap();
            bus.address = std::ffi::CString::new(line.trim()).unwrap();
            Some(bus)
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
        }
    }

    /// On a real bus, the opener thread opens the portal, watches its
    /// socket and hands it over; a bus without a portal states no
    /// preference, so nothing is reported and windows keep the default.
    #[test]
    fn a_real_bus_opens_on_the_opener_thread_and_is_watched() {
        static SLOT: Mutex<State<Portal>> = Mutex::new(State::Unopened);
        static OPENERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
        static ADDRESS: Mutex<Option<std::ffi::CString>> = Mutex::new(None);
        static WATCHED: Mutex<Vec<RawFd>> = Mutex::new(Vec::new());
        if lib().is_none() {
            return;
        }
        let Some(daemon) = PrivateBus::start() else { return };
        *ADDRESS.lock() = Some(daemon.address.clone());
        let hooks = Hooks {
            open: || Portal::open_at(ADDRESS.lock().as_deref().expect("bus address")),
            spawn: |job| spawn_joinable(job, &OPENERS),
            watch: |fd| {
                WATCHED.lock().push(fd);
                true
            },
            emit: |theme| panic!("no portal, no preference: {theme:?}"),
            startup_wait: OPENER_DEADLINE,
            deadline: OPENER_DEADLINE,
        };
        start_in(&SLOT, hooks);
        join_openers(&OPENERS);
        let fd = watch_fd_in(&SLOT).expect("the private bus opened");
        assert!(fd >= 0);
        assert_eq!(*WATCHED.lock(), [fd], "the opener watched the portal's socket");
        assert_eq!(system_theme_in(&SLOT, hooks), None);
        assert_eq!(dispatch_in(&SLOT, hooks), Ok(()));
        close_in(&SLOT);
        drop(daemon);
    }

    /// Send a `color-scheme` `SettingChanged` on `conn`, to `destination`
    /// only when given (a unicast signal skips match rules).
    unsafe fn send_scheme(lib: &DBusLib, conn: *mut Conn, value: u32, destination: Option<&CStr>) {
        unsafe {
            let msg = setting_changed(lib, APPEARANCE_NS, COLOR_SCHEME_KEY, value);
            if let Some(destination) = destination {
                assert_ne!((lib.dbus_message_set_destination)(msg, destination.as_ptr()), 0);
            }
            assert_ne!((lib.dbus_connection_send)(conn, msg, std::ptr::null_mut()), 0);
            (lib.dbus_message_unref)(msg);
            (lib.dbus_connection_flush)(conn);
        }
    }

    /// On a real bus: a client that does not own the portal's name sends
    /// us a light `SettingChanged` directly; the portal (the name's owner,
    /// as the bus driver tells it, though it never answered the read) then
    /// signals dark. Only the portal's signal changes the theme.
    #[test]
    fn on_a_real_bus_only_the_portal_name_owner_changes_the_theme() {
        let Some(lib) = lib() else { return };
        let Some(daemon) = PrivateBus::start() else { return };
        let (owner, _) = dbus::open_session(&lib, &daemon.address).expect("owner connection");
        // Primary owner (1), without queueing (4).
        let owned = unsafe { (lib.dbus_bus_request_name)(owner, PORTAL_DEST.as_ptr(), 4, std::ptr::null_mut()) };
        assert_eq!(owned, 1, "the fake portal owns the name");
        let mut portal = Portal::open_at(&daemon.address).expect("portal connection");
        let (forger, _) = dbus::open_session(&lib, &daemon.address).expect("forger connection");
        unsafe {
            let us = CStr::from_ptr((lib.dbus_bus_get_unique_name)(portal.conn)).to_owned();
            send_scheme(&lib, forger, 2, Some(&us));
            // A round trip to the bus: it has then routed the forged signal
            // to us, ahead of the portal's below.
            (lib.dbus_bus_request_name)(forger, c"org.example.Forger".as_ptr(), 4, std::ptr::null_mut());
            send_scheme(&lib, owner, 1, None);
        }
        let deadline = std::time::Instant::now() + OPENER_DEADLINE;
        let mut changes = Vec::new();
        while portal.tracker.theme != Some(Theme::Dark) && std::time::Instant::now() < deadline {
            unsafe { (lib.dbus_connection_read_write)(portal.conn, 100) };
            changes.extend(portal.drain());
        }
        assert_eq!(changes, [Theme::Dark], "the forged light signal was believed, or the portal's was not");
        assert_eq!(portal.tracker.owner.as_deref().map(CStr::to_bytes), unsafe {
            Some(CStr::from_ptr((lib.dbus_bus_get_unique_name)(owner)).to_bytes())
        });
        unsafe {
            for conn in [owner, forger] {
                (lib.dbus_connection_close)(conn);
                (lib.dbus_connection_unref)(conn);
            }
        }
        drop(portal);
        drop(daemon);
    }

    /// The first window waits for the portal's answer only for what is
    /// left of `FIRST_READ_WAIT` since the loop opened the portal, so the
    /// wait overlaps startup instead of adding to it.
    #[test]
    fn the_first_read_wait_counts_from_opening_the_portal() {
        use std::time::Duration;
        assert_eq!(first_read_wait_left(Duration::ZERO), FIRST_READ_WAIT);
        assert_eq!(first_read_wait_left(Duration::from_millis(30)), FIRST_READ_WAIT - Duration::from_millis(30));
        assert_eq!(first_read_wait_left(FIRST_READ_WAIT), Duration::ZERO);
        assert_eq!(first_read_wait_left(Duration::from_secs(5)), Duration::ZERO);
    }
}

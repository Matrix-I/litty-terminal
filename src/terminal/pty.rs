//! POSIX pseudo-terminal: spawns the user's shell on the slave side and runs
//! the reader thread that parses output straight into the shared grid.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::terminal::escape_controls;
use crate::terminal::grid::Grid;

#[derive(Debug)]
pub(crate) enum WritePayload {
    Inline(u8, [u8; 15]),
    Heap(Vec<u8>),
}

impl WritePayload {
    #[inline]
    pub fn from_slice(data: &[u8]) -> Self {
        if data.len() <= 15 {
            let mut buf = [0u8; 15];
            buf[..data.len()].copy_from_slice(data);
            WritePayload::Inline(data.len() as u8, buf)
        } else {
            WritePayload::Heap(data.to_vec())
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            WritePayload::Inline(len, buf) => &buf[..*len as usize],
            WritePayload::Heap(v) => v.as_slice(),
        }
    }
}

/// Atomic nonblocking enqueue: the caller can report/retry the entire rejected
/// payload rather than silently losing a key or a tail of pasted input.
fn try_write(tx: &mpsc::SyncSender<WritePayload>, data: &[u8]) -> io::Result<()> {
    tx.try_send(WritePayload::from_slice(data)).map_err(|e| match e {
        mpsc::TrySendError::Full(_) => io::Error::new(io::ErrorKind::WouldBlock, "PTY input queue is full; input was not sent"),
        mpsc::TrySendError::Disconnected(_) => io::Error::new(io::ErrorKind::BrokenPipe, "PTY writer has stopped"),
    })
}

/// Reader-only backpressure. Keep the reply owned until it can enter the same
/// FIFO as input, polling the shutdown pipe so closing a stalled pane exits.
/// This never runs on the UI thread or while holding a grid guard.
fn queue_reply(tx: &mpsc::SyncSender<WritePayload>, mut data: WritePayload, shutdown: RawFd) -> io::Result<()> {
    loop {
        match tx.try_send(data) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY writer has stopped")),
            Err(mpsc::TrySendError::Full(pending)) => data = pending,
        }
        let mut fd = libc::pollfd { fd: shutdown, events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut fd, 1, 2) };
        if ready > 0 { return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY closed during reply backpressure")); }
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted { return Err(io::Error::last_os_error()); }
    }
}

/// Queue the bytes in `reply` and empty it for the next batch. The buffer keeps
/// its capacity, so the usual short replies (DSR, DA) are copied inline and the
/// PTY reader allocates nothing for them.
fn queue_reply_buffer(tx: &mpsc::SyncSender<WritePayload>, reply: &mut Vec<u8>, shutdown: RawFd) -> io::Result<()> {
    let payload = WritePayload::from_slice(reply);
    reply.clear();
    queue_reply(tx, payload, shutdown)
}

/// Dropping a `Pty` closes the master side and wakes both I/O threads through the
/// shutdown pipe; once their duplicated descriptors are closed the kernel hangs up
/// the terminal (SIGHUP to the shell and its foreground job) and the reader thread
/// reaps the child, so no zombie is left behind. Under `login` the child is login,
/// which exits on hangup and can orphan a shell that ignores SIGHUP; that shell is
/// killed through `LoginReap`.
pub struct Pty {
    master: OwnedFd,
    pub pid: libc::pid_t,
    /// Bytes for the shell, written by the writer thread so the UI never blocks.
    tx: mpsc::SyncSender<WritePayload>,
    /// Read end of the shutdown pipe, polled by the I/O threads.
    shutdown_rx: Arc<OwnedFd>,
    /// Write end of the shutdown pipe: closing it (on drop) signals shutdown.
    _shutdown_tx: OwnedFd,
    /// Set by a size change, taken by the reader: the program is about to
    /// clear and redraw the screen, so its output is gathered before a frame.
    resized: Arc<std::sync::atomic::AtomicBool>,
    /// A `litty -e` program: the pane exists to run it, so it counts as running.
    runs_command: bool,
    /// The shell runs under `login` (`LoginWrapper`): `pid` is login's, and
    /// the shell is its direct child.
    under_login: bool,
    /// Must stay the last field: fields drop in declaration order, so the master,
    /// the writer's channel and the shutdown pipe are released before it waits.
    reaper: ReapOnDrop,
}

/// Reaps the shell when the owning `Pty` is dropped, unless the reader thread was
/// spawned (which takes over reaping the child). Waiting from `Pty::drop` itself would
/// block while the master is still open: macOS then keeps the exiting shell stuck
/// draining unread tty output, so the wait never returns.
struct ReapOnDrop {
    pid: libc::pid_t,
    reader_spawned: std::sync::atomic::AtomicBool,
    reader_failed: std::sync::atomic::AtomicBool,
    /// Set when the shell runs under `login`, which can orphan it on hangup.
    login: Option<LoginReap>,
    #[cfg(test)]
    failure_reaped: Mutex<Option<mpsc::Sender<std::thread::ThreadId>>>,
}

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        if !self.reader_spawned.load(std::sync::atomic::Ordering::SeqCst) {
            if self.reader_failed.load(std::sync::atomic::Ordering::SeqCst) {
                kill_if_alive(&self.login_shells());
                reap_failed_reader(FailedReap {
                    pid: self.pid,
                    #[cfg(test)]
                    done: self.failure_reaped.get_mut().take(),
                });
            } else {
                let identity = self.login.as_ref().and_then(|login| login.identity);
                reap_login(self.pid, identity, self.login_shells());
            }
        }
    }
}

impl ReapOnDrop {
    fn login_shells(&self) -> Vec<ProcessIdentity> {
        self.login.as_ref().map(|login| std::mem::take(&mut *login.shells.lock())).unwrap_or_default()
    }
}

/// Size of the reader's buffer: the most one `read` hands to the parser.
pub(crate) const READ_BUF_SIZE: usize = 64 * 1024;

/// Most of a read parsed under one grid lock, so the UI can get in between.
const FEED_CHUNK_SIZE: usize = 8 * 1024;

#[cfg(test)]
thread_local! {
    /// Bytes this thread has put through [`feed_read`], so tests can tell
    /// that the benchmarks go the same way as the reader.
    pub(crate) static FED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Everything the reader thread does to the grid with one `read`; the CLI
/// benchmarks call it too, so their limits cover this path. Replies are
/// appended to `reply`; returns whether a synchronized-output frame is open.
pub(crate) fn feed_read(grid: &Mutex<Grid>, parser: &mut vte::Parser, read: &[u8], reply: &mut Vec<u8>) -> bool {
    #[cfg(test)]
    FED_BYTES.with(|fed| fed.set(fed.get() + read.len()));
    let mut sync_active = false;
    for chunk in read.chunks(FEED_CHUNK_SIZE) {
        sync_active = feed_output(grid, parser, chunk, reply, |job| job.decode());
    }
    sync_active
}

/// Stop at every image boundary. Decode/file I/O runs on this reader thread
/// with no grid guard; following bytes cannot overtake the result. Keeping the
/// job local also bounds outstanding work to one operation per pane.
fn feed_output(
    grid: &Mutex<Grid>, parser: &mut vte::Parser, bytes: &[u8], reply: &mut Vec<u8>,
    mut decode: impl FnMut(crate::terminal::grid::ImageJob) -> crate::terminal::grid::ImageCompletion,
) -> bool {
    let mut offset = 0;
    loop {
        let mut g = grid.lock();
        g.defer_images = true;
        while offset < bytes.len() && g.image_job.is_none() {
            offset += g.feed_bytes(parser, &bytes[offset..]);
        }
        g.defer_images = false;
        if let Some(job) = g.image_job.take() {
            let epoch = g.image_epoch;
            drop(g);
            let result = decode(job);
            let mut g = grid.lock();
            // A UI clear/reset during decoding cancels the old image.
            if g.image_epoch == epoch { g.complete_image(result); }
            drop(g);
        } else {
            reply.append(&mut g.response);
            return g.modes.sync_output;
        }
    }
}

fn winsize(cols: u16, rows: u16, cell_w: u32, cell_h: u32) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: (cols as u32 * cell_w).min(u16::MAX as u32) as u16,
        ws_ypixel: (rows as u32 * cell_h).min(u16::MAX as u32) as u16,
    }
}

fn cstr(s: impl Into<Vec<u8>>) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("?").unwrap())
}

/// Shell integration for `shell_name`, unless disabled (`None`).
fn shell_integration_for(
    shell_name: &str,
    setup: Option<&crate::terminal::shell_integration::ShellSetup>,
) -> Option<crate::terminal::shell_integration::Injection> {
    let (kind, _, _, token) = setup?;
    crate::terminal::shell_integration::prepare(shell_name, *kind, token, |k| std::env::var(k).ok())
}

/// Keep setup/PTY descriptors out of the dup2 destinations even when 0 to 2
/// are free at the time of the spawn.
fn above_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() >= 3 {
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 { return Err(io::Error::last_os_error()); }
        return Ok(fd);
    }
    // SAFETY: duplicates our live descriptor above stdio, with close-on-exec.
    let high = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if high < 0 { return Err(io::Error::last_os_error()); }
    Ok(unsafe { OwnedFd::from_raw_fd(high) })
}

/// Owned before fork; only raw descriptors are used in the child. The
/// close-on-exec pipe reports a failed setup step or exec back to the parent;
/// `directory` is the strict working directory, `None` keeps the lenient one.
struct StrictSetup { directory: Option<OwnedFd>, read: OwnedFd, write: OwnedFd }
impl StrictSetup {
    /// Exec-status reporting only, without the strict directory checks.
    fn exec_status() -> io::Result<Self> {
        let (read, write) = cloexec_pipe()?;
        Ok(Self { directory: None, read, write })
    }

    fn open(cwd: &str) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        // A cwd needs search permission, not permission to enumerate entries.
        // Darwin O_SEARCH is in sys/fcntl.h but not exposed by libc 0.2.
        #[cfg(target_os = "macos")]
        const SEARCH: libc::c_int = 0x40000000 | libc::O_DIRECTORY;
        #[cfg(target_os = "linux")]
        const SEARCH: libc::c_int = libc::O_PATH;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        const SEARCH: libc::c_int = libc::O_RDONLY;
        let open = |access| std::fs::OpenOptions::new().read(true)
            .custom_flags(access | libc::O_DIRECTORY | libc::O_CLOEXEC).open(cwd);
        #[cfg(target_os = "macos")]
        let directory = match open(SEARCH) {
            // Older macOS kernels lack O_SEARCH; retain ordinary-directory support.
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) => open(libc::O_RDONLY)?,
            result => result?,
        };
        #[cfg(not(target_os = "macos"))]
        let directory = open(SEARCH)?;
        let directory = above_stdio(directory.into())?;
        let (read, write) = cloexec_pipe()?;
        Ok(Self { directory: Some(directory), read, write })
    }
}

/// macOS redrives an open of `/dev/ptmx` that loses a race with other openers,
/// and after ten tries of its own returns this kernel code to the caller.
const EREDRIVEOPEN: i32 = -6;

/// Waits between the attempts after that code. This may run on the UI thread,
/// so their sum stays small. A failed attempt itself takes about 0.4 s in the
/// kernel, so a failure that lasts stalls the window for about 1.6 s.
const REDRIVE_WAITS_MS: [u64; 3] = [1, 4, 10];

/// `openpty`, with both descriptors close-on-exec from the moment they exist:
/// a process started meanwhile on another thread must not inherit the terminal
/// of a pane it has nothing to do with. Both are above stdio, so that `dup2` in
/// the child makes real copies, which survive its exec.
fn open_pty(ws: &libc::winsize) -> io::Result<(OwnedFd, OwnedFd)> {
    retry_redriven(|| open_pty_once(ws), std::thread::sleep)
}

/// Tries `open` again only while it loses that race: any other error, such as
/// no descriptor or terminal left, is returned at once.
fn retry_redriven<T>(mut open: impl FnMut() -> io::Result<T>, mut sleep: impl FnMut(std::time::Duration)) -> io::Result<T> {
    for wait in REDRIVE_WAITS_MS {
        match open() {
            Err(error) if error.raw_os_error() == Some(EREDRIVEOPEN) => sleep(std::time::Duration::from_millis(wait)),
            result => return result,
        }
    }
    open()
}

/// One attempt; whatever it opened is closed again when it fails.
fn open_pty_once(ws: &libc::winsize) -> io::Result<(OwnedFd, OwnedFd)> {
    const FLAGS: libc::c_int = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    // SAFETY: plain FFI; every fresh descriptor goes straight into an `OwnedFd`.
    unsafe {
        let master = libc::posix_openpt(FLAGS);
        if master < 0 { return Err(io::Error::last_os_error()); }
        let master = above_stdio(OwnedFd::from_raw_fd(master))?;
        if libc::grantpt(master.as_raw_fd()) != 0 || libc::unlockpt(master.as_raw_fd()) != 0 {
            return Err(io::Error::last_os_error());
        }
        // Like glibc's `openpty`: this also works where `/dev/pts` belongs to
        // another mount namespace. Kernels before 4.13 only have the name.
        #[cfg(target_os = "linux")]
        let slave = libc::ioctl(master.as_raw_fd(), libc::TIOCGPTPEER as _, FLAGS);
        #[cfg(not(target_os = "linux"))]
        let slave = -1;
        let slave = if slave >= 0 { slave } else { open_slave_by_name(master.as_raw_fd(), FLAGS)? };
        let slave = above_stdio(OwnedFd::from_raw_fd(slave))?;
        // As in `openpty`, a size that cannot be set does not fail the spawn.
        libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ as _, std::ptr::from_ref(ws));
        Ok((master, slave))
    }
}

/// Opens the slave of `master` through its path; the caller owns the result.
fn open_slave_by_name(master: RawFd, flags: libc::c_int) -> io::Result<RawFd> {
    // In `<stdlib.h>` since macOS 10.13.4; not exposed by libc 0.2.
    #[cfg(target_os = "macos")]
    unsafe extern "C" { fn ptsname_r(fd: libc::c_int, buf: *mut libc::c_char, len: libc::size_t) -> libc::c_int; }
    #[cfg(not(target_os = "macos"))]
    use libc::ptsname_r;
    // `TIOCPTYGNAME` on macOS writes up to 128 bytes.
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: `name` is writable for its length and NUL-terminated on success.
    let slave = unsafe {
        if ptsname_r(master, name.as_mut_ptr(), name.len()) != 0 { return Err(io::Error::last_os_error()); }
        libc::open(name.as_ptr(), flags)
    };
    if slave < 0 { Err(io::Error::last_os_error()) } else { Ok(slave) }
}

/// A close-on-exec pipe: a child reports its setup or exec errno through one,
/// another tells a pane's I/O threads to stop.
fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: pipe writes two fresh descriptors; OwnedFd closes them on all errors.
    // Linux sets close-on-exec atomically, so a concurrent spawn on another
    // thread cannot inherit the write end and hold back its EOF or hangup.
    // Darwin has no pipe2; above_stdio sets FD_CLOEXEC right after.
    #[cfg(target_os = "linux")]
    let opened = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let opened = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if opened != 0 { return Err(io::Error::last_os_error()); }
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let read = above_stdio(read)?;
    let write = above_stdio(write)?;
    Ok((read, write))
}

/// The parent bounds child setup to two seconds, including repeated EINTR.
fn write_setup_error(errno: i32, mut write: impl FnMut(&[u8]) -> Result<usize, i32>) {
    let bytes = errno.to_ne_bytes();
    let mut sent = 0;
    while sent < bytes.len() {
        match write(&bytes[sent..]) {
            Ok(n) if n > 0 && n <= bytes.len() - sent => sent += n,
            Err(libc::EINTR) => continue,
            _ => return,
        }
    }
}

/// Only TLS errno access, write and _exit after fork; no allocations/unwinding.
unsafe fn child_setup_failure(fd: RawFd) -> ! {
    #[cfg(target_os = "macos")]
    let errno = unsafe { *libc::__error() };
    #[cfg(target_os = "linux")]
    let errno = unsafe { *libc::__errno_location() };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let errno = libc::EIO;
    unsafe { child_setup_failure_code(fd, errno) }
}

/// The calling thread's errno; only TLS access, so safe after fork.
unsafe fn child_errno() -> i32 {
    #[cfg(target_os = "macos")]
    let errno = unsafe { *libc::__error() };
    #[cfg(target_os = "linux")]
    let errno = unsafe { *libc::__errno_location() };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let errno = libc::EIO;
    errno
}

/// Like `child_setup_failure_code`, but marks `errno` as an exec failure by
/// sending it negated (errno values are positive).
unsafe fn child_exec_failure(fd: RawFd, errno: i32) -> ! {
    unsafe { child_setup_failure_code(fd, -errno) }
}

unsafe fn child_setup_failure_code(fd: RawFd, errno: i32) -> ! {
    write_setup_error(errno, |bytes| {
        let wrote = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if wrote >= 0 { return Ok(wrote as usize); }
        #[cfg(target_os = "macos")]
        let error = unsafe { *libc::__error() };
        #[cfg(target_os = "linux")]
        let error = unsafe { *libc::__errno_location() };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let error = libc::EIO;
        Err(error)
    });
    unsafe { libc::_exit(127) }
}

/// What is known about a child's exec apart from its status pipe.
enum ExecWatch {
    /// It has exec'd or is gone, so the pipe already holds all it ever will.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Finished,
    /// This kqueue becomes readable when the child execs or exits.
    #[cfg(target_os = "macos")]
    Pending(OwnedFd),
    /// Nothing: only the pipe tells.
    Unknown,
}

/// Watch the exec of our unreaped child `pid`. Darwin cannot create a pipe
/// close-on-exec atomically, so a process spawned meanwhile on another thread
/// can inherit the write end of the status pipe and hold back its EOF.
#[cfg(target_os = "macos")]
fn watch_exec(pid: libc::pid_t) -> ExecWatch {
    // SAFETY: returns a fresh descriptor or -1.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 { return ExecWatch::Unknown; }
    // SAFETY: `kq` is a live descriptor owned by nobody else.
    let kq = unsafe { OwnedFd::from_raw_fd(kq) };
    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD,
        fflags: libc::NOTE_EXEC | libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one valid change, no event buffer, no timeout.
    if unsafe { libc::kevent(kq.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        // The child cannot have been reaped, so ESRCH means it already exited.
        return if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) { ExecWatch::Finished } else { ExecWatch::Unknown };
    }
    // An exec before the registration is not reported: look for it afterwards.
    if has_execed(pid) { ExecWatch::Finished } else { ExecWatch::Pending(kq) }
}

/// Linux opens the status pipe close-on-exec atomically; its EOF is enough.
#[cfg(not(target_os = "macos"))]
fn watch_exec(_pid: libc::pid_t) -> ExecWatch {
    ExecWatch::Unknown
}

/// Whether `pid` has exec'd since it was forked.
#[cfg(target_os = "macos")]
fn has_execed(pid: libc::pid_t) -> bool {
    /// `PROC_FLAG_EXEC` in `<sys/proc_info.h>`; not exposed by libc 0.2.
    const PROC_FLAG_EXEC: u32 = 0x4000;
    short_bsd_info(pid).is_some_and(|info| info.pbsi_flags & PROC_FLAG_EXEC != 0)
}

/// Wait until the child exec'd (`Ok`), reported an error through its status
/// pipe `fd`, or two seconds passed.
fn wait_exec(fd: RawFd, watch: &ExecWatch) -> io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut finished = matches!(watch, ExecWatch::Finished);
    // `poll` ignores a negative descriptor.
    let watch_fd = match watch {
        #[cfg(target_os = "macos")]
        ExecWatch::Pending(kq) => kq.as_raw_fd(),
        ExecWatch::Finished | ExecWatch::Unknown => -1,
    };
    let mut bytes = [0; 4];
    let mut filled = 0;
    let end = |filled: usize| if filled == 0 { Ok(()) } else { Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete shell setup error")) };
    loop {
        let timeout = if finished { 0 } else {
            deadline.checked_duration_since(std::time::Instant::now())
                .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "shell setup timed out"))?
                .as_millis().max(1).min(i32::MAX as u128) as i32
        };
        let mut poll = [
            libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: if finished { -1 } else { watch_fd }, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: both descriptors are owned by the caller throughout poll/read; buffers are writable.
        let rc = unsafe { libc::poll(poll.as_mut_ptr(), poll.len() as libc::nfds_t, timeout) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { continue; }
            return Err(error);
        }
        if rc == 0 {
            // Without a pending error, a finished child has exec'd.
            return if finished { end(filled) } else { Err(io::Error::new(io::ErrorKind::TimedOut, "shell setup timed out")) };
        }
        if poll[0].revents == 0 {
            // The child exec'd or exited; an error it wrote is read next.
            finished = true;
            continue;
        }
        let read = unsafe { libc::read(fd, bytes[filled..].as_mut_ptr().cast(), bytes.len() - filled) };
        if read == 0 { return end(filled); }
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { continue; }
            return Err(error);
        }
        filled += read as usize;
        if filled == bytes.len() {
            let code = i32::from_ne_bytes(bytes);
            if code >= 0 { return Err(io::Error::from_raw_os_error(code)); }
            let error = io::Error::from_raw_os_error(code.saturating_neg());
            return Err(io::Error::new(error.kind(), ExecFailed(error)));
        }
    }
}

/// The program itself could not be executed, as opposed to a failed setup step.
#[derive(Debug)]
struct ExecFailed(io::Error);
impl std::fmt::Display for ExecFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.fmt(f) }
}
impl std::error::Error for ExecFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { Some(&self.0) }
}

fn is_exec_failure(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<ExecFailed>())
}

/// A `litty -e` program could not be executed (`Pty::spawn_exec`).
#[derive(Debug)]
struct ProgramExecFailed(io::Error);
impl std::fmt::Display for ProgramExecFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.fmt(f) }
}
impl std::error::Error for ProgramExecFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { Some(&self.0) }
}

pub(crate) fn is_program_exec_failure(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<ProgramExecFailed>())
}

/// Whether a failed exec-status wait ends the spawn. A lenient spawn never
/// waited before the pipe existed, so a timeout keeps its shell (it may
/// still be exec'ing); only a reported exec failure triggers the fallback.
fn exec_wait_fails_spawn(error: &io::Error, strict: bool) -> bool {
    strict || is_exec_failure(error) || error.kind() != io::ErrorKind::TimedOut
}

pub(super) const DEFAULT_SHELL: &str = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" };

/// Shells an administrator sets to lock an account: they exit at once, so a
/// pane must never start one while another shell is usable.
pub(super) fn is_account_lock_shell(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some("nologin" | "false"))
}

/// The warning for a rejected `$SHELL` `bad` replaced by `shell`, with the
/// exec `error` if one was seen. A lock shell is named as such, since it is
/// rejected by design rather than because it failed. Every part is escaped:
/// `$SHELL` comes from the environment and must not drive the terminal.
fn rejected_shell_warning(bad: &str, shell: &str, error: Option<&str>) -> String {
    let (bad_shown, shell_shown) = (escape_controls(bad), escape_controls(shell));
    let reason = if is_account_lock_shell(bad) {
        "locks the account".to_string()
    } else {
        match error {
            Some(error) => format!("cannot be executed: {}", escape_controls(error)),
            None => "cannot be executed".to_string(),
        }
    };
    format!("litty: SHELL={bad_shown} {reason}; starting {shell_shown}")
}

struct ShellChoice { path: String, rejected: Option<String> }

/// The shell a new pane runs (ISSUE-017): `$SHELL` when it can be executed.
/// A set but unusable `$SHELL` falls back to the passwd login shell, the
/// platform default, then `/bin/sh`, and is returned in `rejected` to be
/// reported. An unset `$SHELL` keeps the old order: default, passwd, `/bin/sh`.
/// Account-lock shells (`nologin`, `false`) are never chosen.
fn resolve_shell(env_shell: Option<&str>, passwd_shell: Option<&str>, executable: impl Fn(&str) -> bool) -> ShellChoice {
    let env_shell = env_shell.filter(|s| !s.is_empty());
    let passwd_shell = passwd_shell.filter(|s| !s.is_empty());
    let order = match env_shell {
        Some(env) => [Some(env), passwd_shell, Some(DEFAULT_SHELL)],
        None => [Some(DEFAULT_SHELL), passwd_shell, None],
    };
    let path = order.into_iter().flatten().find(|p| !is_account_lock_shell(p) && executable(p)).unwrap_or("/bin/sh").to_string();
    let rejected = env_shell.filter(|s| *s != path).map(String::from);
    ShellChoice { path, rejected }
}

/// `execve` does not search `PATH`, so only an absolute runnable file works.
pub(super) fn is_executable_file(path: &str) -> bool {
    is_executable_path(Path::new(path))
}

/// `PATH` when the environment has none.
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The file `execvp` would run for `name` (`litty -e`): a name with a `/` is
/// taken relative to `cwd`, a bare name is searched in `path_var`, where an
/// empty entry means `cwd`. Only executable regular files count. Resolved in
/// the parent because the child's `execve` does not search `PATH`. As with
/// glibc `execvp`, `Pty::spawn_exec` runs a file without `#!` (ENOEXEC) with
/// `/bin/sh`. Names are bytes, not text.
pub(crate) fn resolve_program(name: &OsStr, path_var: Option<&OsStr>, cwd: Option<&Path>) -> Option<PathBuf> {
    let absolute = |path: &Path| if path.is_absolute() { Some(path.to_path_buf()) } else { cwd.map(|dir| dir.join(path)) };
    let runnable = |path: PathBuf| is_executable_path(&path).then_some(path);
    if name.is_empty() {
        return None;
    }
    if name.as_bytes().contains(&b'/') {
        return absolute(Path::new(name)).and_then(runnable);
    }
    path_var.unwrap_or(OsStr::new(DEFAULT_PATH)).as_bytes().split(|&b| b == b':')
        .find_map(|dir| absolute(Path::new(OsStr::from_bytes(dir))).and_then(|dir| runnable(dir.join(name))))
}

/// `is_executable_file` for a path that need not be UTF-8.
fn is_executable_path(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
    path.is_absolute() && std::fs::metadata(path).is_ok_and(|m| m.is_file())
        && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
}

/// The shell the last pane started (ISSUE-017 follow-up). Litty's own
/// `$SHELL` is never corrected (setting the environment of a running,
/// threaded process is unsound), so readers ask here.
static RUNNING_SHELL: Mutex<Option<String>> = Mutex::new(None);

/// The shell panes run: the one the last spawn started, else `$SHELL` (no
/// pane yet) unless it is empty or an account-lock shell, which no pane would
/// run. `None` then, so callers use their default.
pub fn running_shell() -> Option<String> {
    RUNNING_SHELL.lock().clone().or_else(|| shell_from_env(std::env::var("SHELL").ok()))
}

fn shell_from_env(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty() && !is_account_lock_shell(s))
}

/// The user's login shell from the passwd database.
pub(super) fn passwd_shell() -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = [0 as libc::c_char; 4096];
    let mut out = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || pwd.pw_shell.is_null() { return None; }
    unsafe { std::ffi::CStr::from_ptr(pwd.pw_shell) }.to_str().ok().map(String::from)
}

/// The script bash runs under `login`: exec the shell (`$1`, then its
/// arguments) with `$0` as its argv[0], so no command is built from a path.
const LOGIN_EXEC_SCRIPT: &str = r#"exec -a "$0" "$@""#;

/// `login(1)` starting a pane's shell (macOS), so the pane prints "Last
/// login" and records the session as Terminal.app does: `login -flp <user>
/// <bash> --noprofile --norc -c 'exec -a "$0" "$@"' <argv0> <shell> <args>`.
/// `-f` skips authentication for the invoking user, `-l` keeps the working
/// directory, `-p` the environment (login still resets HOME, SHELL, USER and
/// LOGNAME from passwd). `login` stays the shell's parent, so `Pty.pid` is
/// login's, and it is setuid root. `~/.hushlogin` silences the line.
// Only macOS constructs one; elsewhere `for_current_user` is `None`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoginWrapper {
    login: PathBuf,
    bash: PathBuf,
    user: OsString,
}

impl LoginWrapper {
    /// `/usr/bin/login` for the current user, when it and `/bin/bash` can run.
    #[cfg(target_os = "macos")]
    fn for_current_user() -> Option<Self> {
        let (login, bash) = ("/usr/bin/login", "/bin/bash");
        if !is_executable_file(login) || !is_executable_file(bash) {
            return None;
        }
        // Cached once found: the passwd lookup (NSS, maybe LDAP) must not run per pane.
        static USER: std::sync::OnceLock<OsString> = std::sync::OnceLock::new();
        let user = cached_user(&USER, passwd_user_name)?;
        Some(Self { login: login.into(), bash: bash.into(), user })
    }

    #[cfg(not(target_os = "macos"))]
    fn for_current_user() -> Option<Self> {
        None
    }

    /// The argv that runs `shell` (with `args`, `args[0]` its argv[0]) under login.
    fn argv(&self, shell: &OsStr, args: &[CString]) -> Vec<CString> {
        let fixed = [self.login.as_os_str(), OsStr::new("-flp"), self.user.as_os_str(), self.bash.as_os_str(),
            OsStr::new("--noprofile"), OsStr::new("--norc"), OsStr::new("-c"), OsStr::new(LOGIN_EXEC_SCRIPT)];
        let mut argv: Vec<CString> = fixed.iter().map(|s| cstr(s.as_bytes())).collect();
        argv.extend(args.first().cloned());
        argv.push(cstr(shell.as_bytes()));
        argv.extend(args.iter().skip(1).cloned());
        argv
    }
}

/// The cached user name, or the result of `lookup`, cached when it succeeds:
/// a failed lookup (directory services briefly down) is retried by the next pane.
#[cfg(target_os = "macos")]
fn cached_user(cache: &std::sync::OnceLock<OsString>, lookup: impl FnOnce() -> Option<OsString>) -> Option<OsString> {
    if let Some(user) = cache.get() {
        return Some(user.clone());
    }
    let user = lookup()?;
    Some(cache.get_or_init(|| user).clone())
}

/// The current user's name from the passwd database.
#[cfg(target_os = "macos")]
fn passwd_user_name() -> Option<OsString> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = [0 as libc::c_char; 4096];
    let mut out = std::ptr::null_mut();
    // SAFETY: valid buffers; the name is copied out before `buf` goes away.
    let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }.to_bytes();
    (!name.is_empty()).then(|| OsString::from_vec(name.to_vec()))
}

/// Mach-O `cputype` of this host's CPU; `None` where no macOS runs.
#[cfg(target_arch = "aarch64")]
const HOST_CPU_TYPE: Option<u32> = Some(0x0100_000C); // CPU_TYPE_ARM64
#[cfg(target_arch = "x86_64")]
const HOST_CPU_TYPE: Option<u32> = Some(0x0100_0007); // CPU_TYPE_X86_64
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
const HOST_CPU_TYPE: Option<u32> = None;

/// Most slices a universal header may list. Real binaries carry a few; a
/// Java `.class` file shares `FAT_MAGIC` and its version bytes make a large
/// count, so a larger one is not a Mach-O.
const MAX_FAT_ARCHS: usize = 32;
/// The universal header (magic, `nfat_arch`) and the largest entries
/// (`fat_arch_64`, 32 bytes) for `MAX_FAT_ARCHS` slices.
const MACH_O_HEADER_LIMIT: usize = 8 + 32 * MAX_FAT_ARCHS;

/// Whether the kernel will exec `path` directly on this host: a Mach-O with
/// a slice for the host CPU, on a volume not mounted `noexec`. Only such
/// shells start under `login`, where a failed exec cannot be reported for
/// the fallback.
fn runs_natively(path: &str) -> bool {
    use std::io::Read;
    let Some(host) = HOST_CPU_TYPE else { return false };
    let mut header = Vec::with_capacity(MACH_O_HEADER_LIMIT);
    let read = std::fs::File::open(path)
        .and_then(|file| file.take(MACH_O_HEADER_LIMIT as u64).read_to_end(&mut header));
    read.is_ok() && has_slice_for(&header, host) && !on_noexec_volume(path)
}

/// Whether the Mach-O `header` (thin or universal) has a slice for `cpu`.
fn has_slice_for(header: &[u8], cpu: u32) -> bool {
    let word = |offset: usize| -> Option<[u8; 4]> { header.get(offset..offset + 4)?.try_into().ok() };
    let fat = |entry_size: usize| {
        let Some(count) = word(4).map(u32::from_be_bytes) else { return false };
        let count = count as usize;
        count <= MAX_FAT_ARCHS
            && (0..count)
                .map(|index| 8 + index * entry_size)
                // Only entries that were read in full.
                .take_while(|start| start + entry_size <= header.len())
                .any(|start| word(start).map(u32::from_be_bytes) == Some(cpu))
    };
    match word(0) {
        // MH_MAGIC_64, MH_MAGIC: `cputype` follows, in the file's (little-endian) order.
        Some([0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe]) => word(4).map(u32::from_le_bytes) == Some(cpu),
        // FAT_MAGIC: big-endian `fat_arch` entries of 20 bytes.
        Some([0xca, 0xfe, 0xba, 0xbe]) => fat(20),
        // FAT_MAGIC_64: big-endian `fat_arch_64` entries of 32 bytes.
        Some([0xca, 0xfe, 0xba, 0xbf]) => fat(32),
        _ => false,
    }
}

/// Whether `path` is on a volume mounted `noexec`, or cannot be checked.
#[cfg(target_os = "macos")]
fn on_noexec_volume(path: &str) -> bool {
    let Ok(path) = CString::new(path) else { return true };
    // SAFETY: a zeroed plain-data struct the kernel fills.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a writable `statfs`.
    if unsafe { libc::statfs(path.as_ptr(), &mut stats) } != 0 {
        return true;
    }
    (stats.f_flags as libc::c_int) & libc::MNT_NOEXEC != 0
}

/// Only the macOS `login` wrapper is gated on this; elsewhere it never runs.
#[cfg(not(target_os = "macos"))]
fn on_noexec_volume(_path: &str) -> bool {
    false
}

/// `login` when `shell` may start under it (see `runs_natively`).
fn login_for<'a>(login: Option<&'a LoginWrapper>, shell: &str) -> Option<&'a LoginWrapper> {
    login.filter(|_| runs_natively(shell))
}

/// Basic facts about `pid`, `None` once it is gone. The short info also works
/// on root-owned processes such as the setuid `login`.
#[cfg(target_os = "macos")]
fn short_bsd_info(pid: libc::pid_t) -> Option<libc::proc_bsdshortinfo> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: a zeroed plain-data struct the kernel fills.
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of `size` bytes.
    let ret = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&mut info as *mut libc::proc_bsdshortinfo).cast::<libc::c_void>(), size)
    };
    (ret == size).then_some(info)
}

/// The parent of `pid`, `None` once it is gone.
#[cfg(target_os = "macos")]
fn parent_pid(pid: libc::pid_t) -> Option<libc::pid_t> {
    short_bsd_info(pid).map(|info| info.pbsi_ppid as libc::pid_t)
}

#[cfg(not(target_os = "macos"))]
fn parent_pid(_pid: libc::pid_t) -> Option<libc::pid_t> {
    None
}

/// The direct children of `parent` (also of the setuid `login`).
#[cfg(target_os = "macos")]
fn child_pids(parent: libc::pid_t) -> Vec<libc::pid_t> {
    // A pane's `login` has one child; the cap only bounds the buffer.
    const MAX_CHILDREN: usize = 64;
    if parent <= 0 {
        return Vec::new();
    }
    let mut pids = [0 as libc::pid_t; MAX_CHILDREN];
    let bytes = std::mem::size_of_val(&pids) as libc::c_int;
    // SAFETY: `pids` is a writable buffer of `bytes` bytes.
    let count = unsafe { libc::proc_listchildpids(parent, pids.as_mut_ptr().cast::<libc::c_void>(), bytes) };
    // Unused slots stay 0, so this is right whether `count` counts PIDs or bytes.
    pids.iter().take(usize::try_from(count).unwrap_or(0).min(MAX_CHILDREN)).copied().filter(|&pid| pid > 0).collect()
}

#[cfg(not(target_os = "macos"))]
fn child_pids(_parent: libc::pid_t) -> Vec<libc::pid_t> {
    Vec::new()
}

/// `struct proc_uniqidentifierinfo` from `<sys/proc_info.h>` (flavor
/// `PROC_PIDUNIQIDENTIFIERINFO`), which libc does not bind. Unlike
/// `PROC_PIDTBSDINFO`, the kernel answers it for the setuid `login`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcUniqIdentifierInfo {
    p_uuid: [u8; 16],
    p_uniqueid: u64,
    p_puniqueid: u64,
    p_idversion: i32,
    p_orig_ppidversion: i32,
    p_reserve2: u64,
    p_reserve3: u64,
}

// The size the kernel accepts for this flavor.
#[cfg(target_os = "macos")]
const _: () = assert!(std::mem::size_of::<ProcUniqIdentifierInfo>() == 56);

#[cfg(target_os = "macos")]
const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

/// A process told apart from a later one that reuses its PID by the kernel's
/// per-boot unique ID.
// Only macOS creates one (`process_identity` is `None` elsewhere).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: libc::pid_t,
    unique_id: u64,
}

#[cfg(target_os = "macos")]
fn process_identity(pid: libc::pid_t) -> Option<ProcessIdentity> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: a zeroed plain-data struct the kernel fills.
    let mut info: ProcUniqIdentifierInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<ProcUniqIdentifierInfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of `size` bytes.
    let ret = unsafe {
        libc::proc_pidinfo(pid, PROC_PIDUNIQIDENTIFIERINFO, 0, (&mut info as *mut ProcUniqIdentifierInfo).cast::<libc::c_void>(), size)
    };
    (ret == size).then_some(ProcessIdentity { pid, unique_id: info.p_uniqueid })
}

#[cfg(not(target_os = "macos"))]
fn process_identity(_pid: libc::pid_t) -> Option<ProcessIdentity> {
    None
}

/// Whether a pane started under `login` has no identity for it, which turns the
/// orphan-kill safety net off.
fn login_identity_missing(wrapped: bool, identity: Option<ProcessIdentity>) -> bool {
    wrapped && identity.is_none()
}

/// The shells running under `login`, if it is still that same process.
fn shells_under(login: ProcessIdentity) -> Vec<ProcessIdentity> {
    if process_identity(login.pid) != Some(login) {
        return Vec::new();
    }
    child_pids(login.pid).into_iter().filter_map(process_identity).collect()
}

/// SIGKILL each of `shells` that is still the same process; returns how
/// many were signalled.
fn kill_if_alive(shells: &[ProcessIdentity]) -> usize {
    shells.iter()
        .filter(|shell| process_identity(shell.pid) == Some(**shell))
        // SAFETY: plain FFI. The unique-ID check above means a PID reused in
        // between would need a full wrap of the PID space.
        .filter(|shell| unsafe { libc::kill(shell.pid, libc::SIGKILL) } == 0)
        .count()
}

/// `reap_child`'s grace for shells `login` left behind: `login` exits on
/// hangup and orphans a shell that ignores SIGHUP. Wait up to 2 s for them,
/// then SIGKILL the rest.
fn kill_orphaned_shells(shells: &[ProcessIdentity]) {
    for _ in 0..40 {
        if !shells.iter().any(|shell| process_identity(shell.pid) == Some(*shell)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    kill_if_alive(shells);
}

/// The shells under `login` that `Pty::drop` records before the hangup.
type RecordedShells = Arc<Mutex<Vec<ProcessIdentity>>>;

/// What reaping needs to finish off shells that `login` leaves behind.
struct LoginReap {
    /// `login` right after it was forked; a reaped and reused PID never matches.
    identity: Option<ProcessIdentity>,
    /// Recorded by `Pty::drop` before the hangup, taken by whoever reaps.
    shells: RecordedShells,
}

#[cfg(test)]
type ForkHook = Box<dyn FnOnce(&[RawFd])>;

#[cfg(test)]
thread_local! {
    /// Runs once in the next spawn on this thread, when its PTY and setup
    /// descriptors are open and it has not forked yet: the moment at which
    /// another thread may start a process. Gets them, -1 for an absent one.
    static BEFORE_FORK: std::cell::RefCell<Option<ForkHook>> = const { std::cell::RefCell::new(None) };
}

/// The environment of a test's shell: no startup file of the host runs, and
/// neither history nor cache reaches its home. The home does not exist; an
/// empty `HISTFILE` and the other variables override inherited ones.
#[cfg(test)]
const HERMETIC_LOGIN_ENV: [(&str, &str); 9] = {
    const HOME: &str = "/nonexistent/litty-test-home";
    [("HOME", HOME), ("ZDOTDIR", HOME), ("XDG_CONFIG_HOME", HOME), ("XDG_DATA_HOME", HOME),
     ("XDG_CACHE_HOME", HOME), ("XDG_STATE_HOME", HOME), ("HISTFILE", ""), ("ENV", ""), ("INPUTRC", "/dev/null")]
};

impl Pty {
    /// A requested activation directory must not silently fall back to home.
    pub(crate) fn spawn_in_checked(
        cols: u16, rows: u16, cell_w: u32, cell_h: u32, cwd: &str,
        integration: Option<crate::terminal::shell_integration::ShellSetup>,
    ) -> io::Result<Pty> {
        Self::spawn_shell(cols, rows, cell_w, cell_h, Some(cwd), integration, true)
    }

    pub fn spawn_in(
        cols: u16,
        rows: u16,
        cell_w: u32,
        cell_h: u32,
        cwd: Option<&str>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>,
    ) -> io::Result<Pty> {
        Self::spawn_shell(cols, rows, cell_w, cell_h, cwd, integration, false)
    }

    fn spawn_shell(
        cols: u16, rows: u16, cell_w: u32, cell_h: u32, cwd: Option<&str>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>, strict: bool,
    ) -> io::Result<Pty> {
        let env_shell = std::env::var("SHELL").ok();
        // Unit tests never run the real setuid `login`: it resets HOME and
        // records a session. Fake-login tests call `spawn_first_shell`.
        let login = if cfg!(test) { None } else { LoginWrapper::for_current_user() };
        #[cfg(test)]
        let env: &[(&str, &str)] = &HERMETIC_LOGIN_ENV;
        #[cfg(not(test))]
        let env: &[(&str, &str)] = &[];
        let (pty, shell) = Self::spawn_first_shell(env_shell.as_deref(), passwd_shell, env, (cols, rows), (cell_w, cell_h), cwd, integration, strict, login.as_ref(), |warning| {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| eprintln!("{warning}"));
        })?;
        *RUNNING_SHELL.lock() = Some(shell);
        Ok(pty)
    }

    /// `spawn_shell` with `$SHELL`, the passwd lookup, extra environment for
    /// the shell (tests) and the warning sink passed in; also returns the shell
    /// that was started. `login`, when given, starts a shell that
    /// `runs_natively` under it (see `LoginWrapper`).
    #[allow(clippy::too_many_arguments)]
    fn spawn_first_shell(
        env_shell: Option<&str>, passwd: impl Fn() -> Option<String>, env: &[(&str, &str)],
        (cols, rows): (u16, u16), (cell_w, cell_h): (u32, u32), cwd: Option<&str>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>, strict: bool,
        login: Option<&LoginWrapper>, warn: impl FnOnce(String),
    ) -> io::Result<(Pty, String)> {
        let env_shell = env_shell.filter(|s| !s.is_empty());
        // The passwd lookup (NSS, maybe LDAP) only runs when it can matter.
        let needs_passwd = match env_shell {
            Some(env) => is_account_lock_shell(env) || !is_executable_file(env),
            None => !is_executable_file(DEFAULT_SHELL),
        };
        let mut passwd_shell = needs_passwd.then(&passwd);
        // Shells that passed the pre-check but failed at exec (at most one per candidate).
        let mut failed: Vec<String> = Vec::new();
        let mut env_exec_error = None;
        let mut last_error = None;
        let mut login = login;
        loop {
            let choice = resolve_shell(env_shell, passwd_shell.as_ref().and_then(|p| p.as_deref()),
                |p| !failed.iter().any(|f| f == p) && is_executable_file(p));
            if failed.contains(&choice.path) {
                // Even the `/bin/sh` fallback failed.
                return Err(last_error.unwrap_or_else(|| io::Error::other("no shell can be executed")));
            }
            let shell = choice.path.as_str();
            // Children must see the shell that actually runs, not the unusable one.
            let mut extra_env = env.to_vec();
            if choice.rejected.is_some() {
                extra_env.retain(|(key, _)| *key != "SHELL");
                extra_env.push(("SHELL", shell));
            }
            let setup = match cwd.filter(|_| strict) {
                Some(dir) => StrictSetup::open(dir)?,
                None if strict => return Err(io::Error::new(io::ErrorKind::InvalidInput, "missing activation directory")),
                None => StrictSetup::exec_status()?,
            };
            let wrap = login_for(login, shell);
            match Self::spawn_prepared_command(OsStr::new(shell), None, &extra_env, cols, rows, cell_w, cell_h, cwd.map(Path::new), integration.clone(), Some(setup), false, wrap) {
                Ok(pty) => {
                    if let Some(bad) = &choice.rejected {
                        warn(rejected_shell_warning(bad, shell, env_exec_error.as_deref()));
                    }
                    return Ok((pty, choice.path));
                }
                // `login` itself could not run: start shells directly from now on.
                Err(error) if wrap.is_some() && is_exec_failure(&error) => login = None,
                Err(error) if is_exec_failure(&error) => {
                    if env_shell == Some(shell) { env_exec_error = Some(error.to_string()); }
                    failed.push(choice.path);
                    if passwd_shell.is_none() { passwd_shell = Some(passwd()); }
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Run `program` with `args` (argv[0] included) on a fresh PTY through the same
    /// fork path as a shell, without shell integration. Used by the benchmarks.
    /// `(cols, rows)` and `(cell_w, cell_h)` size the terminal as for a shell.
    pub(crate) fn spawn_program(
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        (cols, rows): (u16, u16),
        (cell_w, cell_h): (u32, u32),
    ) -> io::Result<Pty> {
        Self::spawn_command(program, Some(args), env, cols, rows, cell_w, cell_h, None, None, false)
    }

    /// `litty -e`: run `program` (resolved by `resolve_program`) with `argv`
    /// (argv[0] as typed) in `cwd` (`$HOME` only if it was removed after
    /// `main` checked it), without shell integration. Like glibc `execvp`, a
    /// file the kernel rejects with ENOEXEC (no `#!`) runs as `/bin/sh program
    /// argv[1..]`. A failed exec (the original ENOEXEC when `/bin/sh` fails
    /// too) is an error rather than a pane that closes at once, and the pane
    /// counts as running while the program lives.
    pub(crate) fn spawn_exec(
        program: &Path,
        argv: &[OsString],
        cwd: Option<&Path>,
        (cols, rows): (u16, u16),
        (cell_w, cell_h): (u32, u32),
    ) -> io::Result<Pty> {
        let args: Vec<&OsStr> = argv.iter().map(OsString::as_os_str).collect();
        let setup = StrictSetup::exec_status()?;
        let mut pty = Self::spawn_prepared_command(program.as_os_str(), Some(&args), &[], cols, rows, cell_w, cell_h, cwd, None, Some(setup), true, None)
            .map_err(|error| if is_exec_failure(&error) { io::Error::new(error.kind(), ProgramExecFailed(error)) } else { error })?;
        pty.runs_command = true;
        Ok(pty)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_command(
        shell: &str,
        argv_override: Option<&[&str]>,
        extra_env: &[(&str, &str)],
        cols: u16,
        rows: u16,
        cell_w: u32,
        cell_h: u32,
        cwd: Option<&str>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>,
        strict: bool,
    ) -> io::Result<Pty> {
        let setup = if strict {
            Some(StrictSetup::open(cwd.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing activation directory"))?)?)
        } else { None };
        let argv_override: Option<Vec<&OsStr>> = argv_override.map(|args| args.iter().map(OsStr::new).collect());
        Self::spawn_prepared_command(OsStr::new(shell), argv_override.as_deref(), extra_env, cols, rows, cell_w, cell_h,
            cwd.map(Path::new), integration, setup, false, None)
    }

    /// `sh_on_enoexec`: when `execve` fails with ENOEXEC, retry as
    /// `/bin/sh shell argv[1..]` (glibc `execvp`); only `spawn_exec` sets it.
    /// `login`: run the shell under `LoginWrapper`; only `spawn_first_shell`
    /// passes one.
    #[allow(clippy::too_many_arguments)]
    fn spawn_prepared_command(
        shell: &OsStr, argv_override: Option<&[&OsStr]>, extra_env: &[(&str, &str)],
        cols: u16, rows: u16, cell_w: u32, cell_h: u32, cwd: Option<&Path>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>, setup: Option<StrictSetup>,
        sh_on_enoexec: bool, login: Option<&LoginWrapper>,
    ) -> io::Result<Pty> {
        let strict = setup.as_ref().is_some_and(|s| s.directory.is_some());
        let setup_write = setup.as_ref().map_or(-1, |s| s.write.as_raw_fd());
        let setup_read = setup.as_ref().map_or(-1, |s| s.read.as_raw_fd());
        let setup_dir = setup.as_ref().and_then(|s| s.directory.as_ref()).map_or(-1, |d| d.as_raw_fd());
        let shell_name = shell.as_bytes().rsplit(|&b| b == b'/').next().map_or_else(|| "sh".into(), |name| String::from_utf8_lossy(name).into_owned());

        // An interactive shell writes history into its home on exit.
        #[cfg(test)]
        assert!(!argv_override.is_none_or(|argv| argv.len() == 1 && shell_name.ends_with("sh"))
            || extra_env.iter().any(|(key, _)| *key == "HOME"),
            "a test's interactive shell needs its own HOME: pass HERMETIC_LOGIN_ENV");

        // Everything the child needs is prepared before fork(): after fork only
        // async-signal-safe calls are allowed.
        let path = cstr(shell.as_bytes());
        let injection = shell_integration_for(&shell_name, integration.as_ref());
        // A leading '-' in argv[0] makes a login shell; injected bash emulates one.
        let args: Vec<CString> = match (argv_override, injection.as_ref().and_then(|i| i.argv.as_ref())) {
            (Some(a), _) => a.iter().map(|s| cstr(s.as_bytes())).collect(),
            (None, Some(a)) => a.iter().map(|s| cstr(s.as_str())).collect(),
            (None, None) => vec![cstr(format!("-{shell_name}"))],
        };
        // Under `login`, the shell's own argv follows the wrapper's.
        let (path, args) = match login {
            Some(login) => (cstr(login.login.as_os_str().as_bytes()), login.argv(shell, &args)),
            None => (path, args),
        };
        let mut argv: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        // The ENOEXEC retry: `sh`, the file, then the arguments after argv[0].
        let sh_argv: Vec<*const libc::c_char> = if sh_on_enoexec {
            [c"sh".as_ptr(), path.as_ptr()].into_iter()
                .chain(args.iter().skip(1).map(|a| a.as_ptr()))
                .chain(std::iter::once(std::ptr::null()))
                .collect()
        } else { Vec::new() };
        let injected_env = injection.map(|i| i.env).unwrap_or_default();

        // Whether `cwd` still exists is for the child to find out: a check here
        // would block the UI thread on a dead network mount.
        let home_dir: Vec<u8> = std::env::var_os("HOME").map_or_else(|| b"/".to_vec(), |home| home.into_vec());
        let target_dir: Vec<u8> = cwd
            .filter(|d| !d.as_os_str().is_empty())
            .map_or_else(|| home_dir.clone(), |d| d.as_os_str().as_bytes().to_vec());

        // Raw bytes: `vars()` panics on any non-UTF-8 variable, such as the
        // `PWD` a shell exports in a non-UTF-8 directory.
        let mut env: Vec<CString> = std::env::vars_os()
            .filter(|(k, _)| {
                let k = k.as_bytes();
                !matches!(
                    k,
                    b"TERM" | b"COLORTERM" | b"TERM_PROGRAM" | b"TERM_PROGRAM_VERSION" | b"PWD" | b"OLDPWD"
                ) && !injected_env.iter().any(|(ik, _)| ik.as_bytes() == k)
                    && !extra_env.iter().any(|(ek, _)| ek.as_bytes() == k)
                    && !k.starts_with(b"GHOSTTY_")
                    && !k.starts_with(b"KITTY_")
                    && !k.starts_with(b"ITERM_")
                    && !k.starts_with(b"WEZTERM_")
            })
            .map(|(k, v)| cstr([k.as_bytes(), b"=", v.as_bytes()].concat()))
            .collect();
        env.push(cstr("TERM=xterm-256color"));
        env.push(cstr("COLORTERM=truecolor"));
        env.push(cstr("TERM_PROGRAM=litty"));
        env.push(cstr(concat!("TERM_PROGRAM_VERSION=", env!("CARGO_PKG_VERSION"))));
        for (k, v) in &injected_env {
            env.push(cstr(format!("{k}={v}")));
        }
        if let Some((_, feats, ai_trigger, _)) = &integration {
            env.push(cstr("LITTY_SHELL_INTEGRATION=1"));
            env.push(cstr(format!("LITTY_AI_TRIGGER={ai_trigger}")));
            let mut list = Vec::new();
            if feats.cursor { list.push("cursor"); }
            if feats.sudo { list.push("sudo"); }
            if feats.title { list.push("title"); }
            if !list.is_empty() {
                let joined = list.join(",");
                env.push(cstr(format!("LITTY_SHELL_INTEGRATION_FEATURES={joined}")));
            }
        }
        for (k, v) in extra_env {
            env.push(cstr(format!("{k}={v}")));
        }
        let pwd_at = env.len();
        env.push(cstr([b"PWD=", target_dir.as_slice()].concat()));
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            env.push(cstr("LANG=en_US.UTF-8"));
        }
        let mut envp: Vec<*const libc::c_char> = env.iter().map(|s| s.as_ptr()).collect();
        envp.push(std::ptr::null());
        // For a child that has to start in `$HOME` instead: the same, with its `PWD`.
        let home_pwd = cstr([b"PWD=", home_dir.as_slice()].concat());
        let mut home_envp = envp.clone();
        home_envp[pwd_at] = home_pwd.as_ptr();
        // And for one that cannot enter `$HOME` either.
        let mut root_envp = envp.clone();
        root_envp[pwd_at] = c"PWD=/".as_ptr();
        let start_dir = cstr(target_dir);
        let home_dir = cstr(home_dir);
        let mut rlim: libc::rlimit = unsafe { std::mem::zeroed() };
        let rlim_max = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } == 0 && rlim.rlim_cur > 0 {
            rlim.rlim_cur as libc::c_long
        } else {
            4096
        };
        let sys_max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        let _max_fd = sys_max.max(rlim_max).clamp(256, 65536) as libc::c_int;

        let (master, slave) = open_pty(&winsize(cols, rows, cell_w, cell_h))?;
        let (master, slave) = (master.into_raw_fd(), slave.into_raw_fd());
        // SAFETY: plain libc FFI with valid pointers.
        unsafe {
            // UTF-8 aware line editing (correct backspace over multibyte chars).
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(slave, &mut tio) == 0 {
                tio.c_iflag |= libc::IUTF8;
                libc::tcsetattr(slave, libc::TCSANOW, &tio);
            }

            #[cfg(target_os = "macos")]
            let open_fds: Vec<libc::c_int> = std::fs::read_dir("/dev/fd")
                .map(|entries| {
                    entries
                        .flatten()
                        .filter_map(|e| e.file_name().to_string_lossy().parse::<libc::c_int>().ok())
                        .filter(|&fd| fd >= 3)
                        .collect()
                })
                .unwrap_or_default();

            #[cfg(test)]
            if let Some(run) = BEFORE_FORK.take() { run(&[master, slave, setup_read, setup_write, setup_dir]); }

            let pid = libc::fork();
            if pid < 0 {
                let e = io::Error::last_os_error();
                libc::close(master);
                libc::close(slave);
                return Err(e);
            }
            if pid == 0 {
                // ---- child ----
                libc::setsid();
                libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
                libc::dup2(slave, 0);
                libc::dup2(slave, 1);
                libc::dup2(slave, 2);
                if slave > 2 {
                    libc::close(slave);
                }
                libc::close(master);
                if setup_read >= 0 { libc::close(setup_read); }
                if setup_dir >= 0 {
                    let mut directory_stat: libc::stat = std::mem::zeroed();
                    if libc::fstat(setup_dir, &mut directory_stat) != 0 { child_setup_failure(setup_write); }
                    if directory_stat.st_nlink == 0 { child_setup_failure_code(setup_write, libc::ENOENT); }
                    #[cfg(target_os = "macos")]
                    {
                        // APFS may retain a nonzero link count for an unlinked
                        // directory. Resolve its current name and verify identity
                        // without changing the parent process's working directory.
                        let mut name = [0 as libc::c_char; libc::PATH_MAX as usize];
                        let mut current: libc::stat = std::mem::zeroed();
                        if libc::fcntl(setup_dir, libc::F_GETPATH, name.as_mut_ptr()) < 0
                            || libc::stat(name.as_ptr(), &mut current) != 0 {
                            child_setup_failure(setup_write);
                        }
                        if current.st_dev != directory_stat.st_dev || current.st_ino != directory_stat.st_ino {
                            child_setup_failure_code(setup_write, libc::ENOENT);
                        }
                    }
                    if libc::fchdir(setup_dir) != 0 { child_setup_failure(setup_write); }
                }
                // Close all inherited file descriptors >= 3 so no PTY masters, sockets,
                // or driver handles leak into the shell.
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                {
                    let closed = if setup_write >= 3 {
                        (setup_write == 3 || libc::close_range(3, (setup_write - 1) as u32, 0) == 0)
                            && libc::close_range((setup_write + 1) as u32, !0, 0) == 0
                    } else { libc::close_range(3, !0, 0) == 0 };
                    if !closed {
                        for fd in 3.._max_fd { if fd != setup_write { libc::close(fd); } }
                    }
                }
                #[cfg(any(
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                if setup_write < 3 { libc::closefrom(3); }
                else { for fd in 3.._max_fd { if fd != setup_write { libc::close(fd); } } }
                #[cfg(target_os = "macos")]
                {
                    if !open_fds.is_empty() {
                        for &fd in &open_fds {
                            if fd != setup_write { libc::close(fd); }
                        }
                    } else {
                        for fd in 3.._max_fd {
                            if fd != setup_write { libc::close(fd); }
                        }
                    }
                }
                #[cfg(not(any(
                    all(target_os = "linux", target_env = "gnu"),
                    target_os = "macos",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                )))]
                for fd in 3.._max_fd {
                    if fd != setup_write { libc::close(fd); }
                }
                // Rust ignores SIGPIPE; ignored dispositions survive exec, so reset them.
                for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGCHLD, libc::SIGHUP] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                let envp = if setup_dir < 0 && libc::chdir(start_dir.as_ptr()) != 0 {
                    if libc::chdir(home_dir.as_ptr()) == 0 {
                        &home_envp
                    } else {
                        libc::chdir(c"/".as_ptr());
                        &root_envp
                    }
                } else {
                    &envp
                };
                libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                // Read before any other call can change it.
                let exec_errno = child_errno();
                if sh_on_enoexec && exec_errno == libc::ENOEXEC {
                    libc::execve(c"/bin/sh".as_ptr(), sh_argv.as_ptr(), envp.as_ptr());
                }
                // A failed `/bin/sh` retry still reports the file's own ENOEXEC.
                if setup_write >= 0 { child_exec_failure(setup_write, exec_errno); }
                libc::_exit(127);
            }

            // ---- parent ----
            libc::close(slave);
            // `login` right after the fork: a reaped and reused PID never matches.
            let login_identity = login.and_then(|_| process_identity(pid));
            if login_identity_missing(login.is_some(), login_identity) {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| {
                    eprintln!("litty: cannot identify the login process of a new pane; a shell that ignores SIGHUP may outlive it");
                });
            }
            if let Some(setup) = setup {
                let StrictSetup { directory, read, write } = setup;
                drop(directory);
                drop(write);
                if let Err(error) = wait_exec(read.as_raw_fd(), &watch_exec(pid))
                    && exec_wait_fails_spawn(&error, strict)
                {
                    libc::close(master);
                    libc::kill(pid, libc::SIGKILL);
                    reap_child(pid);
                    return Err(error);
                }
            }
            let master = OwnedFd::from_raw_fd(master);
            // Non-blocking master: the I/O threads poll it together with the shutdown pipe.
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);

            let (shutdown_rx, shutdown_tx) = match cloexec_pipe() {
                Ok((rx, tx)) => (Arc::new(rx), tx),
                Err(e) => {
                    // Listed before the hangup ends `login` (see `reap_login`).
                    let shells = login_identity.map(shells_under).unwrap_or_default();
                    drop(master);
                    reap_login(pid, None, shells);
                    return Err(e);
                }
            };

            let (tx, rx) = mpsc::sync_channel::<WritePayload>(2048);
            let writer_fd = match dup_cloexec(master.as_raw_fd()) {
                Ok(fd) => fd,
                Err(e) => {
                    // Listed before the hangup ends `login` (see `reap_login`).
                    let shells = login_identity.map(shells_under).unwrap_or_default();
                    drop(master);
                    reap_login(pid, None, shells);
                    return Err(e);
                }
            };
            let writer_shutdown = shutdown_rx.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("pty-writer".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    while let Ok(data) = rx.recv() {
                        if !write_all(writer_fd.as_raw_fd(), data.as_slice(), writer_shutdown.as_raw_fd()) {
                            return;
                        }
                    }
                })
            {
                // Listed before the hangup ends `login` (see `reap_login`).
                let shells = login_identity.map(shells_under).unwrap_or_default();
                drop(master);
                reap_login(pid, None, shells);
                return Err(e);
            }

            Ok(Pty {
                master,
                pid,
                tx,
                shutdown_rx,
                _shutdown_tx: shutdown_tx,
                resized: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                runs_command: false,
                under_login: login.is_some(),
                reaper: ReapOnDrop { pid, reader_spawned: std::sync::atomic::AtomicBool::new(false), reader_failed: std::sync::atomic::AtomicBool::new(false),
                    login: login.map(|_| LoginReap { identity: login_identity, shells: Arc::default() }),
                    #[cfg(test)] failure_reaped: Mutex::new(None) },
            })
        }
    }

    /// Query the current working directory of the foreground process group (or
    /// the login shell itself) directly from the OS kernel.
    /// A program other than the shell owns the terminal (the foreground process
    /// group is not the shell's), or the pane runs a `litty -e` program.
    pub fn has_running_process(&self) -> bool {
        // SAFETY: `tcgetpgrp` only reads the terminal's foreground group.
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        pgrp > 0 && (self.runs_command || !self.leads_foreground(pgrp))
    }

    pub fn cwd(&self) -> Option<String> {
        self.cwd_query().run()
    }

    /// The part of `cwd()` that needs the PTY. `CwdQuery::run` may block on a
    /// dead network mount, so the UI thread runs it elsewhere.
    pub fn cwd_query(&self) -> CwdQuery {
        // SAFETY: `tcgetpgrp` only reads the terminal's foreground group.
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        CwdQuery { foreground: (pgrp > 0 && pgrp != self.pid).then_some(pgrp), pid: self.pid, under_login: self.under_login }
    }

    /// The pane's own process leads the foreground group `pgrp`: the shell,
    /// or under `login` the shell login started (its direct child; an
    /// interactive shell makes its own group).
    fn leads_foreground(&self, pgrp: libc::pid_t) -> bool {
        pgrp == self.pid || (self.under_login && parent_pid(pgrp) == Some(self.pid))
    }

    /// Send SIGWINCH to the foreground job again, as `TIOCSWINSZ` does on a size
    /// change, so a program that missed the last one re-reads the size.
    /// Also asks a shell that declares it (nushell) for a new prompt.
    pub fn resignal_winch(&self) {
        // SAFETY: `tcgetpgrp` only reads the terminal's foreground group.
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if pgrp > 0 {
            // A program may redraw on it as on a size change.
            self.resized.store(true, std::sync::atomic::Ordering::Release);
            // SAFETY: plain signal send; a group that just exited makes it fail with ESRCH.
            unsafe {
                libc::kill(-pgrp, libc::SIGWINCH);
            }
        }
    }

    pub fn resize(&self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) {
        let ws = winsize(cols, rows, cell_w, cell_h);
        // Before the ioctl: its SIGWINCH may get the redraw read at once.
        self.resized.store(true, std::sync::atomic::Ordering::Release);
        // SAFETY: valid fd and pointer; the kernel sends SIGWINCH to the shell.
        unsafe {
            libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws);
        }
    }

    /// Columns, rows, width and height in pixels, as the program reads them.
    #[cfg(test)]
    pub(crate) fn size_for_test(&self) -> [u32; 4] {
        let mut ws = winsize(0, 0, 0, 0);
        // SAFETY: valid fd and pointer.
        assert_eq!(unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCGWINSZ as _, &mut ws) }, 0);
        [ws.ws_col, ws.ws_row, ws.ws_xpixel, ws.ws_ypixel].map(u32::from)
    }

    /// Queue bytes for the shell. Uses WritePayload to avoid heap allocation on keystrokes.
    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        try_write(&self.tx, data)
    }

    /// Everything the child writes until it closes the terminal, read without a
    /// reader thread. A silent child is given up on after 10 s.
    #[cfg(test)]
    pub(crate) fn read_to_end_for_test(&self) -> Vec<u8> {
        let fd = self.master.as_raw_fd();
        let mut captured = Vec::new();
        let mut bytes = [0; 4096];
        loop {
            let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd; `bytes` is writable for its length.
            if unsafe { libc::poll(&mut poll, 1, 10_000) } <= 0 { break; }
            let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
            if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock { continue; }
            // 0 on macOS, EIO on Linux once the child has closed its side.
            if read <= 0 { break; }
            captured.extend_from_slice(&bytes[..read as usize]);
        }
        captured
    }

    /// Spawn Thread 1: reads into a fixed 64 KB stack buffer, parsed by `vte`
    /// directly into the locked grid. Coalesces back-to-back shell writes
    /// (e.g. `\r\n` + `PROMPT_SP` + multi-line Powerline prompt) so intermediate
    /// incomplete states don't trigger redundant GPU frames. When the shell exits
    /// or the `Pty` is dropped, the thread closes its descriptor and reaps the child.
    /// `on_exit` then gets the child's exit code (`exit_code_from_wait_status`),
    /// 137 when it let go of the tty but kept running and had to be killed, or
    /// `None` when Litty ended it: the `Pty` was dropped or a reply could not be
    /// queued.
    pub fn spawn_reader(
        &self,
        grid: Arc<Mutex<Grid>>,
        notify: impl Fn() + Send + 'static,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> io::Result<()> {
        self.spawn_reader_using(grid, notify, on_exit, OutputBatching::DEFAULT, dup_cloexec, |task| {
            std::thread::Builder::new().name("pty-reader".into()).stack_size(256 * 1024).spawn(task)
        })
    }

    fn spawn_reader_using(
        &self,
        grid: Arc<Mutex<Grid>>,
        notify: impl Fn() + Send + 'static,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
        batching: OutputBatching,
        duplicate: impl FnOnce(RawFd) -> io::Result<OwnedFd>,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<std::thread::JoinHandle<()>>,
    ) -> io::Result<()> {
        let fd = match duplicate(self.master.as_raw_fd()) {
            Ok(fd) => fd,
            Err(e) => {
                // The PTY still owns an open master. Its drop guard reaps only
                // after all descriptors close; waiting here would stall setup.
                self.reaper.reader_failed.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(e);
            }
        };
        let shutdown = self.shutdown_rx.clone();
        let tx = self.tx.clone();
        let resized = self.resized.clone();
        let pid = self.pid;
        let identity = self.reaper.login.as_ref().and_then(|login| login.identity);
        let login_shells = self.reaper.login.as_ref().map(|login| login.shells.clone());
        /// Reaps the child, and the shells a `login` child leaves behind
        /// (`reap_login`), when the thread ends, even by a panic; `finish`
        /// reaps on the normal path and returns the child's status.
        struct ChildReaper(Option<(libc::pid_t, Option<ProcessIdentity>, Option<RecordedShells>)>);
        impl ChildReaper {
            fn finish(mut self) -> Option<libc::c_int> {
                self.0.take().and_then(|(pid, identity, shells)| reap_login(pid, identity, take_recorded(shells)))
            }
        }
        impl Drop for ChildReaper {
            fn drop(&mut self) {
                if let Some((pid, identity, shells)) = self.0.take() {
                    reap_login(pid, identity, take_recorded(shells));
                }
            }
        }
        /// The `Pty::drop` snapshot, if any.
        fn take_recorded(shells: Option<RecordedShells>) -> Vec<ProcessIdentity> {
            shells.map(|shells| std::mem::take(&mut *shells.lock())).unwrap_or_default()
        }
        let result = spawn(Box::new(move || {
                let reaper = ChildReaper(Some((pid, identity, login_shells)));
                // Whether the child hung up on its own (EOF/EIO), so its status is its own.
                let mut child_ended = false;
                let raw = fd.as_raw_fd();
                let mut buf = [0u8; READ_BUF_SIZE];
                let mut parser = vte::Parser::new();
                let mut reply: Vec<u8> = Vec::with_capacity(256);
                'read: loop {
                    if !wait_output(raw, shutdown.as_raw_fd(), &grid) {
                        break; // Pty dropped
                    }
                    // SAFETY: buf is a valid writable buffer of buf.len() bytes.
                    let n = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
                    if n < 0 {
                        let kind = io::Error::last_os_error().kind();
                        if matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                            continue;
                        }
                        child_ended = true;
                        break; // EIO: slave closed (shell exited)
                    }
                    if n == 0 {
                        child_ended = true;
                        break;
                    }

                    let mut chunk_len = n as usize;
                    let batch_start = std::time::Instant::now();
                    // The first output after a size change is usually the
                    // program's full redraw: wait for it to go quiet.
                    let redraw = resized.swap(false, std::sync::atomic::Ordering::Acquire);
                    if redraw {
                        // Frames the reader does not drive (the next step of a
                        // drag) must not show it half done either.
                        grid.lock().holding_redraw = true;
                    }
                    loop {
                        let sync_active = feed_read(&grid, &mut parser, &buf[..chunk_len], &mut reply);
                        if !reply.is_empty() {
                            // Same queue as keyboard input, so replies never interleave with a paste.
                            notify();
                            if let Err(e) = queue_reply_buffer(&tx, &mut reply, shutdown.as_raw_fd()) {
                                eprintln!("litty: terminal reply failed: {e}");
                                grid.lock().holding_redraw = false;
                                break 'read;
                            }
                        }

                        // Never hold output back waiting for the next prompt: prompt themes take
                        // anywhere from a few ms to hundreds (e.g. git status), and holding the
                        // newline after Enter until then makes typing feel uneven. Only an
                        // application's synchronized-output frame (DECSET 2026) and the redraw
                        // that follows a size change are waited for.
                        let (wait_ms, max_batch_ms) = if sync_active {
                            (6, 45)
                        } else if redraw {
                            (batching.redraw_idle_ms, batching.redraw_max_ms)
                        } else {
                            (0, 3)
                        };
                        if batch_start.elapsed().as_millis() >= max_batch_ms {
                            break;
                        }
                        let mut pfd = libc::pollfd { fd: raw, events: libc::POLLIN, revents: 0 };
                        let pr = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
                        if pr <= 0 || (pfd.revents & libc::POLLIN) == 0 {
                            break;
                        }
                        let n2 = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
                        if n2 <= 0 {
                            break;
                        }
                        chunk_len = n2 as usize;
                    }
                    if redraw {
                        grid.lock().holding_redraw = false;
                    }
                    notify();
                }
                // Release our handles on the master first so the terminal can hang up
                // (the writer thread exits once every sender is gone).
                drop(tx);
                drop(fd);
                // The app frees memory on `on_exit`, which follows a wait of up
                // to two seconds for the child: do not keep the screen that long.
                drop(grid);
                let status = reaper.finish();
                on_exit(status.filter(|_| child_ended).map(exit_code_from_wait_status));
            }));
        if let Err(e) = result {
            self.reaper.reader_failed.store(true, std::sync::atomic::Ordering::SeqCst);
            return Err(e);
        }
        self.reaper.reader_spawned.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Runs before any field drops: the master is still open, so there is
        // no hangup yet and `login` still has its shell as a child.
        if let Some(LoginReap { identity: Some(login), shells }) = &self.reaper.login {
            *shells.lock() = shells_under(*login);
        }
    }
}

/// How long the reader keeps gathering output into one batch before it
/// wakes the renderer.
#[derive(Clone, Copy, Debug)]
struct OutputBatching {
    /// Quiet gap that ends the batch after a size change.
    redraw_idle_ms: i32,
    /// Upper bound on that batch, so a program streaming output still shows.
    redraw_max_ms: u128,
}

impl OutputBatching {
    /// A full-screen program clears the screen on SIGWINCH and redraws it in
    /// several writes (htop: about 30 KB, flushed in pieces); a frame between
    /// them shows a half-black screen. 8 ms covers the gaps seen under load,
    /// and the cap keeps a drag responsive at well under two frames' delay.
    const DEFAULT: Self = Self { redraw_idle_ms: 8, redraw_max_ms: 40 };
}

fn dup_cloexec(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: dup of a valid fd; the returned descriptor is owned by the caller.
    let new_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if new_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(new_fd) })
}

/// Block until `fd` reports `events` (or hangs up / errors). Returns `false` once the
/// shutdown pipe becomes readable or is closed.
fn wait_ready(fd: RawFd, events: libc::c_short, shutdown: RawFd) -> bool {
    wait_ready_for(fd, events, shutdown, None).unwrap_or(false)
}

/// [`wait_ready`] that gives up after `limit`, with `None`.
fn wait_ready_for(fd: RawFd, events: libc::c_short, shutdown: RawFd, limit: Option<std::time::Duration>) -> Option<bool> {
    let deadline = limit.map(|limit| std::time::Instant::now() + limit);
    loop {
        // Rounded up, so that the last wait does not end early and spin.
        let timeout = deadline.map_or(-1, |at| {
            at.saturating_duration_since(std::time::Instant::now()).as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
        });
        let mut fds = [
            libc::pollfd { fd, events, revents: 0 },
            libc::pollfd { fd: shutdown, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: fds is a valid array of two pollfd structs.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Some(false);
        }
        if r == 0 {
            return None;
        }
        if fds[1].revents != 0 {
            return Some(false);
        }
        if fds[0].revents != 0 {
            return Some(true);
        }
    }
}

/// Wait for output of the child. An image upload that stops halfway is given
/// up meanwhile: no later output may come to free its buffer.
fn wait_output(fd: RawFd, shutdown: RawFd, grid: &Mutex<Grid>) -> bool {
    loop {
        let limit = grid.lock().graphics.expire_transfer(std::time::Instant::now());
        if let Some(ready) = wait_ready_for(fd, libc::POLLIN, shutdown, limit) {
            return ready;
        }
    }
}

/// Write all of `data` to the non-blocking master, waiting for buffer space as needed.
/// Returns `false` if the terminal is gone or shutdown was requested.
fn write_all(fd: RawFd, mut data: &[u8], shutdown: RawFd) -> bool {
    while !data.is_empty() {
        // SAFETY: data is a valid readable slice.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    if !wait_ready(fd, libc::POLLOUT, shutdown) {
                        return false;
                    }
                    continue;
                }
                _ => return false,
            }
        }
        data = &data[n as usize..];
    }
    true
}

#[derive(Debug)]
struct FailedReap {
    pid: libc::pid_t,
    #[cfg(test)]
    done: Option<mpsc::Sender<std::thread::ThreadId>>,
}

/// Failed setup has no reader to drain output or own cleanup. Terminate it
/// after the master descriptors close, and hand waiting to one bounded worker.
fn reap_failed_reader(job: FailedReap) {
    static REAPER: std::sync::OnceLock<Option<mpsc::SyncSender<FailedReap>>> = std::sync::OnceLock::new();
    const MAX_PENDING_REAPS: usize = 64;
    let tx = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING_REAPS);
        match std::thread::Builder::new().name("pty-failed-reaper".into()).stack_size(32 * 1024).spawn(move || {
            while let Ok(job) = rx.recv() { wait_killed_child(job); }
        }) {
            Ok(_) => Some(tx),
            Err(e) => { eprintln!("litty: cannot start failed-PTY reaper: {e}"); None }
        }
    });
    // The PID cannot be reused before its unique owner has waited for it.
    unsafe { libc::kill(job.pid, libc::SIGKILL); }
    if let Err(job) = handoff_failed_reap(job, tx.as_ref()) {
        // Under resource exhaustion there may be no worker. The child is already
        // killed, so cleanup never uses the normal two-second hangup grace.
        eprintln!("litty: failed-PTY reaper unavailable; collecting terminated child");
        wait_killed_child(job);
    }
}

fn handoff_failed_reap(job: FailedReap, tx: Option<&mpsc::SyncSender<FailedReap>>) -> Result<(), FailedReap> {
    match tx {
        Some(tx) => tx.try_send(job).map_err(|e| match e {
            mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
        }),
        None => Err(job),
    }
}

fn wait_killed_child(job: FailedReap) {
    loop {
        let result = unsafe { libc::waitpid(job.pid, std::ptr::null_mut(), 0) };
        if result >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted { break; }
    }
    #[cfg(test)]
    if let Some(done) = job.done { let _ = done.send(std::thread::current().id()); }
}

/// Reap the shell. Give it a moment to exit on hangup, then SIGKILL so a shell that
/// ignores SIGHUP can never linger as an orphan. Safe to signal `pid` here: it cannot
/// be reused until it has been waited for, and this is the only place that waits.
/// Returns the raw wait status, including the SIGKILL of a child that had to be
/// killed (it let go of the tty but kept running); `None` when `waitpid` failed
/// (not our child). Shells under `login` are not its children: see
/// `reap_login`.
fn reap_child(pid: libc::pid_t) -> Option<libc::c_int> {
    let mut status = 0;
    for _ in 0..40 {
        // SAFETY: plain libc FFI with a valid pointer.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            return Some(status);
        }
        if r != 0 {
            return None; // not our child (ECHILD)
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // SAFETY: plain libc FFI with a valid pointer.
    let r = unsafe {
        libc::kill(pid, libc::SIGKILL);
        libc::waitpid(pid, &mut status, 0)
    };
    (r == pid).then_some(status)
}

/// `reap_child` for a pane whose `pid` may be `login`, then the
/// `kill_orphaned_shells` grace for the shells it leaves behind. They are
/// listed while `login` can still be alive, so a shell it orphans when it is
/// killed or hung up is still found; `recorded` is the `Pty::drop` snapshot
/// taken before the hangup.
fn reap_login(pid: libc::pid_t, login: Option<ProcessIdentity>, recorded: Vec<ProcessIdentity>) -> Option<libc::c_int> {
    let mut shells = login.map(shells_under).unwrap_or_default();
    let status = reap_child(pid);
    for shell in recorded {
        if !shells.contains(&shell) {
            shells.push(shell);
        }
    }
    if !shells.is_empty() {
        kill_orphaned_shells(&shells);
    }
    status
}

/// A shell's `$?` for a raw wait status: the exit code, or 128 + the signal
/// that killed the process.
pub fn exit_code_from_wait_status(status: libc::c_int) -> i32 {
    if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        libc::WEXITSTATUS(status)
    }
}

/// Which processes' directory `Pty::cwd` asks the OS for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CwdQuery {
    /// The foreground group, when it is not the pane's own process.
    foreground: Option<libc::pid_t>,
    pid: libc::pid_t,
    under_login: bool,
}

impl CwdQuery {
    pub fn run(self) -> Option<String> {
        self.foreground.and_then(pid_cwd)
            // The shell's directory, for when the foreground program's cannot be read.
            .or_else(|| pid_cwd(shell_pid(self.pid, self.under_login)))
    }
}

/// The shell's PID: under `login` its direct child (login's own PID until it
/// has forked), else the pane's process.
fn shell_pid(pid: libc::pid_t, under_login: bool) -> libc::pid_t {
    if !under_login {
        return pid;
    }
    child_pids(pid).first().copied().unwrap_or(pid)
}

#[cfg(target_os = "macos")]
pub(crate) fn pid_cwd(pid: libc::pid_t) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let ret = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast::<libc::c_void>(),
            size,
        );
        if ret != size {
            return None;
        }
        if let Some(chunk) = info.pvi_cdir.vip_path.last_mut()
            && let Some(last) = chunk.last_mut() {
                *last = 0;
            }
        let cstr = std::ffi::CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast::<libc::c_char>());
        let s = cstr.to_str().ok()?.to_string();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn pid_cwd(pid: libc::pid_t) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `retry_redriven` over `errnos`, one per attempt (0 succeeds):
    /// the outcome as an errno, the attempts made and the waits asked for.
    fn redrive(errnos: &[i32]) -> (Option<i32>, usize, Vec<u64>) {
        let (mut attempts, mut waits) = (0, Vec::new());
        let result = super::retry_redriven(
            || {
                let errno = errnos[attempts];
                attempts += 1;
                if errno == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(errno)) }
            },
            |wait| waits.push(wait.as_millis() as u64),
        );
        (result.err().and_then(|e| e.raw_os_error()), attempts, waits)
    }

    #[test]
    fn a_redriven_pty_open_is_tried_again() {
        const R: i32 = super::EREDRIVEOPEN;
        assert_eq!(redrive(&[0]), (None, 1, vec![]));
        assert_eq!(redrive(&[R, 0]), (None, 2, vec![1]));
        assert_eq!(redrive(&[R, R, R, 0]), (None, 4, vec![1, 4, 10]));
    }

    #[test]
    fn a_pty_open_that_stays_redriven_gives_up_with_its_error() {
        const R: i32 = super::EREDRIVEOPEN;
        assert_eq!(redrive(&[R; 5]), (Some(R), 4, vec![1, 4, 10]));
    }

    #[test]
    fn other_pty_open_errors_are_reported_at_once() {
        for errno in [libc::EMFILE, libc::ENFILE, libc::ENXIO, libc::ENOMEM, libc::EAGAIN] {
            assert_eq!(redrive(&[errno, 0]), (Some(errno), 1, vec![]));
        }
        assert_eq!(redrive(&[super::EREDRIVEOPEN, libc::EMFILE, 0]), (Some(libc::EMFILE), 2, vec![1]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cached_user_caches_only_a_successful_lookup() {
        let cache = std::sync::OnceLock::new();
        assert_eq!(cached_user(&cache, || None), None);
        assert!(cache.get().is_none(), "a failed lookup must not be cached");
        assert_eq!(cached_user(&cache, || Some("ann".into())), Some("ann".into()));
        assert_eq!(cache.get(), Some(&OsString::from("ann")));
        let ran = std::cell::Cell::new(false);
        let user = cached_user(&cache, || { ran.set(true); Some("bob".into()) });
        assert!(!ran.get(), "a cached name must not run the lookup again");
        assert_eq!(user, Some("ann".into()));
    }

    #[test]
    fn login_identity_missing_only_when_wrapped_without_identity() {
        let id = Some(ProcessIdentity { pid: 1, unique_id: 2 });
        assert!(login_identity_missing(true, None));
        assert!(!login_identity_missing(true, id));
        assert!(!login_identity_missing(false, None));
    }

    #[test]
    fn env_fallback_skips_empty_and_lock_shells() {
        assert_eq!(shell_from_env(Some("/usr/sbin/nologin".into())), None);
        assert_eq!(shell_from_env(Some("/bin/false".into())), None);
        assert_eq!(shell_from_env(Some(String::new())), None);
        assert_eq!(shell_from_env(Some("/bin/zsh".into())), Some("/bin/zsh".into()));
        assert_eq!(shell_from_env(None), None);
    }

    #[test]
    fn the_fallback_warning_escapes_control_characters() {
        assert_eq!(rejected_shell_warning("/x\x1b]0;pwned\x07", "/bin/bash", None),
            "litty: SHELL=/x\\u{1b}]0;pwned\\u{7} cannot be executed; starting /bin/bash");
        assert_eq!(rejected_shell_warning("/x", "/bin/bash", Some("Permission denied (os error 13)")),
            "litty: SHELL=/x cannot be executed: Permission denied (os error 13); starting /bin/bash");
    }

    #[test]
    fn the_fallback_warning_names_an_account_lock_shell() {
        assert_eq!(rejected_shell_warning("/usr/sbin/nologin", "/bin/bash", None),
            "litty: SHELL=/usr/sbin/nologin locks the account; starting /bin/bash");
        assert_eq!(rejected_shell_warning("/usr/sbin/nologin", "/bin/bash", Some("Permission denied (os error 13)")),
            "litty: SHELL=/usr/sbin/nologin locks the account; starting /bin/bash");
    }

    #[test]
    fn an_executable_shell_env_is_used_as_given() {
        let c = resolve_shell(Some("/usr/bin/fish"), Some("/bin/bash"), |_| true);
        assert_eq!(c.path, "/usr/bin/fish");
        assert_eq!(c.rejected, None);
    }

    #[test]
    fn an_unusable_shell_env_falls_back_to_the_login_shell_and_is_reported() {
        let ok = |p: &str| p != "/nonexistent/shell";
        let c = resolve_shell(Some("/nonexistent/shell"), Some("/bin/bash"), ok);
        assert_eq!(c.path, "/bin/bash");
        assert_eq!(c.rejected.as_deref(), Some("/nonexistent/shell"));
    }

    #[test]
    fn without_usable_shells_bin_sh_is_last() {
        let only_sh = |p: &str| p == "/bin/sh";
        let c = resolve_shell(Some("zsh"), Some("/missing"), only_sh);
        assert_eq!(c.path, "/bin/sh");
        assert_eq!(c.rejected.as_deref(), Some("zsh"));
    }

    #[test]
    fn an_unset_shell_env_keeps_the_platform_default_silently() {
        // Unchanged from before the fix: the default wins over passwd.
        let c = resolve_shell(None, Some("/usr/bin/zsh"), |_| true);
        assert_eq!(c.path, DEFAULT_SHELL);
        assert_eq!(c.rejected, None);
        let c = resolve_shell(Some(""), Some("/usr/bin/zsh"), |_| true);
        assert_eq!(c.path, DEFAULT_SHELL);
        assert_eq!(c.rejected, None);
        // Only a missing default falls through to the login shell.
        let c = resolve_shell(None, Some("/usr/bin/zsh"), |p| p != DEFAULT_SHELL);
        assert_eq!(c.path, "/usr/bin/zsh");
        assert_eq!(c.rejected, None);
    }

    #[test]
    fn an_account_lock_login_shell_is_skipped() {
        let ok = |p: &str| p != "/nonexistent/shell";
        for lock in ["/usr/sbin/nologin", "/sbin/nologin", "/bin/false", "/usr/bin/false"] {
            let c = resolve_shell(Some("/nonexistent/shell"), Some(lock), ok);
            assert_eq!(c.path, DEFAULT_SHELL, "{lock}");
            assert_eq!(c.rejected.as_deref(), Some("/nonexistent/shell"));
        }
    }

    #[test]
    fn an_account_lock_shell_env_is_rejected_and_reported() {
        let c = resolve_shell(Some("/usr/sbin/nologin"), Some("/usr/bin/zsh"), |_| true);
        assert_eq!(c.path, "/usr/bin/zsh");
        assert_eq!(c.rejected.as_deref(), Some("/usr/sbin/nologin"));
    }

    #[test]
    fn only_exact_account_lock_names_count() {
        assert!(is_account_lock_shell("/usr/sbin/nologin"));
        assert!(is_account_lock_shell("/bin/false"));
        assert!(!is_account_lock_shell("/usr/bin/falsehood"));
        assert!(!is_account_lock_shell("/opt/nologin-tools/bash"));
        assert!(!is_account_lock_shell("/bin/bash"));
    }

    #[test]
    fn executable_check_needs_an_absolute_runnable_file() {
        assert!(is_executable_file("/bin/sh"));
        assert!(!is_executable_file("sh"));
        assert!(!is_executable_file("/"));
        assert!(!is_executable_file("/nonexistent/shell"));
    }

    #[test]
    fn extra_env_replaces_an_inherited_variable() {
        // `/usr/bin/env` prints every copy (a shell would dedupe them), and
        // HOME is always inherited, so a missing filter shows two lines.
        // Upper bound on display rows: each variable takes one row per 200
        // columns (a tab expands to at most 8), plus one per embedded newline
        // (bash `BASH_FUNC_*%%` exports), plus slack for the trailing newline.
        let rows = 16 + std::env::vars().map(|(k, v)| {
            let width = k.len() + 1 + v.len() + 7 * v.matches('\t').count();
            1 + width / 200 + v.matches('\n').count()
        }).sum::<usize>();
        let rows = u16::try_from(rows).expect("environment fits a u16 grid");
        let pty = Pty::spawn_program("/usr/bin/env", &["env"], &[("HOME", "/litty-test-home")], (200, rows), (8, 16))
            .expect("spawn env");
        let grid = Arc::new(Mutex::new(Grid::new(200, rows as usize)));
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(grid.clone(), || {}, move |_| { let _ = tx.send(()); }).expect("spawn reader");
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("env exits");
        let g = grid.lock();
        let rows: Vec<String> = (0..rows as usize).map(|r| g.display_row(r).iter()
            .map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect::<String>()
            .trim_end().to_string()).collect();
        let homes: Vec<&String> = rows.iter().filter(|r| r.starts_with("HOME=")).collect();
        assert_eq!(homes, vec!["HOME=/litty-test-home"], "{rows:#?}");
    }

    fn shutdown_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn input_backpressure_is_visible_atomic_and_recovers_in_order() {
        let (tx, rx) = mpsc::sync_channel(2);
        try_write(&tx, b"first").unwrap();
        try_write(&tx, b"second").unwrap();
        let rejected = b"a paste longer than inline storage";
        assert_eq!(try_write(&tx, rejected).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(rx.recv().unwrap().as_slice(), b"first");
        try_write(&tx, rejected).unwrap();
        assert_eq!(rx.recv().unwrap().as_slice(), b"second");
        assert_eq!(rx.recv().unwrap().as_slice(), rejected);
        drop(rx);
        assert_eq!(try_write(&tx, b"closed").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn protocol_reply_retries_stalled_queue_and_shutdown_cancels_wait() {
        let (shutdown, close) = shutdown_pipe();
        let (tx, rx) = mpsc::sync_channel(2);
        try_write(&tx, b"input1").unwrap();
        try_write(&tx, b"input2").unwrap();
        let (done_tx, done) = mpsc::channel();
        let producer = tx.clone();
        let worker = std::thread::spawn(move || {
            let result = queue_reply(&producer, WritePayload::from_slice(b"\x1b[1;1R"), shutdown.as_raw_fd());
            done_tx.send(result).unwrap();
        });
        assert!(done.recv_timeout(std::time::Duration::from_millis(20)).is_err());
        assert_eq!(rx.recv().unwrap().as_slice(), b"input1");
        assert_eq!(rx.recv().unwrap().as_slice(), b"input2");
        done.recv_timeout(std::time::Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(rx.recv().unwrap().as_slice(), b"\x1b[1;1R");
        worker.join().unwrap();
        drop(close);
        let (shutdown, close) = shutdown_pipe();
        let (tx, _rx) = mpsc::sync_channel(1);
        try_write(&tx, b"stalled").unwrap();
        let worker = std::thread::spawn(move || queue_reply(&tx, WritePayload::from_slice(b"reply"), shutdown.as_raw_fd()));
        drop(close);
        assert_eq!(worker.join().unwrap().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn short_replies_reuse_the_reply_buffer_without_allocating() {
        let (shutdown, _close) = shutdown_pipe();
        let (tx, rx) = mpsc::sync_channel(4);
        let mut reply: Vec<u8> = Vec::with_capacity(256);
        let mut send = || {
            reply.extend_from_slice(b"\x1b[1;1R");
            queue_reply_buffer(&tx, &mut reply, shutdown.as_raw_fd()).unwrap();
        };
        send();
        assert_eq!(crate::test_alloc::allocations(&mut send), 0);
        assert!(reply.is_empty());
        assert_eq!(rx.recv().unwrap().as_slice(), b"\x1b[1;1R");
        assert_eq!(rx.recv().unwrap().as_slice(), b"\x1b[1;1R");
    }

    #[test]
    fn long_replies_are_sent_whole_and_the_buffer_is_emptied() {
        let (shutdown, _close) = shutdown_pipe();
        let (tx, rx) = mpsc::sync_channel(1);
        let long = b"\x1bP>|litty 0.10.0 (a reply longer than fifteen bytes)\x1b\\";
        let mut reply = long.to_vec();
        queue_reply_buffer(&tx, &mut reply, shutdown.as_raw_fd()).unwrap();
        assert!(reply.is_empty());
        assert_eq!(rx.recv().unwrap().as_slice(), long);
    }

    #[test]
    fn image_jobs_release_grid_lock_and_preserve_stream_order() {
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let mut parser = vte::Parser::new();
        let mut reply = Vec::new();
        let mut jobs = 0;
        // The final chunk intentionally omits the placement keys. They must be
        // carried from the first chunk through decode and application.
        let stream = b"\x1b_Ga=T,i=7,f=32,s=1,v=1,c=3,r=2,C=1,m=1;AAAA\x1b\\\x1b_Gm=0;AA==\x1b\\\x1bP0;1q#1~\x1b\\Z";
        feed_output(&grid, &mut parser, stream, &mut reply, |job| {
            jobs += 1;
            let other = Arc::clone(&grid);
            std::thread::spawn(move || {
                let g = other.try_lock().expect("UI can acquire grid during image work");
                assert_ne!(g.display_row(0)[0].codepoint, b'Z' as u32, "following text must wait");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }).join().unwrap();
            job.decode()
        });
        assert_eq!(jobs, 2);
        let g = grid.lock();
        assert!(g.graphics.image(7).is_some());
        let placement = g.graphics.placements.iter().find(|p| p.image_id == 7).unwrap();
        assert_eq!((placement.cols, placement.rows), (3, 2));
        assert!(reply.windows(6).any(|b| b == b"i=7;OK"));
        assert!(g.display_row(1).iter().any(|c| c.codepoint == b'Z' as u32));
    }

    /// Each `a=c` may walk a whole image (up to 4096x4096), and hundreds fit in
    /// one 8 KB chunk: the reader must release the grid between them, or
    /// hostile output freezes the UI thread waiting for the lock.
    #[test]
    fn kitty_compositions_release_the_grid_lock_one_by_one() {
        const COMPOSITIONS: usize = 8;
        // A 9x1 image, red at x=0. Command `k` copies that pixel to x=k, so the
        // number of red pixels tells how many compositions have been applied.
        let applied = |g: &Grid| g.graphics.image(1).map_or(0, |i| i.rgba.chunks(4).skip(1).filter(|p| p[0] == 255).count());
        let mut stream = format!("\x1b_Ga=t,i=1,f=32,s=9,v=1;/wAA/wAA{}\x1b\\", "AAAA".repeat(10));
        for x in 1..=COMPOSITIONS {
            stream.push_str(&format!("\x1b_Ga=c,i=1,r=1,c=1,X=0,x={x},w=1,h=1,C=1\x1b\\"));
        }
        assert!(stream.len() <= 8192, "one PTY feed chunk");
        let grid = Mutex::new(Grid::new(80, 24));
        let (mut seen, mut most_per_hold) = (0, 0);
        let mut reply = Vec::new();
        feed_output(&grid, &mut vte::Parser::new(), stream.as_bytes(), &mut reply, |job| {
            let now = applied(&grid.try_lock().expect("grid is free during image work"));
            most_per_hold = most_per_hold.max(now - seen);
            seen = now;
            job.decode()
        });
        let total = applied(&grid.lock());
        most_per_hold = most_per_hold.max(total - seen);
        assert_eq!(total, COMPOSITIONS, "every composition is applied");
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=1;OK\x1b\\".repeat(COMPOSITIONS + 1));
        assert!(most_per_hold <= 1, "{most_per_hold} compositions ran under one grid lock hold");
    }

    #[test]
    fn kitty_decodes_are_deferred_and_ui_clear_cancels_inflight_image() {
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let mut parser = vte::Parser::new();
        let mut reply = Vec::new();
        // One red RGBA pixel, base64.
        let stream = "\x1b_Ga=T,i=8,f=32,s=1,v=1,C=1;/wAA/w==\x1b\\";
        feed_output(&grid, &mut parser, stream.as_bytes(), &mut reply, |job| {
            // Emulate a slow decode at the decode boundary. The UI can
            // still acquire its guard while the reader is stalled here.
            let other = Arc::clone(&grid);
            let ui = std::thread::spawn(move || {
                assert!(other.try_lock().is_some());
            });
            std::thread::sleep(std::time::Duration::from_millis(20));
            ui.join().unwrap();
            job.decode()
        });
        assert_eq!(&*grid.lock().graphics.image(8).unwrap().rgba, &[255, 0, 0, 255]);
        assert!(String::from_utf8_lossy(&reply).contains("i=8;OK"));
        reply.clear();
        // A refused file medium must still pass through the unlocked job,
        // returning exactly the same protocol error as synchronous decoding.
        feed_output(&grid, &mut parser, b"\x1b_Ga=t,t=f,i=9,f=32,s=1,v=1;L2V0Yy9wYXNzd2Q=\x1b\\", &mut reply, |job| {
            assert!(grid.try_lock().is_some());
            job.decode()
        });
        assert!(String::from_utf8_lossy(&reply).contains("i=9;EINVAL:unsupported transmission medium"));
        assert!(grid.lock().graphics.image(9).is_none());
        reply.clear();
        feed_output(&grid, &mut parser, b"\x1b_Ga=T,i=10,f=32,s=1,v=1;AAAAAA==\x1b\\", &mut reply, |job| {
            grid.lock().clear_screen_and_history();
            job.decode()
        });
        assert!(grid.lock().graphics.image(10).is_none());
        assert!(reply.is_empty());
    }

    #[test]
    fn ui_clear_cancels_an_inflight_kitty_composition() {
        for cmd in ["a=c,i=1,r=1,c=1,x=1,w=1,h=1", "a=f,i=1,r=1,f=32,s=1,v=1,x=1;/wAA/w=="] {
            let grid = Mutex::new(Grid::new(80, 24));
            let mut parser = vte::Parser::new();
            let mut reply = Vec::new();
            // A red pixel, then a transparent one; the command paints it red.
            feed_output(&grid, &mut parser, b"\x1b_Ga=t,i=1,q=2,f=32,s=2,v=1;/wAA/wAAAAA=\x1b\\", &mut reply, |job| job.decode());
            let image = Arc::clone(&grid.lock().graphics.image(1).unwrap().rgba);
            let mut jobs = 0;
            feed_output(&grid, &mut parser, format!("\x1b_G{cmd}\x1b\\Z").as_bytes(), &mut reply, |job| {
                jobs += 1;
                let result = job.decode();
                grid.lock().clear_screen_and_history();
                result
            });
            assert_eq!(jobs, 1, "{cmd}");
            assert!(reply.is_empty(), "{cmd}");
            let g = grid.lock();
            assert!(g.graphics.image(1).is_none_or(|i| Arc::ptr_eq(&i.rgba, &image)), "{cmd}: the cancelled frame was stored");
            assert_eq!(g.display_row(0)[0].codepoint, b'Z' as u32, "{cmd}: parsing goes on");
        }
    }

    #[test]
    fn an_image_upload_that_stops_is_freed_without_further_output() {
        let grid = Arc::new(Mutex::new(Grid::new(20, 3)));
        let mut parser = vte::Parser::new();
        feed_output(&grid, &mut parser, b"\x1b_Ga=t,i=7,f=24,s=1,v=1,m=1;/w\x1b\\", &mut Vec::new(), |job| job.decode());
        // Its sender has been quiet for almost the whole time it gets.
        assert!(grid.lock().graphics.age_transfer(std::time::Duration::from_millis(4_900)));

        let (output, child) = std::os::unix::net::UnixStream::pair().unwrap();
        let (shutdown, _open) = std::os::unix::net::UnixStream::pair().unwrap();
        let waiting = Arc::clone(&grid);
        let reader = std::thread::spawn(move || wait_output(output.as_raw_fd(), shutdown.as_raw_fd(), &waiting));
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while grid.lock().graphics.age_transfer(std::time::Duration::ZERO) && std::time::Instant::now() < give_up {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let freed = !grid.lock().graphics.age_transfer(std::time::Duration::ZERO);
        // The reader still waits for output, which ends the wait.
        assert!(!reader.is_finished());
        io::Write::write_all(&mut &child, b"$ ").unwrap();
        assert!(reader.join().unwrap(), "output ends the wait");
        assert!(freed, "the chunks are kept until the next image command");
    }

    #[test]
    fn failed_reader_reap_handoff_is_bounded_nonblocking_and_keeps_ownership_on_error() {
        let job = |pid| FailedReap { pid, done: None };
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(handoff_failed_reap(job(123), Some(&tx)).is_ok());
        assert_eq!(handoff_failed_reap(job(456), Some(&tx)).unwrap_err().pid, 456);
        assert_eq!(rx.recv().unwrap().pid, 123);
        assert!(handoff_failed_reap(job(456), Some(&tx)).is_ok());
        assert_eq!(rx.recv().unwrap().pid, 456);
        drop(rx);
        assert_eq!(handoff_failed_reap(job(789), Some(&tx)).unwrap_err().pid, 789);
        assert_eq!(handoff_failed_reap(job(789), None).unwrap_err().pid, 789);
    }

    #[test]
    fn reader_setup_failure_leaves_live_child_owned_by_pty() {
        for fail_dup in [true, false] {
            let pty = Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
            let pid = pty.pid;
            let error = pty.spawn_reader_using(
                Arc::new(Mutex::new(Grid::new(80, 24))), || {}, |_| {},
                OutputBatching::DEFAULT,
                |fd| if fail_dup { Err(io::Error::from_raw_os_error(libc::EMFILE)) } else { dup_cloexec(fd) },
                |_| Err(io::Error::from_raw_os_error(libc::EAGAIN)),
            ).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(if fail_dup { libc::EMFILE } else { libc::EAGAIN }));
            assert!(!pty.reaper.reader_spawned.load(std::sync::atomic::Ordering::SeqCst));
            // No elapsed-time assertion: a failed setup must not kill or wait for
            // the still-owned shell while its master descriptor remains open.
            assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) }, 0);
            let (done, reaped) = mpsc::channel();
            *pty.reaper.failure_reaped.lock() = Some(done);
            let caller = std::thread::current().id();
            drop(pty);
            assert_ne!(reaped.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), caller,
                "failed caller cleanup must wait on the reaper worker, not the UI thread");
            assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
        }
    }

    #[test]
    fn dropping_pty_before_spawn_reader_reaps_the_shell() {
        let pty = spawn_hermetic_login_shell();
        let pid = pty.pid;
        drop(pty);
        let mut status = 0;
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        assert_eq!(r, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }

    #[test]
    fn dropping_pty_never_blocks_and_reaps_the_shell() {
        // Long enough for any load; a hung step fails the test, not the run.
        const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(60);
        // The child never reads its input, so a `write` that waits for the
        // child cannot return. Raw mode: a cooked tty would drop the excess
        // instead of pushing back.
        let script = "stty raw -echo; printf %s%s REA DY; exec sleep 600";
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (80, 24), (8, 16)).expect("spawn sh");
        let pid = pty.pid;
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let (output_tx, output) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        pty.spawn_reader(grid, move || {
            let ready = notify_grid.lock().display_row(0).iter().take(5).map(|c| c.codepoint).eq("READY".chars().map(u32::from));
            if ready { let _ = output_tx.send(()); }
        }, move |_| {
            let _ = tx.send(());
        })
        .expect("spawn reader");
        output.recv_timeout(GIVE_UP).expect("the child is in raw mode");

        // Far more than the kernel PTY buffer: must be queued, not block the caller.
        let (written_tx, written) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = pty.write(&vec![b'x'; 4 << 20]);
            let _ = written_tx.send((pty, result));
        });
        let Ok((pty, result)) = written.recv_timeout(GIVE_UP) else {
            // SAFETY: plain FFI; the child is ours and not yet reaped.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("write blocked on a child which does not read");
        };
        result.unwrap();

        drop(pty);
        rx.recv_timeout(GIVE_UP).expect("reader thread exits");
        // Reaped: the pid no longer exists as our child (not even as a zombie).
        let r = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        assert_eq!(r, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }

    /// The text of the first rows, for a script that starts a job (`set -m`).
    /// Its output is not always on row 0: bash calls `setpgid` for the job in
    /// both the parent and the child, and macOS now and then fails one of two
    /// such calls at once. bash then prints "child setpgid (...): Operation not
    /// permitted" on a line of its own first, and the job runs as usual.
    fn first_rows(g: &Grid) -> String {
        (0..3).flat_map(|r| g.display_row(r)).filter_map(|c| char::from_u32(c.codepoint)).collect()
    }

    /// Whether a frame with `text` arrives within ten seconds.
    fn frame_shows(frames: &mpsc::Receiver<String>, text: &str) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while let Ok(frame) = frames.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            if frame.contains(text) { return true; }
        }
        false
    }

    #[test]
    fn resignal_winch_reaches_the_foreground_program() {
        // With job control (`set -m`) the inner shell is the foreground job in a
        // process group of its own, like vim started from an interactive shell; the
        // outer shell, `self.pid`, leaves SIGWINCH at its default (ignore).
        let script = "set -m; sh -c \"trap 'printf %s%s WIN CHED' WINCH; printf %s%s REA DY; while :; do sleep 0.02; done\"";
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (80, 24), (8, 16)).expect("spawn sh");
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        pty.spawn_reader(grid, move || {
            let _ = tx.send(first_rows(&notify_grid.lock()));
        }, |_| {})
        .expect("spawn reader");
        assert!(frame_shows(&rx, "READY"), "the script never installed its trap");
        pty.resignal_winch();
        assert!(frame_shows(&rx, "WINCHED"), "SIGWINCH delivered without a size change");
    }

    #[test]
    fn a_redraw_after_a_resize_is_shown_whole_not_half_drawn() {
        // Like htop on SIGWINCH: clear and redraw the screen in more than one
        // write. The gap (a `sleep`) stands in for the pauses between its
        // flushes; the test widens the batching so load cannot outlast it.
        let script = "set -m; sh -c \"trap 'printf %s%s TO P; sleep 0.2; printf %s%s BOT TOM' WINCH; printf %s%s REA DY; while :; do sleep 0.02; done\"";
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (80, 24), (8, 16)).expect("spawn sh");
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        let batching = OutputBatching { redraw_idle_ms: 2000, redraw_max_ms: 5000 };
        pty.spawn_reader_using(grid, move || {
            let _ = tx.send(first_rows(&notify_grid.lock()));
        }, |_| {}, batching, dup_cloexec, |task| std::thread::Builder::new().spawn(task))
        .expect("spawn reader");
        assert!(frame_shows(&rx, "READY"), "the script never installed its trap");
        pty.resize(100, 30, 8, 16);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut frames = Vec::new();
        while let Ok(row) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            let done = row.contains("BOTTOM");
            frames.push(row);
            if done { break; }
        }
        assert!(frames.last().is_some_and(|row| row.contains("BOTTOM")), "the redraw never finished: {frames:?}");
        assert!(!frames.iter().any(|row| row.contains("TOP") && !row.contains("BOTTOM")),
            "a frame showed the redraw half done: {frames:?}");
    }

    #[test]
    fn a_half_done_redraw_after_a_resize_holds_frames() {
        half_done_redraw_holds_frames(|pty| pty.resize(100, 30, 8, 16));
    }

    #[test]
    fn a_half_done_redraw_after_a_resignal_holds_frames() {
        half_done_redraw_holds_frames(Pty::resignal_winch);
    }

    fn half_done_redraw_holds_frames(signal: impl FnOnce(&Pty)) {
        // Frames not driven by the reader (the next Resized of a drag) look at
        // the grid directly: while it holds the redraw half done, it says so.
        let script = "set -m; sh -c \"trap 'printf %s%s TO P; sleep 0.2; printf %s%s BOT TOM' WINCH; printf %s%s REA DY; while :; do sleep 0.02; done\"";
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", script], &[], (80, 24), (8, 16)).expect("spawn sh");
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        let batching = OutputBatching { redraw_idle_ms: 2000, redraw_max_ms: 5000 };
        pty.spawn_reader_using(grid.clone(), move || { let _ = tx.send(first_rows(&notify_grid.lock())); },
            |_| {}, batching, dup_cloexec, |task| std::thread::Builder::new().spawn(task))
        .expect("spawn reader");
        assert!(frame_shows(&rx, "READY"), "the script never installed its trap");
        signal(&pty);
        // Watch the grid as a frame would until the redraw completes.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (mut saw_half_done, mut unheld) = (false, Vec::new());
        loop {
            let g = grid.lock();
            let text = first_rows(&g);
            if text.contains("BOTTOM") {
                break;
            }
            if text.contains("TOP") {
                saw_half_done = true;
                if !g.holding_redraw { unheld.push(text); }
            }
            drop(g);
            assert!(std::time::Instant::now() < until, "the redraw never finished");
            std::thread::yield_now();
        }
        assert!(saw_half_done, "the test never observed the half-done redraw");
        assert!(unheld.is_empty(), "a half-done redraw was drawable: {unheld:?}");
        // The reader lets go once the batch ends, before it wakes the renderer.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while let Ok(text) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            if text.contains("BOTTOM") { break; }
        }
        assert!(!grid.lock().holding_redraw, "the hold outlived the redraw");
    }

    /// An executable `$SHELL` script with `body`, removed on drop.
    struct ShellScript(std::path::PathBuf);
    impl ShellScript {
        fn new(name: &str, body: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            // Next to the test binary: the kernel already executes from there,
            // so a `noexec` `/tmp` cannot fail the exec-fallback preconditions.
            let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
            let path = dir.join(format!("litty-shell-{name}-{}", std::process::id()));
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self(path)
        }
        fn path(&self) -> &str { self.0.to_str().unwrap() }
    }
    impl Drop for ShellScript {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_file(&self.0) { eprintln!("shell script fixture cleanup failed: {}", error.kind()); }
        }
    }

    #[test]
    fn shell_script_fixture_lives_next_to_the_test_binary() {
        let script = ShellScript::new("location", "#!/bin/sh\nexit 0\n");
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(script.0.parent(), Some(exe_dir.as_path()), "a noexec /tmp must not matter: {}", script.path());
        assert!(is_executable_file(script.path()));
    }

    #[test]
    fn an_account_lock_shell_env_still_consults_the_login_shell() {
        use std::os::unix::fs::PermissionsExt;
        // An executable named `nologin` next to the test binary, so the
        // pre-check sees a runnable file whatever the host has installed.
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("litty-lock-{}", std::process::id()));
        struct RemoveDir(std::path::PathBuf);
        impl Drop for RemoveDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
        std::fs::create_dir_all(&dir).unwrap();
        let _remove = RemoveDir(dir.clone());
        let lock = dir.join("nologin");
        std::fs::write(&lock, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o755)).unwrap();
        let lock = lock.to_str().unwrap().to_string();
        // A distinct passwd shell, so a skipped lookup cannot end at the
        // `/bin/sh` last resort and still pass.
        let login = dir.join("login");
        std::fs::write(&login, "#!/bin/sh\nexec /bin/sh\n").unwrap();
        std::fs::set_permissions(&login, std::fs::Permissions::from_mode(0o755)).unwrap();
        let login = login.to_str().unwrap().to_string();
        let mut warning = None;
        let (pty, shell) = Pty::spawn_first_shell(Some(&lock), || Some(login.clone()), &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, None, |w| warning = Some(w)).expect("spawn a shell");
        pty.write(b"exit\r").ok();
        assert_eq!(shell, login, "the passwd shell must be consulted");
        assert_eq!(warning.as_deref(), Some(format!("litty: SHELL={lock} locks the account; starting {login}").as_str()));
    }

    /// A pane running a login `/bin/sh` through the production spawn path,
    /// without the host's `$SHELL` or startup files.
    fn spawn_hermetic_login_shell() -> Pty {
        Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16), None, None, false, None, |_| {})
            .expect("spawn /bin/sh").0
    }

    /// Spawns `script` as `$SHELL` with `/bin/sh` as the login shell and
    /// returns the warning and whether the pane printed the `SHELL` it got.
    fn shell_exec_fallback(script: &ShellScript) -> (Option<String>, bool) {
        assert!(is_executable_file(script.path()), "the pre-check must pass so only exec fails");
        let mut warning = None;
        let (pty, _) = Pty::spawn_first_shell(Some(script.path()), || Some("/bin/sh".into()), &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, None, |w| warning = Some(w)).expect("spawn a shell");
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'ran%s:%s\\n' '' \"$SHELL\"\r").ok();
        let found = pty_output_contains(&pty, b"ran:/bin/sh");
        pty.write(b"exit\r").ok();
        (warning, found)
    }

    /// The passwd lookup (NSS, maybe LDAP) runs only when the first choice
    /// cannot run: `$SHELL` when set, else the default shell.
    #[test]
    fn the_passwd_shell_is_looked_up_only_when_the_first_choice_cannot_run() {
        let lookups = std::cell::Cell::new(0);
        let start = |env_shell: Option<&str>| {
            lookups.set(0);
            let (pty, shell) = Pty::spawn_first_shell(env_shell, || { lookups.set(lookups.get() + 1); Some("/bin/sh".into()) },
                &HERMETIC_LOGIN_ENV, (80, 24), (8, 16), None, None, false, None, |_| {}).expect("spawn a shell");
            pty.write(b"exit\r").ok();
            (shell, lookups.get())
        };
        assert_eq!(start(Some("/bin/sh")), ("/bin/sh".to_string(), 0), "a runnable $SHELL needs no lookup");
        assert_eq!(start(Some("/nonexistent/shell")), ("/bin/sh".to_string(), 1), "an unusable $SHELL falls back to passwd");
        let default_runs = is_executable_file(DEFAULT_SHELL);
        let (shell, unset_lookups) = start(None);
        assert_eq!(unset_lookups, usize::from(!default_runs), "an unset $SHELL looks up passwd only without {DEFAULT_SHELL}");
        assert_eq!(shell, if default_runs { DEFAULT_SHELL } else { "/bin/sh" });
    }

    /// Reads the pane (without a reader thread) until `wanted` shows up, for up to 10 s.
    fn pty_output_contains(pty: &Pty, wanted: &[u8]) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut captured = Vec::new();
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            let mut poll = libc::pollfd { fd: pty.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1) as i32) } <= 0 { break; }
            let mut bytes = [0; 256];
            let read = unsafe { libc::read(pty.master.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock { continue; }
            if read <= 0 { break; }
            captured.extend_from_slice(&bytes[..read as usize]);
            if captured.windows(wanted.len()).any(|text| text == wanted) { return true; }
        }
        false
    }

    #[test]
    fn a_lenient_spawn_keeps_its_shell_when_the_exec_status_times_out() {
        let timed_out = io::Error::new(io::ErrorKind::TimedOut, "shell setup timed out");
        assert!(!exec_wait_fails_spawn(&timed_out, false), "lenient: the shell may still be starting");
        assert!(exec_wait_fails_spawn(&timed_out, true), "strict keeps its timeout");
        // A reported exec failure always ends the spawn, even one whose errno is ETIMEDOUT.
        for errno in [libc::ENOEXEC, libc::ETIMEDOUT] {
            let error = io::Error::from_raw_os_error(errno);
            let failed = io::Error::new(error.kind(), ExecFailed(error));
            assert!(exec_wait_fails_spawn(&failed, false), "errno {errno}");
            assert!(exec_wait_fails_spawn(&failed, true), "errno {errno}");
        }
        let incomplete = io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete shell setup error");
        assert!(exec_wait_fails_spawn(&incomplete, false));
    }

    #[test]
    fn a_shell_without_a_shebang_falls_back_when_exec_fails() {
        let script = ShellScript::new("no-shebang", "echo never\n");
        let (warning, ran) = shell_exec_fallback(&script);
        assert!(ran, "the fallback shell must run in the pane");
        let warning = warning.expect("the exec failure must be reported");
        assert!(warning.starts_with(&format!("litty: SHELL={} cannot be executed", script.path())), "{warning}");
        assert!(warning.ends_with("; starting /bin/sh"), "{warning}");
        assert!(warning.contains(&io::Error::from_raw_os_error(libc::ENOEXEC).to_string()), "{warning}");
    }

    #[test]
    fn a_shell_with_a_missing_interpreter_falls_back_when_exec_fails() {
        let script = ShellScript::new("missing-interpreter", "#!/nonexistent/interp\n");
        let (warning, ran) = shell_exec_fallback(&script);
        assert!(ran, "the fallback shell must run in the pane");
        let warning = warning.expect("the exec failure must be reported");
        assert!(warning.starts_with(&format!("litty: SHELL={} cannot be executed", script.path())), "{warning}");
        assert!(warning.ends_with("; starting /bin/sh"), "{warning}");
        assert!(warning.contains(&io::Error::from_raw_os_error(libc::ENOENT).to_string()), "{warning}");
    }

    /// The exec-fallback tests start a login `/bin/sh`, which runs `$ENV` and
    /// `$HOME/.profile`; a host startup file that exits must not fail them.
    #[test]
    fn exec_fallback_tests_ignore_the_host_env_and_profile() {
        let dir = std::env::temp_dir().join(format!("litty-hostile-login-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env_file = dir.join("env.sh");
        std::fs::write(&env_file, "exit 0\n").unwrap();
        std::fs::write(dir.join(".profile"), "exit 0\n").unwrap();
        let mut failed = Vec::new();
        for test in ["a_shell_without_a_shebang_falls_back_when_exec_fails", "a_shell_with_a_missing_interpreter_falls_back_when_exec_fails",
            "shell_spawn_closes_inherited_fds"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("terminal::pty::tests::{test}"), "--test-threads=1"])
                // POSIX `sh` runs `$ENV` as a login shell too.
                .env("SHELL", "/bin/sh")
                .env("ENV", &env_file)
                .env("HOME", &dir)
                .output().unwrap();
            let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
            if !output.status.success() || !ran { failed.push(test); }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "failed with a host ENV and .profile that exit: {failed:?}");
    }

    /// Spawns a non-login POSIX `/bin/sh`, which reads only `$ENV`; `ENV` is
    /// passed empty, so a host `ENV` never runs a startup file, and tests that
    /// type into it do not depend on `$SHELL`, `HOME` or `ENV` (ISSUE-012).
    /// Its history stays out of the host's home.
    fn spawn_test_shell() -> Pty {
        Pty::spawn_program("/bin/sh", &["sh"], &HERMETIC_LOGIN_ENV, (80, 24), (8, 16)).expect("spawn /bin/sh")
    }

    #[test]
    fn test_shell_gets_an_empty_env_so_no_startup_file_runs() {
        let pty = spawn_test_shell();
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let screen = |g: &Grid| -> String {
            let row = |r: usize| -> String { g.display_row(r).iter().map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect() };
            (0..24).map(|r| row(r).trim_end().to_string()).collect::<Vec<_>>().join("\n")
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        pty.spawn_reader(grid, move || {
            let _ = tx.send(screen(&notify_grid.lock()));
        }, |_| {})
        .expect("spawn reader");
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'env%s=[%s]\\n' '' \"${ENV-unset}\"\r").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut last = String::new();
        while let Ok(text) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            let done = text.contains("env=[");
            last = text;
            if done {
                break;
            }
        }
        assert!(last.contains("env=[]"), "the test shell must get ENV set and empty:\n{last}");
    }

    #[test]
    fn a_test_shell_never_gets_the_developers_home() {
        let spawned = Pty::spawn_in(80, 24, 8, 16, None, None).expect("spawn $SHELL");
        for pty in [spawned, spawn_test_shell()] {
            // `%s` keeps the marker out of the echoed command line.
            pty.write(b"printf 'home%s=[%s]\\n' '' \"$HOME\"\r").unwrap();
            assert!(pty_output_contains(&pty, b"home=[/nonexistent/litty-test-home]"));
            pty.write(b"exit\r").ok();
        }
    }

    #[test]
    fn shell_exit_is_reported_and_reaped() {
        let pty = spawn_test_shell();
        let pid = pty.pid;
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, move |_| {
            let _ = tx.send(());
        })
        .expect("spawn reader");
        pty.write(b"exit\r").unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("on_exit fires");
        let r = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        assert_eq!(r, -1);
        drop(pty);
    }

    #[test]
    fn output_after_enter_is_not_held_back_waiting_for_the_prompt() {
        let pty = spawn_test_shell();
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let screen = |g: &Grid| -> String {
            let row = |r: usize| -> String { g.display_row(r).iter().map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' ')).collect() };
            (0..24).map(|r| row(r).trim_end().to_string()).collect::<Vec<_>>().join("\n")
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        pty.spawn_reader(grid, move || {
            let _ = tx.send(screen(&notify_grid.lock()));
        }, |_| {})
        .expect("spawn reader");

        // Let the shell finish starting up before typing.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        while rx.try_recv().is_ok() {}
        // Like zsh after Enter: bracketed paste goes off, a newline is echoed, and the
        // prompt follows once its precmd finishes (10ms here; agnoster's git status
        // takes 40-200ms). `%s%s` keeps the markers out of the echoed command line.
        pty.write(b"printf '\\033[?2004h'; sleep 0.3; printf '\\033[?2004l\\r\\n%s%s' AF TER; sleep 0.01; printf '%s%s' PRO MPT\r").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut frames = Vec::new();
        while let Ok(text) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            let done = text.contains("PROMPT");
            frames.push(text);
            if done {
                break;
            }
        }
        assert!(frames.last().is_some_and(|t| t.contains("PROMPT")), "prompt never arrived");
        assert!(
            frames.iter().any(|t| t.contains("AFTER") && !t.contains("PROMPT")),
            "the newline after Enter was only shown together with the prompt"
        );
    }

    #[test]
    fn shell_spawn_closes_inherited_fds() {
        let mut pipe_fds = [-1; 2];
        unsafe {
            assert_eq!(libc::pipe(pipe_fds.as_mut_ptr()), 0);
        }

        let pty = spawn_hermetic_login_shell();
        unsafe {
            // Close the write end in the parent process.
            libc::close(pipe_fds[1]);

            // If the spawned child process closed inherited file descriptors >= 3,
            // all write ends are closed, so read(pipe_fds[0]) must immediately return 0 (EOF)
            // without blocking, even while the spawned shell is still alive.
            let mut buf = [0u8; 1];
            let n = libc::read(pipe_fds[0], buf.as_mut_ptr() as _, 1);
            libc::close(pipe_fds[0]);
            assert_eq!(n, 0, "child process must have closed inherited write pipe end");
        }
        // A shell that already exited has closed every fd, which proves nothing.
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'ali%s\\n' ve\r").unwrap();
        assert!(pty_output_contains(&pty, b"alive"), "the shell must still be running");
        pty.write(b"exit\r").unwrap();
    }

    /// Which of `fds` a process started now, the way Litty starts its helpers,
    /// finds open.
    fn inherited_by_a_new_process(fds: &[RawFd]) -> Vec<RawFd> {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "for n; do [ -e /dev/fd/$n ] && echo $n; done; exit 0", "sh"])
            .args(fds.iter().filter(|&&fd| fd >= 0).map(|fd| fd.to_string()))
            .output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().lines().map(|n| n.parse().unwrap()).collect()
    }

    #[test]
    fn a_process_started_during_a_spawn_inherits_none_of_its_descriptors() {
        // The probe must be able to see an inherited descriptor at all.
        let null = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: duplicates a live descriptor; `OwnedFd` takes the fresh one.
        let inheritable = unsafe { OwnedFd::from_raw_fd(libc::fcntl(null.as_raw_fd(), libc::F_DUPFD, 3)) };
        assert_eq!(inherited_by_a_new_process(&[inheritable.as_raw_fd()]), [inheritable.as_raw_fd()]);

        let argv = [OsStr::new("cat")];
        for (name, setup) in [
            ("no setup", None),
            ("exec status", Some(StrictSetup::exec_status().unwrap())),
            ("strict", Some(StrictSetup::open("/").unwrap())),
        ] {
            let (tx, rx) = mpsc::channel();
            BEFORE_FORK.set(Some(Box::new(move |fds: &[RawFd]| {
                tx.send((fds.to_vec(), inherited_by_a_new_process(fds))).unwrap();
            })));
            let pty = Pty::spawn_prepared_command(OsStr::new("/bin/cat"), Some(&argv), &[], 80, 24, 8, 16,
                Some(Path::new("/")), None, setup, false, None);
            assert!(pty.is_ok(), "{name}: {:?}", pty.err());
            let (fds, inherited) = rx.try_recv().expect("the spawn runs the hook");
            assert!(inherited.is_empty(), "{name}: inherited {inherited:?} of [master, slave, read, write, directory] {fds:?}");
        }
    }

    /// Also when 0 to 2 are free at the time of the spawn, so that the PTY gets
    /// those numbers first. This is not about how Litty was started: Rust's
    /// runtime reopens closed standard streams before `main`.
    #[test]
    fn a_pane_gets_its_terminal_as_descriptors_0_1_and_2_and_no_others() {
        const CHILD: &str = "LITTY_TEST_PANE_DESCRIPTORS";
        const LIST: &str = "n=0; while [ $n -lt 256 ]; do [ -e /dev/fd/$n ] && printf '<%s>' $n; n=$((n+1)); done; \
            [ -t 0 ] && [ -t 1 ] && [ -t 2 ] && : </dev/tty && printf ' on tty'; read line";
        if let Some(mode) = std::env::var_os(CHILD) {
            // Isolated test subprocess: no other test opens descriptors here,
            // and closing stdio does not reach the test runner.
            // SAFETY: plain descriptor calls; nothing here owns 0 to 2.
            unsafe {
                assert!(libc::fcntl(1, libc::F_DUPFD, 10) >= 10, "an inheritable descriptor for the panes to lose");
                if mode == "closed" { libc::close(0); libc::close(1); libc::close(2); }
            }
            type Spawn = fn(&[&str]) -> io::Result<Pty>;
            let argv = ["sh", "-c", LIST];
            let spawns: [Spawn; 3] = [
                |argv| Pty::spawn_command("/bin/sh", Some(argv), &[], 80, 24, 8, 16, None, None, false),
                |argv| Pty::spawn_command("/bin/sh", Some(argv), &[], 80, 24, 8, 16, Some("/"), None, true),
                |argv| Pty::spawn_exec(Path::new("/bin/sh"), &argv.iter().map(OsString::from).collect::<Vec<_>>(), None, (80, 24), (8, 16)),
            ];
            // The exit status is the only way out once stdio is closed.
            for (i, spawn) in spawns.iter().enumerate() {
                let listed = spawn(&argv).is_ok_and(|pty| pty_output_contains(&pty, b"<0><1><2> on tty"));
                if !listed { std::process::exit(10 + i as i32); }
            }
            std::process::exit(0);
        }
        let codes = ["open", "closed"].map(|mode| std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "terminal::pty::tests::a_pane_gets_its_terminal_as_descriptors_0_1_and_2_and_no_others", "--nocapture"])
            .env(CHILD, mode).output().unwrap().status.code());
        assert_eq!(codes, [Some(0); 2], "[open, closed] stdio: 10 is a plain spawn, 11 a strict one, 12 `litty -e`");
    }

    #[test]
    fn setup_error_payload_survives_interrupted_and_short_writes() {
        let mut bytes = Vec::new();
        let mut interrupted = false;
        write_setup_error(libc::ENOENT, |payload| {
            if !interrupted { interrupted = true; return Err(libc::EINTR); }
            bytes.push(payload[0]);
            Ok(1)
        });
        assert_eq!(bytes, libc::ENOENT.to_ne_bytes());
    }

    #[test]
    fn captured_directory_survives_rename_and_rejects_removal() {
        let root = std::path::PathBuf::from(format!("/tmp/litty-captured-directory-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for name in ["original", "renamed", "removed", ""] {
                    if let Err(error) = std::fs::remove_dir(self.0.join(name))
                        && error.kind() != io::ErrorKind::NotFound {
                        eprintln!("strict directory fixture cleanup failed: {}", error.kind());
                    }
                }
            }
        }
        let _cleanup = Cleanup(root.clone());
        let original = root.join("original");
        let renamed = root.join("renamed");
        std::fs::create_dir(&original).unwrap();
        let setup = StrictSetup::open(original.to_str().unwrap()).unwrap();
        std::fs::rename(&original, &renamed).unwrap();
        let pty = Pty::spawn_prepared_command(OsStr::new("/bin/pwd"), Some(&[OsStr::new("pwd"), OsStr::new("-P")]), &[], 80, 24, 8, 16,
            Some(&original), None, Some(setup), false, None).unwrap();
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let (done, received) = mpsc::sync_channel(1);
        pty.spawn_reader(grid.clone(), || {}, move |_| { done.send(()).unwrap(); }).unwrap();
        received.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let text: String = grid.lock().display_row(0).iter()
            .filter_map(|cell| char::from_u32(cell.codepoint)).collect();
        let expected = std::fs::canonicalize(&renamed).unwrap();
        drop(pty);
        let removed = root.join("removed");
        std::fs::create_dir(&removed).unwrap();
        let setup = StrictSetup::open(removed.to_str().unwrap()).unwrap();
        std::fs::remove_dir(&removed).unwrap();
        let result = Pty::spawn_prepared_command(OsStr::new("/bin/pwd"), Some(&[OsStr::new("pwd"), OsStr::new("-P")]), &[], 80, 24, 8, 16,
            Some(&removed), None, Some(setup), false, None);
        let rejected = result.is_err();
        drop(result);
        std::fs::remove_dir(&renamed).unwrap();
        std::fs::remove_dir(&root).unwrap();
        assert_eq!(text.trim_matches(|c: char| c.is_whitespace() || c == '\0'), expected.to_str().unwrap());
        assert!(rejected, "an unlinked captured directory must fail instead of opening at home");
    }

    #[test]
    fn strict_directory_needs_search_permission_not_read_permission() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::path::PathBuf::from(format!("/tmp/litty-search-directory-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o111)).unwrap();
        let result = Pty::spawn_command("/bin/pwd", Some(&["pwd", "-P"]), &[], 80, 24, 8, 16,
            Some(path.to_str().unwrap()), None, true);
        let accepted = result.is_ok();
        let failure = result.as_ref().err().map(|error| (error.kind(), error.raw_os_error()));
        drop(result);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir(&path).unwrap();
        assert!(accepted, "a searchable cwd is valid even without directory read permission: {failure:?}");
    }

    #[test]
    fn strict_shell_directory_rejects_missing_and_regular_files() {
        let missing = format!("/tmp/litty-missing-cwd-{}", std::process::id());
        assert!(Pty::spawn_in_checked(80, 24, 8, 16, &missing, None).is_err());
        assert!(Pty::spawn_in_checked(80, 24, 8, 16, "/etc/passwd", None).is_err());
    }

    #[test]
    fn strict_exec_failure_is_reported_with_closed_standard_descriptors() {
        const CHILD: &str = "LITTY_TEST_ACTIVATION_CLOSED_STDIO";
        if std::env::var_os(CHILD).is_some() {
            // Isolated test subprocess: never close the test runner's stdio.
            unsafe { libc::alarm(5); libc::close(0); libc::close(1); libc::close(2); }
            let result = Pty::spawn_command("/litty/nonexistent-shell", None, &HERMETIC_LOGIN_ENV, 80, 24, 8, 16, Some("/tmp"), None, true);
            let failed = result.is_err();
            drop(result);
            if !failed { std::process::exit(1); }
            let pty = Pty::spawn_command("/bin/sh", Some(&["sh", "-c", "read line; printf 'low-fd:%s' \"$line\""]), &[], 80, 24, 8, 16, Some("/tmp"), None, true).unwrap();
            pty.write(b"working\n").unwrap();
            let mut captured = Vec::new();
            let mut found = false;
            for _ in 0..4 {
                let mut poll = libc::pollfd { fd: pty.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&mut poll, 1, 500) } <= 0 { continue; }
                let mut bytes = [0; 256];
                let read = unsafe { libc::read(pty.master.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
                if read <= 0 { break; }
                captured.extend_from_slice(&bytes[..read as usize]);
                if captured.windows(b"low-fd:working".len()).any(|text| text == b"low-fd:working") {
                    found = true;
                    break;
                }
            }
            drop(pty);
            std::process::exit(if found { 0 } else { 1 });
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "terminal::pty::tests::strict_exec_failure_is_reported_with_closed_standard_descriptors", "--nocapture"])
            .env(CHILD, "1").status().unwrap();
        assert!(status.success(), "closed stdio must not turn exec failure into success");
    }

    #[test]
    fn strict_setup_reports_child_exec_errors() {
        let result = Pty::spawn_command("/litty/nonexistent-shell", None, &HERMETIC_LOGIN_ENV, 80, 24, 8, 16, Some("/tmp"), None, true);
        assert!(result.is_err(), "a failed exec must not acknowledge a running shell");
    }

    /// The child, not the parent, finds that the directory is gone.
    #[test]
    fn a_removed_directory_starts_in_home_with_a_matching_pwd() {
        let home = std::env::var("HOME").expect("HOME");
        let gone = format!("/tmp/litty-removed-cwd-{}", std::process::id());
        let script = "printf 'dir=%s pwd=%s|\\n' \"$(/bin/pwd -P)\" \"$PWD\"; read _";
        let pty = Pty::spawn_command("/bin/sh", Some(&["sh", "-c", script]), &[], 200, 24, 8, 16, Some(&gone), None, false).unwrap();
        let physical = std::fs::canonicalize(&home).unwrap();
        assert!(pty_output_contains(&pty, format!("dir={} pwd={home}|", physical.display()).as_bytes()));
    }

    #[test]
    fn a_child_that_cannot_enter_home_starts_in_root() {
        // `$HOME` is the process's: the body runs in a copy of the test binary.
        const CHILD: &str = "LITTY_TEST_NO_HOME";
        if std::env::var_os(CHILD).is_some() {
            let script = "printf 'dir=%s pwd=%s|\\n' \"$(/bin/pwd -P)\" \"$PWD\"; read _";
            let pty = Pty::spawn_command("/bin/sh", Some(&["sh", "-c", script]), &[], 200, 24, 8, 16, Some("/litty-no-such-dir"), None, false).unwrap();
            assert!(pty_output_contains(&pty, b"dir=/ pwd=/|"));
            return;
        }
        let name = concat!(module_path!(), "::a_child_that_cannot_enter_home_starts_in_root");
        let name = name.split_once("::").map_or(name, |(_, path)| path);
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name]).env(CHILD, "1").env("HOME", "/litty-no-such-home").output().unwrap();
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success() && out.contains("1 passed"), "{out}");
    }

    /// A check in the parent passes such a directory and leaves the child in
    /// litty's own, so this also shows that the child does the choosing.
    #[test]
    fn a_directory_that_cannot_be_entered_starts_in_home() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root enters any directory
        }
        let home = std::env::var("HOME").expect("HOME");
        let locked = std::env::temp_dir().join(format!("litty-locked-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let script = "printf 'dir=%s pwd=%s|\\n' \"$(/bin/pwd -P)\" \"$PWD\"; read _";
        let pty = Pty::spawn_command("/bin/sh", Some(&["sh", "-c", script]), &[], 200, 24, 8, 16, locked.to_str(), None, false);
        let physical = std::fs::canonicalize(&home).unwrap();
        let started_in_home = pty_output_contains(&pty.unwrap(), format!("dir={} pwd={home}|", physical.display()).as_bytes());
        std::fs::remove_dir(&locked).unwrap();
        assert!(started_in_home);
    }

    #[test]
    fn current_process_cwd_resolves() {
        let pid = unsafe { libc::getpid() };
        let cwd = pid_cwd(pid).expect("pid_cwd for current process");
        assert!(std::path::Path::new(&cwd).is_dir());
    }

    /// Executables next to the test binary: `$TMPDIR` may be mounted noexec.
    struct ResolveFixture(std::path::PathBuf);
    impl Drop for ResolveFixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    fn resolve_fixture(tag: &str) -> ResolveFixture {
        use std::os::unix::fs::PermissionsExt;
        let exe = std::env::current_exe().unwrap();
        let root = exe.parent().unwrap().join(format!("litty-resolve-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["bin/sub", "other"] { std::fs::create_dir_all(root.join(dir)).unwrap(); }
        for (file, mode) in [("bin/tool", 0o755), ("other/tool", 0o755), ("bin/plain", 0o644)] {
            let path = root.join(file);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        ResolveFixture(root)
    }

    #[test]
    fn a_bare_name_is_found_in_the_first_path_entry_that_runs_it() {
        let fixture = resolve_fixture("bare");
        let root = fixture.0.to_str().unwrap();
        let path = format!("{root}/missing:{root}/bin:{root}/other");
        assert_eq!(resolve_program(OsStr::new("tool"), Some(OsStr::new(&path)), None), Some(format!("{root}/bin/tool").into()));
        // Like execvp: a file without execute permission and a directory are skipped.
        let path = format!("{root}/bin:{root}/other");
        assert_eq!(resolve_program(OsStr::new("plain"), Some(OsStr::new(&path)), None), None);
        assert_eq!(resolve_program(OsStr::new("sub"), Some(OsStr::new(&path)), None), None);
        assert_eq!(resolve_program(OsStr::new(""), Some(OsStr::new(&path)), None), None);
    }

    #[test]
    fn a_name_with_a_slash_is_taken_relative_to_the_launch_directory_and_not_searched() {
        let fixture = resolve_fixture("slash");
        let root = fixture.0.to_str().unwrap();
        assert_eq!(resolve_program(OsStr::new("bin/tool"), None, Some(&fixture.0)), Some(format!("{root}/bin/tool").into()));
        assert_eq!(resolve_program(OsStr::new(&format!("{root}/other/tool")), None, None), Some(format!("{root}/other/tool").into()));
        let bin = format!("{root}/bin");
        assert_eq!(resolve_program(OsStr::new("./tool"), Some(OsStr::new(&bin)), Some(std::path::Path::new("/"))), None);
        assert_eq!(resolve_program(OsStr::new("bin/tool"), None, None), None, "no launch directory, no relative path");
    }

    #[test]
    fn an_empty_path_entry_is_the_launch_directory_and_an_unset_path_has_a_default() {
        let fixture = resolve_fixture("empty");
        let root = fixture.0.to_str().unwrap();
        let other = fixture.0.join("other");
        assert_eq!(resolve_program(OsStr::new("tool"), Some(OsStr::new(":/nonexistent")), Some(&other)), Some(format!("{root}/other/tool").into()));
        assert!(resolve_program(OsStr::new("sh"), None, None).is_some_and(|p| p.is_absolute() && p.ends_with("sh")));
    }

    #[test]
    fn an_exec_pane_runs_its_arguments_in_the_given_directory_and_counts_as_running() {
        let dir = std::fs::canonicalize(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let dir = dir.to_str().unwrap();
        let argv: Vec<OsString> = ["sh", "-c", "printf 'arg=%s cwd=%s\\n' \"$1\" \"$(pwd -P)\"; read _", "sh", "a b"]
            .map(OsString::from).to_vec();
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, Some(Path::new(dir)), (80, 24), (8, 16)).expect("spawn the -e program");
        assert!(pty_output_contains(&pty, format!("arg=a b cwd={dir}").as_bytes()));
        assert!(pty.has_running_process(), "closing a -e pane ends its program");
        pty.write(b"\n").ok();
    }

    #[test]
    fn an_exec_pane_whose_directory_is_gone_runs_in_home() {
        let home = std::fs::canonicalize(std::env::var("HOME").expect("HOME")).unwrap();
        let home = home.to_str().unwrap();
        let argv: Vec<OsString> = ["sh", "-c", "printf 'cwd=%s|\\n' \"$(pwd -P)\"; read _"].map(OsString::from).to_vec();
        let gone = format!("/nonexistent/litty-exec-{}", std::process::id());
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, Some(Path::new(&gone)), (80, 24), (8, 16)).expect("spawn the -e program");
        // The `|` ends the path: the test runs under $HOME, so a prefix match would pass without the fallback.
        assert!(pty_output_contains(&pty, format!("cwd={home}|").as_bytes()));
        pty.write(b"\n").ok();
    }

    /// A unique name next to the test binary, with a non-UTF-8 byte in it.
    /// Linux only: APFS refuses names that are not valid UTF-8 (EILSEQ).
    #[cfg(target_os = "linux")]
    fn non_utf8_name(tag: &str) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStringExt;
        let mut name = format!("litty-exec-{tag}-").into_bytes();
        name.push(0xff);
        name.extend_from_slice(format!("-{}", std::process::id()).as_bytes());
        std::env::current_exe().unwrap().parent().unwrap().join(OsString::from_vec(name))
    }

    /// An ASCII file name next to the test binary, usable inside `sh -c` text.
    fn ascii_marker(tag: &str) -> std::path::PathBuf {
        std::env::current_exe().unwrap().parent().unwrap().join(format!("litty-exec-{tag}-{}.out", std::process::id()))
    }

    /// Removes a file or directory fixture when dropped.
    struct RemoveOnDrop(std::path::PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_program_with_a_non_utf8_name_is_resolved() {
        use std::os::unix::fs::PermissionsExt;
        let path = non_utf8_name("program");
        let _cleanup = RemoveOnDrop(path.clone());
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_program(path.as_os_str(), None, None), Some(path.clone()));
        let dir = path.parent().unwrap();
        assert_eq!(resolve_program(path.file_name().unwrap(), Some(dir.as_os_str()), None), Some(path));
    }

    #[test]
    fn an_exec_pane_passes_non_utf8_arguments_verbatim() {
        use std::os::unix::ffi::OsStringExt;
        let marker = ascii_marker("arg");
        let _cleanup = RemoveOnDrop(marker.clone());
        let script = format!("printf %s \"$1\" > '{}'; printf finished", marker.display());
        let argv = [OsString::from("sh"), "-c".into(), script.into(), "sh".into(), OsString::from_vec(b"a\xffb".to_vec())];
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, None, (80, 24), (8, 16)).expect("spawn the -e program");
        assert!(pty_output_contains(&pty, b"finished"));
        assert_eq!(std::fs::read(&marker).unwrap(), b"a\xffb");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn an_exec_pane_runs_in_a_non_utf8_directory() {
        use std::os::unix::ffi::OsStrExt;
        let dir = non_utf8_name("cwd");
        let _cleanup = RemoveOnDrop(dir.clone());
        std::fs::create_dir(&dir).unwrap();
        let marker = ascii_marker("pwd");
        let _marker_cleanup = RemoveOnDrop(marker.clone());
        let script = format!("pwd -P > '{}'; printf \"%s\" \"$PWD\" >> '{}'; printf finished", marker.display(), marker.display());
        let argv = ["sh", "-c", script.as_str()].map(OsString::from);
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, Some(&dir), (80, 24), (8, 16)).expect("spawn the -e program");
        assert!(pty_output_contains(&pty, b"finished"));
        let mut expected = std::fs::canonicalize(&dir).unwrap().as_os_str().as_bytes().to_vec();
        expected.push(b'\n');
        expected.extend_from_slice(dir.as_os_str().as_bytes());
        assert_eq!(std::fs::read(&marker).unwrap(), expected, "the directory and $PWD, byte for byte");
    }

    #[test]
    fn a_pane_with_only_its_own_process_in_the_foreground_is_not_running() {
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", "printf ready; read _"], &[], (80, 24), (8, 16)).unwrap();
        assert!(pty_output_contains(&pty, b"ready"));
        assert!(!pty.has_running_process(), "shell and benchmark panes keep the foreground-group rule");
        pty.write(b"\n").ok();
    }

    /// An executable `-e` file with `body`, next to the test binary. A child
    /// writes it, so no write descriptor of this process can leak into a
    /// parallel test's fork and make the exec fail with ETXTBSY.
    fn exec_fixture(tag: &str, body: &str) -> (std::path::PathBuf, RemoveOnDrop) {
        let path = std::env::current_exe().unwrap().parent().unwrap().join(format!("litty-exec-{tag}-{}", std::process::id()));
        let cleanup = RemoveOnDrop(path.clone());
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh", body])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "writing the fixture failed: {status}");
        (path, cleanup)
    }

    /// The errno of a `ProgramExecFailed` from `spawn_exec`.
    fn program_exec_errno(error: &io::Error) -> Option<i32> {
        error.get_ref().and_then(|e| e.downcast_ref::<ProgramExecFailed>())
            .and_then(|e| e.0.get_ref()).and_then(|e| e.downcast_ref::<ExecFailed>())
            .and_then(|e| e.0.raw_os_error())
    }

    #[test]
    fn an_exec_file_without_a_shebang_runs_through_sh() {
        let marker = ascii_marker("no-shebang");
        let _marker_cleanup = RemoveOnDrop(marker.clone());
        // No `#!`: execve fails with ENOEXEC and, like glibc `execvp`, `/bin/sh` runs it.
        let (path, _cleanup) = exec_fixture("no-shebang", &format!("printf %s \"$1\" > '{}'\nprintf finished\n", marker.display()));
        let argv = [path.clone().into_os_string(), OsString::from("hi")];
        let pty = Pty::spawn_exec(&path, &argv, None, (80, 24), (8, 16)).expect("the file runs through /bin/sh");
        assert!(pty_output_contains(&pty, b"finished"));
        assert_eq!(std::fs::read(&marker).unwrap(), b"hi", "the arguments after argv[0] reach the script");
    }

    #[test]
    fn an_exec_file_with_a_missing_interpreter_is_still_an_error() {
        // ENOENT, not ENOEXEC: only a file without `#!` goes to `/bin/sh`.
        let (path, _cleanup) = exec_fixture("missing-interp", "#!/nonexistent/interp\n");
        let error = Pty::spawn_exec(&path, &[path.clone().into_os_string()], None, (80, 24), (8, 16)).err().expect("exec must fail");
        assert!(is_program_exec_failure(&error), "{error:?}");
        assert_eq!(program_exec_errno(&error), Some(libc::ENOENT));
    }

    /// The status pipe with a second write end, as a process spawned on
    /// another thread before `FD_CLOEXEC` was set would hold it: its EOF
    /// never comes.
    #[cfg(target_os = "macos")]
    fn status_pipe_without_eof() -> (OwnedFd, OwnedFd, OwnedFd) {
        let (read, write) = cloexec_pipe().unwrap();
        let held = dup_cloexec(write.as_raw_fd()).unwrap();
        (read, write, held)
    }

    /// Fork a child that waits for a byte on `go`, then runs `/bin/sleep`, or
    /// exits without an exec.
    #[cfg(target_os = "macos")]
    fn fork_held_child(exec: bool) -> (libc::pid_t, OwnedFd) {
        let (wait, go) = cloexec_pipe().unwrap();
        let argv = [c"sleep".as_ptr(), c"30".as_ptr(), std::ptr::null()];
        // SAFETY: the child only makes async-signal-safe calls on prepared data.
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0);
            if pid == 0 {
                libc::close(go.as_raw_fd());
                let mut byte = 0u8;
                libc::read(wait.as_raw_fd(), (&raw mut byte).cast(), 1);
                if exec { libc::execv(c"/bin/sleep".as_ptr(), argv.as_ptr()); }
                libc::_exit(127);
            }
            (pid, go)
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_exec_or_exit_ends_the_wait_while_the_status_pipe_stays_open() {
        for exec in [true, false] {
            let (read, _write, _held) = status_pipe_without_eof();
            let (pid, go) = fork_held_child(exec);
            let watch = watch_exec(pid);
            // A forked child must not look exec'd just because its parent was.
            let pending = matches!(watch, ExecWatch::Pending(_));
            // SAFETY: a live descriptor and a readable buffer.
            assert_eq!(unsafe { libc::write(go.as_raw_fd(), b"x".as_ptr().cast(), 1) }, 1);
            let waited = wait_exec(read.as_raw_fd(), &watch);
            // SAFETY: our own unreaped child.
            unsafe { libc::kill(pid, libc::SIGKILL); }
            reap_child(pid);
            assert!(pending, "exec={exec}: the watch must wait for the held child");
            assert!(waited.is_ok(), "exec={exec}: {waited:?}");
        }
    }

    /// `NOTE_EXEC` is not sent for an exec before the registration.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_exec_before_the_watch_starts_ends_the_wait() {
        let (read, _write, _held) = status_pipe_without_eof();
        // `spawn` returns once the child runs the new program.
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let waited = wait_exec(read.as_raw_fd(), &watch_exec(child.id() as libc::pid_t));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(waited.is_ok(), "{waited:?}");
    }

    /// Registering on an exited, unreaped child fails with `ESRCH`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_gone_before_the_watch_starts_ends_the_wait_with_its_error() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        // SAFETY: `info` is writable; WNOWAIT leaves the child unreaped.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            assert_eq!(libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT), 0);
        }
        let watch = watch_exec(pid as libc::pid_t);
        let (read, write, _held) = status_pipe_without_eof();
        let without_error = wait_exec(read.as_raw_fd(), &watch);
        write_setup_error(-libc::ENOENT, |bytes| {
            // SAFETY: a live descriptor and a readable buffer.
            Ok(unsafe { libc::write(write.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) } as usize)
        });
        let with_error = wait_exec(read.as_raw_fd(), &watch);
        child.wait().unwrap();
        assert!(without_error.is_ok(), "{without_error:?}");
        assert!(is_exec_failure(&with_error.expect_err("the reported error must win")));
    }

    /// The whole spawn path; strict, so running into the two seconds fails it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_spawn_does_not_wait_for_a_status_pipe_held_open_elsewhere() {
        let spawn = |program: &Path| {
            let setup = StrictSetup::open("/").unwrap();
            let _held = dup_cloexec(setup.write.as_raw_fd()).unwrap();
            Pty::spawn_prepared_command(program.as_os_str(), Some(&[OsStr::new("cat")]), &[], 80, 24, 8, 16,
                Some(Path::new("/")), None, Some(setup), false, None)
        };
        let started = spawn(Path::new("/bin/cat"));
        assert!(started.is_ok(), "{:?}", started.err());
        let (path, _cleanup) = exec_fixture("held-pipe", "#!/nonexistent/interp\n");
        let error = spawn(&path).err().expect("exec must fail");
        assert!(is_exec_failure(&error), "{error:?}");
    }

    /// The raw `waitpid` status of `sh -c script`.
    fn wait_status_of(script: &str) -> libc::c_int {
        use std::os::unix::process::ExitStatusExt;
        std::process::Command::new("/bin/sh").args(["-c", script]).status().expect("run sh").into_raw()
    }

    #[test]
    fn wait_statuses_map_to_shell_exit_codes() {
        assert_eq!(exit_code_from_wait_status(wait_status_of("exit 0")), 0);
        assert_eq!(exit_code_from_wait_status(wait_status_of("exit 3")), 3);
        assert_eq!(exit_code_from_wait_status(wait_status_of("kill -KILL $$")), 128 + libc::SIGKILL);
        assert_eq!(exit_code_from_wait_status(wait_status_of("kill -TERM $$")), 128 + libc::SIGTERM);
    }

    #[test]
    fn the_reader_reports_the_child_exit_code() {
        let argv: Vec<OsString> = ["sh", "-c", "exit 7"].map(OsString::from).to_vec();
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, None, (80, 24), (8, 16)).expect("spawn the -e program");
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, move |code| { let _ = tx.send(code); })
            .expect("spawn reader");
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("on_exit fires"), Some(7));
    }

    /// The app gives memory back when it hears of the end (RV-167), so the
    /// screen and scrollback must be free by then.
    #[test]
    fn the_reader_lets_go_of_the_grid_before_it_reports_its_end() {
        for closed in [true, false] {
            let program = if closed { "/bin/cat" } else { "/usr/bin/true" };
            let pty = Pty::spawn_program(program, &[program], &[], (80, 24), (8, 16)).unwrap();
            let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
            let left = Arc::downgrade(&grid);
            let (tx, rx) = mpsc::channel();
            pty.spawn_reader(grid.clone(), || {}, move |_| { let _ = tx.send(left.strong_count()); }).unwrap();
            drop(grid);
            let kept = (!closed).then_some(pty);
            assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("on_exit fires"), 0, "closed by the user: {closed}");
            drop(kept);
        }
    }

    #[test]
    fn a_reader_shut_down_by_drop_reports_no_exit_code() {
        let argv: Vec<OsString> = ["sh", "-c", "sleep 30"].map(OsString::from).to_vec();
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, None, (80, 24), (8, 16)).expect("spawn the -e program");
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, move |code| { let _ = tx.send(code); })
            .expect("spawn reader");
        drop(pty);
        // The user ended the program (closed its pane): it has no status of its own.
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("on_exit fires"), None);
    }

    /// Linux only: on macOS the controlling terminal of the session leader keeps
    /// the slave open after it closes fds 0-2, so the reader never sees EIO and
    /// this fixture cannot reach the reaper's kill path.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_child_that_must_be_killed_reports_the_kill() {
        // Lets go of the tty (the reader sees EIO) but keeps running, so the
        // reaper's grace runs out and it kills the child. The user did not end
        // it, so the kill is its status, not a success. `exec` so no orphaned
        // `sleep` outlives the killed shell.
        let argv: Vec<OsString> = ["sh", "-c", "exec </dev/null >/dev/null 2>&1; exec sleep 30"].map(OsString::from).to_vec();
        let pty = Pty::spawn_exec(Path::new("/bin/sh"), &argv, None, (80, 24), (8, 16)).expect("spawn the -e program");
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, move |code| { let _ = tx.send(code); })
            .expect("spawn reader");
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("on_exit fires"), Some(128 + libc::SIGKILL));
    }

    /// A stand-in for `login(1)`: reports its first two arguments, then runs
    /// the rest as a child and stays its parent, as the real one does. As a
    /// non-interactive `sh` it dies on hangup, also like the real one.
    /// `exit $?` keeps `"$@"` from being the last command, which an `sh`
    /// could exec in place instead of staying the parent.
    #[cfg(target_os = "macos")]
    const FAKE_LOGIN: &str = "#!/bin/sh\nprintf 'fake%s:%s:%s\\n' '-login' \"$1\" \"$2\"\nshift 2\n\"$@\"\nexit $?\n";

    #[cfg(target_os = "macos")]
    fn fake_login_wrapper(login: &std::path::Path) -> LoginWrapper {
        LoginWrapper { login: login.to_path_buf(), bash: "/bin/bash".into(), user: "litty-test-user".into() }
    }

    /// A hermetic login `/bin/sh` pane started under the fake `login`.
    #[cfg(target_os = "macos")]
    fn spawn_under_fake_login(login: &std::path::Path) -> Pty {
        let wrapper = fake_login_wrapper(login);
        let (pty, shell) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |_| {}).expect("spawn /bin/sh under login");
        assert_eq!(shell, "/bin/sh");
        pty
    }

    /// Polls `done` for up to 10 s.
    #[cfg(target_os = "macos")]
    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if done() { return true; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        done()
    }

    #[test]
    fn login_argv_runs_the_shell_through_bash_exec_a() {
        let wrapper = LoginWrapper { login: "/usr/bin/login".into(), bash: "/bin/bash".into(), user: "alice".into() };
        let text = |argv: Vec<CString>| argv.into_iter().map(|a| a.into_string().unwrap()).collect::<Vec<_>>();
        let prefix = ["/usr/bin/login", "-flp", "alice", "/bin/bash", "--noprofile", "--norc", "-c", r#"exec -a "$0" "$@""#];
        let login_shell = text(wrapper.argv(OsStr::new("/bin/zsh"), &[cstr("-zsh")]));
        assert_eq!(login_shell, [&prefix[..], &["-zsh", "/bin/zsh"]].concat());
        // Injected bash keeps its own argv[0] and its arguments after the path.
        let injected = text(wrapper.argv(OsStr::new("/bin/bash"), &[cstr("bash"), cstr("--rcfile"), cstr("/x/litty.bash")]));
        assert_eq!(injected, [&prefix[..], &["bash", "/bin/bash", "--rcfile", "/x/litty.bash"]].concat());
    }

    const CPU_ARM64: u32 = 0x0100_000C;
    const CPU_X86_64: u32 = 0x0100_0007;
    /// A CPU type this host cannot run natively.
    const FOREIGN_CPU: u32 = if cfg!(target_arch = "aarch64") { CPU_X86_64 } else { CPU_ARM64 };
    /// This host's CPU type (only meaningful on aarch64 and x86_64 hosts).
    const HOST_CPU: u32 = if cfg!(target_arch = "aarch64") { CPU_ARM64 } else { CPU_X86_64 };

    /// A thin 64-bit Mach-O header for `cpu`: magic, cputype, cpusubtype.
    fn thin_header(cpu: u32) -> Vec<u8> {
        let mut bytes = vec![0xcf, 0xfa, 0xed, 0xfe];
        bytes.extend_from_slice(&cpu.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes
    }

    /// A universal header with `count` in `nfat_arch` and one entry per `cpus`
    /// (`entry` bytes each: 20 for `fat_arch`, 32 for `fat_arch_64`).
    fn fat_header(magic: [u8; 4], entry: usize, count: u32, cpus: &[u32]) -> Vec<u8> {
        let mut bytes = magic.to_vec();
        bytes.extend_from_slice(&count.to_be_bytes());
        for cpu in cpus {
            let mut arch = vec![0u8; entry];
            arch[..4].copy_from_slice(&cpu.to_be_bytes());
            bytes.extend_from_slice(&arch);
        }
        bytes
    }

    /// A file with `bytes` next to the test binary; never executed.
    fn header_fixture(tag: &str, bytes: &[u8]) -> (String, RemoveOnDrop) {
        let path = std::env::current_exe().unwrap().parent().unwrap().join(format!("litty-native-{tag}-{}", std::process::id()));
        let cleanup = RemoveOnDrop(path.clone());
        std::fs::write(&path, bytes).unwrap();
        (path.to_str().unwrap().to_owned(), cleanup)
    }

    const FAT: [u8; 4] = [0xca, 0xfe, 0xba, 0xbe];
    const FAT_64: [u8; 4] = [0xca, 0xfe, 0xba, 0xbf];

    #[test]
    fn only_binaries_with_a_slice_for_this_cpu_run_natively() {
        let (script, _script_cleanup) = header_fixture("script", b"#!/bin/sh\nexit 0\n");
        let (empty, _empty_cleanup) = header_fixture("empty", b"");
        assert!(!runs_natively(&script), "a script");
        assert!(!runs_natively(&empty), "an empty file");
        assert!(!runs_natively("/nonexistent/litty-shell"), "a missing file");
        let (foreign, _foreign_cleanup) = header_fixture("thin-foreign", &thin_header(FOREIGN_CPU));
        assert!(!runs_natively(&foreign), "a thin binary for another CPU");
        let (fat_foreign, _fat_foreign_cleanup) = header_fixture("fat-foreign", &fat_header(FAT, 20, 1, &[FOREIGN_CPU]));
        assert!(!runs_natively(&fat_foreign), "a universal binary without this CPU's slice");
        let (too_many, _too_many_cleanup) = header_fixture("fat-33", &fat_header(FAT, 20, 33, &[HOST_CPU]));
        assert!(!runs_natively(&too_many), "a count above 32 (a Java class file) is not native");
        let (truncated, _truncated_cleanup) = header_fixture("fat-truncated", &fat_header(FAT, 20, 2, &[FOREIGN_CPU]));
        assert!(!runs_natively(&truncated), "a missing second entry is not read as this CPU");
        let mut cut = fat_header(FAT, 20, 1, &[HOST_CPU]);
        cut.truncate(8 + 19);
        let (partial, _partial_cleanup) = header_fixture("fat-partial-entry", &cut);
        assert!(!runs_natively(&partial), "an entry cut short is not considered");
        if cfg!(target_os = "macos") {
            let (host, _host_cleanup) = header_fixture("thin-host", &thin_header(HOST_CPU));
            assert!(runs_natively(&host), "a thin binary for this CPU");
            let (second, _second_cleanup) = header_fixture("fat-second", &fat_header(FAT, 20, 2, &[FOREIGN_CPU, HOST_CPU]));
            assert!(runs_natively(&second), "a universal binary whose second slice is this CPU's");
            let (fat64, _fat64_cleanup) = header_fixture("fat64-host", &fat_header(FAT_64, 32, 1, &[HOST_CPU]));
            assert!(runs_natively(&fat64), "a 64-bit universal binary with this CPU's slice");
            let (present, _present_cleanup) = header_fixture("fat-truncated-host", &fat_header(FAT, 20, 2, &[HOST_CPU]));
            assert!(runs_natively(&present), "a truncated header whose present entry is this CPU's");
            assert!(runs_natively("/bin/sh") && runs_natively("/bin/zsh"), "system shells run natively");
        }
    }

    #[test]
    fn only_shells_that_run_natively_start_under_login() {
        let wrapper = LoginWrapper { login: "/usr/bin/login".into(), bash: "/bin/bash".into(), user: "alice".into() };
        let (foreign, _foreign_cleanup) = header_fixture("login-foreign", &thin_header(FOREIGN_CPU));
        assert!(login_for(Some(&wrapper), &foreign).is_none(), "a shell for another CPU starts directly");
        assert!(login_for(None, "/bin/sh").is_none());
        if cfg!(target_os = "macos") {
            let (host, _host_cleanup) = header_fixture("login-host", &thin_header(HOST_CPU));
            assert!(login_for(Some(&wrapper), &host).is_some(), "a shell for this CPU starts under login");
        }
    }

    /// `login` is setuid root: the parent lookup must work on a root-owned
    /// process, which `PROC_PIDTBSDINFO` refuses (EPERM). launchd is one.
    #[cfg(target_os = "macos")]
    #[test]
    fn parent_and_children_are_read_for_root_owned_processes_too() {
        assert_eq!(parent_pid(1), Some(0), "launchd (root) has parent 0");
        // A dedicated parent: the test process's own children are shared by parallel tests.
        // `sh` forks `sleep` (a second command keeps sh from exec'ing it).
        let mut parent = std::process::Command::new("/bin/sh").args(["-c", "/bin/sleep 30; :"]).spawn().expect("spawn sh");
        let sh = parent.id() as libc::pid_t;
        let listed = eventually(|| child_pids(sh).len() == 1);
        let kids = child_pids(sh);
        let parents: Vec<_> = kids.iter().map(|&kid| parent_pid(kid)).collect();
        for &kid in &kids { unsafe { libc::kill(kid, libc::SIGKILL); } }
        parent.kill().ok();
        parent.wait().ok();
        assert!(listed, "the child is listed under its parent");
        assert_eq!(parents, [Some(sh)]);
        assert!(child_pids(-1).is_empty() && parent_pid(-1).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_is_a_login_shell_and_login_gets_flp_and_the_user() {
        let (login, _cleanup) = exec_fixture("fake-login-argv", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        assert!(pty_output_contains(&pty, b"fake-login:-flp:litty-test-user"), "login ran with -flp and the user");
        // `%s` keeps the marker out of the echoed command line.
        pty.write(b"printf 'zero%s:%s:%s\\n' '' \"$0\" \"$PPID\"\r").ok();
        let expected = format!("zero:-sh:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "a login shell (argv[0] -sh) whose parent is login");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_activation_pane_under_login_starts_in_its_directory() {
        let (login, _cleanup) = exec_fixture("fake-login-strict", FAKE_LOGIN);
        let wrapper = fake_login_wrapper(&login);
        let dir = std::fs::canonicalize(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let (pty, _) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            Some(dir.to_str().unwrap()), None, true, Some(&wrapper), |_| {}).expect("strict spawn under login");
        pty.write(b"printf 'where%s:%s:%s\\n' '' \"$(pwd -P)\" \"$PPID\"\r").ok();
        let expected = format!("where:{}:{}", dir.display(), pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "the strict directory, under login");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_script_shell_starts_directly_even_with_login() {
        let (login, _login_cleanup) = exec_fixture("fake-login-script", FAKE_LOGIN);
        let (script, _script_cleanup) = exec_fixture("script-shell", "#!/bin/sh\nexec /bin/sh\n");
        let wrapper = fake_login_wrapper(&login);
        let (pty, shell) = Pty::spawn_first_shell(Some(script.to_str().unwrap()), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |_| {}).expect("spawn the script shell");
        assert_eq!(shell, script.to_str().unwrap());
        pty.write(b"printf 'self%s:%s\\n' '' \"$$\"\r").ok();
        let expected = format!("self:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "the shell is the pane's own child, not login's");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_login_that_cannot_exec_falls_back_to_the_shell_directly() {
        // Executable but without `#!`: execve fails with ENOEXEC.
        let (login, _cleanup) = exec_fixture("fake-login-noexec", "printf nope\n");
        let wrapper = fake_login_wrapper(&login);
        let mut warning = None;
        let (pty, shell) = Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, Some(&wrapper), |w| warning = Some(w)).expect("spawn /bin/sh directly");
        assert_eq!(shell, "/bin/sh", "the same shell, not the next fallback");
        assert_eq!(warning, None, "$SHELL itself was fine");
        pty.write(b"printf 'self%s:%s\\n' '' \"$$\"\r").ok();
        let expected = format!("self:{}", pty.pid);
        assert!(pty_output_contains(&pty, expected.as_bytes()), "started directly");
        pty.write(b"exit\r").ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_at_its_prompt_is_not_running() {
        let (login, _cleanup) = exec_fixture("fake-login-running", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        pty.write(b"printf 'ready%s:\\n' ''\r").ok();
        assert!(pty_output_contains(&pty, b"ready:"));
        let foreground = unsafe { libc::tcgetpgrp(pty.master.as_raw_fd()) };
        assert_ne!(foreground, pty.pid, "precondition: the interactive shell leads its own group, not login's");
        assert!(!pty.has_running_process(), "an idle shell under login is not a running program");
        pty.write(b"sleep 30\r").ok();
        assert!(eventually(|| pty.has_running_process()), "a foreground job under the shell is a running program");
        pty.write(b"\x03exit\r").ok();
    }

    /// The cwd fallback (unreadable foreground, e.g. setuid `sudo`) reads
    /// the shell, not `login`, whose directory never follows `cd` and which
    /// the kernel refuses to inspect when it is the real setuid one.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cwd_fallback_under_login_reads_the_shell_not_login() {
        let (login, _cleanup) = exec_fixture("fake-login-cwd", FAKE_LOGIN);
        let pty = spawn_under_fake_login(&login);
        pty.write(b"cd / && printf 'moved%s:%s\\n' '' \"$$\"\r").ok();
        let shell = eventually(|| pty_output_contains(&pty, b"moved:")).then(|| shell_pid(pty.pid, pty.under_login));
        assert_ne!(shell, Some(pty.pid), "precondition: the shell is login's child");
        assert_ne!(pid_cwd(pty.pid).as_deref(), Some("/"), "precondition: login itself did not move");
        assert_eq!(pid_cwd(shell_pid(pty.pid, pty.under_login)).as_deref(), Some("/"));
        assert_eq!(pty.cwd().as_deref(), Some("/"), "the foreground path agrees");
        pty.write(b"exit\r").ok();
    }

    /// Without job control the foreground group stays login's, so `cwd()`
    /// goes straight to its fallback: that must read the shell, not login.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cwd_of_a_pane_whose_foreground_is_login_reads_the_shell() {
        let (login, _cleanup) = exec_fixture("fake-login-fg", FAKE_LOGIN);
        let wrapper = fake_login_wrapper(&login);
        let args = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new("cd / && printf 'moved:' && exec /bin/cat")];
        let pty = Pty::spawn_prepared_command(OsStr::new("/bin/sh"), Some(&args), &[], 80, 24, 8, 16, None, None,
            Some(StrictSetup::exec_status().unwrap()), false, Some(&wrapper)).expect("spawn sh under login");
        assert!(pty_output_contains(&pty, b"moved:"));
        let foreground = unsafe { libc::tcgetpgrp(pty.master.as_raw_fd()) };
        assert_eq!(foreground, pty.pid, "precondition: without job control the foreground group is login's");
        assert_ne!(pid_cwd(pty.pid).as_deref(), Some("/"), "precondition: login itself did not move");
        assert_eq!(pty.cwd().as_deref(), Some("/"), "the shell's directory, not login's");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn panes_start_under_usr_bin_login_as_the_current_user() {
        let id = std::process::Command::new("/usr/bin/id").arg("-un").output().expect("run id -un");
        let user = OsStr::from_bytes(id.stdout.trim_ascii_end()).to_os_string();
        assert_eq!(LoginWrapper::for_current_user(),
            Some(LoginWrapper { login: "/usr/bin/login".into(), bash: "/bin/bash".into(), user }));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn panes_on_other_platforms_start_the_shell_directly() {
        assert_eq!(LoginWrapper::for_current_user(), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn process_identities_work_for_root_owned_and_reaped_processes() {
        // launchd is root-owned like the setuid `login`: PROC_PIDTBSDINFO
        // is refused there, the unique-ID flavor is not.
        assert!(process_identity(1).is_some(), "a root-owned process has an identity");
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        let identity = process_identity(pid);
        child.kill().ok();
        child.wait().ok();
        let identity = identity.expect("a running child has an identity");
        assert_eq!(identity.pid, pid);
        assert_ne!(identity.unique_id, 0);
        assert_ne!(process_identity(pid), Some(identity), "a reaped child is gone, even if its PID is reused");
        assert_eq!(process_identity(-1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shells_under_lists_only_a_login_that_is_still_the_same_process() {
        // `sh` forks `sleep` (a second command keeps sh from exec'ing it).
        let mut parent = std::process::Command::new("/bin/sh").args(["-c", "/bin/sleep 30; :"]).spawn().expect("spawn sh");
        let pid = parent.id() as libc::pid_t;
        let identity = process_identity(pid).expect("sh is running");
        let found = eventually(|| shells_under(identity).len() == 1);
        let stale = shells_under(ProcessIdentity { pid, unique_id: identity.unique_id.wrapping_add(1) });
        for shell in shells_under(identity) { unsafe { libc::kill(shell.pid, libc::SIGKILL); } }
        parent.kill().ok();
        parent.wait().ok();
        assert!(found, "the live login's child is listed");
        assert!(stale.is_empty(), "a reused PID (another unique ID) lists nothing");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kill_if_alive_never_signals_a_process_with_another_unique_id() {
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id() as libc::pid_t;
        let identity = process_identity(pid).expect("sleep is running");
        let wrong = kill_if_alive(&[ProcessIdentity { pid, unique_id: identity.unique_id.wrapping_add(1) }]);
        let right = kill_if_alive(&[identity]);
        let status = child.wait().expect("wait");
        assert_eq!(wrong, 0, "another unique ID is a different process: not signalled");
        assert_eq!(right, 1);
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGKILL));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reap_login_kills_a_shell_its_login_leaves_behind() {
        let marker = ascii_marker("reap-login-shell");
        let _marker_cleanup = RemoveOnDrop(marker.clone());
        // The inner shell ignores HUP and TERM and becomes `sleep`, keeping
        // its PID; the outer `sh` (the fake login) waits for it (`; :`).
        // `\$\$`: the outer `sh` must not expand it inside the double quotes.
        let inner = format!("trap '' HUP TERM; echo \\$\\$ > '{}'; exec /bin/sleep 60", marker.display());
        let child = std::process::Command::new("/bin/sh").args(["-c", &format!("/bin/sh -c \"{inner}\"; :")]).spawn().expect("spawn the fake login");
        let login = child.id() as libc::pid_t;
        // `reap_login` waits for it; std must not wait a second time.
        std::mem::forget(child);
        let read_pid = || std::fs::read_to_string(&marker).ok().and_then(|s| s.trim().parse::<libc::pid_t>().ok());
        let started = eventually(|| read_pid().is_some_and(|pid| parent_pid(pid) == Some(login)));
        let shell = read_pid();
        if !started {
            unsafe { libc::kill(login, libc::SIGKILL); }
            if let Some(shell) = shell { unsafe { libc::kill(shell, libc::SIGKILL); } }
            panic!("the shell did not start under the fake login");
        }
        let shell = shell.unwrap();
        // Not hung up, the fake login outlives the grace and is SIGKILLed.
        reap_login(login, process_identity(login), Vec::new());
        let gone = eventually(|| unsafe { libc::kill(shell, 0) } != 0);
        if !gone { unsafe { libc::kill(shell, libc::SIGKILL); } }
        assert!(gone, "the shell login left behind was killed");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_under_login_that_ignores_hangup_is_killed_when_the_pane_closes() {
        for with_reader in [false, true] {
            let (login, _login_cleanup) = exec_fixture(&format!("fake-login-hup-{with_reader}"), FAKE_LOGIN);
            let marker = ascii_marker(&format!("hup-shell-{with_reader}"));
            let _marker_cleanup = RemoveOnDrop(marker.clone());
            let pty = spawn_under_fake_login(&login);
            if with_reader {
                pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, |_| {}).expect("spawn reader");
            }
            // `exec sleep` keeps the shell's PID, inherits the ignored SIGHUP
            // and never reads the tty, so it outlives the hangup.
            pty.write(format!("trap '' HUP; echo $$ > '{}'; exec /bin/sleep 60\r", marker.display()).as_bytes()).ok();
            let read_pid = || std::fs::read_to_string(&marker).ok().and_then(|s| s.trim().parse::<libc::pid_t>().ok());
            assert!(eventually(|| read_pid().is_some()), "the shell wrote its PID (reader: {with_reader})");
            let shell = read_pid().unwrap();
            assert_ne!(shell, pty.pid, "precondition: the shell runs under login");
            drop(pty);
            let gone = eventually(|| unsafe { libc::kill(shell, 0) } != 0);
            if !gone { unsafe { libc::kill(shell, libc::SIGKILL); } }
            assert!(gone, "the orphaned shell was killed (reader: {with_reader})");
        }
    }
}

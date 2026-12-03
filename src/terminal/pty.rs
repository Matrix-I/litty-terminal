//! POSIX pseudo-terminal: spawns the user's shell on the slave side and runs
//! the reader thread that parses output straight into the shared grid.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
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
/// reaps the child, so no zombie is left behind.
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
    #[cfg(test)]
    failure_reaped: Mutex<Option<mpsc::Sender<std::thread::ThreadId>>>,
}

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        if !self.reader_spawned.load(std::sync::atomic::Ordering::SeqCst) {
            if self.reader_failed.load(std::sync::atomic::Ordering::SeqCst) {
                reap_failed_reader(FailedReap {
                    pid: self.pid,
                    #[cfg(test)]
                    done: self.failure_reaped.get_mut().take(),
                });
            } else {
                reap_child(self.pid);
            }
        }
    }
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
    kind: Option<crate::terminal::shell_integration::ShellIntegration>,
) -> Option<crate::terminal::shell_integration::Injection> {
    crate::terminal::shell_integration::prepare(shell_name, kind?, |k| std::env::var(k).ok())
}

/// Keep setup/PTY descriptors out of the dup2 destinations even when the
/// invoking process inherited closed standard streams.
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
        let (read, write) = exec_status_pipe()?;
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
        let (read, write) = exec_status_pipe()?;
        Ok(Self { directory: Some(directory), read, write })
    }
}

/// The close-on-exec pipe a child reports its setup or exec errno through.
fn exec_status_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: pipe writes two fresh descriptors; OwnedFd closes them on all errors.
    // Linux sets close-on-exec atomically, so a concurrent spawn on another
    // thread cannot inherit the write end and stall the exec handshake.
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

fn wait_exec(fd: RawFd) -> io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut bytes = [0; 4];
    let mut filled = 0;
    loop {
        let left = deadline.checked_duration_since(std::time::Instant::now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "shell setup timed out"))?;
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: fd is owned by the caller throughout poll/read; buffer is writable.
        let rc = unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1).min(i32::MAX as u128) as i32) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { continue; }
            return Err(error);
        }
        if rc == 0 { return Err(io::Error::new(io::ErrorKind::TimedOut, "shell setup timed out")); }
        let read = unsafe { libc::read(fd, bytes[filled..].as_mut_ptr().cast(), bytes.len() - filled) };
        if read == 0 { return if filled == 0 { Ok(()) } else { Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete shell setup error")) }; }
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
        let (pty, shell) = Self::spawn_first_shell(env_shell.as_deref(), passwd_shell, &[], (cols, rows), (cell_w, cell_h), cwd, integration, strict, |warning| {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| eprintln!("{warning}"));
        })?;
        *RUNNING_SHELL.lock() = Some(shell);
        Ok(pty)
    }

    /// `spawn_shell` with `$SHELL`, the passwd lookup, extra environment for
    /// the shell (tests) and the warning sink passed in; also returns the shell
    /// that was started.
    #[allow(clippy::too_many_arguments)]
    fn spawn_first_shell(
        env_shell: Option<&str>, passwd: impl Fn() -> Option<String>, env: &[(&str, &str)],
        (cols, rows): (u16, u16), (cell_w, cell_h): (u32, u32), cwd: Option<&str>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>, strict: bool,
        warn: impl FnOnce(String),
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
            match Self::spawn_prepared_command(OsStr::new(shell), None, &extra_env, cols, rows, cell_w, cell_h, cwd.map(Path::new), integration.clone(), Some(setup), false) {
                Ok(pty) => {
                    if let Some(bad) = &choice.rejected {
                        warn(rejected_shell_warning(bad, shell, env_exec_error.as_deref()));
                    }
                    return Ok((pty, choice.path));
                }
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
        let mut pty = Self::spawn_prepared_command(program.as_os_str(), Some(&args), &[], cols, rows, cell_w, cell_h, cwd, None, Some(setup), true)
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
            cwd.map(Path::new), integration, setup, false)
    }

    /// `sh_on_enoexec`: when `execve` fails with ENOEXEC, retry as
    /// `/bin/sh shell argv[1..]` (glibc `execvp`); only `spawn_exec` sets it.
    #[allow(clippy::too_many_arguments)]
    fn spawn_prepared_command(
        shell: &OsStr, argv_override: Option<&[&OsStr]>, extra_env: &[(&str, &str)],
        cols: u16, rows: u16, cell_w: u32, cell_h: u32, cwd: Option<&Path>,
        integration: Option<crate::terminal::shell_integration::ShellSetup>, setup: Option<StrictSetup>,
        sh_on_enoexec: bool,
    ) -> io::Result<Pty> {
        let strict = setup.as_ref().is_some_and(|s| s.directory.is_some());
        let setup_write = setup.as_ref().map_or(-1, |s| s.write.as_raw_fd());
        let setup_read = setup.as_ref().map_or(-1, |s| s.read.as_raw_fd());
        let setup_dir = setup.as_ref().and_then(|s| s.directory.as_ref()).map_or(-1, |d| d.as_raw_fd());
        let shell_name = shell.as_bytes().rsplit(|&b| b == b'/').next().map_or_else(|| "sh".into(), |name| String::from_utf8_lossy(name).into_owned());

        // Everything the child needs is prepared before fork(): after fork only
        // async-signal-safe calls are allowed.
        let path = cstr(shell.as_bytes());
        let injection = shell_integration_for(&shell_name, integration.as_ref().map(|(kind, _, _)| *kind));
        // A leading '-' in argv[0] makes a login shell; injected bash emulates one.
        let args: Vec<CString> = match (argv_override, injection.as_ref().and_then(|i| i.argv.as_ref())) {
            (Some(a), _) => a.iter().map(|s| cstr(s.as_bytes())).collect(),
            (None, Some(a)) => a.iter().map(|s| cstr(s.as_str())).collect(),
            (None, None) => vec![cstr(format!("-{shell_name}"))],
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

        let target_dir: Vec<u8> = cwd
            .filter(|d| !d.as_os_str().is_empty() && (strict || d.is_dir()))
            .map(|d| d.as_os_str().as_bytes().to_vec())
            .unwrap_or_else(|| std::env::var_os("HOME").map_or_else(|| b"/".to_vec(), |home| home.into_vec()));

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
        if let Some((_, feats, ai_trigger)) = &integration {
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
        env.push(cstr([b"PWD=", target_dir.as_slice()].concat()));
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            env.push(cstr("LANG=en_US.UTF-8"));
        }
        let mut envp: Vec<*const libc::c_char> = env.iter().map(|s| s.as_ptr()).collect();
        envp.push(std::ptr::null());
        let start_dir = cstr(target_dir);
        let mut rlim: libc::rlimit = unsafe { std::mem::zeroed() };
        let rlim_max = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } == 0 && rlim.rlim_cur > 0 {
            rlim.rlim_cur as libc::c_long
        } else {
            4096
        };
        let sys_max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        let _max_fd = sys_max.max(rlim_max).clamp(256, 65536) as libc::c_int;

        let mut ws = winsize(cols, rows, cell_w, cell_h);
        let (mut master, mut slave): (libc::c_int, libc::c_int) = (-1, -1);
        // SAFETY: plain libc FFI with valid pointers.
        unsafe {
            if libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut::<libc::termios>(),
                // `*mut winsize` on macOS, `*const winsize` on Linux.
                std::ptr::addr_of_mut!(ws) as _,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }

            if strict {
                use std::os::fd::IntoRawFd;
                let owned_master = OwnedFd::from_raw_fd(master);
                let owned_slave = OwnedFd::from_raw_fd(slave);
                let owned_master = above_stdio(owned_master)?;
                let owned_slave = above_stdio(owned_slave)?;
                master = owned_master.into_raw_fd();
                slave = owned_slave.into_raw_fd();
            }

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
                if setup_dir < 0 { libc::chdir(start_dir.as_ptr()); }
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
            if let Some(setup) = setup {
                let StrictSetup { directory, read, write } = setup;
                drop(directory);
                drop(write);
                if let Err(error) = wait_exec(read.as_raw_fd())
                    && exec_wait_fails_spawn(&error, strict)
                {
                    libc::close(master);
                    libc::kill(pid, libc::SIGKILL);
                    reap_child(pid);
                    return Err(error);
                }
            }
            let master = OwnedFd::from_raw_fd(master);
            set_cloexec(master.as_raw_fd());
            // Non-blocking master: the I/O threads poll it together with the shutdown pipe.
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);

            let mut pipe_fds = [-1; 2];
            if libc::pipe(pipe_fds.as_mut_ptr()) != 0 {
                let e = io::Error::last_os_error();
                drop(master);
                reap_child(pid);
                return Err(e);
            }
            let shutdown_rx = Arc::new(OwnedFd::from_raw_fd(pipe_fds[0]));
            let shutdown_tx = OwnedFd::from_raw_fd(pipe_fds[1]);
            set_cloexec(shutdown_rx.as_raw_fd());
            set_cloexec(shutdown_tx.as_raw_fd());

            let (tx, rx) = mpsc::sync_channel::<WritePayload>(2048);
            let writer_fd = match dup_cloexec(master.as_raw_fd()) {
                Ok(fd) => fd,
                Err(e) => {
                    drop(master);
                    reap_child(pid);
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
                drop(master);
                reap_child(pid);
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
                reaper: ReapOnDrop { pid, reader_spawned: std::sync::atomic::AtomicBool::new(false), reader_failed: std::sync::atomic::AtomicBool::new(false), #[cfg(test)] failure_reaped: Mutex::new(None) },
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
        pgrp > 0 && (self.runs_command || pgrp != self.pid)
    }

    pub fn cwd(&self) -> Option<String> {
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if pgrp > 0 && pgrp != self.pid
            && let Some(dir) = pid_cwd(pgrp) {
                return Some(dir);
            }
        pid_cwd(self.pid)
    }

    /// Send SIGWINCH to the foreground job again, as `TIOCSWINSZ` does on a size
    /// change, so a program that missed the last one re-reads the size.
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

    /// Queue bytes for the shell. Uses WritePayload to avoid heap allocation on keystrokes.
    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        try_write(&self.tx, data)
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
        /// Reaps the child when the thread ends, even by a panic; `finish` reaps
        /// it on the normal path and returns its status.
        struct ChildReaper(Option<libc::pid_t>);
        impl ChildReaper {
            fn finish(mut self) -> Option<libc::c_int> {
                self.0.take().and_then(reap_child)
            }
        }
        impl Drop for ChildReaper {
            fn drop(&mut self) {
                if let Some(pid) = self.0.take() {
                    reap_child(pid);
                }
            }
        }
        let result = spawn(Box::new(move || {
                let reaper = ChildReaper(Some(pid));
                // Whether the child hung up on its own (EOF/EIO), so its status is its own.
                let mut child_ended = false;
                let raw = fd.as_raw_fd();
                let mut buf = [0u8; 65536];
                let mut parser = vte::Parser::new();
                let mut reply: Vec<u8> = Vec::with_capacity(256);
                'read: loop {
                    if !wait_ready(raw, libc::POLLIN, shutdown.as_raw_fd()) {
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
                    const FEED_CHUNK_SIZE: usize = 8192;
                    loop {
                        let mut sync_active = false;
                        for chunk in buf[..chunk_len].chunks(FEED_CHUNK_SIZE) {
                            sync_active = feed_output(&grid, &mut parser, chunk, &mut reply, |job| job.decode());
                        }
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

fn set_cloexec(fd: RawFd) {
    // SAFETY: fcntl on a descriptor we own.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

fn dup_cloexec(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: dup of a valid fd; the returned descriptor is owned by the caller.
    let new_fd = unsafe { libc::dup(fd) };
    if new_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    set_cloexec(new_fd);
    Ok(unsafe { OwnedFd::from_raw_fd(new_fd) })
}

/// Block until `fd` reports `events` (or hangs up / errors). Returns `false` once the
/// shutdown pipe becomes readable or is closed.
fn wait_ready(fd: RawFd, events: libc::c_short, shutdown: RawFd) -> bool {
    loop {
        let mut fds = [
            libc::pollfd { fd, events, revents: 0 },
            libc::pollfd { fd: shutdown, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: fds is a valid array of two pollfd structs.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if fds[1].revents != 0 {
            return false;
        }
        if fds[0].revents != 0 {
            return true;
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
/// (not our child).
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

/// A shell's `$?` for a raw wait status: the exit code, or 128 + the signal
/// that killed the process.
pub fn exit_code_from_wait_status(status: libc::c_int) -> i32 {
    if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        libc::WEXITSTATUS(status)
    }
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

    #[test]
    fn kitty_file_reads_are_deferred_and_ui_clear_cancels_inflight_image() {
        let grid = Arc::new(Mutex::new(Grid::new(80, 24)));
        let mut parser = vte::Parser::new();
        let mut reply = Vec::new();
        let path = std::env::temp_dir().join(format!("tty-graphics-protocol-deferred-{}-{}.raw",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, &[255, 0, 0, 255]).unwrap();
        drop(file);
        let mut encoded = String::new();
        const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for bytes in path.to_str().unwrap().as_bytes().chunks(3) {
            let n = (bytes[0] as u32) << 16 | (*bytes.get(1).unwrap_or(&0) as u32) << 8 | *bytes.get(2).unwrap_or(&0) as u32;
            for i in 0..=bytes.len() { encoded.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char); }
        }
        let stream = format!("\x1b_Ga=T,t=t,i=8,f=32,s=1,v=1,C=1;{encoded}\x1b\\");
        feed_output(&grid, &mut parser, stream.as_bytes(), &mut reply, |job| {
            // Emulate a slow filesystem at the decode boundary. The UI can
            // still acquire its guard while the reader is stalled here.
            let other = Arc::clone(&grid);
            let ui = std::thread::spawn(move || {
                assert!(other.try_lock().is_some());
            });
            std::thread::sleep(std::time::Duration::from_millis(20));
            ui.join().unwrap();
            assert!(path.exists(), "temporary input has not been read under the grid lock");
            job.decode()
        });
        assert!(!path.exists(), "temporary medium is removed after reading");
        assert_eq!(&*grid.lock().graphics.image(8).unwrap().rgba, &[255, 0, 0, 255]);
        assert!(String::from_utf8_lossy(&reply).contains("i=8;OK"));
        reply.clear();
        // A denied path must still pass through the unlocked job, returning
        // exactly the same uniform protocol error as synchronous decoding.
        feed_output(&grid, &mut parser, b"\x1b_Ga=t,t=f,i=9,f=32,s=1,v=1;L2V0Yy9wYXNzd2Q=\x1b\\", &mut reply, |job| {
            assert!(grid.try_lock().is_some());
            job.decode()
        });
        assert!(String::from_utf8_lossy(&reply).contains("EPERM"));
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
        let pty = spawn_hermetic_login_shell();
        let pid = pty.pid;
        let (tx, rx) = std::sync::mpsc::channel();
        pty.spawn_reader(Arc::new(Mutex::new(Grid::new(80, 24))), || {}, move |_| {
            let _ = tx.send(());
        })
        .expect("spawn reader");

        // Far more than the kernel PTY buffer: must be queued, not block the caller.
        let payload = vec![b'x'; 4 << 20];
        let start = std::time::Instant::now();
        pty.write(&payload).unwrap();
        assert!(start.elapsed() < std::time::Duration::from_millis(200));

        drop(pty);
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("reader thread exits");
        // Reaped: the pid no longer exists as our child (not even as a zombie).
        let r = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        assert_eq!(r, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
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
            let g = notify_grid.lock();
            let _ = tx.send(g.display_row(0).iter().filter_map(|c| char::from_u32(c.codepoint)).collect::<String>());
        }, |_| {})
        .expect("spawn reader");
        let wait_for = |text: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while let Ok(row) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
                if row.contains(text) {
                    return true;
                }
            }
            false
        };
        assert!(wait_for("READY"), "the trap is installed");
        pty.resignal_winch();
        assert!(wait_for("WINCHED"), "SIGWINCH delivered without a size change");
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
            let g = notify_grid.lock();
            let _ = tx.send(g.display_row(0).iter().filter_map(|c| char::from_u32(c.codepoint)).collect::<String>());
        }, |_| {}, batching, dup_cloexec, |task| std::thread::Builder::new().spawn(task))
        .expect("spawn reader");
        let deadline = || std::time::Instant::now() + std::time::Duration::from_secs(10);
        let until = deadline();
        while let Ok(row) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            if row.contains("READY") { break; }
        }
        pty.resize(100, 30, 8, 16);
        let until = deadline();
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
        let row = |g: &Grid| g.display_row(0).iter().filter_map(|c| char::from_u32(c.codepoint)).collect::<String>();
        let (tx, rx) = std::sync::mpsc::channel();
        let notify_grid = grid.clone();
        let batching = OutputBatching { redraw_idle_ms: 2000, redraw_max_ms: 5000 };
        pty.spawn_reader_using(grid.clone(), move || { let _ = tx.send(row(&notify_grid.lock())); },
            |_| {}, batching, dup_cloexec, |task| std::thread::Builder::new().spawn(task))
        .expect("spawn reader");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while let Ok(text) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            if text.contains("READY") { break; }
        }
        signal(&pty);
        // Watch the grid as a frame would until the redraw completes.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (mut saw_half_done, mut unheld) = (false, Vec::new());
        loop {
            let g = grid.lock();
            let text = row(&g);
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

    /// A login `/bin/sh` runs `$ENV` and `$HOME/.profile`: tests keep the host's
    /// out with an empty `ENV` and a `HOME` that does not exist.
    const HERMETIC_LOGIN_ENV: [(&str, &str); 2] = [("ENV", ""), ("HOME", "/nonexistent/litty-test-home")];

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
            None, None, false, |w| warning = Some(w)).expect("spawn a shell");
        pty.write(b"exit\r").ok();
        assert_eq!(shell, login, "the passwd shell must be consulted");
        assert_eq!(warning.as_deref(), Some(format!("litty: SHELL={lock} locks the account; starting {login}").as_str()));
    }

    /// A pane running a login `/bin/sh` through the production spawn path,
    /// without the host's `$SHELL` or startup files.
    fn spawn_hermetic_login_shell() -> Pty {
        Pty::spawn_first_shell(Some("/bin/sh"), || None, &HERMETIC_LOGIN_ENV, (80, 24), (8, 16), None, None, false, |_| {})
            .expect("spawn /bin/sh").0
    }

    /// Spawns `script` as `$SHELL` with `/bin/sh` as the login shell and
    /// returns the warning and whether the pane printed the `SHELL` it got.
    fn shell_exec_fallback(script: &ShellScript) -> (Option<String>, bool) {
        assert!(is_executable_file(script.path()), "the pre-check must pass so only exec fails");
        let mut warning = None;
        let (pty, _) = Pty::spawn_first_shell(Some(script.path()), || Some("/bin/sh".into()), &HERMETIC_LOGIN_ENV, (80, 24), (8, 16),
            None, None, false, |w| warning = Some(w)).expect("spawn a shell");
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
                &HERMETIC_LOGIN_ENV, (80, 24), (8, 16), None, None, false, |_| {}).expect("spawn a shell");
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
    fn spawn_test_shell() -> Pty {
        Pty::spawn_program("/bin/sh", &["sh"], &[("ENV", "")], (80, 24), (8, 16)).expect("spawn /bin/sh")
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
            Some(&original), None, Some(setup), false).unwrap();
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
            Some(&removed), None, Some(setup), false);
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
            let result = Pty::spawn_command("/litty/nonexistent-shell", None, &[], 80, 24, 8, 16, Some("/tmp"), None, true);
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
        let result = Pty::spawn_command("/litty/nonexistent-shell", None, &[], 80, 24, 8, 16, Some("/tmp"), None, true);
        assert!(result.is_err(), "a failed exec must not acknowledge a running shell");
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
}

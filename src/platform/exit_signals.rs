//! Remove this instance's activation endpoint when SIGTERM, SIGHUP or SIGINT
//! ends the process (ISSUE-046); the process still dies of the signal.
//! Crashes and SIGKILL leave a tombstone that the next start prunes.
//!
//! Also ends child processes that must not outlive this one, on these signals and on
//! every regular exit: none of them runs the destructors of other threads.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];
static SOCKET: AtomicPtr<libc::c_char> = AtomicPtr::new(std::ptr::null_mut());
static DIR: AtomicPtr<libc::c_char> = AtomicPtr::new(std::ptr::null_mut());
/// Forked children (before exec) must not remove the parent's endpoint.
static OWNER: AtomicI32 = AtomicI32::new(0);

/// PIDs of the children to end, 0 where free. More at a time than this are not covered.
static CHILDREN: [AtomicI32; 64] = [const { AtomicI32::new(0) }; 64];
static CHILDREN_OWNER: AtomicI32 = AtomicI32::new(0);
static EXITING: AtomicBool = AtomicBool::new(false);

/// Holds a child's slot; drop it as soon as the child was waited for, since its PID
/// can then name another process.
#[derive(Debug)]
pub(crate) struct KillOnExit(Option<&'static AtomicI32>);

/// End `child` with this process, unless that crashes or gets a SIGKILL.
pub(crate) fn kill_on_exit(child: &std::process::Child) -> KillOnExit {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain FFI; the handler is a function without captured state.
        unsafe {
            CHILDREN_OWNER.store(libc::getpid(), Ordering::SeqCst);
            libc::atexit(kill_children);
        }
        // Without the signal handler a regular exit is still covered.
        let _ = install();
    });
    let pid = child.id() as libc::pid_t;
    let slot = CHILDREN.iter().find(|s| s.compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst).is_ok());
    // Started while the process was already ending.
    if EXITING.load(Ordering::SeqCst) {
        kill_children();
    }
    KillOnExit(slot)
}

impl Drop for KillOnExit {
    fn drop(&mut self) {
        if let Some(slot) = self.0 {
            slot.store(0, Ordering::SeqCst);
        }
    }
}

/// Async-signal-safe only: atomics, getpid, kill.
extern "C" fn kill_children() {
    EXITING.store(true, Ordering::SeqCst);
    // SAFETY: plain FFI; a slot is freed as soon as its child was waited for.
    unsafe {
        if libc::getpid() != CHILDREN_OWNER.load(Ordering::SeqCst) {
            return;
        }
        for slot in &CHILDREN {
            let pid = slot.swap(0, Ordering::SeqCst);
            if pid > 0 {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

/// Tests that register in this process share the one slot above.
#[cfg(test)]
pub(crate) static SLOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug)]
pub(crate) struct ExitSignalCleanup(());

pub(crate) fn remove_on_exit_signal(socket: &Path, dir: &Path) -> io::Result<ExitSignalCleanup> {
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    // Both conversions before any `into_raw`, so an error leaks nothing.
    let (socket, dir) = (c(socket)?, c(dir)?);
    let socket = socket.into_raw();
    if SOCKET
        .compare_exchange(std::ptr::null_mut(), socket, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        unsafe { drop(CString::from_raw(socket)) };
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exit-signal cleanup already registered",
        ));
    }
    DIR.store(dir.into_raw(), Ordering::SeqCst);
    OWNER.store(unsafe { libc::getpid() }, Ordering::SeqCst);
    let cleanup = ExitSignalCleanup(());
    // On failure `cleanup` drops here and frees both slots. `install` caches
    // its result, so a later registration fails the same way.
    install()?;
    Ok(cleanup)
}

impl Drop for ExitSignalCleanup {
    fn drop(&mut self) {
        // `swap` hands each path to one owner: a handler that took it first
        // keeps it (and the process dies), else it is freed here.
        for slot in [&DIR, &SOCKET] {
            let p = slot.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !p.is_null() {
                unsafe { drop(CString::from_raw(p)) }
            }
        }
    }
}

/// Install the handler once, only over the default action: a signal the
/// launcher ignored (`nohup`) stays ignored.
fn install() -> io::Result<()> {
    static ONCE: std::sync::OnceLock<Result<(), io::ErrorKind>> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        for sig in SIGNALS {
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &mut old) != 0 {
                    return Err(io::Error::last_os_error().kind());
                }
                if old.sa_sigaction != libc::SIG_DFL {
                    continue;
                }
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                new.sa_flags = libc::SA_RESETHAND;
                libc::sigfillset(&mut new.sa_mask);
                if libc::sigaction(sig, &new, std::ptr::null_mut()) != 0 {
                    return Err(io::Error::last_os_error().kind());
                }
            }
        }
        Ok(())
    })
    .map_err(io::Error::from)
}

/// Async-signal-safe only: atomics, getpid, kill, unlink, rmdir, signal, raise.
extern "C" fn on_signal(sig: libc::c_int) {
    kill_children();
    unsafe {
        if libc::getpid() == OWNER.load(Ordering::SeqCst) {
            let socket = SOCKET.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !socket.is_null() {
                libc::unlink(socket);
            }
            let dir = DIR.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !dir.is_null() {
                libc::rmdir(dir);
            }
        }
        // SA_RESETHAND restored the default; the raised signal is blocked
        // until this returns, then ends the process with its own status.
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs only as the child of the tests below.
    #[test]
    #[ignore]
    fn child() {
        let (Ok(sig), Ok(dir)) = (
            std::env::var("LITTY_EXIT_SIGNAL_CHILD"),
            std::env::var("LITTY_EXIT_SIGNAL_DIR"),
        ) else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let sig: libc::c_int = sig.parse().unwrap();
        // The parent's shell may have started `cargo test` with this signal
        // ignored (`nohup`, `cmd &`), and `Command` keeps an inherited SIG_IGN.
        let disposition = if std::env::var_os("LITTY_EXIT_SIGNAL_IGNORE").is_some() {
            libc::SIG_IGN
        } else {
            libc::SIG_DFL
        };
        unsafe { libc::signal(sig, disposition) };
        // Proves to the parent that this test body ran (libtest exits 0 when
        // `--exact` matches nothing).
        std::fs::write(dir.with_extension("ran"), b"1").unwrap();
        let _cleanup =
            remove_on_exit_signal(&dir.join("s"), &dir).expect("register exit-signal cleanup");
        unsafe { libc::raise(sig) };
        // Reached only when the signal is ignored.
    }

    /// Run `child` in a fresh process with endpoint stand-ins in a unique
    /// temp dir; asserts the child body really ran.
    fn run_child(sig: libc::c_int, ignore: bool) -> (std::process::ExitStatus, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("litty-exit-signal-{}-{n}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("s"), b"").unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "platform::exit_signals::tests::child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("LITTY_EXIT_SIGNAL_CHILD", sig.to_string())
        .env("LITTY_EXIT_SIGNAL_DIR", &dir)
        .stdout(std::process::Stdio::null());
        if ignore {
            cmd.env("LITTY_EXIT_SIGNAL_IGNORE", "1");
        }
        let status = cmd.status().unwrap();
        let marker = dir.with_extension("ran");
        assert!(marker.exists(), "child test did not run (wrong --exact path?)");
        std::fs::remove_file(marker).unwrap();
        (status, dir)
    }

    #[test]
    fn each_exit_signal_removes_the_endpoint_and_still_kills() {
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            let (status, dir) = run_child(sig, false);
            assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(sig));
            assert!(!dir.exists(), "signal {sig} left {}", dir.display());
        }
    }

    #[test]
    fn an_ignored_signal_stays_ignored_and_keeps_the_endpoint() {
        let (status, dir) = run_child(libc::SIGHUP, true);
        assert!(status.success());
        assert!(dir.join("s").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_registration_is_refused_and_drop_frees_the_slot() {
        let _slot = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Paths are only stored here; nothing is created or removed.
        let dir = std::env::temp_dir().join(format!("litty-exit-signals-{}", std::process::id()));
        let first = remove_on_exit_signal(&dir.join("s"), &dir).unwrap();
        assert_eq!(
            remove_on_exit_signal(&dir.join("s"), &dir).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(first);
        drop(remove_on_exit_signal(&dir.join("s"), &dir).unwrap());
    }
}

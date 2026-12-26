//! `custom-shader` translation (naga: GLSL to the backend's shader code) in a
//! short-lived child process of Litty itself. naga can panic or overflow its
//! stack on a malformed shader, and the release build aborts on a panic: in a
//! process of its own the shader is only skipped, and a hang is cut off.
//!
//! The child takes the GLSL on stdin and answers on stdout with the length of
//! the code (4 bytes, little-endian) and the code, or with the error on stderr
//! and a non-zero exit.
//!
//! Every window loads the shaders, so what the child answered is kept for the
//! process ([`Cache`]): a new window starts no child for a shader that is
//! already translated, also after a self-update.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The hidden command-line action that runs [`run_child`].
pub(crate) const ACTION: &str = "+translate-shader";
/// For one shader's translation and its pipeline (`render::shader_builds`),
/// which take milliseconds; the rest is room for a loaded machine.
pub(crate) const PER_SHADER: Duration = Duration::from_secs(2);
/// Shaders load on the UI thread: the longest they may hold it up, those of
/// all windows that load in one turn of the event loop together.
pub(crate) const PER_LOAD: Duration = Duration::from_secs(4);
/// The child's own limit, for when Litty ends before it: past the one Litty
/// kills it at.
const CHILD_SECS: libc::c_uint = 2 * PER_SHADER.as_secs() as libc::c_uint;
const MAX_OUTPUT: usize = 4 << 20;
const MAX_ERRORS: usize = 64 << 10;
/// Exit status for a shader that does not translate.
const REJECTED: i32 = 1;
/// Exit status of a child that could not do its job, whatever the shader.
const UNABLE: i32 = 3;
/// Exit status of a child that would have died of a signal.
const CRASHED: i32 = 70;
/// Exit status of a panic.
const PANICKED: i32 = 101;
/// How `cli` of a version without [`ACTION`] exits on it.
const UNKNOWN_ACTION: i32 = 2;
pub(crate) const GONE: &str = "restart Litty to load custom shaders: it was updated, moved or deleted while it was running";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The child's side of [`in_child`]; returns its exit status. `version` is the
/// caller's: after a self-update the binary at our path may be another one,
/// whose output the running app could not use.
pub(crate) fn run_child(version: &str) -> i32 {
    exit_instead_of_crashing();
    limit_run_time();
    if version != VERSION {
        eprint!("{GONE}");
        return UNABLE;
    }
    let mut glsl = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut glsl) {
        eprint!("cannot read the shader: {e}");
        return UNABLE;
    }
    let code = match crate::render::backend::translate_postfx(&glsl) {
        Ok(code) => code,
        Err(e) => {
            eprint!("{e}");
            return REJECTED;
        }
    };
    let mut out = std::io::stdout().lock();
    let written = u32::try_from(code.len())
        .map_err(std::io::Error::other)
        .and_then(|len| out.write_all(&len.to_le_bytes()))
        .and_then(|()| out.write_all(&code))
        .and_then(|()| out.flush());
    match written {
        Ok(()) => 0,
        Err(e) => {
            eprint!("cannot answer: {e}");
            UNABLE
        }
    }
}

extern "C" fn exit_on_signal(_: libc::c_int) {
    // SAFETY: `_exit` is async-signal-safe.
    unsafe { libc::_exit(CRASHED) }
}

/// A panic or a stack overflow must end this process without an abort, which
/// the OS would report as a crash of Litty (macOS shows a dialog for those).
fn exit_instead_of_crashing() {
    std::panic::set_hook(Box::new(|info| {
        let message = info.payload_as_str().unwrap_or("no message");
        eprint!("the shader translator failed on it ({message})");
        std::process::exit(PANICKED);
    }));
    // SAFETY: the action is zeroed (empty mask) with a handler that only
    // calls `_exit`. `SA_ONSTACK` uses the signal stack std set up, without
    // which a stack overflow could not run the handler.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = exit_on_signal as extern "C" fn(libc::c_int) as usize;
        action.sa_flags = libc::SA_ONSTACK;
        for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGTRAP] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// End this process at [`CHILD_SECS`], whatever naga is doing: Litty, which
/// ends it earlier, may be gone.
fn limit_run_time() {
    // SAFETY: both only set this process's timer and signal action. The
    // default one ends it without a crash report; a launcher may have left
    // the signal ignored, which an exec keeps.
    unsafe {
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
        libc::alarm(CHILD_SECS);
    }
}

/// Why a shader has no translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// About the shader's text: the same text fails the same way again.
    Shader(String),
    /// The translator reached no verdict: kept until a config reload.
    Retry(String),
    /// It got too little of the load's time to tell: not kept.
    NotTried(String),
}

impl Failure {
    pub(crate) fn into_message(self) -> String {
        match self {
            Failure::Shader(message) | Failure::Retry(message) | Failure::NotTried(message) => message,
        }
    }
}

/// What the translator answered, by the exact GLSL it was given. Holds the
/// shaders of the last load only, and nothing without `custom-shader`.
pub(crate) struct Cache(BTreeMap<String, Result<Vec<u8>, Failure>>);

impl Cache {
    pub(crate) const fn new() -> Self {
        Cache(BTreeMap::new())
    }

    /// The kept answer for `glsl`, else `translate`'s.
    pub(crate) fn translate(
        &mut self,
        glsl: &str,
        translate: &dyn Fn(&str) -> Result<Vec<u8>, Failure>,
    ) -> Result<Vec<u8>, Failure> {
        if let Some(kept) = self.0.get(glsl) {
            return kept.clone();
        }
        let answer = translate(glsl);
        if !matches!(answer, Err(Failure::NotTried(_))) {
            self.0.insert(glsl.to_string(), answer.clone());
        }
        answer
    }

    /// Forget every shader that is not among `used`.
    pub(crate) fn keep_only(&mut self, used: &[String]) {
        self.0.retain(|glsl, _| used.contains(glsl));
    }

    fn forget_retries(&mut self) {
        self.0.retain(|_, answer| !matches!(answer, Err(Failure::Retry(_))));
    }
}

static CACHE: Mutex<Cache> = Mutex::new(Cache::new());

/// The process's cache. Only the UI thread loads shaders.
pub(crate) fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// On a config reload: try again what timed out or could not be started.
pub(crate) fn retry_failures() {
    cache().forget_retries();
}

/// This binary. Linux can start the running one even after a self-update
/// replaced the file; elsewhere the child checks the version.
fn executable() -> std::io::Result<std::path::PathBuf> {
    if cfg!(target_os = "linux") { Ok("/proc/self/exe".into()) } else { std::env::current_exe() }
}

/// Translate `glsl` in a child process by `deadline`, at most [`PER_SHADER`]
/// away.
pub(crate) fn in_child(glsl: &str, deadline: Instant) -> Result<Vec<u8>, Failure> {
    let exe = executable().map_err(|e| Failure::Retry(format!("cannot locate Litty to translate it: {e}")))?;
    let allowed = deadline.saturating_duration_since(Instant::now());
    run(Command::new(exe).args([ACTION, VERSION]), glsl.as_bytes(), deadline).map_err(|failure| match failure {
        // Cut short by the shaders before it: it may well be a good one.
        Failure::Retry(message) if message == out_of_time() && allowed < PER_SHADER / 2 => {
            Failure::NotTried(message)
        }
        failure => failure,
    })
}

/// The advice comes first: the box in the window cuts a long line.
pub(crate) fn out_of_time() -> String {
    format!(
        "ran out of time; reload the config to try again ({} s for one shader, {} s for all)",
        PER_SHADER.as_secs(),
        PER_LOAD.as_secs()
    )
}

/// What an ended (or given up on) child left behind.
struct Answer {
    /// `None` when the system reaped it: a launcher may ignore `SIGCHLD`,
    /// which an exec keeps.
    status: Option<ExitStatus>,
    output: Vec<u8>,
    errors: Vec<u8>,
}

/// Feed `input` to `command` and return the code it answered with, by
/// `deadline`; the child is killed then, and reaped on every path.
fn run(command: &mut Command, input: &[u8], deadline: Instant) -> Result<Vec<u8>, Failure> {
    if Instant::now() >= deadline {
        return Err(Failure::NotTried(out_of_time()));
    }
    let failed = |e: std::io::Error| Failure::Retry(format!("cannot run the shader translator: {e}"));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => Failure::Retry(GONE.into()),
            _ => failed(e),
        })?;
    match exchange(&mut child, input, deadline) {
        Ok(Some(answer)) => verdict(answer),
        given_up => {
            // Still running; reaping fails harmlessly under an ignored SIGCHLD.
            let _ = child.kill();
            let _ = child.wait();
            Err(match given_up {
                Err(e) => failed(e),
                Ok(_) => Failure::Retry(out_of_time()),
            })
        }
    }
}

fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is an open pipe of the caller's.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Read what is there; the pipe is closed at its end, or one read past
/// `limit`, so that a child that writes on fails instead of blocking.
fn drain(pipe: &mut Option<impl Read>, into: &mut Vec<u8>, limit: usize) {
    let mut chunk = [0; 16 * 1024];
    while let Some(reader) = pipe {
        match reader.read(&mut chunk) {
            Ok(0) => *pipe = None,
            Ok(n) => {
                into.extend_from_slice(&chunk[..n]);
                if into.len() > limit {
                    *pipe = None;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            // A short answer, which the exit status explains.
            Err(_) => *pipe = None,
        }
    }
}

/// Write `input` and read both outputs until the child ends; `None` at
/// `deadline`. The child's end, not the pipes', ends the answer: what it wrote
/// is in them by then, while another process may hold their other end open
/// for as long as it likes (one started meanwhile can inherit it).
fn exchange(child: &mut Child, input: &[u8], deadline: Instant) -> std::io::Result<Option<Answer>> {
    let (mut stdin, mut stdout, mut stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let fds = [
        stdin.as_ref().map(AsRawFd::as_raw_fd),
        stdout.as_ref().map(AsRawFd::as_raw_fd),
        stderr.as_ref().map(AsRawFd::as_raw_fd),
    ];
    for fd in fds.into_iter().flatten() {
        set_nonblocking(fd)?;
    }
    let (mut sent, mut output, mut errors) = (0, Vec::new(), Vec::new());
    loop {
        if let Some(pipe) = &mut stdin {
            match pipe.write(&input[sent..]) {
                Ok(n) => sent += n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                // The child stopped reading; its status says why.
                Err(_) => sent = input.len(),
            }
            if sent == input.len() {
                stdin = None;
            }
        }
        // Asked before reading, so that an ended child's last bytes are read.
        let ended = match child.try_wait() {
            Ok(status) => status.map(Some),
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Some(None),
            Err(e) => return Err(e),
        };
        drain(&mut stdout, &mut output, MAX_OUTPUT);
        drain(&mut stderr, &mut errors, MAX_ERRORS);
        if let Some(status) = ended {
            return Ok(Some(Answer { status, output, errors }));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let open = |fd: Option<RawFd>, events| libc::pollfd { fd: fd.unwrap_or(-1), events, revents: 0 };
        let mut waits = [
            open(stdin.as_ref().map(AsRawFd::as_raw_fd), libc::POLLOUT),
            open(stdout.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
            open(stderr.as_ref().map(AsRawFd::as_raw_fd), libc::POLLIN),
        ];
        // The child's end is no descriptor, so look for it now and then, and
        // soon once both outputs are closed.
        let nap = if stdout.is_none() && stderr.is_none() { 1 } else { 10 };
        let timeout = left.min(Duration::from_millis(nap)).as_millis().max(1) as libc::c_int;
        // SAFETY: `waits` outlives the call; `poll` skips negative descriptors.
        // A failure (a signal) only makes the loop come round early.
        unsafe { libc::poll(waits.as_mut_ptr(), waits.len() as libc::nfds_t, timeout) };
    }
}

/// The code in a child's stdout, when all of it arrived.
fn unframe(output: &[u8]) -> Option<&[u8]> {
    let (len, code) = output.split_first_chunk::<4>()?;
    (u32::from_le_bytes(*len) as usize == code.len()).then_some(code)
}

fn verdict(answer: Answer) -> Result<Vec<u8>, Failure> {
    use Failure::{Retry, Shader};
    if answer.output.len() > MAX_OUTPUT {
        return Err(Shader("its translation is too large".into()));
    }
    let message = String::from_utf8_lossy(&answer.errors).trim_end().to_string();
    let stopped = || match answer.status {
        Some(status) => format!("the shader translator stopped ({status})"),
        None => "the shader translator stopped".into(),
    };
    let or_stopped = |message: String| if message.is_empty() { stopped() } else { message };
    match answer.status.map(|status| status.code()) {
        // Without a status the answer alone decides.
        Some(Some(0)) | None => match unframe(&answer.output) {
            Some(code) => Ok(code.to_vec()),
            None => Err(Retry(or_stopped(message))),
        },
        Some(Some(REJECTED | PANICKED)) => Err(Shader(or_stopped(message))),
        Some(Some(CRASHED)) => {
            Err(Shader("the shader translator crashed on it (is it nested very deeply, or huge?)".into()))
        }
        Some(Some(UNKNOWN_ACTION)) => Err(Retry(GONE.into())),
        _ => Err(Retry(or_stopped(message))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::postfx;

    /// Set for a re-run of this test binary that is to act as the child.
    const CHILD_ENV: &str = "LITTY_TEST_TRANSLATE_SHADER";

    /// Not a test of its own: [`translate_in_a_process`] runs it.
    #[test]
    fn child_entry() {
        if std::env::var_os(CHILD_ENV).is_some() {
            std::process::exit(run_child(VERSION));
        }
    }

    /// The real child side in a process of its own. Its stdout also holds the
    /// test harness's lines, so only failures are read from it.
    fn translate_in_a_process(user: &str) -> Result<Vec<u8>, Failure> {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "render::translator::tests::child_entry", "--nocapture"])
            .env(CHILD_ENV, "1");
        run(&mut command, postfx::wrap(user).as_bytes(), Instant::now() + Duration::from_secs(60))
    }

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    fn failure(script: &str) -> Failure {
        run(&mut sh(script), b"", soon()).unwrap_err()
    }

    /// `payload` as the child answers with it.
    fn framed(payload: &[u8]) -> Vec<u8> {
        [&(payload.len() as u32).to_le_bytes(), payload].concat()
    }

    /// `printf` for the frame of `abc`.
    const PRINT_ABC: &str = "printf '\\003\\000\\000\\000abc'";

    /// naga 30.0.2 panics on this one (`front/mod.rs`); the release build
    /// aborts on a panic.
    #[test]
    fn a_shader_that_makes_naga_panic_is_an_error() {
        let user = "const float S = iChannel0;\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(S); }";
        let err = translate_in_a_process(user).unwrap_err();
        assert!(matches!(&err, Failure::Shader(m) if m.contains("failed on it (index out of bounds")), "{err:?}");
    }

    #[test]
    fn a_stack_overflow_is_an_error_and_not_a_crash() {
        let deep = format!(
            "void mainImage(out vec4 o, in vec2 f) {{ o = vec4({}1.0{}); }}",
            "(".repeat(100_000),
            ")".repeat(100_000)
        );
        let err = translate_in_a_process(&deep).unwrap_err();
        assert!(matches!(&err, Failure::Shader(m) if m.contains("crashed on it")), "{err:?}");
    }

    #[test]
    fn a_compile_error_comes_back_from_the_child() {
        let err = translate_in_a_process("void mainImage(out vec4 o, in vec2 f) {\n o = nope;\n}").unwrap_err();
        assert!(matches!(&err, Failure::Shader(m) if m.starts_with("line 2: ") && m.contains("nope")), "{err:?}");
    }

    #[test]
    fn a_child_that_never_answers_is_killed_and_reaped() {
        let pid_file = std::env::temp_dir().join(format!("litty-translator-{}", std::process::id()));
        let mut command = sh("echo $$ > \"$0\"; exec sleep 60");
        command.arg(&pid_file);
        let started = Instant::now();
        // More input than a pipe holds, which the child never reads.
        let err = run(&mut command, &vec![b'x'; 1 << 20], started + Duration::from_secs(5)).unwrap_err();
        assert_eq!(err, Failure::Retry(out_of_time()));
        assert!(started.elapsed() < Duration::from_secs(30));
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        std::fs::remove_file(pid_file).unwrap();
        // SAFETY: signal 0 only asks whether the process still exists; a
        // zombie would.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }

    /// Another process can hold the pipes: one that inherited them while the
    /// child was being started, or the child's own. The deadline still holds.
    #[test]
    fn a_process_that_keeps_the_pipes_open_does_not_stall() {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(5);
        // The child ends, its own child lives on: the answer is used.
        let script = format!("sleep 60 & {PRINT_ABC}; exit 0");
        assert_eq!(run(&mut sh(&script), b"", deadline).unwrap(), b"abc");
        let err = run(&mut sh("sleep 60 & exit 0"), b"", deadline).unwrap_err();
        assert!(matches!(err, Failure::Retry(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        // The child is killed, its own child survives.
        let started = Instant::now();
        let err = run(&mut sh("sleep 60 & exec sleep 60"), b"", started + Duration::from_secs(1)).unwrap_err();
        assert_eq!(err, Failure::Retry(out_of_time()));
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    /// Run in a process of its own, as the disposition is the whole process's.
    #[test]
    fn ignored_sigchld_entry() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        // SAFETY: this process runs this test alone and exits with it.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
        assert_eq!(run(&mut sh(PRINT_ABC), b"", soon()).unwrap(), b"abc");
        assert_eq!(failure("echo boom >&2; exit 1"), Failure::Retry("boom".into()));
        assert_eq!(failure("printf '\\011\\000\\000\\000abc'"), Failure::Retry("the shader translator stopped".into()));
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(run(&mut sh("exec sleep 60"), b"", deadline).unwrap_err(), Failure::Retry(out_of_time()));
    }

    #[test]
    fn a_launcher_that_ignores_sigchld_changes_nothing() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "render::translator::tests::ignored_sigchld_entry", "--nocapture"])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn a_used_up_budget_starts_no_child() {
        let err = run(&mut Command::new("/nonexistent"), b"", Instant::now()).unwrap_err();
        assert_eq!(err, Failure::NotTried(out_of_time()));
    }

    #[test]
    fn full_pipes_in_both_directions_do_not_stall() {
        let input = vec![b'x'; 1 << 20];
        let echoed = run(&mut Command::new("/bin/cat"), &framed(&input), soon()).unwrap();
        assert_eq!(echoed, input);
        // Both outputs fill before the input is read.
        let mut command = sh("head -c 60000 /dev/zero >&2; printf '\\100\\102\\017\\000'; head -c 1000000 /dev/zero; cat >/dev/null");
        assert_eq!(run(&mut command, &input, soon()).unwrap().len(), 1_000_000);
    }

    #[test]
    fn output_is_capped() {
        let err = failure("head -c 8000000 /dev/zero");
        assert!(matches!(&err, Failure::Shader(m) if m.contains("too large")), "{err:?}");
        let err = failure("head -c 8000000 /dev/zero >&2; exit 1").into_message();
        assert!(err.len() <= MAX_ERRORS + 16 * 1024, "{}", err.len());
    }

    /// Only a verdict on the text is kept past a config reload.
    #[test]
    fn every_failure_is_an_error_message() {
        assert_eq!(failure("echo boom >&2; exit 1"), Failure::Shader("boom".into()));
        assert!(matches!(failure("exit 70"), Failure::Shader(m) if m.contains("crashed")));
        assert_eq!(failure("echo full >&2; exit 3"), Failure::Retry("full".into()));
        assert!(matches!(failure("exit 0"), Failure::Retry(m) if m.contains("stopped")));
        assert!(matches!(failure("kill -9 $$"), Failure::Retry(m) if m.contains("stopped")));
        // A version without the action, and a binary that is gone.
        assert_eq!(failure("echo \"unknown option\" >&2; exit 2"), Failure::Retry(GONE.into()));
        assert_eq!(run(&mut Command::new("/nonexistent"), b"", soon()).unwrap_err(), Failure::Retry(GONE.into()));
    }

    #[test]
    fn answers_are_kept_until_a_retry_or_until_the_shader_is_gone() {
        let asked = std::cell::Cell::new(0);
        let translate = |glsl: &str| {
            asked.set(asked.get() + 1);
            match glsl {
                "good" => Ok(vec![1]),
                "bad" => Err(Failure::Shader("no".into())),
                "slow" => Err(Failure::Retry("slow".into())),
                _ => Err(Failure::NotTried("late".into())),
            }
        };
        let mut cache = Cache::new();
        let ask = |cache: &mut Cache| {
            asked.set(0);
            for glsl in ["good", "bad", "slow", "late"] {
                let _ = cache.translate(glsl, &translate);
            }
            asked.get()
        };
        assert_eq!(ask(&mut cache), 4);
        assert_eq!(cache.translate("good", &translate), Ok(vec![1]));
        assert_eq!(cache.translate("bad", &translate), Err(Failure::Shader("no".into())));
        assert_eq!(ask(&mut cache), 1, "only what was not tried");
        cache.forget_retries();
        assert_eq!(ask(&mut cache), 2, "and what to retry");
        cache.keep_only(&["good".to_string()]);
        assert_eq!(ask(&mut cache), 3);
        cache.keep_only(&[]);
        assert!(cache.0.is_empty());
    }
}

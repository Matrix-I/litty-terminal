//! Isolated PTY smoke tests for `yo` interception on zsh, Bash, fish, and nushell.
//!
//! Each test drives a real interactive shell with the Litty integration script
//! loaded. Run outside a PTY-restricted sandbox; no API keys or network
//! requests are used. A shell that is not installed is skipped, unless
//! `LITTY_REQUIRE_SHELLS` lists it: then the test fails.
#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{Error, ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

#[path = "../src/ai/abort_keys.rs"]
mod abort_keys;
#[path = "../src/require_shells.rs"]
mod require_shells;

/// How long a shell is silent before the harness takes it to be waiting.
const QUIET_MS: i32 = 200;
// A deadline bounds a stalled shell; protocol markers determine completion.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
/// The token Litty gives a pane's shell, as the marks below spell it.
const TOKEN: &str = "t0k";
/// What a shell asks its terminal, and what Litty replies: the cursor position,
/// and the device attributes, which fish 4 waits ten seconds for.
const QUERIES: [(&[u8], &[u8]); 3] =
    [(b"\x1b[6n", b"\x1b[1;1R"), (b"\x1b[c", b"\x1b[?62;4;22c"), (b"\x1b[0c", b"\x1b[?62;4;22c")];

/// An interactive shell attached to a fresh PTY, killed and cleaned up on drop.
struct Session {
    child: Child,
    master: Option<File>,
    home: PathBuf,
}

impl Session {
    fn spawn(program: &Path, args: &[String], home: &Path, extra_env: &[(&str, &Path)]) -> Self {
        let (mut master, mut slave) = (-1, -1);
        let mut size = libc::winsize { ws_row: 24, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: both out-pointers are valid; termios is optional (null). `winp` is
        // `*mut` on macOS but `*const` on Linux, so pass a raw pointer to fit both.
        let rc = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size)
        };
        assert_eq!(rc, 0, "openpty: {}", Error::last_os_error());
        // SAFETY: openpty returned two fresh descriptors that nothing else owns.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        // SAFETY: plain fcntl on a descriptor we own; keeps the master out of the child.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };

        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(home)
            .env("HOME", home)
            .env("ZDOTDIR", home)
            // Ubuntu's /etc/zsh/zshrc runs `compinit` unless this is set, and
            // that asks a question where a completion directory is writable by
            // others, as on CI's runners: no prompt comes.
            .env("skip_global_compinit", "1")
            // Inherited ones would lead fish and nushell to the host's files.
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .env("TERM", "xterm-256color")
            .env("PS1", "test> ")
            .env("HISTFILE", "/dev/null")
            .envs(extra_env.iter().copied())
            .stdin(Stdio::from(slave.try_clone().expect("dup slave")))
            .stdout(Stdio::from(slave.try_clone().expect("dup slave")))
            .stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe calls (setsid, ioctl) run after fork.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn shell");
        // Close the parent's copies of the slave so the master sees hangup.
        drop(command);
        Self { child, master: Some(File::from(master)), home: home.to_path_buf() }
    }

    fn write(&mut self, data: &[u8]) {
        self.master.as_mut().expect("open PTY master").write_all(data).expect("write to pty");
    }

    /// Replies to the queries that end in `data[scanned..]`; one can span two
    /// reads. Returns how far the data is looked at.
    fn reply_to_queries(&mut self, data: &[u8], scanned: usize) -> usize {
        for end in scanned + 1..=data.len() {
            if let Some((_, reply)) = QUERIES.iter().find(|(query, _)| data[..end].ends_with(query)) {
                self.write(reply);
            }
        }
        data.len()
    }

    /// Signal the foreground job as `Pty::resignal_winch` does.
    fn resignal_winch(&self) {
        let master = self.master.as_ref().expect("open PTY master").as_raw_fd();
        // SAFETY: `tcgetpgrp` only reads the terminal's foreground group.
        let pgrp = unsafe { libc::tcgetpgrp(master) };
        assert!(pgrp > 0, "tcgetpgrp: {}", Error::last_os_error());
        // SAFETY: plain signal send to the shell this test started.
        let sent = unsafe { libc::kill(-pgrp, libc::SIGWINCH) };
        assert_eq!(sent, 0, "SIGWINCH: {}", Error::last_os_error());
    }

    /// Reads until the shell has been silent for a while, so that it is waiting
    /// for a key, as it is when a person presses the next one. A Ctrl+C that
    /// reaches zsh or Bash while it still draws can go unnoticed until the next
    /// key, and nushell reads an Escape sent while it draws as part of a longer
    /// key.
    fn settle(&mut self) -> Vec<u8> {
        let mut data = Vec::new();
        let mut scanned = 0;
        let mut buf = [0u8; 65536];
        loop {
            let master = self.master.as_mut().expect("open PTY master");
            let mut pfd = libc::pollfd { fd: master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: `pfd` is a valid pollfd and nfds is 1.
            if unsafe { libc::poll(&mut pfd, 1, QUIET_MS) } <= 0 {
                return data;
            }
            let Ok(n @ 1..) = master.read(&mut buf) else { return data };
            assert!(data.len() + n <= MAX_CAPTURE_BYTES, "a shell that does not fall silent");
            data.extend_from_slice(&buf[..n]);
            scanned = self.reply_to_queries(&data, scanned);
        }
    }

    /// Wait for an observable boundary rather than assuming a shell finishes
    /// within a fixed scheduling window. Cursor queries can span PTY reads.
    fn read_until(&mut self, description: &str, complete: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let end = Instant::now() + READ_TIMEOUT;
        let mut data = Vec::new();
        let mut scanned = 0;
        let mut buf = [0u8; 65536];
        loop {
            if complete(&data) {
                return data;
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timeout waiting for {description}: {}", text(&data));
            let mut pfd = libc::pollfd {
                fd: self.master.as_ref().expect("open PTY master").as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout = i32::try_from(left.as_millis().max(1)).unwrap_or(i32::MAX);
            // SAFETY: `pfd` is a valid pollfd and nfds is 1.
            let ready = unsafe { libc::poll(&mut pfd, 1, timeout) };
            if ready < 0 {
                let error = Error::last_os_error();
                if error.kind() == ErrorKind::Interrupted {
                    continue;
                }
                panic!("poll while waiting for {description}: {error}");
            }
            if ready == 0 {
                continue;
            }
            match self.master.as_mut().expect("open PTY master").read(&mut buf) {
                Ok(0) => panic!("PTY closed while waiting for {description}: {}", text(&data)),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => panic!("PTY read while waiting for {description}: {error}: {}", text(&data)),
                Ok(n) => {
                    assert!(
                        data.len() + n <= MAX_CAPTURE_BYTES,
                        "excess output waiting for {description}"
                    );
                    data.extend_from_slice(&buf[..n]);
                    scanned = self.reply_to_queries(&data, scanned);
                }
            }
        }
    }

    /// A following shell command is an ordered barrier: any prompt redraws
    /// from the AI action must precede its execution marker. Submit the
    /// barrier with Line Feed (`\n`) rather than Carriage Return (`\r`):
    /// on Bash 4+ `\r` is macro-bound to a `bind -x` handler which forces
    /// Readline to redraw the prompt before accepting the line, inserting
    /// a false duplicate `133;B` mark into the barrier capture.
    ///
    /// Returns the capture up to the barrier's execution, and everything read
    /// from there on: had the typed line been run too, the first execution
    /// mark and what follows it would be that line's, not the barrier's.
    fn read_ai_query(&mut self) -> (Vec<u8>, Vec<u8>) {
        let mut output = self.read_until("complete AI payload", ai_query_ready);
        self.write(b":\n");
        let barrier = self.read_command();
        let execution = barrier.windows(5).position(|w| w == b"133;C").expect("barrier execution");
        output.extend_from_slice(&barrier[..execution]);
        (output, barrier[execution..].to_vec())
    }

    /// Run a command and read until it has finished, returning everything
    /// printed before that. Its output differs from the typed text, so neither
    /// the echo of the line nor an earlier command can end the capture.
    fn read_past_barrier(&mut self) -> Vec<u8> {
        self.write(b"printf 'LITTY_%s\\n' BARRIER\r");
        self.read_until("barrier output and next prompt", |data| {
            let Some(printed) = find(data, b"LITTY_BARRIER\r\n") else {
                return false;
            };
            let rest = &data[printed..];
            find(rest, b"133;D").is_some_and(|done| has(&rest[done..], b"133;B"))
        })
    }

    fn read_command(&mut self) -> Vec<u8> {
        self.read_until("command completion and next prompt", |data| {
            let Some(start) = data.windows(5).position(|w| w == b"133;C") else {
                return false;
            };
            let rest = &data[start..];
            let Some(done) = rest.windows(5).position(|w| w == b"133;D") else {
                return false;
            };
            has(&rest[done..], b"133;B")
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Release the terminal before waiting for child-side tty teardown.
        drop(self.master.take());
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn count(data: &[u8], needle: &[u8]) -> usize {
    data.windows(needle.len()).filter(|window| *window == needle).count()
}

fn has(data: &[u8], needle: &[u8]) -> bool {
    data.windows(needle.len()).any(|window| window == needle)
}

/// Removes CSI, OSC and two-byte escape sequences. Nushell colours each token
/// of the line it echoes, so typed text never appears contiguously in raw output.
fn strip_ansi(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] != 0x1b {
            out.push(data[i]);
            i += 1;
            continue;
        }
        i += 1;
        match data.get(i) {
            Some(b'[') => {
                i += 1;
                while i < data.len() && !(0x40..=0x7e).contains(&data[i]) {
                    i += 1;
                }
                i += 1;
            }
            Some(b']') => {
                i += 1;
                while i < data.len() && data[i] != 0x07 && !(data[i] == 0x1b && data.get(i + 1) == Some(&b'\\')) {
                    i += 1;
                }
                i += if data.get(i) == Some(&0x07) { 1 } else { 2 };
            }
            Some(_) => i += 1,
            None => {}
        }
    }
    out
}

/// How many prompts Litty takes to be ready: an end mark straight behind another
/// one is at the same place. fish 4 prints its own behind the integration's.
fn prompts_ready(data: &[u8]) -> usize {
    let mark = b"\x1b]133;B";
    let twice = |end: &[u8]| count(data, &[mark, end, mark].concat());
    count(data, mark) - twice(b"\x07") - twice(b"\x1b\\")
}

/// `data` up to the Enter at its last prompt. In zsh, a theme that rebuilds the
/// prompt gets the end mark once more at an Enter, at the same place.
fn before_next_enter<'a>(shell: &str, data: &'a [u8]) -> &'a [u8] {
    let announced = b"\x1b]778;t0k;prompt\x07";
    let last = data.windows(announced.len()).rposition(|window| window == announced).filter(|_| shell == "zsh");
    let entered = last.and_then(|last| Some(last + find(&data[last..], b"\x1b[?2004l")?));
    &data[..entered.unwrap_or(data.len())]
}

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

fn ai_query_ready(data: &[u8]) -> bool {
    let marker = b"\x1b]778;t0k;yo;";
    let Some(start) = data.windows(marker.len()).position(|w| w == marker) else {
        return false;
    };
    let rest = &data[start + marker.len()..];
    rest.contains(&0x07)
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| {
            fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// `which` for a shell a test cannot run without.
fn find_shell(name: &str) -> Option<PathBuf> {
    require_shells::or_skip(name, which(name))
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn base64_decode(input: &[u8]) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for &byte in input {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' => continue,
            other => panic!("invalid base64 byte {other:#x}"),
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Starts `shell` with the Litty integration loaded and `env` added to its
/// environment; `None` when the shell is not installed. Also returns what the
/// shell printed during startup.
fn launch(shell: &str, env: &[(&str, &Path)]) -> Option<(Session, Vec<u8>)> {
    launch_with(shell, env, "")
}

/// `launch` with the lines `rc` in the user's startup file. The integration is
/// loaded when they run, as in Litty: zsh and fish source it first, and Bash
/// reads them from `.bash_profile` before it installs its hooks.
fn launch_with(shell: &str, env: &[(&str, &Path)], rc: &str) -> Option<(Session, Vec<u8>)> {
    launch_behind(shell, env, "", rc)
}

/// `launch_with` with the lines `before` in front of the integration, where zsh
/// reads the startup file of the system.
fn launch_behind(shell: &str, env: &[(&str, &Path)], before: &str, rc: &str) -> Option<(Session, Vec<u8>)> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let binary = find_shell(shell)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("litty-yo-{shell}-{}-{unique}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).expect("create home");

    let data_dirs = home.join("data");
    let config_home = home.join(".config");
    let mut extra_env: Vec<(&str, &Path)> = vec![("LITTY_PANE_TOKEN", Path::new(TOKEN))];
    extra_env.extend(env);
    let args: Vec<String> = match shell {
        "zsh" => {
            let script = shell_quote(&root.join("src/shell/litty-integration.zsh"));
            fs::write(home.join(".zshrc"), format!("PROMPT='test> '\n{before}\nsource {script}\n{rc}")).expect("write .zshrc");
            vec!["-i".into()]
        }
        "fish" => {
            let config = home.join(".config/fish/config.fish");
            fs::create_dir_all(config.parent().expect("config dir")).expect("create fish config dir");
            let script = shell_quote(&root.join("src/shell/litty-integration.fish"));
            fs::write(&config, format!("source {script}\n{rc}")).expect("write config.fish");
            vec!["--interactive".into()]
        }
        "nu" => {
            // Mirror Litty's injection: the script is autoloaded from XDG_DATA_DIRS.
            let autoload = data_dirs.join("nushell/vendor/autoload");
            fs::create_dir_all(&autoload).expect("create nushell autoload dir");
            fs::copy(root.join("src/shell/litty.nu"), autoload.join("litty.nu")).expect("copy litty.nu");
            extra_env.push(("XDG_DATA_DIRS", &data_dirs));
            extra_env.push(("XDG_CONFIG_HOME", &config_home));
            if !rc.is_empty() {
                fs::create_dir_all(config_home.join("nushell")).expect("create nushell config dir");
                fs::write(config_home.join("nushell/config.nu"), rc).expect("write config.nu");
            }
            Vec::new()
        }
        _ => {
            if !rc.is_empty() {
                // Over the prompt of /etc/profile, which runs first, and without the
                // hooks of the host: in an array of them, a plain assignment in `rc`
                // replaces the first one only.
                fs::write(home.join(".bash_profile"), format!("unset PROMPT_COMMAND PS0\nPS1='test> '\n{rc}")).expect("write .bash_profile");
                extra_env.push(("LITTY_BASH_INJECT", Path::new("1")));
            }
            vec![
                "--noprofile".into(),
                "--rcfile".into(),
                root.join("src/shell/litty.bash").to_string_lossy().into_owned(),
                "-i".into(),
            ]
        }
    };

    let mut session = Session::spawn(&binary, &args, &home, &extra_env);
    let initial = session.read_until("integration startup and prompt", |data| {
        find(data, b"778;t0k;init").is_some_and(|init| data[init..].contains(&0x07)) && has(data, b"133;B")
    });
    assert!(has(&initial, b"778;t0k;init"), "{shell}: {}", text(&initial));
    Some((session, initial))
}

fn run(shell: &str) {
    run_with(shell, &[], "");
}

fn run_with(shell: &str, env: &[(&str, &Path)], rc: &str) {
    let Some((session, initial)) = launch_with(shell, env, rc) else { return };
    run_round(shell, session, &initial);
}

/// A question, the repaint after its answer, the suggestion with an edit, and a
/// plain command. `initial` is what the shell printed when it started.
fn run_round(shell: &str, mut session: Session, initial: &[u8]) {
    let query = "find files > 100MB; echo SHOULD_NOT_EXECUTE";
    let direct = has(initial, b"778;t0k;init;direct");
    let output = if direct {
        session.write(format!("yo {query}").as_bytes());
        session.read_until("typed query", |data| has(&strip_ansi(data), query.as_bytes()));
        session.settle();
        // What Litty sends when it takes the line over at Enter.
        session.write(abort_keys::abort_line(has(initial, b"778;t0k;init;abort-chord")));
        session.read_until("a new prompt", |data| new_prompt(shell, data));
        session.write(b"echo LITTY_CLEAR_DONE\r");
        let output = session.read_command();
        assert!(has(&output, b"LITTY_CLEAR_DONE"), "{shell}: {}", text(&output));
        assert!(!has(&output, b"SHOULD_NOT_EXECUTE\r\n"), "{shell}: {}", text(&output));
        output
    } else {
        session.write(format!("yo {query}\r").as_bytes());
        let (output, after) = session.read_ai_query();
        // A shell that runs the typed line after all prints the output of its
        // second command. It can be anywhere in what was read, or not have
        // arrived yet, so look at everything up to the end of one more command.
        let everything = [output.as_slice(), &after, &session.read_past_barrier()].concat();
        assert!(!has(&everything, b"SHOULD_NOT_EXECUTE\r\n"), "{shell}: typed line was run: {}", text(&everything));
        let marker: &[u8] = b"\x1b]778;t0k;yo;";
        let start = output
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap_or_else(|| panic!("{shell}: {}", text(&output)));
        let rest = &output[start + marker.len()..];
        let payload = rest.split(|&byte| byte == 0x07).next().unwrap_or(rest);
        let decoded = base64_decode(payload);
        assert_eq!(text(&decoded).trim(), query, "{shell}: {}", text(&output));
        // A second prompt-ready mark makes Litty draw `Thinking...` on a prompt the
        // shell is about to replace, leaving duplicate prompts on screen.
        assert_eq!(prompts_ready(before_next_enter(shell, rest)), 1, "{shell}: {}", text(&output));
        if shell == "zsh" {
            // The empty prompt zsh redraws for the abandoned `yo` line is erased
            // (one row for this test's single-line prompt) before the real one.
            assert!(has(rest, b"\x1b[1A\x1b[J"), "{shell}: {}", text(&output));
        }
        output
    };
    // Nothing may be run that the shell cannot find, `yo` included. zsh, Bash
    // and nushell say `not found`; fish says `Unknown command`.
    let plain = strip_ansi(&output);
    for message in ["not found", "Unknown command"] {
        assert!(!has(&plain, message.as_bytes()), "{shell}: {}", text(&output));
    }

    // Ask for a new prompt the way Litty does once the AI has answered: the
    // private chord, or SIGWINCH for a shell that asks for it. Either must
    // emit prompt-ready and run nothing.
    if has(initial, b"778;t0k;init;direct;winch") {
        session.resignal_winch();
    } else {
        session.write(b"\x1b[24;8~");
    }
    let repaint = session.read_until("repainted prompt", |data| has(data, b"133;B"));
    assert_clean_repaint(shell, &repaint);

    // Prefill alone cannot execute. An explicit Enter executes after edits.
    if has(initial, b"?2004h") {
        session.write(b"\x1b[200~printf AI_TEST\x1b[201~");
    } else {
        session.write(b"printf AI_TEST");
    }
    let prefill = session.read_until("editable prefill", |data| has(data, b"AI_TEST"));
    assert!(!has(&prefill, b"133;C"), "{shell}: {}", text(&prefill));
    session.write(b"_EDITED\r");
    let executed = session.read_command();
    assert!(has(&executed, b"AI_TEST_EDITED") && has(&executed, b"133;C"), "{shell}: {}", text(&executed));
    session.write(b"printf NORMAL_TEST\r");
    let normal = session.read_command();
    assert!(has(&normal, b"NORMAL_TEST") && has(&normal, b"133;C"), "{shell}: {}", text(&normal));
}

/// `/etc/profile` can put the machine's name in the Bash prompt. On a machine
/// with a long one the typed line would wrap, and Readline breaks a wrapped
/// line with a space and a CR, so no test would find the text it typed.
#[test]
fn a_startup_file_keeps_the_test_prompt_bash() {
    let Some((_session, initial)) = launch_with("bash", &[], "set -o vi\n") else { return };
    let plain = strip_ansi(&initial);
    let prompt = plain.rsplit(|&byte| byte == b'\n').next().unwrap_or(&plain);
    assert_eq!(text(prompt).trim_start_matches('\r'), "test> ");
}

/// The prompt after a finished command has both marks, once each and around
/// the prompt's text, and no hook failed.
fn assert_marked_prompt(output: &[u8], what: &str) {
    let done = find(output, b"133;D").expect("command end mark");
    let prompt = &output[done..];
    assert_eq!((count(prompt, b"133;A"), count(prompt, b"133;B")), (1, 1), "{what}: {}", text(output));
    let shown = strip_ansi(&prompt[find(prompt, b"133;A").expect("start mark")..find(prompt, b"133;B").expect("end mark")]);
    assert!(has(&shown, b"test> "), "{what}: marks not around the prompt: {}", text(output));
    assert!(!has(output, b"syntax error") && !has(output, b"command not found"), "{what}: {}", text(output));
}

/// Hooks in `PROMPT_COMMAND`, a string or an array, that build the prompt anew
/// each time, leave it alone, or add to its end; also with a `;`, a comment or
/// a line break at the end.
#[test]
fn prompt_command_hooks_keep_the_marks_bash() {
    for hooks in [
        r#"PROMPT_COMMAND='PS1="test> "'"#,
        r#"PROMPT_COMMAND='PS1="test> ";'"#,
        r#"PROMPT_COMMAND='PS1="test> " ; # git prompt'"#,
        "PROMPT_COMMAND='PS1=\"test> \"\n'",
        "PROMPT_COMMAND='true; '",
        r#"PROMPT_COMMAND=('PS1="test> ";')"#,
        r#"PROMPT_COMMAND='[[ $PS1 == *"+ " ]] || PS1="$PS1+ "'"#,
        r#"PROMPT_COMMAND='[[ $PS1 == "(venv) "* ]] || PS1="(venv) $PS1"'"#,
    ] {
        let Some((mut session, initial)) = launch_with("bash", &[], &format!("{hooks}\n")) else { return };
        assert!(!has(&initial, b"syntax error"), "{hooks}: {}", text(&initial));
        for _ in 0..3 {
            session.write(b"true\n");
            assert_marked_prompt(&session.read_command(), hooks);
        }
        session.write(b"echo LEN=${#PS1}\n");
        let first = text(&strip_ansi(command_span(&session.read_command())));
        session.write(b"echo LEN=${#PS1}\n");
        let second = text(&strip_ansi(command_span(&session.read_command())));
        assert_eq!(first, second, "{hooks}: the marks pile up");
    }
}

/// Where an unset variable is an error, set in a startup file or typed at the
/// prompt: nothing of the integration fails, with the variables that it reads
/// gone too, and the user's setting stays.
fn run_with_unset_an_error(shell: &str, startup: &[&str], option: &str) {
    let features = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("title,cursor"))];
    let complains = |data: &[u8]| ["unbound variable", "parameter not set"].iter().any(|error| has(data, error.as_bytes()));
    let check = |mut session: Session, initial: &[u8], what: &str| {
        assert!(!complains(initial), "{shell} {what:?}: {}", text(initial));
        session.write(b"echo \"FLAGS=[$-]\"\n");
        let output = session.read_command();
        let shown = text(&strip_ansi(command_span(&output)));
        let flags = shown.rsplit("FLAGS=[").next().and_then(|rest| rest.split(']').next()).unwrap_or_default();
        assert!(flags.contains('u') && !complains(&output), "{shell} {what:?}: {}", text(&output));
        assert!(has(&output, b"133;D;0") && has(&output, b"778;t0k;prompt\x07") && has(&output, b"133;A"), "{shell} {what:?}: {}", text(&output));
        // An empty line, which the Enter binding looks at too.
        session.write(b"\r");
        let output = session.read_until("the prompt after an empty line", |data| {
            find(data, b"778;t0k;prompt\x07").is_some_and(|announced| has(&data[announced..], b"133;B"))
        });
        assert!(!complains(&output), "{shell} {what:?}: {}", text(&output));
        run_round(shell, session, initial);
    };
    for env in [&[][..], &features] {
        for rc in startup {
            let Some((session, initial)) = launch_with(shell, env, rc) else { return };
            check(session, &initial, rc);
        }
        let Some((mut session, initial)) = launch_with(shell, env, "") else { return };
        session.write(format!("{option}\n").as_bytes());
        let output = session.read_command();
        assert!(!complains(&output), "{shell}: {}", text(&output));
        check(session, &initial, "typed");
    }
}

#[test]
fn unset_variables_are_an_error_bash() {
    let startup = [
        "set -u\n",
        "set -u\nPROMPT_COMMAND='true'\n",
        "set -u\nPROMPT_COMMAND=()\n",
        "set -u\nunset HOSTNAME HOME PS0 PROMPT_COMMAND\n",
    ];
    run_with_unset_an_error("bash", &startup, "set -u");
}

#[test]
fn unset_variables_are_an_error_zsh() {
    // The script loads before these lines, so load it once more after them.
    let script = shell_quote(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell/litty-integration.zsh"));
    let again = format!("setopt no_unset\nunset _litty_loaded LITTY_SHELL_INTEGRATION_FEATURES\nsource {script}\n");
    run_with_unset_an_error("zsh", &["setopt no_unset\n", &again], "setopt no_unset");
}

/// A command is marked as started once, also after the user has replaced what
/// Litty's mark is printed from, and the user's own part is kept.
fn run_start_mark(shell: &str, changes: &[&str]) {
    let features = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("title,cursor"))];
    for env in [&[][..], &features] {
        for change in changes {
            let Some((mut session, _)) = launch(shell, env) else { return };
            session.write(format!("{change}\n").as_bytes());
            session.read_command();
            for _ in 0..2 {
                session.write(b"echo STARTED\n");
                let output = session.read_until("the next prompt", |data| {
                    find(data, b"133;D;0").is_some_and(|done| has(&data[done..], b"133;B"))
                });
                assert_eq!(count(&output, b"\x1b]133;C"), 1, "{shell}: {change}: {}", text(&output));
                assert!(!change.contains("OWN") || has(&output, b"OWN-START"), "{shell}: {change}: {}", text(&output));
            }
        }
    }
}

#[test]
fn a_replaced_start_hook_keeps_the_start_mark_bash() {
    let Some(bash) = find_shell("bash") else { return };
    let changes: &[&str] = if has_ps0(&bash) { &["PS0=", "unset PS0", "PS0='OWN-START;'", "PS0=\"OWN-START;$PS0\"", "PS0+='OWN-START;'"] } else { &["PS0="] };
    run_start_mark("bash", changes);
}

fn has_ps0(bash: &Path) -> bool {
    let test = "(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404 ))";
    Command::new(bash).args(["-c", test]).status().is_ok_and(|status| status.success())
}

#[test]
fn a_replaced_start_hook_keeps_the_start_mark_zsh() {
    let changes = [
        "preexec_functions=()", "unset preexec_functions", "add-zsh-hook -d preexec _litty_preexec",
        "own() { print -n 'OWN-START;' }; preexec_functions=(own)", "own() { print -n 'OWN-START;' }; preexec_functions+=(own)",
    ];
    run_start_mark("zsh", &changes);
    // Options and variables that change how an array is read or joined.
    let changes = [
        "setopt ksh_arrays; preexec_functions=()", "setopt no_unset; unset preexec_functions",
        "IFS=:; own() { print -n 'OWN-START;' }; preexec_functions=(own _litty_preexec own)",
    ];
    run_start_mark("zsh", &changes);
}

/// Bash with `rc` in the startup file: every command is marked as started once
/// (not where `marked` says so), nothing starts between the announcement and the
/// end of a prompt, and `expected` is printed for each command from the second on:
/// what the first prompt installs is complete at the next one.
fn run_debug_trap(rc: &str, marked: bool, expected: Option<&str>) {
    let features = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("title,cursor"))];
    for env in [&[][..], &features] {
        let Some((mut session, initial)) = launch_with("bash", env, rc) else { return };
        let mut prompt = initial;
        for number in 0..5 {
            let announced = find(&prompt, b"778;t0k;prompt\x07").unwrap_or_else(|| panic!("{rc}: {number}: {}", text(&prompt)));
            assert!(!has(&prompt[announced..], b"\x1b]133;C"), "{rc}: {number}: {}", text(&prompt));
            // An empty line starts nothing, and leaves the hook waiting.
            session.write(if number == 2 { b"\n" } else { b"echo RUN\n" });
            prompt = session.read_until("the next prompt", |data| {
                find(data, b"778;t0k;prompt\x07").is_some_and(|announced| has(&data[announced..], b"\x1b]133;B"))
            });
            if number != 2 {
                let started = count(&prompt, b"\x1b]133;C");
                assert_eq!(started, usize::from(marked), "{rc}: {number}: {}", text(&prompt));
                assert!(number == 0 || expected.is_none_or(|expected| has(&prompt, expected.as_bytes())), "{rc}: {number}: {}", text(&prompt));
            }
        }
    }
}

/// A tool that takes the DEBUG trap over at the first prompt, and whose last
/// prompt hook means that the next command is the user's.
#[test]
fn a_debug_trap_installed_at_the_first_prompt_works_bash() {
    let old = which("bash").is_some_and(|bash| !has_ps0(&bash));
    // `$1` runs for every command, with what the tool found in the trap.
    let tool = |before: &str| format!(
        "own_ready=\n\
         own_trap() {{\n{before}\n[ -n \"$own_ready\" ] || return 0\nown_ready=\n\
         case $'\\n'\"$PROMPT_COMMAND\"$'\\n' in *$'\\n'\"$BASH_COMMAND\"$'\\n'*) return 0;; esac\n\
         printf 'OWN[%s]' \"$BASH_COMMAND\"\n}}\n\
         own_last() {{ own_ready=1; }}\n\
         own_install() {{ PROMPT_COMMAND=\"${{PROMPT_COMMAND/$own_string/:}}\"$'\\n'own_last; }}\n\
         own_string=$'trap own_trap DEBUG\\nown_install'\n\
         PROMPT_COMMAND=$own_string\n"
    );
    run_debug_trap(&tool(""), !old, Some("OWN[echo RUN]"));
    // It calls the trap that it found: in newer Bash there was none.
    run_debug_trap(&tool("if type _litty_debug >/dev/null 2>&1; then _litty_debug; fi"), true, Some("OWN[echo RUN]"));
}

/// Functions, command substitutions and subshells fire the trap too.
#[test]
fn an_inherited_debug_trap_marks_only_the_users_commands_bash() {
    for option in ["set -T", "shopt -s extdebug"] {
        for more in ["", "PS1='$(true)test> '\n", "hook() { true; }; PROMPT_COMMAND=hook\n"] {
            run_debug_trap(&format!("{option}\n{more}"), true, None);
        }
    }
}

/// The user's hooks see the status of the command, and all of them run.
#[test]
fn prompt_command_hooks_see_the_status_bash() {
    let rc = "PROMPT_COMMAND='printf \"HOOK=%s;\" $?;'\n";
    let Some((mut session, _)) = launch_with("bash", &[], rc) else { return };
    session.write(b"sh -c 'exit 7'\n");
    let output = session.read_command();
    assert!(has(&output, b"HOOK=7;") && has(&output, b"133;D;7\x07"), "{}", text(&output));
    session.write(b"echo STATUS=$?\n");
    let output = session.read_command();
    assert!(has(command_span(&output), b"STATUS=7"), "{}", text(&output));
}

/// An exported `PROMPT_COMMAND` reaches a Bash started from the shell, which has
/// none of Litty's functions. The user's hook runs there as before, and sees the
/// status of the command.
#[test]
fn an_exported_prompt_command_works_in_a_nested_bash() {
    let hook = "PROMPT_COMMAND='printf \"HOOK=%s;\" $?'";
    // Exported before Litty's hooks are added, and after.
    for (rc, typed) in [(format!("export {hook}\n"), None), (format!("{hook}\n"), Some("export PROMPT_COMMAND"))] {
        let Some((mut session, _)) = launch_with("bash", &[], &rc) else { return };
        if let Some(typed) = typed {
            session.write(format!("{typed}\n").as_bytes());
            session.read_command();
        }
        session.write(b"bash --norc -i\n");
        let mut output = session.read_until("the nested prompt", |data| has(data, b"HOOK=0;"));
        session.write(b"sh -c 'exit 7'\n");
        output.extend(session.read_until("the status", |data| has(data, b"HOOK=7;")));
        // The nested shell stays: no status of Litty's entries counts for `set -e`.
        for line in ["NESTED=42", "set -ue", "trap 'echo ERR-TRAP' ERR", "false && true", "echo STILL=${NESTED-gone}"] {
            session.write(format!("{line}\n").as_bytes());
            output.extend(session.settle());
        }
        assert!(has(&output, b"STILL=42") && !has(&output, b"ERR-TRAP\r"), "{rc:?}: {}", text(&output));
        let shown = text(&strip_ansi(&output));
        assert!(!shown.contains("not found") && !shown.contains("unbound"), "{rc:?}: {shown}");
    }
}

/// The status that Litty's prompt hooks hand on is not a failure of its own: a
/// shell with `set -e` stays, `$?` keeps the status of the command, and an ERR
/// trap fires for the command alone, also where functions inherit it.
#[test]
fn a_failed_status_is_left_to_set_e_and_err_traps_bash() {
    let env = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("cursor,title"))];
    for rc in ["", "set -E\n"] {
        let Some((mut session, _)) = launch_with("bash", &env, rc) else { return };
        let mut run = |line: &str| {
            session.write(format!("{line}\n").as_bytes());
            let mut output = session.read_command();
            output.extend(session.settle());
            output
        };
        run("trap 'echo ERR-TRAP' ERR");
        for (line, fired) in [("false", 1), ("false && true", 0)] {
            let output = run(line);
            assert_eq!(count(&output, b"ERR-TRAP\r"), fired, "{rc:?} {line}: {}", text(&output));
        }
        run("set -e");
        let output = run("false && true");
        assert!(has(&output, b"133;D;1\x07"), "{rc:?}: {}", text(&output));
        let output = run("echo STATUS=$?");
        assert!(has(command_span(&output), b"STATUS=1"), "{rc:?}: {}", text(&output));
    }
}

/// Whether the shell sees `yo` as a question or as an unknown command.
fn run_without_token(shell: &str) {
    let Some(binary) = find_shell(shell) else { return };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let stub = StubYo::new(&format!("{shell}-no-token"));
    let path = stub.path_with_stub_first();
    let env = [("PATH", path.as_path())];
    let home = std::env::temp_dir().join(format!("litty-yo-no-token-{shell}-{}", std::process::id()));
    fs::create_dir_all(&home).expect("create home");
    let args: Vec<String> = if shell == "zsh" {
        let script = shell_quote(&root.join("src/shell/litty-integration.zsh"));
        fs::write(home.join(".zshrc"), format!("PROMPT='test> '\nsource {script}\n")).expect("write .zshrc");
        vec!["-i".into()]
    } else {
        vec!["--noprofile".into(), "--rcfile".into(), root.join("src/shell/litty.bash").to_string_lossy().into_owned(), "-i".into()]
    };
    let mut session = Session::spawn(&binary, &args, &home, &env);
    let initial = session.read_until("first prompt", |data| has(data, b"133;B"));
    session.write(b"yo hi\r");
    let output = [initial, session.read_command()].concat();
    assert!(!has(&output, b"\x1b]778;"), "{shell}: {}", text(&output));
    assert!(has(&output, b"STUB_YO_RECEIVED hi"), "{shell}: {}", text(&output));
}

/// A shell that Litty did not start, with the script loaded by hand: prompt
/// marks as ever, and `yo` is an ordinary command.
#[test]
fn without_a_token_only_the_assistant_is_off() {
    run_without_token("zsh");
    run_without_token("bash");
}

/// Programs the shell starts, shells among them, do not get the token, and it
/// is not on screen where the prompt variable or the variables are listed.
fn run_token_stays_in_the_shell(shell: &str, nested: &str, listing: &str) {
    // Exported on purpose, as some startup files do.
    let Some((mut session, _)) = launch_with(shell, &[], "export PS1\n") else { return };
    for command in ["env | cat -v", nested, "history | cat -v", listing] {
        session.write(format!("{command}\n").as_bytes());
        let output = session.read_command();
        let printed = command_span(&output);
        assert!(has(printed, b"PS1") || !command.starts_with("env"), "{shell}: {}", text(&output));
        assert!(!has(&strip_ansi(printed), TOKEN.as_bytes()), "{shell}: {command}: {}", text(&output));
    }
    // The shell itself still has it, for each prompt.
    session.write(b"true\n");
    let output = session.read_command();
    assert!(has(&output, b"778;t0k;prompt\x07"), "{shell}: {}", text(&output));
}

#[test]
fn the_token_stays_in_the_shell_zsh() {
    run_token_stays_in_the_shell("zsh", "zsh -f -i -c 'print -rP -- \"$PS1\" | cat -v; typeset | cat -v'", "typeset -p PS1 | cat -v; typeset | cat -v; set | cat -v");
}

#[test]
fn the_token_stays_in_the_shell_bash() {
    run_token_stays_in_the_shell("bash", "bash --norc -i -c 'set; echo \"$PS1\"' | cat -v", "declare -p PS1 | cat -v");
}

/// A program that any of the shells starts finds no token in its environment.
#[test]
fn programs_do_not_inherit_the_token() {
    for shell in ["zsh", "bash", "fish", "nu"] {
        let Some((mut session, initial)) = launch(shell, &[]) else { continue };
        assert!(has(&initial, b"778;t0k;prompt\x07"), "{shell}: {}", text(&initial));
        session.write(b"sh -c 'echo T=[$LITTY_PANE_TOKEN]'\r");
        let output = session.read_command();
        assert!(has(&strip_ansi(command_span(&output)), b"T=[]"), "{shell}: {}", text(&output));
    }
}

/// As Litty starts zsh: its `.zshenv` takes the token away before the user's own
/// startup files run.
#[test]
fn startup_files_do_not_see_the_token_zsh() {
    let Some(zsh) = find_shell("zsh") else { return };
    let home = StubYo::new("zshenv");
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell");
    let ours = home.0.join("litty/zsh");
    fs::create_dir_all(&ours).expect("create script dir");
    fs::copy(scripts.join("zshenv"), ours.join(".zshenv")).expect("copy zshenv");
    fs::copy(scripts.join("litty-integration.zsh"), ours.join("litty-integration.zsh")).expect("copy script");
    fs::write(home.0.join(".zshenv"), "setopt all_export\nsh -c 'echo ENV=[$LITTY_PANE_TOKEN]'\n").expect("write .zshenv");
    fs::write(home.0.join(".zshrc"), "PROMPT='test> '\n").expect("write .zshrc");
    let dir = home.0.join("litty");
    let env = [
        ("ZDOTDIR", ours.as_path()), ("LITTY_ZDOTDIR", home.0.as_path()),
        ("LITTY_SHELL_INTEGRATION_DIR", dir.as_path()), ("LITTY_PANE_TOKEN", Path::new(TOKEN)),
    ];
    let mut session = Session::spawn(&zsh, &["-i".into()], &home.0, &env);
    let initial = session.read_until("first prompt", |data| has(data, b"778;t0k;prompt\x07") && has(data, b"133;B"));
    assert!(has(&initial, b"ENV=[]") && has(&initial, b"778;t0k;init;marks-at-enter\x07"), "{}", text(&initial));
    session.write(b"env | grep -c t0k\n");
    let output = session.read_command();
    assert!(has(&strip_ansi(command_span(&output)), b"0\r\n"), "{}", text(&output));
}

/// Loading the startup files again keeps the token and the marks.
#[test]
fn a_script_loaded_twice_keeps_the_token() {
    for (shell, script) in [("zsh", "litty-integration.zsh"), ("bash", "litty.bash")] {
        let Some((mut session, _)) = launch(shell, &[]) else { continue };
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell").join(script);
        session.write(format!("source {}\n", shell_quote(&script)).as_bytes());
        session.read_command();
        session.write(b"true\n");
        let output = session.read_command();
        assert_eq!((count(&output, b"778;t0k;prompt\x07"), count(&output, b"133;B")), (1, 1), "{shell}: {}", text(&output));
        session.write(b"yo hi\r");
        if shell == "zsh" {
            session.read_ai_query();
        }
    }
}

/// Prompts without expansion are announced too.
#[test]
fn a_prompt_without_expansion_is_announced_bash() {
    let Some((mut session, _)) = launch_with("bash", &[], "shopt -u promptvars\n") else { return };
    session.write(b"true\n");
    let output = session.read_command();
    assert!(has(&output, b"778;t0k;prompt\x07") && has(&output, b"133;B\x07"), "{}", text(&output));
}

/// The same from the start of the script on, and for the question itself.
#[test]
fn a_trace_from_the_start_does_not_show_the_token() {
    for (shell, script) in [("zsh", "litty-integration.zsh"), ("bash", "litty.bash")] {
        let script = shell_quote(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell").join(script));
        // Loaded a second time in zsh, where the script comes before these lines.
        let again = format!("export LITTY_PANE_TOKEN={TOKEN}\nunset _litty_loaded\nset -x\nsource {script}\n");
        let rc = if shell == "zsh" { again.as_str() } else { "set -x\n" };
        for typed in [false, true] {
            let Some((mut session, initial)) = launch_with(shell, &[], if typed { "" } else { rc }) else { continue };
            let mut output = initial;
            let next_prompt = |data: &[u8]| {
                find(data, b"\x1b]133;D").is_some_and(|done| has(&data[done..], b"\x1b]133;B"))
            };
            session.write(b"set -x\n");
            output.extend(session.read_until("a traced prompt", next_prompt));
            // Not each shell reports a status for a question.
            session.write(b"yo hello\r");
            // Bash before 4 leaves the question to Litty.
            let direct = has(&output, b"\x1b]778;t0k;init;direct");
            let asked: &[u8] = if direct { b"Litty did not take" } else { b"\x1b]778;t0k;yo;" };
            output.extend(session.read_until("the question and a prompt", |data| {
                find(data, asked).is_some_and(|asked| has(&data[asked..], b"\x1b]778;t0k;prompt\x07"))
            }));
            session.write(b"echo \"FLAGS=[$-]\"\n");
            output.extend(session.read_until("a traced prompt", next_prompt));
            assert!(has(&output, b"\x1b]778;t0k;init"), "{shell}: {}", text(&output));
            let shown = strip_ansi(&output);
            assert!(!has(&shown, TOKEN.as_bytes()), "{shell} {typed}: {}", text(&shown));
            let shown = text(&shown);
            let mut flags = shown.split("FLAGS=[").skip(1).filter_map(|rest| rest.split(']').next());
            assert!(flags.any(|flags| !flags.contains('$') && flags.contains('x')), "{shell}: the trace goes on: {shown}");
        }
    }
}

/// `set -x` prints each command that a prompt hook runs, but not the token.
#[test]
fn a_trace_does_not_show_the_token() {
    for shell in ["zsh", "bash"] {
        let Some((mut session, _)) = launch(shell, &[]) else { continue };
        // The trace names the marks too, but without the escape character.
        let next_prompt = |data: &[u8]| {
            find(data, b"\x1b]133;D").is_some_and(|done| has(&data[done..], b"\x1b]133;B"))
        };
        session.write(b"set -x\n");
        session.read_until("a traced prompt", next_prompt);
        session.write(b"true\n");
        let output = session.read_until("a traced prompt", next_prompt);
        assert!(has(&output, b"778;t0k;prompt\x07"), "{shell}: {}", text(&output));
        assert!(has(&output, b"+") && !has(&strip_ansi(&output), TOKEN.as_bytes()), "{shell}: {}", text(&output));
        session.write(b"echo FLAGS=$-\n");
        let output = session.read_until("a traced prompt", next_prompt);
        let shown = text(&strip_ansi(&output));
        let flags = shown.split("FLAGS=").skip(1).filter_map(|rest| rest.lines().next()).find(|flags| !flags.starts_with('$')).unwrap_or_default();
        assert!(flags.contains('x'), "{shell}: the trace goes on: {shown}");
    }
}

/// Old Bash with a DEBUG trap of the user's: no mark says that a command starts,
/// so its output could not be told from the prompt.
#[test]
fn a_foreign_debug_trap_turns_the_assistant_off_in_old_bash() {
    let rc = "trap 'true' DEBUG\nprintf 'OLD=%s;' $(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] < 404 ))\n";
    let home = StubYo::new("debug-trap");
    fs::write(home.0.join(".bash_profile"), format!("PS1='test> '\n{rc}")).expect("write .bash_profile");
    let Some(bash) = find_shell("bash") else { return };
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell/litty.bash").to_string_lossy().into_owned();
    let env = [("LITTY_BASH_INJECT", Path::new("1")), ("LITTY_PANE_TOKEN", Path::new(TOKEN))];
    let mut session = Session::spawn(&bash, &["--noprofile".into(), "--rcfile".into(), script, "-i".into()], &home.0, &env);
    let initial = session.read_until("first prompt", |data| has(data, b"133;B"));
    if has(&initial, b"OLD=1;") {
        assert!(!has(&initial, b"\x1b]778;") && !has(&initial, b"t0k"), "{}", text(&initial));
    }
}

#[test]
fn yo_zsh() {
    run("zsh");
}

#[test]
fn yo_bash() {
    run("bash");
}

#[test]
fn yo_fish() {
    run("fish");
}

#[test]
fn yo_nu() {
    run("nu");
}

#[test]
fn vi_insert_mode_zsh() {
    run_with("zsh", &[], "bindkey -v\n");
}

#[test]
fn vi_insert_mode_bash() {
    run_with("bash", &[], "set -o vi\n");
}

#[test]
fn vi_insert_mode_fish() {
    run_with("fish", &[], "fish_vi_key_bindings\n");
}

/// With `EDITOR=vim` the keymap is the vi one while the integration loads; the
/// `.zshrc` then picks another.
#[test]
fn emacs_keys_chosen_over_a_vi_editor_zsh() {
    run_with("zsh", &[("EDITOR", Path::new("vim"))], "bindkey -e\n");
}

#[test]
fn keymaps_reset_by_the_zshrc_zsh() {
    run_with("zsh", &[], "bindkey -d\n");
}

/// A theme that rebuilds the prompt with `lines` in a hook that puts itself behind
/// Litty's at each prompt, as powerlevel10k does.
fn late_theme(lines: &str) -> String {
    format!("late() {{\n{lines}\nprecmd_functions=(${{precmd_functions:#late}} late)\n}}\nprecmd_functions+=(late)\n")
}

const TALL_LATE: &str = "PROMPT=$'top\\ntest> '; RPROMPT='right'";

#[test]
fn yo_behind_a_theme_that_rebuilds_the_prompt_zsh() {
    run_with("zsh", &[], &late_theme("PROMPT='test> '"));
}

/// A hook added after Litty's is behind it at the first prompt only, where the
/// question is asked.
#[test]
fn yo_at_the_first_prompt_of_a_theme_hooked_later_zsh() {
    run_with("zsh", &[], &format!("theme() {{ {TALL_LATE} }}\nadd-zsh-hook precmd theme\n"));
}

#[test]
fn yo_behind_a_theme_with_two_rows_zsh() {
    run_with("zsh", &[], &late_theme(TALL_LATE));
}

/// The line is entered behind a shorter prompt, by a widget of the theme's.
#[test]
fn yo_behind_a_transient_prompt_zsh() {
    let finish = "finish() { RPROMPT= PROMPT='%# ' redraw }\nredraw() { zle .reset-prompt; zle -R }\nzle -N zle-line-finish finish\n";
    run_with("zsh", &[], &(late_theme(TALL_LATE) + finish));
}

/// A theme that keeps the marks in `precmd()`, with a widget that draws a shorter
/// prompt without them for the entered line. Litty reads the command from the
/// mark that the line gets then. The first line shows that it is needed.
#[test]
fn a_widget_that_shortens_the_entered_prompt_is_marked_zsh() {
    let rc = "precmd() { PROMPT='long test> ' }\nfinish() { PROMPT='%# '; zle .reset-prompt; zle -R }\nzle -N zle-line-finish finish\n";
    let Some((mut session, _)) = launch_with("zsh", &[], rc) else { return };
    enter(&mut session, "true");
    for line in ["echo one", "echo two"] {
        let output = enter(&mut session, line);
        let entered = &output[..find(&output, b"\x1b]133;C").expect("command start mark")];
        let short = entered.windows(2).rposition(|window| window == b"% ").expect("the short prompt");
        assert!(has(&entered[short..], b"\x1b]133;B"), "{line}: {}", text(&output));
    }
}

/// Holds a program in front of a prompt until all keys for it are typed.
const HOLD: &str = "print READY; read held <go";

/// Binds `^T` to tell whether the prompt that ZLE shows still holds the marks: a
/// later redraw can drop those that were printed. It runs no command.
const PROBE: &str = "probe() { if [[ $PS1 == *$'\\e]133;A'* && $PS1 == *$'\\e]133;B'* ]]; \
    then print -n '\\e]999;marked\\a'; else print -n '\\e]999;bare\\a'; fi }\nzle -N probe\nbindkey '^T' probe\n";

/// A theme that sets the prompt when ZLE starts a line, behind each prompt hook.
const LINE_INIT: &str = "init() { PROMPT='test> '; zle .reset-prompt }\nzle -N zle-line-init init\n";

/// Asserts that the prompt the shell now waits at was printed with the marks in
/// `output`, and still holds them. The shell must have `PROBE`.
fn assert_waits_marked(session: &mut Session, output: &[u8], what: &str) {
    let announced = b"\x1b]778;t0k;prompt\x07";
    let last = output.windows(announced.len()).rposition(|window| window == announced);
    let printed = last.is_some_and(|last| has(&output[last..], b"\x1b]133;A") && has(&output[last..], b"\x1b]133;B"));
    assert!(printed, "{what}: {}", text(output));
    session.write(b"\x14");
    let reply = session.read_until("the prompt's state", |data| {
        find(data, b"\x1b]999;").is_some_and(|at| data[at..].contains(&0x07))
    });
    assert!(has(&reply, b"\x1b]999;marked\x07"), "{what}, redrawn without marks: {}", text(output));
}

/// Enters `line`, and returns what the shell prints until it waits again.
fn enter(session: &mut Session, line: &str) -> Vec<u8> {
    session.write(format!("{line}\r").as_bytes());
    let mut output = session.read_until("the command's end", |data| has(data, b"\x1b]133;D"));
    output.extend(session.settle());
    output
}

/// Types `keys` while a program runs, and returns what the shell prints until it
/// waits at its prompt.
fn type_ahead(session: &mut Session, keys: &str) -> Vec<u8> {
    session.write(format!("{HOLD}\r").as_bytes());
    session.read_until("the program", |data| has(data, b"READY\r\n"));
    session.write(keys.as_bytes());
    fs::write(session.home.join("go"), "\n").expect("release the program");
    let mut output = session.read_until("the program's end", |data| has(data, b"\x1b]133;D"));
    output.extend(session.settle());
    output
}

/// ZLE reads keys typed ahead before Litty looks at the prompt that it drew.
fn keys_typed_ahead_keep_marks(theme: &str) {
    let rc = format!("mkfifo go\n{PROBE}{theme}");
    let Some((mut session, _)) = launch_with("zsh", &[], &rc) else { return };
    for keys in ["ec", "e", "echo one\recho two\rec", "\r\rec"] {
        let output = type_ahead(&mut session, keys);
        assert_waits_marked(&mut session, &output, &format!("{keys:?}"));
        let rest = if keys == "e" { "cho hi" } else { "ho hi" };
        for line in [rest, "true"] {
            let output = enter(&mut session, line);
            assert_waits_marked(&mut session, &output, &format!("{keys:?} {line}"));
        }
    }
    type_ahead(&mut session, "ec");
    session.write(b"\x03");
    let output = session.settle();
    assert_waits_marked(&mut session, &output, "Ctrl+C");
    session.write(b"yo why\r");
    let mut output = session.read_until("the question", ai_query_ready);
    output.extend(session.settle());
    assert_waits_marked(&mut session, &output, "the question");
}

#[test]
fn keys_typed_ahead_leave_the_next_prompts_marked_zsh() {
    keys_typed_ahead_keep_marks(&late_theme("PROMPT='test> '"));
}

#[test]
fn keys_typed_ahead_behind_a_theme_with_two_rows_zsh() {
    keys_typed_ahead_keep_marks(&late_theme(TALL_LATE));
}

#[test]
fn keys_typed_ahead_behind_a_transient_prompt_zsh() {
    let transient = "finish() { RPROMPT= PROMPT='%# ' redraw }\nredraw() { zle .reset-prompt; zle -R }\nzle -N zle-line-finish finish\n";
    keys_typed_ahead_keep_marks(&(late_theme(TALL_LATE) + transient));
}

#[test]
fn keys_typed_ahead_behind_a_theme_hooked_later_zsh() {
    keys_typed_ahead_keep_marks(&format!("theme() {{ {TALL_LATE} }}\nadd-zsh-hook precmd theme\n"));
}

#[test]
fn keys_typed_ahead_with_a_theme_that_keeps_the_marks_zsh() {
    keys_typed_ahead_keep_marks("precmd() { PROMPT='test> ' }\n");
}

#[test]
fn keys_typed_ahead_behind_a_theme_that_drops_every_other_mark_zsh() {
    keys_typed_ahead_keep_marks(&late_theme("(( odd = 1 - ${odd-0} )) && PROMPT='test> '"));
}

/// Keys typed ahead get the marks added before Litty looks at the prompt, which
/// must not end the looking.
#[test]
fn keys_typed_ahead_behind_a_theme_that_sets_the_prompt_in_line_init_zsh() {
    keys_typed_ahead_keep_marks(LINE_INIT);
}

/// The same at the first prompt, where Litty has not seen the theme yet.
#[test]
fn keys_typed_ahead_of_the_first_prompt_zsh() {
    for keys in ["ec", "true\rec", "\rec"] {
        let Some(zsh) = find_shell("zsh") else { return };
        let home = StubYo::new("ahead");
        let script = shell_quote(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell/litty-integration.zsh"));
        let theme = late_theme("PROMPT='test> '");
        fs::write(home.0.join(".zshrc"), format!("source {script}\n{PROBE}{theme}mkfifo go\n{HOLD}\n")).expect("write .zshrc");
        let mut session = Session::spawn(&zsh, &["-i".into()], &home.0, &[("LITTY_PANE_TOKEN", Path::new(TOKEN))]);
        session.read_until("the program", |data| has(data, b"READY\r\n"));
        session.write(keys.as_bytes());
        fs::write(home.0.join("go"), "\n").expect("release the program");
        let mut output = session.read_until("a prompt", |data| has(data, b"778;t0k;prompt\x07"));
        output.extend(session.settle());
        assert_waits_marked(&mut session, &output, &format!("{keys:?}"));
        for line in ["ho hi", "true"] {
            let output = enter(&mut session, line);
            assert_waits_marked(&mut session, &output, &format!("{keys:?} {line}"));
        }
    }
}

/// A theme turned on in the session drops the marks from the next prompt on,
/// where a question can come before any command.
#[test]
fn a_theme_loaded_later_is_marked_at_once_zsh() {
    let Some((mut session, _)) = launch_with("zsh", &[], PROBE) else { return };
    enter(&mut session, "true");
    fs::write(session.home.join("theme"), late_theme("PROMPT='test> '")).expect("write the theme");
    let output = enter(&mut session, "source ./theme");
    assert_waits_marked(&mut session, &output, "the theme's first prompt");
    for _ in 0..2 {
        session.write(b"yo why\r");
        let mut output = session.read_until("the question", ai_query_ready);
        output.extend(session.settle());
        assert_waits_marked(&mut session, &output, "a question");
    }
}

/// Such a theme that has no prompt hook is noticed at an Enter, also when only
/// questions follow it. Its first prompt stays unmarked.
#[test]
fn a_line_init_theme_loaded_later_is_marked_after_a_question_zsh() {
    let Some((mut session, _)) = launch_with("zsh", &[], PROBE) else { return };
    enter(&mut session, "true");
    fs::write(session.home.join("theme"), LINE_INIT).expect("write the theme");
    enter(&mut session, "source ./theme");
    for _ in 0..2 {
        session.write(b"yo why\r");
        let mut output = session.read_until("the question", ai_query_ready);
        output.extend(session.settle());
        assert_waits_marked(&mut session, &output, "behind a question");
    }
}

/// zsh before 5.3 has no `add-zle-hook-widget`: nothing is hooked, or printed.
#[test]
fn a_late_theme_without_the_hook_function_zsh() {
    let rc = format!("mkfifo go\nfpath=()\n{PROBE}{}", late_theme("PROMPT='test> '"));
    let Some((mut session, initial)) = launch_with("zsh", &[], &rc) else { return };
    let mut output = [initial, session.settle()].concat();
    output.extend(type_ahead(&mut session, "ec"));
    output.extend(enter(&mut session, "ho hi"));
    assert_waits_marked(&mut session, &output, "without the function");
    assert!(!has(&output, b"add-zle-hook-widget") && !has(&output, b"not found"), "{}", text(&output));
    let output = enter(&mut session, "print DEFINED=$+functions[add-zle-hook-widget].");
    assert!(has(&output, b"DEFINED=0."), "{}", text(&output));
}

/// `noclobber` refuses a redirection to a parameter that holds an open
/// descriptor, and an empty one counts as descriptor 0.
#[test]
fn noclobber_prints_no_error_zsh() {
    for theme in ["precmd() { PROMPT='test> ' }\n".to_string(), late_theme("PROMPT='test> '")] {
        let rc = format!("setopt noclobber\n{PROBE}{theme}");
        let Some((mut session, initial)) = launch_with("zsh", &[], &rc) else { return };
        let start = [initial, session.settle()].concat();
        assert!(!has(&start, b"clobber"), "{theme}: {}", text(&start));
        assert_waits_marked(&mut session, &start, "the first prompt");
        // The lowest free descriptor stays the same: each one is closed again.
        let free = "() { local fd=-1; exec {fd}</dev/null; print FR''EE=$fd.; exec {fd}<&- }";
        let first = enter(&mut session, free);
        let free_fd = find(&first, b"FREE=").and_then(|at| first[at..].split(|&byte| byte == b'.').next());
        let free_fd = [free_fd.expect("a free descriptor"), b"."].concat();
        for line in ["true", "true", free] {
            let output = enter(&mut session, line);
            assert!(!has(&output, b"clobber"), "{theme}: {}", text(&output));
            assert_waits_marked(&mut session, &output, line);
            assert!(line != free || has(&output, &free_fd), "{theme}: {}", text(&output));
        }
    }
}

/// Under `ksh_arrays` a subscript needs braces, and under `err_return` a failing
/// command leaves the function. Without the hook function nothing is printed, and
/// its stub is removed.
#[test]
fn options_of_the_user_without_the_hook_function_zsh() {
    for option in ["ksh_arrays", "err_return"] {
        let rc = format!("setopt {option}\nfpath=()\n{}", late_theme("PROMPT='test> '"));
        let Some((mut session, initial)) = launch_with("zsh", &[], &rc) else { return };
        let mut output = [initial, session.settle()].concat();
        output.extend(enter(&mut session, "true"));
        assert!(!has(&output, b"add-zle-hook-widget") && !has(&output, b"not found"), "{option}: {}", text(&output));
        let output = enter(&mut session, "print DEFINED=${+functions[add-zle-hook-widget]}.");
        assert!(has(&output, b"DEFINED=0."), "{option}: {}", text(&output));
    }
}

#[test]
fn the_widgets_are_hooked_under_ksh_arrays_zsh() {
    let rc = format!("setopt ksh_arrays\n{}", late_theme("PROMPT='test> '"));
    let Some((mut session, _)) = launch_with("zsh", &[], &rc) else { return };
    let output = enter(&mut session, "print HOOKED=${widgets[zle-line-finish]:+y}${widgets[zle-line-pre-redraw]:+y}.");
    assert!(has(&output, b"HOOKED=yy."), "{}", text(&output));
}

/// Vi mode, with a widget of the user's own at each start of a line.
#[test]
fn yo_behind_a_late_theme_in_vi_mode_zsh() {
    let rc = "bindkey -v\nzle-line-init() { zle -K viins; false }\nzle -N zle-line-init\n";
    run_with("zsh", &[], &(late_theme(TALL_LATE) + rc));
}

/// The marks are drawn once for each prompt, which still shows the status. A
/// trace is not printed into the prompt, and has no token.
#[test]
fn a_theme_that_rebuilds_the_prompt_is_marked_once_zsh() {
    let Some((mut session, _)) = launch_with("zsh", &[], &late_theme("PROMPT='[%?] test> '")) else { return };
    session.write(b"(exit 7)\r");
    let output = session.read_command();
    let next = find(&output, b"133;D;7").map(|at| &output[at..]).unwrap_or_default();
    assert_eq!((count(next, b"133;A"), count(next, b"133;B")), (1, 1), "{}", text(&output));
    let start = find(next, b"133;A").unwrap_or_default();
    assert!(has(&strip_ansi(&next[start..]), b"[7] test> "), "{}", text(&output));
    session.write(b"set -x\r");
    session.read_command();
    session.settle();
    session.write(b"true\r");
    let output = [session.read_command(), session.settle()].concat();
    assert_eq!(count(&output, b"133;B\x07"), 2, "at Enter and at the prompt: {}", text(&output));
    let shown = strip_ansi(&output);
    assert!(!has(&shown, b"_litty_look:") && !has(&shown, TOKEN.as_bytes()), "{}", text(&output));
}

/// The widgets of Ubuntu's /etc/zsh/zshrc, which count their calls here.
const SYSTEM_WIDGETS: &str = "zle-line-init() { emulate -L zsh; (( ++inits )); printf '%s' ${terminfo[smkx]} }\n\
    zle-line-finish() { emulate -L zsh; (( ++finishes )); printf '%s' ${terminfo[rmkx]} }\n\
    zle -N zle-line-init\nzle -N zle-line-finish\n";

/// Themes whose prompt keeps the marks are drawn once, and the widgets of the
/// startup files stay as they were before Litty's script.
#[test]
fn a_theme_that_keeps_the_marks_is_left_alone_zsh() {
    let hooks = "\"$widgets[zle-line-init]|$widgets[zle-line-finish]|$widgets[zle-line-pre-redraw]\"";
    for (widgets, called) in [("", None), (SYSTEM_WIDGETS, Some("CALLED=1,1."))] {
        let before = format!("{widgets}was={hooks}\n");
        let Some((mut session, initial)) = launch_behind("zsh", &[], &before, "precmd() { PROMPT='test> ' }\n") else { return };
        let start = [initial, session.settle()].concat();
        assert_eq!((count(&start, b"test> "), count(&start, b"133;A"), count(&start, b"133;B")), (1, 1, 1), "{}", text(&start));
        session.write(format!("[[ {hooks} == \"$was\" ]]; print SAME=$?,$_litty_hooked,$_litty_late,$_litty_look_fd. CALLED=$inits,$finishes.\r").as_bytes());
        let output = session.read_command();
        assert!(has(&output, b"SAME=0,,0,.") && count(&output, b"133;B") == 1, "{}", text(&output));
        assert!(called.is_none_or(|called| has(&output, called.as_bytes())), "{}", text(&output));
    }
}

/// Behind a theme that needs Litty's own widgets, those of the system still run
/// at each line.
#[test]
fn widgets_of_the_system_run_behind_a_late_theme_zsh() {
    let rc = late_theme(TALL_LATE);
    let Some((session, initial)) = launch_behind("zsh", &[], SYSTEM_WIDGETS, &rc) else { return };
    run_round("zsh", session, &initial);
    let Some((mut session, _)) = launch_behind("zsh", &[], SYSTEM_WIDGETS, &rc) else { return };
    session.write(b"true\r");
    session.read_command();
    session.write(b"print HOOKED=$_litty_hooked. CALLED=$inits,$finishes.\r");
    let output = session.read_command();
    assert!(has(&output, b"HOOKED=1. CALLED=2,2."), "{}", text(&output));
}

/// The lines behind the first one of a command are no questions.
/// Their prompt is no place for an input mark either.
fn run_continued_lines(shell: &str, rc: &str) {
    let Some((mut session, _)) = launch_with(shell, &[], rc) else { return };
    let mut commands = vec![("printf '%s;' 'first", "last'")];
    if shell != "fish" {
        commands.push(("cat <<EOF | tr '\\n' ';'", "EOF"));
    }
    for (start, end) in commands {
        for line in [start, "yo delete the old logs"] {
            session.write(format!("{line}\r").as_bytes());
            let shown = session.settle();
            assert!(!has(&shown, b"\x1b]778;t0k;yo;"), "{shell}: {}", text(&shown));
            // fish edits all lines as one input behind one prompt.
            assert!(line == start || shell == "fish" || !has(&shown, b"\x1b]133;B"), "{shell}: {}", text(&shown));
        }
        session.write(format!("{end}\r").as_bytes());
        let output = session.read_command();
        let shown = strip_ansi(command_span(&output)).into_iter().map(|byte| if byte == b'\n' { b';' } else { byte }).collect::<Vec<u8>>();
        let kept = [&b"yo delete the old logs\r;last;"[..], b"yo delete the old logs;"];
        assert!(kept.iter().any(|kept| has(&shown, kept)), "{shell}: {}", text(&output));
    }
    // The next command can be one again.
    session.write(b"yo why\r");
    if shell == "zsh" {
        session.read_ai_query();
    }
}

#[test]
fn continued_lines_are_no_questions_zsh() {
    run_continued_lines("zsh", "");
    run_continued_lines("zsh", &late_theme("PROMPT='test> '"));
}

#[test]
fn continued_lines_are_no_questions_bash() {
    run_continued_lines("bash", "");
}

#[test]
fn continued_lines_are_no_questions_fish() {
    run_continued_lines("fish", "");
}

/// These options warn of a function that sets a global variable without saying so.
#[test]
fn no_warning_of_a_global_variable_zsh() {
    for theme in [String::new(), late_theme("typeset -g PROMPT='test> '")] {
        let rc = format!("{theme}setopt warn_create_global warn_nested_var\n");
        let Some((mut session, initial)) = launch_with("zsh", &[], &rc) else { return };
        let mut output = [initial, session.settle()].concat();
        for line in ["true\r", "yo why\r", "true\r", "\x1b[24;8~"] {
            session.write(line.as_bytes());
            output.extend(session.settle());
        }
        let shown = text(&strip_ansi(&output));
        let warnings: Vec<_> = shown.lines().filter(|line| line.contains("_litty_") && line.contains("parameter")).collect();
        assert!(warnings.is_empty(), "{warnings:#?}");
        assert!(has(&output, b"\x1b]778;t0k;yo;"), "{shown}");
    }
}

/// A keymap the user deleted is left alone, without an error at every prompt.
#[test]
fn a_deleted_keymap_zsh() {
    let Some((mut session, initial)) = launch_with("zsh", &[], "bindkey -D vicmd\n") else { return };
    session.write(b"true\r");
    let output = [initial, session.read_command()].concat();
    assert!(!has(&output, b"keymap"), "{}", text(&output));
}

/// The same with `err_exit`, which would close the shell at its first prompt.
#[test]
fn a_deleted_keymap_with_err_exit_zsh() {
    let Some((mut session, _)) = launch_with("zsh", &[], "bindkey -D vicmd\nsetopt err_exit\n") else { return };
    session.write(b"echo STILL_HERE\r");
    let output = session.read_command();
    assert!(has(command_span(&output), b"STILL_HERE"), "{}", text(&output));
}

/// Leaves insert mode and waits for the shell to say so: fish shows the mode in
/// its prompt, and the others step the cursor back.
fn leave_insert_mode(shell: &str, session: &mut Session) {
    session.write(b"\x1b");
    session.read_until("vi command mode", |data| {
        match shell {
            "fish" => has(&strip_ansi(data), b"[N]"),
            // The indicator `abort_line_nu` sets: the default differs by version.
            "nu" => has(&strip_ansi(data), b"NORMAL "),
            _ => data.contains(&0x08),
        }
    });
}

/// The yo line accepted and the prompt repainted from vi command mode.
fn run_vi_command_mode(shell: &str, rc: &str) {
    let Some((session, initial)) = launch_with(shell, &[], rc) else { return };
    // Bash before 4 leaves the interception to Litty.
    check_vi_command_mode(shell, session, !has(&initial, b"778;t0k;init;direct"));
}

fn check_vi_command_mode(shell: &str, mut session: Session, hooked: bool) {
    if hooked {
        session.write(b"yo show older files");
        session.read_until("typed query", |data| has(&strip_ansi(data), b"older files"));
        leave_insert_mode(shell, &mut session);
        session.write(b"\r");
        // fish stays in command mode, where the barrier would not be typed.
        if shell == "fish" {
            session.write(b"i");
        }
        let (output, after) = session.read_ai_query();
        // A line that the hook lets through calls the `yo` function, which sends
        // the same payload: only the command mark tells them apart.
        assert!(!has(&output, b"133;C"), "{shell}: the line was run: {}", text(&output));
        assert!(!has(&after[b"133;C".len()..], b"not found"), "{shell}: {}", text(&after));
    }

    session.write(b"printf AI_TES");
    session.read_until("typed line", |data| has(&strip_ansi(data), b"AI_TES"));
    leave_insert_mode(shell, &mut session);
    session.write(b"\x1b[24;8~");
    let repaint = session.read_until("repainted prompt", |data| has(data, b"133;B"));
    assert_clean_repaint(shell, &repaint);
    // Back in insert mode, with the line and the cursor untouched: the cursor
    // is still on the `S`, so what is typed lands before it.
    session.write(b"T\r");
    let executed = session.read_command();
    assert!(has(command_span(&executed), b"AI_TETS"), "{shell}: {}", text(&executed));
    for message in ["not found", "Unknown command"] {
        assert!(!has(&strip_ansi(&executed), message.as_bytes()), "{shell}: {}", text(&executed));
    }
}

/// An answer that reaches a shell in vi command mode: the chord, then at the
/// new mark the suggestion as Litty types it, then what was queued: more of the
/// line and an Enter. Returns what the shell printed for the chord.
fn run_suggestion_in_command_mode(shell: &str, rc: &str) -> Option<Vec<u8>> {
    let (mut session, initial) = launch_with(shell, &[], rc)?;
    match shell {
        // Bash starts every line in insert mode: leave it, and empty the line.
        "bash" => {
            session.write(b"x");
            session.read_until("typed x", |data| data.contains(&b'x'));
            leave_insert_mode(shell, &mut session);
            session.write(b"dd");
        }
        // fish stays in command mode after an Enter from it.
        "fish" => {
            leave_insert_mode(shell, &mut session);
            session.write(b"\r");
            session.read_until("next prompt", |data| has(data, b"133;B"));
        }
        // The `.zshrc` under test starts every line in command mode.
        _ => {}
    }
    session.write(b"\x1b[24;8~");
    let repaint = session.read_until("repainted prompt", |data| has(data, b"133;B"));
    assert_clean_repaint(shell, &repaint);
    // As Litty types it: only a shell that asks for bracketed paste gets one.
    let command = "printf 'SUG[%s]\\n' vim mv";
    if !has(&initial, b"\x1b[?2004h") {
        session.write(format!("\x05\x15{command} too\r").as_bytes());
    } else {
        session.write(format!("\x05\x15\x1b[200~{command}\x1b[201~ too\r").as_bytes());
    }
    let executed = session.read_command();
    let plain = strip_ansi(command_span(&executed));
    assert!(has(&plain, b"SUG[vim]\r\nSUG[mv]\r\nSUG[too]\r\n") && count(&plain, b"SUG[") == 3, "{shell}: {}", text(&executed));
    assert!(!has(&plain, b"not found") && !has(&plain, b"Unknown command"), "{shell}: {}", text(&executed));
    Some(repaint)
}

#[test]
fn suggestion_in_command_mode_zsh() {
    // The user's own `zle-keymap-select` (cursor shape, prompt) still runs.
    let rc = "bindkey -v\n\
              zle-line-init() { zle -K vicmd }\nzle -N zle-line-init\n\
              zle-keymap-select() { print -n \"KEYMAP=$KEYMAP;\" }\nzle -N zle-keymap-select\n";
    let Some(repaint) = run_suggestion_in_command_mode("zsh", rc) else { return };
    assert!(has(&repaint, b"KEYMAP=main;"), "zle-keymap-select not told: {}", text(&repaint));
}

#[test]
fn suggestion_in_command_mode_bash() {
    run_suggestion_in_command_mode("bash", "set -o vi\n");
}

#[test]
fn suggestion_in_command_mode_fish() {
    run_suggestion_in_command_mode("fish", "fish_vi_key_bindings\n");
}

#[test]
fn suggestion_in_command_mode_hybrid_fish() {
    run_suggestion_in_command_mode("fish", "fish_hybrid_key_bindings\n");
}

#[test]
fn vi_command_mode_zsh() {
    run_vi_command_mode("zsh", "bindkey -v\n");
}

#[test]
fn vi_command_mode_bash() {
    run_vi_command_mode("bash", "set -o vi\n");
}

#[test]
fn vi_command_mode_fish() {
    run_vi_command_mode("fish", "fish_vi_key_bindings\n");
}

/// The repaint ran nothing and printed no complaint. Readline takes a chord it
/// has no binding for as a count and commands, and redraws the prompt for that
/// too, so the count's `arg:` tells it from a repaint.
fn assert_clean_repaint(shell: &str, repaint: &[u8]) {
    for unwanted in ["133;C", "(arg:", "cannot find keymap"] {
        assert!(!has(repaint, unwanted.as_bytes()), "{shell}: {unwanted}: {}", text(repaint));
    }
}

/// Vi mode turned on after the integration has bound its keys.
#[test]
fn vi_mode_turned_on_at_the_prompt_bash() {
    let Some((mut session, _)) = launch("bash", &[]) else { return };
    session.write(b"set -o vi\r");
    session.read_command();
    check_vi_command_mode("bash", session, false);
}

/// A new prompt, not a redraw of the one with the typed line: nushell marks its
/// prompt again at every key, and reports the thrown-away line as ended first.
fn new_prompt(shell: &str, data: &[u8]) -> bool {
    let after_old = match shell {
        "nu" => data.windows(5).position(|w| w == b"133;D"),
        _ => Some(0),
    };
    after_old.is_some_and(|start| has(&data[start..], b"133;B"))
}

/// Litty takes a `yo` line over at Enter where the shell cannot (nushell, old
/// Bash, a line that starts with a space or is very long). The line must be
/// thrown away, never submitted: in vi command mode, say, no key that clears it
/// in insert mode does so, and the query would run.
fn abort_a_typed_line(shell: &str, rc: &str, command_mode: bool) {
    let Some((mut session, initial)) = launch_with(shell, &[], rc) else { return };
    session.write(b" yo hi; touch RAN_ANYWAY");
    session.read_until("typed line", |data| has(&strip_ansi(data), b"RAN_ANYWAY"));
    if command_mode {
        session.settle();
        leave_insert_mode(shell, &mut session);
        session.write(b"0");
    }
    // Litty sends its keys at an Enter typed after the line has been drawn.
    session.settle();
    session.write(abort_keys::abort_line(has(&initial, b"778;t0k;init;abort-chord")));
    let aborted = session.read_until("a new prompt", |data| new_prompt(shell, data));
    assert!(!has(&aborted, b"133;C"), "{shell}: the line was submitted: {}", text(&aborted));
    // The next line starts empty, ready for text.
    session.write(b"echo LITTY_NEXT\r");
    let next = session.read_command();
    assert!(has(command_span(&next), b"LITTY_NEXT"), "{shell}: {}", text(&next));
    assert!(!session.home.join("RAN_ANYWAY").exists(), "{shell}: the query ran");
}

/// Where Litty takes the line over itself, the `yo` function runs only for a line
/// that it did not take: the user is told, and nothing is sent.
#[test]
fn a_question_that_litty_did_not_take_is_told_bash() {
    for (trigger, line) in [("yo", "yo why"), ("ai", "ai why")] {
        let Some((mut session, initial)) = launch("bash", &[("LITTY_AI_TRIGGER", Path::new(trigger))]) else { return };
        session.write(format!("{line}\n").as_bytes());
        let output = session.read_command();
        let direct = has(&initial, b"778;t0k;init;direct");
        let told = format!("{trigger}: Litty did not take this question. Press Ctrl+C, then ask again.");
        assert_eq!(has(&output, told.as_bytes()), direct, "{}", text(&output));
        assert_eq!(has(&output, b"778;t0k;yo;"), !direct, "{}", text(&output));
    }
}

/// `abort_a_typed_line` with emacs keys, vi insert mode and vi command mode.
fn abort_in_every_mode(shell: &str, emacs: &str, vi: &str) {
    for (rc, command_mode) in [(emacs, false), (vi, false), (vi, true)] {
        abort_a_typed_line(shell, rc, command_mode);
    }
}

#[test]
fn abort_line_zsh() {
    abort_in_every_mode("zsh", "bindkey -e\n", "bindkey -v\n");
}

#[test]
fn abort_line_bash() {
    abort_in_every_mode("bash", "set -o emacs\n", "set -o vi\n");
}

#[test]
fn abort_line_fish() {
    abort_in_every_mode("fish", "fish_default_key_bindings\n", "fish_vi_key_bindings\n");
}

#[test]
fn abort_line_nu() {
    abort_in_every_mode("nu", "$env.config.edit_mode = 'emacs'\n", "$env.config.edit_mode = 'vi'\n$env.PROMPT_INDICATOR_VI_NORMAL = 'NORMAL '\n");
}

/// A directory with an executable `yo` that reports its arguments, like a real
/// Yeoman install; removed on drop.
struct StubYo(PathBuf);

impl StubYo {
    fn new(shell: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("litty-yo-stub-{shell}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).expect("create stub dir");
        let stub = dir.join("yo");
        fs::write(&stub, "#!/bin/sh\necho \"STUB_YO_RECEIVED $*\"\n").expect("write stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");
        Self(dir)
    }

    fn path_with_stub_first(&self) -> PathBuf {
        let mut dirs = vec![self.0.clone()];
        dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        std::env::join_paths(dirs).expect("join PATH").into()
    }
}

impl Drop for StubYo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// With another trigger or none, `yo` is an ordinary command again: a stub
/// `yo` on PATH receives `yo generator`, and nothing is sent to the AI bridge.
fn run_without_yo_trigger(shell: &str, trigger: &str) {
    let stub = StubYo::new(shell);
    let path = stub.path_with_stub_first();
    let env = [("LITTY_AI_TRIGGER", Path::new(trigger)), ("PATH", path.as_path())];
    let Some((mut session, initial)) = launch(shell, &env) else { return };

    session.write(b"yo generator\r");
    let output = session.read_command();
    assert!(has(&output, b"STUB_YO_RECEIVED generator"), "{shell}/{trigger:?}: {}", text(&output));
    assert!(!has(&output, b"778;t0k;yo;"), "{shell}/{trigger:?}: {}", text(&output));

    // Shells that edit the line themselves also honour the renamed word.
    if !trigger.is_empty() && !has(&initial, b"778;t0k;init;direct") {
        session.write(format!("{trigger} list files\r").as_bytes());
        let (output, _) = session.read_ai_query();
        let marker: &[u8] = b"\x1b]778;t0k;yo;";
        let start = output
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap_or_else(|| panic!("{shell}/{trigger:?}: {}", text(&output)));
        let rest = &output[start + marker.len()..];
        let payload = rest.split(|&byte| byte == 0x07).next().unwrap_or(rest);
        assert_eq!(text(&base64_decode(payload)).trim(), "list files", "{shell}: {}", text(&output));
    }
}

#[test]
fn renamed_trigger_zsh() {
    run_without_yo_trigger("zsh", "ask");
}

#[test]
fn renamed_trigger_bash() {
    run_without_yo_trigger("bash", "ask");
}

#[test]
fn renamed_trigger_fish() {
    run_without_yo_trigger("fish", "ask");
}

#[test]
fn renamed_trigger_nu() {
    run_without_yo_trigger("nu", "ask");
}

#[test]
fn disabled_trigger_zsh() {
    run_without_yo_trigger("zsh", "");
}

#[test]
fn disabled_trigger_bash() {
    run_without_yo_trigger("bash", "");
}

#[test]
fn disabled_trigger_fish() {
    run_without_yo_trigger("fish", "");
}

#[test]
fn disabled_trigger_nu() {
    run_without_yo_trigger("nu", "");
}

#[test]
fn ai_capture_includes_a_late_duplicate_prompt() {
    let home = StubYo::new("capture");
    // The second prompt is withheld until the harness sends its barrier.
    // This forces it into a later read without sleeps or scheduler assumptions.
    let script = "stty -echo; printf '\\033]778;t0k;yo;eA==\\007\\033]133;B\\007'; read -r barrier; printf '\\033]133;B\\007\\033]133;C\\007\\033]133;D;0\\007\\033]133;B\\007'";
    let mut session = Session::spawn(Path::new("/bin/sh"), &["-c".into(), script.into()], &home.0, &[]);
    let (output, _) = session.read_ai_query();
    assert_eq!(count(&output, b"133;B"), 2, "{}", text(&output));
}

/// Position of `needle` in `data`, if any.
fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}

/// Whether the bash in `session` titles commands through PS0 (4.4+). Older
/// bash takes litty.bash's DEBUG-trap path, which mirrors this condition.
fn bash_has_ps0(session: &mut Session) -> bool {
    session.write(b"echo litty-bashv=${BASH_VERSINFO[0]}.${BASH_VERSINFO[1]}\r");
    let output = session.read_command();
    let tag = b"litty-bashv=";
    let mut at = 0;
    // The typed line is echoed too, so take the occurrence followed by digits.
    while let Some(i) = find(&output[at..], tag) {
        let rest = &output[at + i + tag.len()..];
        let number = |bytes: &[u8]| -> Vec<u8> { bytes.iter().copied().take_while(u8::is_ascii_digit).collect() };
        let major = number(rest);
        if !major.is_empty() && rest.get(major.len()) == Some(&b'.') {
            let minor = number(&rest[major.len() + 1..]);
            let parse = |digits: &[u8]| -> u32 { String::from_utf8_lossy(digits).parse().expect("bash version") };
            return (parse(&major), parse(&minor)) >= (4, 4);
        }
        at += i + tag.len();
    }
    panic!("no bash version in {}", text(&output));
}

/// The bytes the command itself printed: between its start and end marks, so
/// the working-directory title of the next prompt is left out.
fn command_span(output: &[u8]) -> &[u8] {
    let start = find(output, b"133;C").expect("command start mark");
    let end = find(output, b"133;D").expect("command end mark");
    &output[start..end]
}

/// With the `title` feature the window title names each command while it
/// runs. zsh and bash with PS0 (4.4+) title commands history leaves out too,
/// never with an older command's title. Older bash (macOS /bin/bash 3.2) has
/// no READLINE_LINE or PS0 and titles from the newest history entry, so a
/// command history skips gets no title at all, and still never a stale one.
fn run_command_title(shell: &str) {
    let env = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new("title"))];
    let Some((mut session, _)) = launch(shell, &env) else { return };
    let titles_hidden = shell != "bash" || bash_has_ps0(&mut session);
    let title: &[u8] = b"\x1b]2;echo litty-title-probe\x07";
    session.write(b"echo litty-title-probe\r");
    let output = session.read_command();
    let at = find(&output, title).unwrap_or_else(|| panic!("{shell}: no command title in {}", text(&output)));
    let done = find(&output, b"133;D").expect("completion mark");
    assert!(at < done, "{shell}: title after the command ended: {}", text(&output));

    let setup: &[u8] = if shell == "zsh" { b"setopt hist_ignore_space hist_ignore_dups\r" } else { b"HISTCONTROL=ignoreboth\r" };
    session.write(setup);
    session.read_command();
    session.write(b" echo litty-hidden-probe\r");
    let output = session.read_command();
    if titles_hidden {
        // bash trims the leading space; zsh's title is left as it was.
        let hidden: &[u8] = if shell == "bash" { b"\x1b]2;echo litty-hidden-probe\x07" } else { b"echo litty-hidden-probe\x07" };
        assert!(find(&output, hidden).is_some(), "{shell}: hidden command untitled: {}", text(&output));
    } else {
        assert!(!has(command_span(&output), b"\x1b]2;"), "{shell}: hidden command titled: {}", text(&output));
    }
    assert!(find(&output, title).is_none(), "{shell}: stale title: {}", text(&output));
    for round in 0..2 {
        session.write(b"echo litty-title-probe\r");
        let output = session.read_command();
        // With the DEBUG trap, history saved neither the hidden line nor a
        // dup of the saved probe: round 0 is a new entry (the previous one is
        // the HISTCONTROL setup), round 1 repeats it and is skipped.
        if titles_hidden || round == 0 {
            assert!(find(&output, title).is_some(), "{shell}: command untitled in round {round}: {}", text(&output));
        } else {
            assert!(!has(command_span(&output), b"\x1b]2;"), "{shell}: skipped repeat titled: {}", text(&output));
        }
    }
}

#[test]
fn command_title_bash() {
    run_command_title("bash");
}

#[test]
fn command_title_zsh() {
    run_command_title("zsh");
}

/// Hook functions must leave `$?` at 0 when the `title` feature is off: a
/// non-zero status from the Enter binding or the DEBUG trap changes what bash
/// does (`shopt -s extdebug` skips the command).
#[test]
fn accept_hook_status_is_zero_without_title() {
    let env = [("LITTY_SHELL_INTEGRATION_FEATURES", Path::new(""))];
    let Some((mut session, _)) = launch("bash", &env) else { return };
    session.write(b"READLINE_LINE='ls'; _litty_yo_accept; echo hook-status=$?\r");
    let output = session.read_command();
    assert!(has(&output, b"hook-status=0\r"), "non-zero hook status: {}", text(&output));
}

/// The path of an OSC 7 report, as Litty decodes it.
fn percent_decode(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = path;
    while let Some((&byte, after)) = rest.split_first() {
        let hex = after.get(..2).filter(|_| byte == b'%').and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        out.push(hex.unwrap_or(byte));
        rest = if hex.is_some() { &after[2..] } else { after };
    }
    out
}

/// The OSC 7 report must encode what the terminal would otherwise decode or
/// split (`%`, `;`, space). Which other bytes are encoded is the shell's choice:
/// fish 4 sends a report of its own after Litty's.
fn run_directory_report(shell: &str) {
    let Some((mut session, _)) = launch(shell, &[]) else { return };
    fs::create_dir(session.home.join("a%41 %;b &c \u{e9}")).expect("create directory");

    // A glob, so that no shell has to read the name from its input.
    session.write(b"cd a*\r");
    let output = session.read_command();
    let marker: &[u8] = b"\x1b]7;file://";
    let start = output
        .windows(marker.len())
        .rposition(|window| window == marker)
        .unwrap_or_else(|| panic!("{shell}: {}", text(&output)));
    let report = output[start + marker.len()..].split(|&byte| byte == 0x07 || byte == 0x1b).next().unwrap_or_default();
    assert!(!report.contains(&b';') && !report.contains(&b' '), "{shell}: {}", text(report));
    let path = percent_decode(report);
    assert!(path.ends_with("/a%41 %;b &c \u{e9}".as_bytes()), "{shell}: {}", text(report));
}

#[test]
fn directory_report_zsh() {
    run_directory_report("zsh");
}

#[test]
fn directory_report_bash() {
    run_directory_report("bash");
}

#[test]
fn directory_report_fish() {
    run_directory_report("fish");
}

/// Litty's `XDG_DATA_DIRS` entry must not reach programs started from fish,
/// which only splits that variable into a list from version 4.10.
#[test]
fn fish_removes_its_data_dir_entry() {
    let ours = Path::new("/nonexistent/litty-data");
    let dirs = Path::new("/nonexistent/litty-data:/usr/local/share:/usr/share");
    let env = [("LITTY_SHELL_INTEGRATION_XDG_DIR", ours), ("XDG_DATA_DIRS", dirs)];
    let Some((mut session, _)) = launch("fish", &env) else { return };

    // fish's `grep` function colours the match, which would split the bytes.
    session.write(b"env | command grep '^XDG_DATA_DIRS='\r");
    let output = session.read_command();
    assert!(has(&output, b"XDG_DATA_DIRS=/usr/local/share:/usr/share"), "{}", text(&output));
}

#[test]
fn strip_ansi_joins_highlighted_tokens() {
    let raw = b"\x1b7\x1b[1;36myo\x1b[0m \x1b[32mfind\x1b[0m\x1b]133;P;k=r\x1b\\\x1b]778;x\x07 a\x1b[1;98H\x1b8";
    assert_eq!(strip_ansi(raw), b"yo find a");
    assert_eq!(strip_ansi(b"ab\x1b"), b"ab");
}

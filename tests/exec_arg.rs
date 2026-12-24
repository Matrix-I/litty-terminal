//! End-to-end: `litty -e` runs a program in the first pane, or says why not
//! before opening a window.

#![cfg(target_os = "linux")]

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn litty() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_litty"));
    // The error paths must not need a display.
    command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").env("HOME", NO_HOME);
    command
}

/// For runs that end before a window: the host's config must stay out.
const NO_HOME: &str = "/nonexistent/litty-test-home";

#[test]
fn dash_e_without_a_command_exits_2_without_a_window() {
    let out = litty().arg("-e").output().expect("run litty -e");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "litty: -e needs a command, e.g. litty -e htop\nRun 'litty --help' for the commands.\n"
    );
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_program_that_is_not_found_exits_127_without_a_window() {
    let out = litty().args(["-e", "litty-no-such-program", "x"]).env("PATH", "/nonexistent").output().expect("run litty -e");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "litty: cannot run 'litty-no-such-program': not found, or not an executable file\n"
    );
    assert_eq!(out.status.code(), Some(127));
}

#[test]
fn a_non_utf8_argument_does_not_panic() {
    use std::os::unix::ffi::OsStringExt;
    let out = litty().arg(std::ffi::OsString::from_vec(b"\xff".to_vec())).output().expect("run litty");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown option"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_non_utf8_program_that_is_not_found_exits_127() {
    use std::os::unix::ffi::OsStringExt;
    let program = std::ffi::OsString::from_vec(b"\xff".to_vec());
    let out = litty().arg("-e").arg(program).env("PATH", "/nonexistent").output().expect("run litty -e");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot run"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(out.status.code(), Some(127));
}

#[test]
fn a_program_run_from_a_deleted_directory_exits_1_without_running() {
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let dir = base.join(format!("exec-gone-{}", std::process::id()));
    let marker = base.join(format!("exec-gone-{}.ran", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    std::fs::create_dir(&dir).unwrap();
    let out = litty_command_from_gone_dir(&dir, &marker);
    let _ = std::fs::remove_dir(&dir);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let expected = format!(
        "litty: cannot run 'sh': the launch directory is gone: {}\n",
        std::io::Error::from_raw_os_error(libc::ENOENT)
    );
    assert_eq!(stderr, expected);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(!marker.exists(), "the program ran");
}

/// Starts litty in `dir` after removing it; paths are positional arguments.
fn litty_command_from_gone_dir(dir: &std::path::Path, marker: &std::path::Path) -> std::process::Output {
    let mut command = Command::new("/bin/sh");
    command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY").env("HOME", NO_HOME);
    command
        .args(["-c", r#"cd "$1" && rmdir "$1" && exec "$2" -e sh -c 'touch "$0"' "$3""#, "sh"])
        .arg(dir).arg(env!("CARGO_BIN_EXE_litty")).arg(marker)
        .output().expect("run litty")
}

/// A private home (`auto-update = off`: no network, no update notice) and a
/// private activation registry, so the GUI run touches nothing of the user's;
/// X11 only, so a local `xvfb-run` never opens the window on the desktop.
struct Sandbox(std::path::PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}
fn sandbox(tag: &str) -> Sandbox {
    use std::os::unix::fs::PermissionsExt;
    let root = std::fs::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap().join(format!("exec-arg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["home/.litty", "run", "work"] { std::fs::create_dir_all(root.join(dir)).unwrap(); }
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("home/.litty/config"), "auto-update = off\n").unwrap();
    Sandbox(root)
}

/// `litty -e argv…` started in `dir`, with the sandbox's home and runtime
/// directories.
fn gui_command(sandbox: &Sandbox, dir: &Path, argv: &[impl AsRef<OsStr>]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_litty"));
    command.current_dir(dir).arg("-e").args(argv)
        .env("HOME", sandbox.0.join("home"))
        .env("XDG_RUNTIME_DIR", sandbox.0.join("run"))
        .env("LITTY_ACTIVATION_DIR", sandbox.0.join("run"))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    command
}

/// Runs `litty -e argv…` in `dir` and waits up to 30 s for it to exit.
fn run_gui(sandbox: &Sandbox, dir: &Path, argv: &[impl AsRef<OsStr>]) -> std::process::Output {
    wait_gui(gui_command(sandbox, dir, argv))
}

/// Starts `command` and waits up to 30 s for it to exit.
fn wait_gui(mut command: Command) -> std::process::Output {
    let child = command.spawn().expect("start litty -e");
    let pid = child.id() as libc::pid_t;
    let (done, exited) = std::sync::mpsc::channel();
    std::thread::spawn(move || { done.send(child.wait_with_output()).ok(); });
    match exited.recv_timeout(Duration::from_secs(30)) {
        Ok(output) => output.expect("wait for litty"),
        Err(_) => {
            // SAFETY: pid is our own child, still unreaped (its waiter has not returned).
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("litty did not exit after its -e program ended");
        }
    }
}

#[test]
fn a_window_that_cannot_open_says_why() {
    let sandbox = sandbox("no-display");
    let mut command = gui_command(&sandbox, &sandbox.0.join("work"), &["true"]);
    command.env_remove("DISPLAY");
    let out = wait_gui(command);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("litty: cannot create initial window: could not open an X11 window"), "{stderr}");
    assert_eq!(out.status.code(), Some(1), "{stderr}");
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn the_program_runs_in_the_launch_directory_and_litty_exits_after_it() {
    let sandbox = sandbox("run");
    let work = sandbox.0.join("work");
    let out = run_gui(&sandbox, &work, &["sh", "-c", "pwd -P > written", "sh"]);
    let written = std::fs::read_to_string(work.join("written")).expect("the program ran and wrote its directory");
    assert_eq!(written, format!("{}\n", work.display()));
    assert!(out.status.success(), "{:?} {}", out.status, String::from_utf8_lossy(&out.stderr));
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_program_that_passes_the_check_but_cannot_exec_exits_126() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = sandbox("noexec");
    // Executable, but its interpreter does not exist: execve fails with ENOENT.
    let program = sandbox.0.join("work/not-a-program");
    std::fs::write(&program, "#!/nonexistent/interp\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = run_gui(&sandbox, &sandbox.0.join("work"), &["./not-a-program"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let expected = format!("litty: cannot run the -e program: {}", std::io::Error::from_raw_os_error(libc::ENOENT));
    assert!(stderr.contains(&expected), "{stderr}");
    assert_eq!(out.status.code(), Some(126), "{stderr}");
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_file_without_a_shebang_runs_through_sh() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = sandbox("no-shebang");
    let work = sandbox.0.join("work");
    // No `#!`: like `execvp`, litty runs it with `/bin/sh`.
    let program = work.join("script");
    std::fs::write(&program, "printf %s \"$1\" > written\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = run_gui(&sandbox, &work, &["./script", "hi"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(std::fs::read_to_string(work.join("written")).ok().as_deref(), Some("hi"), "{stderr}");
    assert!(out.status.success(), "{:?} {stderr}", out.status);
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_non_utf8_launch_directory_is_the_programs_directory() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let sandbox = sandbox("non-utf8-cwd");
    let mut name = b"cwd-".to_vec();
    name.push(0xff);
    let work = sandbox.0.join(std::ffi::OsString::from_vec(name));
    std::fs::create_dir(&work).unwrap();
    let marker = sandbox.0.join("written");
    let out = run_gui(&sandbox, &work, &[OsStr::new("sh"), OsStr::new("-c"), OsStr::new("pwd -P > \"$0\""), marker.as_os_str()]);
    let mut expected = std::fs::canonicalize(&work).unwrap().as_os_str().as_bytes().to_vec();
    expected.push(b'\n');
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(std::fs::read(&marker).expect("the program ran"), expected, "{stderr}");
    assert!(out.status.success(), "{:?} {stderr}", out.status);
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_non_utf8_inherited_pwd_reaches_the_program() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let sandbox = sandbox("non-utf8-pwd");
    let mut name = b"pwd-".to_vec();
    name.push(0xff);
    let work = sandbox.0.join(std::ffi::OsString::from_vec(name));
    std::fs::create_dir(&work).unwrap();
    let marker = sandbox.0.join("written");
    // A shell started litty here, so it inherits this non-UTF-8 `PWD`.
    let mut command = gui_command(&sandbox, &work, &[OsStr::new("sh"), OsStr::new("-c"), OsStr::new("printf %s \"$PWD\" > \"$0\""), marker.as_os_str()]);
    command.env("PWD", &work);
    let out = wait_gui(command);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(std::fs::read(&marker).ok(), Some(work.as_os_str().as_bytes().to_vec()), "{stderr}");
    assert!(out.status.success(), "{:?} {stderr}", out.status);
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn the_program_gets_litty_terminal_variables_and_other_variables_verbatim() {
    use std::os::unix::ffi::OsStringExt;
    let sandbox = sandbox("env");
    let work = sandbox.0.join("work");
    let mut command = gui_command(&sandbox, &work, &["sh", "-c", "printf '%s|%s|%s|%s' \"$TERM_PROGRAM\" \"${OLDPWD-unset}\" \"${GHOSTTY_RESOURCES_DIR-unset}\" \"$LITTY_TEST_RAW\" > written"]);
    command.env("TERM_PROGRAM", "other").env("OLDPWD", "/").env("GHOSTTY_RESOURCES_DIR", "/")
        .env("LITTY_TEST_RAW", std::ffi::OsString::from_vec(b"a\xffb".to_vec()));
    let out = wait_gui(command);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(std::fs::read(work.join("written")).ok(), Some(b"litty|unset|unset|a\xffb".to_vec()), "{stderr}");
    assert!(out.status.success(), "{:?} {stderr}", out.status);
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn litty_exits_with_the_programs_status() {
    let sandbox = sandbox("status");
    let out = run_gui(&sandbox, &sandbox.0.join("work"), &["sh", "-c", "exit 3"]);
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_program_killed_by_a_signal_exits_128_plus_signal() {
    let sandbox = sandbox("signal");
    let out = run_gui(&sandbox, &sandbox.0.join("work"), &["sh", "-c", "kill -TERM $$"]);
    assert_eq!(out.status.code(), Some(128 + libc::SIGTERM), "{}", String::from_utf8_lossy(&out.stderr));
}

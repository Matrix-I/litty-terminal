//! End-to-end: the hidden `+translate-shader` action of the built binary, which
//! the app runs to compile a `custom-shader` out of its own process.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn translate(version: &str, glsl: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_litty"))
        .args(["+translate-shader", version])
        .env("HOME", "/nonexistent/litty-test-home")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run litty +translate-shader");
    // A child that exits without reading closes the pipe; its status says why.
    let _ = child.stdin.take().expect("stdin").write_all(glsl.as_bytes());
    child.wait_with_output().expect("wait for litty")
}

/// As the app's wrapper declares the source pass.
const HEAD: &str = "#version 450
layout(push_constant) uniform G { vec4 resolution; } g;
layout(set = 0, binding = 1) uniform texture2D t;
layout(set = 0, binding = 2) uniform sampler s;
layout(location = 0) out vec4 color;
#define iChannel0 sampler2D(t, s)
";

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn glsl_on_stdin_comes_back_translated() {
    let out = translate(env!("CARGO_PKG_VERSION"), &format!("{HEAD}void main() {{ color = vec4(1.0); }}\n"));
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let (len, code) = out.stdout.split_first_chunk::<4>().expect("a length");
    assert_eq!(u32::from_le_bytes(*len) as usize, code.len());
    assert!(!code.is_empty());
}

/// An exit, not an abort: the OS would report that as a crash of Litty.
#[test]
fn a_panic_in_naga_exits_with_a_message() {
    let glsl = format!("{HEAD}const float S = iChannel0;\nvoid main() {{ color = vec4(S); }}\n");
    let out = translate(env!("CARGO_PKG_VERSION"), &glsl);
    assert_eq!(out.status.code(), Some(101), "{:?} {}", out.status, stderr(&out));
    assert!(stderr(&out).contains("index out of bounds"), "{}", stderr(&out));
}

#[test]
fn a_stack_overflow_exits_instead_of_aborting() {
    let glsl = format!("{HEAD}void main() {{ color = vec4({}1.0{}); }}\n", "(".repeat(100_000), ")".repeat(100_000));
    let out = translate(env!("CARGO_PKG_VERSION"), &glsl);
    assert_eq!(out.status.code(), Some(70), "{:?} {}", out.status, stderr(&out));
}

/// The binary at the app's path after a self-update.
#[test]
fn another_version_refuses() {
    let out = translate("0.0.0", "");
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty() && stderr(&out).contains("restart"), "{}", stderr(&out));
}

/// Litty ends a child that takes too long, unless Litty is gone itself. A
/// shader that never arrives stands for one that naga never finishes.
#[test]
fn a_child_nobody_ends_ends_by_itself() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Command::new(env!("CARGO_BIN_EXE_litty"))
        .args(["+translate-shader", env!("CARGO_PKG_VERSION")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("run litty +translate-shader");
    // Held open: its end would be the end of the shader.
    let stdin = child.stdin.take();
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("ask for the child's status") {
            break Some(status);
        }
        if std::time::Instant::now() >= limit {
            child.kill().expect("end the child");
            child.wait().expect("reap the child");
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    drop(stdin);
    assert_eq!(status.expect("it ran on").signal(), Some(libc::SIGALRM));
}

/// The app's own path to the child (spawning itself, on the UI thread), which
/// the unit tests bypass: only the broken shader of the two is reported.
#[test]
#[ignore = "needs a display; opens a window for a moment"]
fn the_app_translates_its_shaders_through_the_action() {
    let home = std::env::temp_dir().join(format!("litty-shader-app-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".litty")).expect("temporary home");
    let (good, bad) = (home.join("good.glsl"), home.join("bad.glsl"));
    std::fs::write(&good, "void mainImage(out vec4 o, in vec2 f) { o = vec4(mod(f.x, 2.0)); }").expect("good shader");
    std::fs::write(&bad, "void mainImage(out vec4 o, in vec2 f) { o = nope; }").expect("bad shader");
    let config = format!("auto-update = off\ncustom-shader = {}\ncustom-shader = {}\n", good.display(), bad.display());
    std::fs::write(home.join(".litty/config"), config).expect("config");
    let out = Command::new(env!("CARGO_BIN_EXE_litty"))
        .args(["-e", "/bin/sleep", "1"])
        .env("HOME", &home)
        .output()
        .expect("run litty -e");
    std::fs::remove_dir_all(&home).expect("remove temporary home");
    let stderr = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(stderr.matches("litty: custom-shader ").count(), 1, "{stderr}");
    assert!(stderr.contains("bad.glsl: line 1: Unknown variable: nope"), "{stderr}");
}

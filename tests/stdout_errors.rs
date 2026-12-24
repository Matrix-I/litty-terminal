//! End-to-end: a command whose stdout cannot be written reports it and
//! fails instead of panicking.

#![cfg(target_os = "linux")]

use std::fs::OpenOptions;
use std::process::Command;

#[test]
#[ignore = "needs a display; CI runs it under Xvfb"]
fn a_full_stdout_is_reported_and_fails_the_command() {
    // Every write to /dev/full fails with ENOSPC. The throughput benchmark
    // prints through `outln!` and has no pass/fail threshold, so only the
    // write error can fail it: the exit status comes from the stdout check
    // at the end of `main`, not from the benchmark's own result. It drives
    // the GUI, so without a display it fails before writing anything.
    let full = OpenOptions::new().write(true).open("/dev/full").expect("open /dev/full");
    let out = Command::new(env!("CARGO_BIN_EXE_litty"))
        .args(["+bench-pty-throughput", "1"])
        .env("HOME", "/nonexistent/litty-test-home")
        .stdout(full)
        .output()
        .expect("run litty +bench-pty-throughput");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert_eq!(stderr.matches("litty: cannot write to stdout:").count(), 1, "reported once; stderr: {stderr}");
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
}

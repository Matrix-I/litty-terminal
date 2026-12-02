//! Command-line dispatch for `litty +<command>` / `--<command>`.

use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Print the version and exit.
    Version,
    /// Print the usage text and exit.
    Help,
    Reuse,
    ListThemes,
    /// `+toggle-quick-terminal` from before the Quick Terminal was removed.
    QuickTerminalRemoved,
    CheckUpdate,
    Update { force: bool },
    BenchPerf,
    BenchStress { lines: usize },
    BenchFeatures,
    BenchDsr { iterations: usize },
    /// Internal: the child process of `BenchDsr`, which runs on a PTY.
    BenchDsrChild { out: String, warmup: usize, iterations: usize },
    /// Keystroke → GPU-completed frame in a real window.
    BenchInputLatency { samples: usize },
    /// Internal: the echo program `BenchInputLatency` runs in its pane.
    BenchEchoChild,
    /// Process launch → first GPU-completed frame, over several launches.
    BenchFirstFrame { runs: usize },
    /// Internal: one launch of `BenchFirstFrame`; `spawn_ns` is the parent's clock at spawn.
    BenchFirstFrameChild { spawn_ns: u64 },
    /// Bytes per second through PTY, parser and drawing, per stream kind.
    BenchPtyThroughput {
        mib: usize,
        /// Query kept in the find box while the stream runs.
        find: Option<String>,
    },
    /// Internal: the app `BenchPtyThroughput` runs for one stream kind.
    BenchPtyThroughputGui {
        kind: String,
        mib: usize,
        out: String,
        /// Query kept in the find box while the stream runs.
        find: Option<String>,
    },
    /// Internal: the stream writer that app runs in its pane.
    BenchCatChild { kind: String, mib: usize, out: String },
    Run { bench_ram: bool, bench_all: bool, scroll_fps: bool },
}

/// `args[i]` as a count in `1..=max`; anything else (missing, zero, too big,
/// not a number) is `None` so the caller falls back to its default.
fn count_arg(args: &[String], i: usize, max: usize) -> Option<usize> {
    args.get(i)?.parse().ok().filter(|n| (1..=max).contains(n))
}

/// The value after `--find` among `args[from..]`: the query the throughput
/// benchmark keeps in the find box. `None` when absent or empty.
fn find_arg(args: &[String], from: usize) -> Option<String> {
    let i = args.iter().skip(from).position(|a| a == "--find")? + from;
    args.get(i + 1).filter(|q| !q.is_empty()).cloned()
}

pub(crate) const VERSION_LINE: &str = concat!("litty ", env!("CARGO_PKG_VERSION"));

/// Printed lines start at column 0, so the text is built from one literal per line.
pub(crate) const HELP: &str = concat!(
    "litty ", env!("CARGO_PKG_VERSION"), " — GPU terminal emulator\n",
    "\n",
    "Usage: litty [COMMAND]\n",
    "\n",
    "With no command, Litty opens a terminal window.\n",
    "\n",
    "Commands:\n",
    "  +reuse                    Open a window in the newest running Litty, or start one\n",
    "  +list-themes              List the bundled themes\n",
    "  +check-update             Check whether a newer release is available\n",
    "  +update [--force|-f]      Download and install the newest release\n",
    "  +bench-ram                Measure idle memory with windows and tabs\n",
    "  +bench-all                Run the latency, render and feature benchmarks, then +bench-ram\n",
    "  +bench-perf               Run the latency, render and feature benchmarks\n",
    "  +bench-stress [LINES]     Render stress benchmark\n",
    "  +bench-features           Critical features benchmark\n",
    "  +bench-dsr [N]            Device status report round trips\n",
    "  +bench-input-latency [N]  Keystroke to GPU-completed frame\n",
    "  +bench-first-frame [N]    Launch to first GPU-completed frame\n",
    "  +bench-pty-throughput [MIB] [--find QUERY]\n",
    "                            Bytes per second through PTY, parser and drawing\n",
    "  +bench-scroll-fps         Scrolling frame rate in a window\n",
    "  +version, -V              Print the version\n",
    "  +help, -h                 Print this help\n",
    "\n",
    "Each +command can also be written --command.\n",
);

/// Set once a stdout write error other than a closed pipe has been reported.
static STDOUT_ERROR_REPORTED: AtomicBool = AtomicBool::new(false);

/// Writes `args` (and a newline if `newline`) to `out` for a command's
/// progress output. Unlike `println!`, a closed reader (`litty +update |
/// head -1`) does not panic: the output is dropped and the command goes on.
/// Another write error is reported on `err` once per `reported` flag.
pub(crate) fn write_to(out: &mut impl Write, err: &mut impl Write, args: fmt::Arguments, newline: bool, reported: &AtomicBool) {
    let result = out.write_fmt(args).and_then(|()| if newline { out.write_all(b"\n") } else { Ok(()) });
    match result {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        Err(e) => {
            if !reported.swap(true, Ordering::Relaxed) {
                // Nothing more can be reported if stderr fails too.
                let _ = writeln!(err, "litty: cannot write to stdout: {e}");
            }
        }
    }
}

/// Whether a command's stdout output failed for a reason other than a closed
/// pipe; `main` then exits 1 once the command has finished.
pub(crate) fn stdout_failed() -> bool {
    STDOUT_ERROR_REPORTED.load(Ordering::Relaxed)
}

/// [`write_to`] on the process's stdout and stderr.
pub(crate) fn write_stdout(args: fmt::Arguments, newline: bool) {
    write_to(&mut io::stdout().lock(), &mut io::stderr(), args, newline, &STDOUT_ERROR_REPORTED);
}

/// `print!` for command output that must not panic on a closed pipe.
macro_rules! out {
    ($($arg:tt)*) => { $crate::cli::write_stdout(format_args!($($arg)*), false) };
}

/// `println!` for command output that must not panic on a closed pipe.
macro_rules! outln {
    () => { $crate::cli::write_stdout(format_args!(""), true) };
    ($($arg:tt)*) => { $crate::cli::write_stdout(format_args!($($arg)*), true) };
}

pub(crate) use {out, outln};

/// Writes `text` to `out` and flushes it, returning the process exit status.
/// A closed reader (`litty --version | true`) is not an error; any other
/// write error is reported on `err` and fails the command.
pub(crate) fn print_text(out: &mut impl Write, err: &mut impl Write, text: &str) -> i32 {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(e) => {
            // Nothing more can be reported if stderr fails too; the exit status still says so.
            let _ = writeln!(err, "litty: cannot write to stdout: {e}");
            1
        }
    }
}

pub(crate) fn parse(args: &[String]) -> Command {
    let first = args.get(1).map(String::as_str).unwrap_or("");
    let is = |names: &[&str]| names.contains(&first);
    if is(&["--version", "-V", "+version"]) {
        Command::Version
    } else if is(&["--help", "-h", "+help"]) {
        Command::Help
    } else if is(&["+reuse", "--reuse"]) {
        Command::Reuse
    } else if is(&["+list-themes", "--list-themes"]) {
        Command::ListThemes
    } else if is(&["+toggle-quick-terminal"]) {
        Command::QuickTerminalRemoved
    } else if is(&["+check-update", "--check-update"]) {
        Command::CheckUpdate
    } else if is(&["+update", "--update"]) {
        Command::Update { force: args.iter().any(|a| a == "--force" || a == "-f") }
    } else if is(&["+bench-perf", "--bench-perf"]) {
        Command::BenchPerf
    } else if is(&["+bench-stress", "--bench-stress"]) {
        Command::BenchStress { lines: args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20_000) }
    } else if is(&["+bench-features", "--bench-features"]) {
        Command::BenchFeatures
    } else if is(&["+bench-dsr", "--bench-dsr"]) {
        Command::BenchDsr {
            iterations: args.get(2).and_then(|s| s.parse().ok()).unwrap_or(crate::bench_dsr::ITERATIONS),
        }
    } else if is(&["+bench-input-latency", "--bench-input-latency"]) {
        Command::BenchInputLatency {
            samples: count_arg(args, 2, crate::bench_input::MAX_SAMPLES).unwrap_or(crate::bench_input::DEFAULT_SAMPLES),
        }
    } else if is(&[crate::bench_input::ECHO_CHILD_FLAG]) {
        Command::BenchEchoChild
    } else if is(&["+bench-first-frame", "--bench-first-frame"]) {
        Command::BenchFirstFrame {
            runs: count_arg(args, 2, crate::bench_startup::MAX_RUNS).unwrap_or(crate::bench_startup::DEFAULT_RUNS),
        }
    } else if is(&["+bench-pty-throughput", "--bench-pty-throughput"]) {
        Command::BenchPtyThroughput {
            mib: count_arg(args, 2, crate::bench_throughput::MAX_MIB).unwrap_or(crate::bench_throughput::DEFAULT_MIB),
            find: find_arg(args, 2),
        }
    } else if is(&[crate::bench_throughput::GUI_FLAG, crate::bench_throughput::CAT_CHILD_FLAG]) {
        let kind = args.get(2).cloned().unwrap_or_default();
        let mib = count_arg(args, 3, crate::bench_throughput::MAX_MIB).unwrap_or(crate::bench_throughput::DEFAULT_MIB);
        let out = args.get(4).cloned().unwrap_or_default();
        let find = args.get(5).filter(|q| !q.is_empty()).cloned();
        if first == crate::bench_throughput::GUI_FLAG {
            Command::BenchPtyThroughputGui { kind, mib, out, find }
        } else {
            Command::BenchCatChild { kind, mib, out }
        }
    } else if is(&[crate::bench_startup::CHILD_FLAG]) {
        Command::BenchFirstFrameChild { spawn_ns: args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0) }
    } else if is(&[crate::bench_dsr::CHILD_FLAG]) {
        let num = |i: usize| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
        Command::BenchDsrChild { out: args.get(2).cloned().unwrap_or_default(), warmup: num(3), iterations: num(4) }
    } else {
        let bench_all = is(&["+bench-all", "--bench-all"]);
        Command::Run {
            bench_ram: bench_all || is(&["+bench-ram", "--bench-ram"]),
            bench_all,
            scroll_fps: is(&["+bench-scroll-fps", "--bench-scroll-fps"]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        std::iter::once("litty").chain(a.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn reuse_spellings_are_explicit_and_benchmarks_stay_local() {
        assert_eq!(parse(&argv(&["+reuse"])), Command::Reuse);
        assert_eq!(parse(&argv(&["--reuse"])), Command::Reuse);
        assert_eq!(parse(&argv(&[])), Command::Run {
            bench_ram: false, bench_all: false, scroll_fps: false,
        });
        assert_eq!(parse(&argv(&["+bench-features"])), Command::BenchFeatures);
    }

    #[test]
    fn no_args_runs_terminal() {
        assert_eq!(parse(&argv(&[])), Command::Run { bench_ram: false, bench_all: false, scroll_fps: false });
    }

    #[test]
    fn plus_and_dash_spellings_are_equivalent() {
        for (plus, dash, want) in [
            ("+list-themes", "--list-themes", Command::ListThemes),
            ("+check-update", "--check-update", Command::CheckUpdate),
            ("+bench-perf", "--bench-perf", Command::BenchPerf),
            ("+bench-features", "--bench-features", Command::BenchFeatures),
        ] {
            assert_eq!(parse(&argv(&[plus])), want);
            assert_eq!(parse(&argv(&[dash])), want);
        }
    }

    #[test]
    fn toggle_quick_terminal_says_it_was_removed() {
        // A desktop shortcut still running it must not start a new instance.
        assert_eq!(parse(&argv(&["+toggle-quick-terminal"])), Command::QuickTerminalRemoved);
        assert_eq!(parse(&argv(&["--toggle-quick-terminal"])), Command::Run { bench_ram: false, bench_all: false, scroll_fps: false });
    }

    #[test]
    fn update_force_flag_anywhere() {
        assert_eq!(parse(&argv(&["+update"])), Command::Update { force: false });
        assert_eq!(parse(&argv(&["--update", "-f"])), Command::Update { force: true });
        assert_eq!(parse(&argv(&["+update", "--force"])), Command::Update { force: true });
    }

    #[test]
    fn bench_stress_line_count_defaults_and_parses() {
        assert_eq!(parse(&argv(&["+bench-stress"])), Command::BenchStress { lines: 20_000 });
        assert_eq!(parse(&argv(&["--bench-stress", "500"])), Command::BenchStress { lines: 500 });
        assert_eq!(parse(&argv(&["--bench-stress", "abc"])), Command::BenchStress { lines: 20_000 });
    }

    #[test]
    fn bench_dsr_parses_iterations_and_child_arguments() {
        assert_eq!(parse(&argv(&["+bench-dsr"])), Command::BenchDsr { iterations: 1000 });
        assert_eq!(parse(&argv(&["--bench-dsr", "50"])), Command::BenchDsr { iterations: 50 });
        assert_eq!(
            parse(&argv(&["+bench-dsr-child", "/tmp/x", "10", "20"])),
            Command::BenchDsrChild { out: "/tmp/x".into(), warmup: 10, iterations: 20 }
        );
    }

    #[test]
    fn bench_input_latency_parses_sample_count_and_child() {
        assert_eq!(parse(&argv(&["+bench-input-latency"])), Command::BenchInputLatency { samples: 1000 });
        assert_eq!(parse(&argv(&["--bench-input-latency", "200"])), Command::BenchInputLatency { samples: 200 });
        assert_eq!(parse(&argv(&["+bench-input-latency", "0"])), Command::BenchInputLatency { samples: 1000 });
        assert_eq!(parse(&argv(&["+bench-input-latency", "100001"])), Command::BenchInputLatency { samples: 1000 });
        assert_eq!(parse(&argv(&["+bench-echo-child"])), Command::BenchEchoChild);
    }

    #[test]
    fn bench_first_frame_parses_runs_and_child_clock() {
        assert_eq!(parse(&argv(&["+bench-first-frame"])), Command::BenchFirstFrame { runs: 10 });
        assert_eq!(parse(&argv(&["--bench-first-frame", "3"])), Command::BenchFirstFrame { runs: 3 });
        assert_eq!(parse(&argv(&["+bench-first-frame", "0"])), Command::BenchFirstFrame { runs: 10 });
        assert_eq!(parse(&argv(&["+bench-first-frame", "1001"])), Command::BenchFirstFrame { runs: 10 });
        assert_eq!(parse(&argv(&["+bench-first-frame-child", "123"])), Command::BenchFirstFrameChild { spawn_ns: 123 });
        assert_eq!(parse(&argv(&["+bench-first-frame-child"])), Command::BenchFirstFrameChild { spawn_ns: 0 });
    }

    #[test]
    fn bench_pty_throughput_parses_size_and_internal_arguments() {
        assert_eq!(parse(&argv(&["+bench-pty-throughput"])), Command::BenchPtyThroughput { mib: 64, find: None });
        assert_eq!(parse(&argv(&["--bench-pty-throughput", "8"])), Command::BenchPtyThroughput { mib: 8, find: None });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "18000000000000"])), Command::BenchPtyThroughput { mib: 64, find: None });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find", "err"])), Command::BenchPtyThroughput { mib: 8, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "err"])), Command::BenchPtyThroughput { mib: 64, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find"])), Command::BenchPtyThroughput { mib: 8, find: None });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "8", "--find", ""])), Command::BenchPtyThroughput { mib: 8, find: None });
        assert_eq!(
            parse(&argv(&["+bench-pty-throughput-gui", "sgr", "8", "/tmp/r"])),
            Command::BenchPtyThroughputGui { kind: "sgr".into(), mib: 8, out: "/tmp/r".into(), find: None }
        );
        assert_eq!(
            parse(&argv(&["+bench-pty-throughput-gui", "sgr", "8", "/tmp/r", "err"])),
            Command::BenchPtyThroughputGui { kind: "sgr".into(), mib: 8, out: "/tmp/r".into(), find: Some("err".into()) }
        );
        assert_eq!(
            parse(&argv(&["+bench-cat-child", "code", "4", "/tmp/r"])),
            Command::BenchCatChild { kind: "code".into(), mib: 4, out: "/tmp/r".into() }
        );
    }

    #[test]
    fn bench_all_implies_bench_ram() {
        assert_eq!(parse(&argv(&["+bench-all"])), Command::Run { bench_ram: true, bench_all: true, scroll_fps: false });
        assert_eq!(parse(&argv(&["--bench-ram"])), Command::Run { bench_ram: true, bench_all: false, scroll_fps: false });
        assert_eq!(parse(&argv(&["+bench-scroll-fps"])), Command::Run { bench_ram: false, bench_all: false, scroll_fps: true });
    }

    #[test]
    fn version_and_help_spellings() {
        for a in ["--version", "-V", "+version"] { assert_eq!(parse(&argv(&[a])), Command::Version, "{a}"); }
        for a in ["--help", "-h", "+help"] { assert_eq!(parse(&argv(&[a])), Command::Help, "{a}"); }
    }

    #[test]
    fn help_lists_every_user_command_and_each_parses() {
        for cmd in ["+reuse", "+list-themes", "+check-update", "+update", "+bench-ram", "+bench-all",
                    "+bench-perf", "+bench-stress", "+bench-features", "+bench-dsr", "+bench-input-latency",
                    "+bench-first-frame", "+bench-pty-throughput", "+bench-scroll-fps", "+version", "+help"] {
            assert!(HELP.contains(cmd), "help misses {cmd}");
            assert_ne!(parse(&argv(&[cmd])), parse(&argv(&[])), "{cmd} is not a command");
        }
        assert!(HELP.contains("[--find QUERY]"), "help misses --find");
        assert!(!HELP.contains("child"), "internal flags stay hidden");
    }

    #[test]
    fn version_line_names_the_crate_version() {
        assert_eq!(VERSION_LINE, concat!("litty ", env!("CARGO_PKG_VERSION")));
    }

    /// Fails every write or flush with `kind`.
    struct FailingWriter { kind: io::ErrorKind, at_flush: bool }

    impl Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.at_flush { Ok(buf.len()) } else { Err(io::Error::from(self.kind)) }
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(self.kind))
        }
    }

    #[test]
    fn stdout_writes_go_through_and_end_lines_on_request() {
        let (mut out, mut err, reported) = (Vec::new(), Vec::new(), AtomicBool::new(false));
        write_to(&mut out, &mut err, format_args!("a {}", 1), false, &reported);
        write_to(&mut out, &mut err, format_args!("b"), true, &reported);
        assert_eq!(out, b"a 1b\n");
        assert!(err.is_empty());
    }

    #[test]
    fn stdout_writes_ignore_a_closed_pipe() {
        let (mut err, reported) = (Vec::new(), AtomicBool::new(false));
        let mut out = FailingWriter { kind: io::ErrorKind::BrokenPipe, at_flush: false };
        write_to(&mut out, &mut err, format_args!("x"), true, &reported);
        write_to(&mut out, &mut err, format_args!("y"), true, &reported);
        assert!(err.is_empty());
    }

    #[test]
    fn stdout_writes_report_another_error_once() {
        let (mut err, reported) = (Vec::new(), AtomicBool::new(false));
        let mut out = FailingWriter { kind: io::ErrorKind::StorageFull, at_flush: false };
        write_to(&mut out, &mut err, format_args!("x"), true, &reported);
        write_to(&mut out, &mut err, format_args!("y"), true, &reported);
        let msg = String::from_utf8(err).unwrap();
        assert_eq!(msg, format!("litty: cannot write to stdout: {}\n", io::Error::from(io::ErrorKind::StorageFull)));
    }

    #[test]
    fn print_text_writes_the_text_and_succeeds() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(print_text(&mut out, &mut err, "litty 1\n"), 0);
        assert_eq!(out, b"litty 1\n");
        assert!(err.is_empty());
    }

    #[test]
    fn print_text_ignores_a_closed_pipe() {
        for at_flush in [false, true] {
            let mut err = Vec::new();
            let mut out = FailingWriter { kind: io::ErrorKind::BrokenPipe, at_flush };
            assert_eq!(print_text(&mut out, &mut err, "x\n"), 0, "at_flush={at_flush}");
            assert!(err.is_empty(), "at_flush={at_flush}");
        }
    }

    #[test]
    fn print_text_reports_other_write_errors() {
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::Other] {
            for at_flush in [false, true] {
                let mut err = Vec::new();
                let mut out = FailingWriter { kind, at_flush };
                assert_eq!(print_text(&mut out, &mut err, "x\n"), 1, "{kind:?} at_flush={at_flush}");
                let msg = String::from_utf8(err).unwrap();
                assert_eq!(msg, format!("litty: cannot write to stdout: {}\n", io::Error::from(kind)));
            }
        }
    }
}

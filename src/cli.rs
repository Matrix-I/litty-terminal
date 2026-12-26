//! Command-line dispatch for `litty +<command>` / `--<command>`.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::terminal::escape_controls;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Print the version and exit.
    Version,
    /// Print the usage text and exit.
    Help,
    Reuse,
    /// Internal: translate the GLSL on stdin for a running Litty of `version`.
    TranslateShader { version: String },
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
    /// `-e PROGRAM [ARGS...]`: run that argv in the first pane instead of the shell.
    Exec(Vec<OsString>),
    /// `-e` with nothing after it: reported, no window opens.
    ExecMissing,
    Run { bench_ram: bool, bench_all: bool, scroll_fps: bool },
    /// An argument that is no command: reported, no window opens.
    Unknown(String),
}

/// `args[i]` as a count in `1..=max`; anything else (missing, zero, too big,
/// not a number) is `None` so the caller falls back to its default.
fn count_arg(args: &[String], i: usize, max: usize) -> Option<usize> {
    args.get(i)?.parse().ok().filter(|n| (1..=max).contains(n))
}

/// `+bench-pty-throughput` arguments in any order: the first valid size
/// (MiB) and the query after `--find` (kept in the find box). A `--find`
/// followed by nothing, by `--find` or by an empty string sets no query.
fn throughput_args(args: &[String], from: usize) -> (Option<usize>, Option<String>) {
    let (mut mib, mut find) = (None, None);
    let mut i = from;
    while i < args.len() {
        if args[i] == "--find" {
            match args.get(i + 1) {
                Some(q) if q != "--find" => {
                    if !q.is_empty() {
                        find = Some(q.clone());
                    }
                    i += 2;
                }
                _ => i += 1,
            }
        } else {
            mib = mib.or_else(|| count_arg(args, i, crate::bench_throughput::MAX_MIB));
            i += 1;
        }
    }
    (mib, find)
}

pub(crate) const VERSION_LINE: &str = concat!("litty ", env!("CARGO_PKG_VERSION"));

/// Printed lines start at column 0, so the text is built from one literal per line.
pub(crate) const HELP: &str = concat!(
    "litty ", env!("CARGO_PKG_VERSION"), " — GPU terminal emulator\n",
    "\n",
    "Usage: litty [COMMAND]\n",
    "       litty -e PROGRAM [ARGS...]\n",
    "\n",
    "With no command, Litty opens a terminal window.\n",
    "\n",
    "Commands:\n",
    "  +reuse                    Open a window in the newest running Litty, or start one\n",
    "  -e PROGRAM [ARGS...]      Run PROGRAM in the first pane instead of the shell\n",
    "  +list-themes              List the bundled themes\n",
    "  +check-update             Check whether a newer release is available\n",
    "  +update [--force|-f]      Download and install the newest release\n",
    "  +bench-ram                Check idle memory and CPU; ends with all windows closed\n",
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

/// What `litty <arg>` prints on stderr for an argument that is no command.
/// Control characters are escaped, so an argument cannot send escape
/// sequences to the user's terminal.
pub(crate) fn unknown_message(arg: &str) -> String {
    format!("litty: unknown option '{}'\nRun 'litty --help' for the commands.\n", escape_controls(arg))
}

pub(crate) const EXEC_MISSING_MESSAGE: &str = "litty: -e needs a command, e.g. litty -e htop\nRun 'litty --help' for the commands.\n";

pub(crate) fn exec_not_found_message(program: &OsStr) -> String {
    format!("litty: cannot run '{}': not found, or not an executable file\n", escape_controls(&program.to_string_lossy()))
}

/// `-e` needs a launch directory to resolve a relative program and to run it in.
pub(crate) fn exec_no_directory_message(program: &OsStr, error: &std::io::Error) -> String {
    format!(
        "litty: cannot run '{}': the launch directory is gone: {}\n",
        escape_controls(&program.to_string_lossy()),
        escape_controls(&error.to_string())
    )
}

/// `+list-themes` output: one name per line.
pub(crate) fn themes_text<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.map(|n| format!("{n}\n")).collect()
}

/// Old macOS LaunchServices passes `-psn_<n>_<n>` to an app it launches.
fn is_process_serial_number(arg: &str) -> bool {
    cfg!(target_os = "macos") && arg.starts_with("-psn_")
}

/// `-e` keeps its arguments as the raw `OsString`s the program must receive;
/// every other command is text, so a non-UTF-8 argument is converted lossily
/// (and then reported as unknown or ignored by the numeric parsers).
pub(crate) fn parse(args: &[OsString]) -> Command {
    if args.get(1).is_some_and(|first| first == "-e") {
        return match args.get(2..) {
            Some(rest) if !rest.is_empty() => Command::Exec(rest.to_vec()),
            _ => Command::ExecMissing,
        };
    }
    let text: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    parse_text(&text)
}

fn parse_text(args: &[String]) -> Command {
    let first = args.get(1).map(String::as_str).unwrap_or("");
    let is = |names: &[&str]| names.contains(&first);
    if is(&["--version", "-V", "+version"]) {
        Command::Version
    } else if is(&["--help", "-h", "+help"]) {
        Command::Help
    } else if is(&[crate::render::translator::ACTION]) {
        Command::TranslateShader { version: args.get(2).cloned().unwrap_or_default() }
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
        let (mib, find) = throughput_args(args, 2);
        Command::BenchPtyThroughput { mib: mib.unwrap_or(crate::bench_throughput::DEFAULT_MIB), find }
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
    } else if args.len() < 2
        || is_process_serial_number(first)
        || is(&["+bench-all", "--bench-all", "+bench-ram", "--bench-ram", "+bench-scroll-fps", "--bench-scroll-fps"])
    {
        let bench_all = is(&["+bench-all", "--bench-all"]);
        Command::Run {
            bench_ram: bench_all || is(&["+bench-ram", "--bench-ram"]),
            bench_all,
            scroll_fps: is(&["+bench-scroll-fps", "--bench-scroll-fps"]),
        }
    } else {
        Command::Unknown(first.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn argv(a: &[&str]) -> Vec<OsString> {
        std::iter::once("litty").chain(a.iter().copied()).map(OsString::from).collect()
    }

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    #[test]
    fn a_non_utf8_argument_is_an_unknown_option() {
        let Command::Unknown(arg) = parse(&[os("litty"), OsString::from_vec(b"\xffx".to_vec())]) else {
            panic!("a non-UTF-8 first argument is no command");
        };
        assert!(unknown_message(&arg).contains("\u{fffd}x"), "{arg:?}");
    }

    #[test]
    fn the_shader_translator_action_carries_the_callers_version() {
        assert_eq!(parse(&argv(&["+translate-shader", "1.2.3"])), Command::TranslateShader { version: "1.2.3".into() });
        assert!(!HELP.contains("translate-shader"), "internal");
    }

    #[test]
    fn dash_e_keeps_non_utf8_arguments_verbatim() {
        let raw = OsString::from_vec(b"\xff.txt".to_vec());
        assert_eq!(parse(&[os("litty"), os("-e"), os("prog"), raw.clone()]), Command::Exec(vec![os("prog"), raw]));
    }

    #[test]
    fn dash_e_takes_every_following_argument_verbatim() {
        assert_eq!(parse(&argv(&["-e", "htop"])), Command::Exec(vec!["htop".into()]));
        assert_eq!(
            parse(&argv(&["-e", "vim", "-e", "--help", "a b"])),
            Command::Exec(vec!["vim".into(), "-e".into(), "--help".into(), "a b".into()])
        );
        assert_eq!(parse(&argv(&["-e", ""])), Command::Exec(vec!["".into()]));
    }

    #[test]
    fn dash_e_without_a_command_is_an_error() {
        assert_eq!(parse(&argv(&["-e"])), Command::ExecMissing);
        assert_eq!(EXEC_MISSING_MESSAGE, "litty: -e needs a command, e.g. litty -e htop\nRun 'litty --help' for the commands.\n");
    }

    #[test]
    fn dash_e_counts_only_as_the_first_argument() {
        assert_eq!(parse(&argv(&["foo", "-e", "htop"])), Command::Unknown("foo".into()));
        assert_eq!(parse(&argv(&["+reuse", "-e", "htop"])), Command::Reuse);
    }

    #[test]
    fn a_program_that_cannot_run_is_named_without_control_characters() {
        assert_eq!(
            exec_not_found_message(OsStr::new("a\x1b]0;x\x07b")),
            "litty: cannot run 'a\\u{1b}]0;x\\u{7}b': not found, or not an executable file\n"
        );
    }

    #[test]
    fn a_missing_launch_directory_is_named() {
        let error = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            exec_no_directory_message(OsStr::new("prog"), &error),
            format!("litty: cannot run 'prog': the launch directory is gone: {error}\n")
        );
        assert!(exec_no_directory_message(OsStr::new("a\x1bb"), &error).contains("'a\\u{1b}b'"));
    }

    #[test]
    fn a_program_name_escapes_a_bare_escape() {
        assert!(exec_not_found_message(OsStr::new("a\x1bb")).contains("a\\u{1b}b"));
    }

    #[test]
    fn help_documents_dash_e() {
        assert!(HELP.contains("       litty -e PROGRAM [ARGS...]\n"));
        assert!(HELP.contains("  -e PROGRAM [ARGS...]      Run PROGRAM in the first pane instead of the shell\n"));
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
        assert_eq!(parse(&argv(&["--toggle-quick-terminal"])), Command::Unknown("--toggle-quick-terminal".into()));
    }

    #[test]
    fn unknown_arguments_are_reported_instead_of_opening_a_terminal() {
        for a in ["--definitely-unknown", "+nope", "-x", "foo"] {
            assert_eq!(parse(&argv(&[a])), Command::Unknown(a.into()), "{a}");
        }
        assert_eq!(unknown_message("--x"), "litty: unknown option '--x'\nRun 'litty --help' for the commands.\n");
        assert_eq!(parse(&argv(&[""])), Command::Unknown(String::new()));
    }

    #[test]
    fn an_unknown_argument_is_echoed_without_control_characters() {
        let msg = unknown_message("a\x1b]0;pwned\x07b\nc");
        assert!(!msg.trim_end().chars().any(|c| c.is_control() && c != '\n'), "{msg:?}");
        assert!(msg.starts_with("litty: unknown option 'a\\u{1b}]0;pwned\\u{7}b\\nc'\n"), "{msg:?}");
        assert!(unknown_message("ê-日").contains("'ê-日'"));
    }

    #[test]
    fn a_macos_process_serial_number_is_ignored_only_on_macos() {
        let psn = parse(&argv(&["-psn_0_12345"]));
        if cfg!(target_os = "macos") {
            assert_eq!(psn, Command::Run { bench_ram: false, bench_all: false, scroll_fps: false });
        } else {
            assert_eq!(psn, Command::Unknown("-psn_0_12345".into()));
        }
    }

    #[test]
    fn theme_list_is_one_name_per_line() {
        assert_eq!(themes_text(["a", "b c"].into_iter()), "a\nb c\n");
        assert_eq!(themes_text(std::iter::empty()), "");
    }

    #[test]
    fn bench_pty_throughput_reads_size_and_find_in_any_order() {
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "err", "8"])), Command::BenchPtyThroughput { mib: 8, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "--find", "err"])), Command::BenchPtyThroughput { mib: 64, find: Some("err".into()) });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "--find"])), Command::BenchPtyThroughput { mib: 64, find: None });
        assert_eq!(parse(&argv(&["+bench-pty-throughput", "--find", "8", "16"])), Command::BenchPtyThroughput { mib: 16, find: Some("8".into()) });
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

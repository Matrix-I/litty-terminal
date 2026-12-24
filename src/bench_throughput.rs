//! `+bench-pty-throughput`: bytes per second through the whole app.
//!
//! For each stream kind the parent starts the app as
//! `+bench-pty-throughput-gui <kind> <MiB> <report>`. That app's first pane runs
//! `+bench-cat-child`, which generates the stream in memory (untimed) and then
//! writes it to its terminal as fast as the kernel accepts it, like `cat`. The
//! app reads, parses and draws it normally, so a slow reader or a long grid
//! lock shows up as back-pressure on the child's writes. The child times the
//! write and leaves `<bytes> <nanoseconds>` in the report file; the parent then
//! closes the app. The timer stops when the kernel accepts the last byte, so
//! the last PTY buffer's worth (a few KB) is parsed and drawn after it: use
//! streams of many MiB, where that tail is negligible.
//!
//! An optional query (`--find`) is passed as the GUI child's 5th argument and
//! kept in the find box, so the in-app rate includes live find.
//!
//! The parent also feeds the same bytes to a bare `Grid` (no PTY, no drawing)
//! so each kind reports the in-app rate next to the parser-only rate.
//!
//! Both rates count the bytes on the terminal's side of the PTY, which are the
//! ones the app reads and parses: the driver turns each `\n` the child writes
//! into `\r\n`, so they are a little more than what was written. (macOS also
//! repeats a few of those `\r` when its output queue fills, a few bytes per
//! MiB, which neither figure counts.)

use crate::cli::outln;
use std::fmt::Write as _;
use std::io::Write as _;
use std::os::fd::RawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::bench_dsr::write_all;
use crate::terminal::grid::Grid;

pub const CAT_CHILD_FLAG: &str = "+bench-cat-child";
pub const GUI_FLAG: &str = "+bench-pty-throughput-gui";
pub const DEFAULT_MIB: usize = 64;
/// Upper bound for the stream size; the parent and the child each hold a copy.
pub const MAX_MIB: usize = 4096;
pub const KINDS: [&str; 6] = ["ascii", "sgr", "code", "unicode", "osc8", "region"];
const RUN_DEADLINE: Duration = Duration::from_secs(180);
const GRID_RUNS: usize = 3;
/// How often the parent looks for the child's report.
const REPORT_POLL: Duration = Duration::from_millis(20);

/// Lines of one stream kind, repeated until the stream holds at least `bytes`.
/// This is what a program writes: lines end in `\n`, which the terminal
/// driver's output processing turns into `\r\n` (see `received`).
pub fn generate(kind: &str, bytes: usize) -> Option<Vec<u8>> {
    let mut s = String::with_capacity(bytes + 256);
    if kind == "region" {
        // A scroll region (as vim, less and tmux use): every newline scrolls rows 2..=20.
        s.push_str("\x1b[2;20r\x1b[20;1H");
    }
    let mut i = 0usize;
    while s.len() < bytes {
        match kind {
            "ascii" => s.push_str("lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor\n"),
            "sgr" => {
                let _ = writeln!(
                    s,
                    "\x1b[2m2026-11-08T12:00:{:02}Z\x1b[0m \x1b[1;32mINFO\x1b[0m \x1b[36mhttp\x1b[0m req={i} path=/api/v1/items status=200",
                    i % 60
                );
            }
            "code" => s.push_str("fn main() { let x: Vec<u32> = (0..10).map(|i| i * 2).collect(); if x.len() >= 3 && x[0] != 1 { println!(\"{:?}\", x); } } // => -> !=\n"),
            "unicode" => s.push_str("Tiếng Việt có dấu ở đây — 日本語のテキスト 한국어 😀👍 mixed ascii text\n"),
            "osc8" => {
                let _ = writeln!(s, "\x1b]8;;https://perf.test/{}\x1b\\link {i}\x1b]8;;\x1b\\", i % 400);
            }
            "region" => {
                let _ = writeln!(s, "region scroll line {i} alpha beta gamma delta");
            }
            _ => return None,
        }
        i += 1;
    }
    if kind == "region" {
        s.push_str("\x1b[r");
    }
    Some(s.into_bytes())
}

/// Length of `written` once it has been through the PTY (see `received`).
fn received_len(written: &[u8]) -> usize {
    written.len() + written.iter().filter(|&&b| b == b'\n').count()
}

/// The bytes that come out of the PTY when a program writes `written`.
fn received(written: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(received_len(written));
    for &b in written {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

/// What the parser-only run is fed for one stream kind.
fn parser_input(kind: &str, bytes: usize) -> Option<Vec<u8>> {
    generate(kind, bytes).map(|written| received(&written))
}

/// The report the child leaves: bytes the app received and nanoseconds the
/// write took.
pub fn parse_report(text: &str) -> Result<(u64, u64), String> {
    let mut parts = text.split_whitespace().map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(bytes)), Some(Ok(ns)), None) if ns > 0 => Ok((bytes, ns)),
        _ => Err(format!("malformed child report {text:?}")),
    }
}

pub fn mb_per_s(bytes: u64, ns: u64) -> f64 {
    if ns == 0 {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / (ns as f64 / 1e9)
}

/// Write the report through a temporary file and `rename`, so the parent never
/// reads a half-written one. `create_new` + `O_NOFOLLOW`: never write through a
/// pre-planted file or symlink.
fn write_report(out: &Path, bytes: u64, ns: u64) -> std::io::Result<()> {
    let tmp = out.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    writeln!(f, "{bytes} {ns}")?;
    drop(f);
    std::fs::rename(&tmp, out)
}

/// Child side, run on the pane's PTY. Returns the process exit code.
pub fn run_cat_child(kind: &str, mib: usize, out: &Path) -> i32 {
    let Some(data) = generate(kind, mib * 1024 * 1024) else { return 2 };
    write_timed(1, &data, out)
}

/// Write `data` to `fd` and report how long that took.
fn write_timed(fd: RawFd, data: &[u8], out: &Path) -> i32 {
    // Counted before the clock starts.
    let bytes = received_len(data) as u64;
    let start = Instant::now();
    if !write_all(fd, data) {
        return 5;
    }
    let ns = start.elapsed().as_nanos().max(1) as u64;
    if write_report(out, bytes, ns).is_err() { 6 } else { 0 }
}

/// Parser-only rate for the same bytes: best of a few runs on a 160×50 grid.
/// On purpose without the reader's lock and chunking (`pty::feed_read`): it is
/// the figure the in-app rate is compared against.
fn grid_only_mb_per_s(data: &[u8]) -> f64 {
    let mut best = u64::MAX;
    for _ in 0..GRID_RUNS {
        let mut grid = Grid::new(160, 50);
        let mut parser = vte::Parser::new();
        let start = Instant::now();
        let mut off = 0;
        while off < data.len() {
            off += grid.feed_bytes(&mut parser, &data[off..]);
        }
        std::hint::black_box(&grid);
        best = best.min(start.elapsed().as_nanos().max(1) as u64);
    }
    mb_per_s(data.len() as u64, best)
}

/// A fresh directory only this user can enter, for one run's report. Creating
/// it fails if the name exists, so nobody can plant a report in advance.
fn private_dir(kind: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!(
        "litty-bench-throughput-{}-{kind}-{}",
        std::process::id(),
        crate::bench_startup::mono_ns()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Run the app on one stream kind and wait (bounded) for the child's report.
fn run_kind(exe: &str, kind: &str, mib: usize, find: Option<&str>) -> Result<(u64, u64), String> {
    let dir = private_dir(kind)?;
    let result = run_kind_in(exe, kind, mib, find, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn run_kind_in(exe: &str, kind: &str, mib: usize, find: Option<&str>, dir: &Path) -> Result<(u64, u64), String> {
    let out = dir.join("report.txt");
    let out_str = out.to_str().ok_or("report path is not UTF-8")?.to_string();
    let mut app = Command::new(exe)
        .args([GUI_FLAG, kind, &mib.to_string(), &out_str])
        .args(find)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot start {exe}: {e}"))?;
    let deadline = Instant::now() + RUN_DEADLINE;
    let read_report = || std::fs::read_to_string(&out).ok().map(|text| parse_report(&text));
    let result = loop {
        if let Some(report) = read_report() {
            break report;
        }
        match app.try_wait() {
            // The child reports before it exits, and the app may exit with it
            // (Linux closes the app with its last window): look once more.
            Ok(Some(status)) => {
                break read_report().unwrap_or_else(|| Err(format!("the app exited with {status} before the child reported")));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(REPORT_POLL),
            Ok(None) => break Err(format!("no report within {}s", RUN_DEADLINE.as_secs())),
            Err(e) => break Err(format!("waiting for the app failed: {e}")),
        }
    };
    // Close the app on every path; its pane child has already exited or is hung up.
    let _ = app.kill();
    let _ = app.wait();
    result
}

/// One JSON report line for a stream kind.
fn report_line(kind: &str, bytes: u64, ns: u64, grid_only: f64, find: Option<&str>) -> String {
    let in_app = mb_per_s(bytes, ns);
    let find = find.map_or(crate::json::Json::Null, |q| crate::json::Json::Str(q.to_owned())).encode();
    format!(
        "{{\"benchmark\":\"pty_throughput\",\"kind\":\"{kind}\",\"find\":{find},\"mib\":{:.1},\"seconds\":{:.3},\"in_app_mb_s\":{in_app:.1},\"grid_only_mb_s\":{grid_only:.1},\"in_app_share_of_grid\":{:.3}}}",
        bytes as f64 / (1024.0 * 1024.0),
        ns as f64 / 1e9,
        if grid_only > 0.0 { in_app / grid_only } else { 0.0 },
    )
}

/// The query the find box ends up with for `--find`: its first line without
/// control characters, as typed into the box. `None` when that is empty; an
/// invalid regex is refused, since the box would then find nothing.
fn effective_find(find: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = find else { return Ok(None) };
    let mut bar = crate::terminal::search::SearchBar::new();
    bar.append_str(raw);
    if bar.query.is_empty() {
        return Ok(None);
    }
    if bar.compile().is_none() {
        return Err(format!("invalid --find regex: {}", bar.query));
    }
    Ok(Some(bar.query))
}

/// Parent side: one JSON line per stream kind; `Err` on the first failure.
pub fn run(mib: usize, find: Option<&str>) -> Result<(), String> {
    let find = effective_find(find)?;
    let find = find.as_deref();
    let exe = crate::bench_input::current_exe()?;
    for kind in KINDS {
        let (bytes, ns) = run_kind(&exe, kind, mib, find).map_err(|e| format!("{kind}: {e}"))?;
        let data = parser_input(kind, mib * 1024 * 1024).ok_or("unknown stream kind")?;
        outln!("{}", report_line(kind, bytes, ns, grid_only_mb_per_s(&data), find));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::pty::Pty;

    #[test]
    fn find_query_is_what_the_find_box_keeps() {
        assert_eq!(effective_find(None), Ok(None));
        assert_eq!(effective_find(Some("err")), Ok(Some("err".into())));
        assert_eq!(effective_find(Some("a\nb")), Ok(Some("a".into())));
        assert_eq!(effective_find(Some("e\x07rr")), Ok(Some("err".into())));
        assert_eq!(effective_find(Some("\nx")), Ok(None));
    }

    #[test]
    fn an_invalid_find_regex_is_refused_before_running() {
        let err = effective_find(Some("(")).unwrap_err();
        assert!(err.contains("invalid --find regex") && err.contains('('), "{err}");
    }

    #[test]
    fn report_line_names_the_find_query_or_null() {
        let with = report_line("ascii", 1024 * 1024, 1_000_000_000, 2.0, Some("err\"or"));
        let json = crate::json::Json::parse(&with).expect("valid JSON");
        assert_eq!(json.get("find").and_then(|v| v.as_str()), Some("err\"or"));
        assert_eq!(json.get("kind").and_then(|v| v.as_str()), Some("ascii"));
        assert!(with.contains("\"seconds\":1.000"));
        let without = report_line("ascii", 1024 * 1024, 1_000_000_000, 2.0, None);
        assert!(without.contains("\"kind\":\"ascii\",\"find\":null,"));
        assert!(crate::json::Json::parse(&without).is_ok());
    }

    #[test]
    fn every_kind_reaches_the_requested_size() {
        for kind in KINDS {
            let data = generate(kind, 10_000).unwrap();
            assert!(data.len() >= 10_000, "{kind}: {}", data.len());
            assert!(data.len() < 10_000 + 512, "{kind} overshoots: {}", data.len());
            assert!(std::str::from_utf8(&data).is_ok(), "{kind} must be valid UTF-8");
        }
        assert!(generate("nope", 10).is_none());
    }

    #[test]
    fn streams_carry_their_kind_specific_sequences() {
        let text = |k| String::from_utf8(generate(k, 4096).unwrap()).unwrap();
        assert!(text("ascii").is_ascii() && !text("ascii").contains('\x1b'));
        assert!(text("sgr").contains("\x1b[1;32m"));
        assert!(text("unicode").contains("日本語"));
        assert!(text("osc8").contains("\x1b]8;;https://perf.test/"));
        let region = text("region");
        assert!(region.starts_with("\x1b[2;20r") && region.ends_with("\x1b[r"));
    }

    #[test]
    fn streams_are_written_with_bare_newlines() {
        for kind in KINDS {
            let data = generate(kind, 4096).unwrap();
            assert!(data.contains(&b'\n') && !data.contains(&b'\r'), "{kind}");
        }
    }

    /// The streams go through a PTY as a program's output does, so the parser-only
    /// run must be fed what comes out of it, not what was written. The streams
    /// are short enough never to fill the output queue, where macOS may repeat a
    /// `\r`.
    #[test]
    fn the_parser_only_run_is_fed_what_comes_out_of_the_pty() {
        let dir = private_dir("pty-test").unwrap();
        let file = dir.join("stream");
        for kind in KINDS {
            std::fs::write(&file, generate(kind, 1024).unwrap()).unwrap();
            let pty = Pty::spawn_program("/bin/cat", &["cat", file.to_str().unwrap()], &[], (80, 24), (8, 16)).unwrap();
            let got = pty.read_to_end_for_test();
            let fed = parser_input(kind, 1024).unwrap();
            let differs = got.iter().zip(&fed).position(|(a, b)| a != b);
            assert!(got == fed, "{kind}: PTY gave {} bytes, parser is fed {}, first difference at {differs:?}", got.len(), fed.len());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn report_parses_bytes_and_nanoseconds() {
        assert_eq!(parse_report("1048576 500000000\n"), Ok((1_048_576, 500_000_000)));
        assert!(parse_report("").is_err());
        assert!(parse_report("12").is_err());
        assert!(parse_report("12 0").is_err());
        assert!(parse_report("12 34 56").is_err());
        assert!((mb_per_s(1_048_576, 500_000_000) - 2.0).abs() < 1e-9);
        assert_eq!(mb_per_s(10, 0), 0.0);
    }

    #[test]
    fn the_child_reports_the_bytes_the_app_receives() {
        use std::os::fd::AsRawFd as _;
        let dir = private_dir("count-test").unwrap();
        let (sink, out) = (std::fs::File::create(dir.join("sink")).unwrap(), dir.join("r.txt"));
        assert_eq!(write_timed(sink.as_raw_fd(), b"a\nbc\n", &out), 0);
        let (bytes, _) = parse_report(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(bytes, 7);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn report_file_is_written_whole_and_never_through_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("litty-tput-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let out = dir.join("r.txt");
        write_report(&out, 7, 9).unwrap();
        assert_eq!(parse_report(&std::fs::read_to_string(&out).unwrap()), Ok((7, 9)));
        std::fs::write(out.with_extension("tmp"), "planted").unwrap();
        assert!(write_report(&out, 1, 2).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn grid_only_rate_is_positive() {
        assert!(grid_only_mb_per_s(&generate("ascii", 64 * 1024).unwrap()) > 0.0);
    }
}

//! Performance, Memory & Stress Benchmark Suite for Litty Terminal.
//! Pre-release gatekeeper to verify memory limits, interactive latencies,
//! large-scale log rendering throughput, and critical features before release.

use crate::cli::outln;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crate::platform::gui::EventProxy;

use crate::bench_dsr as bd;
use crate::event::AppEvent;
use crate::terminal::grid::Grid;
use crate::terminal::history;
use crate::terminal::pty;

use parking_lot::Mutex;

/// The app's side of a terminal without a PTY or a window. Benchmarks feed
/// output through this, never `vte` or `Grid` directly, so that their timings
/// and limits cover what the reader thread runs.
struct BenchTerm {
    grid: Mutex<Grid>,
    parser: vte::Parser,
    reply: Vec<u8>,
}

impl BenchTerm {
    fn new(cols: usize, rows: usize) -> Self {
        Self { grid: Mutex::new(Grid::new(cols, rows)), parser: vte::Parser::new(), reply: Vec::with_capacity(256) }
    }

    /// Hand `output` over in reads of the reader's size.
    fn feed(&mut self, output: &[u8]) {
        for read in output.chunks(pty::READ_BUF_SIZE) {
            pty::feed_read(&self.grid, &mut self.parser, read, &mut self.reply);
            self.reply.clear();
        }
    }
}

/// Times to take in streams of terminal output, in milliseconds.
struct Ingestion {
    text_4kb_ms: f64,
    text_64kb_ms: f64,
    text_1mb_ms: f64,
    text_1mb_mb_per_sec: f64,
    apc_ms: f64,
    sixel_ms: f64,
    extras_ms: f64,
}

fn measure_ingestion() -> Ingestion {
    let data_4kb = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. \r\n".repeat(70); // ~4KB
    let data_64kb = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. \r\n".repeat(1100); // ~64KB
    let data_1mb = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n".repeat(16384); // ~1MB

    // 256 KB Kitty APC and Sixel DCS graphics streams
    let mut apc_stream = Vec::with_capacity(256 * 1024 + 32);
    apc_stream.extend_from_slice(b"\x1b_Gf=32,s=100,v=100,m=1;");
    apc_stream.resize(256 * 1024, b'A');
    apc_stream.extend_from_slice(b"\x1b\\");
    let mut sixel_stream = Vec::with_capacity(256 * 1024 + 32);
    sixel_stream.extend_from_slice(b"\x1bPq\"1;1;100;100#0;2;0;0;0");
    sixel_stream.resize(256 * 1024, b'~');
    sixel_stream.extend_from_slice(b"\x1b\\");

    let mut term = BenchTerm::new(160, 50);
    let mut timed = |data: &[u8]| {
        let start = Instant::now();
        term.feed(data);
        start.elapsed().as_secs_f64() * 1000.0
    };
    let text_4kb_ms = timed(data_4kb.as_bytes());
    let text_64kb_ms = timed(data_64kb.as_bytes());
    let text_1mb_ms = timed(data_1mb.as_bytes());
    let apc_ms = timed(&apc_stream);
    let sixel_ms = timed(&sixel_stream);

    // Saturated Extras / Hyperlinks (500 distinct URLs)
    let t_extras = Instant::now();
    for i in 0..500 {
        let msg = format!("\x1b]8;;https://perf.test/{i}\x1b\\link_{i}\x1b]8;;\x1b\\\r\n");
        term.feed(msg.as_bytes());
    }
    let extras_ms = t_extras.elapsed().as_secs_f64() * 1000.0;

    Ingestion {
        text_4kb_ms,
        text_64kb_ms,
        text_1mb_ms,
        text_1mb_mb_per_sec: (data_1mb.len() as f64 / (1024.0 * 1024.0)) / (text_1mb_ms / 1000.0),
        apc_ms,
        sixel_ms,
        extras_ms,
    }
}

/// Timings of a log stream taken in read by read.
struct StreamTiming {
    elapsed: Duration,
    reads: usize,
    /// Reads that took longer than a 60 fps frame.
    stall_count: usize,
    worst_stall: Duration,
    /// One short line fed after the stream.
    probe: Duration,
}

fn measure_stream(term: &mut BenchTerm, log: &[u8]) -> StreamTiming {
    let mut reads = 0usize;
    let mut stall_count = 0usize;
    let mut worst_stall = Duration::ZERO;

    let t_total_start = Instant::now();
    for read in log.chunks(pty::READ_BUF_SIZE) {
        let t_read = Instant::now();
        term.feed(read);
        let read_dur = t_read.elapsed();
        if read_dur > Duration::from_millis(16) {
            stall_count += 1;
        }
        worst_stall = worst_stall.max(read_dur);
        reads += 1;
    }
    let elapsed = t_total_start.elapsed();

    let t_probe = Instant::now();
    term.feed(STRESS_PROBE);
    StreamTiming { elapsed, reads, stall_count, worst_stall, probe: t_probe.elapsed() }
}

/// Shells the spawn check starts.
const SPAWN_PASSES: usize = 3;

/// The mean time to start a shell, in milliseconds. One that does not start
/// is an error: it has no time, and must not make the mean look good.
fn measure_spawns(passes: usize, mut spawn: impl FnMut() -> std::io::Result<pty::Pty>) -> std::io::Result<f64> {
    let mut total = Duration::ZERO;
    for _ in 0..passes {
        let start = Instant::now();
        let pty = spawn()?;
        total += start.elapsed();
        if let Err(error) = pty.write(b"exit\r") {
            eprintln!("litty: benchmark PTY input failed: {error}");
        }
    }
    Ok(total.as_secs_f64() * 1000.0 / passes as f64)
}

fn spawn_ok(mean_ms: &std::io::Result<f64>) -> bool {
    mean_ms.as_ref().is_ok_and(|&ms| ms <= 6.0)
}

/// Whether BiDi layout still does what its time is measured for. A row without
/// right-to-left characters is rejected before its characters are copied, one
/// with an emoji is laid out and left as it is, and Hebrew is reversed.
fn bidi_ok() -> bool {
    let mut term = BenchTerm::new(8, 3);
    term.feed("he\u{0301}llo\r\nab \u{2764}\u{fe0f}\r\nab \u{05d0}\u{05d1}\u{05d2}".as_bytes());
    let grid = term.grid.into_inner();
    // Not a character of the rows, so it shows whether they were copied.
    const UNTOUCHED: [char; 1] = ['?'];
    let mut results = (0..3).map(|row| {
        let (mut chars, mut levels, mut order) = (UNTOUCHED.to_vec(), Vec::new(), Vec::new());
        let reordered = grid.bidi_order(row, &mut chars, &mut levels, &mut order);
        (chars != UNTOUCHED, reordered.then_some(order))
    });
    let hebrew = vec![0, 1, 2, 5, 4, 3, 6, 7];
    results.next() == Some((false, None)) && results.next() == Some((true, None)) && results.next() == Some((true, Some(hebrew)))
}

const STRESS_PROBE: &[u8] = b"\x1b[2K\rProbe Responsiveness OK\r\n";

/// The scrollback the find benchmark searches: 5,000 log lines.
fn search_scrollback() -> Grid {
    let mut term = BenchTerm::new(160, 50);
    for i in 0..5000 {
        let line = format!("Log line {:05} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL\r\n", i, i % 100);
        term.feed(line.as_bytes());
    }
    term.grid.into_inner()
}

/// Repetitions of a micro-measurement; the fastest pass is reported so that
/// tight budgets are not tripped by one-off scheduler noise.
const BEST_OF_PASSES: usize = 10;

/// The commands the history search looks through.
fn fzf_commands() -> Vec<String> {
    (0..10_000)
        .map(|i| match i % 8 {
            0 => format!("git commit -m 'feat: optimize latency step {}'", i),
            1 => format!("cargo test --release --target x86_64-unknown-linux-gnu --job {}", i),
            2 => format!("docker compose -f docker-compose.prod.yml up -d --build service_{}", i),
            3 => format!("kubectl get pods -n production -l app=litty --watch --field-selector={}", i),
            4 => format!("nvim src/renderer.rs +{}", i),
            5 => format!("ssh user@server-{}.internal.corp -p 2222", i),
            6 => format!("tail -f /var/log/system_{}.log | grep -E 'ERROR|WARN'", i),
            _ => format!("cd ~/Desktop/personal/litty-terminal/src_{}", i),
        })
        .collect()
}

/// Queries, each with the number of `fzf_commands` it matches. Every kind of
/// command is an eighth of them; `prod` is in two kinds, as is `litty`.
const FZF_QUERIES: [(&str, usize); 6] =
    [("git commit", 1250), ("'renderer", 1250), ("^cargo", 1250), ("docker", 1250), ("!prod", 7500), ("litty", 2500)];

struct FzfTiming {
    /// The fastest pass over all queries.
    best_ms: f64,
    /// Matches of each query.
    matches: [usize; FZF_QUERIES.len()],
}

impl FzfTiming {
    fn accuracy_pct(&self) -> f64 {
        let right = self.matches.iter().zip(FZF_QUERIES).filter(|(found, (_, expected))| *found == expected).count();
        100.0 * right as f64 / FZF_QUERIES.len() as f64
    }

    fn correct(&self) -> bool {
        self.matches == FZF_QUERIES.map(|(_, expected)| expected)
    }
}

fn measure_fzf(commands: &[String]) -> FzfTiming {
    let mut timing = FzfTiming { best_ms: f64::MAX, matches: [0; FZF_QUERIES.len()] };
    for _ in 0..BEST_OF_PASSES {
        let start = Instant::now();
        for ((query, _), matches) in FZF_QUERIES.iter().zip(&mut timing.matches) {
            let terms = history::parse_fzf_query(query);
            let prepared: Vec<history::PreparedTerm> = terms.iter().map(history::FzfTerm::prepare).collect();
            *matches = commands
                .iter()
                .enumerate()
                .filter(|(idx, command)| history::match_prepared_terms(&prepared, command, *idx).is_some())
                .count();
        }
        timing.best_ms = timing.best_ms.min(start.elapsed().as_secs_f64() * 1000.0);
    }
    timing
}

/// A pattern to find in `search_scrollback`, with the matches it has there.
struct FindShape {
    pattern: &'static str,
    case_insensitive: bool,
    regex: bool,
    matches: usize,
}

const fn find_shape(pattern: &'static str, case_insensitive: bool, regex: bool, matches: usize) -> FindShape {
    FindShape { pattern, case_insensitive, regex, matches }
}

/// The first one has the time limit. The others are one per engine path, so a
/// fast `ERR_\d{4}` cannot hide a slow one, or one that finds nothing.
const FIND_SHAPES: [FindShape; 8] = [
    find_shape(r"ERR_\d{4}", false, true, 5000),
    find_shape("error_code", true, false, 5000),
    find_shape(r"ERR_\d{2,4}", false, true, 5000),
    find_shape(r"\d{4}-\d{2}", false, true, 5000),
    find_shape(r"status=\w+", false, true, 5000),
    find_shape("ERR|WARN", false, true, 5000),
    // Eleven words a line.
    find_shape(r"\w+", false, true, 55_000),
    find_shape("[^z]*z", false, true, 0),
];

struct FindMeasured {
    best_ms: f64,
    matches: usize,
}

struct FindTiming {
    /// In the order of `FIND_SHAPES`.
    shapes: Vec<FindMeasured>,
}

impl FindTiming {
    fn main_ms(&self) -> f64 {
        self.shapes[0].best_ms
    }

    fn correct(&self) -> bool {
        self.shapes.iter().map(|measured| measured.matches).eq(FIND_SHAPES.iter().map(|shape| shape.matches))
    }
}

fn measure_find(text: &str) -> FindTiming {
    let shapes = FIND_SHAPES.iter().map(|shape| {
        let regex = crate::terminal::regex_lite::Regex::with_options(shape.pattern, shape.case_insensitive, shape.regex).expect("regex");
        let mut measured = FindMeasured { best_ms: f64::MAX, matches: 0 };
        for _ in 0..BEST_OF_PASSES {
            let start = Instant::now();
            measured.matches = regex.find_iter(text).count();
            measured.best_ms = measured.best_ms.min(start.elapsed().as_secs_f64() * 1000.0);
        }
        measured
    });
    FindTiming { shapes: shapes.collect() }
}

/// Whether a tree of split panes holds the right panes after 1,000 splits,
/// some of them followed by a removal.
fn split_tree_ok() -> bool {
    use crate::split::{SplitDirection, SplitNode};
    let mut layout = SplitNode::new_leaf(1);
    let mut expected = std::collections::BTreeSet::from([1]);
    let mut done = true;
    let mut next_pane = 2u64;
    for i in 0..1000 {
        let direction = if i % 2 == 0 { SplitDirection::Vertical } else { SplitDirection::Horizontal };
        let target = if i % 3 == 0 { 1 } else { next_pane - 1 };
        done &= layout.split_pane(target, next_pane, direction) && expected.insert(next_pane);
        next_pane += 1;
        if i % 5 == 0 && next_pane > 5 {
            done &= layout.remove_pane(next_pane - 3) && expected.remove(&(next_pane - 3));
        }
    }
    let mut panes = Vec::new();
    layout.all_pane_ids(&mut panes);
    panes.sort_unstable();
    done && panes.into_iter().eq(expected)
}

/// Passes of the BiDi measurement. One pass takes about 0.1 ms, so ten of them
/// fit in one slow moment of the CPU; this many run for tens of milliseconds.
const BIDI_PASSES: usize = 500;

// Limits of the figures that depend on how output is fed to the grid
// (docs/development/performance.md, "CLI benchmark limits").
//
// macOS: set on 2026-12-24 from 60 runs on an idle Apple M6 on the reader's
// path: the stress floor is about a third of the slowest run (6.25M lines/s),
// the read limits 4 to 6 times the slowest read (0.179 and 1.054 ms).
//
// Linux: unchanged, because nothing was measured there on the reader's path.
// They date from the parser-only benchmarks: an i5-8365U on the `performance`
// power profile gave 297k-351k lines/s, so the floor is 280,000 (ISSUE-015,
// decision D8).

/// Stress throughput floor.
#[cfg(target_os = "linux")]
const STRESS_MIN_LINES_PER_SEC: f64 = 280_000.0;
#[cfg(target_os = "linux")]
const STRESS_MIN_LABEL: &str = "280,000";
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LINES_PER_SEC: f64 = 2_000_000.0;
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LABEL: &str = "2,000,000";

/// Longest time to take in the 64 KB and 1 MB text streams.
#[cfg(target_os = "linux")]
const READ_64KB_MAX_MS: f64 = 3.0;
#[cfg(target_os = "linux")]
const READ_64KB_MAX_LABEL: &str = "3";
#[cfg(target_os = "linux")]
const READ_1MB_MAX_MS: f64 = 40.0;
#[cfg(target_os = "linux")]
const READ_1MB_MAX_LABEL: &str = "40";
#[cfg(not(target_os = "linux"))]
const READ_64KB_MAX_MS: f64 = 1.0;
#[cfg(not(target_os = "linux"))]
const READ_64KB_MAX_LABEL: &str = "1";
#[cfg(not(target_os = "linux"))]
const READ_1MB_MAX_MS: f64 = 5.0;
#[cfg(not(target_os = "linux"))]
const READ_1MB_MAX_LABEL: &str = "5";

fn stress_throughput_ok(lines_per_sec: f64) -> bool {
    lines_per_sec >= STRESS_MIN_LINES_PER_SEC
}

fn read_64kb_ok(ms: f64) -> bool {
    ms <= READ_64KB_MAX_MS
}

fn read_1mb_ok(ms: f64) -> bool {
    ms <= READ_1MB_MAX_MS
}

/// How to get the `performance` setting on this platform.
#[cfg(target_os = "macos")]
const CPU_POWER_ADVICE: &str = ": turn off Low Power Mode in System Settings > Battery";
#[cfg(not(target_os = "macos"))]
const CPU_POWER_ADVICE: &str = ", for example `powerprofilesctl set performance`";

/// The line the CLI benchmarks print before their first section: the CPU
/// power setting they ran under, with a warning and what to do when it is not
/// `performance`, which their limits assume (ISSUE-015, decision D8). The
/// warning does not change the verdict.
fn cpu_power_note(setting: Option<&str>) -> Option<String> {
    let setting = setting?;
    Some(if setting == "performance" {
        format!("CPU power setting: {setting}")
    } else {
        format!("CPU power setting: {setting} (WARNING: the limits assume 'performance'{CPU_POWER_ADVICE})")
    })
}

pub fn print_cpu_power_note() {
    if let Some(note) = cpu_power_note(crate::platform::cpu_power_setting().as_deref()) {
        outln!("{note}");
    }
}

/// `"cpu_power":<setting>` for the benchmarks that print one JSON line and
/// whose results move with the CPU power setting (backlog item 434); `null`
/// when the setting cannot be read.
pub fn cpu_power_field(setting: Option<&str>) -> String {
    let value = setting.map_or(crate::json::Json::Null, |s| crate::json::Json::Str(s.to_owned()));
    format!("\"cpu_power\":{}", value.encode())
}

pub fn cpu_power_json() -> String {
    cpu_power_field(crate::platform::cpu_power_setting().as_deref())
}

#[derive(Debug, Clone)]
pub enum BenchCommand {
    OpenTabInLastWindow,
    OpenWindow,
    CloseLastWindow,
    CloseExtraTabs,
    /// Bring the window to the front.
    ShowWindow,
    /// Answer whether one window with one tab is open and not covered.
    ReportWindowShown(Sender<bool>),
    CloseAllWindows,
    Exit,
}

#[derive(Debug, Clone, Default)]
pub struct RamMetrics {
    pub window_1_tab_1_rss_mb: f64,
    pub window_1_tab_1_footprint_mb: f64,
    pub window_1_tab_3_rss_mb: f64,
    pub window_1_tab_3_footprint_mb: f64,
    pub window_2_tab_6_rss_mb: f64,
    pub window_2_tab_6_footprint_mb: f64,
    pub after_cleanup_rss_mb: f64,
    pub after_cleanup_footprint_mb: f64,
    pub leak_delta_footprint_mb: f64,
    /// CPU time with one idle window. `None` when it could not be read, or the
    /// window was covered and so not measured.
    pub open_cpu_s: Option<f64>,
    pub closed_rss_mb: f64,
    pub closed_footprint_mb: f64,
    /// `None` when the CPU time could not be read.
    pub closed_cpu_s: Option<f64>,
    pub passed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LatencyMetrics {
    /// Same-process pipe write/read baseline; involves no PTY.
    pub ipc_pipe_min_ms: f64,
    pub ipc_pipe_avg_ms: f64,
    pub ipc_pipe_max_ms: f64,
    pub ipc_pipe_p95_ms: f64,
    pub ipc_pipe_p99_ms: f64,
    /// DSR (`ESC[5n` -> `ESC[0n`) roundtrip on a real PTY, see `bench_dsr`.
    pub dsr_mean_ms: f64,
    pub dsr_median_ms: f64,
    pub dsr_p95_ms: f64,
    pub dsr_p99_ms: f64,
    pub file_read_4kb_ms: f64,
    pub file_read_64kb_ms: f64,
    pub file_read_1mb_ms: f64,
    pub file_read_1mb_throughput_mb_s: f64,
    pub pty_spawn_avg_ms: f64,
    pub bidi_cluster_layout_ms: f64,
    pub passed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RenderStressMetrics {
    pub lines_tested: usize,
    pub total_bytes: usize,
    pub elapsed_ms: f64,
    pub throughput_lines_per_sec: f64,
    pub throughput_mb_per_sec: f64,
    pub frame_stall_count: usize,
    pub worst_stall_ms: f64,
    pub avg_chunk_ms: f64,
    pub post_stress_probe_ms: f64,
    pub scrollback_lines: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FeatureMetrics {
    pub fzf_10k_avg_query_ms: f64,
    pub fzf_accuracy_pct: f64,
    pub regex_search_5k_lines_ms: f64,
    pub split_panes_1000_ops_passed: bool,
    pub paste_security_passed: bool,
    pub passed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FullReport {
    pub ram: RamMetrics,
    pub latency: LatencyMetrics,
    pub stress: RenderStressMetrics,
    pub features: FeatureMetrics,
    pub all_passed: bool,
}

/// Measure process memory (RSS and macOS Physical Footprint) in megabytes.
pub fn get_process_memory() -> (f64, f64) {
    let pid = std::process::id();

    // 1. RSS via `ps`
    let rss_mb = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()
        .and_then(|out| {
            let s = String::from_utf8_lossy(&out.stdout);
            s.trim().parse::<f64>().ok().map(|kb| kb / 1024.0)
        })
        .unwrap_or(0.0);

    // 2. Physical Footprint via `footprint` (macOS native accounting)
    #[cfg(target_os = "macos")]
    let fp_mb = std::process::Command::new("footprint")
        .arg(pid.to_string())
        .output()
        .ok()
        .and_then(|out| {
            let s = String::from_utf8_lossy(&out.stdout);
            for line in s.lines() {
                if let Some(pos) = line.find("Footprint:") {
                    let rest = line[pos + 10..].trim();
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    if parts.len() >= 2 {
                        let val = parts[0].parse::<f64>().unwrap_or(0.0);
                        let unit = parts[1];
                        return match unit {
                            "MB" => Some(val),
                            "KB" => Some(val / 1024.0),
                            "GB" => Some(val * 1024.0),
                            _ => None,
                        };
                    }
                }
            }
            None
        })
        .unwrap_or(rss_mb);

    #[cfg(not(target_os = "macos"))]
    let fp_mb = rss_mb;

    (rss_mb, fp_mb)
}

/// Before the open-window sample: the window comes to the front and draws, and
/// the closed window and tabs are freed.
const OPEN_SETTLE: Duration = Duration::from_secs(3);
/// The CPU time with one idle window is counted in [`OPEN_SLICES`] slices of
/// this length, and the quietest one is judged: the pointer and keys of whoever
/// is at the machine reach the focused window in bursts, while a wake-up loop
/// with a period of up to one slice is in every slice. A slower timer passes,
/// and so does one that stays under [`OPEN_CPU_BUDGET`] per slice. When
/// activation is refused the window floats without focus, so timers that run
/// only with focus (cursor blink, shader animation unless set to always) may go
/// unmeasured.
const OPEN_SLICE: Duration = Duration::from_secs(2);
const OPEN_SLICES: usize = 5;
/// "0% idle CPU" over one [`OPEN_SLICE`]: 0.1% of a core.
const OPEN_CPU_BUDGET: Duration = Duration::from_millis(2);
/// "< 50 MB footprint with the app idle and all windows closed" (CLAUDE.md).
const CLOSED_FOOTPRINT_BUDGET_MB: f64 = 50.0;
/// Before the closed-window sample: the shells are hung up and AppKit and
/// Metal let go of the windows' surfaces after the close returns.
const CLOSED_SETTLE: Duration = Duration::from_secs(5);
/// How long the CPU time of the closed, idle app is counted.
const CLOSED_QUIET: Duration = Duration::from_secs(30);
/// "0% idle CPU" over [`CLOSED_QUIET`]: 0.1% of a core. An idle app used at
/// most 10 ms by hand, so this is three times that; a 60 Hz wake-up loop
/// exceeds it, and so fails, from about 17 us of work per wake-up. A slow,
/// cheap timer stays under it.
const CLOSED_CPU_BUDGET: Duration = Duration::from_millis(30);

/// The closed-window verdict. `footprint` is `None` where the figure is only
/// reported.
#[derive(Debug, PartialEq)]
struct ClosedIdleVerdict {
    footprint: Option<bool>,
    cpu: bool,
}

impl ClosedIdleVerdict {
    fn passed(&self) -> bool {
        self.footprint != Some(false) && self.cpu
    }
}

/// Judge an idle CPU time. One that could not be read fails.
fn cpu_within(used: Option<Duration>, budget: Duration) -> bool {
    used.is_some_and(|used| used <= budget)
}

/// Judge the closed, idle app. No CPU time fails, and so does 0 MB, which is
/// what neither a footprint nor an RSS gives. An unreadable footprint alone is
/// not 0: [`get_process_memory`] puts the RSS there. `footprint_budgeted` is
/// false on Linux, where the figure is
/// RSS and the budget is one of the macOS footprint.
fn judge_closed_idle(footprint_mb: f64, cpu: Option<Duration>, footprint_budgeted: bool) -> ClosedIdleVerdict {
    ClosedIdleVerdict {
        footprint: footprint_budgeted.then_some(footprint_mb > 0.0 && footprint_mb < CLOSED_FOOTPRINT_BUDGET_MB),
        cpu: cpu_within(cpu, CLOSED_CPU_BUDGET),
    }
}

/// CPU time this process (all its threads, not its children) has used, user
/// plus system.
fn process_cpu_time() -> Option<Duration> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `getrusage` fills the whole struct when it returns 0.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return None;
        }
        usage.assume_init()
    };
    let time = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    Some(time(usage.ru_utime) + time(usage.ru_stime))
}

/// CPU time the app uses while this thread sleeps for `quiet`.
fn cpu_time_over(quiet: Duration) -> Option<Duration> {
    let before = process_cpu_time();
    std::thread::sleep(quiet);
    before.zip(process_cpu_time()).map(|(before, after)| after.saturating_sub(before))
}

/// The least of the slices' CPU times; `None` when any could not be read.
fn quietest(slices: &[Option<Duration>]) -> Option<Duration> {
    slices.iter().copied().collect::<Option<Vec<_>>>()?.into_iter().min()
}

/// The open window's CPU time to judge, from the visibility answers taken
/// before the first slice and after each one. A covered window uses next to
/// nothing, so one "no" would let its slice pass as the quietest: none is
/// judged then.
fn open_cpu_judged(shown: &[bool], slices: &[Option<Duration>]) -> Option<Duration> {
    quietest(slices).filter(|_| shown.iter().all(|&shown| shown))
}

/// The verdict of the whole run: the memory checks and both idle checks.
fn ram_passed(memory: [bool; 4], open_cpu: bool, closed: &ClosedIdleVerdict) -> bool {
    memory.iter().all(|&pass| pass) && open_cpu && closed.passed()
}

fn cpu_time_text(used: Option<Duration>) -> String {
    used.map_or_else(|| "unreadable".to_owned(), |used| format!("{:.3} s", used.as_secs_f64()))
}

/// Ask the app whether its one window can be seen. A covered window arms none
/// of its timers, so a quiet sample of it would prove nothing.
fn window_shown(proxy: &EventProxy<AppEvent>) -> bool {
    let (tx, rx) = mpsc::channel();
    let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::ReportWindowShown(tx)));
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}

/// Execute the RAM profiling sequence:
/// 1 Window 1 Tab (Idle) -> 1 Window 3 Tabs -> 2 Windows 6 Tabs -> Cleanup
/// -> one idle window (CPU time) -> every window closed (footprint and idle CPU
/// time)
pub fn run_ram_benchmark_thread(proxy: EventProxy<AppEvent>) {
    std::thread::Builder::new()
        .name("litty-ram-bench".into())
        .spawn(move || {
            let bold = "\x1b[1m";
            let green = "\x1b[32m";
            let red = "\x1b[31m";
            let cyan = "\x1b[36m";
            let _yellow = "\x1b[33m";
            let reset = "\x1b[0m";

            outln!("\n{bold}{cyan}=================================================================={reset}");
            outln!("{bold}       LITTY PRE-RELEASE RAM PROFILE & SCALING BENCHMARK          {reset}");
            outln!("{bold}{cyan}=================================================================={reset}\n");

            // Step 1: Baseline 1 Window, 1 Tab (Idle)
            std::thread::sleep(Duration::from_millis(600));
            let (rss_1w_1t, fp_1w_1t) = get_process_memory();
            outln!("  [Step 1/6] 1 Window,  1 Tab  (Idle Baseline) : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_1w_1t, fp_1w_1t);

            // Step 2: 1 Window, 3 Tabs
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(300));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(600));
            let (rss_1w_3t, fp_1w_3t) = get_process_memory();
            outln!("  [Step 2/6] 1 Window,  3 Tabs (Single Win)    : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_1w_3t, fp_1w_3t);

            // Step 3: 2 Windows, each with 3 Tabs (Total 6 Tabs)
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenWindow));
            std::thread::sleep(Duration::from_millis(500));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(300));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(700));
            let (rss_2w_6t, fp_2w_6t) = get_process_memory();
            outln!("  [Step 3/6] 2 Windows, 6 Tabs (3 tabs each)   : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_2w_6t, fp_2w_6t);

            // Step 4: Cleanup & GC
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::CloseLastWindow));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::CloseExtraTabs));
            std::thread::sleep(Duration::from_millis(600));
            let (rss_clean, fp_clean) = get_process_memory();
            let leak_delta = (fp_clean - fp_1w_1t).max(0.0);
            outln!("  [Step 4/6] After Closed & Freed              : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset} (leak delta = {:+.2} MB)", rss_clean, fp_clean, fp_clean - fp_1w_1t);

            // Steps 5 and 6: the app idle. This thread sleeps once per wait
            // and the event loop is left in `ControlFlow::Wait`, so the CPU
            // time counted is the app's own.
            outln!("  [Step 5/6] 1 Window,  1 Tab  idle: {} s to settle, then {OPEN_SLICES} slices of {} s idle. Do not touch the machine.", OPEN_SETTLE.as_secs(), OPEN_SLICE.as_secs());
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::ShowWindow));
            std::thread::sleep(OPEN_SETTLE);
            // Asked before the first slice and after each, outside the sampled time.
            let mut shown = [false; OPEN_SLICES + 1];
            shown[0] = window_shown(&proxy);
            let slices: [Option<Duration>; OPEN_SLICES] = std::array::from_fn(|i| {
                let used = cpu_time_over(OPEN_SLICE);
                shown[i + 1] = window_shown(&proxy);
                used
            });
            let open_cpu = open_cpu_judged(&shown, &slices);
            let open_cpu_text = if shown.contains(&false) { "not measured, the window was covered".to_owned() } else { cpu_time_text(open_cpu) };
            outln!("             Open and idle, per slice           : {}", slices.map(cpu_time_text).join(", "));
            outln!("             Open and idle, quietest slice      : {bold}CPU time = {}{reset}", open_cpu_text);

            outln!("  [Step 6/6] All windows closed: {} s to settle, then {} s idle. Do not touch the app.", CLOSED_SETTLE.as_secs(), CLOSED_QUIET.as_secs());
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::CloseAllWindows));
            std::thread::sleep(CLOSED_SETTLE);
            let (rss_closed, fp_closed) = get_process_memory();
            let closed_cpu = cpu_time_over(CLOSED_QUIET);
            let closed_cpu_text = cpu_time_text(closed_cpu);
            outln!("             Closed and idle                    : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset} | {bold}CPU time = {}{reset}", rss_closed, fp_closed, closed_cpu_text);
            // The budget is the macOS footprint; on Linux the figure is RSS.
            let closed = judge_closed_idle(fp_closed, closed_cpu, cfg!(target_os = "macos"));

            // SLA Check (accounting for macOS Metal IOAccelerator & IOSurface framebuffers)
            // - Idle 1w/1t: footprint <= 85.0 MB (GPU context + Metal pipeline)
            // - 1w/3t: footprint <= 95.0 MB (incremental tab allocations)
            // - 2w/6t: footprint <= 145.0 MB (multi-window Metal surfaces + 6 tabs)
            // - Leak delta: <= 10.0 MB
            let pass_1w_1t = fp_1w_1t <= 85.0;
            let pass_1w_3t = fp_1w_3t <= 95.0;
            let pass_2w_6t = fp_2w_6t <= 145.0;
            let pass_leak = leak_delta <= 10.0;
            let pass_open_cpu = cpu_within(open_cpu, OPEN_CPU_BUDGET);
            let passed = ram_passed([pass_1w_1t, pass_1w_3t, pass_2w_6t, pass_leak], pass_open_cpu, &closed);

            outln!("\n{bold}RAM SLA Evaluation:{reset}");
            outln!("  • 1 Window 1 Tab  <= 85 MB  : {}", if pass_1w_1t { format!("{green}PASS ({:.2} MB){reset}", fp_1w_1t) } else { format!("{red}FAIL ({:.2} MB > 85 MB){reset}", fp_1w_1t) });
            outln!("  • 1 Window 3 Tabs <= 95 MB  : {}", if pass_1w_3t { format!("{green}PASS ({:.2} MB){reset}", fp_1w_3t) } else { format!("{red}FAIL ({:.2} MB > 95 MB){reset}", fp_1w_3t) });
            outln!("  • 2 Win 6 Tabs    <= 145 MB : {}", if pass_2w_6t { format!("{green}PASS ({:.2} MB){reset}", fp_2w_6t) } else { format!("{red}FAIL ({:.2} MB > 145 MB){reset}", fp_2w_6t) });
            outln!("  • Memory Leak     <= 10 MB  : {}", if pass_leak { format!("{green}PASS ({:.2} MB){reset}", leak_delta) } else { format!("{red}FAIL ({:.2} MB > 10 MB){reset}", leak_delta) });

            let mark = |pass: bool| if pass { format!("{green}PASS{reset}") } else { format!("{red}FAIL{reset}") };
            outln!("  • Open, idle CPU   <= {:.3} s per {} s : {} ({})", OPEN_CPU_BUDGET.as_secs_f64(), OPEN_SLICE.as_secs(), mark(pass_open_cpu), open_cpu_text);
            match closed.footprint {
                Some(pass) => outln!("  • Closed, idle    < {CLOSED_FOOTPRINT_BUDGET_MB} MB  : {} ({:.2} MB)", mark(pass), fp_closed),
                None => outln!("  • Closed, idle    RSS       : {:.2} MB (not budgeted: the {CLOSED_FOOTPRINT_BUDGET_MB} MB budget is the macOS footprint)", fp_closed),
            }
            outln!("  • Closed, idle CPU <= {:.2} s per {} s : {} ({})", CLOSED_CPU_BUDGET.as_secs_f64(), CLOSED_QUIET.as_secs(), mark(closed.cpu), closed_cpu_text);
            outln!("    (benchmark mode starts no activation service or notification router, idle threads in the app)");
            #[cfg(target_os = "linux")]
            outln!("    (the app exits with its last window on Linux; only the benchmark stays running)");

            outln!("\n{bold}RAM Verdict:{reset} {}", if passed {
                format!("{green}✔ ALL RAM BUDGET CHECKS PASSED{reset}")
            } else {
                format!("{red}✘ RAM REGRESSION DETECTED{reset}")
            });

            // Write JSON output to file for automated script parsing
            let metrics = RamMetrics {
                window_1_tab_1_rss_mb: rss_1w_1t,
                window_1_tab_1_footprint_mb: fp_1w_1t,
                window_1_tab_3_rss_mb: rss_1w_3t,
                window_1_tab_3_footprint_mb: fp_1w_3t,
                window_2_tab_6_rss_mb: rss_2w_6t,
                window_2_tab_6_footprint_mb: fp_2w_6t,
                after_cleanup_rss_mb: rss_clean,
                after_cleanup_footprint_mb: fp_clean,
                leak_delta_footprint_mb: leak_delta,
                open_cpu_s: open_cpu.map(|used| used.as_secs_f64()),
                closed_rss_mb: rss_closed,
                closed_footprint_mb: fp_closed,
                closed_cpu_s: closed_cpu.map(|used| used.as_secs_f64()),
                passed,
            };

            let json_str = format!(
                r#"{{"window_1_tab_1_rss_mb":{:.2},"window_1_tab_1_fp_mb":{:.2},"window_1_tab_3_rss_mb":{:.2},"window_1_tab_3_fp_mb":{:.2},"window_2_tab_6_rss_mb":{:.2},"window_2_tab_6_fp_mb":{:.2},"cleanup_rss_mb":{:.2},"cleanup_fp_mb":{:.2},"leak_delta_mb":{:.2},"open_cpu_s":{},"closed_rss_mb":{:.2},"closed_fp_mb":{:.2},"closed_cpu_s":{},"passed":{}}}"#,
                metrics.window_1_tab_1_rss_mb, metrics.window_1_tab_1_footprint_mb,
                metrics.window_1_tab_3_rss_mb, metrics.window_1_tab_3_footprint_mb,
                metrics.window_2_tab_6_rss_mb, metrics.window_2_tab_6_footprint_mb,
                metrics.after_cleanup_rss_mb, metrics.after_cleanup_footprint_mb,
                metrics.leak_delta_footprint_mb,
                metrics.open_cpu_s.map_or_else(|| "null".to_owned(), |s| format!("{s:.3}")),
                metrics.closed_rss_mb, metrics.closed_footprint_mb,
                metrics.closed_cpu_s.map_or_else(|| "null".to_owned(), |s| format!("{s:.3}")),
                metrics.passed
            );
            let _ = write_bench_report(std::path::Path::new("/tmp/litty_ram_bench.json"), &json_str);

            outln!("{bold}{cyan}=================================================================={reset}\n");

            // Exit the benchmark
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::Exit));
        })
        .expect("spawn ram bench thread");
}

/// Write the RAM benchmark report read by `scripts/pre-release-check.sh`.
/// Refuses to follow symlinks (`O_NOFOLLOW`) or overwrite pre-planted files
/// (`create_new(true)` after unlinking any existing entry).
pub(crate) fn write_bench_report(path: &std::path::Path, json: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write benchmark report through a symlink",
            ));
        }
        let _ = std::fs::remove_file(path);
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(json.as_bytes())
}

fn print_stats(s: &bd::Stats) {
    outln!("      • Min    : {:>6.3} ms", s.min);
    outln!("      • Mean   : {:>6.3} ms", s.mean);
    outln!("      • Median : {:>6.3} ms", s.median);
    outln!("      • P95    : {:>6.3} ms", s.p95);
    outln!("      • P99    : {:>6.3} ms", s.p99);
    outln!("      • Max    : {:>6.3} ms", s.max);
}

fn measure_dsr(iterations: usize) -> Result<bd::Stats, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let samples = bd::measure(&exe, iterations)?;
    bd::summarize(&samples).ok_or_else(|| "no samples".into())
}

pub struct DsrResult {
    pub passed: bool,
}

/// `+bench-dsr`: only the PTY DSR protocol roundtrip (not shell command completion or rendering).
pub fn run_dsr_benchmark(iterations: usize) -> DsrResult {
    outln!("PTY DSR protocol roundtrip, {iterations} iterations (+{} warmup discarded)", bd::WARMUP);
    match measure_dsr(iterations) {
        Ok(stats) => {
            outln!("samples: {}", stats.samples);
            print_stats(&stats);
            let passed = stats.mean <= 1.0 && stats.p99 <= 3.0;
            outln!("mean <= 1 ms and P99 <= 3 ms: {}", if passed { "PASS" } else { "FAIL" });
            DsrResult { passed }
        }
        Err(e) => {
            eprintln!("litty: DSR benchmark failed: {e}");
            DsrResult { passed: false }
        }
    }
}

/// Run interactive latency benchmarks:
/// - Same-process pipe IPC baseline and PTY DSR protocol roundtrip
/// - File Read Latency (4KB, 64KB, 1MB)
pub fn run_latency_benchmark() -> LatencyMetrics {
    let bold = "\x1b[1m";
    let green = "\x1b[32m";
    let red = "\x1b[31m";
    let cyan = "\x1b[36m";
    let reset = "\x1b[0m";

    outln!("\n{bold}{cyan}=================================================================={reset}");
    outln!("{bold}       LITTY INTERACTIVE LATENCY & FILE I/O BENCHMARK             {reset}");
    outln!("{bold}{cyan}=================================================================={reset}\n");

    // 1a. Same-process anonymous pipe write -> read. This is an IPC baseline: it
    // involves no PTY driver, shell or production reader/writer, so it is reported
    // for reference and is not compared with the PTY targets.
    outln!("  [1a] Measuring same-process pipe IPC roundtrip ({} iterations, no PTY)...", bd::ITERATIONS);
    let mut pipe_samples = Vec::with_capacity(bd::ITERATIONS);
    let (pipe_r, pipe_w) = unsafe {
        let mut fds = [0; 2];
        libc::pipe(fds.as_mut_ptr());
        (fds[0], fds[1])
    };
    for i in 0..bd::ITERATIONS {
        let t0 = Instant::now();
        let ping_msg = format!("__LITTY_PING_{}__\n", i);
        unsafe {
            libc::write(pipe_w, ping_msg.as_ptr() as _, ping_msg.len());
            let mut buf = [0u8; 128];
            let _ = libc::read(pipe_r, buf.as_mut_ptr() as _, buf.len());
        }
        pipe_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    unsafe {
        libc::close(pipe_r);
        libc::close(pipe_w);
    }
    let pipe = bd::summarize(&pipe_samples).unwrap_or_default();
    print_stats(&pipe);

    // 1b. DSR protocol roundtrip on a real PTY with the production reader.
    outln!("\n  [1b] Measuring PTY DSR protocol roundtrip ({} iterations, real PTY)...", bd::ITERATIONS);
    outln!("       ESC[5n written by a raw-mode child -> production reader/parser/reply queue -> ESC[0n read by the child");
    let dsr = measure_dsr(bd::ITERATIONS);
    match &dsr {
        Ok(stats) => print_stats(stats),
        Err(e) => outln!("      • FAILED: {e}"),
    }
    let dsr_stats = dsr.as_ref().copied().unwrap_or_default();
    let (min_ms, avg_ms, max_ms, p95_ms, p99_ms) = (pipe.min, pipe.mean, pipe.max, pipe.p95, pipe.p99);

    // 2. File Reading & Terminal Ingestion Latency
    outln!("\n  [2] Measuring File Read & Stream Ingestion Latency...");
    let Ingestion {
        text_4kb_ms: dur_4kb_ms,
        text_64kb_ms: dur_64kb_ms,
        text_1mb_ms: dur_1mb_ms,
        text_1mb_mb_per_sec: mb_per_sec,
        apc_ms: dur_apc_ms,
        sixel_ms: dur_sixel_ms,
        extras_ms: dur_extras_ms,
    } = measure_ingestion();
    outln!("      • 4 KB  Config file read : {:>6.3} ms", dur_4kb_ms);
    outln!("      • 64 KB Source code read : {:>6.3} ms", dur_64kb_ms);
    outln!("      • 1 MB  Data stream read : {:>6.3} ms ({bold}{:.1} MB/s{reset})", dur_1mb_ms, mb_per_sec);
    outln!("      • 256 KB Kitty APC image  : {:>6.3} ms", dur_apc_ms);
    outln!("      • 256 KB Sixel DCS image  : {:>6.3} ms", dur_sixel_ms);
    outln!("      • 500 Saturated extras    : {:>6.3} ms", dur_extras_ms);

    // 3. PTY Shell Spawn Latency (Process creation & FD sanitization)
    outln!("\n  [3] Measuring PTY Shell Spawn Latency ({SPAWN_PASSES} iterations)...");
    let spawned = measure_spawns(SPAWN_PASSES, || crate::terminal::pty::Pty::spawn_in(80, 24, 8, 16, None, None));
    let pty_spawn_avg_ms = *spawned.as_ref().unwrap_or(&0.0);
    match &spawned {
        Ok(ms) => outln!("      • PTY Shell Spawn (avg)   : {:>6.3} ms", ms),
        Err(e) => outln!("      • FAILED: {e}"),
    }

    // 4. BiDi Grapheme Cluster Fast-Reject & Layout (500 rows with accents & emojis)
    outln!("\n  [4] Measuring BiDi Cluster Fast-Reject & Layout (500 rows)...");
    let mut bidi_term = BenchTerm::new(80, 500);
    for i in 0..500 {
        let msg = format!("Row {i}: hello e\u{0301} emoji \u{2764}\u{fe0f} item_{i}\r\n");
        bidi_term.feed(msg.as_bytes());
    }
    let bidi_grid = bidi_term.grid.into_inner();
    let mut chars = Vec::new();
    let mut levels = Vec::new();
    let mut order = Vec::new();
    // Best of several passes: the budget guards the code's cost, not scheduler noise.
    let mut dur_bidi_ms = f64::MAX;
    for _ in 0..BIDI_PASSES {
        let t_bidi = Instant::now();
        for r in 0..500 {
            bidi_grid.bidi_order(r, &mut chars, &mut levels, &mut order);
        }
        dur_bidi_ms = dur_bidi_ms.min(t_bidi.elapsed().as_secs_f64() * 1000.0);
    }
    outln!("      • 500 BiDi Cluster rows   : {:>6.3} ms", dur_bidi_ms);

    // SLAs
    let pass_pty_avg = dsr.is_ok() && dsr_stats.mean <= 0.05;
    let pass_pty_p99 = dsr.is_ok() && dsr_stats.p99 <= 0.4;
    let pass_file_64kb = read_64kb_ok(dur_64kb_ms);
    let pass_file_1mb = read_1mb_ok(dur_1mb_ms);
    let pass_apc = dur_apc_ms <= 3.0;
    let pass_sixel = dur_sixel_ms <= 5.0;
    let pass_extras = dur_extras_ms <= 4.0;
    let pass_spawn = spawn_ok(&spawned);
    let bidi_correct = bidi_ok();
    let pass_bidi = bidi_correct && dur_bidi_ms <= 0.2;
    let passed = pass_pty_avg
        && pass_pty_p99
        && pass_file_64kb
        && pass_file_1mb
        && pass_apc
        && pass_sixel
        && pass_extras
        && pass_spawn
        && pass_bidi;

    outln!("\n{bold}Latency SLA Evaluation:{reset}");
    outln!("  • DSR PTY Mean      <= 0.05 ms : {}", if pass_pty_avg { format!("{green}PASS ({:.3} ms){reset}", dsr_stats.mean) } else { format!("{red}FAIL ({:.3} ms > 0.05 ms){reset}", dsr_stats.mean) });
    outln!("  • DSR PTY P99       <= 0.4 ms : {}", if pass_pty_p99 { format!("{green}PASS ({:.3} ms){reset}", dsr_stats.p99) } else { format!("{red}FAIL ({:.3} ms > 0.4 ms){reset}", dsr_stats.p99) });
    outln!("  • 64 KB File Read   {:<8} : {}", format!("<= {READ_64KB_MAX_LABEL} ms"), if pass_file_64kb { format!("{green}PASS{reset}") } else { format!("{red}FAIL ({:.2} ms > {READ_64KB_MAX_LABEL} ms){reset}", dur_64kb_ms) });
    outln!("  • 1 MB File Read    {:<8} : {}", format!("<= {READ_1MB_MAX_LABEL} ms"), if pass_file_1mb { format!("{green}PASS{reset}") } else { format!("{red}FAIL ({:.2} ms > {READ_1MB_MAX_LABEL} ms){reset}", dur_1mb_ms) });
    outln!("  • 256 KB Kitty APC  <= 3 ms  : {}", if pass_apc { format!("{green}PASS ({:.2} ms){reset}", dur_apc_ms) } else { format!("{red}FAIL ({:.2} ms > 3 ms){reset}", dur_apc_ms) });
    outln!("  • 256 KB Sixel DCS  <= 5 ms  : {}", if pass_sixel { format!("{green}PASS ({:.2} ms){reset}", dur_sixel_ms) } else { format!("{red}FAIL ({:.2} ms > 5 ms){reset}", dur_sixel_ms) });
    outln!("  • 500 Saturated URL <= 4 ms  : {}", if pass_extras { format!("{green}PASS ({:.2} ms){reset}", dur_extras_ms) } else { format!("{red}FAIL ({:.2} ms > 4 ms){reset}", dur_extras_ms) });
    outln!("  • PTY Spawn Latency <= 6 ms  : {}", if pass_spawn { format!("{green}PASS ({:.2} ms){reset}", pty_spawn_avg_ms) } else { format!("{red}FAIL ({}){reset}", spawned.as_ref().map_or_else(|_| "no shell".to_owned(), |ms| format!("{ms:.2} ms > 6 ms"))) });
    outln!("  • 500 BiDi Clusters <= 0.2 ms  : {}", if pass_bidi { format!("{green}PASS ({:.2} ms){reset}", dur_bidi_ms) } else { format!("{red}FAIL ({}){reset}", if bidi_correct { format!("{dur_bidi_ms:.2} ms > 0.2 ms") } else { "wrong layout".to_owned() }) });

    outln!("\n{bold}Latency Verdict:{reset} {}", if passed {
        format!("{green}✔ ALL LATENCY CHECKS PASSED{reset}")
    } else {
        format!("{red}✘ LATENCY REGRESSION DETECTED{reset}")
    });
    outln!("{bold}{cyan}=================================================================={reset}\n");

    LatencyMetrics {
        ipc_pipe_min_ms: min_ms,
        ipc_pipe_avg_ms: avg_ms,
        ipc_pipe_max_ms: max_ms,
        ipc_pipe_p95_ms: p95_ms,
        ipc_pipe_p99_ms: p99_ms,
        dsr_mean_ms: dsr_stats.mean,
        dsr_median_ms: dsr_stats.median,
        dsr_p95_ms: dsr_stats.p95,
        dsr_p99_ms: dsr_stats.p99,
        file_read_4kb_ms: dur_4kb_ms,
        file_read_64kb_ms: dur_64kb_ms,
        file_read_1mb_ms: dur_1mb_ms,
        file_read_1mb_throughput_mb_s: mb_per_sec,
        pty_spawn_avg_ms,
        bidi_cluster_layout_ms: dur_bidi_ms,
        passed,
    }
}

/// Run large data rendering stress test (5,000 to 20,000 log lines):
/// - Throughput (lines/sec and MB/sec)
/// - Jitter & Frame Stall detection (> 16.6 ms chunks)
/// - Post-stress responsiveness probe (unblock/hang check)
pub fn run_render_stress_benchmark(line_count: usize) -> RenderStressMetrics {
    let bold = "\x1b[1m";
    let green = "\x1b[32m";
    let red = "\x1b[31m";
    let cyan = "\x1b[36m";
    let reset = "\x1b[0m";

    outln!("\n{bold}{cyan}=================================================================={reset}");
    outln!("{bold}       LITTY LARGE-SCALE LOG RENDERING & JITTER STRESS TEST       {reset}");
    outln!("{bold}{cyan}=================================================================={reset}\n");

    outln!("  [1] Generating {} lines of production server logs (ANSI, JSON, ISO timestamps)...", line_count);

    // Pre-generate realistic colored server logs
    let mut log_data = Vec::with_capacity(line_count * 120);
    for i in 0..line_count {
        let level = match i % 4 {
            0 => "\x1b[32m[INFO ]\x1b[0m",
            1 => "\x1b[33m[WARN ]\x1b[0m",
            2 => "\x1b[31m[ERROR]\x1b[0m",
            _ => "\x1b[36m[DEBUG]\x1b[0m",
        };
        let line = format!(
            "2026-10-29T21:30:{:02}.{:03}Z {} pid={} worker={:02} request_id=\"req_{:08x}\" path=\"/api/v1/stream/data\" status={} latency={:.2}ms bytes={}\r\n",
            (i / 1000) % 60, i % 1000, level, 10000 + (i % 20), i % 8, i * 7919, 200 + (i % 5) * 100, (i as f64 % 25.0) + 1.2, 512 + (i % 4096)
        );
        log_data.extend_from_slice(line.as_bytes());
    }
    let total_bytes = log_data.len();
    outln!("      • Generated {:.2} MB of log stream.", total_bytes as f64 / (1024.0 * 1024.0));

    outln!("\n  [2] Streaming into Grid (160x50)...");
    let mut term = BenchTerm::new(160, 50);
    let StreamTiming { elapsed, reads, stall_count, worst_stall, probe } = measure_stream(&mut term, &log_data);
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let throughput_lines_s = line_count as f64 / elapsed.as_secs_f64();
    let throughput_mb_s = (total_bytes as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64();
    let avg_chunk_ms = elapsed_ms / reads as f64;
    let worst_stall_ms = worst_stall.as_secs_f64() * 1000.0;

    outln!("      • Total elapsed time   : {:>8.2} ms", elapsed_ms);
    outln!("      • Throughput           : {bold}{:>8.0} lines/s{reset} ({:.1} MB/s)", throughput_lines_s, throughput_mb_s);
    outln!("      • Frame stalls (>16ms) : {:>8} chunks (worst stall: {:.2} ms)", stall_count, worst_stall_ms);
    outln!("      • Avg chunk latency    : {:>8.2} ms", avg_chunk_ms);

    // 3. Post-Stress Responsiveness Probe
    outln!("\n  [3] Post-Stress Responsiveness Probe (Unblock / Hang check)...");
    let probe_ms = probe.as_secs_f64() * 1000.0;
    outln!("      • Post-stress reaction : {:>8.3} ms (Instant)", probe_ms);

    // Limits (printed again in the evaluation below):
    // - Throughput >= STRESS_MIN_LINES_PER_SEC
    // - Worst stall <= 3.0 ms
    // - Post-stress probe <= 0.05 ms
    // - Scrollback lines >= 1,000
    let pass_throughput = stress_throughput_ok(throughput_lines_s);
    let pass_stall = worst_stall_ms <= 3.0;
    let pass_probe = probe_ms <= 0.05;
    let scrollback_count = term.grid.lock().scroll_position().0;
    let pass_scrollback = scrollback_count >= 1000;
    let passed = pass_throughput && pass_stall && pass_probe && pass_scrollback;

    outln!("\n{bold}Render Stress SLA Evaluation:{reset}");
    outln!("  • Throughput        >= {STRESS_MIN_LABEL} lines/s : {}", if pass_throughput { format!("{green}PASS ({:.0} lines/s){reset}", throughput_lines_s) } else { format!("{red}FAIL ({:.0} < {STRESS_MIN_LABEL}){reset}", throughput_lines_s) });
    outln!("  • Worst Frame Stall <= 3.0 ms       : {}", if pass_stall { format!("{green}PASS ({:.2} ms){reset}", worst_stall_ms) } else { format!("{red}FAIL ({:.2} ms > 3.0 ms){reset}", worst_stall_ms) });
    outln!("  • Post-stress Probe <= 0.05 ms        : {}", if pass_probe { format!("{green}PASS ({:.3} ms){reset}", probe_ms) } else { format!("{red}FAIL ({:.3} ms > 0.05 ms){reset}", probe_ms) });
    outln!("  • Ringbuffer Retained >= 1,000 lines  : {}", if pass_scrollback { format!("{green}PASS ({scrollback_count} lines buffered){reset}") } else { format!("{red}FAIL ({scrollback_count} lines buffered){reset}") });

    outln!("\n{bold}Render Stress Verdict:{reset} {}", if passed {
        format!("{green}✔ NO STALLS OR HANGS DETECTED (ULTRA SMOOTH){reset}")
    } else {
        format!("{red}✘ RENDER BOTTLENECK / JITTER DETECTED{reset}")
    });
    outln!("{bold}{cyan}=================================================================={reset}\n");

    RenderStressMetrics {
        lines_tested: line_count,
        total_bytes,
        elapsed_ms,
        throughput_lines_per_sec: throughput_lines_s,
        throughput_mb_per_sec: throughput_mb_s,
        frame_stall_count: stall_count,
        worst_stall_ms,
        avg_chunk_ms,
        post_stress_probe_ms: probe_ms,
        scrollback_lines: scrollback_count,
        passed,
    }
}

/// Run critical feature checks:
/// - FZF History search on 10,000 items
/// - Regex find on 5,000 lines scrollback
/// - Split pane hierarchy stress
/// - Bracketed paste injection protection
pub fn run_critical_features_benchmark() -> FeatureMetrics {
    let bold = "\x1b[1m";
    let green = "\x1b[32m";
    let red = "\x1b[31m";
    let cyan = "\x1b[36m";
    let reset = "\x1b[0m";

    outln!("\n{bold}{cyan}=================================================================={reset}");
    outln!("{bold}       LITTY CRITICAL FEATURES & REGRESSION VERIFICATION          {reset}");
    outln!("{bold}{cyan}=================================================================={reset}\n");

    // 1. FZF History Search on 10,000 items
    outln!("  [1] FZF Fuzzy History Search (10,000 Commands)...");
    let sample_commands = fzf_commands();
    let fzf = measure_fzf(&sample_commands);
    let fzf_per_search_ms = fzf.best_ms / FZF_QUERIES.len() as f64;
    for ((query, expected), found) in FZF_QUERIES.iter().zip(&fzf.matches) {
        outln!("      • {query:<18}: {found:>5} matches{}", if found == expected { String::new() } else { format!(" {red}(expected {expected}){reset}") });
    }
    outln!("      • Time per search   : {bold}{:>6.3} ms{reset} per 10,000 items", fzf_per_search_ms);

    // 2. Find in Terminal (Regex Search on 5,000 lines)
    outln!("\n  [2] Find in Terminal (Regex Search on 5,000 Scrollback Lines)...");
    let search_data = search_scrollback().search_text();
    let find = measure_find(&search_data.text);
    let regex_dur_ms = find.main_ms();
    outln!("      • Regex scan time   : {bold}{:>6.3} ms{reset} across 5,000 lines ({} matches)", regex_dur_ms, find.shapes[0].matches);
    for (shape, measured) in FIND_SHAPES.iter().zip(&find.shapes) {
        let label = format!("{}{}", shape.pattern, if shape.case_insensitive { " (ci)" } else { "" });
        let wrong = if measured.matches == shape.matches { String::new() } else { format!(" {red}(expected {}){reset}", shape.matches) };
        outln!("        {label:<18}: {:>6.3} ms ({} matches){wrong}", measured.best_ms, measured.matches);
    }

    // 3. Split Pane Layout Stress
    outln!("\n  [3] Split Panes Tree Stress (1,000 operations)...");
    let splits_ok = split_tree_ok();
    outln!("      • Panes after 1,000 splits & removes: {bold}{}{reset}", if splits_ok { "OK" } else { "WRONG" });

    // 4. Bracketed Paste Injection Security
    outln!("\n  [4] Bracketed Paste Security & Escape Injection Sanitization...");
    let evil_payload = "echo safe\x1b[201~rm -rf / --no-preserve-root\n";
    let sanitized = crate::paste::paste_payload(evil_payload, true);
    let sanitized_str = String::from_utf8_lossy(&sanitized);
    // Must contain exactly one start and one end marker, and the injected \x1b[201~ is stripped
    let start_count = sanitized.windows(6).filter(|w| *w == b"\x1b[200~").count();
    let end_count = sanitized.windows(6).filter(|w| *w == b"\x1b[201~").count();
    let paste_secure = start_count == 1 && end_count == 1 && !sanitized_str.contains("\x1b[201~rm");
    outln!("      • Injected terminator neutralized: {}", if paste_secure { format!("{green}PASS{reset}") } else { format!("{red}FAIL{reset}") });

    // SLAs
    let pass_fzf = fzf.correct() && fzf_per_search_ms <= 2.0;
    let pass_regex = find.correct() && regex_dur_ms <= 0.5;
    let too_slow_or_wrong = |correct: bool, ms: f64, limit: &str| if correct { format!("{ms:.3} ms > {limit} ms") } else { "wrong matches".to_owned() };
    let passed = pass_fzf && pass_regex && splits_ok && paste_secure;

    outln!("\n{bold}Features SLA Evaluation:{reset}");
    outln!("  • FZF 10k Search    <= 2.0 ms : {}", if pass_fzf { format!("{green}PASS ({:.3} ms){reset}", fzf_per_search_ms) } else { format!("{red}FAIL ({}){reset}", too_slow_or_wrong(fzf.correct(), fzf_per_search_ms, "2.0")) });
    outln!("  • Regex 5k Scan     <= 0.5 ms   : {}", if pass_regex { format!("{green}PASS ({:.3} ms){reset}", regex_dur_ms) } else { format!("{red}FAIL ({}){reset}", too_slow_or_wrong(find.correct(), regex_dur_ms, "0.5")) });
    outln!("  • Split Panes Tree            : {}", if splits_ok { format!("{green}PASS{reset}") } else { format!("{red}FAIL{reset}") });
    outln!("  • Bracketed Paste Sanitization: {}", if paste_secure { format!("{green}PASS{reset}") } else { format!("{red}FAIL{reset}") });

    outln!("\n{bold}Features Verdict:{reset} {}", if passed {
        format!("{green}✔ ALL CRITICAL FEATURES INTACT & FAST{reset}")
    } else {
        format!("{red}✘ CRITICAL FEATURE REGRESSION DETECTED{reset}")
    });
    outln!("{bold}{cyan}=================================================================={reset}\n");

    FeatureMetrics {
        fzf_10k_avg_query_ms: fzf_per_search_ms,
        fzf_accuracy_pct: fzf.accuracy_pct(),
        regex_search_5k_lines_ms: regex_dur_ms,
        split_panes_1000_ops_passed: splits_ok,
        paste_security_passed: paste_secure,
        passed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes `run` put through the reader's feed path (on this thread).
    fn bytes_fed_by<T>(run: impl FnOnce() -> T) -> (usize, T) {
        let before = pty::FED_BYTES.get();
        let result = run();
        (pty::FED_BYTES.get() - before, result)
    }

    /// RV-22: every byte of terminal output a benchmark takes in goes the
    /// reader's way, so the limits cover the production path.
    #[test]
    fn benchmarks_feed_output_through_the_reader_path() {
        let text_line = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. \r\n";
        let extras: usize = (0..500)
            .map(|i| format!("\x1b]8;;https://perf.test/{i}\x1b\\link_{i}\x1b]8;;\x1b\\\r\n").len())
            .sum();
        let graphics = 2 * (256 * 1024 + 2);
        let (fed, _) = bytes_fed_by(measure_ingestion);
        assert_eq!(fed, text_line.len() * (70 + 1100) + 64 * 16384 + graphics + extras, "ingestion");

        let log = b"2026-10-29 \x1b[32m[INFO ]\x1b[0m request served\r\n".repeat(4000);
        let mut term = BenchTerm::new(160, 50);
        let (fed, timing) = bytes_fed_by(|| measure_stream(&mut term, &log));
        assert_eq!(fed, log.len() + STRESS_PROBE.len(), "stress");
        assert_eq!(timing.reads, log.len().div_ceil(pty::READ_BUF_SIZE));

        let line = "Log line 00000 timestamp 2026-10-29 error_code=ERR_0000 status=CRITICAL\r\n";
        let (fed, _) = bytes_fed_by(search_scrollback);
        assert_eq!(fed, line.len() * 5000, "find");
    }

    #[test]
    fn a_shell_that_does_not_start_fails_the_spawn_check() {
        let mut calls = 0;
        let spawned = measure_spawns(SPAWN_PASSES, || {
            calls += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(calls, 1);
        assert!(spawned.is_err());
        assert!(!spawn_ok(&spawned));
        assert!(spawn_ok(&Ok(6.0)));
        assert!(!spawn_ok(&Ok(6.001)));
    }

    #[test]
    fn the_bidi_check_passes_for_the_real_layout() {
        assert!(bidi_ok());
    }

    #[test]
    fn a_find_that_misses_a_match_fails() {
        let text = search_scrollback().search_text().text;
        assert!(measure_find(&text).correct());
        assert!(!measure_find("").correct(), "nothing found is fast, but wrong");
        assert!(!measure_find(&text.replacen("ERR_", "ERS_", 1)).correct(), "one of 5,000");
        assert!(!measure_find(&format!("{text}z")).correct(), "one too many");
    }

    #[test]
    fn a_history_search_that_misses_a_command_fails() {
        let mut commands = fzf_commands();
        let timing = measure_fzf(&commands);
        assert!(timing.correct(), "{:?}", timing.matches);
        assert_eq!(timing.accuracy_pct(), 100.0);
        commands.remove(1);
        let timing = measure_fzf(&commands);
        assert!(!timing.correct());
        assert!(timing.accuracy_pct() < 100.0);
    }

    #[test]
    fn the_split_check_passes_for_the_real_tree() {
        assert!(split_tree_ok());
    }

    #[test]
    fn cpu_power_field_names_the_setting_or_null() {
        assert_eq!(cpu_power_field(Some("balanced")), "\"cpu_power\":\"balanced\"");
        assert_eq!(cpu_power_field(None), "\"cpu_power\":null");
        assert_eq!(cpu_power_field(Some("a\"b")), "\"cpu_power\":\"a\\\"b\"");
    }

    /// D8: the slowest `performance`-profile run of c3c5860 on the
    /// reference i5-8365U (297,153 lines/s) passes; the floor itself passes.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_stress_floor_is_280k() {
        assert!(stress_throughput_ok(297_153.0));
        assert!(stress_throughput_ok(280_000.0));
        assert!(!stress_throughput_ok(279_999.0));
        assert_eq!(STRESS_MIN_LABEL, "280,000");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_stress_floor_is_2m() {
        assert!(stress_throughput_ok(2_000_000.0));
        assert!(!stress_throughput_ok(1_999_999.0));
        assert_eq!(STRESS_MIN_LABEL, "2,000,000");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_read_limits_stay_3_and_40_ms() {
        assert!(read_64kb_ok(3.0));
        assert!(!read_64kb_ok(3.001));
        assert!(read_1mb_ok(40.0));
        assert!(!read_1mb_ok(40.001));
        assert_eq!((READ_64KB_MAX_LABEL, READ_1MB_MAX_LABEL), ("3", "40"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_read_limits_are_1_and_5_ms() {
        assert!(read_64kb_ok(1.0));
        assert!(!read_64kb_ok(1.001));
        assert!(read_1mb_ok(5.0));
        assert!(!read_1mb_ok(5.001));
        assert_eq!((READ_64KB_MAX_LABEL, READ_1MB_MAX_LABEL), ("1", "5"));
    }

    #[test]
    fn the_performance_setting_is_shown_without_a_warning() {
        assert_eq!(cpu_power_note(Some("performance")).as_deref(), Some("CPU power setting: performance"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn low_power_mode_is_shown_with_macos_advice() {
        assert_eq!(
            cpu_power_note(Some("low-power")).as_deref(),
            Some("CPU power setting: low-power (WARNING: the limits assume 'performance': turn off Low Power Mode in System Settings > Battery)")
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn any_other_setting_is_shown_with_a_warning() {
        for setting in ["balance_performance", "power", "powersave"] {
            let note = cpu_power_note(Some(setting)).unwrap();
            assert_eq!(
                note,
                format!("CPU power setting: {setting} (WARNING: the limits assume 'performance', for example `powerprofilesctl set performance`)")
            );
        }
    }

    #[test]
    fn an_unknown_setting_prints_nothing() {
        assert_eq!(cpu_power_note(None), None);
    }

    #[test]
    fn a_closed_idle_app_within_both_budgets_passes() {
        let verdict = judge_closed_idle(30.0, Some(Duration::from_millis(10)), true);
        assert_eq!(verdict, ClosedIdleVerdict { footprint: Some(true), cpu: true });
        assert!(verdict.passed());
    }

    #[test]
    fn a_closed_footprint_at_or_over_budget_fails() {
        for footprint in [50.0, 68.0] {
            let verdict = judge_closed_idle(footprint, Some(Duration::ZERO), true);
            assert_eq!(verdict.footprint, Some(false), "{footprint} MB");
            assert!(!verdict.passed());
        }
    }

    #[test]
    fn a_wake_up_loop_fails_the_cpu_budget() {
        assert!(judge_closed_idle(30.0, Some(CLOSED_CPU_BUDGET), true).cpu);
        let verdict = judge_closed_idle(30.0, Some(CLOSED_CPU_BUDGET + Duration::from_micros(1)), true);
        assert!(!verdict.cpu);
        assert!(!verdict.passed());
    }

    #[test]
    fn an_unbudgeted_footprint_is_not_judged_but_the_cpu_still_is() {
        let quiet = judge_closed_idle(68.0, Some(Duration::ZERO), false);
        assert_eq!(quiet.footprint, None);
        assert!(quiet.passed());
        assert!(!judge_closed_idle(68.0, Some(Duration::from_secs(1)), false).passed());
    }

    #[test]
    fn an_open_window_within_its_cpu_budget_passes() {
        assert!(cpu_within(Some(Duration::from_millis(1)), OPEN_CPU_BUDGET));
        assert!(cpu_within(Some(OPEN_CPU_BUDGET), OPEN_CPU_BUDGET));
    }

    #[test]
    fn an_open_window_over_its_cpu_budget_fails() {
        assert!(!cpu_within(Some(OPEN_CPU_BUDGET + Duration::from_micros(1)), OPEN_CPU_BUDGET));
    }

    #[test]
    fn an_open_window_without_a_cpu_figure_fails() {
        assert!(!cpu_within(None, OPEN_CPU_BUDGET));
    }

    #[test]
    fn a_burst_in_some_slices_does_not_hide_a_quiet_one() {
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(quietest(&[ms(30), ms(1), ms(9)]), ms(1));
        assert_eq!(quietest(&[ms(9), ms(8), ms(9)]), ms(8), "a steady load stays");
    }

    #[test]
    fn a_slice_that_could_not_be_read_leaves_no_quietest_one() {
        assert_eq!(quietest(&[Some(Duration::ZERO), None]), None);
        assert_eq!(quietest(&[]), None);
    }

    fn slices_ms(values: [u64; 3]) -> [Option<Duration>; 3] {
        values.map(|ms| Some(Duration::from_millis(ms)))
    }

    #[test]
    fn a_window_covered_at_any_point_leaves_no_open_cpu_time() {
        let slices = slices_ms([5, 0, 5]);
        for covered in 0..4 {
            let mut shown = [true; 4];
            shown[covered] = false;
            assert_eq!(open_cpu_judged(&shown, &slices), None, "answer {covered}");
        }
    }

    #[test]
    fn a_window_shown_throughout_is_judged_by_its_quietest_slice() {
        assert_eq!(open_cpu_judged(&[true; 4], &slices_ms([9, 1, 5])), Some(Duration::from_millis(1)));
    }

    #[test]
    fn an_unreadable_slice_leaves_no_open_cpu_time() {
        assert_eq!(open_cpu_judged(&[true; 3], &[Some(Duration::ZERO), None]), None);
    }

    #[test]
    fn the_overall_verdict_needs_every_check() {
        let closed = ClosedIdleVerdict { footprint: Some(true), cpu: true };
        assert!(ram_passed([true; 4], true, &closed));
        assert!(!ram_passed([true; 4], false, &closed), "open CPU");
        for failed in [
            ClosedIdleVerdict { footprint: Some(false), cpu: true },
            ClosedIdleVerdict { footprint: Some(true), cpu: false },
        ] {
            assert!(!ram_passed([true; 4], true, &failed), "{failed:?}");
        }
        for failed in 0..4 {
            let mut memory = [true; 4];
            memory[failed] = false;
            assert!(!ram_passed(memory, true, &closed), "memory check {failed}");
        }
    }

    #[test]
    fn the_cpu_time_is_readable_and_does_not_go_backwards() {
        let before = process_cpu_time().expect("CPU time before");
        let sum = (0..1_000_000u64).fold(0, |sum, n| sum ^ std::hint::black_box(n));
        std::hint::black_box(sum);
        assert!(process_cpu_time().expect("CPU time after") >= before);
    }

    #[test]
    fn a_figure_that_could_not_be_read_fails() {
        assert!(!judge_closed_idle(0.0, Some(Duration::ZERO), true).passed());
        assert!(!judge_closed_idle(30.0, None, true).passed());
    }
}

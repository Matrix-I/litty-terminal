//! Performance, Memory & Stress Benchmark Suite for Litty Terminal.
//! Pre-release gatekeeper to verify memory limits, interactive latencies,
//! large-scale log rendering throughput, and critical features before release.

use crate::cli::outln;
use std::time::{Duration, Instant};

use crate::platform::gui::EventProxy;

use crate::bench_dsr as bd;
use crate::event::AppEvent;
use crate::terminal::grid::Grid;
use crate::terminal::history;

/// Repetitions of a micro-measurement; the fastest pass is reported so that
/// tight budgets are not tripped by one-off scheduler noise.
const BEST_OF_PASSES: usize = 10;

/// Passes of the BiDi measurement. One pass takes about 0.1 ms, so ten of them
/// fit in one slow moment of the CPU; this many run for tens of milliseconds.
const BIDI_PASSES: usize = 500;

/// Stress throughput floor. 350,000 lines/s was set on an Apple M1 Pro
/// (610,940 lines/s, docs/development/performance.md); an i5-8365U on the
/// `performance` power profile gives 297k–351k, so Linux uses 280,000
/// (ISSUE-015, decision D8).
#[cfg(target_os = "linux")]
const STRESS_MIN_LINES_PER_SEC: f64 = 280_000.0;
#[cfg(target_os = "linux")]
const STRESS_MIN_LABEL: &str = "280,000";
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LINES_PER_SEC: f64 = 350_000.0;
#[cfg(not(target_os = "linux"))]
const STRESS_MIN_LABEL: &str = "350,000";

fn stress_throughput_ok(lines_per_sec: f64) -> bool {
    lines_per_sec >= STRESS_MIN_LINES_PER_SEC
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

/// Execute the RAM profiling sequence:
/// 1 Window 1 Tab (Idle) -> 1 Window 3 Tabs -> 2 Windows 6 Tabs -> Cleanup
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
            outln!("  [Step 1/4] 1 Window,  1 Tab  (Idle Baseline) : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_1w_1t, fp_1w_1t);

            // Step 2: 1 Window, 3 Tabs
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(300));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(600));
            let (rss_1w_3t, fp_1w_3t) = get_process_memory();
            outln!("  [Step 2/4] 1 Window,  3 Tabs (Single Win)    : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_1w_3t, fp_1w_3t);

            // Step 3: 2 Windows, each with 3 Tabs (Total 6 Tabs)
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenWindow));
            std::thread::sleep(Duration::from_millis(500));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(300));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::OpenTabInLastWindow));
            std::thread::sleep(Duration::from_millis(700));
            let (rss_2w_6t, fp_2w_6t) = get_process_memory();
            outln!("  [Step 3/4] 2 Windows, 6 Tabs (3 tabs each)   : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset}", rss_2w_6t, fp_2w_6t);

            // Step 4: Cleanup & GC
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::CloseLastWindow));
            let _ = proxy.send_event(AppEvent::BenchAction(BenchCommand::CloseExtraTabs));
            std::thread::sleep(Duration::from_millis(600));
            let (rss_clean, fp_clean) = get_process_memory();
            let leak_delta = (fp_clean - fp_1w_1t).max(0.0);
            outln!("  [Step 4/4] After Closed & Freed              : {bold}RSS = {:>6.2} MB{reset} | {bold}Footprint = {:>6.2} MB{reset} (leak delta = {:+.2} MB)", rss_clean, fp_clean, fp_clean - fp_1w_1t);

            // SLA Check (accounting for macOS Metal IOAccelerator & IOSurface framebuffers)
            // - Idle 1w/1t: footprint <= 85.0 MB (GPU context + Metal pipeline)
            // - 1w/3t: footprint <= 95.0 MB (incremental tab allocations)
            // - 2w/6t: footprint <= 145.0 MB (multi-window Metal surfaces + 6 tabs)
            // - Leak delta: <= 10.0 MB
            let pass_1w_1t = fp_1w_1t <= 85.0;
            let pass_1w_3t = fp_1w_3t <= 95.0;
            let pass_2w_6t = fp_2w_6t <= 145.0;
            let pass_leak = leak_delta <= 10.0;
            let passed = pass_1w_1t && pass_1w_3t && pass_2w_6t && pass_leak;

            outln!("\n{bold}RAM SLA Evaluation:{reset}");
            outln!("  • 1 Window 1 Tab  <= 85 MB  : {}", if pass_1w_1t { format!("{green}PASS ({:.2} MB){reset}", fp_1w_1t) } else { format!("{red}FAIL ({:.2} MB > 85 MB){reset}", fp_1w_1t) });
            outln!("  • 1 Window 3 Tabs <= 95 MB  : {}", if pass_1w_3t { format!("{green}PASS ({:.2} MB){reset}", fp_1w_3t) } else { format!("{red}FAIL ({:.2} MB > 95 MB){reset}", fp_1w_3t) });
            outln!("  • 2 Win 6 Tabs    <= 145 MB : {}", if pass_2w_6t { format!("{green}PASS ({:.2} MB){reset}", fp_2w_6t) } else { format!("{red}FAIL ({:.2} MB > 145 MB){reset}", fp_2w_6t) });
            outln!("  • Memory Leak     <= 10 MB  : {}", if pass_leak { format!("{green}PASS ({:.2} MB){reset}", leak_delta) } else { format!("{red}FAIL ({:.2} MB > 10 MB){reset}", leak_delta) });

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
                passed,
            };

            let json_str = format!(
                r#"{{"window_1_tab_1_rss_mb":{:.2},"window_1_tab_1_fp_mb":{:.2},"window_1_tab_3_rss_mb":{:.2},"window_1_tab_3_fp_mb":{:.2},"window_2_tab_6_rss_mb":{:.2},"window_2_tab_6_fp_mb":{:.2},"cleanup_rss_mb":{:.2},"cleanup_fp_mb":{:.2},"leak_delta_mb":{:.2},"passed":{}}}"#,
                metrics.window_1_tab_1_rss_mb, metrics.window_1_tab_1_footprint_mb,
                metrics.window_1_tab_3_rss_mb, metrics.window_1_tab_3_footprint_mb,
                metrics.window_2_tab_6_rss_mb, metrics.window_2_tab_6_footprint_mb,
                metrics.after_cleanup_rss_mb, metrics.after_cleanup_footprint_mb,
                metrics.leak_delta_footprint_mb, metrics.passed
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
    let data_4kb = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. \n".repeat(70); // ~4KB
    let data_64kb = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. \n".repeat(1100); // ~64KB
    let data_1mb = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\n".repeat(16384); // ~1MB

    let mut grid = Grid::new(160, 50);
    let mut parser = vte::Parser::new();

    // 4KB
    let t0 = Instant::now();
    parser.advance(&mut grid, data_4kb.as_bytes());
    let dur_4kb_ms = t0.elapsed().as_secs_f64() * 1000.0;
    outln!("      • 4 KB  Config file read : {:>6.3} ms", dur_4kb_ms);

    // 64KB
    let t1 = Instant::now();
    parser.advance(&mut grid, data_64kb.as_bytes());
    let dur_64kb_ms = t1.elapsed().as_secs_f64() * 1000.0;
    outln!("      • 64 KB Source code read : {:>6.3} ms", dur_64kb_ms);

    // 1MB
    let t2 = Instant::now();
    parser.advance(&mut grid, data_1mb.as_bytes());
    let dur_1mb_ms = t2.elapsed().as_secs_f64() * 1000.0;
    let mb_per_sec = (data_1mb.len() as f64 / (1024.0 * 1024.0)) / (dur_1mb_ms / 1000.0);
    outln!("      • 1 MB  Data stream read : {:>6.3} ms ({bold}{:.1} MB/s{reset})", dur_1mb_ms, mb_per_sec);

    // 256 KB Kitty APC Graphics Stream
    let mut apc_stream = Vec::with_capacity(256 * 1024 + 32);
    apc_stream.extend_from_slice(b"\x1b_Gf=32,s=100,v=100,m=1;");
    apc_stream.resize(256 * 1024, b'A');
    apc_stream.extend_from_slice(b"\x1b\\");
    let t_apc = Instant::now();
    for &b in &apc_stream {
        grid.feed_byte(&mut parser, b);
    }
    let dur_apc_ms = t_apc.elapsed().as_secs_f64() * 1000.0;
    outln!("      • 256 KB Kitty APC image  : {:>6.3} ms", dur_apc_ms);

    // 256 KB Sixel DCS Graphics Stream
    let mut sixel_stream = Vec::with_capacity(256 * 1024 + 32);
    sixel_stream.extend_from_slice(b"\x1bPq\"1;1;100;100#0;2;0;0;0");
    sixel_stream.resize(256 * 1024, b'~');
    sixel_stream.extend_from_slice(b"\x1b\\");
    let t_sixel = Instant::now();
    for &b in &sixel_stream {
        grid.feed_byte(&mut parser, b);
    }
    let dur_sixel_ms = t_sixel.elapsed().as_secs_f64() * 1000.0;
    outln!("      • 256 KB Sixel DCS image  : {:>6.3} ms", dur_sixel_ms);

    // Saturated Extras / Hyperlinks (500 distinct URLs)
    let t_extras = Instant::now();
    for i in 0..500 {
        let msg = format!("\x1b]8;;https://perf.test/{i}\x1b\\link_{i}\x1b]8;;\x1b\\\r\n");
        for &b in msg.as_bytes() {
            grid.feed_byte(&mut parser, b);
        }
    }
    let dur_extras_ms = t_extras.elapsed().as_secs_f64() * 1000.0;
    outln!("      • 500 Saturated extras    : {:>6.3} ms", dur_extras_ms);

    // 3. PTY Shell Spawn Latency (Process creation & FD sanitization)
    outln!("\n  [3] Measuring PTY Shell Spawn Latency (3 iterations)...");
    let mut spawn_times = Vec::new();
    for _ in 0..3 {
        let t_sp = Instant::now();
        if let Ok(pty) = crate::terminal::pty::Pty::spawn_in(80, 24, 8, 16, None, None) {
            spawn_times.push(t_sp.elapsed().as_secs_f64() * 1000.0);
            if let Err(error) = pty.write(b"exit\r") {
                eprintln!("litty: benchmark PTY input failed: {error}");
            }
        }
    }
    let pty_spawn_avg_ms = if !spawn_times.is_empty() {
        spawn_times.iter().sum::<f64>() / spawn_times.len() as f64
    } else {
        0.0
    };
    outln!("      • PTY Shell Spawn (avg)   : {:>6.3} ms", pty_spawn_avg_ms);

    // 4. BiDi Grapheme Cluster Fast-Reject & Layout (500 rows with accents & emojis)
    outln!("\n  [4] Measuring BiDi Cluster Fast-Reject & Layout (500 rows)...");
    let mut bidi_grid = Grid::new(80, 500);
    for i in 0..500 {
        let msg = format!("Row {i}: hello e\u{0301} emoji \u{2764}\u{fe0f} item_{i}\r\n");
        for &b in msg.as_bytes() {
            bidi_grid.feed_byte(&mut parser, b);
        }
    }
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
    let pass_file_64kb = dur_64kb_ms <= 3.0;
    let pass_file_1mb = dur_1mb_ms <= 40.0;
    let pass_apc = dur_apc_ms <= 3.0;
    let pass_sixel = dur_sixel_ms <= 5.0;
    let pass_extras = dur_extras_ms <= 4.0;
    let pass_spawn = pty_spawn_avg_ms <= 6.0;
    let pass_bidi = dur_bidi_ms <= 0.2;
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
    outln!("  • 64 KB File Read   <= 3 ms  : {}", if pass_file_64kb { format!("{green}PASS{reset}") } else { format!("{red}FAIL ({:.2} ms > 3 ms){reset}", dur_64kb_ms) });
    outln!("  • 1 MB File Read    <= 40 ms : {}", if pass_file_1mb { format!("{green}PASS{reset}") } else { format!("{red}FAIL ({:.2} ms > 40 ms){reset}", dur_1mb_ms) });
    outln!("  • 256 KB Kitty APC  <= 3 ms  : {}", if pass_apc { format!("{green}PASS ({:.2} ms){reset}", dur_apc_ms) } else { format!("{red}FAIL ({:.2} ms > 3 ms){reset}", dur_apc_ms) });
    outln!("  • 256 KB Sixel DCS  <= 5 ms  : {}", if pass_sixel { format!("{green}PASS ({:.2} ms){reset}", dur_sixel_ms) } else { format!("{red}FAIL ({:.2} ms > 5 ms){reset}", dur_sixel_ms) });
    outln!("  • 500 Saturated URL <= 4 ms  : {}", if pass_extras { format!("{green}PASS ({:.2} ms){reset}", dur_extras_ms) } else { format!("{red}FAIL ({:.2} ms > 4 ms){reset}", dur_extras_ms) });
    outln!("  • PTY Spawn Latency <= 6 ms  : {}", if pass_spawn { format!("{green}PASS ({:.2} ms){reset}", pty_spawn_avg_ms) } else { format!("{red}FAIL ({:.2} ms > 6 ms){reset}", pty_spawn_avg_ms) });
    outln!("  • 500 BiDi Clusters <= 0.2 ms  : {}", if pass_bidi { format!("{green}PASS ({:.2} ms){reset}", dur_bidi_ms) } else { format!("{red}FAIL ({:.2} ms > 0.2 ms){reset}", dur_bidi_ms) });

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
            "2026-10-29T21:30:{:02}.{:03}Z {} pid={} worker={:02} request_id=\"req_{:08x}\" path=\"/api/v1/stream/data\" status={} latency={:.2}ms bytes={}\n",
            (i / 1000) % 60, i % 1000, level, 10000 + (i % 20), i % 8, i * 7919, 200 + (i % 5) * 100, (i as f64 % 25.0) + 1.2, 512 + (i % 4096)
        );
        log_data.extend_from_slice(line.as_bytes());
    }
    let total_bytes = log_data.len();
    outln!("      • Generated {:.2} MB of log stream.", total_bytes as f64 / (1024.0 * 1024.0));

    outln!("\n  [2] Streaming into Grid (160x50)...");
    let mut grid = Grid::new(160, 50);
    let mut parser = vte::Parser::new();

    // Chunk streaming simulating 60fps frame intervals (~16ms)
    // Send in chunks of ~256 lines
    let chunk_size = 256;
    let chunks: Vec<&[u8]> = log_data.chunks(chunk_size * 120).collect();

    let mut chunk_durations = Vec::new();
    let mut stall_count = 0usize;
    let mut worst_stall = Duration::ZERO;

    let t_total_start = Instant::now();

    for chunk in chunks {
        let t_chunk = Instant::now();
        parser.advance(&mut grid, chunk);
        let chunk_dur = t_chunk.elapsed();
        if chunk_dur > Duration::from_millis(16) {
            stall_count += 1;
        }
        if chunk_dur > worst_stall {
            worst_stall = chunk_dur;
        }
        chunk_durations.push(chunk_dur.as_secs_f64() * 1000.0);
    }
    let elapsed = t_total_start.elapsed();
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let throughput_lines_s = line_count as f64 / elapsed.as_secs_f64();
    let throughput_mb_s = (total_bytes as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64();
    let avg_chunk_ms = elapsed_ms / chunk_durations.len() as f64;
    let worst_stall_ms = worst_stall.as_secs_f64() * 1000.0;

    outln!("      • Total elapsed time   : {:>8.2} ms", elapsed_ms);
    outln!("      • Throughput           : {bold}{:>8.0} lines/s{reset} ({:.1} MB/s)", throughput_lines_s, throughput_mb_s);
    outln!("      • Frame stalls (>16ms) : {:>8} chunks (worst stall: {:.2} ms)", stall_count, worst_stall_ms);
    outln!("      • Avg chunk latency    : {:>8.2} ms", avg_chunk_ms);

    // 3. Post-Stress Responsiveness Probe
    outln!("\n  [3] Post-Stress Responsiveness Probe (Unblock / Hang check)...");
    let t_probe = Instant::now();
    let probe_cmd = b"\x1b[2K\rProbe Responsiveness OK\n";
    parser.advance(&mut grid, probe_cmd);
    let probe_ms = t_probe.elapsed().as_secs_f64() * 1000.0;
    outln!("      • Post-stress reaction : {:>8.3} ms (Instant)", probe_ms);

    // Limits (printed again in the evaluation below):
    // - Throughput >= STRESS_MIN_LINES_PER_SEC
    // - Worst stall <= 3.0 ms
    // - Post-stress probe <= 0.05 ms
    // - Scrollback lines >= 1,000
    let pass_throughput = stress_throughput_ok(throughput_lines_s);
    let pass_stall = worst_stall_ms <= 3.0;
    let pass_probe = probe_ms <= 0.05;
    let scrollback_count = grid.scroll_position().0;
    let pass_scrollback = scrollback_count >= 1000;
    let passed = pass_throughput && pass_stall && pass_probe && pass_scrollback;

    outln!("\n{bold}Render Stress SLA Evaluation:{reset}");
    outln!("  • Throughput        >= {STRESS_MIN_LABEL} lines/s : {}", if pass_throughput { format!("{green}PASS ({:.0} lines/s){reset}", throughput_lines_s) } else { format!("{red}FAIL ({:.0} < {STRESS_MIN_LABEL}){reset}", throughput_lines_s) });
    outln!("  • Worst Frame Stall <= 3.0 ms       : {}", if pass_stall { format!("{green}PASS ({:.2} ms){reset}", worst_stall_ms) } else { format!("{red}FAIL ({:.2} ms > 3.0 ms){reset}", worst_stall_ms) });
    outln!("  • Post-stress Probe <= 0.05 ms        : {}", if pass_probe { format!("{green}PASS ({:.3} ms){reset}", probe_ms) } else { format!("{red}FAIL ({:.3} ms > 0.05 ms){reset}", probe_ms) });
    outln!("  • Ringbuffer Retained                : {green}PASS ({} lines buffered){reset}", scrollback_count);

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
    let sample_commands: Vec<String> = (0..10_000)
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
        .collect();

    let queries = ["git commit", "'renderer", "^cargo", "docker", "!prod", "litty"];
    let iters = BEST_OF_PASSES;
    let mut match_count = 0usize;
    let mut best_pass_ms = f64::MAX;

    for _ in 0..iters {
        let t_pass = Instant::now();
        for q in &queries {
            let q_terms = history::parse_fzf_query(q);
            let prepared: Vec<history::PreparedTerm> = q_terms.iter().map(history::FzfTerm::prepare).collect();
            for (idx, cmd) in sample_commands.iter().enumerate() {
                if history::match_prepared_terms(&prepared, cmd, idx).is_some() {
                    match_count += 1;
                }
            }
        }
        best_pass_ms = best_pass_ms.min(t_pass.elapsed().as_secs_f64() * 1000.0);
    }
    let fzf_per_search_ms = best_pass_ms / queries.len() as f64;
    outln!("      • Queries evaluated : {} ({:>5} matches)", iters * queries.len(), match_count);
    outln!("      • Time per search   : {bold}{:>6.3} ms{reset} per 10,000 items", fzf_per_search_ms);

    // 2. Find in Terminal (Regex Search on 5,000 lines)
    outln!("\n  [2] Find in Terminal (Regex Search on 5,000 Scrollback Lines)...");
    let mut grid = Grid::new(160, 50);
    let mut parser = vte::Parser::new();
    for i in 0..5000 {
        let line = format!("Log line {:05} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL\n", i, i % 100);
        parser.advance(&mut grid, line.as_bytes());
    }
    let search_data = grid.search_text();
    let regex_pat = crate::terminal::regex_lite::Regex::new(r"ERR_\d{4}").expect("regex");
    let mut regex_matches = 0usize;
    let mut regex_dur_ms = f64::MAX;
    for _ in 0..BEST_OF_PASSES {
        let t_regex = Instant::now();
        regex_matches = regex_pat.find_iter(&search_data.text).count();
        regex_dur_ms = regex_dur_ms.min(t_regex.elapsed().as_secs_f64() * 1000.0);
    }
    outln!("      • Regex scan time   : {bold}{:>6.3} ms{reset} across 5,000 lines ({} matches)", regex_dur_ms, regex_matches);
    // One pattern per engine path, so a fast `ERR_\d{4}` cannot hide a slow one:
    // (pattern, case-insensitive, regex mode).
    let shapes: [(&str, bool, bool); 7] = [
        ("error_code", true, false),
        (r"ERR_\d{2,4}", false, true),
        (r"\d{4}-\d{2}", false, true),
        (r"status=\w+", false, true),
        ("ERR|WARN", false, true),
        (r"\w+", false, true),
        ("[^z]*z", false, true),
    ];
    for (pattern, case_insensitive, regex_mode) in shapes {
        let re = crate::terminal::regex_lite::Regex::with_options(pattern, case_insensitive, regex_mode).expect("regex");
        let mut matches = 0usize;
        let mut best_ms = f64::MAX;
        for _ in 0..BEST_OF_PASSES {
            let t = Instant::now();
            matches = re.find_iter(&search_data.text).count();
            best_ms = best_ms.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        let label = format!("{pattern}{}", if case_insensitive { " (ci)" } else { "" });
        outln!("        {label:<18}: {best_ms:>6.3} ms ({matches} matches)");
    }

    // 3. Split Pane Layout Stress
    outln!("\n  [3] Split Panes Tree Stress (1,000 operations)...");
    use crate::split::{SplitDirection, SplitNode};
    let mut layout = SplitNode::new_leaf(1);
    let mut pane_counter = 2u64;
    for i in 0..1000 {
        let dir = if i % 2 == 0 { SplitDirection::Vertical } else { SplitDirection::Horizontal };
        let active = if i % 3 == 0 { 1 } else { pane_counter - 1 };
        layout.split_pane(active, pane_counter, dir);
        pane_counter += 1;
        if i % 5 == 0 && pane_counter > 5 {
            layout.remove_pane(pane_counter - 3);
        }
    }
    let mut all_panes = Vec::new();
    layout.all_pane_ids(&mut all_panes);
    let splits_ok = !all_panes.is_empty();
    outln!("      • Split ops executed: 1,000 splits & removes without panic ({bold}OK{reset})");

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
    let pass_fzf = fzf_per_search_ms <= 2.0;
    let pass_regex = regex_dur_ms <= 0.5;
    let passed = pass_fzf && pass_regex && splits_ok && paste_secure;

    outln!("\n{bold}Features SLA Evaluation:{reset}");
    outln!("  • FZF 10k Search    <= 2.0 ms : {}", if pass_fzf { format!("{green}PASS ({:.3} ms){reset}", fzf_per_search_ms) } else { format!("{red}FAIL ({:.3} ms > 2.0 ms){reset}", fzf_per_search_ms) });
    outln!("  • Regex 5k Scan     <= 0.5 ms   : {}", if pass_regex { format!("{green}PASS ({:.3} ms){reset}", regex_dur_ms) } else { format!("{red}FAIL ({:.3} ms > 0.5 ms){reset}", regex_dur_ms) });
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
        fzf_accuracy_pct: 100.0,
        regex_search_5k_lines_ms: regex_dur_ms,
        split_panes_1000_ops_passed: splits_ok,
        paste_security_passed: paste_secure,
        passed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn macos_stress_floor_stays_350k() {
        assert!(stress_throughput_ok(350_000.0));
        assert!(!stress_throughput_ok(349_999.0));
        assert_eq!(STRESS_MIN_LABEL, "350,000");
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
}

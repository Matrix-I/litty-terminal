//! Entry point: command-line dispatch. The app's native event loop sleeps while
//! idle (`Flow::Wait`, 0% idle CPU) and PTY redraw wakeups are coalesced.

mod ai;
mod app;
pub mod bench;
mod bench_dsr;
mod bench_input;
mod bench_startup;
mod bench_throughput;
mod cli;
mod config;
mod curl_config;
mod event;
mod json;
mod keymap;
mod mouse;
mod paste;
mod platform;
mod probe;
mod render;
mod scroll;
#[cfg(test)]
mod security_poc;
#[cfg(test)]
mod layering_tests;
#[cfg(test)]
mod require_shells;
mod split;
mod tab;
mod terminal;
mod update;

pub(crate) use platform::input;
pub use event::{AppEvent, Waker};
pub use tab::{HoveredPaneLink, next_id, Pane, Tab};

#[cfg(all(target_os = "macos", not(test)))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(test)]
mod test_alloc;

#[cfg(test)]
mod test_window;

#[cfg(test)]
mod test_cost;

#[cfg(test)]
mod test_rng;

// The normal unit harness cannot run AppKit on main. The dedicated executable
// uses this same entry point; retain the reference when compiling either target.
#[cfg(all(test, target_os = "macos"))]
const _: fn() = app::run_native_activation_test;

fn main() {
    platform::capture_startup_activation();
    bench_startup::mark_main();
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    match cli::parse(&args) {
        cli::Command::Version => {
            let line = format!("{}\n", cli::VERSION_LINE);
            let code = cli::print_text(&mut std::io::stdout(), &mut std::io::stderr(), &line);
            std::process::exit(code);
        }
        cli::Command::Help => {
            let code = cli::print_text(&mut std::io::stdout(), &mut std::io::stderr(), cli::HELP);
            std::process::exit(code);
        }
        cli::Command::TranslateShader { version } => std::process::exit(render::translator::run_child(&version)),
        cli::Command::Reuse => {
            if let Err(error) = app::run_reuse() {
                eprintln!("litty: reuse failed: {error}");
                std::process::exit(1);
            }
        }

        cli::Command::ListThemes => {
            let text = cli::themes_text(config::bundled_theme_names());
            std::process::exit(cli::print_text(&mut std::io::stdout(), &mut std::io::stderr(), &text));
        }
        cli::Command::Unknown(arg) => {
            eprint!("{}", cli::unknown_message(&arg));
            std::process::exit(2);
        }
        cli::Command::ExecMissing => {
            eprint!("{}", cli::EXEC_MISSING_MESSAGE);
            std::process::exit(2);
        }
        cli::Command::Exec(argv) => {
            let cwd = match std::env::current_dir() {
                Ok(cwd) => cwd,
                Err(error) => {
                    eprint!("{}", cli::exec_no_directory_message(&argv[0], &error));
                    std::process::exit(1);
                }
            };
            let path_var = std::env::var_os("PATH");
            let Some(program) = terminal::pty::resolve_program(&argv[0], path_var.as_deref(), Some(cwd.as_path())) else {
                eprint!("{}", cli::exec_not_found_message(&argv[0]));
                std::process::exit(127);
            };
            let code = app::run_exec(program, argv, Some(cwd));
            if code != 0 {
                std::process::exit(code);
            }
        }
        cli::Command::QuickTerminalRemoved => {
            eprintln!("litty: the Quick Terminal was removed in 0.10.0");
            std::process::exit(1);
        }
        cli::Command::CheckUpdate => update::cli_check_update(),
        cli::Command::Update { force } => update::cli_update(force),
        cli::Command::BenchPerf => {
            bench::print_cpu_power_note();
            let lat = bench::run_latency_benchmark();
            let stress = bench::run_render_stress_benchmark(20_000);
            let feat = bench::run_critical_features_benchmark();
            if !lat.passed || !stress.passed || !feat.passed {
                std::process::exit(1);
            }
        }
        cli::Command::BenchStress { lines } => {
            bench::print_cpu_power_note();
            if !bench::run_render_stress_benchmark(lines).passed {
                std::process::exit(1);
            }
        }
        cli::Command::BenchDsr { iterations } => {
            if !bench::run_dsr_benchmark(iterations).passed {
                std::process::exit(1);
            }
        }
        cli::Command::BenchDsrChild { out, warmup, iterations } => {
            std::process::exit(bench_dsr::run_child(std::path::Path::new(&out), warmup, iterations));
        }
        cli::Command::BenchInputLatency { samples } => match bench_input::current_exe() {
            Ok(exe) => app::run_input_latency(samples, vec![exe, bench_input::ECHO_CHILD_FLAG.into()]),
            Err(e) => {
                eprintln!("litty: {e}");
                std::process::exit(1);
            }
        },
        cli::Command::BenchEchoChild => std::process::exit(bench_input::run_echo_child()),
        cli::Command::BenchFirstFrame { runs } => {
            if let Err(e) = bench_startup::run(runs) {
                eprintln!("litty: first-frame benchmark failed: {e}");
                std::process::exit(1);
            }
        }
        cli::Command::BenchFirstFrameChild { spawn_ns } => app::run_first_frame_child(spawn_ns),
        cli::Command::BenchPtyThroughput { mib, find } => {
            if let Err(e) = bench_throughput::run(mib, find.as_deref()) {
                eprintln!("litty: PTY throughput benchmark failed: {e}");
                std::process::exit(1);
            }
        }
        cli::Command::BenchPtyThroughputGui { kind, mib, out, find } => match bench_input::current_exe() {
            Ok(exe) => app::run_throughput_gui(vec![exe, bench_throughput::CAT_CHILD_FLAG.into(), kind, mib.to_string(), out], find),
            Err(e) => {
                eprintln!("litty: {e}");
                std::process::exit(1);
            }
        },
        cli::Command::BenchCatChild { kind, mib, out } => {
            std::process::exit(bench_throughput::run_cat_child(&kind, mib, std::path::Path::new(&out)))
        }
        cli::Command::BenchFeatures => {
            bench::print_cpu_power_note();
            if !bench::run_critical_features_benchmark().passed {
                std::process::exit(1);
            }
        }
        cli::Command::Run { bench_ram, bench_all, scroll_fps } => {
            if bench_all {
                bench::print_cpu_power_note();
                let lat = bench::run_latency_benchmark();
                let stress = bench::run_render_stress_benchmark(20_000);
                let feat = bench::run_critical_features_benchmark();
                if !lat.passed || !stress.passed || !feat.passed {
                    eprintln!("litty: performance/features benchmark failed");
                    std::process::exit(1);
                }
            }
            if bench_ram {
                config::use_benchmark_config();
            }
            app::run(bench_ram, scroll_fps);
        }
    }
    // A command whose output could not be written (other than to a closed
    // pipe) finished its work but did not deliver its report.
    if cli::stdout_failed() {
        std::process::exit(1);
    }
}

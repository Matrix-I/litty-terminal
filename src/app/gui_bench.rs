//! In-app benchmarks that need a real window: what the event loop does for
//! `+bench-ram`, the scroll FPS run, `+bench-input-latency`,
//! `+bench-pty-throughput-gui` and the `+bench-first-frame` child. The pure
//! parts (stages, reports, child programs) live in `crate::bench`,
//! `crate::bench_input` and `crate::bench_startup`.

use std::time::Instant;

use parking_lot::Mutex;

use super::keyboard::handle_key;
use super::search_ui;
use super::state::State;
use super::window::render_active;
use crate::bench_input::{self, Sample};
use crate::bench_startup;
use crate::cli::outln;
use crate::input::{Key, KeyCode, KeyInput, KeyLocation, PhysicalKey};
use crate::platform::{self, gui::{Flow, LoopCtx}};
use crate::render::frame_metrics;
use crate::Waker;

/// Program (argv\[0\] is the path) the next new pane runs instead of the
/// shell. Set before the event loop starts by a benchmark command only, and
/// taken by the first pane, so later tabs and splits get a normal shell.
static PANE_PROGRAM: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub(crate) fn set_pane_program(argv: Vec<String>) {
    *PANE_PROGRAM.lock() = Some(argv).filter(|argv| !argv.is_empty());
}

/// The benchmark program for this pane, if one is still waiting.
pub(super) fn take_pane_program() -> Option<Vec<String>> {
    PANE_PROGRAM.lock().take()
}

/// Keys typed by the benchmark, in order; consecutive keys always differ so a
/// stale echo is never mistaken for the new one.
const KEYS: [(char, KeyCode); 4] = [('a', KeyCode::KeyA), ('s', KeyCode::KeyS), ('d', KeyCode::KeyD), ('f', KeyCode::KeyF)];

fn key_event(index: usize, pressed: bool) -> (u8, KeyInput) {
    let (ch, code) = KEYS[index % KEYS.len()];
    let text = ch.to_string();
    let ev = KeyInput {
        logical: Key::Character(text.clone()),
        unshifted: Key::Character(text.clone()),
        physical: PhysicalKey::Code(code),
        location: KeyLocation::Standard,
        text: Some(text),
        pressed,
        repeat: false,
        composed: false,
        layout_c: None,
    };
    (ch as u8, ev)
}

/// The byte in the active pane's top-left cell.
fn top_left(s: &State) -> Option<u8> {
    let pane = s.tabs.get(s.active)?.active_pane()?;
    let g = pane.grid.lock();
    let cp = g.display_row(0).first()?.codepoint;
    u8::try_from(cp).ok()
}

struct Pending {
    key: u8,
    t_key: Instant,
    t_queued: Instant,
    t_seen: Option<Instant>,
}

pub(super) enum Step {
    /// Wake again at this instant (or on the next event).
    Continue(Option<Instant>),
    /// Finished: the report line, or why the run failed.
    Done(Result<String, String>),
}

/// Why a run fails when its window was hidden: an occluded window stops
/// drawing, so no frame shows the echo, or one shows it only once the window
/// is visible again (a wait, not a latency).
const OCCLUDED: &str = "the benchmark window was covered or hidden while measuring; keep it visible on the active Space and run again";

pub(super) struct InputLatencyRun {
    target: usize,
    started: Instant,
    ready: bool,
    /// The window is occluded now.
    occluded: bool,
    /// The window was occluded at some point since measuring started.
    occluded_while_ready: bool,
    typed: usize,
    next_at: Instant,
    seed: u64,
    pending: Option<Pending>,
    samples: Vec<Sample>,
    frames_before: u64,
}

impl InputLatencyRun {
    pub(super) fn new(target: usize) -> Self {
        let now = Instant::now();
        Self {
            target,
            started: now,
            ready: false,
            occluded: false,
            occluded_while_ready: false,
            typed: 0,
            next_at: now,
            seed: 0x9E37_79B9_7F4A_7C15,
            pending: None,
            samples: Vec::with_capacity(target),
            frames_before: 0,
        }
    }

    /// Follow the window's occlusion state. Read from `State::occluded`, the
    /// flag that stops drawing, which focus and key events clear as well.
    fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        self.occluded_while_ready |= occluded && self.ready;
    }

    /// Set once the window was hidden while measuring (or still is when
    /// measuring starts); the samples are then no latency figures.
    fn occlusion_error(&self) -> Option<&'static str> {
        (self.ready && (self.occluded || self.occluded_while_ready)).then_some(OCCLUDED)
    }

    /// Called from `about_to_wait`: wait for the echo child, then type the next key.
    pub(super) fn tick(&mut self, s: &mut State, waker: &Waker, now: Instant) -> Step {
        self.set_occluded(s.occluded);
        if let Some(e) = self.occlusion_error() {
            return Step::Done(Err(e.into()));
        }
        if !self.ready {
            if top_left(s) == Some(bench_input::READY_MARK) {
                self.ready = true;
                if let Some(e) = self.occlusion_error() {
                    return Step::Done(Err(e.into()));
                }
                // Let the first frames and glyph rasterization settle.
                self.next_at = now + bench_input::SETTLE_DELAY;
            } else if now.duration_since(self.started) > bench_input::READY_DEADLINE {
                return Step::Done(Err("the echo child never reported ready".into()));
            } else {
                return Step::Continue(Some(now + bench_input::READY_POLL));
            }
        }
        if let Some(p) = &self.pending {
            if now.duration_since(p.t_key) > bench_input::SAMPLE_DEADLINE {
                return Step::Done(Err(format!("no frame showed the echo of {:?} within {:?}", p.key as char, bench_input::SAMPLE_DEADLINE)));
            }
            return Step::Continue(Some(p.t_key + bench_input::SAMPLE_DEADLINE));
        }
        if now < self.next_at {
            return Step::Continue(Some(self.next_at));
        }
        let (key, press) = key_event(self.typed, true);
        let (_, release) = key_event(self.typed, false);
        self.typed += 1;
        let t_key = Instant::now();
        handle_key(s, &press, waker);
        let t_queued = Instant::now();
        handle_key(s, &release, waker);
        self.pending = Some(Pending { key, t_key, t_queued, t_seen: None });
        Step::Continue(Some(t_key + bench_input::SAMPLE_DEADLINE))
    }

    /// Called right before a draw: note when the echo first reached the grid.
    pub(super) fn before_render(&mut self, s: &State) {
        self.frames_before = s.renderer.frames_submitted();
        if let Some(p) = &mut self.pending
            && p.t_seen.is_none()
            && top_left(s) == Some(p.key)
        {
            p.t_seen = Some(Instant::now());
        }
    }

    /// Called right after a draw. A frame submitted after the echo was seen
    /// contains it: wait for the GPU and record the sample.
    pub(super) fn after_render(&mut self, s: &mut State) -> Option<Result<String, String>> {
        self.set_occluded(s.occluded);
        if let Some(e) = self.occlusion_error() {
            self.pending = None;
            return Some(Err(e.into()));
        }
        let p = self.pending.as_ref()?;
        let t_seen = p.t_seen?;
        if s.renderer.frames_submitted() == self.frames_before {
            // Nothing was drawn (no drawable, synchronized output): try again.
            s.window.request_redraw();
            return None;
        }
        let t_submit = Instant::now();
        if !s.renderer.wait_gpu_idle(bench_input::SAMPLE_DEADLINE) {
            self.pending = None;
            return Some(Err("the GPU did not complete a frame".into()));
        }
        let t_done = Instant::now();
        let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.0;
        let sample = Sample {
            input_ms: ms(p.t_key, p.t_queued),
            echo_ms: ms(p.t_queued, t_seen),
            render_ms: ms(t_seen, t_submit),
            gpu_ms: ms(t_submit, t_done),
        };
        self.pending = None;
        if self.typed > bench_input::WARMUP {
            self.samples.push(sample);
        }
        self.next_at = t_done + bench_input::next_gap(&mut self.seed);
        if self.samples.len() < self.target {
            return None;
        }
        let size = s.window.inner_size();
        let info = bench_input::RunInfo {
            width_px: size.width,
            height_px: size.height,
            scale_factor: s.window.scale_factor(),
            monitor_millihz: s.window.current_monitor().and_then(|m| m.refresh_rate_millihertz).unwrap_or(0),
            cpu_power: crate::platform::cpu_power_setting(),
        };
        Some(Ok(bench_input::report(&self.samples, &info)))
    }
}

/// `+bench-first-frame-child`: stamps the startup stages, then reports once
/// the GPU has finished the first submitted frame.
pub(super) struct FirstFrameRun {
    spawn_ns: u64,
    window_ns: Option<u64>,
}

impl FirstFrameRun {
    pub(super) fn new(spawn_ns: u64) -> Self {
        Self { spawn_ns, window_ns: None }
    }

    /// The first window exists (its renderer, fonts and PTY are set up).
    pub(super) fn window_created(&mut self) {
        self.window_ns = Some(bench_startup::mono_ns());
    }

    fn after_render(&mut self, s: &mut State) -> Option<Result<String, String>> {
        if s.renderer.frames_submitted() == 0 {
            return None;
        }
        let first_submit = bench_startup::mono_ns();
        if !s.renderer.wait_gpu_idle(bench_startup::GPU_DEADLINE) {
            return Some(Err("the GPU did not complete the first frame".into()));
        }
        let gpu_done = bench_startup::mono_ns();
        let stamps = bench_startup::Stamps {
            spawn: self.spawn_ns,
            main: bench_startup::main_ns(),
            window: self.window_ns.unwrap_or(first_submit),
            first_submit,
            gpu_done,
        };
        Some(Ok(bench_startup::Stages::from_stamps(&stamps).report_line()))
    }
}

/// The in-app benchmark this process runs, if any.
pub(super) enum GuiBench {
    InputLatency(InputLatencyRun),
    FirstFrame(FirstFrameRun),
    /// `+bench-pty-throughput-gui`: a normal app whose pane runs the stream
    /// child; the parent process times and closes it. `find` is kept in the
    /// find box.
    Throughput { find: Option<String> },
}

/// The benchmark this process runs. The default is a normal run, in which each
/// call below costs one check.
#[derive(Default)]
pub(super) struct BenchState {
    /// `+bench-ram`.
    pub(super) ram_mode: bool,
    pub(super) scroll_fps_run: Option<frame_metrics::ScrollRun>,
    pub(super) gui: Option<GuiBench>,
    /// A finished in-app benchmark's report, printed when the loop next idles.
    result: Option<Result<String, String>>,
}

impl BenchState {
    /// The benchmarks that are flags of a normal start.
    pub(super) fn from_flags(ram_mode: bool, scroll_fps: bool) -> Self {
        Self { ram_mode, scroll_fps_run: scroll_fps.then(frame_metrics::ScrollRun::new), ..Self::default() }
    }

    fn in_app(gui: GuiBench) -> Self {
        Self { gui: Some(gui), ..Self::default() }
    }

    /// A benchmark run: nothing may add work to what it measures.
    pub(super) fn is_active(&self) -> bool {
        self.ram_mode || self.gui.is_some() || self.scroll_fps_run.is_some()
    }

    /// Set up the first window. `true`: the benchmark took it over and the
    /// rest of a normal startup is skipped.
    pub(super) fn prepare_window(&mut self, s: &mut State) -> bool {
        if let Some(GuiBench::FirstFrame(run)) = &mut self.gui {
            run.window_created();
            platform::install_menu();
            s.window.request_redraw();
            return true;
        }

        if matches!(self.gui, Some(GuiBench::InputLatency(_) | GuiBench::Throughput { .. })) {
            s.window.set_title("Litty — benchmark");
            s.window.focus_window();
            platform::activate_app();
            if let Some(GuiBench::Throughput { find: Some(query) }) = &self.gui {
                s.search.open();
                s.search.append_str(query);
                search_ui::refresh_search(s);
            }
            s.window.request_redraw();
            return true;
        }

        if self.scroll_fps_run.is_some() {
            s.window.set_title("Litty — scroll FPS benchmark");
            s.window.focus_window();
            platform::activate_app();
            let pane = s.tabs[s.active].active_pane().unwrap();
            let mut g = pane.grid.lock();
            for line in 0..5000 {
                g.feed_local(&format!("{line:05}  Scroll rendering benchmark: alpha beta gamma 0123456789\r\n"));
            }
            g.scroll_display(2000);
            drop(g);
            let size = s.window.inner_size();
            let refresh = s.window.current_monitor().and_then(|m| m.refresh_rate_millihertz);
            outln!("{{\"benchmark\":\"scroll_swapchain\",\"width_px\":{},\"height_px\":{},\"scale_factor\":{},\"monitor_millihz\":{},{},\"custom_shaders\":{},\"warmup_ms\":1000,\"scenario_ms\":5000}}",
                size.width, size.height, s.window.scale_factor(), refresh.unwrap_or(0), crate::bench::cpu_power_json(), s.config.custom_shaders.len());
            s.renderer.start_frame_capture(s.occluded);
            self.scroll_fps_run = Some(frame_metrics::ScrollRun::new());
            s.window.request_redraw();
            return true;
        }
        false
    }

    /// Start of `about_to_wait`: print a finished report, or drive the scroll
    /// FPS run. `true` ends this wake-up.
    pub(super) fn before_wait(&mut self, event_loop: &LoopCtx, windows: &mut [State]) -> bool {
        if let Some(result) = self.result.take() {
            finish_gui_bench(event_loop, result);
            return true;
        }
        if let Some(run) = &mut self.scroll_fps_run {
            let now = std::time::Instant::now();
            let Some(s) = windows.first_mut() else { event_loop.exit(); return true };
            if now.duration_since(run.start) >= std::time::Duration::from_secs(5) {
                let (label, hz, _) = frame_metrics::ScrollRun::SCENARIOS[run.scenario];
                if let Some(report) = s.renderer.finish_frame_capture(label, hz) {
                    outln!("{report}");
                }
                run.scenario += 1;
                if run.scenario == frame_metrics::ScrollRun::SCENARIOS.len() {
                    event_loop.exit();
                    return true;
                }
                run.start = now;
                run.next = now;
                run.ticks = 0;
                s.renderer.start_frame_capture(s.occluded);
            }
            if run.due(now) {
                let (_, _, pixels) = frame_metrics::ScrollRun::SCENARIOS[run.scenario];
                if let Some(pane) = s.tabs[s.active].active_pane() {
                    let direction = if run.ticks % 240 < 120 { 1.0 } else { -1.0 };
                    pane.grid.lock().scroll_pixels(direction * pixels, s.renderer.cell_size().1 as f64);
                }
                s.window.request_redraw();
            }
            event_loop.set_flow(Flow::WaitUntil(run.next));
            return true;
        }
        false
    }

    /// Step a running input latency benchmark, which may move `deadline`
    /// earlier. `true` ends this wake-up.
    pub(super) fn step_latency(&mut self, event_loop: &LoopCtx, windows: &mut [State], waker: &Waker,
        now: Instant, deadline: &mut Option<Instant>) -> bool {
        if let Some(GuiBench::InputLatency(run)) = &mut self.gui {
            let Some(s) = windows.first_mut() else { event_loop.exit(); return true };
            match run.tick(s, waker, now) {
                Step::Continue(at) => {
                    if let Some(at) = at {
                        *deadline = Some(deadline.map_or(at, |d| d.min(at)));
                    }
                }
                Step::Done(result) => {
                    finish_gui_bench(event_loop, result);
                    return true;
                }
            }
        }
        false
    }

    /// Draw `s`, letting a running benchmark observe the frame. Every draw of a
    /// window goes through here (redraw requests and PTY wake-ups).
    pub(super) fn render_observed(&mut self, s: &mut State) {
        let done = match &mut self.gui {
            None | Some(GuiBench::Throughput { .. }) => {
                render_active(s);
                return;
            }
            Some(GuiBench::InputLatency(run)) => {
                run.before_render(s);
                render_active(s);
                run.after_render(s)
            }
            Some(GuiBench::FirstFrame(run)) => {
                render_active(s);
                run.after_render(s)
            }
        };
        if let Some(done) = done {
            self.gui = None;
            self.result = Some(done);
        }
    }
}

/// `+bench-ram`, once the first window is up: print its size, then drive the
/// scenarios from their own thread.
pub(super) fn start_ram_benchmark(s: &State, waker: &Waker) {
    // Display scale and a small screen still change what is measured.
    if let Some(pane) = s.tabs[s.active].active_pane() {
        let (cols, rows) = {
            let g = pane.grid.lock();
            (g.cols, g.rows)
        };
        let size = s.window.inner_size();
        outln!("RAM benchmark window: {cols}x{rows} grid, {}x{} px, scale factor {}",
            size.width, size.height, s.window.scale_factor());
    }
    crate::bench::run_ram_benchmark_thread(waker.proxy.clone());
}

/// `+bench-input-latency`: the first pane runs `echo_child` (argv) instead of a
/// shell; the app types `samples` keys into it and prints one JSON report line.
pub(crate) fn run_input_latency(samples: usize, echo_child: Vec<String>) {
    set_pane_program(echo_child);
    super::run_app(BenchState::in_app(GuiBench::InputLatency(InputLatencyRun::new(samples))), None, false);
}

/// `+bench-pty-throughput-gui`: the first pane runs `stream_child` (argv), which
/// writes one generated stream as fast as the app takes it.
pub(crate) fn run_throughput_gui(stream_child: Vec<String>, find: Option<String>) {
    set_pane_program(stream_child);
    super::run_app(BenchState::in_app(GuiBench::Throughput { find }), None, false);
}

/// `+bench-first-frame-child`: a normal startup (shell included, update check
/// skipped) that prints its stage times once the first frame is complete.
pub(crate) fn run_first_frame_child(spawn_ns: u64) {
    super::run_app(BenchState::in_app(GuiBench::FirstFrame(FirstFrameRun::new(spawn_ns))), None, false);
}

/// Print a benchmark's report line and stop the event loop; a failed run
/// prints why and exits with status 1 right away (dropping the PTY children).
fn finish_gui_bench(event_loop: &LoopCtx, result: Result<String, String>) {
    match result {
        Ok(line) => outln!("{line}"),
        Err(e) => {
            eprintln!("litty: benchmark failed: {e}");
            std::process::exit(1);
        }
    }
    event_loop.exit();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_keys_never_repeat_back_to_back() {
        for i in 0..20 {
            assert_ne!(key_event(i, true).0, key_event(i + 1, true).0);
        }
    }

    #[test]
    fn key_events_carry_matching_text_and_state() {
        let (byte, press) = key_event(1, true);
        assert_eq!(byte, b's');
        assert_eq!(press.text.as_deref(), Some("s"));
        assert_eq!(press.physical, PhysicalKey::Code(KeyCode::KeyS));
        assert!(press.pressed && !press.repeat);
        assert!(!key_event(1, false).1.pressed);
    }

    #[test]
    fn occlusion_fails_the_run_only_once_measuring_started() {
        let mut run = InputLatencyRun::new(5);
        run.set_occluded(true);
        assert_eq!(run.occlusion_error(), None, "covered while starting up: not measuring yet");
        run.ready = true;
        assert_eq!(run.occlusion_error(), Some(OCCLUDED), "still covered when measuring starts");

        let mut run = InputLatencyRun::new(5);
        run.set_occluded(true);
        run.set_occluded(false);
        run.ready = true;
        assert_eq!(run.occlusion_error(), None, "shown again before measuring");
        run.set_occluded(true);
        run.set_occluded(false);
        assert_eq!(run.occlusion_error(), Some(OCCLUDED), "a sample taken across a hidden spell is not a latency");
    }
}

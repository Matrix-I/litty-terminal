//! Window and event-loop coordination: one `State` per window, action dispatch,
//! mouse / keyboard / IME input.

mod activation;
#[cfg(all(test, target_os = "macos"))]
mod native_activation_test;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use native_activation_test::run as run_native_activation_test;
mod actions;
mod ai_bridge;
mod config_notice;
mod csd;
mod gui_bench;
mod history_ui;
mod ime;
mod image_release;
mod inspector;
mod keyboard;
mod pointer;
mod prewarm;
mod render_window;
mod resize_overlay;
mod search_ui;
mod state;
mod tab_anim;
mod tab_tearoff;
mod tabs;
mod terminal_io;
mod update_check;
mod user_event;
mod window;
mod window_event;
mod winch;

use crate::cli::outln;
use actions::run_action;
use ai_bridge::handle_ai_requests;
use state::State;
use tabs::confirm_close;
use tabs::end_tab_drag;
use terminal_io::handle_terminal_requests;
use tab_tearoff::{adopt_dropped_tab, follow_torn_window, restore_tab, set_pointer_from_screen, tab_bar_hit_x};
use tabs::drag_tab;
use window::create_window;
use window::create_window_for_tab;
use window::cursor_blinks;
use window::held_frame_deadline;
use window::reload_config;
use window::sync_all_tabs;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::render::frame_metrics;
use crate::{bench, update};
use crate::platform;
use crate::{AppEvent, Waker};

use crate::platform::gui::{EventHandler, Flow, LogicalPosition, LoopCtx, PhysicalPosition, WindowEvent, WindowId};


struct App {
    waker: Waker,
    activation: Option<platform::ActivationServer>,
    _notification_router: Option<platform::NotificationRouter>,
    startup_cwd: Option<String>,
    /// Started with `-e`: the caller waits for the program's status.
    exec_run: bool,
    /// One entry per window. Empty on macOS after the last window closes: the
    /// app stays in the Dock and a Dock click or menu action opens a new one.
    /// An `-e` run exits instead.
    windows: Vec<State>,
    /// Deletions of closed windows that are still to be reported.
    closed_searches: history_ui::ClosedSearches,
    bench_ram_mode: bool,
    scroll_fps_run: Option<frame_metrics::ScrollRun>,
    gui_bench: Option<gui_bench::GuiBench>,
    /// A finished in-app benchmark's report, printed when the loop next idles.
    gui_bench_result: Option<Result<String, String>>,
    /// Config problems the box showed last, in any window.
    shown_config_problems: config_notice::ShownProblems,
    /// Pending release of the heap that dropped images left behind.
    image_release: image_release::ImageRelease,
}

impl App {
    /// A benchmark run: nothing may add work to what it measures.
    fn is_benchmark(&self) -> bool {
        self.bench_ram_mode || self.gui_bench.is_some() || self.scroll_fps_run.is_some()
    }

    /// Show what the last config loads found wrong, once per set of problems.
    /// Not in a benchmark, whose every frame would draw the box.
    fn show_config_problems(&mut self) {
        if self.is_benchmark() {
            return;
        }
        // Every window loads the same file, so the last answer is the current one.
        let loaded = self.windows.iter_mut().filter_map(|s| s.config_problems.take()).last();
        let Some(problems) = loaded.filter(|p| self.shown_config_problems.changed(p)) else { return };
        let focused: Vec<bool> = self.windows.iter().map(|s| s.focused).collect();
        let target = config_notice::window_to_show(&focused);
        for (i, s) in self.windows.iter_mut().enumerate() {
            let closed = s.config_notice.clear();
            if Some(i) == target {
                s.config_notice.show(&problems);
            } else if !closed {
                continue;
            }
            s.renderer.invalidate();
            s.window.request_redraw();
        }
    }

    fn start_activation_service(&mut self) {
        if cfg!(any(target_os = "macos", target_os = "linux")) && self.activation.is_none() && !self.is_benchmark() {
            let proxy = self.waker.proxy.clone();
            let sink = Arc::new(move |request, reply| {
                if let Err(AppEvent::Activation { reply, .. }) = proxy.send_event(AppEvent::Activation { request, reply })
                    && reply.send(Err("application stopped".into())).is_err() {
                    eprintln!("litty: activation client disconnected");
                }
            });
            match platform::start_activation(sink) {
                Ok(server) => self.activation = Some(server),
                Err(error) => eprintln!("litty: activation service unavailable: {}", error.kind()),
            }
        }
    }

    fn window_mut(&mut self, id: WindowId) -> Option<&mut State> {
        self.windows.iter_mut().find(|s| s.window.id() == id)
    }

    /// Also called after each attempt to build a window: it loads the config
    /// and sets the process-wide colors, palette and limits, which older
    /// windows must not mix with the config they still hold. A window whose
    /// config is unchanged is left as it is.
    fn reload_all_windows(&mut self) {
        for s in &mut self.windows {
            reload_config(s);
        }
    }

    /// Open a fresh window with one tab in the home directory and bring it to the front.
    fn open_window(&mut self, event_loop: &LoopCtx) {
        let created = create_window(event_loop, &self.waker, None);
        self.reload_all_windows();
        match created {
            Ok(s) => {
                s.window.focus_window();
                platform::activate_app();
                s.window.request_redraw();
                self.windows.push(s);
                self.start_activation_service();
            }
            Err(e) => eprintln!("litty: failed to open window: {e}"),
        }
    }

    /// Open each tab dragged out of a tab bar in a window of its own. If the window
    /// cannot be created the tab goes back to the window it came from.
    fn open_torn_off_tabs(&mut self, event_loop: &LoopCtx) {
        let torn: Vec<_> = self.windows.iter_mut().filter_map(|s| s.requests.tear_off.take()).collect();
        for torn in torn {
            let from = torn.from;
            let mut pending = Some(torn);
            let created = create_window_for_tab(event_loop, &self.waker, &mut pending);
            self.reload_all_windows();
            match created {
                Ok(s) => {
                    // A drag still in progress moves the new window with the pointer.
                    let id = s.window.id();
                    s.window.request_redraw();
                    let dragging = self.window_mut(from)
                        .and_then(|origin| origin.pointer.tab_drag.as_mut())
                        .map(|drag| { drag.follow(id); true })
                        .unwrap_or(false);
                    if !dragging {
                        s.window.focus_window();
                        platform::activate_app();
                    }
                    self.windows.push(s);
                }
                Err(e) => {
                    eprintln!("litty: failed to open window for the dragged tab: {e}");
                    if let (Some(torn), Some(origin)) = (pending, self.window_mut(from)) {
                        restore_tab(origin, torn);
                        // The tab is back in its bar: the press must not tear it off again on release.
                        end_tab_drag(origin);
                    }
                }
            }
        }
    }

    /// Move each window whose tab is being dragged out under the pointer.
    fn move_torn_windows(&mut self) {
        for i in 0..self.windows.len() {
            let Some((target, position)) = self.windows[i].requests.move_torn.take() else { continue };
            if let Some(torn) = self.window_mut(target) {
                torn.window.set_outer_position_logical(position);
            }
        }
    }

    /// Carry on each tab drag whose pointer is delivered to a window that does not hold
    /// the tab: move the holder's drag, and merge a torn-off tab into a tab bar the
    /// pointer has entered.
    fn drive_dragged_tabs(&mut self) {
        let pings: Vec<_> = self.windows.iter_mut().filter_map(|s| s.requests.drag_ping.take().map(|at| (s.window.id(), at))).collect();
        for (owner, at) in pings {
            self.drive_dragged_tab(owner, at);
        }
    }

    fn drive_dragged_tab(&mut self, owner: WindowId, at: LogicalPosition<f64>) {
        let holder = self.window_mut(owner).and_then(|o| o.pointer.drag_holder).unwrap_or(owner);
        let Some(h) = self.window_mut(holder) else {
            // The holder was closed under the drag.
            if let Some(o) = self.window_mut(owner) {
                o.pointer.drag_holder = None;
            }
            return;
        };
        let Some(drag) = h.pointer.tab_drag.as_ref() else {
            if let Some(o) = self.window_mut(owner) {
                o.pointer.drag_holder = None;
            }
            return;
        };
        let (torn, detached) = (drag.follower(), drag.is_detached());
        if holder != owner {
            set_pointer_from_screen(h, at);
            if detached {
                follow_torn_window(h);
            } else {
                drag_tab(h);
            }
        }
        if let Some(torn) = torn {
            self.merge_into_tab_bar(owner, holder, torn, at);
        }
    }

    /// The tab of the torn-off window `torn`, held by the drag of `holder`, entered the tab
    /// bar of a window under the pointer `at`: move it there, close `torn`, and carry the
    /// drag on in that window, as in Chrome.
    fn merge_into_tab_bar(&mut self, owner: WindowId, holder: WindowId, torn: WindowId, at: LogicalPosition<f64>) {
        let target = self.windows.iter().find_map(|w| {
            (w.window.id() != torn).then(|| tab_bar_hit_x(w, at).map(|x| (w.window.id(), x))).flatten()
        });
        let (Some((target, x)), Some(torn_at)) = (target, self.windows.iter().position(|w| w.window.id() == torn)) else {
            return;
        };
        let mut emptied = self.windows.remove(torn_at);
        let Some(drag) = self.window_mut(holder).and_then(|h| h.pointer.tab_drag.take()) else {
            self.windows.insert(torn_at, emptied);
            return;
        };
        let held = drag.id();
        let Some(dest) = self.window_mut(target) else { return };
        let adopted = adopt_dropped_tab(dest, &mut emptied, x, held);
        if let Some((_, grab_col)) = adopted {
            dest.pointer.tab_drag = Some(drag.resume(grab_col));
            set_pointer_from_screen(dest, at);
            drag_tab(dest);
        }
        if let Some(o) = self.window_mut(owner) {
            o.pointer.drag_holder = (target != owner && adopted.is_some()).then_some(target);
        }
        // Dropping the emptied state closes its window; its shells live on in the target.
        self.closed_searches.keep(&mut emptied.history_search);
        emptied.renderer.shrink_drawables();
        drop(emptied);
        platform::release_free_memory();
    }

    /// The button of a drag held by another window was released: the tab slides into its slot.
    fn end_forwarded_drags(&mut self) {
        let holders: Vec<_> = self.windows.iter_mut().filter_map(|s| s.requests.drag_release.take()).collect();
        for holder in holders {
            if let Some(h) = self.window_mut(holder) {
                end_tab_drag(h);
                h.window.focus_window();
                platform::activate_app();
                h.window.request_redraw();
            }
        }
    }

    /// Report the history deletions of all windows, open or closed.
    fn report_deletions_at_exit(&mut self, bound: std::time::Duration, alert: impl FnMut(&str, &str)) {
        let open = self.windows.iter_mut().map(|s| &mut s.history_search);
        self.closed_searches.report_at_exit(open, bound, alert);
    }

    /// Apply what event handlers asked for: quit, open new windows, close emptied ones.
    fn process_window_requests(&mut self, event_loop: &LoopCtx) {
        if self.windows.iter_mut().any(|s| std::mem::take(&mut s.requests.reload_config)) {
            self.reload_all_windows();
        }
        if self.windows.iter_mut().any(|s| std::mem::take(&mut s.requests.quit)) {
            let config = &self.windows[0].config;
            let panes = self.windows.iter().flat_map(|s| s.tabs.iter().flat_map(|t| &t.panes));
            if confirm_close(config, panes, "Litty") {
                event_loop.exit();
                return;
            }
        }
        // (cwd, window to attach the new one to as a native tab, position to cascade from)
        let mut requests = Vec::new();
        for s in &mut self.windows {
            let new_window = std::mem::take(&mut s.requests.new_window);
            let native_tab = std::mem::take(&mut s.requests.native_tab);
            if new_window || native_tab {
                let cwd = s.tabs.get_mut(s.active).and_then(|t| t.active_pane_mut()?.cwd());
                let from = (!native_tab && s.window.is_visible() != Some(false))
                    .then(|| s.window.outer_position().ok().map(|p| (p, s.window.scale_factor())))
                    .flatten();
                requests.push((cwd, native_tab.then(|| s.window.id()), from));
            }
        }
        for (cwd, parent, from) in requests {
            let created = create_window(event_loop, &self.waker, cwd.as_deref());
            self.reload_all_windows();
            match created {
                Ok(s) => {
                    if let Some(p) = parent.and_then(|id| self.windows.iter().find(|w| w.window.id() == id)) {
                        platform::add_tabbed_window(&p.window, &s.window);
                    }
                    // Every new window opens centered: cascade it down-right from the
                    // one it was opened from so it does not hide exactly behind it.
                    if let Some((pos, scale)) = from {
                        let step = (28.0 * scale).round() as i32;
                        s.window.set_outer_position(PhysicalPosition::new(pos.x + step, pos.y + step));
                    }
                    s.window.focus_window();
                    platform::activate_app();
                    s.window.request_redraw();
                    self.windows.push(s);
                }
                Err(e) => eprintln!("litty: failed to open window: {e}"),
            }
        }

        self.drive_dragged_tabs();
        self.open_torn_off_tabs(event_loop);
        self.move_torn_windows();
        self.end_forwarded_drags();

        while let Some(pos) = self.windows.iter().position(|s| s.requests.close) {
            if exits_on_close(self.windows.len(), self.exec_run, cfg!(target_os = "macos"), self.bench_ram_mode) {
                event_loop.exit();
                return;
            }
            // Dropping the state closes the window and hangs up its shells. On
            // macOS the last window goes too, releasing its renderer, glyph atlas
            // and pipelines while the app waits in the Dock.
            let mut s = self.windows.remove(pos);
            if s.secure_input && s.focused {
                platform::set_secure_input(false);
            }
            self.closed_searches.keep(&mut s.history_search);
            s.renderer.shrink_drawables();
            drop(s);
            if self.windows.is_empty() {
                crate::render::atlas::release_shared_glyph_caches();
            }
            platform::release_free_memory();
        }
    }
}

/// Whether closing one of `open` windows ends the app: only the last one, and
/// where the app would stay without windows only for an `-e` run, whose caller
/// waits for the program's status. It stays in the macOS Dock, and in
/// `+bench-ram`, which measures the app with no window on Linux too.
fn exits_on_close(open: usize, exec_run: bool, has_dock: bool, bench_ram: bool) -> bool {
    open == 1 && (exec_run || !(has_dock || bench_ram))
}

impl EventHandler<AppEvent> for App {
    fn exiting(&mut self) {
        self.report_deletions_at_exit(history_ui::DELETION_EXIT_WAIT, platform::alert);
    }

    fn cycle_started(&mut self, timer_fired: bool) {
        if timer_fired {
            for s in self.windows.iter().filter(|s| !s.tabs.is_empty() && !s.occluded) {
                s.window.request_redraw();
            }
        }
    }

    fn resumed(&mut self, event_loop: &LoopCtx) {
        if !self.windows.is_empty() {
            return;
        }
        let initial = match self.startup_cwd.as_deref() {
            Some(cwd) => window::create_activation_window(event_loop, &self.waker, cwd),
            None => create_window(event_loop, &self.waker, None),
        };
        let state = match initial {
            Ok(state) => state,
            Err(error) if crate::terminal::pty::is_program_exec_failure(&error) => {
                eprintln!("litty: cannot run the -e program: {error}");
                std::process::exit(126);
            }
            Err(error) => { eprintln!("litty: cannot create initial window: {error}"); std::process::exit(1); }
        };
        self.windows.push(state);

        if let Some(gui_bench::GuiBench::FirstFrame(run)) = &mut self.gui_bench {
            run.window_created();
            platform::install_menu();
            self.windows[0].window.request_redraw();
            return;
        }

        if matches!(self.gui_bench, Some(gui_bench::GuiBench::InputLatency(_) | gui_bench::GuiBench::Throughput { .. })) {
            let s = &mut self.windows[0];
            s.window.set_title("Litty — benchmark");
            s.window.focus_window();
            platform::activate_app();
            if let Some(gui_bench::GuiBench::Throughput { find: Some(query) }) = &self.gui_bench {
                s.search.open();
                s.search.append_str(query);
                search_ui::refresh_search(s);
            }
            s.window.request_redraw();
            return;
        }

        if self.scroll_fps_run.is_some() {
            let s = &mut self.windows[0];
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
            return;
        }

        self.start_activation_service();
        platform::register_reopen_handler(crate::event::platform_sink(self.waker.proxy.clone()));
        platform::install_menu();
        // Once per process, not per window: the icon stays set. A RAM run skips
        // it so it measures what bundled users get (their Dock reads Litty.icns).
        if !self.bench_ram_mode {
            platform::set_dock_icon();
        }

        if platform::startup_is_notification() {
            // A notification relaunch opens a fresh window just like a normal
            // launch. Live stale-pane clicks still only use on_activation.
            self.windows[0].window.focus_window();
            platform::activate_app();
        } else {
            // Notification launches previously skipped automatic updates; keep
            // that path free of new update/network side effects.
            let cfg = &self.windows[0].config;
            update::check_on_startup(cfg.auto_update, cfg.auto_update_channel);
        }

        platform::release_free_memory();

        if self.bench_ram_mode {
            // Display scale and a small screen still change what is measured.
            let s = &self.windows[0];
            if let Some(pane) = s.tabs[s.active].active_pane() {
                let (cols, rows) = {
                    let g = pane.grid.lock();
                    (g.cols, g.rows)
                };
                let size = s.window.inner_size();
                outln!("RAM benchmark window: {cols}x{rows} grid, {}x{} px, scale factor {}",
                    size.width, size.height, s.window.scale_factor());
            }
            bench::run_ram_benchmark_thread(self.waker.proxy.clone());
        }
    }

    fn user_event(&mut self, event_loop: &LoopCtx, event: AppEvent) {
        match event {
            AppEvent::AiStatus {pane_id,generation,text} => {
                for s in &mut self.windows {
                    if let Some(ai)=s.ai.get_mut(&pane_id).filter(|a|a.generation==generation && a.busy) {
                        ai.status=text;
                        handle_ai_requests(s,&self.waker);
                        s.window.request_redraw();
                        break;
                    }
                }
            }
            AppEvent::AiResult {pane_id,generation,outcome} => {
                for s in &mut self.windows {
                    if let Some(ai)=s.ai.get_mut(&pane_id).filter(|a|a.generation==generation && a.busy) {
                        ai.accept_result(generation,*outcome);
                        handle_ai_requests(s,&self.waker);
                        s.window.request_redraw();
                        break;
                    }
                }
            }
            AppEvent::Activation { request, reply } => self.on_activation(event_loop, request, reply),
            AppEvent::WakeUp => {
                self.waker.rearm();
                self.closed_searches.poll();
                for s in &mut self.windows {
                    let visible_rows = s.renderer.history_popup_geometry(&s.history_search.view(), s.bands()).map_or(10, |g| g.4);
                    s.history_search.poll(visible_rows);
                    handle_terminal_requests(s, self.activation.as_ref().map(|server| server.origin()));
                    handle_ai_requests(s, &self.waker);
                    // An occluded window draws again once it is shown (`Occluded(false)`);
                    // one that may not draw yet (Wayland frame pacing) asks for a redraw.
                    if !s.tabs.is_empty() && !s.occluded && s.window.may_redraw() {
                        gui_bench::render_observed(s, &mut self.gui_bench, &mut self.gui_bench_result);
                    }
                }
            }
            AppEvent::ChildExit { pane, exec_code } => self.on_child_exit(event_loop, pane, exec_code),
            AppEvent::Menu(action, true) if !action.repeats_while_held() => {}
            AppEvent::Menu(action, _) if self.windows.is_empty() => self.run_windowless_action(event_loop, action),
            AppEvent::Menu(action, _) => {
                // The focused window, else the first one.
                let target = self.windows.iter().position(|s| s.focused).unwrap_or(0);
                let waker = self.waker.clone();
                if let Some(s) = self.windows.get_mut(target) {
                    run_action(s, action, &waker);
                }
                self.process_window_requests(event_loop);
            }
            AppEvent::SystemAppearance { dark } => window::switch_system_appearance(&mut self.windows, dark),
            AppEvent::Reopen => self.on_reopen(event_loop),
            AppEvent::UpdateCheckResult(result) => self.on_update_check_result(result),
            AppEvent::UpdateInstallResult(result) => {
                update::finish_install();
                platform::close_progress_dialog();
                match result {
                    Ok(new_ver) => {
                        platform::alert(
                            "Update Complete",
                            &format!(
                                "Litty has been successfully updated to v{new_ver}!\n\nPlease restart Litty to apply changes."
                            ),
                        );
                    }
                    Err(err) => {
                        platform::alert("Update Failed", &format!("Failed to install update:\n{err}"));
                    }
                }
            }
            AppEvent::BenchAction(cmd) => self.on_bench_action(event_loop, cmd),
        }
    }

    fn window_event(&mut self, event_loop: &LoopCtx, id: WindowId, event: WindowEvent) {
        self.handle_window_event(id, event);
        self.process_window_requests(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &LoopCtx) {
        if let Some(result) = self.gui_bench_result.take() {
            finish_gui_bench(event_loop, result);
            return;
        }
        if let Some(run) = &mut self.scroll_fps_run {
            let now = std::time::Instant::now();
            let Some(s) = self.windows.first_mut() else { event_loop.exit(); return };
            if now.duration_since(run.start) >= std::time::Duration::from_secs(5) {
                let (label, hz, _) = frame_metrics::ScrollRun::SCENARIOS[run.scenario];
                if let Some(report) = s.renderer.finish_frame_capture(label, hz) {
                    outln!("{report}");
                }
                run.scenario += 1;
                if run.scenario == frame_metrics::ScrollRun::SCENARIOS.len() {
                    event_loop.exit();
                    return;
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
            return;
        }
        // The find box follows streaming output even while wake-ups keep
        // the loop polling (ISSUE-039).
        let now = std::time::Instant::now();
        let mut search_due: Option<std::time::Instant> = None;
        for s in self.windows.iter_mut().filter(|s| !s.occluded) {
            if let Some(at) = search_ui::refresh_search_on_output(s, now) {
                search_due = Some(search_due.map_or(at, |d| d.min(at)));
            }
        }
        // Size labels hide on time even while output keeps the loop polling
        // (the early return below skips the per-window deadlines).
        for s in &mut self.windows {
            if s.resize_overlay.take_due(now) {
                s.renderer.invalidate();
                s.window.request_redraw();
            }
        }
        // Seen before the early return below, so that images dropped while output
        // keeps the loop polling put the release off.
        self.image_release.dropped(crate::terminal::graphics::take_dropped_bytes(), now);
        if self.image_release.take_due(now) {
            platform::release_free_memory();
        }
        self.show_config_problems();
        if self.waker.is_queued() {
            event_loop.set_flow(Flow::Poll);
            return;
        }
        let mut deadline: Option<std::time::Instant> = search_due;
        if let Some(gui_bench::GuiBench::InputLatency(run)) = &mut self.gui_bench {
            let Some(s) = self.windows.first_mut() else { event_loop.exit(); return };
            match run.tick(s, &self.waker, now) {
                gui_bench::Step::Continue(at) => {
                    if let Some(at) = at {
                        deadline = Some(deadline.map_or(at, |d| d.min(at)));
                    }
                }
                gui_bench::Step::Done(result) => {
                    finish_gui_bench(event_loop, result);
                    return;
                }
            }
        }
        for s in &mut self.windows {
            if let Some(next_prune) = s.renderer.prune_idle_images(now) {
                deadline = Some(deadline.map_or(next_prune, |d| d.min(next_prune)));
            }
            if s.background_resize.take_due(now) {
                sync_all_tabs(s);
            }
            if let Some(settle) = s.background_resize.deadline() {
                deadline = Some(deadline.map_or(settle, |d| d.min(settle)));
            }
            if let Some(panes) = s.winch.take_due(now) {
                for pane in s.tabs.iter().flat_map(|t| &t.panes).filter(|p| panes.contains(&p.id)) {
                    pane.pty.resignal_winch();
                }
            }
            if let Some(settle) = s.winch.deadline() {
                deadline = Some(deadline.map_or(settle, |d| d.min(settle)));
            }
            // Wake to hide the size labels (hidden above, before the early return).
            if let Some(hide) = s.resize_overlay.deadline() {
                deadline = Some(deadline.map_or(hide, |d| d.min(hide)));
            }
            if let Some(sync) = held_frame_deadline(s.sync_pending, s.occluded, now) {
                deadline = Some(deadline.map_or(sync, |d| d.min(sync)));
            }
            if s.occluded { continue; }
            // An animated custom shader: about 60 frames per second.
            let always = s.config.custom_shader_animation == Some(true);
            if !s.tabs.is_empty() && s.renderer.animating() && (s.focused || always) {
                let frame = now + std::time::Duration::from_millis(16);
                deadline = Some(deadline.map_or(frame, |d| d.min(frame)));
            }
            // Kitty animations on screen: wake for their next frame.
            if crate::terminal::graphics::any_animation() {
                let panes = s.tabs.get(s.active).into_iter().flat_map(|t| &t.panes);
                if let Some(next) = panes.filter_map(|p| p.grid.lock().next_image_frame(now)).min() {
                    deadline = Some(deadline.map_or(next, |d| d.min(next)));
                }
            }
            if !s.tabs.is_empty() && s.focused && cursor_blinks(s) {
                let elapsed_ms = s.cursor_blink_epoch.elapsed().as_millis();
                let next_boundary_ms = ((elapsed_ms / 500) + 1) * 500;
                let blink = now + std::time::Duration::from_millis((next_boundary_ms - elapsed_ms) as u64);
                deadline = Some(deadline.map_or(blink, |d| d.min(blink)));
            }
        }
        if let Some(release) = self.image_release.deadline() {
            deadline = Some(deadline.map_or(release, |d| d.min(release)));
        }
        event_loop.set_flow(deadline.map_or(Flow::Wait, Flow::WaitUntil));
    }
}

pub(crate) fn run(bench_ram_mode: bool, scroll_fps: bool) {
    run_app(bench_ram_mode, scroll_fps.then(frame_metrics::ScrollRun::new), None, None, false);
}

/// `litty -e`: a normal start whose first pane runs `program` with `argv`
/// in `cwd` instead of the shell. Returns the status to exit with: the
/// program's exit code (137 when it had to be killed after letting go of
/// its terminal), else 0 when the user ended it.
pub(crate) fn run_exec(program: std::path::PathBuf, argv: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>) -> i32 {
    window::set_first_pane_command(window::FirstPaneCommand { program, argv, cwd });
    run_app(false, None, None, None, true);
    window::exec_exit_code()
}

/// `+bench-input-latency`: the first pane runs `echo_child` (argv) instead of a
/// shell; the app types `samples` keys into it and prints one JSON report line.
pub(crate) fn run_input_latency(samples: usize, echo_child: Vec<String>) {
    gui_bench::set_pane_program(echo_child);
    run_app(false, None, Some(gui_bench::GuiBench::InputLatency(gui_bench::InputLatencyRun::new(samples))), None, false);
}

/// `+bench-pty-throughput-gui`: the first pane runs `stream_child` (argv), which
/// writes one generated stream as fast as the app takes it.
pub(crate) fn run_throughput_gui(stream_child: Vec<String>, find: Option<String>) {
    gui_bench::set_pane_program(stream_child);
    run_app(false, None, Some(gui_bench::GuiBench::Throughput { find }), None, false);
}

/// `+bench-first-frame-child`: a normal startup (shell included, update check
/// skipped) that prints its stage times once the first frame is complete.
pub(crate) fn run_first_frame_child(spawn_ns: u64) {
    run_app(false, None, Some(gui_bench::GuiBench::FirstFrame(gui_bench::FirstFrameRun::new(spawn_ns))), None, false);
}

/// Every GUI run: start the window-independent setup, then the event loop.
fn run_app(bench_ram_mode: bool, scroll_fps_run: Option<frame_metrics::ScrollRun>, gui_bench: Option<gui_bench::GuiBench>, startup_cwd: Option<String>, exec_run: bool) {
    prewarm::start();
    crate::platform::gui::run(|proxy| App {
        waker: Waker { proxy, queued: Arc::new(AtomicBool::new(false)) },
        activation: None,
        _notification_router: if cfg!(any(target_os = "macos", target_os = "linux")) && !bench_ram_mode && gui_bench.is_none() && scroll_fps_run.is_none() {
            match platform::start_notification_router() {
                Ok(router) => Some(router),
                Err(error) => { eprintln!("litty: notification router unavailable: {}", error.kind()); None }
            }
        } else { None },
        startup_cwd,
        exec_run,
        windows: Vec::new(),
        closed_searches: Default::default(),
        bench_ram_mode,
        scroll_fps_run,
        gui_bench,
        gui_bench_result: None,
        shown_config_problems: Default::default(),
        image_release: Default::default(),
    });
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
mod latency_benchmarks;

/// Client dispatch precedes AppKit, prewarm workers and PTY creation.
pub(crate) fn run_reuse() -> std::io::Result<()> {
    let cwd = std::env::current_dir()?;
    let cwd = cwd.to_str().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "reuse directory must be UTF-8"))?;
    if !platform::reuse_window(cwd)? {
        run_app(false, None, None, Some(cwd.to_owned()), false);
    }
    Ok(())
}

#[cfg(test)]
mod wake_up_tests {
    use super::*;
    // `App` reaches release_free_memory, which calls mi_collect even with the
    // test counting allocator.
    #[cfg(target_os = "macos")]
    use mimalloc as _;

    /// An app without windows, and what is sent to its event loop.
    fn app() -> (App, std::sync::mpsc::Receiver<AppEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        #[cfg(target_os = "macos")]
        let proxy = crate::platform::gui::EventProxy::from_native(tx);
        // No loop to wake: the write to the invalid descriptor fails.
        #[cfg(target_os = "linux")]
        let proxy = crate::platform::gui::EventProxy::from_native_linux(tx, -1);
        let app = App {
            waker: Waker::new(proxy), activation: None, _notification_router: None,
            startup_cwd: None, exec_run: false, windows: Vec::new(), closed_searches: Default::default(), bench_ram_mode: false,
            scroll_fps_run: None, gui_bench: None, gui_bench_result: None,
            shown_config_problems: Default::default(),
            image_release: Default::default(),
        };
        (app, rx)
    }

    fn wake_ups(rx: &std::sync::mpsc::Receiver<AppEvent>) -> usize {
        rx.try_iter().filter(|event| matches!(event, AppEvent::WakeUp)).count()
    }

    /// What puts a closed window's search there is covered by the
    /// `native_activation` target (macOS).
    #[test]
    fn a_wake_up_reports_the_deletions_of_closed_windows() {
        #[cfg(target_os = "macos")]
        let native = crate::platform::macos::native::app::NativeLoopCtx::new();
        #[cfg(target_os = "macos")]
        let ctx = LoopCtx::from_native(&native);
        #[cfg(target_os = "linux")]
        let native = crate::platform::linux::native::app::NativeLoopCtx::new(-1);
        #[cfg(target_os = "linux")]
        let ctx = LoopCtx::from_native_linux(&native);
        let (mut app, _rx) = app();
        let dir = std::env::temp_dir().join(format!("litty_closed_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut search, go, wakes) = history_ui::search_with_pending_deletion(&dir.join(".zsh_history"));
        app.closed_searches.keep(&mut search);

        app.user_event(&ctx, AppEvent::WakeUp);
        assert!(!app.closed_searches.is_empty(), "the deletion is still pending");
        go.send(()).unwrap();
        wakes.recv().unwrap();
        app.user_event(&ctx, AppEvent::WakeUp);
        assert!(app.closed_searches.is_empty(), "its result was not read");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The redraw of a real window is covered by the `native_activation`
    /// target (macOS); this is the part both platforms can run.
    #[test]
    fn only_a_handled_wake_up_lets_the_next_one_queue() {
        #[cfg(target_os = "macos")]
        let native = crate::platform::macos::native::app::NativeLoopCtx::new();
        #[cfg(target_os = "macos")]
        let ctx = LoopCtx::from_native(&native);
        #[cfg(target_os = "linux")]
        let native = crate::platform::linux::native::app::NativeLoopCtx::new(-1);
        #[cfg(target_os = "linux")]
        let ctx = LoopCtx::from_native_linux(&native);
        let (mut app, rx) = app();

        app.waker.wake();
        app.window_event(&ctx, WindowId::from_raw(1), WindowEvent::RedrawRequested);
        app.waker.wake();
        assert!(app.waker.is_queued());
        assert_eq!(wake_ups(&rx), 1, "a redraw must not let a second one queue");

        app.user_event(&ctx, AppEvent::WakeUp);
        assert!(!app.waker.is_queued());
        app.waker.wake();
        assert_eq!(wake_ups(&rx), 1, "output after a handled wake-up queues the next");
    }
}

#[cfg(test)]
mod last_window_tests {
    use super::exits_on_close;

    #[test]
    fn an_exec_run_ends_with_its_last_window_even_where_the_app_stays_in_the_dock() {
        assert!(exits_on_close(1, true, true, false), "-e run, last window");
        assert!(!exits_on_close(2, true, true, false), "-e run, another window still open");
    }

    #[test]
    fn a_normal_run_waits_in_the_dock_where_there_is_one() {
        assert!(!exits_on_close(1, false, true, false));
        assert!(exits_on_close(1, false, false, false), "no Dock to wait in");
        assert!(!exits_on_close(2, false, false, false));
    }

    #[test]
    fn a_ram_benchmark_outlives_its_last_window_without_a_dock() {
        assert!(!exits_on_close(1, false, false, true));
    }
}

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

pub(crate) use gui_bench::{run_first_frame_child, run_input_latency, run_throughput_gui};

use actions::run_action;
use ai_bridge::{end_overdue_waits, handle_ai_requests};
use gui_bench::BenchState;
use state::State;
use tabs::confirm_close;
use tabs::end_tab_drag;
use terminal_io::handle_terminal_requests;
use tab_tearoff::{adopt_dropped_tab, follow_torn_window, restore_tab, set_pointer_from_screen, tab_bar_hit_x};
use tabs::drag_tab;
use crate::render::postfx::load_deadline;
use window::create_window;
use window::create_window_for_tab;
use window::cursor_blinks;
use window::{frame_deadline, held_frame_deadline, take_due_frame};
use window::reload_config;
use window::sync_all_tabs;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::update;
use crate::platform;
use crate::{AppEvent, Waker};

use crate::platform::gui::{EventHandler, Flow, LogicalPosition, LoopCtx, PhysicalPosition, WindowEvent, WindowId};


/// Title of the box shown when a window did not open.
const WINDOW_FAILED: &str = "Could not open a window";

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
    /// The benchmark this process runs; inactive in a normal run.
    bench: BenchState,
    /// Config problems the box showed last, in any window.
    shown_config_problems: config_notice::ShownProblems,
    /// Pending release of the heap that dropped images left behind.
    image_release: image_release::ImageRelease,
    /// When to release the heap that closed panes left behind.
    pane_release: Option<std::time::Instant>,
}

/// Wait after a pane's reader ended before its memory is released: the thread
/// must be gone, as mimalloc keeps what a live thread freed, and the panes of a
/// closed tab or window, whose readers end together, share one release.
const PANE_RELEASE_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

impl App {
    /// Show what the last config loads found wrong, once per set of problems.
    /// Not in a benchmark, whose every frame would draw the box.
    fn show_config_problems(&mut self) {
        if self.bench.is_active() {
            return;
        }
        let loaded = config_notice::merged(self.windows.iter_mut().filter_map(|s| s.config_problems.take()));
        let Some(problems) = loaded.filter(|p| self.shown_config_problems.changed(p)) else { return };
        let focused: Vec<bool> = self.windows.iter().map(|s| s.focused).collect();
        let target = config_notice::window_to_show(&focused);
        for (i, s) in self.windows.iter_mut().enumerate() {
            let closed = s.config_notice.clear_problems();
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
        if cfg!(any(target_os = "macos", target_os = "linux")) && self.activation.is_none() && !self.bench.is_active() {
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

    /// Tell why a window did not open: in the window that `asked` for it, else in
    /// the one a config box would go to. Without any window, with `alert`, as
    /// someone who starts Litty from the Dock or a launcher never sees stderr.
    fn report_window_failure(&mut self, asked: Option<WindowId>, error: &std::io::Error, alert: impl FnOnce(&str, &str)) {
        let focused: Vec<bool> = self.windows.iter().map(|s| s.focused).collect();
        let target = asked
            .and_then(|id| self.windows.iter().position(|s| s.window.id() == id))
            .or_else(|| config_notice::window_to_show(&focused));
        match target {
            Some(i) => self.windows[i].report_failure(WINDOW_FAILED, error),
            None => {
                eprintln!("litty: {WINDOW_FAILED}: {error}");
                self.alert_window_failure(error, alert);
            }
        }
    }

    /// Tell with `alert` that no window opened. Not in an `-e` run or a
    /// benchmark: whoever waits for those reads stderr, and a dialog would keep
    /// them waiting.
    fn alert_window_failure(&self, error: &std::io::Error, alert: impl FnOnce(&str, &str)) {
        if !self.exec_run && !self.bench.is_active() {
            alert(WINDOW_FAILED, &error.to_string());
        }
    }

    /// Also called after each attempt to build a window: it loads the config
    /// and sets the process-wide colors, palette and limits, which older
    /// windows must not mix with the config they still hold. A window whose
    /// config and shader files are unchanged is left as it is. The shaders of all
    /// of them must load by `shaders_by`, which such a new window shares.
    fn reload_all_windows(&mut self, shaders_by: std::time::Instant) {
        for s in &mut self.windows {
            reload_config(s, shaders_by);
        }
    }

    /// Open a fresh window with one tab in the home directory and bring it to the front.
    fn open_window(&mut self, event_loop: &LoopCtx) {
        let shaders_by = load_deadline();
        let created = create_window(event_loop, &self.waker, None, shaders_by);
        self.reload_all_windows(shaders_by);
        match created {
            Ok(s) => {
                s.window.focus_window();
                platform::activate_app();
                s.window.request_redraw();
                self.windows.push(s);
                self.start_activation_service();
            }
            Err(e) => self.report_window_failure(None, &e, platform::alert),
        }
    }

    /// Open each tab dragged out of a tab bar in a window of its own. If the window
    /// cannot be created the tab goes back to the window it came from.
    fn open_torn_off_tabs(&mut self, event_loop: &LoopCtx) {
        let torn: Vec<_> = self.windows.iter_mut().filter_map(|s| s.requests.tear_off.take()).collect();
        let shaders_by = load_deadline();
        for torn in torn {
            let from = torn.from;
            let mut pending = Some(torn);
            let created = create_window_for_tab(event_loop, &self.waker, &mut pending, shaders_by);
            self.reload_all_windows(shaders_by);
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
                    let Some(origin) = self.window_mut(from) else {
                        self.report_window_failure(None, &e, platform::alert);
                        continue;
                    };
                    origin.report_failure(WINDOW_FAILED, &e);
                    if let Some(torn) = pending {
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
            // Once per reload, so that the windows share one new attempt.
            crate::render::postfx::retry_failures();
            self.reload_all_windows(load_deadline());
        }
        if self.windows.iter_mut().any(|s| std::mem::take(&mut s.requests.quit)) {
            let config = &self.windows[0].config;
            let panes = self.windows.iter().flat_map(|s| s.tabs.iter().flat_map(|t| &t.panes));
            if confirm_close(config, panes, "Litty") {
                event_loop.exit();
                return;
            }
        }
        // (asking window, cwd, whether to attach the new one to it as a native tab, position to cascade from)
        let mut requests = Vec::new();
        for s in &mut self.windows {
            let new_window = std::mem::take(&mut s.requests.new_window);
            let native_tab = std::mem::take(&mut s.requests.native_tab);
            if new_window || native_tab {
                let cwd = s.tabs.get_mut(s.active).and_then(|t| t.active_pane_mut()?.cwd());
                let from = (!native_tab && s.window.is_visible() != Some(false))
                    .then(|| s.window.outer_position().ok().map(|p| (p, s.window.scale_factor())))
                    .flatten();
                requests.push((s.window.id(), cwd, native_tab, from));
            }
        }
        let shaders_by = load_deadline();
        for (asking, cwd, native_tab, from) in requests {
            let created = create_window(event_loop, &self.waker, cwd.as_deref(), shaders_by);
            self.reload_all_windows(shaders_by);
            match created {
                Ok(s) => {
                    if native_tab && let Some(p) = self.windows.iter().find(|w| w.window.id() == asking) {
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
                Err(e) => self.report_window_failure(Some(asking), &e, platform::alert),
            }
        }

        self.drive_dragged_tabs();
        self.open_torn_off_tabs(event_loop);
        self.move_torn_windows();
        self.end_forwarded_drags();

        while let Some(pos) = self.windows.iter().position(|s| s.requests.close) {
            if exits_on_close(self.windows.len(), self.exec_run, cfg!(target_os = "macos"), self.bench.ram_mode) {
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
                crate::render::shader_builds::release_shared_pipelines();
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
            let now = std::time::Instant::now();
            for s in &mut self.windows {
                take_due_frame(&mut s.held_frame_due, now);
                take_due_frame(&mut s.shader_due, now);
            }
        }
    }

    fn resumed(&mut self, event_loop: &LoopCtx) {
        if !self.windows.is_empty() {
            return;
        }
        let initial = match self.startup_cwd.as_deref() {
            Some(cwd) => window::create_activation_window(event_loop, &self.waker, cwd, load_deadline()),
            None => create_window(event_loop, &self.waker, None, load_deadline()),
        };
        let state = match initial {
            Ok(state) => state,
            Err(error) if crate::terminal::pty::is_program_exec_failure(&error) => {
                eprintln!("litty: cannot run the -e program: {error}");
                std::process::exit(126);
            }
            Err(error) => {
                eprintln!("litty: cannot create initial window: {error}");
                self.alert_window_failure(&error, platform::alert);
                std::process::exit(1);
            }
        };
        self.windows.push(state);

        if self.bench.prepare_window(&mut self.windows[0]) {
            return;
        }

        self.start_activation_service();
        platform::register_reopen_handler(crate::event::platform_sink(self.waker.proxy.clone()));
        platform::install_menu();
        // Once per process, not per window: the icon stays set. A RAM run skips
        // it so it measures what bundled users get (their Dock reads Litty.icns).
        if !self.bench.ram_mode {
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

        if self.bench.ram_mode {
            gui_bench::start_ram_benchmark(&self.windows[0], &self.waker);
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
                        self.bench.render_observed(s);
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
                    ime::finish_composition(s);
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
        if self.bench.before_wait(event_loop, &mut self.windows) {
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
        if self.pane_release.take_if(|at| *at <= now).is_some() {
            platform::release_free_memory();
        }
        self.show_config_problems();
        if self.waker.is_queued() {
            event_loop.set_flow(Flow::Poll);
            return;
        }
        let mut deadline: Option<std::time::Instant> = search_due;
        if self.bench.step_latency(event_loop, &mut self.windows, &self.waker, now, &mut deadline) {
            return;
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
            if let Some(sync) = held_frame_deadline(&mut s.held_frame_due, s.sync_pending, s.occluded, now) {
                deadline = Some(deadline.map_or(sync, |d| d.min(sync)));
            }
            // An AI request stops waiting for a prompt that does not come.
            if let Some(until) = end_overdue_waits(s, &self.waker, now) {
                deadline = Some(deadline.map_or(until, |d| d.min(until)));
            }
            if s.occluded { continue; }
            // An animated custom shader: about 60 frames per second.
            let always = s.config.custom_shader_animation == Some(true);
            let shading = !s.tabs.is_empty() && s.renderer.animating() && (s.focused || always);
            if let Some(frame) = frame_deadline(&mut s.shader_due, shading, now) {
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
        for release in self.image_release.deadline().into_iter().chain(self.pane_release) {
            deadline = Some(deadline.map_or(release, |d| d.min(release)));
        }
        event_loop.set_flow(deadline.map_or(Flow::Wait, Flow::WaitUntil));
    }
}

pub(crate) fn run(bench_ram_mode: bool, scroll_fps: bool) {
    run_app(BenchState::from_flags(bench_ram_mode, scroll_fps), None, false);
}

/// `litty -e`: a normal start whose first pane runs `program` with `argv`
/// in `cwd` instead of the shell. Returns the status to exit with: the
/// program's exit code (137 when it had to be killed after letting go of
/// its terminal), else 0 when the user ended it.
pub(crate) fn run_exec(program: std::path::PathBuf, argv: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>) -> i32 {
    window::set_first_pane_command(window::FirstPaneCommand { program, argv, cwd });
    run_app(BenchState::default(), None, true);
    window::exec_exit_code()
}

/// Every GUI run: start the window-independent setup, then the event loop.
fn run_app(bench: BenchState, startup_cwd: Option<String>, exec_run: bool) {
    prewarm::start();
    crate::platform::gui::run(|proxy| App {
        waker: Waker { proxy, queued: Arc::new(AtomicBool::new(false)) },
        activation: None,
        _notification_router: if cfg!(any(target_os = "macos", target_os = "linux")) && !bench.is_active() {
            match platform::start_notification_router() {
                Ok(router) => Some(router),
                Err(error) => { eprintln!("litty: notification router unavailable: {}", error.kind()); None }
            }
        } else { None },
        startup_cwd,
        exec_run,
        windows: Vec::new(),
        closed_searches: Default::default(),
        bench,
        shown_config_problems: Default::default(),
        image_release: Default::default(),
        pane_release: None,
    });
}

#[cfg(test)]
mod latency_benchmarks;

/// Client dispatch precedes AppKit, prewarm workers and PTY creation.
pub(crate) fn run_reuse() -> std::io::Result<()> {
    let cwd = std::env::current_dir()?;
    let cwd = cwd.to_str().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "reuse directory must be UTF-8"))?;
    if !platform::reuse_window(cwd)? {
        run_app(BenchState::default(), Some(cwd.to_owned()), false);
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
            startup_cwd: None, exec_run: false, windows: Vec::new(), closed_searches: Default::default(),
            bench: Default::default(),
            shown_config_problems: Default::default(),
            image_release: Default::default(),
            pane_release: None,
        };
        (app, rx)
    }

    /// The window that shows the box is covered by `native_activation` (macOS).
    #[test]
    fn a_window_that_fails_to_open_without_any_window_is_told_in_a_dialog() {
        let (mut app, _rx) = app();
        let error = std::io::Error::other("no memory");
        let mut alerts = Vec::new();
        app.report_window_failure(None, &error, |title, text| alerts.push(format!("{title}: {text}")));
        assert_eq!(alerts, ["Could not open a window: no memory"]);

        // Whoever waits for `-e` reads stderr, and a dialog would keep it waiting.
        app.exec_run = true;
        app.report_window_failure(None, &error, |_, _| panic!("a dialog in an -e run"));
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

    /// What closing a pane frees is held by its reader until that has ended.
    #[test]
    fn the_end_of_closed_panes_readers_releases_their_memory_once() {
        #[cfg(target_os = "macos")]
        let native = crate::platform::macos::native::app::NativeLoopCtx::new();
        #[cfg(target_os = "macos")]
        let ctx = LoopCtx::from_native(&native);
        #[cfg(target_os = "linux")]
        let native = crate::platform::linux::native::app::NativeLoopCtx::new(-1);
        #[cfg(target_os = "linux")]
        let ctx = LoopCtx::from_native_linux(&native);
        let (mut app, _rx) = app();
        app.about_to_wait(&ctx);
        assert_eq!(app.pane_release, None, "an idle app does not wake up");

        let closed = std::time::Instant::now();
        for pane in [1, 2, 3] {
            app.user_event(&ctx, AppEvent::ChildExit { pane, exec_code: None });
        }
        assert!(app.pane_release.is_some_and(|at| at >= closed + PANE_RELEASE_DELAY), "no release after the readers ended");
        app.pane_release = Some(closed);
        app.about_to_wait(&ctx);
        assert_eq!(app.pane_release, None, "the release repeats");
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

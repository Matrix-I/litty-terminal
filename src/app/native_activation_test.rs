//! Main-thread integration fixture; only the OS launch-classification boundary
//! is injected. Menu dispatch, window creation, PTY and activation are real.
use super::*;
use crate::render::{frame_metrics, postfx, shader_builds};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use crate::input::{Key, KeyCode, KeyInput, KeyLocation, NamedKey, PhysicalKey};
use crate::keymap::Mods;
use crate::platform::gui::{ButtonState, MouseButton, PhysicalPosition, PhysicalSize};

#[path = "native_input_test.rs"]
mod native_input_test;

struct Lifecycle {
    app: App,
    endpoint: Option<PathBuf>,
}

impl Lifecycle {
    fn assert_benchmarks_do_not_advertise(&mut self) {
        self.app.bench.ram_mode = true;
        self.app.start_activation_service();
        assert!(self.app.activation.is_none(), "RAM benchmark advertised activation");
        self.app.bench.ram_mode = false;
        self.app.bench.scroll_fps_run = Some(frame_metrics::ScrollRun::new());
        self.app.start_activation_service();
        assert!(self.app.activation.is_none(), "scroll benchmark advertised activation");
        self.app.bench.scroll_fps_run = None;
        for benchmark in [
            gui_bench::GuiBench::FirstFrame(gui_bench::FirstFrameRun::new(0)),
            gui_bench::GuiBench::InputLatency(gui_bench::InputLatencyRun::new(1)),
            gui_bench::GuiBench::Throughput { find: None },
        ] {
            self.app.bench.gui = Some(benchmark);
            self.app.start_activation_service();
            assert!(self.app.activation.is_none(), "GUI benchmark advertised activation");
        }
        self.app.bench.gui = None;
    }

    /// Deliver one admitted request to the app as the activation worker would.
    fn activate(&mut self, ctx: &LoopCtx, id: [u8; 16], action: platform::activation::ActivationAction)
        -> platform::activation::ActivationReply {
        let origin = self.app.activation.as_ref().expect("activation service").origin().to_owned();
        let session_hex = origin.rsplit('-').next().expect("origin session");
        let mut session = [0; 16];
        for (i, byte) in session.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&session_hex[i * 2..i * 2 + 2], 16).expect("session hex");
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.app.user_event(ctx, AppEvent::Activation {
            request: platform::activation::ActivationRequest {
                id, session,
                // This already-admitted fixture request must not expire mid-assertion.
                expires_ns: u64::MAX,
                action,
            }, reply,
        });
        result.try_recv().expect("activation acknowledgement")
    }

    /// Output while a `WakeUp` is queued is that one's to render. A redraw in
    /// between must not let a second one queue: each adds a render per loop
    /// cycle, so keys lag while a pane streams output.
    fn assert_a_redraw_leaves_the_queued_wake_up_alone(&mut self, ctx: &LoopCtx) {
        let (tx, sent) = mpsc::channel();
        let probe = Waker::new(platform::gui::EventProxy::from_native(tx));
        let real = std::mem::replace(&mut self.app.waker, probe);
        let wake_ups = || sent.try_iter().filter(|event| matches!(event, AppEvent::WakeUp)).count();
        let s = &mut self.app.windows[0];
        s.occluded = false;
        assert!(s.window.may_redraw(), "the redraw would be refused");
        let id = s.window.id();

        self.app.waker.wake();
        for _ in 0..3 {
            self.app.window_event(ctx, id, WindowEvent::RedrawRequested);
            self.app.waker.wake();
        }
        assert_eq!(wake_ups(), 1, "redraws let more wake-ups queue");

        self.app.user_event(ctx, AppEvent::WakeUp);
        self.app.waker.wake();
        assert_eq!(wake_ups(), 1, "output after a handled wake-up queues the next");
        self.app.waker = real;
    }

    /// A click on a pane in a hidden tab selects that tab and pane, clears a
    /// zoom on another pane and the bell, and refreshes the window title.
    fn assert_pane_activation_reveals_hidden_tab(&mut self, ctx: &LoopCtx) {
        use platform::{MenuCommand, PlatformEvent};
        let target = self.app.windows[0].tabs[0].active_pane().expect("first tab pane").id;
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.user_event(ctx, PlatformEvent::Menu(MenuCommand::SplitRight, false).into());
        let s = &mut self.app.windows[0];
        assert_eq!(s.tabs[0].panes.len(), 2, "split did not add a pane");
        assert_ne!(s.tabs[0].active_pane_id, target);
        tabs::toggle_split_zoom(s);
        assert!(s.tabs[0].zoomed_pane_id.is_some_and(|id| id != target));
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.user_event(ctx, PlatformEvent::Menu(MenuCommand::NewTab, false).into());
        let s = &mut self.app.windows[0];
        // A render titles the window after the newly active tab.
        window::refresh_tab_titles(s);
        assert_eq!((s.tabs.len(), s.active, s.titled_tab), (2, 1, 1), "new tab is not the titled active tab");
        s.tabs[0].bell = true;

        let result = self.activate(ctx, [2; 16], platform::activation::ActivationAction::Pane(target));
        assert_eq!(result, Ok(()));
        let s = &self.app.windows[0];
        assert_eq!(s.active, 0, "hidden tab was not selected");
        assert_eq!(s.tabs[0].active_pane_id, target, "clicked pane was not selected");
        assert_eq!(s.tabs[0].zoomed_pane_id, None, "zoom on another pane hides the clicked pane");
        assert!(!s.tabs[0].bell, "bell marker survived selecting the tab");
        assert_eq!(s.titled_tab, 0, "window title still names the previously active tab");

        self.assert_a_redraw_leaves_the_queued_wake_up_alone(ctx);

        let windows = self.app.windows.len();
        let missing = format!("/tmp/litty-missing-{}", std::process::id());
        let result = self.activate(ctx, [3; 16], platform::activation::ActivationAction::NewWindow(missing));
        assert!(result.is_err(), "missing directory must be an explicit error");
        assert_eq!(self.app.windows.len(), windows, "missing directory must not open a fallback window");
    }
}

impl EventHandler<AppEvent> for Lifecycle {
    fn exiting(&mut self) {
        LIFECYCLE_EXITED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    fn cycle_started(&mut self, _: bool) {}
    fn resumed(&mut self, ctx: &LoopCtx) {
        window::assert_hidpi_config_size_reaches_the_window(ctx);
        self.assert_benchmarks_do_not_advertise();
        // A stable real PTY child avoids executing the user's interactive shell.
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.resumed(ctx);
        assert_eq!(self.app.windows.len(), 1, "notification cold launch must create one fresh window");
        // AppKit reports no focus to a window that opens behind another app, so
        // one that starts as focused would blink its cursor until clicked.
        assert!(!self.app.windows[0].focused, "a new window claims the focus before reporting it");
        let pane = self.app.windows[0].tabs[0].active_pane().expect("cold-start pane");
        let stale_id = pane.id;
        assert!(pane.pty.pid > 0);
        // SAFETY: signal zero checks existence without sending a signal.
        assert_eq!(unsafe { libc::kill(pane.pty.pid, 0) }, 0, "cold-start PTY is not alive");
        let origin = self.app.activation.as_ref().expect("cold-start service").origin().to_owned();
        self.app.resumed(ctx);
        assert_eq!(self.app.windows.len(), 1, "repeated resume duplicated the cold window");
        self.app.windows.clear();

        let result = self.activate(ctx, [1; 16], platform::activation::ActivationAction::Pane(stale_id));
        assert_eq!(result, Ok(()), "stale-pane acknowledgement");
        assert!(self.app.windows.is_empty(), "stale pane click created a replacement window");
        let cold_endpoint = registry()
            .join(origin).join("s");
        self.app.activation.take();
        assert!(!cold_endpoint.exists(), "cold service endpoint survived shutdown");

        // Retain coverage of the windowless menu starting a missing service.
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.user_event(ctx, platform::PlatformEvent::Menu(platform::MenuCommand::NewWindow, false).into());
        assert_eq!(self.app.windows.len(), 1, "windowless menu did not create a window");
        let pane = self.app.windows[0].tabs[0].active_pane().expect("real pane");
        assert!(pane.pty.pid > 0);
        // SAFETY: signal zero checks existence without sending a signal.
        assert_eq!(unsafe { libc::kill(pane.pty.pid, 0) }, 0, "PTY child is not alive");
        self.assert_pane_activation_reveals_hidden_tab(ctx);
        let service = self.app.activation.as_ref().expect("menu window did not start activation service");
        // Inspect only this process's endpoint; never discover or reuse another
        // user's running instance during an integration test.
        let endpoint = registry()
            .join(service.origin()).join("s");
        assert!(std::fs::symlink_metadata(&endpoint).expect("advertised endpoint").file_type().is_socket());
        let origin = service.origin().to_owned();
        self.app.start_activation_service();
        assert_eq!(self.app.activation.as_ref().unwrap().origin(), origin, "service restarted");
        self.endpoint = Some(endpoint);
        ctx.exit();
    }
    fn user_event(&mut self, _: &LoopCtx, _: AppEvent) {}
    fn window_event(&mut self, _: &LoopCtx, _: WindowId, _: WindowEvent) {}
    fn about_to_wait(&mut self, _: &LoopCtx) {}
}

/// A cleared screen with `line` typed at the prompt of a shell that reported
/// `init`.
fn yo_line(init: &str, line: &str) -> String {
    format!("\x1b[2J\x1b[H\x1b]778;t0k;{init}\x07\x1b]133;A\x07P> \x1b]778;t0k;prompt\x07\x1b]133;B\x07{line}")
}

/// `feed_local` sets the entered line aside, as Litty's own text does not end it.
fn shell_sends(grid: &parking_lot::Mutex<crate::terminal::grid::Grid>, bytes: &str) {
    let (mut grid, mut parser) = (grid.lock(), vte::Parser::new());
    for byte in bytes.bytes() {
        grid.feed_byte(&mut parser, byte);
    }
}

#[path = "native_tabs_test.rs"]
mod native_tabs_test;

/// The box of config problems through the app's own entry points: a real
/// window, its frames, key events and reloads.
struct ConfigBox {
    app: App,
    home: PathBuf,
}

impl ConfigBox {
    fn write_config(&self, text: &str) {
        std::fs::write(self.home.join(".litty/config"), format!("auto-update = off\n{text}")).expect("write the config");
    }

    /// Save `text` as the config and reload it as the reload shortcut does.
    fn reload(&mut self, ctx: &LoopCtx, text: &str) {
        self.write_config(text);
        self.app.windows[0].requests.reload_config = true;
        self.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
        self.app.about_to_wait(ctx);
    }

    fn open_window(&mut self, ctx: &LoopCtx) {
        self.app.user_event(ctx, platform::PlatformEvent::Menu(platform::MenuCommand::NewWindow, false).into());
        self.app.about_to_wait(ctx);
    }

    /// The foreground and font size each window draws with.
    fn looks(&self) -> Vec<(u32, f32)> {
        self.app.windows.iter().map(|s| (s.config.foreground, s.font_pt)).collect()
    }

    /// The colors and scrollback are process-wide, so no window may keep an
    /// older config than the one a new window loaded.
    fn assert_a_new_window_brings_the_older_ones_up_to_date(&mut self, ctx: &LoopCtx) {
        const OLD: u32 = 0x1111_1100;
        const NEW: u32 = 0x2222_2200;
        self.app.windows.truncate(1);
        self.reload(ctx, "foreground = 111111\nfont-size = 14\n");
        self.open_window(ctx);
        window::zoom(&mut self.app.windows[0], 2.0);
        self.open_window(ctx);
        assert_eq!(self.looks(), [(OLD, 16.0), (OLD, 14.0), (OLD, 14.0)], "an unchanged config touched the older windows");

        // Saved, but no window has had a reason to read it yet.
        self.app.windows.truncate(2);
        self.write_config("foreground = 222222\nfont-size = 20\n");
        self.open_window(ctx);
        assert_eq!(self.looks(), [(NEW, 20.0); 3], "older windows kept the old config");

        self.reload(ctx, "foreground = 222222\nfont-size = 100\n");
        assert_eq!(self.looks(), [(NEW, 72.0); 3], "a reload did not clamp the font size");

        // A tab torn off follows the config, saved while its old window had it.
        self.app.windows.truncate(1);
        self.open_second_tab(ctx);
        self.write_config("foreground = 222222\nfont-size = 20\n");
        self.tear_off_second_tab(ctx);
        assert_eq!(self.looks(), [(NEW, 20.0); 2], "the torn-off tab kept the old font size");

        // A zoomed one keeps its zoom.
        self.app.windows.truncate(1);
        self.open_second_tab(ctx);
        window::zoom(&mut self.app.windows[0], 2.0);
        self.tear_off_second_tab(ctx);
        assert_eq!(self.looks(), [(NEW, 22.0); 2], "the torn-off tab lost its zoom");
    }

    /// A reload finds a font installed since, also when it changes no setting
    /// or none of the font's, and keeps the window's zoom.
    fn assert_a_reload_finds_an_installed_font(&mut self, ctx: &LoopCtx) {
        self.app.windows.truncate(1);
        let font = self.home.join("later.ttf");
        let config = format!("font-family = {}\nfont-size = 20\n", font.display());
        self.reload(ctx, &config);
        window::zoom(&mut self.app.windows[0], 2.0);
        for text in [config.clone(), format!("{config}foreground = 333333\n")] {
            // The font is gone again: back to the fallback.
            self.reload(ctx, &config);
            let fallback = self.app.windows[0].renderer.cell_size();
            std::fs::copy("/System/Library/Fonts/Supplemental/Arial.ttf", &font).expect("install a font");
            self.reload(ctx, &text);
            let s = &self.app.windows[0];
            assert_ne!(s.renderer.cell_size(), fallback, "the reload kept the fallback font");
            assert_eq!(s.font_pt, 22.0, "the installed font reset the zoom");
            assert!(window::installed_fonts(s).is_none(), "the next reload would load it again");
            std::fs::remove_file(&font).expect("remove the font");
        }
    }

    fn open_second_tab(&mut self, ctx: &LoopCtx) {
        let waker = self.app.waker.clone();
        self.app.windows[0].config.macos_native_tabs = false;
        run_action(&mut self.app.windows[0], crate::keymap::Action::NewTab, &waker);
        self.app.about_to_wait(ctx);
        assert_eq!(self.app.windows[0].tabs.len(), 2);
        // The tab strip must be drawn before the pointer can grab a tab in it.
        self.draw(ctx);
    }

    /// `close` closes the last window while a deletion made there is pending: its
    /// outcome must still be waited for, and read once it is there.
    fn assert_a_closed_window_leaves_its_deletion(&mut self, ctx: &LoopCtx, how: &str, close: impl FnOnce(&mut Self)) {
        let histfile = self.home.join(".zsh_history");
        let (search, go, wakes) = history_ui::search_with_pending_deletion(&histfile);
        let windows = self.app.windows.len();
        self.app.windows[windows - 1].history_search = search;
        close(self);
        assert_eq!(self.app.windows.len(), windows - 1, "{how}: the window is still open");
        assert!(!self.app.closed_searches.is_empty(), "{how}: nobody waits for the deletion");
        go.send(()).expect("the worker waits");
        wakes.recv().expect("the deletion has a result");
        self.app.user_event(ctx, AppEvent::WakeUp);
        assert!(self.app.closed_searches.is_empty(), "{how}: the result was not read");
        assert_eq!(std::fs::read(&histfile).expect("history file"), b"pwd\n", "{how}");
    }

    /// Quitting waits for a deletion made in a window that is still open.
    fn assert_quitting_waits_for_a_windows_deletion(&mut self) {
        let histfile = self.home.join(".zsh_history");
        let (search, go, _wakes) = history_ui::search_with_pending_deletion(&histfile);
        self.app.windows[0].history_search = search;
        let worker = std::thread::spawn(move || go.send(()));
        let mut reports = Vec::new();
        self.app.report_deletions_at_exit(Duration::from_secs(10), |_, text| reports.push(text.to_string()));
        worker.join().expect("releaser").expect("the worker waits");
        assert_eq!(reports, Vec::<String>::new());
        assert_eq!(std::fs::read(&histfile).expect("history file"), b"pwd\n", "quit did not wait");
    }

    fn assert_closed_windows_leave_their_deletions(&mut self, ctx: &LoopCtx) {
        self.app.windows.truncate(1);
        self.open_window(ctx);
        self.assert_a_closed_window_leaves_its_deletion(ctx, "closed", |this| {
            this.app.windows[1].requests.close = true;
            this.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
        });

        // Torn off and, with the button still down, dragged back into the tab bar.
        self.open_second_tab(ctx);
        let bar = self.drag_second_tab_out(ctx);
        self.assert_a_closed_window_leaves_its_deletion(ctx, "merged", |this| {
            this.send(ctx, WindowEvent::CursorMoved(bar));
            this.app.about_to_wait(ctx);
        });
        assert_eq!(self.app.windows[0].tabs.len(), 2, "the tab did not come back");
        self.release(ctx);
    }

    /// Enter waits for a frame of the list a reload brought to the open popup.
    fn assert_a_reloaded_history_list_is_drawn_before_it_is_used(&mut self, ctx: &LoopCtx) {
        let histfile = self.home.join(".bash_history");
        let (search, _wakes) = history_ui::search_with_pending_reload(&histfile, "one\ntwo\n", "one\n");
        self.app.windows[0].history_search = search;
        self.draw(ctx);
        self.app.windows[0].history_search.poll(5);
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert!(self.app.windows[0].history_search.is_open, "Enter ran an entry no frame has shown");
        self.draw(ctx);
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert!(!self.app.windows[0].history_search.is_open, "Enter is still ignored after a frame");
    }

    /// A held delete key on a full queue is silent, a new press is not.
    fn assert_a_held_delete_key_is_told_from_a_press(&mut self, ctx: &LoopCtx) {
        let (search, _pending) = history_ui::search_with_full_queue();
        self.app.windows[0].history_search = search;
        self.send(ctx, WindowEvent::ModifiersChanged(Mods { ctrl: true, ..Default::default() }));
        history_ui::take_alerts_for_test();
        let alerts = |this: &mut Self, repeat| {
            this.press(ctx, Key::Character("d".into()), repeat);
            history_ui::take_alerts_for_test().len()
        };
        assert_eq!(alerts(self, false), 1, "a press");
        assert_eq!(alerts(self, true), 0, "a repeat");
        self.send(ctx, WindowEvent::KeyHeldSinceFocus(PhysicalKey::Unidentified(0)));
        assert_eq!(alerts(self, false), 0, "held since before the focus");
        self.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
        self.app.windows[0].history_search.close();
    }

    /// `draw`, also while the reader holds frames back: the echo of what a test
    /// ran can arrive right after a resize.
    fn draw_held(&mut self, ctx: &LoopCtx) {
        loop {
            for pane in &self.app.windows[0].tabs[0].panes { pane.grid.lock().holding_redraw = false; }
            self.draw(ctx);
            if !self.app.windows[0].sync_pending { return; }
        }
    }

    /// Size window 0 to `rows` rows of cells, bands included, and draw it.
    fn set_rows(&mut self, ctx: &LoopCtx, rows: usize) {
        let s = &self.app.windows[0];
        let (_, bottom) = s.renderer.cell_origin_px(rows - s.bands(), 0, s.bands());
        let width = s.window.inner_size().width;
        self.send(ctx, WindowEvent::Resized(PhysicalSize::new(width, bottom.ceil() as u32 + 8)));
        self.draw_held(ctx);
    }

    /// The selection stays in view when the window becomes lower, and Enter runs
    /// no reloaded command that the inspector covers.
    fn assert_the_history_selection_is_seen_in_a_low_window(&mut self, ctx: &LoopCtx) {
        let size = self.app.windows[0].window.inner_size();
        let histfile = self.home.join(".bash_history");
        // Longer than the popup, so any inspector covers a part.
        let list: String = (0..40).map(|i| format!("echo {i} {}\n", "x".repeat(300))).collect();
        let (search, _wakes) = history_ui::search_with_pending_reload(&histfile, &list, &list);
        self.app.windows[0].history_search = search;
        self.set_rows(ctx, 30);
        self.press(ctx, Key::Named(NamedKey::End), false);
        self.draw_held(ctx);
        self.set_rows(ctx, 14);
        let s = &self.app.windows[0];
        let view = s.history_search.view();
        let (.., visible_rows) = s.renderer.history_popup_geometry(&view, s.bands()).expect("popup fits");
        assert_eq!((view.selected, view.scroll_offset), (39, 40 - visible_rows), "the selection is out of view");

        self.app.windows[0].inspector.shown = true;
        self.app.windows[0].history_search.poll(visible_rows);
        self.draw_held(ctx);
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert!(self.app.windows[0].history_search.is_open, "Enter ran an entry under the inspector");
        self.app.windows[0].inspector.shown = false;
        self.draw_held(ctx);
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert!(!self.app.windows[0].history_search.is_open, "Enter is still ignored without the inspector");
        self.send(ctx, WindowEvent::Resized(size));
        self.draw_held(ctx);
    }

    /// Click the left button on a cell of window 0; `row` counts the bands.
    fn click(&mut self, ctx: &LoopCtx, row: usize, col: usize) {
        let s = &self.app.windows[0];
        let (x, y) = s.renderer.cell_origin_px(row - s.bands(), col, s.bands());
        self.send(ctx, WindowEvent::CursorMoved(PhysicalPosition::new(x + 2.0, y + 2.0)));
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.send(ctx, WindowEvent::MouseInput { state, button: MouseButton::Left });
        }
    }

    /// The double click that runs a history entry is over: the next click is the
    /// first one in the pane.
    fn assert_a_double_click_in_the_history_ends_there(&mut self, ctx: &LoopCtx) {
        let histfile = self.home.join(".bash_history");
        let (search, _wakes) = history_ui::search_with_pending_reload(&histfile, "one\ntwo\n", "one\ntwo\n");
        let s = &mut self.app.windows[0];
        s.history_search = search;
        s.history_search.poll(5);
        self.draw_held(ctx);
        let s = &self.app.windows[0];
        let (x0, y0, ..) = s.renderer.history_popup_geometry(&s.history_search.view(), s.bands()).expect("popup fits");
        let (row, col) = (y0 + 3, x0 + 4);
        let pane_row = row - s.bands();
        self.click(ctx, row, col);
        self.draw_held(ctx);
        let pointer = &mut self.app.windows[0].pointer;
        // The last click in the pane was on the same row. However slow this run
        // is, the second click is a quick one.
        pointer.last_click_cell = Some((pane_row, col));
        pointer.click_count = 1;
        pointer.last_click_time = Some(std::time::Instant::now() + Duration::from_secs(3600));
        self.click(ctx, row, col);
        assert!(!self.app.windows[0].history_search.is_open, "the double click did not run the entry");
        self.click(ctx, row, col);
        let pointer = &self.app.windows[0].pointer;
        assert_eq!(pointer.last_click_cell, Some((pane_row, col)), "the click did not reach the pane");
        assert_eq!(pointer.click_count, 1, "the clicks in the popup count in the pane");
    }

    /// Drag the second tab far below the tab bar, as the pointer does.
    fn tear_off_second_tab(&mut self, ctx: &LoopCtx) {
        self.drag_second_tab_out(ctx);
        self.release(ctx);
        assert_eq!(self.app.windows.len(), 2, "no tab was torn off");
    }

    fn release(&mut self, ctx: &LoopCtx) {
        self.send(ctx, WindowEvent::MouseInput { state: ButtonState::Released, button: MouseButton::Left });
        self.app.about_to_wait(ctx);
    }

    /// The first half of `tear_off_second_tab`, with the button still down.
    /// Returns where in the tab bar the drag began.
    fn drag_second_tab_out(&mut self, ctx: &LoopCtx) -> PhysicalPosition<f64> {
        let renderer = &self.app.windows[0].renderer;
        let x = f64::from(self.app.windows[0].window.inner_size().width) * 0.75;
        let bar = renderer.chrome_height();
        let below = bar + 10.0 * f64::from(renderer.cell_size().1);
        let start = PhysicalPosition::new(x, bar * 0.75);
        self.send(ctx, WindowEvent::CursorMoved(start));
        self.send(ctx, WindowEvent::MouseInput { state: ButtonState::Pressed, button: MouseButton::Left });
        self.send(ctx, WindowEvent::CursorMoved(PhysicalPosition::new(x, below)));
        start
    }

    fn send(&mut self, ctx: &LoopCtx, event: WindowEvent) {
        let id = self.app.windows[0].window.id();
        self.app.window_event(ctx, id, event);
    }

    fn draw(&mut self, ctx: &LoopCtx) {
        self.app.windows[0].occluded = false;
        self.send(ctx, WindowEvent::RedrawRequested);
    }

    fn press(&mut self, ctx: &LoopCtx, logical: Key, repeat: bool) {
        let text = match &logical {
            Key::Character(c) => Some(c.clone()),
            _ => None,
        };
        self.send(ctx, WindowEvent::Key(KeyInput {
            unshifted: logical.clone(),
            logical,
            physical: PhysicalKey::Unidentified(0),
            location: KeyLocation::Standard,
            text,
            pressed: true,
            repeat,
            composed: false,
            layout_c: None,
        }));
    }

    fn type_char(&mut self, ctx: &LoopCtx, c: &str) {
        self.press(ctx, Key::Character(c.into()), false);
    }

    fn active_pane(&self) -> (u64, std::sync::Arc<parking_lot::Mutex<crate::terminal::grid::Grid>>) {
        let s = &self.app.windows[0];
        let pane = s.tabs[s.active].active_pane().expect("pane");
        // The token that the marks of these tests carry.
        pane.grid.lock().ai.set_token("t0k");
        (pane.id, pane.grid.clone())
    }

    fn ai(&mut self, pane: u64) -> &mut crate::ai::PaneState {
        self.app.windows[0].ai.entry(pane).or_default()
    }

    /// The event loop ends a wait whose time is over, seen window or not.
    fn assert_an_overdue_ai_wait_ends(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        // With a wake-up queued the loop polls and ends nothing: none is here.
        let probe = Waker::new(platform::gui::EventProxy::from_native(mpsc::channel().0));
        let real = std::mem::replace(&mut self.app.waker, probe);
        for occluded in [false, true] {
            let epoch = grid.lock().prompt_epoch;
            let ai = self.ai(pane);
            ai.busy = true;
            ai.repaint_epoch = Some(epoch);
            ai.wait_until = Some(std::time::Instant::now());
            ai.result = Some(crate::ai::Outcome {
                session: Default::default(), command: None, text: "answer".into(), error: false, literal: false,
            });
            self.app.windows[0].occluded = occluded;
            self.app.about_to_wait(ctx);
            assert!(!self.ai(pane).busy, "the wait did not end, occluded: {occluded}");
        }
        self.app.windows[0].occluded = false;
        self.app.waker = real;
    }

    fn ctrl_c(&mut self, ctx: &LoopCtx) {
        self.send(ctx, WindowEvent::ModifiersChanged(Mods { ctrl: true, ..Default::default() }));
        self.type_char(ctx, "c");
        self.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
    }

    /// The bytes, in hex, that the active pane's program is sent while `act`
    /// runs: a program that records them takes its place meanwhile.
    fn bytes_sent(&mut self, act: impl FnOnce(&mut Self)) -> String {
        let fifo = self.home.join("sent");
        if !fifo.exists() {
            let path = std::ffi::CString::new(fifo.to_str().expect("UTF-8 path")).expect("no NUL");
            // SAFETY: `path` is a valid C string for the call.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0, "{}", std::io::Error::last_os_error());
        }
        // Reads until the "Z" that ends the recording.
        let script = r#"stty raw -echo; printf ready > "$1"; got=
            while c=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'); [ "$c" != 5a ]; do got=$got$c; done
            printf '%s.' "$got" > "$1""#;
        let args = ["sh", "-c", script, "sh", fifo.to_str().expect("UTF-8 path")];
        let mut pty = crate::terminal::pty::Pty::spawn_program("/bin/sh", &args, &[], (80, 24), (8, 16)).expect("spawn sh");
        // `act` may select another pane, or tear this one off.
        let id = self.active_pane().0;
        fn pane(test: &mut ConfigBox, id: u64) -> &mut crate::Pane {
            test.app.windows.iter_mut().flat_map(|s| &mut s.tabs).find_map(|t| t.pane_mut(id)).expect("pane")
        }
        let swap = |test: &mut Self, pty: &mut crate::terminal::pty::Pty| std::mem::swap(&mut pane(test, id).pty, pty);
        swap(self, &mut pty);
        assert_eq!(std::fs::read_to_string(&fifo).expect("recorder"), "ready");
        act(self);
        pane(self, id).pty.write(b"Z").expect("end the recording");
        // The "." keeps the record from being empty: macOS can leave the reader
        // of a FIFO blocked when its writer closes without writing.
        let mut sent = std::fs::read_to_string(&fifo).expect("recorded bytes");
        assert_eq!(sent.pop(), Some('.'), "recorded bytes");
        swap(self, &mut pty);
        sent
    }

    /// An Enter without modifiers takes a `yo` line over whatever it encodes
    /// to, and so does every other one that the shell gets as a return.
    fn assert_every_return_takes_a_yo_line_over(&mut self, ctx: &LoopCtx) {
        use crate::input::KeyLocation::{Numpad, Standard};
        let (pane, grid) = self.active_pane();
        let none = Mods::default();
        // Kitty keyboard flags: 1 disambiguates, 8 reports all keys.
        for (flags, location, mods, expected) in [
            (8, Standard, none, "03"),
            (1, Numpad, none, "03"),
            (0, Standard, Mods { shift: true, ..none }, "03"),
            (0, Standard, Mods { ctrl: true, ..none }, "03"),
            (0, Standard, Mods { alt: true, ..none }, "1b0d"),
        ] {
            grid.lock().feed_local(&format!(
                "\x1b[2J\x1b[H\x1b[={flags}u\x1b]778;t0k;init;direct\x07\x1b]133;A\x07P> \x1b]778;t0k;prompt\x07\x1b]133;B\x07yo hi"
            ));
            let sent = self.bytes_sent(|test| {
                test.send(ctx, WindowEvent::ModifiersChanged(mods));
                test.send(ctx, WindowEvent::Key(KeyInput {
                    logical: Key::Named(NamedKey::Enter),
                    unshifted: Key::Named(NamedKey::Enter),
                    physical: PhysicalKey::Unidentified(0),
                    location,
                    text: None,
                    pressed: true,
                    repeat: false,
                    composed: false,
                    layout_c: None,
                }));
                test.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
            });
            assert_eq!(sent, expected, "flags {flags}, {location:?}, {mods:?}");
            *self.ai(pane) = Default::default();
            grid.lock().ai.request = None;
        }
        grid.lock().feed_local("\x1b[=0u");
    }

    /// Cmd+Enter is Litty's, never the shell's: no request starts, whichever
    /// side would take the line.
    fn assert_cmd_enter_takes_nothing_over(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        let cmd = Mods { sup: true, ..Mods::default() };
        for init in ["init;direct", "init"] {
            for mods in [cmd, Mods { ctrl: true, ..cmd }] {
                grid.lock().feed_local(&yo_line(init, "yo hi"));
                let sent = self.bytes_sent(|test| {
                    test.send(ctx, WindowEvent::ModifiersChanged(mods));
                    test.press(ctx, Key::Named(NamedKey::Enter), false);
                    test.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
                });
                assert_eq!(sent, "", "{init}, {mods:?}");
                assert!(!self.ai(pane).busy, "the pane hangs: {init}, {mods:?}");
                let g = grid.lock();
                assert!(g.ai.request.is_none() && !g.ai.armed, "{init}, {mods:?}");
            }
        }
    }

    /// Ctrl+C right after Litty took a line over, from a shell that has not
    /// said a thing: the line may still be there, so the key goes out again.
    fn assert_ctrl_c_sends_the_abort_key_again(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        for (init, line, expected) in [
            ("init;direct", "yo hi", "0303"),
            ("init;abort-chord", " yo hi", "1b5b32343b377e1b5b32343b377e"),
        ] {
            grid.lock().feed_local(&yo_line(init, line));
            let sent = self.bytes_sent(|test| {
                test.press(ctx, Key::Named(NamedKey::Enter), false);
                test.ctrl_c(ctx);
            });
            assert_eq!(sent, expected, "{init}");
            assert!(!self.ai(pane).busy, "the request still waits: {init}");
            assert!(grid.lock().ai.request.is_none(), "{init}");
            *self.ai(pane) = Default::default();
        }
    }

    /// A `yo` line from the history is left for the user's own Enter, which
    /// Litty sees. Where Litty would not take it, it runs like any other.
    fn assert_a_yo_line_from_the_history_is_not_run(&mut self, ctx: &LoopCtx) {
        let histfile = self.home.join(".bash_history");
        let (_, grid) = self.active_pane();
        // Ctrl+E, Ctrl+U and the line; the last row ends with a return.
        for (available, expected) in [(true, "0515796f20776879"), (false, "0515796f207768790d")] {
            let (search, _wakes) = history_ui::search_with_pending_reload(&histfile, "yo why\n", "yo why\n");
            let s = &mut self.app.windows[0];
            s.history_search = search;
            s.history_search.poll(5);
            self.draw_held(ctx);
            grid.lock().feed_local(&yo_line("init", ""));
            grid.lock().ai.available = available;
            let sent = self.bytes_sent(|test| test.press(ctx, Key::Named(NamedKey::Enter), false));
            assert!(!self.app.windows[0].history_search.is_open);
            assert_eq!(sent, expected, "AI available: {available}");
        }
    }

    /// A request that waits for its first prompt ends on Ctrl+C, which also
    /// reaches the shell: the line may still be there.
    fn assert_ctrl_c_ends_the_wait_for_the_first_prompt(&mut self, ctx: &LoopCtx) {
        let (pane, _) = self.active_pane();
        let ai = self.ai(pane);
        *ai = Default::default();
        ai.busy = true;
        ai.submitted = Some("question".into());
        let sent = self.bytes_sent(|test| test.ctrl_c(ctx));
        assert_eq!(sent, "03", "the line stays in the shell");
        let ai = self.ai(pane);
        assert!(!ai.busy, "the request still waits");
        assert_eq!(ai.submitted, None);
        // Only a key that goes to the shell forgets a suggestion.
        ai.suggestion = Some(("echo hi".into(), false));
        self.ctrl_c(ctx);
        assert!(self.ai(pane).suggestion.is_none(), "the next Ctrl+C was held back");
        *self.ai(pane) = Default::default();
    }

    /// After a wait that ran out the grid cannot read the line, and Enter runs
    /// the suggestion that was typed there all the same.
    fn assert_a_suggestion_run_without_an_input_mark_is_recorded(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        grid.lock().forget_prompt_input();
        grid.lock().ai.track = true;
        self.ai(pane).suggestion = Some(("echo hi".into(), false));
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert!(self.ai(pane).suggestion.is_some(), "recorded as skipped before the shell said what ran");
        grid.lock().feed_local("\x1b]133;C\x07");
        self.app.user_event(ctx, AppEvent::WakeUp);
        assert_eq!(self.ai(pane).executed.as_deref(), Some("echo hi"));
        *self.ai(pane) = Default::default();
    }

    /// A theme drew its prompt anew without the marks behind the last key: the
    /// Enter goes to the shell, which marks the line and reports it.
    fn assert_a_question_that_cannot_be_read_is_taken_from_the_shell(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        let stale = yo_line("init;marks-at-enter", "yo hey") + "\r\x1b[J> yo hey";
        let reported = "\r\x1b[J\x1b]133;A\x07> \x1b]133;B\x07yo hey\r\n\x1b]778;t0k;yo;aGV5\x07";
        for enter in [false, true] {
            // Often the first question of the pane.
            self.app.windows[0].ai.remove(&pane);
            grid.lock().feed_local(&stale);
            if enter {
                let sent = self.bytes_sent(|test| test.press(ctx, Key::Named(NamedKey::Enter), false));
                assert_eq!(sent, "0d");
                assert!(!self.app.windows[0].ai.contains_key(&pane), "nothing waits for a report");
            }
            assert!(!format!("{:?}", self.app.windows[0].history_search).contains("\"yo hey\""));
            grid.lock().feed_local(reported);
            // The mark that came with the report is no new prompt to answer at.
            for _ in 0..2 {
                self.app.user_event(ctx, AppEvent::WakeUp);
            }
            let epoch = grid.lock().prompt_epoch;
            let ai = self.ai(pane);
            assert_eq!((ai.busy, ai.submitted.as_deref()), (enter, enter.then_some("hey")));
            assert!(!enter || ai.prompt_epoch == epoch && ai.deadline().is_none());
        }
        assert!(format!("{:?}", self.app.windows[0].history_search).contains("\"yo hey\""));
        // A line that Litty read itself can be marked anew as well.
        *self.ai(pane) = Default::default();
        grid.lock().feed_local(&yo_line("init;marks-at-enter", "yo hey"));
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        grid.lock().feed_local(&("\r\x1b[J>".to_owned() + reported));
        for _ in 0..2 {
            self.app.user_event(ctx, AppEvent::WakeUp);
        }
        let epoch = grid.lock().prompt_epoch;
        let ai = self.ai(pane);
        assert_eq!((ai.submitted.as_deref(), ai.prompt_epoch), (Some("hey"), epoch));
        *self.ai(pane) = Default::default();
    }

    /// A suggested step waits on the prompt and Enter runs it, whatever the theme
    /// draws without marks: a shorter prompt behind the Enter, or, in front of it,
    /// a prompt behind which Litty cannot read the line.
    fn assert_a_plan_goes_on_behind_a_prompt_drawn_anew(&mut self, ctx: &LoopCtx) {
        let (pane, grid) = self.active_pane();
        let shown = yo_line("init;marks-at-enter", "echo hi");
        let suggest = |test: &mut Self, shown: &str| {
            *test.ai(pane) = Default::default();
            test.ai(pane).suggestion = Some(("echo hi".into(), true));
            shell_sends(&grid, shown);
            grid.lock().ai.track = true;
            test.press(ctx, Key::Named(NamedKey::Enter), false);
        };
        let over = "\r\x1b[J> echo hi";
        let marked = "\r\x1b[J\x1b]133;A\x07> \x1b]133;B\x07echo hi";
        // At the end of the output: a new prompt would send the next question.
        for (before, after) in [("", ""), ("", "\r\x1b[JP> echo hi"), (over, marked)] {
            suggest(self, &format!("{shown}{before}"));
            let ai = self.ai(pane);
            assert!(before.is_empty() || ai.suggestion.is_some(), "settled by a line that Litty could not read");
            shell_sends(&grid, &format!("{after}\r\n\x1b]133;C\x07"));
            self.app.user_event(ctx, AppEvent::WakeUp);
            let ai = self.ai(pane);
            let state = (ai.awaiting, ai.suggestion.is_some(), ai.executed.as_deref());
            assert_eq!(state, (true, false, Some("echo hi")), "{before:?} {after:?}");
        }
        // No command: the user emptied the line, and the plan ends there.
        suggest(self, &format!("{shown}\r\x1b[J> "));
        shell_sends(&grid, "\r\n\x1b]778;t0k;prompt\x07\x1b]133;A\x07P> \x1b]133;B\x07");
        self.app.user_event(ctx, AppEvent::WakeUp);
        assert!(self.ai(pane).suggestion.is_none() && !grid.lock().ai.track);
        assert!(!self.ai(pane).awaiting && !self.ai(pane).busy);

        // A report that comes while a request runs starts no other.
        let ai = self.ai(pane);
        ai.busy = true;
        ai.generation = 7;
        let epoch = grid.lock().prompt_epoch;
        ai.prompt_epoch = epoch;
        grid.lock().ai.late_question = Some(("other".into(), epoch));
        self.app.user_event(ctx, AppEvent::WakeUp);
        let ai = self.ai(pane);
        assert_eq!((ai.busy, ai.generation, ai.submitted.as_deref()), (true, 7, None));
        *self.ai(pane) = Default::default();
    }

    fn pane_count(&self) -> usize {
        let s = &self.app.windows[0];
        s.tabs[s.active].panes.len()
    }

    /// One press of `code` with `mods` held, then `repeats` key repeats of it.
    fn hold(&mut self, ctx: &LoopCtx, mods: Mods, code: KeyCode, ch: &str, repeats: usize) {
        self.send(ctx, WindowEvent::ModifiersChanged(mods));
        for i in 0..=repeats {
            self.key(ctx, code, ch, true, i > 0);
        }
        self.key(ctx, code, ch, false, false);
    }

    fn key(&mut self, ctx: &LoopCtx, code: KeyCode, ch: &str, pressed: bool, repeat: bool) {
        // A shortcut that splits must never start the user's shell.
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.send(ctx, WindowEvent::Key(KeyInput {
            logical: Key::Character(ch.into()),
            unshifted: Key::Character(ch.into()),
            physical: PhysicalKey::Code(code),
            location: KeyLocation::Standard,
            text: Some(ch.into()),
            pressed,
            repeat,
            composed: false,
            layout_c: None,
        }));
    }

    /// Holding a shortcut: only actions held on purpose run again on the key
    /// repeats, and an ignored repeat never reaches the program.
    fn assert_held_shortcuts(&mut self, ctx: &LoopCtx) {
        let cmd = Mods { sup: true, ..Mods::default() };
        let cmd_alt = Mods { alt: true, ..cmd };
        let cmd_shift = Mods { shift: true, ..cmd };
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let mut got = Vec::new();

        self.hold(ctx, cmd, KeyCode::KeyD, "d", 2);
        got.push(("split, panes", self.pane_count()));
        let before = self.pane_count();
        self.hold(ctx, cmd, KeyCode::KeyW, "w", 1);
        got.push(("close, panes closed", before - self.pane_count()));
        self.hold(ctx, cmd_alt, KeyCode::KeyI, "i", 1);
        got.push(("inspector shown", usize::from(self.app.windows[0].inspector.shown)));
        let font = self.app.windows[0].font_pt;
        self.hold(ctx, cmd, KeyCode::Equal, "=", 2);
        got.push(("zoom steps", (self.app.windows[0].font_pt - font) as usize));

        // The repeats of the chord that opened the history popup arrive in it,
        // where Ctrl+R toggles the sort order.
        let sort = self.app.windows[0].history_search.view().sort_mode;
        self.hold(ctx, ctrl, KeyCode::KeyR, "r", 1);
        let view = self.app.windows[0].history_search.view();
        got.push(("history sort kept", usize::from(view.sort_mode == sort)));
        self.app.windows[0].history_search.close();

        // A repeat whose press this window never saw (it was opened by it).
        let windows = self.app.windows.len();
        self.send(ctx, WindowEvent::ModifiersChanged(cmd));
        self.key(ctx, KeyCode::KeyN, "n", true, true);
        got.push(("windows opened by a repeat", self.app.windows.len() - windows));
        self.app.windows.truncate(windows);

        // AppKit repeats a held menu key equivalent too.
        let windows = self.app.windows.len();
        let panes = self.pane_count();
        for command in [platform::MenuCommand::SplitRight, platform::MenuCommand::NewWindow] {
            self.app.user_event(ctx, platform::PlatformEvent::Menu(command, true).into());
        }
        got.push(("menu repeats acted", self.app.windows.len() - windows + self.pane_count() - panes));

        let panes = self.pane_count();
        self.send(ctx, WindowEvent::ModifiersChanged(cmd));
        self.key(ctx, KeyCode::KeyD, "d", true, false);
        // With Kitty event reporting every key that reaches the program shows
        // in the inspector. The split just focused the pane that now asks.
        {
            let s = &self.app.windows[0];
            let pane = s.tabs[s.active].active_pane().expect("pane");
            let mut parser = vte::Parser::new();
            let mut grid = pane.grid.lock();
            for b in *b"\x1b[>3u" {
                grid.feed_byte(&mut parser, b);
            }
        }
        self.app.windows[0].inspector.last_key.clear();
        self.key(ctx, KeyCode::KeyD, "d", true, true);
        got.push(("ignored repeat reached the program", usize::from(!self.app.windows[0].inspector.last_key.is_empty())));
        got.push(("panes split", self.pane_count() - panes));
        self.key(ctx, KeyCode::KeyD, "d", false, false);

        // No command output to select: the key goes to the program, and so do
        // its repeats.
        self.send(ctx, WindowEvent::ModifiersChanged(cmd_shift));
        for repeat in [false, true] {
            self.app.windows[0].inspector.last_key.clear();
            self.key(ctx, KeyCode::KeyO, "o", true, repeat);
            got.push(("fallen-through key reached the program", usize::from(!self.app.windows[0].inspector.last_key.is_empty())));
        }

        assert_eq!(got, [
            ("split, panes", 2),
            ("close, panes closed", 1),
            ("inspector shown", 1),
            ("zoom steps", 3),
            ("history sort kept", 1),
            ("windows opened by a repeat", 0),
            ("menu repeats acted", 0),
            ("ignored repeat reached the program", 0),
            ("panes split", 1),
            ("fallen-through key reached the program", 1),
            ("fallen-through key reached the program", 1),
        ]);
    }

    /// A shader file is broken, then corrected, while the config stays as it is.
    fn assert_a_broken_shader_is_shown_and_a_reload_loads_the_corrected_file(&mut self, ctx: &LoopCtx) {
        const BROKEN: &str = "void mainImage(out vec4 o, in vec2 f) {\n o = nope;\n}";
        let file = self.home.join("crt.glsl");
        let config = format!("custom-shader = {}\n", file.display());
        std::fs::write(&file, BROKEN).expect("write shader");
        self.reload(ctx, &config);
        let lines = ["1 config problem", "shader crt.glsl: line 2: Unknown variable: nope", "Press any key to close"];
        assert_eq!(self.app.windows[0].config_notice.lines(), lines);
        self.draw(ctx);
        self.type_char(ctx, "x");
        self.reload(ctx, &config);
        assert_eq!(self.titles(), [None], "the same problem again");
        let passes = |test: &Self| test.app.windows[0].renderer.shader_passes();
        assert!(passes(self).is_empty());

        std::fs::write(&file, "void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }").expect("write shader");
        self.reload(ctx, &config);
        let loaded = passes(self);
        assert_eq!(loaded.len(), 1, "the corrected file");
        self.reload(ctx, &config);
        assert_eq!(passes(self), loaded, "an unchanged shader was built again");

        std::fs::write(&file, BROKEN).expect("write shader");
        self.reload(ctx, &format!("bogus = 1\n{config}"));
        assert_eq!(self.titles(), [Some("2 config problems")], "listed with the config's own");
        assert!(passes(self).is_empty());
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.user_event(ctx, platform::PlatformEvent::Menu(platform::MenuCommand::NewWindow, false).into());
        self.app.about_to_wait(ctx);
        assert_eq!(self.titles(), [Some("2 config problems"), None], "a new window repeats the problems");
        self.app.windows.truncate(1);
        self.reload(ctx, "");
        assert_eq!(self.titles(), [None]);
    }

    /// Write a shader and return the config that loads it.
    fn shader_config(&self) -> String {
        let file = self.home.join("good.glsl");
        std::fs::write(&file, "void mainImage(out vec4 o, in vec2 f) { o = vec4(0.5); }").expect("write shader");
        format!("custom-shader = {}\n", file.display())
    }

    /// All windows load in one turn of the event loop, which must not last
    /// the limit of one load for each of them.
    fn assert_the_windows_share_the_time_for_shaders(&mut self, ctx: &LoopCtx) {
        let config = self.shader_config();
        let deadlines = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = deadlines.clone();
        postfx::ON_LOAD.set(Some(Box::new(move |deadline| seen.borrow_mut().push(deadline))));
        let shared = |loads: usize, what: &str| {
            let deadlines = deadlines.take();
            assert_eq!(deadlines.len(), loads, "{what}");
            assert!(deadlines.windows(2).all(|two| two[0] == two[1]), "{what}: {deadlines:?}");
        };
        self.write_config(&config);
        self.open_window(ctx);
        shared(2, "a new window and the older one");
        self.reload(ctx, &config);
        shared(2, "a reload of two windows");
        postfx::ON_LOAD.set(None);
        assert!(self.app.windows.iter().all(|s| s.renderer.shader_passes().len() == 1));
        self.app.windows.truncate(1);
    }

    /// Shaders can take seconds. The config saved meanwhile is a new one for
    /// the window, which looks at the file's time when it gets the focus.
    fn assert_an_edit_while_shaders_load_is_noticed(&mut self, ctx: &LoopCtx) {
        let edit_during_the_next_load = |config: PathBuf| {
            let mut edited = false;
            postfx::ON_LOAD.set(Some(Box::new(move |_| {
                if !std::mem::replace(&mut edited, true) {
                    let file = std::fs::File::options().append(true).open(&config).expect("open the config");
                    let later = std::time::SystemTime::now() + Duration::from_secs(60);
                    file.set_modified(later).expect("set the config's time");
                }
            })));
        };
        let path = self.home.join(".litty/config");
        let config = self.shader_config();
        self.write_config(&config);
        edit_during_the_next_load(path.clone());
        self.reload(ctx, &config);
        assert_ne!(self.app.windows[0].config_mtime, crate::config::config_mtime(), "a reload");
        self.write_config(&config);
        edit_during_the_next_load(path);
        self.open_window(ctx);
        assert_ne!(self.app.windows[1].config_mtime, crate::config::config_mtime(), "a new window");
        postfx::ON_LOAD.set(None);
        self.app.windows.truncate(1);
    }

    /// The app may stay in the Dock without a window for days.
    fn assert_the_last_window_takes_its_shaders_along(&mut self, ctx: &LoopCtx) {
        self.app.windows.clear();
        self.write_config(&self.shader_config());
        self.open_window(ctx);
        assert_eq!(shader_builds::builds().kept(), 1);
        self.app.windows[0].requests.close = true;
        self.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
        assert!(self.app.windows.is_empty());
        assert_eq!(shader_builds::builds().kept(), 0);
        self.open_window(ctx);
        assert_eq!(self.app.windows[0].renderer.shader_passes().len(), 1, "a new window builds it again");
    }

    /// The title of the box in each window, `None` where it is closed.
    fn titles(&self) -> Vec<Option<&str>> {
        self.app.windows.iter().map(|s| s.config_notice.lines().first().map(String::as_str)).collect()
    }
}

impl EventHandler<AppEvent> for ConfigBox {
    fn cycle_started(&mut self, _: bool) {}
    fn resumed(&mut self, ctx: &LoopCtx) {
        const ONE: Option<&str> = Some("1 config problem");
        const TWO: Option<&str> = Some("2 config problems");
        // Writes the line it read to a FIFO, whose reader below waits for it.
        let typed = self.home.join("typed");
        let path = std::ffi::CString::new(typed.to_str().expect("UTF-8 path")).expect("no NUL");
        // SAFETY: `path` is a valid C string for the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0, "{}", std::io::Error::last_os_error());
        let script = r#"read line; printf %s "$line" > "$1"; exec cat"#;
        gui_bench::set_pane_program(["/bin/sh", "-c", script, "sh", typed.to_str().expect("UTF-8 path")].map(String::from).to_vec());

        self.write_config("bogus = 1\n");
        self.app.resumed(ctx);
        self.app.about_to_wait(ctx);
        assert_eq!(self.app.windows.len(), 1);
        assert_eq!(self.app.windows[0].config_notice.lines(), ["1 config problem", "line 2: bogus: unknown option", "Press any key to close"]);

        self.type_char(ctx, "b");
        assert_eq!(self.titles(), [ONE], "a key before the first frame closed a box nobody saw");
        self.draw(ctx);
        self.press(ctx, Key::Named(NamedKey::Shift), false);
        assert_eq!(self.titles(), [ONE], "a modifier on its own");
        self.press(ctx, Key::Character("c".into()), true);
        assert_eq!(self.titles(), [ONE], "the repeat of a held key");
        self.type_char(ctx, "a");
        assert_eq!(self.titles(), [None], "a key after the drawn frame");
        self.press(ctx, Key::Named(NamedKey::Enter), false);
        assert_eq!(std::fs::read_to_string(&typed).expect("typed line"), "bca", "every key still reaches the program");

        self.reload(ctx, "bogus = 1\n");
        assert_eq!(self.titles(), [None], "the same problems again");
        // The parsed config stays the same: only the problems differ.
        self.reload(ctx, "bogus = 1\nnope = 2\n");
        assert_eq!(self.titles(), [TWO], "a new bad line");

        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.app.user_event(ctx, platform::PlatformEvent::Menu(platform::MenuCommand::NewWindow, false).into());
        self.app.about_to_wait(ctx);
        assert_eq!(self.titles(), [TWO, None], "a new window repeats the problems");
        self.app.windows.truncate(1);
        self.reload(ctx, "");
        assert_eq!(self.titles(), [None], "the file is fixed");

        // The history popup covers the box, which must outlive its keys.
        self.reload(ctx, "bogus = 1\n");
        let waker = self.app.waker.clone();
        run_action(&mut self.app.windows[0], crate::keymap::Action::HistorySearch, &waker);
        assert!(self.app.windows[0].history_search.is_open);
        self.draw(ctx);
        self.type_char(ctx, "x");
        self.press(ctx, Key::Named(NamedKey::Escape), false);
        assert!(!self.app.windows[0].history_search.is_open);
        assert_eq!(self.titles(), [ONE], "keys typed in the history popup closed the box under it");
        self.draw(ctx);
        self.type_char(ctx, "x");
        assert_eq!(self.titles(), [None], "seen once the popup is gone");

        // Benchmarks measure frames without the box.
        self.app.bench.ram_mode = true;
        self.reload(ctx, "bogus = 1\nnope = 2\n");
        assert_eq!(self.titles(), [None], "the box is in a benchmark's frames");
        self.app.bench.ram_mode = false;
        self.app.about_to_wait(ctx);
        assert_eq!(self.titles(), [TWO]);

        self.assert_a_broken_shader_is_shown_and_a_reload_loads_the_corrected_file(ctx);
        self.assert_the_windows_share_the_time_for_shaders(ctx);
        self.assert_an_edit_while_shaders_load_is_noticed(ctx);
        self.assert_an_overdue_ai_wait_ends(ctx);
        self.assert_ctrl_c_ends_the_wait_for_the_first_prompt(ctx);
        self.assert_a_suggestion_run_without_an_input_mark_is_recorded(ctx);
        self.assert_a_question_that_cannot_be_read_is_taken_from_the_shell(ctx);
        self.assert_a_plan_goes_on_behind_a_prompt_drawn_anew(ctx);
        self.assert_every_return_takes_a_yo_line_over(ctx);
        self.assert_cmd_enter_takes_nothing_over(ctx);
        self.assert_ctrl_c_sends_the_abort_key_again(ctx);
        self.assert_a_yo_line_from_the_history_is_not_run(ctx);

        self.assert_a_reloaded_history_list_is_drawn_before_it_is_used(ctx);
        self.assert_a_held_delete_key_is_told_from_a_press(ctx);
        self.assert_the_history_selection_is_seen_in_a_low_window(ctx);
        self.assert_a_double_click_in_the_history_ends_there(ctx);
        self.assert_a_new_window_brings_the_older_ones_up_to_date(ctx);
        self.assert_a_reload_finds_an_installed_font(ctx);
        self.assert_closed_windows_leave_their_deletions(ctx);
        self.assert_quitting_waits_for_a_windows_deletion();
        self.assert_input_goes_to_its_pane(ctx);
        self.assert_held_shortcuts(ctx);
        self.assert_tabs_and_windows(ctx);
        // Last, as it replaces the window and the pane the others use.
        self.assert_the_last_window_takes_its_shaders_along(ctx);
        ctx.exit();
    }
    fn user_event(&mut self, _: &LoopCtx, _: AppEvent) {}
    fn window_event(&mut self, _: &LoopCtx, _: WindowId, _: WindowEvent) {}
    fn about_to_wait(&mut self, _: &LoopCtx) {}
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        self.app.windows.clear();
        self.app.activation.take();
        if let Some(endpoint) = &self.endpoint {
            assert!(!endpoint.exists(), "activation endpoint survived shutdown");
        }
    }
}

/// This run's private activation registry: the fixture never advertises in,
/// discovers or reaches the person's real per-user registry.
fn registry() -> PathBuf {
    PathBuf::from(std::env::var_os("LITTY_ACTIVATION_DIR").expect("private activation registry"))
}

/// Set in the processes `assert_terminate_keeps_the_exec_status` starts.
const TERMINATE_CHILD: &str = "LITTY_TERMINATE_CHILD_STATUS";
/// Set in the process `assert_terminate_calls_exiting` starts.
const HOOK_CHILD: &str = "LITTY_TERMINATE_HOOK_CHILD";
/// Set once the event loop of `Lifecycle` has called `exiting`.
static LIFECYCLE_EXITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set in the process `assert_an_exec_run_ends_with_its_program` starts.
const EXEC_CHILD: &str = "LITTY_EXEC_CHILD";
/// Set to a throwaway home in the process `assert_the_config_box_lifecycle` starts.
const CONFIG_CHILD: &str = "LITTY_CONFIG_BOX_CHILD_HOME";

/// Run this executable again with `var` set to `value` and return its status.
/// A child that does not end by itself is killed, and fails the test.
fn child_status(var: &str, value: &str) -> std::process::ExitStatus {
    const LIMIT: Duration = Duration::from_secs(15);
    let mut child = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .env(var, value)
        .spawn()
        .expect("start the child");
    let pid = child.id();
    let (ended, end) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        // SAFETY: `info` is valid for the call. WNOWAIT leaves the child for
        // `child` to reap, so its pid cannot be reused before the kill below.
        let result = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT)
        };
        let _ = ended.send(result);
    });
    let in_time = end.recv_timeout(LIMIT);
    if in_time.is_err() {
        child.kill().expect("kill the child");
    }
    let status = child.wait().expect("reap the child");
    waiter.join().expect("waiter");
    assert_eq!(in_time, Ok(0), "{var}={value}: the child did not end by itself within {LIMIT:?}");
    status
}

/// A Dock Quit or logout ends the process inside `terminate:`, which never
/// returns to `run_exec`: the recorded `-e` status must still be the result.
fn assert_terminate_keeps_the_exec_status() {
    for (recorded, expected) in [("none", 0), ("0", 0), ("3", 3)] {
        let status = child_status(TERMINATE_CHILD, recorded);
        assert_eq!(status.code(), Some(expected), "recorded status {recorded}: {status:?}");
    }
}

/// The child: `terminate:` only works on the main thread, so not in libtest.
fn terminate_with_status(recorded: &str) -> ! {
    window::record_exec_exit(recorded.parse().ok());
    platform::register_reopen_handler(Arc::new(|_| {}));
    platform::macos::terminate_for_test();
    panic!("terminate: returned");
}

/// A Dock Quit or logout never returns to the loop, so `terminate:` itself
/// must call `exiting`, where pending work is reported.
fn assert_terminate_calls_exiting() {
    let status = child_status(HOOK_CHILD, "1");
    assert_eq!(status.code(), Some(7), "terminate: skipped `exiting`: {status:?}");
}

/// A handler that is terminated from outside its calls.
struct Terminated {
    scheduled: bool,
}

impl EventHandler<AppEvent> for Terminated {
    fn cycle_started(&mut self, _: bool) {}
    fn resumed(&mut self, _: &LoopCtx) {
        platform::register_reopen_handler(Arc::new(|_| {}));
    }
    fn user_event(&mut self, _: &LoopCtx, _: AppEvent) {}
    fn window_event(&mut self, _: &LoopCtx, _: WindowId, _: WindowEvent) {}
    fn about_to_wait(&mut self, _: &LoopCtx) {
        if !std::mem::replace(&mut self.scheduled, true) {
            platform::macos::terminate_soon_for_test();
        }
    }
    fn exiting(&mut self) {
        std::process::exit(7);
    }
}

/// `litty -e` ends with its program although a normal run would stay in the
/// Dock: nothing but the program's end may be needed, and its status is the result.
fn assert_an_exec_run_ends_with_its_program() {
    let status = child_status(EXEC_CHILD, "1");
    assert_eq!(status.code(), Some(3), "status of `-e /bin/sh -c 'exit 3'`: {status:?}");
}

/// The child: the real `-e` entry point and event loop, as `main` runs them.
fn exec_child() -> ! {
    platform::capture_startup_activation();
    // A notification start skips the update check and its network request.
    platform::macos::set_notification_startup_for_test(Some(true));
    let argv = ["sh", "-c", "exit 3"].map(Into::into).to_vec();
    std::process::exit(super::run_exec("/bin/sh".into(), argv, None))
}

/// The box reads the config of `HOME`, which only a fresh process can change
/// safely; the user's own config must stay out of it.
fn assert_the_config_box_lifecycle() {
    let home = std::env::temp_dir().join(format!("litty-config-box-{}", std::process::id()));
    std::fs::create_dir(&home).expect("throwaway home");
    std::fs::create_dir(home.join(".litty")).expect("config directory");
    let status = child_status(CONFIG_CHILD, home.to_str().expect("UTF-8 path"));
    std::fs::remove_dir_all(&home).expect("remove the throwaway home");
    assert_eq!(status.code(), Some(0), "box of config problems: {status:?}");
}

/// The child: one event loop whose first turn runs `ConfigBox`.
fn config_box_child(home: PathBuf) -> ! {
    // SAFETY: called from main() before this process starts any other thread.
    unsafe {
        std::env::set_var("HOME", &home);
    }
    platform::capture_startup_activation();
    platform::macos::set_notification_startup_for_test(Some(true));
    platform::gui::run(|proxy| ConfigBox { app: new_app(proxy), home });
    std::process::exit(0)
}

fn new_app(proxy: platform::gui::EventProxy<AppEvent>) -> App {
    App {
        waker: Waker::new(proxy), activation: None, _notification_router: None,
        startup_cwd: None, exec_run: false, windows: Vec::new(), closed_searches: Default::default(),
        bench: Default::default(),
        shown_config_problems: Default::default(),
        image_release: Default::default(),
        pane_release: None,
    }
}

pub(crate) fn run() {
    if let Ok(recorded) = std::env::var(TERMINATE_CHILD) {
        terminate_with_status(&recorded);
    }
    if std::env::var_os(HOOK_CHILD).is_some() {
        platform::capture_startup_activation();
        platform::macos::set_notification_startup_for_test(Some(true));
        platform::gui::run(|_| Terminated { scheduled: false });
        panic!("terminate: did not end the process");
    }
    if std::env::var_os(EXEC_CHILD).is_some() {
        exec_child();
    }
    if let Some(home) = std::env::var_os(CONFIG_CHILD) {
        config_box_child(home.into());
    }
    // Short enough for a Unix socket path; 0700 and owned by this user.
    let private = PathBuf::from(format!("/tmp/la-native-{}", std::process::id()));
    // A run killed by the watchdog skips cleanup; with PID reuse its empty
    // directory may still exist. remove_dir never deletes leftover entries.
    if let Err(e) = std::fs::remove_dir(&private)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        panic!("stale private activation registry {}: {e}", private.display());
    }
    std::fs::DirBuilder::new().mode(0o700).create(&private).expect("private activation registry");
    // The app and the children below read config and history from `HOME`:
    // the person's own must stay out. It does not exist, so nothing is written.
    // SAFETY: called from main() before this process starts any other thread.
    unsafe {
        std::env::set_var("LITTY_ACTIVATION_DIR", &private);
        std::env::set_var("HOME", "/nonexistent/litty-test-home");
        std::env::remove_var("HISTFILE");
        std::env::remove_var("ZDOTDIR");
    }
    // Bound hangs in AppKit/driver initialization without sleeps or polling.
    let (done, completion) = mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if matches!(completion.recv_timeout(Duration::from_secs(45)), Err(mpsc::RecvTimeoutError::Timeout)) {
            eprintln!("FAIL: native activation lifecycle exceeded its deadline");
            std::process::exit(2);
        }
    });
    platform::macos::native::window::assert_the_ime_candidate_rect_follows_the_cursor();
    platform::macos::native::app::assert_a_commit_precedes_the_click_that_follows_it();
    platform::macos::native::app::assert_a_commit_precedes_the_user_event_of_its_cycle();
    platform::macos::native::app::assert_what_is_left_pending_starts_the_next_cycle();
    platform::macos::native::events::assert_a_press_outside_the_content_view_is_not_delivered();
    assert_terminate_keeps_the_exec_status();
    assert_terminate_calls_exiting();
    assert_an_exec_run_ends_with_its_program();
    assert_the_config_box_lifecycle();
    platform::capture_startup_activation();
    platform::macos::set_notification_startup_for_test(Some(true));
    platform::gui::run(|proxy| Lifecycle {
        app: new_app(proxy),
        endpoint: None,
    });
    assert!(LIFECYCLE_EXITED.load(std::sync::atomic::Ordering::SeqCst), "the loop ended without `exiting`");
    platform::macos::set_notification_startup_for_test(None);
    done.send(()).expect("watchdog completion");
    watchdog.join().expect("watchdog");
    // Every endpoint was removed on shutdown, so the registry must be empty.
    std::fs::remove_dir(&private).expect("private activation registry left entries behind");
    println!("PASS: one cold-start window/PTY, stale pane ignored, menu window/service, hidden-tab pane activation, missing-dir rejection, benchmark exclusions, shutdown cleanup, -e status through terminate:, -e run ends with its program, box of config problems, held shortcuts, deletions of closed windows and at quit, exiting after the loop and in terminate:");
}

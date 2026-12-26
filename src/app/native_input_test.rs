//! `ConfigBox`: pointer and input method events reach the pane they belong to.

use super::*;
use crate::keymap::Action;

impl ConfigBox {
    pub(super) fn assert_input_goes_to_its_pane(&mut self, ctx: &LoopCtx) {
        self.assert_a_composed_word_stays_in_its_pane(ctx);
        self.assert_a_wheel_over_another_split_leaves_a_composed_word(ctx);
        self.assert_focus_loss_commits_a_composed_word_once(ctx);
        self.assert_a_release_goes_to_the_pane_that_got_the_press(ctx);
        self.assert_a_dock_click_brings_back_the_window_used_last(ctx);
        self.assert_a_fresh_tab_waits_for_the_focus_report(ctx);
        self.assert_a_cycle_takes_the_due_frames();
    }

    /// Only the window's focus report says that it has the focus.
    fn assert_a_fresh_tab_waits_for_the_focus_report(&mut self, ctx: &LoopCtx) {
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        let waker = self.app.waker.clone();
        let s = &mut self.app.windows[0];
        s.tabs.clear();
        s.tab_titles.clear();
        s.focused = false;
        run_action(s, Action::NewTab, &waker);
        assert_eq!(s.tabs.len(), 1, "no tab was opened");
        assert!(!s.focused, "a fresh tab claims the focus before the window reports it");
        self.app.about_to_wait(ctx);
    }

    /// A deadline left in place once it passed would keep the loop from sleeping.
    fn assert_a_cycle_takes_the_due_frames(&mut self) {
        let past = std::time::Instant::now();
        let s = &mut self.app.windows[0];
        (s.held_frame_due, s.shader_due) = (Some(past), Some(past));
        self.app.cycle_started(true);
        let s = &self.app.windows[0];
        assert_eq!((s.held_frame_due, s.shader_due), (None, None), "a passed deadline stayed");
    }

    fn run(&mut self, ctx: &LoopCtx, action: Action) {
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        let waker = self.app.waker.clone();
        run_action(&mut self.app.windows[0], action, &waker);
        self.app.about_to_wait(ctx);
    }

    /// One tab with two panes side by side, the left one active. Returns their ids.
    fn split_in_two(&mut self, ctx: &LoopCtx) -> [u64; 2] {
        self.app.windows.truncate(1);
        self.app.windows[0].tabs.truncate(1);
        self.app.windows[0].active = 0;
        let left = self.active_pane().0;
        self.run(ctx, Action::SplitRight);
        let right = self.active_pane().0;
        assert_ne!(left, right);
        self.app.windows[0].tabs[0].active_pane_id = left;
        self.draw(ctx);
        [left, right]
    }

    fn mouse(&mut self, ctx: &LoopCtx, state: ButtonState, button: MouseButton) {
        self.send(ctx, WindowEvent::MouseInput { state, button });
    }

    fn move_to(&mut self, ctx: &LoopCtx, (x, y): (f64, f64)) {
        self.send(ctx, WindowEvent::CursorMoved(PhysicalPosition::new(x, y)));
    }

    /// The middle of the cell `(row, col)` of the pane `id` of the active tab.
    fn cell_of(&self, id: u64, row: usize, col: usize) -> (f64, f64) {
        let s = &self.app.windows[0];
        let bands = s.bands();
        let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
        let rects = s.tabs[s.active].compute_pane_rects(cols, rows);
        let rect = rects.iter().find(|r| r.id == id).expect("pane on screen");
        let (x, y) = s.renderer.cell_origin_px(rect.row + row, rect.col + col, bands);
        let (w, h) = s.renderer.cell_size();
        (x + f64::from(w) / 2.0, y + f64::from(h) / 2.0)
    }

    /// Compose a word in the active pane, as Telex does.
    fn compose(&mut self, ctx: &LoopCtx) {
        let platform::gui::WindowInner::Native(window) = &self.app.windows[0].window.0;
        window.compose_for_test("ch\u{e0}o");
        self.send(ctx, WindowEvent::Ime(platform::gui::Ime::Preedit("ch\u{e0}o".into())));
    }

    fn assert_a_composed_word_stays_in_its_pane(&mut self, ctx: &LoopCtx) {
        const WORD: &str = "6368c3a06f";
        let [left, right] = self.split_in_two(ctx);

        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            let at = test.cell_of(right, 2, 2);
            test.move_to(ctx, at);
            test.mouse(ctx, ButtonState::Pressed, MouseButton::Left);
            test.mouse(ctx, ButtonState::Released, MouseButton::Left);
        });
        assert_eq!(sent, WORD, "a click in the other split");
        assert_eq!(self.active_pane().0, right);
        assert_eq!(self.app.windows[0].ime.preedit, "", "the word moved to the clicked pane");
        assert!(!self.app.windows[0].window.end_composition(), "the input method still holds the word");

        self.app.windows[0].tabs[0].active_pane_id = left;
        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.app.activate_pane(right);
        });
        assert_eq!(sent, WORD, "a clicked notification of the other split");
        assert_eq!(self.active_pane().0, right);

        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            let menu = platform::PlatformEvent::Menu(platform::MenuCommand::NewTab, false);
            test.app.windows[0].config.macos_native_tabs = false;
            test.app.user_event(ctx, menu.into());
        });
        assert_eq!(sent, WORD, "a menu item that opens a tab");
        assert_eq!(self.app.windows[0].active, 1);
        self.draw(ctx);

        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            // The first tab of the bar.
            let s = &test.app.windows[0];
            let at = (f64::from(s.window.inner_size().width) * 0.25, s.renderer.chrome_height() * 0.75);
            test.move_to(ctx, at);
            test.mouse(ctx, ButtonState::Pressed, MouseButton::Left);
            test.mouse(ctx, ButtonState::Released, MouseButton::Left);
        });
        assert_eq!(sent, WORD, "a click on another tab");
        assert_eq!(self.app.windows[0].active, 0);

        // The shell of the right pane ends under the word.
        self.app.windows[0].tabs[0].active_pane_id = left;
        let sent = self.bytes_sent(|test| {
            test.app.windows[0].tabs[0].active_pane_id = right;
            test.compose(ctx);
            test.app.on_child_exit(ctx, right, None);
            // A late commit is typed where the input is.
            assert_eq!(test.active_pane().0, left);
            assert_eq!(test.app.windows[0].ime.preedit, "");
            assert!(!test.app.windows[0].window.end_composition(), "the input method still holds the word");
        });
        assert_eq!(sent, "", "the word of a closed pane");

        // A click that closes the history popup drops the word of its query.
        let sent = self.bytes_sent(|test| {
            test.run(ctx, Action::HistorySearch);
            test.compose(ctx);
            let at = test.cell_of(left, 0, 0);
            test.move_to(ctx, at);
            test.mouse(ctx, ButtonState::Pressed, MouseButton::Left);
            test.mouse(ctx, ButtonState::Released, MouseButton::Left);
        });
        let s = &self.app.windows[0];
        assert!(!s.history_search.is_open && s.ime.preedit.is_empty());
        assert_eq!(sent, "", "a word of the history popup reached the shell");
    }

    /// A wheel event that the application of another split takes selects its pane.
    fn assert_a_wheel_over_another_split_leaves_a_composed_word(&mut self, ctx: &LoopCtx) {
        const WORD: &str = "6368c3a06f";
        let [left, right] = self.split_in_two(ctx);
        for pane in &self.app.windows[0].tabs[0].panes {
            let mut g = pane.grid.lock();
            g.modes.mouse_tracking = crate::terminal::grid::MouseTracking::Click;
            g.modes.mouse_sgr = true;
        }
        let wheel_over = |test: &mut Self, id| {
            let at = test.cell_of(id, 2, 2);
            test.move_to(ctx, at);
            test.send(ctx, WindowEvent::MouseWheel { delta: platform::gui::ScrollDelta::Lines { y: 1.0 }, phase: platform::gui::TouchPhase::Moved });
        };

        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            wheel_over(test, left);
        });
        assert!(sent.starts_with("1b5b3c36343b") && !sent.contains(WORD), "only wheel reports: {sent}");
        assert_eq!(self.app.windows[0].ime.preedit, "ch\u{e0}o", "scrolling in the same pane ended the word");

        let sent = self.bytes_sent(|test| wheel_over(test, right));
        assert_eq!(sent, WORD, "the wheel over the other split");
        assert_eq!(self.active_pane().0, right);
        assert_eq!(self.app.windows[0].ime.preedit, "", "the word moved to the other pane");
        assert!(!self.app.windows[0].window.end_composition(), "the input method still holds the word");
        // The later checks split the tab themselves.
        self.app.on_child_exit(ctx, right, None);
        let mut g = self.app.windows[0].tabs[0].pane(left).expect("left pane").grid.lock();
        g.modes.mouse_tracking = crate::terminal::grid::MouseTracking::Off;
        g.modes.mouse_sgr = false;
    }

    fn focus_elsewhere_and_back(&mut self, ctx: &LoopCtx) {
        self.send(ctx, WindowEvent::Focused(false));
        self.send(ctx, WindowEvent::Focused(true));
    }

    /// The input method ended the composition of the view on its own, as
    /// `insertText:` and an emptying `setMarkedText:` do.
    fn input_method_ends_the_composition(&self) {
        assert!(self.app.windows[0].window.end_composition(), "nothing was being composed");
    }

    fn assert_focus_loss_commits_a_composed_word_once(&mut self, ctx: &LoopCtx) {
        use platform::gui::Ime;
        const WORD: &str = "6368c3a06f";
        let [left, right] = self.split_in_two(ctx);

        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.focus_elsewhere_and_back(ctx);
        });
        assert_eq!(sent, WORD, "the window lost the focus");
        assert_eq!(self.active_pane().0, left);
        assert_eq!(self.app.windows[0].ime.preedit, "");
        assert!(!self.app.windows[0].window.end_composition(), "the input method still holds the word");

        // The input method inserts the word itself, before or after the app
        // hears of the focus.
        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.input_method_ends_the_composition();
            test.send(ctx, WindowEvent::Ime(Ime::Commit("ch\u{e0}o".into())));
            test.focus_elsewhere_and_back(ctx);
        });
        assert_eq!(sent, WORD, "a commit before the focus loss");
        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.input_method_ends_the_composition();
            test.send(ctx, WindowEvent::Focused(false));
            test.send(ctx, WindowEvent::Ime(Ime::Commit("ch\u{e0}o".into())));
            test.send(ctx, WindowEvent::Focused(true));
        });
        assert_eq!(sent, WORD, "a commit after the focus loss");

        // `unmarkText` leaves the word to the app.
        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.input_method_ends_the_composition();
            test.send(ctx, WindowEvent::Focused(false));
            test.send(ctx, WindowEvent::Ime(Ime::Accept));
            test.send(ctx, WindowEvent::Focused(true));
        });
        assert_eq!(sent, WORD, "a word accepted after the focus loss");

        // Escape empties the marked text.
        let sent = self.bytes_sent(|test| {
            test.compose(ctx);
            test.input_method_ends_the_composition();
            test.send(ctx, WindowEvent::Ime(Ime::Preedit(String::new())));
            test.focus_elsewhere_and_back(ctx);
        });
        assert_eq!(sent, "", "a cancelled word");
        // The later checks split the tab themselves.
        self.app.on_child_exit(ctx, right, None);
    }

    /// The mouse reports, without their ESC, that `sent_to` gets while `act` runs.
    fn reports(&mut self, sent_to: u64, act: impl FnOnce(&mut Self)) -> Vec<String> {
        self.app.windows[0].tabs[0].active_pane_id = sent_to;
        let hex = self.bytes_sent(act);
        let bytes: Vec<u8> = hex.as_bytes().chunks(2).map(|h| u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap()).collect();
        let text = String::from_utf8(bytes).expect("SGR reports");
        text.split('\x1b').skip(1).map(str::to_string).collect()
    }

    fn assert_a_release_goes_to_the_pane_that_got_the_press(&mut self, ctx: &LoopCtx) {
        use crate::terminal::grid::MouseTracking;
        const LEFT: MouseButton = MouseButton::Left;
        const RIGHT: MouseButton = MouseButton::Right;
        let [left, right] = self.split_in_two(ctx);
        for pane in &self.app.windows[0].tabs[0].panes {
            let mut g = pane.grid.lock();
            g.modes.mouse_tracking = MouseTracking::Drag;
            g.modes.mouse_sgr = true;
        }
        let cols = self.app.windows[0].tabs[0].pane(left).expect("left pane").grid.lock().cols;
        let (from, to) = (self.cell_of(left, 1, 2), self.cell_of(right, 3, 4));

        let drag = |test: &mut Self| {
            test.move_to(ctx, from);
            test.mouse(ctx, ButtonState::Pressed, LEFT);
            test.move_to(ctx, to);
            test.mouse(ctx, ButtonState::Released, LEFT);
        };
        let expected = ["[<0;3;2M".to_string(), format!("[<32;{cols};4M"), format!("[<0;{cols};4m")];
        assert_eq!(self.reports(left, drag), expected, "at the edge of the pane that the pointer left");
        assert_eq!(self.reports(right, drag), [""; 0], "a drag and release without a press");

        // Shift keeps a press from the application, never the release of one it got.
        let seen = self.reports(left, |test| {
            test.move_to(ctx, from);
            test.mouse(ctx, ButtonState::Pressed, LEFT);
            test.mouse(ctx, ButtonState::Pressed, RIGHT);
            test.send(ctx, WindowEvent::ModifiersChanged(Mods { shift: true, ..Default::default() }));
            test.mouse(ctx, ButtonState::Released, LEFT);
            test.mouse(ctx, ButtonState::Released, RIGHT);
            // Selects, and copies nothing.
            test.mouse(ctx, ButtonState::Pressed, LEFT);
            test.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
            test.mouse(ctx, ButtonState::Released, LEFT);
        });
        assert_eq!(seen, ["[<0;3;2M", "[<2;3;2M", "[<0;3;2m", "[<2;3;2m"]);

        let seen = self.reports(left, |test| {
            test.mouse(ctx, ButtonState::Pressed, MouseButton::Side(8));
            test.mouse(ctx, ButtonState::Released, MouseButton::Side(8));
        });
        assert_eq!(seen, ["[<128;3;2M", "[<128;3;2m"], "a side button");

        // The tab bar takes the next press although a release never came.
        self.run(ctx, Action::NewTab);
        self.app.windows[0].active = 0;
        self.draw(ctx);
        let from = self.cell_of(left, 1, 2);
        self.move_to(ctx, from);
        self.mouse(ctx, ButtonState::Pressed, LEFT);
        self.drag_second_tab_out(ctx);
        self.release(ctx);
        assert_eq!(self.app.windows.len(), 2, "the tab was not torn off");
        self.app.windows.truncate(1);

        let to = self.cell_of(right, 3, 4);
        let seen = self.reports(right, |test| {
            test.move_to(ctx, from);
            test.mouse(ctx, ButtonState::Pressed, LEFT);
            test.app.on_child_exit(ctx, left, None);
            test.move_to(ctx, to);
            test.mouse(ctx, ButtonState::Released, LEFT);
        });
        assert_eq!(seen, [""; 0], "the pane that got the press is closed");
    }

    fn visible(&self) -> Vec<bool> {
        self.app.windows.iter().map(|s| s.window.is_visible() == Some(true)).collect()
    }

    fn assert_a_dock_click_brings_back_the_window_used_last(&mut self, ctx: &LoopCtx) {
        self.app.windows.truncate(1);
        for _ in 0..2 {
            self.open_window(ctx);
        }
        for used in [0, 2, 1] {
            let id = self.app.windows[used].window.id();
            self.app.window_event(ctx, id, WindowEvent::Focused(true));
            self.app.window_event(ctx, id, WindowEvent::Focused(false));
        }
        self.app.windows[0].window.set_visible(false);
        self.app.on_reopen(ctx);
        assert_eq!(self.visible(), [false, true, true], "a window is visible, yet another was brought up");

        self.app.windows.iter().for_each(|s| s.window.set_visible(false));
        self.app.on_reopen(ctx);
        assert_eq!(self.visible(), [false, true, false]);
        // A window that is only un-minimized never becomes key: no report would
        // take back a focus claimed here.
        assert!(self.app.windows.iter().all(|s| !s.focused), "a reopen claims the focus before the window reports it");

        // The last one used is closed: the one before it.
        self.app.windows.remove(1);
        self.app.windows.iter().for_each(|s| s.window.set_visible(false));
        self.app.on_reopen(ctx);
        assert_eq!(self.visible(), [false, true]);
        self.app.windows.truncate(1);
    }
}

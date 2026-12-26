//! `ConfigBox`: tabs, splits and torn-off windows keep their panes and their
//! window state right.

use super::*;
use crate::keymap::Action;
use crate::split::Direction;

impl ConfigBox {
    pub(super) fn assert_tabs_and_windows(&mut self, ctx: &LoopCtx) {
        // It could cover the box of a failure.
        self.app.windows[0].inspector.shown = false;
        self.send(ctx, WindowEvent::ModifiersChanged(Default::default()));
        self.assert_leaving_a_zoomed_split_resizes_its_pane(ctx);
        self.assert_a_torn_off_tab_leaves_the_find_box_behind(ctx);
        self.assert_a_failed_open_is_shown_in_the_window(ctx);
        self.assert_a_new_pane_knows_its_cell_size();
        self.assert_a_sliding_tab_is_dragged_from_where_it_is_drawn(ctx);
        // Closes the last window.
        self.assert_a_torn_off_tab_keeps_secure_keyboard_entry(ctx);
    }

    /// Run `action` in window 0; a pane it opens runs `program`.
    fn act_with(&mut self, ctx: &LoopCtx, action: Action, program: &str) {
        gui_bench::set_pane_program(vec![program.into()]);
        self.act(ctx, action);
        gui_bench::take_pane_program();
    }

    fn act(&mut self, ctx: &LoopCtx, action: Action) {
        let waker = self.app.waker.clone();
        run_action(&mut self.app.windows[0], action, &waker);
        self.app.process_window_requests(ctx);
    }

    /// One window with one tab of one pane.
    fn start_over(&mut self) {
        self.app.windows.truncate(1);
        let s = &mut self.app.windows[0];
        s.active = 0;
        s.tabs.truncate(1);
        while s.tabs[0].panes.len() > 1 {
            tabs::remove_split_pane(s, 0, s.tabs[0].panes[1].id);
        }
        window::sync_size(s);
    }

    /// Every pane on screen in window 0 has the size of its place, and so has its program.
    fn assert_panes_fit(&self, how: &str) {
        let s = &self.app.windows[0];
        let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands());
        let (cw, ch) = s.renderer.cell_size();
        let tab = &s.tabs[s.active];
        for rect in tab.compute_pane_rects(cols, rows) {
            let pane = tab.pane(rect.id).expect("pane on screen");
            let (cols, rows) = (rect.cols as u32, rect.rows as u32);
            let grid = { let g = pane.grid.lock(); (g.cols as u32, g.rows as u32) };
            assert_eq!(grid, (cols, rows), "{how}: grid");
            assert_eq!(pane.pty.size_for_test(), [cols, rows, cols * cw, rows * ch], "{how}: program");
        }
    }

    /// Split the active tab and select an upper pane as high in a window with a
    /// tab bar as in one without: a resize clears its highlights by itself.
    fn split_off_a_small_pane(&mut self, ctx: &LoopCtx) {
        self.act_with(ctx, Action::SplitDown, "/bin/cat");
        let s = &mut self.app.windows[0];
        let sizes = [0, 1].map(|bands| s.renderer.grid_size_for_tabs(bands));
        let tab = &mut s.tabs[s.active];
        let upper_rows = |tab: &crate::Tab| sizes.map(|(cols, rows)| tab.compute_pane_rects(cols, rows)[0].rows);
        for percent in 15..50 {
            let crate::split::SplitNode::Split { ratio, .. } = &mut tab.layout else { panic!("no split") };
            *ratio = percent as f32 / 100.0;
            let [without_bar, with_bar] = upper_rows(tab);
            if without_bar == with_bar { break; }
        }
        let [without_bar, with_bar] = upper_rows(tab);
        assert_eq!(without_bar, with_bar, "no such split in this window");
        tab.active_pane_id = tab.panes[0].id;
        window::sync_size(s);
    }

    /// Open the find box of window `at` on what its active pane shows.
    fn find_in(&mut self, at: usize) {
        let s = &mut self.app.windows[at];
        s.tabs[s.active].active_pane().expect("pane").grid.lock().feed_local("\x1b[2J\x1b[Hneedle needle");
        s.search.open();
        s.search.append_str("needle");
        search_ui::refresh_search(s);
        assert_eq!(self.matches(at), 2, "nothing was found");
    }

    /// Highlighted matches in the active pane of window `at`.
    fn matches(&self, at: usize) -> usize {
        let s = &self.app.windows[at];
        s.tabs[s.active].active_pane().expect("pane").grid.lock().search_status().1
    }

    fn assert_a_torn_off_tab_leaves_the_find_box_behind(&mut self, ctx: &LoopCtx) {
        self.start_over();
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.open_second_tab(ctx);
        self.split_off_a_small_pane(ctx);
        self.find_in(0);
        let bar = self.drag_second_tab_out(ctx);
        assert_eq!(self.app.windows.len(), 2, "no tab was torn off");
        assert!(!self.app.windows[1].search.is_open);
        assert_eq!(self.matches(1), 0, "highlights without a find box");
        let search = &self.app.windows[0].search;
        assert_eq!((search.is_open, search.pane_id, search.total), (false, None, 0), "a find box on a pane that left");

        // The way back, from a window with a find box of its own.
        self.find_in(1);
        self.send(ctx, WindowEvent::CursorMoved(bar));
        assert_eq!(self.app.windows.len(), 1, "the tab did not come back");
        self.release(ctx);
        assert_eq!(self.matches(0), 0, "highlights of the find box of the closed window");
    }

    /// A tab, split or window whose program cannot start opens nothing, and the
    /// window it was asked for in says so until a key is pressed.
    fn assert_a_failed_open_is_shown_in_the_window(&mut self, ctx: &LoopCtx) {
        self.start_over();
        self.act_with(ctx, Action::SplitRight, "/bin/cat");
        let shape = |app: &App| app.windows.iter().map(|s| (s.tabs.len(), s.tabs[0].panes.len())).collect::<Vec<_>>();
        for (action, title) in [
            (Action::NewTab, "Could not open a tab"),
            (Action::SplitRight, "Could not open a split"),
            (Action::NewWindow, "Could not open a window"),
        ] {
            // A split ends the zoom, also when it fails.
            self.act(ctx, Action::ToggleSplitZoom);
            window::set_first_pane_command(window::FirstPaneCommand {
                program: "/nonexistent/litty-shell".into(), argv: vec!["litty-shell".into()], cwd: None,
            });
            self.act(ctx, action);
            self.app.about_to_wait(ctx);
            assert_eq!(shape(&self.app), [(1, 2)], "{title}: something was opened");
            let lines = self.app.windows[0].config_notice.lines();
            assert_eq!(lines.first().map(String::as_str), Some(title));
            assert!(lines[1].contains("No such file"), "{title}: no reason in {lines:?}");
            self.assert_panes_fit(title);
            self.draw_held(ctx);
            self.type_char(ctx, "x");
            assert_eq!(self.titles(), [None], "{title}: a key does not close the box");
            if self.app.windows[0].tabs[0].zoomed_pane_id.is_some() {
                self.act(ctx, Action::ToggleSplitZoom);
            }
        }
    }

    /// Window `at` gets the focus from the window that has it, as AppKit reports it.
    fn focus(&mut self, ctx: &LoopCtx, at: usize) {
        for i in (0..self.app.windows.len()).filter(|&i| i != at) {
            if self.app.windows[i].focused { self.send_focus(ctx, i, false); }
        }
        self.send_focus(ctx, at, true);
    }

    fn send_focus(&mut self, ctx: &LoopCtx, at: usize, focused: bool) {
        let id = self.app.windows[at].window.id();
        self.app.window_event(ctx, id, WindowEvent::Focused(focused));
    }

    /// Whether Secure Keyboard Entry is held, and whether the menu shows it checked.
    fn secure() -> (bool, bool) {
        (platform::macos::secure_input_held_for_test(), platform::macos::secure_input_checked_for_test())
    }

    fn assert_a_torn_off_tab_keeps_secure_keyboard_entry(&mut self, ctx: &LoopCtx) {
        self.start_over();
        self.focus(ctx, 0);
        assert_eq!(Self::secure(), (false, false));
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        self.open_second_tab(ctx);
        self.act(ctx, Action::ToggleSecureInput);
        assert_eq!(Self::secure(), (true, true));

        let bar = self.drag_second_tab_out(ctx);
        assert_eq!(self.app.windows.len(), 2, "no tab was torn off");
        assert!(self.app.windows[1].secure_input, "the new window lost Secure Keyboard Entry");
        assert!(self.app.windows[0].secure_input);
        let platform::gui::WindowInner::Native(window) = &self.app.windows[1].window.0;
        let title = window.title_for_test();
        assert!(title.starts_with("🔒 "), "no lock in the title {title:?}");
        self.focus(ctx, 1);
        assert_eq!(Self::secure(), (true, true));

        // Dragged back: its window closes, and the other one gets the focus.
        self.send(ctx, WindowEvent::CursorMoved(bar));
        assert_eq!(self.app.windows.len(), 1, "the tab did not come back");
        self.release(ctx);
        assert_eq!(Self::secure(), (false, false), "held for a window that is gone");
        self.focus(ctx, 0);
        assert_eq!(Self::secure(), (true, true));

        // Each window has its own from then on.
        self.tear_off_second_tab(ctx);
        self.focus(ctx, 1);
        let waker = self.app.waker.clone();
        run_action(&mut self.app.windows[1], Action::ToggleSecureInput, &waker);
        assert_eq!(Self::secure(), (false, false));
        self.focus(ctx, 0);
        assert_eq!(Self::secure(), (true, true));
        self.focus(ctx, 1);
        assert_eq!(Self::secure(), (false, false));
        self.focus(ctx, 0);
        // Another app comes to the front.
        self.send_focus(ctx, 0, false);
        assert!(!Self::secure().0, "held while Litty is in the background");
        self.focus(ctx, 0);

        for left in [1, 0] {
            self.app.windows[0].requests.close = true;
            self.app.process_window_requests(ctx);
            assert_eq!(self.app.windows.len(), left);
            assert_eq!(Self::secure(), (false, false), "{left} windows left");
        }
    }

    /// A press on a tab that still slides, then a move: the tab moves by as much
    /// as the pointer from where it was last drawn, also when it slid on while held.
    fn assert_a_sliding_tab_is_dragged_from_where_it_is_drawn(&mut self, ctx: &LoopCtx) {
        const MOVE: i32 = 2;
        for held_until_settled in [false, true] {
            self.start_over();
            self.open_second_tab(ctx);
            let s = &mut self.app.windows[0];
            s.tab_anim.begin_drag(0);
            s.tab_anim.set_dragged_shift(6);
            s.tab_anim.end_drag();
            self.draw(ctx);
            let s = &self.app.windows[0];
            let shift = s.tab_anim.shifts()[0];
            assert!(shift > 0, "the first tab is not sliding");
            // A column of the first tab only: left of the second tab's slot.
            let col = shift as usize + 3;
            let x = |col: usize| s.renderer.cell_origin_px(0, col, s.bands()).0 + 1.0;
            let y = s.renderer.chrome_height() * 0.75;
            let (press, to) = (PhysicalPosition::new(x(col), y), PhysicalPosition::new(x(col + MOVE as usize), y));
            self.send(ctx, WindowEvent::CursorMoved(press));
            self.send(ctx, WindowEvent::MouseInput { state: ButtonState::Pressed, button: MouseButton::Left });
            assert_eq!(self.app.windows[0].active, 0, "the press missed the tab");
            let mut drawn = shift;
            while held_until_settled && drawn != 0 {
                std::thread::yield_now();
                self.draw(ctx);
                drawn = self.app.windows[0].tab_anim.shifts()[0];
            }
            self.send(ctx, WindowEvent::CursorMoved(to));
            let s = &self.app.windows[0];
            assert_eq!(s.tab_anim.dragged(), Some(0), "no drag, or the tabs swapped");
            assert_eq!(s.tab_anim.shifts()[0], drawn + MOVE, "the tab jumped (held until settled: {held_until_settled})");
            self.release(ctx);
        }
    }

    /// Else its first layout would look like a change and signal the program.
    fn assert_a_new_pane_knows_its_cell_size(&self) {
        gui_bench::set_pane_program(vec!["/bin/cat".into()]);
        let pane = window::spawn_pane(crate::next_id(), 80, 24, (8, 16), None, None, &self.app.waker).expect("spawn cat");
        assert_eq!(pane.grid.lock().cell_px, (8, 16));
        assert_eq!(pane.pty.size_for_test(), [80, 24, 640, 384]);
    }

    fn assert_leaving_a_zoomed_split_resizes_its_pane(&mut self, ctx: &LoopCtx) {
        for (how, action) in [
            ("neighbour", Action::Navigate(Direction::Left)),
            ("previous", Action::PrevSplit),
            ("next", Action::NextSplit),
            ("close", Action::CloseTab),
        ] {
            self.start_over();
            self.act_with(ctx, Action::SplitRight, "/bin/cat");
            self.act(ctx, Action::ToggleSplitZoom);
            let zoomed = self.active_pane().0;
            assert_eq!(self.app.windows[0].tabs[0].zoomed_pane_id, Some(zoomed), "{how}");
            self.assert_panes_fit("zoomed");
            self.app.windows[0].config.confirm_close_surface = crate::config::ConfirmClose::Never;
            self.act(ctx, action);
            assert_ne!(self.active_pane().0, zoomed, "{how}: the focus did not move");
            assert_eq!(self.app.windows[0].tabs[0].zoomed_pane_id, None, "{how}");
            self.assert_panes_fit(how);
        }

        // Nothing there: the focus and with it the zoom stay.
        self.start_over();
        self.act_with(ctx, Action::SplitRight, "/bin/cat");
        self.act(ctx, Action::ToggleSplitZoom);
        let zoomed = self.active_pane().0;
        self.act(ctx, Action::Navigate(Direction::Right));
        assert_eq!(self.app.windows[0].tabs[0].zoomed_pane_id, Some(zoomed), "no pane to the right");
        self.assert_panes_fit("no pane to the right");
    }
}

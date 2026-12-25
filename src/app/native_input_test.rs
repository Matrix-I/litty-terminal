//! `ConfigBox`: pointer and input method events reach the pane they belong to.

use super::*;
use crate::keymap::Action;

impl ConfigBox {
    pub(super) fn assert_input_goes_to_its_pane(&mut self, ctx: &LoopCtx) {
        self.assert_a_composed_word_stays_in_its_pane(ctx);
        self.assert_a_dock_click_brings_back_the_window_used_last(ctx);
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

        // The last one used is closed: the one before it.
        self.app.windows.remove(1);
        self.app.windows.iter().for_each(|s| s.window.set_visible(false));
        self.app.on_reopen(ctx);
        assert_eq!(self.visible(), [false, true]);
        self.app.windows.truncate(1);
    }
}

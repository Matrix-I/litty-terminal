//! `ConfigBox`: tabs, splits and torn-off windows keep their panes and their
//! window state right.

use super::*;
use crate::keymap::Action;
use crate::split::Direction;

impl ConfigBox {
    pub(super) fn assert_tabs_and_windows(&mut self, ctx: &LoopCtx) {
        self.assert_leaving_a_zoomed_split_resizes_its_pane(ctx);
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

//! Tab and split-pane lifecycle and navigation for one window.

use super::state::State;
use super::window::refresh_tab_titles;
use super::window::spawn_pane;
use super::window::{sync_size, sync_size_after_user_resize};
use super::window::tab_title;
use super::tab_tearoff::{follow_torn_window, tear_off_while_dragging};
use crate::render::renderer::{strip_columns, tab_span};
use crate::platform::gui::WindowId;

use crate::platform;
use crate::{config, split};
use crate::{next_id, Pane, Tab, Waker};


use crate::split::{Direction, PaneRect, SplitDirection};

/// Title of the box shown when a tab did not open.
const TAB_FAILED: &str = "Could not open a tab";

pub(super) fn open_fresh_tab(
    s: &mut State,
    waker: &Waker,
) {
    s.occluded = false;
    let sz = s.window.inner_size();
    s.renderer.resize(sz.width, sz.height);
    let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands_for(s.tabs.len() + 1));
    let (cw, ch) = s.renderer.cell_size();
    let tab_id = next_id();
    let pane_id = next_id();
    match spawn_pane(
        pane_id,
        cols,
        rows,
        (cw, ch),
        None,
        Some(s.config.shell_setup()),
        waker,
    ) {
        Ok(pane) => {
            let mut tab = Tab::new(tab_id, pane);
            let title = tab_title(&mut tab, std::time::Instant::now() + crate::probe::REFRESH_WAIT);
            s.tabs = vec![tab];
            s.tab_titles = vec![title];
            s.active = 0;
            s.pointer.hovered_link = None;
            s.pointer.selecting = false;
            s.pointer.drag_moved = false;
            s.pointer.last_click_time = None;
            s.pointer.last_click_cell = None;
            s.pointer.active_click_pane_id = None;
            s.cursor_blink_epoch = std::time::Instant::now();
            s.window.set_visible(true);
            s.window.focus_window();
            platform::activate_app();
            sync_size(s);
            s.renderer.invalidate();
            s.window.request_redraw();
        }
        Err(e) => s.report_failure(TAB_FAILED, &e),
    }
}

pub(super) fn duplicate_active_tab(
    s: &mut State,
    waker: &Waker,
) {
    if s.tabs.is_empty() {
        open_fresh_tab(s, waker);
        return;
    }
    let cwd = s.tabs.get_mut(s.active).and_then(|t| t.active_pane_mut()?.cwd());
    let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands_for(s.tabs.len() + 1));
    let (cw, ch) = s.renderer.cell_size();
    let id = next_id();
    let pane_id = next_id();
    match spawn_pane(
        pane_id,
        cols,
        rows,
        (cw, ch),
        cwd.as_deref(),
        Some(s.config.shell_setup()),
        waker,
    ) {
        Ok(pane) => {
            let mut tab = Tab::new(id, pane);
            let title = tab_title(&mut tab, std::time::Instant::now() + crate::probe::REFRESH_WAIT);
            let insert_at = (s.active + 1).min(s.tabs.len());
            s.tabs.insert(insert_at, tab);
            s.tab_titles.insert(insert_at, title);
            s.active = insert_at;
            s.window.set_visible(true);
            sync_size(s);
            s.renderer.invalidate();
            s.window.request_redraw();
        }
        Err(e) => s.report_failure(TAB_FAILED, &e),
    }
}

/// Title of the notice shown once when a close went ahead without a dialog.
const CLOSE_NO_DIALOG_TITLE: &str = "Closed without confirmation";
/// Body of that notice.
const CLOSE_NO_DIALOG_BODY: &str = "Litty could not show a confirmation dialog (zenity is missing or cannot open a window), so it closed without asking. Install zenity, or set `confirm-close-surface = false` in ~/.litty/config to close without asking.";
/// Set once the close notice was shown in this process.
static CLOSE_NO_DIALOG_NOTICE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ask before closing `panes` per `confirm-close-surface`; `true` = go ahead.
pub(super) fn confirm_close<'a>(cfg: &config::Config, panes: impl Iterator<Item = &'a Pane>, what: &str) -> bool {
    confirm_close_with(cfg, panes, what, platform::confirm_if_available, || {
        notice_once(&CLOSE_NO_DIALOG_NOTICE, || {
            eprintln!("litty: {CLOSE_NO_DIALOG_TITLE}: {CLOSE_NO_DIALOG_BODY}");
            crate::platform::process::show_notification(CLOSE_NO_DIALOG_TITLE, CLOSE_NO_DIALOG_BODY);
        });
    })
}

/// Run `show` only the first time `flag` is taken.
fn notice_once(flag: &std::sync::atomic::AtomicBool, show: impl FnOnce()) {
    if crate::paste::take_once(flag) {
        show();
    }
}

/// `confirm_close` with the dialog and the notice injected. A dialog that
/// cannot be shown (`ask` returns `None`) never traps the user: the close
/// goes ahead and `on_no_dialog` explains it.
fn confirm_close_with<'a>(
    cfg: &config::Config, mut panes: impl Iterator<Item = &'a Pane>, what: &str,
    ask: impl FnOnce(&str, &str, &str) -> Option<bool>, on_no_dialog: impl FnOnce(),
) -> bool {
    use config::ConfirmClose;
    if cfg.confirm_close_surface == ConfirmClose::Never {
        return true;
    }
    let running = panes.any(|p| p.pty.has_running_process());
    if !running && cfg.confirm_close_surface == ConfirmClose::Running {
        return true;
    }
    let text = if running { "A program is still running. Closing will end it." } else { "The terminal will be closed." };
    let (title, button) = match what {
        "Litty" => ("Quit Litty?".to_string(), "Quit"),
        _ => (format!("Close {what}?"), "Close"),
    };
    match ask(&title, text, button) {
        Some(answer) => answer,
        None => {
            on_no_dialog();
            true
        }
    }
}

/// The window's last tab is gone: `App` closes the window. Closing the last
/// window keeps the app running in the Dock on macOS (at 0% CPU, with no window
/// left), where a Dock click opens a new one; an `-e` run, and any run
/// elsewhere, exits.
pub(super) fn close_last_window(s: &mut State) {
    s.requests.close = true;
}

pub(super) fn select_tab(s: &mut State, idx: usize) {
    if idx < s.tabs.len() && idx != s.active {
        s.active = idx;
        s.tabs[idx].bell = false;
        sync_size(s);
        refresh_tab_titles(s);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}

pub(super) fn close_active_tab(s: &mut State) {
    if s.tabs.is_empty() {
        close_last_window(s);
        return;
    }
    let removed = s.tabs.remove(s.active);
    for p in &removed.panes {
        s.invalidate_pane_state(p.id);
    }
    if s.tabs.is_empty() {
        close_last_window(s);
        return;
    }
    if s.active >= s.tabs.len() {
        s.active = s.tabs.len() - 1;
    }
    sync_size(s);
    refresh_tab_titles(s);
    s.renderer.invalidate();
    s.window.request_redraw();
    platform::release_free_memory();
}

pub(super) fn close_tab_at(s: &mut State, idx: usize) {
    if idx >= s.tabs.len() {
        return;
    }
    let tab = &s.tabs[idx];
    if !confirm_close(&s.config, tab.panes.iter(), "this tab") {
        return;
    }
    let removed = s.tabs.remove(idx);
    for p in &removed.panes {
        s.invalidate_pane_state(p.id);
    }
    if s.tabs.is_empty() {
        close_last_window(s);
        return;
    }
    if s.active >= s.tabs.len() {
        s.active = s.tabs.len() - 1;
    } else if idx < s.active {
        s.active -= 1;
    }
    sync_size(s);
    refresh_tab_titles(s);
    s.renderer.invalidate();
    s.window.request_redraw();
    platform::release_free_memory();
}

/// Where a split of pane `id` starts: the foreground program's directory.
fn split_cwd(tab: &mut Tab, id: u64) -> Option<String> {
    tab.pane_mut(id).and_then(Pane::os_cwd)
}

pub(super) fn split_active_pane(
    s: &mut State,
    direction: SplitDirection,
    waker: &Waker,
) {
    if s.tabs.is_empty() {
        return;
    }
    let (total_cols, total_rows) = s.renderer.grid_size_for_tabs(s.bands());
    let (cw, ch) = s.renderer.cell_size();

    let tab = &mut s.tabs[s.active];
    tab.zoomed_pane_id = None;

    let target_id = tab.active_pane_id;
    let new_id = next_id();

    let cwd = split_cwd(tab, target_id);

    tab.layout.split_pane(target_id, new_id, direction);

    let rects = tab.compute_pane_rects(total_cols, total_rows);
    let new_rect = rects.iter().find(|r| r.id == new_id).copied().unwrap_or(PaneRect {
        id: new_id,
        col: 0,
        row: 0,
        cols: total_cols.max(1),
        rows: total_rows.max(1),
        has_border_right: false,
        has_border_bottom: false,
    });

    match spawn_pane(
        new_id,
        new_rect.cols,
        new_rect.rows,
        (cw, ch),
        cwd.as_deref(),
        Some(s.config.shell_setup()),
        waker,
    ) {
        Ok(new_pane) => {
            tab.panes.push(new_pane);
            tab.active_pane_id = new_id;
            sync_size(s);
            refresh_tab_titles(s);
            s.renderer.invalidate();
            s.window.request_redraw();
        }
        Err(e) => {
            tab.layout.remove_pane(new_id);
            // The pane that was split may have been zoomed.
            sync_size(s);
            s.report_failure("Could not open a split", &e);
        }
    }
}

pub(super) fn close_active_pane_or_tab(s: &mut State) {
    if s.tabs.is_empty() {
        close_last_window(s);
        return;
    }
    let Some(pane) = s.tabs[s.active].active_pane() else {
        s.tabs.remove(s.active);
        if s.tabs.is_empty() {
            close_last_window(s);
        } else if s.active >= s.tabs.len() {
            s.active = s.tabs.len() - 1;
        }
        return;
    };
    if !confirm_close(&s.config, std::iter::once(pane), "this terminal") {
        return;
    }
    let tab = &s.tabs[s.active];
    if tab.panes.len() > 1 {
        let closing_id = tab.active_pane_id;
        remove_split_pane(s, s.active, closing_id);
    } else {
        close_active_tab(s);
    }
}

/// Remove one pane of a split tab, closed by the user or ended by itself.
pub(super) fn remove_split_pane(s: &mut State, tab_pos: usize, pane_id: u64) {
    let (total_cols, total_rows) = s.renderer.grid_size_for_tabs(s.bands());
    s.tabs[tab_pos].remove_pane(pane_id, total_cols, total_rows);
    s.invalidate_pane_state(pane_id);
    sync_size(s);
    refresh_tab_titles(s);
    s.renderer.invalidate();
    s.window.request_redraw();
    platform::release_free_memory();
}

pub(super) fn navigate_split_directional(s: &mut State, dir: Direction) -> bool {
    if s.tabs.is_empty() {
        return false;
    }
    let (total_cols, total_rows) = s.renderer.grid_size_for_tabs(s.bands());
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return false;
    }
    // A zoomed pane covers its neighbors: look for one without the zoom.
    let zoomed = tab.zoomed_pane_id.take();
    let rects = tab.compute_pane_rects(total_cols, total_rows);
    if let Some(next_id) = split::find_directional_neighbor(&rects, tab.active_pane_id, dir) {
        tab.active_pane_id = next_id;
        if zoomed.is_some() {
            sync_size(s);
        }
        refresh_tab_titles(s);
        s.renderer.invalidate();
        s.window.request_redraw();
        true
    } else {
        tab.zoomed_pane_id = zoomed;
        false
    }
}

pub(super) fn cycle_split(s: &mut State, forward: bool) {
    if s.tabs.is_empty() {
        return;
    }
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return;
    }
    let zoomed = tab.zoomed_pane_id.take();
    let mut ids = Vec::new();
    tab.layout.all_pane_ids(&mut ids);
    if ids.is_empty() {
        return;
    }
    let cur_pos = ids.iter().position(|&id| id == tab.active_pane_id).unwrap_or(0);
    let next_pos = if forward {
        (cur_pos + 1) % ids.len()
    } else {
        (cur_pos + ids.len() - 1) % ids.len()
    };
    tab.active_pane_id = ids[next_pos];
    if zoomed.is_some() {
        sync_size(s);
    }
    refresh_tab_titles(s);
    s.renderer.invalidate();
    s.window.request_redraw();
}

pub(super) fn toggle_split_zoom(s: &mut State) {
    if s.tabs.is_empty() {
        return;
    }
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return;
    }
    if tab.zoomed_pane_id.is_some() {
        tab.zoomed_pane_id = None;
    } else {
        tab.zoomed_pane_id = Some(tab.active_pane_id);
    }
    sync_size(s);
    refresh_tab_titles(s);
    s.renderer.invalidate();
    s.window.request_redraw();
}

pub(super) fn equalize_splits(s: &mut State) {
    if s.tabs.is_empty() {
        return;
    }
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return;
    }
    tab.layout.equalize();
    sync_size(s);
    s.renderer.invalidate();
    s.window.request_redraw();
}

pub(super) fn resize_active_split(s: &mut State, dir: Direction) {
    if s.tabs.is_empty() {
        return;
    }
    // The area `sync_size` lays the tab out in, so one press is one cell.
    let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands());
    let area = split::Rect { col: 0, row: 0, cols, rows };
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return;
    }
    if tab.layout.adjust_ratio(tab.active_pane_id, dir, area) {
        sync_size_after_user_resize(s);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn always_ask() -> config::Config {
        config::Config { confirm_close_surface: config::ConfirmClose::Always, ..Default::default() }
    }

    #[test]
    fn close_goes_ahead_and_explains_when_no_dialog_can_be_shown() {
        let mut noticed = 0;
        assert!(confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| None, || noticed += 1));
        assert_eq!(noticed, 1);
    }

    #[test]
    fn a_shown_dialog_decides_and_no_notice_is_given() {
        let mut noticed = 0;
        assert!(!confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| Some(false), || noticed += 1));
        assert!(confirm_close_with(&always_ask(), std::iter::empty(), "this tab", |_, _, _| Some(true), || noticed += 1));
        assert_eq!(noticed, 0);
    }

    #[test]
    fn the_notice_is_shown_only_once_per_flag() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        let mut shown = 0;
        notice_once(&flag, || shown += 1);
        notice_once(&flag, || shown += 1);
        assert_eq!(shown, 1);
    }

    #[test]
    fn close_dialog_names_what_is_closed() {
        let mut asked = None;
        confirm_close_with(
            &always_ask(),
            std::iter::empty(),
            "Litty",
            |t, x, b| {
                asked = Some((t.to_string(), x.to_string(), b.to_string()));
                Some(true)
            },
            || {},
        );
        assert_eq!(asked, Some(("Quit Litty?".into(), "The terminal will be closed.".into(), "Quit".into())));
    }

    #[test]
    fn test_tab_active_pane_empty_panes_does_not_panic() {
        use crate::split::SplitNode;
        let mut tab = Tab {
            id: 1,
            panes: Vec::new(),
            layout: SplitNode::new_leaf(1),
            active_pane_id: 1,
            zoomed_pane_id: None,
            bell: false,
        };
        assert!(tab.active_pane().is_none());
        assert!(tab.active_pane_mut().is_none());
    }
}

/// Move the item at `from` to `to`, shifting those in between by one.
fn rotate_range<T>(items: &mut [T], from: usize, to: usize) {
    if from < to {
        items[from..=to].rotate_left(1);
    } else {
        items[to..=from].rotate_right(1);
    }
}

/// Move a tab without changing the identity of the active session.
fn move_tab<T>(tabs: &mut [T], active: &mut usize, from: usize, to: usize) -> bool {
    if from >= tabs.len() || to >= tabs.len() || from == to {
        return false;
    }
    rotate_range(tabs, from, to);
    *active = if *active == from {
        to
    } else if from < *active && *active <= to {
        *active - 1
    } else if to <= *active && *active < from {
        *active + 1
    } else {
        *active
    };
    true
}

/// A drag follows the session ID even if tabs are inserted or closed meanwhile.
pub(super) struct TabDrag {
    id: u64,
    /// Pointer position at the press; `None` once the drag threshold has been passed.
    start: Option<(f64, f64)>,
    /// Columns between the tab's left edge and the pointer's column at the press, taken
    /// once the drag starts (`begin_tab_drag` leaves it 0 until then).
    grab_col: f64,
    detach: Detach,
    /// Where the last swap happened, so the opposite swap needs a real retreat.
    swap: Option<Swap>,
}

/// A swap of the dragged tab: its left column then, and the direction it moved (+1 right).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Swap {
    left: i32,
    dir: i32,
}

/// Whether the held tab has left the tab bar for a window of its own.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Detach {
    No,
    /// Taken out of this window; `App` has not opened its window yet.
    Pending,
    /// Held in this window, whose events keep arriving here while the pointer moves.
    Following(WindowId),
}

impl TabDrag {
    fn new(id: u64, at: (f64, f64)) -> Self {
        Self { id, start: Some(at), grab_col: 0.0, detach: Detach::No, swap: None }
    }

    /// The drag continues in a window whose tab bar the tab entered, held `grab_col` columns
    /// from the tab's left edge. The press threshold was passed long ago.
    pub(super) fn resume(mut self, grab_col: f64) -> Self {
        self.start = None;
        self.grab_col = grab_col;
        self.detach = Detach::No;
        self.swap = None;
        self
    }

    /// Session ID of the held tab.
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    /// The tab left this window; its new window is moved with the pointer from now on.
    pub(super) fn mark_detached(&mut self) {
        self.detach = Detach::Pending;
    }

    pub(super) fn is_detached(&self) -> bool {
        self.detach != Detach::No
    }

    /// `App` opened the window that now holds the tab.
    pub(super) fn follow(&mut self, window: WindowId) {
        if self.detach == Detach::Pending {
            self.detach = Detach::Following(window);
        }
    }

    /// The window to move under the pointer, once it exists.
    pub(super) fn follower(&self) -> Option<WindowId> {
        match self.detach {
            Detach::Following(window) => Some(window),
            Detach::No | Detach::Pending => None,
        }
    }

    /// Whether the pointer at `at` has moved far enough on either axis to drag;
    /// a drag straight down must be able to tear the tab off (ISSUE-024).
    fn update(&mut self, at: (f64, f64), scale: f64) -> bool {
        const DRAG_THRESHOLD: f64 = 5.0;
        let limit = DRAG_THRESHOLD * scale;
        if self.start.is_some_and(|(x, y)| (at.0 - x).abs() < limit && (at.1 - y).abs() < limit) {
            return false;
        }
        self.start = None;
        true
    }
}

/// Left column of a dragged tab `width` columns wide: it follows the pointer
/// (which holds it `grab_col` columns from its left edge) but stays inside the strip.
fn dragged_left_col(pointer_col: f64, grab_col: f64, width: usize, total: usize) -> i32 {
    let max_left = total.saturating_sub(width) as f64;
    (pointer_col - grab_col).round().clamp(0.0, max_left) as i32
}

/// Share of its own width a dragged tab must overlap a neighbour's slot before they swap.
const SWAP_OVERLAP: f64 = 0.2;
/// Share of its own width the tab must retreat after a swap before it may swap back.
/// A swap moves the tab by a whole slot, so right after it the tab overlaps the slot it
/// just left by far more than `SWAP_OVERLAP`; without this margin it would swap straight back.
const SWAP_RETREAT: f64 = 0.1;

/// Slot a tab dragged from `from` (left edge at column `left`) belongs in: it moves past
/// every neighbour whose slot it overlaps by at least `SWAP_OVERLAP` of its own width,
/// except that undoing the `last` swap needs a retreat of `SWAP_RETREAT`.
fn reorder_target(left: i32, from: usize, n: usize, total: usize, last: Option<Swap>) -> usize {
    let (c0, c1) = tab_span(total, n, from);
    let width = (c1 - c0) as f64;
    let (l, right) = (f64::from(left), f64::from(left) + width);
    let need = SWAP_OVERLAP * width;
    let mut to = from;
    for j in from + 1..n {
        let (j0, _) = tab_span(total, n, j);
        if right - j0 as f64 >= need { to = j } else { break }
    }
    if to == from {
        for j in (0..from).rev() {
            let (_, j1) = tab_span(total, n, j);
            if j1 as f64 - l >= need { to = j } else { break }
        }
    }
    let dir = (to as i32 - from as i32).signum();
    // Columns the tab has moved back against the direction of the last swap.
    let retreat = last.filter(|swap| swap.dir == -dir).map(|swap| f64::from((swap.left - left) * swap.dir));
    if retreat.is_some_and(|columns| columns < SWAP_RETREAT * width) {
        return from;
    }
    to
}

/// Start tracking a press on tab `index`; it becomes a drag once the pointer moves.
pub(super) fn begin_tab_drag(s: &mut State, index: usize) {
    s.pointer.tab_drag = Some(TabDrag::new(s.tabs[index].id, s.pointer.mouse_pos));
}

/// Finish a drag: the tab slides from where it was dropped into its slot.
/// Returns whether a press on a tab was being tracked.
pub(super) fn end_tab_drag(s: &mut State) -> bool {
    let tracked = s.pointer.tab_drag.take().is_some();
    if s.tab_anim.dragged().is_some() {
        s.tab_anim.end_drag();
        s.window.request_redraw();
    }
    if tracked {
        // The drag may have changed which tab is active; the title bar and window
        // title would otherwise stay stale until the next click.
        refresh_tab_titles(s);
    }
    tracked
}

/// Pointer moved while a tab is held: follow it, and swap with a neighbour when
/// the dragged tab's centre crosses into that neighbour's slot.
pub(super) fn drag_tab(s: &mut State) {
    let Some(drag) = s.pointer.tab_drag.as_mut() else { return };
    let x = s.pointer.mouse_pos.0;
    let press = drag.start;
    if !drag.update(s.pointer.mouse_pos, s.window.scale_factor()) {
        return;
    }
    if drag.is_detached() {
        follow_torn_window(s);
        return;
    }
    let id = drag.id;
    let Some(from) = s.tabs.iter().position(|tab| tab.id == id) else {
        end_tab_drag(s);
        return;
    };
    if let Some((press_x, _)) = press {
        // From where the tab is drawn now, not its slot: one that still slides, or
        // slid on since the press, must not jump.
        let (slot, _) = tab_span(s.renderer.grid_size().0, s.tabs.len(), from);
        let left = slot as f64 + f64::from(s.renderer.drawn_tab_shift(from));
        drag.grab_col = s.renderer.column_at(press_x) - left;
    }
    let grab_col = drag.grab_col;
    s.tab_anim.begin_drag(from);
    if tear_off_while_dragging(s) {
        return;
    }
    let (n, total) = (s.tabs.len(), s.renderer.grid_size().0);
    let pointer_col = s.renderer.column_at(x);
    let (c0, c1) = tab_span(total, n, from);
    let mut left = dragged_left_col(pointer_col, grab_col, c1 - c0, strip_columns(total));

    let last = s.pointer.tab_drag.as_ref().and_then(|drag| drag.swap);
    let to = reorder_target(left, from, n, total, last);
    let mut slot = c0;
    if to != from && move_tab(&mut s.tabs, &mut s.active, from, to) {
        // Titles are cached in tab order; moving them avoids querying PTY state.
        if from.max(to) < s.tab_titles.len() {
            rotate_range(&mut s.tab_titles, from, to);
        }
        s.tab_anim.moved(from, to, total);
        refresh_tab_titles(s);
        if let Some(drag) = s.pointer.tab_drag.as_mut() {
            drag.swap = Some(Swap { left, dir: (to as i32 - from as i32).signum() });
        }
        let (n0, n1) = tab_span(total, n, to);
        slot = n0;
        // The new slot can be a column wider, so the clamp must use its width.
        left = dragged_left_col(pointer_col, grab_col, n1 - n0, strip_columns(total));
    }
    s.tab_anim.set_dragged_shift(left - slot as i32);
    s.window.request_redraw();
}

#[cfg(test)]
mod reorder_tests {
    use super::{dragged_left_col, move_tab, reorder_target, Swap, TabDrag};

    #[test]
    fn a_twenty_percent_overlap_swaps_with_the_neighbour() {
        // Four tabs of 20 columns in an 80-column strip.
        assert_eq!(reorder_target(20, 1, 4, 80, None), 1, "exactly in its own slot");
        assert_eq!(reorder_target(23, 1, 4, 80, None), 1, "3 of 20 columns into the next slot");
        assert_eq!(reorder_target(24, 1, 4, 80, None), 2, "4 of 20 columns into the next slot");
        assert_eq!(reorder_target(17, 1, 4, 80, None), 1, "3 of 20 columns into the previous slot");
        assert_eq!(reorder_target(16, 1, 4, 80, None), 0, "4 of 20 columns into the previous slot");
        assert_eq!(reorder_target(60, 0, 4, 80, None), 3, "a long drag passes several tabs at once");
    }

    #[test]
    fn swapping_back_needs_a_retreat_so_the_tab_does_not_flap() {
        let swap = Some(Swap { left: 24, dir: 1 });
        // Just swapped right at left=24: the tab now sits at index 2 but over slot 1.
        assert_eq!(reorder_target(24, 2, 4, 80, swap), 2, "no retreat yet");
        assert_eq!(reorder_target(23, 2, 4, 80, swap), 2, "1 column back is not enough");
        assert_eq!(reorder_target(22, 2, 4, 80, swap), 1, "2 columns (10%) back swaps again");
        assert_eq!(reorder_target(30, 2, 4, 80, swap), 2, "moving on to the right keeps the slot");
    }

    #[test]
    fn sweeping_the_pointer_one_way_swaps_each_slot_once() {
        let (n, total) = (4, 80);
        for (range, dir) in [((0..60).collect::<Vec<i32>>(), 1), ((0..60).rev().collect(), -1)] {
            let mut at = if dir == 1 { 0 } else { 3 };
            let mut last = None;
            let mut swaps = 0;
            for left in range {
                let to = reorder_target(left, at, n, total, last);
                if to != at {
                    last = Some(Swap { left, dir: (to as i32 - at as i32).signum() });
                    at = to;
                    swaps += 1;
                }
            }
            assert_eq!(swaps, 3, "dir={dir}");
            assert_eq!(at, if dir == 1 { 3 } else { 0 });
        }
    }

    #[test]
    fn a_resumed_drag_is_attached_and_active_at_once() {
        let mut drag = TabDrag::new(7, (100.0, 10.0));
        drag.mark_detached();
        assert!(drag.is_detached());
        let mut drag = drag.resume(9.0);
        assert!(!drag.is_detached(), "the tab sits in a tab bar again");
        assert_eq!((drag.id(), drag.grab_col), (7, 9.0));
        assert!(drag.update((100.0, 10.0), 1.0), "no press threshold is applied again");
    }

    #[test]
    fn dragged_tab_follows_the_pointer_and_stays_inside_the_strip() {
        // Grabbed 3 columns from its left edge, 20 columns wide, 80-column strip.
        assert_eq!(dragged_left_col(33.0, 3.0, 20, 80), 30);
        assert_eq!(dragged_left_col(33.4, 3.0, 20, 80), 30, "rounds to a whole column");
        assert_eq!(dragged_left_col(33.6, 3.0, 20, 80), 31);
        assert_eq!(dragged_left_col(-40.0, 3.0, 20, 80), 0, "clamped at the left edge");
        assert_eq!(dragged_left_col(500.0, 3.0, 20, 80), 60, "clamped so the tab ends at the strip");
        assert_eq!(dragged_left_col(10.0, 0.0, 90, 80), 0, "a tab wider than the strip stays at 0");
        // Slots of an 81-column strip with two tabs are 40 and 41 wide: the clamp
        // must use the width of the slot the tab now occupies.
        assert_eq!(dragged_left_col(200.0, 0.0, 40, 81), 41);
        assert_eq!(dragged_left_col(200.0, 0.0, 41, 81), 40);
    }

    #[test]
    fn a_drag_starts_attached_and_follows_only_after_it_is_detached() {
        let mut drag = TabDrag::new(7, (0.0, 0.0));
        assert!(!drag.is_detached());
        assert_eq!(drag.follower(), None);
        drag.mark_detached();
        assert!(drag.is_detached());
        assert_eq!(drag.follower(), None, "its window does not exist yet");
    }

    #[test]
    fn drag_threshold_scales_and_stays_started_when_returning_to_origin() {
        for scale in [1.0, 2.0] {
            for direction in [-1.0, 1.0] {
                let mut drag = TabDrag::new(42, (100.0, 20.0));
                assert!(!drag.update((100.0 + direction * 4.0 * scale, 20.0), scale));
                assert!(drag.update((100.0 + direction * 5.0 * scale, 20.0), scale));
                assert!(drag.update((100.0, 20.0), scale));
                assert_eq!(drag.id, 42);
            }
        }
    }

    #[test]
    fn a_vertical_drag_passes_the_threshold_too() {
        // ISSUE-024: dragging a tab straight down never started the drag, so the
        // tab could not be torn off.
        for scale in [1.0, 2.0] {
            for direction in [-1.0, 1.0] {
                let mut drag = TabDrag::new(42, (100.0, 20.0));
                assert!(!drag.update((100.0, 20.0 + direction * 4.0 * scale), scale));
                assert!(drag.update((100.0, 20.0 + direction * 5.0 * scale), scale));
            }
        }
    }

    #[test]
    fn reordering_preserves_order_and_active_identity_in_both_directions() {
        for from in 0..4 {
            for to in 0..4 {
                for selected in 0..4 {
                    let mut tabs = [0, 1, 2, 3];
                    let mut active = selected;
                    assert_eq!(move_tab(&mut tabs, &mut active, from, to), from != to);
                    let mut expected = vec![0, 1, 2, 3];
                    let moved = expected.remove(from);
                    expected.insert(to, moved);
                    assert_eq!(tabs.as_slice(), expected);
                    assert_eq!(tabs[active], selected);
                }
            }
        }
    }

    #[test]
    fn invalid_and_empty_moves_leave_state_unchanged() {
        let mut tabs = [1, 2];
        let mut active = 1;
        assert!(!move_tab(&mut tabs, &mut active, 2, 0));
        assert!(!move_tab(&mut tabs, &mut active, 0, 2));
        assert_eq!(tabs, [1, 2]);
        assert_eq!(active, 1);
        assert!(!move_tab::<u8>(&mut [], &mut 0, 0, 0));
    }
}

#[cfg(test)]
mod split_cwd_tests {
    use super::split_cwd;
    use crate::tab::{Pane, Tab};
    use crate::terminal::grid::Grid;

    static HUNG_MOUNT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    static CHECK_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn hung_check(_: &str) -> bool {
        CHECK_ENTERED.store(true, std::sync::atomic::Ordering::SeqCst);
        let _wait = HUNG_MOUNT.lock();
        false
    }

    #[test]
    fn a_split_does_not_wait_for_a_hung_directory() {
        let mount = HUNG_MOUNT.lock();
        let grid = std::sync::Arc::new(parking_lot::Mutex::new(Grid::new(80, 24)));
        grid.lock().reported_cwd = Some("/mnt/dead/before".into());
        let pty = crate::terminal::pty::Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
        let mut pane = Pane::new(1, grid, pty);
        pane.dir_check = hung_check;
        pane.os_query = |_| Some("/mnt/dead/os".into());
        pane.probe_wait = std::time::Duration::ZERO;
        // An earlier question holds its worker in the hung check.
        pane.cwd();
        while !CHECK_ENTERED.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // Generous: the split's own question is answered without the check.
        pane.probe_wait = std::time::Duration::from_secs(30);
        assert_eq!(split_cwd(&mut Tab::new(2, pane), 1).as_deref(), Some("/mnt/dead/os"));
        drop(mount);
    }
}

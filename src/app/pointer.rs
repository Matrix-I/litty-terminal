//! Mouse pointer: scrollbar drag, application mouse reporting, link hover.

use super::ime::finish_composition;
use super::state::State;
use super::terminal_io::write_pty;
use super::window::refresh_tab_titles;

use crate::terminal::grid;
use crate::render::renderer;
use crate::mouse;
use crate::split::PaneRect;
use crate::probe::Wait;
use crate::HoveredPaneLink;

use crate::platform::gui::CursorIcon;

/// Pane under the mouse pointer and the pane-relative `(row, col)` cell.
/// Pane whose visible scrollbar (shown while scrolled back) is under the mouse.
pub(super) fn scrollbar_at_mouse(s: &mut State) -> Option<u64> {
    let bands = s.bands();
    let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
    let tab = s.tabs.get(s.active)?;
    let (mx, my) = s.pointer.mouse_pos;
    // The frame's buffer, refilled by each user: a mouse event allocates no list.
    tab.compute_pane_rects_into(cols, rows, &mut s.pane_rects);
    s.pane_rects.iter().find_map(|r| {
        let (right, top, bottom) = s.renderer.scrollbar_track(r, bands);
        let over = mx <= right && mx >= right - renderer::SCROLLBAR_WIDTH && my >= top && my < bottom;
        let scrolled = tab.pane(r.id).is_some_and(|p| p.grid.lock().scroll_position().1 > 0);
        (over && scrolled).then_some(r.id)
    })
}

/// Scroll the dragged pane so the thumb is centered on the mouse.
pub(super) fn drag_scrollbar(s: &mut State, pane_id: u64) {
    let bands = s.bands();
    let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
    let Some(tab) = s.tabs.get(s.active) else { return };
    tab.compute_pane_rects_into(cols, rows, &mut s.pane_rects);
    let Some(rect) = s.pane_rects.iter().find(|r| r.id == pane_id) else { return };
    let Some(pane) = tab.pane(pane_id) else { return };
    let (_, top, bottom) = s.renderer.scrollbar_track(rect, bands);
    let mut g = pane.grid.lock();
    let (history, offset) = g.scroll_position();
    let track_height = (bottom - top).max(0.0);
    let (_, height) = renderer::scrollbar_thumb(track_height, g.rows, history, offset);
    let frac = ((s.pointer.mouse_pos.1 - top - height / 2.0) / (track_height - height).max(1.0)).clamp(0.0, 1.0);
    let new_offset = ((1.0 - frac) * history as f64).round() as usize;
    g.scroll_display(new_offset as isize - offset as isize);
    drop(g);
    s.window.request_redraw();
}

pub(super) fn pane_cell_at_mouse(s: &mut State) -> Option<(u64, usize, usize)> {
    let rect = pane_rect_at_mouse(s)?;
    let (row, col) = cell_in_pane(s, s.active, &rect, s.pointer.mouse_pos);
    Some((rect.id, row, col))
}

fn pane_rect_at_mouse(s: &mut State) -> Option<PaneRect> {
    let bands = s.bands();
    let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
    let (row, col) = s.renderer.pixel_to_cell(s.pointer.mouse_pos.0, s.pointer.mouse_pos.1, bands, cols, rows)?;
    let tab = s.tabs.get(s.active)?;
    tab.compute_pane_rects_into(cols, rows, &mut s.pane_rects);
    s.pane_rects
        .iter()
        .find(|r| col >= r.col && col < r.col + r.cols && row >= r.row && row < r.row + r.rows)
        .copied()
}

/// The pane-relative `(row, col)` cell at the pixel `(x, y)`, which is in the
/// pane of tab `tab` drawn at `rect`.
fn cell_in_pane(s: &State, tab: usize, rect: &PaneRect, (x, y): (f64, f64)) -> (usize, usize) {
    let (left, top) = s.renderer.cell_origin_px(rect.row, rect.col, s.bands());
    let (cell_w, cell_h) = s.renderer.cell_size();
    let col = ((x - left).max(0.0) / f64::from(cell_w.max(1))) as usize;
    let col = col.min(rect.cols.saturating_sub(1));
    s.tabs[tab].pane(rect.id).map_or((0, col), |p| {
        // Right-to-left rows are drawn reordered: hit-test the logical cell.
        let g = p.grid.lock();
        let row = g.viewport_row(y - top, f64::from(cell_h));
        (row, g.logical_col(row, col))
    })
}

/// Forward a mouse event to the application in the pane under the pointer if it
/// tracks the mouse (DECSET 1000/1002/1003). Returns `true` when the application
/// owns the mouse, so the event must not drive selection or scrollback. Holding
/// Shift bypasses reporting, as in other terminals; Cmd/Super stays free for links.
/// While a reported button is down, `report_held` is the one to call.
pub(super) fn report_mouse(s: &mut State, button: mouse::Button, action: mouse::Action) -> bool {
    if s.mods.shift || s.mods.sup {
        return false;
    }
    let Some(rect) = pane_rect_at_mouse(s) else { return false };
    if !report_to_pane(s, s.active, &rect, button, action) {
        return false;
    }
    if action == mouse::Action::Press && s.tabs[s.active].active_pane_id != rect.id {
        // A button press has done this already; a wheel turn within the pane
        // leaves the word alone.
        finish_composition(s);
        s.tabs[s.active].active_pane_id = rect.id;
        refresh_tab_titles(s);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
    true
}

/// Forward the motion or release of a button to the pane `pane_id`, whose
/// application got its press: wherever the pointer is by now, whatever is held
/// on the keyboard, and in a tab no longer shown. Returns `false` when that pane
/// is closed or its application stopped tracking the mouse.
pub(super) fn report_held(s: &mut State, pane_id: u64, button: mouse::Button, action: mouse::Action) -> bool {
    let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands());
    let Some(at) = s.tabs.iter().position(|t| t.pane(pane_id).is_some()) else { return false };
    s.tabs[at].compute_pane_rects_into(cols, rows, &mut s.pane_rects);
    let Some(rect) = s.pane_rects.iter().find(|r| r.id == pane_id).copied() else {
        // Another pane was zoomed over it; the release has to come all the same.
        let size = s.tabs[at].pane(pane_id).map(|p| p.grid.lock()).map(|g| (g.cols, g.rows));
        let Some((cols, rows)) = size else { return false };
        let hidden = PaneRect { id: pane_id, col: 0, row: 0, cols, rows, has_border_right: false, has_border_bottom: false };
        return action == mouse::Action::Release && report_to_pane(s, at, &hidden, button, action);
    };
    report_to_pane(s, at, &rect, button, action)
}

/// Report to the pane of tab `tab` drawn at `rect`, at its cell nearest to the
/// pointer. Returns whether its application tracks the mouse.
fn report_to_pane(s: &mut State, tab: usize, rect: &PaneRect, button: mouse::Button, action: mouse::Action) -> bool {
    use crate::terminal::grid::MouseTracking;
    let Some(pane) = s.tabs[tab].pane(rect.id) else { return false };
    let (tracking, sgr, pixels) = {
        let g = pane.grid.lock();
        (g.modes.mouse_tracking, g.modes.mouse_sgr, g.modes.mouse_sgr_pixels)
    };
    if tracking == MouseTracking::Off {
        return false;
    }
    let bands = s.bands();
    let (left, top) = s.renderer.cell_origin_px(rect.row, rect.col, bands);
    let (right, bottom) = s.renderer.cell_origin_px(rect.row + rect.rows, rect.col + rect.cols, bands);
    let (x, y) = s.pointer.mouse_pos;
    let at = (x.min(right - 1.0).max(left), y.min(bottom - 1.0).max(top));
    let (row, col) = cell_in_pane(s, tab, rect, at);
    // SGR-Pixels (DECSET 1016): the same report with pane-relative pixel coordinates.
    let (row, col) = if pixels {
        let (cw, ch) = s.renderer.cell_size();
        let (dx, dy) = s.renderer.offset_in_cell(at.0, at.1, bands);
        (row * ch as usize + dy, col * cw as usize + dx)
    } else {
        (row, col)
    };
    let wanted = match action {
        mouse::Action::Press | mouse::Action::Release => true,
        mouse::Action::Motion => {
            let moved = s.pointer.last_mouse_report != Some((rect.id, row, col));
            moved
                && (tracking == MouseTracking::Motion
                    || (tracking == MouseTracking::Drag && button != mouse::Button::None))
        }
    };
    if wanted {
        let mods = mouse::Mods { shift: false, alt: s.mods.alt, ctrl: s.mods.ctrl };
        if let Some((bytes, len)) = mouse::encode(button, action, mods, row, col, sgr || pixels)
            && let Some(pane) = s.tabs[tab].pane(rect.id)
        {
            write_pty(pane, &bytes[..len]);
        }
        s.pointer.last_mouse_report = Some((rect.id, row, col));
    }
    true
}

/// Buttons held down whose press went to an application, each with the pane that
/// got it, oldest first. A pane closed meanwhile stays: its release is nobody's.
#[derive(Default)]
pub(super) struct ReportedPresses(Vec<(mouse::Button, u64)>);

impl ReportedPresses {
    pub(super) fn press(&mut self, button: mouse::Button, pane_id: u64) {
        self.release(button);
        self.0.push((button, pane_id));
    }

    /// Forget the press of `button`; returns the pane that got it.
    pub(super) fn release(&mut self, button: mouse::Button) -> Option<u64> {
        let at = self.0.iter().position(|(held, _)| *held == button)?;
        Some(self.0.remove(at).1)
    }

    /// The button a drag is reported with: the last one pressed.
    pub(super) fn dragging(&self) -> Option<(mouse::Button, u64)> {
        self.0.last().copied()
    }
}

/// Alternate scroll (DECSET 1007): on the alternate screen without mouse tracking,
/// the wheel sends arrow keys so `less`, `man` and editors scroll naturally.
pub(super) fn alt_screen_scroll(s: &mut State, lines: isize) -> bool {
    let Some(tab) = s.tabs.get(s.active) else { return false };
    let Some(pane) = tab.active_pane() else { return false };
    let (alt, enabled, app_cursor) = {
        let g = pane.grid.lock();
        (g.alt_active, g.modes.alt_scroll, g.modes.app_cursor)
    };
    if !alt || !enabled {
        return false;
    }
    let key: &[u8] = match (lines > 0, app_cursor) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1b[A",
        (false, true) => b"\x1bOB",
        (false, false) => b"\x1b[B",
    };
    let count = lines.unsigned_abs().min(20);
    write_pty(pane, &key.repeat(count));
    true
}

/// Whether `cand`, found under the pointer, reads as the link already hovered,
/// so it needs no new filesystem check.
pub(super) fn matches_cached_hover_candidate(
    cached: &grid::Hyperlink,
    cand: &grid::HyperlinkCandidate,
) -> bool {
    match cand {
        grid::HyperlinkCandidate::Resolved(link) => link == cached,
        grid::HyperlinkCandidate::ImplicitPath { spans, token } => {
            cached.is_path && *token == cached.url && *spans == cached.spans
        }
        // A cached `soft` reading is not matched: the joined file may exist by now.
        grid::HyperlinkCandidate::HardWrappedPath { joined, .. } => joined.contains(cached),
    }
}

/// The link the pointer is over, asking the file system for at most `wait`.
pub(super) fn link_under_pointer(s: &mut State, wait: Wait) -> Option<HoveredPaneLink> {
    let bands = s.bands();
    let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
    let (cell_row, cell_col) = s.renderer.pixel_to_cell(s.pointer.mouse_pos.0, s.pointer.mouse_pos.1, bands, cols, rows)?;
    let tab = s.tabs.get_mut(s.active)?;
    tab.compute_pane_rects_into(cols, rows, &mut s.pane_rects);
    let target = s.pane_rects.iter().find(|r| {
        cell_col >= r.col
            && cell_col < r.col + r.cols
            && cell_row >= r.row
            && cell_row < r.row + r.rows
    })?;
    let pane = tab.pane_mut(target.id)?;
    let top = s.renderer.cell_origin_px(target.row, target.col, bands).1;
    let candidate = {
        let g = pane.grid.lock();
        let pane_row = g.viewport_row(s.pointer.mouse_pos.1 - top, s.renderer.cell_size().1 as f64);
        let lcol = g.logical_col(pane_row, cell_col - target.col);
        g.find_hyperlink_candidate_at(pane_row, lcol)
    }?;
    if let Some(existing) = s.pointer.hovered_link.as_ref().filter(|h| {
        h.pane_id == target.id && matches_cached_hover_candidate(&h.link, &candidate)
    }) {
        return Some(existing.clone());
    }
    let link = pane.resolve_link(candidate, wait)?;
    Some(HoveredPaneLink { pane_id: target.id, link })
}

pub(super) fn update_hovered_link(s: &mut State) {
    #[cfg(target_os = "macos")]
    let cmd_pressed = s.mods.sup;
    #[cfg(not(target_os = "macos"))]
    let cmd_pressed = s.mods.ctrl || s.mods.sup;

    if !cmd_pressed && s.pointer.hovered_link.is_none() {
        return;
    }

    if s.tabs.is_empty() {
        if s.pointer.hovered_link.is_some() {
            s.pointer.hovered_link = None;
            s.window.set_cursor(CursorIcon::Default);
        }
        return;
    }

    // A late answer shows on the next pointer or modifier event over the same
    // text.
    let new_link = if cmd_pressed && !s.pointer.selecting {
        link_under_pointer(s, Wait::refresh())
    } else {
        None
    };

    if s.pointer.hovered_link != new_link {
        s.pointer.hovered_link = new_link;
        if s.pointer.hovered_link.is_some() {
            s.window.set_cursor(CursorIcon::Pointer);
        } else {
            s.window.set_cursor(s.pointer.pointer_icon);
        }
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::ReportedPresses;
    use crate::mouse::Button;

    #[test]
    fn each_button_is_released_in_the_pane_that_got_its_press() {
        let mut presses = ReportedPresses::default();
        presses.press(Button::Left, 1);
        presses.press(Button::Right, 2);
        assert_eq!(presses.dragging(), Some((Button::Right, 2)));
        assert_eq!(presses.release(Button::Left), Some(1));
        assert_eq!(presses.release(Button::Left), None);
        // Its release never came.
        presses.press(Button::Right, 3);
        assert_eq!(presses.release(Button::Right), Some(3));
        assert_eq!(presses.dragging(), None);
    }

    #[test]
    fn test_cached_hover_candidate_invalidated_when_row_overwritten() {
        let mut g = crate::terminal::grid::Grid::new(80, 24);
        let mut p = vte::Parser::new();
        for &b in b"Open ./Cargo.toml now" {
            g.feed_byte(&mut p, b);
        }
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let cand1 = g.find_hyperlink_candidate_at(0, 6).expect("initial candidate");
        let resolved1 = cand1.clone().resolve(Some(manifest_dir)).expect("resolved ./Cargo.toml");
        assert!(super::matches_cached_hover_candidate(&resolved1, &cand1));

        // Overwrite row 0 in place with a different path of the same length
        for &b in b"\rOpen ./src/tab.rs now" {
            g.feed_byte(&mut p, b);
        }
        let cand2 = g.find_hyperlink_candidate_at(0, 10).expect("new candidate after overwrite");
        assert!(
            !super::matches_cached_hover_candidate(&resolved1, &cand2),
            "cached link must not match after underlying terminal row text changes"
        );
        let resolved2 = cand2.resolve(Some(manifest_dir)).expect("resolved ./src/tab.rs");
        assert_eq!(resolved2.url, "./src/tab.rs");

        // Overwrite row 0 with plain non-link text
        for &b in b"\rPlain text only here " {
            g.feed_byte(&mut p, b);
        }
        assert!(g.find_hyperlink_candidate_at(0, 10).is_none());
    }

    #[test]
    fn test_cached_hover_candidate_matches_from_another_row_of_the_link() {
        let mut g = crate::terminal::grid::Grid::new(20, 5);
        let mut p = vte::Parser::new();
        for &b in b"https://example.com/abcdefghij" {
            g.feed_byte(&mut p, b);
        }
        let link = g.find_hyperlink_at(0, 3, None).expect("soft-wrapped link");
        let below = g.find_hyperlink_candidate_at(1, 3).expect("same link from its second row");
        assert!(super::matches_cached_hover_candidate(&link, &below));
    }
}

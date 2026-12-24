//! Linux client-side decorations: the tab strip is the title bar, so the window
//! has no native frame. This module holds the pieces a native frame would give
//! for free: resize edges and the window-button actions.

use super::state::State;
use super::window::{refresh_tab_titles, sync_size, sync_size_after_user_resize};
use crate::render::renderer::WindowControl;

use crate::platform::gui::{CursorIcon, ResizeDirection};

/// Width in logical pixels of the invisible resize border.
const BORDER_LOGICAL: f64 = 5.0;

/// Which edge or corner of a `width` x `height` window the point `(x, y)` is
/// on, within `border` pixels of the outline.
pub(super) fn resize_edge(width: f64, height: f64, x: f64, y: f64, border: f64) -> Option<ResizeDirection> {
    if x < 0.0 || y < 0.0 || x >= width || y >= height {
        return None;
    }
    let west = x < border;
    let east = x >= width - border;
    let north = y < border;
    let south = y >= height - border;
    Some(match (north, south, west, east) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (true, _, _, true) => ResizeDirection::NorthEast,
        (_, true, true, _) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::North,
        (_, true, ..) => ResizeDirection::South,
        (_, _, true, _) => ResizeDirection::West,
        (_, _, _, true) => ResizeDirection::East,
        _ => return None,
    })
}

/// Cursor shown over a resize edge.
pub(super) fn resize_cursor(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North => CursorIcon::NResize,
        ResizeDirection::South => CursorIcon::SResize,
        ResizeDirection::East => CursorIcon::EResize,
        ResizeDirection::West => CursorIcon::WResize,
        ResizeDirection::NorthEast => CursorIcon::NeResize,
        ResizeDirection::NorthWest => CursorIcon::NwResize,
        ResizeDirection::SouthEast => CursorIcon::SeResize,
        ResizeDirection::SouthWest => CursorIcon::SwResize,
    }
}

/// Resize edge under the pointer, when this window draws its own frame and can be resized.
pub(super) fn edge_at_pointer(s: &State) -> Option<ResizeDirection> {
    if !s.csd || s.window.is_maximized() || s.window.is_fullscreen() {
        return None;
    }
    let size = s.window.inner_size();
    let border = (BORDER_LOGICAL * s.window.scale_factor()).round();
    resize_edge(f64::from(size.width), f64::from(size.height), s.pointer.mouse_pos.0, s.pointer.mouse_pos.1, border)
}

/// Where a left press goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeftPress {
    Resize(ResizeDirection),
    /// Drag the scrollbar of this pane.
    Scrollbar(u64),
    /// The pane: selection, links, or the program's mouse reporting.
    Pane,
}

/// The invisible resize border lies over the scrollbar and the pane, where a
/// program such as htop takes mouse presses; the pointer already shows the
/// resize cursor there, so the border wins.
pub(super) fn left_press_target(edge: Option<ResizeDirection>, scrollbar: Option<u64>) -> LeftPress {
    match (edge, scrollbar) {
        (Some(direction), _) => LeftPress::Resize(direction),
        (None, Some(pane_id)) => LeftPress::Scrollbar(pane_id),
        (None, None) => LeftPress::Pane,
    }
}

/// Show the resize cursor over an edge; returns whether the pointer is on one.
pub(super) fn update_edge_cursor(s: &mut State) -> bool {
    match edge_at_pointer(s) {
        Some(direction) => {
            s.window.set_cursor(resize_cursor(direction));
            true
        }
        None => false,
    }
}

/// Logical radius of the rounded window corners.
const CORNER_LOGICAL: f64 = 10.0;

/// Whether Litty's title band is drawn: it stands in for a native title bar,
/// so only with client-side decorations and not in full screen.
fn title_band(csd: bool, fullscreen: bool) -> bool {
    csd && !fullscreen
}

/// Draw or hide the band to match the frame and full screen. The renderer's
/// flag is what `State::bands` and hit testing read.
fn sync_title_band(s: &mut State) {
    let band = title_band(s.csd, s.window.is_fullscreen());
    if s.renderer.titlebar() != band {
        s.renderer.set_titlebar(band);
        refresh_tab_titles(s);
    }
}

/// The window manager maximized or fullscreened the window, or undid it. On
/// Wayland a full screen change carries the new size too, without a `Resized`.
pub(super) fn follow_window_state(s: &mut State) {
    let before = s.renderer.grid_size_for_tabs(s.bands());
    let size = s.window.inner_size();
    if size.width > 0 && size.height > 0 {
        s.renderer.resize(size.width, size.height);
    }
    update_corner_radius(s);
    sync_title_band(s);
    if s.renderer.grid_size_for_tabs(s.bands()) != before {
        sync_size_after_user_resize(s);
    }
    s.window.request_redraw();
}

/// Round the corners, except where the window fills the screen.
pub(super) fn update_corner_radius(s: &mut State) {
    let full = s.window.is_maximized() || s.window.is_fullscreen();
    let radius = if s.csd && !full { CORNER_LOGICAL * s.window.scale_factor() } else { 0.0 };
    s.renderer.set_corner_radius(radius as f32);
}

/// The window system took the frame over (`server` true) or handed it back,
/// maybe resizing the window as it did: Litty's title bar, rounded corners
/// and resize edges follow, and the terminal is laid out once for the new
/// size and band.
pub(super) fn set_server_decorations(s: &mut State, server: bool) {
    let size = s.window.inner_size();
    if size.width > 0 && size.height > 0 {
        s.renderer.resize(size.width, size.height);
    }
    let csd = !server;
    if s.csd != csd {
        s.csd = csd;
        if std::mem::take(&mut s.pointer.on_edge) {
            s.window.set_cursor(s.pointer.pointer_icon);
        }
    }
    sync_title_band(s);
    update_corner_radius(s);
    sync_size(s);
    s.window.request_redraw();
}

pub(super) fn toggle_maximized(s: &State) {
    s.window.set_maximized(!s.window.is_maximized());
}

/// Run a window button. `Close` is left to the caller, which owns the confirm dialog.
pub(super) fn run_control(s: &State, control: WindowControl) {
    match control {
        WindowControl::Minimize => s.window.set_minimized(true),
        WindowControl::Maximize => toggle_maximized(s),
        WindowControl::Close => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ResizeDirection::*;

    #[test]
    fn a_press_on_the_border_resizes_before_the_scrollbar_or_the_pane() {
        // The right border overlaps the scrollbar: that press used to drag
        // the scrollbar, or went to htop's mouse reporting, instead.
        assert_eq!(left_press_target(Some(East), Some(7)), LeftPress::Resize(East));
        assert_eq!(left_press_target(Some(South), None), LeftPress::Resize(South));
        assert_eq!(left_press_target(None, Some(7)), LeftPress::Scrollbar(7));
        assert_eq!(left_press_target(None, None), LeftPress::Pane);
    }

    #[test]
    fn edges_and_corners_are_detected() {
        let at = |x, y| resize_edge(800.0, 600.0, x, y, 5.0);
        assert_eq!(at(400.0, 2.0), Some(North));
        assert_eq!(at(400.0, 598.0), Some(South));
        assert_eq!(at(2.0, 300.0), Some(West));
        assert_eq!(at(798.0, 300.0), Some(East));
        assert_eq!(at(1.0, 1.0), Some(NorthWest));
        assert_eq!(at(799.0, 1.0), Some(NorthEast));
        assert_eq!(at(1.0, 599.0), Some(SouthWest));
        assert_eq!(at(799.0, 599.0), Some(SouthEast));
    }

    #[test]
    fn interior_and_outside_are_not_edges() {
        assert_eq!(resize_edge(800.0, 600.0, 400.0, 300.0, 5.0), None);
        assert_eq!(resize_edge(800.0, 600.0, 5.0, 5.0, 5.0), None, "border is exclusive");
        assert_eq!(resize_edge(800.0, 600.0, -1.0, 300.0, 5.0), None);
        assert_eq!(resize_edge(800.0, 600.0, 800.0, 300.0, 5.0), None);
    }

    #[test]
    fn full_screen_hides_the_title_band_and_leaving_it_brings_it_back() {
        assert!(title_band(true, false));
        assert!(!title_band(true, true), "no native window shows a title bar in full screen");
        assert!(!title_band(false, false), "the window system draws the frame");
        assert!(!title_band(false, true));
    }

    #[test]
    fn every_direction_has_a_resize_cursor() {
        assert_eq!(resize_cursor(NorthWest), CursorIcon::NwResize);
        assert_eq!(resize_cursor(East), CursorIcon::EResize);
    }
}

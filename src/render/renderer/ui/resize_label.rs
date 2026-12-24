//! Pane size label ("80 × 24") centred in a pane after a user resize.

use std::fmt::Write as _;

use super::super::{Instance, RenderPane};
use super::{Cells, DirtyRows, Label};
use crate::render::atlas::GlyphStyle;
use crate::render::PaneRect;
use crate::terminal::grid::char_width;

const BOX_BG: u32 = 0x1819_2490;
const TEXT_FG: u32 = 0xF2F2_F780;
/// One space of padding on each side of the text.
const PAD_COLS: usize = 2;
pub(in crate::render::renderer) const BOX_ROWS: usize = 1;

/// "<cols> × <rows>" of the pane's grid, formatted without allocating.
pub(in crate::render::renderer) fn text(rect: &PaneRect) -> Label {
    let mut label = Label::new();
    write!(label, "{} × {}", rect.cols, rect.rows).expect("two usize values fit the 128-byte label");
    label
}

/// Top-left window cell `(x0, y0)` and width of a box `text_cols` wide
/// centred in `rect`'s content (its divider column and row excluded), or
/// `None` when the pane cannot hold the whole box.
pub(in crate::render::renderer) fn geometry(rect: &PaneRect, top_rows: usize, text_cols: usize) -> Option<(usize, usize, usize)> {
    let inner_cols = rect.cols.saturating_sub(usize::from(rect.has_border_right));
    let inner_rows = rect.rows.saturating_sub(usize::from(rect.has_border_bottom));
    let w = text_cols + PAD_COLS;
    if w > inner_cols || BOX_ROWS > inner_rows {
        return None;
    }
    Some((rect.col + (inner_cols - w) / 2, top_rows + rect.row + (inner_rows - BOX_ROWS) / 2, w))
}

/// Rects of the panes in `panes` whose id is listed in `ids`, in drawing order.
pub(in crate::render::renderer) fn labelled<'a>(panes: &'a [RenderPane], ids: &'a [u64]) -> impl Iterator<Item = &'a PaneRect> + 'a {
    panes.iter().filter(move |p| ids.contains(&p.id)).map(|p| &p.rect)
}

/// Draw `rect`'s size label centred in it and return its cells
/// `(x0, y0, width)`; `None`, drawing nothing, when it does not fit.
pub(in crate::render::renderer) fn build(cells: &mut Cells, top_rows: usize, total_rows: usize, rect: &PaneRect, dirty: &mut DirtyRows) -> Option<(usize, usize, usize)> {
    let label = text(rect);
    let text = label.as_str();
    let text_cols: usize = text.chars().map(|c| char_width(c).max(1)).sum();
    let cols = cells.cols;
    let (x0, y0, w) = geometry(rect, top_rows, text_cols)?;
    if x0 + w > cols || y0 + BOX_ROWS > total_rows {
        return None;
    }
    let queue = cells.queue;
    let atlas = &mut *cells.atlas;
    let instances = &mut *cells.instances;
    let mut put = |col: usize, ch: char| {
        let width = char_width(ch).max(1);
        if col + width > w {
            return;
        }
        let (left, right) = atlas.glyph_slots(queue, ch as u32, width, GlyphStyle::default());
        let (fg, i) = (TEXT_FG, y0 * cols + x0 + col);
        instances[i] = Instance { glyph: left as u32, fg, bg: BOX_BG };
        if width == 2 {
            instances[i + 1] = Instance { glyph: right as u32, fg, bg: BOX_BG };
        }
    };
    for c in 0..w {
        put(c, ' ');
    }
    let mut col = PAD_COLS / 2;
    for ch in text.chars() {
        put(col, ch);
        col += char_width(ch).max(1);
    }
    dirty.mark(y0, y0 + BOX_ROWS - 1);
    Some((x0, y0, w))
}

#[cfg(test)]
mod tests {
    use super::{geometry, labelled, text};
    use crate::render::renderer::RenderPane;
    use crate::render::PaneRect;
    use crate::terminal::grid::Grid;

    fn rect(id: u64, col: usize, cols: usize, rows: usize, borders: bool) -> PaneRect {
        PaneRect { id, col, row: 0, cols, rows, has_border_right: borders, has_border_bottom: borders }
    }

    #[test]
    fn text_is_columns_by_rows() {
        assert_eq!(text(&rect(1, 0, 80, 24, false)).as_str(), "80 × 24");
        assert_eq!(text(&rect(1, 0, 132, 7, true)).as_str(), "132 × 7");
    }

    #[test]
    fn geometry_centres_the_box_in_the_pane_content() {
        // 7 text cells + 2 padding cells = 9 wide, 1 row tall.
        assert_eq!(geometry(&rect(1, 10, 81, 25, false), 1, 7), Some((10 + 36, 1 + 12, 9)));
        // The divider column and row are not content: 80 x 24 to centre in.
        assert_eq!(geometry(&rect(1, 10, 81, 25, true), 1, 7), Some((10 + 35, 1 + 11, 9)));
    }

    #[test]
    fn geometry_needs_room_for_the_whole_box() {
        assert_eq!(geometry(&rect(1, 4, 9, 1, false), 2, 7), Some((4, 2, 9)), "exact fit");
        assert_eq!(geometry(&rect(1, 4, 8, 1, false), 2, 7), None, "one column short");
        assert_eq!(geometry(&rect(1, 4, 9, 0, false), 2, 7), None, "no row");
        assert_eq!(geometry(&rect(1, 4, 10, 1, true), 2, 7), None, "the divider row takes the only row");
        assert_eq!(geometry(&rect(1, 0, 0, 0, true), 0, 7), None, "empty pane");
    }

    #[test]
    fn labelled_picks_only_listed_panes() {
        let pane = |id: u64| RenderPane {
            id,
            grid: std::sync::Arc::new(parking_lot::Mutex::new(Grid::new(4, 2))),
            rect: rect(id, id as usize * 10, 10, 5, false),
            is_active: id == 1,
        };
        let panes = [pane(1), pane(2), pane(3)];
        let ids: Vec<u64> = labelled(&panes, &[3, 1]).map(|r| r.id).collect();
        assert_eq!(ids, [1, 3], "listed panes, in drawing order");
        assert_eq!(labelled(&panes, &[]).count(), 0);
        assert_eq!(labelled(&panes, &[9]).count(), 0, "a pane of another tab draws nothing");
    }
}

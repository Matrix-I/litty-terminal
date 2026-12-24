//! IME composition (Telex, Pinyin, ...) drawn underlined at the cursor or an
//! open bar's query caret.

use super::{cells_of, clusters, Cells, DirtyRows};
use crate::terminal::grid::BG_UNDERLINE;

/// Preedit background in the find box and history bar: their slate colour with
/// a single underline in the low bits (`BG_UNDERLINE_MASK`), which it leaves 0.
pub(in crate::render::renderer) const BAR_PREEDIT_BG: u32 = 0x1819_2490 | BG_UNDERLINE;

/// Preedit text and underline colour in the find box and history bar: their
/// query colour, readable on the fixed slate background whatever the theme's
/// foreground (`0`, used in the shell) is.
pub(in crate::render::renderer) const BAR_PREEDIT_FG: u32 = super::BAR_QUERY_FG;

/// Preedit `(fg, bg)`: the bar colours inside the find box or history bar,
/// the theme foreground (`0`) with an underline at the shell cursor.
pub(in crate::render::renderer) fn colours(in_bar: bool) -> (u32, u32) {
    if in_bar { (BAR_PREEDIT_FG, BAR_PREEDIT_BG) } else { (0, BG_UNDERLINE) }
}

/// Cells `preedit` takes when drawn.
pub(in crate::render::renderer) fn display_cells(preedit: &str) -> usize {
    cells_of(preedit)
}

/// Columns [`build`] fills from column `start`: a wide character that would
/// cross `limit` is left out, with all that follows it.
pub(in crate::render::renderer) fn drawn_cells(preedit: &str, start: usize, limit: usize) -> usize {
    placements(preedit, start, limit).map(|(_, _, w)| w).sum()
}

/// Draws `preedit` at `cursor` with colours `fg` / `bg`, stopping before column
/// `limit`, and returns the cursor moved to the end of the composition.
pub(in crate::render::renderer) fn build(
    cells: &mut Cells,
    preedit: &str,
    cursor: (usize, usize),
    limit: usize,
    fg: u32,
    bg: u32,
    dirty: &mut DirtyRows,
) -> (usize, usize) {
    let cols = cells.cols;
    let (cx, cy) = cursor;
    let row_start = cy * cols;
    let mut end = cx;
    for (cluster, col, w) in placements(preedit, cx, limit) {
        let idx = row_start + col;
        if idx + w <= cells.instances.len() {
            cells.put(idx, cluster, w, fg, bg);
        }
        end = col + w;
    }
    dirty.mark(cy, cy);
    (end.min(cols.saturating_sub(1)), cy)
}

/// Cells of `preedit` drawn from column `start`: `(cluster, col, width)`,
/// stopping before the first one that would cross the exclusive column `limit`.
fn placements(preedit: &str, start: usize, limit: usize) -> impl Iterator<Item = (&str, usize, usize)> {
    clusters(preedit).scan(start, move |col, (cluster, w)| {
        if *col + w > limit {
            return None;
        }
        let at = *col;
        *col += w;
        Some((cluster, at, w))
    })
}

#[cfg(test)]
mod tests {
    use super::placements;

    fn cols(preedit: &str, start: usize, limit: usize) -> Vec<(&str, usize, usize)> {
        placements(preedit, start, limit).collect()
    }

    #[test]
    fn preedit_cells_count_display_width() {
        assert_eq!(super::display_cells(""), 0);
        assert_eq!(super::display_cells("việt"), 4);
        assert_eq!(super::display_cells("日本"), 4);
        assert_eq!(super::display_cells("e\u{0301}"), 1, "a mark takes no cell of its own");
    }

    #[test]
    fn preedit_colours_differ_for_bars_and_the_shell() {
        use super::{colours, BAR_PREEDIT_BG, BAR_PREEDIT_FG};
        use crate::terminal::grid::BG_UNDERLINE;
        assert_eq!(colours(true), (BAR_PREEDIT_FG, BAR_PREEDIT_BG));
        assert_eq!(colours(false), (0, BG_UNDERLINE));
    }

    #[test]
    fn a_preedit_that_exactly_fits_is_drawn_whole() {
        assert_eq!(cols("abc", 5, 8), [("a", 5, 1), ("b", 6, 1), ("c", 7, 1)]);
        assert_eq!(cols("日", 6, 8), [("日", 6, 2)]);
    }

    #[test]
    fn a_preedit_is_cut_at_the_limit() {
        assert_eq!(cols("abcdef", 5, 8), [("a", 5, 1), ("b", 6, 1), ("c", 7, 1)]);
    }

    #[test]
    fn a_wide_char_that_would_straddle_the_limit_is_not_drawn() {
        assert_eq!(cols("ab日c", 5, 8), [("a", 5, 1), ("b", 6, 1)]);
    }

    #[test]
    fn nothing_is_drawn_for_an_empty_preedit_or_a_start_at_the_limit() {
        assert_eq!(cols("", 5, 8), []);
        assert_eq!(cols("abc", 8, 8), []);
    }

    #[test]
    fn zero_width_chars_share_the_cell_of_their_character() {
        assert_eq!(cols("a\u{301}b", 0, 8), [("a\u{301}", 0, 1), ("b", 1, 1)]);
    }
}

//! Box listing the config lines and shaders Litty skipped, centred in the window until a
//! key closes it.

use super::{cells_of, clusters, fit, Cells, DirtyRows};

const BOX_BG: u32 = 0x1819_2490;
const BORDER_FG: u32 = 0x585B_7080;
const TITLE_FG: u32 = 0xFAB3_8780;
const TEXT_FG: u32 = 0xF2F2_F780;
const HINT_FG: u32 = 0xA6AD_C880;
/// Border and one space on both sides.
const FRAME_COLS: usize = 4;
/// A narrower box cuts every problem before its reason.
const MIN_COLS: usize = 20;

/// Top-left cell and size `(x0, y0, w, h)` of the box for `lines` (title
/// first), or `None` when it is closed or the window cannot hold it.
pub(in crate::render::renderer) fn geometry(lines: &[String], cols: usize, top_rows: usize, total_rows: usize) -> Option<(usize, usize, usize, usize)> {
    let widest = lines.iter().map(|l| cells_of(l)).max()?;
    let w = (widest + FRAME_COLS).max(MIN_COLS).min(cols);
    let h = lines.len() + 2;
    if w < MIN_COLS || top_rows + h > total_rows {
        return None;
    }
    Some(((cols - w) / 2, top_rows + (total_rows - top_rows - h) / 2, w, h))
}

/// Whether a frame let the user read any of the box at `notice` (`None`: closed
/// or not drawn). The history popup covers it and takes the keys, so nothing
/// counts as seen under it. The inspector, `(x0, y0, w, h)` cells, can hide
/// all of the text in a small window. No other overlay can: the find box is
/// three rows high, the link preview and an IME composition one, and the
/// smallest box has three rows of text.
pub(in crate::render::renderer) fn text_seen(
    notice: Option<(usize, usize, usize, usize)>,
    popup_open: bool,
    inspector: Option<(usize, usize, usize, usize)>,
) -> bool {
    let Some((x0, y0, w, h)) = notice.filter(|_| !popup_open) else { return false };
    let (left, right) = (x0 + FRAME_COLS / 2, x0 + w - FRAME_COLS / 2);
    let (top, bottom) = (y0 + 1, y0 + h - 1);
    !inspector.is_some_and(|(x, y, iw, ih)| x <= left && right <= x + iw && y <= top && bottom <= y + ih)
}

/// Draw the box; nothing when it is closed or does not fit.
pub(in crate::render::renderer) fn build(cells: &mut Cells, top_rows: usize, total_rows: usize, lines: &[String], dirty: &mut DirtyRows) {
    let cols = cells.cols;
    let Some((x0, y0, w, h)) = geometry(lines, cols, top_rows, total_rows) else { return };
    let mut put = |row: usize, col: usize, cluster: &str, width: usize, fg: u32| {
        cells.put((y0 + row) * cols + x0 + col, cluster, width, fg, BOX_BG);
    };
    for row in 0..h {
        let (left, fill, right) = match row {
            0 => ("╭", "─", "╮"),
            _ if row == h - 1 => ("╰", "─", "╯"),
            _ => ("│", " ", "│"),
        };
        put(row, 0, left, 1, BORDER_FG);
        for col in 1..w - 1 {
            put(row, col, fill, 1, BORDER_FG);
        }
        put(row, w - 1, right, 1, BORDER_FG);
    }
    for (i, line) in lines.iter().enumerate() {
        let fg = match i {
            0 => TITLE_FG,
            _ if i == lines.len() - 1 => HINT_FG,
            _ => TEXT_FG,
        };
        let (shown, cut) = fit(line, w - FRAME_COLS);
        let mut col = FRAME_COLS / 2;
        for (cluster, width) in clusters(shown) {
            put(i + 1, col, cluster, width, fg);
            col += width;
        }
        if cut {
            put(i + 1, col, "…", 1, fg);
        }
    }
    dirty.mark(y0, y0 + h - 1);
}

#[cfg(test)]
mod tests {
    use super::{fit, geometry, text_seen};

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn the_box_is_centred_below_the_bars() {
        // 22 cells of text, a border and a space on each side; 3 lines and a border.
        let lines = lines(&["1 config problem", "line 2: x: bad", "Press any key to close"]);
        assert_eq!(geometry(&lines, 80, 0, 24), Some((27, 9, 26, 5)));
        assert_eq!(geometry(&lines, 80, 2, 24), Some((27, 10, 26, 5)), "two rows of bars");
    }

    #[test]
    fn a_long_line_is_cut_to_the_window() {
        let lines = lines(&["t", &"x".repeat(300)]);
        assert_eq!(geometry(&lines, 80, 0, 24), Some((0, 10, 80, 4)));
        assert_eq!(fit("abcdef", 6), ("abcdef", false));
        assert_eq!(fit("abcdefg", 6), ("abcde", true), "the ellipsis takes a cell");
        assert_eq!(fit("日本語", 5), ("日本", true));
        assert_eq!(fit("日本語", 4), ("日", true), "a wide character is not split");
    }

    #[test]
    fn a_window_too_small_for_the_whole_box_shows_none() {
        let lines = lines(&["title", "problem", "hint"]);
        assert!(geometry(&lines, 20, 0, 5).is_some(), "exact fit");
        assert_eq!(geometry(&lines, 19, 0, 5), None, "too narrow to read");
        assert_eq!(geometry(&lines, 20, 0, 4), None, "a row short");
        assert_eq!(geometry(&lines, 20, 1, 5), None, "the bar takes a row");
        assert_eq!(geometry(&[], 80, 0, 24), None, "closed");
    }

    #[test]
    fn a_box_under_another_overlay_was_not_seen() {
        // Text cells: columns 29..51, rows 10..13.
        let notice = Some((27, 9, 26, 5));
        assert!(text_seen(notice, false, None));
        assert!(!text_seen(None, false, None), "closed, or the window is too small");
        assert!(!text_seen(notice, true, None), "the history popup is drawn over it");
        assert!(!text_seen(notice, false, Some((29, 10, 51, 14))), "only the border shows beside the inspector");
        assert!(text_seen(notice, false, Some((30, 10, 50, 14))), "a column of text shows");
        assert!(text_seen(notice, false, Some((20, 11, 60, 13))), "the title shows");
        assert!(text_seen(notice, false, Some((20, 0, 30, 24))), "the right part shows");
        assert!(text_seen(notice, false, Some((20, 0, 60, 12))), "the hint shows");
    }
}

//! Terminal inspector panel (`Opt+Cmd+I` / `Ctrl+Shift+I`) in the bottom-right corner.

use super::{cells_of, clusters, Cells, DirtyRows};

/// Top-left cell and size `(x0, y0, w, h)` of the panel for `lines` (title
/// first), or `None` when the window cannot hold it.
pub(in crate::render::renderer) fn geometry(lines: &[String], cols: usize, top_rows: usize, total_rows: usize) -> Option<(usize, usize, usize, usize)> {
    let (title, body) = lines.split_first()?;
    let width = body.iter().map(|l| cells_of(l)).max().unwrap_or(0).max(cells_of(title) + 4) + 4;
    let w = width.min(cols);
    let h = body.len() + 2;
    if w < 8 || h + top_rows > total_rows {
        return None;
    }
    Some((cols - w, total_rows - h, w, h))
}

/// Inspector panel in the bottom-right corner: a frame around `lines`,
/// the first of which is the title.
pub(in crate::render::renderer) fn build(
    cells: &mut Cells,
    top_rows: usize,
    total_rows: usize,
    lines: &[String],
    dirty: &mut DirtyRows,
) {
    let cols = cells.cols;
    const BOX_BG: u32 = 0x1819_2490;
    const BORDER_FG: u32 = 0x585B_7080;
    const TITLE_FG: u32 = 0x89DC_EB80;
    const LABEL_FG: u32 = 0xA6AD_C880;
    const VALUE_FG: u32 = 0xF2F2_F780;
    const LABEL_COLS: usize = 10;
    let Some((title, body)) = lines.split_first() else { return };
    let Some((x0, y0, w, h)) = geometry(lines, cols, top_rows, total_rows) else { return };

    let mut put = |row: usize, col: usize, cluster: &str, width: usize, fg: u32| {
        if col + width <= w {
            cells.put((y0 + row) * cols + x0 + col, cluster, width, fg, BOX_BG);
        }
    };
    for row in 0..h {
        for c in 0..w {
            let ch = match (row, c) {
                (0, 0) => '╭',
                (0, _) if c == w - 1 => '╮',
                (_, 0) if row == h - 1 => '╰',
                (_, _) if row == h - 1 && c == w - 1 => '╯',
                (0, _) => '─',
                (_, _) if row == h - 1 => '─',
                (_, 0) => '│',
                (_, _) if c == w - 1 => '│',
                _ => ' ',
            };
            put(row, c, ch.encode_utf8(&mut [0; 4]), 1, BORDER_FG);
        }
    }
    put(0, 2, " ", 1, TITLE_FG);
    let mut col = 3;
    for (cluster, width) in clusters(title) {
        put(0, col, cluster, width, TITLE_FG);
        col += width;
    }
    put(0, col, " ", 1, TITLE_FG);
    for (r, line) in body.iter().enumerate() {
        let mut col = 2;
        for (i, (cluster, width)) in clusters(line).enumerate() {
            if col + 2 >= w {
                break;
            }
            put(r + 1, col, cluster, width, if i < LABEL_COLS { LABEL_FG } else { VALUE_FG });
            col += width;
        }
    }
    dirty.mark(y0, y0 + h - 1);
}

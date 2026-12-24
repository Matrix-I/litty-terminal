//! URL of the hovered link on the window's last row, blended with the default background.

use super::super::Instance;
use super::{clusters, head, Cells, DirtyRows};
use crate::terminal::grid::Hyperlink;

/// Draws `link`'s URL; returns how many columns its text takes.
pub(in crate::render::renderer) fn build(cells: &mut Cells, total_rows: usize, link: &Hyperlink, dirty: &mut DirtyRows) -> usize {
    let cols = cells.cols;
    let max_chars = cols.saturating_sub(2).min(120);
    let url = link.url.as_str();
    let truncated = head(url, max_chars).len() < url.len();
    let shown = if truncated { head(url, max_chars.saturating_sub(3)) } else { url };
    let preview_row = total_rows - 1;
    let row_start = preview_row * cols;
    // Naturally blend with terminal background without any background box or borders:
    // bit 4 is set so is_preview=true (suppresses cursor), while bit 7 is 0 so background matches default_bg.
    const PREVIEW_BG: u32 = 16;
    const PREVIEW_FG: u32 = 0xF2F2_F780;
    let tail = if truncated { "..." } else { "" };
    let mut end_col = 0;
    for (cluster, width) in clusters(shown).chain(clusters(tail)) {
        if end_col + width <= cols && row_start + end_col + width <= cells.instances.len() {
            cells.put(row_start + end_col, cluster, width, PREVIEW_FG, PREVIEW_BG);
        }
        end_col += width;
    }
    for col in end_col..cols {
        if row_start + col < cells.instances.len() {
            cells.instances[row_start + col] = Instance {
                glyph: 0,
                fg: PREVIEW_FG,
                bg: PREVIEW_BG,
            };
        }
    }
    dirty.mark(preview_row, preview_row);
    end_col.min(cols)
}

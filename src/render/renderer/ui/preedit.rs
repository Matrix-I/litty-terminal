//! IME composition (Telex, Pinyin, ...) drawn underlined at the cursor or an
//! open bar's query caret.

use super::super::Instance;
use super::{Cells, DirtyRows};
use crate::render::atlas::GlyphStyle;
use crate::terminal::grid::{char_width, BG_UNDERLINE};

/// Preedit background in the find box and history bar: their slate colour with
/// a single underline in the low bits (`BG_UNDERLINE_MASK`), which it leaves 0.
pub(in crate::render::renderer) const BAR_PREEDIT_BG: u32 = 0x1819_2490 | BG_UNDERLINE;

/// Draws `preedit` at `cursor` with background `bg`, stopping before column
/// `limit`, and returns the cursor moved to the end of the composition.
pub(in crate::render::renderer) fn build(
    cells: &mut Cells,
    preedit: &str,
    cursor: (usize, usize),
    limit: usize,
    bg: u32,
    dirty: &mut DirtyRows,
) -> (usize, usize) {
    let cols = cells.cols;
    let (cx, cy) = cursor;
    let row_start = cy * cols;
    let mut col = cx;
    for ch in preedit.chars() {
        let w = char_width(ch);
        if w == 0 {
            continue;
        }
        if col + w > limit {
            break;
        }
        let (left, right) = cells.atlas.glyph_slots(cells.queue, ch as u32, w, GlyphStyle::default());
        let idx = row_start + col;
        if idx < cells.instances.len() {
            cells.instances[idx] = Instance { glyph: left as u32, fg: 0, bg };
        }
        if w == 2 && idx + 1 < cells.instances.len() {
            cells.instances[idx + 1] = Instance { glyph: right as u32, fg: 0, bg };
        }
        col += w;
    }
    dirty.mark(cy, cy);
    (col.min(cols.saturating_sub(1)), cy)
}

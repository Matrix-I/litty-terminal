//! Find box (`Cmd+F` / `Ctrl+Shift+F`) in the top-right corner, below the tab bar.

use super::super::Instance;
use super::{shows_placeholder, Cells, DirtyRows, Label};
use std::fmt::Write;
use crate::render::atlas::GlyphStyle;
use crate::terminal::grid::char_width;
use crate::terminal::search::SearchBar;

/// Find box in the top-right corner, below the tab bar: `(x0, y0, width)`, 3 rows tall.
pub(in crate::render::renderer) fn geometry(cols: usize, top_rows: usize, total_rows: usize) -> Option<(usize, usize, usize)> {
    let w = 46.min(cols.saturating_sub(2));
    (w >= 24 && total_rows >= top_rows + 4).then(|| (cols - w - 1, top_rows, w))
}

/// How a query fits `room` cells: `(start byte of the shown tail, ellipsis
/// shown, caret offset from box column 4)`. Keeps the tail visible and
/// reserves a cell for the leading ellipsis when it does not fit.
pub(in crate::render::renderer) fn query_layout(query: &str, room: usize) -> (usize, bool, usize) {
    if query.is_empty() {
        return (0, false, 0);
    }
    let total: usize = query.chars().map(|c| char_width(c).max(1)).sum();
    let budget = if total > room { room.saturating_sub(1) } else { room };
    let (mut start, mut shown) = (query.len(), 0);
    for (offset, ch) in query.char_indices().rev() {
        let width = char_width(ch).max(1);
        if shown + width > budget { break; }
        start = offset;
        shown += width;
    }
    let ellipsis = start > 0;
    (start, ellipsis, shown + ellipsis as usize)
}

/// Draws the box; returns its query caret `(col, row)` in frame cells and the
/// exclusive column limit for an IME preedit there (the counter's column).
pub(in crate::render::renderer) fn build(
    cells: &mut Cells,
    top_rows: usize,
    total_rows: usize,
    search: &SearchBar,
    composing: bool,
    dirty: &mut DirtyRows,
) -> Option<((usize, usize), usize)> {
    let cols = cells.cols;
    let (x0, y0, w) = geometry(cols, top_rows, total_rows)?;
    const BOX_BG: u32 = 0x1819_2490;
    const BORDER_FG: u32 = 0x585B_7080;
    const TITLE_FG: u32 = 0x89DC_EB80;
    const PROMPT_FG: u32 = 0xA6E3_A180;
    const QUERY_FG: u32 = super::BAR_QUERY_FG;
    const DIM_FG: u32 = 0x6C70_8680;
    const CURSOR_FG: u32 = 0xCBA6_F780;
    const COUNT_FG: u32 = 0xA6AD_C880;
    const ERROR_FG: u32 = 0xF38B_A880;
    const MODE_ON_FG: u32 = 0xCBA6_F780;

    let queue = cells.queue;
    let atlas = &mut *cells.atlas;
    let instances = &mut *cells.instances;
    // Draws `ch` at a box-relative cell (both halves of a wide glyph).
    let mut put = |row: usize, col: usize, ch: char, fg: u32| {
        let width = char_width(ch).max(1);
        let (left, right) = atlas.glyph_slots(queue, ch as u32, width, GlyphStyle::default());
        let i = (y0 + row) * cols + x0 + col;
        instances[i] = Instance { glyph: left as u32, fg, bg: BOX_BG };
        if width == 2 {
            instances[i + 1] = Instance { glyph: right as u32, fg, bg: BOX_BG };
        }
    };

    // Frame: ╭─ Find ───╮ / │ … │ / ╰─ ^R regex ─╯
    for c in 0..w {
        let (top, mid, bot) = match c {
            0 => ('╭', '│', '╰'),
            _ if c == w - 1 => ('╮', '│', '╯'),
            _ => ('─', ' ', '─'),
        };
        put(0, c, top, BORDER_FG);
        put(1, c, mid, BORDER_FG);
        put(2, c, bot, BORDER_FG);
    }
    for (i, ch) in " Find ".chars().enumerate() {
        put(0, 2 + i, ch, TITLE_FG);
    }
    let hint = " ↵ ↑  ⇧↵ ↓  ^R regex  esc ";
    let hint_len = hint.chars().count();
    if hint_len + 3 < w {
        for (i, ch) in hint.chars().enumerate() {
            put(2, w - 2 - hint_len + i, ch, DIM_FG);
        }
    }

    // Right side of the input row: match counter and the `.*` regex badge.
    let mut counter = Label::new();
    let (status, status_fg) = if search.invalid {
        ("invalid regex", ERROR_FG)
    } else if search.query.is_empty() {
        ("", COUNT_FG)
    } else if search.total == 0 {
        ("no matches", ERROR_FG)
    } else {
        let cur = search.current.map_or(0, |c| c + 1);
        let more = if search.total >= crate::terminal::search::MAX_MATCHES { "+" } else { "" };
        write!(counter, "{cur}/{}{more}", search.total).expect("bounded match counter");
        (counter.as_str(), COUNT_FG)
    };
    put(1, w - 4, '.', if search.regex { MODE_ON_FG } else { DIM_FG });
    put(1, w - 3, '*', if search.regex { MODE_ON_FG } else { DIM_FG });
    let status_len = status.chars().count();
    let status_x = w - 5 - status_len;
    for (i, ch) in status.chars().enumerate() {
        put(1, status_x + i, ch, status_fg);
    }

    // Query, showing its tail when it does not fit, followed by the cursor.
    put(1, 2, '❯', PROMPT_FG);
    let room = status_x.saturating_sub(6);
    let query = search.query.as_str();
    let (start, ellipsis, caret) = query_layout(query, room);
    if shows_placeholder(query.is_empty(), composing) {
        let placeholder = if search.regex { "Search (regex)" } else { "Search (literal)" };
        for (i, ch) in placeholder.chars().take(room).enumerate() {
            put(1, 5 + i, ch, DIM_FG);
        }
    } else {
        let mut col = 4;
        if ellipsis {
            put(1, col, '…', DIM_FG);
            col += 1;
        }
        for ch in query[start..].chars() {
            put(1, col, ch, QUERY_FG);
            col += char_width(ch).max(1);
        }
    }
    put(1, 4 + caret, '▌', CURSOR_FG);

    dirty.mark(y0, y0 + 2);
    Some(((x0 + 4 + caret, y0 + 1), x0 + status_x))
}

#[cfg(test)]
mod tests {
    use super::{geometry, query_layout};

    #[test]
    fn geometry_needs_room_for_the_box() {
        assert_eq!(geometry(80, 1, 30), Some((33, 1, 46)));
        assert_eq!(geometry(25, 1, 30), None, "narrower than 24 columns");
        assert_eq!(geometry(80, 1, 4), None, "box needs 3 rows below the tab bar");
    }

    #[test]
    fn query_layout_shows_the_tail_and_places_the_caret() {
        assert_eq!(query_layout("abc", 20), (0, false, 3));
        let long = "a".repeat(30);
        // 9 chars + the ellipsis fill the 10 cells.
        assert_eq!(query_layout(&long, 10), (21, true, 10));
        assert_eq!(query_layout("日本", 20), (0, false, 4));
        assert_eq!(query_layout("", 20), (0, false, 0));
    }
}

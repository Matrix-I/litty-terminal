//! History search popup (`Ctrl+R`): query, fzf-style matches, preview, key hints.

use super::super::Instance;
use super::{cells_of, clusters, fit, preview_lines, shows_placeholder, Cells, DirtyRows, Label};
use std::fmt::Write;
use crate::render::HistoryView;

/// Warm gold for matched characters.
const MATCH_FG: u32 = 0xF9E2_AF80;

/// Rows of the popup above its list: the border, the query and the separator.
const LIST_TOP: usize = 3;

/// What of the popup a cell of the frame belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupHit {
    Outside,
    /// Row of the list, from the first one shown; it may hold no entry.
    Row(usize),
    /// Somewhere a click does nothing.
    Inside,
}

/// The part of the popup at the frame cell `(col, row)`. `cover`, the cells
/// `(x0, y0, w, h)` of a box drawn over it, takes the clicks on the list there.
pub(in crate::render::renderer) fn hit(
    geometry: (usize, usize, usize, usize, usize),
    col: usize,
    row: usize,
    cover: Option<(usize, usize, usize, usize)>,
) -> PopupHit {
    let (x0, y0, popup_w, popup_h, visible_rows) = geometry;
    if !(x0..x0 + popup_w).contains(&col) || !(y0..y0 + popup_h).contains(&row) {
        return PopupHit::Outside;
    }
    if cover.is_some_and(|(x, y, w, h)| (x..x + w).contains(&col) && (y..y + h).contains(&row)) {
        return PopupHit::Inside;
    }
    match row.checked_sub(y0 + LIST_TOP) {
        Some(row) if row < visible_rows => PopupHit::Row(row),
        _ => PopupHit::Inside,
    }
}

/// Position and size of the popup `(x0, y0, width, height, visible_rows)` in a
/// grid of `cols × total_rows`, of which the first `top_rows` are bands.
pub(in crate::render::renderer) fn geometry(cols: usize, top_rows: usize, total_rows: usize) -> Option<(usize, usize, usize, usize, usize)> {
    if cols < 30 || total_rows < 6 {
        return None;
    }
    let popup_w = (cols * 85 / 100).clamp(48, 92).min(cols.saturating_sub(2));
    let popup_h = if total_rows >= 22 {
        16.min(total_rows.saturating_sub(4))
    } else {
        13.min(total_rows.saturating_sub(2))
    };
    let x0 = (cols.saturating_sub(popup_w)) / 2;
    let y0 = (total_rows.saturating_sub(popup_h)) / 3;
    let y0 = if y0 == 0 && total_rows > popup_h + 1 { 1 } else { y0 };
    // A band row shows the title bar or the tab strip, not popup cells.
    let y0 = y0.max(top_rows);
    let popup_h = popup_h.min(total_rows.saturating_sub(y0));
    if popup_w < 20 || popup_h < 5 {
        return None;
    }
    let visible_rows = if popup_h >= 13 {
        popup_h.saturating_sub(7)
    } else {
        popup_h.saturating_sub(4)
    };
    Some((x0, y0, popup_w, popup_h, visible_rows))
}

/// Whether the user can read all of `notice` that the popup's separator shows:
/// a notice too long for the popup is cut there. The inspector, `(x0, y0, w, h)`
/// cells and drawn later, can cover it in a small window.
pub(in crate::render::renderer) fn notice_seen(
    popup: (usize, usize, usize, usize, usize),
    notice: &str,
    inspector: Option<(usize, usize, usize, usize)>,
) -> bool {
    let (x0, y0, popup_w, _, _) = popup;
    // After the border, one separator cell and a space.
    let (left, row) = (x0 + 3, y0 + 2);
    let right = left + notice.chars().count().min(popup_w - 4);
    !inspector.is_some_and(|(x, y, w, h)| x < right && left < x + w && (y..y + h).contains(&row))
}

/// Whether the user can read the selected command in the list, up to the
/// ellipsis of one that is too long. The inspector (see `notice_seen`) can
/// cover its end, and a part of a command is not enough to run it. True when no
/// command matches: there is nothing to run.
pub(in crate::render::renderer) fn selection_seen(
    popup: (usize, usize, usize, usize, usize),
    search: &HistoryView<'_>,
    inspector: Option<(usize, usize, usize, usize)>,
) -> bool {
    let (x0, y0, popup_w, _, visible_rows) = popup;
    let Some(command) = search.selected_command() else { return true };
    let Some(row) = search.selected.checked_sub(search.scroll_offset).filter(|&row| row < visible_rows) else { return false };
    let row = y0 + LIST_TOP + row;
    let (shown, is_truncated) = fit(command, popup_w.saturating_sub(6));
    let left = x0 + 4;
    let right = left + cells_of(shown) + usize::from(is_truncated);
    !inspector.is_some_and(|(x, y, w, h)| x < right && left < x + w && (y..y + h).contains(&row))
}

/// Query caret `(col, row)` in frame cells: after the query's shown tail, which
/// yields room to `preedit_cells` of IME preedit; `None` when it would sit on
/// the border.
pub(in crate::render::renderer) fn query_caret(geometry: (usize, usize, usize, usize, usize), query: &str, preedit_cells: usize) -> Option<(usize, usize)> {
    let (x0, y0, popup_w, _, _) = geometry;
    let (_, _, caret) = super::query_layout(query, super::query_room(popup_w.saturating_sub(6), preedit_cells));
    let col = x0 + 4 + caret;
    (col < x0 + popup_w - 1).then_some((col, y0 + 1))
}

/// Draws the popup; returns its query caret `(col, row)` in frame cells and the
/// exclusive column limit for an IME preedit there (the right border).
pub(in crate::render::renderer) fn build(
    cells: &mut Cells,
    geometry: (usize, usize, usize, usize, usize),
    total_rows: usize,
    search: &HistoryView<'_>,
    preedit_cells: usize,
    dirty: &mut DirtyRows,
) -> Option<((usize, usize), usize)> {
    let composing = preedit_cells > 0;
    let cols = cells.cols;
    let (x0, y0, popup_w, popup_h, visible_rows) = geometry;

    const POPUP_BG: u32 = 0x1819_2490;       // Catppuccin deep slate (#181924) with bit 7 set
    const BORDER_FG: u32 = 0x585B_7080;      // Slate gray border
    const TITLE_FG: u32 = 0x89DC_EB80;       // Cyan title
    const BADGE_FG: u32 = 0xA6AD_C880;       // Lavender counter
    const SORT_FG: u32 = 0xCBA6_F780;        // Purple sort mode badge
    const PROMPT_FG: u32 = 0xA6E3_A180;      // Green prompt ❯
    const QUERY_FG: u32 = super::BAR_QUERY_FG;       // Crisp white query text
    const DIM_FG: u32 = 0x6C70_8680;         // Dim placeholder
    const CURSOR_FG: u32 = 0xCBA6_F780;      // Lavender block cursor
    const SEL_BG: u32 = 0x3134_4C90;         // Selection highlight background with bit 7 set
    const SEL_ARROW_FG: u32 = 0x00BF_E380;   // Cyan selection arrow ➜
    const SEL_TEXT_FG: u32 = 0xFFFF_FF80;     // Bright white text for selected item
    const TEXT_FG: u32 = 0xBAC2_DE80;        // Soft text for unselected item
    const NOTICE_FG: u32 = 0xFAB3_8780;      // Peach notice on the separator
    const PREVIEW_TITLE_FG: u32 = 0x89DC_EB80;
    const PREVIEW_TEXT_FG: u32 = 0xCDD6_F480;
    const FOOTER_FG: u32 = 0x7F84_9C80;      // Subdued footer text
    const KEY_FG: u32 = 0xCBA6_F780;         // Key indicator

    // 1. Fill popup bounding box with dark background
    for r in 0..popup_h {
        let dst_r = y0 + r;
        if dst_r >= total_rows {
            break;
        }
        let row_start = dst_r * cols;
        for c in 0..popup_w {
            let dst_c = x0 + c;
            if dst_c < cols {
                cells.instances[row_start + dst_c] = Instance {
                    glyph: 0,
                    fg: TEXT_FG,
                    bg: POPUP_BG,
                };
            }
        }
    }
    dirty.mark(y0, (y0 + popup_h - 1).min(total_rows.saturating_sub(1)));

    let queue = cells.queue;

    // 2. Row 0: Top border
    let r0 = y0 * cols;
    let s_tl = cells.atlas.slot(queue, 0x256D) as u32; // ╭
    let s_tr = cells.atlas.slot(queue, 0x256E) as u32; // ╮
    let s_h = cells.atlas.slot(queue, 0x2500) as u32;  // ─
    let s_v = cells.atlas.slot(queue, 0x2502) as u32;  // │

    cells.instances[r0 + x0] = Instance { glyph: s_tl, fg: BORDER_FG, bg: POPUP_BG };
    cells.instances[r0 + x0 + popup_w - 1] = Instance { glyph: s_tr, fg: BORDER_FG, bg: POPUP_BG };
    for c in 1..(popup_w - 1) {
        cells.instances[r0 + x0 + c] = Instance { glyph: s_h, fg: BORDER_FG, bg: POPUP_BG };
    }

    // Title: ╭─ History Search (fzf) ─...
    let title = " History Search (fzf) ";
    for (i, ch) in title.chars().enumerate() {
        if x0 + 2 + i < x0 + popup_w - 1 {
            let slot = cells.atlas.slot(queue, ch as u32) as u32;
            cells.instances[r0 + x0 + 2 + i] = Instance { glyph: slot, fg: TITLE_FG, bg: POPUP_BG };
        }
    }

    // Sort mode badge: [Relevance] or [Recent]
    let mut sort_label = Label::new();
    write!(sort_label, " [{}] ", search.sort_mode.label()).expect("bounded sort label");
    let sort_label = sort_label.as_str();
    let sort_start = x0 + 2 + title.chars().count();
    if sort_start + sort_label.chars().count() + 16 < x0 + popup_w {
        for (i, ch) in sort_label.chars().enumerate() {
            let slot = cells.atlas.slot(queue, ch as u32) as u32;
            cells.instances[r0 + sort_start + i] = Instance { glyph: slot, fg: SORT_FG, bg: POPUP_BG };
        }
    }

    let mut counter = Label::new();
    write!(counter, " [ {}/{} ] ", search.match_count(), search.total_items()).expect("bounded history counter");
    let counter = counter.as_str();
    let counter_len = counter.chars().count();
    if x0 + 2 + title.chars().count() + counter_len + 16 < x0 + popup_w {
        let start_c = x0 + popup_w - 1 - counter_len;
        for (i, ch) in counter.chars().enumerate() {
            let slot = cells.atlas.slot(queue, ch as u32) as u32;
            cells.instances[r0 + start_c + i] = Instance { glyph: slot, fg: BADGE_FG, bg: POPUP_BG };
        }
    }

    // 3. Row 1: Search input
    let r1 = (y0 + 1) * cols;
    cells.instances[r1 + x0] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };
    cells.instances[r1 + x0 + popup_w - 1] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };

    let s_prompt = cells.atlas.slot(queue, 0x276F) as u32; // ❯
    cells.instances[r1 + x0 + 2] = Instance { glyph: s_prompt, fg: PROMPT_FG, bg: POPUP_BG };

    let s_cursor = cells.atlas.slot(queue, 0x258C) as u32; // ▋ left half block cursor
    if shows_placeholder(search.query.is_empty(), composing) {
        let placeholder = "FZF syntax: 'exact  ^prefix  suffix$  !exclude  fuzzy...";
        for (i, ch) in placeholder.chars().enumerate() {
            if x0 + 4 + i < x0 + popup_w - 1 {
                let slot = cells.atlas.slot(queue, ch as u32) as u32;
                cells.instances[r1 + x0 + 4 + i] = Instance { glyph: slot, fg: DIM_FG, bg: POPUP_BG };
            }
        }
    } else {
        let room = super::query_room(popup_w.saturating_sub(6), preedit_cells);
        let (start, ellipsis, _) = super::query_layout(search.query, room);
        let mut col = x0 + 4;
        if ellipsis {
            let slot = cells.atlas.slot(queue, '…' as u32) as u32;
            cells.instances[r1 + col] = Instance { glyph: slot, fg: DIM_FG, bg: POPUP_BG };
            col += 1;
        }
        for (cluster, width) in clusters(&search.query[start..]) {
            cells.put(r1 + col, cluster, width, QUERY_FG, POPUP_BG);
            col += width;
        }
    }
    let caret = query_caret(geometry, search.query, preedit_cells);
    if let Some((col, _)) = caret {
        cells.instances[r1 + col] = Instance { glyph: s_cursor, fg: CURSOR_FG, bg: POPUP_BG };
    }

    // 4. Row 2: Separator line
    let r2 = (y0 + 2) * cols;
    let s_ml = cells.atlas.slot(queue, 0x251C) as u32; // ├
    let s_mr = cells.atlas.slot(queue, 0x2524) as u32; // ┤
    cells.instances[r2 + x0] = Instance { glyph: s_ml, fg: BORDER_FG, bg: POPUP_BG };
    cells.instances[r2 + x0 + popup_w - 1] = Instance { glyph: s_mr, fg: BORDER_FG, bg: POPUP_BG };
    for c in 1..(popup_w - 1) {
        cells.instances[r2 + x0 + c] = Instance { glyph: s_h, fg: BORDER_FG, bg: POPUP_BG };
    }
    if let Some(notice) = search.notice {
        let padded = std::iter::once(' ').chain(notice.chars()).chain(std::iter::once(' '));
        for (i, ch) in padded.take(popup_w - 3).enumerate() {
            let slot = cells.atlas.slot(queue, ch as u32) as u32;
            cells.instances[r2 + x0 + 2 + i] = Instance { glyph: slot, fg: NOTICE_FG, bg: POPUP_BG };
        }
    }

    // 5. Result items
    let s_arrow = cells.atlas.slot(queue, 0x279C) as u32; // ➜
    let s_ellipsis = cells.atlas.slot(queue, '…' as u32) as u32;

    for row_i in 0..visible_rows {
        let dst_r = y0 + LIST_TOP + row_i;
        if dst_r >= total_rows {
            break;
        }
        let r_start = dst_r * cols;
        cells.instances[r_start + x0] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };
        cells.instances[r_start + x0 + popup_w - 1] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };

        let item_i = search.scroll_offset + row_i;
        if item_i < search.filtered.len() {
            let m = &search.filtered[item_i];
            let is_selected = item_i == search.selected;
            let row_bg = if is_selected { SEL_BG } else { POPUP_BG };

            // Fill interior with row background
            for c in 1..(popup_w - 1) {
                cells.instances[r_start + x0 + c] = Instance { glyph: 0, fg: TEXT_FG, bg: row_bg };
            }

            if is_selected {
                cells.instances[r_start + x0 + 2] = Instance { glyph: s_arrow, fg: SEL_ARROW_FG, bg: row_bg };
            }

            if let Some(cmd) = search.items.get(m.item_index) {
                let avail_w = popup_w.saturating_sub(6);
                let (display, is_truncated) = fit(cmd, avail_w);
                // `match_indices` counts characters, `col` columns.
                let (mut ci, mut col) = (0, r_start + x0 + 4);
                for (cluster, width) in clusters(display) {
                    let next = ci + cluster.chars().count();
                    let is_match = m.match_indices.iter().any(|i| (ci..next).contains(i));
                    let fg = if is_match {
                        MATCH_FG
                    } else if is_selected {
                        SEL_TEXT_FG
                    } else {
                        TEXT_FG
                    };
                    cells.put(col, cluster, width, fg, row_bg);
                    (ci, col) = (next, col + width);
                }
                if is_truncated && avail_w > 0 {
                    cells.instances[col] = Instance {
                        glyph: s_ellipsis,
                        fg: DIM_FG,
                        bg: row_bg,
                    };
                }
            }
        } else if search.filtered.is_empty() && row_i == 0 {
            let no_res = "  No matching commands found";
            for (ci, ch) in no_res.chars().enumerate() {
                if x0 + 4 + ci < x0 + popup_w - 1 {
                    let slot = cells.atlas.slot(queue, ch as u32) as u32;
                    cells.instances[r_start + x0 + 4 + ci] = Instance { glyph: slot, fg: DIM_FG, bg: POPUP_BG };
                }
            }
        }
    }

    // 6. Command Preview Section (if popup is tall enough)
    let has_preview = popup_h >= 13;
    if has_preview {
        let prev_sep_r = y0 + LIST_TOP + visible_rows;
        let r_sep = prev_sep_r * cols;
        cells.instances[r_sep + x0] = Instance { glyph: s_ml, fg: BORDER_FG, bg: POPUP_BG };
        cells.instances[r_sep + x0 + popup_w - 1] = Instance { glyph: s_mr, fg: BORDER_FG, bg: POPUP_BG };
        for c in 1..(popup_w - 1) {
            cells.instances[r_sep + x0 + c] = Instance { glyph: s_h, fg: BORDER_FG, bg: POPUP_BG };
        }
        let prev_title = " Preview ";
        for (i, ch) in prev_title.chars().enumerate() {
            if x0 + 2 + i < x0 + popup_w - 1 {
                let slot = cells.atlas.slot(queue, ch as u32) as u32;
                cells.instances[r_sep + x0 + 2 + i] = Instance { glyph: slot, fg: PREVIEW_TITLE_FG, bg: POPUP_BG };
            }
        }

        let preview_rows = popup_h.saturating_sub(4 + visible_rows + 1);
        let selected_cmd = search.selected_command().unwrap_or("");
        let avail_w = popup_w.saturating_sub(6);

        let mut lines = preview_lines(selected_cmd, avail_w);

        for p_i in 0..preview_rows {
            let cur_r = prev_sep_r + 1 + p_i;
            if cur_r >= total_rows {
                break;
            }
            let r_start = cur_r * cols;
            cells.instances[r_start + x0] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };
            cells.instances[r_start + x0 + popup_w - 1] = Instance { glyph: s_v, fg: BORDER_FG, bg: POPUP_BG };
            if let Some(pline) = lines.next() {
                let mut col = r_start + x0 + 3;
                for (cluster, width) in clusters(pline) {
                    cells.put(col, cluster, width, PREVIEW_TEXT_FG, POPUP_BG);
                    col += width;
                }
            }
        }
    }

    // 7. Last row: Bottom border and key hints
    let rf = (y0 + popup_h - 1) * cols;
    let s_bl = cells.atlas.slot(queue, 0x2570) as u32; // ╰
    let s_br = cells.atlas.slot(queue, 0x256F) as u32; // ╯
    cells.instances[rf + x0] = Instance { glyph: s_bl, fg: BORDER_FG, bg: POPUP_BG };
    cells.instances[rf + x0 + popup_w - 1] = Instance { glyph: s_br, fg: BORDER_FG, bg: POPUP_BG };
    for c in 1..(popup_w - 1) {
        cells.instances[rf + x0 + c] = Instance { glyph: s_h, fg: BORDER_FG, bg: POPUP_BG };
    }

    // Key hints
    let hints: &[(&str, &str)] = if popup_w >= 70 {
        &[("Enter", "Run"), ("Tab", "Insert"), ("Ctrl+R", "Sort"), ("Shift+Del", "Del"), ("Esc", "Close")]
    } else if popup_w >= 54 {
        &[("Enter", "Run"), ("Tab", "Insert"), ("Ctrl+R", "Sort"), ("Esc", "Close")]
    } else {
        &[("Enter", "Run"), ("Tab", "Edit"), ("Esc", "Close")]
    };

    let mut total_hint_len = 0;
    for (i, (key, label)) in hints.iter().enumerate() {
        if i > 0 {
            total_hint_len += 3; // " • "
        }
        total_hint_len += key.chars().count() + 2 + label.chars().count(); // "key: label"
    }
    total_hint_len += 2; // leading and trailing spaces

    if total_hint_len + 4 <= popup_w {
        let mut start_c = x0 + (popup_w - total_hint_len) / 2;
        let s_space = 0;
        cells.instances[rf + start_c] = Instance { glyph: s_space, fg: FOOTER_FG, bg: POPUP_BG };
        start_c += 1;

        for (i, (key, label)) in hints.iter().enumerate() {
            if i > 0 {
                // " • "
                cells.instances[rf + start_c] = Instance { glyph: s_space, fg: FOOTER_FG, bg: POPUP_BG };
                let s_dot = cells.atlas.slot(queue, '•' as u32) as u32;
                cells.instances[rf + start_c + 1] = Instance { glyph: s_dot, fg: DIM_FG, bg: POPUP_BG };
                cells.instances[rf + start_c + 2] = Instance { glyph: s_space, fg: FOOTER_FG, bg: POPUP_BG };
                start_c += 3;
            }
            for ch in key.chars() {
                let slot = cells.atlas.slot(queue, ch as u32) as u32;
                cells.instances[rf + start_c] = Instance { glyph: slot, fg: KEY_FG, bg: POPUP_BG };
                start_c += 1;
            }
            let s_colon = cells.atlas.slot(queue, ':' as u32) as u32;
            cells.instances[rf + start_c] = Instance { glyph: s_colon, fg: FOOTER_FG, bg: POPUP_BG };
            cells.instances[rf + start_c + 1] = Instance { glyph: s_space, fg: FOOTER_FG, bg: POPUP_BG };
            start_c += 2;
            for ch in label.chars() {
                let slot = cells.atlas.slot(queue, ch as u32) as u32;
                cells.instances[rf + start_c] = Instance { glyph: slot, fg: FOOTER_FG, bg: POPUP_BG };
                start_c += 1;
            }
        }
        cells.instances[rf + start_c] = Instance { glyph: s_space, fg: FOOTER_FG, bg: POPUP_BG };
    }
    caret.map(|c| (c, x0 + popup_w - 1))
}

#[cfg(test)]
mod tests {
    use super::{geometry, notice_seen, query_caret, selection_seen};
    use crate::render::HistoryView;
    use crate::terminal::history::{MatchResult, SortMode};

    #[test]
    fn a_cell_of_the_popup_is_a_list_row_only_between_its_separators() {
        use super::{hit, PopupHit};
        let popup = geometry(100, 0, 30).expect("fits");
        let (x0, y0, w, h, visible) = popup;
        let at = |col, row| hit(popup, col, row, None);
        assert_eq!(at(x0, y0 + 3), PopupHit::Row(0));
        assert_eq!(at(x0 + w - 1, y0 + 2 + visible), PopupHit::Row(visible - 1));
        assert_eq!(at(x0, y0 + 2), PopupHit::Inside, "the query's separator");
        assert_eq!(at(x0, y0 + 3 + visible), PopupHit::Inside, "the preview's separator");
        assert_eq!(at(x0 - 1, y0 + 3), PopupHit::Outside);
        assert_eq!(at(x0 + w, y0 + 3), PopupHit::Outside);
        assert_eq!(at(x0, y0 - 1), PopupHit::Outside);
        assert_eq!(at(x0, y0 + h), PopupHit::Outside);
        let cover = Some((x0 + 5, y0 + 3, 2, 1));
        assert_eq!(hit(popup, x0 + 5, y0 + 3, cover), PopupHit::Inside);
        assert_eq!(hit(popup, x0 + 7, y0 + 3, cover), PopupHit::Row(0));
    }

    #[test]
    fn geometry_centers_and_sizes_popup() {
        assert_eq!(geometry(100, 0, 40), Some((7, 8, 85, 16, 9)));
        assert_eq!(geometry(60, 0, 12), Some((4, 1, 51, 10, 6)), "short window: no preview, nudged off row 0");
        assert_eq!(geometry(29, 0, 40), None, "needs 30 columns");
        assert_eq!(geometry(100, 0, 5), None, "needs 6 rows");
        assert_eq!(geometry(60, 2, 12), Some((4, 2, 51, 10, 6)), "below the title bar and the tab strip");
        assert_eq!(geometry(60, 2, 7), Some((4, 2, 51, 5, 1)), "cut to the rows below the bands");
        assert_eq!(geometry(60, 2, 6), None, "no 5 rows below the bands");
    }

    #[test]
    fn a_notice_is_seen_only_when_the_inspector_covers_none_of_it() {
        let popup = geometry(48, 0, 14).unwrap();
        assert_eq!(popup, (1, 1, 46, 12, 8), "its notice starts at column 4 of row 3");
        let short = "Not found";
        let seen = |popup, inspector| notice_seen(popup, short, inspector);
        assert!(seen(popup, None));
        assert!(!seen(popup, Some((2, 2, 46, 12))), "all of it is covered");
        assert!(!seen(popup, Some((5, 2, 43, 12))), "only its first column shows");
        assert!(!seen(popup, Some((12, 2, 36, 12))), "its last column is covered");
        assert!(seen(popup, Some((13, 2, 35, 12))), "the inspector starts after it");
        assert!(seen(popup, Some((2, 4, 46, 10))), "the inspector starts below it");
        // One too long for the popup is cut there: what the popup shows is enough.
        let long = "x".repeat(60);
        assert!(notice_seen(popup, &long, None));
        assert!(!notice_seen(popup, &long, Some((45, 2, 3, 12))), "the last column drawn is covered");
        assert!(notice_seen(popup, &long, Some((46, 2, 2, 12))), "only the border is covered");
        // Bands push the popup down, and a short window cuts it: the notice stays on its third row.
        for total_rows in [14, 7] {
            let popup = geometry(48, 2, total_rows).unwrap();
            assert!(!seen(popup, Some((2, 4, 46, total_rows - 4))), "{total_rows} rows: on row 4");
            assert!(seen(popup, Some((2, 5, 46, total_rows - 5))), "{total_rows} rows: above the inspector");
        }
    }

    #[test]
    fn a_selection_is_seen_only_when_no_column_of_it_is_covered() {
        let popup = geometry(48, 0, 14).unwrap();
        assert_eq!(popup, (1, 1, 46, 12, 8), "its first command starts at column 5 of row 4");
        // "a漢" ends at column 7; the long one fills columns 5 to 44, the last with an ellipsis.
        let items = std::collections::VecDeque::from(["a漢".to_string(), "x".repeat(41)]);
        let filtered: Vec<_> = (0..2).map(|item_index| MatchResult { item_index, score: 0, match_indices: Vec::new() }).collect();
        let seen = |selected, filtered: &[MatchResult], inspector| {
            let view = HistoryView { is_open: true, query: "", selected, scroll_offset: 0, sort_mode: SortMode::Relevance, items: &items, filtered, notice: None };
            selection_seen(popup, &view, inspector)
        };
        assert!(seen(0, &filtered, None));
        assert!(seen(0, &filtered, Some((8, 2, 40, 12))), "right of it");
        assert!(!seen(0, &filtered, Some((7, 2, 41, 12))), "its last column");
        assert!(!seen(0, &filtered, Some((0, 4, 48, 10))));
        assert!(seen(0, &filtered, Some((0, 5, 48, 9))), "below it");
        assert!(seen(1, &filtered, Some((45, 2, 3, 12))));
        assert!(!seen(1, &filtered, Some((44, 2, 4, 12))), "the ellipsis says that there is more");
        assert!(seen(0, &[], Some((0, 1, 48, 13))), "nothing to run");
    }

    #[test]
    fn query_caret_follows_the_query_and_stops_at_the_border() {
        let g = geometry(100, 0, 40).unwrap();
        let (x0, y0, w, _, _) = g;
        assert_eq!(query_caret(g, "", 0), Some((x0 + 4, y0 + 1)));
        assert_eq!(query_caret(g, "ls", 0), Some((x0 + 6, y0 + 1)));
        // Long queries show `…` plus their tail in `w - 6` cells; the caret sits after it.
        let long = "a".repeat(w + 10);
        assert_eq!(query_caret(g, &long, 0), Some((x0 + 4 + (w - 6), y0 + 1)));
    }

    #[test]
    fn query_caret_shows_the_tail_and_yields_to_the_preedit() {
        let g = geometry(100, 0, 40).unwrap();
        let (x0, y0, w, _, _) = g;
        let long = "a".repeat(w + 10);
        assert_eq!(query_caret(g, &long, 6), Some((x0 + 4 + (w - 6 - 6), y0 + 1)));
        assert_eq!(query_caret(g, "ls", 6), Some((x0 + 6, y0 + 1)));
    }

    /// `match_indices` counts characters, while a cell holds a cluster that is
    /// one or two columns wide.
    #[test]
    fn matched_characters_are_highlighted_in_their_cells() {
        use super::super::super::Instance;
        use super::super::Cells;
        use crate::render::atlas::{load_font, Atlas};

        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return;
        }
        let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
        let popup = geometry(100, 0, 40).unwrap();
        let (x0, y0, ..) = popup;
        let items = std::collections::VecDeque::from(["e\u{301}日x".to_string()]);
        // The character matched, and the columns of the cell that holds it.
        for (index, lit) in [(0, vec![x0 + 4]), (1, vec![x0 + 4]), (2, vec![x0 + 5, x0 + 6]), (3, vec![x0 + 7])] {
            let filtered = [MatchResult { item_index: 0, score: 0, match_indices: vec![index] }];
            let view = HistoryView {
                is_open: true, query: "", selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &filtered, notice: None,
            };
            let mut instances = vec![Instance::default(); 100 * 40];
            let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 100 };
            super::build(&mut cells, popup, 40, &view, 0, &mut super::DirtyRows::NONE.clone());
            let row = &instances[(y0 + 3) * 100..][..100];
            let gold: Vec<usize> = (0..100).filter(|&col| row[col].fg == super::MATCH_FG).collect();
            assert_eq!(gold, lit, "match at character {index}");
        }
    }
}

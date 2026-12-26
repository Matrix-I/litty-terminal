//! One pane row → cell instances: glyph slots (shaped, bidi, clusters, wide),
//! selection / find highlights, decorations, split divider flags.

use super::ui::Cells;
use super::{Instance, Renderer, COLOR_GLYPH, PANE_TEXT, SPILLS, UNFOCUSED};
use crate::render::atlas::GlyphStyle;
use crate::terminal::grid::{char_width, Grid, Hyperlink, SearchHit, BG_EXTRA, BG_SET, BG_STRIKE, BG_UNDERLINE_MASK, FG_BOLD, FG_EXTRA, FG_ITALIC, FG_SET, UNDERLINE_SINGLE};
use crate::render::PaneRect;

/// Inputs shared by every row of one pane in one frame.
#[derive(Clone, Copy)]
pub(super) struct PaneRowCtx<'a> {
    pub(super) rect: &'a PaneRect,
    pub(super) is_active: bool,
    pub(super) active_rect: Option<&'a PaneRect>,
    pub(super) hovered_link: Option<&'a Hyperlink>,
    /// This pane's OSC 10 / 11 defaults when they differ from the active pane's.
    pub(super) pane_defaults: Option<(u32, u32)>,
    /// Columns drawn: `rect.cols.min(grid.cols)`.
    pub(super) p_cols: usize,
    /// `selection-background` / `selection-foreground` instance colors.
    pub(super) selection_colors: (u32, u32),
}

/// Per-row buffers reused across rows and frames (never shrunk).
#[derive(Default)]
pub(super) struct RowScratch {
    /// Shaped slot keys of the row being built.
    pub(super) shaped: Vec<u32>,
    /// Bidi scratch: characters, levels and visual order.
    pub(super) bidi_chars: Vec<char>,
    pub(super) bidi_levels: Vec<u8>,
    pub(super) bidi_order: Vec<u16>,
}

impl Renderer {
    /// The cell instances and the row scratch, borrowed together.
    pub(super) fn row_target(&mut self, cols: usize) -> (Cells<'_>, &mut RowScratch) {
        (
            Cells {
                atlas: &mut self.atlas,
                queue: &self.queue,
                instances: self.instances.as_mut_slice(),
                cols,
            },
            &mut self.row_scratch,
        )
    }
}

pub(super) fn build_pane_row(
    cells: &mut Cells,
    scratch: &mut RowScratch,
    g: &Grid,
    pane: &PaneRowCtx,
    src_row: usize,
    instance_start: Option<usize>,
    dst_row: usize,
) {
    let (sel_bg, sel_fg) = pane.selection_colors;
    const MATCH_BG: u32 = 0x5C4D_2080; // Dim amber for every find match
    const MATCH_FG: u32 = 0xF9E2_AF80;
    const CURRENT_BG: u32 = 0xF9A8_2580; // Bright orange for the focused match
    const CURRENT_FG: u32 = 0x1E1E_2E80;
    let rect = pane.rect;
    let row = g.display_row(src_row);
    let hits = g.search_hits(src_row);
    let start = instance_start.unwrap_or(dst_row * cells.cols + rect.col);
    let link_cols = pane.hovered_link.and_then(|l| l.cols_on(src_row));
    let is_last_row = src_row + 1 == rect.rows;

    let is_border_right_active = pane.is_active
        || pane.active_rect.is_some_and(|ar| {
            ar.col == rect.col + rect.cols
                && ar.row < rect.row + rect.rows
                && ar.row + ar.rows > rect.row
        });

    let is_border_bottom_active = pane.is_active
        || pane.active_rect.is_some_and(|ar| {
            ar.row == rect.row + rect.rows
                && ar.col < rect.col + rect.cols
                && ar.col + ar.cols > rect.col
        });

    // Right-to-left text: cells are drawn in visual order (`col` is the
    // logical column, `v` where it is drawn) and Arabic letters joined.
    let RowScratch { shaped, bidi_chars: chars, bidi_levels: levels, bidi_order: order } = scratch;
    let bidi = g.bidi_order(src_row, chars, levels, order);
    // Ligatures / `font-feature` substitutions for this row (not mixed with bidi).
    let any_shaped = !bidi && cells.atlas.shape_row(row, shaped);
    let out = &mut cells.instances[start..start + pane.p_cols];
    // Right half of a double-width glyph, drawn in the placeholder cell after it.
    let mut wide_right: Option<u16> = None;
    for (v, dst) in out.iter_mut().enumerate().take(row.len()) {
        let col = if bidi { order[v] as usize } else { v };
        let cell = &row[col];
        let shaped_key = if any_shaped { shaped[col] } else { 0 };
        // Arabic contextual form from the logical neighbours.
        let form = if bidi {
            let c = chars[col];
            let joined = crate::terminal::bidi::arabic_form(col.checked_sub(1).map(|i| chars[i]), c, chars.get(col + 1).copied());
            (joined != c).then_some(joined)
        } else {
            None
        };
        let slot = match (cell.codepoint, wide_right.take()) {
            _ if shaped_key == crate::render::atlas::SHAPED_BLANK => crate::render::atlas::BLANK_SLOT,
            _ if shaped_key != 0 => cells.atlas.slot(cells.queue, shaped_key),
            (0, Some(right)) => right,
            // Kitty unicode placeholder: the image is drawn over it.
            (cp, _) if cp & crate::terminal::grid::PH_FLAG != 0 => crate::render::atlas::BLANK_SLOT,
            (cp, _) if cp & crate::terminal::grid::CLUSTER_FLAG != 0 => {
                let width = if crate::terminal::grid::is_wide_cp(cp) { 2 } else { 1 };
                let style = GlyphStyle { bold: cell.fg & FG_BOLD != 0, italic: cell.fg & FG_ITALIC != 0 };
                let text = g.cluster(cp).unwrap_or("");
                // A joined Arabic letter keeps its marks.
                let mut joined = [0u8; crate::terminal::grid::MAX_CLUSTER_BYTES + 3];
                let text = match form {
                    Some(f) => {
                        joined_cluster(text, f, &mut joined)
                    }
                    None => text,
                };
                let (left, right) = cells.atlas.cluster_slots(cells.queue, text, width, style);
                if width == 2 {
                    wide_right = Some(right);
                }
                left
            }
            (cp, _) => {
                let cp = form.map_or(cp, |f| f as u32);
                let width = char::from_u32(cp).map_or(1, char_width);
                let style = GlyphStyle { bold: cell.fg & FG_BOLD != 0, italic: cell.fg & FG_ITALIC != 0 };
                let (left, right) = cells.atlas.glyph_slots(cells.queue, cp, width, style);
                if width == 2 {
                    wide_right = Some(right);
                }
                left
            }
        };
        // Underline style + strikethrough; a hovered link gets at least a single underline.
        let hovered = link_cols.is_some_and(|(start, end)| col >= start && col <= end);
        let deco = match cell.bg & (BG_UNDERLINE_MASK | BG_STRIKE) {
            d if hovered && d & BG_UNDERLINE_MASK == 0 => d | UNDERLINE_SINGLE as u32,
            d => d,
        };

        // Divider flags (bit 0: right, bit 1: bottom, bit 2: active) packed into high 16 bits of glyph
        let mut div_flags = 0u32;
        if rect.has_border_right && v + 1 == rect.cols {
            div_flags |= 1;
            if is_border_right_active {
                div_flags |= 4;
            }
        }
        if rect.has_border_bottom && is_last_row && g.scroll_fraction == 0.0 {
            div_flags |= 2;
            if is_border_bottom_active {
                div_flags |= 4;
            }
        }
        let mut glyph_with_div = (slot as u32) | (div_flags << 16);
        if let Some(c) = g.underline_color(cell).filter(|_| deco & BG_UNDERLINE_MASK != 0) {
            let rgb444 = ((c >> 20) & 0xF00) | ((c >> 16) & 0xF0) | ((c >> 12) & 0xF);
            glyph_with_div |= (1 << 31) | (rgb444 << 19);
        }

        let hit = hits.at(col);
        if g.is_selected(src_row, col) {
            *dst = Instance { glyph: glyph_with_div, fg: sel_fg, bg: sel_bg | deco };
        } else if hit != SearchHit::None {
            let (fg, bg) = if hit == SearchHit::Current { (CURRENT_FG, CURRENT_BG) } else { (MATCH_FG, MATCH_BG) };
            *dst = Instance { glyph: glyph_with_div, fg, bg: bg | deco };
        } else {
            let mut fg = cell.fg & !FG_EXTRA;
            let mut bg = (cell.bg & !(BG_EXTRA | BG_UNDERLINE_MASK | BG_STRIKE)) | deco;
            // This pane's OSC 10 / 11 defaults differ from the shader's.
            if let Some((pane_fg, pane_bg)) = pane.pane_defaults {
                if fg & FG_SET == 0 {
                    fg |= pane_fg | FG_SET;
                }
                if bg & BG_SET == 0 {
                    bg |= pane_bg | BG_SET;
                }
            }
            *dst = Instance { glyph: glyph_with_div, fg, bg };
        }
        if cells.atlas.is_color(slot) {
            dst.fg |= COLOR_GLYPH;
        }
        dst.fg |= PANE_TEXT;
        if cells.atlas.has_spill(slot) {
            dst.fg |= SPILLS;
        }
        if !pane.is_active {
            dst.bg |= UNFOCUSED;
        }
    }
}

/// Replacing one UTF-8 scalar can grow a bounded cluster by at most three bytes.
fn joined_cluster<'a>(text: &str, form: char, out: &'a mut [u8; crate::terminal::grid::MAX_CLUSTER_BYTES + 3]) -> &'a str {
    let first_len = text.chars().next().map_or(0, char::len_utf8);
    let head_len = form.encode_utf8(out).len();
    let tail = &text.as_bytes()[first_len..];
    out[head_len..head_len + tail.len()].copy_from_slice(tail);
    std::str::from_utf8(&out[..head_len + tail.len()]).expect("joined UTF-8 cluster")
}

#[cfg(test)]
#[test]
fn joined_maximum_cluster_keeps_every_mark_without_allocating() {
    let text = format!("ب{}", "\u{064e}".repeat(31));
    let mut buffer = [0; crate::terminal::grid::MAX_CLUSTER_BYTES + 3];
    let form = crate::terminal::bidi::arabic_form(None, 'ب', None);
    assert_eq!(text.len(), crate::terminal::grid::MAX_CLUSTER_BYTES);
    assert_eq!(crate::test_alloc::allocations(|| {
        let joined = joined_cluster(&text, form, &mut buffer);
        assert_eq!(joined.len(), 65);
        assert_eq!(joined.chars().skip(1).count(), 31);
        assert!(joined.chars().skip(1).all(|c| c == '\u{064e}'));
    }), 0);
}

#[cfg(test)]
#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn a_hovered_link_is_underlined_on_every_row_it_covers() {
    use crate::render::atlas::{load_font, Atlas};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    let mut g = Grid::new(20, 4);
    let mut parser = vte::Parser::new();
    for &b in b"go https://example.com/abcdefghij ok" {
        g.feed_byte(&mut parser, b);
    }
    let link = g.find_hyperlink_at(1, 2, None).expect("soft-wrapped link");
    let rect = PaneRect { id: 1, col: 0, row: 0, cols: 20, rows: 4, has_border_right: false, has_border_bottom: false };
    let ctx = PaneRowCtx {
        rect: &rect,
        is_active: true,
        active_rect: None,
        hovered_link: Some(&link),
        pane_defaults: None,
        p_cols: 20,
        selection_colors: (0, 0),
    };
    let mut instances = vec![Instance { glyph: 0, fg: 0, bg: 0 }; 20 * 4];
    let mut scratch = RowScratch::default();
    let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 20 };
    for _ in 0..3 {
        (0..4).for_each(|row| build_pane_row(&mut cells, &mut scratch, &g, &ctx, row, None, row));
    }
    let allocations = crate::test_alloc::allocations(|| {
        (0..4).for_each(|row| build_pane_row(&mut cells, &mut scratch, &g, &ctx, row, None, row));
    });
    assert_eq!(allocations, 0);
    let underlined: Vec<usize> = (0..instances.len())
        .filter(|&i| instances[i].bg & BG_UNDERLINE_MASK != 0)
        .collect();
    assert_eq!(underlined, (3..33).collect::<Vec<_>>());
}

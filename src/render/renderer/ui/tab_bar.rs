//! Tab strip on the top row: close button, centered title, shortcut badge.

use super::super::Instance;
use super::{cells_of, clusters, fit, Cells};

/// Tabs beyond this count are never shifted: the shader holds one shift per tab.
pub const MAX_SHIFTED_TABS: usize = 16;

/// Everything the tab strip draws from, borrowed for one frame.
#[derive(Clone, Copy)]
pub struct TabBarView<'a> {
    pub titles: &'a [String],
    pub active: usize,
    /// Per-tab column shift from its equal-width slot (a dragged or settling tab).
    pub shifts: &'a [i32],
    /// Tab drawn above the others while it is dragged.
    pub dragged: Option<usize>,
    /// The shifts changed since the last frame, so the strip must be rebuilt.
    pub dirty: bool,
    /// A title bar band sits above the strip (Linux client-side decorations).
    pub titlebar: bool,
    /// Text of the title bar: the full window title.
    pub title: &'a str,
}

impl<'a> TabBarView<'a> {
    pub fn new(titles: &'a [String], active: usize) -> Self {
        Self { titles, active, shifts: &[], dragged: None, dirty: false, titlebar: false, title: "" }
    }

    /// Column shift of tab `index`; zero when there are too many tabs to shift.
    /// Whether the tab strip is shown: always without a title bar, with two or more tabs under one.
    pub fn has_strip(&self) -> bool {
        !self.titlebar || self.titles.len() > 1
    }

    /// Rows of bands at the top of the window: the title bar and the tab strip.
    pub fn bands(&self) -> usize {
        usize::from(self.titlebar) + usize::from(self.has_strip())
    }

    pub fn shift(&self, index: usize) -> i32 {
        if self.titles.len() > MAX_SHIFTED_TABS {
            return 0;
        }
        self.shifts.get(index).copied().unwrap_or(0)
    }
}

pub(in crate::render::renderer) fn build(cells: &mut Cells, view: TabBarView) {
    let mut row = 0;
    if view.titlebar {
        build_title(cells, view.title);
        row = 1;
    }
    if view.has_strip() {
        build_strip(cells, view, row);
    }
}

/// Title bar row: the full window title centered, clear of the window buttons at the right.
fn build_title(cells: &mut Cells, title: &str) {
    const TITLE_FG: u32 = 0xF2F2_F780;
    let cols = cells.cols;
    for dst in &mut cells.instances[0..cols] {
        *dst = Instance { glyph: 0, fg: TITLE_FG, bg: 0 };
    }
    // The title is centered on the window; the buttons' columns on each side stay free.
    let avail = cols.saturating_sub(2 * CONTROL_COLS);
    if avail == 0 {
        return;
    }
    let (shown, cut) = fit(title, avail);
    let mut col = (cols - cells_of(shown) - usize::from(cut)) / 2;
    for (cluster, width) in clusters(shown).chain(clusters(if cut { "…" } else { "" })) {
        cells.put(col, cluster, width, TITLE_FG, 0);
        col += width;
    }
}

fn build_strip(cells: &mut Cells, view: TabBarView, row: usize) {
    let cols = cells.cols;
    const INACTIVE_FG: u32 = 0x8E90_9980;
    const BAR_BG: u32 = 0x1C1D_2080;
    let base = row * cols;

    for dst in &mut cells.instances[base..base + cols] {
        *dst = Instance { glyph: 0, fg: INACTIVE_FG, bg: BAR_BG };
    }

    let n = view.titles.len().max(1);
    for i in draw_order(view.titles.len(), view.dragged) {
        draw_tab(cells, view, base, cols, n, i);
    }
}

/// Tab indices in painting order: the dragged tab last, so it covers its neighbours.
fn draw_order(count: usize, dragged: Option<usize>) -> impl Iterator<Item = usize> {
    let dragged = dragged.filter(|&d| d < count);
    (0..count).filter(move |&i| Some(i) != dragged).chain(dragged)
}

/// Column of the close button, counted from the tab's left edge.
const CLOSE_COL: usize = 1;

/// Whether column `col` of the tab drawn over `c0..c1` closes it: the close
/// button or a column beside it.
pub(in crate::render::renderer) fn on_close(c0: usize, c1: usize, col: usize) -> bool {
    shows_close(c1 - c0) && col <= c0 + CLOSE_COL + 1
}

/// The tab drawn at column `col`, with the columns it is drawn over: the one
/// painted last where tabs overlap, `None` where a moved tab left a gap.
pub(in crate::render::renderer) fn tab_at(
    cols: usize,
    count: usize,
    col: usize,
    shifts: &[i32],
    dragged: Option<usize>,
) -> Option<(usize, usize, usize)> {
    draw_order(count, dragged)
        .filter_map(|i| {
            let (c0, c1) = shifted_span(cols, count, i, shifts.get(i).copied().unwrap_or(0))?;
            (c0..c1).contains(&col).then_some((i, c0, c1))
        })
        .last()
}

fn draw_tab(cells: &mut Cells, view: TabBarView, base: usize, cols: usize, n: usize, i: usize) {
    const ACTIVE_FG: u32 = 0xF2F2_F780;
    const ACTIVE_BADGE_FG: u32 = 0xA6A8_B380;
    const INACTIVE_FG: u32 = 0x8E90_9980;
    const INACTIVE_BADGE_FG: u32 = 0x686A_7380;
    const BAR_BG: u32 = 0x1C1D_2080;

    let Some((c0, c1)) = shifted_span(cols, n, i, view.shift(i)) else { return };
    // A tab drawn over a neighbour must not show the neighbour's glyphs.
    for dst in &mut cells.instances[base + c0..base + c1] {
        *dst = Instance { glyph: 0, fg: INACTIVE_FG, bg: BAR_BG };
    }
    let span = c1.saturating_sub(c0);
    if span < 4 {
        return;
    }
    let Some(title) = view.titles.get(i) else { return };
    let (fg, badge_fg) = if i == view.active {
        (ACTIVE_FG, ACTIVE_BADGE_FG)
    } else {
        (INACTIVE_FG, INACTIVE_BADGE_FG)
    };

    // Left-aligned close button ('✕' at c0 + 1)
    let left_reserve = if shows_close(span) {
        let close_slot = cells.atlas.slot(cells.queue, '✕' as u32);
        cells.instances[base + c0 + CLOSE_COL] = Instance { glyph: close_slot as u32, fg: badge_fg, bg: BAR_BG };
        3
    } else {
        1
    };

    // Right-aligned shortcut badge (`⌘1`..`⌘9` on macOS, `^1`..`^9` on Linux).
    let badge_reserve = if i < 9 && span >= 10 {
        #[cfg(target_os = "macos")]
        let mod_ch = '⌘';
        #[cfg(not(target_os = "macos"))]
        let mod_ch = '^';
        let digit = (b'1' + i as u8) as char;
        let bx = c1 - 3;
        let s0 = cells.atlas.slot(cells.queue, mod_ch as u32);
        let s1 = cells.atlas.slot(cells.queue, digit as u32);
        cells.instances[base + bx] = Instance { glyph: s0 as u32, fg: badge_fg, bg: BAR_BG };
        cells.instances[base + bx + 1] = Instance { glyph: s1 as u32, fg: badge_fg, bg: BAR_BG };
        4
    } else {
        1
    };

    let avail = span.saturating_sub(left_reserve + badge_reserve);
    if avail == 0 {
        return;
    }
    let (shown, cut) = fit(tab_label(title), avail);
    let used = cells_of(shown) + usize::from(cut);
    let mut x = c0 + left_reserve + avail.saturating_sub(used) / 2;
    for (cluster, width) in clusters(shown).chain(clusters(if cut { "…" } else { "" })) {
        cells.put(base + x, cluster, width, fg, BAR_BG);
        x += width;
    }
}

/// Tab bar label for a window title: drops a leading `user@host:` (or `user:`)
/// prompt prefix so narrow tabs show only the path. The window title keeps the
/// full string.
fn tab_label(title: &str) -> &str {
    if let Some((prefix, rest)) = title.split_once(':')
        && !prefix.is_empty()
            && !prefix.chars().any(char::is_whitespace)
            && (rest.starts_with('~') || (rest.starts_with('/') && !rest.starts_with("//")))
        {
            return rest;
        }
    title
}

#[cfg(test)]
mod tests {
    use super::{draw_order, shifted_span, slot_at, span, strip_columns, tab_label, TabBarView};

    #[test]
    fn test_tab_label_strips_user_host_prefix() {
        assert_eq!(tab_label("linh@mac:~/Desktop/personal/fastdb"), "~/Desktop/personal/fastdb");
        assert_eq!(tab_label("linh:~/src"), "~/src");
        assert_eq!(tab_label("root@box:/etc [Z]"), "/etc [Z]");
        assert_eq!(tab_label("~/src"), "~/src");
        assert_eq!(tab_label("vim: notes.md"), "vim: notes.md");
        assert_eq!(tab_label("shell"), "shell");
        assert_eq!(tab_label("http://x"), "http://x");
    }

    #[test]
    fn slot_at_matches_span_for_every_column() {
        for total in 0..=200 {
            for n in 1..=40 {
                for col in 0..strip_columns(total) {
                    let i = slot_at(total, n, col);
                    let (c0, c1) = span(total, n, i);
                    assert!(i < n, "total {total} n {n} col {col}");
                    assert!(c0 <= col && col < c1, "total {total} n {n} col {col} -> {i} {c0}..{c1}");
                }
            }
        }
        assert_eq!(slot_at(10, 3, 99), 2, "columns past the strip clamp to the last tab");
    }

    #[test]
    fn shifted_span_moves_and_clips_to_the_strip() {
        assert_eq!(shifted_span(80, 4, 1, 0), Some((20, 40)));
        assert_eq!(shifted_span(80, 4, 1, 15), Some((35, 55)));
        assert_eq!(shifted_span(80, 4, 1, -20), Some((0, 20)));
        assert_eq!(shifted_span(80, 4, 1, -21), Some((0, 19)), "clipped at the left edge");
        assert_eq!(shifted_span(80, 4, 3, 1), Some((61, 78)), "clipped at the New Tab button");
        assert_eq!(shifted_span(80, 4, 2, 18), Some((58, 78)), "up to the New Tab button");
        assert_eq!(shifted_span(80, 4, 2, 19), Some((59, 78)), "not over the New Tab button");
        assert_eq!(shifted_span(80, 4, 2, 37), Some((77, 78)));
        assert_eq!(shifted_span(80, 4, 2, 38), None, "nothing left inside the strip");
        assert_eq!(shifted_span(80, 4, 1, -39), Some((0, 1)));
        assert_eq!(shifted_span(80, 4, 1, -40), None, "nothing left inside the strip");
        assert_eq!(shifted_span(80, 4, 1, i32::MAX), None);
        assert_eq!(shifted_span(80, 4, 1, i32::MIN), None);
    }

    #[test]
    fn dragged_tab_is_drawn_last() {
        assert_eq!(draw_order(4, None).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(draw_order(4, Some(1)).collect::<Vec<_>>(), [0, 2, 3, 1]);
        assert_eq!(draw_order(4, Some(9)).collect::<Vec<_>>(), [0, 1, 2, 3], "stale index is ignored");
    }

    #[test]
    fn view_ignores_shifts_when_too_many_tabs() {
        let few: Vec<String> = vec![String::new(); 3];
        let many: Vec<String> = vec![String::new(); 17];
        let shifts = [4, -2, 7];
        let view = TabBarView { shifts: &shifts, ..TabBarView::new(&few, 0) };
        assert_eq!([view.shift(0), view.shift(1), view.shift(2), view.shift(3)], [4, -2, 7, 0]);
        let view = TabBarView { shifts: &shifts, ..TabBarView::new(&many, 0) };
        assert_eq!(view.shift(0), 0);
    }
}

/// Columns taken by the window buttons at the right end of the title bar: three, two columns each.
pub const CONTROL_COLS: usize = 6;

/// Columns the New Tab button takes at the right end of the strip.
pub const NEW_TAB_COLS: usize = 2;

/// Column where the New Tab button starts, and where the last tab ends. The button's
/// columns are reserved even in narrow windows.
pub fn strip_columns(cols: usize) -> usize {
    cols.saturating_sub(NEW_TAB_COLS).max(1)
}

/// A window button in the title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowControl {
    Minimize,
    Maximize,
    Close,
}

/// Window button under column `col` of a `cols`-wide title bar.
pub fn control_at(cols: usize, col: usize) -> Option<WindowControl> {
    let first = cols.checked_sub(CONTROL_COLS)?;
    if col < first || col >= cols {
        return None;
    }
    Some(match (col - first) / 2 {
        0 => WindowControl::Minimize,
        1 => WindowControl::Maximize,
        _ => WindowControl::Close,
    })
}

/// First column of slot `index` when `count` tabs share `cols` columns equally. The edge is
/// rounded to the nearest column, half up, exactly as `split::SplitNode::compute_rects` rounds
/// its divider, so with two tabs the boundary sits where a 50/50 split divider does.
/// `shader.wgsl` and `shader.metal` repeat this formula.
fn slot_edge(cols: usize, count: usize, index: usize) -> usize {
    (2 * index * cols + count) / (2 * count)
}

/// Narrowest tab that shows its close button.
const MIN_CLOSE_COLS: usize = 6;

/// Narrowest slot whose tab still shows its close button after giving up the New Tab
/// button's columns.
const MIN_SHORTENED_SLOT: usize = MIN_CLOSE_COLS + NEW_TAB_COLS;

/// Columns `count` tabs divide among themselves: the whole window, which keeps the tab
/// boundaries where the panes' dividers are, or the strip alone once the last tab would
/// become too narrow by giving up the New Tab button's columns by itself.
/// `shader.wgsl` and `shader.metal` repeat this rule.
fn shared_columns(cols: usize, count: usize) -> usize {
    // Not `strip_columns`: its one-column minimum would push the last tab off a window
    // without any columns.
    if cols < MIN_SHORTENED_SLOT * count { cols.saturating_sub(NEW_TAB_COLS) } else { cols }
}

/// Columns `c0..c1` of tab `index` when `count` tabs share `shared_columns` equally. The
/// last tab ends where the New Tab button starts.
pub fn span(cols: usize, count: usize, index: usize) -> (usize, usize) {
    let count = count.max(1);
    let shared = shared_columns(cols, count);
    let c0 = slot_edge(shared, count, index);
    let strip = strip_columns(cols);
    let c1 = if index + 1 >= count { strip } else { slot_edge(shared, count, index + 1).min(strip) };
    (c0, c1.max(c0))
}

/// Index of the tab whose slot holds column `col` (the last tab for columns past the strip).
pub fn slot_at(cols: usize, count: usize, col: usize) -> usize {
    let count = count.max(1);
    let shared = shared_columns(cols, count);
    let mut i = (col * count / shared.max(1)).min(count - 1);
    // The rounded edges sit up to half a column from the exact ones: the estimate may be a slot off.
    while i + 1 < count && col >= slot_edge(shared, count, i + 1) {
        i += 1;
    }
    while i > 0 && col < slot_edge(shared, count, i) {
        i -= 1;
    }
    i
}

/// Columns of tab `index` moved by `shift` columns, clipped to the strip, or `None` when
/// nothing of it is left. A tab sliding out of the last slot is wider than that slot, so it
/// reaches under the New Tab button. The shaders clip the same way.
pub fn shifted_span(cols: usize, count: usize, index: usize, shift: i32) -> Option<(usize, usize)> {
    let (c0, c1) = span(cols, count, index);
    let strip = strip_columns(cols) as i64;
    let clip = |c: usize| (c as i64 + i64::from(shift)).clamp(0, strip) as usize;
    let (c0, c1) = (clip(c0), clip(c1));
    (c0 < c1).then_some((c0, c1))
}

fn shows_close(width: usize) -> bool { width >= MIN_CLOSE_COLS }

#[cfg(test)]
#[test]
fn title_bar_window_buttons_sit_at_the_right_end() {
    assert_eq!(control_at(80, 73), None);
    assert_eq!(control_at(80, 74), Some(WindowControl::Minimize));
    assert_eq!(control_at(80, 75), Some(WindowControl::Minimize));
    assert_eq!(control_at(80, 76), Some(WindowControl::Maximize));
    assert_eq!(control_at(80, 78), Some(WindowControl::Close));
    assert_eq!(control_at(80, 79), Some(WindowControl::Close));
    assert_eq!(control_at(80, 80), None);
    assert_eq!(control_at(4, 3), None, "too narrow for buttons");
}

#[cfg(test)]
#[test]
fn title_bar_sits_above_the_strip_once_there_are_two_tabs() {
    let one = vec![String::new()];
    let two = vec![String::new(); 2];
    let bands = |titlebar, titles: &[String]| TabBarView { titlebar, ..TabBarView::new(titles, 0) }.bands();
    assert_eq!(bands(false, &one), 1, "no title bar: the strip alone, as before");
    assert_eq!(bands(true, &one), 1, "a lone tab is only the title bar");
    assert_eq!(bands(true, &two), 2);
    assert!(!TabBarView { titlebar: true, ..TabBarView::new(&one, 0) }.has_strip());
    assert!(TabBarView::new(&one, 0).has_strip());
}

#[cfg(test)]
#[test]
fn shared_geometry_preserves_thresholds_and_uneven_spans() {
    assert_eq!(strip_columns(0), 1);
    assert_eq!(strip_columns(82), 80);
    assert_eq!(span(13, 3, 0), (0, 4));
    assert_eq!(span(13, 3, 1), (4, 7));
    assert_eq!(span(13, 3, 2), (7, 11));
    assert_eq!(span(10, 0, 0), (0, 8));
    for width in [0, 4, 5, 6, 9, 10] { assert_eq!(shows_close(width), width >= 6); }
}

#[cfg(test)]
mod layout_tests {
    use super::{shows_close, slot_at, span, strip_columns, NEW_TAB_COLS};

    #[test]
    fn slots_divide_the_whole_width_evenly_and_the_last_tab_gives_up_the_button() {
        assert_eq!([span(80, 2, 0), span(80, 2, 1)], [(0, 40), (40, 78)]);
        assert_eq!([span(81, 2, 0), span(81, 2, 1)], [(0, 41), (41, 79)], "odd width rounds half up");
        assert_eq!([span(80, 4, 0), span(80, 4, 1), span(80, 4, 2), span(80, 4, 3)], [(0, 20), (20, 40), (40, 60), (60, 78)]);
        for cols in [40usize, 80, 81, 120, 121] {
            for n in 1..=12 {
                let ends: Vec<_> = (0..n).map(|i| span(cols, n, i)).collect();
                assert_eq!(ends[0].0, 0);
                assert_eq!(ends[n - 1].1, cols - NEW_TAB_COLS, "cols {cols} n {n}: last tab stops at the button");
                for w in ends[..n - 1].windows(2) {
                    assert_eq!(w[0].1, w[1].0, "cols {cols} n {n}: no gap between tabs");
                }
                // Every boundary is the nearest column to the exact one: the equal division,
                // of the strip alone once the tabs are too narrow to spare the button's columns.
                let shared = if cols < 8 * n { cols - NEW_TAB_COLS } else { cols };
                for (i, (edge, _)) in ends.iter().enumerate().skip(1) {
                    let exact = (i * shared) as f64 / n as f64;
                    assert!((*edge as f64 - exact).abs() <= 0.5, "cols {cols} n {n} edge {i}");
                }
            }
        }
    }

    #[test]
    fn narrow_tabs_share_the_strip_evenly() {
        for cols in 3..=200usize {
            for n in (1..=40).filter(|n| cols < 8 * n) {
                let widths = (0..n).map(|i| span(cols, n, i)).map(|(c0, c1)| c1 - c0);
                let (min, max) = (widths.clone().min().unwrap(), widths.max().unwrap());
                assert!(max - min <= 1, "cols {cols} n {n}: widths {min}..={max}");
            }
        }
        // 80 columns, 16 tabs: the last one used to be 3 columns wide, the others 5.
        assert_eq!([span(80, 16, 0), span(80, 16, 15)], [(0, 5), (73, 78)]);
        assert_eq!([0, 1, 2, 3].map(|i| span(10, 4, i)), [(0, 2), (2, 4), (4, 6), (6, 8)]);
        for i in 0..4 {
            assert!((0..8).any(|col| slot_at(10, 4, col) == i), "tab {i} is out of reach");
        }
    }

    #[test]
    fn the_last_tab_keeps_its_close_button_while_boundaries_match_the_dividers() {
        for n in 1..=40usize {
            for cols in 8 * n..=8 * n + 40 {
                let (c0, c1) = span(cols, n, n - 1);
                assert!(shows_close(c1 - c0), "cols {cols} n {n}: last tab is {} wide", c1 - c0);
                assert_eq!(c0, ((n - 1) as f64 * cols as f64 / n as f64).round() as usize, "cols {cols} n {n}");
            }
        }
    }

    #[test]
    fn one_tab_spans_everything_but_the_button() {
        assert_eq!(span(80, 1, 0), (0, 78));
        assert_eq!(slot_at(80, 1, 0), 0);
        assert_eq!(slot_at(80, 1, 77), 0);
    }

    #[test]
    fn narrow_windows_never_underflow_or_overlap_the_button() {
        for cols in 0..=12usize {
            for n in 1..=16 {
                let mut prev_end = 0;
                for i in 0..n {
                    let (c0, c1) = span(cols, n, i);
                    assert!(c0 <= c1, "cols {cols} n {n} tab {i}: {c0}..{c1}");
                    assert!(c0 >= prev_end, "cols {cols} n {n} tab {i} overlaps the previous one");
                    assert!(c1 <= strip_columns(cols).max(c0), "cols {cols} n {n} tab {i} runs into the button");
                    prev_end = c1;
                }
                for col in 0..cols {
                    assert!(slot_at(cols, n, col) < n);
                }
            }
        }
        assert_eq!(span(2, 1, 0), (0, 1));
        assert_eq!(span(0, 3, 2), (0, 1), "no columns at all: the last tab keeps the one-column minimum");
    }

    #[test]
    fn slot_at_agrees_with_span_at_the_last_tabs_edge_and_the_button() {
        // 80 columns, 3 tabs: 0..27, 27..53, 53..78, button 78..80.
        assert_eq!(slot_at(80, 3, 26), 0);
        assert_eq!(slot_at(80, 3, 27), 1);
        assert_eq!(slot_at(80, 3, 52), 1);
        assert_eq!(slot_at(80, 3, 53), 2);
        assert_eq!(slot_at(80, 3, 77), 2);
        assert_eq!(slot_at(80, 3, 79), 2, "button columns clamp to the last tab (hit tests test for the button first)");
        let (c0, c1) = span(80, 3, 2);
        assert!(shows_close(c1 - c0), "the shortened last tab still has room for its close button");
    }
}

/// The shaders repeat the strip geometry; these tests draw it and compare with the Rust side.
#[cfg(test)]
mod drawn_tests {
    use super::super::super::{Instance, Uniforms, Viewport};
    use super::{draw_order, shifted_span, strip_columns};
    use crate::render::backend::{self, CommandEncoder, HostBuffer, Texture, TextureFormat};

    /// Wide enough that a one-column pill keeps its straight sides.
    const CELL_W: usize = 32;
    const CELL_H: usize = 16;
    /// The strip's background, `bar_bg` in the shaders.
    const BAR_BG: [u8; 3] = [28, 29, 32];

    /// Pixel ranges of the pills along the middle of the strip; `None` without a GPU.
    fn drawn_pills(cols: usize, count: usize, shifts: &[i32], dragged: Option<usize>) -> Option<Vec<(usize, usize)>> {
        let _gpu = backend::TEST_GPU.lock();
        let (device, queue) = backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return None;
        }
        let (width, height) = (cols * CELL_W, 2 * CELL_H);
        let format = TextureFormat::Rgba8Unorm;
        let pipelines = backend::shared_pipelines(&device, format);
        let target = Texture::new(&device, width as u32, height as u32, format, true);
        let atlas = backend::blank_texture(&device, &queue, 16, TextureFormat::R8Unorm);
        let color_atlas = backend::blank_texture(&device, &queue, 16, TextureFormat::Rgba8Unorm);
        let mut uniforms = Uniforms {
            screen: [width as f32, height as f32],
            cell: [CELL_W as f32, CELL_H as f32],
            atlas_size: [16.0, 16.0],
            cols: cols as u32,
            slots_per_row: 1,
            bg_opacity: 1.0,
            tab_info: count as u32,
            tab_drag: dragged.map_or(0, |d| d as u32 + 1),
            ..Default::default()
        };
        for (i, &shift) in shifts.iter().enumerate() {
            uniforms.tab_shifts[i / 4][i % 4] = shift;
        }
        let instances = HostBuffer::from_slice(&device, &vec![Instance::default(); cols]);
        let viewports = HostBuffer::from_slice(&device, &[Viewport::default()]);
        let mut encoder = CommandEncoder::new(&queue);
        encoder.begin_render_pass(target.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0])).draw_cells(
            &pipelines.cells,
            &instances,
            &uniforms,
            &viewports,
            &atlas,
            &color_atlas,
            device.nearest_sampler(),
            cols as u32,
        );
        encoder.submit_and_wait();
        let mut pixels = vec![0u8; width * 4 * height];
        target.read_pixels(&mut pixels, width as u32 * 4);
        let middle = &pixels[(CELL_H * 3 / 4) * width * 4..];
        let is_pill = |x: usize| middle[x * 4..x * 4 + 3].iter().zip(BAR_BG).any(|(p, b)| p.abs_diff(b) > 1);
        let mut pills: Vec<(usize, usize)> = Vec::new();
        for x in (0..strip_columns(cols) * CELL_W).filter(|&x| is_pill(x)) {
            match pills.last_mut() {
                Some(pill) if pill.1 == x => pill.1 = x + 1,
                _ => pills.push((x, x + 1)),
            }
        }
        Some(pills)
    }

    /// Draws the strip and checks each visible stretch of a tab against `shifted_span`: the pill
    /// covers exactly those columns, inset from the tab's own (clipped) edges.
    fn check(cols: usize, count: usize, shifts: &[i32], dragged: Option<usize>) {
        let Some(pills) = drawn_pills(cols, count, shifts, dragged) else { return };
        let span_of = |i: usize| shifted_span(cols, count, i, shifts.get(i).copied().unwrap_or(0));
        let mut owners = vec![None; strip_columns(cols)];
        for i in draw_order(count, dragged) {
            if let Some((c0, c1)) = span_of(i) {
                owners[c0..c1].fill(Some(i));
            }
        }
        let mut want: Vec<(usize, usize, usize)> = Vec::new();
        for (col, owner) in owners.iter().enumerate().filter_map(|(c, o)| Some((c, (*o)?))) {
            match want.last_mut() {
                Some(last) if last.0 == owner && last.2 == col => last.2 = col + 1,
                _ => want.push((owner, col, col + 1)),
            }
        }
        let context = format!("cols {cols} count {count} shifts {shifts:?} dragged {dragged:?}");
        let got: Vec<_> = pills.iter().map(|&(x0, x1)| (x0 / CELL_W, x1.div_ceil(CELL_W))).collect();
        assert_eq!(got, want.iter().map(|&(_, c0, c1)| (c0, c1)).collect::<Vec<_>>(), "{context}");
        for (&(x0, x1), &(tab, c0, c1)) in pills.iter().zip(&want) {
            let (t0, t1) = span_of(tab).unwrap();
            let (left, right) = (x0 - c0 * CELL_W, c1 * CELL_W - x1);
            assert!(c0 != t0 || (2..=4).contains(&left), "{context}: tab {tab} starts {left} px in");
            assert!(c1 != t1 || (2..=4).contains(&right), "{context}: tab {tab} ends {right} px in");
        }
    }

    #[test]
    fn shifted_tabs_are_drawn_clipped_to_the_strip() {
        check(80, 4, &[], None);
        // Tab 8 slides out of the last slot while tab 9 is held.
        check(80, 10, &[0, 0, 0, 0, 0, 0, 0, 0, 7, -3], Some(9));
        check(80, 10, &[0, 0, 0, 0, 0, 0, 0, 0, 8, 0], None);
        check(80, 4, &[-5, 0, 0, 9], None);
        check(80, 4, &[0, -40, 38, 0], None);
        check(80, 4, &[0, -39, 0, 0], Some(1));
    }

    #[test]
    fn narrow_tabs_are_drawn_where_they_can_be_clicked() {
        for (cols, count) in [(80, 2), (80, 10), (80, 11), (80, 16), (10, 4), (13, 3), (5, 3), (3, 1), (2, 1), (1, 1)] {
            check(cols, count, &[], None);
        }
        check(80, 16, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0], None);
        // Above 16 tabs the shaders estimate the owner instead of searching for it.
        for (cols, count) in [(136, 17), (135, 17), (80, 17), (80, 24), (40, 20), (30, 28)] {
            check(cols, count, &[], None);
        }
    }
}

//! Overlay widgets drawn as cell instances on top of the panes. Each builder
//! borrows only the atlas, the queue and the instance slice (`Cells`), never
//! the whole `Renderer`.

use super::{Instance, Renderer};
use crate::render::atlas::Atlas;
use crate::terminal::grid::char_width;

pub(super) mod config_notice;
pub(super) mod history_popup;
pub(super) mod inspector;
pub(super) mod link_preview;
pub(super) mod preedit;
pub(super) mod resize_label;
pub(super) mod scrollbar;
pub(super) mod search_box;
pub(super) mod tab_bar;

/// Query text in the find box and history bar, and their IME preedit.
pub(in crate::render::renderer) const BAR_QUERY_FG: u32 = 0xF2F2_F780;

/// The window's cell instances and the glyph atlas they index.
pub(in crate::render::renderer) struct Cells<'a> {
    pub(in crate::render::renderer) atlas: &'a mut Atlas,
    pub(in crate::render::renderer) queue: &'a crate::render::backend::Queue,
    pub(in crate::render::renderer) instances: &'a mut [Instance],
    /// Window width in cells: the row stride of `instances`.
    pub(in crate::render::renderer) cols: usize,
}

/// Window rows whose instances changed this frame; `lo..=hi` is uploaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render::renderer) struct DirtyRows {
    pub(in crate::render::renderer) lo: usize,
    pub(in crate::render::renderer) hi: usize,
}

impl DirtyRows {
    /// Nothing dirty (`lo > hi`).
    pub(in crate::render::renderer) const NONE: Self = Self { lo: usize::MAX, hi: 0 };

    /// Widen the range to include rows `first..=last`.
    #[inline]
    pub(in crate::render::renderer) fn mark(&mut self, first: usize, last: usize) {
        self.lo = self.lo.min(first);
        self.hi = self.hi.max(last);
    }
}

/// Whether a bar draws its query placeholder: only for an empty query with no
/// IME composition, which is drawn at the query caret over the placeholder.
pub(in crate::render::renderer) fn shows_placeholder(query_empty: bool, composing: bool) -> bool {
    query_empty && !composing
}

/// How a query fits `room` cells: `(start byte of the shown tail, ellipsis
/// shown, caret offset from box column 4)`. Keeps the tail visible and
/// reserves a cell for the leading ellipsis when it does not fit.
pub(in crate::render::renderer) fn query_layout(query: &str, room: usize) -> (usize, bool, usize) {
    if query.is_empty() {
        return (0, false, 0);
    }
    // Stops once past the room: a frame must not cost the length of a paste.
    let mut total = 0;
    let overflows = query.chars().any(|c| {
        #[cfg(test)]
        crate::test_cost::charge(1);
        total += char_width(c).max(1);
        total > room
    });
    let budget = if overflows { room.saturating_sub(1) } else { room };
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

/// Query cells a bar keeps while an IME preedit is composed after it, so the
/// last typed word stays in view.
const MIN_QUERY_CELLS: usize = 4;

/// Cells for a bar's query when `preedit_cells` follow its caret: the preedit
/// takes what it needs, the query keeps `MIN_QUERY_CELLS` (or all of `room`).
pub(in crate::render::renderer) fn query_room(room: usize, preedit_cells: usize) -> usize {
    room.saturating_sub(preedit_cells).max(room.min(MIN_QUERY_CELLS))
}

impl Renderer {
    /// Disjoint borrows of the fields every overlay writes through.
    pub(in crate::render::renderer) fn cells(&mut self, cols: usize) -> Cells<'_> {
        Cells {
            atlas: &mut self.atlas,
            queue: &self.queue,
            instances: self.instances.as_mut_slice(),
            cols,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{query_layout, shows_placeholder, DirtyRows};

    #[test]
    fn the_placeholder_shows_only_for_an_empty_query_without_composition() {
        assert!(shows_placeholder(true, false));
        assert!(!shows_placeholder(true, true), "the preedit takes its place");
        assert!(!shows_placeholder(false, false));
        assert!(!shows_placeholder(false, true));
    }

    #[test]
    fn dirty_rows_mark_widens_range() {
        let mut d = DirtyRows::NONE;
        assert!(d.lo > d.hi, "starts empty");
        d.mark(5, 7);
        d.mark(2, 3);
        assert_eq!(d, DirtyRows { lo: 2, hi: 7 });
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

    /// Every frame lays the query out, and a paste can make it megabytes long.
    #[test]
    fn query_layout_walks_only_the_tail_of_a_long_query() {
        let long = "a".repeat(1 << 20);
        let (layout, cost) = crate::test_cost::measure(|| query_layout(&long, 30));
        assert_eq!(layout, ((1 << 20) - 29, true, 30));
        // The lower bound fails a walk that is not counted.
        assert!((30..=64).contains(&cost), "{cost} chars counted for 30 cells");
    }

    #[test]
    fn query_room_yields_to_the_preedit_but_keeps_a_tail() {
        use super::query_room;
        assert_eq!(query_room(30, 0), 30);
        assert_eq!(query_room(30, 6), 24);
        assert_eq!(query_room(30, 40), 4, "keeps MIN_QUERY_CELLS of the query");
        assert_eq!(query_room(3, 2), 3, "never more than the room");
    }
}

#[cfg(test)]

#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn warm_overlay_builders_do_not_allocate() {
    use crate::render::atlas::{Atlas,load_font};
    use crate::terminal::{search::SearchBar,history::{SortMode,MatchResult}};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas=Atlas::new(&device,&queue,load_font(&[]),16.0);
    let mut instances=vec![Instance::default();160*40];
    let mut dirty=DirtyRows::NONE;
    let mut cells=Cells{atlas:&mut atlas,queue:&queue,instances:&mut instances,cols:160};
    let titles=vec!["shell".into(),"a very long title that must be truncated inside the allocated tab span ".repeat(3)];
    let shifts=[0,3];
    let view=tab_bar::TabBarView{shifts:&shifts,dragged:Some(1),..tab_bar::TabBarView::new(&titles,0)};
    for _ in 0..3 {tab_bar::build(&mut cells,view);}
    assert_eq!(crate::test_alloc::allocations(||tab_bar::build(&mut cells,view)), 0);
    let mut search=SearchBar::new();search.query="needle".into();search.total=123;search.current=Some(0);
    for _ in 0..3 {search_box::build(&mut cells,2,40,&search,0,&mut dirty);}
    assert_eq!(crate::test_alloc::allocations(||{ search_box::build(&mut cells,2,40,&search,0,&mut dirty); }), 0);
    let items:std::collections::VecDeque<String>=(0..9).map(|_|format!("echo {}", "x".repeat(200))).collect();
    let filtered:Vec<MatchResult>=(0..9).map(|i|MatchResult{item_index:i,score:0,match_indices:vec![0,1,2,3]}).collect();
    let mut history=crate::render::HistoryView{is_open:true,query:"echo",selected:0,scroll_offset:0,sort_mode:SortMode::Relevance,items:&items,filtered:&filtered,notice:Some("Not found in the files Litty reads; your shell may save it")};
    let geometry=history_popup::geometry(160,40).unwrap();
    for _ in 0..3 {history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty);}
    assert_eq!(crate::test_alloc::allocations(||{ history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty); }), 0);
    let wide = "é日本😀".repeat(40);
    for query in ["", wide.as_str(), "("] {
        search.query = query.into();
        search.invalid = query == "(";
        search.total = crate::terminal::search::MAX_MATCHES;
        search.current = Some(search.total - 1);
        history.query = query;
        for _ in 0..3 {
            search_box::build(&mut cells,2,40,&search,0,&mut dirty);
            history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty);
        }
        assert_eq!(crate::test_alloc::allocations(||{ search_box::build(&mut cells,2,40,&search,0,&mut dirty); }), 0);
        assert_eq!(crate::test_alloc::allocations(||{ history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty); }), 0);
    }
    // Placeholders: hidden while an IME preedit is composed over them, shown otherwise.
    // Blank means the same glyph as the bar's blank cell right after its left border.
    fn blank(instances: &[Instance], x0: usize, y0: usize, from: usize, len: usize) -> bool {
        let row = (y0 + 1) * 160 + x0;
        (from..from + len).all(|c| instances[row + c].glyph == instances[row + 1].glyph)
    }
    search.query.clear();
    search.invalid = false;
    history.query = "";
    let (sx, sy, _) = search_box::geometry(160, 2, 40).unwrap();
    let (hx, hy, ..) = geometry;
    for preedit_cells in [0, 2] {
        let composing = preedit_cells > 0;
        search_box::build(&mut cells,2,40,&search,preedit_cells,&mut dirty);
        assert_eq!(blank(cells.instances, sx, sy, 5, 14), composing, "find placeholder, composing {composing}");
        history_popup::build(&mut cells,geometry,40,&history,preedit_cells,&mut dirty);
        assert_eq!(blank(cells.instances, hx, hy, 5, 20), composing, "history placeholder, composing {composing}");
        assert_eq!(crate::test_alloc::allocations(||{ search_box::build(&mut cells,2,40,&search,preedit_cells,&mut dirty); }), 0);
        assert_eq!(crate::test_alloc::allocations(||{ history_popup::build(&mut cells,geometry,40,&history,preedit_cells,&mut dirty); }), 0);
    }
    // A distinct last char: the repeating `wide` would also match a head cut.
    let tail_query = format!("{wide}x");
    history.query = tail_query.as_str();
    let (col, _) = history_popup::query_caret(geometry, history.query, 0).unwrap();
    history_popup::build(&mut cells,geometry,40,&history,0,&mut dirty);
    let (x, _) = cells.atlas.glyph_slots(cells.queue, 'x' as u32, 1, crate::render::atlas::GlyphStyle::default());
    assert_eq!(cells.instances[(hy + 1) * 160 + col - 1].glyph, x as u32, "history bar shows the query tail");
    // A preedit takes room from the query: the bars draw less of it.
    search.query = "a".repeat(80);
    let ((col0, _), _) = search_box::build(&mut cells,2,40,&search,0,&mut dirty).unwrap();
    let ((col6, _), _) = search_box::build(&mut cells,2,40,&search,6,&mut dirty).unwrap();
    assert!(col6 < col0, "find box caret moves left for the preedit");
    assert_eq!(col6, col0 - 6, "find box query yields the preedit's cells");
    let (col, _) = history_popup::query_caret(geometry, history.query, 6).unwrap();
    history_popup::build(&mut cells,geometry,40,&history,6,&mut dirty);
    let hrow = (hy + 1) * 160;
    assert_eq!(cells.instances[hrow + col - 1].glyph, x as u32, "history bar keeps the tail while composing");
    assert_eq!(cells.instances[hrow + col + 1].glyph, cells.instances[hrow + hx + 1].glyph, "history query stops before the preedit");
    let inspector_lines: Vec<String> = vec!["Terminal Inspector".into(), "Grid      80x24".into(), "Cursor    row 0 col 0".into()];
    for _ in 0..3 { inspector::build(&mut cells, 2, 40, &inspector_lines, &mut dirty); }
    assert_eq!(crate::test_alloc::allocations(|| inspector::build(&mut cells, 2, 40, &inspector_lines, &mut dirty)), 0);
    let link = crate::terminal::grid::Hyperlink { url: "https://example.com/".to_string() + &"a/very/long/path/".repeat(12), spans: Vec::new(), is_path: false };
    for _ in 0..3 { link_preview::build(&mut cells, 40, &link, &mut dirty); }
    assert_eq!(crate::test_alloc::allocations(|| { link_preview::build(&mut cells, 40, &link, &mut dirty); }), 0);
    // Preedit: drawn with the given colours, never at or past `limit` (`日` would straddle it).
    const SENTINEL: Instance = Instance { glyph: 7, fg: 0x1111_1180, bg: 0x2222_2280 };
    let row = 30 * 160;
    cells.instances[row..row + 160].fill(SENTINEL);
    let (fg, bg) = (preedit::BAR_PREEDIT_FG, preedit::BAR_PREEDIT_BG);
    assert_eq!(preedit::build(&mut cells, "abc日d", (10, 30), 14, fg, bg, &mut dirty), (13, 30));
    for (col, cell) in cells.instances[row..row + 160].iter().enumerate() {
        let drawn = (10..13).contains(&col);
        let expected = if drawn { (fg, bg) } else { (SENTINEL.fg, SENTINEL.bg) };
        assert_eq!((cell.fg, cell.bg), expected, "col {col}");
        assert_eq!(cell.glyph == SENTINEL.glyph, !drawn, "col {col}");
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn resize_label_draws_the_size_centred_in_its_pane() {
    use crate::render::atlas::{load_font, Atlas, GlyphStyle};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    const SENTINEL: Instance = Instance { glyph: 7, fg: 0x1111_1180, bg: 0x2222_2280 };
    let mut instances = vec![SENTINEL; 160 * 40];
    let mut dirty = DirtyRows::NONE;
    let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 160 };
    let rect = crate::render::PaneRect { id: 1, col: 10, row: 0, cols: 80, rows: 24, has_border_right: false, has_border_bottom: false };
    let label = resize_label::text(&rect);
    let text_cols = label.as_str().chars().map(|c| char_width(c).max(1)).sum();
    let (x0, y0, w) = resize_label::geometry(&rect, 1, text_cols).expect("an 80x24 pane holds the label");

    for _ in 0..3 {
        resize_label::build(&mut cells, 1, 40, &rect, &mut dirty);
    }
    assert_eq!(crate::test_alloc::allocations(|| { resize_label::build(&mut cells, 1, 40, &rect, &mut dirty); }), 0);

    let glyph = |cells: &mut Cells, ch: char| u32::from(cells.atlas.glyph_slots(cells.queue, ch as u32, 1, GlyphStyle::default()).0);
    let at = |cells: &Cells, x: usize, y: usize| { let i = cells.instances[y * 160 + x]; (i.glyph, i.fg, i.bg) };
    let pad = (glyph(&mut cells, ' '), 0xF2F2_F780, 0x1819_2490);
    assert_eq!(at(&cells, x0, y0), pad, "left padding");
    assert_eq!(at(&cells, x0 + 1, y0), (glyph(&mut cells, '8'), 0xF2F2_F780, 0x1819_2490));
    assert_eq!(at(&cells, x0 + 2, y0).0, glyph(&mut cells, '0'));
    assert_eq!(at(&cells, x0 + w - 1, y0), pad, "right padding");
    let untouched = (SENTINEL.glyph, SENTINEL.fg, SENTINEL.bg);
    assert_eq!(at(&cells, x0 - 1, y0), untouched, "left of the label");
    assert_eq!(at(&cells, x0 + w, y0), untouched, "right of the label");
    assert_eq!(at(&cells, x0, y0 - 1), untouched, "above the label");
    assert_eq!(at(&cells, x0, y0 + 1), untouched, "below the label");
    assert_eq!(dirty, DirtyRows { lo: y0, hi: y0 });
}

#[cfg(test)]
#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn config_notice_draws_its_lines_in_a_frame() {
    use crate::render::atlas::{load_font, Atlas, GlyphStyle};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    const SENTINEL: Instance = Instance { glyph: 7, fg: 0x1111_1180, bg: 0x2222_2280 };
    let mut instances = vec![SENTINEL; 160 * 40];
    let mut dirty = DirtyRows::NONE;
    let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 160 };
    let lines: Vec<String> = ["1 config problem", &"é日".repeat(100), "Press any key to close"].map(String::from).into();
    let (x0, y0, w, h) = config_notice::geometry(&lines, 160, 1, 40).expect("the box fits");
    for _ in 0..3 {
        config_notice::build(&mut cells, 1, 40, &lines, &mut dirty);
    }
    assert_eq!(crate::test_alloc::allocations(|| config_notice::build(&mut cells, 1, 40, &lines, &mut dirty)), 0);
    let glyph = |cells: &mut Cells, ch: char| u32::from(cells.atlas.glyph_slots(cells.queue, ch as u32, 1, GlyphStyle::default()).0);
    // 156 cells of room: 51 pairs of `é日` take 153, `é` one more, and `日`
    // would need the cell kept for the ellipsis.
    let expected = [(0, 0, '╭'), (0, w - 1, '╮'), (h - 1, 0, '╰'), (h - 1, w - 1, '╯'), (1, 2, '1'), (2, w - 4, '…'), (3, 2, 'P')];
    for (row, col, ch) in expected {
        let want = glyph(&mut cells, ch);
        assert_eq!(cells.instances[(y0 + row) * 160 + x0 + col].glyph, want, "{ch} at {row},{col}");
    }
    for (i, cell) in cells.instances.iter().enumerate() {
        let (row, col) = (i / 160, i % 160);
        let inside = (y0..y0 + h).contains(&row) && (x0..x0 + w).contains(&col);
        assert_eq!(cell.bg != SENTINEL.bg, inside, "cell {row},{col}");
    }
    assert_eq!(dirty, DirtyRows { lo: y0, hi: y0 + h - 1 });
}

/// Bounded decimal counters and static labels used by overlay builders.
pub(super) struct Label {
    bytes: [u8; 128],
    len: usize,
}
impl Label {
    pub(super) fn new() -> Self { Self { bytes: [0; 128], len: 0 } }
    pub(super) fn as_str(&self) -> &str { std::str::from_utf8(&self.bytes[..self.len]).expect("formatted UTF-8") }
}
impl std::fmt::Write for Label {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len + s.len();
        let dst = self.bytes.get_mut(self.len..end).ok_or(std::fmt::Error)?;
        dst.copy_from_slice(s.as_bytes()); self.len = end; Ok(())
    }
}

/// Borrow at most `count` Unicode scalar values, without collecting them.
pub(super) fn prefix(text: &str, count: usize) -> &str {
    &text[..text.char_indices().nth(count).map_or(text.len(), |(i,_)| i)]
}

/// Lazy preview wrapping preserves `str::lines` semantics and empty lines.
fn preview_lines(text: &str, width: usize) -> impl Iterator<Item = &str> {
    let mut remaining = text;
    std::iter::from_fn(move || {
        if remaining.is_empty() { return None; }
        let current = remaining;
        for (count, (offset, ch)) in current.char_indices().enumerate() {
            if ch == '\n' || (ch == '\r' && current[offset..].starts_with("\r\n")) {
                let consumed = if ch == '\r' { 2 } else { 1 };
                remaining = &current[offset + consumed..];
                return Some(&current[..offset]);
            }
            if width > 0 && count == width {
                remaining = &current[offset..];
                return Some(&current[..offset]);
            }
        }
        remaining = "";
        Some(current)
    })
}

#[cfg(test)]
#[test]
fn borrowed_preview_and_prefix_preserve_character_boundaries() {
    assert_eq!(prefix("é😀x", 2), "é😀");
    assert_eq!(prefix("é", 0), "");
    assert_eq!(preview_lines("é😀x\n\nabc\r\n", 2).collect::<Vec<_>>(), ["é😀", "x", "", "ab", "c"]);
    assert_eq!(preview_lines("", 2).count(), 0);
    assert_eq!(preview_lines("abc", 0).collect::<Vec<_>>(), ["abc"]);
    assert_eq!(crate::test_alloc::allocations(|| {
        assert_eq!(preview_lines("é😀x\n\nabc", 2).take(3).count(), 3);
    }), 0);
}

#[cfg(test)]
#[test]
fn preview_wrapping_matches_original_for_all_short_line_shapes() {
    for width in 1..8 {
        for first in ["", "a", "é😀", "abc", "a\r", "abcde"] {
            for ending in ["", "\n", "\r\n", "\n\n", "\nxy\r\n"] {
                let text = format!("{first}{ending}");
                let mut expected = Vec::new();
                for raw in text.lines() {
                    let mut line = raw;
                    while line.chars().count() > width {
                        let part = prefix(line, width);
                        expected.push(part);
                        line = &line[part.len()..];
                    }
                    expected.push(line);
                }
                assert_eq!(preview_lines(&text, width).collect::<Vec<_>>(), expected, "width={width} text={text:?}");
            }
        }
    }
}

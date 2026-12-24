//! Overlay widgets drawn as cell instances on top of the panes. Each builder
//! borrows only the atlas, the queue and the instance slice (`Cells`), never
//! the whole `Renderer`.

use super::{Instance, Renderer, COLOR_GLYPH};
use crate::render::atlas::{Atlas, GlyphStyle};
use crate::terminal::grid::{char_width, MAX_CLUSTER_BYTES};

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

impl Cells<'_> {
    /// Draw one of [`clusters`], `width` columns wide, from instance `at`.
    pub(in crate::render::renderer) fn put(&mut self, at: usize, cluster: &str, width: usize, fg: u32, bg: u32) {
        let style = GlyphStyle::default();
        // As the grid does: the precomposed character when there is one.
        let mut chars = cluster.chars();
        let composed = chars.next().and_then(|first| chars.try_fold(first, unicode_normalization::char::compose));
        let (left, right) = match composed {
            Some(c) => self.atlas.glyph_slots(self.queue, c as u32, width, style),
            None => {
                let text = &cluster[..cluster.floor_char_boundary(MAX_CLUSTER_BYTES)];
                self.atlas.cluster_slots(self.queue, text, width, style)
            }
        };
        let fg = if self.atlas.is_color(left) { fg | COLOR_GLYPH } else { fg };
        self.instances[at] = Instance { glyph: left.into(), fg, bg };
        if width == 2 {
            self.instances[at + 1] = Instance { glyph: right.into(), fg, bg };
        }
    }
}

/// Most characters one cluster takes; a longer run of marks goes on in the
/// next cell, so that no cell costs more than this to walk. It takes away
/// nothing a cell shows: marks of two bytes and more fill `MAX_CLUSTER_BYTES`
/// first.
const MAX_CLUSTER_CHARS: usize = MAX_CLUSTER_BYTES / 2;

/// `text` split into what each cell of the app's own text holds, with its
/// width in columns: a character and the zero-width ones after it, up to
/// `MAX_CLUSTER_CHARS`. A control character takes a column of its own and
/// nothing joins it.
pub(in crate::render::renderer) fn clusters(text: &str) -> impl Iterator<Item = (&str, usize)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let mut chars = rest.char_indices();
        let (_, first) = chars.next()?;
        let mut prev = first;
        let end = chars
            .enumerate()
            .find(|&(taken, (_, c))| taken + 1 == MAX_CLUSTER_CHARS || !joins(std::mem::replace(&mut prev, c), c))
            .map_or(rest.len(), |(_, (i, _))| i);
        let (cluster, tail) = rest.split_at(end);
        rest = tail;
        Some((cluster, char_width(first).max(1)))
    })
}

/// Byte offset of the last cluster of `text`. A run of marks over the bound is
/// cut from its end here and from its start by [`clusters`]; both arrive at
/// the same number of cells.
fn last_cluster(text: &str) -> usize {
    let mut chars = text.char_indices().rev().peekable();
    let mut start = text.len();
    for _ in 0..MAX_CLUSTER_CHARS {
        let Some((offset, c)) = chars.next() else { break };
        #[cfg(test)]
        crate::test_cost::charge(1);
        start = offset;
        if !chars.peek().is_some_and(|&(_, prev)| joins(prev, c)) {
            break;
        }
    }
    start
}

/// Whether `c` is drawn in the cell of `prev`, the character before it.
fn joins(prev: char, c: char) -> bool {
    !prev.is_control() && !c.is_control() && char_width(c) == 0
}

/// Columns `text` takes.
pub(in crate::render::renderer) fn cells_of(text: &str) -> usize {
    clusters(text).map(|(_, width)| width).sum()
}

/// The longest start of `text` that fits `room` columns. Reads no further.
pub(super) fn head(text: &str, room: usize) -> &str {
    let (mut used, mut end) = (0, 0);
    for (cluster, width) in clusters(text) {
        used += width;
        if used > room {
            break;
        }
        end += cluster.len();
    }
    &text[..end]
}

/// The start of `text` shown in `room` columns, and whether an ellipsis (whose
/// column is reserved) must follow it.
pub(super) fn fit(text: &str, room: usize) -> (&str, bool) {
    if head(text, room).len() == text.len() {
        (text, false)
    } else {
        (head(text, room.saturating_sub(1)), true)
    }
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
    let overflows = clusters(query).any(|(_cluster, width)| {
        #[cfg(test)]
        crate::test_cost::charge(_cluster.chars().count());
        total += width;
        total > room
    });
    let budget = if overflows { room.saturating_sub(1) } else { room };
    let (mut start, mut shown) = (query.len(), 0);
    while start > 0 {
        let offset = last_cluster(&query[..start]);
        let width = query[offset..].chars().next().map_or(1, |c| char_width(c).max(1));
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

    /// A run of marks is one cluster only up to a point, so that laying it out
    /// does not cost its length.
    #[test]
    fn query_layout_walks_no_more_of_a_run_of_marks_than_its_cells_hold() {
        let marks = "\u{301}".repeat(1 << 20);
        for query in [format!("a{marks}"), marks.clone(), format!("{marks}a")] {
            let ((start, ellipsis, caret), cost) = crate::test_cost::measure(|| query_layout(&query, 30));
            assert!(cost <= 2 * 31 * 32, "{cost} chars walked for 30 cells");
            assert!(ellipsis);
            assert_eq!(super::cells_of(&query[start..]) + 1, caret);
        }
    }

    /// The caret is placed by the count that drawing the tail arrives at.
    #[test]
    fn query_layout_and_drawing_count_long_runs_of_marks_alike() {
        for base in ["a", "日", ""] {
            for marks in [1, 30, 31, 32, 33, 63, 64, 65, 100] {
                let query = format!("xy{}", format!("{base}{}", "\u{301}".repeat(marks)).repeat(3));
                for room in 0..14 {
                    let (start, ellipsis, caret) = query_layout(&query, room);
                    assert_eq!(super::cells_of(&query[start..]) + usize::from(ellipsis), caret, "{base:?} + {marks} marks in {room}");
                    assert_eq!(start == 0, super::cells_of(&query) <= room, "{base:?} + {marks} marks in {room}");
                }
            }
        }
    }

    #[test]
    fn clusters_keep_marks_with_their_character() {
        use super::{cells_of, clusters, fit};
        let split = |text| clusters(text).collect::<Vec<_>>();
        assert_eq!(split("e\u{301}日a"), [("e\u{301}", 1), ("日", 2), ("a", 1)]);
        assert_eq!(split("e\u{323}\u{302}"), [("e\u{323}\u{302}", 1)]);
        assert_eq!(split("\u{301}a"), [("\u{301}", 1), ("a", 1)], "a mark with nothing to join");
        assert_eq!(split("a\n\u{301}\t"), [("a", 1), ("\n", 1), ("\u{301}", 1), ("\t", 1)]);
        assert_eq!(split(""), []);
        assert_eq!(cells_of("Vie\u{323}\u{302}t"), 4);
        assert_eq!(fit("abe\u{301}", 3), ("abe\u{301}", false));
        assert_eq!(fit("abe\u{301}d", 3), ("ab", true));
        // The tail of a decomposed query, its marks and their characters together.
        let query = "e\u{301}".repeat(6);
        assert_eq!(query_layout(&query, 4), ("e\u{301}".len() * 3, true, 4));
        assert_eq!(query_layout("e\u{301}e\u{301}", 2), (0, false, 2));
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
    let geometry=history_popup::geometry(160,0,40).unwrap();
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

/// Lazy preview wrapping by columns, preserving `str::lines` semantics and
/// empty lines. A character wider than `width` gets a line of its own.
fn preview_lines(text: &str, width: usize) -> impl Iterator<Item = &str> {
    let mut remaining = text;
    std::iter::from_fn(move || {
        if remaining.is_empty() { return None; }
        let current = remaining;
        let (mut offset, mut used) = (0, 0);
        for (cluster, cluster_width) in clusters(current) {
            // `\r` and `\n` are control characters: each is a cluster.
            if cluster == "\n" || (cluster == "\r" && current[offset..].starts_with("\r\n")) {
                let consumed = if cluster == "\r" { 2 } else { 1 };
                remaining = &current[offset + consumed..];
                return Some(&current[..offset]);
            }
            if width > 0 && used > 0 && used + cluster_width > width {
                remaining = &current[offset..];
                return Some(&current[..offset]);
            }
            used += cluster_width;
            offset += cluster.len();
        }
        remaining = "";
        Some(current)
    })
}

#[cfg(test)]
#[test]
fn borrowed_preview_and_head_preserve_cluster_boundaries() {
    assert_eq!(head("é😀x", 3), "é😀");
    assert_eq!(head("é😀x", 2), "é", "a wide character is not split");
    assert_eq!(head("é", 0), "");
    assert_eq!(head("e\u{301}x", 1), "e\u{301}", "a mark stays with its character");
    assert_eq!(preview_lines("é😀x\n\nabc\r\n", 2).collect::<Vec<_>>(), ["é", "😀", "x", "", "ab", "c"]);
    assert_eq!(preview_lines("ae\u{301}b", 2).collect::<Vec<_>>(), ["ae\u{301}", "b"]);
    assert_eq!(preview_lines("日本", 1).collect::<Vec<_>>(), ["日", "本"]);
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
                    while cells_of(line) > width && clusters(line).nth(1).is_some() {
                        // A character wider than the line still takes one.
                        let part = match head(line, width) {
                            "" => clusters(line).next().expect("a cluster").0,
                            part => part,
                        };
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

#[cfg(test)]
mod cluster_tests {
    use super::*;
    use crate::render::atlas::{load_font, GlyphStyle};
    use crate::render::HistoryView;
    use crate::terminal::history::{MatchResult, SortMode};

    const COLS: usize = 100;
    const ROWS: usize = 30;

    /// One frame of every overlay that draws `text`, by name.
    fn drawn(atlas: &mut Atlas, queue: &crate::render::backend::Queue, text: &str) -> Vec<(&'static str, Vec<[u32; 3]>)> {
        let mut frames = Vec::new();
        let mut frame = |name, draw: &mut dyn FnMut(&mut Cells, &mut DirtyRows)| {
            let mut instances = vec![Instance::default(); COLS * ROWS];
            let mut cells = Cells { atlas: &mut *atlas, queue, instances: &mut instances, cols: COLS };
            let mut dirty = DirtyRows::NONE;
            draw(&mut cells, &mut dirty);
            frames.push((name, instances.iter().map(|i| [i.glyph, i.fg, i.bg]).collect()));
        };
        let lines = vec!["title".to_string(), format!("{text}|"), "hint".to_string()];
        frame("config box", &mut |c, d| config_notice::build(c, 0, ROWS, &lines, d));
        let long = vec!["title".to_string(), text.repeat(60), "hint".to_string()];
        frame("config box, cut", &mut |c, d| config_notice::build(c, 0, ROWS, &long, d));
        frame("inspector", &mut |c, d| inspector::build(c, 0, ROWS, &lines, d));
        let mut search = crate::terminal::search::SearchBar::new();
        for (name, query) in [("find box", format!("{text}|")), ("find box, tail", text.repeat(30))] {
            search.query = query;
            frame(name, &mut |c, d| { search_box::build(c, 0, ROWS, &search, 0, d); });
        }
        for (name, command) in [("history", format!("{text}|")), ("history, cut and wrapped", text.repeat(60))] {
            let items = std::collections::VecDeque::from([command.clone()]);
            let filtered = [MatchResult { item_index: 0, score: 0, match_indices: Vec::new() }];
            let view = HistoryView {
                is_open: true, query: &command, selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &filtered, notice: None,
            };
            let geometry = history_popup::geometry(COLS, 0, ROWS).expect("the popup fits");
            frame(name, &mut |c, d| { history_popup::build(c, geometry, ROWS, &view, 0, d); });
        }
        for (name, url) in [("link preview", format!("{text}|")), ("link preview, cut", text.repeat(60))] {
            let link = crate::terminal::grid::Hyperlink { url, spans: Vec::new(), is_path: false };
            frame(name, &mut |c, d| { link_preview::build(c, ROWS, &link, d); });
        }
        for (name, title) in [("tab titles", format!("{text}|")), ("tab titles, cut", text.repeat(60))] {
            let titles = [title.clone(), "two".to_string()];
            let view = tab_bar::TabBarView { titlebar: true, title: &title, ..tab_bar::TabBarView::new(&titles, 0) };
            frame(name, &mut |c, _| tab_bar::build(c, view));
        }
        frame("composition", &mut |c, d| { preedit::build(c, &format!("{text}|"), (0, 0), COLS, 0, 0, d); });
        frames
    }

    #[test]
    fn a_base_character_and_its_marks_take_one_cell_in_every_overlay() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return;
        }
        let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
        let composed = drawn(&mut atlas, &queue, "é ệ");
        let decomposed = drawn(&mut atlas, &queue, "e\u{301} e\u{323}\u{302}");
        let differ: Vec<&str> = composed.iter().zip(&decomposed).filter(|(a, b)| a.1 != b.1).map(|(a, _)| a.0).collect();
        assert!(differ.is_empty(), "decomposed text is laid out differently in: {differ:?}");

        // Marks with no precomposed form: one cell holding the whole cluster.
        let (cluster, _) = atlas.cluster_slots(&queue, "q\u{301}", 1, GlyphStyle::default());
        let bar = u32::from(atlas.slot(&queue, '|' as u32));
        for (name, frame) in drawn(&mut atlas, &queue, "q\u{301}") {
            if name.contains(',') {
                continue;
            }
            let at = frame.iter().position(|i| i[0] == u32::from(cluster));
            assert!(at.is_some_and(|at| frame[at + 1][0] == bar), "{name}: no cluster cell before the bar");
        }
    }

    #[test]
    fn wide_characters_and_color_glyphs_take_two_cells_in_every_overlay() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return;
        }
        let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
        let bar = u32::from(atlas.slot(&queue, '|' as u32));
        for text in ["日", "😀"] {
            let cp = text.chars().next().expect("a character") as u32;
            let (left, right) = atlas.glyph_slots(&queue, cp, 2, GlyphStyle::default());
            // The emoji's font may be opened only now; the slot has its color
            // after this.
            atlas.resolve_deferred(&queue);
            let color = atlas.is_color(left);
            if cfg!(target_os = "macos") {
                assert_eq!(color, text == "😀", "{text}");
            }
            for (name, frame) in drawn(&mut atlas, &queue, text) {
                if name.contains(',') {
                    continue;
                }
                let at = frame.iter().position(|i| i[0] == u32::from(left)).unwrap_or_else(|| panic!("{name}: {text} not drawn wide"));
                assert_eq!((frame[at + 1][0], frame[at + 2][0]), (u32::from(right), bar), "{name}: {text}");
                let flags = [frame[at][1], frame[at + 1][1]].map(|fg| fg & crate::render::renderer::COLOR_GLYPH != 0);
                assert_eq!(flags, [color, color], "{name}: {text} drawn from the wrong atlas");
            }
        }
    }

    #[test]
    fn a_cluster_is_drawn_from_no_more_bytes_than_the_grid_keeps() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return;
        }
        let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
        let mut instances = [Instance::default()];
        // 31 characters in 91 bytes: 64 bytes end after the 22nd.
        let text = format!("q{}", "\u{20d7}".repeat(30));
        Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 1 }.put(0, &text, 1, 0, 0);
        let (cut, _) = atlas.cluster_slots(&queue, &text[..MAX_CLUSTER_BYTES], 1, GlyphStyle::default());
        assert_eq!(instances[0].glyph, u32::from(cut));
    }

    #[test]
    fn warm_clusters_are_drawn_without_allocating() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        if !device.has_gpu() {
            eprintln!("no GPU; skipping");
            return;
        }
        let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
        let mut instances = vec![Instance::default(); COLS * ROWS];
        let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: COLS };
        let lines = vec!["title".to_string(), "q\u{301} e\u{301} 日 😀".repeat(20), "hint".to_string()];
        let mut dirty = DirtyRows::NONE;
        for _ in 0..3 { config_notice::build(&mut cells, 0, ROWS, &lines, &mut dirty); }
        assert_eq!(crate::test_alloc::allocations(|| config_notice::build(&mut cells, 0, ROWS, &lines, &mut dirty)), 0);
    }
}

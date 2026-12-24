//! Find-in-terminal (`Cmd+F` / `Ctrl+Shift+F`): the search box state and regex
//! matching over a snapshot of the scrollback.
//!
//! The grid text is copied out under the lock (`Grid::search_text`) and matched
//! afterwards, so a regex over the whole scrollback never blocks the PTY reader.
//! Matches are stored back in the grid as absolute-line selections, so they stay
//! on their text while output scrolls.

use crate::terminal::grid::Selection;
use crate::terminal::regex_lite::{Regex, MAX_PATTERN_CHARS};

/// Most bytes a find box retains in its snapshot while open. It bounds what a
/// non-ASCII-heavy 100 MB scrollback would hold (~437 MB: every such cell adds
/// a 24-byte `columns` entry), while ASCII up to 100 MB (~12 MB) and any
/// content at the 10 MB default stay incremental. Larger snapshots are
/// dropped and rebuilt on the next keystroke.
const MAX_RETAINED_BYTES: usize = 64 * 1024 * 1024;

/// Slack, in elements, below which spare capacity is not worth a realloc.
const SPARE_CAPACITY_FLOOR: usize = 4096;

/// Bytes `find` scans at a time, from the bottom up.
const SCAN_CHUNK: usize = 64 * 1024;

/// Upper bound on highlighted matches (keeps memory bounded for `.` and friends).
pub const MAX_MATCHES: usize = 10_000;

/// A one-byte, one-cell run maps byte offsets directly to columns.
pub(crate) const ASCII_RUN: usize = 1usize << (usize::BITS - 1);

/// Least time between two find refreshes while output streams: each copies
/// the scrollback under the grid lock.
pub const LIVE_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// A live refresh waits at least this many times the last refresh's cost (the
/// scrollback copy under the grid lock plus matching it on the main thread), so
/// refreshes take at most ~10% of the time while output streams.
pub const LIVE_REFRESH_COST_FACTOR: u32 = 10;

/// What the open find box should do about the pane's output.
#[derive(Debug, PartialEq, Eq)]
pub enum LiveRefresh {
    /// Closed, or nothing new since the last search.
    Idle,
    Now,
    /// New output, but the last search was too recent: try again then.
    At(std::time::Instant),
}

impl SearchBar {
    pub fn live_refresh(&self, output_seq: u64, now: std::time::Instant) -> LiveRefresh {
        if !self.is_open || output_seq == self.seen_output {
            return LiveRefresh::Idle;
        }
        let wait = LIVE_REFRESH_INTERVAL.max(self.last_cost.saturating_mul(LIVE_REFRESH_COST_FACTOR));
        match self.refreshed_at.map(|t| t + wait) {
            Some(due) if now < due => LiveRefresh::At(due),
            _ => LiveRefresh::Now,
        }
    }

    /// `copy`: how long the grid lock was held to copy the scrollback; `find`:
    /// how long matching the copy took. Both delay the next live refresh, as
    /// does the time of the `compile` before them.
    pub fn mark_refreshed(&mut self, output_seq: u64, now: std::time::Instant, copy: std::time::Duration, find: std::time::Duration) {
        self.seen_output = output_seq;
        self.refreshed_at = Some(now);
        self.last_cost = self.compile_cost.saturating_add(copy).saturating_add(find);
    }
}

/// State of the search box overlay.
pub struct SearchBar {
    pub is_open: bool,
    pub query: String,
    /// Interpret the query as a regular expression (otherwise a literal string).
    pub regex: bool,
    /// The query is not a valid regular expression.
    pub invalid: bool,
    /// Pane whose grid currently holds the matches.
    pub pane_id: Option<u64>,
    /// Index of the focused match (top-to-bottom order) and the match count.
    pub current: Option<usize>,
    pub total: usize,
    pub(crate) snapshot: Option<SearchText>,
    /// Grid output already searched (`Grid::output_seq`).
    seen_output: u64,
    /// When the query last ran, for the live refresh throttle.
    refreshed_at: Option<std::time::Instant>,
    /// Cost of the last refresh, for the live refresh backoff.
    last_cost: std::time::Duration,
    /// How long the last `compile` took, part of that cost.
    compile_cost: std::time::Duration,
}

impl SearchBar {
    pub fn new() -> Self {
        SearchBar { is_open: false, query: String::new(), regex: true, invalid: false, pane_id: None, current: None, total: 0, snapshot: None, seen_output: u64::MAX, refreshed_at: None, last_cost: std::time::Duration::ZERO, compile_cost: std::time::Duration::ZERO }
    }

    pub fn open(&mut self) {
        self.is_open = true;
    }

    /// Keep the snapshot for the next run on this pane.
    /// Dropped instead when it exceeds `MAX_RETAINED_BYTES`. Runs outside the
    /// grid lock, so it also compacts the dead prefix (see `should_compact`)
    /// and leaves headroom, so the next refresh under the lock need not grow
    /// a buffer.
    pub(crate) fn keep_snapshot(&mut self, mut text: SearchText) {
        if text.should_compact() {
            text.compact();
        }
        text.release_spare_capacity();
        if text.retained_bytes() > MAX_RETAINED_BYTES {
            self.snapshot = None;
            return;
        }
        text.reserve_headroom();
        self.snapshot = Some(text);
    }

    /// Close the box and drop the query, so the next open starts empty. The
    /// regex toggle is a mode, not part of the search, and survives.
    pub fn close(&mut self) {
        self.is_open = false;
        self.query.clear();
        self.invalid = false;
        self.snapshot = None;
        self.pane_id = None;
        self.current = None;
        self.total = 0;
        // A reopened box counts as not searched yet.
        self.refreshed_at = None;
        self.seen_output = u64::MAX;
        self.last_cost = std::time::Duration::ZERO;
        self.compile_cost = std::time::Duration::ZERO;
    }

    pub fn append_char(&mut self, c: char) {
        if !c.is_control() {
            self.query.push(c);
        }
    }

    /// Append pasted text: only its first line, without control characters.
    pub fn append_str(&mut self, text: &str) {
        text.lines().next().unwrap_or("").chars().for_each(|c| self.append_char(c));
    }

    /// The query is over `MAX_PATTERN_CHARS`, so `compile` refuses it.
    pub fn is_too_long(&self) -> bool {
        self.query.chars().nth(MAX_PATTERN_CHARS).is_some()
    }

    pub fn backspace(&mut self) {
        self.query.pop();
    }

    pub fn clear_query(&mut self) {
        self.query.clear();
    }

    pub fn toggle_regex(&mut self) {
        self.regex = !self.regex;
    }

    /// Compile the query. Smart case: case-insensitive unless the query has an
    /// uppercase letter. Returns `None` for an empty or invalid query.
    pub fn compile(&mut self) -> Option<Regex> {
        let start = std::time::Instant::now();
        let re = self.compile_query();
        self.compile_cost = start.elapsed();
        re
    }

    fn compile_query(&mut self) -> Option<Regex> {
        self.invalid = false;
        if self.query.is_empty() {
            return None;
        }
        // A longer query is refused whatever its case, so do not read it all.
        let case_insensitive = !self.query.chars().take(MAX_PATTERN_CHARS).any(char::is_uppercase);
        let re = Regex::with_options(&self.query, case_insensitive, self.regex);
        self.invalid = re.is_err();
        re.ok()
    }
}

/// Full grapheme text with byte-to-cell mappings from the actual grid.
/// Wide placeholders are skipped; soft wraps join and hard lines use `\n`.
/// Kept on the find bar while it stays open on one pane; closing it or switching panes drops it.
#[derive(Default)]
pub struct SearchText {
    pub text: String,
    /// `(byte offset, absolute line)` where each physical line starts in `text`.
    pub rows: Vec<(usize, usize)>,
    /// Sparse `(byte offset, column, width)` mapping. The high width bit marks
    /// an ASCII run; other entries preserve one stored grapheme's width.
    pub columns: Vec<(usize, usize, usize)>,
    pub(crate) history: Option<HistoryMark>,
    /// Evicted lines still at the front of the buffers: skipped by every reader
    /// and removed later outside the grid lock, so a refresh never shifts them.
    pub(crate) dead: DeadPrefix,
}

/// The live part of a snapshot: text, rows, columns.
#[cfg(test)]
pub(crate) type LiveView = (String, Vec<(usize, usize)>, Vec<(usize, usize, usize)>);

/// How much of the front of each buffer belongs to evicted lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeadPrefix {
    pub(crate) text: usize,
    pub(crate) rows: usize,
    pub(crate) columns: usize,
}

/// The scrollback part of a snapshot: lines first..end (absolute) fill text[..text_len], rows[..rows_len], columns[..columns_len], built under scrollback_epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoryMark {
    pub(crate) epoch: u64,
    pub(crate) first: usize,
    pub(crate) end: usize,
    pub(crate) text_len: usize,
    pub(crate) rows_len: usize,
    pub(crate) columns_len: usize,
}

/// How `find` can walk the text and still return the full scan's matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scan {
    /// Chunks starting at a line start: no match contains `\n`.
    Lines,
    /// Chunks starting at any char: every match is one char, whatever is around it.
    Chars,
    /// The whole text from the top. Matches that span lines pair up from the
    /// left (`\s\s`) or look around them (`\b\W`), so a later start can change them.
    Full,
}

impl Scan {
    pub(crate) fn of(re: &Regex) -> Scan {
        if !re.can_match_newline() {
            Scan::Lines
        } else if re.matches_one_char() {
            Scan::Chars
        } else {
            Scan::Full
        }
    }
}

impl SearchText {
    /// Heap bytes the three buffers hold.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.text.capacity()
            + self.rows.capacity() * std::mem::size_of::<(usize, usize)>()
            + self.columns.capacity() * std::mem::size_of::<(usize, usize, usize)>()
    }

    /// Whether to remove the dead prefix now, outside the grid lock. Yes once
    /// it reaches half the live text (the shift is amortized over the
    /// refreshes that built it), once any buffer has less spare capacity than
    /// it has dead entries (the next refresh would grow that buffer under the
    /// lock, as the dead prefix is not reusable space), or when the capacity
    /// held, dead prefix included, is over the retention cap.
    fn should_compact(&self) -> bool {
        let dead = self.dead;
        if dead == DeadPrefix::default() {
            return false;
        }
        dead.text * 2 >= self.text.len() - dead.text
            || self.text.capacity() - self.text.len() < dead.text
            || self.rows.capacity() - self.rows.len() < dead.rows
            || self.columns.capacity() - self.columns.len() < dead.columns
            || self.retained_bytes() > MAX_RETAINED_BYTES
    }

    /// Give each buffer spare room for half its live part, unless the three
    /// together would then exceed the retention cap. The dead prefix stays below
    /// that reserve, so steady-state refreshes do not reallocate under the grid
    /// lock. Sizing it from the live part, not the length, lets the capacity
    /// settle instead of growing with every evicted line.
    fn reserve_headroom(&mut self) {
        fn target(len: usize, dead: usize, capacity: usize) -> usize {
            capacity.max(len + (len - dead) / 2)
        }
        let text = target(self.text.len(), self.dead.text, self.text.capacity());
        let rows = target(self.rows.len(), self.dead.rows, self.rows.capacity());
        let columns = target(self.columns.len(), self.dead.columns, self.columns.capacity());
        let total = text + rows * std::mem::size_of::<(usize, usize)>() + columns * std::mem::size_of::<(usize, usize, usize)>();
        if total > MAX_RETAINED_BYTES {
            return;
        }
        self.text.reserve_exact(text - self.text.len());
        self.rows.reserve_exact(rows - self.rows.len());
        self.columns.reserve_exact(columns - self.columns.len());
    }

    /// Remove the dead prefix and rebase the offsets, keeping the buffers.
    fn compact(&mut self) {
        let dead = self.dead;
        if dead == DeadPrefix::default() {
            return;
        }
        self.text.drain(..dead.text);
        self.rows.drain(..dead.rows);
        self.rows.iter_mut().for_each(|r| r.0 -= dead.text);
        self.columns.drain(..dead.columns);
        self.columns.iter_mut().for_each(|c| c.0 -= dead.text);
        if let Some(m) = &mut self.history {
            m.text_len -= dead.text;
            m.rows_len -= dead.rows;
            m.columns_len -= dead.columns;
        }
        self.dead = DeadPrefix::default();
    }

    /// The live part with offsets rebased to it, as a fresh build would hold it.
    #[cfg(test)]
    pub(crate) fn live(&self) -> LiveView {
        let cut = self.dead.text;
        (
            self.text[cut..].to_string(),
            self.rows[self.dead.rows..].iter().map(|&(offset, line)| (offset - cut, line)).collect(),
            self.columns[self.dead.columns..].iter().map(|&(offset, col, width)| (offset - cut, col, width)).collect(),
        )
    }

    /// Give back capacity left by an earlier, larger build (after a clear the
    /// buffers keep their peak). Ordinary growth slack, at most 2x, stays so a
    /// refresh does not reallocate.
    fn release_spare_capacity(&mut self) {
        fn trim<T>(v: &mut Vec<T>) {
            if v.capacity() > 2 * v.len() + SPARE_CAPACITY_FLOOR {
                v.shrink_to(v.len());
            }
        }
        if self.text.capacity() > 2 * self.text.len() + SPARE_CAPACITY_FLOOR {
            self.text.shrink_to(self.text.len());
        }
        trim(&mut self.rows);
        trim(&mut self.columns);
    }

    /// At most `MAX_MATCHES` non-empty matches of `re`, the newest, as
    /// inclusive `(line, col)` ranges in top-to-bottom order.
    pub fn find(&self, re: &Regex) -> Vec<Selection> {
        if self.dead.rows >= self.rows.len() || self.dead.columns >= self.columns.len() || self.dead.text >= self.text.len() {
            return Vec::new();
        }
        self.find_by(re, SCAN_CHUNK)
    }

    fn find_by(&self, re: &Regex, chunk: usize) -> Vec<Selection> {
        match Scan::of(re) {
            Scan::Lines => self.find_newest(re, chunk, |floor| self.line_start(floor)),
            Scan::Chars => self.find_newest(re, chunk, |floor| self.text.floor_char_boundary(floor)),
            Scan::Full => self.find_full(re),
        }
    }

    /// Start of the logical line holding byte `floor`, or the live start.
    fn line_start(&self, floor: usize) -> usize {
        let base = self.dead.text;
        self.text.as_bytes()[base..floor].iter().rposition(|&b| b == b'\n').map_or(base, |i| base + i + 1)
    }

    /// `find` scanning the whole live text.
    fn find_full(&self, re: &Regex) -> Vec<Selection> {
        // Keep the newest matches: output streams in at the bottom and Enter
        // walks up from there, so the oldest are the ones to drop.
        let mut spans = std::collections::VecDeque::with_capacity(MAX_MATCHES.min(1024));
        for m in re.find_iter(&self.text[self.dead.text..]).filter(|m| !m.is_empty()) {
            if spans.len() == MAX_MATCHES {
                spans.pop_front();
            }
            spans.push_back((self.dead.text + m.start(), self.dead.text + m.end()));
        }
        spans.into_iter().map(|(start, end)| self.selection(start, end)).collect()
    }

    /// `find_full` for a pattern that may be scanned in parts: take chunks from
    /// the bottom and stop once `MAX_MATCHES` are held. `cut` moves a chunk start
    /// down to a byte where the matches equal the full scan's (see `Scan`).
    fn find_newest(&self, re: &Regex, chunk: usize, cut: impl Fn(usize) -> usize) -> Vec<Selection> {
        let base = self.dead.text;
        let mut end = self.text.len();
        let mut chunks: Vec<std::collections::VecDeque<(usize, usize)>> = Vec::new();
        let mut held = 0;
        while end > base && held < MAX_MATCHES {
            // A line longer than the chunk has no start in it and is taken whole.
            let start = cut(end.saturating_sub(chunk).max(base));
            // Only the newest `room` matches of this chunk can survive; a ring
            // keeps a very long line from holding every match, like `find_full`.
            let room = MAX_MATCHES - held;
            let mut spans = std::collections::VecDeque::new();
            for m in re.find_iter(&self.text[start..end]).filter(|m| !m.is_empty()) {
                if spans.len() == room {
                    spans.pop_front();
                }
                spans.push_back((start + m.start(), start + m.end()));
            }
            held += spans.len();
            chunks.push(spans);
            end = start;
        }
        let spans: Vec<(usize, usize)> = chunks.into_iter().rev().flatten().collect();
        spans.into_iter().map(|(s, e)| self.selection(s, e)).collect()
    }

    #[cfg(test)]
    fn find_by_lines(&self, re: &Regex) -> Vec<Selection> {
        self.find_newest(re, SCAN_CHUNK, |floor| self.line_start(floor))
    }

    /// Inclusive `(line, col)` range of the non-empty match at bytes `start..end`.
    fn selection(&self, start: usize, end: usize) -> Selection {
        let (line, col, _) = self.cell_at(start);
        let start = (line, col);
        let (line, col, width) = self.cell_at(end - 1);
        Selection { start, end: (line, col + width - 1) }
    }

    /// Cell `(line, col)` of the char starting at byte `offset`.
    fn cell_at(&self, offset: usize) -> (usize, usize, usize) {
        let rows = &self.rows[self.dead.rows..];
        let columns = &self.columns[self.dead.columns..];
        let row = rows.partition_point(|&(start, _)| start <= offset).saturating_sub(1);
        let cell = columns.partition_point(|&(start, _, _)| start <= offset).saturating_sub(1);
        let (start, col, width) = columns[cell];
        let linear = width & ASCII_RUN != 0;
        let col = if linear { col + offset - start } else { col };
        (rows[row].1, col, width & !ASCII_RUN)
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::grid::Grid;

    fn feed(g: &mut Grid, s: &str) {
        let mut p = vte::Parser::new();
        p.advance(g, s.as_bytes());
    }

    fn search(g: &Grid, query: &str, regex: bool) -> Vec<Selection> {
        let mut bar = SearchBar::new();
        bar.regex = regex;
        bar.query = query.to_string();
        bar.compile().map(|re| g.search_text().find(&re)).unwrap_or_default()
    }

    #[test]
    fn reopening_after_close_starts_with_empty_query() {
        let mut bar = SearchBar::new();
        bar.open();
        bar.query = "old".to_string();
        bar.invalid = true;
        bar.close();
        bar.open();
        assert!(bar.query.is_empty());
        assert!(!bar.invalid);
        assert!(bar.compile().is_none());
    }

    #[test]
    fn grapheme_search_uses_stored_widths_and_full_cluster_text() {
        for cluster in ["❤️", "#️⃣", "👨‍👩‍👧", "🇻🇳", "👍🏽"] {
            let mut g = Grid::new(40, 2);
            feed(&mut g, &format!("{cluster}x"));
            let after = search(&g, "x", false);
            assert_eq!((after[0].start, after[0].end), ((0, 2), (0, 2)), "after {cluster}");
            let whole = search(&g, cluster, false);
            assert_eq!((whole[0].start, whole[0].end), ((0, 0), (0, 1)), "whole {cluster}");
        }
        let mut g = Grid::new(4, 3);
        feed(&mut g, "❤️xyzz");
        let across = search(&g, "yzz", false);
        assert_eq!((across[0].start, across[0].end), ((0, 3), (1, 1)));
        let variation = search(&g, "\u{fe0f}", false);
        assert_eq!((variation[0].start, variation[0].end), ((0, 0), (0, 1)), "partial cluster still highlights its cell pair");
    }

    #[test]
    fn finds_regex_matches_with_cell_columns() {
        let mut g = Grid::new(20, 4);
        feed(&mut g, "foo bar\r\nbaz foo42\r\n");
        let m = search(&g, r"foo\d*", true);
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].start, m[0].end), ((0, 0), (0, 2)));
        assert_eq!((m[1].start, m[1].end), ((1, 4), (1, 8)));
    }

    #[test]
    fn literal_mode_escapes_and_smart_case_applies() {
        let mut g = Grid::new(20, 4);
        feed(&mut g, "a.b axb A.B\r\n");
        assert_eq!(search(&g, "a.b", true).len(), 3);
        assert_eq!(search(&g, "a.b", false).len(), 2, "literal, case-insensitive");
        assert_eq!(search(&g, "A.B", false).len(), 1, "uppercase makes it case-sensitive");
    }

    #[test]
    fn invalid_regex_is_reported() {
        let mut bar = SearchBar::new();
        bar.query = "(".into();
        assert!(bar.compile().is_none());
        assert!(bar.invalid);
        bar.toggle_regex();
        assert!(bar.compile().is_some());
        assert!(!bar.invalid);
    }

    #[test]
    fn too_deeply_nested_regex_is_reported() {
        let mut bar = SearchBar::new();
        bar.query = format!("{}a{}", "(".repeat(251), ")".repeat(251));
        assert!(bar.compile().is_none());
        assert!(bar.invalid);
    }

    #[test]
    fn oversized_repeated_class_is_reported() {
        let mut bar = SearchBar::new();
        bar.query = format!("[{}]{{256}}", "!".repeat(65));
        assert!(bar.compile().is_none());
        assert!(bar.invalid);
    }

    #[test]
    fn an_overlong_paste_is_kept_whole_and_reported() {
        for regex in [true, false] {
            let mut bar = SearchBar::new();
            bar.regex = regex;
            bar.append_str(&"a".repeat(100_000));
            assert_eq!(bar.query.len(), 100_000, "never cut");
            assert!(bar.compile().is_none(), "regex {regex}");
            assert!(bar.invalid, "regex {regex}");
            // Typing on keeps the error; clearing ends it.
            bar.append_char('b');
            assert!(bar.compile().is_none() && bar.invalid);
            bar.clear_query();
            assert!(bar.compile().is_none() && !bar.invalid);
        }
    }

    #[test]
    fn live_refresh_waits_for_the_compile_time_too() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut bar = SearchBar::new();
        bar.open();
        // `compile` replaces the time of the one before.
        bar.compile_cost = std::time::Duration::from_secs(3600);
        bar.query = "a+".into();
        assert!(bar.compile().is_some());
        assert!(bar.compile_cost < std::time::Duration::from_secs(3600));
        bar.compile_cost = ms(50);
        bar.mark_refreshed(1, t0, ms(10), ms(20));
        assert_eq!(bar.live_refresh(2, t0 + ms(200)), LiveRefresh::At(t0 + ms(800)));
    }

    #[test]
    fn wide_chars_and_soft_wraps_map_to_cells() {
        let mut g = Grid::new(6, 4);
        // "日本x" occupies 5 cells; "abcdefgh" soft-wraps onto the next row.
        feed(&mut g, "日本x\r\nabcdefgh\r\n");
        let m = search(&g, "x", true);
        assert_eq!((m[0].start, m[0].end), ((0, 4), (0, 4)));
        let m = search(&g, "本", true);
        assert_eq!((m[0].start, m[0].end), ((0, 2), (0, 3)));
        let m = search(&g, "efg", true);
        assert_eq!((m[0].start, m[0].end), ((1, 4), (2, 0)), "match spans the wrap");
    }

    #[test]
    fn paste_keeps_only_the_first_line() {
        let mut bar = SearchBar::new();
        bar.append_str("ab\x1bc\nnext");
        assert_eq!(bar.query, "abc");
    }

    #[test]
    fn search_on_empty_grid_does_not_panic() {
        let empty_search_text = SearchText {
            text: String::new(),
            rows: Vec::new(),
            columns: Vec::new(),
            ..SearchText::default()
        };
        let re = Regex::new("foo").unwrap();
        let matches = empty_search_text.find(&re);
        assert!(matches.is_empty());

        let mut g = Grid::new(0, 0);
        let m = search(&g, "test", true);
        assert!(m.is_empty());
        g.set_search_matches(m);
    }

    #[test]
    fn zero_width_chars_map_to_correct_columns() {
        let mut g = Grid::new(10, 2);
        // 'e' + combining acute accent U+0301 + "target"
        // 'e' is at col 0, accent is zero-width, 't' of "target" starts at col 1
        feed(&mut g, "e\u{0301}target\r\n");
        let m = search(&g, "target", true);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].start, m[0].end), ((0, 1), (0, 6)));
    }

    #[test]
    fn live_refresh_waits_for_new_output_and_throttles() {
        let t0 = std::time::Instant::now();
        let mut bar = SearchBar::new();
        assert_eq!(bar.live_refresh(1, t0), LiveRefresh::Idle, "closed box");
        bar.open();
        bar.mark_refreshed(1, t0, std::time::Duration::ZERO, std::time::Duration::ZERO);
        assert_eq!(bar.live_refresh(1, t0 + LIVE_REFRESH_INTERVAL * 5), LiveRefresh::Idle, "no new output");
        assert_eq!(bar.live_refresh(2, t0 + LIVE_REFRESH_INTERVAL / 2), LiveRefresh::At(t0 + LIVE_REFRESH_INTERVAL));
        assert_eq!(bar.live_refresh(2, t0 + LIVE_REFRESH_INTERVAL), LiveRefresh::Now);
        bar.close();
        bar.open();
        assert_eq!(bar.live_refresh(2, t0), LiveRefresh::Now, "reopened box has not searched yet");
    }

    #[test]
    fn live_update_keeps_the_focused_match_and_the_viewport() {
        let mut g = Grid::new(20, 3);
        for i in 0..10 {
            feed(&mut g, &format!("hit {i}\r\n"));
        }
        g.set_search_matches(search(&g, "hit", false));
        // Focus a match well above the bottom, so the "newest visible" fallback
        // would pick a different one.
        for _ in 0..5 {
            g.search_step(true);
        }
        let (focused, total) = g.search_status();
        let focused_start = search(&g, "hit", false)[focused.unwrap()].start;
        feed(&mut g, "hit 10\r\n");
        let offset = g.display_offset;
        assert!(offset > 0, "the focused match is scrolled into view, above the bottom");
        g.update_search_matches(search(&g, "hit", false));
        let (now_focused, now_total) = g.search_status();
        assert_eq!(now_total, total + 1);
        assert_eq!(search(&g, "hit", false)[now_focused.unwrap()].start, focused_start, "same match stays focused");
        assert_eq!(g.display_offset, offset);
        // Without a focused match, the newest visible one is focused, in place.
        let mut g = Grid::new(20, 3);
        g.update_search_matches(Vec::new());
        feed(&mut g, "hit\r\n");
        g.update_search_matches(search(&g, "hit", false));
        assert_eq!(g.search_status(), (Some(0), 1));
        g.update_search_matches(Vec::new());
        assert_eq!(g.search_status(), (None, 0));
    }

    #[test]
    fn small_copy_time_keeps_the_base_interval() {
        let t0 = std::time::Instant::now();
        let mut bar = SearchBar::new();
        bar.open();
        bar.mark_refreshed(1, t0, std::time::Duration::from_millis(1), std::time::Duration::ZERO);
        assert_eq!(bar.live_refresh(2, t0 + std::time::Duration::from_millis(10)), LiveRefresh::At(t0 + LIVE_REFRESH_INTERVAL));
        assert_eq!(bar.live_refresh(2, t0 + LIVE_REFRESH_INTERVAL), LiveRefresh::Now);
    }

    #[test]
    fn slow_copy_backs_off_the_live_refresh() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut bar = SearchBar::new();
        bar.open();
        bar.mark_refreshed(1, t0, ms(50), std::time::Duration::ZERO);
        assert_eq!(bar.live_refresh(2, t0 + ms(200)), LiveRefresh::At(t0 + ms(500)));
        assert_eq!(bar.live_refresh(2, t0 + ms(499)), LiveRefresh::At(t0 + ms(500)));
        assert_eq!(bar.live_refresh(2, t0 + ms(500)), LiveRefresh::Now);
    }

    #[test]
    fn live_refresh_waits_for_the_match_time_too() {
        let ms = std::time::Duration::from_millis;
        let t0 = std::time::Instant::now();
        let mut bar = SearchBar::new();
        bar.open();
        bar.mark_refreshed(1, t0, ms(1), ms(49));
        assert_eq!(bar.live_refresh(2, t0 + ms(499)), LiveRefresh::At(t0 + ms(500)));
        assert_eq!(bar.live_refresh(2, t0 + ms(500)), LiveRefresh::Now);
    }

    #[test]
    fn latest_copy_time_replaces_the_older_one() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut bar = SearchBar::new();
        bar.open();
        bar.mark_refreshed(1, t0, ms(50), std::time::Duration::ZERO);
        let t1 = t0 + ms(500);
        bar.mark_refreshed(2, t1, ms(1), std::time::Duration::ZERO);
        assert_eq!(bar.live_refresh(3, t1 + ms(10)), LiveRefresh::At(t1 + LIVE_REFRESH_INTERVAL), "fast copy shortens the wait");
        let t2 = t1 + ms(200);
        bar.mark_refreshed(3, t2, ms(50), std::time::Duration::ZERO);
        assert_eq!(bar.live_refresh(4, t2 + ms(10)), LiveRefresh::At(t2 + ms(500)), "slow copy lengthens it");
    }

    #[test]
    fn first_refresh_runs_even_at_output_seq_zero() {
        let mut bar = SearchBar::new();
        bar.open();
        assert_eq!(bar.live_refresh(0, std::time::Instant::now()), LiveRefresh::Now);
    }

    #[test]
    fn output_bumps_the_output_sequence() {
        let mut g = Grid::new(20, 2);
        let mut p = vte::Parser::new();
        let before = g.output_seq;
        g.feed_bytes(&mut p, b"hello");
        let after_batch = g.output_seq;
        assert_ne!(after_batch, before);
        g.feed_byte(&mut p, b'!');
        assert_ne!(g.output_seq, after_batch);
    }

    #[test]
    fn find_keeps_the_newest_matches_when_capped() {
        // 150 rows of 80 `x` = 12,000 matches; the newest 10,000 start at row 25.
        let mut g = Grid::new(80, 24);
        for _ in 0..150 {
            feed(&mut g, &format!("{}\r\n", "x".repeat(80)));
        }
        let snapshot = g.search_text();
        let matches = snapshot.find(&Regex::new("x").unwrap());
        assert_eq!(matches.len(), MAX_MATCHES);
        assert_eq!(matches.first().map(|m| m.start), Some((25, 0)));
        assert_eq!(matches.last().map(|m| m.end), Some((149, 79)));
    }

    #[test]
    fn capped_find_keeps_line_anchors_and_order() {
        // 12,000 one-cell lines "a"; `^a` must still match every line start.
        let mut g = Grid::new(80, 24);
        for _ in 0..12_000 {
            feed(&mut g, "a\r\n");
        }
        let snapshot = g.search_text();
        let matches = snapshot.find(&Regex::new("^a").unwrap());
        assert_eq!(matches.len(), MAX_MATCHES);
        assert!(matches.windows(2).all(|w| w[0].start.0 + 1 == w[1].start.0), "consecutive rows, oldest first");
        assert_eq!(matches.last().map(|m| m.start.0), Some(matches.first().unwrap().start.0 + MAX_MATCHES - 1));
    }

    #[test]
    fn bounded_find_reaches_the_cap_in_a_later_chunk() {
        // Short lines only: ~4,700 `x` matches per 64 KiB chunk, over three
        // chunks, so the cap is hit in the third chunk scanned.
        let mut g = Grid::new(20, 5);
        let mut text = String::new();
        for i in 0..14_500 {
            text.push_str(&format!("x{}{}\r\n", i % 10, "_".repeat(11)));
        }
        feed(&mut g, &text);
        let snapshot = g.search_text();
        assert!(snapshot.text.len() > 3 * 64 * 1024, "precondition: more than three chunks");
        let re = Regex::new("x").unwrap();
        let found = snapshot.find_by_lines(&re);
        assert_eq!(found.len(), MAX_MATCHES);
        assert_eq!(found, snapshot.find_full(&re));
    }

    #[test]
    fn bounded_find_holds_at_most_the_cap_for_one_long_line() {
        // One soft-wrapped logical line (no `\n`) longer than a 64 KiB chunk is
        // scanned whole; the spans it holds must not grow with its match count.
        let snapshot_of = |len: usize| {
            let mut g = Grid::new(30, 5);
            feed(&mut g, &"ab ".repeat(len / 3));
            g.search_text()
        };
        let re = Regex::new(".").unwrap();
        let (small, large) = (snapshot_of(90_000), snapshot_of(600_000));
        assert!(small.text.split('\n').any(|l| l.len() > 64 * 1024), "precondition: a line over one chunk");
        let mut results = Vec::with_capacity(2);
        let counts: Vec<usize> = [&small, &large]
            .iter()
            .map(|s| crate::test_alloc::allocations(|| results.push(s.find_by_lines(&re))))
            .collect();
        for (s, found) in [&small, &large].iter().zip(&results) {
            assert_eq!(found.len(), MAX_MATCHES);
            assert_eq!(found, &s.find_full(&re));
        }
        // Allocation count is all `test_alloc` offers: an uncapped span list
        // regrows once per doubling, so 10x the matches costs extra allocations.
        assert_eq!(counts[0], counts[1], "allocations must not grow with the match count past the cap");
    }

    #[test]
    fn bounded_find_matches_the_full_scan() {
        let mut g = Grid::new(30, 5);
        let mut text = String::new();
        for i in 0..9000 {
            text.push_str(&format!("row {i} ab 日本 e\u{301} x{}\r\n", i % 7));
        }
        // One logical line longer than a 64 KiB chunk, soft-wrapped across rows.
        text.push_str(&"q1 ".repeat(25_000));
        text.push_str("\r\n");
        for i in 0..50 {
            text.push_str(&format!("Tail {i} AB\r\n"));
        }
        text.push_str(&"z".repeat(70)); // a soft-wrapped tail
        feed(&mut g, &text);
        let snapshot = g.search_text();
        assert!(snapshot.text.split('\n').any(|l| l.len() > 64 * 1024), "precondition: a line over one chunk");
        let line_bound = [
            ".", "\\w+", "^row", "x3$", "日本", "e\u{301}", "\\bab\\b", "x\\z", "zz", "absent", "\\d+",
            // Can match empty: exercises the skip after an empty match at a chunk start.
            "x*", "\\d*", "\\b", "q?1",
        ];
        for pattern in line_bound {
            for case_insensitive in [false, true] {
                let re = Regex::with_options(pattern, case_insensitive, true).unwrap();
                assert!(!re.can_match_newline(), "precondition: {pattern:?} is line-bound");
                assert_eq!(snapshot.find_by_lines(&re), snapshot.find_full(&re), "pattern={pattern:?} ci={case_insensitive}");
            }
        }
        for literal in ["ab", "tail 4"] {
            let re = Regex::with_options(literal, true, false).unwrap();
            assert_eq!(snapshot.find_by_lines(&re), snapshot.find_full(&re), "literal={literal:?}");
        }
        let dense = Regex::new(".").unwrap();
        assert_eq!(snapshot.find(&dense).len(), MAX_MATCHES);
        for pattern in ["\\n", "[\\s\\S]{3}", "(?s)a.b"] {
            let re = Regex::new(pattern).unwrap();
            assert_eq!(snapshot.find(&re), snapshot.find_full(&re), "newline-capable {pattern:?}");
        }
    }

    /// Newline-capable patterns whose matches are single, independent chars.
    const ONE_CHAR: [&str; 6] = ["\\s", "\\W", "\\D", "[^a]", "(?s).", "\\n"];
    /// Newline-capable patterns whose matches depend on where the scan starts.
    const START_DEPENDENT: [&str; 6] = ["\\s\\s", "(?s)..", "[\\s\\S]{3}", "\\b\\W", "\\W$", "a\\s+b"];

    #[test]
    fn only_one_char_patterns_take_the_char_chunks() {
        let scan = |p: &str| Scan::of(&Regex::new(p).unwrap());
        for p in ONE_CHAR {
            assert_eq!(scan(p), Scan::Chars, "{p:?}");
        }
        for p in START_DEPENDENT {
            assert_eq!(scan(p), Scan::Full, "{p:?}");
        }
        for p in [".", "\\S", "x", "\\w+", "^a$"] {
            assert_eq!(scan(p), Scan::Lines, "{p:?}");
        }
    }

    #[test]
    fn chunked_find_equals_the_full_scan_on_random_text() {
        const PIECES: [&str; 14] = ["a", "b", "a", "1", "_", "-", " ", "  ", "\r\n", "\r\n", "é", "日", "e\u{301}", "❤️"];
        let regexes: Vec<(&str, bool, Regex)> = ONE_CHAR
            .into_iter()
            .chain(START_DEPENDENT)
            .flat_map(|p| [false, true].map(|ci| (p, ci, Regex::with_options(p, ci, true).unwrap())))
            .collect();
        let mut found = vec![0; regexes.len()];
        let mut dead_prefixes = 0;
        for seed in 1..=40u64 {
            // xorshift64: the same texts on every run.
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random_text = |pieces: usize| -> String {
                (0..pieces)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        PIECES[(state >> 32) as usize % PIECES.len()]
                    })
                    .collect()
            };
            // Narrow, so lines soft-wrap; the second part evicts some of the first.
            let mut g = Grid::with_small_scrollback(9, 4, 50);
            feed(&mut g, &random_text(300));
            let snapshot = g.search_text();
            feed(&mut g, &random_text(60));
            let snapshot = g.search_text_reusing(snapshot);
            dead_prefixes += usize::from(snapshot.dead.text > 0);
            for ((pattern, ci, re), found) in regexes.iter().zip(&mut found) {
                let full = snapshot.find_full(re);
                *found += full.len();
                for chunk in [1, 2, 3, 5, 16, 61] {
                    assert_eq!(snapshot.find_by(re, chunk), full, "seed={seed} chunk={chunk} pattern={pattern:?} ci={ci}");
                }
            }
        }
        assert!(found.iter().all(|&n| n > 0), "every pattern matched somewhere: {found:?}");
        assert!(dead_prefixes > 0, "some snapshots carry evicted lines");
    }

    #[test]
    fn capped_char_chunks_keep_the_newest_matches() {
        // 14 bytes per line: `\n` reaches the cap in the third chunk, denser
        // patterns inside an earlier one.
        let mut g = Grid::new(20, 5);
        let mut text = String::new();
        for i in 0..14_500 {
            text.push_str(&format!("é {} 日{}\r\n", i % 10, "_".repeat(5)));
        }
        feed(&mut g, &text);
        let snapshot = g.search_text();
        assert!(snapshot.text.len() > 3 * SCAN_CHUNK, "precondition: more than three chunks");
        for pattern in ONE_CHAR {
            let re = Regex::new(pattern).unwrap();
            assert_eq!(Scan::of(&re), Scan::Chars);
            let found = snapshot.find(&re);
            assert_eq!(found.len(), MAX_MATCHES, "{pattern:?}");
            assert_eq!(found, snapshot.find_full(&re), "{pattern:?}");
        }
    }

    /// Newline-capable one-char patterns: the full scan against `find`'s char
    /// chunks, on the same snapshot. The scrollback limit is process-global, so
    /// run it alone by name.
    #[test]
    #[ignore = "measurement: run alone with --release --ignored --nocapture"]
    fn benchmark_find_newline_capable_patterns() {
        use crate::terminal::grid::set_scrollback_limit;
        use std::time::{Duration, Instant};

        fn best_of_5<T>(mut f: impl FnMut() -> T) -> Duration {
            (0..5).map(|_| { let t = Instant::now(); std::hint::black_box(f()); t.elapsed() }).min().unwrap()
        }
        const COLS: usize = 160;
        for limit in [10_000_000usize, 100_000_000] {
            for name in ["ASCII log", "non-ASCII log", "non-ASCII, one unbroken line"] {
                set_scrollback_limit(Some(limit));
                let mut g = Grid::new(COLS, 50);
                let mut parser = vte::Parser::new();
                for i in 0..limit / (COLS * std::mem::size_of::<crate::terminal::grid::Cell>()) + 100 {
                    let line = match name {
                        "ASCII log" => format!("Log line {i:08} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL path=/usr/lib/libfoo.so.{}\r\n", i % 1000, i % 7),
                        "non-ASCII log" => format!("Dòng nhật ký {i:08} thời gian 2026-10-29 mã lỗi=ERR_{:04} trạng thái=nghiêm trọng đường dẫn=/usr/lib/libfoo.so.{}\r\n", i % 1000, i % 7),
                        // One `\s`, at the end, so the cap never stops the scan: the worst case.
                        _ => "ơ".repeat(COLS),
                    };
                    parser.advance(&mut g, line.as_bytes());
                }
                set_scrollback_limit(None);
                let snapshot = g.search_text();
                eprintln!("limit {limit} B, {name}: {} B of text", snapshot.text.len());
                for pattern in ["\\s", "\\W", "\\D", "[^a]", "(?s)."] {
                    let re = Regex::new(pattern).unwrap();
                    let (before, after) = (best_of_5(|| snapshot.find_full(&re)), best_of_5(|| snapshot.find(&re)));
                    let found = snapshot.find(&re);
                    assert_eq!(found, snapshot.find_full(&re));
                    eprintln!("  {pattern:<6} full {before:>10.1?} | chunked {after:>10.1?} | {} matches", found.len());
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn ascii_snapshot_mapping_is_sparse() {
    let mut grid = crate::terminal::grid::Grid::new(160, 24);
    let mut parser = vte::Parser::new();
    let line = format!("{}\r\n", "x".repeat(160));
    for _ in 0..5024 {
        parser.advance(&mut grid, line.as_bytes());
    }
    let snapshot = grid.search_text();
    assert!(snapshot.columns.len() <= snapshot.rows.len() * 2);
    let re = Regex::new("x").unwrap();
    assert_eq!(snapshot.find(&re).len(), MAX_MATCHES);
}

#[cfg(test)]
#[test]
fn search_snapshot_is_reused_and_close_releases_buffers() {
    let mut grid = crate::terminal::grid::Grid::new(80, 24);
    let mut parser = vte::Parser::new();
    parser.advance(&mut grid, b"hello \xe7\x95\x8c");
    let snapshot = grid.search_text();
    let expected = snapshot.text.clone();
    let mut reused = None;
    assert_eq!(crate::test_alloc::allocations(|| { reused = Some(grid.search_text_reusing(snapshot)); }), 0);
    assert_eq!(reused.as_ref().unwrap().text, expected);
    let mut bar = SearchBar::new();
    bar.snapshot = reused;
    bar.close();
    assert!(bar.snapshot.is_none());
    let snapshot = SearchText { text: String::with_capacity(4 * 1024 * 1024 + 1), ..SearchText::default() };
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(snapshot);
    assert!(bar.snapshot.is_some(), "an open box keeps a snapshot under the retention cap");
    bar.close();
    assert!(bar.snapshot.is_none());
}

#[test]
fn keep_snapshot_drops_one_over_the_retention_cap() {
    let mut bar = SearchBar::new();
    bar.open();
    // Filled, not just reserved: spare capacity is released before the cap check.
    let over = SearchText { text: "x".repeat(MAX_RETAINED_BYTES + 1), ..SearchText::default() };
    assert!(over.retained_bytes() > MAX_RETAINED_BYTES);
    bar.keep_snapshot(over);
    assert!(bar.snapshot.is_none(), "over the cap the next run rebuilds");
    // Rows and columns count too, at their element sizes.
    let columns = SearchText { columns: vec![(0, 0, 0); MAX_RETAINED_BYTES / 24 + 1], ..SearchText::default() };
    bar.keep_snapshot(columns);
    assert!(bar.snapshot.is_none(), "column entries count towards the cap");
    let rows = SearchText { rows: vec![(0, 0); MAX_RETAINED_BYTES / 16 + 1], ..SearchText::default() };
    bar.keep_snapshot(rows);
    assert!(bar.snapshot.is_none(), "row entries count towards the cap");
    let under = SearchText { text: "x".repeat(MAX_RETAINED_BYTES), ..SearchText::default() };
    bar.keep_snapshot(under);
    assert!(bar.snapshot.is_some(), "exactly at the cap is kept");
}

#[test]
fn keep_snapshot_releases_capacity_left_by_a_larger_build() {
    let mut bar = SearchBar::new();
    bar.open();
    let mut text = String::with_capacity(8 * 1024 * 1024);
    text.push_str("abc");
    let snapshot = SearchText { text, rows: Vec::with_capacity(100_000), columns: Vec::with_capacity(100_000), ..SearchText::default() };
    bar.keep_snapshot(snapshot);
    let kept = bar.snapshot.as_ref().expect("kept");
    assert_eq!(kept.text, "abc");
    assert!(kept.retained_bytes() < 64 * 1024, "capacity shrunk, got {}", kept.retained_bytes());
    // Ordinary growth slack (at most 2x) stays put: no realloc per keystroke.
    let mut text = String::with_capacity(2000);
    text.push_str(&"x".repeat(1100));
    let capacity = text.capacity();
    bar.keep_snapshot(SearchText { text, ..SearchText::default() });
    assert_eq!(bar.snapshot.as_ref().unwrap().text.capacity(), capacity);
}

#[test]
fn keep_snapshot_shrinks_only_past_twice_the_length_plus_the_floor() {
    const LEN: usize = 10_000;
    // Spelled out, not derived from the constant, so a changed floor fails here.
    let boundary = 2 * LEN + 4096;
    let capacities_after_keep = |capacity: usize| {
        let mut text = String::with_capacity(capacity);
        text.push_str(&"x".repeat(LEN));
        let (mut rows, mut columns) = (Vec::with_capacity(capacity), Vec::with_capacity(capacity));
        rows.resize(LEN, (0, 0));
        columns.resize(LEN, (0, 0, 0));
        assert_eq!([text.capacity(), rows.capacity(), columns.capacity()], [capacity; 3], "precondition: exact capacities");
        let mut bar = SearchBar::new();
        bar.open();
        bar.keep_snapshot(SearchText { text, rows, columns, ..SearchText::default() });
        let kept = bar.snapshot.unwrap();
        [kept.text.capacity(), kept.rows.capacity(), kept.columns.capacity()]
    };
    assert_eq!(capacities_after_keep(boundary), [boundary; 3], "at the boundary the slack stays");
    // Shrunk to the length, then given the usual headroom of half of it.
    assert_eq!(capacities_after_keep(boundary + 1), [LEN + LEN / 2; 3], "one past it is released");
}

/// A grid whose eight-row scrollback ring is full, and the count of lines fed.
#[cfg(test)]
fn evicting_grid() -> (crate::terminal::grid::Grid, vte::Parser, usize) {
    let mut g = crate::terminal::grid::Grid::with_small_scrollback(10, 3, 8);
    let mut p = vte::Parser::new();
    let mut n = 0;
    while g.history_rows() < 8 {
        p.advance(&mut g, format!("s{n}\r\n").as_bytes());
        n += 1;
    }
    (g, p, n)
}

#[cfg(test)]
#[test]
fn keep_snapshot_compacts_once_the_dead_prefix_reaches_half() {
    let (mut g, mut p, mut n) = evicting_grid();
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(g.search_text());
    let mut snapshot = bar.snapshot.take().unwrap();
    let (mut lazy, mut compacted) = (0, 0);
    for _ in 0..12 {
        p.advance(&mut g, format!("s{n}\r\n").as_bytes());
        n += 1;
        snapshot = g.search_text_reusing(snapshot);
        let due = snapshot.should_compact();
        bar.keep_snapshot(snapshot);
        snapshot = bar.snapshot.take().unwrap();
        let live = snapshot.text.len() - snapshot.dead.text;
        if due {
            assert_eq!(snapshot.dead, DeadPrefix::default(), "compacted when the prefix reached half");
            compacted += 1;
        } else {
            assert!(snapshot.dead.text > 0 && snapshot.dead.text * 2 < live, "left lazy below half: {:?} of {live}", snapshot.dead);
            lazy += 1;
        }
        let fresh = g.search_text();
        assert_eq!(snapshot.live(), fresh.live());
        for pattern in ["s", "^s1"] {
            let re = Regex::new(pattern).unwrap();
            assert_eq!(snapshot.find(&re), fresh.find(&re), "{pattern}");
        }
    }
    assert!(lazy > 0 && compacted > 0, "lazy {lazy}, compacted {compacted}");
}

#[cfg(test)]
#[test]
fn compacted_snapshot_keeps_reusing() {
    let (mut g, mut p, mut n) = evicting_grid();
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(g.search_text());
    let mut snapshot = bar.snapshot.take().unwrap();
    while snapshot.dead.text == 0 || !snapshot.should_compact() {
        p.advance(&mut g, format!("s{n}\r\n").as_bytes());
        n += 1;
        snapshot = g.search_text_reusing(snapshot);
        assert!(n < 100, "never became due");
    }
    bar.keep_snapshot(snapshot);
    let snapshot = bar.snapshot.take().unwrap();
    assert_eq!(snapshot.dead, DeadPrefix::default());
    let first = snapshot.history.unwrap().first;
    p.advance(&mut g, format!("s{n}\r\n").as_bytes());
    let snapshot = g.search_text_reusing(snapshot);
    assert_eq!(snapshot.history.unwrap().first, first + 1, "takes the drop path, not a rebuild");
    assert!(snapshot.dead.text > 0);
    assert_eq!(snapshot.live(), g.search_text().live());
}

#[cfg(test)]
#[test]
fn compaction_does_not_allocate() {
    let (mut g, mut p, n) = evicting_grid();
    let mut snapshot = g.search_text();
    p.advance(&mut g, format!("s{n}\r\n").as_bytes());
    snapshot = g.search_text_reusing(snapshot);
    assert!(snapshot.dead.text > 0);
    let expected = snapshot.live();
    assert_eq!(crate::test_alloc::allocations(|| snapshot.compact()), 0);
    assert_eq!(snapshot.dead, DeadPrefix::default());
    assert_eq!(snapshot.live(), expected);
}

/// Grid, parser and line counter for a full eight-row ring, with a snapshot
/// that has already been through `keep_snapshot` once.
#[cfg(test)]
fn kept_snapshot_on_evicting_grid() -> (crate::terminal::grid::Grid, vte::Parser, usize, SearchBar, SearchText) {
    let (g, p, n) = evicting_grid();
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(g.search_text());
    let snapshot = bar.snapshot.take().unwrap();
    (g, p, n, bar, snapshot)
}

#[cfg(test)]
#[test]
fn keep_snapshot_compacts_instead_of_dropping_over_the_cap() {
    let mut bar = SearchBar::new();
    bar.open();
    // Over the cap through capacity (dead prefix plus slack), with the dead prefix
    // below half the live text and spare room left, so only the cap rule compacts.
    let dead_text = 10 * 1024 * 1024;
    let mut text = String::with_capacity(MAX_RETAINED_BYTES + 1);
    text.push_str(&"x".repeat(dead_text + 30 * 1024 * 1024));
    let (mut rows, mut columns) = (Vec::with_capacity(16), Vec::with_capacity(16));
    rows.extend([(0, 0), (dead_text, 1)]);
    columns.extend([(0, 0, 1), (dead_text, 0, 1)]);
    let snapshot = SearchText {
        text,
        rows,
        columns,
        dead: DeadPrefix { text: dead_text, rows: 1, columns: 1 },
        ..SearchText::default()
    };
    assert!(snapshot.retained_bytes() > MAX_RETAINED_BYTES);
    let expected = snapshot.live();
    bar.keep_snapshot(snapshot);
    let kept = bar.snapshot.as_ref().expect("compacting brings it under the cap, so it is kept");
    assert_eq!(kept.dead, DeadPrefix::default());
    assert_eq!(kept.live(), expected);
}

#[cfg(test)]
#[test]
fn keep_snapshot_compacts_when_a_buffer_runs_out_of_spare() {
    let mut bar = SearchBar::new();
    bar.open();
    // Dead is below half the live text, but the text has no spare room for it.
    let mut text = String::with_capacity(1000);
    text.push_str(&"d".repeat(100));
    text.push_str(&"l".repeat(900));
    assert_eq!(text.capacity(), 1000);
    let (mut rows, mut columns) = (Vec::with_capacity(16), Vec::with_capacity(16));
    rows.extend([(0, 0), (100, 1)]);
    columns.extend([(0, 0, 1), (100, 0, 1)]);
    let snapshot = SearchText {
        text,
        rows,
        columns,
        dead: DeadPrefix { text: 100, rows: 1, columns: 1 },
        ..SearchText::default()
    };
    assert!(snapshot.dead.text * 2 < snapshot.text.len() - snapshot.dead.text, "precondition: below half");
    let expected = snapshot.live();
    bar.keep_snapshot(snapshot);
    let kept = bar.snapshot.as_ref().unwrap();
    assert_eq!(kept.dead, DeadPrefix::default(), "spare (0) is below the dead bytes (100)");
    assert_eq!(kept.live(), expected);
}

#[cfg(test)]
#[test]
fn kept_snapshot_reuses_without_allocating_after_eviction() {
    let (mut g, mut p, mut n, mut bar, mut snapshot) = kept_snapshot_on_evicting_grid();
    let mut compactions = 0;
    for _ in 0..40 {
        p.advance(&mut g, format!("s{n}\r\n").as_bytes());
        n += 1;
        let mut reused = None;
        assert_eq!(
            crate::test_alloc::allocations(|| reused = Some(g.search_text_reusing(std::mem::take(&mut snapshot)))),
            0,
            "refresh {n} must not grow a buffer under the lock",
        );
        let reused = reused.unwrap();
        let was_dead = reused.dead != DeadPrefix::default();
        bar.keep_snapshot(reused);
        snapshot = bar.snapshot.take().unwrap();
        compactions += usize::from(was_dead && snapshot.dead == DeadPrefix::default());
        assert_eq!(snapshot.live(), g.search_text().live());
    }
    assert!(compactions > 0, "the run covers compaction too");
}

#[cfg(test)]
#[test]
fn find_on_a_snapshot_with_a_dead_prefix_matches_a_fresh_build() {
    let mut g = crate::terminal::grid::Grid::new(30, 5);
    let mut p = vte::Parser::new();
    fn feed_rows(g: &mut crate::terminal::grid::Grid, p: &mut vte::Parser, from: usize, to: usize) {
        let mut text = String::new();
        for i in from..to {
            text.push_str(&format!("row {i} ab 日本 e\u{301} x{}\r\n", i % 7));
        }
        p.advance(g, text.as_bytes());
    }
    // Enough rows to fill the default scrollback, so later rows evict the oldest.
    feed_rows(&mut g, &mut p, 0, 60_000);
    // One logical line longer than a 64 KiB chunk, soft-wrapped across rows.
    p.advance(&mut g, format!("{}\r\n", "q1 ".repeat(25_000)).as_bytes());
    let mut snapshot = g.search_text();
    // Evict some of the oldest lines incrementally, so the snapshot carries a dead prefix.
    feed_rows(&mut g, &mut p, 60_000, 60_300);
    snapshot = g.search_text_reusing(snapshot);
    assert!(snapshot.dead.text > 0, "precondition: lazy path ran");
    let fresh = g.search_text();
    assert!(snapshot.text.len() - snapshot.dead.text > 64 * 1024, "precondition: more than a chunk");
    assert!(snapshot.text[snapshot.dead.text..].split('\n').any(|l| l.len() > 64 * 1024), "precondition: a line over one chunk");
    assert_eq!(snapshot.live(), fresh.live());
    for pattern in [".", "\\w+", "^row", "x3$", "日本", "q1", "absent", "\\s", "\\n", "[\\s\\S]{3}"] {
        let re = Regex::new(pattern).unwrap();
        assert_eq!(snapshot.find(&re), fresh.find(&re), "pattern={pattern:?}");
    }
}

/// With a snapshot well past `SPARE_CAPACITY_FLOOR`, the capacity must settle:
/// a target that grows with the dead prefix reallocates on nearly every keep
/// and is trimmed again after each compaction.
#[cfg(test)]
#[test]
fn keep_snapshot_does_not_reallocate_once_capacity_has_settled() {
    // Long lines: ~54 KB live in the 60 rows the ring holds.
    let mut g = crate::terminal::grid::Grid::with_small_scrollback(1000, 3, 57);
    let mut p = vte::Parser::new();
    let mut n = 0;
    let mut feed_line = |g: &mut crate::terminal::grid::Grid| {
        p.advance(g, format!("line {n:06} {}\r\n", "x".repeat(900)).as_bytes());
        n += 1;
    };
    while g.history_rows() < 57 {
        feed_line(&mut g);
    }
    let mut bar = SearchBar::new();
    bar.open();
    bar.keep_snapshot(g.search_text());
    // Two compactions let every buffer reach its settled capacity; the next
    // hundred are the steady state.
    let (mut keeps, mut compactions) = ([0usize; 2], 0);
    let (mut keep_allocations, mut refresh_allocations) = ([0usize; 2], [0usize; 2]);
    while compactions < 102 {
        let phase = usize::from(compactions >= 2);
        feed_line(&mut g);
        let snapshot = bar.snapshot.take().unwrap();
        let mut reused = None;
        refresh_allocations[phase] += crate::test_alloc::allocations(|| reused = Some(g.search_text_reusing(snapshot)));
        let reused = reused.unwrap();
        let was_dead = reused.dead != DeadPrefix::default();
        keep_allocations[phase] += crate::test_alloc::allocations(|| bar.keep_snapshot(reused));
        keeps[phase] += 1;
        assert!(keeps[phase] < 10_000, "never compacted");
        compactions += usize::from(was_dead && bar.snapshot.as_ref().unwrap().dead == DeadPrefix::default());
    }
    let live = bar.snapshot.as_ref().unwrap().text.len();
    assert!(live > 4 * SPARE_CAPACITY_FLOOR, "precondition: large enough to be trimmed, live {live}");
    assert_eq!(keep_allocations[1], 0, "steady state, {} keeps", keeps[1]);
    assert_eq!(refresh_allocations[1], 0, "steady state, under the grid lock");
}

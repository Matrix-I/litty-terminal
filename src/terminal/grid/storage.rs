//! Scrollback storage: one flat zero-initialized `Vec<Cell>` ring of
//! `cols * cap` cells, grown on demand up to `scrollback + rows` rows.
//! Full-screen scrolling is O(1) (advance `top`, clear one row), and a region
//! from the first row adds only the rows below it; nothing here allocates
//! except `grow_capacity`.

use super::*;

/// Default `scrollback-limit`, in bytes (Ghostty's default). A byte budget
/// keeps the cost of re-wrapping the scrollback independent of the width.
pub const SCROLLBACK_BYTES_DEFAULT: usize = 10_000_000;

/// Rows pushed since the last release that are worth another one, in bytes:
/// the call costs time for the whole ring, also where nothing was written.
const RELEASE_MIN_BYTES: usize = 256 * 1024;

/// Upper bound for a configured scrollback, whatever its byte size.
pub(super) const MAX_SCROLLBACK: usize = 1_000_000;

/// `scrollback-limit` in bytes (Ghostty semantics). Read when a terminal is
/// created or resized.
#[cfg(not(test))]
static SCROLLBACK_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(SCROLLBACK_BYTES_DEFAULT);

// Per thread in a test build: tests run in parallel, and one that changes the
// limit must not change it under the others.
#[cfg(test)]
thread_local! {
    static SCROLLBACK_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(SCROLLBACK_BYTES_DEFAULT) };
}

pub fn set_scrollback_limit(bytes: Option<usize>) {
    let bytes = bytes.unwrap_or(SCROLLBACK_BYTES_DEFAULT);
    #[cfg(not(test))]
    SCROLLBACK_BYTES.store(bytes, Ordering::Relaxed);
    #[cfg(test)]
    SCROLLBACK_BYTES.set(bytes);
}

/// Scrollback lines for a terminal `cols` wide.
pub(super) fn scrollback_lines(cols: usize) -> usize {
    #[cfg(not(test))]
    let bytes = SCROLLBACK_BYTES.load(Ordering::Relaxed);
    #[cfg(test)]
    let bytes = SCROLLBACK_BYTES.get();
    lines_for_bytes(bytes, cols)
}

pub(super) fn lines_for_bytes(bytes: usize, cols: usize) -> usize {
    (bytes / (cols.max(1) * std::mem::size_of::<Cell>())).min(MAX_SCROLLBACK)
}

/// The text of the lines `first..=last` moves by `n` lines, `up` or down, and
/// what leaves them is gone.
#[derive(Clone, Copy)]
struct RowShift {
    first: usize,
    last: usize,
    n: usize,
    up: bool,
}

impl RowShift {
    /// Where the text of line `l` is now, or `None` if it is gone.
    fn line(self, l: usize) -> Option<usize> {
        if l < self.first || l > self.last {
            Some(l)
        } else if self.up {
            (l >= self.first + self.n).then(|| l - self.n)
        } else {
            (l + self.n <= self.last).then(|| l + self.n)
        }
    }

    /// The first line that holds what is left of the text from line `l` on.
    fn start(self, l: usize) -> usize {
        if l < self.first || l > self.last {
            l
        } else if self.up {
            l.saturating_sub(self.n).max(self.first)
        } else {
            (l + self.n).min(self.last + 1)
        }
    }

    /// The same for the text in front of line `end`: the line behind it.
    fn end(self, end: usize) -> usize {
        if end <= self.first || end > self.last + 1 {
            end
        } else if self.up {
            end.saturating_sub(self.n).max(self.first)
        } else {
            (end + self.n).min(self.last + 1)
        }
    }

    /// What is left of the selected text, `None` if nothing is.
    fn range(self, sel: Selection, last_col: usize) -> Option<Selection> {
        let (from, to) = sel.ordered();
        let (start, end) = (self.start(from.0), self.end(to.0 + 1));
        if end <= start {
            return None;
        }
        let start = (start, if self.line(from.0).is_some() { from.1 } else { 0 });
        let end = (end - 1, if self.line(to.0).is_some() { to.1 } else { last_col });
        Some(if sel.start <= sel.end { Selection { start, end } } else { Selection { start: end, end: start } })
    }
}

impl Grid {
    // ------------------------------------------------------------------
    // Row addressing
    // ------------------------------------------------------------------


    #[inline]
    pub(super) fn row_start(&self, r: usize) -> usize {
        if self.alt_active {
            ((self.alt_top + r) % self.rows) * self.cols
        } else {
            ((self.top + r) % self.cap) * self.cols
        }
    }

    #[inline]
    pub(super) fn buf_mut(&mut self) -> &mut [Cell] {
        if self.alt_active {
            &mut self.alt
        } else {
            &mut self.cells
        }
    }

    #[inline]
    pub(super) fn row_mut(&mut self, r: usize) -> &mut [Cell] {
        let s = self.row_start(r);
        let c = self.cols;
        &mut self.buf_mut()[s..s + c]
    }

    /// Row `r` of what should be on screen, accounting for scrollback viewing.
    #[inline]
    pub fn display_row(&self, r: usize) -> &[Cell] {
        if self.alt_active {
            let s = self.row_start(r);
            &self.alt[s..s + self.cols]
        } else {
            let p = (self.top + self.cap - self.display_offset + r) % self.cap;
            let s = p * self.cols;
            &self.cells[s..s + self.cols]
        }
    }

    /// Whether [`Grid::display_row`] `r` changed since `dirty` was cleared: the
    /// bits are rows of the live screen, below the scrollback in view. Moving
    /// the view sets `all_dirty`, so the bits always fit the current offset.
    #[inline]
    pub fn display_row_dirty(&self, r: usize) -> bool {
        let scrolled = if self.alt_active { 0 } else { self.display_offset };
        r.checked_sub(scrolled).is_some_and(|live| self.dirty.get(live))
    }

    /// Cursor position in screen coordinates, if it should be drawn.
    /// Absolute line number of visible row `r`.
    #[inline]
    pub(super) fn abs_line(&self, r: usize) -> usize {
        if self.alt_active {
            self.lines_pushed + r
        } else {
            self.lines_pushed + r - self.display_offset
        }
    }

    /// Cells of absolute line `l`, if it is still in scrollback or on screen.
    pub(super) fn line_cells(&self, l: usize) -> Option<&[Cell]> {
        let c = self.cols;
        if self.alt_active {
            let r = l.checked_sub(self.lines_pushed).filter(|&r| r < self.rows)?;
            let s = self.row_start(r);
            return Some(&self.alt[s..s + c]);
        }
        let i = l.checked_sub(self.lines_pushed - self.history).filter(|&i| i < self.history + self.rows)?;
        let p = (self.top + self.cap - self.history + i) % self.cap;
        Some(&self.cells[p * c..(p + 1) * c])
    }

    /// Whether absolute line `l` soft-wraps onto the next line.
    pub(super) fn line_wrapped(&self, l: usize) -> bool {
        if self.alt_active {
            return false;
        }
        l.checked_sub(self.lines_pushed - self.history)
            .filter(|&i| i < self.history + self.rows)
            .is_some_and(|i| self.wrapped[(self.top + self.cap - self.history + i) % self.cap])
    }

    #[inline]
    pub(super) fn set_wrapped(&mut self, r: usize, on: bool) {
        if !self.alt_active {
            let p = (self.top + r) % self.cap;
            self.wrapped[p] = on;
        }
    }

    pub(super) fn clear_cols(&mut self, r: usize, c0: usize, c1: usize) {
        let b = self.blank();
        let c1 = c1.min(self.cols);
        if c0 < c1 {
            let had_extra = self.extras.len() > 1
                && self.row_mut(r)[c0..c1]
                    .iter()
                    .any(|c| ((c.fg & FG_EXTRA) | (c.bg & BG_EXTRA)) != 0);
            if had_extra {
                self.extras_dirty = true;
            }
            self.row_mut(r)[c0..c1].fill(b);
        }
        if c1 == self.cols {
            // The wrap marker lives in the last column; erasing it ends the wrap.
            self.set_wrapped(r, false);
        }
        self.mark(r);
    }

    pub(super) fn clear_rows(&mut self, r0: usize, r1: usize) {
        for r in r0..r1.min(self.rows) {
            self.clear_cols(r, 0, self.cols);
        }
    }

    pub(super) fn copy_row(&mut self, src: usize, dst: usize) {
        #[cfg(test)]
        crate::test_cost::charge(1);
        let s = self.row_start(src);
        let d = self.row_start(dst);
        let c = self.cols;
        let check_extras = self.extras.len() > 1;
        let had_extra = check_extras && {
            let buf = self.buf_mut();
            buf[d..d + c].iter().any(|cell| ((cell.fg & FG_EXTRA) | (cell.bg & BG_EXTRA)) != 0)
        };
        if had_extra {
            self.extras_dirty = true;
        }
        self.buf_mut().copy_within(s..s + c, d);
        if !self.alt_active {
            self.wrapped[d / c] = self.wrapped[s / c];
        }
        self.mark(dst);
    }

    pub(super) fn grow_capacity(&mut self) {
        let max_cap = self.scrollback + self.rows;
        if self.cap >= max_cap {
            return;
        }
        let new_cap = (self.cap * 4).max(512).min(max_cap);
        let mut new_cells = bytemuck::zeroed_vec::<Cell>(self.cols * new_cap);
        let mut new_wrapped = vec![false; new_cap];
        let n_lines = self.history + self.rows;
        let w = self.cols;
        for i in 0..n_lines {
            let op = (self.top + self.cap - self.history + i) % self.cap;
            let src = op * self.cols;
            new_cells[i * self.cols..i * self.cols + w].copy_from_slice(&self.cells[src..src + w]);
            new_wrapped[i] = self.wrapped[op];
        }
        self.cells = new_cells;
        self.wrapped = new_wrapped;
        self.cap = new_cap;
        self.top = self.history;
    }

    /// Rotate the whole alternate screen by `n` rows (up when `up`) and clear
    /// the `n` rows that come into view: O(n × cols) instead of moving every row.
    fn rotate_alt(&mut self, n: usize, up: bool) {
        let rows = self.rows;
        if up {
            self.alt_top = (self.alt_top + n) % rows;
            self.clear_rows(rows - n, rows);
        } else {
            self.alt_top = (self.alt_top + rows - n) % rows;
            self.clear_rows(0, n);
        }
        self.all_dirty = true;
    }

    /// Put the rows below the region `0..=b` back where they were, after a
    /// scroll by `n` turned the whole ring to move that region's rows into the
    /// scrollback. Their absolute lines grew by `n`: what is tied to them
    /// follows, and what is tied to the region's lines already fits.
    fn put_back_rows_below(&mut self, b: usize, n: usize) {
        let c = self.cols;
        for r in (b + 1..self.rows).rev() {
            #[cfg(test)]
            crate::test_cost::charge(1);
            let (s, d) = (self.row_start(r - n), self.row_start(r));
            self.cells.copy_within(s..s + c, d);
            self.wrapped[d / c] = self.wrapped[s / c];
        }
        // These hold copies of the rows just moved, or are blank already: no
        // cell is lost, so `extras_dirty` stays as it is.
        let blank = self.blank();
        for r in b + 1 - n..=b {
            self.row_mut(r).fill(blank);
            self.set_wrapped(r, false);
        }

        let below = self.lines_pushed - n + b + 1;
        // As if `n` lines were inserted in front of them: none of theirs is lost.
        let shift = RowShift { first: below, last: self.lines_pushed + self.rows - 1, n, up: false };
        for p in self.graphics.placements.iter_mut().filter(|p| !p.alt) {
            p.line = shift.start(p.line);
        }
        self.follow_rows(shift);
    }

    /// The text of some lines of the screen moved: move what is tied to them,
    /// and drop what is tied to lines that are gone. Images are moved by their
    /// own scrolls, which clip them.
    fn follow_rows(&mut self, shift: RowShift) {
        // Prompt marks belong to the main screen, which does not move while the
        // alternate one does.
        if !self.alt_active {
            // A mark wholly in the scrollback never moves again: pass over the
            // ones in front. The last one can still be given its output.
            let history_end = shift.first.min(self.lines_pushed);
            while self.settled_prompts + 1 < self.prompts.len() && self.prompts[self.settled_prompts].lies_before(history_end) {
                self.settled_prompts += 1;
            }
            let mut gone = false;
            for p in &mut self.prompts[self.settled_prompts..] {
                #[cfg(test)]
                crate::test_cost::charge(1);
                let Some(line) = shift.line(p.prompt) else {
                    p.prompt = usize::MAX;
                    gone = true;
                    continue;
                };
                p.prompt = line;
                if let Some((start, end)) = &mut p.output {
                    *start = shift.start(*start);
                    *end = end.map(|end| shift.end(end).max(*start));
                }
            }
            if gone {
                self.prompts.retain(|p| p.prompt != usize::MAX);
                self.settled_prompts = self.settled_prompts.min(self.prompts.len().saturating_sub(1));
            }
            if let Some((line, col)) = self.prompt_input_mark {
                self.prompt_input_mark = shift.line(line).map(|line| (line, col));
            }
        }
        let last_col = self.cols - 1;
        self.selection = self.selection.and_then(|s| shift.range(s, last_col));
        let first_hit = self.search_matches.partition_point(|m| m.end.0 < shift.first);
        for m in &mut self.search_matches[first_hit..] {
            // A match whose text is gone keeps its place in the list, so that
            // the focused one stays focused, on a column that no cell has.
            let gone = if shift.up { shift.first } else { shift.last };
            *m = shift.range(*m, last_col).unwrap_or(Selection { start: (gone, usize::MAX), end: (gone, usize::MAX) });
        }
    }

    /// Scroll rows `t..=b` up by `n`. When the region starts at the first row
    /// of the main screen and `to_history` is set, the rows go to the
    /// scrollback: an O(1) ring rotation, plus moving the rows below the region.
    /// The whole alternate screen rotates in place.
    pub(super) fn scroll_up_in(&mut self, t: usize, b: usize, n: usize, to_history: bool) {
        if t > b || b >= self.rows {
            return;
        }
        let n = n.min(b - t + 1);
        if n == 0 {
            return;
        }
        if to_history && !self.alt_active && t == 0 {
            for _ in 0..n {
                if self.history + self.rows >= self.cap && self.cap < self.scrollback + self.rows {
                    self.grow_capacity();
                }
                // A rows-only resize keeps the ring, so it may hold more rows than
                // the scrollback limit allows.
                let max_history = (self.cap - self.rows).min(self.scrollback);
                if self.history == max_history {
                    let evicted_row = (self.top + self.cap - self.history) % self.cap;
                    let start = evicted_row * self.cols;
                    let end = start + self.cols;
                    if !self.graphics.virtuals.is_empty() && self.cells[start..end].iter().any(|c| c.codepoint & PH_FLAG != 0) {
                        self.virtual_scan_due = true;
                    }
                    if self.clusters.texts.len() >= 4096 && self.cells[start..end].iter().any(|c| c.codepoint & (CLUSTER_FLAG | PH_FLAG) == CLUSTER_FLAG) {
                        self.clusters.evictions = self.clusters.evictions.saturating_add(1);
                    }
                    if self.extras.len() > 1 && self.cells[start..end].iter().any(|c| ((c.fg & FG_EXTRA) | (c.bg & BG_EXTRA)) != 0) {
                        self.extras_dirty = true;
                    }
                }
                self.top = (self.top + 1) % self.cap;
                self.lines_pushed += 1;
                if self.history < max_history {
                    self.history += 1;
                }
                self.clear_cols(self.rows - 1, 0, self.cols);
            }
            if b < self.rows - 1 {
                self.put_back_rows_below(b, n);
            }
            if self.display_offset > 0 {
                // Keep the user's scrolled-back view anchored on the same lines.
                self.display_offset = (self.display_offset + n).min(self.history);
            }
            if !self.graphics.placements.is_empty() {
                self.graphics.prune(self.lines_pushed - self.history);
            }
            // The scan reads the whole history, so at most one runs per
            // history's worth of rows. A dead placement lives that much
            // longer; the store's limits bound what it holds meanwhile.
            if self.virtual_scan_due && self.lines_pushed >= self.virtual_scan_after {
                self.virtual_scan_due = false;
                self.virtual_scan_after = self.lines_pushed + self.history.max(self.rows);
                self.prune_dead_virtuals();
            }
            // Amortize a history scan across a history-sized batch, even when
            // every interned cluster is still live. MAX_CLUSTERS also triggers
            // demand collection so dead IDs never permanently exhaust the pool.
            if self.clusters.evictions >= self.history.max(self.rows).max(256) {
                self.gc_clusters();
            }
            self.all_dirty = true;
        } else {
            if self.alt_active && t == 0 && b == self.rows - 1 {
                self.rotate_alt(n, true);
            } else {
                for r in t..(b + 1 - n) {
                    self.copy_row(r + n, r);
                }
                self.clear_rows(b + 1 - n, b + 1);
            }
            self.follow_rows(RowShift { first: self.lines_pushed + t, last: self.lines_pushed + b, n, up: true });
            if !self.graphics.placements.is_empty() {
                self.graphics.scroll_up(self.lines_pushed + t, self.lines_pushed + b, n, self.alt_active);
            }
        }
    }

    pub(super) fn scroll_down_in(&mut self, t: usize, b: usize, n: usize) {
        if t > b || b >= self.rows {
            return;
        }
        let n = n.min(b - t + 1);
        if self.alt_active && t == 0 && b == self.rows - 1 {
            self.rotate_alt(n, false);
        } else {
            for r in (t + n..=b).rev() {
                self.copy_row(r - n, r);
            }
            self.clear_rows(t, t + n);
        }
        self.follow_rows(RowShift { first: self.lines_pushed + t, last: self.lines_pushed + b, n, up: false });
        if !self.graphics.placements.is_empty() {
            self.graphics.scroll_down(self.lines_pushed + t, self.lines_pushed + b, n, self.alt_active);
        }
    }

    /// ED 3 (`CSI 3 J`): drop the scrollback and keep the screen.
    pub(super) fn erase_scrollback(&mut self) {
        self.scrollback_epoch = self.scrollback_epoch.wrapping_add(1);
        // Without scrollback no image can be in it, and no cell to lose.
        if self.history > 0 {
            self.graphics.prune(self.lines_pushed);
            // Not worth reading the rows for. The next search reads all rows
            // left, whatever `extras_scan_debt` says: none is older than the
            // last one's.
            self.extras_dirty = true;
        }
        self.history = 0;
        self.display_offset = 0;
        self.scroll_fraction = 0.0;
        self.release_scrollback_pages();
        self.all_dirty = true;
    }

    /// Release physical OS pages backing scrollback rows outside the visible screen
    /// (`top .. top + rows` in the ring) using `madvise` (`MADV_FREE` on macOS,
    /// `MADV_DONTNEED` on Linux) so clearing scrollback immediately frees dirty RAM
    /// without reallocating `self.cells`. A few rows written since the last time
    /// are left for the next.
    pub(super) fn release_scrollback_pages(&mut self) {
        if self.cols == 0 || self.cap <= self.rows || self.cells.is_empty() {
            return;
        }
        let written = (self.lines_pushed - self.pages_released_at) * self.cols * std::mem::size_of::<Cell>();
        if written < RELEASE_MIN_BYTES {
            return;
        }
        self.pages_released_at = self.lines_pushed;
        #[cfg(test)]
        {
            self.page_releases += 1;
        }
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 {
            return;
        }
        let page = page_size as usize;
        let base = self.cells.as_mut_ptr() as usize;
        let cell_bytes = std::mem::size_of::<Cell>();
        let row_bytes = self.cols * cell_bytes;

        let advise_range = |start_row: usize, end_row: usize| {
            if start_row >= end_row {
                return;
            }
            let raw_start = base + start_row * row_bytes;
            let raw_end = base + end_row * row_bytes;
            let aligned_start = (raw_start + page - 1) & !(page - 1);
            let aligned_end = raw_end & !(page - 1);
            if aligned_start < aligned_end {
                #[cfg(target_os = "macos")]
                let advice = libc::MADV_FREE;
                #[cfg(not(target_os = "macos"))]
                let advice = libc::MADV_DONTNEED;
                // SAFETY: `[aligned_start, aligned_end)` is page-aligned and strictly within
                // `self.cells`'s heap allocation outside the active visible rows.
                unsafe {
                    let _ = libc::madvise(aligned_start as *mut libc::c_void, aligned_end - aligned_start, advice);
                }
            }
        };

        if self.top + self.rows <= self.cap {
            advise_range(0, self.top);
            advise_range(self.top + self.rows, self.cap);
        } else {
            let wrap_end = (self.top + self.rows) - self.cap;
            advise_range(wrap_end, self.top);
        }
    }
}

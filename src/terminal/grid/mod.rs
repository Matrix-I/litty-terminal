//! Compact 12-byte cells, a zero-allocation ring buffer with scrollback, and the
//! `vte::Perform` implementation that turns the PTY byte stream into grid state.
//!
//! Memory layout: the whole scrollback + screen lives in one flat `Vec<Cell>`
//! (`cols * (scrollback + rows)`), allocated with `alloc_zeroed` so the OS only
//! commits pages once history actually reaches them. Scrolling the full screen
//! is O(1): bump `top` and clear one row in place. Nothing is allocated while
//! printing or scrolling; allocation only happens on window resize.

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use vte::Params;

pub mod cell;
pub mod perform;
pub mod prompt;
pub mod selection;
pub mod simd;

#[cfg(test)]
mod perf_probe;
#[cfg(test)]
mod ascii_run_tests;
#[cfg(test)]
mod fuzz_tests;

mod colors;
mod clusters;
mod control;
mod images;
mod link_rows;
mod links;
mod modes;
mod resize;
mod storage;
mod viewport;
mod visual;
mod width;

pub use simd::BitSet;
pub use width::{char_width, is_wide_cp};
use width::is_pictographic;
pub use modes::{TerminalModes, set_grapheme_default};
use modes::GRAPHEME_DEFAULT;
use clusters::ClusterTable;
pub use storage::set_scrollback_limit;
use storage::scrollback_lines;

pub use colors::{color_scheme_is_dark, color_scheme_report, set_color_scheme_dark, set_default_colors, set_palette};
pub(crate) use images::{ImageCompletion, ImageJob};
use control::{DcsRequest, MAX_IMAGE_STRING, MAX_OSC_BYTES, STRING_CHECK_BYTES, STRING_TIMEOUT, parse_osc7_path, string_stalled};

pub use cell::*;
pub use prompt::*;
pub use selection::*;

use crate::terminal::search::{DeadPrefix, HistoryMark, SearchText};






pub struct Grid {
    osc_len: Option<usize>,
    osc_discard: bool,
    /// The `;` handed to vte in the current OSC string (see `osc_byte`).
    osc_separators: u8,
    osc_start: Option<std::time::Instant>,
    pub(crate) defer_images: bool,
    /// The PTY reader is gathering a program's redraw after a size change;
    /// a frame drawn now would show it half done.
    pub holding_redraw: bool,
    pub(crate) image_job: Option<ImageJob>,
    pub(crate) image_epoch: u64,
    /// AI bridge state (see `AiTrack`).
    pub ai: AiTrack,
    pub prompt_epoch: u64,
    pub last_exit: Option<i32>,
    pub cols: usize,
    pub rows: usize,
    /// Scrollback lines kept above the screen (`scrollback-limit`).
    scrollback: usize,
    /// Ring capacity in rows (at most `scrollback + rows`).
    cap: usize,
    /// Main screen + scrollback ring.
    cells: Vec<Cell>,
    /// Physical ring row of visible row 0.
    top: usize,
    /// Number of valid scrollback rows above `top`.
    history: usize,
    /// How many lines the user has scrolled back into history (0 = live).
    pub display_offset: usize,
    /// Fraction of a row clipped above the viewport during precise scrolling.
    pub scroll_fraction: f64,
    pub viewport_dirty: bool,

    /// Alternate screen (vim, less, htop...), no scrollback.
    alt: Vec<Cell>,
    /// Physical row of visible row 0 in `alt`: a full-screen scroll rotates
    /// it instead of moving every row.
    alt_top: usize,
    pub alt_active: bool,

    cur: Cursor,
    saved: Cursor,
    saved_main: Cursor,
    wrap_pending: bool,
    scroll_top: usize,
    scroll_bot: usize,

    /// Per physical main-screen row: the line continues on the next row (soft wrap).
    wrapped: Vec<bool>,
    /// Horizontal tab stops, one bit per column.
    tab_stops: BitSet,
    /// Lines ever pushed into scrollback; anchors absolute line numbers.
    lines_pushed: usize,
    /// A row with placeholder cells was evicted and the virtual placements
    /// have not been checked since.
    virtual_scan_due: bool,
    /// `lines_pushed` from which an eviction may scan for them again.
    virtual_scan_after: usize,

    /// DECSET / DECRST and keyboard protocol modes (reset together by RIS).
    pub modes: TerminalModes,

    /// Cell size in pixels, for XTWINOPS size reports.
    pub cell_px: (u16, u16),
    /// DCS request being collected (`DCS + q` XTGETTCAP or `DCS $ q` DECRQSS).
    dcs: Option<DcsRequest>,
    dcs_buf: Vec<u8>,
    dcs_start: Option<std::time::Instant>,
    /// Inline images (Kitty graphics protocol, Sixel).
    pub graphics: crate::terminal::graphics::Store,
    /// APC filter state in front of vte (which drops APC strings): 0 ground,
    /// 1 after ESC, 2 inside `ESC _`, 3 ESC inside it.
    apc_state: u8,
    /// The current APC was cancelled (see `discard_apc`): the rest of it is
    /// consumed and dropped.
    apc_discard: bool,
    apc_buf: Vec<u8>,
    apc_start: Option<std::time::Instant>,

    /// Window/tab title set via OSC 0 / OSC 2 (e.g. `user@host:~/dir` or running command).
    pub title: String,
    /// Set when the title or the reported working directory changes.
    pub title_changed: bool,
    /// Working directory reported by the shell via OSC 7 (`file://host/path`).
    pub reported_cwd: Option<String>,
    /// Text an application asked to place on the clipboard via OSC 52.
    pub clipboard_request: Option<String>,
    /// Desktop notification requested by OSC 9 / OSC 777 as `(title, body)`.
    pub notification: Option<(String, String)>,
    /// A BEL arrived since the UI last looked.
    pub bell: bool,
    /// OSC 9;4 progress as `(state, percent)`: 1 normal, 2 error, 3 indeterminate,
    /// 4 paused. `None` when no progress is shown.
    pub progress: Option<(u8, u8)>,
    /// OSC 22 mouse pointer shape (a CSS or X11 cursor name; empty = default).
    pub pointer_shape: String,
    /// OSC 133 prompts on the main screen, oldest first (at most `MAX_PROMPTS`).
    prompts: Vec<PromptMark>,
    /// OSC 133;B: absolute line and column where the command input starts.
    prompt_input_mark: Option<(usize, usize)>,
    /// How many of `prompts`, from the first on, a scroll no longer moves.
    settled_prompts: usize,

    /// Active mouse text selection (rows are absolute line numbers).
    selection: Option<Selection>,
    /// Find-in-terminal matches (absolute lines, top-to-bottom, non-overlapping).
    search_matches: Vec<Selection>,
    /// Index of the focused match in `search_matches`.
    search_current: Option<usize>,
    /// Bumped by every byte batch fed from the PTY; the find box re-runs when it changes.
    pub output_seq: u64,
    /// Bumped whenever scrollback lines are rewritten, renumbered or dropped in place (ED 3, clear, resize, alt switch); pushes and evictions keep it.
    pub(crate) scrollback_epoch: u64,

    /// Per visible row dirty flags, plus a "everything changed" shortcut.
    pub dirty: BitSet,
    pub all_dirty: bool,

    /// Bytes the terminal must send back to the shell (DSR, DA replies).
    pub response: Vec<u8>,

    /// Palette entries changed by OSC 4, as `rgb | 1` (0 = config palette). Empty
    /// until an application first sets one.
    palette_override: Vec<u32>,
    /// Recolors of the OSC 4 / 104 run being fed, not yet applied to the cells.
    /// `None` outside `feed_palette_run`.
    recolor_batch: Option<Vec<(u32, u32)>>,
    /// Default foreground, background and cursor colors set by OSC 10 / 11 / 12,
    /// as `rgb | 1` (0 = config default).
    color_override: [u32; 3],

    /// Hyperlinks and underline colors referenced by `Cell::extra` (index 0 is
    /// reserved for "none"). Slots no cell uses any more are reclaimed when full.
    extras: Vec<Option<CellExtra>>,
    /// `links::extra_hash` of each `extras` slot's content; meaningless for
    /// empty slots.
    extras_hash: [u32; 256],
    extras_dirty: bool,
    extras_full: bool,
    /// Per slot, the `cells` index where the last scan found it in use, or
    /// `NO_WITNESS`. Only a hint: a slot counts as used while that cell is live
    /// and still refers to it, so a stale entry just means a scan.
    extras_witness: [u32; 256],
    /// Per slot, `lines_pushed` when its extra was made: no line before that
    /// one uses it. A resize renumbers these with the lines.
    extras_since: [usize; 256],
    /// Scrollback cells the last full scan read, less what new extras paid off
    /// since, and `lines_pushed` at that scan (see `reclaim_extra_slot`).
    extras_scan_debt: usize,
    extras_scanned_at: usize,
    /// `lines_pushed` at the last scan, full or not: the next one reads the
    /// rows on screen then and all newer ones.
    extras_searched_at: usize,
    /// `lines_pushed` when the unused pages of the ring were last given back:
    /// only rows pushed since then can hold more of them. 0 after a resize.
    pages_released_at: usize,
    /// Times that was done; tests bound it.
    #[cfg(test)]
    page_releases: usize,
    /// Times `collect_extras` walked the cells; tests bound it.
    #[cfg(test)]
    extras_full_scans: usize,
    /// Grapheme cluster table (see `ClusterTable`).
    clusters: ClusterTable,
    /// The last character joined a ZWJ to a cluster: a pictograph after it joins too.
    joiner: bool,
    /// True when the vte parser is known to be in its ground state with no
    /// partial UTF-8 pending (vte does not expose this). Set by the dispatch
    /// callbacks, cleared by ESC and any non-ASCII byte.
    ground: bool,
}

impl Grid {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let scrollback = scrollback_lines(cols);
        let max_cap = scrollback + rows;
        // Start lean: allocate only 2x rows (minimum 64) instead of the full scrollback ring.
        // The ring buffer doubles dynamically on demand up to max_cap when lines scroll off screen.
        let cap = (rows * 2).max(64).min(max_cap);
        Grid {
            ai: AiTrack::default(),
            prompt_epoch: 0,
            last_exit: None,
            cols,
            rows,
            scrollback,
            cap,
            cells: bytemuck::zeroed_vec(cols * cap),
            top: 0,
            history: 0,
            display_offset: 0,
            output_seq: 0,
            scrollback_epoch: 0,
            scroll_fraction: 0.0,
            viewport_dirty: false,
            alt: Vec::new(),
            alt_top: 0,
            alt_active: false,
            cur: Cursor::default(),
            saved: Cursor::default(),
            saved_main: Cursor::default(),
            wrap_pending: false,
            scroll_top: 0,
            scroll_bot: rows - 1,
            wrapped: vec![false; cap],
            tab_stops: BitSet::default_tabs(cols),
            lines_pushed: 0,
            virtual_scan_due: false,
            virtual_scan_after: 0,
            modes: TerminalModes {
                cursor_visible: true,
                cursor_shape: 0,
                app_cursor: false,
                bracketed_paste: false,
                sync_output: false,
                sync_started: None,
                autowrap: true,
                insert_mode: false,
                mouse_tracking: MouseTracking::Off,
                mouse_sgr: false,
                focus_events: false,
                alt_scroll: true,
                mouse_sgr_pixels: false,
                color_scheme_reports: false,
                modify_other_keys: 0,
                kitty_keyboard: [KittyKeyboard::default(); 2],
                grapheme_mode: GRAPHEME_DEFAULT.load(Ordering::Relaxed),
            },
            cell_px: (0, 0),
            osc_len: None,
            osc_discard: false,
            osc_separators: 0,
            osc_start: None,
            defer_images: false,
            holding_redraw: false,
            image_job: None,
            image_epoch: 0,
            dcs: None,
            dcs_buf: Vec::new(),
            dcs_start: None,
            graphics: crate::terminal::graphics::Store::default(),
            apc_state: 0,
            apc_discard: false,
            apc_buf: Vec::new(),
            apc_start: None,
            title: String::new(),
            title_changed: false,
            reported_cwd: None,
            clipboard_request: None,
            notification: None,
            bell: false,
            progress: None,
            pointer_shape: String::new(),
            prompt_input_mark: None,
            prompts: Vec::new(),
            settled_prompts: 0,
            selection: None,
            search_matches: Vec::new(),
            search_current: None,
            dirty: BitSet::ones(rows),
            all_dirty: true,
            response: Vec::with_capacity(256),
            extras: vec![None],
            extras_hash: [0; 256],
            extras_dirty: true,
            extras_full: false,
            extras_witness: [links::NO_WITNESS; 256],
            extras_since: [0; 256],
            extras_scan_debt: 0,
            extras_scanned_at: 0,
            extras_searched_at: 0,
            pages_released_at: 0,
            #[cfg(test)]
            page_releases: 0,
            #[cfg(test)]
            extras_full_scans: 0,
            clusters: ClusterTable::default(),
            joiner: false,
            ground: false,
            palette_override: Vec::new(),
            recolor_batch: None,
            color_override: [0; 3],
        }
    }

    pub fn cursor_pos(&self) -> Option<(usize, usize)> {
        self.cursor_cell_in_view().filter(|_| self.modes.cursor_visible)
    }

    /// The cursor's cell while it is in view, also when the program hid it.
    pub fn cursor_cell_in_view(&self) -> Option<(usize, usize)> {
        let (col, row) = self.cursor_viewport_cell();
        (row < self.rows).then_some((col, row))
    }

    /// Where typed text goes, as `(col, row)`: the cursor's cell even while it is
    /// hidden, on the last row when scrollback has pushed it below the viewport.
    pub fn input_pos(&self) -> (usize, usize) {
        let (col, row) = self.cursor_viewport_cell();
        (col, row.min(self.rows - 1))
    }

    /// The cursor's `(col, row)` in viewport rows; `row` is `rows` or more when
    /// it is scrolled out of view.
    fn cursor_viewport_cell(&self) -> (usize, usize) {
        let off = if self.alt_active { 0 } else { self.display_offset };
        (self.cur.col.min(self.cols - 1), self.cur.row + off)
    }

    // ------------------------------------------------------------------
    // Primitive edits (all in place, no allocation)
    // ------------------------------------------------------------------

    /// The cell the last printed character went into (cursor row), if any.
    fn previous_cell(&mut self) -> Option<(usize, usize)> {
        let row = self.cur.row;
        let col = if self.wrap_pending { self.cur.col } else { self.cur.col.checked_sub(1)? };
        let r = self.row_mut(row);
        // Step back over the placeholder half of a double-width character.
        if r[col].codepoint == 0 && col > 0 && is_wide_cp(r[col - 1].codepoint) {
            return Some((row, col - 1));
        }
        Some((row, col))
    }

    /// REP (`CSI Pn b`): write the character before the cursor `n` more times,
    /// with the current pen. One screenful at most: the count comes from the
    /// PTY and is applied under the grid lock.
    fn repeat_previous(&mut self, n: usize) {
        // Without autowrap the cursor stays on a just-written last column, so
        // `previous_cell` cannot tell what precedes it there.
        if !self.modes.autowrap && self.cur.col + 1 == self.cols {
            return;
        }
        // After a cursor movement or SGR this repeats whatever is left of the
        // cursor: ECMA-48 leaves that case undefined, xterm ignores it.
        let Some((row, col)) = self.previous_cell() else { return };
        let cp = self.row_mut(row)[col].codepoint;
        if cp == 0 || cp & PH_FLAG != 0 {
            return;
        }
        // A one-column grid has no room for the second half.
        let w = if self.cols >= 2 && is_wide_cp(cp) { 2 } else { 1 };
        self.write_repeated(cp, w, n.min(self.rows * self.cols));
    }

    /// Same result as `n` calls of `put_char(codepoint, w)`, with the work done
    /// once per row instead of once per character.
    fn write_repeated(&mut self, codepoint: u32, w: usize, mut n: usize) {
        self.clusters.held = codepoint;
        while n > 0 {
            n = self.scroll_for_repeats(w, n);
            // Without autowrap the cursor goes no further than this write.
            let last = !self.modes.autowrap && self.cur.col + w >= self.cols;
            // Wrap first: its scroll may renumber a cluster.
            self.wrap_for(w);
            let codepoint = self.clusters.held;
            self.put_char(codepoint, w);
            n -= 1;
            if last {
                // Writing a narrow character over itself would flag its
                // hyperlink or underline colour as overwritten.
                if n > 0 && w == 1 && self.cur.pen.extra != 0 {
                    self.extras_dirty = true;
                }
                break;
            }
            n -= self.repeat_in_row(codepoint, w, n);
        }
        self.clusters.held = 0;
    }

    /// Before repeats wrap at the bottom of a region: scroll once for all the
    /// rows the `n` characters need, as each scroll moves the rows of the
    /// region, or those below it. Returns the characters still to be written,
    /// without the rows that would scroll out again of a region that drops them.
    fn scroll_for_repeats(&mut self, w: usize, n: usize) -> usize {
        let (top, bot) = (self.scroll_top, self.scroll_bot);
        let wraps = self.wrap_pending || self.cur.col + w > self.cols;
        // Lines that go to the scrollback must all be kept, and cost O(1) each
        // if there is no row below the region.
        let to_history = !self.alt_active && top == 0;
        if !self.modes.autowrap || !wraps || self.cur.row != bot || (to_history && bot == self.rows - 1) {
            return n;
        }
        let per_row = self.cols / w;
        let rows = n.div_ceil(per_row);
        let scroll = rows.min(bot - top + 1);
        // Scrolled one row at a time, these characters would overwrite each
        // other, which flags their hyperlink or underline colour: at the second
        // row in a partial region, past a screenful where the screen rotates.
        let rotates = self.alt_active && top == 0 && bot == self.rows - 1;
        if !to_history && rows > if rotates { scroll } else { 1 } && self.cur.pen.extra != 0 {
            self.extras_dirty = true;
        }
        // What `put_char` does when it wraps, `scroll` rows at once.
        if self.wrap_pending {
            self.set_wrapped(bot, true);
        } else {
            self.wrap_before_wide();
        }
        if to_history {
            self.scroll_up_in(top, bot, scroll, true);
        } else {
            self.scroll_rows_of_repeats(top, bot, scroll, rows);
        }
        self.cur.row = bot + 1 - scroll;
        self.cur.col = 0;
        self.wrap_pending = false;
        if to_history {
            return n;
        }
        n - (rows - scroll) * per_row
    }

    /// Scroll the text of `top..=bot` up by `scroll`, and its images as the
    /// `rows` single scrolls they replace would: clipping rounds at each one.
    fn scroll_rows_of_repeats(&mut self, top: usize, bot: usize, scroll: usize, rows: usize) {
        // `scroll_up_in` would move the images by `scroll` in one step.
        let placements = std::mem::take(&mut self.graphics.placements);
        self.scroll_up_in(top, bot, scroll, false);
        self.graphics.placements = placements;
        let (first, last) = (self.lines_pushed + top, self.lines_pushed + bot);
        if !self.graphics.placements.is_empty() {
            self.graphics.scroll_up_by_rows(first, last, rows, self.alt_active);
        }
    }

    /// After `put_char(codepoint, w)`: write up to `n` more of the same, as far
    /// as the cursor's row takes them without wrapping. Returns how many.
    fn repeat_in_row(&mut self, codepoint: u32, w: usize, n: usize) -> usize {
        if self.wrap_pending {
            return 0;
        }
        let (row, col, cols) = (self.cur.row, self.cur.col, self.cols);
        let insert = self.modes.insert_mode;
        // In insert mode the character that reaches the margin shifts nothing:
        // it is left to `put_char`.
        let k = n.min((cols - col - usize::from(insert)) / w);
        if k == 0 {
            return 0;
        }
        #[cfg(test)]
        crate::test_cost::charge(1);
        let end = col + k * w;
        let (fg, bg) = self.colors();
        let blank = self.blank();
        let check_extras = self.extras.len() > 1;
        let r = self.row_mut(row);
        let prev_extra = if insert {
            // `put_char` reads the same two cells each time, then pushes them on.
            // The first write already blanked a wide glyph's orphaned half there.
            let (under, second) = (r[col], r[col + w - 1]);
            r.copy_within(col..cols - k * w, end);
            check_extras && (under.extra() != 0 || second.extra() != 0)
        } else {
            let mut extra = check_extras && r[col..end].iter().any(|c| c.extra() != 0);
            // The right half of a wide glyph cut in two goes.
            if end < cols && r[end].codepoint == 0 && is_wide_cp(r[end - 1].codepoint) {
                extra |= check_extras && r[end].extra() != 0;
                r[end] = blank;
            }
            extra
        };
        let glyph = Cell { codepoint, fg, bg };
        if w == 2 {
            r[col..end].as_chunks_mut::<2>().0.fill([glyph, Cell { codepoint: 0, fg, bg }]);
        } else {
            r[col..end].fill(glyph);
        }
        if prev_extra {
            self.extras_dirty = true;
        }
        if end >= cols {
            self.set_wrapped(row, false);
            self.cur.col = cols - 1;
            self.wrap_pending = self.modes.autowrap;
        } else {
            self.cur.col = end;
        }
        self.mark(row);
        k
    }


    /// Append `c` to the grapheme in cell `(row, col)`, turning it into a
    /// cluster. `widen` makes a narrow one double-width (emoji presentation)
    /// when the cell after it is where the cursor is. False if it could not.
    fn append_to_cell(&mut self, row: usize, col: usize, c: char, widen: bool) -> bool {
        let cp = self.row_mut(row)[col].codepoint;
        let Some(id) = self.appended_cluster(cp, c) else { return false };
        let was_wide = is_wide_cp(cp);
        let widen = widen && !was_wide && !self.wrap_pending && self.cur.col == col + 1 && col + 1 < self.cols;
        let r = self.row_mut(row);
        r[col].codepoint = CLUSTER_FLAG | if was_wide || widen { CLUSTER_WIDE } else { 0 } | id;
        if widen {
            // The right half takes the cell the cursor is on.
            r[col + 1] = Cell { codepoint: 0, ..r[col] };
            if col + 2 >= self.cols {
                self.cur.col = self.cols - 1;
                self.wrap_pending = self.modes.autowrap;
            } else {
                self.cur.col = col + 2;
            }
        }
        self.mark(row);
        true
    }

    /// Whether the shell's line editor owns the cursor line (OSC 133 B..C on
    /// the main screen). It counts columns codepoint by codepoint with its own
    /// width table, so cells must follow that count there.
    fn in_line_editor(&self) -> bool {
        self.prompt_input_mark.is_some() && !self.alt_active
    }

    /// A double-width cell for `c`, a pictograph that is narrow by default
    /// (🏳, 🌡, 👁): zsh counts every codepoint in U+1F300..U+1F6FF as two
    /// columns. None if the cluster table is full. Makes the wrap the cell
    /// needs: its scroll may collect the clusters, and no cell holds this one
    /// yet.
    fn wide_pictograph(&mut self, c: char) -> Option<u32> {
        let mut buf = [0u8; 4];
        let text: &str = c.encode_utf8(&mut buf);
        let id = self.intern_cluster(text)?;
        self.clusters.held = CLUSTER_FLAG | CLUSTER_WIDE | id;
        // `put_char` then finds nothing left to wrap.
        self.wrap_for(2);
        Some(std::mem::take(&mut self.clusters.held))
    }

    /// The cell value and width `c` is printed with, or None when it joins
    /// the previous cell (combining mark, grapheme cluster).
    fn char_cell(&mut self, c: char) -> Option<(u32, usize)> {
        if self.modes.grapheme_mode && !c.is_ascii() && self.extend_grapheme(c) {
            return None;
        }
        let mut w = char_width(c);
        if w == 0 {
            self.combine_with_previous(c);
            return None;
        }
        let mut codepoint = if c == PLACEHOLDER { PH_FLAG } else { c as u32 };
        if w == 1 && (0x1F300..=0x1F6FF).contains(&codepoint) && self.cols >= 2 && self.in_line_editor()
            && let Some(wide) = self.wide_pictograph(c) {
                (codepoint, w) = (wide, 2);
            }
        if w == 2 && self.cols < 2 {
            w = 1;
        }
        Some((codepoint, w))
    }

    /// End the cursor's row, whose last column is too narrow for the character
    /// to come.
    fn wrap_before_wide(&mut self) {
        let (row, last) = (self.cur.row, self.cols - 1);
        self.clear_cols(row, last, self.cols);
        self.row_mut(row)[last].fg = FG_WRAP_FILLER;
        self.set_wrapped(row, true);
    }

    /// The wrap a `w` columns wide character needs before it is written. False
    /// if it does not fit and is dropped.
    #[inline(always)]
    fn wrap_for(&mut self, w: usize) -> bool {
        if self.wrap_pending {
            self.wrap_pending = false;
            if self.modes.autowrap {
                self.set_wrapped(self.cur.row, true);
                self.cur.col = 0;
                self.linefeed();
            }
        }
        if w == 2 && self.cur.col + 1 >= self.cols {
            if !self.modes.autowrap {
                return false;
            }
            self.wrap_before_wide();
            self.cur.col = 0;
            self.linefeed();
        }
        true
    }

    /// Write a `w`-column character at the cursor and advance it.
    #[inline(always)]
    fn put_char(&mut self, codepoint: u32, w: usize) {
        #[cfg(test)]
        crate::test_cost::charge(1);
        if !self.wrap_for(w) {
            return;
        }
        let (fg, bg) = self.colors();
        let (row, col) = (self.cur.row, self.cur.col);
        let blank = self.blank();
        let cols = self.cols;
        let insert = self.modes.insert_mode;
        let prev_extra = {
            let check_extras = self.extras.len() > 1;
            let r = self.row_mut(row);
            if insert && col + w < cols {
                r.copy_within(col..cols - w, col + w);
            }
            let p_prev = if col > 0 && r[col].codepoint == 0 && is_wide_cp(r[col - 1].codepoint) {
                let e = if check_extras { r[col - 1].extra() } else { 0 };
                r[col - 1] = blank;
                e
            } else {
                0
            };
            let last = col + w - 1;
            let p_next = if last + 1 < cols && r[last + 1].codepoint == 0 && is_wide_cp(r[last].codepoint) {
                let e = if check_extras { r[last + 1].extra() } else { 0 };
                r[last + 1] = blank;
                e
            } else {
                0
            };
            let p_curr = if check_extras { r[col].extra() } else { 0 };
            r[col] = Cell { codepoint, fg, bg };
            let p_w2 = if w == 2 {
                let e = if check_extras { r[col + 1].extra() } else { 0 };
                r[col + 1] = Cell { codepoint: 0, fg, bg };
                e
            } else {
                0
            };
            p_prev != 0 || p_next != 0 || p_curr != 0 || p_w2 != 0
        };
        if prev_extra {
            self.extras_dirty = true;
        }
        if col + w >= cols {
            self.set_wrapped(row, false);
        }
        self.mark(row);
        let next = col + w;
        if next >= self.cols {
            self.cur.col = self.cols - 1;
            self.wrap_pending = self.modes.autowrap;
        } else {
            self.cur.col = next;
        }
    }

    /// Mode 2027: join `c` to the grapheme before the cursor when it continues
    /// it (UAX #29 emoji rules: ZWJ sequences, VS16, skin tones, flags, tags).
    fn extend_grapheme(&mut self, c: char) -> bool {
        let joiner = std::mem::take(&mut self.joiner);
        let cp = c as u32;
        let is_ri = |cp: u32| (0x1F1E6..=0x1F1FF).contains(&cp);
        // Most characters never continue a grapheme: rule them out before
        // looking at the previous cell.
        let may_join = matches!(cp, 0x200D | 0xFE0F | 0xE0020..=0xE007F | 0x1F3FB..=0x1F3FF)
            || is_ri(cp)
            || (joiner && is_pictographic(cp));
        if !may_join {
            return false;
        }
        let Some((row, col)) = self.previous_cell() else { return false };
        let prev = self.row_mut(row)[col].codepoint;
        if prev == 0 || prev & PH_FLAG != 0 {
            return false;
        }
        let base = self.cluster(prev).and_then(|t| t.chars().next()).map_or(prev, |b| b as u32);
        let keycap = matches!(base, 0x23 | 0x2A | 0x30..=0x39);
        let joins = match cp {
            0x200D | 0xFE0F | 0xE0020..=0xE007F => true,
            0x1F3FB..=0x1F3FF => is_pictographic(base),
            // A flag is two regional indicators; a third starts the next flag.
            _ if is_ri(cp) => is_ri(prev),
            _ => joiner && is_pictographic(cp),
        };
        // While the shell edits the command line (OSC 133 B..C) its line editor
        // counts columns with the system wcwidth, codepoint by codepoint: only
        // zero-width ones may join, and nothing widens, or its cursor drifts.
        let line_editor = self.in_line_editor();
        if !joins || (line_editor && char_width(c) > 0) {
            return false;
        }
        let widen = !line_editor && ((cp == 0xFE0F && (is_pictographic(base) || keycap)) || is_ri(cp));
        if !self.append_to_cell(row, col, c, widen) {
            return false;
        }
        self.joiner = cp == 0x200D;
        true
    }

    /// Fold a combining mark (e.g. the NFD accents in "Việt") into the previously
    /// printed character: its precomposed form when there is one, else a cluster.
    fn combine_with_previous(&mut self, mark: char) {
        let Some((row, col)) = self.previous_cell() else { return };
        let r = self.row_mut(row);
        let cp = r[col].codepoint;
        if cp & PH_FLAG != 0 {
            // Placeholder diacritics: row, then column, then the image id's high byte.
            let n = (cp >> 27) & 3;
            if let (true, Ok(i)) = (n < 3, crate::terminal::graphics::PLACEHOLDER_DIACRITICS.binary_search(&(mark as u32))) {
                let shift = [9, 0, 18][n as usize];
                r[col].codepoint = (cp & !(3 << 27)) | (i as u32) << shift | (n + 1) << 27;
                self.mark(row);
            }
            return;
        }
        if self.cluster(cp).is_none() {
            let Some(base) = char::from_u32(cp).filter(|&c| c != '\0') else { return };
            if let Some(composed) = unicode_normalization::char::compose(base, mark) {
                self.row_mut(row)[col].codepoint = composed as u32;
                self.mark(row);
                return;
            }
        }
        self.append_to_cell(row, col, mark, false);
    }

    #[inline]
    fn mark(&mut self, r: usize) {
        if r < self.rows {
            self.dirty.set(r, true);
        }
    }

    #[inline]
    fn blank(&self) -> Cell {
        Cell { codepoint: 0, fg: 0, bg: self.cur.pen.bg }
    }

    /// Feed a prefix of `bytes` and return how many were consumed (at least 1).
    /// Behaves exactly like calling `feed_byte` on those bytes, but a run of
    /// printable ASCII in the parser's ground state (together with inline `\r`,
    /// `\n`, `\x1b[...m` SGR sequences and complete UTF-8 characters) is
    /// written in one batch.
    #[inline]
    pub fn feed_bytes(&mut self, parser: &mut vte::Parser, bytes: &[u8]) -> usize {
        self.output_seq = self.output_seq.wrapping_add(1);
        if self.ground
            && self.osc_len.is_none()
            && self.apc_state == 0
            && !self.joiner
            && !self.cur.line_drawing
            && !self.modes.insert_mode
            && self.modes.autowrap
        {
            let mut offset = 0;
            let mut csi_params = [0u16; 16];
            while offset < bytes.len() {
                let rem = &bytes[offset..];
                if rem.len() >= MIN_ASCII_RUN
                    && rem[0].wrapping_sub(0x20) < 0x5f
                    && rem[1].wrapping_sub(0x20) < 0x5f
                    && rem[2].wrapping_sub(0x20) < 0x5f
                    && rem[3].wrapping_sub(0x20) < 0x5f
                {
                    let run = simd::printable_ascii_prefix(rem);
                    self.print_ascii_run(&rem[..run]);
                    offset += run;
                } else if rem.starts_with(b"\r\n") && offset > 0 {
                    self.cur.col = 0;
                    self.wrap_pending = false;
                    self.linefeed();
                    offset += 2;
                } else if rem[0] == b'\n' && offset > 0 {
                    self.linefeed();
                    self.wrap_pending = false;
                    offset += 1;
                } else if rem[0] == b'\r' && offset > 0 {
                    self.cur.col = 0;
                    self.wrap_pending = false;
                    offset += 1;
                } else if let Some((consumed, n_params, action)) = simd::try_parse_simple_csi(rem, &mut csi_params) {
                    self.dispatch_simple_csi(&csi_params[..n_params], action);
                    offset += consumed;
                } else if rem[0].wrapping_sub(0x20) < 0x5f {
                    // Too short to batch on its own, e.g. the space between
                    // two words: it may start a run of narrow text.
                    offset += self.print_narrow_run(rem);
                } else if let Some(c) = printable_utf8_char(rem) {
                    if is_narrow_plain(c as u32) {
                        // Latin-1, Vietnamese, box drawing.
                        offset += self.print_narrow_run(rem);
                        continue;
                    }
                    // What vte's UTF-8 decoder would hand to `print` in ground state.
                    <Self as vte::Perform>::print(self, c);
                    offset += c.len_utf8();
                    if self.joiner {
                        // The loop was entered with no pending ZWJ; keep that
                        // true for the rest of the batch.
                        break;
                    }
                } else {
                    break;
                }
            }
            if offset > 0 {
                return offset;
            }
        }
        if bytes.starts_with(b"\x1b]") && self.ground && self.osc_len.is_none() && self.apc_state == 0 {
            let consumed = self.feed_palette_run(parser, bytes);
            if consumed > 0 {
                return consumed;
            }
        }
        self.feed_byte(parser, bytes[0]);
        1
    }

    #[inline]
    fn dispatch_simple_csi(&mut self, p: &[u16], action: u8) {
        if action == b'm' {
            self.sgr_flat(p);
            return;
        }
        let raw = |i: usize| p.get(i).copied().unwrap_or(0) as usize;
        let arg = |i: usize, d: usize| match raw(i) {
            0 => d,
            v => v,
        };
        let (rows, cols) = (self.rows, self.cols);
        let cursor_col = self.cur.col + usize::from(self.wrap_pending);
        self.wrap_pending = false;
        match action {
            b'A' => self.cursor_up(arg(0, 1)),
            b'B' => self.cursor_down(arg(0, 1)),
            b'C' => self.cur.col = (self.cur.col + arg(0, 1)).min(cols - 1),
            b'D' => self.cur.col = self.cur.col.saturating_sub(arg(0, 1)),
            b'G' => self.cur.col = (arg(0, 1) - 1).min(cols - 1),
            b'H' | b'f' => {
                self.goto_row(arg(0, 1));
                self.cur.col = (arg(1, 1) - 1).min(cols - 1);
            }
            b'J' => {
                let (r, c) = (self.cur.row, self.cur.col);
                self.note_erase_in_display(raw(0), cursor_col);
                match raw(0) {
                    0 => {
                        self.clear_cols(r, c, cols);
                        self.clear_rows(r + 1, rows);
                    }
                    1 => {
                        self.clear_rows(0, r);
                        self.clear_cols(r, 0, c + 1);
                    }
                    2 => {
                        self.clear_rows(0, rows);
                        let top = self.lines_pushed;
                        self.graphics.delete_lines(top..top + rows, self.alt_active);
                    }
                    3 => self.erase_scrollback(),
                    _ => {}
                }
            }
            b'K' => {
                let (r, c) = (self.cur.row, self.cur.col);
                self.note_erase_in_line(raw(0), cursor_col);
                match raw(0) {
                    0 => self.clear_cols(r, c, cols),
                    1 => self.clear_cols(r, 0, c + 1),
                    2 => self.clear_cols(r, 0, cols),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Same result as `put_char(b, 1)` for every byte of `run`, with the
    /// per-cell bookkeeping done once per row segment. Requires autowrap on,
    /// insert mode off and a run of printable ASCII.
    fn print_ascii_run(&mut self, run: &[u8]) {
        let mut rest = run;
        let (fg, bg) = self.colors();
        let blank = self.blank();
        let check_extras = self.extras.len() > 1;
        while !rest.is_empty() {
            if self.wrap_pending {
                self.wrap_pending = false;
                self.set_wrapped(self.cur.row, true);
                self.cur.col = 0;
                self.linefeed();
            }
            let (row, col, cols) = (self.cur.row, self.cur.col, self.cols);
            let n = rest.len().min(cols - col);
            let (seg, tail) = rest.split_at(n);
            let last = col + n - 1;
            let r = self.row_mut(row);
            let mut prev_extra = simd::fixup_wide_edges(r, col, last, cols, blank, check_extras);
            prev_extra |= simd::write_ascii_cells(&mut r[col..=last], seg, fg, bg, check_extras);
            if prev_extra {
                self.extras_dirty = true;
            }
            if col + n >= cols {
                self.set_wrapped(row, false);
            }
            self.mark(row);
            if col + n >= cols {
                self.cur.col = cols - 1;
                self.wrap_pending = true;
            } else {
                self.cur.col = col + n;
            }
            rest = tail;
        }
    }

    /// Same result as `print` for each character of the leading run of `bytes`
    /// that `narrow_plain_char` accepts, with the per-cell bookkeeping done
    /// once per row segment. Returns the bytes consumed. Requires what
    /// `print_ascii_run` does, plus DEC line drawing off and no pending ZWJ.
    fn print_narrow_run(&mut self, bytes: &[u8]) -> usize {
        let (fg, bg) = self.colors();
        let blank = self.blank();
        let check_extras = self.extras.len() > 1;
        let mut off = 0;
        while narrow_plain_char(&bytes[off..]).is_some() {
            if self.wrap_pending {
                self.wrap_pending = false;
                self.set_wrapped(self.cur.row, true);
                self.cur.col = 0;
                self.linefeed();
            }
            let (row, col, cols) = (self.cur.row, self.cur.col, self.cols);
            let r = self.row_mut(row);
            // The right half of a wide glyph at `col`: its left half goes.
            let mut prev_extra = false;
            if col > 0 && r[col].codepoint == 0 && is_wide_cp(r[col - 1].codepoint) {
                prev_extra |= check_extras && r[col - 1].extra() != 0;
                r[col - 1] = blank;
            }
            let mut end = col;
            let mut last_old = 0;
            while end < cols {
                let Some((cp, len)) = narrow_plain_char(&bytes[off..]) else { break };
                prev_extra |= check_extras && r[end].extra() != 0;
                last_old = r[end].codepoint;
                r[end] = Cell { codepoint: cp, fg, bg };
                off += len;
                end += 1;
            }
            // The run ended on the left half of a wide glyph: its right half goes.
            if end < cols && r[end].codepoint == 0 && is_wide_cp(last_old) {
                prev_extra |= check_extras && r[end].extra() != 0;
                r[end] = blank;
            }
            if prev_extra {
                self.extras_dirty = true;
            }
            if end >= cols {
                self.set_wrapped(row, false);
                self.cur.col = cols - 1;
                self.wrap_pending = true;
            } else {
                self.cur.col = end;
            }
            self.mark(row);
        }
        off
    }

    /// Feed one byte from the PTY. APC strings (the Kitty graphics protocol)
    /// are handled here, because vte drops them; everything else goes to `parser`.
    #[inline]
    pub fn feed_byte(&mut self, parser: &mut vte::Parser, b: u8) {
        self.output_seq = self.output_seq.wrapping_add(1);
        if b == 0x1b || b >= 0x80 {
            self.ground = false;
        }
        if let Some(len) = self.osc_len {
            // Given up by a clear: `b` is not part of it.
            if self.osc_start.is_none() {
                self.cancel_osc(parser);
                self.osc_len = None;
                self.osc_discard = false;
                return self.feed_byte(parser, b);
            }
            match b {
                0x07 | 0x18 | 0x1a => {
                    self.osc_len = None;
                    self.osc_start = None;
                    if !self.osc_discard {
                        // VTE invokes OscEnd even for CAN/SUB. Suppress that
                        // callback so cancellation cannot commit a prefix.
                        self.osc_discard = b != 0x07;
                        parser.advance(self, &[b]);
                    }
                    self.osc_discard = false;
                    return;
                }
                0x1b => {
                    // Existing ESC handling forwards ESC + the next byte to
                    // VTE, preserving ST and transitions to another sequence.
                    self.osc_len = None;
                    self.osc_start = None;
                    self.osc_discard = false;
                }
                _ => {
                    if !self.osc_discard {
                        let timed_out = len.is_multiple_of(STRING_CHECK_BYTES) && string_stalled(&mut self.osc_start);
                        if len >= MAX_OSC_BYTES || timed_out {
                            // Consume the rest of the string.
                            self.cancel_osc(parser);
                        } else {
                            self.osc_len = Some(len + 1);
                            let b = self.osc_byte(b);
                            parser.advance(self, &[b]);
                        }
                    }
                    return;
                }
            }
        }

        if self.apc_state >= 2
            && self.apc_buf.len().is_multiple_of(STRING_CHECK_BYTES)
            && string_stalled(&mut self.apc_start)
        {
            self.discard_apc();
        }

        match (self.apc_state, b) {
            (0, 0x1b) => self.apc_state = 1,
            (0, _) => {
                parser.advance(self, &[b]);
                if matches!(b, 0xC2..=0xF4) {
                    self.ground = false;
                }
            }
            (1, b']') => {
                self.apc_state = 0;
                self.apc_start = None;
                parser.advance(self, b"\x1b]");
                self.ground = false;
                self.osc_len = Some(0);
                self.osc_discard = false;
                self.osc_separators = 0;
                self.osc_start = Some(std::time::Instant::now());
            }
            (1, b'_') => {
                // vte does not see the APC, so must not wait in what it ends.
                self.end_vte_sequence(parser);
                self.apc_state = 2;
                self.apc_discard = false;
                self.apc_buf.clear();
                self.apc_start = Some(std::time::Instant::now());
            }
            // vte stays in its escape state over DEL and 8-bit bytes, and over
            // C0 controls, which it executes: `]` or `_` may still follow, so
            // keep waiting for it.
            (1, 0x7f..) => {}
            (1, 0x00..=0x17 | 0x19 | 0x1c..=0x1f) => {
                self.end_vte_sequence(parser);
                parser.advance(self, &[b]);
            }
            (1, _) => {
                self.apc_state = 0;
                self.apc_start = None;
                parser.advance(self, &[0x1b]);
                self.ground = false;
                self.feed_byte(parser, b);
            }
            (2, 0x1b) => self.apc_state = 3,
            // CAN / SUB abort the string.
            (2, 0x18 | 0x1a) => {
                self.apc_state = 0;
                self.apc_buf.clear();
                self.apc_buf.shrink_to_fit();
                self.apc_start = None;
            }
            (2, _) => {
                if self.apc_discard {
                } else if self.apc_buf.len() < MAX_IMAGE_STRING {
                    self.apc_buf.push(b);
                } else {
                    self.discard_apc();
                }
            }
            (_, b'\\') => {
                self.apc_state = 0;
                self.apc_start = None;
                if !self.apc_discard {
                    self.apc_dispatch();
                }
            }
            // Any other ESC sequence ends the string unfinished.
            (_, _) => {
                self.apc_state = 1;
                self.apc_buf.clear();
                self.apc_buf.shrink_to_fit();
                self.apc_start = None;
                self.feed_byte(parser, b);
            }
        }
    }

    /// Show text that Litty made itself, with a parser of its own. The PTY's
    /// parser may be inside a string, sequence or character meanwhile, so all
    /// that `Grid` keeps beside that parser is set aside and put back.
    pub fn feed_local(&mut self, text: &str) {
        use std::mem::take;
        let osc = (take(&mut self.osc_len), take(&mut self.osc_discard), take(&mut self.osc_separators), take(&mut self.osc_start));
        let apc = (take(&mut self.apc_state), take(&mut self.apc_discard), take(&mut self.apc_buf), take(&mut self.apc_start));
        let dcs = (take(&mut self.dcs), take(&mut self.dcs_buf), take(&mut self.dcs_start));
        let ground = take(&mut self.ground);
        // An answer's line breaks are not the shell's.
        let typed = (take(&mut self.ai.typed_ahead), take(&mut self.ai.entered_line));
        let mut parser = vte::Parser::new();
        for b in text.bytes() {
            self.feed_byte(&mut parser, b);
        }
        (self.osc_len, self.osc_discard, self.osc_separators, self.osc_start) = osc;
        (self.apc_state, self.apc_discard, self.apc_buf, self.apc_start) = apc;
        (self.dcs, self.dcs_buf, self.dcs_start) = dcs;
        self.ground = ground;
        (self.ai.typed_ahead, self.ai.entered_line) = typed;
    }

    /// Take vte out of the OSC it is in, without its dispatch: a partial
    /// OSC 52 must never succeed. The caller decides whether the rest is
    /// still discarded.
    fn cancel_osc(&mut self, parser: &mut vte::Parser) {
        self.osc_discard = true;
        parser.advance(self, &[0x18]);
    }

    /// Cancel the APC being collected. The state stays, so that what is left of
    /// the string is not printed; as for an OSC, any `ESC` still ends it. Its
    /// chunked transfer goes with it: what follows would not be its rest.
    fn discard_apc(&mut self) {
        self.apc_discard = true;
        self.apc_buf.clear();
        self.apc_buf.shrink_to_fit();
        self.apc_start = None;
        self.graphics.abandon_transfer();
    }

    /// Give vte the `ESC` that `feed_byte` holds back and cancel its escape
    /// sequence at once. This ends any string or sequence it is still in and
    /// leaves it in the ground state.
    fn end_vte_sequence(&mut self, parser: &mut vte::Parser) {
        parser.advance(self, b"\x1b\x18");
        self.ground = false;
    }

    fn linefeed(&mut self) {
        if self.ai.typed_ahead || self.ai.entered_line.is_some() {
            self.line_feed_at_prompt();
        }
        if self.cur.row == self.scroll_bot {
            self.scroll_up_in(self.scroll_top, self.scroll_bot, 1, true);
        } else if self.cur.row + 1 < self.rows {
            self.cur.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cur.row == self.scroll_top {
            self.scroll_down_in(self.scroll_top, self.scroll_bot, 1);
        } else if self.cur.row > 0 {
            self.cur.row -= 1;
        }
    }

    /// Resolve the current pen into packed (fg, bg) cell colors.
    fn colors(&self) -> (u32, u32) {
        let p = self.cur.pen;
        let (mut fg, mut bg) = (p.fg, p.bg);
        if p.attrs & ATTR_INVERSE != 0 {
            let f = if fg == 0 { self.fg_color() } else { fg & !0xFF };
            let b = if bg == 0 { self.bg_color() } else { bg & !0xFF };
            fg = b | FG_SET;
            bg = f | BG_SET;
        }
        if p.attrs & ATTR_DIM != 0 {
            let rgb = if fg == 0 { self.fg_color() } else { fg & !0xFF };
            fg = ((rgb >> 1) & 0x7F7F_7F00) | FG_SET;
        }
        if p.attrs & ATTR_HIDDEN != 0 {
            fg = if bg == 0 { self.bg_color() | FG_SET } else { (bg & !0xFF) | FG_SET };
        }
        bg |= p.underline as u32;
        if p.attrs & ATTR_STRIKE != 0 {
            bg |= BG_STRIKE;
        }
        if p.attrs & ATTR_BOLD != 0 {
            fg |= FG_BOLD;
        }
        if p.attrs & ATTR_ITALIC != 0 {
            fg |= FG_ITALIC;
        }
        with_extra(fg, bg, p.extra)
    }

    /// Each tab moves at least one column until the margin, and the count comes
    /// from the PTY: no more than `cols` of them can matter.
    fn tab_forward(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            #[cfg(test)]
            crate::test_cost::charge(1);
            let next = self.tab_stops.next_set(self.cur.col, self.cols);
            self.cur.col = next.unwrap_or(self.cols - 1);
        }
    }

    fn tab_backward(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            #[cfg(test)]
            crate::test_cost::charge(1);
            let prev = self.tab_stops.prev_set(self.cur.col, 1);
            self.cur.col = prev.unwrap_or(0);
        }
    }

    /// Move to a 1-based row parameter, honoring origin mode (DECOM).
    fn goto_row(&mut self, row_param: usize) {
        if self.cur.origin_mode {
            self.cur.row = (self.scroll_top + row_param - 1).min(self.scroll_bot);
        } else {
            self.cur.row = (row_param - 1).min(self.rows - 1);
        }
    }

    /// CUU / CPL: stop at the top margin when starting at or below it, as xterm does.
    fn cursor_up(&mut self, n: usize) {
        let top = if self.cur.row >= self.scroll_top { self.scroll_top } else { 0 };
        self.cur.row = self.cur.row.saturating_sub(n).max(top);
    }

    /// CUD / CNL / VPR: stop at the bottom margin when starting at or above it.
    fn cursor_down(&mut self, n: usize) {
        let bot = if self.cur.row <= self.scroll_bot { self.scroll_bot } else { self.rows - 1 };
        self.cur.row = (self.cur.row + n).min(bot);
    }

    fn clamp_cursor(&mut self) {
        self.cur.row = self.cur.row.min(self.rows - 1);
        self.cur.col = self.cur.col.min(self.cols - 1);
    }

    fn set_alt(&mut self, on: bool, save_cursor: bool) {
        if on == self.alt_active {
            return;
        }
        self.scrollback_epoch = self.scrollback_epoch.wrapping_add(1);
        if on {
            if save_cursor {
                self.saved_main = Cursor { wrap_pending: self.wrap_pending, ..self.cur };
            }
            self.alt_active = true;
            self.cur.row = 0;
            self.cur.col = 0;
            self.alt = bytemuck::zeroed_vec(self.cols * self.rows);
            self.alt_top = 0;
            self.display_offset = 0;
            self.scroll_fraction = 0.0;
        } else {
            self.alt_active = false;
            if self.alt.iter().any(|cell| ((cell.fg & FG_EXTRA) | (cell.bg & BG_EXTRA)) != 0) {
                self.extras_dirty = true;
            }
            self.alt = Vec::new();
            self.alt_top = 0;
            if save_cursor {
                self.cur = self.saved_main;
                self.clamp_cursor();
            }
            self.graphics.leave_alt();
        }
        // The wrap saved with the cursor comes back with it, as with DECRC.
        self.wrap_pending = !on && save_cursor && self.saved_main.wrap_pending && self.cur.col + 1 == self.cols;
        self.selection = None;
        self.all_dirty = true;
    }

    fn full_reset(&mut self) {
        self.set_alt(false, false);
        self.image_epoch = self.image_epoch.wrapping_add(1);
        self.graphics.clear();
        self.cur = Cursor::default();
        self.saved = Cursor::default();
        self.scroll_top = 0;
        self.scroll_bot = self.rows - 1;
        self.wrap_pending = false;
        self.modes.cursor_visible = true;
        self.modes.cursor_shape = 0;
        self.modes.app_cursor = false;
        self.modes.bracketed_paste = false;
        self.modes.autowrap = true;
        self.modes.insert_mode = false;
        self.modes.sync_output = false;
        self.modes.sync_started = None;
        self.modes.mouse_tracking = MouseTracking::Off;
        self.modes.mouse_sgr = false;
        self.modes.focus_events = false;
        self.modes.alt_scroll = true;
        self.modes.mouse_sgr_pixels = false;
        self.modes.color_scheme_reports = false;
        self.modes.grapheme_mode = GRAPHEME_DEFAULT.load(Ordering::Relaxed);
        self.joiner = false;
        self.modes.kitty_keyboard = [KittyKeyboard::default(); 2];
        self.modes.modify_other_keys = 0;
        self.progress = None;
        self.pointer_shape.clear();
        self.title_changed = true;
        self.palette_override = Vec::new();
        self.color_override = [0; 3];
        self.tab_stops.fill_default_tabs(self.cols);
        self.selection = None;
        self.clusters.texts.clear();
        self.clusters.ids.clear();
        self.note_erase_in_display(2, 0);
        self.clear_rows(0, self.rows);
        self.apc_state = 0;
        self.apc_buf.clear();
        self.apc_buf.shrink_to_fit();
        self.apc_start = None;
        self.dcs = None;
        self.dcs_buf.clear();
        self.dcs_buf.shrink_to_fit();
        self.dcs_start = None;
        // Drop the history length with the pages; releasing them alone leaves blank lines.
        // The extras no cell uses any more go with it.
        self.clear_history();
    }

}

/// DEC Special Graphics (ESC ( 0) used by tmux, mc, etc. for box drawing.
fn dec_line_drawing(c: char) -> char {
    match c {
        '`' => '◆', 'a' => '▒', 'f' => '°', 'g' => '±', 'j' => '┘', 'k' => '┐', 'l' => '┌',
        'm' => '└', 'n' => '┼', 'o' => '⎺', 'p' => '⎻', 'q' => '─', 'r' => '⎼', 's' => '⎽',
        't' => '├', 'u' => '┤', 'v' => '┴', 'w' => '┬', 'x' => '│', 'y' => '≤', 'z' => '≥',
        '{' => 'π', '|' => '≠', '}' => '£', '~' => '·',
        _ => c,
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod repeat_tests;

/// Shortest printable-ASCII run worth batching; shorter ones cost more to set up.
const MIN_ASCII_RUN: usize = 4;

/// Characters that are always one column wide and never continue a grapheme
/// cluster: printable ASCII, Latin-1 supplement (except ©/®, which can join an
/// emoji sequence), Vietnamese precomposed Latin Extended Additional, and Box
/// Drawing / Block Elements.
#[inline]
pub(super) fn is_narrow_plain(cp: u32) -> bool {
    (0x20..=0x7E).contains(&cp)
        || ((0xA0..=0xFF).contains(&cp) && cp != 0xA9 && cp != 0xAE)
        || (0x1EA0..=0x1EF9).contains(&cp)
        || (0x2500..=0x259F).contains(&cp)
}

/// The codepoint and UTF-8 length of the character at the start of `bytes`
/// when `is_narrow_plain` accepts it and vte would print it.
#[inline]
fn narrow_plain_char(bytes: &[u8]) -> Option<(u32, usize)> {
    let &b0 = bytes.first()?;
    if b0.wrapping_sub(0x20) < 0x5f {
        return Some((u32::from(b0), 1));
    }
    let c = printable_utf8_char(bytes)?;
    is_narrow_plain(c as u32).then(|| (c as u32, c.len_utf8()))
}

/// The complete UTF-8 character at the start of `bytes`, if it is one vte
/// would print (U+00A0 and up; C1 controls are left to vte). `None` for
/// ASCII, invalid or truncated sequences, which go through vte instead.
#[inline]
fn printable_utf8_char(bytes: &[u8]) -> Option<char> {
    // Well-formed sequences per the Unicode Standard, table 3-7: the second
    // byte's range excludes overlong forms, surrogates and values > U+10FFFF.
    let cont = |i: usize, lo: u8, hi: u8| bytes.get(i).filter(|b| (lo..=hi).contains(*b)).map(|&b| u32::from(b & 0x3F));
    let b0 = u32::from(bytes[0]);
    let cp = match bytes[0] {
        0xC2..=0xDF => (b0 & 0x1F) << 6 | cont(1, 0x80, 0xBF)?,
        0xE0..=0xEF => {
            let (lo, hi) = match bytes[0] {
                0xE0 => (0xA0, 0xBF),
                0xED => (0x80, 0x9F),
                _ => (0x80, 0xBF),
            };
            (b0 & 0x0F) << 12 | cont(1, lo, hi)? << 6 | cont(2, 0x80, 0xBF)?
        }
        0xF0..=0xF4 => {
            let (lo, hi) = match bytes[0] {
                0xF0 => (0x90, 0xBF),
                0xF4 => (0x80, 0x8F),
                _ => (0x80, 0xBF),
            };
            (b0 & 0x07) << 18 | cont(1, lo, hi)? << 12 | cont(2, 0x80, 0xBF)? << 6 | cont(3, 0x80, 0xBF)?
        }
        _ => return None,
    };
    char::from_u32(cp).filter(|&c| c >= '\u{A0}')
}

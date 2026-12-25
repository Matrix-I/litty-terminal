//! Hyperlinks and cell extras: implicit URL / path detection under the mouse,
//! OSC 8 explicit links, SGR 58 underline colors, the interned `CellExtra`
//! table and its reclamation, and the inspector's cell description.

use super::link_rows::{Join, LinkRows};
use super::control::{is_local_host, split_file_uri};
use super::*;

/// `extras_witness` value for a slot no scan has seen in a cell.
pub(super) const NO_WITNESS: u32 = u32::MAX;

/// Scrollback cells a scan for unused extras may read for each new extra asked
/// for. Slots freed since the last scan wait until enough were asked for, and
/// are then found together.
const SCAN_CELLS_PER_EXTRA: usize = 4096;

/// URI schemes Litty opens, from OSC 8 links and from plain text.
const LINK_SCHEMES: [&str; 5] = ["http", "https", "ftp", "ftps", "mailto"];
/// How a link in plain text starts: one of `LINK_SCHEMES` and its separator.
/// Longer prefixes first, so `https://` is not read as `http`.
const TEXT_LINK_PREFIXES: [&str; 5] = ["https://", "http://", "ftps://", "ftp://", "mailto:"];
/// Most readings of a hard-broken path checked on disk for one hover.
const LINK_MAX_READINGS: usize = 8;
/// How a path that does not start on the first joined row can begin.
const PATH_ROOTS: [&str; 4] = ["/", "~/", "./", "../"];

impl Grid {
    #[inline]
    pub(super) fn is_path_char(ch: char) -> bool {
        if ('\u{E000}'..='\u{F8FF}').contains(&ch)
            || ('\u{F0000}'..='\u{FFFFD}').contains(&ch)
            || ('\u{100000}'..='\u{10FFFD}').contains(&ch)
        {
            return false;
        }
        ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '~' | '+' | '@' | '%' | '=')
    }

    /// Extract an explicit OSC 8 hyperlink, URL, or unresolved file path candidate
    /// containing `(row, col)` without performing any blocking filesystem `stat()` calls.
    pub fn find_hyperlink_candidate_at(
        &self,
        row: usize,
        col: usize,
    ) -> Option<HyperlinkCandidate> {
        if row >= self.rows + usize::from(self.scroll_fraction > 0.0) || self.cols == 0 || col >= self.cols {
            return None;
        }
        let r = self.display_row(row);
        let line = self.abs_line(row);

        // 1. An explicit OSC 8 hyperlink wins over anything detected in the text.
        if let Some(link) = self.cell_link(&r[col]) {
            let (url, is_path) = osc8_target(&link.uri)?;
            let spans = self.osc8_spans(line, col, r, link);
            return Some(HyperlinkCandidate::Resolved(Hyperlink { spans, url, is_path }));
        }
        // Neither a URL nor a path contains a blank.
        if self.cell_char(&r[col]) == ' ' {
            return None;
        }

        // 2. A URL. It cannot be checked, so a hard-broken one is taken as read.
        let rows = self.link_rows(line, r, Join::Url);
        if let Some((start, end)) = rows.index_of(line, col).and_then(|at| url_at(&rows.chars, at)) {
            return Some(HyperlinkCandidate::Resolved(Hyperlink {
                spans: self.link_spans(&rows, start, end),
                url: rows.chars[start..end].iter().collect(),
                is_path: false,
            }));
        }

        // 3. A file or directory path: as soft-wrapped, and as hard-broken.
        let rows = self.link_rows(line, r, Join::Soft);
        let soft = rows.index_of(line, col).and_then(|at| self.path_at(&rows, 0, rows.chars.len(), at));
        let joined = self.hard_wrapped_paths(line, col, r, soft.as_ref());
        let soft = soft.map(|(spans, token)| HyperlinkCandidate::ImplicitPath { spans, token });
        if joined.is_empty() {
            return soft;
        }
        Some(HyperlinkCandidate::HardWrappedPath { joined, soft: soft.map(Box::new) })
    }

    /// The path around `rows.chars[at]`, read within `rows.chars[from..to]`.
    fn path_at(&self, rows: &LinkRows, from: usize, to: usize, at: usize) -> Option<(Vec<LinkSpan>, String)> {
        let (start, end) = path_token(&rows.chars[from..to], at - from)?;
        let (start, end) = (from + start, from + end);
        Some((self.link_spans(rows, start, end), rows.chars[start..end].iter().collect()))
    }

    /// Paths read across hard line breaks, longest first. The rows around
    /// a path may hold unrelated text, so a reading may also start at a later
    /// row that begins like a path, or stop before a later break.
    fn hard_wrapped_paths(
        &self,
        line: usize,
        col: usize,
        hovered: &[Cell],
        soft: Option<&(Vec<LinkSpan>, String)>,
    ) -> Vec<Hyperlink> {
        let rows = self.link_rows(line, hovered, Join::Path);
        let mut paths: Vec<Hyperlink> = Vec::new();
        let Some(at) = rows.index_of(line, col) else {
            return paths;
        };
        let breaks = || rows.parts.iter().filter(|p| p.hard);
        let starts = std::iter::once(0).chain(breaks().filter(|p| {
            p.at <= at && PATH_ROOTS.iter().any(|root| starts_with_at(&rows.chars, p.at, root))
        }).map(|p| p.at));
        let ends = std::iter::once(rows.chars.len())
            .chain(breaks().rev().filter(|p| p.at > at).map(|p| p.at));
        for to in ends {
            for from in starts.clone() {
                if paths.len() == LINK_MAX_READINGS {
                    return paths;
                }
                let Some((spans, url)) = self.path_at(&rows, from, to, at) else {
                    continue;
                };
                let is_soft = soft.is_some_and(|(s, t)| *s == spans && *t == url);
                let link = Hyperlink { spans, url, is_path: true };
                if !is_soft && !paths.contains(&link) {
                    paths.push(link);
                }
            }
        }
        paths
    }

    /// Detect a URL (http:// or https://) or a file/directory path containing `(row, col)`.
    pub fn find_hyperlink_at(
        &self,
        row: usize,
        col: usize,
        cwd: Option<&std::path::Path>,
    ) -> Option<Hyperlink> {
        self.find_hyperlink_candidate_at(row, col)?.resolve(cwd)
    }

    // ------------------------------------------------------------------
    // Extra cell attributes (OSC 8 hyperlinks, SGR 58 underline colors)
    // ------------------------------------------------------------------


    pub(super) fn extra_at(&self, idx: u8) -> Option<&CellExtra> {
        self.extras.get(idx as usize)?.as_ref()
    }

    /// Point the pen at `extra` with its underline color replaced.
    pub(super) fn set_underline_color(&mut self, extra: u8, color: u32) {
        let link = self.extra_at(extra).and_then(|e| e.link.clone());
        let new = self.intern_extra(CellExtra { link, underline_color: color });
        self.set_pen_extra(new);
    }

    fn set_pen_extra(&mut self, new: u8) {
        let old = self.cur.pen.extra;
        self.cur.pen.extra = new;
        if old != 0 && new != old {
            self.extras_dirty = true;
        }
    }

    /// Index of `extra` in the table, adding it if needed. Runs only when an escape
    /// sequence changes the pen, never per printed character. Returns 0 (plain text)
    /// if all 255 slots are still referenced by cells.
    pub(super) fn intern_extra(&mut self, extra: CellExtra) -> u8 {
        if extra == CellExtra::default() {
            return 0;
        }
        let hash = match &extra.link {
            Some(link) => extra_hash(link.id.as_bytes(), &[link.uri.as_bytes()], extra.underline_color),
            None => extra_hash(b"", &[], extra.underline_color),
        };
        if let Some(i) = self.find_extra(hash, |e| *e == extra) {
            return i;
        }
        match self.free_extra_slot() {
            Some(slot) => self.store_extra(slot, hash, extra),
            None => 0,
        }
    }

    /// [`Self::intern_extra`] for an OSC 8 link given as its raw parameters: the
    /// `uri` pieces vte split at ';'. Allocates only when the link is new.
    fn intern_link(&mut self, id: &[u8], uri: &[&[u8]], underline_color: u32) -> u8 {
        let hash = extra_hash(id, uri, underline_color);
        let same = |e: &CellExtra| {
            e.underline_color == underline_color
                && e.link.as_ref().is_some_and(|l| l.id.as_bytes() == id && eq_joined(l.uri.as_bytes(), uri))
        };
        if let Some(i) = self.find_extra(hash, same) {
            return i;
        }
        // ';' is ASCII, so the joined URI is UTF-8 exactly when every piece is.
        let (Ok(id), true) = (std::str::from_utf8(id), uri.iter().all(|p| std::str::from_utf8(p).is_ok())) else {
            return self.intern_extra(CellExtra { link: None, underline_color });
        };
        let Some(slot) = self.free_extra_slot() else {
            return 0;
        };
        // Checked above, so the conversion never replaces anything.
        let uri = String::from_utf8_lossy(&uri.join(&b';')).into_owned();
        let link = OscLink { id: id.into(), uri: uri.into() };
        self.store_extra(slot, hash, CellExtra { link: Some(link), underline_color })
    }

    /// The slot holding an extra `same` accepts. `hash` filters the candidates
    /// so a miss costs integer compares, not string compares.
    fn find_extra(&self, hash: u32, same: impl Fn(&CellExtra) -> bool) -> Option<u8> {
        self.extras
            .iter()
            .zip(&self.extras_hash)
            .position(|(e, &h)| h == hash && e.as_ref().is_some_and(&same))
            .map(|i| i as u8)
    }

    /// A slot to store a new extra in: `extras.len()` to append, else a slot no
    /// cell uses any more. `None` if all 255 slots are still referenced.
    fn free_extra_slot(&mut self) -> Option<usize> {
        if self.extras.len() <= u8::MAX as usize {
            return Some(self.extras.len());
        }
        self.extras_scan_debt = self.extras_scan_debt.saturating_sub(SCAN_CELLS_PER_EXTRA);
        match self.extras.iter().skip(1).position(Option::is_none) {
            Some(i) => Some(i + 1),
            None if self.extras_full && !self.extras_dirty => None,
            None if self.extras_proven_full() => {
                // What a scan would find, without reading the whole scrollback.
                self.extras_full = true;
                self.extras_dirty = false;
                None
            }
            None => self.reclaim_extra_slot(),
        }
    }

    /// Look for unused slots, first among the extras made since the lines on
    /// screen at the last search were pushed: older rows cannot use those, and
    /// a clear or the end of the alternate screen may have dropped them all
    /// since. The rest of the scrollback is only read once the new extras asked
    /// for and the lines pushed since the last time make up for it.
    fn reclaim_extra_slot(&mut self) -> Option<usize> {
        let recent = self.extras_searched_at.saturating_sub(self.rows);
        if recent > self.first_line() {
            self.extras_searched_at = self.lines_pushed;
            if let Some(slot) = self.scan_extras(recent) {
                return Some(slot);
            }
            let pushed = (self.lines_pushed - self.extras_scanned_at) * self.cols;
            if self.extras_scan_debt > pushed {
                return None;
            }
        }
        self.collect_extras()
    }

    fn store_extra(&mut self, slot: usize, hash: u32, extra: CellExtra) -> u8 {
        if slot == self.extras.len() {
            self.extras.push(Some(extra));
        } else {
            self.extras[slot] = Some(extra);
        }
        self.extras_hash[slot] = hash;
        self.extras_since[slot] = self.lines_pushed;
        slot as u8
    }

    /// First ring row of the scrollback, and how many ring rows are live
    /// (scrollback + main screen). Requires `cap > 0`.
    fn live_ring_rows(&self) -> (usize, usize) {
        let start_row = (self.top + self.cap - self.history) % self.cap;
        (start_row, (self.history + self.rows).min(self.cap))
    }

    /// Every slot is still used by the live main-screen or scrollback cell the
    /// last scan recorded for it, or by a pen, so a scan would free nothing.
    /// Costs 255 cell reads instead of a scan of the whole scrollback.
    fn extras_proven_full(&self) -> bool {
        let c = self.cols;
        if c == 0 || self.cap == 0 {
            return false;
        }
        let (start_row, active_rows) = self.live_ring_rows();
        let pens = [self.cur.pen.extra, self.saved.pen.extra, self.saved_main.pen.extra];
        (1..=u8::MAX).all(|slot| {
            let idx = self.extras_witness[slot as usize];
            let ring_row = idx as usize / c;
            pens.contains(&slot)
                || (idx != NO_WITNESS
                    && ring_row < self.cap
                    && (ring_row + self.cap - start_row) % self.cap < active_rows
                    && self.cells.get(idx as usize).is_some_and(|cell| cell.extra() == slot))
        })
    }

    /// Free every extra slot no cell or saved pen refers to; returns the first free one.
    pub(super) fn collect_extras(&mut self) -> Option<usize> {
        #[cfg(test)]
        {
            self.extras_full_scans += 1;
        }
        self.extras_scan_debt = self.history.saturating_sub(self.rows) * self.cols;
        self.extras_scanned_at = self.lines_pushed;
        self.extras_searched_at = self.lines_pushed;
        let free = self.scan_extras(self.first_line());
        self.extras_dirty = false;
        self.extras_full = free.is_none();
        free
    }

    /// Free the slots made since absolute line `from` was the first on screen
    /// that no cell or saved pen refers to; returns the first free slot. Reads
    /// the rows from `from` on: all of them for the first line there is.
    fn scan_extras(&mut self, from: usize) -> Option<usize> {
        const SLOTS: usize = u8::MAX as usize;
        let c = self.cols;
        let from = from.max(self.first_line());
        let skipped = from - self.first_line();
        // Older slots are taken as used, unless every row is read.
        let mut used = [false; 256];
        if skipped > 0 {
            for (used, &since) in used.iter_mut().zip(&self.extras_since).skip(1) {
                *used = since < from;
            }
        }
        let mut used_count = used.iter().filter(|&&u| u).count();
        if used_count >= SLOTS {
            return None;
        }
        if c > 0 && self.cap > 0 {
            let (start_row, active_rows) = self.live_ring_rows();
            // Newest rows first: the cell recorded for each slot is then the one
            // that stays in the scrollback longest.
            for k in (skipped..active_rows).rev() {
                #[cfg(test)]
                crate::test_cost::charge(c);
                let row_start = (start_row + k) % self.cap * c;
                for (i, cell) in self.cells[row_start..row_start + c].iter().enumerate() {
                    if ((cell.fg & FG_EXTRA) | (cell.bg & BG_EXTRA)) == 0 {
                        continue;
                    }
                    let extra = cell.extra() as usize;
                    if extra != 0 && !used[extra] {
                        used[extra] = true;
                        used_count += 1;
                        self.extras_witness[extra] = u32::try_from(row_start + i).unwrap_or(NO_WITNESS);
                        if used_count >= SLOTS {
                            return None;
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        crate::test_cost::charge(self.alt.len());
        let pens = [&self.cur, &self.saved, &self.saved_main].map(|c| c.pen.extra);
        for extra in self.alt.iter().map(Cell::extra).chain(pens) {
            let extra = extra as usize;
            if extra != 0 && !used[extra] {
                used[extra] = true;
                used_count += 1;
                if used_count >= SLOTS {
                    return None;
                }
            }
        }
        for (slot, &is_used) in self.extras.iter_mut().zip(used.iter()).skip(1) {
            if !is_used {
                *slot = None;
            }
        }
        self.extras.iter().skip(1).position(Option::is_none).map(|i| i + 1)
    }

    /// Reclaim unused extra slots and shrink trailing empty entries.
    pub(super) fn trim_extras(&mut self) {
        // An empty table needs no scan.
        if self.extras.len() > 1 {
            self.collect_extras();
        }
        while self.extras.len() > 1 && self.extras.last().is_some_and(Option::is_none) {
            self.extras.pop();
        }
        self.extras_dirty = false;
        self.extras_full = false;
    }

    /// Explicit underline color of a cell as `0xRRGGBB00`, if SGR 58 set one.
    pub fn underline_color(&self, cell: &Cell) -> Option<u32> {
        match cell.extra() {
            0 => None,
            i => self.extra_at(i).map(|e| e.underline_color).filter(|&c| c != 0).map(|c| c & !0xFF),
        }
    }

    /// One-line description of the visible cell `(row, col)` for the inspector.
    pub fn describe_cell(&self, row: usize, col: usize) -> Option<String> {
        use std::fmt::Write as _;
        let cell = *self.display_row(row).get(col)?;
        let mut out = match (self.cluster(cell.codepoint), char::from_u32(cell.codepoint).filter(|_| cell.codepoint != 0)) {
            (Some(text), _) => {
                let cps: Vec<String> = text.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
                format!("{} {text:?}", cps.join(" "))
            }
            (None, Some(c)) => format!("U+{:04X} {c:?}", cell.codepoint),
            (None, None) if cell.codepoint & PH_FLAG != 0 => "image placeholder".to_string(),
            (None, None) => "empty".to_string(),
        };
        let color = |v: u32, set: u32| if v & set != 0 { format!("#{:06x}", v >> 8) } else { "default".to_string() };
        let _ = write!(out, "  fg {}  bg {}", color(cell.fg, FG_SET), color(cell.bg, BG_SET));
        if cell.fg & FG_BOLD != 0 {
            out.push_str("  bold");
        }
        if cell.fg & FG_ITALIC != 0 {
            out.push_str("  italic");
        }
        let underline = ["", "underline", "double-underline", "curly-underline", "dotted-underline", "dashed-underline"];
        if let Some(name) = underline.get((cell.bg & BG_UNDERLINE_MASK) as usize).filter(|n| !n.is_empty()) {
            let _ = write!(out, "  {name}");
            if let Some(c) = self.underline_color(&cell) {
                let _ = write!(out, " #{:06x}", c >> 8);
            }
        }
        if cell.bg & BG_STRIKE != 0 {
            out.push_str("  strike");
        }
        if let Some(link) = self.cell_link(&cell) {
            let _ = write!(out, "  link {}", link.uri);
        }
        Some(out)
    }

    /// The OSC 8 link of a cell as `(id, uri)`.
    pub(super) fn cell_link(&self, cell: &Cell) -> Option<&OscLink> {
        match cell.extra() {
            0 => None,
            i => self.extra_at(i)?.link.as_ref(),
        }
    }

    /// OSC 8: `8 ; params ; URI` starts a hyperlink, an empty URI ends it.
    pub(super) fn osc8(&mut self, params: &[&[u8]]) {
        let underline_color = self.extra_at(self.cur.pen.extra).map_or(0, |e| e.underline_color);
        let uri = params.get(2..).unwrap_or_default();
        // The URI may itself contain ';', which vte splits into extra parameters.
        let len = uri.iter().map(|p| p.len() + 1).sum::<usize>().saturating_sub(1);
        let new = if len == 0 || len > MAX_LINK_LEN {
            self.intern_extra(CellExtra { link: None, underline_color })
        } else {
            let id = params[1]
                .split(|&b| b == b':')
                .find_map(|kv| kv.strip_prefix(b"id="))
                .unwrap_or_default();
            self.intern_link(id, uri, underline_color)
        };
        self.set_pen_extra(new);
    }
}

fn starts_with_at(chars: &[char], at: usize, pat: &str) -> bool {
    pat.chars().enumerate().all(|(k, p)| chars.get(at + k) == Some(&p))
}

/// A character a URL in plain text may contain.
pub(super) fn is_url_char(ch: char) -> bool {
    !(ch.is_ascii_whitespace()
        || ch == '\0'
        || ('\u{E000}'..='\u{F8FF}').contains(&ch)
        || matches!(ch, '<' | '>' | '"' | '{' | '}' | '|' | '\\' | '^' | '`'))
}

/// Whether the text of a row begins a link of its own.
pub(super) fn row_starts_link(text: &[char]) -> bool {
    TEXT_LINK_PREFIXES.iter().any(|p| starts_with_at(text, 0, p))
}

/// The range of the URL in `chars` that contains index `at`.
fn url_at(chars: &[char], at: usize) -> Option<(usize, usize)> {
    let mut idx = 0;
    while idx <= at {
        let Some(prefix) = TEXT_LINK_PREFIXES.iter().find(|p| starts_with_at(chars, idx, p)) else {
            idx += 1;
            continue;
        };
        let mut end = idx + prefix.len();
        while end < chars.len() && is_url_char(chars[end]) {
            end += 1;
        }
        let end = trim_trailing_punctuation(chars, idx, end);
        if at < end && end > idx + 7 {
            return Some((idx, end));
        }
        idx = end.max(idx + 1);
    }
    None
}

/// The range of the path in `chars` that contains index `at`.
fn path_token(chars: &[char], at: usize) -> Option<(usize, usize)> {
    if !Grid::is_path_char(chars[at]) {
        return None;
    }
    let mut start = at;
    while start > 0 && Grid::is_path_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = at + 1;
    while end < chars.len() && Grid::is_path_char(chars[end]) {
        end += 1;
    }
    let end = trim_trailing_punctuation(chars, start, end);
    if start >= end || end - start < 2 {
        return None;
    }
    // Must look like a path: contain '/' or be '~'.
    let token = &chars[start..end];
    (token.contains(&'/') || token == ['~']).then_some((start, end))
}

/// FNV-1a over `underline_color`, `id` and the `uri` pieces joined by ';', so a
/// link hashes the same from vte's split parameters and from a stored `OscLink`.
fn extra_hash(id: &[u8], uri: &[&[u8]], underline_color: u32) -> u32 {
    const OFFSET_BASIS: u32 = 0x811C_9DC5;
    const PRIME: u32 = 0x0100_0193;
    // 0xFF never occurs in UTF-8, so it cannot blur the id / URI boundary.
    const ID_END: &[u8] = &[0xFF];
    let separated = uri.iter().enumerate().flat_map(|(k, part)| [if k == 0 { &b""[..] } else { b";" }, part]);
    [&underline_color.to_le_bytes()[..], id, ID_END]
        .into_iter()
        .chain(separated)
        .flatten()
        .fold(OFFSET_BASIS, |h, &b| (h ^ u32::from(b)).wrapping_mul(PRIME))
}

/// `stored == parts.join(";")`, without building the joined string.
fn eq_joined(stored: &[u8], parts: &[&[u8]]) -> bool {
    let mut rest = stored;
    for (k, part) in parts.iter().enumerate() {
        if k > 0 {
            let Some(r) = rest.strip_prefix(b";") else { return false };
            rest = r;
        }
        let Some(r) = rest.strip_prefix(*part) else { return false };
        rest = r;
    }
    rest.is_empty()
}

/// What Cmd/Ctrl+Click on an OSC 8 link opens: `(target, is_path)`. `file://` URIs
/// become local paths; other URIs are only opened for a few well-known schemes, so
/// a program cannot make a click launch an arbitrary URL handler.
pub(super) fn osc8_target(uri: &str) -> Option<(String, bool)> {
    target_where(uri, is_local_host)
}

/// [`osc8_target`] for a machine named `local_host` (empty when unknown).
#[cfg(test)]
pub(super) fn osc8_target_on(uri: &str, local_host: &str) -> Option<(String, bool)> {
    target_where(uri, |host| super::control::host_matches(host, local_host))
}

/// A `file://` URI names a path on its host, so one from another machine (an
/// SSH session, a log) is not a link here: the same path may hold anything.
fn target_where(uri: &str, is_local: impl Fn(&str) -> bool) -> Option<(String, bool)> {
    if uri.starts_with("file://") {
        let (host, _) = split_file_uri(uri)?;
        return is_local(host).then(|| parse_osc7_path(uri.as_bytes())).flatten().map(|path| (path, true));
    }
    let (scheme, _) = uri.split_once(':')?;
    LINK_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme)).then(|| (uri.to_string(), false))
}

/// Drop trailing sentence punctuation from a detected link `chars[start..end]`,
/// keeping a closing `)` / `]` that has a matching opener inside the link.
pub(super) fn trim_trailing_punctuation(chars: &[char], start: usize, mut end: usize) -> usize {
    while end > start {
        let unbalanced = |close: char, open: char| chars[end - 1] == close && !chars[start..end].contains(&open);
        if matches!(chars[end - 1], '.' | ',' | ';' | ':' | '!' | '?' | '\'') || unbalanced(')', '(') || unbalanced(']', '[') {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

//! The rows a link in plain text is read from: soft-wrapped rows, and rows a
//! program broke itself, which are only guessed to belong together.

use super::links::{is_url_char, row_starts_link, trim_trailing_punctuation};
use super::*;

/// Most rows a link detected in text may span (a 4096-byte path at 64
/// columns), so a pathological wrapped line costs a bounded scan.
const LINK_MAX_ROWS: usize = 64;
/// How far from the right edge a row may end and still be taken as broken by
/// the program: some keep a small margin.
const LINK_EDGE_MARGIN: usize = 2;

/// Which rows are read together.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Join {
    /// Soft-wrapped rows only.
    Soft,
    /// Also a hard break that may continue a URL.
    Url,
    /// Also a hard break that may continue a file path.
    Path,
}

/// The cells of one row that take part in the text.
pub(super) struct RowPart {
    /// Index in `LinkRows::chars` of the first of them.
    pub(super) at: usize,
    line: usize,
    col: usize,
    len: usize,
    /// Whether a hard break separates this row from the one above.
    pub(super) hard: bool,
}

/// Consecutive rows read as one text, without the margin and the indent
/// around a hard break.
pub(super) struct LinkRows {
    pub(super) chars: Vec<char>,
    pub(super) parts: Vec<RowPart>,
}

impl LinkRows {
    /// Index in `chars` of the cell at `(line, col)`, if it takes part.
    pub(super) fn index_of(&self, line: usize, col: usize) -> Option<usize> {
        let part = self.parts.iter().find(|p| p.line == line)?;
        let offset = col.checked_sub(part.col).filter(|&o| o < part.len)?;
        Some(part.at + offset)
    }
}

impl Grid {
    /// The text of the rows around absolute line `line` that `join` connects.
    /// `fallback` is the hovered row, used when its line is not in the buffer.
    pub(super) fn link_rows(&self, line: usize, fallback: &[Cell], join: Join) -> LinkRows {
        let mut first = line;
        while first > self.first_line() && line - first < LINK_MAX_ROWS / 2 && self.joins_below(first - 1, join) {
            first -= 1;
        }
        let mut last = line;
        while last - first + 1 < LINK_MAX_ROWS && self.joins_below(last, join) {
            last += 1;
        }

        let mut rows = LinkRows {
            chars: Vec::with_capacity((last - first + 1) * self.cols),
            parts: Vec::with_capacity(last - first + 1),
        };
        for l in first..=last {
            let cells = self.line_cells(l).unwrap_or(fallback);
            let hard = l > first && !self.line_wrapped(l - 1);
            let col = match hard {
                true => cells.iter().position(|c| !Self::is_blank(c.codepoint)).unwrap_or(0),
                false => 0,
            };
            let end = match l < last && !self.line_wrapped(l) {
                true => cells.iter().rposition(|c| !Self::is_blank(c.codepoint)).map_or(0, |i| i + 1),
                false => cells.len(),
            };
            rows.parts.push(RowPart { at: rows.chars.len(), line: l, col, len: end.saturating_sub(col), hard });
            rows.chars.extend(cells[col.min(end)..end].iter().map(|c| self.cell_char(c)));
        }
        rows
    }

    /// Whether absolute line `upper` and the one below are read together.
    fn joins_below(&self, upper: usize, join: Join) -> bool {
        let Some(below) = self.line_cells(upper + 1) else {
            return false;
        };
        if self.line_wrapped(upper) {
            return true;
        }
        if join == Join::Soft {
            return false;
        }
        let Some(above) = self.line_cells(upper) else {
            return false;
        };
        let Some(end) = above.iter().rposition(|c| !Self::is_blank(c.codepoint)) else {
            return false;
        };
        let Some(indent) = below.iter().position(|c| !Self::is_blank(c.codepoint)) else {
            return false;
        };
        if above.len() - 1 - end > LINK_EDGE_MARGIN {
            return false;
        }
        let last = self.cell_char(&above[end]);
        let next: Vec<char> = below[indent..]
            .iter()
            .map(|c| self.cell_char(c))
            .take_while(|&c| is_url_char(c))
            .collect();
        if next.is_empty() || row_starts_link(&next) {
            return false;
        }
        match join {
            Join::Path => Self::is_path_char(last) && Self::is_path_char(next[0]),
            _ => is_url_char(last) && continues_url(&next),
        }
    }

    /// The visible rows covered by `rows.chars[start..end]`.
    pub(super) fn link_spans(&self, rows: &LinkRows, start: usize, end: usize) -> Vec<LinkSpan> {
        rows.parts
            .iter()
            .filter_map(|part| {
                let (from, to) = (start.max(part.at), end.min(part.at + part.len));
                (from < to).then_some(())?;
                self.link_span(part.line, part.col + from - part.at, part.col + to - 1 - part.at)
            })
            .collect()
    }

    /// The span on absolute line `line`, if that line is on screen.
    pub(super) fn link_span(&self, line: usize, start_col: usize, end_col: usize) -> Option<LinkSpan> {
        let visible = self.rows + usize::from(self.scroll_fraction > 0.0);
        let row = line.checked_sub(self.abs_line(0)).filter(|&r| r < visible)?;
        Some(LinkSpan { row, start_col, end_col })
    }

    /// The spans of the OSC 8 link at `col` of absolute line `line`, followed
    /// onto adjacent rows: the same target on the last text of one row and the
    /// first text of the next.
    pub(super) fn osc8_spans(&self, line: usize, col: usize, hovered: &[Cell], link: &OscLink) -> Vec<LinkSpan> {
        let same = |c: &Cell| self.cell_link(c) == Some(link);
        let run = |cells: &[Cell], col: usize| {
            let start = cells[..col].iter().rposition(|c| !same(c)).map_or(0, |i| i + 1);
            let end = cells[col..].iter().position(|c| !same(c)).map_or(cells.len(), |i| col + i);
            (start, end)
        };
        let blank = |cells: &[Cell]| cells.iter().all(|c| Self::is_blank(c.codepoint));
        let (start, end) = run(hovered, col);
        let mut runs = vec![(line, start, end)];

        let (mut l, mut left) = (line, blank(&hovered[..start]));
        while left && l > self.first_line() && line - l < LINK_MAX_ROWS / 2 {
            let Some(cells) = self.line_cells(l - 1) else { break };
            let Some(text) = cells.iter().rposition(|c| !Self::is_blank(c.codepoint)).filter(|&i| same(&cells[i])) else {
                break;
            };
            let (start, end) = run(cells, text);
            l -= 1;
            runs.push((l, start, end));
            left = blank(&cells[..start]);
        }
        runs.reverse();

        let (mut l, mut right) = (line, blank(&hovered[end..]));
        while right && runs.len() < LINK_MAX_ROWS {
            let Some(cells) = self.line_cells(l + 1) else { break };
            let Some(text) = cells.iter().position(|c| !Self::is_blank(c.codepoint)).filter(|&i| same(&cells[i])) else {
                break;
            };
            let (start, end) = run(cells, text);
            l += 1;
            runs.push((l, start, end));
            right = blank(&cells[end..]);
        }

        runs.into_iter()
            .filter_map(|(l, start, end)| self.link_span(l, start, end - 1))
            .collect()
    }
}

/// Whether the text a hard-broken row would add looks like the rest of a URL
/// rather than prose: a digit or URL punctuation past its first character.
fn continues_url(part: &[char]) -> bool {
    let end = trim_trailing_punctuation(part, 0, part.len());
    part[..end]
        .iter()
        .skip(1)
        .any(|&c| c.is_ascii_digit() || matches!(c, '/' | '.' | '_' | '=' | '&' | '?' | '%' | '#' | '-'))
}

//! Shell prompt mark tracking for OSC 133 semantic prompt jump and output selection,
//! and the prompt-input helpers used by the AI bridge and click-to-move-cursor.

use super::*;

/// Prompts remembered for jump-to-prompt and output selection.
pub const MAX_PROMPTS: usize = 1000;

/// Shell-integration state for the AI bridge (OSC 778, OSC 133 `B` and `C`).
/// The grid only records it; the AI module and the app decide what it means.
#[derive(Default)]
pub struct AiTrack {
    /// AI bridge is armed only by a user submission at a known shell prompt.
    pub available: bool,
    pub direct: bool,
    /// The prompt is repainted on SIGWINCH instead of the private key chord.
    pub repaint_on_winch: bool,
    /// A line is thrown away with the private chord instead of Ctrl+C.
    pub abort_by_chord: bool,
    /// Litty threw the typed line away, and the shell has not yet ended it.
    /// The status it reports for that line is not a command's.
    pub line_dropped: bool,
    pub armed: bool,
    /// The shell marks a line anew at its Enter if the prompt has lost its marks,
    /// so what a theme drew over the old input mark is read then.
    marks_at_enter: bool,
    /// The prompt was erased together with its input mark and drawn without one.
    /// Only `133;B` sets a mark, and it ends this too.
    pub(super) input_mark_stale: bool,
    /// Enter was pressed at such a prompt: the shell tells whether the line, which
    /// the screen does not show for certain, was a question.
    pub(super) awaits_line: bool,
    /// The question it was, and `prompt_epoch` when the shell told so.
    pub late_question: Option<(String, u64)>,
    /// `prompt_epoch` when `request` came from a shell that may have marked the
    /// line anew since the Enter: the next prompt is one after that.
    pub request_epoch: Option<u64>,
    /// The next prompt came without a command for a line that Litty could not
    /// read: it was empty, or the shell dropped it.
    pub unread_line_dropped: bool,
    pub track: bool,
    pub command: Option<String>,
    pub request: Option<String>,
    /// The line that Enter was pressed on at a prompt: the command the shell
    /// starts next is one for the history, and `entered` gets it.
    pub entered_line: Option<EnteredLine>,
    pub entered: Option<String>,
    /// The pane's token, known to its shell alone: what it does not mark with
    /// it is no word of the shell for the AI bridge. `None` trusts nothing.
    token: Option<String>,
    /// The shell said that it prints its prompt, and no command ran since. The
    /// `133;B` of its prompt does not have the token, as some shells print it
    /// themselves, and a prompt variable is no place for a secret.
    pub(super) prompting: bool,
    /// The shell cannot say for each command that it starts (`133;C`), so the
    /// entered line ends the prompt: Bash before 4.4, with its DEBUG trap.
    enter_ends_prompt: bool,
    /// Such a shell was sent more than it reads at one prompt. A program may have
    /// read the rest, or it waits for the shell: a later line does not tell.
    pub(super) typed_ahead: bool,
    /// Ctrl+C was sent at the prompt, and the terminal dropped what was unread.
    /// Counts from the next prompt on: a line may just have started before it.
    pub(super) input_dropped: bool,
    /// Litty asked for the prompt to be drawn anew. Old Bash starts a row of its
    /// own for that, so one line feed before the new mark is no entered line.
    pub repaint_asked: bool,
    /// The last prompt is one for a line that continues a command (`133;A;k=s`):
    /// what is typed there is part of that command.
    pub(super) secondary: bool,
    /// Whether the input mark is the shell's own, at the first line of a command.
    pub(super) at_prompt: bool,
    /// The prompt indicators of a shell that prints them after `133;B` (nushell
    /// up to 0.117), as they show on screen.
    pub(super) indicators: Vec<String>,
}

/// The input at a prompt when Enter was pressed.
pub struct EnteredLine {
    text: String,
    /// The length of what is in front of the cursor. Behind it can be the rest
    /// of an older line that the shell proposes.
    before_cursor: usize,
    /// A line feed came since: the shell has drawn all that was typed.
    ended: bool,
    /// The input mark was stale. The shell draws and marks the line anew before it
    /// starts the command. What is read from that mark is the line if `text`, the
    /// whole row with its prompt, shows it: any program can print a mark.
    unread: bool,
}

impl EnteredLine {
    /// Whether the shell can have started `command` for this line. If the row
    /// was drawn anew since, with a shorter prompt for one, `command` was read
    /// from the wrong column.
    fn can_start(&self, command: &str) -> bool {
        if self.unread {
            return self.text.contains(command);
        }
        !self.text.is_empty()
            && command.starts_with(&self.text[..self.before_cursor])
            && (self.text.starts_with(command) || !self.ended && self.can_grow_to(command))
    }

    fn can_grow_to(&self, shown: &str) -> bool {
        !self.text.is_empty() && shown.starts_with(&self.text)
    }
}

const MAX_INDICATOR_BASE64: usize = 512;

/// Longest question a shell reports, in base64.
const MAX_QUESTION_BASE64: usize = 65536;

/// Longest prompt input read or deleted as a whole.
const MAX_INPUT: usize = 65536;

/// Longest scrollback text copied for the AI bridge, in bytes.
const MAX_SCROLLBACK_BYTES: usize = 256 * 1024;

/// Drop the oldest text of `out` until at most `max` bytes remain: whole lines,
/// or, when the newest line alone is longer, its start up to a blank, so that no
/// word (a token, say) is left half.
fn keep_newest(out: &mut String, max: usize) {
    let Some(excess) = out.len().checked_sub(max).filter(|&n| n > 0) else { return };
    // From `excess - 1`: a line that ends right there leaves exactly `max`. Not
    // the last byte: cutting after it would leave nothing.
    let searched = &out.as_bytes()[excess - 1..out.len() - 1];
    let after = |mark: u8| searched.iter().position(|&b| b == mark).map(|i| excess + i);
    let mut cut = after(b'\n').or_else(|| after(b' ')).unwrap_or(excess);
    while !out.is_char_boundary(cut) {
        cut += 1;
    }
    out.drain(..cut);
}

/// One shell prompt from OSC 133 marks, as absolute lines.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PromptMark {
    /// Line of the prompt (OSC 133;A).
    pub prompt: usize,
    /// First output line (OSC 133;C) and the line after the last (OSC 133;D).
    pub output: Option<(usize, Option<usize>)>,
    /// A question for the AI assistant was entered here. Kept with the line, so
    /// that a resize moves both.
    pub asked: bool,
}

impl PromptMark {
    /// Whether the prompt and its output are all on lines before `line`.
    pub(super) fn lies_before(&self, line: usize) -> bool {
        self.prompt < line && self.output.is_none_or(|(start, end)| start < line && end.is_none_or(|end| end <= line))
    }
}

impl AiTrack {
    /// Whether the chord is what throws away a line that may still be there.
    /// Otherwise it is Ctrl+C, which also reaches a shell stuck in a hook.
    pub fn by_chord(&self) -> bool {
        self.abort_by_chord && self.line_dropped
    }

    pub fn set_token(&mut self, token: &str) {
        self.token = Some(token).filter(|token| !token.is_empty()).map(str::to_owned);
    }

    /// Whether `given` is the pane's token. A plain comparison will do: what
    /// prints a wrong one cannot measure how long it took to be refused.
    pub(super) fn trusts(&self, given: &[u8]) -> bool {
        self.token.as_ref().is_some_and(|token| token.as_bytes() == given)
    }

    /// The base64 texts of `778;<token>;indicator`: emacs has one, vi mode two.
    pub(super) fn set_indicators(&mut self, encoded: &[&[u8]]) {
        self.indicators = encoded
            .iter()
            .take(2)
            .filter(|text| text.len() <= MAX_INDICATOR_BASE64)
            .filter_map(|text| String::from_utf8(super::control::decode_base64(text)?).ok())
            .filter(|text| !text.is_empty())
            .collect();
    }
}

/// What the screen shows behind the input mark.
struct PromptInput {
    text: String,
    /// Whether that is certain to be what was typed.
    certain: bool,
    /// The length of what is in front of the cursor.
    before_cursor: usize,
}

impl Grid {
    pub fn prompt_ready(&self) -> bool {
        self.prompt_input_mark.is_some() && !self.alt_active
    }

    /// `prompt_ready` at the prompt of the pane's own shell. A mark that another
    /// program printed, a shell on another machine say, is good for selecting
    /// and jumping, but the AI bridge reads no question there.
    pub fn shell_prompt_ready(&self) -> bool {
        self.prompt_ready() && self.ai.at_prompt
    }

    /// Whether the prompt was drawn anew without marks, so that nobody knows where
    /// its input starts until the shell marks it again.
    pub fn input_mark_stale(&self) -> bool {
        self.prompt_input_mark.is_some() && self.ai.input_mark_stale
    }

    /// The cells from `from` up to `to` (line, column) are erased. If that starts
    /// in front of the input mark, the prompt goes with it; what is typed is
    /// erased from the mark on. Only a shell that marks the line again at Enter
    /// can do without the old mark, and another program's prompt is not its own.
    fn note_erase(&mut self, from: (usize, usize), to: (usize, usize)) {
        if let Some(mark) = self.prompt_input_mark
            && self.ai.marks_at_enter
            && self.shell_prompt_ready()
            && from < mark
            && mark <= to
        {
            self.ai.input_mark_stale = true;
        }
    }

    /// `CSI J` in `mode`, with the cursor behind `col` cells of its row.
    pub(super) fn note_erase_in_display(&mut self, mode: usize, col: usize) {
        let (top, bottom, at) = (self.lines_pushed, self.lines_pushed + self.rows, (self.cursor_line(), col));
        match mode {
            0 => self.note_erase(at, (bottom, 0)),
            1 => self.note_erase((top, 0), at),
            2 => self.note_erase((top, 0), (bottom, 0)),
            _ => {}
        }
    }

    /// The same for `CSI K`.
    pub(super) fn note_erase_in_line(&mut self, mode: usize, col: usize) {
        let line = self.cursor_line();
        match mode {
            0 => self.note_erase((line, col), (line, self.cols)),
            1 => self.note_erase((line, 0), (line, col)),
            2 => self.note_erase((line, 0), (line, self.cols)),
            _ => {}
        }
    }

    /// Enter goes to the shell. At its prompt with a stale mark, the shell may
    /// report the line as a question; at any other, only what Litty read counts.
    pub fn await_unread_line(&mut self, asks: bool) {
        self.ai.awaits_line = asks && self.ai.available && self.shell_prompt_ready() && self.input_mark_stale();
    }

    /// What the integration script tells Litty: `init` with how it handles the
    /// line, `prompt`, `indicator`, and `yo` with a question.
    pub(super) fn shell_message(&mut self, message: &[&[u8]]) {
        let option = |name: &[u8]| message[1..].contains(&name);
        match message.first().copied().unwrap_or_default() {
            b"init" => {
                self.ai.available = true;
                self.ai.direct = option(b"direct");
                self.ai.abort_by_chord = option(b"abort-chord");
                self.ai.repaint_on_winch = option(b"winch");
                self.ai.enter_ends_prompt = option(b"enter-ends-prompt");
                self.ai.marks_at_enter = option(b"marks-at-enter");
                self.ai.awaits_line = false;
                self.ai.typed_ahead = false;
                self.ai.input_dropped = false;
                self.ai.indicators.clear();
            }
            b"prompt" => {
                self.ai.prompting = true;
                self.ai.awaits_line = false;
                if self.drop_unread_line() {
                    self.ai.track = false;
                    self.ai.unread_line_dropped = true;
                }
                self.ai.typed_ahead &= !std::mem::take(&mut self.ai.input_dropped);
            }
            b"indicator" => self.ai.set_indicators(&message[1..]),
            b"yo" if (self.ai.armed || self.ai.awaits_line) && !self.alt_active => {
                let unread = !std::mem::take(&mut self.ai.armed);
                self.ai.awaits_line = false;
                self.drop_unread_line();
                if let Some(payload) = message.get(1).filter(|payload| payload.len() <= MAX_QUESTION_BASE64)
                    && let Some(bytes) = super::control::decode_base64(payload)
                    && let Ok(question) = String::from_utf8(bytes)
                {
                    if unread {
                        self.ai.track = false;
                        self.ai.line_dropped = false;
                        self.mark_question();
                        self.ai.late_question = Some((question, self.prompt_epoch));
                    } else {
                        self.ai.request = Some(question);
                        self.ai.request_epoch = self.ai.marks_at_enter.then_some(self.prompt_epoch);
                    }
                }
            }
            _ => {}
        }
    }

    /// Input that enters a line is on its way to the pane's program, with
    /// `more` behind that line.
    pub fn line_entered(&mut self, more: bool) {
        if self.ai.enter_ends_prompt {
            // What comes in before the end mark, or after a Ctrl+C, can be read
            // at this prompt or at a later one.
            let interrupted = std::mem::take(&mut self.ai.input_dropped);
            self.ai.typed_ahead |= more || interrupted || !self.shell_prompt_ready();
            self.end_shell_prompt();
        }
    }

    /// Ctrl+C is on its way to the pane's program.
    pub fn interrupt_sent(&mut self) {
        self.ai.awaits_line = false;
        self.drop_unread_line();
        // At a prompt it is a signal; a program may read it as a key.
        self.ai.input_dropped |= self.ai.enter_ends_prompt && self.shell_prompt_ready();
    }

    /// What a line feed tells of the line at the prompt.
    pub(super) fn line_feed_at_prompt(&mut self) {
        if self.ai.typed_ahead {
            self.line_feed_after_typing_ahead();
        }
        if self.ai.entered_line.as_ref().is_some_and(|line| !line.ended) {
            self.end_entered_line();
        }
    }

    /// The echo of the last keys can come after the Enter, but not after the
    /// line feed that ends the line.
    fn end_entered_line(&mut self) {
        self.keep_mark_of_read_line();
        let shown = self.read_prompt_input().text;
        if let Some(line) = &mut self.ai.entered_line {
            line.ended = true;
            if !line.unread && line.can_grow_to(&shown) {
                line.text = shown;
            }
        }
    }

    /// A line feed behind the input at a prompt, after a line was typed ahead:
    /// the shell has read that line, and what follows is its output. Between two
    /// rows of wrapped input the line editor only moves the cursor.
    fn line_feed_after_typing_ahead(&mut self) {
        if self.shell_prompt_ready() && !self.line_wrapped(self.cursor_line()) && !std::mem::take(&mut self.ai.repaint_asked) {
            self.end_shell_prompt();
        }
    }

    /// Nothing shown from here on is input at the shell's prompt, until it says
    /// that it prints the next one.
    fn end_shell_prompt(&mut self) {
        self.ai.prompting = false;
        self.ai.at_prompt = false;
    }

    /// For a redraw that never came: what follows the old mark is not input.
    pub fn forget_prompt_input(&mut self) {
        self.prompt_input_mark = None;
    }

    /// Where the typed text starts: at the `133;B` mark, or after the indicator
    /// that the shell printed behind it.
    fn input_start(&self) -> Option<(usize, usize)> {
        if self.ai.input_mark_stale {
            return None;
        }
        self.typed_from().map(|at| self.past_full_row(at))
    }

    /// The place behind the last column is the start of the next row, once the
    /// cursor has gone there.
    pub(super) fn past_full_row(&self, (line, col): (usize, usize)) -> (usize, usize) {
        if col >= self.cols && self.cursor_line() > line { (line + 1, 0) } else { (line, col) }
    }

    /// `input_start`, where a full row still ends behind its last column.
    fn typed_from(&self) -> Option<(usize, usize)> {
        let (line, col) = self.prompt_input_mark?;
        // Most shells report no indicator: nothing is read or allocated.
        if self.ai.indicators.is_empty() {
            return Some((line, col));
        }
        let mut before = String::new();
        for cell in self.line_cells(line)?.iter().take(col).filter(|c| c.codepoint != 0) {
            self.push_cell_text(cell, &mut before);
        }
        // An indicator in front of the mark: it is not behind it as well.
        if self.ai.indicators.iter().any(|shown| before.ends_with(shown.as_str())) {
            return Some((line, col));
        }
        let longest = self.ai.indicators.iter().filter_map(|shown| Some((shown.len(), self.end_of(shown, line, col)?))).max_by_key(|&(len, _)| len);
        Some(longest.map_or((line, col), |(_, end)| end))
    }

    /// The cell behind `text`, if the screen shows it from `line` and `col` on.
    fn end_of(&self, text: &str, mut line: usize, mut col: usize) -> Option<(usize, usize)> {
        let mut shown = String::new();
        while shown.len() < text.len() {
            let cells = self.line_cells(line)?;
            if let Some(cell) = cells.get(col) {
                if cell.codepoint != 0 {
                    self.push_cell_text(cell, &mut shown);
                }
                col += 1;
            } else if self.line_wrapped(line) {
                (line, col) = (line + 1, 0);
            } else {
                return None;
            }
        }
        (shown == text).then_some((line, col))
    }

    /// Append the text of `cells[from..to]`, the cells of absolute line `line`.
    /// A tab or a cursor jump leaves the cells it goes over empty: on screen
    /// they are blanks, so they are blanks here, or two columns would read as
    /// one word. The second cell of a wide character is no blank.
    fn push_line_text(&self, line: usize, cells: &[Cell], from: usize, to: usize, out: &mut String) {
        for col in from..to.min(cells.len()) {
            let cell = &cells[col];
            if cell.codepoint != 0 {
                self.push_cell_text(cell, out);
            } else if !(col > 0 && is_wide_cp(cells[col - 1].codepoint) || self.is_wide_wrap_padding(line, col)) {
                out.push(' ');
            }
        }
    }

    /// Rows between the start of the current prompt (`133;A`) and the cursor, so a
    /// multi-line prompt can be erased as a whole. Zero without a current prompt.
    pub fn prompt_rows_above_cursor(&self) -> usize {
        self.prompts
            .last()
            .filter(|p| p.output.is_none())
            .map_or(0, |p| self.cursor_line().saturating_sub(p.prompt))
    }

    /// Where the input ends on a row that does not wrap, `cells` from `first` on,
    /// and whether that is certain. A right prompt reaches the row's edge, and the
    /// shell moves the cursor to it: the cells between hold nothing, unlike blanks
    /// that were typed.
    fn input_end(&self, line: usize, cells: &[Cell], first: usize) -> (usize, bool) {
        // The last column stays free in zsh.
        const EDGE: usize = 2;
        let Some(last) = cells.iter().rposition(|c| !Self::is_blank(c.codepoint)).filter(|&last| last >= first) else {
            return (cells.len(), true);
        };
        let skipped = |col: usize| {
            cells[col].codepoint == 0
                && !(col > 0 && is_wide_cp(cells[col - 1].codepoint) || self.is_wide_wrap_padding(line, col))
        };
        let gap_end = (first..last).rev().find(|&col| skipped(col));
        let Some(gap_end) = gap_end else {
            // The shell can also have typed blanks over an old line's rest.
            let blanks = cells[first..last].windows(2).any(|pair| pair.iter().all(|c| c.codepoint == b' ' as u32));
            return (cells.len(), last + EDGE < cells.len() || !blanks);
        };
        if last + EDGE < cells.len() {
            return (cells.len(), false);
        }
        let gap = (first..=gap_end).rev().find(|&col| !skipped(col)).map_or(first, |col| col + 1);
        (gap, !(first..gap).any(skipped))
    }

    /// Whole editable input, including text after the cursor and soft-wrapped rows.
    pub fn full_prompt_input(&self) -> String {
        self.read_prompt_input().text
    }

    /// The command that was entered, as the shell starts it. `None` when the
    /// screen does not show for certain what it was: over several lines, where a
    /// line break and the prompt of the next line look like input, or with a gap
    /// that is no blank. A wrong entry could be run from the history.
    pub(super) fn entered_command(&self) -> Option<String> {
        let PromptInput { text, certain, .. } = self.read_prompt_input();
        (certain && !text.is_empty() && !text.contains('\n') && !text.ends_with('\\')).then_some(text)
    }

    /// `full_prompt_input`, and what is known of it.
    fn read_prompt_input(&self) -> PromptInput {
        let mut text = String::new();
        let mut before_cursor = 0;
        let Some((start, col)) = self.input_start() else {
            return PromptInput { text, certain: false, before_cursor };
        };
        let mut certain = true;
        let mut line = start;
        let cursor = self.lines_pushed + self.cur.row;
        while let Some(cells) = self.line_cells(line) {
            let first = if line == start { col } else { 0 };
            let wrapped = self.line_wrapped(line);
            let (end, sure) = if wrapped { (cells.len(), true) } else { self.input_end(line, cells, first) };
            certain &= sure;
            if line == cursor {
                let at = (self.cur.col + usize::from(self.wrap_pending)).clamp(first, end.max(first));
                self.push_line_text(line, cells, first, at, &mut text);
                before_cursor = text.len();
                self.push_line_text(line, cells, at, end, &mut text);
            } else {
                self.push_line_text(line, cells, first, end, &mut text);
            }
            if !wrapped {
                if line >= cursor {
                    break;
                }
                let trimmed = text.trim_end_matches(' ').len();
                text.truncate(trimmed);
                text.push('\n');
            }
            line += 1;
            if line >= self.lines_pushed + self.rows || text.len() > MAX_INPUT {
                certain &= text.len() <= MAX_INPUT;
                break;
            }
        }
        text.truncate(text.trim_end().len());
        before_cursor = before_cursor.min(text.len());
        PromptInput { text, certain, before_cursor }
    }

    /// Enter was pressed. At the shell's prompt its line is one for the history,
    /// once the shell starts it: until then the row can show more than was typed,
    /// and at a program's question it never does.
    pub fn note_entered_line(&mut self) {
        self.ai.entered_line = self.shell_prompt_ready().then(|| {
            let PromptInput { text, before_cursor, .. } = self.read_prompt_input();
            let unread = self.input_mark_stale();
            let text = if unread { self.row_with_cursor() } else { text };
            EnteredLine { text, before_cursor, ended: false, unread }
        });
    }

    /// The text of the cursor's row, with those it wraps from and to.
    fn row_with_cursor(&self) -> String {
        let mut line = self.cursor_line();
        while line > self.first_line() && self.line_wrapped(line - 1) {
            line -= 1;
        }
        let mut text = String::new();
        while let Some(cells) = self.line_cells(line).filter(|_| text.len() <= MAX_INPUT) {
            self.push_line_text(line, cells, 0, cells.len(), &mut text);
            if !self.line_wrapped(line) {
                break;
            }
            line += 1;
        }
        text
    }

    /// Litty has read the entered line, or it did not see the Enter. Then the mark
    /// of that time stays good for this line, also when a theme since drew a
    /// shorter prompt for it without marks.
    fn keep_mark_of_read_line(&mut self) {
        if !self.ai.entered_line.as_ref().is_some_and(|line| line.unread) {
            self.ai.input_mark_stale = false;
        }
    }

    /// Forgets an entered line that Litty could not read, as no command follows
    /// it. Returns whether there was one.
    fn drop_unread_line(&mut self) -> bool {
        self.ai.entered_line.take_if(|line| line.unread).is_some()
    }

    /// Notes the input of the command that the shell starts (`133;C`), when an
    /// Enter at its prompt asked for that.
    pub(super) fn record_entered_command(&mut self) {
        self.keep_mark_of_read_line();
        if let Some(line) = self.ai.entered_line.take().filter(|_| !self.alt_active) {
            self.ai.entered = self.entered_command().filter(|command| line.can_start(command));
        }
    }

    /// The user entered a question at the current prompt.
    pub fn mark_question(&mut self) {
        if let Some(prompt) = self.prompts.last_mut() {
            prompt.asked = true;
        }
    }

    /// `extract_scrollback_lines`, but nothing from before the last question. If
    /// its line is gone, or a cleared screen was written over since, that is the
    /// last command with its output.
    pub fn extract_since_question(&self, max_lines: usize) -> String {
        let question = self.prompts.iter().rposition(|p| p.asked);
        let in_order = |&i: &usize| self.prompts[i..].windows(2).all(|pair| pair[0].prompt <= pair[1].prompt);
        let from = question.filter(in_order).or_else(|| self.prompts.iter().rposition(|p| p.output.is_some()));
        from.map_or_else(String::new, |i| self.extract_lines_from(self.prompts[i].prompt, max_lines))
    }

    /// A bounded copy of recent logical lines, excluding the current prompt.
    pub fn extract_scrollback_lines(&self, max_lines: usize) -> String {
        self.extract_lines_from(0, max_lines)
    }

    /// The last `max_lines` logical lines from absolute line `from` on.
    fn extract_lines_from(&self, from: usize, max_lines: usize) -> String {
        if self.alt_active || max_lines == 0 {
            return String::new();
        }
        let end = self
            .prompts
            .last()
            .map(|p| p.prompt)
            .unwrap_or(self.lines_pushed + self.cur.row);
        let end = end.min(self.lines_pushed + self.rows);
        let mut start = end;
        let mut count = 0;
        let limit = max_lines.min(1000);
        let first = self.first_line().max(from);
        while start > first && count < limit {
            start -= 1;
            if start == first || !self.line_wrapped(start - 1) {
                count += 1;
            }
            // Bound even a pathological single wrapped logical line.
            if end - start >= 4000 {
                break;
            }
        }
        let mut out = String::new();
        for line in start..end {
            if let Some(cells) = self.line_cells(line) {
                let before = out.len();
                self.push_line_text(line, cells, 0, cells.len(), &mut out);
                if !self.line_wrapped(line) {
                    let trimmed = out[before..].trim_end_matches(' ').len();
                    out.truncate(before + trimmed);
                    out.push('\n');
                }
            }
            // Cut in batches: at most twice the limit is held, and moving the
            // text stays linear.
            if out.len() > 2 * MAX_SCROLLBACK_BYTES {
                keep_newest(&mut out, MAX_SCROLLBACK_BYTES);
            }
        }
        keep_newest(&mut out, MAX_SCROLLBACK_BYTES);
        crate::terminal::text::strip_controls(&out)
    }

    /// Extract text typed by user on the active prompt line (before the cursor).
    pub fn current_prompt_input(&self) -> String {
        if self.cur.row >= self.rows || self.cols == 0 {
            return String::new();
        }
        let (cmd_start, _) = self.prompt_command_range();
        let r = self.display_row(self.cur.row);
        let end_col = self.cur.col.min(r.len());
        if cmd_start >= end_col {
            return String::new();
        }
        let mut text = String::new();
        self.push_line_text(self.abs_line(self.cur.row), r, cmd_start, end_col, &mut text);
        text.trim().to_string()
    }

    /// Returns the column range `(cmd_start_col, cmd_end_col)` for the active command line on `self.cur.row`.
    pub fn prompt_command_range(&self) -> (usize, usize) {
        if self.cur.row >= self.rows || self.cols == 0 {
            return (0, 0);
        }
        let r = self.display_row(self.cur.row);
        let cur_col = self.cur.col.min(self.cols);
        let cursor = cur_col + usize::from(self.wrap_pending);
        let cmd_start = match self.input_start() {
            // Shell integration (OSC 133;B) marked exactly where the input begins.
            Some((line, col)) if line == self.abs_line(self.cur.row) && col <= cursor => col,
            _ => self.guess_command_start(r, cur_col),
        };

        let last_non_blank = r[cmd_start..]
            .iter()
            .rposition(|c| !Self::is_blank(c.codepoint))
            .map(|idx| cmd_start + idx + 1)
            .unwrap_or(cmd_start);

        let cmd_end = last_non_blank.max(cur_col).min(self.cols);
        (cmd_start, cmd_end)
    }

    /// Guess where the command input starts on a prompt line from common prompt
    /// glyphs (Powerline separators, `$`, `%`, `❯`, ...) when no OSC 133 mark exists.
    pub(super) fn guess_command_start(&self, r: &[Cell], cur_col: usize) -> usize {
        // 1. Check for Powerline segment separator U+E0B0 ('') before or at cursor
        let mut pl_end = None;
        if let Some(last_pl) = r.iter().take(cur_col + 1).rposition(|c| c.codepoint == 0xE0B0) {
            let mut sc = last_pl + 1;
            while sc < self.cols && Self::is_blank(r[sc].codepoint) {
                sc += 1;
            }
            if sc < self.cols
                && matches!(
                    char::from_u32(r[sc].codepoint),
                    Some('$' | '%' | '#' | '❯' | '>' | '➜')
                )
            {
                sc += 1;
                while sc < self.cols && Self::is_blank(r[sc].codepoint) {
                    sc += 1;
                }
            }
            pl_end = Some(sc.min(cur_col));
        }

        // 2. Search for standard prompt signs using exact column-level matching
        let mut sign_end = None;
        const PROMPT_SIGNS: &[&[char]] = &[
            &['❯', ' '],
            &['➜', ' '],
            &['%', ' '],
            &['$', ' '],
            &['#', ' '],
            &['>', ' '],
            &[':', ' '],
            &['λ', ' '],
            &['»', ' '],
            &['›', ' '],
            &['>', '>', '>', ' '],
        ];

        let search_limit = (cur_col + 1).min(r.len());
        for &sign in PROMPT_SIGNS {
            let sign_len = sign.len();
            if search_limit >= sign_len {
                for i in (0..=search_limit - sign_len).rev() {
                    let matches = sign.iter().enumerate().all(|(k, &ch)| {
                        r[i + k].codepoint == ch as u32
                    });
                    if matches {
                        let end = i + sign_len;
                        if sign_end.is_none_or(|cur| end > cur) {
                            sign_end = Some(end);
                        }
                        break;
                    }
                }
            }
        }

        if sign_end.is_none() {
            for &sym in &['❯', '➜', '%', '$', '#', '>', 'λ', '»', '›'] {
                if let Some(pos) = r[..search_limit].iter().rposition(|c| c.codepoint == sym as u32) {
                    let end = pos + 1;
                    if end <= cur_col {
                        let mut sc = end;
                        while sc < self.cols && Self::is_blank(r[sc].codepoint) {
                            sc += 1;
                        }
                        sign_end = Some(sc.min(cur_col));
                        break;
                    }
                }
            }
        }

        pl_end.or(sign_end).unwrap_or(0).min(cur_col)
    }

    /// Move within the active command, including wrapped rows and explicit newlines.
    pub fn calculate_cursor_movement_to(&self, pane_row: usize, pane_col: usize) -> Option<Vec<u8>> {
        // Nor where a prompt without marks ends.
        if self.alt_active || self.display_offset != 0 || self.input_mark_stale()
            || self.cur.row >= self.rows || pane_row >= self.rows || self.cols == 0
        {
            return None;
        }
        // OSC 133;B identifies editable input even across hard line breaks.
        // Without integration, only soft wraps reliably belong to the same input.
        let marked = self.input_start();
        if marked.is_some_and(|(_, col)| col >= self.cols) {
            // Nothing is typed yet behind a prompt that fills its row.
            return None;
        }
        let input_start = marked.and_then(|(line, col)| {
            line.checked_sub(self.lines_pushed)
                .filter(|&row| row <= self.cur.row && row < self.rows)
                .map(|row| (row, col))
        });
        let mut first = input_start.map_or(self.cur.row, |(row, _)| row);
        while input_start.is_none() && first > 0 && self.line_wrapped(self.abs_line(first - 1)) {
            first -= 1;
        }
        let mut last = self.cur.row;
        if input_start.is_some() {
            // Shell editors can leave the cursor above the end of the buffer.
            last = (self.cur.row..self.rows).rfind(|&row| {
                self.display_row(row).iter().any(|c| !Self::is_blank(c.codepoint))
            }).unwrap_or(self.cur.row);
        }
        while last + 1 < self.rows && self.line_wrapped(self.abs_line(last)) {
            last += 1;
        }
        if pane_row < first || pane_row > last {
            return None;
        }
        let start = match marked {
            Some((line, col)) if line == self.abs_line(first) => col.min(self.cols),
            _ => self.guess_command_start(self.display_row(first),
                if first == self.cur.row { self.cur.col.min(self.cols) } else { self.cols }),
        };
        let end = self.display_row(last).iter()
            .rposition(|c| !Self::is_blank(c.codepoint))
            .map_or(0, |col| col + 1)
            .max(if last == self.cur.row { self.cur.col.min(self.cols) } else { 0 });
        let lower = if pane_row == first { start } else { 0 };
        let row_end = |r: usize| {
            if self.line_wrapped(self.abs_line(r)) {
                self.cols
            } else {
                self.display_row(r).iter()
                    .rposition(|c| !Self::is_blank(c.codepoint)).map_or(0, |col| col + 1)
                    .max(if r == self.cur.row { self.cur.col.min(self.cols) } else { 0 })
            }
        };
        let upper = if pane_row == last { end.max(lower) } else { row_end(pane_row).max(lower) };
        let mut target_col = pane_col.clamp(lower, upper);
        let row = self.display_row(pane_row);
        if target_col > lower && target_col < self.cols
            && row[target_col].codepoint == 0 && is_wide_cp(row[target_col - 1].codepoint)
        {
            target_col -= 1;
        }
        let current = (self.cur.row, self.cur.col.min(self.cols));
        let target = (pane_row, target_col);
        if current == target {
            return None;
        }
        let (from, to, seq) = if target < current {
            (target, current, if self.modes.app_cursor { b"\x1bOD" } else { b"\x1b[D" })
        } else {
            (current, target, if self.modes.app_cursor { b"\x1bOC" } else { b"\x1b[C" })
        };
        let mut count = 0;
        for r in from.0..=to.0 {
            let begin = if r == from.0 { from.1 } else { 0 };
            // The input mark can sit past the row's last non-blank cell.
            let end = if r == to.0 { to.1 } else { row_end(r).max(begin) };
            if r < to.0 && !self.line_wrapped(self.abs_line(r)) {
                count += 1; // One horizontal shell movement crosses a literal newline.
            }
            count += self.display_row(r)[begin..end].iter()
                .filter(|c| c.codepoint != 0).count();
        }
        Some(seq.repeat(count.max(1)))
    }

    /// Calculate bytes to delete all text on the command line before the cursor.
    /// If at a shell prompt, returns the exact number of backspaces needed to clear
    /// from the prompt end up to the cursor, over the rows a long command wraps
    /// to, without affecting the prompt.
    /// In alternate screen mode, returns `Ctrl+U` (`\x15`). `None` leaves the key
    /// to the shell.
    pub fn calculate_delete_before_cursor(&self) -> Option<Vec<u8>> {
        if self.alt_active {
            return Some(vec![0x15]); // Ctrl+U
        }
        if self.cur.row >= self.rows || self.cols == 0 || self.input_mark_stale() {
            return None;
        }
        let last = self.cursor_line();
        // With a wrap pending, the cursor is past the character it sits on.
        let cur_col = if self.wrap_pending { self.cols } else { self.cur.col.min(self.cols) };
        let mut first = last;
        while first > self.first_line() && self.line_wrapped(first - 1) {
            first -= 1;
        }
        let (first, start) = match self.input_start() {
            Some((line, col)) if (first..last).contains(&line) || line == last && col <= cur_col => (line, col),
            _ => {
                let end = if first == last { cur_col } else { self.cols };
                (first, self.guess_command_start(self.line_cells(first)?, end))
            }
        };
        let mut count = 0;
        for line in first..=last {
            let cells = self.line_cells(line)?;
            let to = if line == last { cur_col } else { cells.len() };
            let from = if line == first { start.min(to) } else { 0 };
            count += cells[from..to].iter().filter(|c| c.codepoint != 0).count();
        }
        (count > 0).then(|| vec![0x7f; count.min(MAX_INPUT)])
    }

    /// Calculate bytes to delete all text on the command line after the cursor.
    /// Sends `Ctrl+K` (`\x0b`, standard kill-line).
    #[allow(dead_code)]
    pub fn calculate_delete_after_cursor(&self) -> Option<Vec<u8>> {
        if self.alt_active {
            return Some(vec![0x0b]);
        }
        if self.cur.row >= self.rows || self.cols == 0 {
            return Some(vec![0x0b]);
        }
        let (_, cmd_end) = self.prompt_command_range();
        let cur_col = self.cur.col.min(self.cols);
        if cur_col >= cmd_end {
            return None;
        }
        Some(vec![0x0b])
    }

    /// Absolute line of the cursor (independent of the viewport).
    pub(super) fn cursor_line(&self) -> usize {
        self.lines_pushed + self.cur.row
    }

    /// Track OSC 133 `A` (prompt), `C` (output starts) and `D` (output ends).
    pub(super) fn record_prompt_mark(&mut self, kind: Option<u8>) {
        let line = self.cursor_line();
        match kind {
            Some(b'A') => {
                if self.prompts.last().is_some_and(|p| p.prompt == line) {
                    return;
                }
                if self.prompts.len() == MAX_PROMPTS {
                    self.prompts.remove(0);
                    self.settled_prompts = self.settled_prompts.saturating_sub(1);
                }
                self.prompts.push(PromptMark { prompt: line, output: None, asked: false });
            }
            Some(b'C') => {
                if let Some(p) = self.prompts.last_mut() {
                    p.output = Some((line, None));
                }
            }
            Some(b'D') => {
                // Output that did not end in a newline still owns the cursor line.
                let end = line + usize::from(self.cur.col > 0);
                if let Some(PromptMark { output: Some((_, e @ None)), .. }) = self.prompts.last_mut() {
                    *e = Some(end);
                }
            }
            _ => {}
        }
    }

    /// Jump to the previous (`delta < 0`) or next prompt relative to the top of
    /// the viewport. Returns `false` when there is none in that direction.
    pub fn jump_to_prompt(&mut self, delta: isize) -> bool {
        if self.alt_active {
            return false;
        }
        let top = self.lines_pushed - self.display_offset;
        let first = self.first_line();
        let mut lines = self.prompts.iter().map(|p| p.prompt).filter(|&l| l >= first);
        let target = if delta < 0 { lines.rfind(|&l| l < top) } else { lines.find(|&l| l > top) };
        match target {
            Some(line) => {
                self.scroll_to_line(line);
                true
            }
            // Past the last prompt: back to the live screen.
            None if delta > 0 && self.display_offset != 0 => {
                self.scroll_to_line(self.lines_pushed);
                true
            }
            None => false,
        }
    }

    /// Select the output of the most recent finished command (OSC 133 C..D) and
    /// return its text, scrolling it into view.
    pub fn select_last_output(&mut self) -> Option<String> {
        let first = self.first_line();
        let (start, end) = self.prompts.iter().rev().find_map(|p| match p.output {
            Some((s, Some(e))) if e > s && s >= first => Some((s, e)),
            _ => None,
        })?;
        self.selection = Some(Selection { start: (start, 0), end: (end - 1, self.cols - 1) });
        let top = self.lines_pushed - self.display_offset;
        if start < top || start >= top + self.rows {
            self.scroll_to_line(start);
        }
        self.all_dirty = true;
        self.selected_text()
    }
}

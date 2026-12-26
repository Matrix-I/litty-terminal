//! `vte::Perform` implementation: translates ANSI / VT escape sequences
//! into state mutations on the Grid.

use std::borrow::Cow;
use std::io::Write;
use vte::{Params, Perform};

use super::*;
use super::control::{MAX_TITLE_BYTES, cut_at_char, decode_base64, is_local_host, lossy_join, parse_osc7_path, split_file_uri};

/// The parameters vte splits an OSC into at most (its `MAX_OSC_PARAMS`).
const MAX_OSC_PARAMS: usize = 16;

/// Stands for `;` once vte has no parameter left for another field. No UTF-8
/// text holds this byte.
const OSC_SEPARATOR: u8 = 0xFF;

/// Whether `action` with these intermediates (vte files the private markers
/// `< = > ?` among them) is a CSI sequence that is implemented here. With any
/// other it is another command, such as `CSI > Ps T` (xterm's title modes),
/// which must not run as the one without. SGR checks its own.
fn is_known_csi(intermediates: &[u8], action: char) -> bool {
    match intermediates {
        [] => true,
        // DECSED and DECSEL erase like ED and EL: no cell is protected.
        b"?" => matches!(action, 'J' | 'K' | 'h' | 'l' | 'n' | 'u'),
        b">" => matches!(action, 'c' | 'n' | 'u'),
        b"=" => matches!(action, 'c' | 'u'),
        b"<" => action == 'u',
        b" " => action == 'q',
        b"!" => action == 'p',
        b"?$" => action == 'p',
        _ => false,
    }
}

impl Grid {
    /// The byte of an OSC string to hand to vte for `b`. vte drops the fields
    /// after its last parameter, so later separators are marked: everything
    /// then stays in that parameter, and `osc_dispatch` splits it again.
    pub(super) fn osc_byte(&mut self, b: u8) -> u8 {
        match b {
            b';' if usize::from(self.osc_separators) < MAX_OSC_PARAMS - 1 => {
                self.osc_separators += 1;
                b
            }
            b';' => OSC_SEPARATOR,
            // A real one must not split a field. 0xFE is no more text than it.
            OSC_SEPARATOR => 0xFE,
            _ => b,
        }
    }

    /// DECSC and `CSI s`.
    fn save_cursor(&mut self) {
        self.saved = Cursor { wrap_pending: self.wrap_pending, ..self.cur };
    }

    /// DECRC and `CSI u`.
    fn restore_cursor(&mut self) {
        self.cur = Cursor { wrap_pending: false, ..self.saved };
        self.clamp_cursor();
        // A wider screen since the save has room after the cursor again.
        self.wrap_pending = self.saved.wrap_pending && self.cur.col + 1 == self.cols;
    }
}

impl Grid {
    /// DECSTR (`CSI ! p`), as xterm does it: the screen, the scrollback and the
    /// cursor position stay. Unlike a VT510, autowrap goes back to its default,
    /// which is on.
    fn soft_reset(&mut self) {
        self.modes.cursor_visible = true;
        self.modes.cursor_shape = 0;
        self.modes.app_cursor = false;
        self.modes.insert_mode = false;
        self.modes.autowrap = true;
        self.modes.modify_other_keys = 0;
        self.scroll_top = 0;
        self.scroll_bot = self.rows - 1;
        self.sgr_flat(&[0]);
        self.cur.origin_mode = false;
        self.cur.line_drawing = false;
        // What DECRC restores is now the home position with a plain pen.
        self.saved = Cursor::default();
        self.mark(self.cur.row);
    }
}

impl Perform for Grid {
    fn print(&mut self, c: char) {
        self.ground = true;
        let c = if self.cur.line_drawing { dec_line_drawing(c) } else { c };
        let cp = c as u32;
        if is_narrow_plain(cp) && !self.joiner {
            self.put_char(cp, 1);
        } else if let Some((codepoint, w)) = self.char_cell(c) {
            self.put_char(codepoint, w);
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                self.cur.col = self.cur.col.saturating_sub(1);
                self.wrap_pending = false;
            }
            0x07 => self.bell = true,
            0x09 => self.tab_forward(1),
            0x0A..=0x0C => {
                self.linefeed();
                self.wrap_pending = false;
            }
            0x0D => {
                self.cur.col = 0;
                self.wrap_pending = false;
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        self.ground = true;
        if action == 'm' {
            let first = params.iter().next().map_or(0, |p| p[0]);
            match intermediates {
                [] => self.sgr(params),
                // XTMODKEYS: `CSI > 4 ; level m` sets modifyOtherKeys; `CSI > 4 m` and
                // `CSI > m` reset it.
                b">" if first == 4 => {
                    self.modes.modify_other_keys = params.iter().nth(1).map_or(0, |p| p[0].min(2) as u8);
                }
                b">" if first == 0 => self.modes.modify_other_keys = 0,
                // XTQMODKEYS: `CSI ? 4 m`.
                b"?" if first == 4 => {
                    let level = self.modes.modify_other_keys;
                    let _ = write!(self.response, "\x1b[>4;{level}m");
                }
                _ => {}
            }
            return;
        }
        if !is_known_csi(intermediates, action) {
            return;
        }

        // Flatten the first value of each param into a fixed stack array.
        let mut p = [0u16; 16];
        let mut n = 0;
        for sp in params.iter() {
            if n < p.len() {
                p[n] = sp[0];
                n += 1;
            }
        }
        let raw = |i: usize| if i < n { p[i] as usize } else { 0 };
        let arg = |i: usize, d: usize| match raw(i) {
            0 => d,
            v => v,
        };
        let private = intermediates.first() == Some(&b'?');
        let (rows, cols) = (self.rows, self.cols);
        // Before the reset below: REP continues from a pending wrap.
        if action == 'b' && intermediates.is_empty() {
            self.repeat_previous(arg(0, 1));
            return;
        }
        // Behind a full row, the cursor is past the character it sits on.
        let cursor_col = self.cur.col + usize::from(self.wrap_pending);
        // As in xterm, the wrap a full row leaves pending ends where the cursor
        // moves or text is erased, shifted or scrolled. Anything else, such as
        // a mode, a report or a save, leaves it.
        if matches!(action, '@' | 'A'..='H' | 'I'..='M' | 'P' | 'S' | 'T' | 'X' | 'Z' | '`' | 'a' | 'd' | 'e' | 'f' | 'r') {
            self.wrap_pending = false;
        }

        match action {
            'A' => self.cursor_up(arg(0, 1)),
            'B' | 'e' => self.cursor_down(arg(0, 1)),
            'C' | 'a' => self.cur.col = (self.cur.col + arg(0, 1)).min(cols - 1),
            'D' => self.cur.col = self.cur.col.saturating_sub(arg(0, 1)),
            'E' => {
                self.cursor_down(arg(0, 1));
                self.cur.col = 0;
            }
            'F' => {
                self.cursor_up(arg(0, 1));
                self.cur.col = 0;
            }
            'G' | '`' => self.cur.col = (arg(0, 1) - 1).min(cols - 1),
            'd' => self.goto_row(arg(0, 1)),
            'H' | 'f' => {
                self.goto_row(arg(0, 1));
                self.cur.col = (arg(1, 1) - 1).min(cols - 1);
            }
            'I' => self.tab_forward(arg(0, 1)),
            'Z' => self.tab_backward(arg(0, 1)),
            'g' => match raw(0) {
                0 => self.tab_stops.set(self.cur.col, false),
                3 => self.tab_stops.clear(),
                _ => {}
            },
            'J' => {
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
            'K' => {
                let (r, c) = (self.cur.row, self.cur.col);
                self.note_erase_in_line(raw(0), cursor_col);
                match raw(0) {
                    0 => self.clear_cols(r, c, cols),
                    1 => self.clear_cols(r, 0, c + 1),
                    2 => self.clear_cols(r, 0, cols),
                    _ => {}
                }
            }
            'L' => {
                if (self.scroll_top..=self.scroll_bot).contains(&self.cur.row) {
                    self.scroll_down_in(self.cur.row, self.scroll_bot, arg(0, 1));
                    self.cur.col = 0;
                }
            }
            'M' => {
                if (self.scroll_top..=self.scroll_bot).contains(&self.cur.row) {
                    self.scroll_up_in(self.cur.row, self.scroll_bot, arg(0, 1), false);
                    self.cur.col = 0;
                }
            }
            '@' => {
                let (r, c) = (self.cur.row, self.cur.col);
                let k = arg(0, 1).min(cols - c);
                let b = self.blank();
                let had_extra = self.row_mut(r)[cols - k..].iter().any(|cell| ((cell.fg & FG_EXTRA) | (cell.bg & BG_EXTRA)) != 0);
                if had_extra {
                    self.extras_dirty = true;
                }
                let row = self.row_mut(r);
                row.copy_within(c..cols - k, c + k);
                row[c..c + k].fill(b);
                self.set_wrapped(r, false);
                self.mark(r);
            }
            'P' => {
                let (r, c) = (self.cur.row, self.cur.col);
                let k = arg(0, 1).min(cols - c);
                let b = self.blank();
                let had_extra = self.row_mut(r)[c..c + k].iter().any(|cell| ((cell.fg & FG_EXTRA) | (cell.bg & BG_EXTRA)) != 0);
                if had_extra {
                    self.extras_dirty = true;
                }
                let row = self.row_mut(r);
                row.copy_within(c + k..cols, c);
                row[cols - k..].fill(b);
                self.set_wrapped(r, false);
                self.mark(r);
            }
            'X' => {
                let (r, c) = (self.cur.row, self.cur.col);
                self.clear_cols(r, c, c + arg(0, 1));
            }
            'S' => self.scroll_up_in(self.scroll_top, self.scroll_bot, arg(0, 1), true),
            'T' => self.scroll_down_in(self.scroll_top, self.scroll_bot, arg(0, 1)),
            'r' => {
                let t = arg(0, 1) - 1;
                let b = arg(1, rows).min(rows) - 1;
                if t < b {
                    self.scroll_top = t;
                    self.scroll_bot = b;
                    self.cur.row = if self.cur.origin_mode { t } else { 0 };
                    self.cur.col = 0;
                }
            }
            's' => self.save_cursor(),
            'u' if intermediates.is_empty() => self.restore_cursor(),
            // Kitty keyboard protocol: query, push, pop and set the flags.
            'u' => {
                let kb = &mut self.modes.kitty_keyboard[self.alt_active as usize];
                match intermediates {
                    b"?" => {
                        let flags = kb.flags;
                        let _ = write!(self.response, "\x1b[?{flags}u");
                    }
                    b">" => kb.push(raw(0) as u8),
                    b"<" => kb.pop(arg(0, 1)),
                    b"=" => kb.set(raw(0) as u8, arg(1, 1)),
                    _ => {}
                }
            }
            'h' | 'l' if !private => {
                let on = action == 'h';
                for &mode in &p[..n] {
                    if mode == 4 {
                        self.modes.insert_mode = on;
                    }
                }
            }
            'h' | 'l' if private => {
                let on = action == 'h';
                for &mode in &p[..n] {
                    match mode {
                        1 => self.modes.app_cursor = on,
                        6 => {
                            self.cur.origin_mode = on;
                            self.cur.row = if on { self.scroll_top } else { 0 };
                            self.cur.col = 0;
                            self.wrap_pending = false;
                        }
                        7 => self.modes.autowrap = on,
                        9 | 1000 => self.modes.mouse_tracking = if on { MouseTracking::Click } else { MouseTracking::Off },
                        1002 => self.modes.mouse_tracking = if on { MouseTracking::Drag } else { MouseTracking::Off },
                        1003 => self.modes.mouse_tracking = if on { MouseTracking::Motion } else { MouseTracking::Off },
                        1004 => self.modes.focus_events = on,
                        1006 => self.modes.mouse_sgr = on,
                        1007 => self.modes.alt_scroll = on,
                        1016 => self.modes.mouse_sgr_pixels = on,
                        2031 => self.modes.color_scheme_reports = on,
                        2027 => self.modes.grapheme_mode = on,
                        25 => {
                            if self.modes.cursor_visible != on {
                                self.modes.cursor_visible = on;
                                self.mark(self.cur.row);
                            }
                        }
                        47 | 1047 => self.set_alt(on, false),
                        1049 => self.set_alt(on, true),
                        2004 => self.modes.bracketed_paste = on,
                        2026 => {
                            self.modes.sync_output = on;
                            self.modes.sync_started = on.then(std::time::Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            // `CSI > 4 n` disables modifyOtherKeys.
            'n' if intermediates == b">" => {
                if raw(0) == 4 {
                    self.modes.modify_other_keys = 0;
                }
            }
            'n' => match raw(0) {
                5 => self.response.extend_from_slice(b"\x1b[0n"),
                996 if private => self.response.extend_from_slice(color_scheme_report()),
                6 => {
                    // Saturate: a restored cursor (DECRC) can still sit above a newer region.
                    let row = if self.cur.origin_mode {
                        self.cur.row.saturating_sub(self.scroll_top)
                    } else {
                        self.cur.row
                    } + 1;
                    let q = if private { "?" } else { "" };
                    let _ = write!(self.response, "\x1b[{q}{row};{}R", self.cur.col + 1);
                }
                _ => {}
            },
            'p' if private && intermediates.last() == Some(&b'$') => {
                // DECRQM (Request Mode): reply with 2 (reset) or 1 (set) so shells never hang waiting.
                let mode = raw(0);
                let state = match mode {
                    1 => if self.modes.app_cursor { 1 } else { 2 },
                    6 => if self.cur.origin_mode { 1 } else { 2 },
                    7 => if self.modes.autowrap { 1 } else { 2 },
                    1000 => if self.modes.mouse_tracking == MouseTracking::Click { 1 } else { 2 },
                    1002 => if self.modes.mouse_tracking == MouseTracking::Drag { 1 } else { 2 },
                    1003 => if self.modes.mouse_tracking == MouseTracking::Motion { 1 } else { 2 },
                    1004 => if self.modes.focus_events { 1 } else { 2 },
                    1006 => if self.modes.mouse_sgr { 1 } else { 2 },
                    1007 => if self.modes.alt_scroll { 1 } else { 2 },
                    25 => if self.modes.cursor_visible { 1 } else { 2 },
                    1049 => if self.alt_active { 1 } else { 2 },
                    2004 => if self.modes.bracketed_paste { 1 } else { 2 },
                    2026 => if self.modes.sync_output { 1 } else { 2 },
                    1016 => if self.modes.mouse_sgr_pixels { 1 } else { 2 },
                    2031 => if self.modes.color_scheme_reports { 1 } else { 2 },
                    2027 => if self.modes.grapheme_mode { 1 } else { 2 },
                    _ => 0,
                };
                let _ = write!(self.response, "\x1b[?{mode};{state}$y");
            }
            'p' if intermediates == b"!" => self.soft_reset(),
            'q' if intermediates == b" " => {
                // DECSCUSR: set cursor style.
                let shape = raw(0).min(6) as u8;
                if self.modes.cursor_shape != shape {
                    self.modes.cursor_shape = shape;
                    self.mark(self.cur.row);
                }
            }
            // XTWINOPS size reports: text area in pixels, cell in pixels, text area in cells.
            't' if intermediates.is_empty() => {
                let (cw, ch) = (self.cell_px.0 as usize, self.cell_px.1 as usize);
                let _ = match raw(0) {
                    14 => write!(self.response, "\x1b[4;{};{}t", self.rows * ch, self.cols * cw),
                    16 => write!(self.response, "\x1b[6;{ch};{cw}t"),
                    18 => write!(self.response, "\x1b[8;{};{}t", self.rows, self.cols),
                    _ => Ok(()),
                };
            }
            // VT220 class with Sixel graphics (4) and ANSI color (22).
            'c' if intermediates.is_empty() => self.response.extend_from_slice(b"\x1b[?62;4;22c"),
            'c' if intermediates == b">" => self.response.extend_from_slice(b"\x1b[>0;0;0c"),
            'c' if intermediates == b"=" => self.response.extend_from_slice(b"\x1bP!|00000000\x1b\\"),
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        // An ESC-terminated string fires this while vte moves to its Escape
        // state; only BEL ends the string in the ground state.
        if bell_terminated {
            self.ground = true;
        }
        if self.osc_discard { return; }
        // The fields `osc_byte` kept together in the last parameter. Allocates
        // only for such a string, and `MAX_OSC_BYTES` bounds how many there are.
        let fields: Vec<&[u8]>;
        let params = match params {
            [head @ .., last] if params.len() == MAX_OSC_PARAMS && last.contains(&OSC_SEPARATOR) => {
                fields = head.iter().copied().chain(last.split(|&b| b == OSC_SEPARATOR)).collect();
                &fields[..]
            }
            _ => params,
        };
        let st = if bell_terminated { "\x07" } else { "\x1b\\" };
        match params.first().copied().unwrap_or_default() {
            // OSC 104 [; index ...]: reset palette entries (all without indices).
            b"104" => {
                self.osc104(params);
                return;
            }
            code @ (b"110" | b"111" | b"112") => {
                self.color_override[(code[2] - b'0') as usize] = 0;
                self.all_dirty = true;
                return;
            }
            _ => {}
        }
        if params.len() < 2 {
            return;
        }
        match params[0] {
            b"4" => {
                self.osc4(params, st);
            }
            // ConEmu progress: `9 ; 4 ; state ; percent`.
            b"9" if params[1] == b"4" => {
                let num = |i: usize| params.get(i).and_then(|p| std::str::from_utf8(p).ok()?.parse::<u8>().ok());
                let progress = match num(2).unwrap_or(0) {
                    0 => None,
                    state @ 1..=4 => Some((state, num(3).unwrap_or(0).min(100))),
                    _ => self.progress,
                };
                if progress != self.progress {
                    self.progress = progress;
                    self.title_changed = true;
                }
            }
            // iTerm2 notification: `9 ; body`.
            b"9" => self.notification = Some((String::new(), lossy_join(&params[1..], 512))),
            // `777 ; notify ; title ; body` (rxvt / Ghostty).
            b"777" if params[1] == b"notify" => {
                let title = params.get(2).map_or(String::new(), |t| lossy_join(&[t], 128));
                self.notification = Some((title, lossy_join(params.get(3..).unwrap_or_default(), 512)));
            }
            b"22" => {
                let name = lossy_join(&params[1..2], 32);
                if name != self.pointer_shape {
                    self.pointer_shape = name;
                }
            }
            code @ (b"10" | b"11" | b"12") => {
                self.osc_dynamic_color((code[1] - b'0') as usize, &params[1..], st);
            }
            b"0" | b"2" => {
                // vte splits the payload on ';', which is common in titles ("make; make test").
                // Only rejoin (and allocate) when there was a ';'.
                let joined;
                let payload: &[u8] = if params.len() == 2 {
                    params[1]
                } else {
                    joined = params[1..].join(&b';');
                    &joined
                };
                if let Ok(s) = std::str::from_utf8(payload) {
                    let trimmed = cut_at_char(s.trim(), MAX_TITLE_BYTES).trim_end();
                    if !trimmed.is_empty() && self.title != trimmed {
                        self.title.clear();
                        self.title.push_str(trimmed);
                        self.title_changed = true;
                    }
                }
            }
            b"7" => {
                // vte splits the path at every ';'. `osc_byte` keeps what is
                // past its parameters, so all parts are here.
                let payload = match &params[1..] {
                    [whole] => Cow::Borrowed(*whole),
                    parts => Cow::Owned(parts.join(&b';')),
                };
                let Some((host, _)) = std::str::from_utf8(&payload).ok().and_then(split_file_uri) else { return };
                // A directory on another machine (SSH, a container) is not one
                // here. Forget the last local report too, so new tabs ask the OS
                // where the local side is; keeping it would go stale if a local
                // shell's host name were ever refused.
                let cwd = if is_local_host(host) {
                    let Some(path) = parse_osc7_path(&payload) else { return };
                    Some(path)
                } else {
                    None
                };
                if cwd != self.reported_cwd {
                    self.reported_cwd = cwd;
                    self.title_changed = true;
                }
            }
            b"52" => {
                // `52;<targets>;<base64>`. Only setting is supported: reading the
                // clipboard from the terminal would leak it to any program. A read
                // gets an empty reply, so that the program does not wait for one.
                if let [_, target, b"?"] = params {
                    self.reply_empty_clipboard(target, st);
                } else if params.len() == 3
                    && let Some(text) = params.get(2).and_then(|d| decode_base64(d))
                    && let Ok(text) = String::from_utf8(text) {
                        self.clipboard_request = Some(text);
                    }
            }
            b"8" => {
                self.osc8(params);
            }
            // `778 ; token ; message ; ...`: only this pane's shell knows the token.
            b"778" if self.ai.trusts(params[1]) => self.shell_message(&params[2..]),
            b"133" => {
                if params[1] == b"C" {
                    self.ai.line_dropped = false;
                }
                if params[1] == b"C" {
                    self.record_entered_command();
                }
                if params[1] == b"C" && self.ai.track && !self.alt_active {
                    self.ai.track=false;
                    // What ran is not known if the shell did not mark it again:
                    // an empty command would count as the suggested one.
                    self.ai.command=(!self.input_mark_stale()).then(||self.full_prompt_input());
                }
                // Reported anew before each prompt; a program that now runs has
                // none, so another shell inside it is read as it is.
                if params[1] == b"C" {
                    self.ai.indicators.clear();
                    self.ai.prompting = false;
                    self.ai.awaits_line = false;
                    self.ai.input_dropped = false;
                }
                if params[1] == b"A" {
                    self.ai.secondary = params[2..].contains(&&b"k=s"[..]);
                }
                match params[1].first() {
                    Some(b'B') => {
                        // With a wrap pending, the cursor is past the character it sits on.
                        let mark = Some((self.cursor_line(), self.cur.col + usize::from(self.wrap_pending)));
                        // fish 4 prints the mark behind Litty's own: one prompt.
                        if self.prompt_input_mark.map(|at| self.past_full_row(at)) != mark {
                            self.prompt_epoch=self.prompt_epoch.wrapping_add(1);
                            self.prompt_input_mark = mark;
                        }
                        self.ai.input_mark_stale = false;
                        self.ai.at_prompt = self.ai.prompting && !self.ai.secondary;
                        self.ai.repaint_asked = false;
                    }
                    Some(b'A' | b'C' | b'D') => self.prompt_input_mark = None,
                    _ => {}
                }
                if params[1] == b"D" && !std::mem::take(&mut self.ai.line_dropped) {
                    self.last_exit=params.get(2).and_then(|s|std::str::from_utf8(s).ok()?.parse().ok());
                }
                if !self.alt_active {
                    self.record_prompt_mark(params[1].first().copied());
                }
            }
            _ => {}
        }
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        self.dcs = match (intermediates, action) {
            (b"+", 'q') => Some(DcsRequest::XtGetTcap),
            (b"$", 'q') => Some(DcsRequest::Decrqss),
            (b"", 'q') => Some(DcsRequest::Sixel(params.iter().nth(1).and_then(|p| p.first()) == Some(&1))),
            _ => None,
        };
        self.dcs_buf.clear();
        self.dcs_start = if self.dcs.is_some() {
            Some(std::time::Instant::now())
        } else {
            None
        };
    }

    fn put(&mut self, byte: u8) {
        let limit = if matches!(self.dcs, Some(DcsRequest::Sixel(_))) { MAX_IMAGE_STRING } else { 1024 };
        if self.dcs.is_some() {
            let timed_out = self.dcs_buf.len().is_multiple_of(STRING_CHECK_BYTES) && string_stalled(&mut self.dcs_start);
            if !timed_out && self.dcs_buf.len() < limit {
                self.dcs_buf.push(byte);
            } else {
                self.dcs = None;
                self.dcs_buf.clear();
                self.dcs_buf.shrink_to_fit();
                self.dcs_start = None;
            }
        }
    }

    fn unhook(&mut self) {
        self.dcs_start = None;
        let mut buf = std::mem::take(&mut self.dcs_buf);
        match self.dcs.take() {
            Some(DcsRequest::XtGetTcap) => {
                for name in buf.split(|&b| b == b';') {
                    self.reply_termcap(name);
                }
            }
            Some(DcsRequest::Decrqss) => self.reply_decrqss(&buf),
            Some(DcsRequest::Sixel(transparent)) => {
                self.queue_image(super::ImageJob::Sixel(std::mem::take(&mut buf), transparent));
            }
            None => {}
        }
        // A large sixel buffer is not kept around.
        self.dcs_buf = if buf.capacity() > 4096 { Vec::new() } else { buf };
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        self.ground = true;
        match (intermediates, byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => {
                self.linefeed();
                self.wrap_pending = false;
            }
            ([], b'E') => {
                self.cur.col = 0;
                self.linefeed();
                self.wrap_pending = false;
            }
            ([], b'M') => {
                self.reverse_index();
                self.wrap_pending = false;
            }
            ([], b'c') => self.full_reset(),
            ([], b'H') => self.tab_stops.set(self.cur.col, true),
            ([b'('], b'0') => self.cur.line_drawing = true,
            ([b'('], b'B') => self.cur.line_drawing = false,
            _ => {}
        }
    }
}

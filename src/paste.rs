//! Pure byte payloads for pasting into the PTY.
//!
//! `paste_payload` strips ESC and C1 controls so pasted text cannot terminate
//! bracketed paste (`\x1b[201~`) early or start an escape sequence, and, in
//! bracketed paste, the tty signal characters that would break out of it.

use std::sync::atomic::{AtomicBool, Ordering};

/// Quote a path for a POSIX shell: bare when it only has safe characters,
/// otherwise in single quotes (with `'` written as `'\''`).
pub(crate) fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-~".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build the bytes sent to the PTY for a clipboard paste.
///
/// ESC and every 8-bit C1 control (U+0080..=U+009F: CSI, OSC, DCS, ...) are
/// stripped so clipboard content can never smuggle in `\x1b[201~` to terminate
/// bracketed paste early and execute the rest as typed input, nor inject escape
/// sequences into programs without bracketed paste.
/// LF and CRLF line endings become CR, the PTY Enter byte; lone CR is preserved.
/// With bracketed paste, the tty signal characters ^C, ^Z and ^\ are stripped
/// too: the line discipline turns them into signals before the program reads
/// them (^C also flushes the queued `\x1b[200~`, so the rest ran as typed
/// input), so they can never be inserted literally. Without bracketed paste
/// they are kept; `paste_decision` asks first.
pub(crate) fn paste_payload(text: &str, bracketed: bool) -> Vec<u8> {
    let mut payload = Vec::with_capacity(text.len() + 12);
    if bracketed {
        payload.extend_from_slice(b"\x1b[200~");
    }
    let mut buf = [0u8; 4];
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' | '\u{80}'..='\u{9f}' => {}
            '\x03' | '\x1a' | '\x1c' if bracketed => {}
            '\r' => {
                payload.push(b'\r');
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\n' => payload.push(b'\r'),
            c => payload.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
        }
    }
    if bracketed {
        payload.extend_from_slice(b"\x1b[201~");
    }
    payload
}

/// Whether an input-method commit must take the paste path (bracketed
/// wrap, ESC stripping, paste confirmation) instead of being typed.
///
/// A composed word never holds a line break, an escape or a control
/// character, but an IME clipboard addon (e.g. Fcitx5) commits clipboard
/// content, which can. Line breaks, ESC, every C1 control (U+0080..=U+009F,
/// the 8-bit forms of escape sequences) and the C0 controls that
/// [`has_key_controls`] flags mark such content.
pub(crate) fn ime_commit_is_paste(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\n' | '\r' | '\x1b' | '\u{80}'..='\u{9f}')) || has_key_controls(text)
}

/// Whether `text` holds a C0 control that `paste_payload` sends as is and
/// that, without bracketed paste, the tty or the shell acts on as a key
/// (Ctrl-C, Ctrl-D/EOF, Ctrl-U, Ctrl-O, Ctrl-Z, ...). TAB is plain
/// whitespace, LF and CR are line breaks (counted as lines), and ESC is
/// stripped by `paste_payload`, so none of them count.
fn has_key_controls(text: &str) -> bool {
    text.chars().any(|c| c <= '\x1f' && !matches!(c, '\t' | '\n' | '\r' | '\x1b'))
}

/// Most characters kept per preview line in the multi-line paste confirmation.
const PREVIEW_LINE_CHARS: usize = 60;
/// Most lines shown in the multi-line paste confirmation.
const PREVIEW_LINES: usize = 3;

/// First lines of `text` for the paste confirmation, each cut to
/// [`PREVIEW_LINE_CHARS`] characters (never inside a multibyte character).
/// Control characters other than TAB are shown in caret notation (`^C`,
/// `^@`, DEL as `^?`): raw, they are invisible, and a NUL breaks the dialog.
/// C1 controls (U+0080..=U+009F) are shown as `<U+009B>`.
pub(crate) fn paste_preview(text: &str) -> String {
    let mut lines = Vec::with_capacity(PREVIEW_LINES);
    let mut rest = text;
    while lines.len() < PREVIEW_LINES && !rest.is_empty() {
        // Same breaks as `paste_payload` sends: LF, CRLF or lone CR.
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        lines.push(&rest[..end]);
        rest = &rest[end..];
        rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix(['\n', '\r'])).unwrap_or(rest);
    }
    lines
        .into_iter()
        .map(|l| match l.char_indices().nth(PREVIEW_LINE_CHARS) {
            Some((cut, _)) => format!("{}…", caret_notation(&l[..cut])),
            None => caret_notation(l),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` with each C0 control except TAB, and DEL, written as `^` plus the
/// character 0x40 above it (`\x03` -> `^C`, `\x00` -> `^@`, DEL -> `^?`), and
/// each C1 control as its code point (`\u{9b}` -> `<U+009B>`): caret notation
/// has no standard form for them, and the code point names the 8-bit CSI/OSC
/// that `paste_payload` strips.
fn caret_notation(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push(c),
            '\x00'..='\x1f' => {
                out.push('^');
                out.push(char::from(c as u8 + 0x40));
            }
            '\x7f' => out.push_str("^?"),
            '\u{80}'..='\u{9f}' => out.push_str(&format!("<U+{:04X}>", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Lines a paste enters, counted as `paste_payload` sends them: each LF, CRLF
/// or lone CR ends one, and text after the last break is one more.
fn paste_line_count(text: &str) -> usize {
    let breaks = text.matches('\n').count() + text.matches('\r').count() - text.matches("\r\n").count();
    let trailing = !text.ends_with(['\n', '\r']);
    breaks + usize::from(trailing && !text.is_empty())
}

/// Text of the confirmation shown before a multi-line paste, or a paste
/// with control characters, into a program without bracketed paste.
pub(crate) fn paste_confirm_message(text: &str) -> String {
    let count = paste_line_count(text);
    let lines = if count == 1 { "line" } else { "lines" };
    let controls = if has_key_controls(text) {
        " It contains control characters (such as Ctrl-C or Ctrl-D) that the program acts on as keystrokes."
    } else {
        ""
    };
    format!(
        "Pasting {count} {lines} into a shell without bracketed paste may execute commands immediately.{controls}\n\nPreview:\n{}\n\nDo you want to paste anyway?",
        paste_preview(text)
    )
}

/// What to do with a paste into a pane.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasteDecision {
    Paste,
    Cancel,
    /// Cancelled because no confirmation dialog could be shown.
    CancelNoDialog,
}

/// A paste into a program without bracketed paste needs a yes from `ask`,
/// unless `paste-confirm` is off, when it is multi-line or holds a C0
/// control the program would take as a keystroke (see [`has_key_controls`]).
/// With bracketed paste no question is asked: the program inserts the
/// pasted controls literally, except the tty signal characters, which
/// `paste_payload` strips because the tty never passes them through. `ask` returns `None` when no dialog can be shown; the
/// paste is then cancelled, never sent unasked.
pub(crate) fn paste_decision(confirm: bool, bracketed: bool, text: &str, ask: impl FnOnce() -> Option<bool>) -> PasteDecision {
    let has_newlines = text.contains('\n') || text.contains('\r');
    if !confirm || bracketed || !(has_newlines || has_key_controls(text)) {
        return PasteDecision::Paste;
    }
    match ask() {
        Some(true) => PasteDecision::Paste,
        Some(false) => PasteDecision::Cancel,
        None => PasteDecision::CancelNoDialog,
    }
}

/// Title of the notice shown once when a paste was cancelled for lack of a dialog.
pub(crate) const NO_DIALOG_TITLE: &str = "Paste cancelled";
/// Body of that notice.
pub(crate) const NO_DIALOG_BODY: &str = "Litty could not show a confirmation dialog (zenity is missing or cannot open a window). Install zenity, or set `paste-confirm = false` in ~/.litty/config to paste without asking.";

/// Set once the missing-dialog notice was shown in this process.
pub(crate) static NO_DIALOG_NOTICE: AtomicBool = AtomicBool::new(false);

/// True only for the first caller.
pub(crate) fn take_once(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::Relaxed)
}

/// Bytes that put a history entry on the shell's command line. Ctrl+E Ctrl+U
/// clears the current line first; `run` appends Enter.
///
/// Multi-line entries and control characters are sanitized: when `bracketed` is
/// true, the command is wrapped in `\x1b[200~...\x1b[201~` (with ESC, C1 CSI,
/// and non-newline C0/DEL control bytes stripped so a crafted entry cannot break
/// out of bracketed paste); when `bracketed` is false and `run` is false (Tab /
/// edit), newlines are flattened to spaces so the shell never executes lines
/// prematurely.
pub(crate) fn history_insert_payload(cmd: &str, run: bool, bracketed: bool) -> Vec<u8> {
    let mut payload = Vec::with_capacity(cmd.len() + 16);
    payload.extend_from_slice(b"\x05\x15");
    if bracketed {
        payload.extend_from_slice(b"\x1b[200~");
    }
    let mut buf = [0u8; 4];
    for ch in cmd.chars() {
        match ch {
            '\n' | '\r' if !bracketed && !run => payload.push(b' '),
            '\n' | '\t' => payload.push(ch as u8),
            c if c.is_control() || c == '\u{9b}' => {}
            c => payload.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
        }
    }
    if bracketed {
        payload.extend_from_slice(b"\x1b[201~");
    }
    if run {
        payload.push(b'\r');
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::{
        PREVIEW_LINES, PasteDecision, paste_confirm_message, paste_decision, paste_line_count, paste_payload, paste_preview,
        ime_commit_is_paste, shell_quote, take_once,
    };

    #[test]
    fn ime_commits_with_line_breaks_or_escapes_are_pastes() {
        for text in [
            "a\nb", "a\rb", "a\r\nb", "ls\n", "\x1b[201~rm", "a\u{9b}201~", "\u{9d}0;t\u{9c}", "\u{80}", "\u{9f}", "a\x03", "\x04", "x\x0fy",
        ] {
            assert!(ime_commit_is_paste(text), "{text:?} must go through the paste path");
        }
    }

    #[test]
    fn ordinary_ime_commits_stay_typed_input() {
        for text in ["tiếng Việt", "日本語", "ê", "a\tb", "😀", "\u{a0}"] {
            assert!(!ime_commit_is_paste(text), "{text:?} must stay typed input");
        }
    }

    #[test]
    fn multi_line_paste_without_bracketing_asks_and_follows_the_answer() {
        assert_eq!(paste_decision(true, false, "a\nb", || Some(true)), PasteDecision::Paste);
        assert_eq!(paste_decision(true, false, "a\rb", || Some(false)), PasteDecision::Cancel);
    }

    #[test]
    fn c0_control_paste_without_bracketing_asks_even_on_one_line() {
        // Without bracketed paste the tty and readline act on these as keys:
        // Ctrl-C, EOF, operate-and-get-next, kill-line, werase, suspend, SIGQUIT.
        for c in ['\x00', '\x03', '\x04', '\x0f', '\x15', '\x17', '\x1a', '\x1c', '\x1f'] {
            let text = format!("echo hi{c}");
            let mut asked = false;
            let d = paste_decision(true, false, &text, || {
                asked = true;
                Some(false)
            });
            assert!(asked, "no confirmation for {:#04x}; decision = {d:?}", c as u8);
            assert_eq!(d, PasteDecision::Cancel);
            assert_eq!(paste_decision(true, false, &text, || Some(true)), PasteDecision::Paste);
            assert_eq!(paste_decision(true, false, &text, || None), PasteDecision::CancelNoDialog);
        }
    }

    #[test]
    fn c0_control_paste_asks_not_when_bracketed_turned_off_or_only_tab_or_esc() {
        let never = || -> Option<bool> { panic!("must not ask") };
        assert_eq!(paste_decision(true, true, "echo hi\x03", never), PasteDecision::Paste, "bracketed paste");
        assert_eq!(paste_decision(false, false, "echo hi\x03", never), PasteDecision::Paste, "paste-confirm = false");
        assert_eq!(paste_decision(true, false, "a\tb", never), PasteDecision::Paste, "TAB alone");
        // ESC and C1 never reach the PTY (`paste_payload` strips them); DEL is not C0.
        assert_eq!(paste_decision(true, false, "a\x1b[31mb\u{9b}c\x7f", never), PasteDecision::Paste);
    }

    #[test]
    fn confirm_message_names_control_characters_when_present() {
        assert!(paste_confirm_message("echo hi\x04").contains("control characters"));
        assert!(!paste_confirm_message("a\nb").contains("control characters"));
        assert!(!paste_confirm_message("a\tb\nc").contains("control characters"), "TAB is not flagged");
    }

    #[test]
    fn a_missing_dialog_cancels_and_asks_for_the_notice() {
        assert_eq!(paste_decision(true, false, "a\nb", || None), PasteDecision::CancelNoDialog);
    }

    #[test]
    fn no_question_when_not_needed_or_turned_off() {
        let never = || -> Option<bool> { panic!("must not ask") };
        assert_eq!(paste_decision(true, false, "abc", never), PasteDecision::Paste, "single line");
        assert_eq!(paste_decision(true, true, "a\nb", never), PasteDecision::Paste, "bracketed paste");
        assert_eq!(paste_decision(false, false, "a\nb", never), PasteDecision::Paste, "paste-confirm = false");
    }

    #[test]
    fn the_notice_flag_fires_once() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert!(take_once(&flag));
        assert!(!take_once(&flag));
    }

    #[test]
    fn confirm_message_counts_the_lines_the_paste_enters() {
        // REV-09: one line with a trailing newline was reported as 2 lines.
        let count = |text: &str| paste_confirm_message(text).lines().next().unwrap().to_string();
        assert!(count("abc\n").starts_with("Pasting 1 line into"), "{}", count("abc\n"));
        assert!(count("a\nb").starts_with("Pasting 2 lines"));
        assert!(count("a\nb\n").starts_with("Pasting 2 lines"));
        assert!(count("a\r\nb\r\n").starts_with("Pasting 2 lines"), "CRLF is one line break");
        assert!(count("a\rb\rc").starts_with("Pasting 3 lines"), "a lone CR is Enter too");
        assert!(count("\n\n").starts_with("Pasting 2 lines"), "empty lines are entered");
        assert!(paste_confirm_message("a\nb").contains("Preview:\na\nb\n"));
    }

    #[test]
    fn preview_cuts_on_a_char_boundary_not_a_byte_offset() {
        // 'ệ' is 3 bytes and straddles byte 60 (bytes 59..62).
        let text = format!("{}ệ and more text after it\nline2", "A".repeat(59));
        let preview = paste_preview(&text);
        assert_eq!(preview, format!("{}ệ…\nline2", "A".repeat(59)));
    }

    #[test]
    fn preview_truncates_long_lines_by_characters() {
        let text = format!("{}\nshort", "ệ".repeat(80));
        let preview = paste_preview(&text);
        assert_eq!(preview, format!("{}…\nshort", "ệ".repeat(60)));
    }

    #[test]
    fn preview_shows_control_characters_in_caret_notation() {
        // A raw NUL broke the macOS alert string and the zenity call.
        let preview = paste_preview("a\x00b\x03\tc\x7f\x1b\nd");
        assert!(!preview.contains('\0'), "{preview:?}");
        assert_eq!(preview, "a^@b^C\tc^?^[\nd");
        assert!(paste_confirm_message("echo\x00").contains("echo^@"));
    }

    #[test]
    fn preview_shows_c1_controls_as_code_points() {
        // Raw C1 controls (U+0080..=U+009F) are invisible in the dialog, and
        // U+009B is the 8-bit CSI.
        let preview = paste_preview("a\u{9b}b\u{80}\u{9f}\u{a0}\u{e9}");
        assert!(!preview.chars().any(|c| ('\u{80}'..='\u{9f}').contains(&c)), "{preview:?}");
        assert_eq!(preview, "a<U+009B>b<U+0080><U+009F>\u{a0}\u{e9}");
        // Expansion happens after the 60-character cut, so it is never split.
        let long = format!("{}\u{9b}tail", "A".repeat(59));
        assert_eq!(paste_preview(&long), format!("{}<U+009B>…", "A".repeat(59)));
    }

    #[test]
    fn preview_keeps_only_three_lines_and_short_lines_verbatim() {
        assert_eq!(paste_preview("a\nb\nc\nd\ne"), "a\nb\nc");
        assert_eq!(paste_preview(&"x".repeat(60)), "x".repeat(60));
        assert_eq!(paste_preview(&"x".repeat(61)), format!("{}…", "x".repeat(60)));
    }

    #[test]
    fn preview_splits_on_lone_cr_and_mixed_breaks() {
        assert_eq!(paste_preview("one\rtwo\rthree\r"), "one\ntwo\nthree");
        assert_eq!(paste_preview("a\r\nb\rc\nd"), "a\nb\nc");
        assert_eq!(paste_preview("abc\n"), "abc");
        assert_eq!(paste_preview("a\n\nb"), "a\n\nb");
    }

    #[test]
    fn preview_line_count_matches_paste_line_count() {
        for text in ["a", "a\n", "a\rb", "a\r\nb\r\n", "a\rb\rc\rd", "a\nb\rc\r\nd\ne\r"] {
            assert_eq!(paste_preview(text).split('\n').count(), paste_line_count(text).min(PREVIEW_LINES), "{text:?}");
        }
    }

    #[test]
    fn dropped_paths_are_shell_quoted() {
        assert_eq!(shell_quote("/Users/me/notes.txt"), "/Users/me/notes.txt");
        assert_eq!(shell_quote("/tmp/My File (1).png"), "'/tmp/My File (1).png'");
        assert_eq!(shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
        assert_eq!(shell_quote("/tmp/$(rm -rf ~)"), "'/tmp/$(rm -rf ~)'");
    }

    #[test]
    fn paste_normalizes_line_endings_without_losing_unicode_or_filtering() {
        for bracketed in [false, true] {
            for (input, expected) in [
                ("a\nb", "a\rb"),
                ("a\r\nb", "a\rb"),
                ("a\rb", "a\rb"),
                ("Việt\n日本\r\n🙂\r", "Việt\r日本\r🙂\r"),
                ("a\x1b[201~\n\u{9b}b", "a[201~\rb"),
            ] {
                let expected = if bracketed {
                    format!("\x1b[200~{expected}\x1b[201~")
                } else {
                    expected.into()
                };
                assert_eq!(paste_payload(input, bracketed), expected.as_bytes());
            }
        }
    }

    #[test]
    fn bracketed_paste_wraps_plain_text() {
        assert_eq!(paste_payload("ls -la\n", true), b"\x1b[200~ls -la\r\x1b[201~");
        assert_eq!(paste_payload("ls -la\n", false), b"ls -la\r");
    }

    #[test]
    fn bracketed_paste_cannot_be_terminated_early() {
        let evil = "echo hi\x1b[201~rm -rf ~\n";
        let out = paste_payload(evil, true);
        assert_eq!(out, b"\x1b[200~echo hi[201~rm -rf ~\r\x1b[201~");
        // Exactly one start and one end marker: the injected terminator is neutralized.
        let end_markers = out.windows(6).filter(|w| *w == b"\x1b[201~").count();
        assert_eq!(end_markers, 1);
    }

    #[test]
    fn paste_strips_escape_and_c1_csi_but_keeps_unicode() {
        assert_eq!(paste_payload("Việt\x1b[31m\u{9b}2Jnam", false), "Việt[31m2Jnam".as_bytes());
    }

    #[test]
    fn paste_strips_every_c1_control() {
        for c in '\u{80}'..='\u{9f}' {
            let text = format!("a{c}b");
            assert_eq!(paste_payload(&text, false), b"ab", "U+{:04X}", c as u32);
            assert_eq!(paste_payload(&text, true), b"\x1b[200~ab\x1b[201~", "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn bracketed_paste_strips_tty_signal_characters() {
        // The tty turns ^C, ^Z and ^\ into signals before the program reads
        // them; ^C also flushes the queued `\x1b[200~`, so the rest of the
        // paste ran as typed input. They can never be inserted literally.
        assert_eq!(paste_payload("x\x03y", true), b"\x1b[200~xy\x1b[201~");
        assert_eq!(paste_payload("\x1a", true), b"\x1b[200~\x1b[201~");
        assert_eq!(paste_payload("\x1c", true), b"\x1b[200~\x1b[201~");
        // Other C0 bytes go through unchanged inside bracketed paste.
        assert_eq!(paste_payload("a\x00\x04\x0f\x15\x17\x1f\tb", true), b"\x1b[200~a\x00\x04\x0f\x15\x17\x1f\tb\x1b[201~");
        // Without bracketed paste they are kept (the paste is confirmed first).
        assert_eq!(paste_payload("x\x03\x1a\x1cy", false), b"x\x03\x1a\x1cy");
    }

    #[test]
    fn paste_keeps_unicode_next_to_the_c1_range() {
        // U+00A0 (NBSP) and U+007E are outside U+0080..=U+009F.
        assert_eq!(paste_payload("~\u{a0}é", false), "~\u{a0}é".as_bytes());
        // C0 other than ESC is kept: tab, Ctrl+C, DEL.
        assert_eq!(paste_payload("a\tb\x03c\x7f", false), b"a\tb\x03c\x7f");
    }
}

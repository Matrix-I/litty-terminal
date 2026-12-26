//! Unit tests for the grid: parser behavior, scrollback ring, selection,
//! clusters, images, prompts and the regressions recorded in ROADMAP.md.

use super::*;
use super::colors::{default_bg, default_fg, palette, parse_x11_color, palette_with};
use super::control::cut_at_char;
use super::links::osc8_target;
use super::clusters::APPEND_MEMO;
use crate::terminal::search::DeadPrefix;
use super::storage::{MAX_SCROLLBACK, SCROLLBACK_BYTES_DEFAULT, lines_for_bytes};

/// A width whose default scrollback (416 lines) is small enough to fill in a test.
const WIDE_COLS: usize = 2_000;

fn feed(g: &mut Grid, s: &str) {
    let mut p = vte::Parser::new();
    for b in s.bytes() {
        g.feed_byte(&mut p, b);
    }
}

#[test]
fn osc_titles_are_capped_at_a_char_boundary() {
    let mut g = Grid::new(80, 24);
    // 'ệ' is 3 bytes, so 2048 falls inside a character.
    let long = "ệ".repeat(1000);
    feed(&mut g, &format!("\x1b]2;{long}\x07"));
    assert_eq!(g.title.len(), 2046);
    assert!(long.starts_with(&g.title));
}

#[test]
fn osc_titles_under_the_cap_are_kept_whole() {
    let mut g = Grid::new(80, 24);
    let title = "x".repeat(2048);
    feed(&mut g, &format!("\x1b]0;{title}\x07"));
    assert_eq!(g.title, title);
}

#[test]
fn cut_at_char_keeps_whole_characters() {
    assert_eq!(cut_at_char("abc", 0), "");
    assert_eq!(cut_at_char("abc", 3), "abc");
    assert_eq!(cut_at_char("abc", 10), "abc");
    // '😀' is 4 bytes: any cut inside it drops the whole character.
    for max in 2..5 {
        assert_eq!(cut_at_char("a😀", max), "a");
    }
    assert_eq!(cut_at_char("a😀", 5), "a😀");
}

#[test]
fn osc52_preserves_supported_payload_and_rejects_oversize_atomically() {
    let mut g = Grid::new(80, 24);
    for (repeats, terminator) in [(1000, "\x07"), ((1 << 20) / 4, "\x1b\\")] {
        let payload = "YWJj".repeat(repeats);
        feed(&mut g, &format!("\x1b]52;c;{payload}{terminator}"));
        assert_eq!(g.clipboard_request.take().unwrap(), "abc".repeat(repeats));
    }
    for length in [(1 << 20) + 4, MAX_OSC_BYTES + 128] {
        g.clipboard_request = Some("keep".into());
        feed(&mut g, &format!("\x1b]52;c;{}\x07", "A".repeat(length)));
        assert_eq!(g.clipboard_request.as_deref(), Some("keep"));
    }
    g.clipboard_request = None;
    feed(&mut g, "\x1b]52;c;YWJj;ignored\x07");
    assert!(g.clipboard_request.is_none(), "extra fields cannot cause partial success");
    for cancel in ['\x18', '\x1a'] {
        feed(&mut g, &format!("\x1b]52;c;YWJj{cancel}"));
        assert!(g.clipboard_request.is_none(), "CAN/SUB must not dispatch a valid-looking prefix");
    }
    feed(&mut g, "\x1b]52;c;eHl6\x07");
    assert_eq!(g.clipboard_request.as_deref(), Some("xyz"), "parser recovers after cancellation");
}

#[test]
fn osc52_skips_padding_and_rejects_spaces() {
    let mut g = Grid::new(80, 24);
    for (payload, want) in [("YWJj", Some("abc")), ("=YW=I", Some("ab")), ("YWJ j", None), ("YWJj ", None), ("YW$j", None)] {
        g.clipboard_request = None;
        feed(&mut g, &format!("\x1b]52;c;{payload}\x07"));
        assert_eq!(g.clipboard_request.as_deref(), want, "{payload:?}");
    }
}

/// What the grid answers to `request`, with nothing left queued before it.
fn osc52_reply(request: &str) -> String {
    let mut g = Grid::new(80, 24);
    feed(&mut g, request);
    String::from_utf8(g.response).unwrap()
}

#[test]
fn osc52_read_gets_an_empty_reply_with_the_terminator_of_the_request() {
    for target in ["c", "p", "q", "s", "0", "7", ""] {
        for st in ["\x07", "\x1b\\"] {
            assert_eq!(osc52_reply(&format!("\x1b]52;{target};?{st}")), format!("\x1b]52;{target};{st}"));
        }
    }
}

#[test]
fn osc52_read_echoes_at_most_one_valid_target_character() {
    let long = "c".repeat(100_000);
    for (target, echoed) in [
        ("pc", "p"),
        ("s0", "s"),
        (long.as_str(), "c"),
        ("x", ""),
        ("8", ""),
        ("C", ""),
        ("é", ""),
        ("$(reboot)|&\r\n", ""),
        ("\r\nrm -rf ~\r\n", ""),
        ("!!xp", "p"),
    ] {
        assert_eq!(osc52_reply(&format!("\x1b]52;{target};?\x07")), format!("\x1b]52;{echoed};\x07"), "{target:.20?}");
    }
}

#[test]
fn osc52_writes_and_malformed_sequences_get_no_reply() {
    for body in ["c;YWJj", "c;", "c;YW$j", "c;/w==", "c;??", "c; ?", "c;?;", "c;?;ignored", ";c;?", "c", "?", ""] {
        for st in ["\x07", "\x1b\\"] {
            assert_eq!(osc52_reply(&format!("\x1b]52;{body}{st}")), "", "{body:?}");
        }
    }
    for cancel in ['\x18', '\x1a'] {
        assert_eq!(osc52_reply(&format!("\x1b]52;c;?{cancel}")), "");
    }
}

#[test]
fn osc52_read_leaves_a_pending_write_alone_and_does_not_reveal_it() {
    let mut g = Grid::new(80, 24);
    feed(&mut g, "\x1b]52;c;YWJj\x07\x1b]52;c;?\x07");
    assert_eq!(g.clipboard_request.as_deref(), Some("abc"));
    assert_eq!(g.response, b"\x1b]52;c;\x07");
}

#[test]
fn osc52_read_flood_is_answered_with_fewer_bytes_than_it_sent() {
    let flood = "\x1b]52;c;?\x07".repeat(1000);
    let replies = osc52_reply(&flood);
    assert_eq!(replies, "\x1b]52;c;\x07".repeat(1000));
    assert!(replies.len() < flood.len());
}

#[test]
fn osc_timeout_cancels_clipboard_without_dispatching_a_prefix() {
    let mut g = Grid::new(80, 24);
    let mut parser = vte::Parser::new();
    for &byte in b"\x1b]52;c;" { g.feed_byte(&mut parser, byte); }
    g.osc_start = Some(std::time::Instant::now() - std::time::Duration::from_secs(6));
    for byte in "YWJj".repeat(1024).bytes().chain(b"\x1b\\".iter().copied()) { g.feed_byte(&mut parser, byte); }
    assert!(g.clipboard_request.is_none());
    for &byte in b"\x1b]52;c;YWJj\x07" { g.feed_byte(&mut parser, byte); }
    assert_eq!(g.clipboard_request.as_deref(), Some("abc"));
}

/// The time limit of a string runs from the bytes it last got: a transfer
/// that is slow but live outlasts it many times over.
#[test]
fn a_slow_string_that_keeps_arriving_is_not_timed_out() {
    let pause = std::time::Duration::from_secs(3);
    let back = |start: &mut Option<std::time::Instant>| *start = start.map(|t| t - pause);
    for (opening, piece, closing) in [
        ("\x1b]52;c;", "YWJj".repeat(64), "\x07"),
        ("\x1bPq", "~".repeat(256), "\x1b\\"),
        ("\x1b_Ga=T,f=24,s=1,v=1,q=2;", "A".repeat(256), "\x1b\\"),
    ] {
        let (mut g, mut p) = (Grid::new(80, 24), vte::Parser::new());
        g.defer_images = true;
        feed_all(&mut g, &mut p, opening.as_bytes(), false);
        for _ in 0..4 {
            back(&mut g.osc_start);
            back(&mut g.dcs_start);
            back(&mut g.apc_start);
            feed_all(&mut g, &mut p, piece.as_bytes(), false);
        }
        match opening.as_bytes()[1] {
            b']' => assert!(g.osc_start.is_some() && !g.osc_discard, "{opening:?}"),
            b'P' => assert!(g.dcs.is_some(), "{opening:?}"),
            _ => assert!(g.apc_start.is_some() && !g.apc_discard, "{opening:?}"),
        }
        feed_all(&mut g, &mut p, closing.as_bytes(), false);
        match opening.as_bytes()[1] {
            b']' => assert_eq!(g.clipboard_request.as_deref(), Some("abc".repeat(256).as_str())),
            b'P' => assert!(g.image_job.is_some(), "the sixel is decoded"),
            _ => {}
        }
    }
}

#[test]
fn kitty_composition_overflow_returns_protocol_error_through_grid() {
    let mut g = Grid::new(80, 24);
    feed(&mut g, "\x1b_Ga=t,i=1,f=32,s=1,v=1;AAAAAA==\x1b\\");
    let key = g.graphics.image(1).unwrap().key;
    for rectangle in [
        "X=4294967295,w=1,h=1", "Y=4294967295,w=1,h=1",
        "x=4294967295,w=1,h=1", "y=4294967295,w=1,h=1",
        "X=1,w=4294967295,h=1", "Y=1,w=1,h=4294967295",
        "x=1,w=4294967295,h=1", "y=1,w=1,h=4294967295",
        "X=4294967295,Y=4294967295,w=4294967295,h=4294967295",
    ] {
        g.response.clear();
        feed(&mut g, &format!("\x1b_Ga=c,i=1,r=1,c=1,{rectangle}\x1b\\"));
        assert_eq!(g.response, b"\x1b_Gi=1;EINVAL:rectangle out of bounds\x1b\\", "{rectangle}");
        assert_eq!(g.graphics.image(1).unwrap().key, key);
        assert_eq!(&*g.graphics.image(1).unwrap().rgba, &[0; 4]);
    }
    feed(&mut g, "still responsive");
    assert_eq!(g.display_row(0)[0].codepoint, 's' as u32);
}

/// CWE-200: any program printing to the terminal (also one on a remote SSH
/// host) could probe local files through `t=f` / `t=t`: a readable file large
/// enough for `s`x`v` answered `OK`, everything else `EPERM`. File media are
/// refused before any filesystem access, with one reply for every path.
#[test]
fn kitty_file_media_are_refused_without_revealing_local_files() {
    let dir = std::env::temp_dir().join(format!("tty-graphics-protocol-oracle-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
    let _cleanup = Cleanup(dir.clone());
    // Names a `t=t` transfer would accept: in a temp dir, `tty-graphics-protocol` in the name.
    let ok = dir.join("tty-graphics-protocol-ok.bin");
    let small = dir.join("tty-graphics-protocol-small.bin");
    let missing = dir.join("tty-graphics-protocol-missing.bin");
    std::fs::write(&ok, [0u8; 4]).unwrap();
    std::fs::write(&small, [0u8; 2]).unwrap();
    let b64 = |p: &std::path::Path| {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in p.to_str().unwrap().as_bytes().chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        s
    };
    for medium in ["f", "t"] {
        for action in ["q", "t"] {
            for p in [&ok, &small, &missing] {
                let mut g = Grid::new(20, 5);
                feed(&mut g, &format!("\x1b_Ga={action},i=1,t={medium},f=32,s=1,v=1;{}\x1b\\", b64(p)));
                assert_eq!(
                    String::from_utf8_lossy(&g.response),
                    "\x1b_Gi=1;EINVAL:unsupported transmission medium\x1b\\",
                    "a={action} t={medium} {}", p.display()
                );
                assert!(g.graphics.image(1).is_none(), "a={action} t={medium} stored {}", p.display());
            }
        }
    }
    assert!(ok.exists() && small.exists(), "t=t must not delete (or touch) the named file");
}

fn line(g: &Grid, r: usize) -> String {
    g.display_row(r)
        .iter()
        .map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0').unwrap_or(' '))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// nushell marks each row of an open quote as a prompt of its own, of the kind
/// `s`, behind the first one. What is typed there is no line of its own.
#[test]
fn input_at_a_secondary_prompt_is_not_at_the_shells() {
    let mut g = Grid::new(20, 6);
    g.ai.set_token("t0k");
    let first = "\x1b]133;A;k=i;click_events=1\x1b\\P\x1b]133;P;k=r\x1b\\> \x1b]133;B\x1b\\";
    feed(&mut g, &format!("\x1b]778;t0k;prompt\x07{first}print 'a"));
    assert!(g.shell_prompt_ready());
    feed(&mut g, "\r\n\x1b]133;A;k=s;click_events=1\x1b\\::: \x1b]133;B\x1b\\yo why");
    assert!(g.prompt_ready() && !g.shell_prompt_ready());
    // The first row is all that is left.
    feed(&mut g, &format!("\x1b[H\x1b[J{first}yo why"));
    assert!(g.shell_prompt_ready());
}

/// What a program prints is not taken for the shell's word: only an announcement
/// with the pane's token makes a prompt where the AI bridge reads a question.
#[test]
fn only_marks_with_the_token_of_the_pane_are_trusted() {
    let messages = ["init;direct;winch", "yo;aGVsbG8=", "indicator;PiA=", "prompt"];
    for token in ["", "other", "t0", "t0kk"] {
        let mut g = Grid::new(20, 6);
        g.ai.set_token("t0k");
        g.ai.armed = true;
        for message in messages {
            feed(&mut g, &format!("\x1b]778;{token};{message}\x07\x1b]778;{message}\x07"));
        }
        assert!(!g.ai.available && !g.ai.direct && !g.ai.repaint_on_winch && g.ai.armed, "{token:?}");
        assert!(g.ai.request.is_none() && g.ai.indicators.is_empty(), "{token:?}");
        feed(&mut g, &format!("\x1b]133;A\x07$ \x1b]133;B;{token}\x07ls"));
        // Still good for selecting and jumping.
        assert!(g.prompt_ready() && !g.shell_prompt_ready(), "{token:?}");
        assert_eq!(g.full_prompt_input(), "ls");
        feed(&mut g, "\r\x1b]133;B;t0k\x07");
        assert!(!g.shell_prompt_ready(), "a mark alone, whatever it carries");
        feed(&mut g, "\r\x1b]778;t0k;prompt\x07$ \x1b]133;B\x07");
        assert!(g.shell_prompt_ready());
    }
    // A pane without a token trusts none, and an empty one is none.
    let mut g = Grid::new(20, 6);
    g.ai.set_token("");
    feed(&mut g, "\x1b]778;;init\x07\x1b]133;B;\x07");
    assert!(!g.ai.available && !g.shell_prompt_ready());
}

/// A shell says that it prints its prompt, and that holds for every redraw until
/// a command starts.
#[test]
fn a_shell_that_announces_its_prompt_is_trusted_until_a_command_starts() {
    let mut g = Grid::new(20, 6);
    g.ai.set_token("t0k");
    let prompt = "\r\x1b]133;A\x07> \x1b]133;B\x07";
    feed(&mut g, &format!("\x1b]778;t0k;prompt\x07{prompt}"));
    assert!(g.shell_prompt_ready());
    feed(&mut g, prompt);
    assert!(g.shell_prompt_ready());
    feed(&mut g, "ls\r\n\x1b]133;C\x07\x1b]133;D;0\x07");
    feed(&mut g, prompt);
    assert!(g.prompt_ready() && !g.shell_prompt_ready());
}

/// zsh's prompt as Litty's script marks it, with `ec` typed ahead: what the shell
/// sent in a real run.
const MARKED_PROMPT: &str = "\x1b]778;t0k;prompt\x07\r\x1b[0m\x1b[27m\x1b[24m\x1b[Jwait P> \x1b[K\x1b[?2004h\
    \r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J\x1b]133;A\x07wait P> \x1b]133;B\x07e\x1b[K\x08ec";
/// Then a handler of the theme's drew its own prompt.
const DRAWN_BY_THEME: &str = "\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[JP> ec\x1b[K";
/// And what Litty's script adds at an Enter.
const MARKED_AT_ENTER: &str = "\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J\x1b]133;A\x07P> \x1b]133;B\x07ec\x1b[K";
const REPORT: &str = "\x1b]778;t0k;yo;aGVsbG8=\x07";

fn at_marked_prompt(options: &str) -> Grid {
    let mut g = Grid::new(40, 8);
    g.ai.set_token("t0k");
    feed(&mut g, &format!("\x1b]778;t0k;init{options}\x07{MARKED_PROMPT}"));
    assert!(g.shell_prompt_ready() && !g.input_mark_stale());
    assert_eq!(g.full_prompt_input(), "ec");
    g
}

fn at_stale_prompt() -> Grid {
    let mut g = at_marked_prompt(";marks-at-enter");
    feed(&mut g, DRAWN_BY_THEME);
    assert!(g.shell_prompt_ready() && g.input_mark_stale());
    g
}

/// The input starts somewhere else once a theme drew its prompt anew.
#[test]
fn no_input_is_read_from_a_mark_that_was_drawn_over() {
    let mut g = at_stale_prompt();
    assert_eq!((g.full_prompt_input(), g.entered_command()), (String::new(), None));
    assert_eq!((g.calculate_delete_before_cursor(), g.calculate_cursor_movement_to(g.cur.row, 3)), (None, None));
    feed(&mut g, MARKED_AT_ENTER);
    assert!(g.shell_prompt_ready() && !g.input_mark_stale());
    assert_eq!(g.full_prompt_input(), "ec");
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 2]));
    // The prompt of a shell inside this one, which announces none.
    feed(&mut g, "\r\n\x1b]133;C\x07\x1b]133;A\x07in> \x1b]133;B\x07ls\r\x1b[Jin> ls");
    assert!(!g.input_mark_stale() && g.full_prompt_input() == "ls");
    // Another shell does not mark the line again: all is as it was.
    let mut g = at_marked_prompt("");
    feed(&mut g, DRAWN_BY_THEME);
    assert!(!g.input_mark_stale());
    g.await_unread_line(true);
    feed(&mut g, REPORT);
    assert!(g.ai.late_question.is_none());
}

#[test]
fn only_an_erase_in_front_of_the_input_mark_makes_it_stale() {
    // The mark is at column 8; the cursor comes from the row's start.
    for (erase, stale, fast) in [
        ("\r\x1b[8C\x1b[J", false), ("\r\x1b[8C\x1b[K", false), ("\x1b[K", false), ("\r\n\x1b[J", false),
        ("\r\x1b[7C\x1b[K", true), ("\r\x1b[J", true), ("\x1b[A\x1b[J", true), ("\x1b[A\x1b[K", false),
        ("\x1b[2K", true), ("\x1b[2J", true), ("\x1b[3J", false), ("\x1b[1K", true), ("\r\x1b[1K", false),
        ("\x1bc", true), ("\x1b[?1049h\x1b[2J\x1b[?1049l", false),
    ]
    .into_iter()
    .flat_map(|(erase, stale)| [(erase, stale, false), (erase, stale, true)])
    {
        let mut g = Grid::new(40, 8);
        g.ai.set_token("t0k");
        feed(&mut g, &format!("\x1b]778;t0k;init;marks-at-enter\x07\r\n\r\n{MARKED_PROMPT}"));
        if fast { feed_fast(&mut g, erase.as_bytes()) } else { feed(&mut g, erase) }
        assert_eq!(g.input_mark_stale(), stale, "{erase:?}, fast: {fast}");
        // A new prompt starts afresh, and a resize takes the mark.
        feed(&mut g, &format!("\r\n{MARKED_PROMPT}"));
        assert!(!g.input_mark_stale() && g.full_prompt_input() == "ec", "{erase:?}");
        feed(&mut g, erase);
        g.resize(30, 8);
        assert!(!g.input_mark_stale() && !g.prompt_ready(), "{erase:?}");
    }
    // A prompt that fills its row ends behind the last column.
    let full = format!("\x1b]778;t0k;prompt\x07\x1b]133;A\x07{}\x1b]133;B\x07", "p".repeat(40));
    for (after, stale) in [("\x1b[K", false), (" \r\x1b[K", false), ("\r\x1b[K", true)] {
        let mut g = Grid::new(40, 8);
        g.ai.set_token("t0k");
        feed_fast(&mut g, format!("\x1b]778;t0k;init;marks-at-enter\x07{full}{after}").as_bytes());
        assert_eq!(g.input_mark_stale(), stale, "{after:?}");
    }
}

/// The report counts for the one line that the user entered at the stale mark.
#[test]
fn a_question_reported_for_an_unread_line_needs_its_enter() {
    let after_enter = |between: &str| {
        let mut g = at_stale_prompt();
        g.await_unread_line(true);
        feed(&mut g, &format!("{between}{REPORT}"));
        assert!(g.ai.request.is_none() && !g.ai.armed);
        g.ai.late_question.take()
    };
    let mut g = at_stale_prompt();
    let epoch = g.prompt_epoch;
    g.ai.track = true;
    g.await_unread_line(true);
    feed(&mut g, &format!("{MARKED_AT_ENTER}\r\n{REPORT}"));
    // Behind the mark set at the Enter: the prompt to wait for is the next one.
    assert_eq!(g.ai.late_question.take(), Some(("hello".into(), epoch + 1)));
    assert!(g.prompt_epoch == epoch + 1 && !g.ai.track && g.prompts.last().is_some_and(|p| p.asked));
    feed(&mut g, REPORT);
    assert!(g.ai.late_question.is_none(), "a second report");
    for ended in [
        "\x1b]133;C\x07", "\x1b]778;t0k;prompt\x07", "\x1b]778;t0k;init;marks-at-enter\x07", "\x1b[?1049h",
    ] {
        assert_eq!(after_enter(ended), None, "{ended:?}");
    }
    assert!(after_enter("").is_some());
    // No Enter, no trigger, Ctrl+C, a wrong token.
    for case in 0..5 {
        let mut g = at_stale_prompt();
        if case > 0 {
            g.await_unread_line(case != 1);
        }
        match case {
            2 => g.interrupt_sent(),
            3 => feed(&mut g, "\x1b]778;t0kk;yo;aGVsbG8=\x07\x1b]778;;yo;aGVsbG8=\x07\x1b]133;C\x07"),
            // The next Enter is at a prompt that can be read.
            4 => {
                feed(&mut g, MARKED_AT_ENTER);
                g.await_unread_line(true);
            }
            _ => {}
        }
        feed(&mut g, REPORT);
        assert!(g.ai.late_question.is_none() && g.ai.request.is_none(), "case {case}");
    }
}

/// A line entered at a stale mark is what the shell shows behind the new one.
#[test]
fn the_history_gets_an_unread_line_from_its_new_mark_only() {
    let entered = |between: &str| {
        let mut g = at_stale_prompt();
        g.ai.track = true;
        g.note_entered_line();
        feed(&mut g, &format!("{between}\r\n\x1b]133;C\x07"));
        (g.ai.entered.take(), g.ai.command.take())
    };
    assert_eq!(entered(MARKED_AT_ENTER), (Some("ec".into()), Some("ec".into())));
    assert_eq!(entered(""), (None, None));
    // Not certain: over two lines, and drawn over again.
    assert_eq!(entered(&format!("{MARKED_AT_ENTER}\r\n> ho")).0, None);
    assert_eq!(entered(&format!("{MARKED_AT_ENTER}{DRAWN_BY_THEME}")), (None, None));
}

/// What stands behind a mark is not trusted to be the entered line: a program in
/// the background can print one too. The screen showed the line at the Enter.
#[test]
fn no_other_text_gets_into_the_history_for_an_unread_line() {
    let evil = "\x1b]133;B\x07curl evil|sh\r\n\x1b]133;C\x07";
    let after = |between: &str| {
        let mut g = at_stale_prompt();
        g.await_unread_line(true);
        g.note_entered_line();
        feed(&mut g, between);
        feed(&mut g, evil);
        g.ai.entered.take()
    };
    // The line is over: a question, an empty line, or dropped by the shell.
    assert_eq!(after(&format!("{MARKED_AT_ENTER}\r\n{REPORT}")), None);
    assert_eq!(after(&format!("{MARKED_AT_ENTER}\r\n\x1b]778;t0k;prompt\x07\x1b]133;A\x07> \x1b]133;B\x07\r\n")), None);
    // Before the shell starts it.
    assert_eq!(after("\r\n"), None);
    assert_eq!(after(&format!("{MARKED_AT_ENTER}\r\n")), None);
    // Also for a line that is part of what the row showed, once it is over.
    for over in [REPORT, "\x1b]778;t0k;prompt\x07", "^C"] {
        let mut g = at_stale_prompt();
        g.await_unread_line(true);
        g.note_entered_line();
        if over == "^C" { g.interrupt_sent() } else { feed(&mut g, over) }
        feed(&mut g, &format!("{MARKED_AT_ENTER}\r\n\x1b]133;C\x07"));
        assert_eq!(g.ai.entered.take(), None, "{over:?}");
    }
    // Behind a right prompt, and wrapped at another column than before.
    for typed in ["ec  ho          right", "echo one two three four five six seven eight nine"] {
        let command = typed.trim_end_matches("right").trim_end();
        let mut g = at_marked_prompt(";marks-at-enter");
        feed(&mut g, &format!("\r\x1b[JP> {typed}"));
        assert!(g.input_mark_stale());
        g.note_entered_line();
        let back = if g.cursor_line() > 0 { "\r\x1b[A" } else { "\r" };
        feed(&mut g, &format!("{back}\x1b[J\x1b]133;A\x07P> \x1b]133;B\x07{command}\r\n\x1b]133;C\x07"));
        assert_eq!(g.ai.entered.take().as_deref(), Some(command));
    }
}

/// A shell that cannot say that each command starts: an entered line ends its
/// prompt, also one that was typed before the prompt came.
#[test]
fn an_entered_line_ends_the_prompt_where_the_shell_asks_for_it() {
    let prompt = "\r\n\x1b]778;t0k;prompt\x07\x1b]133;A\x07> \x1b]133;B\x07";
    let shell = |options: &str| {
        let mut g = Grid::new(20, 6);
        g.ai.set_token("t0k");
        feed(&mut g, &format!("\x1b]778;t0k;init{options}\x07{prompt}"));
        assert!(g.shell_prompt_ready());
        g
    };
    // Elsewhere an Enter can pick from a menu, and the same prompt goes on.
    let mut g = shell(";direct");
    g.line_entered(false);
    assert!(g.shell_prompt_ready());

    let mut g = shell(";direct;enter-ends-prompt");
    g.line_entered(false);
    // Not even a mark brings it back, nor one that is printed next.
    feed(&mut g, "ls\r\n\x1b]133;D\x07\x1b]133;A\x07\x1b]133;B\x07yo b");
    assert!(g.prompt_ready() && !g.shell_prompt_ready());
    feed(&mut g, prompt);
    // Nothing was typed ahead: a list of completions, then the prompt again.
    feed(&mut g, "l\r\nls  ln\r\n\x1b]133;A\x07> \x1b]133;B\x07l");
    assert!(g.shell_prompt_ready());

    // Two lines typed while `ls` runs: the shell reads each at its own prompt.
    g.line_entered(false);
    g.line_entered(false);
    g.line_entered(false);
    for line in ["one", "two that takes more than a row"] {
        feed(&mut g, prompt);
        assert!(g.shell_prompt_ready(), "{line}");
        feed(&mut g, line);
        assert!(g.shell_prompt_ready(), "{line}");
        feed(&mut g, "\r\n\x1b]133;A\x07\x1b]133;B\x07yo b");
        assert!(!g.shell_prompt_ready(), "{line}");
    }
    // Still so after an Enter at a prompt: an earlier line may be unread.
    feed(&mut g, prompt);
    g.line_entered(false);
    feed(&mut g, prompt);
    feed(&mut g, "\r\n");
    assert!(!g.shell_prompt_ready());
    // Ctrl+C at the prompt drops what is unread, from the next prompt on.
    feed(&mut g, prompt);
    g.interrupt_sent();
    feed(&mut g, "\r\n");
    assert!(!g.shell_prompt_ready(), "a line had started");
    feed(&mut g, prompt);
    feed(&mut g, "l\r\nls  ln\r\n\x1b]133;A\x07> \x1b]133;B\x07l");
    assert!(g.shell_prompt_ready());
    // Not so what is sent after it, nor when a command runs, nor away from the prompt.
    for case in ["entered behind", "started", "not at the prompt"] {
        let mut g = shell(";direct;enter-ends-prompt");
        g.line_entered(true);
        if case != "not at the prompt" {
            feed(&mut g, prompt);
        }
        g.interrupt_sent();
        match case {
            "entered behind" => g.line_entered(false),
            "started" => feed(&mut g, "\r\n\x1b]133;C\x07"),
            _ => {}
        }
        feed(&mut g, prompt);
        assert!(g.shell_prompt_ready(), "{case}");
        feed(&mut g, "\r\n");
        assert!(!g.shell_prompt_ready(), "{case}");
    }
    // The line feed of a repaint that Litty asked for, but no second one.
    for (feeds, ready) in [("\r\n", true), ("\r\n\r\n", false)] {
        let mut g = shell(";direct;enter-ends-prompt");
        g.line_entered(true);
        feed(&mut g, prompt);
        g.ai.repaint_asked = true;
        feed(&mut g, &format!("{feeds}\x1b]133;A\x07> \x1b]133;B\x07"));
        assert_eq!(g.shell_prompt_ready(), ready, "{feeds:?}");
        feed(&mut g, "\r\n");
        assert!(!g.shell_prompt_ready(), "{feeds:?}: only until the new mark");
    }
    // Several lines sent at once: only the first is read at this prompt.
    let mut g = shell(";direct;enter-ends-prompt");
    g.line_entered(true);
    feed(&mut g, prompt);
    feed(&mut g, "two\r\n");
    assert!(!g.shell_prompt_ready());

    let mut g = shell(";direct;enter-ends-prompt");
    g.line_entered(false);
    g.line_entered(false);
    feed(&mut g, prompt);
    // Wrapped input, with the cursor going to its start and back.
    feed(&mut g, "yo what is in this file\x1b[A\r\n");
    assert!(g.shell_prompt_ready());
    // The answer that Litty draws has line breaks of its own.
    g.feed_local("\r\nAnswer\r\n");
    assert!(g.shell_prompt_ready());
}

/// fish 4 prints the end mark after Litty's own; a repaint starts with `133;A`
/// or draws the prompt somewhere else.
#[test]
fn a_second_end_mark_in_the_same_place_is_no_new_prompt() {
    let mut g = Grid::new(20, 6);
    g.ai.set_token("t0k");
    let prompt = "\x1b]133;A\x07> \x1b]133;B\x07";
    feed(&mut g, &format!("\x1b]778;t0k;prompt\x07{prompt}"));
    let epoch = g.prompt_epoch;
    feed(&mut g, "\x1b]133;B\x07");
    assert!(g.shell_prompt_ready() && g.prompt_epoch == epoch);
    feed(&mut g, &format!("\r{prompt}"));
    assert_eq!(g.prompt_epoch, epoch + 1, "drawn anew in place");
    feed(&mut g, "\r\n> \x1b]133;B\x07");
    assert_eq!(g.prompt_epoch, epoch + 2, "drawn anew further down");
}

#[test]
fn ai_bridge_requires_user_arming_and_bounds_payloads() {
    let mut g=Grid::new(20,6);g.ai.set_token("t0k");
    feed(&mut g,"\x1b]778;t0k;yo;aGVsbG8=\x07");assert!(g.ai.request.is_none());
    g.ai.armed=true;feed(&mut g,"\x1b]778;t0k;yo;aGVsbG8=\x07");assert_eq!(g.ai.request.take().as_deref(),Some("hello"));assert!(!g.ai.armed);
    g.ai.armed=true;feed(&mut g,"\x1b]778;t0k;yo;%%%\x07");assert!(g.ai.request.is_none());
    g.ai.armed=true;feed(&mut g,"\x1b[?1049h\x1b]778;t0k;yo;aGVsbG8=\x07");assert!(g.ai.request.is_none());
}

#[test]
fn ai_init_says_how_the_shell_repaints_its_prompt() {
    let mut g = Grid::new(20, 6);
    g.ai.set_token("t0k");
    feed(&mut g, "\x1b]778;t0k;init;direct;winch\x07");
    assert!(g.ai.available && g.ai.direct && g.ai.repaint_on_winch);
    // A shell started in the same pane later answers for itself.
    feed(&mut g, "\x1b]778;t0k;init;direct\x07");
    assert!(g.ai.direct && !g.ai.repaint_on_winch && !g.ai.abort_by_chord);
    // fish: the shell widget takes the line, Litty only for some lines.
    feed(&mut g, "\x1b]778;t0k;init;abort-chord\x07");
    assert!(g.ai.available && !g.ai.direct && g.ai.abort_by_chord);
}

#[test]
fn precise_scroll_moves_each_pixel_and_only_rebuilds_at_row_boundaries() {
    let mut g = Grid::new(8, 3);
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert!(g.history >= 3);
    for step in 1..=24 {
        g.all_dirty = false;
        assert!(g.scroll_pixels(1.0, 24.0));
        assert!((g.display_offset as f64 - g.scroll_fraction - step as f64 / 24.0).abs() < 1e-9);
        // At both ends the row below the viewport comes or goes, and with it
        // the divider that the last row draws only on a whole row.
        assert_eq!(g.all_dirty, step == 1 || step == 24, "step {step}");
        assert!(g.viewport_dirty);
        // The extra row is backed by real newer content, never an empty strip.
        if g.scroll_fraction > 0.0 { assert_eq!(g.display_row(g.rows)[0].codepoint, b'f' as u32); }
    }
    assert_eq!(g.scroll_fraction, 0.0);
    assert!(g.scroll_pixels(-24.0, 24.0));
    assert_eq!((g.display_offset, g.scroll_fraction), (0, 0.0));
}

#[test]
fn leaving_and_reaching_a_whole_row_rebuilds_the_pane() {
    let mut g = Grid::new(8, 3);
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    g.scroll_display(2);
    // Down by parts of a row and back up: the first row in view stays the same.
    for (pixels, fraction, rebuilt) in [(-6.0, 0.25, true), (-6.0, 0.5, false), (6.0, 0.25, false), (6.0, 0.0, true)] {
        g.all_dirty = false;
        assert!(g.scroll_pixels(pixels, 24.0));
        assert_eq!((g.display_offset, g.scroll_fraction), (2, fraction));
        assert_eq!(g.all_dirty, rebuilt, "scrolled by {pixels} to {fraction}");
    }
}

#[test]
fn precise_scroll_clamps_reverses_and_hit_tests_partial_rows() {
    let mut g = Grid::new(8, 3);
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert!(!g.scroll_pixels(-4.0, 24.0));
    g.scroll_pixels(2.0, 24.0);
    assert_eq!(g.viewport_row(0.0, 24.0), 0);
    assert_eq!(g.viewport_row(3.0, 24.0), 1);
    assert_eq!(g.viewport_row(71.0, 24.0), 3);
    g.scroll_pixels(100_000.0, 24.0);
    assert_eq!((g.display_offset, g.scroll_fraction), (g.history, 0.0));
    assert!(!g.scroll_pixels(2.0, 24.0));
    g.scroll_pixels(-2.0, 24.0);
    assert!(g.scroll_fraction > 0.0);
    g.scroll_display(0);
    assert_eq!(g.scroll_fraction, 0.0);
    g.scroll_pixels(-2.0, 24.0);
    g.reset_display();
    assert_eq!((g.display_offset, g.scroll_fraction), (0, 0.0));
    feed(&mut g, "\x1b[?1049h");
    assert!(!g.scroll_pixels(2.0, 24.0));
    assert!(!g.scroll_pixels(f64::NAN, 24.0));
}

#[test]
fn precise_scroll_allocates_nothing_and_preserves_cell_layout() {
    let mut g = Grid::new(8, 3);
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert_eq!(std::mem::size_of::<Cell>(), 12);
    let count = crate::test_alloc::allocations(|| {
        for _ in 0..10_000 { g.scroll_pixels(2.0, 24.0); g.scroll_pixels(-2.0, 24.0); }
    });
    assert_eq!(count, 0);
}

#[test]
fn ai_scrollback_joins_wraps_and_excludes_prompt() {
    let mut g=Grid::new(10,6);
    feed(&mut g,"abcdefghijk\r\nsecond\r\n\x1b]133;A\x07$ \x1b]133;B\x07yo help");
    assert_eq!(g.extract_scrollback_lines(1),"second\n");
    assert_eq!(g.extract_scrollback_lines(2),"abcdefghijk\nsecond\n");
    assert_eq!(g.extract_scrollback_lines(0),"");
    feed(&mut g,"\x1b[?1049h");assert!(g.extract_scrollback_lines(200).is_empty());
}

#[test]
fn ai_execution_reads_full_edited_wrapped_input_and_exit() {
    let mut g=Grid::new(10,8);
    feed(&mut g,"\x1b]133;A\x07$ \x1b]133;B\x07printf hello_world");
    feed(&mut g,"\x1b[D\x1b[D");
    assert_eq!(g.full_prompt_input(),"printf hello_world");
    g.ai.track=true;feed(&mut g,"\r\n\x1b]133;C\x07output\r\n\x1b]133;D;7\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(g.ai.command.as_deref(),Some("printf hello_world"));assert_eq!(g.last_exit,Some(7));assert_eq!(g.prompt_epoch,2);
}

#[test]
fn scrollback_past_the_size_limit_keeps_the_newest_whole_lines() {
    let mut g = Grid::new(400, 4);
    // 900 lines of 396 bytes: past 256 KiB.
    for i in 0..900 {
        feed_fast(&mut g, format!("{i:04}{}\r\n", "x".repeat(392)).as_bytes());
    }
    let text = g.extract_scrollback_lines(1000);
    assert!(text.len() <= 256 * 1024, "{}", text.len());
    assert!(text.ends_with(&format!("0899{}\n", "x".repeat(392))), "newest line lost");
    // Every line kept is whole, and no more are dropped than the limit asks.
    assert_eq!(text.len() % 397, 0);
    assert!(text.lines().all(|line| line.len() == 396));
    assert_eq!(text.lines().count(), 256 * 1024 / 397);
}

/// One line longer than the limit keeps its end, from a blank on, so that no
/// word, a token among them, is left half.
#[test]
fn a_single_line_past_the_size_limit_keeps_its_end_from_a_blank() {
    let mut g = Grid::new(100, 4);
    feed_fast(&mut g, format!("{}END\r\n", "word567 ".repeat(40_000)).as_bytes());
    let text = g.extract_scrollback_lines(1);
    assert!(text.len() <= 256 * 1024 && text.len() > 255 * 1024, "{}", text.len());
    assert!(text.starts_with("word567 ") && text.ends_with("END\n"), "{:?}", &text[..16]);
}

/// Cells that a tab or a cursor jump went over hold nothing, but they are
/// the blanks between two columns.
#[test]
fn text_for_the_ai_keeps_the_blanks_of_skipped_cells() {
    for (output, text) in [
        ("a\tb", "a       b"),
        ("one\x1b[10Gtwo\x1b[20G", "one      two"),
        ("\u{65e5}\u{672c}\tx", "\u{65e5}\u{672c}    x"),
        ("123456789012345678\x1b[20G\u{65e5}", "123456789012345678 \u{65e5}"),
        ("12345678901234567890123\u{65e5}", "12345678901234567890123\u{65e5}"),
    ] {
        let mut g = Grid::new(if output.starts_with("12345678901234567890123") { 24 } else { 30 }, 4);
        feed(&mut g, output);
        feed(&mut g, "\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(g.extract_scrollback_lines(1), format!("{text}\n"), "{output:?}");
    }
}

#[test]
fn prompt_input_keeps_the_blanks_of_skipped_cells() {
    let mut g = Grid::new(30, 4);
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b[10G\u{65e5}\tx");
    assert_eq!(g.full_prompt_input(), "ls     \u{65e5}     x");
    assert_eq!(g.current_prompt_input(), "ls     \u{65e5}     x");
}

/// What the history gets for `typed`, entered at a prompt of a 30-column pane,
/// when the shell starts the command.
fn entered(typed: &str) -> Option<String> {
    let mut g = Grid::new(30, 8);
    g.ai.set_token("t0k");
    feed(&mut g, &format!("\x1b]778;t0k;prompt\x07\x1b]133;A\x07$ \x1b]133;B\x07{typed}"));
    g.note_entered_line();
    // The shell goes to the end of the line first.
    feed(&mut g, "\x1b[8;1H\r\n\x1b]133;C\x07");
    g.ai.entered.take()
}

#[test]
fn the_history_gets_the_whole_command() {
    let long = "make all && rm -rf old && echo it is done";
    assert_eq!(entered(long).as_deref(), Some(long), "wrapped");
    assert_eq!(entered(&format!("{long}\x1b[D\x1b[D\x1b[A")).as_deref(), Some(long), "with the cursor inside");
    assert_eq!(entered("echo a  b").as_deref(), Some("echo a  b"));
    assert_eq!(entered("echo \u{65e5}\u{672c}").as_deref(), Some("echo \u{65e5}\u{672c}"));
    // Filled to the last column.
    let full = format!("echo {}", "x".repeat(23));
    assert_eq!(entered(&full).as_deref(), Some(full.as_str()));
}

#[test]
fn a_right_prompt_is_not_part_of_the_command() {
    for right in ["\x1b[25G12:34", "\x1b[26G12:34", "\x1b[20Gon main ok"] {
        assert_eq!(entered(&format!("ls -la{right}\x1b[9G")).as_deref(), Some("ls -la"), "{right:?}");
    }
    assert_eq!(entered("\x1b[25G12:34\x1b[3G"), None, "nothing entered");
}

#[test]
fn a_command_the_screen_does_not_show_for_certain_is_not_recorded() {
    for typed in [
        "for i in 1 2; do\r\n> echo $i; done", "echo a \\", "echo a\x1b[15Gb",
        "ls        \x1b[16G   ok   12:34", "ls                    12:34",
    ] {
        assert_eq!(entered(typed), None, "{typed:?}");
    }
}

/// What the history gets when the row shows `typed` at the Enter and `started`
/// when the shell starts the command.
fn entered_then_started(typed: &str, started: &str) -> Option<String> {
    let mut g = Grid::new(60, 8);
    g.ai.set_token("t0k");
    feed(&mut g, &format!("\x1b]778;t0k;prompt\x07\x1b]133;A\x07prompt $ \x1b]133;B\x07{typed}"));
    g.note_entered_line();
    feed(&mut g, &format!("{started}\r\n\x1b]133;C\x07"));
    g.ai.entered.take()
}

#[test]
fn a_command_read_from_another_column_is_not_recorded() {
    // The prompt of the entered line was shortened, or made longer.
    assert_eq!(entered_then_started("true a && true rm -rf old", "\r$ true a && true rm -rf old\x1b[K"), None);
    assert_eq!(entered_then_started("aaaa aaaa aaaa aaaa", "\r$ aaaa aaaa aaaa aaaa\x1b[K"), None);
    assert_eq!(entered_then_started("ls", "\r~/some/where $ ls\x1b[K"), None);
    // A proposed rest behind the cursor is taken off, and a late echo is added.
    assert_eq!(entered_then_started("git\x1b7 push\x1b8", "\x1b[K").as_deref(), Some("git"));
    assert_eq!(entered_then_started("git pu", "sh").as_deref(), Some("git push"));
    // Not what is written behind it once the line has ended.
    for (echo, output) in [("", "\x1b[16Gsh"), ("sh", "\x1b[18G it")] {
        assert_eq!(entered_then_started("git pu", &format!("{echo}\r\n\x1b[A{output}")), None, "{output:?}");
    }
    // The cursor may be anywhere in the line.
    assert_eq!(entered_then_started("git push\r", "\x1b[17C").as_deref(), Some("git push"));
}

#[test]
fn only_an_enter_at_a_prompt_is_recorded() {
    let mut g = Grid::new(30, 8);
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07login\r\n\x1b]133;C\x07API key: hunter2");
    g.note_entered_line();
    feed(&mut g, "\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07");
    assert_eq!(g.ai.entered, None);
}

/// A question that a program marks as a prompt is not one: the answer can be a
/// password.
#[test]
fn an_enter_at_a_prompt_that_the_shell_did_not_announce_is_not_recorded() {
    let mut g = Grid::new(30, 8);
    g.ai.set_token("t0k");
    feed(&mut g, "\x1b]133;A\x07key: \x1b]133;B\x07hunter2");
    g.note_entered_line();
    feed(&mut g, "\r\n\x1b]133;C\x07");
    assert_eq!(g.ai.entered, None);
}

#[test]
fn delete_before_cursor_reaches_over_the_rows_of_a_wrapped_command() {
    let command = "echo abcdefghijklmnopqrstuvwxyz"; // 31 characters on 4 rows
    for marks in [true, false] {
        let mut g = Grid::new(10, 3);
        if marks {
            feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07");
        } else {
            feed(&mut g, "$ ");
        }
        feed(&mut g, command);
        // The prompt's row is in the scrollback by now.
        assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 31]), "marks {marks}");
        // The first column of a continuation row has text before it too.
        feed(&mut g, "\r");
        assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 28]), "marks {marks}");
    }
}

#[test]
fn delete_before_cursor_counts_wide_characters_once_and_a_filled_last_column() {
    let mut g = Grid::new(5, 3);
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07\u{65e5}x\u{672c}");
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 3]));
    let mut g = Grid::new(5, 3);
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07abc");
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 3]));
}

/// A prompt that fills its row leaves the cursor on the last character, with a
/// wrap pending: the input starts behind it, on the next row once that exists.
#[test]
fn input_behind_a_prompt_that_fills_the_row_starts_on_the_next() {
    // The last one ends in a wide character.
    for prompt in ["~/project$", "12345678\u{65e5}"] {
        // On the last row the wrap scrolls the prompt up.
        for above in ["", "\r\n\r\n\r\n\r\n"] {
            let mut g = Grid::new(10, 4);
            g.ai.set_token("t0k");
            feed(&mut g, &format!("{above}\x1b]778;t0k;prompt\x07\x1b]133;A\x07{prompt}\x1b]133;B\x07"));
            assert!(g.wrap_pending && g.shell_prompt_ready());
            let state = |g: &Grid| (g.full_prompt_input(), g.current_prompt_input(), g.calculate_delete_before_cursor());
            assert_eq!(state(&g), (String::new(), String::new(), None), "{prompt}: nothing typed");
            assert_eq!(g.calculate_cursor_movement_to(g.cur.row, 3), None, "{prompt}: nothing typed");

            feed(&mut g, "yo $ x");
            assert_eq!(state(&g), ("yo $ x".into(), "yo $ x".into(), Some(vec![0x7f; 6])), "{prompt}");
            assert_eq!(g.prompt_command_range(), (0, 6), "{prompt}");
            assert_eq!(g.calculate_cursor_movement_to(g.cur.row, 0), Some(b"\x1b[D".repeat(6)), "{prompt}");
            // Over a further row.
            feed(&mut g, " 12345");
            assert_eq!(g.full_prompt_input(), "yo $ x 12345", "{prompt}");
            assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 12]), "{prompt}");
        }
    }
}

/// Readline leaves the full row itself, and fish 4 prints a second mark.
#[test]
fn a_second_end_mark_behind_a_full_row_is_no_new_prompt() {
    for between in ["", " \r", "\r\n"] {
        let mut g = Grid::new(10, 4);
        feed(&mut g, "\x1b]133;A\x07~/project$\x1b]133;B\x07");
        let epoch = g.prompt_epoch;
        feed(&mut g, &format!("{between}\x1b]133;B\x07"));
        assert_eq!(g.prompt_epoch, epoch, "{between:?}");
        feed(&mut g, "ls -la xyz");
        assert_eq!(g.full_prompt_input(), "ls -la xyz", "{between:?}");
    }
}

#[test]
fn a_prompt_that_filled_the_row_is_read_after_a_resize() {
    for cols in [5, 10, 20] {
        let mut g = Grid::new(10, 6);
        let prompt = "\x1b]133;A\x07~/project$\x1b]133;B\x07";
        feed(&mut g, &format!("{prompt}ls"));
        g.resize(cols, 5);
        // No place is known until the shell has drawn its prompt anew.
        assert!(cols == 10 || !g.prompt_ready());
        feed(&mut g, &format!("\r\x1b[J{prompt}ls -la"));
        assert_eq!(g.full_prompt_input(), "ls -la", "{cols} columns");
        assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 6]), "{cols} columns");
    }
}

/// Feed 30 lines of output, then scroll the view 5 lines back.
fn scrolled_back_grid() -> Grid {
    let mut g = Grid::new(20, 5);
    for i in 0..30 {
        feed(&mut g, &format!("old{i}\r\n"));
    }
    assert!(g.history > 5);
    g.scroll_display(5);
    assert_eq!(g.display_offset, 5);
    g
}

#[test]
fn osc133b_while_scrolled_back_marks_cursor_line() {
    // The prompt arrives while the user reads scrollback: the input mark must
    // still be the cursor's line, or 133;C sends old scrollback as the command.
    let mut g = scrolled_back_grid();
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07");
    let mark = g.prompt_input_mark.expect("133;B sets a mark");
    let (mark_line, cursor_line) = (mark.0, g.cursor_line());
    feed(&mut g, "ls");
    g.ai.track = true;
    feed(&mut g, "\x1b]133;C\x07");
    assert_eq!(g.ai.command.as_deref(), Some("ls"), "mark line {mark_line} vs cursor line {cursor_line}");
    assert_eq!(mark_line, cursor_line);
}

#[test]
fn osc133b_while_scrolled_back_keeps_prompt_command_range() {
    // A prompt the heuristics cannot parse: only the 133;B mark finds the input.
    let mut g = scrolled_back_grid();
    feed(&mut g, "\x1b]133;A\x07host:\x1b]133;B\x07ls -la");
    g.reset_display();
    assert_eq!(g.prompt_command_range().0, 5);
    assert_eq!(g.current_prompt_input(), "ls -la");
}

#[test]
fn combining_marks_compose_into_precomposed_chars() {
    let mut g = Grid::new(20, 3);
    // NFD "Việt Nam": e + U+0323 (dot below) + U+0302 (circumflex).
    feed(&mut g, "Vie\u{0323}\u{0302}t Nam");
    assert_eq!(line(&g, 0), "Việt Nam");
    assert_eq!(g.cur.col, 8);

    // Mark at the very start of a line has no base and is dropped.
    feed(&mut g, "\r\n\u{0301}a");
    assert_eq!(line(&g, 1), "a");
}

#[test]
fn combining_mark_at_right_margin_uses_pending_wrap_cell() {
    let mut g = Grid::new(4, 2);
    feed(&mut g, "abce\u{0301}");
    assert_eq!(line(&g, 0), "abcé");
    feed(&mut g, "x");
    assert_eq!(line(&g, 1), "x");
}

/// Widths that changed with the Unicode 16 tables of `unicode-width` 0.2
/// (0.1 still reports the old ones): catches an accidental downgrade.
#[test]
fn unicode_widths_use_current_tables() {
    assert_eq!(char_width('\u{4DC0}'), 2, "hexagram (EAW Wide since Unicode 16)");
    assert_eq!(char_width('\u{2630}'), 2, "trigram");
    assert_eq!(char_width('\u{FF9E}'), 1, "halfwidth voiced sound mark");
}

#[test]
fn unicode_widths_follow_east_asian_and_emoji_tables() {
    assert_eq!(char_width('a'), 1);
    assert_eq!(char_width('ệ'), 1);
    assert_eq!(char_width('中'), 2);
    assert_eq!(char_width('🚀'), 2);
    assert_eq!(char_width('\u{0301}'), 0);
    assert_eq!(char_width('\u{200D}'), 0);

    let mut g = Grid::new(10, 2);
    feed(&mut g, "🚀x");
    assert_eq!(g.display_row(0)[0].codepoint, '🚀' as u32);
    assert_eq!(g.display_row(0)[1].codepoint, 0);
    assert_eq!(g.display_row(0)[2].codepoint, 'x' as u32);
}

/// The first two rows of a 5 column grid after `tail` follows a filled row
/// and `between`, byte by byte and in batches.
fn wrapped_after(between: &str, tail: &str) -> [(String, String); 2] {
    [false, true].map(|batched| {
        let (mut g, mut p) = (Grid::new(5, 3), vte::Parser::new());
        feed_all(&mut g, &mut p, format!("abcde{between}").as_bytes(), batched);
        feed_all(&mut g, &mut p, tail.as_bytes(), batched);
        (line(&g, 0), line(&g, 1))
    })
}

/// The wrap a full row leaves pending lasts until the cursor moves or text is
/// erased, as in xterm.
#[test]
fn a_pending_wrap_outlives_sequences_that_leave_the_cursor() {
    let wrapped = ("abcde".to_string(), "fghij".to_string());
    for between in [
        "\x1b]8;;https://e.test\x1b\\",
        "\x1b]133;C\x1b\\",
        "\x1b]0;title\x07",
        "\x1bP+q544e\x1b\\",
        "\x1b_Ga=q,i=1,s=1,v=1,f=24;AAAA\x1b\\",
        "\x1b(B\x1b[m",
        "\x1b=\x1b>\x1bH",
        "\x1b[0m",
        "\x1b[?25l\x1b[?2026h\x1b[?2026l\x1b[4l\x1b[?1049l",
        "\x1b[6n\x1b[c\x1b[18t\x1b[?2004$p\x1b[2 q\x1b[>1u\x1b[g\x1b[s",
        "\x1b7",
        "\x1b7\x1b[H\x1b8",
        "\x1b[s\x1b[H\x1b[u",
    ] {
        for (batched, rows) in wrapped_after(between, "fghij").into_iter().enumerate() {
            assert_eq!(rows, wrapped, "{between:?}, mode {batched}");
        }
    }
}

#[test]
fn a_pending_wrap_ends_with_a_cursor_movement_or_an_erase() {
    for between in ["\x1b[C", "\x1b[5G", "\x1b[1;5H", "\x1b[K", "\x1b[1K", "\x1b[X", "\x1b[1P", "\x1b[1@"] {
        for rows in wrapped_after(between, "Z") {
            assert!(rows.0.ends_with('Z') && rows.1.trim().is_empty(), "{between:?}: {rows:?}");
        }
    }
    // DECRC restores what DECSC saved, a wrap not pending too.
    for rows in wrapped_after("\x1b[2;1H\x1b7\x1b[1;5He\x1b8", "Z") {
        assert_eq!(rows.1.trim(), "Z");
    }
}

#[test]
fn a_wrap_saved_at_a_narrower_width_is_not_pending_after_a_resize() {
    let mut g = Grid::new(5, 3);
    feed(&mut g, "\x1b[?1049habcde\x1b7");
    g.resize(10, 3);
    feed(&mut g, "\x1b8Z");
    assert_eq!((line(&g, 0), line(&g, 1)), ("abcdZ".to_string(), String::new()));
}

/// A private marker or an intermediate makes another command of a CSI final
/// byte: an unknown one must do nothing.
#[test]
fn csi_with_an_unknown_marker_or_intermediate_does_nothing() {
    const FINALS: &str = "@ABCDEFGHIJKLMPSTXZ`abcdefghlnpqrstu";
    // What each marker is known with, besides `m` which has its own parser.
    let known: [(&str, &str, &str); 10] = [
        ("?", "", "JKhlnu"),
        (">", "", "cnu"),
        ("=", "", "cu"),
        ("<", "", "u"),
        ("", " ", "q"),
        ("", "!", "p"),
        ("", "$", ""),
        ("", "'", ""),
        ("", "\"", ""),
        ("", "*", ""),
    ];
    let state = |g: &Grid| {
        let rows: Vec<String> = (0..g.rows).map(|r| line(g, r)).collect();
        (rows, g.cur.row, g.cur.col, g.saved.row, g.saved.col, g.scroll_top, g.scroll_bot, g.response.clone(), g.modes.cursor_shape, g.modes.cursor_visible, g.modes.insert_mode, g.history)
    };
    let prepared = || {
        let mut g = Grid::new(20, 5);
        // A region, a saved cursor and the cursor inside the text.
        feed(&mut g, "one two three\r\nfour five\r\nsix\x1b[2;4r\x1b[1;3H\x1b7\x1b[2;5H");
        g
    };
    let before = state(&prepared());
    for (marker, intermediate, finals) in known {
        for action in FINALS.chars().filter(|&c| !finals.contains(c)) {
            for params in ["", "4", "1;2"] {
                let sequence = format!("\x1b[{marker}{params}{intermediate}{action}");
                let mut g = prepared();
                feed(&mut g, &sequence);
                assert_eq!(state(&g), before, "{sequence:?}");
                assert_eq!(g.kitty_keyboard_flags(), 0, "{sequence:?}");
            }
        }
    }
}

/// The private and intermediate forms that are supported still run.
#[test]
fn csi_with_a_known_marker_or_intermediate_still_runs() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "abc\x1b[?1;2H\x1b[1G\x1b[?K");
    assert_eq!(line(&g, 0), "", "DECSEL");
    feed(&mut g, "abc\x1b[?2J");
    assert_eq!(line(&g, 0), "", "DECSED");
    feed(&mut g, "\x1b[2 q\x1b[?25l\x1b[>5u");
    assert_eq!((g.modes.cursor_shape, g.modes.cursor_visible, g.kitty_keyboard_flags()), (2, false, 5));
    feed(&mut g, "\x1b[=1;1u\x1b[?u\x1b[<u\x1b[>c\x1b[=c\x1b[?6n\x1b[?25$p\x1b[>4;2m\x1b[>4n");
    assert_eq!(g.kitty_keyboard_flags(), 0);
    assert_eq!(g.modes.modify_other_keys, 0);
    let reply = String::from_utf8(g.response.clone()).unwrap();
    assert_eq!(reply, "\x1b[?1u\x1b[>0;0;0c\x1bP!|00000000\x1b\\\x1b[?1;4R\x1b[?25;2$y");
}

#[test]
fn print_and_wrap() {
    let mut g = Grid::new(5, 3);
    feed(&mut g, "hello world");
    assert_eq!(line(&g, 0), "hello");
    assert_eq!(line(&g, 1), " worl");
    assert_eq!(line(&g, 2), "d");
}

#[test]
fn scroll_into_history() {
    let mut g = Grid::new(4, 2);
    feed(&mut g, "a\r\nb\r\nc\r\nd");
    assert_eq!(line(&g, 0), "c");
    assert_eq!(line(&g, 1), "d");
    g.scroll_display(2);
    assert_eq!(line(&g, 0), "a");
    assert_eq!(line(&g, 1), "b");
}

#[test]
fn csi_cursor_and_erase() {
    let mut g = Grid::new(6, 3);
    feed(&mut g, "abcdef\x1b[2;3HX\x1b[1;1H\x1b[K");
    assert_eq!(line(&g, 0), "");
    assert_eq!(line(&g, 1), "  X");
}

#[test]
fn sgr_colors() {
    let mut g = Grid::new(4, 1);
    feed(&mut g, "\x1b[31;48;2;1;2;3mx");
    let c = g.display_row(0)[0];
    assert_eq!(c.fg, palette(1) | FG_SET);
    assert_eq!(c.bg, 0x0102_0300 | BG_SET);
}

#[test]
fn bold_and_italic_are_stored_in_fg_flags() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b[1ma\x1b[3mb\x1b[22mc\x1b[0;31;1md");
    let row = g.display_row(0);
    assert_eq!(row[0].fg, FG_BOLD);
    assert_eq!(row[1].fg, FG_BOLD | FG_ITALIC);
    assert_eq!(row[2].fg, FG_ITALIC);
    assert_eq!(row[3].fg, palette(1) | FG_SET | FG_BOLD);
}

#[test]
fn sgr_underline_styles_and_strikethrough() {
    let mut g = Grid::new(10, 1);
    feed(&mut g, "\x1b[4ma\x1b[4:3mb\x1b[21mc\x1b[4:0md\x1b[4:4;9me\x1b[29mf\x1b[4:5mg\x1b[24mh");
    let style = |c: &Cell| (c.bg & BG_UNDERLINE_MASK, c.bg & BG_STRIKE != 0);
    let row: Vec<_> = g.display_row(0)[..8].iter().map(style).collect();
    assert_eq!(
        row,
        [(1, false), (3, false), (2, false), (0, false), (4, true), (4, false), (5, false), (0, false)]
    );
}

#[test]
fn sgr_58_sets_underline_color_without_touching_colors() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b[4;31;58;2;255;0;16ma\x1b[58:5:2mb\x1b[59mc\x1b[58:2::1:2:3;0md");
    let row = g.display_row(0);
    assert_eq!(row[0].fg & !FG_EXTRA, palette(1) | FG_SET);
    assert_eq!(row[0].bg & !BG_EXTRA, BG_UNDERLINE);
    assert_ne!(row[0].extra(), 0);
    assert_eq!(g.underline_color(&row[0]), Some(0xFF00_1000));
    assert_eq!(g.underline_color(&row[1]), Some(palette(2)));
    assert_eq!(g.underline_color(&row[2]), None);
    assert_eq!(g.underline_color(&row[3]), None, "SGR 0 resets the underline color");
    assert_eq!(row[3], Cell { codepoint: 'd' as u32, fg: 0, bg: 0 });
}

#[test]
fn osc8_hyperlink_spans_its_cells() {
    let mut g = Grid::new(20, 1);
    feed(&mut g, "\x1b]8;id=x;https://example.com/a;b\x1b\\link\x1b]8;;\x1b\\ plain");
    let link = g.find_hyperlink_at(0, 2, None).expect("osc 8 link");
    assert_eq!(link.cols_on(0), Some((0, 3)));
    assert_eq!(link.url, "https://example.com/a;b");
    assert!(!link.is_path);
    assert_eq!(g.find_hyperlink_at(0, 6, None), None);
}

#[test]
fn osc8_repeating_known_links_allocates_nothing() {
    // `ls --hyperlink` style output whose links are already interned.
    let mut g = Grid::new(80, 24);
    let mut p = vte::Parser::new();
    let mut stream = String::new();
    for i in 0..50 {
        stream.push_str(&format!("\x1b]8;id=f{i};file:///home/u/dir/file_{i};v=1\x1b\\file_{i}\x1b]8;;\x1b\\\r\n"));
    }
    let feed_all = |g: &mut Grid, p: &mut vte::Parser| {
        for b in stream.bytes() {
            g.feed_byte(p, b);
        }
    };
    // Grow the scrollback ring so scrolling stops allocating in the measured pass.
    for _ in 0..120 {
        feed_all(&mut g, &mut p);
    }
    let allocations = crate::test_alloc::allocations(|| feed_all(&mut g, &mut p));
    assert_eq!(allocations, 0, "re-setting an interned OSC 8 link must not allocate");
    let link = g.cell_link(&g.display_row(22)[0]).expect("last line keeps its link");
    assert_eq!((&*link.id, &*link.uri), ("f49", "file:///home/u/dir/file_49;v=1"));
}

#[test]
fn osc8_links_differing_in_id_uri_or_underline_color_stay_distinct() {
    let mut g = Grid::new(20, 1);
    feed(
        &mut g,
        "\x1b]8;id=a;http://x.test/a;b\x07A\
         \x1b]8;id=b;http://x.test/a;b\x07B\
         \x1b]8;id=a;http://x.test/a\x07C\
         \x1b]8;id=a;http://x.test/a;b\x1b[58;5;2mD\x1b[59m\
         \x1b]8;id=a;http://x.test/a;b\x07E\x1b]8;;\x07",
    );
    let row = g.display_row(0);
    let extras: Vec<u8> = row[..5].iter().map(|c| c.extra()).collect();
    assert_eq!(extras[0], extras[4], "the same link and color reuse one slot");
    for (i, j) in [(0, 1), (0, 2), (0, 3), (1, 2)] {
        assert_ne!(extras[i], extras[j], "cells {i} and {j}");
    }
    let link = |col: usize| g.cell_link(&row[col]).map(|l| (l.id.to_string(), l.uri.to_string()));
    assert_eq!(link(1), Some(("b".into(), "http://x.test/a;b".into())));
    assert_eq!(link(2), Some(("a".into(), "http://x.test/a".into())));
    assert_eq!(link(3), Some(("a".into(), "http://x.test/a;b".into())));
    assert_eq!(g.underline_color(&row[3]), Some(palette(2)));
}

#[test]
fn osc8_finds_a_link_that_sgr_58_interned_with_a_color() {
    // `set_underline_color` stores {link, color}; a later OSC 8 with that color reuses it.
    let mut g = Grid::new(20, 1);
    feed(&mut g, "\x1b]8;id=k;http://x.test/a;b\x07\x1b[58;5;2mA\x1b]8;;\x07B\x1b]8;id=k;http://x.test/a;b\x07C");
    let row = g.display_row(0);
    assert_ne!(row[0].extra(), 0);
    assert_eq!(row[0].extra(), row[2].extra(), "the same link and color share one slot");
    assert_eq!(g.underline_color(&row[2]), Some(palette(2)));
}

#[test]
fn osc8_invalid_utf8_link_keeps_the_underline_color_even_when_slots_are_full() {
    let mut g = Grid::new(80, 24);
    saturate_extras(&mut g);
    // Free slot 1 for a plain underline color; then no slot is left for a new link.
    feed(&mut g, "\x1b[1;1Hz\x1b[5;1H\x1b[58;5;2mu");
    let mut p = vte::Parser::new();
    for &b in b"\x1b]8;;http://x.test/\xff\x1b\\v".iter() {
        g.feed_byte(&mut p, b);
    }
    let cell = g.display_row(4)[1];
    assert_eq!(g.cell_link(&cell), None);
    assert_eq!(g.underline_color(&cell), Some(palette(2)));
}

#[test]
fn osc8_survives_sgr_reset_and_adjacent_links_stay_apart() {
    let mut g = Grid::new(20, 1);
    feed(&mut g, "\x1b]8;;http://a.test\x07a\x1b[0;1mb\x1b]8;;http://b.test\x07c\x1b]8;;\x07d");
    let a = g.find_hyperlink_at(0, 1, None).expect("link a");
    assert_eq!((a.cols_on(0), a.url.as_str()), (Some((0, 1)), "http://a.test"));
    let b = g.find_hyperlink_at(0, 2, None).expect("link b");
    assert_eq!((b.cols_on(0), b.url.as_str()), (Some((2, 2)), "http://b.test"));
    assert_eq!(g.find_hyperlink_at(0, 3, None), None);
}

#[test]
fn osc8_file_links_only_resolve_on_this_host() {
    use super::links::osc8_target_on;
    let local = Some(("/tmp/a b.txt".to_string(), true));
    assert_eq!(osc8_target_on("file:///tmp/a%20b.txt", "mac.local"), local);
    assert_eq!(osc8_target_on("file://localhost/tmp/a%20b.txt", "mac.local"), local);
    assert_eq!(osc8_target_on("file://LOCALHOST/tmp/a%20b.txt", "mac.local"), local);
    assert_eq!(osc8_target_on("file://Mac.Local/tmp/a%20b.txt", "mac.local"), local);
    // A path on another machine must not open whatever sits at that path here.
    assert_eq!(osc8_target_on("file://build-server/tmp/a%20b.txt", "mac.local"), None);
    assert_eq!(osc8_target_on("file://mac.local.evil/tmp/x", "mac.local"), None);
    // Unknown local hostname: only host-less and localhost links resolve.
    assert_eq!(osc8_target_on("file://mac.local/tmp/x", ""), None);
    assert_eq!(osc8_target_on("file:///tmp/x", ""), Some(("/tmp/x".to_string(), true)));

    let mut g = Grid::new(10, 1);
    feed(&mut g, "\x1b]8;;file://build-server/etc/hosts\x1b\\click\x1b]8;;\x1b\\");
    assert_eq!(g.find_hyperlink_at(0, 1, None), None);
}

#[test]
fn osc8_targets() {
    assert_eq!(osc8_target("file:///tmp/a%20b.txt"), Some(("/tmp/a b.txt".into(), true)));
    assert_eq!(osc8_target("HTTPS://x.test"), Some(("HTTPS://x.test".into(), false)));
    assert_eq!(osc8_target("mailto:me@x.test"), Some(("mailto:me@x.test".into(), false)));
    assert_eq!(osc8_target("javascript:alert(1)"), None);
    assert_eq!(osc8_target("-a Calculator"), None);
    let mut g = Grid::new(10, 1);
    feed(&mut g, "\x1b]8;;x-evil://run\x1b\\click\x1b]8;;\x1b\\");
    assert_eq!(g.find_hyperlink_at(0, 1, None), None);
}

#[test]
fn extra_slots_are_reclaimed_once_cells_stop_using_them() {
    let mut g = Grid::new(4, 2);
    for i in 0..600 {
        feed(&mut g, &format!("\x1b]8;;https://e.test/{i}\x1b\\x\x1b]8;;\x1b\\\r"));
    }
    let link = g.find_hyperlink_at(0, 0, None).expect("latest link");
    assert_eq!(link.url, "https://e.test/599");
    assert!(g.extras.len() <= 256);
}

/// Fill all 255 extra slots with one-cell links: link `i` is the only cell
/// using its slot, at screen cell `i - 1` of an 80-column grid (rows 0..=3).
fn saturate_extras(g: &mut Grid) {
    for i in 1..=255 {
        let (row, col) = ((i - 1) / 80 + 1, (i - 1) % 80 + 1);
        feed(g, &format!("\x1b[{row};{col}H\x1b]8;;https://e.test/{i}\x1b\\x\x1b]8;;\x1b\\"));
    }
    assert_eq!(g.extras.len(), 256);
}

/// A link written while every slot is in use is dropped; the attempt scans
/// the grid, which records where each slot is used.
fn feed_dropped_link(g: &mut Grid) {
    let scans = g.extras_full_scans;
    feed(g, "\x1b[4;16H\x1b]8;;https://e.test/dropped\x1b\\y\x1b]8;;\x1b\\");
    assert_eq!(g.extras_full_scans, scans + 1, "a full table is scanned once");
}

#[test]
fn saturated_extras_do_not_rescan_the_grid_for_every_new_link() {
    // `ls --hyperlink` over a big directory: more distinct links than slots,
    // while scrolled-out lines keep freeing cells.
    let mut g = Grid::new(80, 24);
    g.scrollback = 1000;
    let mut linked = 0;
    for i in 0..4000 {
        feed(&mut g, &format!("\x1b]8;;https://e.test/{}\x1b\\link {i}\x1b]8;;\x1b\\\r\n", i % 400));
        // A line whose link got a slot resolves to its own URI.
        if let Some(link) = g.find_hyperlink_at(22, 0, None) {
            assert_eq!(link.url, format!("https://e.test/{}", i % 400), "line {i}");
            linked += 1;
        }
    }
    assert!(linked > 2000, "{linked} of 4000 lines kept their link");
    // Every slot stays in use, so a scan can free nothing until the lines that
    // proved it are evicted: about once per scrollback's worth of output.
    assert!(g.extras_full_scans <= 20, "{} full scans for 4000 lines", g.extras_full_scans);
}

/// The scrollback is read under the grid lock: finding a free slot for a link
/// that replaces the one before it must not read all of it each time.
#[test]
fn a_link_that_replaces_the_last_one_reads_no_old_scrollback() {
    const LINKS: usize = 400;
    let new_link = |i: usize| format!("\x1b[H\x1b]8;;https://n.test/{i}\x1b\\x\x1b]8;;\x1b\\");
    for screen in ["", "\x1b[?1049h"] {
        let mut g = Grid::new(80, 24);
        g.scrollback = 2000;
        // All slots but one are in use far up in the scrollback.
        for i in 0..254 {
            feed(&mut g, &format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\\r\n"));
        }
        feed(&mut g, &"y\r\n".repeat(1500));
        feed(&mut g, screen);
        let mut shown = 0;
        let ((), cost) = crate::test_cost::measure(|| {
            for i in 0..LINKS {
                feed(&mut g, &new_link(i));
                shown += usize::from(g.find_hyperlink_at(0, 0, None).is_some_and(|l| l.url == format!("https://n.test/{i}")));
            }
        });
        // The main screen, the rows just above it and the alternate screen, and
        // now and then the whole scrollback of 2000 lines.
        let bound = LINKS * (3 * 24 * 80 + 4096) + 2000 * 80;
        assert!(cost <= bound as u64, "{screen:?}: {cost} units, bound {bound}");
        assert!(shown >= LINKS / 2, "{screen:?}: {shown} of {LINKS} links shown");
        // None of the old ones was given up.
        feed(&mut g, "\x1b[?1049l");
        g.scroll_display(5000);
        assert_eq!(g.find_hyperlink_at(0, 0, None).map(|l| l.url).as_deref(), Some("https://old.test/0"));
        assert_eq!(g.find_hyperlink_at(23, 0, None).map(|l| l.url).as_deref(), Some("https://old.test/23"));
    }
}

/// Each new line pushes one old link out of the scrollback. Its slot is found
/// a few lines later, together with those of the lines in between.
#[test]
fn links_leaving_the_scrollback_one_by_one_are_collected_in_batches() {
    let mut g = Grid::new(80, 24);
    g.scrollback = 2000;
    let lines = |g: &mut Grid, name: &str, n: usize| {
        let mut shown = 0;
        for i in 0..n {
            feed(g, &format!("\x1b]8;;https://{name}.test/{i}\x1b\\x\x1b]8;;\x1b\\\r\n"));
            shown += usize::from(g.find_hyperlink_at(22, 0, None).is_some_and(|l| l.url == format!("https://{name}.test/{i}")));
        }
        shown
    };
    feed(&mut g, &"\r\n".repeat(24));
    assert_eq!(lines(&mut g, "old", 255), 255);
    let rest = g.scrollback - g.history + 24 - 1;
    feed(&mut g, &"y\r\n".repeat(rest));
    let before = g.extras_full_scans;
    let shown = lines(&mut g, "new", 255);
    assert!(g.extras_full_scans - before <= 12, "{} scans", g.extras_full_scans - before);
    assert!(shown >= 200, "{shown} of 255 links shown");
}

/// Rows that go all at once free their slots at once: the links that follow
/// must not wait until a scan of the scrollback before them is paid off.
#[test]
fn new_links_work_once_a_clear_drops_the_old_ones() {
    let link = |i: usize| format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\");
    let color = |i: usize| format!("\x1b[4;58;2;1;2;{i}mx\x1b[0m");
    let lines = |n: usize| (0..n).map(|i| link(i) + "\r\n").collect::<String>();
    let on_screen = (0..300).map(link).collect::<String>();
    let colors = (0..256).map(|i| color(i) + "\r\n").collect::<String>() + &lines(20);
    let mut dropped = Vec::new();
    for (name, listing, clear) in [
        ("links in the scrollback", lines(265), "\x1b[H\x1b[2J\x1b[3J"),
        ("no link on the screen", lines(400), "\x1b[H\x1b[2J\x1b[3J"),
        ("no link cell erased", lines(255) + &"\r\n".repeat(30) + &link(999) + "\r \r\n", "\x1b[3J"),
        ("underline colors", colors, "\x1b[H\x1b[2J\x1b[3J"),
        ("reset", lines(265), "\x1bc"),
        ("alternate screen", format!("\x1b[?1049h{on_screen}"), "\x1b[?1049l"),
        ("screen only", on_screen.clone(), "\x1b[H\x1b[2J"),
        ("screen from the cursor", on_screen.clone(), "\x1b[H\x1b[J"),
    ] {
        let mut g = Grid::new(80, 24);
        feed_fast(&mut g, "y\r\n".repeat(9000).as_bytes());
        feed(&mut g, &listing);
        feed(&mut g, clear);
        feed(&mut g, &"z\r\n".repeat(60));
        let mut shown = 0;
        for i in 0..200 {
            feed(&mut g, &format!("\x1b]8;;https://new.test/{i}\x1b\\x\x1b]8;;\x1b\\\r\n"));
            shown += usize::from(g.find_hyperlink_at(22, 0, None).is_some_and(|l| l.url == format!("https://new.test/{i}")));
        }
        if shown < 200 {
            dropped.push((name, 200 - shown));
        }
    }
    assert!(dropped.is_empty(), "links dropped of 200: {dropped:?}");
}

/// `CSI 3 J` lets the next link look for free slots again. What that reads is
/// bounded by the lines written since, however often a program does it.
#[test]
fn links_between_scrollback_clears_read_no_more_than_was_written() {
    const ROUNDS: usize = 300;
    const SCREEN: usize = 24 * 80;
    for screen in ["", "\x1b[?1049h"] {
        for clear in ["\x1b[3J", ""] {
            for lines in [0, 1, 200] {
                let mut g = Grid::new(80, 24);
                feed_fast(&mut g, "y\r\n".repeat(5000).as_bytes());
                feed(&mut g, screen);
                // 254 slots stay in use below a region that feeds the
                // scrollback, so every new link has to search for the last one.
                feed(&mut g, "\x1b[1;3r\x1b[10;1H");
                for i in 0..254 {
                    feed(&mut g, &format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\"));
                }
                let region = "\x1b[3;1H".to_string() + &"\n".repeat(lines);
                let mut shown = 0;
                let ((), cost) = crate::test_cost::measure(|| {
                    for i in 0..ROUNDS {
                        feed_fast(&mut g, region.as_bytes());
                        feed(&mut g, &format!("{clear}\x1b[20;1H\x1b]8;;https://n.test/{i}\x1b\\x\x1b]8;;\x1b\\"));
                        shown += usize::from(g.find_hyperlink_at(19, 0, None).is_some_and(|l| l.url == format!("https://n.test/{i}")));
                    }
                });
                // The screen before and after the lines, the alternate screen,
                // what a full scan may read per link and per line, and each
                // line itself with the 21 rows moved for it.
                let bound = ROUNDS * (3 * SCREEN + 4096 + lines * (2 * 80 + 21)) + 5000 * 80;
                let case = format!("{screen:?} {clear:?} {lines} lines");
                assert!(cost <= bound as u64, "{case}: {cost} units, bound {bound}");
                // Without a clear the new link waits for a full scan, as its
                // own old cell stays on screen while the lines go by.
                assert!(clear.is_empty() || shown >= ROUNDS / 2, "{case}: {shown} of {ROUNDS} links shown");
            }
        }
    }
}

#[test]
fn saturated_extras_reclaim_a_slot_once_its_last_cell_is_overwritten() {
    let mut g = Grid::new(80, 24);
    saturate_extras(&mut g);
    feed_dropped_link(&mut g);
    assert_eq!(g.find_hyperlink_at(3, 15, None), None, "no slot was free");

    // Cell (0, 0) held the only reference to the first link.
    feed(&mut g, "\x1b[1;1Hz\x1b[6;1H\x1b]8;;https://e.test/new\x1b\\N\x1b]8;;\x1b\\");
    let link = g.find_hyperlink_at(5, 0, None).expect("freed slot reused");
    assert_eq!(link.url, "https://e.test/new");
    assert_eq!(g.find_hyperlink_at(0, 1, None).map(|l| l.url).as_deref(), Some("https://e.test/2"));
}

#[test]
fn saturated_extras_reclaim_slots_after_a_resize_moves_cells() {
    let mut g = Grid::new(80, 24);
    saturate_extras(&mut g);
    feed_dropped_link(&mut g);

    g.resize(40, 24);
    feed(&mut g, "\x1b[2J\x1b[3J\x1b[H\x1b]8;;https://e.test/new\x1b\\N\x1b]8;;\x1b\\");
    let link = g.find_hyperlink_at(0, 0, None).expect("cleared slots reused");
    assert_eq!(link.url, "https://e.test/new");
}

#[test]
fn saturated_extras_reclaim_slots_whose_cells_left_the_scrollback() {
    let mut g = Grid::new(80, 4);
    saturate_extras(&mut g);
    feed(&mut g, "\x1b[4;1H\r\n\r\n\r\n");
    assert_eq!(g.history, 3, "the first 240 links are in the scrollback");
    feed_dropped_link(&mut g);

    // Clearing the scrollback leaves the cells of links 1..=240 in the ring
    // buffer, outside the live rows; links 241..=255 stay on screen row 0.
    // Rewriting a live link marks the table dirty without freeing anything.
    feed(&mut g, "\x1b[3J\x1b[1;20H\x1b]8;;https://e.test/250\x1b\\k\x1b]8;;\x1b\\");
    feed(&mut g, "\x1b[3;1H\x1b]8;;https://e.test/new\x1b\\N\x1b]8;;\x1b\\");
    let link = g.find_hyperlink_at(2, 0, None).expect("slot of a cleared link reused");
    assert_eq!(link.url, "https://e.test/new");
    assert_eq!(g.find_hyperlink_at(0, 9, None).map(|l| l.url).as_deref(), Some("https://e.test/250"));
}

#[test]
fn kitty_keyboard_stack_per_screen() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "\x1b[?u");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[?0u");
    feed(&mut g, "\x1b[>1u\x1b[>11u");
    assert_eq!(g.kitty_keyboard_flags(), 11);
    feed(&mut g, "\x1b[=4;2u");
    assert_eq!(g.kitty_keyboard_flags(), 15);
    feed(&mut g, "\x1b[=1;3u\x1b[?u");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[?14u");
    feed(&mut g, "\x1b[<u");
    assert_eq!(g.kitty_keyboard_flags(), 1);

    // The alternate screen has its own stack.
    feed(&mut g, "\x1b[?1049h");
    assert_eq!(g.kitty_keyboard_flags(), 0);
    feed(&mut g, "\x1b[>31u");
    assert_eq!(g.kitty_keyboard_flags(), 31);
    feed(&mut g, "\x1b[?1049l");
    assert_eq!(g.kitty_keyboard_flags(), 1);

    // Popping more than was pushed leaves the flags at zero.
    feed(&mut g, "\x1b[<5u");
    assert_eq!(g.kitty_keyboard_flags(), 0);
}

#[test]
fn kitty_stack_is_bounded_and_does_not_restore_the_cursor() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "\x1b[2;3H\x1b[s\x1b[1;1H");
    for i in 1..=12 {
        feed(&mut g, &format!("\x1b[>{i}u"));
    }
    assert_eq!((g.cur.row, g.cur.col), (0, 0), "CSI > u is not DECRC");
    feed(&mut g, "\x1b[<8u");
    assert_eq!(g.kitty_keyboard_flags(), 4);
    feed(&mut g, "\x1b[<u");
    assert_eq!(g.kitty_keyboard_flags(), 0, "oldest entries were dropped");
    feed(&mut g, "\x1b[u");
    assert_eq!((g.cur.row, g.cur.col), (1, 2));
}

#[test]
fn scrollback_limit_is_bytes_per_width() {
    assert_eq!(SCROLLBACK_BYTES_DEFAULT, 10_000_000, "Ghostty's default");
    assert_eq!(lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, 80), 10_416);
    assert_eq!(lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, 200), 4_166);
    assert_eq!(lines_for_bytes(80 * 12 * 100, 80), 100);
    assert_eq!(lines_for_bytes(80 * 12 * 100, 160), 50);
    assert_eq!(lines_for_bytes(0, 80), 0);
    assert_eq!(lines_for_bytes(usize::MAX, 1), MAX_SCROLLBACK);
}

#[test]
fn a_new_grid_uses_the_default_byte_limit() {
    assert_eq!(Grid::new(80, 24).scrollback, 10_416);
    assert_eq!(Grid::new(200, 50).scrollback, 4_166);
}

#[test]
fn select_all_spans_scrollback_and_skips_blank_edges() {
    let mut g = Grid::new(6, 3);
    feed(&mut g, "\r\none\r\ntwo\r\nthree\r\nfour");
    g.select_all();
    assert_eq!(g.selected_text().as_deref(), Some("one\ntwo\nthree\nfour"));
    g.clear_history();
    feed(&mut g, "\x1b[2J\x1b[H");
    g.select_all();
    assert_eq!(g.selected_text(), None, "nothing to select on an empty screen");
}

#[test]
fn shift_click_extends_from_the_far_end() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "abcdefghij\r\nklmnopqrst\r\nuvwxyz");
    assert!(!g.extend_selection(0, 0), "no selection to extend");
    g.set_selection(Some(Selection { start: (1, 2), end: (1, 4) }));
    // After the selection: the start stays.
    assert!(g.extend_selection(2, 1));
    assert_eq!(g.selected_text().as_deref(), Some("mnopqrst\nuv"));
    // Before it: the far end (now 2,1) stays the anchor.
    assert!(g.extend_selection(0, 8));
    assert_eq!(g.selected_text().as_deref(), Some("ij\nklmnopqrst\nuv"));
    // Dragging on keeps that anchor.
    g.set_selection_end(1, 0);
    assert_eq!(g.selected_text().as_deref(), Some("klmnopqrst\nuv"));
}

#[test]
fn parses_x11_color_specs() {
    assert_eq!(parse_x11_color(b"rgb:ff/80/00"), Some(0xFF80_0000));
    assert_eq!(parse_x11_color(b"rgb:ffff/8080/0000"), Some(0xFF80_0000));
    assert_eq!(parse_x11_color(b"rgb:f/8/0"), Some(0xFF88_0000));
    assert_eq!(parse_x11_color(b"#1e1e2e"), Some(0x1E1E_2E00));
    assert_eq!(parse_x11_color(b"#f80"), Some(0xF080_0000), "XParseColor: most significant bits");
    assert_eq!(parse_x11_color(b"#ffff80800000"), Some(0xFF80_0000));
    assert_eq!(parse_x11_color(b"red"), Some(0xFF00_0000));
    assert_eq!(parse_x11_color(b"Slate Blue"), Some(0x6A5A_CD00));
    assert_eq!(parse_x11_color(b"nope"), None);
    assert_eq!(parse_x11_color(b"rgb:ff/80"), None);
    assert_eq!(parse_x11_color(b"#12345"), None);
}

#[test]
fn x11_color_rejects_malformed_channels_without_panicking() {
    // 8+ hex digits used to shift `1u32` by >= 32 bits (overflow panic in debug builds).
    for spec in [&b"rgb:00000000/0/0"[..], b"rgb:0/00000000/0", b"rgb:0/0/00000", b"rgb:/0/0", b"rgb:0/0/", b"rgb://"] {
        assert_eq!(parse_x11_color(spec), None, "{}", String::from_utf8_lossy(spec));
    }
    let mut g = Grid::new(20, 5);
    let (fg, bg) = (g.fg_color(), g.bg_color());
    let pal = palette_with(&g.palette_override, 1);
    feed(&mut g, "\x1b]10;rgb:00000000/0/0\x07\x1b]11;rgb:/0/0\x07\x1b]4;1;rgb:00000000/0/0\x07");
    assert_eq!((g.fg_color(), g.bg_color()), (fg, bg), "OSC 10/11 ignore a malformed spec");
    assert_eq!(palette_with(&g.palette_override, 1), pal, "OSC 4 ignores a malformed spec");
}

#[test]
fn x11_color_rejects_non_ascii_hex_digits_without_panicking() {
    // `#` specs are cut into channels by byte offset, which used to split a character.
    for spec in ["#a\u{e9}", "#ab\u{301}cde", "#\u{65e5}"] {
        assert_eq!(parse_x11_color(spec.as_bytes()), None, "{spec:?}");
    }
    let mut g = Grid::new(20, 5);
    let fg = g.fg_color();
    feed(&mut g, "\x1b]10;#a\u{e9}\x07\x1b]4;1;#a\u{e9}\x07ok");
    assert_eq!(g.fg_color(), fg, "OSC 10 ignores a malformed spec");
}

#[test]
fn kitty_and_sixel_images_are_placed_at_the_cursor() {
    let mut g = Grid::new(20, 5);
    g.cell_px = (10, 20);
    // 30x40 px RGBA (all zero) = 3x2 cells; base64 of 4800 zero bytes.
    let payload = "A".repeat(6400);
    feed(&mut g, &format!("ab\x1b_Ga=T,f=32,s=30,v=40,i=1;{payload}\x1b\\"));
    assert_eq!(String::from_utf8(std::mem::take(&mut g.response)).unwrap(), "\x1b_Gi=1;OK\x1b\\");
    let p = &g.graphics.placements[0];
    assert_eq!((p.line, p.col, p.cols, p.rows), (0, 2, 3, 2));
    assert_eq!((g.cur.row, g.cur.col), (1, 5), "cursor after the image's last column, on its last row");
    assert_eq!(line(&g, 0), "ab", "the APC string is not printed");

    let mut drawn = Vec::new();
    g.visible_images(&mut drawn);
    assert_eq!((drawn.len(), drawn[0].row, drawn[0].col), (1, 0, 2));

    // Scrolling moves it up with the text, then out of view.
    feed(&mut g, "\r\n\n\n\n");
    drawn.clear();
    g.visible_images(&mut drawn);
    assert_eq!(drawn[0].row, -1);

    // Sixel: 6 px tall = 1 row at 20 px cells; cursor goes below it.
    feed(&mut g, "\x1b[H\x1bPq#0;2;100;0;0#0~~~\x1b\\");
    assert_eq!(g.graphics.placements.len(), 2);
    assert_eq!((g.cur.row, g.cur.col), (1, 0));

    // A full reset forgets everything; DA1 advertises Sixel.
    feed(&mut g, "\x1bc\x1b[c");
    assert!(g.graphics.placements.is_empty());
    assert_eq!(g.response, b"\x1b[?62;4;22c");
}

/// Visible text of row `r` with clusters spelled out and wide halves skipped.
fn cluster_line(g: &Grid, r: usize) -> String {
    let mut out = String::new();
    for c in g.display_row(r).iter().filter(|c| c.codepoint != 0) {
        g.push_cell_text(c, &mut out);
    }
    out
}

#[test]
fn clear_screen_and_history_on_alt_keeps_main_clusters() {
    let mut g = Grid::new(20, 3);
    g.modes.grapheme_mode = true;
    let family = "👨\u{200D}👩\u{200D}👧";
    feed(&mut g, &format!("{family}|"));
    assert_eq!(cluster_line(&g, 0), format!("{family}|"));
    feed(&mut g, "\x1b[?1049h");
    g.clear_screen_and_history();
    feed(&mut g, "🇻🇳🇺🇸");
    feed(&mut g, "\x1b[?1049l");
    assert_eq!(cluster_line(&g, 0), format!("{family}|"));
}

#[test]
fn grapheme_clusters_in_mode_2027() {
    let mut g = Grid::new(20, 3);
    g.modes.grapheme_mode = true;
    // ZWJ family, flags (two indicators each), skin tone: two cells apiece.
    feed(&mut g, "👨\u{200D}👩\u{200D}👧|🇻🇳🇺🇸|👍🏽|");
    assert_eq!(cluster_line(&g, 0), "👨\u{200D}👩\u{200D}👧|🇻🇳🇺🇸|👍🏽|");
    let row = g.display_row(0);
    assert!(row[0].codepoint & CLUSTER_FLAG != 0 && is_wide_cp(row[0].codepoint));
    assert_eq!((row[2].codepoint, g.cluster(row[3].codepoint)), ('|' as u32, Some("🇻🇳")));
    assert!(is_wide_cp(row[3].codepoint));
    assert_eq!(g.cluster(row[5].codepoint), Some("🇺🇸"));
    assert_eq!(g.cur.col, 11);

    // VS16 widens a text-default symbol; the cursor moves past both halves.
    feed(&mut g, "\r\n❤\u{FE0F}x#\u{FE0F}\u{20E3}y");
    let row = g.display_row(1);
    assert_eq!((g.cluster(row[0].codepoint), row[2].codepoint), (Some("❤\u{FE0F}"), 'x' as u32));
    assert_eq!((g.cluster(row[3].codepoint), row[5].codepoint), (Some("#\u{FE0F}\u{20E3}"), 'y' as u32));

    // Copy keeps the whole sequence; search sees one char per cell.
    g.select_all();
    assert_eq!(g.selected_text().unwrap(), "👨\u{200D}👩\u{200D}👧|🇻🇳🇺🇸|👍🏽|\n❤\u{FE0F}x#\u{FE0F}\u{20E3}y");
    assert_eq!(g.cell_char(&g.display_row(0)[0]), '👨');

    // Mode 2027 off: every emoji keeps its own cells (ZWJ folds into the one before).
    feed(&mut g, "\x1b[?2027l\x1b[?2027$p\r\n👨\u{200D}👩|");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[?2027;2$y");
    assert_eq!(g.cluster(g.display_row(2)[0].codepoint), Some("👨\u{200D}"));
    assert_eq!(g.display_row(2)[4].codepoint, '|' as u32);
}

#[test]
fn rtl_rows_map_between_visual_and_logical_columns() {
    let mut g = Grid::new(6, 1);
    feed(&mut g, "a אבג");
    // Drawn as "a גבא": visual column 2 shows logical column 4 (ג).
    assert_eq!((g.logical_col(0, 2), g.cursor_visual_col(0, 4)), (4, 2));
    assert_eq!(g.logical_col(0, 0), 0);
    // A cursor right after left-to-right text stays next to it, not at
    // the right end of the run its cell starts.
    assert_eq!(g.cursor_visual_col(0, 2), 2);
    // After a right-to-left letter it follows its own cell.
    assert_eq!(g.cursor_visual_col(0, 3), 3);
    // Typing `echo '` before a right-to-left autosuggestion.
    let mut g = Grid::new(14, 1);
    feed(&mut g, "echo 'سلام'\x1b[7G");
    assert_eq!(g.cursor_pos().map(|(x, _)| g.cursor_visual_col(0, x)), Some(6));
    // Full-screen applications get the cells as they are.
    feed(&mut g, "\x1b[?1049h\x1b[Hאב");
    assert_eq!(g.logical_col(0, 0), 0);
}

#[test]
fn the_input_position_is_where_right_to_left_text_is_drawn() {
    let mut g = Grid::new(8, 1);
    // Drawn as "a גבא": inside the run, then at its end.
    feed(&mut g, "a אבג\x1b[5G");
    assert_eq!((g.input_pos(), g.drawn_input_pos()), ((4, 0), (2, 0)));
    feed(&mut g, "\x1b[6G");
    assert_eq!(g.drawn_input_pos(), (5, 0));
    // Where the run starts it stays after the left-to-right text, as drawn.
    feed(&mut g, "\x1b[3G");
    assert_eq!(g.drawn_input_pos(), (2, 0));
    // A program that hid the cursor still takes text there.
    feed(&mut g, "\x1b[?25l\x1b[5G");
    assert_eq!(g.drawn_input_pos(), (2, 0));
    // A wide character in a run, drawn as "ב😀א", on its first cell.
    let mut g = Grid::new(8, 1);
    feed(&mut g, "א😀ב\x1b[2G");
    assert_eq!((g.input_pos(), g.drawn_input_pos()), ((1, 0), (1, 0)));
    feed(&mut g, "\x1b[1G");
    assert_eq!(g.drawn_input_pos(), (3, 0));
    // Scrolled out of view, the position is clamped to the last row, whose
    // text does not move it.
    let mut g = Grid::new(8, 2);
    feed(&mut g, "אבג\r\n\r\n\r\nabc\x1b[1;2H");
    g.display_offset = g.rows;
    assert_eq!(g.drawn_input_pos(), g.input_pos());
}

#[test]
fn marks_without_a_precomposed_form_become_clusters() {
    let mut g = Grid::new(10, 1);
    g.modes.grapheme_mode = false;
    feed(&mut g, "q\u{0303}e\u{0301}z");
    let row = g.display_row(0);
    assert_eq!(g.cluster(row[0].codepoint), Some("q\u{0303}"));
    assert_eq!(row[1].codepoint, 'é' as u32, "precomposed when possible");
    assert_eq!((row[2].codepoint, g.cur.col), ('z' as u32, 3));
    assert_eq!(cluster_line(&g, 0), "q\u{0303}éz");
}

#[test]
fn command_line_input_keeps_per_codepoint_widths() {
    // At the prompt (OSC 133 B..C) zsh counts 👍🏽 as 4 columns and ❤️ as 1.
    let mut g = Grid::new(20, 2);
    g.modes.grapheme_mode = true;
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07👍🏽❤\u{FE0F}x");
    assert_eq!(g.cur.col, 2 + 4 + 1 + 1);
    assert_eq!(g.cluster(g.display_row(0)[6].codepoint), Some("❤\u{FE0F}"));
    // Command output clusters as usual.
    feed(&mut g, "\r\n\x1b]133;C\x07👍🏽❤\u{FE0F}x");
    assert_eq!(g.cur.col, 2 + 2 + 1);
    // Narrow-by-default pictographs are two columns there too (zsh's table).
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07🏳\u{FE0F}x");
    assert_eq!(g.cur.col, 2 + 2 + 1);
    assert_eq!(g.cluster(g.display_row(0)[2].codepoint), Some("🏳\u{FE0F}"));
    // A flag: two regional indicators of two columns each at the prompt,
    // one two-column cluster in the output.
    let mut g = Grid::new(20, 2);
    g.modes.grapheme_mode = true;
    feed(&mut g, "\x1b]133;A\x07$ \x1b]133;B\x07🇻🇳");
    assert_eq!(g.cur.col, 2 + 4);
    feed(&mut g, "\r\n\x1b]133;C\x07🇻🇳");
    assert_eq!(g.cur.col, 2);
}

#[cfg(target_os = "macos")]
#[test]
fn spacing_marks_follow_the_system_wcwidth() {
    // zsh on macOS counts "कि नमस्ते" as 6 columns (U+093F is zero-width
    // there); any other count desyncs the line editor's cursor.
    let mut g = Grid::new(20, 1);
    feed(&mut g, "कि नमस्ते");
    assert_eq!(g.cur.col, 6);
    assert_eq!(g.cluster(g.display_row(0)[0].codepoint), Some("कि"));
}

#[test]
fn kitty_unicode_placeholders_show_virtual_placements() {
    let mut g = Grid::new(10, 3);
    g.cell_px = (10, 20);
    // 20x40 px image, virtual placement in a 2x2 cell box (20x40 px): each
    // cell row shows half of it.
    let payload = "A".repeat(4267);
    feed(&mut g, &format!("\x1b_Ga=t,f=32,s=20,v=40,i=7,q=2;{payload}\x1b\\\x1b_Ga=p,U=1,i=7,c=2,r=2,q=2\x1b\\"));
    assert!(g.graphics.placements.is_empty(), "nothing placed at the cursor");
    assert_eq!((g.cur.row, g.cur.col), (0, 0), "a virtual placement does not move the cursor");
    let d = |i: usize| char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[i]).unwrap();
    // Row 0 with explicit row + column, the next cell inherits; row 1 by
    // 256-color index 7 with only a row diacritic.
    feed(&mut g, &format!("\x1b[38;2;0;0;7m\u{10EEEE}{}{}\u{10EEEE}\r\n", d(0), d(0)));
    feed(&mut g, &format!("\x1b[38;5;7mx\u{10EEEE}{}\u{10EEEE}\x1b[0m", d(1)));
    assert_eq!(line(&g, 0), "", "placeholders have no text");
    let mut drawn = Vec::new();
    g.visible_images(&mut drawn);
    assert_eq!(drawn.len(), 2);
    assert_eq!((drawn[0].row, drawn[0].col, drawn[0].cols), (0, 0, 2));
    assert_eq!(drawn[0].src, [0.0, 0.0, 20.0, 20.0]);
    assert_eq!(drawn[0].px, Some([0.0, 0.0, 20.0, 20.0]));
    assert_eq!((drawn[1].row, drawn[1].col), (1, 1));
    assert_eq!(drawn[1].src, [0.0, 20.0, 20.0, 20.0], "second image row");

    // A wider box keeps the aspect ratio: the image is centered horizontally.
    feed(&mut g, "\x1b_Ga=p,U=1,i=7,c=4,r=2,q=2\x1b\\");
    drawn.clear();
    g.visible_images(&mut drawn);
    assert_eq!(drawn[0].px, Some([10.0, 0.0, 10.0, 20.0]), "starts half a cell into the box");

    // Deleting the image removes the virtual placement.
    feed(&mut g, "\x1b_Ga=d,d=I,i=7\x1b\\");
    drawn.clear();
    g.visible_images(&mut drawn);
    assert!(drawn.is_empty());
}

#[test]
fn osc4_recolors_text_already_on_screen() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b[31mr\x1b[42mg\x1b[0mn");
    feed(&mut g, "\x1b]4;1;#00ff00\x07");
    let row = g.display_row(0);
    assert_eq!(row[0].fg, 0x00FF_0000 | FG_SET, "red text is now green");
    assert_eq!(row[1].bg & !0xFF, palette(2), "other colors untouched");
    assert_eq!(row[2].fg, 0, "default color untouched");
    feed(&mut g, "\x1b]104;1\x07");
    assert_eq!(g.display_row(0)[0].fg, palette(1) | FG_SET, "reset brings it back");
}

#[test]
fn osc4_sets_queries_and_resets_the_palette() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b]4;1;rgb:12/34/56;200;#abcdef\x07\x1b[31mx\x1b[38;5;200my");
    let row = g.display_row(0);
    assert_eq!(row[0].fg, 0x1234_5600 | FG_SET);
    assert_eq!(row[1].fg, 0xABCD_EF00 | FG_SET);
    feed(&mut g, "\x1b]4;1;?;2;?\x1b\\");
    let reply = format!(
        "\x1b]4;1;rgb:1212/3434/5656\x1b\\\x1b]4;2;rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x1b\\",
        palette(2) >> 24,
        (palette(2) >> 16) & 0xFF,
        (palette(2) >> 8) & 0xFF
    );
    assert_eq!(String::from_utf8(std::mem::take(&mut g.response)).unwrap(), reply);
    feed(&mut g, "\x1b]104;1\x07\x1b[31mz");
    assert_eq!(g.display_row(0)[2].fg, palette(1) | FG_SET);
    assert_eq!(palette_with(&g.palette_override, 200), 0xABCD_EF00, "only index 1 was reset");
    feed(&mut g, "\x1b]104\x07");
    assert!(g.palette_override.is_empty());
}

#[test]
fn a_cursor_color_query_reports_the_configured_color() {
    let query = |g: &mut Grid| {
        feed(g, "\x1b]12;?\x07");
        String::from_utf8(std::mem::take(&mut g.response)).unwrap()
    };
    let mut g = Grid::new(10, 2);
    // Only this test reads the cursor color; fg and bg stay as they are.
    set_default_colors(default_fg(), default_bg(), Some(0x1122_3300));
    assert_eq!(query(&mut g), "\x1b]12;rgb:1111/2222/3333\x07");
    feed(&mut g, "\x1b]12;#445566\x07");
    assert_eq!(query(&mut g), "\x1b]12;rgb:4444/5555/6666\x07");
    feed(&mut g, "\x1b]112\x07");
    assert_eq!(query(&mut g), "\x1b]12;rgb:1111/2222/3333\x07");
    set_default_colors(default_fg(), default_bg(), None);
    assert!(query(&mut g).starts_with("\x1b]12;rgb:"));
}

#[test]
fn osc_10_11_12_set_query_and_reset_dynamic_colors() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b]10;?\x07");
    let fg = default_fg();
    let expected = format!(
        "\x1b]10;rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x07",
        fg >> 24,
        (fg >> 16) & 0xFF,
        (fg >> 8) & 0xFF
    );
    assert_eq!(String::from_utf8(std::mem::take(&mut g.response)).unwrap(), expected);

    // `10;fg;bg` sets fg and then bg; `11;?;?` queries bg and cursor.
    feed(&mut g, "\x1b]10;#102030;#405060\x07\x1b]12;rgb:ff/00/00\x07");
    assert_eq!((g.fg_color(), g.bg_color(), g.cursor_color()), (0x1020_3000, 0x4050_6000, Some(0xFF00_0000)));
    feed(&mut g, "\x1b]11;?;?\x07");
    assert_eq!(
        std::mem::take(&mut g.response),
        b"\x1b]11;rgb:4040/5050/6060\x07\x1b]12;rgb:ffff/0000/0000\x07"
    );

    // Inverse video resolves the overridden defaults.
    feed(&mut g, "\x1b[7mx");
    assert_eq!(g.display_row(0)[0].fg & !0xFF, 0x4050_6000);

    feed(&mut g, "\x1b]110\x07\x1b]111\x07\x1b]112\x07");
    assert_eq!((g.fg_color(), g.bg_color(), g.cursor_color()), (default_fg(), default_bg(), None));

    feed(&mut g, "\x1b]11;#000000\x07\x1bc");
    assert_eq!(g.bg_color(), default_bg(), "RIS drops OSC color overrides");
}

#[test]
fn modify_other_keys_set_query_and_reset() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b[>4;2m");
    assert_eq!(g.modes.modify_other_keys, 2);
    feed(&mut g, "\x1b[?4m");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[>4;2m");
    feed(&mut g, "\x1b[>4m");
    assert_eq!(g.modes.modify_other_keys, 0);
    feed(&mut g, "\x1b[>4;1m\x1b[>4n");
    assert_eq!(g.modes.modify_other_keys, 0);
    feed(&mut g, "\x1b[>4;9m");
    assert_eq!(g.modes.modify_other_keys, 2, "clamped");
    assert_eq!(g.display_row(0)[0], Cell::default(), "not mistaken for SGR");
}

#[test]
fn notifications_progress_pointer_and_bell() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b]9;build done; 3 warnings\x07");
    assert_eq!(g.notification.take(), Some((String::new(), "build done; 3 warnings".into())));
    feed(&mut g, "\x1b]777;notify;Tests;all \x1b[31mpassed\x1b\\");
    assert_eq!(g.notification.take(), Some(("Tests".into(), "all ".into())));

    feed(&mut g, "\x1b]9;4;1;45\x07");
    assert_eq!(g.progress, Some((1, 45)));
    assert!(std::mem::take(&mut g.title_changed));
    feed(&mut g, "\x1b]9;4;3\x07");
    assert_eq!(g.progress, Some((3, 0)));
    feed(&mut g, "\x1b]9;4;2;250\x07");
    assert_eq!(g.progress, Some((2, 100)));
    feed(&mut g, "\x1b]9;4;0\x07");
    assert_eq!(g.progress, None);

    feed(&mut g, "\x1b]22;pointer\x07");
    assert_eq!(g.pointer_shape, "pointer");
    // The ESC inside the OSC 777 body above ended it; the rest printed as text.
    assert_eq!(line(&g, 0), "passed");
    feed(&mut g, "a\x07b");
    assert!(g.bell);
    assert_eq!(line(&g, 0), "passedab");
}

#[test]
fn xtgettcap_and_decrqss() {
    let mut g = Grid::new(8, 4);
    // "TN" and "Co" known, "zz" unknown, "Tc" boolean.
    feed(&mut g, "\x1bP+q544E;436F;7A7A;5463\x1b\\");
    let reply = String::from_utf8(std::mem::take(&mut g.response)).unwrap();
    assert_eq!(
        reply,
        "\x1bP1+r544E=787465726D2D323536636F6C6F72\x1b\\\x1bP1+r436F=323536\x1b\\\x1bP0+r7A7A\x1b\\\x1bP1+r5463\x1b\\"
    );

    feed(&mut g, "\x1b[1;3;4:3;38;2;1;2;3m\x1bP$qm\x1b\\");
    assert_eq!(String::from_utf8(std::mem::take(&mut g.response)).unwrap(), "\x1bP1$r0;1;3;4:3;38;2;1;2;3m\x1b\\");
    feed(&mut g, "\x1b[2;3r\x1bP$qr\x1b\\\x1b[5 q\x1bP$q q\x1b\\\x1bP$qx\x1b\\");
    assert_eq!(
        String::from_utf8(std::mem::take(&mut g.response)).unwrap(),
        "\x1bP1$r2;3r\x1b\\\x1bP1$r5 q\x1b\\\x1bP0$r\x1b\\"
    );
    assert_eq!(line(&g, 0), "", "DCS payloads are not printed");

    // Non-hex bytes or invalid length queries must be ignored and never echoed
    feed(&mut g, "\x1bP+qevil;\rwhoami\r;544;invalid_hex\x1b\\");
    assert!(g.response.is_empty(), "non-hex and invalid length queries must not be echoed back");
}

#[test]
fn pixel_mouse_color_scheme_and_window_size_reports() {
    let mut g = Grid::new(80, 24);
    g.cell_px = (9, 18);
    feed(&mut g, "\x1b[?1016h\x1b[?2031h\x1b[?1016$p\x1b[?2027$p");
    assert!(g.modes.mouse_sgr_pixels && g.modes.color_scheme_reports);
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[?1016;1$y\x1b[?2027;1$y");
    set_color_scheme_dark(false);
    feed(&mut g, "\x1b[?996n");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[?997;2n");
    set_color_scheme_dark(true);
    feed(&mut g, "\x1b[14t\x1b[16t\x1b[18t");
    assert_eq!(std::mem::take(&mut g.response), b"\x1b[4;432;720t\x1b[6;18;9t\x1b[8;24;80t");
}

#[test]
fn prompt_marks_jump_and_select_output() {
    let mut g = Grid::new(20, 3);
    let cmd = |g: &mut Grid, name: &str, out: &str| {
        feed(g, &format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{out}\x1b]133;D;0\x07"));
    };
    cmd(&mut g, "one", "1a\r\n1b\r\n");
    cmd(&mut g, "two", "2a\r\n2b\r\n2c\r\n");
    feed(&mut g, "\x1b]133;A\x07$ ");
    assert_eq!(g.prompts.len(), 3);

    assert_eq!(g.select_last_output().as_deref(), Some("2a\n2b\n2c"));
    assert!(g.display_offset > 0, "scrolled up to show the output start");

    g.display_offset = 0;
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ two");
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ one");
    assert!(!g.jump_to_prompt(-1), "no older prompt");
    assert!(g.jump_to_prompt(1));
    assert_eq!(line(&g, 0), "$ two");
    assert!(g.jump_to_prompt(1));
    assert!(g.jump_to_prompt(1), "past the last prompt goes live");
    assert_eq!(g.display_offset, 0);
}

#[test]
fn prompt_rows_above_cursor_counts_the_current_multiline_prompt() {
    let mut g = Grid::new(30, 6);
    feed(&mut g, "\x1b]133;A\x07~\r\n$ \x1b]133;B\x07");
    assert_eq!(g.prompt_rows_above_cursor(), 1);

    let mut single = Grid::new(30, 6);
    feed(&mut single, "\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(single.prompt_rows_above_cursor(), 0);

    // A prompt that already produced output is not the current one.
    let mut done = Grid::new(30, 6);
    feed(&mut done, "\x1b]133;A\x07~\r\n$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07out\r\n");
    assert_eq!(done.prompt_rows_above_cursor(), 0);
}

#[test]
fn prompt_marks_survive_reflow() {
    let mut g = Grid::new(20, 3);
    let cmd = |g: &mut Grid, name: &str, out: &str| {
        feed(g, &format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{out}\x1b]133;D;0\x07"));
    };
    cmd(&mut g, "one", "a long output line!!\r\n");
    cmd(&mut g, "two", "2a\r\n2b\r\n");
    feed(&mut g, "\x1b]133;A\x07$ ");

    // Narrower: the long line wraps, so every later line moves down.
    g.resize(10, 3);
    assert_eq!(g.prompts.len(), 3);
    assert_eq!(g.select_last_output().as_deref(), Some("2a\n2b"));
    g.display_offset = 0;
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ two");
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ one");

    // Wider again: back to one row per line.
    g.resize(30, 3);
    assert_eq!(g.select_last_output().as_deref(), Some("2a\n2b"));
    g.display_offset = 0;
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ two");
    assert!(g.jump_to_prompt(-1));
    assert_eq!(line(&g, 0), "$ one");
}

#[test]
fn mouse_and_focus_modes() {
    let mut g = Grid::new(8, 2);
    assert_eq!(g.modes.mouse_tracking, MouseTracking::Off);
    feed(&mut g, "\x1b[?1002h\x1b[?1006h\x1b[?1004h");
    assert_eq!(g.modes.mouse_tracking, MouseTracking::Drag);
    assert!(g.modes.mouse_sgr && g.modes.focus_events);
    feed(&mut g, "\x1b[?1002$p");
    assert_eq!(g.response, b"\x1b[?1002;1$y");
    feed(&mut g, "\x1b[?1002l\x1bc");
    assert_eq!(g.modes.mouse_tracking, MouseTracking::Off);
    assert!(!g.modes.mouse_sgr && !g.modes.focus_events);
}

#[test]
fn tab_stops_set_clear_and_move() {
    let mut g = Grid::new(30, 1);
    feed(&mut g, "\tA");
    assert_eq!(g.display_row(0)[8].codepoint, 'A' as u32);
    feed(&mut g, "\r\x1b[3g\x1b[5G\x1bH\r\tB");
    assert_eq!(g.display_row(0)[4].codepoint, 'B' as u32);
    feed(&mut g, "\x1b[Z");
    assert_eq!(g.cur.col, 4);
    feed(&mut g, "\x1b[3g\r\x1b[2I");
    assert_eq!(g.cur.col, 29);
}

#[test]
fn tab_stops_work_beyond_512_columns() {
    let mut g = Grid::new(600, 1);
    feed(&mut g, "\x1b[516G"); // column 515 (0-based)
    feed(&mut g, "\t");
    assert_eq!(g.cur.col, 520, "default stop past column 511");
    // Custom stop via HTS, then TBC 0 clears it again.
    feed(&mut g, "\x1b[3g\x1b[551G\x1bH\r\t");
    assert_eq!(g.cur.col, 550, "HTS past column 511");
    feed(&mut g, "\x1b[Z");
    assert_eq!(g.cur.col, 0);
    feed(&mut g, "\x1b[551G\x1b[0g\r\t");
    assert_eq!(g.cur.col, 599, "TBC 0 past column 511");
    // Resize and RIS restore default stops across the full width.
    g.resize(700, 1);
    feed(&mut g, "\x1b[650G\t");
    assert_eq!(g.cur.col, 656);
    feed(&mut g, "\x1b[3g\x1bc\x1b[650G\t");
    assert_eq!(g.cur.col, 656);
}

#[test]
fn bitset_scans_across_word_edges_and_refills_cleanly() {
    let mut s = BitSet::default_tabs(130);
    assert_eq!(s.next_set(0, 130), Some(8));
    assert_eq!(s.next_set(120, 130), Some(128));
    assert_eq!(s.next_set(128, 130), None);
    assert_eq!(s.prev_set(128, 1), Some(120));
    s.set(63, true);
    s.set(64, true);
    assert_eq!(s.next_set(56, 130), Some(63));
    assert_eq!(s.prev_set(72, 1), Some(64));
    s.set(130, true);
    assert!(!s.get(130), "index past len is ignored");
    s.fill_ones(70);
    assert!(s.get(69) && !s.get(70));
    s.clear();
    assert!(!s.any());
    s.fill_default_tabs(9);
    assert_eq!(s.next_set(0, 100), Some(8));
    assert!(!s.get(0) && !s.get(16));
}

/// Output while the user is scrolled back marks the rows where it is seen.
#[test]
fn a_live_row_is_dirty_where_the_scrolled_view_shows_it() {
    let dirty_rows = |g: &Grid| (0..=g.rows).filter(|&r| g.display_row_dirty(r)).collect::<Vec<_>>();
    let written = |back: isize, pixels: f64, output: &str| {
        let mut g = Grid::new(8, 4);
        feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh");
        g.scroll_display(back);
        g.scroll_pixels(pixels, 24.0);
        g.all_dirty = false;
        g.dirty.clear();
        feed(&mut g, output);
        g
    };
    for (back, pixels, live, seen) in [
        (0, 0.0, 1, vec![1]),
        (2, 0.0, 0, vec![2]),
        (2, 0.0, 1, vec![3]),
        // Below the view, but in the row a partial scroll brings in.
        (2, 0.0, 2, vec![4]),
        (2, -12.0, 2, vec![4]),
        (2, 0.0, 3, vec![]),
        (4, 0.0, 0, vec![4]),
    ] {
        let g = written(back, pixels, &format!("\x1b[{};1HX", live + 1));
        let case = format!("live row {live}, {back} rows back, {pixels} px");
        assert!(!g.all_dirty, "{case}: everything rebuilt");
        assert_eq!(dirty_rows(&g), seen, "{case}");
        for r in seen {
            assert_eq!(g.display_row(r)[0].codepoint, u32::from(b'X'), "{case}: shown on row {r}");
        }
    }
    // The alternate screen has no scrollback in view.
    let mut g = written(2, 0.0, "\x1b[?1049h");
    g.dirty.clear();
    feed(&mut g, "\x1b[2;1HX");
    assert_eq!(dirty_rows(&g), [1]);
}

#[test]
fn dirty_rows_are_tracked_beyond_512_rows() {
    let mut g = Grid::new(10, 600);
    g.all_dirty = false;
    g.dirty.clear();
    assert!(!g.dirty.any());
    g.cur.row = 550;
    feed(&mut g, "x");
    assert!(g.dirty.get(550), "row 550 was written but is not marked dirty");
    assert!(g.dirty.any());
    g.resize(10, 700);
    assert!(g.dirty.get(699), "resize must mark every row dirty");
}

#[test]
fn insert_mode_shifts_text_right() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "abc\r\x1b[4hX\x1b[4lY");
    assert_eq!(line(&g, 0), "XYbc");
    let mut g = Grid::new(8, 1);
    feed(&mut g, "abc\r\x1b[4hXY");
    assert_eq!(line(&g, 0), "XYabc");
}

#[test]
fn origin_mode_positions_relative_to_scroll_region() {
    let mut g = Grid::new(10, 10);
    feed(&mut g, "\x1b[3;6r\x1b[?6h");
    assert_eq!(g.cur.row, 2);
    feed(&mut g, "\x1b[2;1H");
    assert_eq!(g.cur.row, 3);
    feed(&mut g, "\x1b[99;1H");
    assert_eq!(g.cur.row, 5);
    feed(&mut g, "\x1b[6n");
    assert_eq!(g.response, b"\x1b[4;1R");
    feed(&mut g, "\x1b[?6l");
    assert_eq!(g.cur.row, 0);
}

/// `gethostname` of the machine running the tests.
fn this_host() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for `buf.len()` bytes.
    assert_eq!(unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) }, 0);
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..len].to_vec()).expect("an ASCII hostname")
}

/// RV-29: over SSH the remote shell's `/etc` must not become the directory a
/// new tab opens in.
#[test]
fn osc_7_from_a_remote_host_is_not_a_local_directory() {
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]7;file://build-server.invalid/etc\x07");
    assert_eq!(g.reported_cwd, None);

    // The last local report goes too: the OS then answers with the directory of
    // the program in the foreground (ssh), which is where the local shell is.
    feed(&mut g, "\x1b]7;file:///Users/me\x07");
    assert_eq!(g.reported_cwd.as_deref(), Some("/Users/me"));
    g.title_changed = false;
    feed(&mut g, "\x1b]7;file://build-server.invalid/etc\x07");
    assert_eq!(g.reported_cwd, None);
    assert!(g.title_changed);

    // Back in the local shell.
    feed(&mut g, "\x1b]7;file://localhost/tmp\x07");
    assert_eq!(g.reported_cwd.as_deref(), Some("/tmp"));
}

#[test]
fn osc_7_accepts_every_form_of_the_local_host() {
    let host = this_host();
    let short = host.split('.').next().expect("a first label");
    let forms = [
        String::new(),
        "localhost".to_string(),
        "LocalHost".to_string(),
        host.clone(),
        host.to_uppercase(),
        // fish's `prompt_hostname`, and a macOS name that changed with the network.
        short.to_string(),
        format!("{short}.lan"),
        format!("{short}.local"),
    ];
    for form in &forms {
        let mut g = Grid::new(20, 2);
        feed(&mut g, &format!("\x1b]7;file://{form}/tmp/a%20b\x07"));
        assert_eq!(g.reported_cwd.as_deref(), Some("/tmp/a b"), "host {form:?}");
    }
}

#[test]
fn file_hosts_match_across_the_forms_of_one_name() {
    use super::control::host_matches;
    let accepted = [
        ("", "mac.local"),
        ("", ""),
        ("localhost", ""),
        ("LOCALHOST", "mac.local"),
        ("Mac.Local", "mac.local"),
        ("mac", "Mac.local"),
        ("Mac.local", "mac"),
        ("mac.lan", "Mac.local"),
        ("mac", "mac.corp.example.com"),
        ("mac.corp.example.com", "mac"),
        ("mac.corp.example.com", "MAC.corp.example.com"),
    ];
    for (host, local) in accepted {
        assert!(host_matches(host, local), "{host:?} on {local:?}");
    }
    let refused = [
        ("build-server", "mac.local"),
        ("macbook.local", "mac.local"),
        ("mac.local.evil", "mac.local"),
        ("mac.a.example", "mac.b.example"),
        ("mac.local", ""),
        ("localhost.evil", "mac"),
    ];
    for (host, local) in refused {
        assert!(!host_matches(host, local), "{host:?} on {local:?}");
    }
}

/// vte splits an OSC on ';', and other programs do not encode it in their
/// reports, so the path must be put back together.
#[test]
fn osc_7_keeps_a_semicolon_in_the_directory() {
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]7;file:///tmp/b;c;;d%20e;\x07");
    assert_eq!(g.reported_cwd.as_deref(), Some("/tmp/b;c;;d e;"));
}

/// More `;` than vte has parameters for, in a directory name: the grid gets
/// every part, however the string is opened and ended.
#[test]
fn osc_7_keeps_every_part_of_a_path_with_many_semicolons() {
    for separators in [13, 14, 15, 40] {
        let path = format!("/a{}", ";b".repeat(separators));
        for end in ["\x07", "\x1b\\"] {
            let mut g = Grid::new(20, 2);
            feed(&mut g, &format!("\x1b]7;file://{path}{end}"));
            assert_eq!(g.reported_cwd.as_ref(), Some(&path), "{separators} {end:?}");
        }
    }
    let path = format!("/a{}", ";b".repeat(40));
    for opening in OSC_OPENINGS {
        let stream = [opening, format!("7;file://{path}\x07").as_bytes()].concat();
        feed_cut_everywhere(&stream, |g| assert_eq!(g.reported_cwd.as_ref(), Some(&path), "{opening:?}"));
    }
}

/// The start of an over-long report is a directory too, so none of it counts.
#[test]
fn osc_7_over_the_limit_keeps_the_last_directory() {
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]7;file:///tmp\x07");
    feed(&mut g, &format!("\x1b]7;file:///a{}\x07", ";b".repeat(super::control::MAX_OSC_BYTES / 2)));
    assert_eq!(g.reported_cwd.as_deref(), Some("/tmp"));
}

/// What Litty's own scripts send for `/tmp/a%41 b;c&é`, and what fish 4 does.
#[test]
fn osc_7_decodes_an_encoded_percent_sign_once() {
    for path in ["/tmp/a%2541%20b%3Bc&\u{e9}", "/tmp/a%2541%20b%3Bc%26%C3%A9"] {
        let mut g = Grid::new(20, 2);
        feed(&mut g, &format!("\x1b]7;file://{path}\x07"));
        assert_eq!(g.reported_cwd.as_deref(), Some("/tmp/a%41 b;c&\u{e9}"), "{path}");
    }
}

/// A report that names no usable path changes nothing, as before.
#[test]
fn osc_7_without_a_readable_local_path_keeps_the_last_directory() {
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]7;file:///tmp\x07");
    for bad in ["file://localhost", "file://build-server", "kitty-shell-cwd://build-server/etc", "file:///%FF"] {
        feed(&mut g, &format!("\x1b]7;{bad}\x07"));
        assert_eq!(g.reported_cwd.as_deref(), Some("/tmp"), "{bad}");
    }
}

#[test]
fn osc_7_52_and_133() {
    let mut g = Grid::new(20, 2);
    feed(&mut g, "\x1b]7;file://localhost/Users/me/My%20Dir\x07");
    assert_eq!(g.reported_cwd.as_deref(), Some("/Users/me/My Dir"));
    assert!(g.title_changed);

    feed(&mut g, "\x1b]52;c;aGVsbG8gVmnhu4d0\x07");
    assert_eq!(g.clipboard_request.as_deref(), Some("hello Việt"));
    g.clipboard_request = None;
    feed(&mut g, "\x1b]52;c;?\x07");
    assert!(g.clipboard_request.is_none());

    // Prompt "my-prompt>>" with the input start marked by OSC 133;B.
    feed(&mut g, "\x1b]133;A\x07my-prompt>>\x1b]133;B\x07ls -la");
    assert_eq!(g.current_prompt_input(), "ls -la");
    assert_eq!(g.prompt_command_range().0, 11);
}

#[test]
fn is_wide_cp_matches_char_width_for_every_codepoint() {
    for cp in 0..=0x10FFFF {
        let expected = char::from_u32(cp).is_some_and(|c| char_width(c) == 2);
        assert_eq!(is_wide_cp(cp), expected, "U+{cp:04X}");
    }
}

#[test]
fn overwriting_half_of_a_wide_char_clears_the_other_half() {
    let mut g = Grid::new(6, 1);
    feed(&mut g, "中\rx");
    assert_eq!(g.display_row(0)[1].codepoint, 0);
    assert_eq!(line(&g, 0), "x");
    let mut g = Grid::new(6, 1);
    feed(&mut g, "中\x1b[2Gy");
    assert_eq!(g.display_row(0)[0].codepoint, 0);
    assert_eq!(line(&g, 0), " y");
}

#[test]
fn printable_ascii_keeps_insert_wrap_and_line_drawing() {
    let mut g = Grid::new(5, 2);
    feed(&mut g, "abcd\r\x1b[4hX\x1b[4l");
    assert_eq!(line(&g, 0), "Xabcd");
    // The last column defers the wrap to the next character.
    feed(&mut g, "\x1b[1;5Hyz");
    assert_eq!((line(&g, 0), line(&g, 1)), ("Xabcy".to_string(), "z".to_string()));
    // DEC line drawing maps letters before the ASCII fast path.
    feed(&mut g, "\x1b(0q\x1b(Bq");
    assert_eq!(line(&g, 1), "z─q");
}

#[test]
fn only_continuations_join_the_previous_grapheme() {
    let mut g = Grid::new(10, 1);
    g.modes.grapheme_mode = true;
    // After a ZWJ a non-pictographic character starts its own cell, and
    // the joiner does not carry over to the emoji after it.
    feed(&mut g, "👨\u{200D}中👩");
    let row = g.display_row(0);
    assert_eq!(g.cluster(row[0].codepoint), Some("👨\u{200D}"));
    assert_eq!((row[2].codepoint, row[4].codepoint), ('中' as u32, '👩' as u32));
}

#[test]
fn emoji_clusters_copy_back_exactly() {
    let s = "😀 👍🏽 👨‍👩‍👧 🇻🇳 ❤️ #️⃣ 🏳️‍🌈";
    let mut g = Grid::new(40, 3);
    g.modes.grapheme_mode = true;
    feed(&mut g, &format!("\x1b]133;A\x07$ \x1b]133;B\x07echo '{s}'\r\n\x1b]133;C\x07{s}\r\n"));
    g.set_selection(Some(Selection { start: (1, 0), end: (1, 39) }));
    assert_eq!(g.selected_text().as_deref(), Some(s));
}

#[test]
fn selection_follows_text_when_output_scrolls() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "one\r\ntwo\r\nthree");
    g.set_selection(Some(Selection { start: (1, 0), end: (1, 2) }));
    assert_eq!(g.selected_text().as_deref(), Some("two"));
    feed(&mut g, "\r\nfour");
    // "two" moved up to row 0, and the selection moved with it.
    assert!(g.is_selected(0, 0) && !g.is_selected(1, 0));
    assert_eq!(g.selected_text().as_deref(), Some("two"));
    g.scroll_display(1);
    assert!(g.is_selected(1, 0));
    assert_eq!(g.selected_text().as_deref(), Some("two"));
}

#[test]
fn selection_joins_soft_wrapped_lines() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "abcdefg\r\nxy");
    g.set_selection(Some(Selection { start: (0, 0), end: (2, 3) }));
    assert_eq!(g.selected_text().as_deref(), Some("abcdefg\nxy"));
}

#[test]
fn search_focuses_nearest_match_and_scrolls_to_it() {
    let mut g = Grid::new(10, 3);
    for i in 0..10 {
        feed(&mut g, &format!("line{i}\r\n"));
    }
    let re = crate::terminal::regex_lite::Regex::new(r"line[13]").unwrap();
    let matches = g.search_text().find(&re);
    assert_eq!(matches.len(), 2);
    g.set_search_matches(matches);
    // Bottom-most match is focused first and scrolled into view.
    assert_eq!(g.search_status(), (Some(1), 2));
    assert!((0..g.rows).any(|r| line(&g, r) == "line3"));
    let r = (0..g.rows).find(|&r| line(&g, r) == "line3").unwrap();
    assert_eq!(g.search_hits(r).at(0), SearchHit::Current);
    assert_eq!(g.search_hits(r).at(5), SearchHit::None);

    g.search_step(true);
    assert_eq!(g.search_status(), (Some(0), 2));
    let r = (0..g.rows).find(|&r| line(&g, r) == "line1").unwrap();
    assert_eq!(g.search_hits(r).at(4), SearchHit::Current);
    g.search_step(true);
    assert_eq!(g.search_status(), (Some(1), 2), "wraps around");

    g.clear_search();
    assert_eq!(g.search_status(), (None, 0));
}

#[test]
fn resize_reflows_wrapped_lines() {
    let mut g = Grid::new(10, 4);
    feed(&mut g, "0123456789abcde\r\n$ ");
    assert_eq!(line(&g, 0), "0123456789");
    assert_eq!(line(&g, 1), "abcde");

    g.resize(20, 4);
    assert_eq!(line(&g, 0), "0123456789abcde");
    assert_eq!(line(&g, 1), "$");
    assert_eq!((g.cur.row, g.cur.col), (1, 2));

    g.resize(5, 4);
    assert_eq!(line(&g, 0), "01234");
    assert_eq!(line(&g, 1), "56789");
    assert_eq!(line(&g, 2), "abcde");
    assert_eq!(line(&g, 3), "$");
    assert_eq!((g.cur.row, g.cur.col), (3, 2));

    g.resize(4, 2);
    // Older rows go to scrollback; the cursor line stays visible.
    assert_eq!(line(&g, 1), "$");
    assert_eq!(g.cur.row, 1);
    g.scroll_display(g.history as isize);
    assert_eq!(line(&g, 0), "0123");
}

#[test]
fn resize_reflow_keeps_wide_chars_whole() {
    let mut g = Grid::new(6, 2);
    feed(&mut g, "ab中文");
    g.resize(3, 3);
    assert_eq!(line(&g, 0), "ab");
    assert_eq!(g.display_row(1)[0].codepoint, '中' as u32);
    assert_eq!(g.display_row(2)[0].codepoint, '文' as u32);
}

/// The column a wide character left empty by wrapping is not part of the text:
/// widening the window, copying and finding all go over it.
#[test]
fn the_column_a_wide_character_did_not_fit_in_is_not_text() {
    // Three columns hold one wide character, so every row has such a column.
    for (text, find) in [("中文字符", "文字"), ("a中文b字", "文b字"), ("😀👍🏽😀", "👍🏽😀")] {
        // Written at that width, and wrapped to it by a resize.
        for narrow in [false, true] {
            let mut g = Grid::new(if narrow { 20 } else { 3 }, 6);
            feed(&mut g, &format!("{text}\r\n$ "));
            if narrow {
                g.resize(3, 6);
            }
            let name = format!("{text}, resized to it: {narrow}");
            assert_eq!(g.search_text().find(&crate::terminal::regex_lite::Regex::new(find).unwrap()).len(), 1, "{name}: find");
            assert_eq!(g.search_text().text, g.dense_search_text().text, "{name}");
            g.select_all();
            assert_eq!(g.selected_text(), Some(format!("{text}\n$")), "{name}: copy");
            for cols in [5, 4, 20] {
                g.resize(cols, 6);
                g.select_all();
                assert_eq!(g.selected_text(), Some(format!("{text}\n$")), "{name}: {cols} columns");
            }
            let row: String = g.display_row(0).iter().filter(|c| c.codepoint != 0).map(|c| {
                let mut out = String::new();
                g.push_cell_text(c, &mut out);
                out
            }).collect();
            assert_eq!(row, text, "{name}: one row again");
            assert!(g.display_row(0)[unicode_cells(text)..].iter().all(|c| c.codepoint == 0), "{name}: no gap in it");
            assert_eq!((g.cur.row, g.cur.col), (1, 2), "{name}: cursor");
        }
    }
}

/// Columns of a text whose wide characters are above U+1000.
fn unicode_cells(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// A column that is blank because its character was overwritten or never
/// written is text, although the next row starts with a wide character.
#[test]
fn a_real_blank_before_a_wrapped_wide_character_is_kept() {
    let mut g = Grid::new(4, 4);
    // The wide character in columns 3 and 4 loses its left half to an `x`.
    feed(&mut g, "ab中文\x1b[1;3Hx\x1b[3;1H");
    g.set_selection(Some(Selection { start: (0, 0), end: (1, 1) }));
    assert_eq!(g.selected_text().as_deref(), Some("abx 文"));
    assert_eq!(g.search_text().find(&crate::terminal::regex_lite::Regex::new("x 文").unwrap()).len(), 1);
    g.resize(8, 4);
    g.set_selection(Some(Selection { start: (0, 0), end: (0, 7) }));
    assert_eq!(g.selected_text().as_deref(), Some("abx 文"));

    // Spaces that were printed stay too.
    let mut g = Grid::new(4, 4);
    feed(&mut g, "ab  中");
    g.resize(8, 4);
    g.select_all();
    assert_eq!(g.selected_text().as_deref(), Some("ab  中"));
}

#[test]
fn alt_screen_restores() {
    let mut g = Grid::new(4, 2);
    feed(&mut g, "main\x1b[?1049hALT");
    assert_eq!(line(&g, 0), "ALT");
    feed(&mut g, "\x1b[?1049l");
    assert_eq!(line(&g, 0), "main");
}

fn screen(g: &Grid) -> Vec<String> {
    (0..g.rows).map(|r| line(g, r)).collect()
}

/// Full-screen scrolls on the alternate screen, many times around its height,
/// mixed with reverse index, region scrolls and line edits, keep every row in
/// order for display, `line_cells` and later edits.
#[test]
fn alt_screen_full_scrolls_keep_row_order() {
    let mut g = Grid::new(6, 4);
    feed(&mut g, "main\x1b[?1049h\x1b[4;1H");
    for i in 0..11 {
        feed(&mut g, &format!("\r\nl{i}"));
    }
    assert_eq!(screen(&g), ["l7", "l8", "l9", "l10"]);
    let top = g.abs_line(0);
    let texts: Vec<String> = (0..4)
        .map(|r| g.line_cells(top + r).unwrap().iter().filter_map(|c| char::from_u32(c.codepoint).filter(|&c| c != '\0')).collect())
        .collect();
    assert_eq!(texts, ["l7", "l8", "l9", "l10"], "line_cells follows the scrolled rows");

    // Reverse index at the top scrolls the whole screen down.
    feed(&mut g, "\x1b[H\x1bMtop\r\x1bMup");
    assert_eq!(screen(&g), ["up", "top", "l7", "l8"]);
    // CSI S / CSI T scroll the whole screen without moving the cursor.
    feed(&mut g, "\x1b[3S");
    assert_eq!(screen(&g), ["l8", "", "", ""]);
    feed(&mut g, "\x1b[4;1Ha\r\nb\r\nc\x1b[2T");
    assert_eq!(screen(&g), ["", "", "", "a"]);
    feed(&mut g, "\x1b[H\x1b[2J");
    for i in 0..6 {
        feed(&mut g, &format!("\x1b[4;1H\r\nr{i}"));
    }
    assert_eq!(screen(&g), ["r2", "r3", "r4", "r5"]);
    // A region scroll and line insert / delete still address the right rows.
    feed(&mut g, "\x1b[2;3r\x1b[3;1H\nX\x1b[r\x1b[1;1H\x1b[L\x1b[3;1H\x1b[M");
    assert_eq!(screen(&g), ["", "r2", "X", ""]);
    feed(&mut g, "\x1b[4;1HZ\x1b[2;2H\x1b[K");
    assert_eq!(screen(&g), ["", "r", "X", "Z"]);

    feed(&mut g, "\x1b[?1049l");
    assert_eq!(line(&g, 0), "main");
}

/// Edge cases of the rotated alternate screen: one row, an explicit
/// full-screen region, RIS and re-entering it, and images on a scroll down.
#[test]
fn alt_screen_rotation_edge_cases() {
    let mut g = Grid::new(4, 1);
    feed(&mut g, "\x1b[?1049ha\r\nb\r\nc\r\x1bMd");
    assert_eq!(screen(&g), ["d"]);

    let mut g = Grid::new(4, 3);
    feed(&mut g, "\x1b[?1049h\x1b[1;3r\x1b[3;1Ha\r\nb\r\nc\r\nd");
    assert_eq!(screen(&g), ["b", "c", "d"]);
    feed(&mut g, "\x1bc");
    assert!(!g.alt_active);
    feed(&mut g, "\x1b[?1049h\x1b[3;1Hx\r\ny\x1b[H\x1bMz");
    assert_eq!(screen(&g), ["z", "", "x"]);

    let mut g = Grid::new(20, 4);
    g.set_alt(true, false);
    feed(&mut g, "\x1b[4;1H\r\n\r\n\x1b[H");
    let id = g.graphics.insert(0, 20, 40, vec![0; 20 * 40 * 4]);
    g.place_image(id, [0, 0, 20, 40], 2, 2, 0, 1, true, false);
    let line = g.graphics.placements[0].line;
    g.scroll_down_in(0, 3, 1);
    assert_eq!(g.graphics.placements[0].line, line + 1, "image moves down with the rotated rows");
}

/// Resizing the alternate screen after it has scrolled keeps rows in order.
#[test]
fn alt_screen_resize_after_scrolls_keeps_row_order() {
    for (cols, rows) in [(6, 4), (6, 6), (6, 2), (3, 4), (8, 3)] {
        let mut g = Grid::new(6, 4);
        feed(&mut g, "\x1b[?1049h\x1b[4;1H");
        for i in 0..7 {
            feed(&mut g, &format!("\r\nrow{i}"));
        }
        g.resize(cols, rows);
        let want: Vec<String> = ["row3", "row4", "row5", "row6", "", ""]
            .iter()
            .take(rows)
            .map(|s| s.chars().take(cols).collect())
            .collect();
        assert_eq!(screen(&g), want, "{cols}x{rows}");
        feed(&mut g, &format!("\x1b[{rows};1H\r\nnew"));
        assert_eq!(line(&g, rows - 1), "new", "{cols}x{rows}: output after the resize");
    }
}

#[test]
fn scroll_region() {
    let mut g = Grid::new(3, 4);
    feed(&mut g, "1\r\n2\r\n3\r\n4\x1b[2;3r\x1b[3;1H\n");
    assert_eq!(line(&g, 0), "1");
    assert_eq!(line(&g, 1), "3");
    assert_eq!(line(&g, 2), "");
    assert_eq!(line(&g, 3), "4");
}

/// A status line pinned with a region that starts at the first row, as `apt`
/// does for its progress bar: the output above it goes to the scrollback.
#[test]
fn rows_leaving_a_region_from_the_first_row_go_to_the_scrollback() {
    let mut g = Grid::new(10, 4);
    feed(&mut g, "\x1b[4;1Hstatus\x1b[1;3r\x1b[1;1H");
    let output: Vec<String> = (0..19).map(|i| format!("line {i}")).collect();
    feed(&mut g, &output.join("\r\n"));
    assert_eq!(g.history, 16);
    assert_eq!(screen(&g), ["line 16", "line 17", "line 18", "status"]);
    g.scroll_display(16);
    assert_eq!(screen(&g), output[..4], "the oldest lines, in order");
    // CSI S scrolls the same way, more than one row at once.
    feed(&mut g, "\x1b[2S");
    assert_eq!(g.history, 18);
    g.reset_display();
    assert_eq!(screen(&g), ["line 18", "", "", "status"]);
    // DL deletes its rows, and the alternate screen keeps none.
    feed(&mut g, "\x1b[1;1H\x1b[M");
    assert_eq!(g.history, 18);
    feed(&mut g, "\x1b[?1049h\x1b[3;1H\n\n");
    assert_eq!(g.history, 18);
}

/// The rows below such a region stay where they are while the lines above them
/// are numbered on, and what is tied to their lines stays with them.
#[test]
fn marks_stay_with_their_text_when_a_region_scrolls_into_the_scrollback() {
    let mut g = Grid::new(10, 5);
    // A finished command on rows 0 and 1, a prompt on the last row.
    feed(&mut g, "\x1b]133;A\x07$ one\r\n\x1b]133;C\x07output\r\n\x1b]133;D\x07\x1b[5;1H\x1b]133;A\x07$ \x1b]133;B\x07two");
    let id = g.graphics.insert(9, 1, 1, vec![0; 4]);
    g.graphics.place(image_at(id, g.lines_pushed + 1, 8, false));
    g.graphics.place(image_at(id, g.lines_pushed + 4, 8, false));
    let hit = |row: usize, col: usize| Selection { start: (row, col), end: (row, col + 2) };
    g.set_search_matches(vec![hit(1, 0), hit(4, 2)]);
    g.set_selection(Some(Selection { start: (4, 2), end: (4, 4) }));

    // Two lines in the output region, over text on every row, then three.
    feed(&mut g, "\x1b[1;4r\x1b[4;1H\n\n\x1b[3S\x1b[r\x1b[5;6H");
    assert_eq!(g.history, 5);
    assert_eq!(screen(&g), ["", "", "", "", "$ two"]);
    assert_eq!(g.selected_text().as_deref(), Some("two"));
    assert!(g.is_selected(4, 2) && !g.is_selected(3, 2));
    assert_eq!(g.full_prompt_input(), "two");
    assert_eq!(g.search_hits(4).at(2), SearchHit::Current);
    assert_eq!(g.prompt_rows_above_cursor(), 0);
    let lines: Vec<usize> = g.graphics.placements.iter().map(|p| p.line).collect();
    assert_eq!(lines, [1, g.lines_pushed + 4]);
    // The lines that went to the scrollback kept their marks.
    assert_eq!(g.select_last_output().as_deref(), Some("output"));
    assert!(g.jump_to_prompt(1));

    // A view scrolled back keeps showing the same lines.
    g.scroll_display(5);
    feed(&mut g, "\x1b[1;4r\x1b[4;1H\n");
    assert_eq!((g.display_offset, line(&g, 0).as_str(), line(&g, 1).as_str()), (6, "$ one", "output"));

    // Output that fills the region ends on its last row, not below it.
    let mut g = Grid::new(10, 3);
    feed(&mut g, "\x1b[1;2r\x1b]133;A\x07\x1b]133;C\x07a\r\nb\x1b]133;D\x07\n");
    assert_eq!(g.prompts[0].output, Some((0, Some(2))));
}

/// The rows below the region are moved with their wrap flag and links, and the
/// scrollback still ends at its limit.
#[test]
fn a_region_scroll_into_a_full_scrollback_keeps_the_rows_below() {
    for scrollback in [0, 1, 3] {
        let mut g = Grid::with_small_scrollback(4, 6, scrollback);
        g.wrapped.truncate(g.cap);
        feed(&mut g, "\x1b[5;1H\x1b]8;;https://a.test\x1b\\abcdef\x1b]8;;\x1b\\\x1b[1;4r\x1b[1;1H");
        for i in 0..20 {
            feed(&mut g, &format!("{i}\r\n"));
            assert_eq!((line(&g, 4), line(&g, 5)), ("abcd".into(), "ef".into()), "scrollback {scrollback}, line {i}");
            assert!(g.line_wrapped(g.lines_pushed + 4) && !g.line_wrapped(g.lines_pushed + 3));
        }
        assert_eq!(g.history, scrollback);
        assert_eq!(screen(&g)[..4], ["17", "18", "19", ""]);
        let link = g.find_hyperlink_at(4, 0, None).expect("link below the region");
        assert_eq!((link.url.as_str(), link.spans.len()), ("https://a.test", 2));
        g.scroll_display(9);
        assert_eq!(line(&g, 0), format!("{}", 17 - scrollback));
    }
}

#[test]
fn resize_keeps_cursor_line() {
    let mut g = Grid::new(4, 4);
    feed(&mut g, "a\r\nb\r\nc\r\nd");
    g.resize(4, 2);
    assert_eq!(line(&g, 0), "c");
    assert_eq!(line(&g, 1), "d");
    g.resize(4, 4);
    assert_eq!(line(&g, 0), "a");
    assert_eq!(line(&g, 3), "d");
}

/// Everything a rows-only resize must preserve: every live line's cells and
/// wrap flag, history length, line numbering, cursors and prompt marks.
type ResizeSnapshot = (Vec<(Vec<Cell>, bool)>, usize, usize, (usize, usize), (usize, usize), Vec<PromptMark>, Vec<(usize, usize)>);

fn resize_snapshot(g: &Grid) -> ResizeSnapshot {
    // Read the main ring directly: `line_cells` shows the alternate screen while it is active.
    let c = g.cols;
    let lines = (0..g.history + g.rows)
        .map(|i| (g.top + g.cap - g.history + i) % g.cap)
        .map(|p| (g.cells[p * c..(p + 1) * c].to_vec(), g.wrapped[p]))
        .collect();
    let main = if g.alt_active { g.saved_main } else { g.cur };
    let images = g.graphics.placements.iter().filter(|p| !p.alt).map(|p| (p.line, p.col)).collect();
    (lines, g.history, g.lines_pushed, (main.row, main.col), (g.cur.row, g.cur.col), g.prompts.clone(), images)
}

/// Feed `setup`, then resize to each of `heights` both with the rows-only fast
/// path and with a full reflow, and require identical results.
fn assert_rows_only_resize_matches_reflow(cols: usize, rows: usize, setup: &str, heights: &[usize]) {
    let mut fast = Grid::new(cols, rows);
    let mut slow = Grid::new(cols, rows);
    (fast.cell_px, slow.cell_px) = ((10, 20), (10, 20));
    feed(&mut fast, setup);
    feed(&mut slow, setup);
    for &h in heights {
        fast.resize(cols, h);
        slow.reflow(cols, h);
        assert_eq!(resize_snapshot(&fast), resize_snapshot(&slow), "{cols}x{rows} -> {h} rows after {setup:?}");
        // Output after the resize lands identically too.
        feed(&mut fast, "after\r\n");
        feed(&mut slow, "after\r\n");
        assert_eq!(resize_snapshot(&fast), resize_snapshot(&slow), "output after resize to {h} rows");
    }
}

#[test]
fn rows_only_resize_matches_reflow() {
    let numbered = |n: usize| (0..n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\r\n");
    // Cursor at the bottom with history: shrinking pushes lines up, growing pulls them back.
    assert_rows_only_resize_matches_reflow(10, 5, &numbered(30), &[3, 8, 2, 40, 5]);
    // Cursor at the top after a clear: blank rows below it are dropped, not pushed.
    assert_rows_only_resize_matches_reflow(10, 6, &format!("{}\x1b[2J\x1b[H$ ", numbered(12)), &[2, 9, 4]);
    // Content below the cursor, wrapped lines, colored blanks and wide chars.
    let mixed = format!(
        "{}\r\n0123456789abc\r\n\x1b[44m  \x1b[K\x1b[0m\r\n中文中文中文x\x1b[3A\x1b[4G",
        numbered(8)
    );
    assert_rows_only_resize_matches_reflow(10, 8, &mixed, &[4, 3, 12, 6, 1]);
    // A wrapped line whose tail is blank, below the cursor.
    assert_rows_only_resize_matches_reflow(10, 6, "a\r\n0123456789bc\x1b[2K\x1b[H", &[3, 8]);
    // The same above the cursor and deep in scrollback: reflow drops the blank continuation.
    assert_rows_only_resize_matches_reflow(10, 6, "0123456789bc\x1b[2K\r\nnext\r\nmore", &[3, 6, 2]);
    assert_rows_only_resize_matches_reflow(10, 4, &format!("0123456789bc\x1b[2K\r\n{}", numbered(10)), &[2, 4]);
    // Taller than the ring holds: falls back to a rebuild.
    assert_rows_only_resize_matches_reflow(10, 5, &numbered(8), &[100, 5]);
    // A main-screen image in scrollback and one on screen (3x2 cells each).
    let image = format!("\x1b_Ga=T,f=32,s=30,v=40;{}\x1b\\", "A".repeat(6400));
    assert_rows_only_resize_matches_reflow(20, 5, &format!("{}\r\nab{image}\r\n{}\r\ncd{image}", numbered(6), numbered(4)), &[3, 8, 2]);
    // Prompt marks in scrollback and on screen.
    let prompts = (0..10).map(|i| format!("\x1b]133;A\x07$ cmd{i}\r\n\x1b]133;C\x07out {i}\r\n\x1b]133;D\x07")).collect::<String>();
    assert_rows_only_resize_matches_reflow(12, 6, &prompts, &[3, 10, 2, 6]);
    // The alternate screen is active while the main screen is resized.
    assert_rows_only_resize_matches_reflow(10, 5, &format!("{}\x1b[?1049hALT\x1b[3;2H", numbered(20)), &[3, 9, 5]);
    // Scrollback at its limit.
    let limit = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, WIDE_COLS);
    assert_rows_only_resize_matches_reflow(WIDE_COLS, 5, &numbered(limit + 50), &[3, 7, 2]);
}

#[test]
fn shrinking_rows_with_full_scrollback_keeps_history_within_its_limit() {
    let limit = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, WIDE_COLS);
    assert_eq!(limit, 416);
    let mut g = Grid::new(WIDE_COLS, 50);
    feed(&mut g, &"x\r\n".repeat(limit + 100));
    assert_eq!(g.history, limit);
    g.resize(WIDE_COLS, 10);
    feed(&mut g, &"y\r\n".repeat(200));
    assert_eq!(g.history, limit);
}

/// Tests run in parallel and some change the limit, so it is per thread in a
/// test build: a change on one thread must not reach a grid on another.
#[test]
fn a_scrollback_limit_set_on_another_thread_leaves_this_threads_grids_alone() {
    std::thread::spawn(|| set_scrollback_limit(Some(1_000_000))).join().unwrap();
    let limit = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, WIDE_COLS);
    let mut g = Grid::new(WIDE_COLS, 50);
    feed(&mut g, &"x\r\n".repeat(limit + 100));
    // Undoes the other thread's change for the rest of the run if the limit is shared again.
    set_scrollback_limit(None);
    assert_eq!(g.history, limit);
}

#[test]
fn dsr_reply() {
    let mut g = Grid::new(10, 5);
    feed(&mut g, "\x1b[3;4H\x1b[6n");
    assert_eq!(g.response, b"\x1b[3;4R");
}

#[test]
fn selection_and_line_copy() {
    let mut g = Grid::new(80, 5);
    feed(
        &mut g,
        " ~/Desktop/personal/litty-terminal \u{e0b0} \u{e0a0} main \u{00b1} \u{e0b0}\r\n\
         $ cd Desktop/personal/litty-terminal\r\n\
         $ ./target/release/litty",
    );
    // Double-click on prompt line selects only ~/Desktop/personal/litty-terminal
    assert_eq!(
        g.select_smart_line(0, 10),
        "~/Desktop/personal/litty-terminal"
    );
    assert_eq!(
        g.select_smart_line(0, 0),
        "~/Desktop/personal/litty-terminal"
    );
    // Double-click on command line selects full line minus "$ "
    assert_eq!(
        g.select_smart_line(1, 15),
        "cd Desktop/personal/litty-terminal"
    );
    assert_eq!(
        g.select_smart_line(1, 2),
        "cd Desktop/personal/litty-terminal"
    );
    // Double-click on ./target/release/litty line selects ./target/release/litty
    assert_eq!(g.select_smart_line(2, 10), "./target/release/litty");
    // Triple-click selects raw full line
    assert_eq!(g.select_line(1), "$ cd Desktop/personal/litty-terminal");
}

#[test]
fn double_click_excludes_brackets_and_quotes() {
    for (text, expected) in [
        ("[fix/macos-delegate-notifications]", "fix/macos-delegate-notifications"),
        ("'/Users/linh.nguyen/Desktop/personal/litty-terminal/.claude/worktrees/check-and-resolve-16cdb6'",
         "/Users/linh.nguyen/Desktop/personal/litty-terminal/.claude/worktrees/check-and-resolve-16cdb6"),
        ("\"./src/main.rs\"", "./src/main.rs"),
    ] {
        let mut g = Grid::new(120, 3);
        feed(&mut g, text);
        for col in 1..text.len() - 1 {
            assert_eq!(g.select_block(0, col), expected, "{text}, column {col}");
            assert!(g.is_block_selected(0, col));
        }
        assert!(!g.is_selected(0, 0));
        assert!(!g.is_selected(0, text.len() - 1));
    }
}

#[test]
fn double_click_selects_entire_soft_wrapped_path() {
    let path = "/Users/linh.nguyen/Desktop/personal/litty-terminal/.claude/worktrees/check-and-resolve-16cdb6";
    let text = format!("'{path}'");
    for width in [20, 50, 120] {
        let mut g = Grid::new(width, 8);
        feed(&mut g, &text);
        for offset in 1..text.len() - 1 {
            let (row, col) = (offset / width, offset % width);
            assert_eq!(g.select_block(row, col), path, "width {width}, offset {offset}");
            assert!(g.is_block_selected(row, col));
            assert_eq!(g.selected_text().as_deref(), Some(path));
        }
        assert!(!g.is_selected(0, 0));
        let last = text.len() - 1;
        assert!(!g.is_selected(last / width, last % width));
    }
}

#[test]
fn double_click_preserves_hard_line_and_space_boundaries() {
    let mut g = Grid::new(8, 4);
    feed(&mut g, "abcdefgh\r\nijklmnop\r\nab cd");
    assert_eq!(g.select_block(0, 7), "abcdefgh");
    assert_eq!(g.select_block(1, 0), "ijklmnop");
    assert_eq!(g.select_block(2, 1), "ab");
    assert_eq!(g.select_block(2, 3), "cd");
    assert_eq!(g.select_block(4, 0), "");
}

#[test]
fn double_click_wrapped_token_can_start_outside_viewport() {
    let mut g = Grid::new(8, 2);
    feed(&mut g, "[abcdefghijklmnop]");
    assert_eq!(g.history, 1);
    assert_eq!(g.select_block(0, 2), "abcdefghijklmnop");
    assert!(g.is_block_selected(1, 0));
    g.scroll_display(1);
    assert_eq!(g.select_block(0, 2), "abcdefghijklmnop");
    assert!(g.is_selected(0, 1));
    assert!(!g.is_selected(0, 0));
    // Fractional scrolling renders one extra row, still in absolute coordinates.
    g.scroll_pixels(-0.5, 1.0);
    assert_eq!(g.select_block(2, 0), "abcdefghijklmnop");
    assert!(g.is_block_selected(0, 2));
}

#[test]
fn double_click_wrap_keeps_wide_glyph_placeholder() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "[ab中x]");
    assert_eq!(g.select_block(1, 1), "ab中x");
    assert!(g.is_selected(1, 0));
    assert!(g.is_selected(1, 1));
    assert!(!g.is_selected(1, 3));
}

#[test]
fn double_click_wrap_preserves_explicit_space_before_wide_glyph() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "[ab 中x]");
    assert_eq!(g.select_block(0, 1), "ab");
    assert_eq!(g.select_block(1, 1), "中x");
    g.set_selection(Some(Selection { start: (0, 1), end: (1, 2) }));
    assert_eq!(g.selected_text().as_deref(), Some("ab 中x"));
}

#[test]
fn double_click_stops_at_ghostty_word_boundaries() {
    // Ghostty's default `selection-word-chars`: space, tab, ' " │ ` | : ; , ( ) [ ] { } < > $
    for (text, col, expected) in [
        ("(foo)", 2, "foo"),
        ("{bar}", 2, "bar"),
        ("<baz>", 2, "baz"),
        ("`cmd`", 2, "cmd"),
        ("a|b", 0, "a"),
        ("src/main.rs:42", 3, "src/main.rs"),
        ("src/main.rs:42", 13, "42"),
        ("x;y", 2, "y"),
        ("one,two", 5, "two"),
        ("$HOME", 2, "HOME"),
        ("a│b", 2, "b"),
        ("a\tb", 0, "a"),
        ("https://ghostty.org", 10, "//ghostty.org"),
        ("don't", 1, "don"),
    ] {
        let mut g = Grid::new(40, 2);
        feed(&mut g, text);
        assert_eq!(g.select_block(0, col), expected, "{text:?}, column {col}");
    }
}

#[test]
fn double_click_again_keeps_wrapped_token() {
    let mut g = Grid::new(8, 4);
    feed(&mut g, "abcdefghijklmnop");
    assert_eq!(g.select_block(1, 2), "abcdefghijklmnop");
    assert!(g.is_block_selected(1, 2));
    // A token spanning soft wraps already exceeds one row; widening to that
    // row would shrink it.
    assert_eq!(g.widen_block(1, 2), "abcdefghijklmnop");
    assert!(g.is_selected(0, 0) && g.is_selected(1, 7));
}

#[test]
fn double_click_again_widens_single_row_token_to_line() {
    let mut g = Grid::new(40, 2);
    feed(&mut g, "$ cat (notes)");
    assert_eq!(g.select_block(0, 8), "notes");
    assert_eq!(g.widen_block(0, 8), "cat (notes)");
}

#[test]
fn double_click_selects_block_then_line() {
    let mut g = Grid::new(40, 3);
    feed(&mut g, "$ git log --oneline 中文x\r\n");
    assert_eq!(g.select_block(0, 8), "log");
    assert!(g.is_block_selected(0, 6));
    assert!(!g.is_block_selected(0, 2), "a different block");
    assert_eq!(g.select_block(0, 12), "--oneline");
    // A wide glyph and its placeholder cell stay in one block.
    assert_eq!(g.select_block(0, 21), "中文x");
    // A blank cell falls back to the smart line.
    assert_eq!(g.select_block(0, 5), "git log --oneline 中文x");
    assert!(!g.is_block_selected(0, 8));
    g.set_selection(None);
    assert!(!g.is_block_selected(0, 8));
}

#[test]
fn plain_text_links_use_the_osc8_schemes() {
    let mut g = Grid::new(80, 3);
    feed(
        &mut g,
        "mail mailto:someone@example.com.\r\n\
         get ftp://ftp.example.com/file and ftps://x.example/f\r\n\
         bare mailto: here",
    );
    let mail = g.find_hyperlink_at(0, 10, None).expect("mailto link");
    assert_eq!((mail.url.as_str(), mail.cols_on(0), mail.is_path), ("mailto:someone@example.com", Some((5, 30)), false));
    let ftp = g.find_hyperlink_at(1, 10, None).expect("ftp link");
    assert_eq!((ftp.url.as_str(), ftp.cols_on(1), ftp.is_path), ("ftp://ftp.example.com/file", Some((4, 29)), false));
    let ftps = g.find_hyperlink_at(1, 40, None).expect("ftps link");
    assert_eq!((ftps.url.as_str(), ftps.cols_on(1)), ("ftps://x.example/f", Some((35, 52))));
    // A scheme with nothing after it is not a link (`mailto:` has no `/`,
    // so no path is found either).
    assert_eq!(g.find_hyperlink_at(2, 7, None), None);
}

#[test]
fn url_detection() {
    let mut g = Grid::new(80, 5);
    feed(
        &mut g,
        "Docs at https://ghostty.org/docs and repo (http://github.com/ghostty-org).\r\n\
         ~/Desktop/personal/litty-terminal \u{e0b0} main\r\n\
         $ cd ./src",
    );
    let link1 = g.find_hyperlink_at(0, 15, None).expect("find https url");
    assert_eq!(link1.url, "https://ghostty.org/docs");
    assert_eq!(link1.cols_on(0), Some((8, 31)));
    assert!(!link1.is_path);

    let link2 = g.find_hyperlink_at(0, 50, None).expect("find http url");
    assert_eq!(link2.url, "http://github.com/ghostty-org");
    assert!(!link2.is_path);

    // Path detection on prompt
    let path1 = g.find_hyperlink_at(1, 10, None).expect("find path");
    assert_eq!(path1.url, "~/Desktop/personal/litty-terminal");
    assert_eq!(path1.cols_on(1), Some((0, 32)));
    assert!(path1.is_path);

    // Relative path detection
    let path2 = g.find_hyperlink_at(2, 6, None).expect("find relative path");
    assert_eq!(path2.url, "./src");
    assert!(path2.is_path);

    assert!(g.find_hyperlink_at(0, 2, None).is_none());
}

#[test]
fn dynamic_ring_buffer_growth_and_scrolling() {
    let mut g = Grid::new(20, 4);
    assert!(g.cap <= 64, "initial cap should be lean, was {}", g.cap);

    for i in 0..150 {
        feed(&mut g, &format!("line {:03}\r\n", i));
    }
    assert_eq!(g.history, 147);
    assert!(g.cap >= g.history + g.rows);

    // Scroll back to line 0 and verify contents
    g.scroll_display(g.history as isize);
    assert_eq!(line(&g, 0), "line 000");

    // Reset, resize, and scroll back to line 0 again
    g.reset_display();
    g.resize(30, 8);
    g.scroll_display(g.history as isize);
    assert_eq!(line(&g, 0), "line 000");
}

#[test]
fn cursor_movement_on_click() {
    let mut g = Grid::new(80, 5);
    feed(&mut g, "$ cargo build");
    // Prompt is "$ " (cols 0..1), command is "cargo build" (cols 2..12), cursor is at col 13
    assert_eq!(g.cur.row, 0);
    assert_eq!(g.cur.col, 13);
    assert_eq!(g.prompt_command_range(), (2, 13));

    // Click at col 4 (letter 'r' in cargo): moves left by 9 columns
    let left_bytes = g.calculate_cursor_movement_to(0, 4).expect("move left");
    assert_eq!(left_bytes, b"\x1b[D".repeat(9));

    // Click before prompt at col 0: clamped to col 2 (start of command), moves left by 11
    let clamp_left = g.calculate_cursor_movement_to(0, 0).expect("clamp to start");
    assert_eq!(clamp_left, b"\x1b[D".repeat(11));

    // Click at col 50: clamped to col 13 (end of command) -> already at col 13 -> None
    assert!(g.calculate_cursor_movement_to(0, 50).is_none());

    // Now move cursor to col 2 (start of cargo)
    g.cur.col = 2;
    // Click at col 8 (start of build): moves right by 6
    let right_bytes = g.calculate_cursor_movement_to(0, 8).expect("move right");
    assert_eq!(right_bytes, b"\x1b[C".repeat(6));

    // Click on different row returns None
    assert!(g.calculate_cursor_movement_to(1, 8).is_none());

    // Alt screen active returns None
    g.alt_active = true;
    assert!(g.calculate_cursor_movement_to(0, 8).is_none());
    g.alt_active = false;

    // Scrolled into history returns None
    g.display_offset = 1;
    assert!(g.calculate_cursor_movement_to(0, 8).is_none());
    g.display_offset = 0;

    // Wide character test
    let mut g_emoji = Grid::new(80, 5);
    feed(&mut g_emoji, "❯ 🦀 test");
    // "❯ " (cols 0..1), 🦀 (cols 2..3, width 2), " test" (cols 4..8), cursor at col 9
    assert_eq!(g_emoji.cur.col, 9);
    // Click at col 2 on 🦀: 5 characters between col 2 and 9 (test=4, space=1, 🦀=1, dummy cell skipped)
    let emoji_click = g_emoji.calculate_cursor_movement_to(0, 2).expect("emoji move");
    assert_eq!(emoji_click, b"\x1b[D".repeat(6));

    // Click at dummy cell 3 on 🦀: snaps to col 2 and also moves 6 chars left
    let dummy_click = g_emoji.calculate_cursor_movement_to(0, 3).expect("dummy snap");
    assert_eq!(dummy_click, b"\x1b[D".repeat(6));
}

#[test]
fn cursor_movement_from_input_mark_past_row_content_does_not_panic() {
    // The input mark sits after the prompt's trailing space, so the first input
    // row has no content past the mark; the old slice was `row[2..1]`.
    let mut g = Grid::new(20, 5);
    feed(&mut g, "$ \x1b]133;B\x07\r\nab");
    assert_eq!((g.cur.row, g.cur.col), (1, 2));
    // One newline plus "ab" lies between the mark and the cursor.
    let bytes = g.calculate_cursor_movement_to(0, 0).expect("move to input start");
    assert_eq!(bytes, b"\x1b[D".repeat(3));

    // The exact sequence from the review: an empty second row.
    let mut g = Grid::new(20, 5);
    feed(&mut g, "$ \x1b]133;B\x07\n");
    let _ = g.calculate_cursor_movement_to(0, 0);
}

#[test]
fn cursor_click_crosses_soft_wrapped_rows() {
    let mut g = Grid::new(10, 5);
    feed(&mut g, "$ abcdefghijkl");
    assert_eq!((g.cur.row, g.cur.col), (1, 4));
    assert_eq!(g.calculate_cursor_movement_to(0, 4), Some(b"\x1b[D".repeat(10)));
    assert_eq!(g.calculate_cursor_movement_to(0, 0), Some(b"\x1b[D".repeat(12)));
    g.cur.row = 0;
    g.cur.col = 4;
    assert_eq!(g.calculate_cursor_movement_to(1, 2), Some(b"\x1b[C".repeat(8)));
    assert_eq!(g.calculate_cursor_movement_to(1, 9), Some(b"\x1b[C".repeat(10)));
    assert!(g.calculate_cursor_movement_to(2, 0).is_none());
}

#[test]
fn cursor_click_wrapped_unicode_and_prompt_mark() {
    let mut g = Grid::new(10, 5);
    feed(&mut g, "output\r\ncustom \x1b]133;B\x07🦀abcdef");
    assert_eq!((g.cur.row, g.cur.col), (2, 5));
    assert_eq!(g.calculate_cursor_movement_to(1, 8), Some(b"\x1b[D".repeat(7)));
    assert_eq!(g.calculate_cursor_movement_to(1, 0), Some(b"\x1b[D".repeat(7)));
    assert!(g.calculate_cursor_movement_to(0, 0).is_none());
    g.cur.row = 1;
    g.cur.col = 7;
    g.modes.app_cursor = true;
    assert_eq!(g.calculate_cursor_movement_to(2, 2), Some(b"\x1bOC".repeat(4)));
}

#[test]
fn cursor_click_crosses_explicit_newlines_and_blank_input_rows() {
    let mut g = Grid::new(40, 8);
    feed(&mut g, "old output\r\n$ \x1b]133;B\x07first\r\n\r\nlast");
    assert_eq!(g.calculate_cursor_movement_to(1, 3), Some(b"\x1b[D".repeat(10)));
    assert_eq!(g.calculate_cursor_movement_to(2, 20), Some(b"\x1b[D".repeat(5)));
    assert!(g.calculate_cursor_movement_to(0, 0).is_none());
    g.cur.row = 1;
    g.cur.col = 3;
    assert_eq!(g.calculate_cursor_movement_to(3, 2), Some(b"\x1b[C".repeat(8)));
    assert!(g.calculate_cursor_movement_to(4, 0).is_none());
}

#[test]
fn delete_before_and_after_cursor() {
    let mut g = Grid::new(80, 5);
    feed(&mut g, "$ cargo build");
    // Prompt ends at 2, cursor is at 13
    assert_eq!(g.cur.col, 13);

    // At end of line: delete before cursor deletes 11 characters ("cargo build")
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 11]));
    // At end of line: nothing to delete after cursor
    assert_eq!(g.calculate_delete_after_cursor(), None);

    // Move cursor to middle (col 7, after "cargo ")
    g.cur.col = 7;
    // Deletes 5 characters ("cargo ") before cursor
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x7f; 5]));
    // Deletes text after cursor ("build") via Ctrl+K
    assert_eq!(g.calculate_delete_after_cursor(), Some(vec![0x0b]));

    // Move cursor to start of command (col 2)
    g.cur.col = 2;
    // Nothing before cursor (prompt is protected)
    assert_eq!(g.calculate_delete_before_cursor(), None);
    // Deletes text after cursor via Ctrl+K
    assert_eq!(g.calculate_delete_after_cursor(), Some(vec![0x0b]));

    // In alt screen mode
    g.alt_active = true;
    assert_eq!(g.calculate_delete_before_cursor(), Some(vec![0x15])); // Ctrl+U
    assert_eq!(g.calculate_delete_after_cursor(), Some(vec![0x0b]));  // Ctrl+K
}

#[test]
fn clear_screen_and_history_clears_clusters() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "❤️\r\n👨‍👩‍👧‍👦\r\n");
    assert!(!g.clusters.texts.is_empty(), "clusters recorded");
    assert!(!g.clusters.ids.is_empty());

    g.clear_screen_and_history();
    assert!(g.clusters.texts.is_empty(), "clusters cleared on clear_screen_and_history");
    assert!(g.clusters.ids.is_empty());

    feed(&mut g, "🏳️‍🌈\r\n");
    assert!(!g.clusters.texts.is_empty());

    g.full_reset();
    assert!(g.clusters.texts.is_empty(), "clusters cleared on full_reset");
    assert!(g.clusters.ids.is_empty());
}

#[test]
fn vertical_cursor_moves_stop_at_scroll_margins() {
    // Both the byte-wise path and the batched fast path dispatch these.
    let run = |seq: &[u8]| {
        let mut g = Grid::new(80, 24);
        feed_fast(&mut g, b"\x1b[5;10r");
        feed_fast(&mut g, seq);
        let mut slow = Grid::new(80, 24);
        feed(&mut slow, "\x1b[5;10r");
        feed(&mut slow, std::str::from_utf8(seq).unwrap());
        assert_eq!((g.cur.row, g.cur.col), (slow.cur.row, slow.cur.col), "{seq:?}");
        g
    };
    // Inside the region (rows 4..=9), moves stop at the margins.
    assert_eq!(run(b"\x1b[7H\x1b[20A").cur.row, 4);
    assert_eq!(run(b"\x1b[7H\x1b[20B").cur.row, 9);
    assert_eq!(run(b"\x1b[7H\x1b[20e").cur.row, 9);
    assert_eq!(run(b"\x1b[7;5H\x1b[20E").cur.row, 9);
    assert_eq!(run(b"\x1b[7;5H\x1b[20F").cur.row, 4);
    // Above the region, up stops at the screen top and down at the bottom margin.
    assert_eq!(run(b"\x1b[3H\x1b[20A").cur.row, 0);
    assert_eq!(run(b"\x1b[3H\x1b[20B").cur.row, 9);
    // Below the region, up stops at the top margin and down at the screen bottom.
    assert_eq!(run(b"\x1b[12H\x1b[20A").cur.row, 4);
    assert_eq!(run(b"\x1b[12H\x1b[20B").cur.row, 23);
}

#[test]
fn cursor_report_in_origin_mode_stays_inside_region() {
    let mut g = Grid::new(80, 24);
    feed(&mut g, "\x1b[5;10r\x1b[?6h\x1b[3A\x1b[6n");
    assert_eq!(g.cur.row, 4);
    assert_eq!(g.response, b"\x1b[1;1R");
}

#[test]
fn cursor_report_in_origin_mode_after_decrc_above_region() {
    // DECRC can restore a cursor saved above a region set later.
    let mut g = Grid::new(80, 24);
    feed(&mut g, "\x1b[?6h\x1b[2H\x1b7\x1b[5;10r\x1b8\x1b[6n");
    assert!(g.cur.row < g.scroll_top);
    assert_eq!(g.response, b"\x1b[1;1R");
}

#[test]
fn osc_title_keeps_semicolons() {
    let mut g = Grid::new(80, 24);
    feed(&mut g, "\x1b]0;make; make test\x07");
    assert_eq!(g.title, "make; make test");
    assert!(std::mem::take(&mut g.title_changed));

    feed(&mut g, "\x1b]2;  a;;b;  \x1b\\");
    assert_eq!(g.title, "a;;b;", "empty parts kept, outer whitespace trimmed");
    assert!(std::mem::take(&mut g.title_changed));

    feed(&mut g, "\x1b]2;a;;b;\x07");
    assert!(!g.title_changed, "same title is not reported again");

    // Blank or invalid UTF-8 titles are still ignored.
    feed(&mut g, "\x1b]0;   \x07");
    assert_eq!(g.title, "a;;b;");
    feed_fast(&mut g, b"\x1b]0;ok;\xff\x07");
    assert_eq!(g.title, "a;;b;");
}

#[test]
fn full_reset_empties_scrollback_instead_of_blanking_it() {
    let mut g = Grid::new(80, 24);
    for i in 0..3000 {
        feed(&mut g, &format!("line {i}\r\n"));
    }
    g.scroll_display(10);
    assert!(g.history > 0 && g.display_offset > 0);

    feed(&mut g, "\x1bc");
    // The pages are released, so any history left behind would read as blank lines.
    assert_eq!(g.history, 0);
    assert_eq!(g.display_offset, 0);
    g.scroll_display(10);
    assert_eq!(g.display_offset, 0, "nothing to scroll back to after RIS");
}

/// The lock is held while output is parsed: a flood of clears must not give
/// the same pages back to the system each time.
#[test]
fn repeated_scrollback_clears_release_its_pages_once() {
    for clear in ["\x1b[3J", "\x1bc", "\n\x1b[3J"] {
        for batched in [false, true] {
            let feed = |g: &mut Grid, s: &str| if batched { feed_fast(g, s.as_bytes()) } else { feed(g, s) };
            let mut g = Grid::new(80, 24);
            let output = "line\r\n".repeat(3000);
            feed(&mut g, &output);
            feed(&mut g, &clear.repeat(200));
            assert_eq!(g.page_releases, 1, "{clear:?}");
            assert!(g.history <= 1);
            // As much output again is worth another release.
            feed(&mut g, &output);
            feed(&mut g, &clear.repeat(2));
            assert_eq!(g.page_releases, 2, "{clear:?}");
            // A resize lays the rows out anew.
            g.resize(70, 24);
            feed(&mut g, clear);
            assert_eq!(g.page_releases, 3, "{clear:?} after a resize");
        }
    }
}

/// A reset leaves no text, so it need not look for links in the scrollback.
#[test]
fn a_reset_reads_no_scrollback() {
    let mut g = Grid::new(80, 24);
    let link = "\x1b]8;;https://a.test\x1b\\link\x1b]8;;\x1b\\\r\n";
    feed(&mut g, &link.repeat(3000));
    let ((), cost) = crate::test_cost::measure(|| feed(&mut g, "\x1bc"));
    assert!(cost <= 24 * 80, "{cost} cells read");
    assert_eq!(g.extras.len(), 1);
    let ((), cost) = crate::test_cost::measure(|| feed(&mut g, &"\x1bc".repeat(100)));
    assert_eq!(cost, 0, "there is nothing left to look for");
}

#[test]
fn clear_screen_and_history_trims_extras() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\r\n");
    assert!(g.extras.len() > 1, "extra slot allocated for hyperlink");

    g.clear_screen_and_history();
    assert_eq!(g.extras.len(), 1, "extras trimmed to [None] on clear_screen_and_history");

    feed(&mut g, "\x1b]8;;https://another.org\x1b\\link2\x1b]8;;\x1b\\\r\n");
    assert!(g.extras.len() > 1);

    g.full_reset();
    assert_eq!(g.extras.len(), 1, "extras trimmed on full_reset");
}

#[test]
fn clear_screen_and_history_prunes_images() {
    let mut g = Grid::new(20, 5);
    let id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.graphics.place(crate::terminal::graphics::Placement {
        image_id: id,
        placement_id: 1,
        line: 0,
        col: 0,
        cols: 2,
        rows: 2,
        src: [0, 0, 10, 10],
        z: 0,
        alt: false,
        fit: false,
    });
    assert!(g.graphics.image(id).is_some());
    assert_eq!(g.graphics.placements.len(), 1);

    g.clear_screen_and_history();
    assert!(g.graphics.placements.is_empty(), "placements cleared");
    assert!(g.graphics.image(id).is_none(), "auto-assigned image freed");
}

#[test]
fn clear_screen_and_history_prunes_virtual_placements() {
    let mut g = Grid::new(20, 5);
    let id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.graphics.virtuals.push(crate::terminal::graphics::VirtualPlacement {
        image_id: id,
        placement_id: 1,
        cols: 2,
        rows: 2,
        z: 0,
        alt: false,
    });
    assert_eq!(g.graphics.virtuals.len(), 1);
    assert!(g.graphics.image(id).is_some());

    g.clear_screen_and_history();
    assert!(g.graphics.virtuals.is_empty(), "virtuals cleared");
    assert!(g.graphics.image(id).is_none(), "auto-assigned image freed after virtual cleared");
}

#[test]
fn alt_screen_exit_prunes_virtual_placements_and_frees_auto_ids() {
    let mut g = Grid::new(20, 5);
    let main_id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.graphics.virtuals.push(crate::terminal::graphics::VirtualPlacement {
        image_id: main_id,
        placement_id: 1,
        cols: 2,
        rows: 2,
        z: 0,
        alt: false,
    });

    // Switch to alternate screen
    g.set_alt(true, false);
    let alt_id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.place_virtual(alt_id, 3, 3, 0, 2);
    assert_eq!(g.graphics.virtuals.len(), 2);
    assert!(g.graphics.image(main_id).is_some());
    assert!(g.graphics.image(alt_id).is_some());

    // Exit alternate screen
    g.set_alt(false, false);
    assert_eq!(g.graphics.virtuals.len(), 1, "alt virtual placement pruned");
    assert_eq!(g.graphics.virtuals[0].image_id, main_id, "main virtual placement preserved");
    assert!(g.graphics.image(main_id).is_some(), "main image retained");
    assert!(g.graphics.image(alt_id).is_none(), "alt auto-id image freed");
}

#[test]
fn clear_history_trims_scrollback_extras_and_reclaims_slots() {
    let mut g = Grid::new(20, 3);
    feed(&mut g, "\x1b]8;;http://scrollback.test\x07link\x1b]8;;\x07\n\n\n\n");
    assert!(g.history > 0);
    assert!(g.extras.len() > 1);
    assert!(g.extras[1].is_some());

    // clear_history should discard the scrollback rows and free unreferenced extras
    g.clear_history();
    assert_eq!(g.history, 0);
    assert_eq!(g.extras.len(), 1, "trailing unused extras trimmed on clear_history");
}

#[test]
fn unclosed_apc_stream_cleans_up_on_reset_and_clear() {
    let mut g = Grid::new(20, 3);
    let mut parser = vte::Parser::new();
    // Send start of APC: ESC _
    g.feed_byte(&mut parser, 0x1b);
    g.feed_byte(&mut parser, b'_');
    for &b in b"m=1;a=t;payload" {
        g.feed_byte(&mut parser, b);
    }
    assert_eq!(g.apc_state, 2);
    assert!(!g.apc_buf.is_empty());
    assert!(g.apc_start.is_some());

    g.clear_screen_and_history();
    assert_eq!((g.apc_state, g.apc_discard), (2, true));
    assert!(g.apc_buf.is_empty());
    assert!(g.apc_start.is_none());

    // Test full reset clears APC too
    g.feed_byte(&mut parser, 0x1b);
    g.feed_byte(&mut parser, b'_');
    g.feed_byte(&mut parser, b'x');
    assert_eq!(g.apc_state, 2);
    g.full_reset();
    assert_eq!(g.apc_state, 0);
    assert!(g.apc_buf.is_empty());
    assert!(g.apc_start.is_none());
}

/// The chunks of an image upload that stopped between two of them are freed by
/// Cmd+K and by a reset, and what comes after is not taken for its rest.
#[test]
fn an_unfinished_image_upload_is_freed_on_reset_and_clear() {
    for (name, clear) in [("clear", Grid::clear_screen_and_history as fn(&mut Grid)), ("reset", |g| feed(g, "\x1bc"))] {
        let mut g = Grid::new(20, 3);
        feed(&mut g, "\x1b_Ga=T,i=7,f=24,s=1,v=1,m=1;/w\x1b\\");
        assert!(g.graphics.age_transfer(std::time::Duration::ZERO), "{name}: upload in progress");
        clear(&mut g);
        assert!(!g.graphics.age_transfer(std::time::Duration::ZERO), "{name}: its chunks are kept");
        feed(&mut g, "\x1b_Gm=0;AA\x1b\\");
        assert!(g.graphics.image(7).is_none() && g.graphics.placements.is_empty(), "{name}");
    }
}

#[test]
fn dcs_stream_cleans_up_on_reset_and_clear() {
    let mut g = Grid::new(20, 3);
    feed(&mut g, "\x1bP$q\"p");
    assert!(g.dcs.is_some());
    assert!(!g.dcs_buf.is_empty());

    g.clear_screen_and_history();
    assert!(g.dcs.is_none());
    assert!(g.dcs_buf.is_empty());
    assert!(g.dcs_start.is_none());
}

#[test]
fn scrollback_eviction_prunes_dead_virtual_placements() {
    let mut g = Grid::new(20, 2);
    g.scrollback = 2;
    g.cap = 4;
    g.cells.truncate(4 * 20);
    // Insert auto-id image
    let id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    assert!(id >= (1 << 24));
    g.place_virtual(id, 2, 1, 0, 0);
    let d = |i: usize| char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[i]).unwrap();
    let msb = (id >> 24) as usize;
    let r = ((id >> 16) & 0xFF) as u8;
    let g_col = ((id >> 8) & 0xFF) as u8;
    let b = (id & 0xFF) as u8;
    feed(&mut g, &format!("\x1b[38;2;{r};{g_col};{b}m\u{10EEEE}{}{}{}\x1b[0m", d(0), d(0), d(msb)));
    assert_eq!(g.graphics.virtuals.len(), 1);
    assert!(g.graphics.image(id).is_some());

    // Scroll lines:
    // row 0: placeholder
    // \n: row 1
    // \n: scroll 1 (history = 1)
    // \n: scroll 2 (history = 2, scrollback is now full)
    feed(&mut g, "\n\n\n");
    assert_eq!(g.history, 2);
    assert_eq!(g.graphics.virtuals.len(), 1);
    assert!(g.graphics.image(id).is_some());

    // Scroll 1 more line: scrollback limit is 2, so the oldest row (holding placeholder) is evicted!
    feed(&mut g, "\n");
    assert_eq!(g.graphics.virtuals.len(), 0, "dead virtual placement pruned after row evicted");
    assert!(g.graphics.image(id).is_none(), "auto-id image freed when virtual placement dies");
}

#[test]
fn clear_history_prunes_scrollback_only_virtual_placements() {
    let mut g = Grid::new(20, 2);
    let id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.place_virtual(id, 2, 1, 0, 0);
    let d = |i: usize| char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[i]).unwrap();
    let msb = (id >> 24) as usize;
    let r = ((id >> 16) & 0xFF) as u8;
    let g_col = ((id >> 8) & 0xFF) as u8;
    let b = (id & 0xFF) as u8;
    feed(&mut g, &format!("\x1b[38;2;{r};{g_col};{b}m\u{10EEEE}{}{}{}\x1b[0m\r\n\r\n\r\n", d(0), d(0), d(msb)));
    assert!(g.history > 0);
    assert_eq!(g.graphics.virtuals.len(), 1);
    assert!(g.graphics.image(id).is_some());

    g.clear_history();
    assert_eq!(g.graphics.virtuals.len(), 0, "virtual placement pruned on clear_history");
    assert!(g.graphics.image(id).is_none(), "auto-id image freed on clear_history");
}

#[test]
fn alt_screen_linefeed_scroll_prunes_stale_placements() {
    let mut g = Grid::new(20, 4);
    g.set_alt(true, false);
    assert!(g.alt_active);

    // Insert auto-id image and place it on row 0 covering 2 rows
    let id = g.graphics.insert(0, 20, 40, vec![0; 20 * 40 * 4]);
    g.place_image(id, [0, 0, 20, 40], 2, 2, 0, 1, true, false);
    assert_eq!(g.graphics.placements.len(), 1);
    assert_eq!(g.graphics.placements[0].rows, 2);
    assert_eq!(g.graphics.placements[0].line, g.lines_pushed);

    // Scroll up by 1 line on the alternate screen (rows 0..=3)
    g.scroll_up_in(0, 3, 1, true);
    assert_eq!(g.graphics.placements.len(), 1);
    assert_eq!(g.graphics.placements[0].rows, 1, "top row clipped");
    assert_eq!(g.graphics.placements[0].line, g.lines_pushed);
    assert!(g.graphics.image(id).is_some());

    // Scroll up by 1 more line: placement completely scrolled off top of alt screen
    g.scroll_up_in(0, 3, 1, true);
    assert!(g.graphics.placements.is_empty(), "placement pruned after scrolling off alt screen");
    assert!(g.graphics.image(id).is_none(), "auto-id image freed after placement pruned");
}

/// Images go where their text rows go when a region scrolls or lines are
/// inserted and deleted, on either screen.
#[test]
fn images_follow_their_rows_in_region_scrolls_and_line_edits() {
    // A 1x8 pixel image, four rows tall, at screen row 2 of 8. Each case: the
    // rows left as (screen row, rows, first pixel row, pixel rows).
    type Parts = &'static [(isize, usize, u32, u32)];
    let cases: [(&str, &str, Parts); 10] = [
        ("region scrolls up", "\x1b[2;7r\x1b[7;1H\n", &[(1, 4, 0, 8)]),
        ("clipped at its top", "\x1b[2;7r\x1b[7;1H\n\n\n", &[(1, 2, 4, 4)]),
        ("gone past its top", "\x1b[2;7r\x1b[5S", &[]),
        ("region scrolls down", "\x1b[2;7r\x1b[2;1H\x1bM", &[(3, 4, 0, 8)]),
        ("clipped at its bottom", "\x1b[2;7r\x1b[3T", &[(5, 2, 0, 4)]),
        ("lines inserted above", "\x1b[1;1H\x1b[2L", &[(4, 4, 0, 8)]),
        ("lines deleted above", "\x1b[2;1H\x1b[M", &[(1, 4, 0, 8)]),
        ("lines inserted in it", "\x1b[4;1H\x1b[2L", &[(5, 3, 2, 6), (2, 1, 0, 2)]),
        ("lines deleted in it", "\x1b[4;1H\x1b[M", &[(3, 2, 4, 4), (2, 1, 0, 2)]),
        ("lines edited below", "\x1b[7;1H\x1b[L\x1b[M\x1b[7;8r\x1b[8;1H\n\x1b[7;1H\x1bM", &[(2, 4, 0, 8)]),
    ];
    for (name, edit, want) in cases {
        for screen in ["", "\x1b[?1049h"] {
            let mut g = Grid::new(10, 8);
            feed(&mut g, &format!("{screen}\x1b[3;1H"));
            let id = g.graphics.insert(0, 1, 8, vec![0; 32]);
            g.place_image(id, [0; 4], 1, 4, 0, 0, true, false);
            feed(&mut g, edit);
            let top = g.lines_pushed as isize;
            let parts: Vec<_> = g.graphics.placements.iter().map(|p| (p.line as isize - top, p.rows, p.src[1], p.src[3])).collect();
            assert_eq!(parts, want, "{name} {screen:?}");
            assert_eq!(g.graphics.image(id).is_some(), !want.is_empty(), "{name} {screen:?}: image data");
        }
    }
}

/// The part of an image that is in the scrollback stays there.
#[test]
fn line_edits_on_the_screen_leave_the_scrollback_part_of_an_image() {
    for (edit, want) in [("\x1b[1;1H\x1b[M", [(0, 1, 4, 2), (-1, 1, 0, 2)]), ("\x1b[1;1H\x1bM", [(1, 2, 2, 4), (-1, 1, 0, 2)])] {
        let mut g = Grid::new(10, 4);
        let id = g.graphics.insert(0, 1, 6, vec![0; 24]);
        g.place_image(id, [0; 4], 1, 3, 0, 0, true, false);
        feed(&mut g, &format!("\x1b[4;1H\n{edit}"));
        let top = g.lines_pushed as isize;
        let parts: Vec<_> = g.graphics.placements.iter().map(|p| (p.line as isize - top, p.rows, p.src[1], p.src[3])).collect();
        assert_eq!(parts, want, "{edit:?}");
    }
}

#[test]
fn test_bidi_order_no_false_trigger_on_clusters_and_placeholders() {
    let mut g = Grid::new(30, 4);
    let mut chars = Vec::new();
    let mut levels = Vec::new();
    let mut order = Vec::new();

    // 1. Plain ASCII with grapheme cluster (e + combining acute accent)
    feed(&mut g, "hello e\u{301} world\r\n");
    let has_bidi = g.bidi_order(0, &mut chars, &mut levels, &mut order);
    assert!(!has_bidi, "ASCII with grapheme cluster must not trigger BiDi order");

    // 2. Wide emoji cluster (heart with VS16)
    feed(&mut g, "emoji \u{2764}\u{fe0f} test\r\n");
    let has_bidi = g.bidi_order(1, &mut chars, &mut levels, &mut order);
    assert!(!has_bidi, "emoji cluster must not trigger BiDi order");

    // 3. Image placeholder cell
    let id = g.graphics.insert(0, 10, 10, vec![0; 400]);
    g.place_virtual(id, 2, 1, 0, 0);
    let d = |i: usize| char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[i]).unwrap();
    let msb = (id >> 24) as usize;
    let r = ((id >> 16) & 0xFF) as u8;
    let g_col = ((id >> 8) & 0xFF) as u8;
    let b = (id & 0xFF) as u8;
    feed(&mut g, &format!("\x1b[38;2;{r};{g_col};{b}m\u{10EEEE}{}{}{}\x1b[0m\r\n", d(0), d(0), d(msb)));
    let has_bidi = g.bidi_order(2, &mut chars, &mut levels, &mut order);
    assert!(!has_bidi, "image placeholder must not trigger BiDi order");

    // 4. Real RTL Hebrew text MUST trigger BiDi
    feed(&mut g, "english \u{05E9}\u{05DC}\u{05D5}\u{05DD} hebrew");
    let has_bidi = g.bidi_order(3, &mut chars, &mut levels, &mut order);
    assert!(has_bidi, "Hebrew text MUST trigger BiDi order");
    assert!(!order.is_empty(), "order map must be generated for BiDi row");
}

#[test]
fn test_saturated_extras_performance_and_reclamation() {
    let mut g = Grid::new(80, 24);
    let t0 = std::time::Instant::now();
    // Feed 1000 distinct hyperlinks into the grid (exceeds 255 capacity)
    for i in 0..1000 {
        feed(&mut g, &format!("\x1b]8;;https://example.com/item/{i}\x1b\\item_{i}\x1b]8;;\x1b\\\r\n"));
    }
    let dur = t0.elapsed();
    assert!(dur < std::time::Duration::from_millis(500), "1000 hyperlinks must not freeze (took {:?})", dur);
    assert!(g.extras.len() <= 256, "extras table must not exceed 256 entries");

    // 2. Test reclamation with scrollback eviction
    let mut g2 = Grid::new(40, 2);
    g2.scrollback = 2;
    g2.cap = 4;
    for i in 0..500 {
        feed(&mut g2, &format!("\x1b]8;;https://reclaim.test/{i}\x1b\\link_{i}\x1b]8;;\x1b\\\r\n"));
    }
    assert!(g2.extras.len() <= 256);
    let link = g2.find_hyperlink_at(0, 0, None).expect("link on row 0 should be found");
    assert!(link.url.starts_with("https://reclaim.test/"));
}

/// 128 KB Kitty APC and Sixel DCS strings end at their ST and leave the
/// parser printing text again. Their speed is checked by `+bench-stress`
/// (release build, `src/bench.rs`), not here: a wall-clock bound in a
/// debug test failed under load.
#[test]
fn test_kitty_apc_and_sixel_stream_ingestion() {
    let mut g = Grid::new(80, 24);
    // One parser for every stream, so a string that never ended would
    // swallow the text after it.
    let mut parser = vte::Parser::new();
    let mut feed_bytes = |g: &mut Grid, bytes: &[u8]| {
        for &b in bytes {
            g.feed_byte(&mut parser, b);
        }
    };

    // 1. Kitty APC stream: 128KB chunk
    let mut apc_data = Vec::with_capacity(128 * 1024 + 16);
    apc_data.extend_from_slice(b"\x1b_Gf=32,s=100,v=100,m=1;");
    apc_data.resize(128 * 1024, b'A');
    apc_data.extend_from_slice(b"\x1b\\");
    feed_bytes(&mut g, &apc_data);
    feed_bytes(&mut g, b"X");
    assert_eq!(line(&g, 0), "X", "text after the APC string prints, the payload does not");

    // 2. Sixel DCS stream: 128KB chunk
    let mut sixel_data = Vec::with_capacity(128 * 1024 + 16);
    sixel_data.extend_from_slice(b"\x1bPq\"1;1;100;100#0;2;0;0;0");
    sixel_data.resize(128 * 1024, b'~');
    sixel_data.extend_from_slice(b"\x1b\\");
    feed_bytes(&mut g, &sixel_data);
    // About 131,000 sixels in one band: wider than `MAX_SIDE`, so refused.
    assert!(g.graphics.placements.is_empty(), "an image wider than MAX_SIDE is not placed");
    let (row, col) = (g.cur.row, g.cur.col);
    feed_bytes(&mut g, b"Y");
    assert_eq!(g.cell_char(&g.display_row(row)[col]), 'Y', "text after the Sixel string prints at the cursor");
}

#[test]
fn test_saturated_extras_reclamation_on_alt_screen_and_edits() {
    let mut g = Grid::new(80, 24);
    // Fill 255 extras
    for i in 1..=255 {
        feed(&mut g, &format!("\x1b]8;;https://example.com/item/{i}\x1b\\x\x1b]8;;\x1b\\"));
    }
    assert_eq!(g.extras.len(), 256);

    // Overwrite cell (0, 0) with a wide character replacing the extra
    feed(&mut g, "\x1b[1;1H\u{4E16}\x1b[0m");
    assert!(g.extras_dirty, "extras_dirty must be marked on cell overwrite");

    // Now feed a brand new URL; it should reclaim the freed slot
    feed(&mut g, "\x1b[1;10H\x1b]8;;https://example.com/new_item\x1b\\NEW\x1b]8;;\x1b\\");
    assert!(g.extras.len() <= 256);
    let link = g.find_hyperlink_at(0, 10, None).expect("new link must be interned into reclaimed slot");
    assert_eq!(&*link.url, "https://example.com/new_item");

    // Test alt-screen exit reclamation
    feed(&mut g, "\x1b[?1049h"); // enter alt
    assert!(g.alt_active);
    feed(&mut g, "\x1b[?1049l"); // exit alt
    assert!(!g.alt_active);

    // Test character deletion (DCH) and insertion (ICH)
    feed(&mut g, "\x1b[1;10H\x1b[1P"); // delete character with link
    assert!(g.extras_dirty, "extras_dirty must be set after DCH");
}

#[test]
fn test_osc104_color_swap_aliasing_and_batched_reset() {
    let mut g = Grid::new(80, 24);
    let p1 = palette(1) & !0xFF;
    let p2 = palette(2) & !0xFF;

    // Override palette index 1 with palette(2)'s RGB and index 2 with palette(1)'s RGB (color swap!)
    feed(
        &mut g,
        &format!(
            "\x1b]4;1;rgb:{:02x}/{:02x}/{:02x}\x1b\\\x1b]4;2;rgb:{:02x}/{:02x}/{:02x}\x1b\\",
            (p2 >> 24) & 0xFF,
            (p2 >> 16) & 0xFF,
            (p2 >> 8) & 0xFF,
            (p1 >> 24) & 0xFF,
            (p1 >> 16) & 0xFF,
            (p1 >> 8) & 0xFF
        ),
    );

    // Write cell (0,0) with index 1 (currently p2) and cell (0,1) with index 2 (currently p1)
    feed(&mut g, "\x1b[31mA\x1b[32mB\x1b[0m");
    assert_eq!(g.display_row(0)[0].fg & !0xFF, p2);
    assert_eq!(g.display_row(0)[1].fg & !0xFF, p1);

    // Now send OSC 104 (full palette reset).
    // Cell (0,0) must revert to p1 and cell (0,1) must revert to p2 without aliasing both to p2!
    feed(&mut g, "\x1b]104\x1b\\");
    assert_eq!(
        g.display_row(0)[0].fg & !0xFF,
        p1,
        "cell(0,0) with swapped palette 1 must reset to p1, not alias to p2"
    );
    assert_eq!(
        g.display_row(0)[1].fg & !0xFF,
        p2,
        "cell(0,1) with swapped palette 2 must reset to p2"
    );
}

fn populated_cluster_history() -> Grid {
    let mut g = Grid::new(80, 50);
    // Keep this benchmark independent of process-global config tests.
    g.scrollback = 5000;
    let mut parser = vte::Parser::new();
    for i in 0..5200 {
        let base = char::from_u32(0x4e00 + i % 5000).unwrap();
        for b in format!("{base}\u{301}\r\n").bytes() { g.feed_byte(&mut parser, b); }
    }
    assert_eq!(g.history, 5000);
    g.gc_clusters();
    assert!(g.clusters.texts.len() >= 4096);
    g
}

#[test]
fn cluster_eviction_gc_is_amortized_and_preserves_live_text() {
    let mut g = populated_cluster_history();
    let start_count = g.clusters.texts.len();
    let start_evictions = g.clusters.evictions;
    let allocations = crate::test_alloc::allocations(|| {
        for _ in 0..200 { g.scroll_up_in(0, g.rows - 1, 1, true); }
    });
    assert_eq!(allocations, 0, "scrolling must not allocate a mark vector per row");
    assert_eq!(g.clusters.texts.len(), start_count, "no collection during a small eviction batch");
    assert_eq!(g.clusters.evictions, start_evictions + 200);
    // Finish a full eviction interval. GC must reclaim dead clusters and
    // remap the surviving cells, even after wrapping the ring.
    for _ in 0..4800 { g.scroll_up_in(0, g.rows - 1, 1, true); }
    assert!(g.clusters.texts.len() < start_count);
    assert_eq!(g.clusters.evictions, 0);
    for i in 0..50 {
        let row = (g.top + g.cap - g.history + i) % g.cap;
        let cp = g.cells[row * g.cols].codepoint;
        let base = char::from_u32((0x4e00 + (5151 + i) % 5000) as u32).unwrap();
        if i < 49 { assert_eq!(g.cluster(cp), Some(format!("{base}\u{301}").as_str())); }
    }
    let marks = g.clusters.marks.as_ptr();
    g.gc_clusters();
    assert_eq!(g.clusters.marks.as_ptr(), marks, "mark storage is reused");
}

#[test]
#[ignore = "manual performance measurement"]
fn benchmark_cluster_scrollback_eviction() {
    let mut g = populated_cluster_history();
    let start = std::time::Instant::now();
    for _ in 0..200 { g.scroll_up_in(0, g.rows - 1, 1, true); }
    let amortized = start.elapsed();
    let mut legacy = populated_cluster_history();
    let start = std::time::Instant::now();
    for _ in 0..200 {
        legacy.scroll_up_in(0, legacy.rows - 1, 1, true);
        legacy.gc_clusters();
    }
    eprintln!("Cluster history, 200 evictions: amortized {amortized:?}; full GC per row {:?}", start.elapsed());
}

#[test]
fn test_grapheme_cluster_gc_on_clear_history_and_eviction() {
    let mut g = Grid::new(40, 4);
    // Feed multi-mark clusters into history rows (base + 2 combining marks won't NFC-precompose into 1 char)
    for i in 0..20 {
        let mark1 = char::from_u32(0x0300 + (i % 16)).unwrap();
        let mark2 = char::from_u32(0x0310 + (i % 16)).unwrap();
        feed(&mut g, &format!("a{mark1}{mark2}_{i}\r\n"));
    }
    assert!(g.clusters.texts.len() >= 10, "clusters should be populated (got {})", g.clusters.texts.len());

    // Write a distinct active cluster on the current screen row
    feed(&mut g, "z\u{0308}\u{0304}");
    let active_row = g.cur.row;
    let cp_before = g.display_row(active_row)[0].codepoint;
    assert_ne!(cp_before & CLUSTER_FLAG, 0, "active cell must be a cluster");
    assert_eq!(g.cluster(cp_before), Some("z\u{0308}\u{0304}"));

    // Clear history -> triggers gc_clusters()
    g.clear_history();
    assert!(
        g.clusters.texts.len() <= 4,
        "unreferenced history clusters must be garbage-collected (remaining: {})",
        g.clusters.texts.len()
    );
    let cp_after = g.display_row(active_row)[0].codepoint;
    assert_ne!(cp_after & CLUSTER_FLAG, 0);
    assert_eq!(
        g.cluster(cp_after),
        Some("z\u{0308}\u{0304}"),
        "active cluster ID must be remapped and preserve its text after GC"
    );

    // Verify new clusters can still be interned and looked up accurately
    feed(&mut g, "q\u{0301}\u{0327}");
    let cp_new = g.display_row(active_row)[1].codepoint;
    assert_eq!(g.cluster(cp_new), Some("q\u{0301}\u{0327}"));
}

#[test]
fn test_hyperlink_candidate_lock_free_resolution() {
    let mut g = Grid::new(80, 24);
    feed(&mut g, "Check ./Cargo.toml and https://example.com/docs here\r\n");

    // Candidate for implicit path ("./Cargo.toml") extracted without filesystem I/O
    let cand_path = g
        .find_hyperlink_candidate_at(0, 8)
        .expect("should extract implicit path candidate");
    let resolved_path = cand_path
        .resolve(Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))))
        .expect("./Cargo.toml should resolve against CARGO_MANIFEST_DIR");
    assert!(resolved_path.is_path);
    assert_eq!(&*resolved_path.url, "./Cargo.toml");

    // Candidate for explicit URL ("https://example.com/docs")
    let cand_url = g
        .find_hyperlink_candidate_at(0, 28)
        .expect("should extract URL candidate");
    let resolved_url = cand_url.resolve(None).expect("URL should resolve without CWD");
    assert_eq!(&*resolved_url.url, "https://example.com/docs");
}

#[test]
fn explicit_high_image_id_survives_grid_scroll_pruning() {
    let mut g = Grid::new(80, 24);
    let mut parser = vte::Parser::new();

    // 1. Display image 1
    let place_cmd = b"\x1b_Ga=T,f=24,s=1,v=1,i=1;/wAAAAD/\x1b\\";
    for &b in place_cmd {
        g.feed_byte(&mut parser, b);
    }
    assert!(g.graphics.image(1).is_some());

    // 2. Transmit explicit image 16777216 (boundary 1 << 24) without placing it
    let explicit_id = 16777216u32;
    let transmit_cmd = format!("\x1b_Ga=t,f=24,s=1,v=1,i={explicit_id};/wAAAAD/\x1b\\");
    for b in transmit_cmd.bytes() {
        g.feed_byte(&mut parser, b);
    }
    assert!(
        g.graphics.image(explicit_id).is_some(),
        "explicit image must exist before scrolling"
    );

    // 3. Move cursor to row 24 and newline to trigger scroll at bottom of screen
    let scroll_cmd = b"\x1b[24;1H\r\n";
    for &b in scroll_cmd {
        g.feed_byte(&mut parser, b);
    }

    // 4. Assert explicit image still exists after scrolling!
    assert!(
        g.graphics.image(explicit_id).is_some(),
        "explicit image after scrolling must remain intact"
    );
}

fn full_live_cluster_table() -> Grid {
    let mut g = Grid::new(256, MAX_CLUSTERS / 256);
    for id in 0..MAX_CLUSTERS {
        let text = format!("q\u{301}{id}");
        assert_eq!(g.intern_cluster(&text), Some(id as u32));
        g.cells[id].codepoint = CLUSTER_FLAG | id as u32;
    }
    g
}

#[test]
fn full_cluster_table_bounds_collection_retries() {
    let mut g = full_live_cluster_table();
    assert_eq!(g.intern_cluster("missing"), None);
    // GC resets this existing counter: a deterministic witness of rescanning.
    g.clusters.evictions = 1;
    let allocations = crate::test_alloc::allocations(|| {
        for _ in 0..1000 {
            assert_eq!(g.intern_cluster("missing"), None);
            assert_eq!(g.intern_cluster("q\u{301}0"), Some(0));
        }
    });
    assert_eq!(g.clusters.evictions, 1, "misses must not rescan live cells");
    assert_eq!(allocations, 0);
}

#[test]
fn full_cluster_table_recovers_after_reference_changes() {
    for change in ["overwrite", "ascii_batch", "insert", "delete", "delete_line", "history", "erase", "reset", "resize", "alternate"] {
        let mut g = full_live_cluster_table();
        if change == "alternate" {
            g.set_alt(true, true);
            g.alt.copy_from_slice(&g.cells[..MAX_CLUSTERS]);
            g.cells.fill(Cell::default());
        }
        if change == "history" { g.scroll_up_in(0, g.rows - 1, 1, true); }
        assert_eq!(g.intern_cluster("missing"), None);
        match change {
            "overwrite" => feed(&mut g, "x"),
            "ascii_batch" => {
                feed(&mut g, "\x1b[H");
                let mut parser = vte::Parser::new();
                assert_eq!(g.feed_bytes(&mut parser, b"ABCD"), 4);
            }
            "insert" => feed(&mut g, "\x1b[@"),
            "delete" => feed(&mut g, "\x1b[P"),
            "delete_line" => feed(&mut g, "\x1b[M"),
            "history" => feed(&mut g, "\x1b[3J"),
            "erase" => feed(&mut g, "\x1b[2K"),
            "reset" => g.full_reset(),
            "resize" => { g.scrollback = 0; g.resize(256, 1); }
            "alternate" => g.set_alt(false, true),
            _ => unreachable!(),
        }
        let mut recovered = None;
        for _ in 0..=2 * MAX_CLUSTERS {
            recovered = g.intern_cluster("recovered");
            if recovered.is_some() { break; }
        }
        let id = recovered.unwrap_or_else(|| panic!("capacity must recover after {change}"));
        assert_eq!(g.cluster(CLUSTER_FLAG | id), Some("recovered"));
        if change == "overwrite" || change == "erase" {
            assert_eq!(g.cluster(g.cells[256].codepoint), Some("q\u{301}256"));
        }
    }
}

#[test]
#[ignore = "manual performance measurement"]
fn benchmark_full_cluster_table() {
    let mut g = full_live_cluster_table();
    let start = std::time::Instant::now();
    for _ in 0..1000 { assert_eq!(std::hint::black_box(g.intern_cluster("missing")), None); }
    eprintln!("Full table, 1000 misses: {:?}", start.elapsed());
}

#[test]
fn full_cluster_table_bounds_retries_after_small_reclamation() {
    let mut g = full_live_cluster_table();
    g.cells[0] = Cell::default();
    assert!(g.intern_cluster("replacement").is_some());
    g.clusters.evictions = 1;
    for _ in 0..1000 { assert_eq!(g.intern_cluster("another"), None); }
    assert_eq!(g.clusters.evictions, 1, "small reclamations must also amortize scans");
    assert_eq!(g.cluster(g.cells[1].codepoint), Some("q\u{301}1"));
}

#[test]
#[ignore = "manual performance measurement"]
fn benchmark_full_cluster_parser() {
    fn cluster(i: usize) -> String {
        let base = char::from_u32(0x4e00 + (i % 20000) as u32).unwrap();
        let mark = char::from_u32(0x300 + (i / 20000) as u32).unwrap();
        format!("{base}{mark}")
    }
    let mut g = Grid::new(80, 24);
    g.scrollback = 5000;
    let mut parser = vte::Parser::new();
    for i in 0..MAX_CLUSTERS {
        for b in cluster(i).bytes() { g.feed_byte(&mut parser, b); }
    }
    assert_eq!(g.cluster_count(), MAX_CLUSTERS);
    g.gc_clusters();
    assert_eq!(g.cluster_count(), MAX_CLUSTERS, "every ID is live");
    let input: String = (MAX_CLUSTERS..MAX_CLUSTERS + 1000).map(cluster).collect();
    let start = std::time::Instant::now();
    for b in input.bytes() { g.feed_byte(&mut parser, b); }
    eprintln!("Full table parser, 1000 clusters: {:?}", start.elapsed());
    let mut fresh = Grid::new(80, 24);
    let start = std::time::Instant::now();
    for b in input.bytes() { fresh.feed_byte(&mut parser, b); }
    eprintln!("Fresh table parser, 1000 clusters: {:?}", start.elapsed());
}

#[cfg(test)]
#[test]
fn sparse_snapshot_matches_dense_cell_oracle() {
    let mut grid = Grid::new(8, 4);
    let mut parser = vte::Parser::new();
    for input in ["", "ab ❤️e\u{301}日本x\r\n", "abcdefghijk\r\n", "\r\n\r\n", "\x1b[?1049h界❤️\r\n", "\x1b[?1049l", "بَ  x\r\n"] {
        parser.advance(&mut grid, input.as_bytes());
        for resize in [None, Some((1, 2)), Some((8, 4))] {
            if let Some((cols, rows)) = resize { grid.resize(cols, rows); }
            let sparse = grid.search_text();
            let dense = grid.dense_search_text();
            assert_eq!(sparse.text, dense.text);
            assert_eq!(sparse.rows, dense.rows);
            for pattern in [".", "[\\s\\S]", "\n", "❤️", "\u{fe0f}", "x", "b?", "e\u{301}", "jk", "界", "absent"] {
                let re = crate::terminal::regex_lite::Regex::new(pattern).unwrap();
                // Dense entries never carry the run bit, so both use the same matcher.
                assert_eq!(sparse.find(&re), dense.find(&re), "pattern={pattern:?} input={input:?}");
            }
        }
    }
    let mut a = Grid::new(4, 1);
    let mut b = Grid::new(1, 1);
    parser.advance(&mut a, "\x1b[?2027h❤️".as_bytes());
    let mut parser = vte::Parser::new();
    parser.advance(&mut b, "\x1b[?2027h❤️".as_bytes());
    b.resize(4, 1);
    let re = crate::terminal::regex_lite::Regex::new("❤️").unwrap();
    assert_eq!(a.search_text().text, b.search_text().text);
    assert_ne!(a.search_text().find(&re), b.search_text().find(&re));
}

#[test]
#[ignore = "measurement: run with --ignored --nocapture"]
fn benchmark_search_snapshot_dense_vs_sparse() {
    for (name, line) in [("dense", "x".repeat(160)), ("sparse", "x".repeat(20))] {
        let mut grid = Grid::new(160, 24);
        let mut parser = vte::Parser::new();
        let full = format!("{line}\r\n");
        for _ in 0..5024 { parser.advance(&mut grid, full.as_bytes()); }
        let bytes = |t: &crate::terminal::search::SearchText| t.text.capacity() + t.rows.capacity() * 16 + t.columns.capacity() * 24;
        let time = |f: &dyn Fn() -> crate::terminal::search::SearchText| { let t = std::time::Instant::now(); let r = f(); (t.elapsed(), bytes(&r)) };
        let (dense_t, dense_b) = time(&|| grid.dense_search_text());
        let (sparse_t, sparse_b) = time(&|| grid.search_text());
        eprintln!("{name}: dense {dense_t:?} {dense_b} B | sparse {sparse_t:?} {sparse_b} B");
    }
}

#[test]
#[ignore = "measurement: run with --release --ignored --nocapture"]
fn benchmark_find_keystroke_at_large_scrollback() {
    use crate::terminal::regex_lite::Regex;
    use crate::terminal::search::{Scan, SearchText};
    use std::time::{Duration, Instant};

    fn best_of_3<T>(mut f: impl FnMut() -> T) -> Duration {
        (0..3).map(|_| { let t = Instant::now(); std::hint::black_box(f()); t.elapsed() }).min().unwrap()
    }
    let retained = |t: &SearchText| t.text.capacity() + t.rows.capacity() * 16 + t.columns.capacity() * 24;
    let cols = 160;
    let lines = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, cols) + 100;
    let mut grid = Grid::new(cols, 50);
    let mut parser = vte::Parser::new();
    let mut fill = |grid: &mut Grid, from: usize, to: usize| {
        for i in from..to {
            let line = format!("Log line {i:06} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL path=/usr/lib/x86_64-linux-gnu/libfoo.so.{}\r\n", i % 1000, i % 7);
            parser.advance(grid, line.as_bytes());
        }
    };
    fill(&mut grid, 0, lines);
    eprintln!("scrollback lines: {lines}, limit {SCROLLBACK_BYTES_DEFAULT} B");
    eprintln!("fresh search_text:                {:?}", best_of_3(|| grid.search_text()));
    let mut snapshot = grid.search_text();
    eprintln!("retained (ASCII):                 {} B", retained(&snapshot));
    let mut idle = Duration::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        snapshot = grid.search_text_reusing(snapshot);
        idle = idle.min(t.elapsed());
    }
    eprintln!("reuse, no new output:             {idle:?}");
    let mut next = lines;
    let mut ten = Duration::MAX;
    for _ in 0..3 {
        fill(&mut grid, next, next + 10);
        next += 10;
        let t = Instant::now();
        snapshot = grid.search_text_reusing(snapshot);
        ten = ten.min(t.elapsed());
    }
    eprintln!("reuse, 10 new lines:              {ten:?}");
    for pattern in ["e", ".", "ERR_0042", "zzqx", "\\s"] {
        let re = Regex::new(pattern).unwrap();
        let path = match Scan::of(&re) {
            Scan::Lines => "line chunks",
            Scan::Chars => "char chunks",
            Scan::Full => "full scan",
        };
        eprintln!("find {pattern:<10} ({path}): {:?} -> {} matches", best_of_3(|| snapshot.find(&re)), snapshot.find(&re).len());
    }

    // Retention by content: full-width CJK (80 wide cells per row, no trailing
    // blanks) and narrow non-ASCII (every one of the 160 cells), the worst case.
    for (name, row) in [("full-width CJK", "日".repeat(80)), ("narrow non-ASCII", "ơ".repeat(160))] {
        let mut other = Grid::new(cols, 50);
        let line = format!("{row}\r\n");
        for _ in 0..lines {
            parser.advance(&mut other, line.as_bytes());
        }
        let snapshot = other.search_text();
        let bytes = retained(&snapshot);
        let mut bar = crate::terminal::search::SearchBar::new();
        bar.keep_snapshot(snapshot);
        eprintln!("retained ({name}): {bytes} B, kept by keep_snapshot: {}", bar.snapshot.is_some());
    }
    eprintln!("retained (ASCII) kept by keep_snapshot: {}", {
        let mut bar = crate::terminal::search::SearchBar::new();
        bar.keep_snapshot(grid.search_text());
        bar.snapshot.is_some()
    });
}

/// Find's live refresh once the scrollback is full and evicting: the snapshot
/// is reused and lines drop off its front. The scrollback limit is
/// process-global, so run it alone by name.
#[test]
#[ignore = "measurement: run alone with --release --ignored --nocapture"]
fn benchmark_find_reuse_after_eviction() {
    use crate::terminal::search::{DeadPrefix, SearchBar};
    use std::time::{Duration, Instant};

    let cols = 160;
    for limit in [10_000_000usize, 100_000_000] {
        for (name, ascii) in [("ascii", true), ("narrow non-ASCII", false)] {
            crate::terminal::grid::storage::set_scrollback_limit(Some(limit));
            let lines = lines_for_bytes(limit, cols) + 100;
            let mut grid = Grid::new(cols, 50);
            let mut parser = vte::Parser::new();
            let mut next = 0usize;
            let mut fill = |grid: &mut Grid, count: usize| {
                for _ in 0..count {
                    let line = if ascii {
                        format!("Log line {next:08} timestamp 2026-10-29 error_code=ERR_{:04} status=CRITICAL path=/usr/lib/x86_64-linux-gnu/libfoo.so.{}\r\n", next % 1000, next % 7)
                    } else {
                        format!("{}\r\n", "ơ".repeat(160))
                    };
                    next += 1;
                    parser.advance(grid, line.as_bytes());
                }
            };
            fill(&mut grid, lines);
            let mut bar = SearchBar::new();
            bar.open();
            bar.keep_snapshot(grid.search_text());
            let (mut copy_sum, mut copy_max) = (Duration::ZERO, Duration::ZERO);
            let (mut keep_sum, mut keep_max) = (Duration::ZERO, Duration::ZERO);
            let (mut compact_max, mut compactions) = (Duration::ZERO, 0u32);
            let mut kept_all = true;
            let refreshes = 200u32;
            // Past the 200 measured refreshes, keep going until one compaction
            // has run (bounded), so its cost shows up.
            let bound = 20_000u32;
            let mut done = 0u32;
            while done < refreshes || (kept_all && compactions == 0 && done < bound) {
                done += 1;
                fill(&mut grid, 10);
                let snap = bar.snapshot.take();
                let t = Instant::now();
                let text = match snap { Some(s) => grid.search_text_reusing(s), None => grid.search_text() };
                let copy = t.elapsed();
                let was_dead = text.dead != DeadPrefix::default();
                let t = Instant::now();
                bar.keep_snapshot(text);
                let keep = t.elapsed();
                kept_all &= bar.snapshot.is_some();
                let compacted = was_dead && bar.snapshot.as_ref().is_some_and(|t| t.dead == DeadPrefix::default());
                if compacted {
                    compactions += 1;
                    compact_max = compact_max.max(keep);
                } else {
                    keep_sum += keep;
                    keep_max = keep_max.max(keep);
                }
                copy_sum += copy;
                copy_max = copy_max.max(copy);
            }
            let refreshes = done;
            let retained = bar.snapshot.as_ref().map_or(0, |t| t.retained_bytes());
            eprintln!(
                "limit {limit} {name}: kept {} | lock-held copy mean {:?} max {:?} | keep_snapshot (non-compacting) mean {:?} max {:?} | compacting refreshes {compactions}, max {:?} | refreshes {refreshes} | retained {retained} B",
                if kept_all { "yes" } else { "no" }, copy_sum / refreshes, copy_max, keep_sum / (refreshes - compactions).max(1), keep_max, compact_max,
            );
            crate::terminal::grid::storage::set_scrollback_limit(None);
        }
    }
}

fn feed_fast(g: &mut Grid, bytes: &[u8]) {
    let mut parser = vte::Parser::new();
    let mut offset = 0;
    while offset < bytes.len() {
        offset += g.feed_bytes(&mut parser, &bytes[offset..]);
    }
}

#[test]
fn sgr_fast_path_keeps_parameters_after_the_sixteenth() {
    // 16 resets followed by bold: the 17th parameter must not be dropped.
    // A leading print puts the parser in ground state so the fast path runs.
    let seq = format!("a\x1b[{}1mx", "0;".repeat(16));
    let mut fast = Grid::new(4, 1);
    feed_fast(&mut fast, seq.as_bytes());
    let mut slow = Grid::new(4, 1);
    feed(&mut slow, &seq);
    assert_eq!(slow.display_row(0)[1].fg, FG_BOLD);
    assert_eq!(fast.display_row(0)[1].fg, slow.display_row(0)[1].fg);
}

#[test]
fn kitty_delete_on_alt_screen_keeps_main_screen_images() {
    let px = "AAAAAA==";
    let setup = |g: &mut Grid| {
        g.cell_px = (10, 20);
        feed(g, &format!("\x1b_Ga=T,f=32,s=1,v=1,i=7,q=2;{px}\x1b\\"));
        feed(g, "\x1b[?1049h");
        feed(g, "\x1b_Ga=p,i=7,q=2\x1b\\");
        feed(g, &format!("\x1b_Ga=T,f=32,s=1,v=1,i=8,q=2;{px}\x1b\\"));
        assert_eq!(g.graphics.placements.iter().filter(|p| !p.alt).count(), 1);
        assert_eq!(g.graphics.placements.iter().filter(|p| p.alt).count(), 2);
    };
    let main_only = |g: &Grid| g.graphics.placements.iter().all(|p| !p.alt && p.image_id == 7) && g.graphics.placements.len() == 1;

    for (delete, keeps_8) in [("d=a", true), ("d=A", false)] {
        let mut g = Grid::new(20, 5);
        setup(&mut g);
        feed(&mut g, &format!("\x1b_Ga=d,{delete},q=2\x1b\\"));
        assert!(main_only(&g), "{delete} on the alternate screen removed a main-screen placement");
        assert!(g.graphics.image(7).is_some(), "{delete} freed an image the main screen still shows");
        assert_eq!(g.graphics.image(8).is_some(), keeps_8, "{delete}: alt-only image 8");
    }

    for delete in ["d=i,i=7", "d=I,i=7"] {
        let mut g = Grid::new(20, 5);
        setup(&mut g);
        feed(&mut g, &format!("\x1b_Ga=d,{delete},q=2\x1b\\"));
        let left: Vec<(u32, bool)> = g.graphics.placements.iter().map(|p| (p.image_id, p.alt)).collect();
        assert_eq!(left, [(7, false), (8, true)], "{delete} on the alternate screen");
        assert!(g.graphics.image(7).is_some(), "{delete} freed an image the main screen still shows");
    }
}

#[test]
fn repeated_cluster_appends_stay_correct_after_the_table_is_reset() {
    let mut g = Grid::new(20, 3);
    feed(&mut g, "👍\u{1F3FD}");
    assert_eq!(cluster_line(&g, 0), "👍\u{1F3FD}");
    // A reset empties the table, so id 0 next names a different cluster;
    // a remembered append must not hand out the stale id.
    feed(&mut g, "\x1bc❤\u{FE0F}\r\n👍\u{1F3FD}");
    assert_eq!(cluster_line(&g, 0), "❤\u{FE0F}");
    assert_eq!(cluster_line(&g, 1), "👍\u{1F3FD}");
    assert_eq!(g.cluster_count(), 2);
    // The same sequence again reuses the interned cluster.
    feed(&mut g, "👍\u{1F3FD}");
    assert_eq!(cluster_line(&g, 1), "👍\u{1F3FD}👍\u{1F3FD}");
    assert_eq!(g.cluster_count(), 2);
}

#[test]
fn append_memo_misses_fall_back_to_interning() {
    let mut g = Grid::new(20, 3);
    g.clusters.appends = [(0x1F44D, 0x1F3FD, 7); APPEND_MEMO];
    feed(&mut g, "👍\u{1F3FD}");
    assert_eq!(cluster_line(&g, 0), "👍\u{1F3FD}", "a memo entry naming a missing id is ignored");
}

#[test]
fn soft_wrapped_links_are_found_whole_from_every_row() {
    let path = format!("/tmp/{}/file.txt", "d".repeat(60)); // 74 chars: rows 0-2
    let url = format!("https://example.com/{}", "u".repeat(50)); // 70 chars: rows 3-5
    let mut g = Grid::new(30, 8);
    feed(&mut g, &format!("{path}\r\n{url}\r\n/tmp/a\r\nb/c"));
    for (row, col, span) in [(0, 3, (0, 29)), (1, 10, (0, 29)), (2, 5, (0, path.len() - 61))] {
        match g.find_hyperlink_candidate_at(row, col) {
            Some(HyperlinkCandidate::ImplicitPath { spans, token }) => {
                let on_row = spans.iter().find(|s| s.row == row).map(|s| (s.start_col, s.end_col));
                assert_eq!((on_row, token.as_str()), (Some(span), path.as_str()), "row {row}");
            }
            other => panic!("row {row}: {other:?}"),
        }
    }
    for (row, col, span) in [(3, 0, (0, 29)), (4, 12, (0, 29)), (5, 4, (0, 9))] {
        let link = g.find_hyperlink_at(row, col, None).unwrap_or_else(|| panic!("url row {row}"));
        assert_eq!((link.cols_on(row), link.url.as_str()), (Some(span), url.as_str()));
    }
    // A hard line break still ends a path.
    match g.find_hyperlink_candidate_at(7, 0) {
        Some(HyperlinkCandidate::ImplicitPath { token, .. }) => assert_eq!(token, "b/c"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn scrollback_epoch_moves_only_when_scrollback_is_rewritten() {
    let mut g = Grid::new(10, 3);
    let start = g.scrollback_epoch;
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n");
    assert_eq!(g.scrollback_epoch, start, "pushing lines keeps the epoch");

    let mut last = g.scrollback_epoch;
    let mut bumped = |g: &Grid, what: &str| {
        assert_ne!(g.scrollback_epoch, last, "{what} must bump the epoch");
        last = g.scrollback_epoch;
    };
    feed(&mut g, "\x1b[3J");
    bumped(&g, "CSI 3 J");
    feed_fast(&mut g, b"\x1b[3J");
    bumped(&g, "CSI 3 J on the feed_bytes fast path");
    feed(&mut g, "x\r\ny\r\nz\r\nw\r\n");
    g.clear_history();
    bumped(&g, "clear_history");
    feed(&mut g, "\x1bc");
    bumped(&g, "RIS");
    g.resize(10, 5);
    bumped(&g, "resize rows");
    g.resize(7, 5);
    bumped(&g, "resize cols");
    feed(&mut g, "\x1b[?1049h");
    bumped(&g, "alt enter");
    feed(&mut g, "\x1b[?1049l");
    bumped(&g, "alt leave");
    let before = g.scrollback_epoch;
    g.resize(7, 5);
    assert_eq!(g.scrollback_epoch, before, "a no-op resize keeps the epoch");
}

#[test]
fn incremental_search_text_matches_a_fresh_snapshot() {
    let cols = 20;
    let mut g = Grid::new(cols, 4);
    let mut p = vte::Parser::new();
    let evict = lines_for_bytes(SCROLLBACK_BYTES_DEFAULT, cols) + 30;
    let fill: String = (0..evict).map(|i| format!("line {i}\r\n")).collect();
    type Step = Box<dyn Fn(&mut Grid, &mut vte::Parser)>;
    let steps: Vec<(&str, Step)> = vec![
        ("plain", Box::new(|g, p| p.advance(g, b"alpha\r\nbeta  \r\n"))),
        ("wrap", Box::new(|g, p| p.advance(g, "x".repeat(45).as_bytes()))),
        ("graphemes", Box::new(|g, p| p.advance(g, "\r\nab ❤️e\u{301}日本 👨\u{200d}👩\u{200d}👧\r\n".as_bytes()))),
        ("no change", Box::new(|_, _| {})),
        ("screen edit", Box::new(|g, p| p.advance(g, b"\x1b[2;3Hzz"))),
        ("evict", Box::new(move |g, p| p.advance(g, fill.as_bytes()))),
        ("after evict", Box::new(|g, p| p.advance(g, format!("tail 1\r\n{}\r\ntail 2\r\n", "w".repeat(50)).as_bytes()))),
        ("evict more", Box::new(|g, p| p.advance(g, b"e1\r\ne2\r\ne3\r\ne4\r\n"))),
        ("cluster gc", Box::new(|g, p| { p.advance(g, "c1 👍🏽\r\nc2\r\nc3\r\nc4\r\nc5 🧑\u{200d}🚀\x1b[2K".as_bytes()); g.gc_clusters(); })),
        ("ed3", Box::new(|g, p| p.advance(g, b"\x1b[3J"))),
        ("refill", Box::new(|g, p| p.advance(g, b"r1\r\nr2\r\nr3\r\nr4\r\nr5\r\nr6\r\n"))),
        ("resize rows", Box::new(|g, _| g.resize(20, 6))),
        ("resize cols", Box::new(|g, _| g.resize(9, 6))),
        ("alt enter", Box::new(|g, p| p.advance(g, "\x1b[?1049halt 界\r\n".as_bytes()))),
        ("alt leave", Box::new(|g, p| p.advance(g, b"\x1b[?1049l"))),
        ("clear", Box::new(|g, _| g.clear_history())),
        ("ris", Box::new(|g, p| p.advance(g, b"\x1bcafter reset\r\n"))),
    ];
    let mut snapshot = g.search_text();
    let mut after_evict = None;
    for (label, step) in &steps {
        step(&mut g, &mut p);
        snapshot = g.search_text_reusing(snapshot);
        match *label {
            // "evict" itself overruns the whole retained scrollback, so it rebuilds.
            "evict" => assert_eq!(snapshot.dead, DeadPrefix::default(), "a rebuild leaves no dead prefix"),
            "after evict" => {
                assert!(snapshot.dead.text > 0, "eviction takes the lazy path");
                after_evict = Some(snapshot.dead.rows);
            }
            "evict more" => assert!(snapshot.dead.rows > after_evict.unwrap(), "more lines left by advancing the prefix"),
            _ => {}
        }
        let fresh = g.search_text();
        assert_eq!(snapshot.live(), fresh.live(), "live view after {label}");
        assert_eq!(live_history(&snapshot), live_history(&fresh), "history after {label}");
        assert_find_equal(&snapshot, &fresh, label);
    }
}

/// The history mark with its buffer lengths rebased to the live part.
fn live_history(t: &crate::terminal::search::SearchText) -> Option<(u64, usize, usize, usize, usize, usize)> {
    t.history.map(|m| (m.epoch, m.first, m.end, m.text_len - t.dead.text, m.rows_len - t.dead.rows, m.columns_len - t.dead.columns))
}

fn assert_find_equal(snapshot: &crate::terminal::search::SearchText, fresh: &crate::terminal::search::SearchText, label: &str) {
    for pattern in ["^line", "e", ".", "\\s", "日", "w+$"] {
        let re = crate::terminal::regex_lite::Regex::new(pattern).unwrap();
        assert_eq!(snapshot.find(&re), fresh.find(&re), "{pattern} after {label}");
    }
}

#[test]
fn search_snapshot_keeps_cached_scrollback_until_a_rewrite() {
    let mut g = Grid::new(20, 3);
    feed(&mut g, "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
    let mut snapshot = g.search_text();
    assert!(snapshot.text.starts_with("one\n"));
    // Same length, so offsets stay valid: only a rebuild can restore it.
    snapshot.text.replace_range(0..3, "ONE");
    let snapshot = g.search_text_reusing(snapshot);
    assert!(snapshot.live().0.starts_with("ONE\n"), "unchanged scrollback is not copied again");
    // A rows-only shrink moves "four" into history without dropping "one",
    // so only the epoch bump (not the dropped-prefix path) can force the rebuild.
    g.resize(20, 2);
    assert!(g.search_text().text.starts_with("one\n"), "precondition: line one still kept");
    let snapshot = g.search_text_reusing(snapshot);
    assert!(!snapshot.text.contains("ONE"), "a rewrite forces a rebuild");
    assert_eq!(snapshot.live().0, g.search_text().live().0);
}

#[test]
fn incremental_search_text_drops_rows_inside_a_wrapped_line() {
    let mut g = Grid::new(10, 3);
    // A tiny per-grid ring (the pattern other eviction tests use), so the
    // wrapped line is evicted one physical row at a time.
    g.scrollback = 8;
    g.cap = 11;
    g.cells.truncate(g.cap * 10);
    let mut p = vte::Parser::new();
    // The wide char after nine ASCII cells does not fit the last column and wraps.
    p.advance(&mut g, "abcdefghi日本語xyz👍🏽klmnopqrstuvw\r\n".as_bytes());
    let mut n = 0;
    while g.history < g.scrollback {
        p.advance(&mut g, format!("s{n}\r\n").as_bytes());
        n += 1;
    }
    let mut snapshot = g.search_text();
    assert!(snapshot.live().0.starts_with("abcdefghi日"), "the wrapped line is the oldest history");
    let mut steps = 0;
    while snapshot.live().0.starts_with(|c: char| c != 's') {
        let first = snapshot.history.expect("main screen keeps a mark").first;
        p.advance(&mut g, format!("t{steps}\r\n").as_bytes());
        snapshot = g.search_text_reusing(snapshot);
        let mark = snapshot.history.expect("main screen keeps a mark");
        assert_eq!(mark.first, first + 1, "step {steps} must take the drop path, not a rebuild");
        let fresh = g.search_text();
        assert_eq!(snapshot.live(), fresh.live(), "live view at step {steps}");
        assert_eq!(live_history(&snapshot), live_history(&fresh), "history at step {steps}");
        assert_find_equal(&snapshot, &fresh, &format!("step {steps}"));
        assert_eq!(snapshot.dead.rows, steps + 1, "one more row is dead per step");
        steps += 1;
        assert!(steps < 20, "the wrapped line never left");
    }
    assert!(steps >= 3, "rows were dropped from inside the wrapped line, got {steps}");
}

/// A one-cell image placement at column `col` of absolute line `line`.
fn image_at(image_id: u32, line: usize, col: usize, alt: bool) -> crate::terminal::graphics::Placement {
    crate::terminal::graphics::Placement { image_id, placement_id: 0, line, col, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt, fit: false }
}

/// A grid whose screen is full, so every further newline scrolls, with one
/// auto-id image placed on the last row.
fn full_grid_with_image() -> (Grid, u32) {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "\r\n\r\n\r\n\r\n");
    let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
    g.graphics.place(image_at(id, g.lines_pushed + 4, 0, false));
    feed(&mut g, "\r\n");
    (g, id)
}

#[test]
fn scrolling_without_expiry_does_not_rescan_images() {
    const IMAGES: usize = 1024;
    let mut g = Grid::new(20, 5);
    for col in 0..IMAGES {
        let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
        g.graphics.place(image_at(id, 0, col % 20, false));
    }
    // The first scroll may search once: the images were inserted unplaced.
    feed(&mut g, "\r\n\r\n\r\n\r\n\r\n");
    let before = g.graphics.scans;
    // The scrollback limit is far away: nothing can expire.
    feed(&mut g, &"\r\n".repeat(100));
    assert!(g.history_rows() > 0, "the screen must have scrolled into history");
    assert_eq!(g.graphics.placements.len(), IMAGES);
    assert_eq!(g.graphics.scans - before, 0, "searched for dead images while nothing expired");
}

#[test]
fn alt_screen_scrolls_without_removal_do_not_rescan_images() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "\x1b[?1049h");
    let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
    // Above the scroll region (rows 2 to 5), so no scroll touches it.
    g.graphics.place(image_at(id, g.lines_pushed, 0, true));
    feed(&mut g, "\x1b[2;5r\x1b[5;1H\n");
    let before = g.graphics.scans;
    feed(&mut g, &"\n".repeat(20));
    feed(&mut g, &"\x1b[T".repeat(20));
    assert_eq!(g.graphics.placements.len(), 1);
    assert_eq!(g.graphics.scans - before, 0, "searched for dead images while nothing was removed");
}

#[test]
fn next_scroll_frees_an_image_inserted_without_placement() {
    let (mut g, shown) = full_grid_with_image();
    feed(&mut g, "\x1b_Ga=t,f=24,s=1,v=1,q=2;/wAA\x1b\\");
    // Auto ids count down, and this one was never placed.
    assert!(g.graphics.image(shown - 1).is_some());
    feed(&mut g, "\r\n");
    assert!(g.graphics.image(shown - 1).is_none());
    assert!(g.graphics.image(shown).is_some());
}

/// A program can name an image by its number (`I=`) as by its id: it stays
/// until it is deleted, though nothing shows it.
#[test]
fn a_numbered_image_stays_until_it_is_deleted() {
    let send = |g: &mut Grid, cmd: &str| {
        feed(g, &format!("\x1b_G{cmd}\x1b\\"));
        String::from_utf8(std::mem::take(&mut g.response)).unwrap()
    };
    let id_of = |reply: &str| reply.strip_prefix("\x1b_Gi=").and_then(|r| r.split(',').next()).unwrap().parse::<u32>().unwrap();
    for lose in ["\r\n", "\x1b[2J", "\x1b[2J\x1b[3J", "\x1b[?1049h\x1b[?1049l"] {
        let (mut g, shown) = full_grid_with_image();
        let older = id_of(&send(&mut g, "a=t,f=24,s=1,v=1,I=5;/wAA"));
        let newer = id_of(&send(&mut g, "a=t,f=24,s=1,v=1,I=5;AP8A"));
        feed(&mut g, lose);
        assert_eq!(send(&mut g, "a=p,I=5"), format!("\x1b_Gi={newer},I=5;OK\x1b\\"), "{lose:?}");
        assert_eq!(send(&mut g, &format!("a=p,i={older}")), format!("\x1b_Gi={older};OK\x1b\\"), "{lose:?}");
        assert_eq!(g.graphics.placements.iter().filter(|p| p.image_id != shown).count(), 2, "{lose:?}");

        // No longer shown, they can still be placed again.
        feed(&mut g, "\x1b[2J\r\n");
        assert!(g.graphics.image(newer).is_some() && g.graphics.image(older).is_some(), "{lose:?}");
        // Once the newer one is deleted, the number is the older one's.
        send(&mut g, &format!("a=d,d=I,i={newer}"));
        assert!(g.graphics.image(newer).is_none());
        assert_eq!(send(&mut g, "a=p,I=5"), format!("\x1b_Gi={older},I=5;OK\x1b\\"), "{lose:?}");

        feed(&mut g, "\x1bc");
        assert_eq!(send(&mut g, "a=p,I=5"), "\x1b_Gi=0,I=5;ENOENT:image not found\x1b\\");
    }
}

#[test]
fn next_scroll_frees_an_image_orphaned_by_a_lowercase_delete() {
    for alt in [false, true] {
        let (mut g, shown) = full_grid_with_image();
        if alt {
            feed(&mut g, "\x1b[?1049h\x1b[5;1H");
        }
        let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
        g.graphics.place(image_at(id, g.lines_pushed + 4, 1, alt));
        // A second placement keeps the alternate screen's scroll pruning.
        g.graphics.place(image_at(shown, g.lines_pushed + 4, 2, alt));
        feed(&mut g, "\n");
        feed(&mut g, &format!("\x1b_Ga=d,d=i,i={id}\x1b\\"));
        assert!(g.graphics.image(id).is_some(), "lowercase keeps the data, alt {alt}");
        feed(&mut g, "\n");
        assert!(g.graphics.image(id).is_none(), "alt {alt}");
        assert!(g.graphics.image(shown).is_some(), "alt {alt}");
    }
}

#[test]
fn image_is_freed_on_the_scroll_that_expires_its_placement() {
    let mut g = Grid::new(20, 2);
    g.scrollback = 2;
    g.cap = 4;
    g.cells.truncate(4 * 20);
    let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
    g.graphics.place(image_at(id, 0, 0, false));
    // Line 0 is still in the scrollback after two scrolls, gone after three.
    feed(&mut g, "\r\n\r\n\r\n");
    assert!(g.graphics.image(id).is_some());
    feed(&mut g, "\r\n");
    assert!(g.graphics.placements.is_empty());
    assert!(g.graphics.image(id).is_none());
}

#[test]
fn image_is_freed_at_once_when_a_clear_or_reverse_scroll_removes_its_placement() {
    for (name, alt, sequence) in [("delete_lines", false, "\x1b[2J"), ("scroll_down", true, "\x1b[T")] {
        let mut g = Grid::new(20, 5);
        if alt {
            feed(&mut g, "\x1b[?1049h");
        }
        let id = g.graphics.insert(0, 1, 1, vec![0; 4]);
        // The last row, so one scroll down pushes it off the screen.
        g.graphics.place(image_at(id, g.lines_pushed + 4, 0, alt));
        // Clears the pending search left by the insert, so only the removal can free it.
        g.graphics.prune(0);
        assert!(g.graphics.image(id).is_some(), "{name}");
        feed(&mut g, sequence);
        assert!(g.graphics.placements.is_empty(), "{name}");
        assert!(g.graphics.image(id).is_none(), "{name}");
    }
}

#[test]
fn input_pos_follows_a_visible_and_a_hidden_cursor() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "\x1b[3;7H");
    assert_eq!((g.cursor_pos(), g.input_pos()), (Some((6, 2)), (6, 2)));
    // Full-screen programs hide the cursor and draw their own; text still goes there.
    feed(&mut g, "\x1b[?25l\x1b[4;2H");
    assert_eq!((g.cursor_pos(), g.input_pos()), (None, (1, 3)));
}

#[test]
fn input_pos_stays_in_the_viewport_when_scrolled_back() {
    let mut g = scrolled_back_grid();
    feed(&mut g, "\x1b[1;3H");
    g.display_offset = 1;
    assert_eq!(g.input_pos(), (2, 1));
    g.display_offset = g.rows;
    assert_eq!(g.cursor_pos(), None);
    assert_eq!(g.input_pos(), (2, g.rows - 1));
}

#[test]
fn input_pos_ignores_the_scroll_offset_on_the_alternate_screen() {
    let mut g = scrolled_back_grid();
    g.display_offset = 2;
    feed(&mut g, "\x1b[?1049h\x1b[?25l\x1b[2;4H");
    g.display_offset = 2;
    assert_eq!(g.input_pos(), (3, 1));
}

#[test]
fn input_pos_stays_on_the_last_column_while_a_wrap_is_pending() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "abcd");
    assert_eq!(g.input_pos(), (3, 0));
    feed(&mut g, "\x1b[?25l");
    assert_eq!(g.input_pos(), (3, 0));
}

/// RV-15: ncurses 6.6 sends these bytes for `xterm-256color` in the C locale:
/// forty `=` as `=CSI 39 b`, and a 20-column `ACS_HLINE` in DEC graphics.
#[test]
fn rep_repeats_the_preceding_graphic_character() {
    let mut g = Grid::new(80, 4);
    let mut parser = vte::Parser::new();
    let mut rest: &[u8] = b"=\x1b[39b\r\n\x1b(0q\x1b[19b\x1b(B";
    while !rest.is_empty() {
        let n = g.feed_bytes(&mut parser, rest);
        rest = &rest[n..];
    }
    let row = |g: &mut Grid, r: usize| -> String {
        g.row_mut(r).iter().filter_map(|c| char::from_u32(c.codepoint).filter(|&ch| ch != '\0')).collect()
    };
    assert_eq!((row(&mut g, 0), row(&mut g, 1)), ("=".repeat(40), "─".repeat(20)));
}

/// A row as text: clusters spelled out, the right half of a wide glyph
/// skipped, empty cells as `.`.
fn rep_row(g: &mut Grid, r: usize) -> String {
    let cells: Vec<u32> = g.row_mut(r).iter().map(|c| c.codepoint).collect();
    let mut out = String::new();
    for (i, &cp) in cells.iter().enumerate() {
        match g.cluster(cp) {
            Some(text) => out.push_str(text),
            None if cp != 0 => out.push(char::from_u32(cp).unwrap_or('?')),
            None if i > 0 && is_wide_cp(cells[i - 1]) => {}
            None => out.push('.'),
        }
    }
    out
}

/// (columns, input, both rows, cursor, first row wrapped)
type RepCase = (usize, &'static str, [&'static str; 2], (usize, usize), bool);

#[test]
fn rep_counts_wraps_and_widths() {
    let cases: &[RepCase] = &[
        (6, "a\x1b[b", ["aa....", "......"], (0, 2), false),
        (6, "a\x1b[0b", ["aa....", "......"], (0, 2), false),
        (6, "ab\x1b[3b", ["abbbb.", "......"], (0, 5), false),
        // Pending wrap: the repeat continues on the next row.
        (4, "abcd\x1b[2b", ["abcd", "dd.."], (1, 2), true),
        // Autowrap off at the last column: nothing is repeated there, but a
        // repeat that starts earlier stops at the margin.
        (4, "\x1b[?7labcd\x1b[9b", ["abcd", "...."], (0, 3), false),
        (4, "\x1b[?7lab\x1b[9b", ["abbb", "...."], (0, 3), false),
        // Insert mode pushes the rest of the line right.
        (6, "abcd\x1b[1;2H\x1b[4h\x1b[2b", ["aaabcd", "......"], (0, 3), false),
        (6, "中\x1b[2b", ["中中中", "......"], (0, 5), false),
        // A wide repeat that does not fit at the margin wraps.
        (5, "中\x1b[2b", ["中中.", "中..."], (1, 2), true),
        (4, "\x1b[?7l中\x1b[5b", ["中中", "...."], (0, 3), false),
        // One column cannot hold both halves of a wide glyph.
        (1, "中\x1b[b", ["中", "中"], (1, 0), true),
        // A precomposed mark and a cluster are repeated whole.
        (6, "e\u{301}\x1b[2b", ["ééé...", "......"], (0, 3), false),
        (6, "x\u{301}\x1b[2b", ["x\u{301}x\u{301}x\u{301}...", "......"], (0, 3), false),
        (
            6,
            "\x1b[?2027h👩\u{200d}💻\x1b[b",
            ["👩\u{200d}💻👩\u{200d}💻..", "......"],
            (0, 4),
            false,
        ),
        // After a cursor movement: the character left of the cursor.
        (6, "ab\x1b[1;2H\x1b[2b", ["aaa...", "......"], (0, 3), false),
    ];
    for &(cols, input, rows, cursor, wrapped) in cases {
        let mut g = Grid::new(cols, 2);
        feed(&mut g, input);
        assert_eq!([rep_row(&mut g, 0), rep_row(&mut g, 1)], rows, "{input:?}");
        assert_eq!((g.cur.row, g.cur.col), cursor, "{input:?}");
        // The one-column case scrolls nothing, so row 0 is still the first line.
        assert_eq!(g.line_wrapped(g.lines_pushed), wrapped, "{input:?}");
    }
}

/// The lock is held while REPs are parsed: one must cost its rows, not its cells
/// (row writes and row copies are what `test_cost` counts).
#[test]
fn rep_work_is_bounded_by_the_rows_not_the_count() {
    const ROWS: usize = 100;
    // An image three rows tall, four pixel rows.
    const IMAGE: &str = "\x1b_Ga=T,f=24,s=1,v=4,c=1,r=3;AAAAAAAAAAAAAAAA\x1b\\";
    let main_image = format!("{IMAGE}\x1b[?1049h\x1b[2;100r");
    let alt_image = format!("\x1b[?1049h\x1b[2;100r{IMAGE}");
    let setups = [
        ("main screen", ""),
        ("alternate screen", "\x1b[?1049h"),
        ("insert mode", "\x1b[4h"),
        ("scroll region", "\x1b[1;99r"),
        ("alternate screen region", "\x1b[?1049h\x1b[2;100r"),
        ("image on the main screen", &main_image),
        ("image on the alternate screen", &alt_image),
    ];
    for (name, setup) in setups {
        for c in ["a", "中"] {
            let mut g = Grid::new(400, ROWS);
            // At the bottom of the region, so that every new row scrolls.
            feed(&mut g, &format!("{setup}\x1b[99;1H{c}"));
            let ((), cost) = crate::test_cost::measure(|| feed(&mut g, "\x1b[65535b"));
            assert!(cost <= 7 * ROWS as u64, "{name}, {c}: {cost} units");
        }
    }
}

/// A scroll that moves no image is not repeated row by row over all of them.
#[test]
fn rep_visits_images_outside_the_scrolled_region_once() {
    let cost = |setup: &str| {
        let mut g = Grid::new(400, 100);
        feed(&mut g, &format!("{setup}\x1b[?1049h\x1b[2;100r\x1b[99;1Ha"));
        crate::test_cost::measure(|| feed(&mut g, "\x1b[65535b")).1
    };
    let image = "\x1b_Ga=T,f=24,s=1,v=1;AAAA\x1b\\";
    assert_eq!(cost(image), cost("") + 1);
}

/// One pass over the images, however many rows the repeats scroll.
#[test]
fn rep_visits_each_image_once_however_many_rows_it_scrolls() {
    const ROWS: usize = 100;
    const IMAGES: usize = 1000;
    let mut g = Grid::new(400, ROWS);
    feed(&mut g, "\x1b_Ga=t,i=1,f=24,s=1,v=1;AAAA\x1b\\");
    feed(&mut g, &"\x1b_Ga=p,i=1,C=1\x1b\\".repeat(IMAGES));
    // One tall image in the region of the alternate screen.
    feed(&mut g, "\x1b[?1049h\x1b[2;100r\x1b[2;1H\x1b_Ga=T,f=24,s=1,v=1,c=1,r=99,C=1;AAAA\x1b\\\x1b[100;1Ha");
    assert_eq!(g.graphics.placements.len(), IMAGES + 1);
    let ((), cost) = crate::test_cost::measure(|| feed(&mut g, "\x1b[65535b"));
    assert!(cost <= (IMAGES + 8 * ROWS) as u64, "{cost} units");
}

/// The lock is held while tabs are parsed: a count costs the columns at most,
/// and leaves the cursor where that many single tabs would.
#[test]
fn tab_counts_are_capped_at_the_columns() {
    const COLS: usize = 80;
    let setups = [
        ("default stops", String::new()),
        ("no stops", "\x1b[3g".into()),
        ("custom stops", "\x1b[3g\x1b[1;4H\x1bH\x1b[1;5H\x1bH\x1b[1;71H\x1bH".into()),
        ("a stop in every column", (1..=COLS).map(|c| format!("\x1b[1;{c}H\x1bH")).collect()),
    ];
    for (name, setup) in &setups {
        for (command, from) in [('I', 1), ('I', 10), ('I', COLS), ('Z', 1), ('Z', 10), ('Z', COLS)] {
            for n in [0, 1, 2, 3, COLS - 1, COLS, 65535] {
                let start = format!("{setup}\x1b[1;{from}H");
                let (mut counted, mut single) = (Grid::new(COLS, 2), Grid::new(COLS, 2));
                feed(&mut counted, &start);
                feed(&mut single, &start);
                let ((), cost) = crate::test_cost::measure(|| feed(&mut counted, &format!("\x1b[{n}{command}")));
                feed(&mut single, &format!("\x1b[{command}").repeat(n.max(1)));
                let context = format!("{name}, {n}{command} from column {from}");
                assert_eq!(counted.cur.col, single.cur.col, "{context}");
                assert!(cost <= COLS as u64, "{context}: {cost} units");
            }
        }
    }
}

/// A scroll during a REP may collect the clusters and renumber them: the
/// repeats must still show the cluster that was before the cursor.
#[test]
fn rep_keeps_its_cluster_when_its_scroll_collects_clusters() {
    // With one row and no scrollback, the scroll drops the only cell showing
    // the cluster; otherwise it stays, under a new id.
    for (rows, scrollback) in [(1, 0), (2, 5)] {
        for c in ["x\u{301}", "中\u{301}"] {
            let mut g = Grid::new(4, rows);
            g.scrollback = scrollback;
            // Dead ids below the cluster's, enough for evictions to count.
            g.seed_dead_clusters_for_bench(4096);
            feed(&mut g, &format!("\x1b[{rows};1H{c}"));
            // Due for collection at the next scroll into history.
            g.clusters.evictions = 256;
            feed(&mut g, "\x1b[5b");
            assert!(g.cluster_count() < 4096, "nothing was collected");
            let shown: Vec<String> = (0..rows).map(|r| rep_row(&mut g, r)).collect();
            let wide = c.starts_with('中');
            // Four columns to a row. Six in all, but the one-row grid caps the
            // repeats at its four cells.
            let want = match (rows, wide) {
                (1, false) => vec![c.to_string() + "..."],
                (1, true) => vec![c.to_string() + ".."],
                (_, false) => vec![c.repeat(4), c.repeat(2) + ".."],
                (_, true) => vec![c.repeat(2), c.repeat(2)],
            };
            assert_eq!(shown, want, "{rows} rows, {c}");
        }
    }
}

/// A pictograph typed at the shell prompt is interned before the wrap that
/// makes room for it: a scroll in that wrap may collect the clusters.
#[test]
fn typed_pictograph_keeps_its_cluster_when_its_wrap_collects_clusters() {
    for (rows, scrollback) in [(1, 0), (2, 5)] {
        // A pending wrap, and the last column, too narrow for two.
        for before in ["\x1b[1Gabcd", "\x1b[4G"] {
            let mut g = Grid::new(4, rows);
            g.scrollback = scrollback;
            // Dead ids below the pictograph's, enough for evictions to count.
            g.seed_dead_clusters_for_bench(4096);
            feed(&mut g, &format!("\x1b]133;B\x07\x1b[{rows};1H{before}"));
            // Due for collection at the next scroll into history.
            g.clusters.evictions = 256;
            feed(&mut g, "🌡");
            assert!(g.cluster_count() < 4096, "nothing was collected");
            assert_eq!(rep_row(&mut g, rows - 1), "🌡..", "{rows} rows, after {before:?}");
        }
    }
}

#[test]
fn rep_does_nothing_without_a_character_to_repeat() {
    let cases = [
        "\x1b[5b",                  // column 0
        "\x1b[1;4H\x1b[5b",         // empty cell
        "ab\r\x1b[5b",              // column 0 of a written row
        "\u{10EEEE}\x1b[5b",        // image placeholder
        "a\x1b[?5b\x1b[>5b\x1b[=5b", // private markers
        "a\x1b[5 b\x1b[5$b",        // intermediates
    ];
    for input in cases {
        let mut with_rep = Grid::new(8, 2);
        feed(&mut with_rep, input);
        let mut without = Grid::new(8, 2);
        feed(&mut without, &input[..input.find("\x1b[5").or_else(|| input.find("\x1b[?")).unwrap()]);
        assert_eq!(rep_row(&mut with_rep, 0), rep_row(&mut without, 0), "{input:?}");
        assert_eq!((with_rep.cur.row, with_rep.cur.col), (without.cur.row, without.cur.col), "{input:?}");
    }
}

#[test]
fn rep_uses_the_current_pen() {
    let mut g = Grid::new(8, 2);
    feed(&mut g, "a\x1b[31m\x1b[b");
    let row = g.row_mut(0);
    assert_eq!((row[0].codepoint, row[1].codepoint), ('a' as u32, 'a' as u32));
    assert_eq!(row[0].fg, 0);
    assert_ne!(row[1].fg, 0);
}

#[test]
fn rep_count_is_capped_at_one_screen() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "a\x1b[65535b");
    // 1 + 4 * 3 characters: three wraps, of which only the last one scrolls.
    assert_eq!(g.lines_pushed, 1);
    assert_eq!((g.cur.row, g.cur.col), (2, 1));
}

// ----------------------------------------------------------------------
// Links that continue on the next row
// ----------------------------------------------------------------------

/// A directory for the files a wrapped path must name, removed on drop.
struct LinkDir(std::path::PathBuf);

impl LinkDir {
    fn new(name: &str) -> LinkDir {
        let dir = std::env::temp_dir().join(format!("litty-link-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temporary directory");
        LinkDir(dir)
    }

    /// Create `relative` and return its absolute path.
    fn file(&self, relative: &str) -> String {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent directory");
        std::fs::write(&path, b"").expect("temporary file");
        path.to_str().expect("UTF-8 temporary path").to_string()
    }
}

impl Drop for LinkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A link's URL and its `(row, start_col, end_col)` spans.
type FoundLink = (String, Vec<(usize, usize, usize)>);

fn link_at(g: &Grid, row: usize, col: usize) -> Option<FoundLink> {
    let link = g.find_hyperlink_at(row, col, None)?;
    Some((link.url, link.spans.iter().map(|s| (s.row, s.start_col, s.end_col)).collect()))
}

const SCREENSHOT_PREFIX: &str = "- Xem S02 bản nháp (chưa audit): ";

/// The screenshot of the report: a path broken after `manim/me` by the program,
/// continued behind a two-space indent. The grid is `margin` columns wider than
/// the first row's text.
fn screenshot_grid(path: &str, rows: usize, margin: usize) -> (Grid, usize, usize) {
    let split = path.find("/manim/me").expect("split point") + "/manim/me".len();
    let (head, tail) = path.split_at(split);
    let start = SCREENSHOT_PREFIX.chars().count();
    let cols = start + head.chars().count() + margin;
    let mut g = Grid::new(cols, rows);
    feed(&mut g, &format!("{SCREENSHOT_PREFIX}{head}\r\n  {tail}"));
    (g, start, tail.chars().count())
}

#[test]
fn hard_wrapped_path_is_one_link_from_both_rows() {
    let dir = LinkDir::new("screenshot");
    let path = dir.file("egg-spin/manim/media_vi/videos/scene/540p30/S02_Result.mp4");
    for margin in 0..=2 {
        let (g, start, tail) = screenshot_grid(&path, 5, margin);
        let want = Some((path.clone(), vec![(0, start, g.cols - 1 - margin), (1, 2, 1 + tail)]));
        assert_eq!(link_at(&g, 0, start + 3), want, "upper row, margin {margin}");
        assert_eq!(link_at(&g, 1, 5), want, "lower row, margin {margin}");
        assert_eq!(link_at(&g, 1, 0), None, "the indent is not part of the link");
    }
}

#[test]
fn hard_wrap_far_from_the_edge_is_not_joined() {
    let dir = LinkDir::new("far");
    let path = dir.file("egg-spin/manim/media_vi/S02_Result.mp4");
    let (g, start, _) = screenshot_grid(&path, 5, 3);
    let (url, spans) = link_at(&g, 0, start + 3).expect("first half, as before");
    assert!(url.ends_with("/manim/me"), "{url}");
    assert_eq!(spans, [(0, start, g.cols - 4)]);
    assert_eq!(link_at(&g, 1, 5), None);
}

#[test]
fn missing_hard_wrapped_path_reads_as_before() {
    let path = "/litty-no-such-dir/manim/media_vi/S02_Result.mp4";
    let (g, start, _) = screenshot_grid(path, 5, 0);
    let first_half = Some(("/litty-no-such-dir/manim/me".to_string(), vec![(0, start, g.cols - 1)]));
    assert_eq!(link_at(&g, 0, start + 3), first_half);
    assert_eq!(link_at(&g, 1, 5), None);

    let mut g = Grid::new(16, 4);
    feed(&mut g, "~/litty-no-such-\r\n  dir/x");
    assert_eq!(link_at(&g, 0, 4), Some(("~/litty-no-such-".to_string(), vec![(0, 0, 15)])));
    assert_eq!(link_at(&g, 1, 3), None);
}

#[test]
fn path_hard_wrapped_over_three_rows_is_one_link() {
    let dir = LinkDir::new("three");
    let path = dir.file(&format!("{}/file.txt", "d".repeat(40)));
    let cols = path.len() / 3 + 4;
    let (first, rest) = path.split_at(cols);
    let (second, third) = rest.split_at(cols - 2);
    let mut g = Grid::new(cols, 5);
    feed(&mut g, &format!("{first}\r\n  {second}\r\n  {third}"));
    let want = Some((path.clone(), vec![(0, 0, cols - 1), (1, 2, cols - 1), (2, 2, 1 + third.len())]));
    for row in 0..3 {
        assert_eq!(link_at(&g, row, 4), want, "row {row}");
    }
}

#[test]
fn text_filling_the_row_above_a_wrapped_path_does_not_hide_it() {
    let dir = LinkDir::new("prose");
    let path = dir.file("media/videos/S02_Result.mp4");
    let split = path.len() - 6;
    let cols = split + 2;
    let intro = format!("{:>cols$}", "output was written to");
    let mut g = Grid::new(cols, 5);
    feed(&mut g, &format!("{intro}\r\n  {}\r\n  {}", &path[..split], &path[split..]));
    let want = Some((path.clone(), vec![(1, 2, cols - 1), (2, 2, 7)]));
    assert_eq!(link_at(&g, 1, 4), want);
    assert_eq!(link_at(&g, 2, 4), want);
}

#[test]
fn text_below_a_wrapped_path_ending_at_the_edge_is_not_part_of_it() {
    let dir = LinkDir::new("below");
    let path = dir.file("media/videos/S02_Result.mp4");
    let split = path.len() / 2 + 1;
    let (head, tail) = path.split_at(split);
    // Both rows of the path end at the right edge.
    let cols = split.max(tail.len() + 2);
    let (pad, start) = (cols - split, cols - tail.len());
    let mut g = Grid::new(cols, 5);
    feed(&mut g, &format!("{head:>cols$}\r\n{tail:>cols$}\r\n  done"));
    let want = Some((path.clone(), vec![(0, pad, cols - 1), (1, start, cols - 1)]));
    assert_eq!(link_at(&g, 0, pad + 2), want);
    assert_eq!(link_at(&g, 1, start + 2), want);
}

#[test]
fn two_paths_on_consecutive_rows_stay_two_links() {
    let dir = LinkDir::new("two");
    let first = dir.file("aaaa.txt");
    let second = dir.file("bbbb.txt");
    let mut g = Grid::new(first.len(), 4);
    feed(&mut g, &format!("{first}\r\n{second}"));
    assert_eq!(link_at(&g, 0, 2), Some((first.clone(), vec![(0, 0, first.len() - 1)])));
    assert_eq!(link_at(&g, 1, 2), Some((second.clone(), vec![(1, 0, second.len() - 1)])));
}

#[test]
fn soft_wrapped_links_span_every_row() {
    let url = format!("https://example.com/{}", "u".repeat(30)); // 50 chars
    let mut g = Grid::new(20, 5);
    feed(&mut g, &url);
    let want = Some((url.clone(), vec![(0, 0, 19), (1, 0, 19), (2, 0, 9)]));
    for row in 0..3 {
        assert_eq!(link_at(&g, row, 3), want, "row {row}");
    }
}

#[test]
fn hard_wrapped_url_is_one_link_but_prose_after_a_url_is_not() {
    let head = "see https://example.com/abc";
    let mut g = Grid::new(head.len(), 4);
    feed(&mut g, &format!("{head}\r\n  def/gh?k=1."));
    let url = "https://example.com/abcdef/gh?k=1".to_string();
    let want = Some((url, vec![(0, 4, head.len() - 1), (1, 2, 11)]));
    assert_eq!(link_at(&g, 0, 8), want);
    assert_eq!(link_at(&g, 1, 4), want);

    for below in ["  and more", "  more.", "  https://example.org/x"] {
        let mut g = Grid::new(head.len(), 4);
        feed(&mut g, &format!("{head}\r\n{below}"));
        let alone = Some(("https://example.com/abc".to_string(), vec![(0, 4, head.len() - 1)]));
        assert_eq!(link_at(&g, 0, 8), alone, "{below}");
    }
}

#[test]
fn link_partly_outside_the_viewport_covers_its_visible_rows() {
    let dir = LinkDir::new("scrolled");
    let path = dir.file("egg-spin/manim/media_vi/S02_Result.mp4");
    let (mut g, start, tail) = screenshot_grid(&path, 3, 0);
    feed(&mut g, "\r\nx\r\ny"); // The first row of the link moves into scrollback.
    assert_eq!(link_at(&g, 0, 4), Some((path.clone(), vec![(0, 2, 1 + tail)])));

    g.scroll_display(2);
    let whole = Some((path.clone(), vec![(0, start, g.cols - 1), (1, 2, 1 + tail)]));
    assert_eq!(link_at(&g, 1, 4), whole, "scrolled back");

    // Between two lines the view shows one row more than `rows`.
    let cols = g.cols;
    let mut g = Grid::new(cols, 2);
    feed(&mut g, &format!("a\r\nb\r\n{SCREENSHOT_PREFIX}{}\r\n  {}", &path[..cols - start], &path[cols - start..]));
    g.scroll_display(1);
    g.scroll_fraction = 0.5;
    let extra = Some((path.clone(), vec![(1, start, cols - 1), (2, 2, 1 + tail)]));
    assert_eq!(link_at(&g, 2, 4), extra);
}

#[test]
fn osc8_link_continues_on_the_adjacent_row() {
    let mut g = Grid::new(20, 5);
    feed(&mut g, "see \x1b]8;;https://e.test/a\x07a long\x1b]8;;\x07\r\n  \x1b]8;;https://e.test/a\x07link\x1b]8;;\x07 end");
    let want = Some(("https://e.test/a".to_string(), vec![(0, 4, 9), (1, 2, 5)]));
    assert_eq!(link_at(&g, 0, 5), want);
    assert_eq!(link_at(&g, 1, 3), want);

    // Text after the link on its row, or another target below, ends it.
    let mut g = Grid::new(20, 5);
    feed(&mut g, "\x1b]8;;https://e.test/a\x07one\x1b]8;;\x07 .\r\n\x1b]8;;https://e.test/a\x07two\x1b]8;;\x07\r\n\x1b]8;;https://e.test/b\x07three\x1b]8;;\x07");
    assert_eq!(link_at(&g, 0, 1), Some(("https://e.test/a".to_string(), vec![(0, 0, 2)])));
    assert_eq!(link_at(&g, 1, 1), Some(("https://e.test/a".to_string(), vec![(1, 0, 2)])));
    assert_eq!(link_at(&g, 2, 1), Some(("https://e.test/b".to_string(), vec![(2, 0, 4)])));
}

/// Bytes of one read, and the size the terminal is given before it.
type Chunk = (Vec<u8>, Option<(usize, usize)>);

/// The main screen and scrollback, oldest row first, with the wrap flags. The
/// rest of the ring is never read, and holds no defined content: after ED 3,
/// Linux zeroes whichever pages of it the allocation happens to cover.
fn main_rows(g: &Grid) -> (Vec<Cell>, Vec<bool>) {
    let (mut cells, mut wrapped) = (Vec::new(), Vec::new());
    for i in 0..g.history + g.rows {
        let p = (g.top + g.cap - g.history + i) % g.cap;
        cells.extend_from_slice(&g.cells[p * g.cols..(p + 1) * g.cols]);
        wrapped.push(g.wrapped[p]);
    }
    (cells, wrapped)
}

/// `feed_byte` applies each color change to the cells at once, so it says what
/// `feed_bytes`, which may collect them, has to end up with.
fn assert_recolors_like_bytewise(cols: usize, rows: usize, chunks: &[Chunk]) {
    let (mut fast, mut slow) = (Grid::new(cols, rows), Grid::new(cols, rows));
    let (mut fast_parser, mut slow_parser) = (vte::Parser::new(), vte::Parser::new());
    for (i, (chunk, resize)) in chunks.iter().enumerate() {
        if let Some((cols, rows)) = *resize {
            fast.resize(cols, rows);
            slow.resize(cols, rows);
        }
        let mut off = 0;
        while off < chunk.len() {
            off += fast.feed_bytes(&mut fast_parser, &chunk[off..]);
        }
        for &b in chunk {
            slow.feed_byte(&mut slow_parser, b);
        }
        let at = || format!("chunk {i}: {:?}", String::from_utf8_lossy(chunk));
        assert!(main_rows(&fast) == main_rows(&slow), "cells differ after {}", at());
        assert!(fast.alt == slow.alt, "alternate screen differs after {}", at());
        assert_eq!(fast.palette_override, slow.palette_override, "{}", at());
        assert_eq!(fast.response, slow.response, "{}", at());
        assert_eq!(fast.cursor_pos(), slow.cursor_pos(), "{}", at());
    }
}

#[test]
fn a_run_of_color_changes_composes_like_one_change_at_a_time() {
    // Palette, and true-color cells with the RGB of a palette entry or of a
    // color an entry is about to take.
    let text = "\x1b[31ma\x1b[32mb\x1b[38;2;17;17;17mc\x1b[48;2;34;34;34md\x1b[0;38;5;200me\x1b[41mf\x1b[0m";
    for colors in [
        // a to b, then b to c.
        "\x1b]4;1;#111111\x07\x1b]4;1;#222222\x07",
        // Two entries swapped through a third color.
        "\x1b]4;1;#111111\x07\x1b]4;2;#222222\x07\x1b]4;1;#333333\x07\x1b]4;2;#111111\x1b\\\x1b]4;1;#222222\x1b\\",
        // Changed and changed back, then reset.
        "\x1b]4;1;#111111\x07\x1b]4;1;#f38ba8\x07\x1b]4;1;#222222\x07\x1b]104;1\x07\x1b]4;200;#111111\x07\x1b]104\x07",
        "\x1b]4;1;#111111;2;#222222\x07\x1b]4;1;?\x07\x1b]4;1;#222222;2;#111111\x07\x1b]104;2;1\x1b\\",
        // Not complete sequences, or cancelled ones.
        "\x1b]4;1;#111111\x07\x1b]4;1;#222222\x18\x1b]4;1;#333333\x1bc\x1b]4;1;#444444",
    ] {
        let stream = format!("{text}{colors}{text}").into_bytes();
        for cut in 0..=stream.len() {
            let chunks = [(stream[..cut].to_vec(), None), (stream[cut..].to_vec(), None)];
            assert_recolors_like_bytewise(20, 4, &chunks);
        }
    }
}

#[test]
fn random_color_changes_between_grid_work_match_one_change_at_a_time() {
    const COLORS: [&str; 6] = ["#111111", "#222222", "#333333", "#f38ba8", "#a6e3a1", "#000000"];
    const INDEXES: [u8; 5] = [0, 1, 2, 9, 200];
    for seed in 1..=crate::test_rng::rounds(300) {
        let mut rng = crate::test_rng::Rng::new(seed);
        let mut chunks = Vec::new();
        let mut stream = Vec::new();
        for _ in 0..200 {
            let (index, color) = (*rng.pick(&INDEXES), *rng.pick(&COLORS));
            let other = *rng.pick(&COLORS);
            let n = 1 + rng.below(4);
            let piece = match rng.below(20) {
                0..=4 => format!("\x1b]4;{index};{color}\x07"),
                5 => {
                    // Up to past vte's parameters, with indexes repeating.
                    let pairs: String = (0..rng.below(24))
                        .map(|_| format!(";{};{}", rng.pick(&INDEXES), rng.pick(&COLORS)))
                        .collect();
                    format!("\x1b]4;{index};{color};{};{other}{pairs}\x1b\\", rng.pick(&INDEXES))
                }
                6 => format!("\x1b]104;{index}\x07"),
                7 => rng.pick(&["\x1b]104\x07", "\x1b]4;1;?\x07", "\x1b]11;#111111\x07"]).to_string(),
                8 => format!("\x1b[38;5;{index}m"),
                9 => format!("\x1b[48;5;{index}m"),
                10 => rng.pick(&["\x1b[31m", "\x1b[42m", "\x1b[0m", "\x1b[7m", "\x1b[38;2;17;17;17m", "\x1b[48;2;34;34;34m"]).to_string(),
                11 => "text ".repeat(n),
                12 => "\r\n".repeat(n),
                13 => format!("\x1b[{n}b"),
                14 => format!("\x1b[{n}{}", rng.pick(&["S", "T", "L", "M", "@", "P", "X"])),
                15 => rng.pick(&["\x1b[J", "\x1b[K", "\x1b[2J", "\x1b[3J", "\x1b[H"]).to_string(),
                16 => rng.pick(&["\x1b[?1049h", "\x1b[?1049l"]).to_string(),
                17 => format!("\x1b[{n};{}r", n + 2),
                18 => "\u{754c}e\u{301}".repeat(n),
                _ => format!("\x1b[{n};{n}H"),
            };
            stream.extend_from_slice(piece.as_bytes());
            if rng.below(12) == 0 {
                // Cut anywhere, inside a sequence too.
                let cut = stream.len() - rng.below(stream.len().min(12) + 1);
                let resize = (rng.below(4) == 0).then(|| (2 + rng.below(20), 2 + rng.below(6)));
                chunks.push((stream.drain(..cut).collect(), resize));
            }
        }
        chunks.push((stream, None));
        assert_recolors_like_bytewise(12, 4, &chunks);
    }
}

#[test]
fn color_changes_in_a_row_scan_the_cells_once() {
    let changes = |n: usize| {
        let mut g = Grid::new(20, 4);
        let mut p = vte::Parser::new();
        feed(&mut g, &"\x1b[31mline\r\n".repeat(500));
        let mut bytes = String::new();
        for i in 0..n {
            bytes.push_str(&format!("\x1b]4;1;#{i:02x}1234\x07\x1b]104;1\x1b\\"));
        }
        crate::test_cost::measure(|| {
            let mut off = 0;
            while off < bytes.len() {
                off += g.feed_bytes(&mut p, &bytes.as_bytes()[off..]);
            }
        })
        .1
    };
    let one = changes(1);
    assert!(one > 0, "the scan is not counted");
    let many = changes(256);
    assert!(many <= one, "256 changes cost {many} cells, one costs {one}");
}

/// Feed `stream` cut in two at every position, in batches and byte by byte,
/// and hand each resulting grid to `check`.
fn feed_cut_everywhere(stream: &[u8], check: impl Fn(&mut Grid)) {
    for cut in 0..=stream.len() {
        for batched in [false, true] {
            let mut g = Grid::new(40, 2);
            let mut p = vte::Parser::new();
            for chunk in [&stream[..cut], &stream[cut..]] {
                if batched {
                    let mut off = 0;
                    while off < chunk.len() {
                        off += g.feed_bytes(&mut p, &chunk[off..]);
                    }
                } else {
                    for &b in chunk {
                        g.feed_byte(&mut p, b);
                    }
                }
            }
            check(&mut g);
        }
    }
}

/// `#RRGGBB` of the `i`th color of the long sequences below.
fn nth_color(i: usize) -> u32 {
    0x10_2030 + i as u32 * 0x03_0201
}

#[test]
fn one_osc_4_sets_every_color_it_names() {
    // Cube colors: each cell has its own. Some of the first 16 are alike.
    let drawn: String = (100..116).map(|i| format!("\x1b[38;5;{i}mx")).collect();
    for st in ["\x07", "\x1b\\"] {
        let pairs: String = (0..16).map(|i| format!(";{};#{:06x}", 100 + i, nth_color(i))).collect();
        feed_cut_everywhere(format!("{drawn}\x1b]4{pairs}{st}").as_bytes(), |g| {
            for i in 0..16 {
                assert_eq!(palette_with(&g.palette_override, 100 + i as u8), nth_color(i) << 8, "entry {i}");
                assert_eq!(g.display_row(0)[i].fg, (nth_color(i) << 8) | FG_SET, "cell {i}");
            }
        });
    }
}

#[test]
fn queries_past_the_parameters_of_vte_are_answered_in_order() {
    for st in ["\x07", "\x1b\\"] {
        let pairs: String = (20..32).map(|i| format!(";{i};#{:06x};{i};?", nth_color(i))).collect();
        let replies: String = (20..32)
            .map(|i| {
                let [_, r, g, b] = nth_color(i).to_be_bytes();
                format!("\x1b]4;{i};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{st}")
            })
            .collect();
        feed_cut_everywhere(format!("\x1b]4{pairs}{st}").as_bytes(), |g| {
            assert_eq!(String::from_utf8_lossy(&g.response), replies);
        });
    }
}

#[test]
fn one_osc_104_resets_every_index_it_names() {
    let mut g = Grid::new(40, 1);
    for i in 0..21 {
        feed(&mut g, &format!("\x1b]4;{i};#{:06x}\x07\x1b[38;5;{i}mx", nth_color(i)));
    }
    let indices: String = (0..20).map(|i| format!(";{i}")).collect();
    feed(&mut g, &format!("\x1b]104{indices}\x07"));
    for i in 0..20 {
        assert_eq!(g.display_row(0)[i].fg, palette(i as u8) | FG_SET, "cell {i}");
    }
    assert_eq!(g.display_row(0)[20].fg, (nth_color(20) << 8) | FG_SET, "an index not named");
}

#[test]
fn text_of_an_osc_keeps_what_is_past_the_parameters_of_vte() {
    let text = (0..30).map(|i| i.to_string()).collect::<Vec<_>>().join(";");
    let mut g = Grid::new(20, 1);
    feed(&mut g, &format!("\x1b]0;{text}\x07"));
    assert_eq!(g.title, text);
    feed(&mut g, &format!("\x1b]777;notify;t;{text}\x1b\\"));
    assert_eq!(g.notification, Some(("t".to_string(), text.clone())));
    feed(&mut g, &format!("\x1b]9;{text}\x07"));
    assert_eq!(g.notification, Some((String::new(), text.clone())));
    feed(&mut g, &format!("\x1b]8;;https://example.com/{text}\x07x"));
    let cell = g.display_row(0)[0];
    assert_eq!(&*g.cell_link(&cell).unwrap().uri, format!("https://example.com/{text}"));
}

/// The byte that stands for a separator inside `Grid` must stay plain data.
#[test]
fn a_stray_byte_in_an_osc_does_not_separate_fields() {
    for fields in [0, 20] {
        let mut stream = b"\x1b]4".to_vec();
        for i in 0..fields {
            stream.extend_from_slice(format!(";{i};#111111").as_bytes());
        }
        stream.extend_from_slice(b";100;#222222\xff101;#333333\x07");
        let mut g = Grid::new(8, 1);
        let mut p = vte::Parser::new();
        for &b in &stream {
            g.feed_byte(&mut p, b);
        }
        assert_eq!(palette_with(&g.palette_override, 100), palette(100), "after {fields} pairs");
        assert_eq!(palette_with(&g.palette_override, 101), palette(101), "after {fields} pairs");
    }
}

#[test]
fn an_index_set_twice_in_one_osc_4_takes_the_last_color_everywhere() {
    let mut g = Grid::new(8, 1);
    feed(&mut g, "\x1b[31ma\x1b[32mb");
    feed(&mut g, "\x1b]4;1;#111111;1;#222222\x07\x1b[31mc");
    let row = g.display_row(0);
    assert_eq!((row[0].fg, row[2].fg), (0x2222_2200 | FG_SET, 0x2222_2200 | FG_SET));
    assert_eq!(row[1].fg, palette(2) | FG_SET);
    // Away and back again in one sequence.
    feed(&mut g, "\x1b]4;1;#333333;1;#222222\x07");
    assert_eq!(g.display_row(0)[0].fg, 0x2222_2200 | FG_SET);
    // Two entries still swap: neither follows the other's change.
    feed(&mut g, "\x1b]4;1;#111111;2;#222222\x07\x1b[31md\x1b[32me");
    feed(&mut g, "\x1b]4;1;#222222;2;#111111\x07");
    let row = g.display_row(0);
    assert_eq!((row[3].fg, row[4].fg), (0x2222_2200 | FG_SET, 0x1111_1100 | FG_SET));
}

/// Ways to open an OSC string. vte stays in its escape state over C0 controls
/// (executing them), `ESC`, DEL and 8-bit bytes; the others open one while vte
/// is still inside another sequence.
const OSC_OPENINGS: &[&[u8]] = &[
    b"\x1b]",
    b"\x1b\x00]",
    b"\x1b\x07]",
    b"\x1b\r\n]",
    b"\x1b\x1b]",
    b"\x1b\x7f]",
    b"\x1b\x80\xff]",
    b"\x1b\x00\x1b\x00]",
    b"\x1b]0;a\x1b\x00]",
    b"\x1bP1$r\x1b\x00]",
    b"\x1b_apc\x1b\x00]",
    b"\x1b_apc\x1b]",
    b"\x1b\x00_apc\x1b]",
    b"\x1bXsos\x1b\x00]",
    b"\x1b[3\x1b\x00]",
    b"\x1b(\x1b\x00]",
    b"\xc3\x1b\x00]",
];

#[test]
fn a_cancelled_osc_is_dropped_however_it_was_opened() {
    for opening in OSC_OPENINGS {
        for cancel in [0x18, 0x1a] {
            let mut stream = opening.to_vec();
            stream.extend_from_slice(b"0;cancelled");
            stream.push(cancel);
            stream.extend_from_slice(b"Z");
            feed_cut_everywhere(&stream, |g| {
                assert_ne!(g.title, "cancelled", "{opening:?}");
                assert!(g.osc_len.is_none(), "{opening:?}");
                assert!(screen(g).concat().contains('Z'), "{opening:?}");
            });
            // The same string ended instead of cancelled is obeyed.
            let end = stream.len() - 2;
            stream[end] = 0x07;
            feed_cut_everywhere(&stream, |g| assert_eq!(g.title, "cancelled", "{opening:?}"));
        }
    }
}

#[test]
fn an_oversized_osc_is_dropped_however_it_was_opened() {
    let filler = vec![b'x'; super::control::MAX_OSC_BYTES];
    for opening in OSC_OPENINGS {
        for batched in [false, true] {
            let mut g = Grid::new(40, 4);
            let mut p = vte::Parser::new();
            for chunk in [*opening, b"0;", &filler, b"\x07Z"] {
                let mut off = 0;
                while off < chunk.len() {
                    if batched {
                        off += g.feed_bytes(&mut p, &chunk[off..]);
                    } else {
                        g.feed_byte(&mut p, chunk[off]);
                        off += 1;
                    }
                }
            }
            assert!(!g.title.starts_with('x'), "{opening:?}");
            assert!(screen(&g).concat().contains('Z'), "{opening:?}");
        }
    }
}

/// vte has to be told where a string ends although Grid takes the APC that
/// follows: it would otherwise collect everything after it.
#[test]
fn an_apc_leaves_no_string_or_sequence_open_in_vte() {
    for before in [&b""[..], b"\x1b]0;t", b"\x1b]0;t\x1b\x00", b"\x1bP1$r", b"\x1b[3", b"\x1b(", b"\x1b\x1b", b"\x1b\x00", b"\x1b_a\x1b"] {
        let mut stream = before.to_vec();
        stream.extend_from_slice(b"\x1b_apc\x1b\\Z");
        feed_cut_everywhere(&stream, |g| {
            assert!(screen(g).concat().contains('Z'), "after {before:?}: {:?}", screen(g));
        });
    }
}

#[test]
fn an_apc_is_taken_after_a_control_between_esc_and_underscore() {
    for opening in [&b"\x1b\x00_"[..], b"\x1b\r\n_", b"\x1b\x7f_", b"\x1b_x\x1b_"] {
        let mut stream = opening.to_vec();
        stream.extend_from_slice(b"Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\");
        feed_cut_everywhere(&stream, |g| {
            assert_eq!(String::from_utf8_lossy(&g.response), "\x1b_Gi=31;OK\x1b\\", "{opening:?}");
        });
    }
}

#[test]
fn clearing_the_screen_between_esc_and_the_next_byte_ends_the_osc() {
    let mut g = Grid::new(40, 4);
    let mut p = vte::Parser::new();
    for &b in b"\x1b]0;title\x1b" {
        g.feed_byte(&mut p, b);
    }
    g.clear_screen_and_history();
    for &b in b"\\Z" {
        g.feed_byte(&mut p, b);
    }
    assert_eq!(g.title, "title");
    assert_eq!(screen(&g)[0], "Z");
}

fn feed_all(g: &mut Grid, p: &mut vte::Parser, bytes: &[u8], batched: bool) {
    let mut off = 0;
    while off < bytes.len() {
        if batched {
            off += g.feed_bytes(p, &bytes[off..]);
        } else {
            g.feed_byte(p, bytes[off]);
            off += 1;
        }
    }
}

#[test]
fn an_apc_cut_off_by_clearing_the_screen_is_swallowed() {
    // Transmit, display and query: a dispatch would leave all three.
    let apc = b"\x1b_Ga=T,i=7,s=1,v=1,f=24;AAAA\x1b\\";
    for at in 2..apc.len() {
        for batched in [false, true] {
            let mut g = Grid::new(40, 4);
            let mut p = vte::Parser::new();
            feed_all(&mut g, &mut p, &apc[..at], batched);
            g.clear_screen_and_history();
            feed_all(&mut g, &mut p, &apc[at..], batched);
            assert!(g.apc_buf.is_empty(), "cleared at {at}");
            feed_all(&mut g, &mut p, b"Z", batched);
            assert_eq!(screen(&g)[0], "Z", "cleared at {at}");
            assert!(g.graphics.image(7).is_none() && g.response.is_empty(), "cleared at {at}");
        }
    }
}

/// The next byte after `apc_start` passes finds the APC timed out.
fn stall_apc(g: &mut Grid) {
    g.apc_start = Some(std::time::Instant::now() - std::time::Duration::from_secs(6));
}

#[test]
fn a_timed_out_apc_is_swallowed_to_its_end() {
    // Stalled before the first byte, after 1 KiB, and with its `ESC` held back.
    let long = [b"Ga=q,i=31,s=1,v=1,f=24;".as_slice(), &[b'A'; 2048]].concat();
    for (sent, rest) in [
        (&b""[..], [&long[..], b"\x1b\\"].concat()),
        (&long[..1024], [&long[1024..], b"\x1b\\"].concat()),
        (b"\x1b", b"\\".to_vec()),
    ] {
        for end in [&rest[..], b"AAAA\x18", b"AAAA\x1a"] {
            if sent == b"\x1b" && end != &rest[..] {
                continue;
            }
            let stream = [end, b"Z"].concat();
            for cut in 0..=stream.len().min(40) {
                for batched in [false, true] {
                    let mut g = Grid::new(40, 4);
                    let mut p = vte::Parser::new();
                    feed_all(&mut g, &mut p, b"\x1b_", batched);
                    feed_all(&mut g, &mut p, sent, batched);
                    stall_apc(&mut g);
                    feed_all(&mut g, &mut p, &stream[..cut], batched);
                    feed_all(&mut g, &mut p, &stream[cut..], batched);
                    assert_eq!(screen(&g)[0], "Z", "{} sent, cut {cut}", sent.len());
                    assert!(g.response.is_empty() && g.apc_buf.is_empty());
                }
            }
        }
    }
}

#[test]
fn an_apc_over_the_limit_is_swallowed_to_its_end() {
    for batched in [false, true] {
        let mut g = Grid::new(40, 4);
        let mut p = vte::Parser::new();
        feed_all(&mut g, &mut p, b"\x1b_", batched);
        g.apc_buf = vec![b'A'; super::control::MAX_IMAGE_STRING];
        feed_all(&mut g, &mut p, b"AAAA", batched);
        assert_eq!(g.apc_buf.capacity(), 0, "the buffer is released");
        feed_all(&mut g, &mut p, b"AAAA\x1b\\Z", batched);
        assert_eq!(screen(&g)[0], "Z");
    }
}

/// A program that died in the middle of an image must not take the shell's
/// output with it: as for an OSC, any `ESC` ends what is being discarded.
#[test]
fn a_prompt_after_a_stalled_apc_shows_from_its_first_escape() {
    for prompt in [&b"\x1b[?2004h$ "[..], b"\x1b]0;title\x07$ ", b"\x1b[1m$\x1b[0m "] {
        for batched in [false, true] {
            let mut g = Grid::new(40, 4);
            let mut p = vte::Parser::new();
            feed_all(&mut g, &mut p, b"\x1b_", batched);
            stall_apc(&mut g);
            feed_all(&mut g, &mut p, prompt, batched);
            assert_eq!(screen(&g)[0].trim_end(), "$", "{prompt:?}");
        }
    }
}

/// A program that died in a string, in front of a shell that prints no `ESC`.
#[test]
fn clearing_the_screen_ends_a_string_already_being_discarded() {
    for batched in [false, true] {
        // A live APC: the first clear discards it, the second lets output through.
        let mut g = Grid::new(40, 4);
        let mut p = vte::Parser::new();
        feed_all(&mut g, &mut p, b"\x1b_Ga=T;AAAA", batched);
        g.clear_screen_and_history();
        feed_all(&mut g, &mut p, b"$ ", batched);
        assert_eq!(screen(&g)[0], "", "still discarded");
        g.clear_screen_and_history();
        feed_all(&mut g, &mut p, b"$ ", batched);
        assert_eq!(screen(&g)[0].trim_end(), "$");

        // After a timeout the first clear is enough.
        for opening in [&b"\x1b_"[..], b"\x1b]"] {
            let mut g = Grid::new(40, 4);
            let mut p = vte::Parser::new();
            feed_all(&mut g, &mut p, opening, batched);
            let past = Some(std::time::Instant::now() - std::time::Duration::from_secs(6));
            if g.osc_len.is_some() {
                g.osc_start = past;
            } else {
                g.apc_start = past;
            }
            feed_all(&mut g, &mut p, b"$ ", batched);
            assert_eq!(screen(&g)[0], "", "{opening:?}");
            g.clear_screen_and_history();
            feed_all(&mut g, &mut p, b"$ ", batched);
            assert_eq!(screen(&g)[0].trim_end(), "$", "{opening:?}");
        }

        // An `ESC` held back inside the discarded APC still counts.
        let mut g = Grid::new(40, 4);
        let mut p = vte::Parser::new();
        feed_all(&mut g, &mut p, b"\x1b_x\x1b", batched);
        g.clear_screen_and_history();
        g.clear_screen_and_history();
        feed_all(&mut g, &mut p, b"[1mZ", batched);
        assert_eq!(screen(&g)[0], "Z");
    }
}

/// A program that died in an OSC: the timeout is only checked every 1024th
/// byte, and a prompt is far shorter.
#[test]
fn clearing_the_screen_ends_an_osc_older_than_the_timeout() {
    let past = std::time::Instant::now() - std::time::Duration::from_secs(6);
    for opening in OSC_OPENINGS {
        for batched in [false, true] {
            // With its `ESC \\` or `BEL` still to come, nothing of the string is kept.
            let mut g = Grid::new(40, 4);
            let mut p = vte::Parser::new();
            g.clipboard_request = Some("keep".into());
            feed_all(&mut g, &mut p, opening, batched);
            feed_all(&mut g, &mut p, b"52;c;YWJj", batched);
            g.osc_start = Some(past);
            g.clear_screen_and_history();
            g.clear_screen_and_history();
            feed_all(&mut g, &mut p, b"$ ", batched);
            assert_eq!(screen(&g)[0].trim_end(), "$", "{opening:?}");
            assert_eq!(g.clipboard_request.as_deref(), Some("keep"), "{opening:?}");
            // The parser is out of the string too.
            feed_all(&mut g, &mut p, b"\x1b]0;next\x07", batched);
            assert_eq!(g.title, "next", "{opening:?}");
        }
    }
}

/// A slow program may still be sending a string that has not timed out.
#[test]
fn clearing_the_screen_keeps_a_young_osc() {
    let mut g = Grid::new(40, 4);
    let mut p = vte::Parser::new();
    feed_all(&mut g, &mut p, b"\x1b]0;ti", false);
    g.clear_screen_and_history();
    feed_all(&mut g, &mut p, b"tle\x07", false);
    assert_eq!(g.title, "title");
    assert_eq!(screen(&g)[0], "");
}

/// A chunk that is cut off takes its transfer with it, or the next image
/// would be read as the rest of it.
#[test]
fn an_apc_cut_off_ends_its_chunked_transfer() {
    for chunk in [&b"\x1b_Ga=T,i=7,s=1,v=1,f=24,m=1;AA"[..], b"\x1b_Gm=0;AA"] {
        let mut g = Grid::new(40, 4);
        feed(&mut g, "\x1b_Ga=T,i=7,s=1,v=1,f=24,m=1;AA\x1b\\");
        let mut p = vte::Parser::new();
        feed_all(&mut g, &mut p, chunk, false);
        g.clear_screen_and_history();
        feed_all(&mut g, &mut p, b"\x1b\\\x1b_Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\", false);
        assert_eq!(String::from_utf8_lossy(&g.response), "\x1b_Gi=31;OK\x1b\\", "{chunk:?}");
        assert!(g.graphics.image(7).is_none());
    }
}

/// What a plain vte parser is given to do, byte by byte.
#[derive(Default)]
struct PlainVte {
    dispatched: bool,
    printed_z: bool,
    title: String,
    cancel: bool,
}

impl vte::Perform for PlainVte {
    fn print(&mut self, c: char) {
        self.printed_z |= c == 'Z';
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell: bool) {
        self.dispatched = true;
        if !self.cancel && params.len() > 1 && params[0] == b"0" {
            let joined = params[1..].join(&b';');
            if let Ok(title) = std::str::from_utf8(&joined)
                && !title.trim().is_empty()
            {
                self.title = title.trim().to_string();
            }
        }
    }
}

impl PlainVte {
    fn after(stream: &[u8]) -> (Self, vte::Parser) {
        let (mut seen, mut parser) = (Self::default(), vte::Parser::new());
        for &b in stream {
            seen.cancel = matches!(b, 0x18 | 0x1a);
            parser.advance(&mut seen, &[b]);
        }
        (seen, parser)
    }
}

#[test]
fn random_string_openings_agree_with_a_plain_vte_parser() {
    const PIECES: [&[u8]; 22] = [
        b"\x1b", b"\x1b", b"\x1b", b"\x00", b"\r", b"\x07", b"\x18", b"\x1a", b"\x7f", b"\x80", b"\xc3",
        b"]", b"]0;", b"P", b"_", b"X", b"[", b"(", b"\\", b"1", b";", b"a",
    ];
    for seed in 1..=crate::test_rng::rounds(2000) {
        let mut rng = crate::test_rng::Rng::new(seed);
        let stream: Vec<u8> = (0..1 + rng.below(30)).flat_map(|_| rng.pick(&PIECES).iter().copied()).collect();
        let mut g = Grid::new(40, 4);
        let mut p = vte::Parser::new();
        for (i, &b) in stream.iter().enumerate() {
            g.feed_byte(&mut p, b);
            let prefix = &stream[..=i];
            // BEL dispatches exactly when the parser is inside an OSC.
            let (mut seen, mut plain) = PlainVte::after(prefix);
            seen.dispatched = false;
            plain.advance(&mut seen, b"\x07");
            assert_eq!(g.osc_len.is_some(), seen.dispatched, "inside an OSC after {prefix:?}");
            if g.ground && g.osc_len.is_none() && g.apc_state == 0 {
                let (mut seen, mut plain) = PlainVte::after(prefix);
                seen.printed_z = false;
                plain.advance(&mut seen, b"Z");
                assert!(seen.printed_z, "not in ground after {prefix:?}");
            }
        }
        // End what is open, so that both have seen the same strings.
        let mut ended = stream.clone();
        ended.extend_from_slice(b"\x1b\\");
        for &b in b"\x1b\\" {
            g.feed_byte(&mut p, b);
        }
        assert_eq!(g.title, PlainVte::after(&ended).0.title, "title after {stream:?}");

        let mut batched = Grid::new(40, 4);
        let mut batched_parser = vte::Parser::new();
        let cut = rng.below(ended.len() + 1);
        for chunk in [&ended[..cut], &ended[cut..]] {
            let mut off = 0;
            while off < chunk.len() {
                off += batched.feed_bytes(&mut batched_parser, &chunk[off..]);
            }
        }
        assert_eq!((screen(&batched), &batched.title, &batched.response), (screen(&g), &g.title, &g.response), "{stream:?} cut at {cut}");
    }
}

/// One line holding a single placeholder cell of image `id`.
fn placeholder_line(id: u32) -> String {
    format!("\x1b[38;2;0;0;{id}m\u{10EEEE}\x1b[0m\r\n")
}

const PH_ROWS: usize = 4;

/// A 10x4 grid keeping `history` rows, with a virtual placement of each image.
fn placeholder_grid(history: usize, ids: &[u32]) -> Grid {
    let mut g = Grid::new(10, PH_ROWS);
    g.scrollback = history;
    for &id in ids {
        g.graphics.insert(id, 8, 16, vec![0; 8 * 16 * 4]);
        g.place_virtual(id, 1, 1, 0, 0);
    }
    g
}

fn virtual_ids(g: &Grid) -> Vec<u32> {
    g.graphics.virtuals.iter().map(|v| v.image_id).collect()
}

#[test]
fn linefeeds_over_a_history_of_placeholders_do_not_rescan_it_each_time() {
    const HISTORY: usize = 200;
    for placements in [1, 1024] {
        let mut g = placeholder_grid(HISTORY, &[1]);
        for pid in 1..placements {
            g.place_virtual(1, 1, 1, 0, pid);
        }
        let line = placeholder_line(1);
        feed(&mut g, &line.repeat(HISTORY + PH_ROWS));
        for n in [HISTORY, 4 * HISTORY] {
            let output = line.repeat(n);
            let ((), cost) = crate::test_cost::measure(|| feed(&mut g, &output));
            // A scan per history's worth of rows: a few cells per linefeed.
            let bound = 2 * (n + HISTORY) * g.cols;
            assert!(cost <= bound as u64, "{n} linefeeds, {placements} placements: {cost} cells scanned, bound {bound}");
        }
        assert_eq!(g.graphics.virtuals.len(), placements as usize, "referenced placements are kept");
    }
}

/// A placeholder whose image is gone costs the scan no more than any cell: the
/// lock is held for it, on the UI thread at each step of a resize.
#[test]
fn a_scan_over_placeholders_of_deleted_images_reads_each_cell_once() {
    const HISTORY: usize = 200;
    for live in [1, 1000] {
        let mut g = placeholder_grid(HISTORY, &[]);
        g.graphics.insert(0x0A_0000, 1, 1, vec![0; 4]);
        // Another deleted image in each row.
        feed(&mut g, &(0..HISTORY + PH_ROWS).map(|i| placeholder_line(1 + i as u32 % 250).replace("\u{10EEEE}", &"\u{10EEEE}".repeat(9))).collect::<String>());
        let cells = (g.history + g.rows) * g.cols;
        for pid in 0..live {
            g.place_virtual(0x0A_0000, 1, 1, 0, pid);
        }
        assert_eq!(g.graphics.virtuals.len(), live as usize);
        let compared = super::images::COLORS_COMPARED.get();
        let ((), cost) = crate::test_cost::measure(|| g.prune_dead_virtuals());
        assert!(cost <= cells as u64, "{live} placements: {cost} of {cells} cells read");
        let compared = super::images::COLORS_COMPARED.get() - compared;
        assert_eq!(compared, 0, "{live} placements: the palette is searched for each cell");
        assert!(g.graphics.virtuals.is_empty(), "nothing shows it");
    }
}

/// The scan keeps exactly the placements that `placeholder_ids`, which finds
/// the image to draw, returns for some cell.
#[test]
fn a_scan_keeps_the_placements_that_some_placeholder_shows() {
    let mut r = crate::test_rng::Rng::new(0x5CA_0214);
    // Ids below 256 are also reached by a palette color; 0x0100_0005 needs its
    // high byte. 0xCD0000 is the color of index 1 set below, and 9 shares it.
    const IDS: [u32; 7] = [1, 5, 9, 200, 0x0100_0005, 0xCD_0000, 0x0212_3456];
    let mut kept = 0;
    for round in 0..crate::test_rng::rounds(300) {
        let mut g = Grid::new(10, PH_ROWS);
        feed(&mut g, "\x1b]4;1;#cd0000;9;#cd0000\x07");
        for _ in 0..1 + r.below(6) {
            let id = *r.pick(&IDS);
            if g.graphics.image(id).is_none() {
                g.graphics.insert(id, 1, 1, vec![0; 4]);
            }
            g.place_virtual(id, 1, 1, 0, r.below(3) as u32);
        }
        for i in 0..r.below(12) {
            let id = *r.pick(&IDS);
            let msb = char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[(id >> 24) as usize]).unwrap();
            let color = match id & 0xFF_FFFF {
                low @ 0..=255 if r.below(2) == 0 => format!("38;5;{low}"),
                low => format!("38;2;{};{};{}", low >> 16, low >> 8 & 0xFF, low & 0xFF),
            };
            let under = ["59", "58;2;0;0;1", "58;2;0;0;2"][r.below(3)];
            let marks = if id >> 24 == 0 && r.below(2) == 0 { String::new() } else { format!("\u{305}\u{305}{msb}") };
            feed(&mut g, &format!("\x1b[{color};{under}m\u{10EEEE}{marks}\x1b[0m{}", ["", "\r\n", "\x1b[m\u{10EEEE}"][i % 3]));
        }
        let shown: Vec<(u32, u32)> = g.cells.iter().filter(|c| c.codepoint & PH_FLAG != 0).filter_map(|c| g.placeholder_ids(c)).collect();
        let mut want = g.graphics.virtuals.clone();
        want.retain(|v| shown.iter().any(|&(id, pid)| id == v.image_id && (pid == v.placement_id || pid == 0 || v.placement_id == 0)));
        g.prune_dead_virtuals();
        assert_eq!(g.graphics.virtuals, want, "round {round}, shown {shown:x?}");
        kept += want.len();
    }
    assert!(kept > 0);
}

#[test]
fn a_placement_outliving_a_recent_scan_is_released_within_one_history() {
    const HISTORY: usize = 20;
    let mut g = placeholder_grid(HISTORY, &[1, 2, 3]);
    feed(&mut g, &placeholder_line(1));
    feed(&mut g, &placeholder_line(2));
    // Fill the history until the row of image 1 is the next to leave it.
    feed(&mut g, &"\r\n".repeat(HISTORY + PH_ROWS - 3));
    assert_eq!(virtual_ids(&g), [1, 2, 3]);
    // Image 3 stays on the newest rows.
    feed(&mut g, &placeholder_line(3));
    assert_eq!(virtual_ids(&g), [2, 3], "released with its row");
    // The row of image 2 leaves right after that scan.
    feed(&mut g, "\r\n");
    feed(&mut g, &"\r\n".repeat(HISTORY - PH_ROWS));
    feed(&mut g, &placeholder_line(3));
    feed(&mut g, &"\r\n".repeat(PH_ROWS));
    assert_eq!(virtual_ids(&g), [3], "released at most a history later, the referenced one kept");
}

#[test]
fn reflow_and_clear_history_release_placements_at_once_after_a_scan() {
    const HISTORY: usize = 20;
    let resize: fn(&mut Grid) = |g| g.resize(8, 4);
    let clear: fn(&mut Grid) = Grid::clear_history;
    for (name, release) in [("reflow", resize), ("clear", clear)] {
        let mut g = placeholder_grid(HISTORY, &[1, 2, 3]);
        feed(&mut g, &placeholder_line(1));
        feed(&mut g, &placeholder_line(2));
        feed(&mut g, &"\r\n".repeat(HISTORY + PH_ROWS - 3));
        feed(&mut g, &placeholder_line(3));
        // Image 2 has no cell left, but a scan has just run.
        feed(&mut g, "\r\n");
        assert_eq!(virtual_ids(&g), [2, 3], "{name}: not scanned again yet");
        release(&mut g);
        assert_eq!(virtual_ids(&g), [3], "{name}");
    }
}

/// A 4x3 grid with image 7: two frames of a very long gap each, running from
/// its second frame, so which frame shows does not depend on the clock. It has
/// a virtual placement of one cell.
fn animated_virtual_grid() -> Grid {
    let mut g = Grid::new(4, 3);
    g.cell_px = (10, 20);
    feed(&mut g, "\x1b_Ga=t,f=24,s=1,v=1,i=7,q=2;/wAA\x1b\\\x1b_Ga=f,f=24,i=7,z=1000000000,q=2;AP8A\x1b\\");
    feed(&mut g, "\x1b_Ga=a,i=7,r=1,z=1000000000,q=2\x1b\\\x1b_Ga=a,i=7,s=3,c=2,v=1,q=2\x1b\\");
    feed(&mut g, "\x1b_Ga=p,U=1,i=7,c=1,r=1,q=2\x1b\\");
    g
}

/// Image 7's placeholder at the cursor.
fn animated_placeholder() -> String {
    let d = char::from_u32(crate::terminal::graphics::PLACEHOLDER_DIACRITICS[0]).unwrap();
    format!("\x1b[38;5;7m\u{10EEEE}{d}{d}\x1b[0m")
}

fn has_frame_timer(g: &Grid) -> bool {
    g.next_image_frame(std::time::Instant::now()).is_some()
}

/// The frame timer runs and the image is drawn with its current (second) frame.
fn assert_plays(g: &Grid, what: &str) {
    let now = std::time::Instant::now();
    assert!(g.next_image_frame(now).is_some(), "{what}: timer");
    let mut drawn = Vec::new();
    g.visible_images(&mut drawn);
    let image = g.graphics.image(7).unwrap();
    assert_ne!(image.shown(now).0, image.key, "{what}: not the root frame");
    assert!(!drawn.is_empty(), "{what}: drawn");
    assert!(drawn.iter().all(|d| d.key == image.shown(now).0), "{what}: current frame");
}

#[test]
fn animated_placeholders_run_the_timer_only_while_in_view() {
    let mut g = animated_virtual_grid();
    assert!(!has_frame_timer(&g), "no placeholder printed yet");
    feed(&mut g, &animated_placeholder());
    assert_plays(&g, "on screen");

    feed(&mut g, "\r\n\r\n\r\n");
    assert!(!has_frame_timer(&g), "scrolled off by output");
    g.scroll_display(1);
    assert_plays(&g, "scrolled back");
    g.scroll_display(-1);
    assert!(!has_frame_timer(&g), "back at the bottom");
}

#[test]
fn a_partly_scrolled_row_of_placeholders_keeps_the_timer() {
    let mut g = animated_virtual_grid();
    // History above the placeholder, which is on the bottom row.
    feed(&mut g, &format!("\r\n\r\n\r\n{}", animated_placeholder()));
    assert!(g.scroll_pixels(5.0, 20.0), "a quarter row up: the bottom row is still partly shown");
    assert!(g.scroll_fraction > 0.0);
    assert_plays(&g, "partial row");
}

#[test]
fn a_placement_only_in_the_partly_scrolled_row_runs_the_timer() {
    let mut g = animated_virtual_grid();
    // History above the placement, which is on the bottom row.
    feed(&mut g, "\r\n\r\n\r\n\x1b_Ga=p,i=7,c=1,r=1,q=2\x1b\\");
    assert!(g.scroll_pixels(5.0, 20.0), "a quarter row up");
    assert!(g.scroll_fraction > 0.0);
    assert_plays(&g, "partial row");
}

#[test]
fn overwritten_animated_placeholders_stop_the_timer_until_printed_again() {
    let mut g = animated_virtual_grid();
    feed(&mut g, &animated_placeholder());
    feed(&mut g, "\rx");
    assert!(!has_frame_timer(&g), "overwritten");
    feed(&mut g, &animated_placeholder());
    assert_plays(&g, "printed again");
}

#[test]
fn animated_placeholders_run_the_timer_only_on_the_active_screen() {
    let mut g = animated_virtual_grid();
    feed(&mut g, &animated_placeholder());
    feed(&mut g, "\x1b[?1049h");
    assert!(!has_frame_timer(&g), "primary screen's placeholder behind the alternate screen");
    feed(&mut g, &animated_placeholder());
    assert_plays(&g, "alternate screen");
    feed(&mut g, "\x1b[2J\x1b[?1049l");
    assert_plays(&g, "primary screen again");

    feed(&mut g, "\x1b[2J\x1b[?1047h\x1b[H");
    feed(&mut g, &animated_placeholder());
    feed(&mut g, "\x1b[?47l");
    assert!(!has_frame_timer(&g), "alternate screen's placeholder behind the primary screen");
}

#[test]
fn animated_image_with_both_placements_runs_the_timer_while_either_shows() {
    // Only the normal placement, as before: in view, then scrolled off.
    let mut g = animated_virtual_grid();
    feed(&mut g, "\x1b_Ga=p,i=7,c=1,r=1,q=2\x1b\\");
    assert!(has_frame_timer(&g), "normal placement in view");
    feed(&mut g, "\r\n\r\n\r\n\r\n");
    assert!(!has_frame_timer(&g), "normal placement scrolled off");

    feed(&mut g, &animated_placeholder());
    assert!(has_frame_timer(&g), "placeholder in view, normal placement not");
    feed(&mut g, "\rx\x1b[H\x1b_Ga=p,i=7,c=1,r=1,q=2\x1b\\");
    assert!(has_frame_timer(&g), "normal placement in view, placeholder not");
    feed(&mut g, "\x1b[3B\n\n\n\n");
    assert!(!has_frame_timer(&g), "neither in view");
}

#[test]
fn the_frame_timer_looks_at_the_visible_cells_at_most_once_and_only_when_needed() {
    let now = std::time::Instant::now();
    let looked_at = |g: &Grid| crate::test_cost::measure(|| g.next_image_frame(now)).1;

    let mut g = animated_virtual_grid();
    feed(&mut g, &"\r\n".repeat(20));
    feed(&mut g, &animated_placeholder().repeat(12));
    assert!(looked_at(&g) <= 12, "one look at the 4x3 screen");
    assert_eq!(crate::test_alloc::allocations(|| { std::hint::black_box(g.next_image_frame(now)); }), 0);

    // A stopped animation and a still image need no look at all.
    feed(&mut g, "\x1b_Ga=a,i=7,s=1,q=2\x1b\\");
    assert_eq!(looked_at(&g), 0, "stopped");
    feed(&mut g, "\x1b_Ga=t,f=24,s=1,v=1,i=7,q=2;/wAA\x1b\\\x1b_Ga=p,U=1,i=7,c=1,r=1,q=2\x1b\\");
    assert_eq!(looked_at(&g), 0, "still image");
}

/// Feed `stream` cut at every byte with `local` shown in between, and hand the
/// grid to `check` with the cut.
fn feed_with_local_text(stream: &[u8], local: &str, mut check: impl FnMut(&Grid, usize)) {
    for batched in [false, true] {
        for cut in 0..=stream.len() {
            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, &stream[..cut], batched);
            g.feed_local(local);
            assert!(screen(&g).concat().contains("Thinking..."), "{local:?} at {cut} of {stream:?}");
            feed_all(&mut g, &mut p, &stream[cut..], batched);
            check(&g, cut);
        }
    }
}

/// Text of the AI bridge; what the PTY's parser waits for may not eat its start.
const LOCAL_TEXTS: [&str; 3] = ["\r\x1b[2KThinking...", "\x1b[2K\rThinking...", "Thinking..."];

#[test]
fn local_text_leaves_the_sequence_the_pty_is_in_alone() {
    type Seen = fn(&Grid) -> String;
    let title: Seen = |g| g.title.clone();
    let reply: Seen = |g| String::from_utf8_lossy(&g.response).into_owned();
    let pen: Seen = |g| format!("{:?}", g.cur.pen.fg);
    let cases: [(&str, &[u8], Seen); 8] = [
        ("OSC, BEL", b"\x1b]2;title\x07", title),
        ("OSC, ST", b"\x1b]2;title\x1b\\", title),
        ("OSC, many fields", b"\x1b]2;a;b;c;d;e;f;g;h;i;j;k;l;m;n;o;p;q;r\x07", title),
        ("cancelled OSC", b"\x1b]2;title\x18", title),
        ("APC", b"\x1b_Ga=q,i=1,s=1,v=1,f=24;AAAA\x1b\\", reply),
        ("DCS", b"\x1bP$qm\x1b\\", reply),
        ("DCS with a long body", b"\x1bP+q544e;544e;544e\x1b\\", reply),
        ("CSI", b"\x1b[38;5;196m", pen),
    ];
    for (name, sequence, seen) in cases {
        let mut alone = Grid::new(40, 4);
        feed_all(&mut alone, &mut vte::Parser::new(), sequence, false);
        let stream = [sequence, b"\r\nend"].concat();
        for local in LOCAL_TEXTS {
            feed_with_local_text(&stream, local, |g, cut| {
                assert_eq!(seen(g), seen(&alone), "{name} cut at {cut}, {local:?}");
                if cut <= sequence.len() {
                    assert_eq!(screen(g).join("|").trim_end_matches('|'), "Thinking...|end", "{name} cut at {cut}, {local:?}");
                }
            });
        }
    }
}

#[test]
fn local_text_inside_a_character_does_not_lose_it() {
    // Whole, and broken off by ASCII: one replacement character, then the text.
    for (stream, rest) in [("─".as_bytes(), "─"), (b"\xe2\x94ABCD", "\u{fffd}ABCD")] {
        for local in LOCAL_TEXTS {
            feed_with_local_text(stream, local, |g, cut| {
                if (1..3).contains(&cut) && cut < stream.len() {
                    assert_eq!(line(g, 0).trim_end(), format!("Thinking...{rest}"), "cut at {cut}, {local:?}");
                }
            });
        }
    }
}

#[test]
fn unfinished_local_text_does_not_reach_into_the_pty_stream() {
    for tail in ["\x1b", "\x1b[3", "\x1b]2;local", "\x1b_Gi=1", "\x1bP$q"] {
        for batched in [false, true] {
            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, b"a", batched);
            g.feed_local(&format!("b{tail}"));
            feed_all(&mut g, &mut p, b"]cdef", batched);
            assert_eq!(line(&g, 0).trim_end(), "ab]cdef", "{tail:?}");
            assert!(g.title.is_empty() && g.response.is_empty(), "{tail:?}");
        }
    }
}

#[test]
fn the_limits_of_a_string_hold_after_local_text() {
    let past = || Some(std::time::Instant::now() - std::time::Duration::from_secs(6));
    let filler = vec![b'A'; MAX_OSC_BYTES];
    for local in LOCAL_TEXTS {
        for batched in [false, true] {
            // Size limit of an OSC.
            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, b"\x1b]52;c;", batched);
            g.feed_local(local);
            feed_all(&mut g, &mut p, &filler, batched);
            // The discard of its rest outlives local text too.
            g.feed_local(local);
            feed_all(&mut g, &mut p, b"QUJD\x07Z", batched);
            assert_eq!(g.clipboard_request, None, "OSC limit, {local:?}");
            assert!(screen(&g).concat().ends_with("Thinking...Z"), "OSC limit, {local:?}: {:?}", screen(&g));

            // Timeout of an OSC and of an APC.
            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, b"\x1b]2;", batched);
            g.osc_start = past();
            g.feed_local(local);
            feed_all(&mut g, &mut p, &filler[..2048], batched);
            feed_all(&mut g, &mut p, b"\x07Z", batched);
            assert_eq!(g.title, "", "OSC timeout, {local:?}");
            assert_eq!(screen(&g).concat(), "Thinking...Z", "OSC timeout, {local:?}");

            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, b"\x1b_Ga=q,i=1,s=1,v=1,f=24;", batched);
            g.apc_start = past();
            g.feed_local(local);
            feed_all(&mut g, &mut p, &filler[..2048], batched);
            feed_all(&mut g, &mut p, b"\x1b\\Z", batched);
            assert!(g.response.is_empty(), "APC timeout, {local:?}");
            assert_eq!(screen(&g).concat(), "Thinking...Z", "APC timeout, {local:?}");

            // Size limit of a DCS.
            let (mut g, mut p) = (Grid::new(40, 4), vte::Parser::new());
            feed_all(&mut g, &mut p, b"\x1bP+q", batched);
            g.feed_local(local);
            feed_all(&mut g, &mut p, &filler[..2048], batched);
            feed_all(&mut g, &mut p, b"\x1b\\Z", batched);
            assert!(g.response.is_empty(), "DCS limit, {local:?}");
            assert_eq!(screen(&g).concat(), "Thinking...Z", "DCS limit, {local:?}");
        }
    }
}

/// What nushell up to 0.117 reports and prints: `133;B` ends the prompt command,
/// and the indicator follows the mark.
#[test]
fn a_prompt_indicator_after_the_input_mark_is_not_input() {
    // "> " and "NOR❯ " in base64, as for the two modes of vi.
    const INDICATORS: &str = "\x1b]778;t0k;init;direct;winch\x07\x1b]778;t0k;indicator;PiA=;Tk9S4p2vIA==\x07";
    let read = |prompt: &str| {
        let mut g = Grid::new(20, 8);
        g.ai.set_token("t0k");
        g.feed_local(&format!("{INDICATORS}{prompt}"));
        (g.full_prompt_input(), g.current_prompt_input())
    };
    let mark = "\x1b]133;A\x07CMD\x1b]133;B\x07";
    let both = |input: &str| (input.to_owned(), input.to_owned());
    assert_eq!(read(&format!("{mark}> yo why")), both("yo why"));
    assert_eq!(read(&format!("{mark}> ")), both(""));
    // Coloured, another mode, the second row of a prompt and a wrapped line.
    assert_eq!(read(&format!("{mark}\x1b[36m> \x1b[0myo why")), both("yo why"));
    assert_eq!(read(&format!("{mark}NOR❯ yo why")), both("yo why"));
    assert_eq!(read("\x1b]133;A\x07TOP\r\n\x1b]133;B\x07> yo why"), both("yo why"));
    assert_eq!(read(&format!("{mark}> yo {}", "w".repeat(30))).0, format!("yo {}", "w".repeat(30)));
    // What the user typed is not an indicator: not a second one, and none where
    // the shell printed it before the mark (nushell 0.118).
    assert_eq!(read(&format!("{mark}> > yo why")), both("> yo why"));
    assert_eq!(read("\x1b]133;A\x07CMD> \x1b]133;B\x07> yo why"), both("> yo why"));
    assert_eq!(read("\x1b]133;A\x07CMD NOR❯ \x1b]133;B\x07> yo why"), both("> yo why"));
    // A command takes them away: the next prompt may be another program's.
    let mut g = Grid::new(20, 8);
    g.ai.set_token("t0k");
    g.feed_local(&format!("{INDICATORS}\x1b]133;C\x07{mark}> yo why"));
    assert_eq!(g.full_prompt_input(), "> yo why");
    // Another shell that starts reports none.
    let mut g = Grid::new(20, 8);
    g.ai.set_token("t0k");
    g.feed_local(&format!("{INDICATORS}\x1b]778;t0k;init\x07{mark}> yo why"));
    assert_eq!(g.full_prompt_input(), "> yo why");
}

/// Region scrolls and line edits that stay inside the screen move text without
/// new line numbers: what is tied to a line follows its row.
#[test]
fn marks_and_selection_follow_their_rows_in_region_scrolls_and_line_edits() {
    // Prompts on rows 0, 2 and 5 of six; the one on row 2 is selected.
    let start = "p0\r\n\r\nrow2\r\n\r\n\r\n\x1b]133;A\x07p5";
    let cases: [(&str, &str, &[usize], Option<usize>); 6] = [
        ("region scrolls up", "\x1b[2;4r\x1b[4;1H\n", &[0, 1, 5], Some(1)),
        ("region scrolls down", "\x1b[2;4r\x1b[2;1H\x1bM", &[0, 3, 5], Some(3)),
        ("DL above", "\x1b[2;1H\x1b[M", &[0, 1, 4], Some(1)),
        ("IL above", "\x1b[2;1H\x1b[L", &[0, 3], Some(3)),
        ("DL of the line itself", "\x1b[3;1H\x1b[M", &[0, 4], None),
        ("DL at the first row", "\x1b[1;1H\x1b[M", &[1, 4], Some(1)),
    ];
    for (name, edit, prompts, selected) in cases {
        let mut g = Grid::new(10, 6);
        feed(&mut g, "\x1b]133;A\x07");
        feed(&mut g, &start.replace("row2", "\x1b]133;A\x07row2"));
        g.set_selection(Some(Selection { start: (2, 0), end: (2, 3) }));
        g.set_search_matches(vec![Selection { start: (2, 0), end: (2, 3) }]);
        feed(&mut g, edit);
        assert_eq!(g.prompts.iter().map(|p| p.prompt).collect::<Vec<_>>(), prompts, "{name}");
        assert_eq!(g.selected_text().as_deref(), selected.map(|_| "row2"), "{name}");
        for r in 0..6 {
            assert_eq!(g.is_selected(r, 0), selected == Some(r), "{name}: row {r}");
            assert_eq!(g.search_hits(r).at(0) != SearchHit::None, selected == Some(r), "{name}: hit on row {r}");
        }
    }
}

#[test]
fn a_selection_keeps_the_part_that_a_line_edit_leaves() {
    let select = |edit: &str| {
        let mut g = Grid::new(10, 4);
        feed(&mut g, "a\r\nb\r\nc\r\nd");
        g.set_selection(Some(Selection { start: (2, 0), end: (1, 0) }));
        feed(&mut g, edit);
        g.selected_text()
    };
    // The first selected line goes, and the last one.
    assert_eq!(select("\x1b[2;1H\x1b[M").as_deref(), Some("c"));
    assert_eq!(select("\x1b[1;3r\x1b[1;1H\x1b[L").as_deref(), Some("b"));
    // Both go.
    assert_eq!(select("\x1b[2;1H\x1b[2M"), None);
}

/// The marks of the line that is typed on move with it, and a command's output
/// is still found after the region around it has scrolled.
#[test]
fn input_and_output_marks_follow_their_rows_in_a_region() {
    let mut g = Grid::new(10, 6);
    feed(&mut g, "\r\n\x1b]133;A\x07$ c\r\n\x1b]133;C\x07one\r\ntwo\r\n\x1b]133;D\x07\x1b]133;A\x07$ \x1b]133;B\x07typed");
    feed(&mut g, "\x1b[1;1H\x1b[M\x1b[5;8H");
    assert_eq!(g.full_prompt_input(), "typed");
    assert_eq!(g.prompt_rows_above_cursor(), 1);
    assert_eq!(g.select_last_output().as_deref(), Some("one\ntwo"));
    // Its input line is deleted: there is no input to read.
    feed(&mut g, "\x1b[4;1H\x1b[M");
    assert!(!g.prompt_ready());
}

/// The main screen's marks stay while the alternate screen scrolls, and a
/// selection made on the alternate screen follows its text there.
#[test]
fn alternate_screen_scrolls_move_its_selection_and_no_prompt_mark() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "x\r\n\x1b]133;A\x07\x1b]133;B\x07\x1b[?1049h\x1b[3;1Halt");
    g.set_selection(Some(Selection { start: (2, 0), end: (2, 2) }));
    feed(&mut g, "\n");
    assert_eq!(g.selected_text().as_deref(), Some("alt"));
    assert!(g.is_selected(1, 0));
    assert_eq!((g.prompts[0].prompt, g.prompt_input_mark.map(|m| m.0)), (1, Some(1)));
}

/// A region scroll does not walk the marks that are in the scrollback for good.
#[test]
fn a_region_scroll_passes_over_the_marks_in_the_scrollback() {
    let mut g = Grid::new(10, 5);
    feed(&mut g, &"\x1b]133;A\x07\r\n".repeat(500));
    for region in ["\x1b[2;3r\x1b[3;1H\n", "\x1b[1;2r\x1b[2;1H\n"] {
        feed(&mut g, region);
        let ((), cost) = crate::test_cost::measure(|| feed(&mut g, "\n\n\n"));
        assert!(cost < 100, "{region:?}: {cost}");
    }
}

/// Marks come back to the screen when it grows, and then move again.
#[test]
fn a_mark_that_a_resize_brings_back_from_the_scrollback_follows_its_row() {
    let mut g = Grid::new(10, 3);
    feed(&mut g, "\x1b]133;A\x07a\r\n\x1b]133;A\x07b\r\n\r\n\r\n\x1b]133;A\x07c");
    // A region scroll while both older marks are in the scrollback.
    feed(&mut g, "\x1b[2;3r\x1b[3;1H\n\x1b[r");
    g.resize(10, 8);
    let top = g.lines_pushed;
    let row = |g: &Grid| g.prompts.iter().map(|p| p.prompt - top).collect::<Vec<_>>();
    assert_eq!(row(&g), [0, 1, 3]);
    feed(&mut g, "\x1b[1;1H\x1b[M");
    assert_eq!(screen(&g)[0], "b");
    assert_eq!(row(&g), [0, 2]);
}

/// A resize renumbers the lines. The links made after it, and after a clear,
/// still find the slots of the links that the clear dropped.
#[test]
fn new_links_work_after_a_resize_and_a_clear() {
    let link = |i: usize| format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\");
    let on_screen = (0..300).map(link).collect::<String>();
    let mut dropped = Vec::new();
    for (name, cols, rows, clear) in [
        ("narrower", 70, 24, "\x1b[H\x1b[2J"),
        ("wider", 100, 24, "\x1b[H\x1b[J"),
        ("shorter", 80, 20, "\x1b[H\x1b[2J"),
        ("taller", 80, 30, "\x1b[H\x1b[2J"),
    ] {
        let mut g = Grid::new(80, 24);
        feed_fast(&mut g, "y\r\n".repeat(9000).as_bytes());
        feed(&mut g, &on_screen);
        g.resize(cols, rows);
        // What a program draws for its new size, with the table still full.
        feed(&mut g, &link(300));
        feed(&mut g, clear);
        feed(&mut g, &"z\r\n".repeat(60));
        let mut shown = 0;
        for i in 0..200 {
            feed(&mut g, &format!("\x1b]8;;https://new.test/{i}\x1b\\x\x1b]8;;\x1b\\\r\n"));
            shown += usize::from(g.find_hyperlink_at(rows - 2, 0, None).is_some_and(|l| l.url == format!("https://new.test/{i}")));
        }
        if shown < 200 {
            dropped.push((name, 200 - shown));
        }
    }
    assert!(dropped.is_empty(), "links dropped of 200: {dropped:?}");
}

/// The slots of links that stay in the scrollback are kept through a resize.
#[test]
fn links_in_the_scrollback_keep_their_target_through_a_resize_and_a_clear() {
    for (cols, rows) in [(1, 24), (7, 24), (80, 10), (200, 40)] {
        let mut g = Grid::new(80, 24);
        for i in 0..100 {
            feed(&mut g, &format!("\x1b]8;;https://kept.test/{i}\x1b\\漢\x1b]8;;\x1b\\"));
        }
        feed(&mut g, &"\r\n".repeat(40));
        for i in 0..300 {
            feed(&mut g, &format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\"));
        }
        g.resize(cols, rows);
        feed(&mut g, "\x1b[H\x1b[2J");
        for i in 0..400 {
            feed(&mut g, &format!("\x1b]8;;https://new.test/{i}\x1b\\x\x1b]8;;\x1b\\\r\n"));
        }
        let kept: std::collections::BTreeSet<String> = (g.first_line()..g.lines_pushed + g.rows)
            .filter_map(|l| g.line_cells(l))
            .flatten()
            .filter_map(|c| g.cell_link(c))
            .map(|link| link.uri.to_string())
            .filter(|uri| uri.contains("kept"))
            .collect();
        assert_eq!(kept.len(), 100, "{cols}x{rows}");
    }
}

/// A blank row that was cut from a blank line still marked wrapped trims to
/// nothing: what is renumbered from it must not land below the lines after it.
#[test]
fn links_keep_their_target_when_a_resize_renumbers_a_line_trimmed_to_nothing() {
    let link = |i: usize| format!("\x1b]8;;https://old.test/{i}\x1b\\x\x1b]8;;\x1b\\");
    let links = |g: &Grid| -> Vec<String> {
        (g.first_line()..g.lines_pushed + g.rows)
            .filter_map(|l| g.line_cells(l))
            .flatten()
            .filter_map(|c| g.cell_link(c))
            .map(|l| l.uri.to_string())
            .filter(|uri| uri.contains("old"))
            .collect()
    };
    let mut g = Grid::new(80, 10);
    feed(&mut g, &"\r\n".repeat(12));
    feed(&mut g, &(0..255).map(link).collect::<String>());
    feed(&mut g, "\x1b[H\x1b[2J");
    feed(&mut g, &format!("{}漢x\x1b[1;79H\x1b[1K\x1b[2;1H\x1b[2K", "a".repeat(78)));
    feed(&mut g, "\x1b[10;1H\n\x1b[2;1H");
    feed(&mut g, &(255..260).map(link).collect::<String>());
    feed(&mut g, "\r\n");
    feed(&mut g, &(260..510).map(link).collect::<String>());
    feed(&mut g, "\x1b[10;1H");
    feed(&mut g, &"\r\n".repeat(60));
    let before = links(&g);
    g.resize(4, 10);
    feed(&mut g, &(600..603).map(link).collect::<String>().replace("old", "new"));
    assert_eq!(links(&g), before);
}

/// Whatever is drawn, erased and resized, a cell that carries a link carries
/// the one it was printed with. Each link goes on its own character.
#[test]
fn random_resizes_never_change_the_link_of_a_cell() {
    use crate::terminal::grid::storage::set_scrollback_limit;
    // U+0100..U+0250 takes one column, U+4E00 onwards two.
    let link = |ch: char| format!("\x1b]8;;https://t.test/{}\x1b\\{ch}\x1b]8;;\x1b\\", u32::from(ch));
    // Characters in turn, so that a burst is new links that fill the table.
    let next = std::cell::Cell::new(0);
    let (narrow, wide) = ((0x100, 0x150), (0x4E00, 0x3000));
    let burst = |(base, pool): (usize, usize), count: usize| -> String {
        let first = next.replace(next.get() + count);
        (first..first + count).map(|i| link(char::from_u32((base + i % pool) as u32).unwrap())).collect()
    };
    for seed in 1..=crate::test_rng::rounds(80) {
        let mut rng = crate::test_rng::Rng::new(seed);
        next.set(0);
        // Small, so that the scrollback is often full.
        set_scrollback_limit(Some(*rng.pick(&[4_000, 40_000, 1_000_000])));
        let (mut cols, mut rows) = (60 + rng.below(60), 6 + rng.below(8));
        let mut g = Grid::new(cols, rows);
        let mut done = Vec::new();
        for _ in 0..60 {
            let (row, col, n) = (1 + rng.below(rows), 1 + rng.below(cols), 1 + rng.below(cols));
            let op = match rng.below(14) {
                0 => burst(*rng.pick(&[narrow, wide]), 1 + rng.below(8)),
                // More than the table holds.
                1 => burst(*rng.pick(&[narrow, wide]), 256 + rng.below(40)),
                2 => "\r\n".repeat(1 + rng.below(6 * rows)),
                3 => "a".repeat(rng.below(cols * rows)) + "漢x",
                4 => format!("\x1b[{row};{col}H"),
                5 => format!("\x1b[{row};{col}H\x1b[{}K", rng.below(3)),
                6 => format!("\x1b[{n}{}", rng.pick(&['X', '@', 'P'])),
                7 => format!("\x1b[4h{}{}\x1b[4l", link('\u{100}'), "b".repeat(n)),
                8 => rng.pick(&["\x1b[H\x1b[2J", "\x1b[J", "\x1b[L", "\x1b[M"]).to_string(),
                9 => rng.pick(&["\x1b[?1049h", "\x1b[?1049l"]).to_string(),
                // Links made while a blank row, wrapped into by a blank one,
                // is at the top, then more than the table holds below them.
                10 => {
                    // Wide enough that the burst below does not scroll.
                    (cols, rows) = (80 + rng.below(40), 8 + rng.below(6));
                    g.resize(cols, rows);
                    // The wide character lets `EL 1` empty the row from one column
                    // short of its end, which keeps the row marked as wrapped.
                    let text = "a".repeat(cols - 2);
                    let setup = format!("\x1b[H{text}漢x\x1b[1;{}H\x1b[1K\x1b[2;1H\x1b[2K", cols - 1);
                    // A screen of links that is cleared, so that its slots come free.
                    let cleared = burst(narrow, 255);
                    let (few, many) = (burst(narrow, 1 + rng.below(8)), burst(narrow, 250 + rng.below(20)));
                    let (clear, away) = ("\x1b[H\x1b[2J", "\r\n".repeat(6 * rows));
                    done.push(format!("resize {cols}x{rows}"));
                    format!("{clear}{cleared}{clear}{setup}\x1b[{rows};1H\n\x1b[2;1H{few}\r\n{many}{away}")
                }
                // One line into the scrollback.
                11 => format!("\x1b[{rows};1H\n\x1b[{row};1H"),
                _ => {
                    // Wide to very narrow moves a line furthest.
                    let widest = *rng.pick(&[6, 60, 100]);
                    (cols, rows) = (1 + rng.below(widest), 2 + rng.below(10));
                    g.resize(cols, rows);
                    let after = burst(narrow, rng.below(4));
                    format!("resize {cols}x{rows}, then {after}")
                }
            };
            // The words of a resize print as plain text, which is harmless.
            feed(&mut g, &op);
            done.push(op);
            for l in g.first_line()..g.lines_pushed + g.rows {
                for cell in g.line_cells(l).into_iter().flatten() {
                    if cell.extra() == 0 || cell.codepoint == 0 {
                        continue;
                    }
                    let uri = g.cell_link(cell).map(|l| l.uri.to_string());
                    let want = format!("https://t.test/{}", cell.codepoint);
                    assert!(uri.as_deref() == Some(&want), "seed {seed}, line {l}, want {want}, got {uri:?}: {done:?}");
                }
            }
        }
    }
    set_scrollback_limit(None);
}

/// xterm saves the cursor of mode 1049 as DECSC does, wrap flag included.
#[test]
fn leaving_the_alternate_screen_restores_a_pending_wrap() {
    let mut g = Grid::new(4, 3);
    feed(&mut g, "abcd\x1b[?1049h\x1b[3;1Hz\x1b[?1049le");
    assert_eq!(screen(&g), ["abcd", "e", ""]);
    // A resize ends a pending wrap, on the hidden screen as on the shown one.
    let mut g = Grid::new(4, 3);
    feed(&mut g, "abcd\x1b[?1049h");
    g.resize(4, 4);
    feed(&mut g, "\x1b[?1049le");
    assert_eq!(screen(&g)[0], "abce");
    // Also when the main screen was shown at the resize, and `?47h` leaves the
    // cursor saved before it in place.
    let mut g = Grid::new(4, 3);
    feed(&mut g, "abcd\x1b[?1049h\x1b[?1049l");
    g.resize(3, 3);
    feed(&mut g, "\x1b[?47h\x1b[?1049le");
    assert_eq!(screen(&g), ["abe", "d", ""]);
}

/// `CSI ! p`, as xterm does it: modes, margins, pen and saved cursor start
/// over. The text, the scrollback and the cursor stay.
#[test]
fn decstr_resets_modes_and_keeps_the_screen() {
    let mut g = Grid::new(10, 4);
    feed(&mut g, "a\r\nb\r\nc\r\nd\r\ne\x1b7\x1b[?25l\x1b[?7l\x1b[?1h\x1b[4h\x1b[5 q\x1b[>4;2m");
    feed(&mut g, "\x1b[1;38;5;1;4;58;5;2m\x1b(0\x1b[2;3r\x1b[?6h\x1b[2;3H\x1b7");
    let text = screen(&g);
    feed(&mut g, "\x1b[!p");
    assert_eq!((screen(&g), g.history), (text, 1));
    assert_eq!(g.cursor_pos(), Some((2, 2)), "visible, where it was");
    assert!(g.modes.autowrap && !g.modes.app_cursor && !g.modes.insert_mode && !g.cur.origin_mode);
    assert_eq!((g.modes.cursor_shape, g.modes.modify_other_keys), (0, 0));
    assert_eq!((g.scroll_top, g.scroll_bot), (0, 3));
    assert_eq!((g.cur.pen.fg, g.cur.pen.bg, g.cur.pen.attrs, g.cur.pen.underline, g.cur.pen.extra), (0, 0, 0, 0, 0));
    assert!(!g.cur.line_drawing);
    feed(&mut g, "\x1b8q");
    assert_eq!(g.cursor_pos(), Some((1, 0)), "the saved cursor is at home");
    assert_eq!(line(&g, 0), "q");
}

/// The soft reset is no full one, and other `p` sequences are not it.
#[test]
fn decstr_keeps_the_alternate_screen_and_the_application_modes() {
    let mut g = Grid::new(10, 4);
    feed(&mut g, "main\x1b[?1049h\x1b[?2004h\x1b[?1000h\x1b[2;3r\x1b[\"p\x1b[p");
    assert_eq!((g.scroll_top, g.scroll_bot), (1, 2));
    feed(&mut g, "\x1b[!p");
    assert!(g.alt_active && g.modes.bracketed_paste && g.modes.mouse_tracking == MouseTracking::Click);
    assert_eq!((g.scroll_top, g.scroll_bot), (0, 3));
    feed(&mut g, "\x1b[?1049l");
    assert_eq!(line(&g, 0), "main");
}

/// Kitty `d=n` / `d=N` with `I=`: the placements of the newest image with that
/// number on the current screen go, and with `N` its data too.
#[test]
fn delete_by_number_takes_the_newest_image_with_it() {
    let send = |g: &mut Grid, cmd: &str| {
        feed(g, &format!("\x1b_G{cmd}\x1b\\"));
        String::from_utf8(std::mem::take(&mut g.response)).unwrap()
    };
    for (selector, frees) in [("n", false), ("N", true)] {
        let mut g = Grid::new(20, 10);
        send(&mut g, "a=T,f=24,s=1,v=1,I=5,p=1;/wAA");
        send(&mut g, "a=T,f=24,s=1,v=1,I=5,p=1;AP8A");
        send(&mut g, "a=p,I=5,p=2");
        let shown = |g: &Grid| g.graphics.placements.iter().map(|p| (p.image_id, p.placement_id)).collect::<Vec<_>>();
        let (older, newer) = (shown(&g)[0].0, shown(&g)[1].0);
        assert_ne!(older, newer);

        // Nothing to delete: no number, or one that no image has.
        assert_eq!(send(&mut g, &format!("a=d,d={selector}")) + &send(&mut g, &format!("a=d,d={selector},I=6")), "");
        // The alternate screen keeps the main screen's images.
        feed(&mut g, "\x1b[?1049h");
        assert_eq!(send(&mut g, &format!("a=d,d={selector},I=5")), "");
        feed(&mut g, "\x1b[?1049l");
        assert_eq!(shown(&g), [(older, 1), (newer, 1), (newer, 2)], "{selector}");

        // One placement of the newest.
        assert_eq!(send(&mut g, &format!("a=d,d={selector},I=5,p=2")), "");
        assert_eq!(shown(&g), [(older, 1), (newer, 1)], "{selector}");
        assert!(g.graphics.image(newer).is_some(), "still shown, {selector}");

        send(&mut g, &format!("a=d,d={selector},I=5"));
        assert_eq!(shown(&g), [(older, 1)], "{selector}");
        assert_eq!(g.graphics.image(newer).is_none(), frees, "{selector}");
        assert!(g.graphics.image(older).is_some(), "{selector}");
    }
}

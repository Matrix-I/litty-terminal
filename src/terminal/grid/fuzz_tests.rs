//! Random escape sequences with extreme parameters, and resizes between them:
//! the grid must not panic and its cursor must stay on the screen.

use super::*;
use crate::test_rng::{rounds, Rng};

/// An OSC with multi-byte text where the parser expects ASCII: every OSC number
/// it reads, cut off after each prefix it strips.
fn osc_with_text(r: &mut Rng) -> Vec<u8> {
    const PREFIXES: [&str; 29] = [
        "0;", "2;", "4;", "4;1;#", "4;1;rgb:", "7;", "7;file://", "7;file:///%", "8;;", "8;id=", "8;;file://", "9;", "9;4;",
        "10;#", "10;rgb:", "11;#", "12;rgb:0/", "22;", "52;c;", "104;", "110;", "111;", "112;", "133;A;", "133;D;",
        "777;notify;", "778;init;", "778;yo;", "",
    ];
    const TEXTS: [&str; 10] = ["é", "aé", "a\u{301}", "é日", "日本語", "0/é/0", "%é", "/é", ";é", "\u{5d0}1"];
    let mut out = b"\x1b]".to_vec();
    out.extend(r.pick(&PREFIXES).as_bytes());
    for _ in 0..1 + r.below(2) {
        out.extend(r.pick(&TEXTS).as_bytes());
    }
    out.extend(*r.pick(&[&b"\x07"[..], b"\x1b\\"]));
    out
}

fn sequence(r: &mut Rng) -> Vec<u8> {
    const NUMBERS: [&str; 10] = ["", "0", "1", "2", "3", "5", "80", "65535", "65536", "99999999999999999999"];
    const STRINGS: [&str; 12] = [
        "0;title", "2;", "4;1;?", "4;1;#ff0000", "7;file:///tmp", "8;;https://a.test", "8;;", "9;4;1;50", "10;?", "52;c;?", "104", "133;A",
    ];
    let mut out = Vec::new();
    match r.below(11) {
        0..=4 => {
            out.extend(b"\x1b[");
            if r.below(3) == 0 {
                out.push(*r.pick(b"?>=<!"));
            }
            for _ in 0..r.below(5) {
                out.extend(r.pick(&NUMBERS).as_bytes());
                out.push(*r.pick(b";;;:"));
            }
            if r.below(6) == 0 {
                out.push(*r.pick(b" $'\"*"));
            }
            out.push(0x40 + r.below(0x3F) as u8);
        }
        5 => out.extend([0x1b, 0x20 + r.below(0x5F) as u8]),
        6 => {
            out.extend(b"\x1b]");
            out.extend(r.pick(&STRINGS).as_bytes());
            // One in four stays open and swallows what follows.
            out.extend(*r.pick(&[&b"\x07"[..], b"\x1b\\", b"\x18", b""]));
        }
        7 => {
            out.extend(b"\x1bP");
            out.extend(r.pick(&["$qm", "+q544e", "1$r0m", "q~", "zz"]).as_bytes());
            out.extend(*r.pick(&[&b"\x1b\\"[..], b"\x9c", b"\x1a", b""]));
        }
        8 => out.extend((0..r.below(12)).map(|_| r.next() as u8)),
        9 => out = osc_with_text(r),
        _ => out.extend(r.pick(&["plain text", "日本語", "e\u{301}", "👨\u{200d}👩", "\r\n", "\t", "\u{5d0}\u{5d1}"]).as_bytes()),
    }
    out
}

#[test]
fn random_sequences_with_extreme_parameters_keep_the_cursor_on_screen() {
    let mut r = Rng::new(0x7E57_57E4);
    for round in 0..rounds(1500) {
        let mut grid = Grid::new(1 + r.below(30), 1 + r.below(10));
        let mut parser = vte::Parser::new();
        let mut input: Vec<u8> = Vec::new();
        for _ in 0..40 {
            let bytes = sequence(&mut r);
            input.extend(&bytes);
            let mut fed = 0;
            while fed < bytes.len() {
                fed += grid.feed_bytes(&mut parser, &bytes[fed..]);
            }
            if r.below(12) == 0 {
                grid.resize(1 + r.below(40), 1 + r.below(12));
            }
            // Read directly: the accessors clamp what they return.
            let (col, row) = (grid.cur.col, grid.cur.row);
            assert!(col <= grid.cols && row < grid.rows, "round {round}: cursor {col},{row} after {:?}", String::from_utf8_lossy(&input));
            assert!(grid.response.len() <= 64 * 1024, "round {round}: a reply without a bound");
            grid.response.clear();
        }
    }
}

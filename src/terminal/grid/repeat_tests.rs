//! `write_repeated` (REP) must leave the grid exactly as writing the character
//! that many times with `put_char` does.

use super::*;
use crate::test_rng::{rounds, Rng};

fn feed(g: &mut Grid, parser: &mut vte::Parser, bytes: &[u8]) {
    let mut off = 0;
    while off < bytes.len() {
        off += g.feed_bytes(parser, &bytes[off..]);
    }
}

/// `repeat_previous` with the characters written one at a time.
fn repeat_one_by_one(g: &mut Grid, n: usize) {
    if !g.modes.autowrap && g.cur.col + 1 == g.cols {
        return;
    }
    let Some((row, col)) = g.previous_cell() else { return };
    let cp = g.row_mut(row)[col].codepoint;
    if cp == 0 || cp & PH_FLAG != 0 {
        return;
    }
    let w = if g.cols >= 2 && is_wide_cp(cp) { 2 } else { 1 };
    for _ in 0..n.min(g.rows * g.cols) {
        g.put_char(cp, w);
    }
}

/// Everything a write can change, rows in logical order.
fn snapshot(g: &Grid) -> impl PartialEq + std::fmt::Debug + use<> {
    let images: Vec<_> = g.graphics.placements.iter().map(|p| (p.line, p.col, p.rows, p.src, p.alt)).collect();
    let c = g.cols;
    let screen: Vec<Cell> = (0..g.rows).flat_map(|r| g.line_cells(g.lines_pushed + r).unwrap_or_default().to_vec()).collect();
    let (mut main, mut wrapped) = (Vec::new(), Vec::new());
    for i in 0..g.history + g.rows {
        let p = (g.top + g.cap - g.history + i) % g.cap;
        main.extend_from_slice(&g.cells[p * c..(p + 1) * c]);
        wrapped.push(g.wrapped[p]);
    }
    (
        (screen, main, wrapped),
        (g.history, g.lines_pushed, g.display_offset, g.scrollback_epoch),
        (g.cur.row, g.cur.col, g.wrap_pending, g.joiner),
        // The renderer redraws every row when `all_dirty`: which rows are also
        // marked then makes no difference.
        ((!g.all_dirty).then(|| g.dirty.clone()), g.all_dirty, g.extras_dirty),
        (g.extras.clone(), g.clusters.texts.clone(), g.clusters.evictions),
        g.selection,
        images,
    )
}

/// One step of the random state a REP starts from.
fn step(r: &mut Rng, cols: usize, rows: usize) -> String {
    const TEXT: [&str; 16] = [
        "a", "bc", "defghijklmnopqrstuvwxyz", " ", "é", "─", "中", "漢字漢字漢字", "😀", "e\u{301}", "x\u{301}",
        "👩\u{200d}💻", "🇻🇳", "❤\u{fe0f}", "\u{5d0}\u{5d1}", "q",
    ];
    const MODES: [&str; 24] = [
        "\x1b[?7l", "\x1b[?7h", "\x1b[4h", "\x1b[4l", "\x1b[?1049h", "\x1b[?1049l", "\x1b[?2027h", "\x1b[?2027l",
        "\x1b[?6h", "\x1b[?6l", "\x1b(0", "\x1b(B", "\x1b]133;A\x07", "\x1b]133;B\x07", "\x1b]133;C\x07",
        "\x1b]8;;https://a.test\x07", "\x1b]8;;https://b.test\x07", "\x1b]8;;\x07", "\x1b[r", "\x1b[2J", "\x1b[3J", "\x1b[!p",
        // An image one column wide and three rows tall; its four pixel rows do
        // not divide evenly.
        "\x1b_Ga=T,f=24,s=1,v=4,c=1,r=3;AAAAAAAAAAAAAAAA\x1b\\",
        // The same without moving the cursor, so that it stays in a region that
        // placing it would otherwise scroll it out of. Its two pixel rows are
        // used up by two clips of one row, not by one clip of two, so this one
        // shows whether clipping was done in steps.
        "\x1b_Ga=T,f=24,s=1,v=2,c=1,r=3,C=1;AAAAAAAA\x1b\\",
    ];
    const PENS: [&str; 9] = ["0", "1;31", "7", "2", "8;44", "4:3;58;5;2", "9;3", "42", "38;2;1;2;3"];
    let number = |r: &mut Rng, max: usize| 1 + r.below(max);
    match r.below(12) {
        0..=2 => r.pick(&TEXT).to_string(),
        3 => format!("\x1b[{};{}H", number(r, rows), number(r, cols)),
        // The last columns, where wrapping starts.
        4 => format!("\x1b[{};{}H", number(r, rows), cols.saturating_sub(r.below(3)).max(1)),
        5 => r.pick(&MODES).to_string(),
        6 => format!("\x1b[{}m", r.pick(&PENS)),
        7 => format!("\x1b[{};{}r", number(r, rows), number(r, rows)),
        8 => "\r\n".repeat(number(r, rows)),
        9 => format!("\x1b[{}{}", r.below(3), r.pick(&['J', 'K', '@', 'P', 'X', 'L', 'M', 'S', 'T'])),
        10 => r.pick(&TEXT).repeat(number(r, cols)),
        _ => format!("\x1b[{}b", r.below(2 * cols)),
    }
}

#[test]
fn repeats_match_writing_one_character_at_a_time() {
    let mut r = Rng::new(0x4E9_0072);
    for round in 0..rounds(2000) {
        let (cols, rows) = (1 + r.below(12), 1 + r.below(7));
        // Small enough for the scrollback to fill up and evict.
        let scrollback = r.below(20);
        let mut grids = [Grid::new(cols, rows), Grid::new(cols, rows)];
        let mut parsers = [vte::Parser::new(), vte::Parser::new()];
        for g in &mut grids {
            g.scrollback = scrollback;
            g.cap = g.cap.min(scrollback + rows);
            g.cells = bytemuck::zeroed_vec(cols * g.cap);
            g.wrapped = vec![false; g.cap];
        }
        let mut input = String::new();
        for turn in 0..30 {
            let mut prefix = String::new();
            for _ in 0..r.below(6) {
                prefix.push_str(&step(&mut r, cols, rows));
            }
            if r.below(2) == 0 {
                prefix.push_str(r.pick(&["a", "中", "é", "x\u{301}", "👩\u{200d}💻"]));
            }
            input.push_str(&prefix);
            let n = match r.below(4) {
                0 => r.below(4),
                1 => r.below(2 * cols + 1),
                2 => r.below(rows * cols + 2),
                _ => 65535,
            };
            let view = r.below(4);
            let [got, want] = &mut grids;
            for (g, p) in [(&mut *got, 0), (&mut *want, 1)] {
                feed(g, &mut parsers[p], prefix.as_bytes());
                if view == 0 && !g.alt_active {
                    g.display_offset = g.history / 2;
                }
                if turn % 7 == 0 {
                    g.set_selection(Some(Selection { start: (0, 0), end: (g.rows - 1, 0) }));
                }
                // Start clean, so the repeat has to set the flags itself.
                (g.all_dirty, g.extras_dirty) = (false, false);
                g.dirty.clear();
            }
            input.push_str(&format!("\x1b[{n}b"));
            feed(got, &mut parsers[0], format!("\x1b[{n}b").as_bytes());
            repeat_one_by_one(want, n.max(1));
            want.ground = true;
            let context = format!("round {round}, {cols}x{rows}, after {input:?}");
            assert_eq!(snapshot(got), snapshot(want), "{context}");
        }
    }
}

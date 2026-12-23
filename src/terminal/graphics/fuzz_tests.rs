//! Random input for the image decoders and the image store: no panic, limits
//! kept, books balanced, and work in proportion to the input.

use super::animation::{Image, COMPOSES};
use super::*;
use crate::terminal::grid::Grid;
use crate::test_cost::measure;
use crate::test_rng::{rounds, Rng};
use std::fmt::Write;

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// Size of the compressed images. No other command here can name a width of 11
/// and no sixel is 7 high, so a stored image of this size came from `o=z`. All
/// of them are black: a payload taken as raw pixels without being inflated is
/// stored too, but begins with the zlib header.
const ZLIB_SIZE: (u32, u32) = (11, 7);

/// A transmission with a zlib payload, one in three of them damaged.
fn zlib_command(r: &mut Rng) -> String {
    let (w, h) = ZLIB_SIZE;
    let format = *r.pick(&[24u32, 32, 100]);
    let len = (w * h * if format == 24 { 3 } else { 4 }) as usize;
    let mut data = if format == 100 {
        png::zlib_store(&png::encode_test_png(w, h, 2, &vec![0; (w * h * 3) as usize]))
    } else {
        png::zlib_compress_zeros(len)
    };
    if r.below(3) == 0 {
        let at = r.below(data.len());
        if r.below(2) == 0 {
            data[at] ^= 1 << r.below(8);
        } else {
            data.truncate(at);
        }
    }
    let (action, id) = (*r.pick(&['t', 'T']), 1 + r.below(3));
    format!("\x1b_Ga={action},i={id},f={format},s={w},v={h},o=z;{}\x1b\\", base64(&data))
}

/// One kitty graphics command. It never names a medium (`t=`): those are
/// refused today, and a random test must not be what finds that they opened a file.
fn kitty_command(r: &mut Rng) -> String {
    if r.below(8) == 0 {
        return zlib_command(r);
    }
    if r.below(5) == 0 {
        // A compose needs an image with two frames, which random numbers hardly ever name.
        let i = 1 + r.below(3);
        let offsets = if r.below(4) == 0 { format!(",x={},y={},w={},h={}", r.below(3), r.below(3), r.below(4), r.below(4)) } else { String::new() };
        let (from, to) = (1 + r.below(3), 1 + r.below(3));
        return format!("\x1b_Ga=t,i={i},f=24,s=1,v=1;/wAA\x1b\\\x1b_Ga=f,i={i},f=24,s=1,v=1;AP8A\x1b\\\x1b_Ga=c,i={i},r={from},c={to}{offsets}\x1b\\");
    }
    const NUMBERS: [u32; 9] = [0, 1, 2, 3, 4, 7, 300, 9000, u32::MAX];
    let (w, h) = (1 + r.below(4), 1 + r.below(4));
    let format = *r.pick(&[24usize, 32, 100]);
    let mut out = format!("\x1b_Ga={},i={},f={format},s={w},v={h}", r.pick(&['t', 'T', 'T', 'f', 'f', 'c', 'c', 'a', 'p', 'd', 'q']), r.below(4));
    for key in ["x", "y", "w", "h", "X", "Y", "c", "r", "z", "p", "C", "U", "m", "I", "q", "s", "v", "P", "Q", "H", "V"] {
        if r.below(5) == 0 {
            let n = if r.below(3) == 0 { *r.pick(&NUMBERS) } else { r.below(4) as u32 };
            write!(out, ",{key}={n}").unwrap();
        }
    }
    if r.below(6) == 0 {
        write!(out, ",d={}", r.pick(&['a', 'A', 'i', 'I', 'c', 'C', 'p', 'P', 'z', 'Z', 'x', 'y', 'f', '?'])).unwrap();
    }
    let mut len = w * h * if format == 24 { 3 } else { 4 };
    if r.below(8) == 0 {
        len = r.below(70);
    }
    let pixels: Vec<u8> = (0..len).map(|_| r.next() as u8).collect();
    write!(out, ";{}\x1b\\", base64(&pixels)).unwrap();
    out
}

fn sixel_body(r: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..r.below(40) {
        match r.below(12) {
            0 => write!(out, "\"1;1;{};{}", r.pick(&[0, 1, 40, 8192, 99999]), r.pick(&[0, 1, 40, 8192])).unwrap(),
            1 => write!(out, "#{};2;{};{};{}", r.below(300), r.below(120), r.below(120), r.below(120)).unwrap(),
            2 => write!(out, "#{};1;{};{};{}", r.below(300), r.below(400), r.below(120), r.below(120)).unwrap(),
            3 => write!(out, "!{}", r.pick(&[0u64, 1, 200, 8192, 99999999999])).unwrap(),
            4 => out.push('$'),
            5 => out.push('-'),
            6 => out.push(*r.pick(&['"', '#', '!', ';', '\n', '\u{7f}'])),
            _ => out.push((0x3F + r.below(64) as u8) as char),
        }
    }
    out
}

/// The store's byte count and eviction order match its images, within limits.
fn check_store(store: &Store, input: &str) {
    assert_eq!(store.bytes, store.images.values().map(Image::bytes).sum::<usize>(), "byte count after {input:?}");
    let mut order = store.order.clone();
    order.sort_unstable();
    let mut ids: Vec<u32> = store.images.keys().copied().collect();
    ids.sort_unstable();
    assert_eq!(order, ids, "eviction order after {input:?}");
    assert!(store.bytes <= STORE_LIMIT && ids.len() <= MAX_IMAGES, "{input:?}");
    assert!(store.placements.len() <= MAX_PLACEMENTS && store.virtuals.len() <= MAX_VIRTUALS, "{input:?}");
}

#[test]
fn random_image_commands_keep_the_store_consistent() {
    let mut r = Rng::new(0x5EED_1A6E);
    let (mut stored, mut inflated) = (0, 0);
    COMPOSES.set(0);
    for _ in 0..rounds(300) {
        let mut grid = Grid::new(20, 6);
        let mut parser = vte::Parser::new();
        let mut input = String::new();
        for _ in 0..30 {
            input.push_str(&match r.below(10) {
                0 => format!("\x1bP0;1q{}\x1b\\", sixel_body(&mut r)),
                1 => "\r\n\n\n".into(),
                2 => (*r.pick(&["\x1b[2J", "\x1b[3J", "\x1b[?1049h", "\x1b[?1049l", "\x1bc", "\x1b[H"])).into(),
                _ => kitty_command(&mut r),
            });
        }
        let mut fed = 0;
        while fed < input.len() {
            fed += grid.feed_bytes(&mut parser, &input.as_bytes()[fed..]);
            grid.response.clear();
            check_store(&grid.graphics, &input);
        }
        stored += grid.graphics.images.len();
        inflated += grid.graphics.images.values().filter(|image| {
            (image.width, image.height) == ZLIB_SIZE && image.rgba.chunks(4).all(|pixel| pixel[..3] == [0; 3])
        }).count();
    }
    let composed = COMPOSES.get();
    assert!(stored > 0 && composed >= 100, "stored {stored}, composed {composed}: the generator is wrong");
    assert!(inflated > 0, "no compressed payload was stored: the generator is wrong");
}

#[test]
fn random_sixels_decode_to_whole_images() {
    let mut r = Rng::new(0x51CE1);
    let mut decoded = 0;
    for _ in 0..rounds(2000) {
        let body = sixel_body(&mut r);
        if let Some((w, h, rgba)) = decode_sixel(body.as_bytes(), r.below(2) == 0) {
            assert_eq!(rgba.len(), w as usize * h as usize * 4, "{body:?}");
            assert!(w <= MAX_SIDE && h <= MAX_SIDE && rgba.len() <= MAX_PIXELS * 4, "{body:?}");
            decoded += 1;
        }
    }
    assert!(decoded > 0, "no body decoded: the generator is wrong");
}

#[test]
fn damaged_pngs_are_refused_or_decode_to_whole_images() {
    let mut r = Rng::new(0x9_4E47);
    let pixels: Vec<u8> = (0..16 * 16 * 3).map(|i| (i * 7) as u8).collect();
    let valid = png::encode_test_png(16, 16, 2, &pixels);
    let mut refused = 0;
    for _ in 0..rounds(2000) {
        let mut data = valid.clone();
        for _ in 0..1 + r.below(3) {
            let at = r.below(data.len());
            data[at] = r.next() as u8;
        }
        if r.below(4) == 0 {
            data.truncate(r.below(data.len()));
        }
        match png::decode_png(&data) {
            Ok((w, h, rgba)) => assert_eq!(rgba.len(), w as usize * h as usize * 4, "{data:?}"),
            Err(_) => refused += 1,
        }
    }
    assert!(refused > 0, "no damage was noticed");
}

/// The zlib reader on its own: no chunk checksum stops the damage early.
#[test]
fn random_deflate_streams_stay_within_the_output_limit() {
    const LIMIT: usize = 4096;
    let mut r = Rng::new(0xDEF1A7E);
    let compressed = png::zlib_compress_zeros(2000);
    let (mut decoded, mut refused) = (0, 0);
    for _ in 0..rounds(4000) {
        let data = if r.below(2) == 0 {
            let mut data = compressed.clone();
            let at = 2 + r.below(data.len() - 2);
            data[at] ^= 1 << r.below(8);
            data
        } else {
            // A final block with fixed (1) or dynamic (2) Huffman codes, then noise.
            let mut data = vec![0x78, 0x01];
            data.extend((0..8 + r.below(120)).map(|_| r.next() as u8));
            data[2] = data[2] & !7 | 1 | (1 + r.below(2) as u8) << 1;
            data
        };
        let (result, cost) = measure(|| png::zlib_decompress_with_limit(&data, LIMIT));
        assert!(cost <= LIMIT as u64, "{cost} bytes written for {data:?}");
        match result {
            Ok(out) => {
                assert!(out.len() <= LIMIT);
                decoded += 1;
            }
            Err(_) => refused += 1,
        }
    }
    assert!(png::zlib_decompress_with_limit(&compressed, LIMIT).is_ok_and(|out| out == [0; 2000]));
    assert!(refused > 0, "decoded {decoded}: no damage was noticed");
}

#[test]
fn png_work_is_bounded_by_its_pixels() {
    for side in [16u32, 64] {
        let pixels = vec![9; (side * side * 3) as usize];
        let data = png::encode_test_png(side, side, 2, &pixels);
        let (image, cost) = measure(|| png::decode_png(&data));
        assert!(image.is_ok());
        // Inflated once and unfiltered once: each row has one filter byte.
        let raw = u64::from(side * (side * 3 + 1));
        assert!((raw..=2 * raw).contains(&cost), "{side}: {cost} for {raw} bytes");
    }
}

#[test]
fn a_kitty_frame_command_touches_each_pixel_a_bounded_number_of_times() {
    let side = 256;
    let mut store = Store::default();
    store.insert(1, side, side, vec![255; (side * side * 4) as usize]);
    for command in ["Ga=f,i=1,s=1,v=1,f=32;/////w==", "Ga=c,i=1,r=1,c=2", "Ga=c,i=1,r=1,c=2,C=1"] {
        let (reply, cost) = measure(|| {
            let (cmd, payload) = parse_kitty(command.as_bytes()).unwrap();
            store.kitty(cmd, payload)
        });
        // One copy of the frame and one pass over the rectangle.
        assert!(cost <= 2 * u64::from(side * side), "{command}: {cost} pixels, reply {:?}", reply.1);
        assert!(cost > 0, "{command} was not counted");
    }
}

#[test]
fn sixel_work_grows_with_its_input() {
    let cost = |body: String| {
        let (image, cost) = measure(|| decode_sixel(body.as_bytes(), true));
        assert!(image.is_some());
        cost
    };
    for (name, body) in [
        ("columns", (|n| "~".repeat(n)) as fn(usize) -> String),
        ("bands", |n| "~-".repeat(n)),
        ("colors", |n| "#1~$#2~$".repeat(n)),
    ] {
        let (once, twice) = (cost(body(600)), cost(body(1200)));
        // About 2 when linear, 4 when each column reallocates the canvas.
        assert!(once > 0 && twice <= 3 * once, "{name}: {once} then {twice}");
    }
}

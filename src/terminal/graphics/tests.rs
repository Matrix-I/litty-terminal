use super::animation::*;
use super::kitty::*;
use super::sixel::*;
use super::store::*;
use super::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn sixel_rejects_cumulative_overpainting() {
    let attack = b"!8192~$".repeat(8192);
    assert!(decode_sixel(&attack, true).is_none());
    // Normal repeated colors and overpainting are supported.
    let image = b"#1;2;100;0;0!800~$#2;2;0;100;0!800@-".repeat(100);
    let (w, h, rgba) = decode_sixel(&image, true).unwrap();
    assert_eq!((w, h), (800, 600));
    assert_eq!(&rgba[..4], &[0, 255, 0, 255]);
    assert_eq!(&rgba[800 * 4..800 * 4 + 4], &[255, 0, 0, 255]);
}

#[test]
fn sixel_canvas_growth_near_the_pixel_cap_is_geometric() {
    // Raster hints whose next power-of-two canvas is over `MAX_PIXELS`. Each
    // input then needs 64 more columns, 64 more bands, or 32 of both. The last
    // band goes past `MAX_SIDE`, so the input is refused without the cost of
    // converting 8 million pixels.
    let skip = |bands: usize| "-".repeat(bands);
    let columns = format!("\"1;1;2049;4097!{}~", 2049 + 64);
    let rows = format!("\"1;1;2049;4096{}{}", skip(683), "~-".repeat(64));
    let both: String = (1..=32).map(|k| format!("!{}~-", 2049 + k)).collect();
    let both = format!("\"1;1;2049;4097{}{both}", skip(683));
    let growths = [columns, rows, both].map(|input| {
        GROWTHS.set(0);
        let refused = input + &skip(1366) + "~";
        assert!(decode_sixel(refused.as_bytes(), true).is_none());
        GROWTHS.get()
    });
    assert!(growths.iter().all(|&n| n <= 14), "reallocations for [columns, rows, both]: {growths:?}");
}

#[test]
fn sixel_pixels_survive_growth_near_the_pixel_cap() {
    // On the canvas itself: decoding would convert 8 million pixels to RGBA.
    let (w, h) = (2049, 4098);
    let mut canvas = SixelCanvas::with_size(w, h);
    let mut put = |x, band, color| {
        GROWTHS.set(0);
        canvas.put(x, band, 0b1, color).unwrap();
        GROWTHS.get()
    };
    // The old corners, then a new column, then a band past the new allocation.
    assert_eq!([put(0, 0, 1), put(w - 1, 0, 2), put(0, 682, 3), put(w - 1, 682, 4)], [0; 4]);
    assert_eq!(put(w, 1, 5), 1, "column reallocates");
    assert_eq!(put(w + 1, 2, 6), 0, "column fits the allocation");
    assert_eq!(put(2, 1000, 7), 1, "band reallocates");
    assert_eq!(put(3, 1001, 8), 0, "band fits the allocation");
    let drawn = [
        (0, 0, 1),
        (w - 1, 0, 2),
        (0, 4092, 3),
        (w - 1, 4092, 4),
        (w, 6, 5),
        (w + 1, 12, 6),
        (2, 6000, 7),
        (3, 6006, 8),
    ];
    // Every row and column holding a drawn pixel is otherwise untouched.
    let color_at = |x, y| drawn.iter().find(|d| (d.0, d.1) == (x, y)).map_or(0, |d| d.2 + 1);
    for (dx, dy, _) in drawn {
        for x in 0..w + 2 {
            assert_eq!(canvas.at(x, dy), color_at(x, dy), "pixel {x},{dy}");
        }
        for y in 0..6012 {
            assert_eq!(canvas.at(dx, y), color_at(dx, y), "pixel {dx},{y}");
        }
    }
}

#[test]
fn sixel_past_the_pixel_cap_is_refused() {
    // 4095 x 4097 is one pixel under the cap.
    let mut canvas = SixelCanvas::with_size(2049, 4097);
    assert!(canvas.put(4094, 0, 0b1, 0).is_some());
    assert!(canvas.put(4095, 0, 0b1, 0).is_none());
    assert!(canvas.put(0, 683, 0b1, 0).is_none());
    assert!(decode_sixel(b"\"1;1;2049;4097!4096~", true).is_none());
}

#[test]
#[ignore = "manual performance measurement"]
fn benchmark_sixel_legitimate_image() {
    let image = b"#1;2;100;0;0!800~$#2;2;0;100;0!800@-".repeat(100);
    let start = Instant::now();
    for _ in 0..50 {
        let decoded = decode_sixel(std::hint::black_box(&image), true).unwrap();
        assert_eq!((decoded.0, decoded.1), (800, 600));
        std::hint::black_box(decoded);
    }
    eprintln!("Sixel 800x600, two color passes: {:?}/image", start.elapsed() / 50);
}

#[test]
fn kitty_rgb_transmit_and_display() {
    let mut store = Store::default();
    // 2x1 RGB: red, blue.
    let (cmd, payload) = parse_kitty(b"Ga=T,f=24,s=2,v=1,i=7;/wAAAAD/").unwrap();
    let (out, reply) = store.kitty(cmd, payload);
    assert!(matches!(out, KittyOutcome::Place { id: 7 }));
    assert_eq!(reply.as_deref(), Some("i=7;OK"));
    let img = store.image(7).unwrap();
    assert_eq!((img.width, img.height), (2, 1));
    assert_eq!(&img.rgba[..], [255, 0, 0, 255, 0, 0, 255, 255]);

    // Quiet transmissions and missing images.
    let (cmd, p) = parse_kitty(b"Ga=t,f=24,s=1,v=1,i=8,q=1;AAAA").unwrap();
    assert!(store.kitty(cmd, p).1.is_none());
    let (cmd, p) = parse_kitty(b"Ga=p,i=99").unwrap();
    assert_eq!(store.kitty(cmd, p).1.as_deref(), Some("i=99;ENOENT:image not found"));
}

fn run(store: &mut Store, cmd: &str) -> Option<String> {
    let (c, p) = parse_kitty(cmd.as_bytes().to_vec().leak()).unwrap();
    store.kitty(c, p).1
}

/// `I=` names the newest image sent with that number, in every command that
/// takes an existing image. The reply tells its id.
#[test]
fn kitty_commands_find_an_image_by_its_number() {
    let mut store = Store::default();
    let id_of = |reply: Option<String>| -> u32 {
        let reply = reply.expect("a reply");
        reply.strip_prefix("i=").and_then(|r| r.split(',').next()).and_then(|i| i.parse().ok()).unwrap_or_else(|| panic!("{reply}"))
    };
    let older = id_of(run(&mut store, "Ga=t,f=24,s=1,v=1,I=5;/wAA"));
    let newer = id_of(run(&mut store, "Ga=t,f=24,s=1,v=1,I=5;AP8A"));
    run(&mut store, "Ga=t,f=24,s=1,v=1,I=6;AAD/");
    assert_ne!(older, newer);

    let (cmd, payload) = parse_kitty(b"Ga=p,I=5,p=2").unwrap();
    let (out, reply) = store.kitty(cmd, payload);
    assert!(matches!(out, KittyOutcome::Place { id } if id == newer));
    assert_eq!(reply, Some(format!("i={newer},I=5,p=2;OK")));

    // Frames, their composition and playback.
    assert_eq!(run(&mut store, "Ga=f,f=24,s=1,v=1,I=5;AAD/"), Some(format!("i={newer},I=5;OK")));
    assert_eq!(store.image(newer).unwrap().frame_count(), 2);
    assert_eq!(run(&mut store, "Ga=c,r=1,c=2,I=5"), Some(format!("i={newer},I=5;OK")));
    assert_eq!(run(&mut store, "Ga=a,c=2,I=5"), Some(format!("i={newer},I=5;OK")));
    assert_eq!(store.image(older).unwrap().frame_count(), 1);

    assert_eq!(run(&mut store, "Ga=p,I=9").as_deref(), Some("i=0,I=9;ENOENT:image not found"));
    // An id wins over a number, and 0 is no number.
    assert_eq!(run(&mut store, "Ga=p,i=9,I=5").as_deref(), Some("i=9,I=5;ENOENT:image not found"));
    run(&mut store, "Ga=t,f=24,s=1,v=1;/wAA");
    let (cmd, payload) = parse_kitty(b"Ga=p,I=0").unwrap();
    assert!(matches!(store.kitty(cmd, payload).0, KittyOutcome::None));
}

#[test]
fn kitty_animation_frames_play_from_the_clock() {
    let mut store = Store::default();
    // 1x1 red root frame, then green (100 ms) and blue (50 ms) frames.
    run(&mut store, "Ga=t,f=24,s=1,v=1,i=5,q=2;/wAA");
    assert_eq!(run(&mut store, "Ga=f,f=24,i=5,z=100;AP8A").as_deref(), Some("i=5;OK"));
    run(&mut store, "Ga=f,f=24,i=5,z=50,q=2;AAD/");
    assert_eq!(run(&mut store, "Ga=f,f=24,i=5,r=9;AAD/").as_deref(), Some("i=5;EINVAL:no such frame"));
    let t0 = Instant::now();
    let (cmd, _) = parse_kitty(b"Ga=a,i=5,s=3,v=1").unwrap();
    store.kitty_animate(&cmd, t0).unwrap();
    let img = store.image(5).unwrap();
    let at = |ms: u64| img.frame_at(t0 + Duration::from_millis(ms));
    let rgb = |ms: u64| img.frame(at(ms).0).1[..3].to_vec();
    assert_eq!((at(30).0, rgb(30)), (0, vec![255, 0, 0]), "root frame for its 40 ms");
    assert_eq!((at(50).0, rgb(50)), (1, vec![0, 255, 0]));
    assert_eq!((at(150).0, rgb(150)), (2, vec![0, 0, 255]));
    assert_eq!(at(200).0, 0, "loops forever with v=1");
    assert_eq!(at(150).1, Some(t0 + Duration::from_millis(190)), "next change at the end of the cycle");

    // Two plays (v=3 = 2 loops), then it rests on the last frame.
    let (cmd, _) = parse_kitty(b"Ga=a,i=5,v=3,c=1").unwrap();
    store.kitty_animate(&cmd, t0).unwrap();
    let img = store.image(5).unwrap();
    assert_eq!(img.frame_at(t0 + Duration::from_millis(200)).0, 0, "second play");
    assert_eq!(img.frame_at(t0 + Duration::from_millis(400)), (2, None));

    // Stop shows a fixed frame.
    let (cmd, _) = parse_kitty(b"Ga=a,i=5,s=1,c=2").unwrap();
    store.kitty_animate(&cmd, t0).unwrap();
    assert_eq!(store.image(5).unwrap().frame_at(t0 + Duration::from_millis(999)), (1, None));
}

#[test]
fn kitty_frame_composes_over_a_base_frame() {
    let mut store = Store::default();
    // 2x1 transparent root, frame 2 = root with a red pixel at x=1, blended.
    run(&mut store, "Ga=t,f=32,s=2,v=1,i=6,q=2;AAAAAAAAAAA=");
    run(&mut store, "Ga=f,f=24,s=1,v=1,x=1,i=6,c=1,q=2;/wAA");
    assert_eq!(&store.image(6).unwrap().frame(1).1[..], [0, 0, 0, 0, 255, 0, 0, 255]);

    // a=c: copy that red pixel to the left of the root frame, overwriting.
    assert_eq!(run(&mut store, "Ga=c,i=6,r=2,c=1,X=1,w=1,h=1,C=1").as_deref(), Some("i=6;OK"));
    assert_eq!(&store.image(6).unwrap().rgba[..], [255, 0, 0, 255, 0, 0, 0, 0]);
    assert_eq!(run(&mut store, "Ga=c,i=6,r=2,c=1,X=1,w=2,h=1").as_deref(), Some("i=6;EINVAL:rectangle out of bounds"));
}

#[test]
fn kitty_compose_rejects_overflow_and_preserves_frames() {
    let mut store = Store::default();
    store.insert(1, 2, 2, vec![23; 16]);
    let original = Arc::clone(&store.image(1).unwrap().rgba);
    let key = store.image(1).unwrap().key;
    for field in ["X", "Y", "x", "y", "w", "h"] {
        for value in [u32::MAX, u32::MAX - 1, 3] {
            let body = format!("Ga=c,i=1,r=1,c=1,w=1,h=1,{field}={value}");
            let (cmd, payload) = parse_kitty(body.as_bytes()).unwrap();
            assert_eq!(store.kitty(cmd, payload).1.as_deref(), Some("i=1;EINVAL:rectangle out of bounds"), "{body}");
            let image = store.image(1).unwrap();
            assert_eq!(image.key, key, "failure must not mutate the frame");
            assert!(Arc::ptr_eq(&image.rgba, &original));
        }
    }
    // Coordinates exactly at the last pixel are valid; default dimensions
    // cover the full image. Overlapping copies read the original frame.
    assert_eq!(run(&mut store, "Ga=c,i=1,r=1,c=1,X=1,Y=1,x=1,y=1,w=1,h=1").as_deref(), Some("i=1;OK"));
    assert_eq!(run(&mut store, "Ga=c,i=1,r=1,c=1").as_deref(), Some("i=1;OK"));
}

#[test]
fn kitty_compose_checks_frame_byte_lengths_before_indexing() {
    let mut store = Store::default();
    // Internal dimension/data inconsistency must not turn into unchecked
    // pixel indexing, even though normal decoding validates these lengths.
    store.insert(1, u32::MAX, u32::MAX, vec![0; 4]);
    assert_eq!(run(&mut store, "Ga=c,i=1,r=1,c=1,w=1,h=1").as_deref(), Some("i=1;EINVAL:invalid frame dimensions"));
}

/// The unlocked work of a command that must have some.
fn kitty_job(store: &mut Store, cmd: &str) -> KittyJob {
    let (c, p) = parse_kitty(cmd.as_bytes()).unwrap();
    match store.prepare_kitty(c, p, false) {
        KittyPreparation::Job(job) => job,
        KittyPreparation::Complete(_, reply) => panic!("{cmd} ran under the grid lock: {reply:?}"),
    }
}

/// A 2x1 image with a red and a blue pixel, and a green second frame.
fn two_frame_store() -> Store {
    let mut store = Store::default();
    store.insert(1, 2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    assert_eq!(run(&mut store, "Ga=f,i=1,f=24;AP8AAP8A").as_deref(), Some("i=1;OK"));
    store
}

/// Pixel work under the grid lock blocks the UI thread. Preparing may only
/// share the stored frames, and completing may only swap in the job's buffer.
#[test]
fn kitty_frames_are_composed_by_the_job_and_not_under_the_lock() {
    // Command, frame it builds on, frame it writes (0-based), composed pixels.
    let cases: [(&str, Option<usize>, usize, [u8; 8]); 4] = [
        ("Ga=c,i=1,r=2,c=1,w=1,h=1", Some(0), 0, [0, 255, 0, 255, 0, 0, 255, 255]),
        ("Ga=f,i=1,r=1,f=24,s=1;AP8A", Some(0), 0, [0, 255, 0, 255, 0, 0, 255, 255]),
        ("Ga=f,i=1,c=1,f=24,s=1;AP8A", Some(0), 2, [0, 255, 0, 255, 0, 0, 255, 255]),
        ("Ga=f,i=1,f=24,s=1;AP8A", None, 2, [0, 255, 0, 255, 0, 0, 0, 0]),
    ];
    for (cmd, base, target, composed) in cases {
        let mut store = two_frame_store();
        let stored = |s: &Store| {
            let img = s.image(1).unwrap();
            (0..img.frame_count()).map(|i| (img.frame(i).0, Arc::clone(img.frame(i).1))).collect::<Vec<_>>()
        };
        let before = stored(&store);
        let job = kitty_job(&mut store, cmd);
        let shared = match &job.work {
            KittyWork::Compose(source, frame) => {
                assert!(Arc::ptr_eq(source, &before[1].1), "{cmd}: source copied under the lock");
                &frame.rgba
            }
            KittyWork::Frame(_, frame) => &frame.rgba,
            KittyWork::Decode(_) => panic!("{cmd}: no frame"),
        };
        assert_eq!(shared.as_ref().map(Arc::as_ptr), base.map(|i| Arc::as_ptr(&before[i].1)), "{cmd}: base copied under the lock");

        let (command, result) = job.run();
        let Ok(KittyPixels::Frame(mut frame)) = result else { panic!("{cmd}: no composed frame") };
        assert_eq!(frame.rgba[..], composed, "{cmd}");
        let after = stored(&store);
        assert!(after.len() == before.len() && after.iter().zip(&before).all(|(a, b)| a.0 == b.0 && Arc::ptr_eq(&a.1, &b.1)), "{cmd}: stored before completion");

        // Pixels no composition would give: they must arrive as they are.
        frame.rgba = Arc::from([9u8; 8]);
        let marker = Arc::clone(&frame.rgba);
        let reply = store.finish_kitty(command, Ok(KittyPixels::Frame(frame)), false).1;
        assert_eq!(reply.as_deref(), Some("i=1;OK"), "{cmd}");
        let (key, rgba) = &stored(&store)[target];
        assert!(Arc::ptr_eq(rgba, &marker), "{cmd}: composed or copied under the lock");
        assert!(before.iter().all(|(old, _)| old != key), "{cmd}: the renderer needs a new key");
        assert_eq!(store.bytes, store.image(1).unwrap().bytes(), "{cmd}");
    }
}

/// An invalid command is answered at once: it must not copy or decode pixels
/// only to be refused when it completes.
#[test]
fn invalid_kitty_frame_commands_are_refused_without_a_job() {
    for (cmd, expected) in [
        ("Ga=f,i=1,r=9,f=24;AP8AAP8A", "i=1;EINVAL:no such frame"),
        ("Ga=f,i=7,f=24;AP8AAP8A", "i=7;ENOENT:image not found"),
        ("Ga=c,i=1,r=9,c=1", "i=1;ENOENT:no such frame"),
        ("Ga=c,i=1,r=2,c=1,x=1,w=2,h=1", "i=1;EINVAL:rectangle out of bounds"),
    ] {
        let mut store = two_frame_store();
        let (c, p) = parse_kitty(cmd.as_bytes()).unwrap();
        match store.prepare_kitty(c, p, false) {
            KittyPreparation::Complete(outcome, reply) => {
                assert!(matches!(outcome, KittyOutcome::None), "{cmd}");
                assert_eq!(reply.as_deref(), Some(expected), "{cmd}");
            }
            KittyPreparation::Job(_) => panic!("{cmd} was queued as a job"),
        }
    }
}

/// The grid is unlocked while a job runs, so its image may be gone or another
/// one by the time it completes.
#[test]
fn kitty_frame_completion_rechecks_the_image() {
    let gone: fn(&mut Store) = |s| s.remove_image(1, true);
    let no_frame: fn(&mut Store) = |s| { s.insert(1, 2, 1, vec![7; 8]); };
    // As many bytes as the 2x1 image, in another shape.
    let resized: fn(&mut Store) = |s| {
        s.insert(1, 1, 2, vec![7; 8]);
        run(s, "Ga=f,i=1,f=24;AP8AAP8A");
    };
    for (cmd, change, error) in [
        ("Ga=c,i=1,r=1,c=2,w=1,h=1", gone, "ENOENT:image not found"),
        ("Ga=c,i=1,r=1,c=2,w=1,h=1", no_frame, "ENOENT:no such frame"),
        ("Ga=c,i=1,r=1,c=2,w=1,h=1", resized, "EINVAL:invalid frame dimensions"),
        ("Ga=f,i=1,r=2,f=24;AP8AAP8A", gone, "ENOENT:image not found"),
        ("Ga=f,i=1,r=2,f=24;AP8AAP8A", no_frame, "EINVAL:no such frame"),
        ("Ga=f,i=1,r=2,f=24;AP8AAP8A", resized, "EINVAL:invalid frame dimensions"),
        ("Ga=f,i=1,f=24;AP8AAP8A", resized, "EINVAL:invalid frame dimensions"),
    ] {
        let mut store = two_frame_store();
        let (command, result) = kitty_job(&mut store, cmd).run();
        change(&mut store);
        let pixels = |s: &Store| s.image(1).map(|img| (0..img.frame_count()).map(|i| img.frame(i).1.to_vec()).collect::<Vec<_>>());
        let (before, bytes) = (pixels(&store), store.bytes);
        let reply = store.finish_kitty(command, result, false).1;
        assert_eq!(reply, Some(format!("i=1;{error}")), "{cmd}");
        assert_eq!((pixels(&store), store.bytes), (before, bytes), "{cmd}: {error}");
    }
}

#[test]
fn kitty_frame_limit_holds_at_completion() {
    let mut store = two_frame_store();
    let (command, result) = kitty_job(&mut store, "Ga=f,i=1,f=24;AP8AAP8A").run();
    while store.image(1).unwrap().frames.len() < MAX_ANIMATION_FRAMES {
        assert_eq!(run(&mut store, "Ga=f,i=1,f=24;AP8AAP8A").as_deref(), Some("i=1;OK"));
    }
    let bytes = store.bytes;
    assert_eq!(store.finish_kitty(command, result, false).1.as_deref(), Some("i=1;EBIG:too many animation frames"));
    assert_eq!((store.image(1).unwrap().frames.len(), store.bytes), (MAX_ANIMATION_FRAMES, bytes));
}

/// Overlapping rectangles of one frame: every pixel read is the original one,
/// not one this command already wrote.
#[test]
fn kitty_compose_within_a_frame_reads_the_original_pixels() {
    let mut store = Store::default();
    let grey = |values: [u8; 9]| values.into_iter().flat_map(|v| [v, v, v, 255]).collect::<Vec<u8>>();
    for (rectangles, moved) in [
        ("X=0,Y=0,x=1,y=1", [1, 2, 3, 4, 1, 2, 7, 4, 5]),
        ("X=1,Y=1,x=0,y=0", [5, 6, 3, 8, 9, 6, 7, 8, 9]),
    ] {
        for mode in ["C=1", "C=0"] {
            store.insert(1, 3, 3, grey([1, 2, 3, 4, 5, 6, 7, 8, 9]));
            assert_eq!(run(&mut store, &format!("Ga=c,i=1,r=1,c=1,{rectangles},w=2,h=2,{mode}")).as_deref(), Some("i=1;OK"));
            assert_eq!(store.image(1).unwrap().rgba[..], grey(moved), "{rectangles},{mode}");
        }
    }
}

#[test]
fn kitty_frame_data_is_clipped_to_the_image() {
    let mut store = two_frame_store();
    let original = store.image(1).unwrap().rgba.to_vec();
    for outside in ["x=2", "x=4294967295", "y=1", "y=4294967295", "x=4294967295,y=4294967295"] {
        assert_eq!(run(&mut store, &format!("Ga=f,i=1,r=1,f=24,{outside};AP8AAP8A")).as_deref(), Some("i=1;OK"), "{outside}");
        assert_eq!(store.image(1).unwrap().rgba[..], original, "{outside}");
    }
    assert_eq!(run(&mut store, "Ga=f,i=1,r=1,f=24,x=1;AP8AAP8A").as_deref(), Some("i=1;OK"));
    assert_eq!(store.image(1).unwrap().rgba[..], [255, 0, 0, 255, 0, 255, 0, 255]);
}

#[test]
fn tiny_transmit_only_images_have_an_independent_count_limit() {
    let mut store = Store::default();
    for id in 1..=100_000 {
        let cmd = KittyCommand { action: b't', format: 32, medium: b'd', width: 1, height: 1, id, quiet: 2, ..Default::default() };
        let (outcome, reply) = store.kitty(cmd, b"AAAAAA==");
        assert!(matches!(outcome, KittyOutcome::None));
        assert!(reply.is_none());
        assert!(store.images.len() <= MAX_IMAGES);
        assert_eq!(store.order.len(), store.images.len());
    }
    assert_eq!(store.images.len(), MAX_IMAGES);
    assert_eq!(store.bytes, MAX_IMAGES * 4);
    assert!(store.placements.is_empty());
    assert!(store.image(1).is_none());
    assert!(store.image(100_000).is_some());
    // Replacing an existing ID must not evict an unrelated image.
    store.insert(100_000, 1, 1, vec![1; 4]);
    assert_eq!(store.images.len(), MAX_IMAGES);
    assert!(store.image(100_000 - MAX_IMAGES as u32 + 1).is_some());
}

#[test]
fn image_count_eviction_releases_placements_and_animation_frames() {
    let mut store = Store::default();
    store.insert(1, 1, 1, vec![0; 4]);
    assert_eq!(run(&mut store, "Ga=f,f=32,i=1;AAAAAA==").as_deref(), Some("i=1;OK"));
    store.place(Placement { image_id: 1, placement_id: 1, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
    store.place_virtual(VirtualPlacement { image_id: 1, placement_id: 2, cols: 1, rows: 1, z: 0, alt: false });
    let root = Arc::downgrade(&store.image(1).unwrap().rgba);
    let frame = Arc::downgrade(&store.image(1).unwrap().frames[0].rgba);
    // Shown like the first one, so that it is the oldest that goes.
    for id in 2..=MAX_IMAGES as u32 {
        store.insert(id, 1, 1, vec![0; 4]);
        store.place(Placement { image_id: id, placement_id: 1, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
    }
    assert!(store.image(1).is_some(), "at the limit, no eviction");
    store.insert(MAX_IMAGES as u32 + 1, 1, 1, vec![0; 4]);
    assert_eq!(store.images.len(), MAX_IMAGES);
    assert!(store.image(1).is_none());
    assert!(store.placements.iter().all(|p| p.image_id != 1));
    assert!(store.virtuals.is_empty());
    assert!(root.upgrade().is_none());
    assert!(frame.upgrade().is_none());
    assert_eq!(store.bytes, MAX_IMAGES * 4, "eviction includes animation bytes");
}

#[test]
/// `t=s` names a local shared memory object chosen by whatever prints to the
/// terminal (also a remote SSH host): it is refused before `shm_open`, so the
/// reply cannot reveal the object and the object is neither read nor unlinked.
fn kitty_shared_memory_transmission_is_refused_without_touching_the_object() {
    let name = format!("/litty-test-{}", std::process::id());
    let cname = std::ffi::CString::new(name.clone()).unwrap();
    // SAFETY: plain POSIX calls on a descriptor this test owns.
    unsafe {
        let fd = libc::shm_open(cname.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
        assert!(fd >= 0);
        assert_eq!(libc::ftruncate(fd, 4), 0);
        let map = libc::mmap(std::ptr::null_mut(), 4, libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
        std::ptr::copy_nonoverlapping([1u8, 2, 3, 255].as_ptr(), map as *mut u8, 4);
        libc::munmap(map, 4);
        libc::close(fd);
    }
    let b64 = |s: &str| -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let b = s.as_bytes();
        let mut out = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..=c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    };
    let mut store = Store::default();
    let missing = format!("/litty-test-missing-{}", std::process::id());
    for n in [&name, &missing] {
        assert_eq!(
            run(&mut store, &format!("Ga=q,t=s,f=32,s=1,v=1,i=4;{}", b64(n))).as_deref(),
            Some("i=4;EINVAL:unsupported transmission medium"),
            "{n}"
        );
    }
    assert_eq!(
        run(&mut store, &format!("Ga=t,t=s,f=32,s=1,v=1,i=4;{}", b64(&name))).as_deref(),
        Some("i=4;EINVAL:unsupported transmission medium")
    );
    assert!(store.image(4).is_none());
    // SAFETY: as above.
    let still_there = unsafe {
        let fd = libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0);
        if fd >= 0 { libc::close(fd); }
        libc::shm_unlink(cname.as_ptr());
        fd >= 0
    };
    assert!(still_there, "the named object must not be unlinked");
}

#[test]
fn kitty_chunked_png_and_query() {
    // A 1x1 red PNG.
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    let (a, b) = png.split_at(40);
    let mut store = Store::default();
    let (c1, p1) = parse_kitty(format!("Ga=t,f=100,i=3,m=1;{a}").as_bytes().to_vec().leak()).unwrap();
    assert!(store.kitty(c1, p1).1.is_none(), "no reply before the last chunk");
    let (c2, p2) = parse_kitty(format!("Gm=0;{b}").as_bytes().to_vec().leak()).unwrap();
    assert_eq!(store.kitty(c2, p2).1.as_deref(), Some("i=3;OK"));
    assert_eq!(&store.image(3).unwrap().rgba[..], [255, 0, 0, 255]);

    let (q, p) = parse_kitty(b"Ga=q,i=31,s=1,v=1,f=24;AAAA").unwrap();
    assert_eq!(store.kitty(q, p).1.as_deref(), Some("i=31;OK"));
    assert!(store.image(31).is_none(), "a query stores nothing");
}

#[test]
fn kitty_delete_and_limits() {
    let mut store = Store::default();
    let id = store.insert(5, 1, 1, vec![0; 4]);
    store.place(Placement { image_id: id, placement_id: 0, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
    let (d, p) = parse_kitty(b"Ga=d,d=i,i=5").unwrap();
    store.kitty(d, p);
    assert!(store.placements.is_empty() && store.image(5).is_some(), "lowercase keeps the data");
    let (d, p) = parse_kitty(b"Ga=d,d=A").unwrap();
    store.kitty(d, p);
    assert!(store.images.is_empty());
}

#[test]
fn sixel_decodes_bands_repeats_and_colors() {
    // Color 1 = pure red (RGB percent); one full sixel column, then `!3` of
    // the top pixel only, next band one pixel.
    let (w, h, rgba) = decode_sixel(b"#1;2;100;0;0#1~!3@-@", true).unwrap();
    assert!(w >= 4 && h == 12);
    let at = |x: usize, y: usize| &rgba[(y * w as usize + x) * 4..(y * w as usize + x) * 4 + 4];
    assert_eq!(at(0, 0), [255, 0, 0, 255]);
    assert_eq!(at(0, 5), [255, 0, 0, 255]);
    assert_eq!(at(3, 0), [255, 0, 0, 255]);
    assert_eq!(at(3, 1), [0, 0, 0, 0], "transparent background");
    assert_eq!(at(0, 6), [255, 0, 0, 255]);
    assert!(decode_sixel(b"", false).is_none());
    // Raster attributes size the image up front.
    let (w, h, _) = decode_sixel(b"\"1;1;8;6#0~", false).unwrap();
    assert_eq!((w, h), (8, 6));
}

#[test]
fn kitty_file_transmission_security() {
    let b64 = |s: &str| -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let b = s.as_bytes();
        let mut out = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..=c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    };

    // File (`t=f`), temporary file (`t=t`) and shared memory (`t=s`) media
    // are refused with one reply, whatever the name: nothing is opened,
    // read or deleted.
    let temp_path = std::env::temp_dir().join(format!("tty-graphics-protocol-unittest-{}.raw", std::process::id()));
    std::fs::write(&temp_path, [255u8, 0, 0]).expect("write temp file");
    let temp = temp_path.to_str().unwrap().to_owned();
    let mut store = Store::default();
    for (medium, name) in [
        ("t", "/etc/tty-graphics-protocol-test"),
        ("t", temp.as_str()),
        ("f", "/etc/passwd"),
        ("f", "/tmp/.env"),
        ("f", temp.as_str()),
        ("s", "/arbitrary_shm_seg"),
        ("s", "/kitty-unittest"),
    ] {
        let res = run(&mut store, &format!("Ga=t,t={medium},f=24,s=1,v=1,i=12;{}", b64(name)));
        assert_eq!(res.as_deref(), Some("i=12;EINVAL:unsupported transmission medium"), "t={medium} {name}");
        assert!(store.image(12).is_none(), "t={medium} {name}");
    }
    let kept = temp_path.exists();
    std::fs::remove_file(&temp_path).expect("remove temp file");
    assert!(kept, "t=t must not delete the named file");
}

#[test]
fn kitty_chunked_transmission_size_limit() {
    let mut store = Store::default();
    let payload = vec![b'A'; 100];
    // Start a chunked transmission
    let (outcome, reply) = store.kitty(KittyCommand { action: b't', more: true, id: 99, ..KittyCommand::default() }, &payload);
    assert!(matches!(outcome, KittyOutcome::None));
    assert!(reply.is_none());
    assert!(store.pending.is_some());

    // Oversized chunk exceeding STORE_LIMIT
    let big_chunk = vec![b'A'; STORE_LIMIT + 1];
    let (outcome, reply) = store.kitty(KittyCommand { action: b't', more: true, ..KittyCommand::default() }, &big_chunk);
    assert!(matches!(outcome, KittyOutcome::None));
    assert_eq!(reply.as_deref(), Some("i=99;EBIG:chunked transmission exceeds size limit"));
    assert!(store.pending.is_none(), "pending must be cleared on overflow");
}

#[test]
fn kitty_chunked_transmission_abandoned_timeout() {
    let mut store = Store::default();
    let payload = vec![b'A'; 100];
    let _ = store.kitty(KittyCommand { action: b't', more: true, id: 101, ..KittyCommand::default() }, &payload);
    assert!(store.pending.is_some());

    // Artificially age the pending buffer past CHUNKED_TIMEOUT (5 seconds)
    if let Some((_, _, ref mut started)) = store.pending {
        *started = Instant::now() - Duration::from_secs(6);
    }

    // Next kitty command cleans up abandoned pending buffer
    let _ = store.kitty(KittyCommand { action: b'd', ..KittyCommand::default() }, &[]);
    assert!(store.pending.is_none(), "stale pending buffer must be dropped");
}

#[test]
fn auto_id_image_pruning() {
    let mut store = Store::default();
    let id = store.insert(0, 10, 10, vec![0; 400]);
    assert!(id >= (1 << 24), "auto id starts high");
    store.placements.push(Placement {
        image_id: id,
        placement_id: 1,
        line: 5,
        col: 0,
        cols: 2,
        rows: 2,
        src: [0, 0, 10, 10],
        z: 0,
        alt: false,
        fit: false,
    });
    assert!(store.image(id).is_some());

    // Prune before line 5: still kept
    store.prune(4);
    assert!(store.image(id).is_some());
    assert_eq!(store.placements.len(), 1);

    // Prune past line 5 + 2: placement removed and image freed
    store.prune(7);
    assert!(store.placements.is_empty());
    assert!(store.image(id).is_none(), "auto-assigned image must be removed when placements are gone");
}

/// Images with a number outlive their placements, so only the store's limits
/// bound a program that never places or deletes them.
#[test]
fn numbered_images_are_evicted_at_the_store_limits() {
    let mut store = Store::default();
    for n in 1..=3 * MAX_IMAGES {
        run(&mut store, &format!("Ga=t,f=24,s=1,v=1,I={n};/wAA"));
        store.prune_dead_auto_ids();
        assert!(store.images.len() <= MAX_IMAGES);
    }
    assert_eq!((store.images.len(), store.order.len(), store.bytes), (MAX_IMAGES, MAX_IMAGES, MAX_IMAGES * 4));
    let found = |store: &mut Store, n: usize| run(store, &format!("Ga=p,I={n}")).unwrap().ends_with(";OK");
    assert!(!found(&mut store, 2 * MAX_IMAGES), "the oldest go first");
    assert!(found(&mut store, 2 * MAX_IMAGES + 1) && found(&mut store, 3 * MAX_IMAGES));

    // And by their size: four of these fill the store.
    let mut store = Store::default();
    let cmd = KittyCommand { action: b't', number: 5, ..Default::default() };
    for _ in 0..6 {
        let rgba: Arc<[u8]> = vec![0; STORE_LIMIT / 4].into();
        store.finish_kitty(cmd.clone(), Ok(KittyPixels::Image(2048, 2048, rgba)), false);
        store.prune_dead_auto_ids();
    }
    assert_eq!((store.images.len(), store.bytes), (4, STORE_LIMIT));
}

#[test]
fn explicit_high_image_ids_survive_pruning() {
    let mut store = Store::default();
    let boundary_id = 1 << 24;
    let max_id = u32::MAX;
    store.insert(boundary_id, 10, 10, vec![0; 400]);
    store.insert(max_id, 10, 10, vec![0; 400]);

    let auto_id = store.insert(0, 10, 10, vec![0; 400]);
    store.placements.push(Placement {
        image_id: auto_id,
        placement_id: 1,
        line: 5,
        col: 0,
        cols: 2,
        rows: 2,
        src: [0, 0, 10, 10],
        z: 0,
        alt: false,
        fit: false,
    });

    // Pruning should only prune dead auto ids, not explicit images without placements
    store.prune_dead_auto_ids();
    assert!(store.image(boundary_id).is_some(), "explicit boundary ID 1<<24 must not be pruned");
    assert!(store.image(max_id).is_some(), "explicit u32::MAX ID must not be pruned");
    assert!(store.image(auto_id).is_some(), "auto image with placement must not be pruned");

    // When auto image placement is removed, only auto_id is pruned
    store.placements.clear();
    store.prune_dead_auto_ids();
    assert!(store.image(auto_id).is_none(), "auto image without placement must be pruned");
    assert!(store.image(boundary_id).is_some(), "explicit boundary ID must still survive");
    assert!(store.image(max_id).is_some(), "explicit u32::MAX ID must still survive");

    // Replacing an auto-assigned ID with explicit transmission:
    let auto_id_2 = store.insert(0, 10, 10, vec![0; 400]);
    assert!(store.image(auto_id_2).unwrap().auto);
    // Overwrite with explicit transmission of that same numeric ID
    store.insert(auto_id_2, 10, 10, vec![0; 400]);
    assert!(!store.image(auto_id_2).unwrap().auto, "must no longer be marked auto");
    store.prune_dead_auto_ids();
    assert!(store.image(auto_id_2).is_some(), "replaced explicit image must not be pruned");

    // Clear resets all
    store.clear();
    assert!(store.image(boundary_id).is_none());
    assert!(store.image(auto_id_2).is_none());
}

#[test]
fn decode_png_bounds_check() {
    // Build a minimal PNG header that declares dimensions exceeding STORE_LIMIT
    // 8192 x 8192 x 4 = 256MB > STORE_LIMIT (64MB)
    let mut png_data = super::png::encode_test_png(1, 1, 6, &[0, 0, 0, 255]);
    // Patch width and height in IHDR (offsets 16..20 and 20..24) to 8192
    png_data[16..20].copy_from_slice(&8192u32.to_be_bytes());
    png_data[20..24].copy_from_slice(&8192u32.to_be_bytes());
    // Recompute IHDR CRC (chunk type + data: bytes 12..29)
    let crc = super::png::crc32(&png_data[12..29]);
    png_data[29..33].copy_from_slice(&crc.to_be_bytes());

    let res = decode_png(&png_data);
    assert!(res.is_err());
    assert_eq!(res.unwrap_err(), "EINVAL:image too large");
}

/// 4x4 canvas whose default image (first frame) is only 2x2: the decoder
/// reports the frame size, not the canvas size (CWE-125, CWE-754).
fn sub_frame_apng() -> Vec<u8> {
    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6; // RGBA
    super::png::write_png_chunk(&mut out, b"IHDR", &ihdr);
    let mut actl = [0u8; 8];
    actl[0..4].copy_from_slice(&1u32.to_be_bytes());
    super::png::write_png_chunk(&mut out, b"acTL", &actl);
    let mut fctl = [0u8; 26];
    fctl[4..8].copy_from_slice(&2u32.to_be_bytes());
    fctl[8..12].copy_from_slice(&2u32.to_be_bytes());
    super::png::write_png_chunk(&mut out, b"fcTL", &fctl);
    let mut raw = Vec::new();
    for _ in 0..2 {
        raw.push(0);
        raw.extend_from_slice(&[255; 2 * 4]);
    }
    let z = super::png::zlib_store(&raw);
    super::png::write_png_chunk(&mut out, b"IDAT", &z);
    super::png::write_png_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn decode_png_never_returns_a_buffer_smaller_than_the_canvas() {
    match decode_png(&sub_frame_apng()) {
        Ok((w, h, rgba)) => assert_eq!(rgba.len(), (w * h * 4) as usize),
        Err(e) => assert_eq!(e, "EINVAL:bad PNG"),
    }
}

#[test]
fn decode_png_full_frame_roundtrips() {
    let out = super::png::encode_test_png(2, 1, 2, &[1, 2, 3, 4, 5, 6]);
    assert_eq!(decode_png(&out).unwrap(), (2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]));
}

/// Adam7 pass origins and steps: `(x0, y0, dx, dy)`.
const ADAM7: [(usize, usize, usize, usize); 7] =
    [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];

/// Encode `samples` (one value per channel, row-major) as a PNG at any bit
/// depth, optionally Adam7-interlaced, with `extra` chunks before `IDAT`.
fn png_from_samples(
    (w, h): (usize, usize),
    depth: u8,
    color_type: u8,
    interlace: bool,
    samples: &[u16],
    extra: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    let channels = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => unreachable!(),
    };
    assert_eq!(samples.len(), w * h * channels);
    let passes: Vec<_> = if interlace { ADAM7.to_vec() } else { vec![(0, 0, 1, 1)] };
    let mut raw = Vec::new();
    for (x0, y0, dx, dy) in passes {
        for y in (y0..h).step_by(dy) {
            if x0 >= w {
                break;
            }
            raw.push(0);
            let (mut acc, mut bits) = (0u32, 0u32);
            for x in (x0..w).step_by(dx) {
                for &v in &samples[(y * w + x) * channels..][..channels] {
                    acc = (acc << depth) | u32::from(v);
                    bits += u32::from(depth);
                    while bits >= 8 {
                        bits -= 8;
                        raw.push((acc >> bits) as u8);
                    }
                }
            }
            if bits > 0 {
                raw.push((acc << (8 - bits)) as u8);
            }
        }
    }
    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(h as u32).to_be_bytes());
    ihdr[8] = depth;
    ihdr[9] = color_type;
    ihdr[12] = u8::from(interlace);
    super::png::write_png_chunk(&mut out, b"IHDR", &ihdr);
    for (ctype, data) in extra {
        super::png::write_png_chunk(&mut out, ctype, data);
    }
    super::png::write_png_chunk(&mut out, b"IDAT", &super::png::zlib_store(&raw));
    super::png::write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn rgba_of(png: &[u8]) -> Vec<[u8; 4]> {
    decode_png(png).unwrap().2.as_chunks::<4>().0.to_vec()
}

#[test]
fn decode_png_expands_palette_with_transparency() {
    let plte = [255, 0, 0, 0, 255, 0, 0, 0, 255];
    for depth in [1u8, 2, 4, 8] {
        let indices: &[u16] = if depth == 1 { &[0, 1, 1, 0] } else { &[0, 1, 2, 1] };
        let png = png_from_samples((4, 1), depth, 3, false, indices, &[(b"PLTE", &plte), (b"tRNS", &[0x80])]);
        let expect: Vec<[u8; 4]> = indices
            .iter()
            .map(|&i| {
                let c = &plte[i as usize * 3..][..3];
                [c[0], c[1], c[2], if i == 0 { 0x80 } else { 255 }]
            })
            .collect();
        assert_eq!(rgba_of(&png), expect, "depth {depth}");
    }
}

#[test]
fn decode_png_rejects_palette_errors() {
    let missing = png_from_samples((1, 1), 8, 3, false, &[0], &[]);
    assert_eq!(decode_png(&missing).unwrap_err(), "EINVAL:bad PNG");
    let bad_depth = png_from_samples((1, 1), 4, 2, false, &[1, 2, 3], &[]);
    assert_eq!(decode_png(&bad_depth).unwrap_err(), "EINVAL:bad PNG");
}

#[test]
fn decode_png_draws_out_of_range_palette_indices_black() {
    let png = png_from_samples((2, 1), 8, 3, false, &[0, 1], &[(b"PLTE", &[1, 2, 3])]);
    assert_eq!(rgba_of(&png), [[1, 2, 3, 255], [0, 0, 0, 255]]);
}

#[test]
fn decode_png_accepts_sixteen_bit_images_up_to_the_output_limit() {
    // 4000² RGBA16: 128 MB of raw samples for 64 MB of RGBA8 output.
    let side = 4000;
    let row = 1 + side * 8;
    let png = {
        let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&(side as u32).to_be_bytes());
        ihdr[4..8].copy_from_slice(&(side as u32).to_be_bytes());
        ihdr[8] = 16;
        ihdr[9] = 6;
        super::png::write_png_chunk(&mut out, b"IHDR", &ihdr);
        super::png::write_png_chunk(&mut out, b"IDAT", &super::png::zlib_compress_zeros(row * side));
        super::png::write_png_chunk(&mut out, b"IEND", &[]);
        out
    };
    let (w, h, rgba) = decode_png(&png).unwrap();
    assert_eq!((w, h, rgba.len()), (side as u32, side as u32, side * side * 4));
}

#[test]
fn decode_png_scales_low_bit_depth_gray() {
    let gray = |depth, samples: &[u16]| rgba_of(&png_from_samples((samples.len(), 1), depth, 0, false, samples, &[]));
    let px = |g: u8| [g, g, g, 255];
    assert_eq!(gray(1, &[0, 1, 1, 0, 1, 0, 0, 1, 1]), [0, 255, 255, 0, 255, 0, 0, 255, 255].map(px));
    assert_eq!(gray(2, &[0, 1, 2, 3]), [0, 85, 170, 255].map(px));
    assert_eq!(gray(4, &[0, 7, 15]), [0, 119, 255].map(px));
}

#[test]
fn decode_png_strips_sixteen_bit_samples_to_high_byte() {
    let rgba = png_from_samples((1, 1), 16, 6, false, &[0x1234, 0xABCD, 0xFFFF, 0x80FF], &[]);
    assert_eq!(rgba_of(&rgba), [[0x12, 0xAB, 0xFF, 0x80]]);
    let ga = png_from_samples((1, 1), 16, 4, false, &[0x4000, 0x0100], &[]);
    assert_eq!(rgba_of(&ga), [[0x40, 0x40, 0x40, 0x01]]);
}

#[test]
fn decode_png_applies_trns_color_key() {
    let gray8 = png_from_samples((2, 1), 8, 0, false, &[5, 6], &[(b"tRNS", &[0, 5])]);
    assert_eq!(rgba_of(&gray8), [[5, 5, 5, 0], [6, 6, 6, 255]]);
    // 16-bit keys compare the full sample, not the stripped high byte.
    let gray16 = png_from_samples((2, 1), 16, 0, false, &[0x0102, 0x0103], &[(b"tRNS", &[1, 2])]);
    assert_eq!(rgba_of(&gray16), [[1, 1, 1, 0], [1, 1, 1, 255]]);
    let gray2 = png_from_samples((2, 1), 2, 0, false, &[1, 2], &[(b"tRNS", &[0, 2])]);
    assert_eq!(rgba_of(&gray2), [[85, 85, 85, 255], [170, 170, 170, 0]]);
    let rgb = png_from_samples((2, 1), 8, 2, false, &[1, 2, 3, 1, 2, 4], &[(b"tRNS", &[0, 1, 0, 2, 0, 3])]);
    assert_eq!(rgba_of(&rgb), [[1, 2, 3, 0], [1, 2, 4, 255]]);
    // A malformed key is ignored rather than failing the whole image.
    let bad = png_from_samples((1, 1), 8, 2, false, &[1, 2, 3], &[(b"tRNS", &[0, 1])]);
    assert_eq!(rgba_of(&bad), [[1, 2, 3, 255]]);
}

#[test]
fn decode_png_deinterlaces_adam7() {
    for (w, h, depth, color_type) in [(5, 3, 8, 6), (9, 9, 1, 0), (1, 1, 8, 2), (17, 10, 16, 2), (3, 7, 4, 3)] {
        let channels = match color_type { 0 | 3 => 1, 2 => 3, _ => 4 };
        let max = if color_type == 3 { 3 } else { (1u32 << depth) - 1 };
        let samples: Vec<u16> = (0..w * h * channels).map(|i| ((i as u32 * 7919) % (max + 1)) as u16).collect();
        let plte: &[u8] = &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let extra: &[(&[u8; 4], &[u8])] = if color_type == 3 { &[(b"PLTE", plte)] } else { &[] };
        let plain = png_from_samples((w, h), depth, color_type, false, &samples, extra);
        let adam7 = png_from_samples((w, h), depth, color_type, true, &samples, extra);
        assert_eq!(decode_png(&adam7).unwrap(), decode_png(&plain).unwrap(), "{w}x{h} depth {depth} type {color_type}");
    }
}

#[test]
fn kitty_animation_frame_limits() {
    let mut store = Store::default();
    let id = store.insert(1, 10, 10, vec![0; 400]);

    // Frame count cap: fill up to MAX_ANIMATION_FRAMES
    let img = store.images.get_mut(&id).unwrap();
    for _ in 0..MAX_ANIMATION_FRAMES {
        img.frames.push(Frame { key: next_key(), rgba: vec![0; 400].into(), gap: 40 });
    }
    let (outcome, reply) = store.kitty(KittyCommand { action: b'f', id, ..KittyCommand::default() }, &[0; 400]);
    assert!(matches!(outcome, KittyOutcome::None));
    assert_eq!(reply.as_deref(), Some("i=1;EBIG:too many animation frames"));

    // Memory limit cap:
    // Create an image with 2048 x 2048 x 4 = 16MB per frame.
    // MAX_ANIMATION_BYTES is 32MB. Root frame takes 16MB.
    // 1 additional frame takes 16MB -> total 32MB <= 32MB.
    // 2nd additional frame would take 48MB > 32MB -> EBIG.
    let mut store2 = Store::default();
    let id2 = store2.insert(2, 2048, 2048, vec![0; 2048 * 2048 * 4]);
    let img2 = store2.images.get_mut(&id2).unwrap();
    img2.frames.push(Frame { key: next_key(), rgba: vec![0; 2048 * 2048 * 4].into(), gap: 40 });
    let (outcome2, reply2) = store2.kitty(KittyCommand { action: b'f', id: id2, ..KittyCommand::default() }, &[]);
    assert!(matches!(outcome2, KittyOutcome::None));
    assert_eq!(reply2.as_deref(), Some("i=2;EBIG:animation exceeds memory limit"));
}

#[test]
fn warm_placement_scroll_and_visible_paths_do_not_allocate() {
    use crate::test_alloc::allocations;
    let mut store = Store::default();
    let id = store.insert(1, 2, 2, vec![0; 16]);
    store.placements.reserve(16);
    let mut out = Vec::with_capacity(16);
    let at = |line| Placement {
        image_id: id,
        placement_id: 0,
        line,
        col: 0,
        cols: 2,
        rows: 2,
        src: [0, 0, 2, 2],
        z: 0,
        alt: true,
        fit: false,
    };
    let now = Instant::now();
    store.place(at(10));
    store.visible(0, 24, true, now, &mut out);
    out.clear();
    assert_eq!(allocations(|| store.place(at(12))), 0, "place");
    assert_eq!(allocations(|| store.visible(0, 24, true, now, &mut out)), 0, "visible");
    assert_eq!(out.len(), 2);
    out.clear();
    assert_eq!(allocations(|| store.scroll_up(0, 23, 1, true)), 0, "scroll_up");
    assert_eq!(allocations(|| store.scroll_down(0, 23, 1, true)), 0, "scroll_down");
    assert_eq!(allocations(|| store.prune(0)), 0, "prune");
    assert_eq!(allocations(|| store.delete_lines(100..101, true)), 0, "delete_lines");
}

#[test]
fn kitty_animation_loop_length_does_not_overflow() {
    let mut store = Store::default();
    run(&mut store, "Ga=t,f=24,s=1,v=1,i=7,q=2;/wAA");
    // 200 frames of i32::MAX ms each and the largest loop count: the total
    // play time (cycle * plays) is far above u64::MAX milliseconds.
    for _ in 0..200 {
        run(&mut store, "Ga=f,f=24,i=7,z=2147483647,q=2;AP8A");
    }
    let now = Instant::now();
    let (cmd, _) = parse_kitty(b"Ga=a,i=7,s=3,c=1,v=4294967295").unwrap();
    store.kitty_animate(&cmd, now).unwrap();
    let (frame, next) = store.image(7).unwrap().frame_at(now);
    assert_eq!(frame, 0, "still inside the first frame of the first play");
    assert_eq!(next, Some(now + Duration::from_millis(40)), "root frame keeps its 40 ms gap");
}

#[test]
fn security_task2_unsupported_delete_preserves_images_and_placements() {
    for selector in b"cCpPqQxXyYzZrRfF?" {
        let mut store = Store::default();
        store.insert(7, 1, 1, vec![1, 2, 3, 255]);
        store.place(Placement { image_id: 7, placement_id: 1, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
        store.place_virtual(VirtualPlacement { image_id: 7, placement_id: 2, cols: 1, rows: 1, z: 0, alt: false });
        let placements = store.placements.clone();
        let virtuals = store.virtuals.clone();
        let pixels = Arc::clone(&store.image(7).unwrap().rgba);
        let body = format!("Ga=d,d={},i=7", char::from(*selector));
        let (cmd, payload) = parse_kitty(body.as_bytes()).unwrap();
        let (out, reply) = store.kitty(cmd, payload);
        assert!(matches!(out, KittyOutcome::None));
        assert_eq!(store.placements, placements, "selector {}", char::from(*selector));
        assert_eq!(store.virtuals, virtuals);
        assert!(Arc::ptr_eq(&store.image(7).unwrap().rgba, &pixels));
        assert_eq!(reply.as_deref(), Some("i=7;EINVAL:unsupported delete selector"));
    }
}

#[test]
fn security_task2_numbered_transmission_reports_assigned_id() {
    let mut store = Store::default();
    for action in *b"tT" {
        let body = format!("Ga={},f=24,s=1,v=1,I=42,p=3;/wAA", char::from(action));
        let (cmd, payload) = parse_kitty(body.as_bytes()).unwrap();
        let (out, reply) = store.kitty(cmd, payload);
        let id = *store.order.last().unwrap();
        assert_ne!(id, 0);
        assert_eq!(reply, Some(format!("i={id},I=42,p=3;OK")));
        if action == b'T' { assert!(matches!(out, KittyOutcome::Place { id: placed } if placed == id)); }
        assert_eq!(&store.image(id).unwrap().rgba[..], &[255, 0, 0, 255]);
    }
    assert_eq!(store.images.len(), 2, "numbers do not replace earlier transmissions");
}

fn task2_base64(data: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    for chunk in data.chunks(3) {
        let n = u32::from(chunk[0]) << 16 | u32::from(*chunk.get(1).unwrap_or(&0)) << 8 | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() { out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]); }
    }
    out
}

#[test]
fn security_task2_file_decode_failures_do_not_reveal_existence() {
    let root = std::env::temp_dir().join(format!("tty-graphics-protocol-task2-{}", next_key()));
    std::fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { std::fs::remove_dir_all(&self.0).expect("remove test directory"); } }
    let _cleanup = Cleanup(root.clone());
    for medium in *b"ft" {
        for (format, compression, bytes) in [
            (24, 0, vec![1]),
            (100, 0, b"not a PNG".to_vec()),
            (24, b'z', b"not zlib".to_vec()),
            (100, b'z', super::png::zlib_store(b"not a PNG")),
        ] {
            let path = root.join("tty-graphics-protocol-image");
            let payload = task2_base64(path.to_str().unwrap().as_bytes());
            let cmd = KittyCommand { action: b't', medium, format, compression, width: 1, height: 1, id: 7, ..Default::default() };
            let missing = decode_kitty(&cmd, &payload).unwrap_err();
            std::fs::write(&path, bytes).unwrap();
            let invalid = decode_kitty(&cmd, &payload).unwrap_err();
            // A file that decodes (one RGB or RGBA pixel) is refused the same way.
            std::fs::write(&path, [1u8, 2, 3, 4]).unwrap();
            let valid = decode_kitty(&KittyCommand { format: 32, compression: 0, ..cmd }, &payload).unwrap_err();
            let kept = path.exists();
            if kept { std::fs::remove_file(&path).unwrap(); }
            assert!(kept, "medium {} must not delete the file", char::from(medium));
            assert_eq!(invalid, missing, "medium {} format {format} compression {compression}", char::from(medium));
            assert_eq!(valid, missing, "medium {} format {format} compression {compression}", char::from(medium));
            assert_eq!(invalid, "EINVAL:unsupported transmission medium");
        }
    }
}

#[test]
fn security_task2_png_returns_default_image_with_later_small_animation_frame() {
    let rgba = [12, 34, 56, 255].repeat(16);
    let mut png = super::png::encode_test_png(4, 4, 6, &rgba);
    // Insert acTL immediately after IHDR, then add a separate animation frame after IDAT.
    let mut actl = Vec::new();
    super::png::write_png_chunk(&mut actl, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    png.splice(33..33, actl);
    png.truncate(png.len() - 12);
    let mut fctl = [0u8; 26];
    fctl[4..8].copy_from_slice(&2u32.to_be_bytes());
    fctl[8..12].copy_from_slice(&2u32.to_be_bytes());
    fctl[12..16].copy_from_slice(&1u32.to_be_bytes());
    fctl[16..20].copy_from_slice(&1u32.to_be_bytes());
    fctl[20..22].copy_from_slice(&1u16.to_be_bytes());
    fctl[22..24].copy_from_slice(&10u16.to_be_bytes());
    super::png::write_png_chunk(&mut png, b"fcTL", &fctl);
    let mut fdat = 1u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&super::png::zlib_store(&[0, 255, 0, 0, 255, 255, 0, 0, 255].repeat(2)));
    super::png::write_png_chunk(&mut png, b"fdAT", &fdat);
    super::png::write_png_chunk(&mut png, b"IEND", &[]);
    assert_eq!(decode_png(&png).unwrap(), (4, 4, rgba));
}

#[test]
fn kitty_supported_delete_selectors_select_placements() {
    for selector in [0, b'a', b'A', b'i', b'I'] {
        let mut store = Store::default();
        for id in [7, 8] {
            store.insert(id, 1, 1, vec![id as u8; 4]);
            for pid in [1, 2] {
                store.place(Placement { image_id: id, placement_id: pid, line: pid as usize, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
                store.place_virtual(VirtualPlacement { image_id: id, placement_id: pid, cols: 1, rows: 1, z: 0, alt: false });
            }
        }
        let cmd = KittyCommand { action: b'd', delete: selector, id: 7, placement_id: 1, ..Default::default() };
        assert!(store.kitty(cmd, &[]).1.is_none());
        match selector {
            b'i' => {
                assert_eq!(store.placements.len(), 3);
                assert_eq!(store.virtuals.len(), 3);
                assert_eq!(store.images.len(), 2);
                assert!(!store.placements.iter().any(|p| p.image_id == 7 && p.placement_id == 1));
            }
            b'I' => {
                // Like `i`, but placement 2 still shows image 7, so its data stays.
                assert_eq!(store.images.len(), 2);
                assert_eq!(store.placements.len(), 3);
                assert_eq!(store.virtuals.len(), 3);
                assert!(!store.placements.iter().any(|p| p.image_id == 7 && p.placement_id == 1));
            }
            _ => {
                assert!(store.placements.is_empty());
                assert!(store.virtuals.is_empty());
                assert_eq!(store.images.len(), if selector == b'A' { 0 } else { 2 });
            }
        }
    }
}

#[test]
fn kitty_numbered_replies_preserve_quiet_explicit_and_anonymous_behavior() {
    for quiet in [0, 1, 2] {
        let mut store = Store::default();
        let cmd = KittyCommand { action: b't', medium: b'd', format: 24, width: 1, height: 1, number: 42, id: 7, quiet, ..Default::default() };
        let reply = store.kitty(cmd, b"/wAA").1;
        assert_eq!(reply.as_deref(), if quiet == 0 { Some("i=7,I=42;OK") } else { None });
        assert!(store.image(7).is_some());
    }
    let mut store = Store::default();
    let (cmd, payload) = parse_kitty(b"Ga=t,f=24,s=1,v=1;/wAA").unwrap();
    assert!(store.kitty(cmd, payload).1.is_none());
    let (cmd, payload) = parse_kitty(b"Ga=d,d=z,i=7,q=2").unwrap();
    assert!(store.kitty(cmd, payload).1.is_none());
}

#[test]
fn decode_png_rejects_small_default_and_nonzero_default_offsets() {
    assert_eq!(decode_png(&sub_frame_apng()).unwrap_err(), "EINVAL:bad PNG");
    let mut png = super::png::encode_test_png(4, 4, 6, &[255; 64]);
    let mut chunks = Vec::new();
    super::png::write_png_chunk(&mut chunks, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut fctl = [0u8; 26];
    fctl[4..8].copy_from_slice(&4u32.to_be_bytes());
    fctl[8..12].copy_from_slice(&4u32.to_be_bytes());
    fctl[12..16].copy_from_slice(&1u32.to_be_bytes());
    super::png::write_png_chunk(&mut chunks, b"fcTL", &fctl);
    png.splice(33..33, chunks);
    assert_eq!(decode_png(&png).unwrap_err(), "EINVAL:bad PNG");
}

fn screen_placement(image_id: u32, placement_id: u32, alt: bool) -> Placement {
    Placement { image_id, placement_id, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt, fit: false }
}

fn transmit_on(store: &mut Store, id: u32, alt: bool) {
    let cmd = KittyCommand { action: b't', format: 32, medium: b'd', width: 1, height: 1, id, quiet: 2, ..Default::default() };
    assert!(store.kitty_on(cmd, b"AAAAAA==", alt).1.is_none());
}

fn delete_on(store: &mut Store, delete: u8, id: u32, placement_id: u32, alt: bool) {
    let cmd = KittyCommand { action: b'd', delete, id, placement_id, ..Default::default() };
    assert!(store.kitty_on(cmd, &[], alt).1.is_none());
}

#[test]
fn kitty_delete_uppercase_i_with_placement_id_frees_only_unused_data() {
    let mut store = Store::default();
    transmit_on(&mut store, 7, false);
    store.place(screen_placement(7, 1, false));
    store.place(screen_placement(7, 2, false));
    delete_on(&mut store, b'I', 7, 1, false);
    let left: Vec<u32> = store.placements.iter().map(|p| p.placement_id).collect();
    assert_eq!(left, [2], "`d=I,p=1` removes only placement 1");
    assert!(store.image(7).is_some(), "placement 2 still shows image 7");
    delete_on(&mut store, b'I', 7, 2, false);
    assert!(store.placements.is_empty());
    assert!(store.image(7).is_none(), "the last placement went, so the data is freed");
}

#[test]
fn kitty_uppercase_deletes_keep_unplaced_images_of_the_other_screen() {
    let mut store = Store::default();
    transmit_on(&mut store, 9, false);
    transmit_on(&mut store, 10, true);
    delete_on(&mut store, b'A', 0, 0, true);
    assert!(store.image(9).is_some(), "`d=A` on the alternate screen freed a main-screen image");
    assert!(store.image(10).is_none(), "the alternate screen's own unplaced image is freed");
    delete_on(&mut store, b'I', 9, 0, true);
    assert!(store.image(9).is_some(), "`d=I` on the alternate screen freed a main-screen image");
    delete_on(&mut store, b'I', 9, 0, false);
    assert!(store.image(9).is_none());
}

#[test]
fn placing_an_id_on_one_screen_keeps_the_other_screens_placement() {
    let mut store = Store::default();
    transmit_on(&mut store, 7, false);
    store.place(screen_placement(7, 1, false));
    store.place(screen_placement(7, 1, true));
    let screens: Vec<bool> = store.placements.iter().map(|p| p.alt).collect();
    assert_eq!(screens, [false, true]);
    store.place(screen_placement(7, 1, true));
    assert_eq!(store.placements.len(), 2, "same id on the same screen still replaces");
}

#[test]
fn kitty_delete_uppercase_i_without_placement_id_frees_the_image() {
    let mut store = Store::default();
    transmit_on(&mut store, 7, false);
    store.place(screen_placement(7, 1, false));
    store.place(screen_placement(7, 2, false));
    delete_on(&mut store, b'I', 7, 0, false);
    assert!(store.placements.is_empty());
    assert!(store.image(7).is_none());
}

#[test]
fn leaving_the_alternate_screen_frees_its_unused_images() {
    let mut store = Store::default();
    transmit_on(&mut store, 7, false);
    transmit_on(&mut store, 8, true);
    transmit_on(&mut store, 9, true);
    store.place(screen_placement(7, 0, true));
    store.place(screen_placement(9, 0, false));
    store.leave_alt();
    assert!(store.placements.iter().all(|p| !p.alt));
    assert!(store.image(7).is_some(), "main-screen images stay");
    assert!(store.image(8).is_none(), "the alternate screen's unused image goes with it");
    assert!(store.image(9).is_some(), "still shown by a main-screen placement");
}

#[test]
fn a_virtual_placement_on_one_screen_keeps_the_other_screens() {
    let mut store = Store::default();
    let virt = |alt| VirtualPlacement { image_id: 7, placement_id: 1, cols: 1, rows: 1, z: 0, alt };
    store.place_virtual(virt(false));
    store.place_virtual(virt(true));
    assert_eq!(store.virtuals.len(), 2);
    store.place_virtual(virt(true));
    assert_eq!(store.virtuals.len(), 2, "same id on the same screen still replaces");
}

#[test]
fn next_scroll_frees_an_image_orphaned_by_a_placement_cap() {
    let mut store = Store::default();
    let shown = store.insert(1, 1, 1, vec![0; 4]);
    let regular = store.insert(0, 1, 1, vec![0; 4]);
    let virtual_only = store.insert(0, 1, 1, vec![0; 4]);
    let at = |image_id| Placement { image_id, placement_id: 0, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false };
    let virtual_of = |image_id, placement_id| VirtualPlacement { image_id, placement_id, cols: 1, rows: 1, z: 0, alt: false };
    // Oldest entries of both lists, so the next cap drain drops them.
    store.place(at(regular));
    store.place_virtual(virtual_of(virtual_only, 1));
    for _ in 1..MAX_PLACEMENTS {
        store.place(at(shown));
    }
    for i in 1..MAX_VIRTUALS {
        store.place_virtual(virtual_of(shown, i as u32 + 1));
    }
    // `prune(0)` is a scroll on which nothing expires.
    store.prune(0);
    store.place(at(shown));
    store.prune(0);
    assert!(store.image(regular).is_none(), "regular cap");
    assert!(store.image(virtual_only).is_some(), "still has its virtual placement");
    store.place_virtual(virtual_of(shown, 0));
    store.prune(0);
    assert!(store.image(virtual_only).is_none(), "virtual cap");
}

#[test]
fn sixel_without_a_size_hint_is_capped_by_its_own_size() {
    // Under `MAX_PIXELS`, but over it once padded to powers of two. Each size
    // grows width first, then height first. On the canvas itself: decoding
    // would convert over 10 million pixels to RGBA.
    for (w, h) in [(5000, 2052), (3000, 4098), (4098, 3000), (8192, 2046)] {
        for width_first in [true, false] {
            let bands = h / 6;
            let across = (0..w).map(|x| (x, 0));
            let down = (0..bands).map(|band| (0, band));
            let puts: Vec<(usize, usize)> = if width_first {
                across.chain(down).collect()
            } else {
                down.chain(across.map(|(x, _)| (x, bands - 1))).collect()
            };
            let mut canvas = SixelCanvas::default();
            for &(x, band) in &puts {
                assert!(canvas.put(x, band, 0b1, 1).is_some(), "{w}x{h}: {x},{band} refused");
            }
            assert!(puts.iter().all(|&(x, band)| canvas.at(x, band * 6) == 2), "{w}x{h}: pixels lost");
        }
    }
}

#[test]
fn storing_a_decoded_image_keeps_the_buffer_of_the_job() {
    // `complete_image` runs under the grid lock: it must not copy the pixels.
    use crate::terminal::grid::ImageCompletion;
    let mut grid = crate::terminal::grid::Grid::new(80, 24);
    grid.defer_images = true;
    let mut parser = vte::Parser::new();
    for stream in ["\x1bPq~\x1b\\", "\x1b_Ga=t,i=7,f=32,s=1,v=1;/wAA/w==\x1b\\"] {
        let mut offset = 0;
        while offset < stream.len() && grid.image_job.is_none() {
            offset += grid.feed_bytes(&mut parser, &stream.as_bytes()[offset..]);
        }
        let done = grid.image_job.take().expect("an image job").decode();
        let decoded = match &done {
            ImageCompletion::Sixel(Some((_, _, rgba))) => rgba.as_ptr(),
            ImageCompletion::Kitty(_, Ok(KittyPixels::Image(_, _, rgba))) => rgba.as_ptr(),
            _ => panic!("{stream:?}: no image"),
        };
        grid.complete_image(done);
        let stored = grid.graphics.images.values().any(|img| img.rgba.as_ptr() == decoded);
        assert!(stored, "{stream:?}: the pixels were copied");
    }
}

#[test]
fn every_way_of_dropping_an_image_counts_its_bytes() {
    let dropped = || DROPPED_HERE.replace(0);
    dropped();
    let mut store = Store::default();
    store.insert(1, 2, 2, vec![0; 16]);
    store.insert(2, 1, 1, vec![0; 4]);
    assert_eq!(dropped(), 0, "stored images are not dropped");
    store.insert(1, 1, 1, vec![0; 4]);
    assert_eq!(dropped(), 16, "replaced");
    store.remove_image(2, true);
    assert_eq!(dropped(), 4, "deleted");
    store.clear();
    assert_eq!(dropped(), 4, "reset");
    store.insert(3, 1, 1, vec![0; 4]);
    drop(store);
    assert_eq!(dropped(), 4, "pane closed");
}

/// Numbered images that a program never deletes go before one on screen, as
/// Kitty frees what nothing shows first.
#[test]
fn the_store_evicts_images_that_nothing_shows_first() {
    let mut store = Store::default();
    let quarter = |store: &mut Store, number: u32| {
        let rgba: Arc<[u8]> = vec![0; STORE_LIMIT / 4].into();
        let cmd = KittyCommand { action: b't', number, ..Default::default() };
        store.finish_kitty(cmd, Ok(KittyPixels::Image(2048, 2048, rgba)), false);
        *store.order.last().unwrap()
    };
    let shown = quarter(&mut store, 1);
    store.place(Placement { image_id: shown, placement_id: 0, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
    let unshown: Vec<u32> = (2..=5).map(|n| quarter(&mut store, n)).collect();
    assert!(store.image(shown).is_some() && store.placements.len() == 1);
    assert!(store.image(unshown[0]).is_none(), "the oldest unshown one went");
    assert!(unshown[1..].iter().all(|&id| store.image(id).is_some()));

    // With all the others shown, the newest, not yet placed, stays.
    for &id in &unshown[1..] {
        store.place(Placement { image_id: id, placement_id: 0, line: 0, col: 0, cols: 1, rows: 1, src: [0, 0, 1, 1], z: 0, alt: false, fit: false });
    }
    let newest = quarter(&mut store, 6);
    assert!(store.image(newest).is_some() && store.image(shown).is_none(), "the oldest shown one went");
}

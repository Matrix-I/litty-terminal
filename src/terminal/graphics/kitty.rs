//! Kitty graphics protocol: command parsing, chunked transmission, reply
//! formatting and the CPU-side decoders (raw RGB/RGBA, PNG). Only direct
//! (`t=d`) transmission is accepted; file, temporary file and shared memory
//! media are refused (see `UNSUPPORTED_MEDIUM`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::animation::{BaseFrame, ComposedFrame};
use super::store::Store;
use super::{MAX_PIXELS, MAX_SIDE, STORE_LIMIT};
use crate::terminal::base64;

/// The `key=value` control data of a Kitty graphics command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KittyCommand {
    pub action: u8,
    pub quiet: u8,
    pub format: u32,
    pub medium: u8,
    pub compression: u8,
    pub more: bool,
    pub id: u32,
    pub number: u32,
    pub placement_id: u32,
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub cols: u32,
    pub rows: u32,
    pub z: i32,
    pub no_cursor_move: bool,
    /// `U=1`: a virtual placement shown through unicode placeholders.
    pub unicode: bool,
    /// `X=1` (`a=f`): replace the frame's pixels instead of blending over them.
    pub replace: bool,
    /// `X=` / `Y=` (`a=c`): top-left of the source rectangle; `C=1`: overwrite.
    pub src_left: u32,
    pub src_top: u32,
    pub overwrite: bool,
    /// `d=` delete selector.
    pub delete: u8,
}

/// Parse `G<control>;<payload>` (the APC body after `ESC _`).
pub fn parse_kitty(body: &[u8]) -> Option<(KittyCommand, &[u8])> {
    let body = body.strip_prefix(b"G")?;
    let (control, payload) = match body.iter().position(|&b| b == b';') {
        Some(i) => (&body[..i], &body[i + 1..]),
        None => (body, &b""[..]),
    };
    let mut c = KittyCommand { action: b't', format: 32, medium: b'd', ..Default::default() };
    for kv in control.split(|&b| b == b',') {
        let Some(eq) = kv.iter().position(|&b| b == b'=') else { continue };
        let (k, v) = (&kv[..eq], &kv[eq + 1..]);
        let num = || std::str::from_utf8(v).ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let ch = v.first().copied().unwrap_or(0);
        match k {
            b"a" => c.action = ch,
            b"q" => c.quiet = num() as u8,
            b"f" => c.format = num(),
            b"t" => c.medium = ch,
            b"o" => c.compression = ch,
            b"m" => c.more = num() == 1,
            b"i" => c.id = num(),
            b"I" => c.number = num(),
            b"p" => c.placement_id = num(),
            b"s" => c.width = num(),
            b"v" => c.height = num(),
            b"x" => c.x = num(),
            b"y" => c.y = num(),
            b"w" => c.src_w = num(),
            b"h" => c.src_h = num(),
            b"c" => c.cols = num(),
            b"r" => c.rows = num(),
            b"z" => c.z = std::str::from_utf8(v).ok().and_then(|s| s.parse().ok()).unwrap_or(0),
            // `C=1`: no cursor movement when placing; overwrite when composing (`a=c`).
            b"C" => {
                c.no_cursor_move = num() == 1;
                c.overwrite = c.no_cursor_move;
            }
            b"U" => c.unicode = num() == 1,
            b"X" => {
                c.replace = num() == 1;
                c.src_left = num();
            }
            b"Y" => c.src_top = num(),
            b"d" => c.delete = ch,
            _ => {}
        }
    }
    Some((c, payload))
}

/// What the terminal must do after a Kitty command.
pub enum KittyOutcome {
    /// Nothing visible (transmit only, delete, chunk in progress).
    None,
    /// Show image `id` at the cursor.
    Place { id: u32 },
}

type DecodedImage = Result<(u32, u32, Vec<u8>), String>;

pub(crate) enum KittyPreparation {
    Complete(KittyOutcome, Option<String>),
    Job(KittyJob),
}

/// The pixel work of a command, which runs without the grid lock.
pub(crate) struct KittyJob {
    pub(super) cmd: KittyCommand,
    pub(super) work: KittyWork,
}

pub(super) enum KittyWork {
    /// `a=t`, `a=T`, `a=q`: decode the payload.
    Decode(Vec<u8>),
    /// `a=f`: decode the payload and put it on the frame.
    Frame(Vec<u8>, BaseFrame),
    /// `a=c`: copy a rectangle of these pixels to the frame.
    Compose(Arc<[u8]>, BaseFrame),
}

/// What a [`KittyJob`] made, or its error reply.
pub(crate) type KittyResult = Result<KittyPixels, String>;

pub(crate) enum KittyPixels {
    /// Width, height and RGBA of a transmitted image.
    Image(u32, u32, Arc<[u8]>),
    Frame(ComposedFrame),
}

impl KittyJob {
    pub(crate) fn run(self) -> (KittyCommand, KittyResult) {
        let KittyJob { mut cmd, work } = self;
        let result = match work {
            KittyWork::Decode(data) => decode_kitty(&cmd, &data).map(|(w, h, rgba)| KittyPixels::Image(w, h, rgba.into())),
            KittyWork::Frame(data, base) => {
                if cmd.width == 0 { cmd.width = base.width; }
                if cmd.height == 0 { cmd.height = base.height; }
                decode_kitty(&cmd, &data).map(|decoded| KittyPixels::Frame(base.overlay(&cmd, decoded)))
            }
            KittyWork::Compose(source, base) => Ok(KittyPixels::Frame(base.copy_from(&cmd, &source))),
        };
        (cmd, result)
    }
}

fn kitty_reply(c: &KittyCommand, msg: &str) -> Option<String> {
    let ok = msg == "OK";
    if (c.id == 0 && c.number == 0) || (ok && c.quiet >= 1) || c.quiet >= 2 {
        return None;
    }
    let mut r = format!("i={}", c.id);
    if c.number != 0 {
        r.push_str(&format!(",I={}", c.number));
    }
    if c.placement_id != 0 {
        r.push_str(&format!(",p={}", c.placement_id));
    }
    Some(format!("{r};{msg}"))
}

impl Store {
    /// Run a Kitty command on the main screen. Returns the outcome and the
    /// reply body (`OK` or an error such as `ENOENT:...`), already filtered by `q=`.
    #[cfg(test)]
    pub fn kitty(&mut self, cmd: KittyCommand, payload: &[u8]) -> (KittyOutcome, Option<String>) {
        self.kitty_on(cmd, payload, false)
    }

    /// [`Store::kitty`] on the main (`alt` false) or alternate screen.
    #[cfg(test)]
    pub fn kitty_on(&mut self, cmd: KittyCommand, payload: &[u8], alt: bool) -> (KittyOutcome, Option<String>) {
        match self.prepare_kitty(cmd, payload, alt) {
            KittyPreparation::Complete(outcome, reply) => (outcome, reply),
            KittyPreparation::Job(job) => {
                let (cmd, result) = job.run();
                self.finish_kitty(cmd, result, alt)
            }
        }
    }

    /// Forget the chunked transmission in progress.
    pub fn abandon_transfer(&mut self) {
        self.pending = None;
    }

    /// Forget a chunked transmission whose sender stopped sending. Returns how
    /// long one still in progress may wait for its next chunk.
    pub(crate) fn expire_transfer(&mut self, now: Instant) -> Option<Duration> {
        const CHUNKED_TIMEOUT: Duration = Duration::from_secs(5);
        let (_, _, last_active) = self.pending.as_ref()?;
        let left = CHUNKED_TIMEOUT.saturating_sub(now.duration_since(*last_active));
        if left.is_zero() {
            self.pending = None;
            return None;
        }
        Some(left)
    }

    /// Whether a chunked transmission is in progress; `age` makes it older.
    #[cfg(test)]
    pub(crate) fn age_transfer(&mut self, age: Duration) -> bool {
        if let Some((_, _, last_active)) = &mut self.pending {
            *last_active -= age;
        }
        self.pending.is_some()
    }

    /// Assemble chunks and check the command under the grid lock; the returned
    /// job runs without it.
    /// `alt`: the alternate screen is active (scopes deletions).
    pub(crate) fn prepare_kitty(&mut self, cmd: KittyCommand, payload: &[u8], alt: bool) -> KittyPreparation {
        let now = Instant::now();
        self.expire_transfer(now);

        // Chunked transmissions: collect until `m=0`; only the first chunk has the keys.
        let (mut cmd, data) = match self.pending.take() {
            Some((first, mut data, _)) if matches!(first.action, b't' | b'T' | b'q' | b'f') => {
                data.extend_from_slice(payload);
                if data.len() > STORE_LIMIT {
                    return KittyPreparation::Complete(KittyOutcome::None, kitty_reply(&first, "EBIG:chunked transmission exceeds size limit"));
                }
                if cmd.more {
                    self.pending = Some((first, data, now));
                    return KittyPreparation::Complete(KittyOutcome::None, None);
                }
                (first, data)
            }
            _ if cmd.more && matches!(cmd.action, b't' | b'T' | b'q' | b'f') => {
                if payload.len() > STORE_LIMIT {
                    return KittyPreparation::Complete(KittyOutcome::None, kitty_reply(&cmd, "EBIG:chunked transmission exceeds size limit"));
                }
                self.pending = Some((cmd, payload.to_vec(), now));
                return KittyPreparation::Complete(KittyOutcome::None, None);
            }
            _ => (cmd, payload.to_vec()),
        };
        if cmd.id == 0 && matches!(cmd.action, b'p' | b'f' | b'c' | b'a') {
            cmd.id = self.id_of_number(cmd.number);
        }
        let work = match cmd.action {
            b't' | b'T' | b'q' => Ok(KittyWork::Decode(data)),
            b'f' => self.prepare_frame(&cmd).map(|base| KittyWork::Frame(data, base)),
            b'c' => self.prepare_compose(&cmd).map(|(source, base)| KittyWork::Compose(source, base)),
            _ => {
                let (outcome, reply) = self.run_kitty(&cmd, alt);
                return KittyPreparation::Complete(outcome, reply);
            }
        };
        match work {
            Ok(work) => KittyPreparation::Job(KittyJob { cmd, work }),
            Err(e) => KittyPreparation::Complete(KittyOutcome::None, kitty_reply(&cmd, &e)),
        }
    }

    /// The newest image sent with `I=number`, or 0, which no image has.
    fn id_of_number(&self, number: u32) -> u32 {
        let has_number = |id: &&u32| number != 0 && self.images.get(id).is_some_and(|img| img.number == number);
        self.order.iter().rev().find(has_number).copied().unwrap_or(0)
    }

    /// Store what a [`KittyJob`] made, under the grid lock.
    pub(crate) fn finish_kitty(&mut self, cmd: KittyCommand, result: KittyResult, alt: bool) -> (KittyOutcome, Option<String>) {
        match result {
            Ok(KittyPixels::Image(w, h, rgba)) => {
                if cmd.action == b'q' {
                    return (KittyOutcome::None, kitty_reply(&cmd, "OK"));
                }
                let id = self.insert(cmd.id, w, h, rgba);
                if let Some(img) = self.images.get_mut(&id) {
                    img.alt = alt;
                    img.number = cmd.number;
                    // Its sender can still name it, as one with an id.
                    img.auto &= cmd.number == 0;
                }
                let out = if cmd.action == b'T' { KittyOutcome::Place { id } } else { KittyOutcome::None };
                let mut reply_cmd = cmd;
                if reply_cmd.number != 0 {
                    reply_cmd.id = id;
                }
                (out, kitty_reply(&reply_cmd, "OK"))
            }
            Ok(KittyPixels::Frame(frame)) => match self.finish_frame(&cmd, frame) {
                Ok(()) => (KittyOutcome::None, kitty_reply(&cmd, "OK")),
                Err(e) => (KittyOutcome::None, kitty_reply(&cmd, &e)),
            },
            Err(e) => (KittyOutcome::None, kitty_reply(&cmd, &e)),
        }
    }

    /// The commands without pixel work, run at once under the grid lock.
    fn run_kitty(&mut self, cmd: &KittyCommand, alt: bool) -> (KittyOutcome, Option<String>) {
        match cmd.action {
            b'p' => {
                if self.images.contains_key(&cmd.id) {
                    (KittyOutcome::Place { id: cmd.id }, kitty_reply(cmd, "OK"))
                } else {
                    (KittyOutcome::None, kitty_reply(cmd, "ENOENT:image not found"))
                }
            }
            b'd' => {
                if !matches!(cmd.delete, 0 | b'a' | b'A' | b'i' | b'I' | b'n' | b'N') {
                    return (KittyOutcome::None, kitty_reply(cmd, "EINVAL:unsupported delete selector"));
                }
                self.kitty_delete(cmd, alt);
                (KittyOutcome::None, None)
            }
            b'a' => match self.kitty_animate(cmd, Instant::now()) {
                Ok(()) => (KittyOutcome::None, kitty_reply(cmd, "OK")),
                Err(e) => (KittyOutcome::None, kitty_reply(cmd, &e)),
            },
            _ => (KittyOutcome::None, kitty_reply(cmd, "EINVAL:unsupported action")),
        }
    }

    /// `a=d`: lowercase keeps the image data, uppercase frees it too. Kitty
    /// keeps one image store per screen, so only the current screen's
    /// placements go, and only that screen's images that nothing shows any
    /// more are freed.
    fn kitty_delete(&mut self, cmd: &KittyCommand, alt: bool) {
        let (selector, pid) = (cmd.delete, cmd.placement_id);
        // `n` names the image by its number, as `a=p` does.
        let id = match selector {
            b'n' | b'N' => self.id_of_number(cmd.number),
            _ => cmd.id,
        };
        let hit = |image_id: u32, placement_id: u32| match selector {
            b'i' | b'I' | b'n' | b'N' => image_id == id && (pid == 0 || placement_id == pid),
            // Only `a`/`A` (and the omitted default) reach this arm;
            // unsupported selectors are rejected before any mutation.
            _ => true,
        };
        self.placements.retain(|p| p.alt != alt || !hit(p.image_id, p.placement_id));
        self.virtuals.retain(|v| v.alt != alt || !hit(v.image_id, v.placement_id));
        // Lowercase leaves auto-id images for the next scroll to collect.
        self.orphans = true;
        if selector.is_ascii_uppercase() {
            self.free_unshown(alt, matches!(selector, b'I' | b'N').then_some(id));
        }
    }
}

/// The one reply for file (`t=f`), temporary file (`t=t`) and shared memory
/// (`t=s`) transmissions, sent before any filesystem or shared memory access.
/// Their names come from whatever prints to the terminal, also a program on a
/// remote SSH host: any answer that depended on the named object (read and
/// decoded, too small, missing) told it which local files exist and their
/// minimum size (CWE-200), and `t=t` / `t=s` deleted the object once read.
const UNSUPPORTED_MEDIUM: &str = "EINVAL:unsupported transmission medium";

/// Decode a transmission into `(width, height, rgba)`. Only direct (`t=d`)
/// data is accepted.
pub(crate) fn decode_kitty(c: &KittyCommand, payload: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if c.medium != b'd' {
        return Err(UNSUPPORTED_MEDIUM.into());
    }
    if matches!(c.format, 24 | 32) {
        let (w, h) = (c.width, c.height);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || (w as usize) * (h as usize) > MAX_PIXELS {
            return Err("EINVAL:bad image size".into());
        }
    }
    let data = base64::decode(payload).ok_or("EINVAL:bad base64")?;
    decode_kitty_pixels(c, data)
}

/// Decode the transmitted bytes (zlib, then PNG or raw RGB/RGBA).
fn decode_kitty_pixels(c: &KittyCommand, data: Vec<u8>) -> DecodedImage {
    let data = if c.compression == b'z' {
        super::png::zlib_decompress_with_limit(&data, STORE_LIMIT).map_err(String::from)?
    } else {
        data
    };
    match c.format {
        100 => super::png::decode_png(&data),
        24 | 32 => {
            let (w, h) = (c.width, c.height);
            let bpp = if c.format == 24 { 3 } else { 4 };
            if w == 0
                || h == 0
                || w > MAX_SIDE
                || h > MAX_SIDE
                || (w as usize) * (h as usize) > MAX_PIXELS
                || data.len() < (w * h * bpp) as usize
            {
                return Err("EINVAL:bad image size".into());
            }
            let rgba = if bpp == 4 {
                data[..(w * h * 4) as usize].to_vec()
            } else {
                data[..(w * h * 3) as usize].as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
            };
            Ok((w, h, rgba))
        }
        _ => Err("EINVAL:unsupported format".into()),
    }
}

/// Put RGBA `src` on `dst`: a copy, or source-over blending (straight alpha).
pub(super) fn compose_pixel(dst: &mut [u8], src: &[u8], replace: bool) {
    if replace {
        dst.copy_from_slice(src);
        return;
    }
    let (sa, da) = (src[3] as u32, dst[3] as u32);
    let out_a = sa + da * (255 - sa) / 255;
    for k in 0..3 {
        if let Some(c) = (src[k] as u32 * sa + dst[k] as u32 * da * (255 - sa) / 255).checked_div(out_a) {
            dst[k] = c.min(255) as u8;
        }
    }
    dst[3] = out_a as u8;
}

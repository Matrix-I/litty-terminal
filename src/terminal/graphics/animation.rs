//! Kitty animation: extra frames (`a=f`), frame composition (`a=c`) and
//! clock-driven playback (`a=a`). Frame data stays on the CPU side; the
//! renderer picks the frame to upload through [`Image::shown`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::kitty::{compose_pixel, KittyCommand};
use super::store::Store;
use super::{next_key, MAX_ANIMATION_BYTES, MAX_ANIMATION_FRAMES};

pub struct Image {
    /// The root frame (frame 1).
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    /// The terminal picked its id and it has no number, so its sender cannot
    /// name it: it is freed once nothing shows it.
    pub auto: bool,
    /// The number (`I=`) its sender gave it, 0 for none. Not unique.
    pub(super) number: u32,
    /// Transmitted while the alternate screen was active. Kitty keeps one
    /// image store per screen; uppercase deletes free only their own screen's.
    pub(super) alt: bool,
    /// Kitty animation frames 2.. (`a=f`) and playback state (`a=a`).
    pub(super) frames: Vec<Frame>,
    pub(super) anim: Animation,
}

pub(super) struct Frame {
    pub(super) key: u64,
    pub(super) rgba: Arc<[u8]>,
    /// Milliseconds before the next frame; 0 or less = skipped (gapless).
    pub(super) gap: i32,
}

/// Kitty's default gap of a new frame.
pub(super) const DEFAULT_GAP: i32 = 40;

/// Set once any terminal starts an animation, so the event loop only looks
/// for frame deadlines after that.
pub(super) static ANIMATIONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// Frames composed by `a=c` on this thread, so a random test can tell that it reaches them.
    pub(super) static COMPOSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Pixel bytes of images dropped, in any terminal, since the app last asked.
static DROPPED_BYTES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    /// The same for images dropped on this thread, so that tests running in
    /// parallel do not see each other's.
    pub(super) static DROPPED_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How much image data was dropped since the last call.
pub fn take_dropped_bytes() -> usize {
    DROPPED_BYTES.swap(0, Ordering::Relaxed)
}

pub fn any_animation() -> bool {
    ANIMATIONS.load(Ordering::Relaxed)
}

/// Playback is derived from the clock (no timer ticks): frame `i` shows while
/// the time since `started`, modulo the cycle, falls into its gap.
#[derive(Default)]
pub(super) struct Animation {
    /// 1 = stopped, 2 = loading (play once, then wait), 3 = running.
    pub(super) state: u8,
    /// Frame shown while stopped (0-based).
    pub(super) current: usize,
    /// Start of the timeline (frame 0), while playing.
    pub(super) started: Option<Instant>,
    /// Plays of the whole cycle, 0 = forever.
    pub(super) plays: u32,
    pub(super) root_gap: i32,
}

/// Counted here so that no way of dropping an image is missed: delete,
/// replace, eviction, reset, a closed pane.
impl Drop for Image {
    fn drop(&mut self) {
        let bytes = self.bytes();
        DROPPED_BYTES.fetch_add(bytes, Ordering::Relaxed);
        #[cfg(test)]
        DROPPED_HERE.set(DROPPED_HERE.get() + bytes);
    }
}

impl Image {
    pub(super) fn new(width: u32, height: u32, rgba: Arc<[u8]>) -> Self {
        let anim = Animation { root_gap: DEFAULT_GAP, ..Animation::default() };
        Image { key: next_key(), width, height, rgba, auto: false, number: 0, alt: false, frames: Vec::new(), anim }
    }

    pub(super) fn frame_count(&self) -> usize {
        1 + self.frames.len()
    }

    pub(super) fn frame(&self, i: usize) -> (u64, &Arc<[u8]>) {
        match i.checked_sub(1).and_then(|j| self.frames.get(j)) {
            Some(f) => (f.key, &f.rgba),
            None => (self.key, &self.rgba),
        }
    }

    pub(super) fn gap(&self, i: usize) -> u64 {
        let gap = if i == 0 { self.anim.root_gap } else { self.frames.get(i - 1).map_or(0, |f| f.gap) };
        gap.max(0) as u64
    }

    pub(super) fn bytes(&self) -> usize {
        self.rgba.len() + self.frames.iter().map(|f| f.rgba.len()).sum::<usize>()
    }

    /// Start of frame `i` on the timeline, in ms.
    pub(super) fn offset(&self, i: usize) -> u64 {
        (0..i).map(|j| self.gap(j)).sum()
    }

    /// The frame shown at `now` and when that changes (`None`: it does not).
    pub(super) fn frame_at(&self, now: Instant) -> (usize, Option<Instant>) {
        let a = &self.anim;
        let n = self.frame_count();
        let cycle = self.offset(n);
        let (Some(started), true, true) = (a.started, n > 1, cycle > 0) else { return (a.current.min(n - 1), None) };
        let plays = if a.state == 2 { 1 } else { a.plays };
        let elapsed = now.saturating_duration_since(started).as_millis() as u64;
        // Gaps and the loop count come from program output: their product can
        // exceed u64, which must read as "not finished yet", not wrap around.
        if plays != 0 && elapsed >= cycle.saturating_mul(plays as u64) {
            return (n - 1, None);
        }
        let mut t = elapsed % cycle;
        for i in 0..n {
            let gap = self.gap(i);
            if t < gap {
                return (i, Some(now + Duration::from_millis(gap - t)));
            }
            t -= gap;
        }
        (n - 1, None)
    }

    /// Key and pixels of the frame to draw at `now`.
    pub fn shown(&self, now: Instant) -> (u64, &Arc<[u8]>) {
        if self.frames.is_empty() {
            return (self.key, &self.rgba);
        }
        self.frame(self.frame_at(now).0)
    }
}

/// The frame an `a=f` or `a=c` builds on. The pixels are shared with the store,
/// so taking one under the grid lock copies nothing.
pub(super) struct BaseFrame {
    pub(super) width: u32,
    pub(super) height: u32,
    /// `None`: a transparent canvas.
    pub(super) rgba: Option<Arc<[u8]>>,
}

/// A finished frame, ready to be swapped into an image of the same size.
pub(crate) struct ComposedFrame {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba: Arc<[u8]>,
}

/// A rectangle of RGBA pixels to put on a frame. It must lie inside both.
struct Patch<'a> {
    pixels: &'a [u8],
    /// Pixels per row of `pixels`.
    stride: u32,
    /// Top-left corner in `pixels` and in the frame.
    from: (u32, u32),
    to: (u32, u32),
    size: (u32, u32),
    replace: bool,
}

impl BaseFrame {
    /// `a=f`: put the decoded frame data at `x`,`y`, clipped to the frame.
    pub(super) fn overlay(self, cmd: &KittyCommand, (width, height, pixels): (u32, u32, Vec<u8>)) -> ComposedFrame {
        let size = (width.min(self.width.saturating_sub(cmd.x)), height.min(self.height.saturating_sub(cmd.y)));
        self.compose(Patch { pixels: &pixels, stride: width, from: (0, 0), to: (cmd.x, cmd.y), size, replace: cmd.replace })
    }

    /// `a=c`: copy the rectangle checked by [`Store::compose_target`] from `source`.
    pub(super) fn copy_from(self, cmd: &KittyCommand, source: &[u8]) -> ComposedFrame {
        let size = compose_size(cmd, self.width, self.height);
        let stride = self.width;
        self.compose(Patch { pixels: source, stride, from: (cmd.src_left, cmd.src_top), to: (cmd.x, cmd.y), size, replace: cmd.overwrite })
    }

    /// Walks up to a whole image: must run without the grid lock.
    fn compose(self, patch: Patch) -> ComposedFrame {
        let (width, height) = (self.width, self.height);
        let mut rgba = self.rgba.unwrap_or_else(|| vec![0; width as usize * height as usize * 4].into());
        // Copies a frame the store (or an overlapping source) still shares, and
        // composes in the new buffer, so the result needs no second copy.
        let canvas = Arc::make_mut(&mut rgba);
        #[cfg(test)]
        crate::test_cost::charge(width as usize * height as usize);
        // usize offsets: intermediate u32 products could wrap.
        let offset = |(x, y): (u32, u32), row: u32, stride: u32| ((y as usize + row as usize) * stride as usize + x as usize) * 4;
        let (w, h) = patch.size;
        // A patch wholly right of the frame has no columns, and no valid offset.
        let rows = if w == 0 { 0 } else { h };
        #[cfg(test)]
        crate::test_cost::charge(w as usize * rows as usize);
        for row in 0..rows {
            let src = &patch.pixels[offset(patch.from, row, patch.stride)..][..w as usize * 4];
            let dst = &mut canvas[offset(patch.to, row, width)..][..w as usize * 4];
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                compose_pixel(d, s, patch.replace);
            }
        }
        ComposedFrame { width, height, rgba }
    }
}

/// Size of the `a=c` rectangle: `w` x `h`, default the whole image.
fn compose_size(cmd: &KittyCommand, width: u32, height: u32) -> (u32, u32) {
    (if cmd.src_w == 0 { width } else { cmd.src_w }, if cmd.src_h == 0 { height } else { cmd.src_h })
}

impl Store {
    /// `a=f`: add (or with `r=`, edit) an animation frame. The frame data
    /// (`s`/`v` sized, default the whole image) goes at `x`,`y` over a copy
    /// of frame `c` (or a transparent canvas), blended unless `X=1`.
    pub(super) fn prepare_frame(&self, cmd: &KittyCommand) -> Result<BaseFrame, String> {
        let img = self.frame_target(cmd)?;
        let rgba = match (cmd.rows as usize, cmd.cols as usize) {
            (0, 0) => None,
            (0, b) => Some(img.frame(b - 1).1.clone()),
            (e, _) => Some(img.frame(e - 1).1.clone()),
        };
        Ok(BaseFrame { width: img.width, height: img.height, rgba })
    }

    /// The image of an `a=f`, if the command may change it.
    fn frame_target(&self, cmd: &KittyCommand) -> Result<&Image, String> {
        let img = self.images.get(&cmd.id).ok_or("ENOENT:image not found")?;
        let (edit, base) = (cmd.rows as usize, cmd.cols as usize);
        let n = img.frame_count();
        if edit > n || base > n {
            return Err("EINVAL:no such frame".into());
        }
        if edit == 0 {
            if img.frames.len() >= MAX_ANIMATION_FRAMES {
                return Err("EBIG:too many animation frames".into());
            }
            let frame_bytes = (img.width as usize).saturating_mul(img.height as usize).saturating_mul(4);
            if img.bytes().saturating_add(frame_bytes) > MAX_ANIMATION_BYTES {
                return Err("EBIG:animation exceeds memory limit".into());
            }
        }
        Ok(img)
    }

    /// `a=c`: copy a `w` x `h` rectangle at `X`,`Y` of frame `r` to `x`,`y`
    /// of frame `c`, blended unless `C=1`. Returns the pixels of frame `r` and
    /// the frame to change.
    pub(super) fn prepare_compose(&self, cmd: &KittyCommand) -> Result<(Arc<[u8]>, BaseFrame), String> {
        let img = self.compose_target(cmd)?;
        let source = img.frame(cmd.rows as usize - 1).1.clone();
        let destination = img.frame(cmd.cols as usize - 1).1.clone();
        Ok((source, BaseFrame { width: img.width, height: img.height, rgba: Some(destination) }))
    }

    /// The image of an `a=c`, if its frames and rectangles are valid.
    fn compose_target(&self, cmd: &KittyCommand) -> Result<&Image, String> {
        let img = self.images.get(&cmd.id).ok_or("ENOENT:image not found")?;
        let (src, dst) = (cmd.rows as usize, cmd.cols as usize);
        let n = img.frame_count();
        if !(1..=n).contains(&src) || !(1..=n).contains(&dst) {
            return Err("ENOENT:no such frame".into());
        }
        let (iw, ih) = (img.width, img.height);
        let (w, h) = compose_size(cmd, iw, ih);
        if [(cmd.src_left, w, iw), (cmd.src_top, h, ih), (cmd.x, w, iw), (cmd.y, h, ih)]
            .into_iter().any(|(start, size, bound)| start.checked_add(size).is_none_or(|end| end > bound)) {
            return Err("EINVAL:rectangle out of bounds".into());
        }
        let image_bytes = (iw as usize).checked_mul(ih as usize).and_then(|n| n.checked_mul(4));
        if [src, dst].into_iter().any(|i| image_bytes != Some(img.frame(i - 1).1.len())) {
            return Err("EINVAL:invalid frame dimensions".into());
        }
        Ok(img)
    }

    /// Swap in the frame composed for an `a=f` or `a=c`. The grid was unlocked
    /// meanwhile, so everything the command relies on is checked again.
    pub(super) fn finish_frame(&mut self, cmd: &KittyCommand, frame: ComposedFrame) -> Result<(), String> {
        let compose = cmd.action == b'c';
        let img = if compose { self.compose_target(cmd)? } else { self.frame_target(cmd)? };
        if (img.width, img.height) != (frame.width, frame.height) {
            return Err("EINVAL:invalid frame dimensions".into());
        }
        let img = self.images.get_mut(&cmd.id).ok_or("ENOENT:image not found")?;
        // An `a=c` has no gap: its `z=` is ignored.
        let (target, gap) = if compose { (cmd.cols, 0) } else { (cmd.rows, cmd.z) };
        let len = frame.rgba.len();
        let replaced = match target as usize {
            0 => {
                let gap = if gap != 0 { gap } else { DEFAULT_GAP };
                img.frames.push(Frame { key: next_key(), rgba: frame.rgba, gap });
                0
            }
            i => {
                let (key, rgba, frame_gap) = match i {
                    1 => (&mut img.key, &mut img.rgba, &mut img.anim.root_gap),
                    i => {
                        let f = &mut img.frames[i - 2];
                        (&mut f.key, &mut f.rgba, &mut f.gap)
                    }
                };
                *key = next_key();
                if gap != 0 {
                    *frame_gap = gap;
                }
                std::mem::replace(rgba, frame.rgba).len()
            }
        };
        self.bytes = self.bytes - replaced + len;
        #[cfg(test)]
        if compose {
            COMPOSES.set(COMPOSES.get() + 1);
        }
        self.evict(cmd.id);
        Ok(())
    }

    /// `a=a`: control playback. `s` = 1 stop / 2 loading / 3 run, `c` = frame
    /// to show, `r` + `z` = that frame's gap, `v` = loops (1 = forever).
    pub(super) fn kitty_animate(&mut self, cmd: &KittyCommand, now: Instant) -> Result<(), String> {
        let img = self.images.get_mut(&cmd.id).ok_or("ENOENT:image not found")?;
        let n = img.frame_count();
        if cmd.rows > 0 && cmd.z != 0 {
            match cmd.rows as usize {
                1 => img.anim.root_gap = cmd.z,
                r if r <= n => img.frames[r - 2].gap = cmd.z,
                _ => return Err("EINVAL:no such frame".into()),
            }
        }
        if cmd.height > 0 {
            img.anim.plays = if cmd.height == 1 { 0 } else { cmd.height - 1 };
        }
        let mut current = img.frame_at(now).0;
        if cmd.cols > 0 {
            current = (cmd.cols as usize - 1).min(n - 1);
        }
        let state = if cmd.width > 0 { cmd.width as u8 } else { img.anim.state };
        img.anim.state = state;
        img.anim.current = current;
        // Playing: put frame `current` at `now` on the timeline.
        img.anim.started = matches!(state, 2 | 3).then(|| now - Duration::from_millis(img.offset(current)));
        if img.anim.started.is_some() {
            ANIMATIONS.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

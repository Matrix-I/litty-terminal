//! GPU side of inline images: one texture per image (uploaded once, dropped
//! with the image, or when unused for a while) and one textured quad per visible
//! placement, drawn in the cell render pass below or above the cells by z.

use std::collections::HashMap;
use std::sync::Weak;
use std::time::{Duration, Instant};

use crate::render::backend::{self, Device, HostBuffer, ObjPtr, Queue, RenderPass, Texture, TextureFormat};
use crate::terminal::graphics::ImageDraw;

/// Frame count without being rendered before an unplaced texture is freed during active rendering.
const KEEP_FRAMES: u64 = 60;
/// Maximum duration an unplaced texture is retained in GPU VRAM before eager eviction.
const KEEP_DURATION: Duration = Duration::from_secs(5);

#[repr(C)]
#[derive(Copy, Clone, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Quad {
    /// x, y, width, height in px.
    rect: [f32; 4],
    /// u0, v0, u1, v1.
    uv: [f32; 4],
    /// The color to fade toward and, in `a`, how far.
    fade: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    screen: [f32; 2],
    flip_y: u32,
    _pad: u32,
}

/// One placement to draw: the image, where (px) and the pane it is clipped to.
pub struct Placed {
    pub draw: ImageDraw,
    pub rect: [f32; 4],
    pub clip: [u32; 4],
    /// As `Quad::fade`; all zero in the focused pane.
    pub fade: [f32; 4],
}

/// A box or text of the app, drawn in the cells, that images must not hide.
#[derive(Clone, Copy)]
pub struct Cover {
    /// x, y, width, height in px.
    pub rect: [u32; 4],
    /// A filled box, which hides images under the text too. Bare text only
    /// needs to be clear of the images over it.
    pub boxed: bool,
}

/// One scissored draw of a quad; a covered image takes one per visible part.
struct Draw {
    key: u64,
    clip: [u32; 4],
    z: i32,
    quad: u32,
}

struct TextureEntry {
    texture: Texture,
    last_frame: u64,
    last_seen: Instant,
    /// Dead once the store has dropped the image (a key never gets new pixels),
    /// so that the texture can go with it. Images replaced faster than the
    /// retention time would otherwise pile up in GPU memory.
    image: Weak<[u8]>,
}

impl TextureEntry {
    fn image_alive(&self) -> bool {
        self.image.strong_count() > 0
    }
}

pub struct ImageLayer {
    pipeline: ObjPtr,
    uniforms: Uniforms,
    quads: HostBuffer<Quad>,
    quad_data: Vec<Quad>,
    /// Image key → GPU texture, last frame, and timestamp.
    textures: HashMap<u64, TextureEntry>,
    frame: u64,
    /// This frame's draws, in quad order.
    batch: Vec<Draw>,
}

impl ImageLayer {
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let pipes = backend::shared_pipelines(device, format);
        ImageLayer {
            pipeline: pipes.image,
            uniforms: Uniforms::default(),
            quads: HostBuffer::new(device, 16),
            quad_data: Vec::with_capacity(16),
            textures: HashMap::new(),
            frame: 0,
            batch: Vec::new(),
        }
    }

    /// Discard all cached GPU textures and batches (e.g. when shrinking drawables or idle in Dock).
    pub fn clear(&mut self) {
        self.textures.clear();
        self.batch.clear();
    }

    /// Upload new images and this frame's quads. `screen` is the target size.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(&mut self, device: &Device, queue: &Queue, placed: &[Placed], covers: &[Cover], screen: (u32, u32), flip: bool) {
        self.frame += 1;
        self.batch.clear();
        self.quad_data.clear();
        let now = Instant::now();
        // Before the uploads, so old and new textures do not add up.
        self.textures.retain(|_, entry| entry.image_alive());
        if placed.is_empty() {
            self.textures.retain(|_, entry| {
                self.frame.saturating_sub(entry.last_frame) < KEEP_FRAMES
                    && now.saturating_duration_since(entry.last_seen) < KEEP_DURATION
            });
            return;
        }
        self.uniforms = Uniforms { screen: [screen.0 as f32, screen.1 as f32], flip_y: flip as u32, _pad: 0 };
        for p in placed {
            let d = &p.draw;
            if !self.textures.contains_key(&d.key) {
                let texture = self.upload(device, queue, d);
                self.textures.insert(d.key, TextureEntry { texture, last_frame: self.frame, last_seen: now, image: std::sync::Arc::downgrade(&d.rgba) });
            }
            if let Some(entry) = self.textures.get_mut(&d.key) {
                entry.last_frame = self.frame;
                entry.last_seen = now;
            }
            push_quad(p, covers, screen, &mut self.quad_data, &mut self.batch);
        }
        self.quads.write(device, &self.quad_data);
        self.textures.retain(|_, entry| {
            entry.last_frame == self.frame
                || (self.frame.saturating_sub(entry.last_frame) < KEEP_FRAMES
                    && now.saturating_duration_since(entry.last_seen) < KEEP_DURATION)
        });
    }

    /// Prune any textures not rendered recently, freeing GPU VRAM on idle terminals.
    /// Returns the deadline for the next texture eviction, if any unplaced textures remain.
    pub fn prune_idle(&mut self, now: Instant) -> Option<Instant> {
        self.textures.retain(|_, entry| entry.image_alive() && now.saturating_duration_since(entry.last_seen) < KEEP_DURATION);
        self.textures.values().map(|entry| entry.last_seen + KEEP_DURATION).min()
    }

    fn upload(&self, device: &Device, queue: &Queue, d: &ImageDraw) -> Texture {
        let texture = Texture::new(device, d.width, d.height, TextureFormat::Rgba8Unorm, false);
        texture.write_rect(queue, 0, 0, d.width, d.height, &d.rgba, 4 * d.width);
        texture
    }

    /// Draw the prepared quads whose z is in `z` (inside the cell render pass).
    pub fn draw(&self, pass: &mut RenderPass, device: &Device, flip: bool, target: (u32, u32), z: impl std::ops::RangeBounds<i32>) {
        if !self.batch.iter().any(|d| z.contains(&d.z)) {
            return;
        }
        let sampler = device.linear_sampler();
        for Draw { key, clip, z: zi, quad } in &self.batch {
            let Some(entry) = self.textures.get(key) else { continue };
            if !z.contains(zi) {
                continue;
            }
            let Some([sx, sy, sw, sh]) = compute_scissor_rect(*clip, flip, target.1) else {
                continue;
            };
            pass.set_scissor_rect(sx, sy, sw, sh);
            pass.draw_image_quad(&self.pipeline, &self.quads, &self.uniforms, &entry.texture, sampler, *quad);
        }
        // Restore full-target scissor rect for subsequent cell passes.
        pass.set_scissor_rect(0, 0, target.0.max(1), target.1.max(1));
    }
}

pub(crate) fn compute_scissor_rect([x, y, w, h]: [u32; 4], flip: bool, height: u32) -> Option<[u32; 4]> {
    if w == 0 || h == 0 {
        return None;
    }
    let clamped_h = h.min(height.saturating_sub(y));
    if clamped_h == 0 {
        return None;
    }
    let scissor_y = if flip {
        height.checked_sub(y + clamped_h)?
    } else {
        y
    };
    if scissor_y.saturating_add(clamped_h) > height {
        return None;
    }
    Some([x, scissor_y, w, clamped_h])
}

/// CPU geometry preparation shares the retained frame buffers.
fn push_quad(p: &Placed, covers: &[Cover], screen: (u32, u32), quads: &mut Vec<Quad>, batch: &mut Vec<Draw>) {
    let d = &p.draw;
    let (w, h) = (d.width as f32, d.height as f32);
    let [sx, sy, sw, sh] = d.src;
    let quad = quads.len() as u32;
    quads.push(Quad { rect: p.rect, uv: [sx / w, sy / h, (sx + sw) / w, (sy + sh) / h], fade: p.fade });
    // Clip to the pane and the target.
    let [cx, cy, cw, ch] = p.clip;
    let (x, y) = (cx.min(screen.0), cy.min(screen.1));
    let clip = [x, y, cw.min(screen.0 - x), ch.min(screen.1 - y)];
    let first = batch.len();
    batch.push(Draw { key: d.key, clip, z: d.z, quad });
    // The pixels the image touches: a cover elsewhere splits nothing.
    let [x, y, w, h] = p.rect;
    let (left, top) = (x.floor().max(0.0) as u32, y.floor().max(0.0) as u32);
    let image = [left, top, ((x + w).ceil().max(0.0) as u32).saturating_sub(left), ((y + h).ceil().max(0.0) as u32).saturating_sub(top)];
    let mut cut = false;
    for cover in covers.iter().filter(|c| c.boxed || d.z >= 0) {
        for i in first..batch.len() {
            let piece = batch[i].clip;
            if !overlaps(piece, cover.rect) || !overlaps(image, cover.rect) {
                continue;
            }
            cut = true;
            batch[i].clip = [0; 4];
            for part in subtract(piece, cover.rect) {
                if overlaps(part, image) {
                    batch.push(Draw { key: d.key, clip: part, z: d.z, quad });
                }
            }
        }
    }
    if cut {
        batch.retain(|d| d.clip[2] > 0 && d.clip[3] > 0);
    }
}

/// Whether two `[x, y, width, height]` rectangles share a pixel.
fn overlaps([ax, ay, aw, ah]: [u32; 4], [bx, by, bw, bh]: [u32; 4]) -> bool {
    aw > 0 && ah > 0 && bw > 0 && bh > 0 && ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

/// What is left of `piece` outside `hole`, which overlaps it: the bands above
/// and below, then the sides between them. Unused parts are empty.
fn subtract([x, y, w, h]: [u32; 4], [hx, hy, hw, hh]: [u32; 4]) -> [[u32; 4]; 4] {
    let (right, bottom) = (x + w, y + h);
    let (top, low) = (hy.max(y), (hy + hh).min(bottom));
    let (left, far) = (hx.max(x), (hx + hw).min(right));
    [
        [x, y, w, top - y],
        [x, low, w, bottom - low],
        [x, top, left - x, low - top],
        [far, top, right - far, low - top],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_geometry_reuses_frame_buffers_after_warmup() {
        let placed = Placed {
            draw: ImageDraw {
                key: 1, width: 10, height: 10, rgba: vec![0; 400].into(),
                src: [0.0, 0.0, 10.0, 10.0], row: 0, col: 0, cols: 1, rows: 1,
                fit: false, z: 0, px: None,
            },
            rect: [0.0, 0.0, 10.0, 10.0], clip: [90, 95, 30, 30], fade: [0.0; 4],
        };
        let mut quads = Vec::new();
        let mut batch = Vec::new();
        for count in [1, 4, 16] {
            quads.clear();
            batch.clear();
            for _ in 0..count { push_quad(&placed, &[], (100, 100), &mut quads, &mut batch); }
            let allocations = crate::test_alloc::allocations(|| {
                for _ in 0..1000 {
                    quads.clear();
                    batch.clear();
                    for _ in 0..count { push_quad(&placed, &[], (100, 100), &mut quads, &mut batch); }
                }
            });
            assert_eq!(allocations, 0, "steady CPU image geometry");
            assert_eq!(quads.len(), count);
            assert_eq!(quads[0].uv, [0.0, 0.0, 1.0, 1.0]);
            assert_eq!(batch[0].clip, [90, 95, 10, 5]);
        }
    }

    /// The draws of a 40x40 image at z = `z` under `covers`, as scissors.
    fn parts(z: i32, covers: &[Cover]) -> Vec<[u32; 4]> {
        let placed = Placed {
            draw: ImageDraw {
                key: 1, width: 1, height: 1, rgba: vec![0; 4].into(),
                src: [0.0, 0.0, 1.0, 1.0], row: 0, col: 0, cols: 1, rows: 1,
                fit: false, z, px: None,
            },
            rect: [10.0, 10.0, 40.0, 40.0], clip: [0, 0, 100, 100], fade: [0.0; 4],
        };
        let (mut quads, mut batch) = (Vec::new(), Vec::new());
        push_quad(&placed, covers, (100, 100), &mut quads, &mut batch);
        assert_eq!(quads.len(), 1, "parts share one quad");
        batch.iter().map(|d| d.clip).collect()
    }

    #[test]
    fn a_cover_cuts_an_image_into_the_parts_around_it() {
        let boxed = |rect| Cover { rect, boxed: true };
        let whole = vec![[0, 0, 100, 100]];
        assert_eq!(parts(0, &[]), whole);
        assert_eq!(parts(0, &[boxed([60, 60, 10, 10])]), whole, "a box beside the image adds no draw");
        // The parts that miss the image are not drawn.
        assert_eq!(parts(0, &[boxed([20, 20, 10, 10])]), [[0, 0, 100, 20], [0, 30, 100, 70], [0, 20, 20, 10], [30, 20, 70, 10]]);
        assert_eq!(parts(0, &[boxed([0, 0, 100, 30])]), [[0, 30, 100, 70]]);
        assert!(parts(0, &[boxed([0, 0, 100, 100])]).is_empty());
        // Two boxes: the second cuts what the first left.
        assert_eq!(parts(0, &[boxed([0, 0, 100, 30]), boxed([0, 30, 100, 10])]), [[0, 40, 100, 60]]);
        let text = Cover { rect: [0, 0, 100, 30], boxed: false };
        assert_eq!(parts(0, &[text]), [[0, 30, 100, 70]]);
        assert_eq!(parts(-1, &[text]), whole, "bare text is already over an image under the text");
        assert_eq!(parts(-1, &[boxed([0, 0, 100, 30])]), [[0, 30, 100, 70]]);
    }

    #[test]
    fn cutting_images_reuses_the_frame_buffers() {
        let placed = Placed {
            draw: ImageDraw {
                key: 1, width: 1, height: 1, rgba: vec![0; 4].into(),
                src: [0.0, 0.0, 1.0, 1.0], row: 0, col: 0, cols: 1, rows: 1,
                fit: false, z: 0, px: None,
            },
            rect: [0.0, 0.0, 90.0, 90.0], clip: [0, 0, 100, 100], fade: [0.0; 4],
        };
        let covers = [Cover { rect: [10, 10, 10, 10], boxed: true }, Cover { rect: [40, 40, 10, 10], boxed: true }];
        let (mut quads, mut batch) = (Vec::new(), Vec::new());
        push_quad(&placed, &covers, (100, 100), &mut quads, &mut batch);
        let allocations = crate::test_alloc::allocations(|| {
            for _ in 0..1000 {
                quads.clear();
                batch.clear();
                push_quad(&placed, &covers, (100, 100), &mut quads, &mut batch);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn test_compute_scissor_rect_flipped_underflow_prevention() {
        // Normal in-bounds
        assert_eq!(compute_scissor_rect([10, 20, 30, 40], true, 100), Some([10, 40, 30, 40]));
        assert_eq!(compute_scissor_rect([10, 20, 30, 40], false, 100), Some([10, 20, 30, 40]));

        // Rect partially exceeds target height (would underflow in naive height - y - h)
        assert_eq!(compute_scissor_rect([10, 80, 30, 50], true, 100), Some([10, 0, 30, 20]));
        assert_eq!(compute_scissor_rect([10, 80, 30, 50], false, 100), Some([10, 80, 30, 20]));

        // Completely outside target
        assert_eq!(compute_scissor_rect([10, 100, 30, 50], true, 100), None);
        assert_eq!(compute_scissor_rect([10, 150, 30, 50], true, 100), None);

        // Zero target height or zero rect dimensions
        assert_eq!(compute_scissor_rect([10, 0, 30, 50], true, 0), None);
        assert_eq!(compute_scissor_rect([10, 20, 0, 40], true, 100), None);
        assert_eq!(compute_scissor_rect([10, 20, 30, 0], true, 100), None);
    }

    #[test]
    fn test_image_layer_prune_idle() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = backend::shared_device_and_queue();
        let mut layer = ImageLayer::new(&device, TextureFormat::Bgra8Unorm);

        let data: std::sync::Arc<[u8]> = vec![255; 16].into();
        let draw = ImageDraw {
            key: 42,
            width: 2,
            height: 2,
            rgba: data.clone(),
            src: [0.0, 0.0, 2.0, 2.0],
            row: 0,
            col: 0,
            cols: 1,
            rows: 1,
            fit: false,
            z: 0,
            px: None,
        };
        let placed = Placed {
            draw,
            rect: [0.0, 0.0, 10.0, 10.0],
            clip: [0, 0, 100, 100],
            fade: [0.0; 4],
        };

        // Prepare once: texture uploaded
        layer.prepare(&device, &queue, &[placed], &[], (100, 100), false);
        assert_eq!(layer.textures.len(), 1);

        let now = Instant::now();
        // Prune immediately: still fresh (< 5s), returns deadline for 5s in the future
        let next = layer.prune_idle(now);
        assert_eq!(layer.textures.len(), 1);
        assert!(next.is_some());

        // Prune 6 seconds later without rendering: aged past KEEP_DURATION, texture evicted
        let future = now + Duration::from_secs(6);
        let next_future = layer.prune_idle(future);
        assert_eq!(layer.textures.len(), 0, "idle texture must be evicted past KEEP_DURATION");
        assert!(next_future.is_none());
    }

    /// An image of its own, as the store hands one out: `data` is the store's
    /// reference to the pixels, `placed` borrows it for the frame.
    fn stored(key: u64) -> (std::sync::Arc<[u8]>, Placed) {
        let data: std::sync::Arc<[u8]> = vec![255; 16].into();
        let draw = ImageDraw {
            key, width: 2, height: 2, rgba: data.clone(),
            src: [0.0, 0.0, 2.0, 2.0], row: 0, col: 0, cols: 1, rows: 1,
            fit: false, z: 0, px: None,
        };
        (data, Placed { draw, rect: [0.0, 0.0, 10.0, 10.0], clip: [0, 0, 100, 100], fade: [0.0; 4] })
    }

    #[test]
    fn textures_of_images_the_store_dropped_are_freed_at_once() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = backend::shared_device_and_queue();
        let mut layer = ImageLayer::new(&device, TextureFormat::Bgra8Unorm);

        // Images replacing each other, one per frame, as when sixels are drawn
        // over each other and the store evicts the oldest.
        for key in 1..=8 {
            let (_data, placed) = stored(key);
            layer.prepare(&device, &queue, &[placed], &[], (100, 100), false);
            assert_eq!(layer.textures.len(), 1, "only the image still alive has a texture");
        }

        // Scrolled out of view but still stored: kept, so it is not uploaded again.
        let (data, placed) = stored(9);
        layer.prepare(&device, &queue, &[placed], &[], (100, 100), false);
        layer.prepare(&device, &queue, &[], &[], (100, 100), false);
        assert_eq!(layer.textures.len(), 1);
        assert!(layer.prune_idle(Instant::now()).is_some());

        // Deleted while nothing is drawn (an occluded window).
        drop(data);
        assert_eq!(layer.prune_idle(Instant::now()), None);
        assert!(layer.textures.is_empty());

        // Deleted before a frame without images (a reset).
        let (data, placed) = stored(10);
        layer.prepare(&device, &queue, &[placed], &[], (100, 100), false);
        drop(data);
        layer.prepare(&device, &queue, &[], &[], (100, 100), false);
        assert!(layer.textures.is_empty());
    }
}

//! Glyph atlas: `fontdue` rasterizes glyphs into fixed, cell-sized slots of a
//! single 512×512 `R8Unorm` texture (256 KB of VRAM). Printable ASCII is baked
//! at startup; every other codepoint is rasterized on first use.
//!
//! Like Ghostty (`font/sprite`), Powerline (`U+E0A0..=U+E0D7`), Box Drawing
//! (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`), Geometric shapes
//! (`U+25E2..=U+25E5`), and Braille (`U+2800..=U+28FF`) are synthesized
//! procedurally to exact cell dimensions (`cell_w × cell_h`) with 4×4
//! supersampled anti-aliasing so segments and borders connect seamlessly
//! without requiring a patched Nerd Font. For other Unicode characters missing
//! from the primary font, a fallback font chain and macOS CoreText fallback
//! are used instead of drawing `.notdef` tofu boxes (`▯`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

#[cfg(target_os = "macos")]
mod coretext;
mod fallback;
mod fonts;
#[cfg(not(target_os = "macos"))]
mod linux;
mod raster;
mod run_cache;
mod shaper;
mod sprites;
pub use fonts::load_font;
use fonts::FONT_CACHE;
pub use shaper::{parse_font_feature, set_font_features, FontFeature};
use shaper::{Shaper, FONT_FEATURES};
use sprites::is_builtin_sprite;

/// The platform's system rasterizers (CoreText on macOS, bitmap emoji only elsewhere).
#[cfg(target_os = "macos")]
use coretext as system;
#[cfg(not(target_os = "macos"))]
use linux as system;

/// Called by the CoreText benchmark in `app::latency_benchmarks`.
#[cfg(all(test, target_os = "macos"))]
pub(crate) use coretext::{macos_coretext_rasterize, resolve_deferred_fallbacks};

const MAX_ATLAS_SIDE: u32 = 4096;
// Reserve at least four slots: blank and both halves of a wide glyph.
const MAX_CELL_SIDE: u32 = MAX_ATLAS_SIDE / 2;
// The largest scratch buffer holds two RGBA cells; all size products fit u32.
const _: () = assert!(MAX_CELL_SIDE as u64 * MAX_CELL_SIDE as u64 * 8 <= u32::MAX as u64);

/// `adjust-cell-width` / `adjust-cell-height`: grow or shrink the cell by
/// pixels or by a percentage of the font's own metric.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum MetricAdjust {
    #[default]
    None,
    Px(i32),
    Percent(f32),
}

impl MetricAdjust {
    /// Parse `2`, `-1` (pixels) or `10%`, `-5%`.
    pub fn parse(v: &str) -> Result<Self, String> {
        let v = v.trim();
        if let Some(p) = v.strip_suffix('%') {
            let p: f32 = p.trim().parse().ok().filter(|p: &f32| p.is_finite()).ok_or_else(|| format!("invalid percentage `{v}`"))?;
            return Ok(MetricAdjust::Percent(p));
        }
        v.parse().map(MetricAdjust::Px).map_err(|_| format!("expected pixels or a percentage, got `{v}`"))
    }

    fn apply(self, v: u32) -> u32 {
        let adjusted = match self {
            MetricAdjust::None => v as f32,
            MetricAdjust::Px(px) => v as f32 + px as f32,
            MetricAdjust::Percent(p) => v as f32 * (1.0 + p / 100.0),
        };
        // Direct enum construction can supply NaN, whose integer cast is zero.
        (adjusted.round().clamp(1.0, MAX_CELL_SIDE as f32) as u32).max(1)
    }
}

/// Cell size adjustments (width, height), read when the atlas is built.
static CELL_ADJUST: Mutex<(MetricAdjust, MetricAdjust)> = Mutex::new((MetricAdjust::None, MetricAdjust::None));
/// `font-thicken`: heavier stems for every rasterized glyph.
static THICKEN: AtomicBool = AtomicBool::new(false);

/// Set `adjust-cell-width`, `adjust-cell-height` and `font-thicken`; they take
/// effect when an atlas is (re)built.
pub fn set_font_tweaks(width: MetricAdjust, height: MetricAdjust, thicken: bool) {
    let mut adj = CELL_ADJUST.lock();
    if *adj != (width, height) || THICKEN.load(Ordering::Relaxed) != thicken {
        *adj = (width, height);
        THICKEN.store(thicken, Ordering::Relaxed);
        *FONT_CACHE.lock() = None;
    }
}

/// Release the glyph caches the platform keeps for every window, once the
/// last window has closed.
pub fn release_shared_glyph_caches() {
    system::release_typeset_lines();
}

/// Fallback lookups deferred so far (see `system::deferred_fallbacks`); a
/// glyph rasterized while this changed is redrawn by [`Atlas::resolve_deferred`].
fn deferred_fallbacks() -> u32 {
    let n = system::deferred_fallbacks();
    #[cfg(test)]
    let n = n.wrapping_add(tests::DEFERRALS.with(std::cell::Cell::get));
    n
}

/// Slot 0 is always blank (space / empty cell).
pub const BLANK_SLOT: u16 = 0;

/// Slot-map key tags for the two halves of a double-width glyph (CJK, emoji).
/// Codepoints use at most 21 bits, so the high bits are free.
const WIDE_LEFT: u32 = 0x4000_0000;
const WIDE_RIGHT: u32 = 0x8000_0000;
/// Slot-map key tags for synthetic bold / italic variants.
const STYLE_BOLD: u32 = 0x1000_0000;
const STYLE_ITALIC: u32 = 0x2000_0000;
const CODEPOINT_MASK: u32 = 0x001F_FFFF;
/// Slot-map key tag for a grapheme cluster: the low bits index `Atlas::clusters`.
const CLUSTER_KEY: u32 = 0x0400_0000;

/// Clusters remembered before their ids start over, unless one frame shows more.
const MAX_CLUSTERS: usize = 4096;

/// Glyph style requested by a cell.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphStyle {
    pub bold: bool,
    pub italic: bool,
}

/// Horizontal line metrics for a font at a given pixel size.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub new_line_size: f32,
}

pub struct FontSet {
    pub primary: system::NativeFont,
    pub fallbacks: Vec<system::NativeFont>,
}

/// Slot-map key tag for a shaped glyph piece: bits 5..27 index `Atlas::pieces`,
/// bits 0..5 select the cell of a glyph that spans several cells.
const GLYPH_PIECE: u32 = 0x0800_0000;
/// Shaped key for a cell whose glyph has no ink (a ligature spacer).
pub const SHAPED_BLANK: u32 = u32::MAX;

/// Hasher for atlas slot keys (a code point plus flag bits). The keys are
/// bounded by the slot count and evicted LRU, so SipHash's flood resistance
/// buys nothing here. One multiply, folded so the flag bits in the high half
/// of the key reach the low bits the table indexes with.
#[derive(Default, Clone, Copy)]
pub(super) struct SlotKeyHasher(u64);

impl std::hash::Hasher for SlotKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }

    fn write_u32(&mut self, key: u32) {
        const GOLDEN_RATIO_64: u64 = 0x9E37_79B9_7F4A_7C15;
        let hash = (self.0 ^ u64::from(key)).wrapping_mul(GOLDEN_RATIO_64);
        self.0 = hash ^ (hash >> 32);
    }
}

type SlotMap = HashMap<u32, u16, std::hash::BuildHasherDefault<SlotKeyHasher>>;

pub struct Atlas {
    fonts: Arc<FontSet>,
    px: f32,
    pub cell_w: u32,
    pub cell_h: u32,
    baseline: i32,

    pub size: u32,
    pub slots_per_row: u32,
    n_slots: u32,
    next_free: u32,

    ascii: [u16; 128],
    map: SlotMap,
    slot_cp: Vec<u32>,
    slot_used: Vec<u64>,
    lru_head: u16,
    lru_tail: u16,
    lru_prev: Vec<u16>,
    lru_next: Vec<u16>,
    frame: u64,
    /// The last frame that built every row (0: none). A slot unused since then
    /// is in no row, so taking it leaves none stale.
    full_frame: u64,
    evicted: bool,
    grow_needed: bool,
    /// Whether a glyph may take the slot of one drawn in the same frame when the
    /// atlas cannot grow (see [`Atlas::set_steal`]).
    steal: bool,
    /// A glyph was left out for want of a slot since every row was last begun.
    starved: bool,
    scratch: Vec<u8>,
    shaper: Shaper,

    pub texture: crate::render::backend::Texture,
    /// Color glyphs (emoji), premultiplied RGBA in the same slot layout as `texture`.
    /// A 1×1 placeholder until the first color glyph or italic overhang (see
    /// `slot_spill`): at 512 px the full texture is 1 MB, and many sessions show
    /// neither. The shader samples it only for slots flagged as one of the two,
    /// so the placeholder is never read.
    pub color_texture: crate::render::backend::Texture,
    /// Side of `color_texture` in px: 1 (placeholder) or `size`.
    color_size: u32,
    device: crate::render::backend::Device,
    slot_color: Vec<bool>,
    /// Slots whose glyph reaches into a neighbouring cell. The part outside is
    /// in `color_texture` at the same slot, which a mono glyph leaves unused:
    /// what spills right at the left edge, what spills left at the right edge.
    slot_spill: Vec<bool>,
    /// The canvas an italic glyph is sheared on, wider than its cells by
    /// [`Atlas::spill_margin`] on both sides.
    italic_canvas: Vec<u8>,
    /// Whether the last rasterization left an overhang in `color_scratch`;
    /// after `rasterize_wide`, whether `italic_canvas` holds its pair.
    spilled: bool,
    color_scratch: Vec<u8>,
    wide_r8_scratch: Vec<u8>,
    wide_rgba_scratch: Vec<u8>,
    /// Grapheme clusters drawn so far, interned for their slot keys.
    clusters: Vec<Box<str>>,
    cluster_ids: HashMap<Box<str>, u32>,
    /// `clusters` start over at this length.
    cluster_limit: usize,
    /// The last frame in which they did (0: none).
    cluster_reset_frame: u64,
    /// Keys drawn while a system fallback lookup was deferred (a double-width
    /// key as `base | WIDE_LEFT | WIDE_RIGHT`); redrawn in place by
    /// [`Atlas::resolve_deferred`] once the grid lock is released.
    deferred: Vec<u32>,
}

/// Ascent / descent split used when a font has no `hhea` table (typical
/// proportions of monospace faces).
const FALLBACK_ASCENT: f32 = 0.8;
const FALLBACK_DESCENT: f32 = 0.2;

/// Line metrics at `px`, synthesized when the font lacks horizontal ones so a
/// user-configured font can never panic startup (CWE-754).
fn line_metrics(font: &system::NativeFont, px: f32) -> LineMetrics {
    system::line_metrics(font, px)
}

fn synthesized_line_metrics(px: f32) -> LineMetrics {
    let (ascent, descent) = (px * FALLBACK_ASCENT, -px * FALLBACK_DESCENT);
    LineMetrics { ascent, descent, line_gap: 0.0, new_line_size: ascent - descent }
}

impl Atlas {
    /// Vertical positions inside a cell, in px from its top: where the underline
    /// starts (just below the baseline) and the center of a strikethrough
    /// (half the x-height above the baseline).
    pub fn decoration_offsets(&self) -> (f32, f32) {
        let underline = self.baseline as f32 + (self.px * 0.08).round().max(1.0);
        let strike = self.baseline as f32 - (self.px * 0.26).round();
        (underline, strike)
    }

    /// Cell dimensions for a given font at any font size, in the unit of
    /// the size given: points for layout, pixels for the renderer's cell.
    pub fn cell_size_pt(fonts: &FontSet, pt: f32) -> (f64, f64) {
        let font = &fonts.primary;
        let lm = line_metrics(font, pt);
        let natural_w = font.advance_width('M', pt).round().max(1.0) as u32;
        let natural_h = (lm.ascent - lm.descent + lm.line_gap).ceil().max(1.0) as u32;
        let (adjust_w, adjust_h) = *CELL_ADJUST.lock();
        (adjust_w.apply(natural_w) as f64, adjust_h.apply(natural_h) as f64)
    }

    pub fn new(
        device: &crate::render::backend::Device,
        queue: &crate::render::backend::Queue,
        fonts: Arc<FontSet>,
        px: f32,
    ) -> Self {
        let adjustments = *CELL_ADJUST.lock();
        Self::new_with_adjustments(device, queue, fonts, px, adjustments)
    }

    fn new_with_adjustments(
        device: &crate::render::backend::Device,
        queue: &crate::render::backend::Queue,
        fonts: Arc<FontSet>,
        px: f32,
        (adjust_w, adjust_h): (MetricAdjust, MetricAdjust),
    ) -> Self {
        let font = &fonts.primary;
        let lm = line_metrics(font, px);
        let natural_w = font.advance_width('M', px).round().max(1.0) as u32;
        let natural_h = (lm.ascent - lm.descent + lm.line_gap).ceil().max(1.0) as u32;
        let cell_w = adjust_w.apply(natural_w);
        let cell_h = adjust_h.apply(natural_h);
        // Extra (or missing) height is split above and below the text.
        let baseline = (lm.ascent + lm.line_gap / 2.0 + (cell_h as f32 - natural_h as f32) / 2.0).round() as i32;

        // 512×512 default (256KB VRAM for R8, 1MB for RGBA8); grows dynamically for large fonts.
        let mut size = 512u32;
        while (size / cell_w) * (size / cell_h) < 256 && size < MAX_ATLAS_SIDE {
            size *= 2;
        }
        let slots_per_row = size / cell_w;
        let n_slots = (slots_per_row * (size / cell_h)).min(u16::MAX as u32);

        let texture = Self::make_texture(device, size, crate::render::backend::TextureFormat::R8Unorm);
        let color_texture = Self::make_color_placeholder(device);

        let mut atlas = Atlas {
            fonts,
            px,
            cell_w,
            cell_h,
            baseline,
            size,
            slots_per_row,
            n_slots,
            next_free: 1,
            ascii: [BLANK_SLOT; 128],
            map: SlotMap::with_capacity_and_hasher(n_slots as usize, Default::default()),
            slot_cp: vec![0; n_slots as usize],
            slot_used: vec![0; n_slots as usize],
            lru_head: 0,
            lru_tail: 0,
            lru_prev: vec![0; n_slots as usize],
            lru_next: vec![0; n_slots as usize],
            frame: 1,
            full_frame: 0,
            evicted: false,
            grow_needed: false,
            steal: true,
            starved: false,
            scratch: vec![0; (cell_w * cell_h) as usize],
            shaper: Shaper::new(FONT_FEATURES.lock().clone()),
            texture,
            color_texture,
            color_size: 1,
            device: device.clone(),
            slot_color: vec![false; n_slots as usize],
            slot_spill: vec![false; n_slots as usize],
            italic_canvas: Vec::with_capacity(3 * (cell_w * cell_h) as usize),
            spilled: false,
            color_scratch: vec![0; (cell_w * cell_h * 4) as usize],
            wide_r8_scratch: vec![0; (2 * cell_w * cell_h) as usize],
            wide_rgba_scratch: vec![0; (2 * cell_w * cell_h * 4) as usize],
            clusters: Vec::new(),
            cluster_ids: HashMap::new(),
            cluster_limit: MAX_CLUSTERS,
            cluster_reset_frame: 0,
            deferred: Vec::new(),
        };
        atlas.preload_ascii(queue);
        atlas.fonts.primary.warm_line_typesetting(px);
        atlas
    }

    /// Dynamically grow the glyph atlas texture (`512 -> 1024 -> 2048 -> 4096`) when
    /// all slots were active in the same frame, avoiding 512×512 slot thrashing on
    /// CJK/emoji screens. Returns `true` if the texture was recreated (bind groups
    /// must be rebound).
    pub fn grow_if_needed(
        &mut self,
        device: &crate::render::backend::Device,
        queue: &crate::render::backend::Queue,
    ) -> bool {
        if !std::mem::take(&mut self.grow_needed) {
            return false;
        }
        let Some((new_size, slots_per_row, n_slots)) = self.grown() else { return false };

        let texture = Self::make_texture(device, new_size, crate::render::backend::TextureFormat::R8Unorm);

        self.size = new_size;
        self.slots_per_row = slots_per_row;
        self.n_slots = n_slots;
        self.next_free = 1;
        self.ascii = [BLANK_SLOT; 128];
        self.map.clear();
        self.map.reserve(n_slots as usize);
        self.slot_cp.clear();
        self.slot_cp.resize(n_slots as usize, 0);
        self.slot_used.clear();
        self.slot_used.resize(n_slots as usize, 0);
        self.lru_head = 0;
        self.lru_tail = 0;
        self.lru_prev.clear();
        self.lru_prev.resize(n_slots as usize, 0);
        self.lru_next.clear();
        self.lru_next.resize(n_slots as usize, 0);
        self.slot_color.clear();
        self.slot_color.resize(n_slots as usize, false);
        self.slot_spill.clear();
        self.slot_spill.resize(n_slots as usize, false);
        self.texture = texture;
        // Every slot was cleared, so no color glyph is left to keep.
        self.color_texture = Self::make_color_placeholder(device);
        self.color_size = 1;
        self.preload_ascii(queue);
        true
    }

    /// Side, slots per row and slots of the next larger texture; `None` when
    /// there is none or it holds no more.
    fn grown(&self) -> Option<(u32, u32, u32)> {
        let size = (self.size * 2).min(MAX_ATLAS_SIDE);
        let slots_per_row = size / self.cell_w;
        let n_slots = (slots_per_row * (size / self.cell_h)).min(u16::MAX as u32);
        (n_slots > self.n_slots).then_some((size, slots_per_row, n_slots))
    }

    fn lru_push_tail(&mut self, s: u16) {
        if self.lru_head == 0 {
            self.lru_head = s;
            self.lru_tail = s;
            self.lru_prev[s as usize] = 0;
            self.lru_next[s as usize] = 0;
        } else {
            self.lru_prev[s as usize] = self.lru_tail;
            self.lru_next[s as usize] = 0;
            self.lru_next[self.lru_tail as usize] = s;
            self.lru_tail = s;
        }
    }

    fn lru_remove(&mut self, s: u16) {
        let p = self.lru_prev[s as usize];
        let n = self.lru_next[s as usize];
        if p != 0 {
            self.lru_next[p as usize] = n;
        } else if self.lru_head == s {
            self.lru_head = n;
        }
        if n != 0 {
            self.lru_prev[n as usize] = p;
        } else if self.lru_tail == s {
            self.lru_tail = p;
        }
        self.lru_prev[s as usize] = 0;
        self.lru_next[s as usize] = 0;
    }

    fn lru_touch(&mut self, s: u16) {
        if self.lru_tail == s {
            return;
        }
        self.lru_remove(s);
        self.lru_push_tail(s);
    }

    fn lru_touch_head(&mut self, s: u16) {
        if self.lru_head == s {
            return;
        }
        self.lru_remove(s);
        if self.lru_head == 0 {
            self.lru_head = s;
            self.lru_tail = s;
            self.lru_prev[s as usize] = 0;
            self.lru_next[s as usize] = 0;
        } else {
            self.lru_next[s as usize] = self.lru_head;
            self.lru_prev[s as usize] = 0;
            self.lru_prev[self.lru_head as usize] = s;
            self.lru_head = s;
        }
    }

    fn preload_ascii(&mut self, queue: &crate::render::backend::Queue) {
        let total_slots = 95u32.min(self.n_slots);
        let rows_needed = total_slots.div_ceil(self.slots_per_row);
        let upload_height = (rows_needed * self.cell_h).min(self.size);
        let mut staging = vec![0u8; (self.size * upload_height) as usize];
        let bytes_per_row = self.size;

        for c in 33u32..=126 {
            if self.next_free >= self.n_slots {
                break;
            }
            let s = self.next_free as u16;
            self.next_free += 1;
            self.lru_push_tail(s);

            self.rasterize_tracked(c);
            let slot = s as u32;
            let sx = (slot % self.slots_per_row) * self.cell_w;
            let sy = (slot / self.slots_per_row) * self.cell_h;
            if sy + self.cell_h <= upload_height && sx + self.cell_w <= self.size {
                for y in 0..self.cell_h {
                    let src_start = (y * self.cell_w) as usize;
                    let src_end = src_start + self.cell_w as usize;
                    let dst_start = ((sy + y) * bytes_per_row + sx) as usize;
                    staging[dst_start..dst_start + self.cell_w as usize]
                        .copy_from_slice(&self.scratch[src_start..src_end]);
                }
            } else {
                self.upload(queue, s);
            }
            self.slot_color[s as usize] = false;
            self.ascii[c as usize] = s;
            self.slot_cp[s as usize] = c;
            self.slot_used[s as usize] = self.frame;
        }

        self.texture.write_rect(queue, 0, 0, self.size, upload_height, &staging, bytes_per_row);
    }

    /// Rebuild the atlas in place for a new pixel size (DPI or zoom change).
    pub fn set_px(&mut self, device: &crate::render::backend::Device, queue: &crate::render::backend::Queue, px: f32) {
        *self = Atlas::new(device, queue, self.fonts.clone(), px);
    }

    pub fn fonts(&self) -> &Arc<FontSet> {
        &self.fonts
    }

    /// Rebuild the atlas with a different font set (config reload).
    pub fn set_fonts(
        &mut self,
        device: &crate::render::backend::Device,
        queue: &crate::render::backend::Queue,
        fonts: Arc<FontSet>,
        px: f32,
    ) {
        *self = Atlas::new(device, queue, fonts, px);
    }

    fn make_texture(
        device: &crate::render::backend::Device,
        size: u32,
        format: crate::render::backend::TextureFormat,
    ) -> crate::render::backend::Texture {
        crate::render::backend::Texture::new(device, size, size, format, false)
    }

    fn make_color_placeholder(device: &crate::render::backend::Device) -> crate::render::backend::Texture {
        Self::make_texture(device, 1, crate::render::backend::TextureFormat::Rgba8Unorm)
    }

    /// Create the full-size color texture on the first color glyph.
    fn ensure_color_texture(&mut self) {
        if self.color_size != self.size {
            self.color_texture =
                Self::make_texture(&self.device, self.size, crate::render::backend::TextureFormat::Rgba8Unorm);
            self.color_size = self.size;
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Every row, the tab strip included, is built from here on in this frame.
    pub fn begin_all_rows(&mut self) {
        self.full_frame = self.frame;
        self.starved = false;
    }

    /// With more glyphs on screen than the largest atlas holds, the rows leave
    /// out those that find no slot (`false`): taking the slot of another row's
    /// glyph would show a wrong one there, and draw both anew in each frame.
    /// Overlays, drawn over the rows, take one (`true`).
    pub fn set_steal(&mut self, on: bool) {
        self.steal = on;
    }

    /// Whether the rows built last leave out a glyph, which any change on screen
    /// may have made room for.
    pub fn is_starved(&self) -> bool {
        self.starved
    }

    /// Whether `count` more glyphs get a slot; notes it when they do not.
    fn has_slots(&mut self, count: u32) -> bool {
        if self.steal || self.next_free + count <= self.n_slots || self.grown().is_some() {
            return true;
        }
        let mut oldest = self.lru_head;
        let room = (self.next_free..self.n_slots).len() as u32;
        for _ in room..count {
            if oldest == 0 || self.slot_used[oldest as usize] == self.frame {
                self.starved = true;
                return false;
            }
            oldest = self.lru_next[oldest as usize];
        }
        true
    }

    /// Take the slots that unchanged rows show last, before those rows are
    /// built again: they are the oldest, so each glyph that lost its slot would
    /// take that of the next one, and all of them would be drawn again.
    pub fn keep_slots(&mut self, shown: impl Iterator<Item = u16>) {
        for s in shown {
            let i = s as usize;
            // Skips slots used in this frame, the blank one and those a cluster
            // or shaper reset emptied.
            if self.slot_cp.get(i).is_some_and(|&key| key != 0) && self.slot_used[i] != self.frame {
                self.slot_used[i] = self.frame;
                self.lru_touch(s);
            }
        }
    }

    /// True if a slot a row may show was recycled since the last call.
    pub fn take_evicted(&mut self) -> bool {
        std::mem::take(&mut self.evicted)
    }

    /// The next glyph not resident evicts one. For the renderer's tests.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn is_full(&self) -> bool {
        self.next_free >= self.n_slots
    }

    /// The key of the glyph `slot` holds now. For the renderer's tests.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn key_in(&self, slot: u16) -> u32 {
        self.slot_cp[slot as usize]
    }

    /// Atlas slots for a glyph of display width `width`. Double-width glyphs are
    /// rasterized across two cells in a single pass and split into a left and a
    /// right slot; for narrow glyphs the right slot is blank.
    pub fn glyph_slots(
        &mut self,
        queue: &crate::render::backend::Queue,
        cp: u32,
        width: usize,
        style: GlyphStyle,
    ) -> (u16, u16) {
        let mut key = cp;
        // Cell-exact sprites (box drawing, Powerline...) must keep connecting seamlessly.
        if !is_builtin_sprite(cp) {
            if style.bold {
                key |= STYLE_BOLD;
            }
            if style.italic {
                key |= STYLE_ITALIC;
            }
        }
        if width == 2 {
            self.wide_slots(queue, key)
        } else {
            (self.slot(queue, key), BLANK_SLOT)
        }
    }

    /// A slot for `cp`, or `BLANK_SLOT` when it is left out.
    fn alloc_slot(&mut self, cp: u32) -> u16 {
        if !self.has_slots(1) {
            return BLANK_SLOT;
        }
        let s = if self.next_free < self.n_slots {
            let s = self.next_free as u16;
            self.next_free += 1;
            self.lru_push_tail(s);
            s
        } else {
            // Constant-time O(1) LRU eviction. If the oldest LRU slot was already used
            // in the current frame, all slots are active simultaneously -> flag grow_needed.
            let candidate = if self.lru_head != 0 {
                self.lru_head
            } else {
                return BLANK_SLOT;
            };
            let i = candidate as usize;
            if self.slot_used[i] == self.frame && self.size < 4096 {
                self.grow_needed = true;
            }
            self.lru_touch(candidate);
            let old_cp = self.slot_cp[i];
            if old_cp < 128 {
                self.ascii[old_cp as usize] = BLANK_SLOT;
            } else {
                self.map.remove(&old_cp);
            }
            self.evicted |= self.slot_used[i] >= self.full_frame;
            candidate
        };
        if cp < 128 {
            self.ascii[cp as usize] = s;
        } else {
            self.map.insert(cp, s);
        }
        self.slot_cp[s as usize] = cp;
        self.slot_used[s as usize] = self.frame;
        s
    }

    /// Resolve both `WIDE_LEFT` and `WIDE_RIGHT` slots for a double-width key,
    /// rasterizing `2 * cell_w` only once when either half misses in the cache.
    fn wide_slots(&mut self, queue: &crate::render::backend::Queue, base_key: u32) -> (u16, u16) {
        let k_left = base_key | WIDE_LEFT;
        let k_right = base_key | WIDE_RIGHT;
        let cached_left = self.map.get(&k_left).copied();
        let cached_right = self.map.get(&k_right).copied();
        if let (Some(sl), Some(sr)) = (cached_left, cached_right) {
            if self.slot_used[sl as usize] != self.frame {
                self.slot_used[sl as usize] = self.frame;
                self.lru_touch(sl);
            }
            if self.slot_used[sr as usize] != self.frame {
                self.slot_used[sr as usize] = self.frame;
                self.lru_touch(sr);
            }
            return (sl, sr);
        }

        let missing = u32::from(cached_left.is_none()) + u32::from(cached_right.is_none());
        if !self.has_slots(missing) {
            return (BLANK_SLOT, BLANK_SLOT);
        }
        let (wide_r8, wide_rgba, color) = self.rasterize_wide_tracked(base_key);
        let mut halves = [BLANK_SLOT; 2];
        for (half, (key, is_right)) in halves.iter_mut().zip([(k_left, false), (k_right, true)]) {
            *half = match self.map.get(&key).copied() {
                Some(s) => {
                    self.slot_used[s as usize] = self.frame;
                    self.lru_touch(s);
                    s
                }
                None => {
                    let s = self.alloc_slot(key);
                    if s != BLANK_SLOT {
                        self.store_wide_half(queue, s, is_right, color, &wide_r8, &wide_rgba);
                    }
                    s
                }
            };
        }
        self.wide_r8_scratch = wide_r8;
        self.wide_rgba_scratch = wide_rgba;
        (halves[0], halves[1])
    }

    /// Rasterize a double-width key into the wide scratch buffers, which are
    /// taken from `self` and must be handed back; remembers the key when a
    /// system fallback lookup was deferred.
    fn rasterize_wide_tracked(&mut self, base_key: u32) -> (Vec<u8>, Vec<u8>, bool) {
        let mut wide_r8 = std::mem::take(&mut self.wide_r8_scratch);
        let mut wide_rgba = std::mem::take(&mut self.wide_rgba_scratch);
        wide_r8.fill(0);
        wide_rgba.fill(0);
        let deferred = deferred_fallbacks();
        let color = self.rasterize_wide(base_key, &mut wide_r8, &mut wide_rgba);
        if deferred_fallbacks() != deferred {
            self.deferred.push(base_key | WIDE_LEFT | WIDE_RIGHT);
        }
        (wide_r8, wide_rgba, color)
    }

    /// Upload the left or right half of a rasterized double-width glyph into slot `s`.
    fn store_wide_half(
        &mut self,
        queue: &crate::render::backend::Queue,
        s: u16,
        is_right: bool,
        color: bool,
        wide_r8: &[u8],
        wide_rgba: &[u8],
    ) {
        let (cw, ch) = (self.cell_w as usize, self.cell_h as usize);
        let x0 = if is_right { cw } else { 0 };
        if color {
            for y in 0..ch {
                let row = &wide_rgba[(y * 2 * cw + x0) * 4..][..cw * 4];
                self.color_scratch[y * cw * 4..(y + 1) * cw * 4].copy_from_slice(row);
            }
            self.scratch.fill(0);
            self.upload(queue, s);
            self.upload_color(queue, s);
            self.slot_spill[s as usize] = false;
        } else {
            for y in 0..ch {
                self.scratch[y * cw..(y + 1) * cw].copy_from_slice(&wide_r8[y * 2 * cw + x0..][..cw]);
            }
            self.upload(queue, s);
            // The canvas still holds the pair `wide_r8` was cut from.
            let spilled = self.spilled && self.collect_spill(2 * cw, !is_right, is_right);
            if spilled {
                self.upload_color(queue, s);
            }
            self.slot_spill[s as usize] = spilled;
        }
        self.slot_color[s as usize] = color;
    }

    /// Atlas slot for `cp` (optionally tagged with `WIDE_LEFT` / `WIDE_RIGHT`),
    /// rasterizing and uploading it on a cache miss.
    pub fn slot(&mut self, queue: &crate::render::backend::Queue, cp: u32) -> u16 {
        if cp == 0 || cp == 32 {
            return BLANK_SLOT;
        }
        if cp < 128 {
            let s = self.ascii[cp as usize];
            if s != BLANK_SLOT {
                if self.slot_used[s as usize] != self.frame {
                    self.slot_used[s as usize] = self.frame;
                    self.lru_touch(s);
                }
                return s;
            }
        } else if let Some(&s) = self.map.get(&cp) {
            if self.slot_used[s as usize] != self.frame {
                self.slot_used[s as usize] = self.frame;
                self.lru_touch(s);
            }
            return s;
        }
        let s = self.alloc_slot(cp);
        if s == BLANK_SLOT {
            return BLANK_SLOT;
        }
        self.store(queue, s, cp);
        s
    }

    /// Rasterize `key` into slot `s` and upload it.
    fn store(&mut self, queue: &crate::render::backend::Queue, s: u16, key: u32) {
        let color = self.rasterize_tracked(key);
        self.upload(queue, s);
        if color || self.spilled {
            self.upload_color(queue, s);
        }
        self.slot_color[s as usize] = color;
        self.slot_spill[s as usize] = self.spilled;
    }

    /// [`Atlas::rasterize`], remembering `key` when a system fallback lookup was deferred.
    fn rasterize_tracked(&mut self, key: u32) -> bool {
        let deferred = deferred_fallbacks();
        let color = self.rasterize(key);
        if deferred_fallbacks() != deferred {
            self.deferred.push(key);
        }
        color
    }

    /// The slot currently holding `key`, if any.
    fn cached_slot(&self, key: u32) -> Option<u16> {
        let s = if key < 128 {
            Some(self.ascii[key as usize]).filter(|&s| s != BLANK_SLOT)
        } else {
            self.map.get(&key).copied()
        };
        s.filter(|&s| self.slot_cp[s as usize] == key)
    }

    /// Resolve the system fallback fonts glyphs drawn this frame were waiting
    /// for, and redraw those glyphs in their slots. This is the only place the
    /// fallback fonts are matched and opened, and the CoreText lines of
    /// clusters and emoji typeset (blocking I/O), so call it with no grid
    /// lock held. Instances keep their slots, so no row is rebuilt for
    /// a glyph that is only redrawn.
    ///
    /// Returns true when the frame's instances are stale and another frame is
    /// needed: a redrawn glyph switched between color and mono, or gained or
    /// lost an overhang (instances carry both flags), or a key was deferred
    /// again during its redraw (its text glyph needs a system fallback font of
    /// its own, or another thread queued meanwhile) and waits for the next
    /// frame's resolution.
    pub fn resolve_deferred(&mut self, queue: &crate::render::backend::Queue) -> bool {
        if self.deferred.is_empty() {
            return false;
        }
        system::resolve_deferred_fallbacks();
        let mut keys = std::mem::take(&mut self.deferred);
        let mut recolored = false;
        system::unlocked(|| {
            for &key in &keys {
                if key & (WIDE_LEFT | WIDE_RIGHT) == WIDE_LEFT | WIDE_RIGHT {
                    recolored |= self.restore_wide(queue, key & !(WIDE_LEFT | WIDE_RIGHT));
                } else if let Some(s) = self.cached_slot(key) {
                    let was = (self.slot_color[s as usize], self.slot_spill[s as usize]);
                    self.store(queue, s, key);
                    recolored |= (self.slot_color[s as usize], self.slot_spill[s as usize]) != was;
                }
            }
        });
        keys.clear();
        let deferred_again = !self.deferred.is_empty();
        if !deferred_again {
            self.deferred = keys;
        }
        recolored || deferred_again
    }

    /// Redraw both halves of a double-width key in the slots they still hold;
    /// true when a half switched between color and mono.
    fn restore_wide(&mut self, queue: &crate::render::backend::Queue, base_key: u32) -> bool {
        let left = self.cached_slot(base_key | WIDE_LEFT);
        let right = self.cached_slot(base_key | WIDE_RIGHT);
        if left.is_none() && right.is_none() {
            return false;
        }
        let (wide_r8, wide_rgba, color) = self.rasterize_wide_tracked(base_key);
        let mut recolored = false;
        for (s, is_right) in [(left, false), (right, true)] {
            if let Some(s) = s {
                let was = (self.slot_color[s as usize], self.slot_spill[s as usize]);
                self.store_wide_half(queue, s, is_right, color, &wide_r8, &wide_rgba);
                recolored |= (self.slot_color[s as usize], self.slot_spill[s as usize]) != was;
            }
        }
        self.wide_r8_scratch = wide_r8;
        self.wide_rgba_scratch = wide_rgba;
        recolored
    }

    /// Atlas slots for a grapheme cluster (see [`Atlas::glyph_slots`]).
    pub fn cluster_slots(
        &mut self,
        queue: &crate::render::backend::Queue,
        text: &str,
        width: usize,
        style: GlyphStyle,
    ) -> (u16, u16) {
        if self.clusters.len() >= self.cluster_limit && self.cluster_reset_frame == self.frame {
            // All of them were drawn in this frame: starting over again would
            // draw each anew, in this frame and the ones after it.
            self.cluster_limit *= 4;
        } else if self.clusters.len() >= self.cluster_limit {
            self.cluster_limit = MAX_CLUSTERS;
            self.cluster_reset_frame = self.frame;
            self.clusters.clear();
            self.cluster_ids.clear();
            self.map.retain(|&k, _| k & CLUSTER_KEY == 0);
            for i in 1..self.n_slots as usize {
                if self.slot_cp[i] & CLUSTER_KEY != 0 {
                    self.slot_cp[i] = 0;
                    self.slot_used[i] = 0;
                    self.lru_touch_head(i as u16);
                }
            }
            // Rows may still show the slots marked unused above.
            self.full_frame = 0;
            self.evicted = true;
        }
        let id = match self.cluster_ids.get(text) {
            Some(&id) => id,
            None if self.clusters.len() <= CODEPOINT_MASK as usize => {
                let id = self.clusters.len() as u32;
                self.clusters.push(text.into());
                self.cluster_ids.insert(text.into(), id);
                id
            }
            None => return (BLANK_SLOT, BLANK_SLOT),
        };
        let mut key = CLUSTER_KEY | id;
        if style.bold {
            key |= STYLE_BOLD;
        }
        if style.italic {
            key |= STYLE_ITALIC;
        }
        if width == 2 {
            self.wide_slots(queue, key)
        } else {
            (self.slot(queue, key), BLANK_SLOT)
        }
    }

    /// True if `slot` holds a color glyph (drawn from `color_view`).
    pub fn is_color(&self, slot: u16) -> bool {
        self.slot_color.get(slot as usize).copied().unwrap_or(false)
    }

    /// True if the glyph in `slot` reaches into a neighbouring cell.
    pub fn has_spill(&self, slot: u16) -> bool {
        self.slot_spill.get(slot as usize).copied().unwrap_or(false)
    }

    /// See [`Shaper::shape_row`].
    pub fn shape_row(&mut self, row: &[crate::terminal::grid::Cell], out: &mut Vec<u32>) -> bool {
        let (changed, reset_pieces) = self.shaper.shape_row(&self.fonts, self.px, self.cell_w, row, out);
        if reset_pieces {
            self.map.retain(|&k, _| k & GLYPH_PIECE == 0);
            for i in 1..self.n_slots as usize {
                if self.slot_cp[i] & GLYPH_PIECE != 0 {
                    self.slot_cp[i] = 0;
                    self.slot_used[i] = 0;
                    self.lru_touch_head(i as u16);
                }
            }
            // Rows may still show the slots marked unused above.
            self.full_frame = 0;
            self.evicted = true;
        }
        changed
    }

}
// ============================================================================
// Color emoji
// ============================================================================

/// Codepoints drawn from the color emoji font when they are double-width
/// (emoji presentation): pictographs, symbols, flags.
fn is_emoji(cp: u32) -> bool {
    matches!(cp, 0x231A..=0x23FF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1F000..=0x1FAFF)
}

/// A double-width cluster that is an emoji: an emoji base, or emoji
/// presentation (VS16, ZWJ, keycap) unless VS15 asks for text.
fn is_emoji_text(text: &str) -> bool {
    let first = text.chars().next().map_or(0, |c| c as u32);
    !text.contains('\u{FE0E}') && (is_emoji(first) || text.contains(['\u{FE0F}', '\u{200D}', '\u{20E3}']))
}






/// Scale straight-alpha RGBA `src` to fit `dst` (aspect kept, centered, area
/// averaged), writing premultiplied RGBA.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn blit_fit(src: &[u8], sw: u32, sh: u32, dst: &mut [u8], dw: u32, dh: u32) {
    let scale = (dw as f32 / sw as f32).min(dh as f32 / sh as f32) * 0.95;
    let (tw, th) = ((sw as f32 * scale).round().max(1.0) as u32, (sh as f32 * scale).round().max(1.0) as u32);
    let (ox, oy) = ((dw.saturating_sub(tw)) / 2, (dh.saturating_sub(th)) / 2);
    for ty in 0..th.min(dh) {
        let (y0, y1) = ((ty as f32 / scale) as u32, (((ty + 1) as f32 / scale) as u32).clamp(1, sh));
        for tx in 0..tw.min(dw) {
            let (x0, x1) = ((tx as f32 / scale) as u32, (((tx + 1) as f32 / scale) as u32).clamp(1, sw));
            let mut acc = [0u32; 4];
            let mut n = 0;
            for y in y0..y1.max(y0 + 1).min(sh) {
                for x in x0..x1.max(x0 + 1).min(sw) {
                    let p = &src[((y * sw + x) * 4) as usize..][..4];
                    let a = p[3] as u32;
                    acc[0] += p[0] as u32 * a / 255;
                    acc[1] += p[1] as u32 * a / 255;
                    acc[2] += p[2] as u32 * a / 255;
                    acc[3] += a;
                    n += 1;
                }
            }
            let n = n.max(1);
            let d = &mut dst[(((oy + ty) * dw + ox + tx) * 4) as usize..][..4];
            for (d, a) in d.iter_mut().zip(acc) {
                *d = (a / n) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests;

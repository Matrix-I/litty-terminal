//! Native macOS font loading, glyph rasterization, ligature shaping, and color
//! emoji via `CoreText.framework` and `CoreGraphics.framework`.
//!
//! `linux.rs` is the non-macOS counterpart (dynamic `libfreetype`, `libharfbuzz`,
//! `libfontconfig`).

use std::ffi::c_void;
use std::ptr;
use std::cell::Cell;
use std::sync::LazyLock;

use parking_lot::Mutex;

use super::fallback::{FallbackFaces, Lookup, Resolver};
use super::shaper::{FontFeature, ShapedGlyph, FONT_FEATURES};
use super::{synthesized_line_metrics, LineMetrics};
use crate::render::cg::{CGPoint, CGRect, CGSize};

/// A character of a run as this platform's shaper takes it.
pub(super) type TextUnit = u16;

#[repr(C)]
#[derive(Copy, Clone)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCharacters(alloc: *const c_void, chars: *const u16, n: isize) -> *const c_void;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: bool,
    ) -> *const c_void;
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    fn CFEqual(cf1: *const c_void, cf2: *const c_void) -> bool;
    fn CFStringGetLength(the_string: *const c_void) -> isize;
    fn CFStringGetCharacters(the_string: *const c_void, range: CFRange, buffer: *mut u16);
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        buffer: *const u8,
        buf_len: isize,
        is_directory: bool,
    ) -> *const c_void;
    fn CFArrayCreate(
        allocator: *const c_void,
        values: *const *const c_void,
        num_values: isize,
        call_backs: *const c_void,
    ) -> *const c_void;
    fn CFArrayGetCount(the_array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
    fn CFNumberCreate(allocator: *const c_void, the_type: isize, value_ptr: *const c_void) -> *const c_void;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        n: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFAttributedStringCreate(alloc: *const c_void, s: *const c_void, attributes: *const c_void) -> *const c_void;
    static kCFTypeArrayCallBacks: [usize; 5];
    static kCFTypeDictionaryKeyCallBacks: [usize; 6];
    static kCFTypeDictionaryValueCallBacks: [usize; 5];
    static kCFBooleanTrue: *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceGray() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextRelease(c: *mut c_void);
    fn CGContextSetGrayFillColor(c: *mut c_void, gray: f64, alpha: f64);
    fn CGContextSetAllowsAntialiasing(c: *mut c_void, allows: bool);
    fn CGContextSetShouldAntialias(c: *mut c_void, should: bool);
    fn CGContextSetAllowsFontSmoothing(c: *mut c_void, allows: bool);
    fn CGContextSetShouldSmoothFonts(c: *mut c_void, should: bool);
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGContextSetTextPosition(c: *mut c_void, x: f64, y: f64);
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateWithName(name: *const c_void, size: f64, matrix: *const c_void) -> *const c_void;
    fn CTFontCreateWithFontDescriptor(
        descriptor: *const c_void,
        size: f64,
        matrix: *const c_void,
    ) -> *const c_void;
    fn CTFontCreateCopyWithAttributes(
        font: *const c_void,
        size: f64,
        matrix: *const c_void,
        attributes: *const c_void,
    ) -> *const c_void;
    fn CTFontDescriptorCreateCopyWithAttributes(
        original: *const c_void,
        attributes: *const c_void,
    ) -> *const c_void;
    fn CTFontManagerCreateFontDescriptorsFromURL(file_url: *const c_void) -> *const c_void;
    fn CTFontCreateForString(
        current_font: *const c_void,
        string: *const c_void,
        range: CFRange,
    ) -> *const c_void;
    fn CTFontCopyFamilyName(font: *const c_void) -> *const c_void;
    fn CTFontCopyPostScriptName(font: *const c_void) -> *const c_void;
    fn CTFontGetAscent(font: *const c_void) -> f64;
    fn CTFontGetDescent(font: *const c_void) -> f64;
    fn CTFontGetLeading(font: *const c_void) -> f64;
    fn CTFontGetGlyphsForCharacters(
        font: *const c_void,
        characters: *const u16,
        glyphs: *mut u16,
        count: isize,
    ) -> bool;
    fn CTFontGetAdvancesForGlyphs(
        font: *const c_void,
        orientation: u32,
        glyphs: *const u16,
        advances: *mut CGSize,
        count: isize,
    ) -> f64;
    fn CTFontGetBoundingRectsForGlyphs(
        font: *const c_void,
        orientation: u32,
        glyphs: *const u16,
        bounding_rects: *mut CGRect,
        count: isize,
    ) -> CGRect;
    fn CTFontDrawGlyphs(
        font: *const c_void,
        glyphs: *const u16,
        positions: *const CGPoint,
        count: usize,
        context: *mut c_void,
    );
    fn CTLineCreateWithAttributedString(s: *const c_void) -> *const c_void;
    fn CTLineGetBoundsWithOptions(line: *const c_void, options: usize) -> CGRect;
    fn CTLineGetGlyphRuns(line: *const c_void) -> *const c_void;
    fn CTLineDraw(line: *const c_void, ctx: *mut c_void);
    fn CTRunGetGlyphCount(run: *const c_void) -> isize;
    fn CTRunGetAttributes(run: *const c_void) -> *const c_void;
    fn CTRunGetGlyphs(run: *const c_void, range: CFRange, buffer: *mut u16);
    fn CTRunGetPositions(run: *const c_void, range: CFRange, buffer: *mut CGPoint);
    fn CTRunGetStringIndices(run: *const c_void, range: CFRange, buffer: *mut isize);
    static kCTFontAttributeName: *const c_void;
    static kCTForegroundColorFromContextAttributeName: *const c_void;
    static kCTFontFeatureSettingsAttribute: *const c_void;
    static kCTFontOpenTypeFeatureTag: *const c_void;
    static kCTFontOpenTypeFeatureValue: *const c_void;
}

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;

/// Native macOS font handle backed by `CTFontDescriptorRef` and cached
/// `CTFontRef`s for the most recently used pixel sizes.
pub struct NativeFont {
    desc: *const c_void,
    sized: Mutex<SizedFonts>,
}

/// Pixel sizes kept at once: atlases for windows on displays with different
/// scale factors share one `NativeFont`, and each asks for its own size.
const SIZED_FONTS: usize = 4;

/// Size for a glyph lookup before any sized font exists; glyph ids do not depend on it.
const LOOKUP_PX: f32 = 16.0;

/// Owned `CTFontRef`s by size bits; null slots are free. Replaced round-robin.
struct SizedFonts {
    fonts: [(u32, *const c_void); SIZED_FONTS],
    next: usize,
}

impl SizedFonts {
    const fn new() -> Self {
        SizedFonts { fonts: [(0, ptr::null()); SIZED_FONTS], next: 0 }
    }

    /// A retained font at `px`, created and cached on a miss (null on failure).
    unsafe fn get_or_create(&mut self, desc: *const c_void, px: f32) -> *const c_void {
        let bits = px.to_bits();
        if let Some(&(_, f)) = self.fonts.iter().find(|(b, f)| *b == bits && !f.is_null()) {
            return unsafe { CFRetain(f) };
        }
        let f = unsafe { CTFontCreateWithFontDescriptor(desc, px as f64, ptr::null()) };
        if f.is_null() {
            return ptr::null();
        }
        let slot = &mut self.fonts[self.next];
        if !slot.1.is_null() {
            unsafe { CFRelease(slot.1) };
        }
        *slot = (bits, f);
        self.next = (self.next + 1) % SIZED_FONTS;
        unsafe { CFRetain(f) }
    }

    /// Any cached font, retained.
    unsafe fn any(&self) -> Option<*const c_void> {
        let &(_, f) = self.fonts.iter().find(|(_, f)| !f.is_null())?;
        Some(unsafe { CFRetain(f) })
    }
}

// SAFETY: `CTFontDescriptorRef` and `CTFontRef` are immutable, thread-safe
// CoreText objects; mutable cache access is guarded by `Mutex`.
unsafe impl Send for NativeFont {}
unsafe impl Sync for NativeFont {}

impl Drop for NativeFont {
    fn drop(&mut self) {
        unsafe {
            for &(_, font) in &self.sized.lock().fonts {
                if !font.is_null() {
                    CFRelease(font);
                }
            }
            if !self.desc.is_null() {
                CFRelease(self.desc);
            }
        }
    }
}

impl NativeFont {
    /// Obtain a retained `CTFontRef` at `px` (cached for recently used sizes).
    unsafe fn font_at(&self, px: f32) -> *const c_void {
        unsafe { self.sized.lock().get_or_create(self.desc, px) }
    }

    /// The sizes of the cached fonts, sorted.
    #[cfg(test)]
    pub(super) fn cached_sizes(&self) -> Vec<f32> {
        let mut sizes: Vec<f32> =
            self.sized.lock().fonts.iter().filter(|(_, f)| !f.is_null()).map(|&(b, _)| f32::from_bits(b)).collect();
        sizes.sort_by(f32::total_cmp);
        sizes
    }

    /// A retained font for size-independent queries (cmap lookups): any cached
    /// one. Asking for a fixed size instead would take a cache slot from a size
    /// an atlas is drawing at.
    unsafe fn font_any_size(&self) -> *const c_void {
        let mut guard = self.sized.lock();
        match unsafe { guard.any() } {
            Some(f) => f,
            None => unsafe { guard.get_or_create(self.desc, LOOKUP_PX) },
        }
    }

    /// Look up the nominal glyph ID for `ch` (`0` if unmapped).
    pub fn lookup_glyph_index(&self, ch: char) -> u16 {
        unsafe {
            let f = self.font_any_size();
            if f.is_null() {
                return 0;
            }
            let mut u16_buf = [0u16; 2];
            let utf16 = ch.encode_utf16(&mut u16_buf);
            let mut glyphs = [0u16; 2];
            let ok = CTFontGetGlyphsForCharacters(f, utf16.as_ptr(), glyphs.as_mut_ptr(), utf16.len() as isize);
            CFRelease(f);
            if ok { glyphs[0] } else { 0 }
        }
    }

    /// Horizontal line metrics at `px`, or `None` if unavailable.
    pub fn horizontal_line_metrics(&self, px: f32) -> Option<LineMetrics> {
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return None;
            }
            let ascent = CTFontGetAscent(f) as f32;
            let descent = -(CTFontGetDescent(f) as f32);
            let line_gap = CTFontGetLeading(f).max(0.0) as f32;
            CFRelease(f);
            if ascent <= 0.0 && descent >= 0.0 {
                return None;
            }
            Some(LineMetrics { ascent, descent, line_gap, new_line_size: ascent - descent + line_gap })
        }
    }

    /// Advance width of `ch` at `px`.
    pub fn advance_width(&self, ch: char, px: f32) -> f32 {
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return px * 0.6;
            }
            let mut u16_buf = [0u16; 2];
            let utf16 = ch.encode_utf16(&mut u16_buf);
            let mut glyphs = [0u16; 2];
            CTFontGetGlyphsForCharacters(f, utf16.as_ptr(), glyphs.as_mut_ptr(), utf16.len() as isize);
            let adv = if glyphs[0] != 0 {
                CTFontGetAdvancesForGlyphs(f, 0, &glyphs[0], ptr::null_mut(), 1) as f32
            } else {
                px * 0.6
            };
            CFRelease(f);
            adv
        }
    }

    /// Bounding box `(xmin, ymin, width, height)` in pixels for `gid` at `px`.
    pub(super) fn glyph_bounds(&self, gid: u16, px: f32) -> (i32, i32, u32, u32) {
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return (0, 0, 0, 0);
            }
            let mut bbox = CGRect::default();
            CTFontGetBoundingRectsForGlyphs(f, 0, &gid, &mut bbox, 1);
            CFRelease(f);
            if bbox.size.width <= 0.01 || bbox.size.height <= 0.01 {
                return (0, 0, 0, 0);
            }
            let x0 = bbox.origin.x.floor() as i32;
            let y0 = bbox.origin.y.floor() as i32;
            let x1 = (bbox.origin.x + bbox.size.width).ceil() as i32;
            let y1 = (bbox.origin.y + bbox.size.height).ceil() as i32;
            (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
        }
    }

    /// Rasterize character `ch` into `scratch` (`cw × chh` 8-bit grayscale).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rasterize_char(
        &self,
        scratch: &mut [u8],
        cw: i32,
        chh: i32,
        baseline: i32,
        px: f32,
        ch: char,
        center_if_symbol: bool,
    ) {
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return;
            }
            let mut u16_buf = [0u16; 2];
            let utf16 = ch.encode_utf16(&mut u16_buf);
            let mut glyphs = [0u16; 2];
            if !CTFontGetGlyphsForCharacters(f, utf16.as_ptr(), glyphs.as_mut_ptr(), utf16.len() as isize)
                || glyphs[0] == 0
            {
                CFRelease(f);
                return;
            }
            let gid = glyphs[0];
            let mut bbox = CGRect::default();
            CTFontGetBoundingRectsForGlyphs(f, 0, &gid, &mut bbox, 1);

            let mut draw_font = f;
            if center_if_symbol && (bbox.size.width > cw as f64 || bbox.size.height > chh as f64) {
                let sx = cw as f64 / bbox.size.width.max(1.0);
                let sy = chh as f64 / bbox.size.height.max(1.0);
                let new_px = (px as f64 * sx.min(sy) * 0.92).max(6.0);
                let scaled = CTFontCreateCopyWithAttributes(f, new_px, ptr::null(), ptr::null());
                if !scaled.is_null() {
                    CFRelease(f);
                    draw_font = scaled;
                    CTFontGetBoundingRectsForGlyphs(draw_font, 0, &gid, &mut bbox, 1);
                }
            }

            let gx = if center_if_symbol {
                ((cw as f64 - bbox.size.width) * 0.5 - bbox.origin.x).clamp(0.0, cw as f64)
            } else {
                0.0
            };
            let gy = (chh - baseline) as f64;
            draw_glyph_gray(draw_font, gid, CGPoint { x: gx, y: gy }, scratch, cw as usize, chh as usize);
            CFRelease(draw_font);
        }
    }

    /// Rasterize glyph `gid` at `(pen_x, baseline)` into `canvas` (`w × h` 8-bit grayscale).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_indexed_glyph(
        &self,
        canvas: &mut [u8],
        w: usize,
        h: usize,
        pen_x: f32,
        baseline: i32,
        px: f32,
        gid: u16,
    ) {
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return;
            }
            let pos = CGPoint { x: pen_x as f64, y: (h as i32 - baseline) as f64 };
            draw_glyph_gray(f, gid, pos, canvas, w, h);
            CFRelease(f);
        }
    }

    /// Shape a run of ASCII cells using CoreText (`CTLineCreateWithAttributedString`)
    /// and append `(glyph_id, start_cell_index)` for glyphs produced by the primary font.
    /// `text` is a buffer reused from run to run.
    pub(super) fn shape_ascii_run(
        &self,
        px: f32,
        run: &[crate::terminal::grid::Cell],
        text: &mut Vec<TextUnit>,
        out: &mut Vec<ShapedGlyph>,
    ) -> bool {
        /// Glyphs copied at a time, of a run of any length.
        const BATCH: usize = 256;
        out.clear();
        text.clear();
        text.extend(run.iter().map(|c| c.codepoint as TextUnit));
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return false;
            }
            // A character the font lacks would make CoreText typeset it with a
            // font from its cascade, a font lookup that may hit the disk, under
            // the grid lock: leave such a run to the per-cell fallback path.
            let mut gids = [0u16; BATCH];
            let covered = text
                .chunks(BATCH)
                .all(|part| CTFontGetGlyphsForCharacters(f, part.as_ptr(), gids.as_mut_ptr(), part.len() as isize));
            if !covered {
                CFRelease(f);
                return false;
            }
            let cf_str = CFStringCreateWithCharacters(ptr::null(), text.as_ptr(), text.len() as isize);
            if cf_str.is_null() {
                CFRelease(f);
                return false;
            }
            let keys = [kCTFontAttributeName];
            let values = [f];
            let attrs = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
            );
            if attrs.is_null() {
                CFRelease(cf_str);
                CFRelease(f);
                return false;
            }
            let attr_str = CFAttributedStringCreate(ptr::null(), cf_str, attrs);
            CFRelease(attrs);
            CFRelease(cf_str);
            if attr_str.is_null() {
                CFRelease(f);
                return false;
            }
            #[cfg(test)]
            RUNS_TYPESET.with(|n| n.set(n.get() + 1));
            let line = CTLineCreateWithAttributedString(attr_str);
            CFRelease(attr_str);
            if line.is_null() {
                CFRelease(f);
                return false;
            }
            let runs = CTLineGetGlyphRuns(line);
            let run_count = if runs.is_null() { 0 } else { CFArrayGetCount(runs) };
            let mut glyphs = [0u16; BATCH];
            let mut positions = [CGPoint::default(); BATCH];
            let mut indices = [0isize; BATCH];

            for r in 0..run_count {
                let ct_run = CFArrayGetValueAtIndex(runs, r);
                if ct_run.is_null() {
                    continue;
                }
                let run_attrs = CTRunGetAttributes(ct_run);
                if !run_attrs.is_null() {
                    let run_font = CFDictionaryGetValue(run_attrs, kCTFontAttributeName);
                    if !run_font.is_null() && !CFEqual(run_font, f) {
                        continue;
                    }
                }
                let gcount = CTRunGetGlyphCount(ct_run).max(0) as usize;
                for first in (0..gcount).step_by(BATCH) {
                    // Never empty: a zero length would mean the whole run.
                    let count = (gcount - first).min(BATCH);
                    let range = CFRange { location: first as isize, length: count as isize };
                    CTRunGetGlyphs(ct_run, range, glyphs.as_mut_ptr());
                    CTRunGetPositions(ct_run, range, positions.as_mut_ptr());
                    CTRunGetStringIndices(ct_run, range, indices.as_mut_ptr());
                    for k in 0..count {
                        let cluster = indices[k].max(0) as usize;
                        if cluster < text.len() {
                            out.push(ShapedGlyph {
                                gid: glyphs[k],
                                cluster,
                                x_offset_px: 0.0,
                                y_offset_px: positions[k].y as f32,
                            });
                        }
                    }
                }
            }
            CFRelease(line);
            CFRelease(f);
            true
        }
    }

    /// Typeset and draw one short ligature line into a scratch canvas, so the
    /// first `CTLineCreateWithAttributedString` and `CTLineDraw` in the process
    /// (0.3-0.7 ms once) are paid by `Atlas::new`, which holds no grid lock,
    /// rather than by the first ligature or cluster row built under it.
    pub(super) fn warm_line_typesetting(&self, px: f32) {
        const CANVAS: (u32, u32) = (16, 32);
        // Text the primary font covers: `shape_ascii_run` and
        // `rasterize_cluster_primary` return early for anything else, which
        // would leave the first CTLine to be paid under the grid lock.
        let Some(bytes) = self.warm_up_text() else {
            return;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return;
        };
        let mut canvas = [0u8; (CANVAS.0 * CANVAS.1) as usize];
        let run = bytes.map(|b| crate::terminal::grid::Cell { codepoint: u32::from(b), fg: 0, bg: 0 });
        let mut shaped = Vec::with_capacity(run.len());
        self.shape_ascii_run(px, &run, &mut Vec::with_capacity(run.len()), &mut shaped);
        self.rasterize_cluster_primary(&mut canvas, CANVAS.0, CANVAS.1, CANVAS.1 as i32 * 3 / 4, px, text);
    }

    /// `=>` if the font has both glyphs, so a ligature font can form a
    /// ligature during the warm-up; otherwise the first two printable ASCII
    /// characters the font maps to a glyph, or `None` if it has fewer (no run
    /// could be shaped with it anyway).
    fn warm_up_text(&self) -> Option<[u8; 2]> {
        const LIGATURE: [u8; 2] = *b"=>";
        if LIGATURE.iter().all(|&b| self.lookup_glyph_index(char::from(b)) != 0) {
            return Some(LIGATURE);
        }
        let mut found = [0u8; 2];
        let mut n = 0;
        for b in b'!'..=b'~' {
            if self.lookup_glyph_index(char::from(b)) != 0 {
                found[n] = b;
                n += 1;
                if n == found.len() {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Shape and draw a grapheme cluster (`text`) using the primary font if all
    /// codepoints are supported by the primary font; returns `false` if any
    /// character falls back to a different font.
    pub(super) fn rasterize_cluster_primary(
        &self,
        buf: &mut [u8],
        w: u32,
        h: u32,
        baseline: i32,
        px: f32,
        text: &str,
    ) -> bool {
        let mut u16_buf = [0u16; 32];
        let mut n = 0usize;
        for ch in text.chars() {
            if self.lookup_glyph_index(ch) == 0 {
                return false;
            }
            let slice = ch.encode_utf16(&mut u16_buf[n..]);
            n += slice.len();
            if n + 2 > u16_buf.len() {
                break;
            }
        }
        if n == 0 {
            return false;
        }
        unsafe {
            let f = self.font_at(px);
            if f.is_null() {
                return false;
            }
            let cf_str = CFStringCreateWithCharacters(ptr::null(), u16_buf.as_ptr(), n as isize);
            if cf_str.is_null() {
                CFRelease(f);
                return false;
            }
            let keys = [kCTFontAttributeName, kCTForegroundColorFromContextAttributeName];
            let values = [f, kCFBooleanTrue];
            let attrs = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                2,
                &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
            );
            CFRelease(f);
            if attrs.is_null() {
                CFRelease(cf_str);
                return false;
            }
            let attributed = CFAttributedStringCreate(ptr::null(), cf_str, attrs);
            CFRelease(attrs);
            CFRelease(cf_str);
            if attributed.is_null() {
                return false;
            }
            let line = CTLineCreateWithAttributedString(attributed);
            CFRelease(attributed);
            if line.is_null() {
                return false;
            }
            const GLYPH_PATH_BOUNDS: usize = 1 << 3;
            let b = CTLineGetBoundsWithOptions(line, GLYPH_PATH_BOUNDS);
            let cs = CGColorSpaceCreateDeviceGray();
            let ctx = CGBitmapContextCreate(
                buf.as_mut_ptr() as *mut c_void,
                w as usize,
                h as usize,
                8,
                w as usize,
                cs,
                0,
            );
            CGColorSpaceRelease(cs);
            if ctx.is_null() {
                CFRelease(line);
                return false;
            }
            CGContextSetAllowsAntialiasing(ctx, true);
            CGContextSetShouldAntialias(ctx, true);
            CGContextSetAllowsFontSmoothing(ctx, true);
            CGContextSetShouldSmoothFonts(ctx, true);
            CGContextSetGrayFillColor(ctx, 1.0, 1.0);
            let x = ((w as f64 - b.size.width) * 0.5 - b.origin.x).max(0.0);
            let y = (h as i32 - baseline) as f64;
            CGContextSetTextPosition(ctx, x, y);
            #[cfg(test)]
            CLUSTERS_DRAWN.with(|n| n.set(n.get() + 1));
            CTLineDraw(line, ctx);
            CGContextRelease(ctx);
            CFRelease(line);
            for v in buf.iter_mut() {
                *v = super::raster::stem_boost(*v);
            }
            buf.iter().any(|&v| v != 0)
        }
    }
}

unsafe fn draw_glyph_gray(
    font: *const c_void,
    gid: u16,
    pos: CGPoint,
    canvas: &mut [u8],
    w: usize,
    h: usize,
) {
    unsafe {
        let cs = CGColorSpaceCreateDeviceGray();
        let ctx = CGBitmapContextCreate(
            canvas.as_mut_ptr() as *mut c_void,
            w,
            h,
            8,
            w,
            cs,
            0,
        );
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return;
        }
        CGContextSetAllowsAntialiasing(ctx, true);
        CGContextSetShouldAntialias(ctx, true);
        CGContextSetAllowsFontSmoothing(ctx, true);
        CGContextSetShouldSmoothFonts(ctx, true);
        CGContextSetGrayFillColor(ctx, 1.0, 1.0);
        CTFontDrawGlyphs(font, &gid, &pos, 1, ctx);
        CGContextRelease(ctx);
        for v in canvas.iter_mut() {
            *v = super::raster::stem_boost(*v);
        }
    }
}

/// Load a `NativeFont` from `path` at `collection_index`. When `substitutions` is
/// `true`, attaches `FONT_FEATURES` (`kCTFontFeatureSettingsAttribute`) to the descriptor.
pub(super) fn parse_font(path: &str, collection_index: u32, substitutions: bool) -> Option<NativeFont> {
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            path.as_ptr(),
            path.len() as isize,
            false,
        );
        if url.is_null() {
            return None;
        }
        let arr = CTFontManagerCreateFontDescriptorsFromURL(url);
        CFRelease(url);
        if arr.is_null() {
            return None;
        }
        let count = CFArrayGetCount(arr);
        if (collection_index as isize) >= count {
            CFRelease(arr);
            return None;
        }
        let base_desc = CFArrayGetValueAtIndex(arr, collection_index as isize);
        if base_desc.is_null() {
            CFRelease(arr);
            return None;
        }
        CFRetain(base_desc);
        CFRelease(arr);

        let desc = if substitutions {
            let features = FONT_FEATURES.lock();
            if features.is_empty() {
                base_desc
            } else {
                let with_feat = apply_features_to_descriptor(base_desc, &features);
                CFRelease(base_desc);
                with_feat
            }
        } else {
            base_desc
        };
        if desc.is_null() {
            return None;
        }
        Some(NativeFont { desc, sized: Mutex::new(SizedFonts::new()) })
    }
}

unsafe fn apply_features_to_descriptor(desc: *const c_void, features: &[FontFeature]) -> *const c_void {
    unsafe {
        let mut dicts: Vec<*const c_void> = Vec::with_capacity(features.len());
        for f in features {
            let tag_str = CFStringCreateWithBytes(
                ptr::null(),
                f.tag.as_ptr(),
                4,
                K_CF_STRING_ENCODING_UTF8,
                false,
            );
            let val_i32 = f.value as i32;
            let val_num = CFNumberCreate(ptr::null(), K_CF_NUMBER_SINT32_TYPE, &val_i32 as *const i32 as *const c_void);
            if !tag_str.is_null() && !val_num.is_null() {
                let keys = [kCTFontOpenTypeFeatureTag, kCTFontOpenTypeFeatureValue];
                let vals = [tag_str, val_num];
                let d = CFDictionaryCreate(
                    ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    2,
                    &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
                    &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
                );
                if !d.is_null() {
                    dicts.push(d);
                }
            }
            if !tag_str.is_null() {
                CFRelease(tag_str);
            }
            if !val_num.is_null() {
                CFRelease(val_num);
            }
        }
        let feat_array = CFArrayCreate(
            ptr::null(),
            dicts.as_ptr(),
            dicts.len() as isize,
            &kCFTypeArrayCallBacks as *const _ as *const c_void,
        );
        for d in dicts {
            CFRelease(d);
        }
        if feat_array.is_null() {
            return CFRetain(desc);
        }
        let attr_keys = [kCTFontFeatureSettingsAttribute];
        let attr_vals = [feat_array];
        let attrs = CFDictionaryCreate(
            ptr::null(),
            attr_keys.as_ptr(),
            attr_vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
        );
        CFRelease(feat_array);
        if attrs.is_null() {
            return CFRetain(desc);
        }
        let copy = CTFontDescriptorCreateCopyWithAttributes(desc, attrs);
        CFRelease(attrs);
        if copy.is_null() { CFRetain(desc) } else { copy }
    }
}

pub(super) fn line_metrics(font: &NativeFont, px: f32) -> LineMetrics {
    font.horizontal_line_metrics(px).unwrap_or_else(|| synthesized_line_metrics(px))
}

unsafe fn cached_ct_base_font(is_emoji: bool, size: f64) -> *const c_void {
    unsafe {
        static BASE_FONT_CACHE: Mutex<[Option<(u64, usize)>; 2]> = Mutex::new([None, None]);
        let slot_idx = usize::from(is_emoji);
        let size_bits = size.to_bits();
        {
            let cache = BASE_FONT_CACHE.lock();
            if let Some((cached_bits, ptr_val)) = cache[slot_idx]
                && cached_bits == size_bits
                && ptr_val != 0
            {
                return CFRetain(ptr_val as *const c_void);
            }
        }

        let name_str = if is_emoji { "Apple Color Emoji" } else { "Menlo" };
        let units: Vec<u16> = name_str.encode_utf16().collect();
        let cf_name = CFStringCreateWithCharacters(ptr::null(), units.as_ptr(), units.len() as isize);
        if cf_name.is_null() {
            return ptr::null();
        }
        #[cfg(test)]
        FONTS_BY_NAME.with(|n| n.set(n.get() + 1));
        let font = CTFontCreateWithName(cf_name, size, ptr::null());
        CFRelease(cf_name);
        if font.is_null() {
            return ptr::null();
        }

        let mut cache = BASE_FONT_CACHE.lock();
        if let Some((_, old_ptr)) = cache[slot_idx].replace((size_bits, font as usize))
            && old_ptr != 0
        {
            CFRelease(old_ptr as *const c_void);
        }
        CFRetain(font)
    }
}

/// A retained `CTFontRef`, released on drop.
struct CtFont(*const c_void);

// SAFETY: CoreText font objects are immutable and documented as thread-safe.
unsafe impl Send for CtFont {}
unsafe impl Sync for CtFont {}

impl Drop for CtFont {
    fn drop(&mut self) {
        // SAFETY: `CtFont` owns one retain on a non-null font.
        unsafe { CFRelease(self.0) };
    }
}

/// A system fallback match: the font's PostScript name (the face key) and the font.
type FontMatch = (String, CtFont);

/// System fallback faces (CoreText cascade), matched by
/// [`resolve_deferred_fallbacks`] outside the grid lock.
static FALLBACK_FACES: LazyLock<Mutex<FallbackFaces<CtFont, FontMatch>>> = LazyLock::new(|| {
    Mutex::new(FallbackFaces::new(Resolver {
        resolve: coretext_match,
        key: match_name,
        load: match_font,
        has_glyph: |font, ch| unsafe { glyph_for(font.0, ch) } != 0,
    }))
});
/// Look up again what no font had so far, clusters and emoji CoreText has
/// typeset included: a font was installed.
pub(super) fn forget_missing_glyphs() {
    FALLBACK_FACES.lock().forget_missing();
    release_typeset_lines();
}

/// What is known of the system fallback for `ch`. For the tests.
#[cfg(test)]
pub(super) fn lookup_fallback(ch: char) -> &'static str {
    match FALLBACK_FACES.lock().lookup(ch) {
        Lookup::Face(_) => "found",
        Lookup::NoFace => "missing",
        Lookup::Pending => "pending",
    }
}

thread_local! {
    /// Lookups answered `Pending` on this thread. The atlas compares it around
    /// a rasterization, a synchronous call on its own thread, so only the
    /// lookups that call deferred change it: a lookup deferred meanwhile on
    /// another thread (another window's renderer, a test) is never misread as
    /// the glyph's own.
    static DEFERRED_LOOKUPS: Cell<u32> = const { Cell::new(0) };
}

// Per-thread record of the fallback calls, so a test sees only its own.
#[cfg(test)]
thread_local! {
    /// Codepoints passed to `CTFontCreateForString`.
    static FONT_MATCHES: std::cell::RefCell<Vec<char>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Calls to `CTLineCreateWithAttributedString` for clusters and emoji.
    static LINES_TYPESET: Cell<u32> = const { Cell::new(0) };
    /// Calls to `CTFontCreateWithName` for the base font of those lines.
    static FONTS_BY_NAME: Cell<u32> = const { Cell::new(0) };
    /// Calls to `CTLineCreateWithAttributedString` for ligature runs.
    static RUNS_TYPESET: Cell<u32> = const { Cell::new(0) };
    /// Calls to `CTLineDraw` in `rasterize_cluster_primary`.
    static CLUSTERS_DRAWN: Cell<u32> = const { Cell::new(0) };
}

/// The font CoreText's cascade picks for `ch` after Menlo, unless it is
/// `.LastResort` (whose boxes are never drawn). May hit the disk or the font
/// server, so it runs only in [`resolve_deferred_fallbacks`].
fn coretext_match(ch: char) -> Option<FontMatch> {
    #[cfg(test)]
    FONT_MATCHES.with(|m| m.borrow_mut().push(ch));
    let mut u16_buf = [0u16; 2];
    let utf16 = ch.encode_utf16(&mut u16_buf);
    unsafe {
        let cf_str = CFStringCreateWithCharacters(ptr::null(), utf16.as_ptr(), utf16.len() as isize);
        if cf_str.is_null() {
            return None;
        }
        // Not `cached_ct_base_font`: a size other than the atlas's would evict
        // the font it caches for drawing, which is then recreated under the lock.
        let menlo: Vec<u16> = "Menlo".encode_utf16().collect();
        let name = CFStringCreateWithCharacters(ptr::null(), menlo.as_ptr(), menlo.len() as isize);
        if name.is_null() {
            CFRelease(cf_str);
            return None;
        }
        let base_font = CTFontCreateWithName(name, f64::from(LOOKUP_PX), ptr::null());
        CFRelease(name);
        if base_font.is_null() {
            CFRelease(cf_str);
            return None;
        }
        let fb_font = CTFontCreateForString(base_font, cf_str, CFRange { location: 0, length: utf16.len() as isize });
        CFRelease(base_font);
        CFRelease(cf_str);
        if fb_font.is_null() {
            return None;
        }
        let font = CtFont(fb_font);
        if cf_string(CTFontCopyFamilyName(fb_font)).is_some_and(|family| family.contains("LastResort")) {
            return None;
        }
        Some((cf_string(CTFontCopyPostScriptName(fb_font))?, font))
    }
}

fn match_name(m: &FontMatch) -> &str {
    &m.0
}

/// The matched font is already open: no file to load.
fn match_font(m: FontMatch) -> Option<CtFont> {
    Some(m.1)
}

/// The contents of a retained `CFString`, which this releases; `None` for null.
unsafe fn cf_string(s: *const c_void) -> Option<String> {
    if s.is_null() {
        return None;
    }
    unsafe {
        let len = CFStringGetLength(s);
        let mut units = vec![0u16; len.max(0) as usize];
        CFStringGetCharacters(s, CFRange { location: 0, length: len }, units.as_mut_ptr());
        CFRelease(s);
        Some(String::from_utf16_lossy(&units))
    }
}

/// The glyph `font` has for `ch`, 0 for none.
unsafe fn glyph_for(font: *const c_void, ch: char) -> u16 {
    let mut u16_buf = [0u16; 2];
    let utf16 = ch.encode_utf16(&mut u16_buf);
    let mut glyphs = [0u16; 2];
    let ok = unsafe { CTFontGetGlyphsForCharacters(font, utf16.as_ptr(), glyphs.as_mut_ptr(), utf16.len() as isize) };
    if ok { glyphs[0] } else { 0 }
}

/// System fallback when a codepoint is missing from the configured primary and
/// fallback fonts, from already matched faces only: this runs under the grid
/// lock, so a codepoint not resolved yet draws nothing and is queued for
/// [`resolve_deferred_fallbacks`] (see [`deferred_fallbacks`]).
pub(crate) fn macos_coretext_rasterize(
    buf: &mut [u8],
    cw: u32,
    ch_px: u32,
    baseline: i32,
    px: f32,
    ch: char,
) -> bool {
    match FALLBACK_FACES.lock().lookup(ch) {
        Lookup::Face(face) => unsafe { draw_fallback_glyph(face.0, buf, cw, ch_px, baseline, px, ch) },
        Lookup::NoFace => false,
        Lookup::Pending => {
            DEFERRED_LOOKUPS.with(|n| n.set(n.get().wrapping_add(1)));
            false
        }
    }
}

/// Draw `ch` from the matched fallback `face`, centered in a `cw × ch_px` cell
/// and scaled down to fit when wider. Sized copies of an open font involve no
/// font lookup.
unsafe fn draw_fallback_glyph(
    face: *const c_void,
    buf: &mut [u8],
    cw: u32,
    ch_px: u32,
    baseline: i32,
    px: f32,
    ch: char,
) -> bool {
    unsafe {
        let fb_font = CTFontCreateCopyWithAttributes(face, px as f64, ptr::null(), ptr::null());
        if fb_font.is_null() {
            return false;
        }
        let mut glyphs = [glyph_for(fb_font, ch)];
        if glyphs[0] == 0 {
            CFRelease(fb_font);
            return false;
        }

        let mut bbox = CGRect::default();
        CTFontGetBoundingRectsForGlyphs(fb_font, 0, &glyphs[0], &mut bbox, 1);

        // If the fallback glyph is wider than a single cell, use a smaller copy so it fits.
        let mut draw_font = fb_font;
        if bbox.size.width > cw as f64 * 1.02 && bbox.size.width > 1.0 {
            let scale = (cw as f64 / bbox.size.width) * 0.92;
            let scaled = CTFontCreateCopyWithAttributes(face, px as f64 * scale, ptr::null(), ptr::null());
            if !scaled.is_null() {
                let g2 = glyph_for(scaled, ch);
                if g2 != 0 {
                    CFRelease(fb_font);
                    draw_font = scaled;
                    glyphs[0] = g2;
                    CTFontGetBoundingRectsForGlyphs(draw_font, 0, &glyphs[0], &mut bbox, 1);
                } else {
                    CFRelease(scaled);
                }
            }
        }

        let cs = CGColorSpaceCreateDeviceGray();
        let ctx = CGBitmapContextCreate(
            buf.as_mut_ptr() as *mut c_void,
            cw as usize,
            ch_px as usize,
            8,
            cw as usize,
            cs,
            0, // kCGImageAlphaNone
        );
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            CFRelease(draw_font);
            return false;
        }

        CGContextSetAllowsAntialiasing(ctx, true);
        CGContextSetShouldAntialias(ctx, true);
        CGContextSetAllowsFontSmoothing(ctx, true);
        CGContextSetShouldSmoothFonts(ctx, true);
        CGContextSetGrayFillColor(ctx, 1.0, 1.0);

        let gx = ((cw as f64 - bbox.size.width) * 0.5 - bbox.origin.x).clamp(0.0, cw as f64);
        let gy = (ch_px as i32 - baseline) as f64;
        let pos = CGPoint { x: gx, y: gy };
        CTFontDrawGlyphs(draw_font, &glyphs[0], &pos, 1, ctx);

        CGContextRelease(ctx);
        CFRelease(draw_font);
        true
    }
}

/// Count of fallback lookups deferred so far on this thread: a glyph
/// rasterized while it changed must be redrawn after
/// [`resolve_deferred_fallbacks`].
pub(super) fn deferred_fallbacks() -> u32 {
    DEFERRED_LOOKUPS.with(Cell::get)
}

/// Match the fallback fonts for every deferred codepoint (CoreText's cascade,
/// which may hit the disk or the font server): call it without any grid lock held.
pub(crate) fn resolve_deferred_fallbacks() {
    let mut faces = FALLBACK_FACES.lock();
    if faces.has_pending() {
        faces.resolve_pending();
    }
}

/// Rasterize `text` (one emoji, possibly a ZWJ / flag / skin tone sequence)
/// from the color emoji font into `buf`, a zeroed `w × h` premultiplied RGBA
/// canvas, scaled to fit and centered.
pub(super) fn rasterize_color(buf: &mut [u8], w: u32, h: u32, px: f32, text: &str) -> bool {
    coretext_line(buf, w, h, px, text, None)
}

/// A grapheme cluster as text (an Indic conjunct, a base with marks) through
/// CoreText's shaping and font cascade into a `w × h` coverage canvas, on the
/// baseline; for clusters the primary font cannot shape.
pub(super) fn rasterize_text_cluster(buf: &mut [u8], w: u32, h: u32, baseline: i32, px: f32, text: &str) -> bool {
    coretext_line(buf, w, h, px, text, Some(baseline))
}

/// What a [`CtLine`] was typeset for: the text, the canvas, the size, and
/// the baseline (`None` for a color emoji, scaled to fit and centered).
struct LineKey {
    text: Box<str>,
    w: u32,
    h: u32,
    px: u32,
    baseline: Option<i32>,
}

impl LineKey {
    fn is(&self, text: &str, w: u32, h: u32, px: f32, baseline: Option<i32>) -> bool {
        (self.w, self.h, self.px, self.baseline) == (w, h, px.to_bits(), baseline) && &*self.text == text
    }
}

/// A retained `CTLineRef`, released on drop.
struct CtLine(*const c_void);

// SAFETY: Core Text layout objects such as `CTLine` must be used by one
// thread at a time. A line is drawn by the thread that typeset it before it
// is shared, and afterwards drawn and released only while `TYPESET_LINES`
// is held. Not `Sync`: no `&CtLine` leaves that lock.
unsafe impl Send for CtLine {}

impl Drop for CtLine {
    fn drop(&mut self) {
        // SAFETY: `CtLine` owns one retain on a non-null line.
        unsafe { CFRelease(self.0) };
    }
}

/// Lines kept, replaced round-robin: they spare a later miss of the same
/// glyph (another window at that size, a glyph the atlas evicted) a blank
/// frame. Correctness never depends on a line staying: the redraw that
/// follows a deferral typesets its line itself (see [`unlocked`]).
const LINES: usize = 256;

/// Lines typeset outside the grid lock (`None` when CoreText typeset nothing).
struct Lines {
    typeset: Vec<(LineKey, Option<CtLine>)>,
    next: usize,
}

static TYPESET_LINES: Mutex<Lines> = Mutex::new(Lines { typeset: Vec::new(), next: 0 });

impl Lines {
    fn find(&self, text: &str, w: u32, h: u32, px: f32, baseline: Option<i32>) -> Option<&Option<CtLine>> {
        self.typeset.iter().find(|(k, _)| k.is(text, w, h, px, baseline)).map(|(_, line)| line)
    }

    fn insert(&mut self, key: LineKey, line: Option<CtLine>) {
        if self.typeset.len() < LINES {
            self.typeset.push((key, line));
        } else {
            self.typeset[self.next] = (key, line);
            self.next = (self.next + 1) % LINES;
        }
    }
}

thread_local! {
    /// Set by [`unlocked`]: this thread holds no grid lock, so a line missing
    /// from the cache is typeset on the spot.
    static GRID_UNLOCKED: Cell<bool> = const { Cell::new(false) };
}

/// Run `f`, a redraw of deferred glyphs, knowing no grid lock is held: the
/// CoreText lines it misses are typeset on the spot rather than deferred
/// again, so a deferred glyph is redrawn by the first resolution whatever
/// the other windows put in the shared cache meanwhile.
pub(super) fn unlocked<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            GRID_UNLOCKED.with(|u| u.set(self.0));
        }
    }
    let _restore = Restore(GRID_UNLOCKED.with(|u| u.replace(true)));
    f()
}

/// Release the typeset lines, so none outlives the last window.
pub(super) fn release_typeset_lines() {
    let lines = {
        let mut cache = TYPESET_LINES.lock();
        cache.next = 0;
        std::mem::take(&mut cache.typeset)
    };
    // Released outside the lock: no line is shared any more.
    drop(lines);
}

/// Draw `text` from its typeset line into `buf`, a zeroed canvas. Under the
/// grid lock a line not typeset yet draws nothing and counts as deferred
/// (see [`deferred_fallbacks`]), as CoreText may load fonts to typeset it;
/// the atlas redraws the glyph within [`unlocked`], which typesets it.
fn coretext_line(buf: &mut [u8], w: u32, h: u32, px: f32, text: &str, baseline: Option<i32>) -> bool {
    let lines = TYPESET_LINES.lock();
    match lines.find(text, w, h, px, baseline) {
        // SAFETY: a live line, drawn while the lock is held.
        Some(Some(line)) => unsafe { draw_line(line.0, buf, w, h, baseline) },
        Some(None) => return false,
        None if !GRID_UNLOCKED.with(Cell::get) => {
            DEFERRED_LOOKUPS.with(|n| n.set(n.get().wrapping_add(1)));
            return false;
        }
        None => {
            drop(lines);
            let key = LineKey { text: text.into(), w, h, px: px.to_bits(), baseline };
            let line = typeset_line(&key);
            if let Some(line) = &line {
                // SAFETY: a live line no other thread has seen yet.
                unsafe { draw_line(line.0, buf, w, h, baseline) };
            }
            TYPESET_LINES.lock().insert(key, line);
        }
    }
    match baseline {
        None => buf.as_chunks::<4>().0.iter().any(|p| p[3] != 0),
        Some(_) => buf.iter().any(|&v| v != 0),
    }
}

const GLYPH_PATH_BOUNDS: usize = 1 << 3;

/// The line `key` draws: typeset at its size, then smaller when it does not fit.
fn typeset_line(key: &LineKey) -> Option<CtLine> {
    let (w, h, px, baseline) = (key.w, key.h, f32::from_bits(key.px), key.baseline);
    let units: Vec<u16> = key.text.encode_utf16().collect();
    let is_emoji_font = baseline.is_none();
    unsafe {
        let cf_text = CFStringCreateWithCharacters(ptr::null(), units.as_ptr(), units.len() as isize);
        let line_at = |size: f64| -> *const c_void {
            let font = cached_ct_base_font(is_emoji_font, size);
            if font.is_null() {
                return ptr::null();
            }
            let keys = [kCTFontAttributeName, kCTForegroundColorFromContextAttributeName];
            let values = [font, kCFBooleanTrue];
            let attrs = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1 + baseline.is_some() as isize,
                &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
            );
            CFRelease(font);
            if attrs.is_null() {
                return ptr::null();
            }
            let attributed = CFAttributedStringCreate(ptr::null(), cf_text, attrs);
            CFRelease(attrs);
            if attributed.is_null() {
                return ptr::null();
            }
            #[cfg(test)]
            LINES_TYPESET.with(|n| n.set(n.get() + 1));
            let line = CTLineCreateWithAttributedString(attributed);
            CFRelease(attributed);
            line
        };
        let mut line = if cf_text.is_null() { ptr::null() } else { line_at(px as f64) };
        if !line.is_null() {
            let b = CTLineGetBoundsWithOptions(line, GLYPH_PATH_BOUNDS);
            let scale = match baseline {
                None => (w as f64 / b.size.width.max(1.0)).min(h as f64 / b.size.height.max(1.0)) * 0.95,
                Some(_) => w as f64 / b.size.width.max(1.0),
            };
            if scale < 1.0 {
                let smaller = line_at(px as f64 * scale);
                if !smaller.is_null() {
                    CFRelease(line);
                    line = smaller;
                }
            }
        }
        if !cf_text.is_null() {
            CFRelease(cf_text);
        }
        if line.is_null() { None } else { Some(CtLine(line)) }
    }
}

/// Draw a typeset `line` into `buf`, a zeroed `w × h` canvas: premultiplied
/// RGBA and centered for an emoji (`baseline` `None`), else coverage on the
/// baseline. Its fonts are already resolved: no font lookup.
unsafe fn draw_line(line: *const c_void, buf: &mut [u8], w: u32, h: u32, baseline: Option<i32>) {
    const PREMULTIPLIED_LAST: u32 = 1;
    unsafe {
        let b = CTLineGetBoundsWithOptions(line, GLYPH_PATH_BOUNDS);
        let (cs, bpp, info) = match baseline {
            None => (CGColorSpaceCreateDeviceRGB(), 4, PREMULTIPLIED_LAST),
            Some(_) => (CGColorSpaceCreateDeviceGray(), 1, 0),
        };
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr() as *mut c_void, w as usize, h as usize, 8, w as usize * bpp, cs, info);
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return;
        }
        CGContextSetGrayFillColor(ctx, 1.0, 1.0);
        let x = (w as f64 - b.size.width) / 2.0 - b.origin.x;
        let y = match baseline {
            None => (h as f64 - b.size.height) / 2.0 - b.origin.y,
            Some(base) => (h as i32 - base) as f64,
        };
        CGContextSetTextPosition(ctx, x, y);
        CTLineDraw(line, ctx);
        CGContextRelease(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        deferred_fallbacks, macos_coretext_rasterize, rasterize_color, rasterize_text_cluster, release_typeset_lines,
        resolve_deferred_fallbacks, unlocked, FALLBACK_FACES, FONTS_BY_NAME, FONT_MATCHES, LINES_TYPESET,
        CLUSTERS_DRAWN, RUNS_TYPESET,
    };
    use crate::render::atlas::fallback::Lookup;

    /// Matches of this test's codepoints on this thread: a resolution here
    /// also matches whatever a test not holding `TEST_GPU` queued meanwhile.
    fn font_matches() -> usize {
        FONT_MATCHES.with(|m| m.borrow().iter().filter(|&&ch| [THAI_KO_KAI, ETHIOPIC_HA].contains(&ch)).count())
    }

    // Codepoints no other test draws and Menlo lacks. The call records are per
    // thread. Every test that calls `resolve_deferred_fallbacks` (directly or
    // through `Atlas::resolve_deferred`) holds `TEST_GPU`, as this one does,
    // so no other thread resolves them meanwhile.
    const THAI_KO_KAI: char = '\u{0E01}';
    const ETHIOPIC_HA: char = '\u{1200}';
    const CHEROKEE_A: char = '\u{13A0}';

    #[test]
    fn fallback_fonts_are_matched_only_outside_the_grid_lock() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let mut buf = vec![0u8; 16 * 32];
        let before = font_matches();
        for ch in [THAI_KO_KAI, ETHIOPIC_HA] {
            let deferred = deferred_fallbacks();
            // What the renderer calls under the grid lock: memory only.
            let drawn = macos_coretext_rasterize(&mut buf, 16, 32, 24, 28.0, ch);
            assert_eq!(font_matches(), before, "no CTFontCreateForString while the grid lock may be held");
            assert!(!drawn, "nothing drawn before resolution");
            assert!(deferred_fallbacks() != deferred, "the atlas learns the glyph must be redrawn");
        }
        resolve_deferred_fallbacks();
        assert_eq!(font_matches(), before + 2, "each codepoint matched once, after the lock");
        for ch in [THAI_KO_KAI, ETHIOPIC_HA] {
            buf.fill(0);
            assert!(macos_coretext_rasterize(&mut buf, 16, 32, 24, 28.0, ch), "drawn from the resolved face");
            assert!(buf.iter().any(|&v| v != 0));
        }
        resolve_deferred_fallbacks();
        assert_eq!(font_matches(), before + 2, "repeat misses hit memory");
        let allocations = crate::test_alloc::allocations(|| {
            for _ in 0..64 {
                assert!(matches!(FALLBACK_FACES.lock().lookup(THAI_KO_KAI), Lookup::Face(_)));
            }
        });
        assert_eq!(allocations, 0, "a resolved lookup allocates nothing");
    }

    /// CoreText calls that may load a font (from the disk or the font server)
    /// made on this thread: lines typeset, base fonts created by name.
    fn font_loading_calls() -> (u32, u32) {
        (LINES_TYPESET.with(std::cell::Cell::get), FONTS_BY_NAME.with(std::cell::Cell::get))
    }

    /// A color emoji and a grapheme cluster are typeset by CoreText (its own
    /// font cascade, and the base font at a new size) only outside the grid
    /// lock: under it they draw blank and defer; the redraw outside it
    /// typesets them, and later draws under the lock reuse those lines.
    #[test]
    fn coretext_lines_are_typeset_only_outside_the_grid_lock() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        // Every test that typesets lines holds `TEST_GPU`: none is cached now.
        release_typeset_lines();
        let px = 27.25;
        let (cw, h, baseline) = (18u32, 34u32, 26);
        let draw = |color: &mut Vec<u8>, mono: &mut Vec<u8>| {
            color.fill(0);
            mono.fill(0);
            (
                rasterize_color(color, 2 * cw, h, px, "😀"),
                rasterize_text_cluster(mono, cw, h, baseline, px, "\u{0915}\u{093F}"),
            )
        };
        let mut color = vec![0u8; (2 * cw * h * 4) as usize];
        let mut mono = vec![0u8; (cw * h) as usize];
        let before = font_loading_calls();
        let deferred = deferred_fallbacks();
        // What the atlas calls under the grid lock: memory only.
        let drawn = draw(&mut color, &mut mono);
        assert_eq!(font_loading_calls(), before, "no CTLine typeset nor CTFontCreateWithName while the grid lock may be held");
        assert_eq!(drawn, (false, false), "nothing drawn before resolution");
        assert!(deferred_fallbacks() != deferred, "the atlas learns the glyphs must be redrawn");

        // The atlas's redraw, with no grid lock held.
        let deferred = deferred_fallbacks();
        assert_eq!(unlocked(|| draw(&mut color, &mut mono)), (true, true), "typeset and drawn on the spot");
        assert_eq!(deferred_fallbacks(), deferred, "not deferred again");
        let typeset = font_loading_calls();
        assert!(typeset.0 > before.0, "typeset outside the lock");
        assert!(color.as_chunks::<4>().0.iter().any(|p| p[3] > 200 && (p[0] as i32 - p[2] as i32).abs() > 60), "in color");
        assert!(mono.iter().any(|&v| v != 0));
        assert_eq!(draw(&mut color, &mut mono), (true, true), "under the lock, drawn from the typeset lines");
        assert_eq!(font_loading_calls(), typeset, "repeat draws hit memory");
        let allocations = crate::test_alloc::allocations(|| {
            for _ in 0..16 {
                assert_eq!(draw(&mut color, &mut mono), (true, true));
            }
        });
        assert_eq!(allocations, 0, "drawing from a typeset line allocates nothing");
    }

    /// A ligature run with a character the primary font lacks is left
    /// unshaped: CoreText would typeset it with a font from its cascade (a
    /// font lookup, which may hit the disk) while the grid lock is held.
    #[test]
    fn ascii_runs_the_primary_font_lacks_are_not_typeset() {
        let cells = |s: &str| -> Vec<crate::terminal::grid::Cell> {
            s.chars().map(|c| crate::terminal::grid::Cell { codepoint: c as u32, fg: 0, bg: 0 }).collect()
        };
        let typeset = || RUNS_TYPESET.with(std::cell::Cell::get);
        let run = cells("=>!=");
        let mut out = Vec::new();
        // No printable ASCII: CoreText takes all of it from its cascade.
        let braille = super::parse_font("/System/Library/Fonts/Apple Braille.ttf", 0, false).expect("Apple Braille");
        let before = typeset();
        assert!(!braille.shape_ascii_run(27.25, &run, &mut Vec::new(), &mut out), "left unshaped");
        assert!(out.is_empty());
        assert_eq!(typeset(), before, "no CTLine typeset with a cascade font");

        let menlo = super::parse_font("/System/Library/Fonts/Menlo.ttc", 0, false).expect("Menlo");
        assert!(menlo.shape_ascii_run(27.25, &run, &mut Vec::new(), &mut out), "a run the primary covers is shaped");
        assert_eq!(out.len(), run.len());
        assert_eq!(typeset(), before + 1);
    }

    /// The first CTLine typeset and drawn in a process costs ~0.3-0.7 ms, so
    /// `Atlas::new`, which holds no grid lock, pays it for the rows built under
    /// the lock. The count is per thread, so this shows the warm-up ran, not
    /// that it was the process's first.
    #[test]
    fn a_new_atlas_typesets_a_line_before_any_row_is_built() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        let typeset = RUNS_TYPESET.with(std::cell::Cell::get);
        let drawn = CLUSTERS_DRAWN.with(std::cell::Cell::get);
        let _atlas = crate::render::atlas::Atlas::new(&device, &queue, crate::render::atlas::load_font(&[]), 16.0);
        assert!(RUNS_TYPESET.with(std::cell::Cell::get) > typeset, "Atlas::new typeset a warm-up line");
        assert!(CLUSTERS_DRAWN.with(std::cell::Cell::get) > drawn, "Atlas::new drew a warm-up cluster line");
    }

    /// A primary font without `=` or `>` (Keyboard.ttf has neither) must still
    /// warm both halves: a fixed `=>` would be skipped by the coverage check in
    /// `shape_ascii_run` and by `rasterize_cluster_primary`, leaving the first
    /// CTLine to be paid under the grid lock.
    #[test]
    fn the_warm_up_uses_characters_the_primary_font_has() {
        let font = super::parse_font("/System/Library/Fonts/Keyboard.ttf", 0, false).expect("Keyboard");
        assert_eq!((font.lookup_glyph_index('='), font.lookup_glyph_index('>')), (0, 0), "premise: lacks '=' and '>'");
        let bytes = font.warm_up_text().expect("Keyboard has printable ASCII glyphs");
        assert!(bytes.iter().all(|&b| font.lookup_glyph_index(char::from(b)) != 0), "{bytes:?} are all covered");
        let typeset = RUNS_TYPESET.with(std::cell::Cell::get);
        let drawn = CLUSTERS_DRAWN.with(std::cell::Cell::get);
        font.warm_line_typesetting(16.0);
        assert!(RUNS_TYPESET.with(std::cell::Cell::get) > typeset, "a ligature line was typeset");
        assert!(CLUSTERS_DRAWN.with(std::cell::Cell::get) > drawn, "a cluster line was drawn");
    }

    /// When the primary font covers both `=` and `>`, the warm-up text is the
    /// `=>` ligature pair. Only the chosen text is checked, not shaping.
    #[test]
    fn the_warm_up_prefers_a_ligature_pair_the_primary_font_covers() {
        let menlo = super::parse_font("/System/Library/Fonts/Menlo.ttc", 0, false).expect("Menlo");
        assert_eq!(menlo.warm_up_text(), Some(*b"=>"));
    }

    /// A font with fewer than two printable ASCII glyphs never shapes a run, so
    /// there is nothing to warm.
    #[test]
    fn the_warm_up_is_skipped_for_a_font_without_ascii() {
        let braille = super::parse_font("/System/Library/Fonts/Apple Braille.ttf", 0, false).expect("Apple Braille");
        assert_eq!(braille.warm_up_text(), None);
        let typeset = RUNS_TYPESET.with(std::cell::Cell::get);
        let drawn = CLUSTERS_DRAWN.with(std::cell::Cell::get);
        braille.warm_line_typesetting(16.0);
        assert_eq!(RUNS_TYPESET.with(std::cell::Cell::get), typeset);
        assert_eq!(CLUSTERS_DRAWN.with(std::cell::Cell::get), drawn);
    }

    /// The atlas compares the count around a rasterization on its own thread,
    /// so a lookup deferred meanwhile on another thread must not change it, or
    /// the glyph being drawn is recorded as deferred for nothing.
    #[test]
    fn a_lookup_deferred_on_another_thread_is_not_counted_on_this_one() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let before = deferred_fallbacks();
        std::thread::spawn(|| {
            let deferred = deferred_fallbacks();
            let mut buf = vec![0u8; 16 * 32];
            assert!(!macos_coretext_rasterize(&mut buf, 16, 32, 24, 28.0, CHEROKEE_A));
            assert!(deferred_fallbacks() != deferred, "counted on the thread that deferred it");
        })
        .join()
        .unwrap();
        assert_eq!(deferred_fallbacks(), before, "not counted on this thread");
        // Leave nothing queued for the exact counts of the other tests.
        resolve_deferred_fallbacks();
    }
}

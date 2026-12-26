//! Glyph rasterization into atlas slots: primary font + fallbacks, synthetic
//! bold / italic, shaped ligature pieces, clusters, wide and color glyphs, and
//! the texture uploads. Sprites, CoreText / FreeType and color emoji are called
//! from here.

use std::sync::atomic::Ordering;

use super::sprites::{draw_builtin_sprite, draw_nerd_icon_fallback};
use super::system::{macos_coretext_rasterize, rasterize_color, rasterize_text_cluster};
use super::{
    is_emoji, is_emoji_text, Atlas, GlyphStyle, CLUSTER_KEY, CODEPOINT_MASK, GLYPH_PIECE, SHAPED_BLANK, STYLE_BOLD,
    STYLE_ITALIC, THICKEN, WIDE_LEFT, WIDE_RIGHT,
};

impl Atlas {
    /// Rasterize a glyph piece (see [`GLYPH_PIECE`]) into `buf`.
    fn rasterize_piece(&mut self, buf: &mut [u8], key: u32) {
        let Some(&p) = self.shaper.pieces.get(((key >> 5) & 0x3F_FFFF) as usize) else { return };
        let k = (key & 31) as usize;
        let (cw, ch) = (self.cell_w as usize, self.cell_h as usize);
        let w = cw * p.span as usize;
        let mut canvas = vec![0u8; w * ch];
        let pen_x = (p.origin as usize * cw) as f32;
        self.fonts.primary.draw_indexed_glyph(&mut canvas, w, ch, pen_x, self.baseline, self.px, p.gid);
        self.style_glyph(&mut canvas, w, GlyphStyle { bold: p.bold, italic: p.italic });
        for y in 0..ch {
            buf[y * cw..(y + 1) * cw].copy_from_slice(&canvas[y * w + k * cw..y * w + (k + 1) * cw]);
        }
        // Inside the glyph the neighbour cell is its next piece: only the
        // outer pieces reach beyond it.
        self.spilled = p.italic && self.collect_spill(w, k == 0, k + 1 == p.span as usize);
    }

    /// Rasterize a double-width (`2 * cell_w`) glyph or cluster once into either
    /// `wide_rgba` (returning `true` for color emoji) or `wide_r8` (returning `false`).
    pub(super) fn rasterize_wide(&mut self, base_key: u32, wide_r8: &mut [u8], wide_rgba: &mut [u8]) -> bool {
        self.spilled = false;
        let mut cp = base_key & CODEPOINT_MASK;
        let cluster = if base_key & CLUSTER_KEY != 0 { self.clusters.get(cp as usize).cloned() } else { None };
        if cluster.is_none() && (0x1F1E6..=0x1F1FF).contains(&cp) {
            cp = 'A' as u32 + (cp - 0x1F1E6);
        }
        let emoji = cluster.as_deref().map_or(is_emoji(cp), is_emoji_text);
        if emoji {
            let mut units = [0u8; 4];
            let text = match cluster.as_deref() {
                Some(t) => t,
                None => char::from_u32(cp).unwrap_or(' ').encode_utf8(&mut units),
            };
            match color_emoji(wide_rgba, 2 * self.cell_w, self.cell_h, self.px, text) {
                Emoji::Drawn => return true,
                // Blank until the redraw (`wide_r8` is zeroed by the caller).
                Emoji::Deferred => return false,
                Emoji::Missing => {}
            }
        }
        let style = GlyphStyle { bold: base_key & STYLE_BOLD != 0, italic: base_key & STYLE_ITALIC != 0 };
        match cluster.as_deref() {
            Some(text) => self.rasterize_cluster_into(wide_r8, 2 * self.cell_w, text),
            None => self.rasterize_into(wide_r8, 2 * self.cell_w, cp),
        }
        self.style_glyph(wide_r8, 2 * self.cell_w as usize, style);
        self.spilled = style.italic;
        false
    }

    /// Rasterize `key` into `scratch`, or into `color_scratch` (returning true)
    /// for a color emoji.
    pub(super) fn rasterize(&mut self, key: u32) -> bool {
        self.spilled = false;
        if key & GLYPH_PIECE != 0 && key != SHAPED_BLANK {
            let mut buf = std::mem::take(&mut self.scratch);
            buf.fill(0);
            self.rasterize_piece(&mut buf, key);
            self.scratch = buf;
            return false;
        }
        let half = key & (WIDE_LEFT | WIDE_RIGHT);
        let mut cp = key & CODEPOINT_MASK;
        let cluster = if key & CLUSTER_KEY != 0 { self.clusters.get(cp as usize).cloned() } else { None };
        // A lone regional indicator (a flag half the shell's line editor
        // prints on its own) has no emoji glyph: show its letter.
        if cluster.is_none() && (0x1F1E6..=0x1F1FF).contains(&cp) {
            cp = 'A' as u32 + (cp - 0x1F1E6);
        }
        // Wide emoji come from the system's color emoji font when there is one.
        let emoji = cluster.as_deref().map_or(is_emoji(cp), is_emoji_text);
        // So does an emoji sequence squeezed into one cell (❤️ at a zsh prompt).
        if half == 0 && emoji && cluster.is_some() {
            let text = cluster.as_deref().unwrap_or_default();
            let mut buf = std::mem::take(&mut self.color_scratch);
            buf.fill(0);
            let drawn = color_emoji(&mut buf, self.cell_w, self.cell_h, self.px, text);
            self.color_scratch = buf;
            if drawn != Emoji::Missing {
                self.scratch.fill(0);
                return drawn == Emoji::Drawn;
            }
        }
        if half != 0 && emoji {
            let (cw, ch) = (self.cell_w as usize, self.cell_h as usize);
            let mut wide = vec![0u8; 2 * cw * ch * 4];
            let mut units = [0u8; 4];
            let text = match cluster.as_deref() {
                Some(t) => t,
                None => char::from_u32(cp).unwrap_or(' ').encode_utf8(&mut units),
            };
            let drawn = color_emoji(&mut wide, 2 * self.cell_w, self.cell_h, self.px, text);
            if drawn == Emoji::Deferred {
                self.scratch.fill(0);
                return false;
            }
            if drawn == Emoji::Drawn {
                let x0 = if half == WIDE_RIGHT { cw * 4 } else { 0 };
                for y in 0..ch {
                    let row = &wide[y * 2 * cw * 4 + x0..][..cw * 4];
                    self.color_scratch[y * cw * 4..(y + 1) * cw * 4].copy_from_slice(row);
                }
                self.scratch.fill(0);
                return true;
            }
        }
        let style = GlyphStyle { bold: key & STYLE_BOLD != 0, italic: key & STYLE_ITALIC != 0 };
        let mut buf = std::mem::take(&mut self.scratch);
        if half == 0 {
            buf.fill(0);
            match cluster.as_deref() {
                Some(text) => self.rasterize_cluster_into(&mut buf, self.cell_w, text),
                None => self.rasterize_into(&mut buf, self.cell_w, cp),
            }
            self.style_glyph(&mut buf, self.cell_w as usize, style);
            self.spilled = style.italic && self.collect_spill(self.cell_w as usize, true, true);
        } else {
            // Rasterize across two cells, then keep the requested half.
            let (cw, ch) = (self.cell_w as usize, self.cell_h as usize);
            let mut wide = vec![0u8; 2 * cw * ch];
            match cluster.as_deref() {
                Some(text) => self.rasterize_cluster_into(&mut wide, 2 * self.cell_w, text),
                None => self.rasterize_into(&mut wide, 2 * self.cell_w, cp),
            }
            self.style_glyph(&mut wide, 2 * cw, style);
            self.spilled = style.italic && self.collect_spill(2 * cw, half == WIDE_LEFT, half == WIDE_RIGHT);
            let x0 = if half == WIDE_RIGHT { cw } else { 0 };
            for y in 0..ch {
                buf[y * cw..(y + 1) * cw].copy_from_slice(&wide[y * 2 * cw + x0..y * 2 * cw + x0 + cw]);
            }
        }
        self.scratch = buf;
        false
    }

    /// Rasterize a grapheme cluster (base + marks) into a `w × cell_h` canvas:
    /// shaped with the primary font so marks are positioned, else system shaping,
    /// else its first character alone.
    fn rasterize_cluster_into(&self, buf: &mut [u8], w: u32, text: &str) {
        if self.fonts.primary.rasterize_cluster_primary(buf, w, self.cell_h, self.baseline, self.px, text) {
            return;
        }
        let deferred = super::deferred_fallbacks();
        // Blank, not its first character, while CoreText's line for it waits
        // for the resolution: the atlas redraws it then.
        if !rasterize_text_cluster(buf, w, self.cell_h, self.baseline, self.px, text)
            && super::deferred_fallbacks() == deferred
        {
            buf.fill(0);
            let first = text.chars().next().map_or(0, |c| c as u32);
            self.rasterize_into(buf, w, first);
        }
    }

    /// How far an italic glyph may reach into each neighbouring cell: half a
    /// cell, so that both sides fit in one slot.
    fn spill_margin(&self) -> usize {
        self.cell_w as usize / 2
    }

    /// [`Atlas::apply_style`] on the `w × cell_h` glyph in `buf`. An italic one
    /// is styled on `italic_canvas`, so that what the shear moves out of `buf`
    /// is kept for [`Atlas::collect_spill`].
    fn style_glyph(&mut self, buf: &mut [u8], w: usize, style: GlyphStyle) {
        if !style.italic {
            self.apply_style(buf, w, style);
            return;
        }
        let (m, h) = (self.spill_margin(), self.cell_h as usize);
        let wide = w + 2 * m;
        let mut canvas = std::mem::take(&mut self.italic_canvas);
        canvas.clear();
        canvas.resize(wide * h, 0);
        for y in 0..h {
            canvas[y * wide + m..][..w].copy_from_slice(&buf[y * w..][..w]);
        }
        self.apply_style(&mut canvas, wide, style);
        for y in 0..h {
            buf[y * w..][..w].copy_from_slice(&canvas[y * wide + m..][..w]);
        }
        self.italic_canvas = canvas;
    }

    /// Put what the italic glyph of width `w` just styled has left and / or
    /// right of its cells into `color_scratch`, one cell (see `slot_spill`).
    /// False, with nothing to upload, when there is no ink there.
    pub(super) fn collect_spill(&mut self, w: usize, left: bool, right: bool) -> bool {
        let (m, cw, h) = (self.spill_margin(), self.cell_w as usize, self.cell_h as usize);
        let wide = w + 2 * m;
        self.color_scratch.fill(0);
        let mut inked = false;
        for y in 0..h {
            let row = &self.italic_canvas[y * wide..][..wide];
            let out = &mut self.color_scratch[y * cw * 4..][..cw * 4];
            let sides = [(right, &row[m + w..], 0), (left, &row[..m], cw - m)];
            for (from, x0) in sides.into_iter().filter_map(|(on, from, x0)| on.then_some((from, x0))) {
                for (px, &v) in out[x0 * 4..].as_chunks_mut::<4>().0.iter_mut().zip(from) {
                    px.fill(v);
                    inked |= v != 0;
                }
            }
        }
        inked
    }

    /// Synthesize bold (horizontal dilation) and italic (shear around the baseline)
    /// on a `w × cell_h` coverage canvas, so any font works without bold/italic faces.
    fn apply_style(&self, buf: &mut [u8], w: usize, style: GlyphStyle) {
        let h = self.cell_h as usize;
        if style.italic {
            for y in 0..h {
                // ~12° slant: rows above the baseline move right, rows below move left.
                let shift = ((self.baseline - y as i32) as f32 * 0.21).round() as isize;
                let line = &mut buf[y * w..(y + 1) * w];
                let n = shift.unsigned_abs().min(w);
                if shift > 0 {
                    line.copy_within(..w - n, n);
                    line[..n].fill(0);
                } else {
                    line.copy_within(n.., 0);
                    line[w - n..].fill(0);
                }
            }
        }
        if style.bold {
            let stroke = ((self.px / 16.0).round() as usize).max(1);
            for y in 0..h {
                let line = &mut buf[y * w..(y + 1) * w];
                for x in (1..w).rev() {
                    let lo = x.saturating_sub(stroke);
                    let m = line[lo..x].iter().copied().max().unwrap_or(0);
                    line[x] = line[x].max(m);
                }
            }
        }
    }

    /// Rasterize `cp` into `buf`, a zeroed `cw × cell_h` canvas.
    fn rasterize_into(&self, buf: &mut [u8], cw: u32, cp: u32) {
        let Some(ch) = char::from_u32(cp) else { return };
        // Platform-neutral stand-in for a system fallback lookup that is not resolved yet.
        #[cfg(test)]
        if super::tests::DEFER_CP.with(std::cell::Cell::get) == Some(cp) {
            super::tests::DEFERRALS.with(|n| n.set(n.get() + 1));
            return;
        }

        // 1. Ghostty-style built-in cell-exact sprite glyphs:
        //    Powerline, Box Drawing, Block Elements, Geometric triangles, Braille.
        if draw_builtin_sprite(buf, cw, self.cell_h, cp) {
            return;
        }

        // 2. Primary font (only if the font actually contains a glyph for `ch`).
        if self.fonts.primary.lookup_glyph_index(ch) != 0 {
            self.fonts.primary.rasterize_char(
                buf,
                cw as i32,
                self.cell_h as i32,
                self.baseline,
                self.px,
                ch,
                false,
            );
            return;
        }

        // 3. Fallback fonts (e.g., Symbols Nerd Font or user/system symbol fonts).
        for fb in &self.fonts.fallbacks {
            if fb.lookup_glyph_index(ch) != 0 {
                fb.rasterize_char(
                    buf,
                    cw as i32,
                    self.cell_h as i32,
                    self.baseline,
                    self.px,
                    ch,
                    true,
                );
                return;
            }
        }

        // 4. Built-in Nerd Font PUA icon fallbacks when no Nerd Font is installed.
        if draw_nerd_icon_fallback(buf, cw, self.cell_h, cp) {
            return;
        }

        // 5. System font cascade (CoreText on macOS, Fontconfig on Linux).
        // Skip Private Use Area codepoints (0xE000..=0xF8FF, 0xF0000..=0x10FFFF) because
        // system fonts do not map Nerd Font PUA glyphs and searching the cascade list
        // for unmapped PUA characters takes ~50ms on first encounter.
        if !(0xE000..=0xF8FF).contains(&cp) && cp < 0xF0000 {
            macos_coretext_rasterize(buf, cw, self.cell_h, self.baseline, self.px, ch);
        }
    }

    pub(super) fn upload_color(&mut self, queue: &crate::render::backend::Queue, slot: u16) {
        self.ensure_color_texture();
        let s = slot as u32;
        let x = (s % self.slots_per_row) * self.cell_w;
        let y = (s / self.slots_per_row) * self.cell_h;
        self.color_texture.write_rect(
            queue,
            x,
            y,
            self.cell_w,
            self.cell_h,
            &self.color_scratch,
            4 * self.cell_w,
        );
    }

    pub(super) fn upload(&self, queue: &crate::render::backend::Queue, slot: u16) {
        let s = slot as u32;
        let x = (s % self.slots_per_row) * self.cell_w;
        let y = (s / self.slots_per_row) * self.cell_h;
        self.texture.write_rect(
            queue,
            x,
            y,
            self.cell_w,
            self.cell_h,
            &self.scratch,
            self.cell_w,
        );
    }
}

/// What [`color_emoji`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Emoji {
    /// A color glyph is in the buffer.
    Drawn,
    /// The emoji font is not open yet (Linux opens it outside the grid lock):
    /// nothing drawn. The caller draws a blank mono glyph rather than its text
    /// glyph, which would queue a system fallback lookup for nothing, and the
    /// atlas redraws it once the font is resolved.
    Deferred,
    /// No color glyph for it: draw its text glyph.
    Missing,
}

/// [`rasterize_color`], telling a deferred emoji font apart from a missing
/// glyph by the deferred-lookup count.
fn color_emoji(buf: &mut [u8], w: u32, h: u32, px: f32, text: &str) -> Emoji {
    let deferred = super::deferred_fallbacks();
    #[cfg(test)]
    if let Some(standin) = super::tests::EMOJI_FONT_STANDIN.with(std::cell::Cell::get) {
        match standin {
            Emoji::Drawn => buf.fill(255),
            Emoji::Deferred => super::tests::DEFERRALS.with(|n| n.set(n.get() + 1)),
            Emoji::Missing => {}
        }
        return standin;
    }
    if rasterize_color(buf, w, h, px, text) {
        Emoji::Drawn
    } else if super::deferred_fallbacks() != deferred {
        // Also when another thread deferred a lookup meanwhile: the key is
        // then recorded and redrawn all the same, so a blank glyph heals.
        Emoji::Deferred
    } else {
        Emoji::Missing
    }
}

/// Slight gamma/stem darkening for grayscale coverage so Retina stems match
/// Ghostty/CoreText weight while keeping 0 -> 0 and 255 -> 255 exact.
#[path = "stem_tables.rs"]
mod stem_tables;

#[inline]
pub(super) fn stem_boost(v: u8) -> u8 {
    let table = if THICKEN.load(Ordering::Relaxed) { &stem_tables::THICK } else { &stem_tables::NORMAL };
    table[v as usize]
}

#[cfg(test)]
#[test]
fn stem_tables_equal_original_f32_formula() {
    for (table, gamma) in [(&stem_tables::NORMAL, 0.78f32), (&stem_tables::THICK, 0.55f32)] {
        for (v, &actual) in table.iter().enumerate() {
            let expected = ((v as f32 / 255.0).powf(gamma) * 255.0 + 0.5) as u8;
            assert_eq!(actual, expected, "gamma={gamma} input={v}");
        }
    }
}

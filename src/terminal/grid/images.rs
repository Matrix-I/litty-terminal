//! Inline images: Kitty graphics APC dispatch, Sixel completion, placements,
//! Unicode placeholders (virtual placements) and per-frame visible draws.
//! Decoding and frame composition run off the grid lock (`ImageJob::decode`, see `pty::feed_output`).

use super::*;
use super::colors::palette_with;

/// A single image operation, completed by the PTY reader before parsing more
/// bytes. No grid reference is retained while decoding.
pub(crate) enum ImageJob {
    Sixel(Vec<u8>, bool),
    Kitty(crate::terminal::graphics::KittyJob),
}

pub(crate) enum ImageCompletion {
    Sixel(Option<(u32, u32, std::sync::Arc<[u8]>)>),
    Kitty(crate::terminal::graphics::KittyCommand, crate::terminal::graphics::KittyResult),
}

impl ImageJob {
    pub(crate) fn decode(self) -> ImageCompletion {
        match self {
            Self::Sixel(data, transparent) => ImageCompletion::Sixel(
                crate::terminal::graphics::decode_sixel(&data, transparent).map(|(w, h, rgba)| (w, h, rgba.into())),
            ),
            Self::Kitty(job) => {
                let (cmd, result) = job.run();
                ImageCompletion::Kitty(cmd, result)
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Palette colors compared with a placeholder's on this thread; tests bound it.
    pub(super) static COLORS_COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The image id a placeholder cell gives as its 24-bit text color, with the
/// high byte from its third diacritic.
fn placeholder_name(cell: &Cell) -> u32 {
    let msb = if (cell.codepoint >> 27) & 3 == 3 { (cell.codepoint >> 18) & 0xFF } else { 0 };
    cell.fg >> 8 | msb << 24
}

impl Grid {
    pub(super) fn apc_dispatch(&mut self) {
        let body = std::mem::take(&mut self.apc_buf);
        if let Some((cmd, payload)) = crate::terminal::graphics::parse_kitty(&body) {
            match self.graphics.prepare_kitty(cmd.clone(), payload, self.alt_active) {
                crate::terminal::graphics::KittyPreparation::Complete(outcome, reply) => self.apply_kitty(&cmd, outcome, reply),
                crate::terminal::graphics::KittyPreparation::Job(job) => self.queue_image(ImageJob::Kitty(job)),
            }
        }
        // Keep the buffer's capacity only for ordinary-sized chunks.
        self.apc_buf = if body.capacity() > 65536 { Vec::new() } else { body };
    }

    pub(super) fn queue_image(&mut self, job: ImageJob) {
        if self.defer_images {
            debug_assert!(self.image_job.is_none());
            self.image_job = Some(job);
        } else {
            self.complete_image(job.decode());
        }
    }

    pub(crate) fn complete_image(&mut self, result: ImageCompletion) {
        match result {
            ImageCompletion::Sixel(Some((w, h, rgba))) => {
                let id = self.graphics.insert(0, w, h, rgba);
                self.place_image(id, [0, 0, w, h], 0, 0, 0, 0, false, true);
            }
            ImageCompletion::Sixel(None) => {},
            ImageCompletion::Kitty(cmd, result) => {
                let (outcome, reply) = self.graphics.finish_kitty(cmd.clone(), result, self.alt_active);
                self.apply_kitty(&cmd, outcome, reply);
            }
        }
    }

    pub(super) fn apply_kitty(&mut self, cmd: &crate::terminal::graphics::KittyCommand, outcome: crate::terminal::graphics::KittyOutcome, reply: Option<String>) {
        if let crate::terminal::graphics::KittyOutcome::Place { id } = outcome {
            if cmd.unicode {
                self.place_virtual(id, cmd.cols, cmd.rows, cmd.z, cmd.placement_id);
            } else {
                self.place_image(id, [cmd.x, cmd.y, cmd.src_w, cmd.src_h], cmd.cols, cmd.rows, cmd.z, cmd.placement_id, cmd.no_cursor_move, false);
            }
        }
        if let Some(r) = reply {
            self.response.extend_from_slice(b"\x1b_G");
            self.response.extend_from_slice(r.as_bytes());
            self.response.extend_from_slice(b"\x1b\\");
        }
    }

    /// Show image `id` at the cursor. `src` is x, y, width, height in image
    /// pixels (0 = to the edge); `cols` / `rows` 0 = the image's own size in
    /// cells. Kitty moves the cursor to after the image's last column on its
    /// last row; Sixel (`sixel`) to the line below it, same column.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_image(&mut self, id: u32, src: [u32; 4], cols: u32, rows: u32, z: i32, placement_id: u32, no_move: bool, sixel: bool) {
        let Some(img) = self.graphics.image(id) else { return };
        let (iw, ih) = (img.width, img.height);
        let x = src[0].min(iw);
        let y = src[1].min(ih);
        let w = if src[2] == 0 { iw - x } else { src[2].min(iw - x) };
        let h = if src[3] == 0 { ih - y } else { src[3].min(ih - y) };
        if w == 0 || h == 0 {
            return;
        }
        let (cw, ch) = self.image_cell_px();
        let fit = cols > 0 || rows > 0;
        let cols = if cols > 0 { cols } else { w.div_ceil(cw) }.clamp(1, 1000) as usize;
        let rows = if rows > 0 { rows } else { h.div_ceil(ch) }.clamp(1, 1000) as usize;
        let start_col = self.cur.col;
        let line = self.lines_pushed + self.cur.row;
        self.graphics.place(crate::terminal::graphics::Placement {
            image_id: id,
            placement_id,
            line,
            col: start_col,
            cols,
            rows,
            src: [x, y, w, h],
            z,
            alt: self.alt_active,
            fit,
        });
        if !no_move {
            // Scrolling here keeps the image's absolute line right.
            let down = if sixel { rows } else { rows - 1 };
            for _ in 0..down {
                self.linefeed();
            }
            self.cur.col = if sixel { start_col } else { (start_col + cols).min(self.cols - 1) };
            self.wrap_pending = false;
        }
        self.graphics.prune(self.lines_pushed - self.history);
        self.all_dirty = true;
    }

    /// Cell size in px for image layout (a guess before the first resize reports it).
    pub(super) fn image_cell_px(&self) -> (u32, u32) {
        match self.cell_px {
            (0, _) | (_, 0) => (8, 16),
            (cw, ch) => (cw as u32, ch as u32),
        }
    }

    /// Kitty `U=1`: remember a virtual placement; placeholder cells show it.
    /// `cols` / `rows` 0 = the image's own size in cells.
    pub(super) fn place_virtual(&mut self, id: u32, cols: u32, rows: u32, z: i32, placement_id: u32) {
        let Some(img) = self.graphics.image(id) else { return };
        let (cw, ch) = self.image_cell_px();
        let cols = if cols > 0 { cols } else { img.width.div_ceil(cw) }.clamp(1, 1000) as usize;
        let rows = if rows > 0 { rows } else { img.height.div_ceil(ch) }.clamp(1, 1000) as usize;
        self.graphics.place_virtual(crate::terminal::graphics::VirtualPlacement {
            image_id: id,
            placement_id,
            cols,
            rows,
            z,
            alt: self.alt_active,
        });
        self.all_dirty = true;
    }

    /// Prune any virtual placements whose placeholder cells have been evicted
    /// from scrollback or overwritten, freeing any associated auto-id images.
    pub fn prune_dead_virtuals(&mut self) {
        if self.graphics.virtuals.is_empty() {
            return;
        }
        let names = self.placeholder_names();
        // Per name, the extras (which hold the placement id) it was seen with.
        let mut seen = vec![[false; 256]; names.len()];
        let mut last = None;
        let mut scan = |cells: &[Cell]| {
            #[cfg(test)]
            crate::test_cost::charge(cells.len());
            for cell in cells {
                if cell.codepoint & PH_FLAG == 0 || cell.fg & FG_SET == 0 {
                    continue;
                }
                let key = (placeholder_name(cell), cell.extra());
                if last.replace(key) != Some(key)
                    && let Ok(i) = names.binary_search_by_key(&key.0, |&(name, _)| name)
                {
                    seen[i][key.1 as usize] = true;
                }
            }
        };
        // Check valid main screen and scrollback rows
        for r in 0..(self.history + self.rows) {
            let start = (self.top + self.cap - self.history + r) % self.cap * self.cols;
            scan(&self.cells[start..start + self.cols]);
        }
        // Check alt screen if active
        scan(&self.alt);

        let mut referenced: Vec<(u32, u32)> = Vec::new();
        for (&(_, id), extras) in names.iter().zip(&seen) {
            let extras = (0..=u8::MAX).filter(|&e| extras[e as usize]);
            referenced.extend(extras.map(|e| (id, self.placeholder_placement(e))));
        }
        referenced.sort_unstable();
        let shows = |id: u32, pid: u32| referenced.binary_search(&(id, pid)).is_ok();
        self.graphics.virtuals.retain(|v| match v.placement_id {
            0 => referenced.get(referenced.partition_point(|&(id, _)| id < v.image_id)).is_some_and(|&(id, _)| id == v.image_id),
            pid => shows(v.image_id, pid) || shows(v.image_id, 0),
        });
        self.graphics.prune_dead_auto_ids();
    }

    /// What a placeholder cell can say (see [`placeholder_name`]) to show some
    /// virtual placement, with the image it then shows, sorted: the lookups of
    /// [`Self::placeholder_ids`] turned round, so that a scan over many cells
    /// does not repeat them.
    fn placeholder_names(&self) -> Vec<(u32, u32)> {
        let mut ids: Vec<u32> = self.graphics.virtuals.iter().map(|v| v.image_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut names: Vec<(u32, u32)> = ids.iter().map(|&id| (id, id)).collect();
        // An id in the palette's range can also be written as that color.
        let mut colors = [None; 256];
        for &id in ids.iter().filter(|&&id| id & 0xFF_FFFF <= 0xFF) {
            let index = id as u8;
            let color = *colors[index as usize].get_or_insert_with(|| {
                let rgb = palette_with(&self.palette_override, index);
                (rgb, self.palette_index(rgb) == Some(index))
            });
            let name = color.0 >> 8 | id & 0xFF00_0000;
            // A color stands for its first index, and only if no image has it as its id.
            if color.1 && ids.binary_search(&name).is_err() {
                names.push((name, id));
            }
        }
        names.sort_unstable();
        names
    }

    /// The placement id a placeholder cell with this extra names.
    fn placeholder_placement(&self, extra: u8) -> u32 {
        self.extra_at(extra).map_or(0, |e| e.underline_color >> 8)
    }

    /// Rows in view: a partial scroll shows part of one more. The frame timer
    /// and the drawing must agree on them.
    fn rows_in_view(&self) -> usize {
        self.rows + usize::from(self.scroll_fraction > 0.0)
    }

    /// When an animated image on this terminal next changes frame.
    pub fn next_image_frame(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        let top = if self.alt_active { self.lines_pushed } else { self.lines_pushed - self.display_offset };
        let placed = self.graphics.next_frame_at(now, top, self.rows_in_view(), self.alt_active);
        placed.into_iter().chain(self.next_placeholder_frame(now)).min()
    }

    /// The same for the images that the placeholder cells in view show. It is
    /// asked on every event loop pass, so it only reads the cells if some
    /// virtual placement is of a playing animation.
    fn next_placeholder_frame(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        if !self.graphics.virtuals.iter().any(|v| self.graphics.next_frame_of(v.image_id, now).is_some()) {
            return None;
        }
        // What `placeholder_ids` reads, so that neighbours of one image are
        // looked up once.
        let mut last = None;
        let mut next: Option<std::time::Instant> = None;
        for r in 0..self.rows_in_view() {
            for cell in self.display_row(r) {
                #[cfg(test)]
                crate::test_cost::charge(1);
                if cell.codepoint & PH_FLAG == 0 {
                    continue;
                }
                let msb = if (cell.codepoint >> 27) & 3 == 3 { (cell.codepoint >> 18) & 0xFF } else { 0 };
                let key = (cell.fg, msb, cell.extra());
                if last.replace(key) == Some(key) {
                    continue;
                }
                if let Some(at) = self.placeholder_ids(cell).and_then(|(id, _)| self.graphics.next_frame_of(id, now)) {
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
        }
        next
    }

    /// Images to draw on the visible screen (see [`crate::terminal::graphics::ImageDraw`]).
    pub fn visible_images(&self, out: &mut Vec<crate::terminal::graphics::ImageDraw>) {
        if !self.graphics.placements.is_empty() {
            let top = if self.alt_active { self.lines_pushed } else { self.lines_pushed - self.display_offset };
            self.graphics.visible(top, self.rows_in_view(), self.alt_active, std::time::Instant::now(), out);
        }
        if !self.graphics.virtuals.is_empty() {
            for r in 0..self.rows_in_view() {
                self.placeholder_images(r, out);
            }
        }
    }

    /// The image of a placeholder cell: `(image id, placement id)`. The id is
    /// the text color (24-bit, or a 256-color index) plus the high byte from
    /// the third diacritic; the placement id is the underline color.
    pub(super) fn placeholder_ids(&self, cell: &Cell) -> Option<(u32, u32)> {
        if cell.fg & FG_SET == 0 {
            return None;
        }
        let rgb = cell.fg & !0xFF;
        let msb = placeholder_name(cell) >> 24;
        let pid = self.placeholder_placement(cell.extra());
        let id = placeholder_name(cell);
        if self.graphics.virtual_for(id, pid).is_some() {
            return Some((id, pid));
        }
        let index = self.palette_index(rgb)? as u32;
        let id = index | msb << 24;
        self.graphics.virtual_for(id, pid).map(|_| (id, pid))
    }

    /// The first palette entry with color `rgb` (`0xRRGGBB00`).
    fn palette_index(&self, rgb: u32) -> Option<u8> {
        (0..=255u8).find(|&i| {
            #[cfg(test)]
            COLORS_COMPARED.set(COLORS_COMPARED.get() + 1);
            palette_with(&self.palette_override, i) == rgb
        })
    }

    /// Image pieces for the placeholder cells of visible row `r`. A cell
    /// without a column diacritic continues the one to its left, and one
    /// without any diacritics also keeps its row.
    pub(super) fn placeholder_images(&self, r: usize, out: &mut Vec<crate::terminal::graphics::ImageDraw>) {
        // Run in progress: (image id, placement id, image row, image column, screen column, length).
        let mut run: Option<(u32, u32, u32, u32, usize, usize)> = None;
        let mut prev: Option<(u32, u32, u32, u32)> = None;
        for (c, cell) in self.display_row(r).iter().enumerate() {
            let cp = cell.codepoint;
            let ids = if cp & PH_FLAG != 0 { self.placeholder_ids(cell) } else { None };
            let Some((id, pid)) = ids else {
                if let Some(done) = run.take() {
                    self.placeholder_draw(r, done, out);
                }
                prev = None;
                continue;
            };
            let follows = |p: &(u32, u32, u32, u32)| p.0 == id && p.1 == pid;
            let (row, col) = match (cp >> 27) & 3 {
                0 => prev.filter(follows).map_or((0, 0), |p| (p.2, p.3 + 1)),
                1 => {
                    let row = (cp >> 9) & 0x1FF;
                    (row, prev.filter(|p| follows(p) && p.2 == row).map_or(0, |p| p.3 + 1))
                }
                _ => ((cp >> 9) & 0x1FF, cp & 0x1FF),
            };
            prev = Some((id, pid, row, col));
            match &mut run {
                Some(cur) if cur.0 == id && cur.1 == pid && cur.2 == row && cur.3 + cur.5 as u32 == col => cur.5 += 1,
                _ => {
                    if let Some(done) = run.replace((id, pid, row, col, c, 1)) {
                        self.placeholder_draw(r, done, out);
                    }
                }
            }
        }
        if let Some(done) = run {
            self.placeholder_draw(r, done, out);
        }
    }

    /// Draw a run of placeholder cells: the part of the image (fitted into the
    /// placement's box, aspect ratio kept, centered) that the cells cover.
    pub(super) fn placeholder_draw(
        &self,
        r: usize,
        (id, pid, row, col, screen_col, len): (u32, u32, u32, u32, usize, usize),
        out: &mut Vec<crate::terminal::graphics::ImageDraw>,
    ) {
        let Some(vp) = self.graphics.virtual_for(id, pid) else { return };
        let Some(img) = self.graphics.image(id) else { return };
        let (key, rgba) = img.shown(std::time::Instant::now());
        let (cw, ch) = self.image_cell_px();
        let (cw, ch) = (cw as f32, ch as f32);
        let (iw, ih) = (img.width as f32, img.height as f32);
        let (bw, bh) = (vp.cols as f32 * cw, vp.rows as f32 * ch);
        let s = (bw / iw).min(bh / ih);
        let (ox, oy) = ((bw - iw * s) / 2.0, (bh - ih * s) / 2.0);
        // The run's rectangle in the box, clipped to the image.
        let (cx, cy) = (col as f32 * cw, row as f32 * ch);
        let x0 = cx.max(ox);
        let x1 = (cx + len as f32 * cw).min(ox + iw * s);
        let y0 = cy.max(oy);
        let y1 = (cy + ch).min(oy + ih * s);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        out.push(crate::terminal::graphics::ImageDraw {
            key,
            width: img.width,
            height: img.height,
            rgba: rgba.clone(),
            src: [(x0 - ox) / s, (y0 - oy) / s, (x1 - x0) / s, (y1 - y0) / s],
            row: r as isize,
            col: screen_col,
            cols: len,
            rows: 1,
            fit: true,
            z: vp.z,
            px: Some([x0 - cx, y0 - cy, x1 - x0, y1 - y0]),
        });
    }
}

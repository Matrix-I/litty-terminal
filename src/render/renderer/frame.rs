//! One frame: decide whether anything changed, rebuild dirty instance rows,
//! draw overlays, upload, and submit the cell / image / custom-shader passes.

use super::pane_row::{build_pane_row, PaneRowCtx};
use super::ui::{self, DirtyRows};
use super::{scrollbar_thumb, RenderPane, Renderer, TabBarView, Uniforms, Viewport, MAX_SHIFTED_TABS};
use crate::render::backend::{CommandEncoder, RenderPass, RenderPipelines, SurfaceFrame};
use crate::terminal::grid::Hyperlink;
use crate::render::HistoryView;
use crate::terminal::search::SearchBar;
use crate::render::image_layer::{Cover, Placed};
use crate::render::PaneRect;

/// Where the IME preedit goes: an open bar's query caret, else the shell cursor.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) struct PreeditAnchor {
    /// Frame cell `(col, row)` the composition starts at.
    pub(super) at: (usize, usize),
    /// Exclusive column bound for the composition.
    limit: usize,
    /// In the find box or history bar rather than the shell.
    pub(super) in_bar: bool,
}

/// The IME bar anchor at the start of a frame: the last drawn one while a bar
/// is open, so a frame that cannot draw (no swapchain image) leaves the IME
/// area on the bar instead of the shell cursor; `collect_overlays` replaces it.
fn bar_anchor_at_frame_start(prev: Option<(usize, usize)>, bar_open: bool) -> Option<(usize, usize)> {
    prev.filter(|_| bar_open)
}

/// History bar first (it draws over the find box), then the find box, then the
/// shell cursor; each bar is `(caret, limit)`.
pub(super) fn preedit_anchor(
    shell: Option<(usize, usize)>,
    history: Option<((usize, usize), usize)>,
    find: Option<((usize, usize), usize)>,
    cols: usize,
) -> Option<PreeditAnchor> {
    history
        .or(find)
        .map(|(at, limit)| PreeditAnchor { at, limit, in_bar: true })
        .or(shell.map(|at| PreeditAnchor { at, limit: cols, in_bar: false }))
}

/// The bar's caret as `(col, grid row)` for the IME candidate window; `None`
/// when the composition is at the shell cursor.
fn bar_anchor(anchor: Option<PreeditAnchor>, top_rows: usize) -> Option<(usize, usize)> {
    anchor
        .filter(|a| a.in_bar)
        .and_then(|a| Some((a.at.0, a.at.1.checked_sub(top_rows)?)))
}

/// Draws the composition at `anchor`; returns the cell after it, or `None` when
/// there is nothing to draw or no room for it.
pub(super) fn draw_preedit(
    cells: &mut ui::Cells,
    preedit: &str,
    anchor: Option<PreeditAnchor>,
    total_rows: usize,
    dirty: &mut DirtyRows,
) -> Option<(usize, usize)> {
    let a = anchor.filter(|a| !preedit.is_empty() && a.at.1 < total_rows && a.at.0 < a.limit)?;
    let (fg, bg) = ui::preedit::colours(a.in_bar);
    Some(ui::preedit::build(cells, preedit, a.at, a.limit, fg, bg, dirty))
}

/// Instance-buffer layout of one frame.
#[derive(Clone, Copy)]
struct FrameLayout {
    cols: usize,
    /// Instance rows taken by the top bands (title bar, tab strip).
    top_rows: usize,
    total_rows: usize,
    /// `cols * total_rows`: first instance after the window grid (extra bottom rows follow).
    grid_cells: usize,
    /// First scrollbar instance, after every pane's extra bottom row.
    scrollbar_start: usize,
    instance_count: usize,
    pane_count: usize,
}

/// What the active pane contributes to this frame, read under one short lock.
struct ActivePane {
    cursor: Option<(usize, usize)>,
    /// The cursor's cell even while the program hides it, where an IME
    /// composition goes; `None` when it is scrolled out of view.
    text_at: Option<(usize, usize)>,
    dirty: bool,
    defaults: (u32, u32),
    cursor_color: u32,
    progress: Option<(u8, u8)>,
    cursor_style: u32,
}

/// Per-frame inputs shared by the instance-building phases.
#[derive(Clone, Copy)]
struct FrameCtx<'a> {
    layout: FrameLayout,
    bands: usize,
    tab_bar: Option<TabBarView<'a>>,
    hovered_link: Option<(u64, &'a Hyperlink)>,
    /// Active pane's default fg / bg (OSC 10 / 11), sent to the shader.
    defaults: (u32, u32),
    active_rect: Option<PaneRect>,
}

/// Overlay state passed through from the caller.
#[derive(Clone, Copy)]
struct OverlayInputs<'a> {
    preedit: &'a str,
    search: &'a SearchBar,
    history_search: Option<HistoryView<'a>>,
    inspector: Option<&'a [String]>,
    /// Panes showing their size after a user resize.
    resize_labels: &'a [u64],
    /// Lines of the box of config problems; empty when it is closed.
    config_notice: &'a [String],
}

/// Whether an overlay is open that a fractional scroll offset would shift. The
/// box of config problems counts only when it is really drawn: in a window too
/// small for it, snapping every frame would block slow trackpad scrolling.
fn overlays_pin_scroll(search_open: bool, inspector: bool, notice_fits: bool) -> bool {
    search_open || inspector || notice_fits
}

/// Cell-based overlays stay fixed while open; drop any fractional scroll offset.
fn snap_fractional_scroll(panes: &[RenderPane]) {
        for pane in panes {
            let mut g = pane.grid.lock();
            if g.scroll_fraction > 0.0 { g.scroll_display(0); }
        }
}

impl Renderer {
    /// Returns whether a frame was drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn render_panes(
        &mut self,
        panes: &[RenderPane],
        tab_bar: Option<TabBarView<'_>>,
        hovered_link: Option<(u64, &Hyperlink)>,
        cursor_blink_on: bool,
        history_search: Option<HistoryView<'_>>,
        search: &SearchBar,
        preedit: &str,
        inspector: Option<&[String]>,
        resize_labels: &[u64],
        config_notice: &[String],
    ) -> bool {
        let capture_start = self.frame_capture.as_ref().map(|_| std::time::Instant::now());
        let is_search_open = history_search.is_some_and(|h| h.is_open) || search.is_open;
        // Set again by `collect_overlays` once this frame draws an open bar.
        self.ime_bar_anchor = bar_anchor_at_frame_start(self.ime_bar_anchor, is_search_open && !panes.is_empty());
        if panes.is_empty() {
            return false;
        }
        self.note_overlay_inputs(inspector.is_some(), preedit, hovered_link);
        // Overlays are redrawn every frame on top of the cells.
        // Cell-based overlays stay fixed while open; snap once when opening them.
        let bands = tab_bar.map_or(0, |view| view.bands());
        let notice_fits = self.config_notice_fits(config_notice, bands);
        if overlays_pin_scroll(is_search_open, inspector.is_some(), notice_fits) {
            snap_fractional_scroll(panes);
        }
        let layout = self.frame_layout(panes, bands);
        let active_pane = panes.iter().find(|p| p.is_active).unwrap_or(&panes[0]);
        let active = self.read_active_pane(active_pane, layout.top_rows);
        self.note_active_changes(&active, active_pane.id);
        self.note_composition_moved(active.text_at.filter(|_| !preedit.is_empty()));
        let effective_visible = active.cursor.is_some() && cursor_blink_on;

        // Fast check before acquiring a Metal/Vulkan swapchain drawable
        if !self.force_full
            && !is_search_open
            && !self.animate
            && !tab_bar.is_some_and(|view| view.dirty)
            && self.nothing_changed(panes, active_pane.id, &active, &layout, effective_visible)
        {
            return false;
        }

        let acquire_start = capture_start.map(|_| std::time::Instant::now());
        let Some(frame) = self.acquire_frame() else {
            // The tab bar's change flag was consumed by the caller; keep the rebuild pending.
            self.force_full |= tab_bar.is_some_and(|view| view.dirty);
            return false;
        };
        let acquire_ms = acquire_start.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);

        self.ensure_buffers(layout.instance_count, panes.len());
        self.atlas.begin_frame();
        // Something changed: glyphs left out of any row may fit now.
        self.force_full |= self.atlas.is_starved();
        let full = self.force_full;
        if full {
            self.atlas.begin_all_rows();
        }
        let mut dirty = DirtyRows::NONE;
        let ctx = FrameCtx {
            layout,
            bands,
            tab_bar,
            hovered_link,
            defaults: active.defaults,
            active_rect: panes.iter().find(|p| p.is_active).map(|p| p.rect),
        };

        self.atlas.set_steal(false);
        if let Some(view) = tab_bar
            && (full || view.dirty) {
                ui::tab_bar::build(&mut self.cells(layout.cols), view);
                dirty.mark(0, 0);
            }
        self.collect_pane_instances(panes, &ctx, full, &mut dirty);
        if self.atlas.take_evicted() {
            self.rebuild_after_eviction(panes, &ctx, &mut dirty);
        }

        self.force_full = false;
        self.last_cursor = active.cursor;

        let overlays = OverlayInputs { preedit, search, history_search, inspector, resize_labels, config_notice };
        let mut cursor = self.collect_overlays(panes, &ctx, &active, &overlays, &mut dirty);
        // An overlay can evict a glyph a row shows, and no later frame is sure
        // to come: rebuild now and draw the overlays again over the rows.
        // Bounded, and no frame is asked for: content that never fits settles.
        for _ in 0..2 {
            if !self.atlas.take_evicted() {
                break;
            }
            self.rebuild_after_eviction(panes, &ctx, &mut dirty);
            self.covers.clear();
            cursor = self.collect_overlays(panes, &ctx, &active, &overlays, &mut dirty);
        }
        // Every grid lock is released: open the fallback fonts glyphs drawn
        // above were waiting for and redraw those glyphs in place.
        if self.atlas.resolve_deferred(&self.queue) {
            // The rows built above are stale (a glyph turned color or mono)
            // or a glyph still waits for its font: rebuild them all next
            // frame. Rare, at most a few frames per newly needed font.
            self.force_full = true;
            self.redraw_glyphs = true;
        }
        self.upload_instances(&layout, dirty);
        let effective_cursor_visible = if is_search_open { false } else { effective_visible };
        self.last_cursor_visible = effective_cursor_visible;
        let uniforms = self.frame_uniforms(&ctx, &active, active_pane, cursor, effective_cursor_visible);
        self.drawn_tab_shifts.copy_from_slice(uniforms.tab_shifts.as_flattened());
        self.drawn_tab_dragged = (uniforms.tab_drag as usize).checked_sub(1);
        self.submit(frame, uniforms, active.defaults.1, layout.instance_count);
        if let (Some(capture), Some(start)) = (&mut self.frame_capture, capture_start) {
            let now = std::time::Instant::now();
            capture.record(now, now.duration_since(start).as_secs_f64() * 1000.0, acquire_ms);
        }
        true
    }

    /// Force a full redraw when the inspector, preedit text or hovered link changed.
    fn note_overlay_inputs(&mut self, inspector_open: bool, preedit: &str, hovered_link: Option<(u64, &Hyperlink)>) {
        // The inspector's content changes without the grid changing.
        self.force_full |= inspector_open;
        if self.last_preedit != preedit {
            // Repaint the cells the previous composition covered.
            self.force_full = true;
            self.last_preedit.clear();
            self.last_preedit.push_str(preedit);
        }
        if self.last_hovered_link.as_ref().map(|(id, l)| (*id, l)) != hovered_link {
            self.force_full = true;
            self.last_hovered_link = hovered_link.map(|(id, l)| (id, l.clone()));
        }
    }

    /// Window geometry in cells and the instance-buffer layout derived from it.
    fn frame_layout(&self, panes: &[RenderPane], bands: usize) -> FrameLayout {
        let top_rows = bands;
        let (cols, term_rows) = self.grid_size_for_tabs(bands);
        let total_rows = term_rows + top_rows;
        let n = cols * total_rows;
        let extra_cells: usize = panes.iter().map(|p| p.rect.cols).sum();
        let scrollbar_start = n + extra_cells;
        let instance_count = scrollbar_start + panes.len();
        FrameLayout { cols, top_rows, total_rows, grid_cells: n, scrollbar_start, instance_count, pane_count: panes.len() }
    }

    /// The active pane's cursor, dirtiness, colors and progress, under one lock.
    fn read_active_pane(&self, pane: &RenderPane, top_rows: usize) -> ActivePane {
        let g = pane.grid.lock();
        let text_at = g
            .cursor_cell_in_view()
            .map(|(cx, cy)| (pane.rect.col + g.cursor_visual_col(cy, cx), pane.rect.row + cy + top_rows));
        let cur = text_at.filter(|_| g.cursor_pos().is_some());
        let dirty = g.all_dirty || g.viewport_dirty || g.dirty.any();
        let cursor_color = g.cursor_color().map_or(self.config_cursor_color, |c| c | 1);
        let cursor_style = match g.modes.cursor_shape {
            1 | 2 => 0, // Block
            3 | 4 => 2, // Underline
            5 | 6 => 1, // Bar
            _ => self.cursor_style,
        };
        ActivePane { cursor: cur, text_at, dirty, defaults: (g.fg_color(), g.bg_color()), cursor_color, progress: g.progress, cursor_style }
    }

    /// Force a full redraw when progress, default colors or the active pane changed.
    fn note_active_changes(&mut self, active: &ActivePane, active_id: u64) {
        if active.progress != self.last_progress {
            self.last_progress = active.progress;
            self.force_full = true;
        }
        // The active pane's default colors go to the shader; other panes whose
        // defaults differ get explicit colors per cell (see `build_pane_row`).
        if active.defaults != self.last_defaults {
            self.last_defaults = active.defaults;
            self.force_full = true;
        }
        if active_id != self.last_active_pane {
            self.last_active_pane = active_id;
            self.force_full = true;
        }
    }

    /// Force a full redraw when the composition's cell moved, so the old one is
    /// repainted: a hidden cursor moves without any other sign.
    fn note_composition_moved(&mut self, at: Option<(usize, usize)>) {
        if at != self.last_composing_at {
            self.last_composing_at = at;
            self.force_full = true;
        }
    }

    /// True when no pane, cursor or buffer size changed since the last frame.
    fn nothing_changed(
        &self,
        panes: &[RenderPane],
        active_id: u64,
        active: &ActivePane,
        layout: &FrameLayout,
        cursor_visible: bool,
    ) -> bool {
        let any_dirty = active.dirty || panes.iter().filter(|p| p.id != active_id).any(|p| {
            let g = p.grid.lock();
            g.all_dirty || g.viewport_dirty || g.dirty.any()
        });
        !any_dirty
            && self.instances.len() == layout.instance_count
            && active.cursor == self.last_cursor
            && cursor_visible == self.last_cursor_visible
    }

    /// The next swapchain texture, or `None` when the surface needs reconfiguring or failed.
    fn acquire_frame(&mut self) -> Option<SurfaceFrame> {
        if let Some(frame) = self.surface.acquire_frame() {
            return Some(frame);
        }
        self.configure_surface();
        self.force_full = true;
        self.surface.acquire_frame()
    }

    /// Resize the instance and viewport buffers to this frame's layout.
    fn ensure_buffers(&mut self, instance_count: usize, pane_count: usize) {
        if self.instances.len() != instance_count {
            self.instances.resize(&self.device, instance_count);
            self.force_full = true;
        }
        if self.viewports.len() != pane_count {
            self.viewports.resize(&self.device, pane_count);
        }
    }

    /// Build the dirty rows of every pane, its extra bottom row, scrollbar and image placements.
    fn collect_pane_instances(&mut self, panes: &[RenderPane], ctx: &FrameCtx, full: bool, dirty: &mut DirtyRows) {
        let FrameLayout { cols, top_rows, total_rows, grid_cells: n, scrollbar_start, .. } = ctx.layout;
        let defaults = ctx.defaults;
        let hovered_link = ctx.hovered_link;
        let active_rect = ctx.active_rect;
        let mut extra_start = n;
        self.placed.clear();
        self.covers.clear();
        let (cw, ch) = (self.atlas.cell_w, self.atlas.cell_h);
        if full {
            // The extra rows are only rebuilt while a pane is scrolled by part
            // of a row, and the buffer keeps its contents when resized. A box
            // cell left there (or drawn past the last row) has the preview bit,
            // which the shaders draw as a window cell, below the grid.
            self.instances.as_mut_slice()[n..scrollbar_start].fill(Default::default());
        }

        for (pane_index, pane) in panes.iter().enumerate() {
            let pane_link = hovered_link.filter(|(id, _)| *id == pane.id).map(|(_, l)| l);
            let mut g = pane.grid.lock();
            let pane_full = full || g.all_dirty;
            let pane_defaults = Some((g.fg_color(), g.bg_color())).filter(|&d| d != defaults);
            let p_cols = pane.rect.cols.min(g.cols);
            let p_rows = pane.rect.rows.min(g.rows);
            let (right, top, bottom) = self.scrollbar_track(&pane.rect, ctx.bands);
            let (history, offset) = g.scroll_position();
            let track_height = (bottom - top).max(0.0);
            let (thumb_y, height) = scrollbar_thumb(track_height, g.rows, history, offset);
            let y = top + thumb_y + (track_height - height).max(0.0) * g.scroll_fraction / history.max(1) as f64;
            self.viewports.as_mut_slice()[pane_index] = Viewport {
                col: pane.rect.col as u32,
                row: (pane.rect.row + top_rows) as u32,
                cols: pane.rect.cols as u32,
                rows: pane.rect.rows as u32,
                extra_start: extra_start as u32,
                shift: -(g.scroll_fraction as f32) * ch as f32,
                top: self.cell_origin_px(pane.rect.row, pane.rect.col, ctx.bands).1 as f32,
                bottom: self.cell_origin_px(pane.rect.row + pane.rect.rows, pane.rect.col, ctx.bands).1 as f32,
                divider: u32::from(pane.rect.has_border_bottom) | (u32::from(pane.is_active || active_rect.is_some_and(|ar| {
                    ar.row == pane.rect.row + pane.rect.rows && ar.col < pane.rect.col + pane.rect.cols && ar.col + ar.cols > pane.rect.col
                })) << 1),
                _pad: 0,
            };
            self.instances.as_mut_slice()[scrollbar_start + pane_index] = ui::scrollbar::instance(right, y, height, offset);

            // Collect visible images while g is locked to eliminate redundant grid locking in subsequent passes.
            g.visible_images(&mut self.image_draws);
            let (px0, py0) = self.cell_origin_px(pane.rect.row, pane.rect.col, ctx.bands);
            let clip = [px0 as u32, py0 as u32, pane.rect.cols as u32 * cw, pane.rect.rows as u32 * ch];
            let fade = if pane.is_active { [0.0; 4] } else { self.unfocused_fade(defaults.1) };
            for draw in self.image_draws.drain(..) {
                let x = px0 as f32 + (draw.col as u32 * cw) as f32;
                let y = py0 as f32 + (draw.row as f32 - g.scroll_fraction as f32) * ch as f32;
                let rect = match draw.px {
                    Some([dx, dy, w, h]) => [x + dx, y + dy, w, h],
                    None if draw.fit => [x, y, (draw.cols as u32 * cw) as f32, (draw.rows as u32 * ch) as f32],
                    None => [x, y, draw.src[2], draw.src[3]],
                };
                self.placed.push(Placed { draw, rect, clip, fade });
            }

            let row_ctx = PaneRowCtx {
                rect: &pane.rect,
                is_active: pane.is_active,
                active_rect: active_rect.as_ref(),
                hovered_link: pane_link,
                pane_defaults,
                p_cols,
                selection_colors: self.selection_colors,
            };
            let (mut cells, scratch) = self.row_target(cols);
            let has_dirty = g.dirty.any();

            if g.scroll_fraction > 0.0 && (pane_full || has_dirty) {
                build_pane_row(&mut cells, scratch, &g, &row_ctx, p_rows, Some(extra_start), top_rows + pane.rect.row + p_rows);
            }
            extra_start += pane.rect.cols;
            g.viewport_dirty = false;
            if !pane_full && !has_dirty {
                continue;
            }

            for r in 0..p_rows {
                if pane_full || g.display_row_dirty(r) {
                    let dst_row = top_rows + pane.rect.row + r;
                    if dst_row < total_rows {
                        build_pane_row(&mut cells, scratch, &g, &row_ctx, r, None, dst_row);
                        dirty.mark(dst_row, dst_row);
                    }
                }
            }
            g.dirty.clear();
            g.all_dirty = false;
        }
    }

    /// The fade of an unfocused split's images, as the cell shader fades its
    /// cells: toward `unfocused-split-fill` or the background.
    fn unfocused_fade(&self, default_bg: u32) -> [f32; 4] {
        let fill = if self.unfocused_fill & 1 != 0 { self.unfocused_fill } else { default_bg };
        let [r, g, b, _] = fill.to_be_bytes().map(|c| f32::from(c) / 255.0);
        [r, g, b, self.unfocused_dim]
    }

    /// Keep images off the `w` x `h` cells at `(col, row)` of the instance grid.
    /// Call it after the cells are drawn: their `bg` says whether they scroll.
    fn cover(&mut self, (col, row, w, h): (usize, usize, usize, usize), boxed: bool, ctx: &FrameCtx) {
        // The bit the shaders read as "not a cell of a pane".
        const BG_NO_PANE: u32 = 16;
        if self.placed.is_empty() {
            return;
        }
        let cw = self.cell_size().0;
        let x = self.cell_origin_px(0, col, ctx.bands).0;
        let (mut top, mut bottom) = (self.instance_row_top(row, ctx.bands), self.instance_row_top(row + h, ctx.bands));
        // Cells of a pane scrolled by a fraction of a row move with it, as in
        // the shader. Boxes and labels stay where they are.
        let first = self.instances.as_slice().get(row * ctx.layout.cols + col);
        let pane = self.viewports.as_slice().iter().find(|v| {
            (v.col..v.col + v.cols).contains(&(col as u32)) && (v.row..v.row + v.rows).contains(&(row as u32))
        });
        if let Some(pane) = pane
            && first.is_some_and(|i| i.bg & BG_NO_PANE == 0)
            && pane.shift != 0.0 {
                top = (top + pane.shift).max(pane.top);
                bottom = (bottom + pane.shift).min(pane.bottom);
            }
        let rect = [x as u32, top.round() as u32, w as u32 * cw, (bottom - top).max(0.0).round() as u32];
        self.covers.push(Cover { rect, boxed });
    }

    /// Top in pixels of row `row` of the instance grid, as the shaders place it.
    /// A band (title bar, tab strip) is one instance row drawn two cells high,
    /// the first one over the top padding too.
    fn instance_row_top(&self, row: usize, bands: usize) -> f32 {
        match row.checked_sub(bands) {
            Some(cell_row) => self.cell_origin_px(cell_row, 0, bands).1 as f32,
            None if row == 0 => 0.0,
            None => (self.origin().1 + self.atlas.cell_h * 2 * row as u32) as f32,
        }
    }

    /// Redraw everything after the atlas evicted glyphs (growing it first), up to three times.
    fn rebuild_after_eviction(&mut self, panes: &[RenderPane], ctx: &FrameCtx, dirty: &mut DirtyRows) {
        let FrameLayout { cols, top_rows, total_rows, .. } = ctx.layout;
        let defaults = ctx.defaults;
        let hovered_link = ctx.hovered_link;
        let tab_bar = ctx.tab_bar;
        let active_rect = ctx.active_rect;
        // The low 16 bits of `glyph` are the slot.
        self.atlas.keep_slots(self.instances.as_slice()[..ctx.layout.grid_cells].iter().map(|i| i.glyph as u16));
            self.atlas.set_steal(false);
            for _ in 0..3 {
                let _ = self.atlas.grow_if_needed(&self.device, &self.queue);
                self.atlas.begin_all_rows();
                if let Some(view) = tab_bar {
                    ui::tab_bar::build(&mut self.cells(cols), view);
                }
                for (pane_index, pane) in panes.iter().enumerate() {
                    let pane_link = hovered_link.filter(|(id, _)| *id == pane.id).map(|(_, l)| l);
                    let g = pane.grid.lock();
                    let pane_defaults = Some((g.fg_color(), g.bg_color())).filter(|&d| d != defaults);
                    let p_cols = pane.rect.cols.min(g.cols);
                    let p_rows = pane.rect.rows.min(g.rows);
                    let extra = self.viewports.as_slice()[pane_index].extra_start as usize;
                    let row_ctx = PaneRowCtx {
                        rect: &pane.rect,
                        is_active: pane.is_active,
                        active_rect: active_rect.as_ref(),
                        hovered_link: pane_link,
                        pane_defaults,
                        p_cols,
                        selection_colors: self.selection_colors,
                    };
                    let (mut cells, scratch) = self.row_target(cols);
                    if g.scroll_fraction > 0.0 {
                        build_pane_row(&mut cells, scratch, &g, &row_ctx, p_rows, Some(extra), top_rows + pane.rect.row + p_rows);
                    }
                    for r in 0..p_rows {
                        let dst_row = top_rows + pane.rect.row + r;
                        if dst_row < total_rows {
                            build_pane_row(&mut cells, scratch, &g, &row_ctx, r, None, dst_row);
                        }
                    }
                }
                if !self.atlas.take_evicted() {
                    break;
                }
            }
            if total_rows > 0 {
                dirty.lo = 0;
                dirty.hi = total_rows - 1;
            }
    }

    /// Size labels, config problems, link preview, find box, history popup, IME preedit and inspector; returns the cursor to draw.
    fn collect_overlays(
        &mut self,
        panes: &[RenderPane],
        ctx: &FrameCtx,
        active: &ActivePane,
        overlays: &OverlayInputs,
        dirty: &mut DirtyRows,
    ) -> Option<(usize, usize)> {
        let FrameLayout { cols, top_rows, total_rows, .. } = ctx.layout;
        let hovered_link = ctx.hovered_link;
        let OverlayInputs { preedit, search, history_search, inspector, resize_labels, config_notice } = *overlays;
        self.atlas.set_steal(true);
        // Drawn first: the interactive overlays below cover them.
        for rect in ui::resize_label::labelled(panes, resize_labels) {
            if let Some((x, y, w)) = ui::resize_label::build(&mut self.cells(cols), top_rows, total_rows, rect, dirty) {
                self.cover((x, y, w, ui::resize_label::BOX_ROWS), true, ctx);
            }
        }
        ui::config_notice::build(&mut self.cells(cols), top_rows, total_rows, config_notice, dirty);
        if let Some(cells) = ui::config_notice::geometry(config_notice, cols, top_rows, total_rows) {
            self.cover(cells, true, ctx);
        }

        if let Some((_, link)) = hovered_link
            && total_rows > 0 && cols > 0 {
                let width = ui::link_preview::build(&mut self.cells(cols), total_rows, link, dirty);
                self.cover((0, total_rows - 1, width, 1), false, ctx);
            }

        // A composition replaces the placeholder of the bar it is drawn in and
        // takes room from its query: the history bar when it is open, else the
        // find box (see `preedit_anchor`).
        let preedit_cells = ui::preedit::display_cells(preedit);
        let history_popup = history_search.and_then(|h| Some((h, self.history_popup_geometry(&h, ctx.bands)?)));

        let find_caret = if search.is_open {
            let preedit_cells = if history_popup.is_none() { preedit_cells } else { 0 };
            ui::search_box::build(&mut self.cells(cols), top_rows, total_rows, search, preedit_cells, dirty)
        } else {
            None
        };
        if let Some((x, y, w)) = ui::search_box::geometry(cols, top_rows, total_rows).filter(|_| search.is_open) {
            self.cover((x, y, w, 3), true, ctx);
        }
        let history_caret = history_popup.and_then(|(search, popup)| {
            ui::history_popup::build(&mut self.cells(cols), popup, total_rows, &search, preedit_cells, dirty)
        });
        if let Some((_, (x, y, w, h, _))) = history_popup {
            self.cover((x, y, w, h), true, ctx);
        }

        // IME composition (e.g. Telex / Pinyin preedit): underlined text at an open
        // bar's query caret, else at the shell cursor, which then moves to its end.
        let anchor = preedit_anchor(active.text_at, history_caret, find_caret, cols);
        self.ime_bar_anchor = bar_anchor(anchor, top_rows);
        let end = draw_preedit(&mut self.cells(cols), preedit, anchor, total_rows, dirty);
        let cursor = end.filter(|_| anchor.is_some_and(|a| !a.in_bar)).or(active.cursor);
        if let Some(a) = anchor.filter(|_| end.is_some()) {
            let width = ui::preedit::drawn_cells(preedit, a.at.0, a.limit);
            if width > 0 {
                self.cover((a.at.0, a.at.1, width, 1), false, ctx);
            }
        }

        self.inspector_drawn = inspector.and_then(|lines| {
            ui::inspector::build(&mut self.cells(cols), top_rows, total_rows, lines, dirty);
            ui::inspector::geometry(lines, cols, top_rows, total_rows)
        });
        if let Some(cells) = self.inspector_drawn {
            self.cover(cells, true, ctx);
        }

        cursor
    }

    /// Upload the dirty window rows and the extra rows / scrollbars after them.
    fn upload_instances(&self, layout: &FrameLayout, dirty: DirtyRows) {
        let FrameLayout { cols, total_rows, grid_cells: n, .. } = *layout;
        if total_rows > 0 && cols > 0 && dirty.lo <= dirty.hi {
            let a = dirty.lo * cols;
            let b = ((dirty.hi + 1) * cols).min(self.instances.len());
            if a < b {
                self.instances.flush_range(&self.queue, a, b);
            }
        }
        self.instances.flush_range(&self.queue, n, self.instances.len());
    }

    /// The shader uniforms for this frame (layer 0; `submit` adjusts the layer).
    fn frame_uniforms(
        &self,
        ctx: &FrameCtx,
        active: &ActivePane,
        active_pane: &RenderPane,
        cursor: Option<(usize, usize)>,
        cursor_visible: bool,
    ) -> Uniforms {
        let FrameLayout { cols, top_rows, .. } = ctx.layout;
        let tab_bar = ctx.tab_bar;
        let defaults = ctx.defaults;
        let ActivePane { cursor_color, progress, cursor_style: active_cursor_style, .. } = *active;
        let effective_cursor_visible = cursor_visible;
        let (cx, cy) = cursor.unwrap_or((0, 0));
        let tab_info = match tab_bar {
            Some(view) => ((view.active as u32) << 16) | (view.titles.len() as u32 & 0xFFFF),
            None => 0,
        };
        let mut tab_shifts = [[0i32; 4]; MAX_SHIFTED_TABS / 4];
        let mut tab_drag = 0;
        if let Some(view) = tab_bar {
            for i in 0..view.titles.len().min(MAX_SHIFTED_TABS) {
                tab_shifts[i / 4][i % 4] = view.shift(i);
            }
            tab_drag = view.dragged.map_or(0, |d| d as u32 + 1);
        }
        let (underline_y, strike_y) = self.atlas.decoration_offsets();
        Uniforms {
            screen: [self.config.width as f32, self.config.height as f32],
            cell: [self.atlas.cell_w as f32, self.atlas.cell_h as f32],
            atlas_size: [self.atlas.size as f32; 2],
            offset: {
                let (ox, oy) = self.origin();
                [ox as f32, oy as f32]
            },
            cols: cols as u32,
            slots_per_row: self.atlas.slots_per_row,
            cursor: [cx as u32, cy as u32],
            cursor_visible: effective_cursor_visible as u32,
            cursor_style: active_cursor_style,
            default_fg: defaults.0,
            default_bg: defaults.1,
            tab_info,
            bg_opacity: self.bg_opacity,
            underline_y,
            strike_y,
            cursor_color,
            unfocused_dim: self.unfocused_dim,
            unfocused_fill: self.unfocused_fill,
            min_contrast: self.min_contrast,
            progress: progress.map_or(0, |(state, pct)| (state as u32) << 8 | pct.min(100) as u32),
            progress_row: (active_pane.rect.row + top_rows) as u32,
            progress_col: active_pane.rect.col as u32,
            progress_cols: active_pane.rect.cols as u32,
            bell_border: self.bell_border as u32,
            flip_y: self.postfx.is_some() as u32,
            layer: 0,
            pane_count: ctx.layout.pane_count as u32,
            tab_drag,
            tab_pad: [u32::from(self.titlebar) | (ctx.bands as u32) << 1, self.corner_radius.to_bits(), 0],
            tab_shifts,
        }
    }

    /// Upload viewports and uniforms, draw the cell / image passes and custom shaders, then present.
    fn submit(&mut self, mut frame: SurfaceFrame, u: Uniforms, clear_bg: u32, instance_count: usize) {
        self.viewports.flush_range(&self.queue, 0, self.viewports.len());

        // Lower z first; equal z keeps the placement order.
        self.placed.sort_by_key(|p| p.draw.z);
        // Images under the text split the cells into a background and a text layer.
        let layered = self.placed.first().is_some_and(|p| p.draw.z < 0);
        let text_u = Uniforms { layer: 2, ..u };
        let u = Uniforms { layer: layered as u32, ..u };
        let flip = self.postfx.is_some();
        let target = (self.config.width, self.config.height);
        self.images.prepare(&self.device, &self.queue, &self.placed, &self.covers, target, flip);

        let mut encoder = CommandEncoder::new(&self.queue);
        // With custom shaders the cells go to a texture the shaders read.
        let (width, height) = (self.config.width, self.config.height);
        let cell_target_ptr = match &mut self.postfx {
            Some(fx) => fx.cell_target(&self.device, width, height).raw_ptr(),
            None => frame.texture_ptr(),
        };
        let sampler = self.device.nearest_sampler();
        {
            let bg = clear_bg;
            let c = |s: u32| ((bg >> s) & 0xFF) as f64 / 255.0;
            let clear_a = if self.bg_opacity < 1.0 { self.bg_opacity as f64 } else { 1.0 };
            let mut pass = encoder.begin_render_pass(
                cell_target_ptr,
                Some([c(24), c(16), c(8), clear_a]),
            );
            let instances = instance_count as u32;
            if layered {
                // Kitty z order: below cell backgrounds, below the text, above it.
                use crate::terminal::graphics::Z_BELOW_BG;
                self.images.draw(&mut pass, &self.device, flip, target, ..Z_BELOW_BG);
                pass.draw_cells(
                    &self.pipelines.cells,
                    &self.instances,
                    &u,
                    &self.viewports,
                    &self.atlas.texture,
                    &self.atlas.color_texture,
                    sampler,
                    instances,
                );
                self.images.draw(&mut pass, &self.device, flip, target, Z_BELOW_BG..0);
                pass.draw_cells(
                    &self.pipelines.cells,
                    &self.instances,
                    &text_u,
                    &self.viewports,
                    &self.atlas.texture,
                    &self.atlas.color_texture,
                    sampler,
                    instances,
                );
                self.images.draw(&mut pass, &self.device, flip, target, 0..);
            } else {
                pass.draw_cells(
                    &self.pipelines.cells,
                    &self.instances,
                    &u,
                    &self.viewports,
                    &self.atlas.texture,
                    &self.atlas.color_texture,
                    sampler,
                    instances,
                );
                self.images.draw(&mut pass, &self.device, flip, target, ..);
            }
        }
        if let Some(fx) = &mut self.postfx {
            frame = fx.run(&self.device, &self.queue, &mut encoder, frame, self.mouse_px);
        }
        let corners = self.corner_radius > 0.0 && self.transparent_surface;
        let premultiply = needs_premultiply(self.bg_opacity, self.surface.presents_premultiplied());
        if corners || premultiply {
            let mut pass = encoder.begin_render_pass(frame.texture_ptr(), None);
            output_alpha(&mut pass, &self.pipelines, &u, premultiply, corners);
        }
        let window = self.window.upgrade();
        if let Some(window) = &window {
            window.pre_present_notify();
        }
        if !encoder.present_and_submit(frame)
            && let Some(window) = &window
        {
            window.present_skipped();
        }
        self.frames_submitted += 1;
    }
}

/// Whether a frame must be premultiplied before it is presented: it is
/// translucent and the compositor reads it premultiplied. Other compositors
/// read straight alpha, and an opaque frame is the same in either form.
pub(super) fn needs_premultiply(bg_opacity: f32, presents_premultiplied: bool) -> bool {
    bg_opacity < 1.0 && presents_premultiplied
}

/// The passes that finish a frame's alpha for the compositor, in one pass
/// over the presented target. A translucent frame is drawn with straight
/// alpha; when the compositor reads it premultiplied (`premultiply`), its
/// colors are first multiplied by their alpha. The rounded corners then fade
/// color and alpha together, which keeps either form. An opaque frame needs
/// no premultiply: its alpha is 1 wherever the corners do not reach.
pub(super) fn output_alpha(
    pass: &mut RenderPass, pipelines: &RenderPipelines, u: &Uniforms, premultiply: bool, corners: bool,
) {
    if premultiply {
        // `draw_corners` is a full-target draw of `vs_corner`.
        pass.draw_corners(&pipelines.premultiply, u);
    }
    if corners {
        pass.draw_corners(&pipelines.corner, u);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_drawn_overlay_pins_the_fractional_scroll() {
        assert!(!super::overlays_pin_scroll(false, false, false));
        assert!(super::overlays_pin_scroll(true, false, false), "find box or history popup");
        assert!(super::overlays_pin_scroll(false, true, false), "inspector");
        assert!(super::overlays_pin_scroll(false, false, true), "box of config problems");
    }

    #[test]
    fn the_bar_anchor_survives_a_frame_start_only_while_a_bar_is_open() {
        use super::bar_anchor_at_frame_start;
        assert_eq!(bar_anchor_at_frame_start(Some((5, 0)), true), Some((5, 0)));
        assert_eq!(bar_anchor_at_frame_start(Some((5, 0)), false), None);
        assert_eq!(bar_anchor_at_frame_start(None, true), None);
    }

    use super::{bar_anchor, preedit_anchor, PreeditAnchor};

    #[test]
    fn only_an_open_bar_gives_the_ime_an_anchor_in_grid_rows() {
        let shell = Some((1, 5));
        let history = Some(((10, 8), 60));
        assert_eq!(bar_anchor(preedit_anchor(shell, history, None, 80), 2), Some((10, 6)));
        assert_eq!(bar_anchor(preedit_anchor(shell, None, Some(((40, 2), 70)), 80), 2), Some((40, 0)));
        assert_eq!(bar_anchor(preedit_anchor(shell, None, None, 80), 2), None);
    }

    #[test]
    fn preedit_goes_to_the_shell_without_a_bar() {
        assert_eq!(preedit_anchor(Some((1, 5)), None, None, 80),
            Some(PreeditAnchor { at: (1, 5), limit: 80, in_bar: false }));
        assert_eq!(preedit_anchor(None, None, None, 80), None);
    }

    #[test]
    fn an_open_bar_takes_the_preedit_history_first() {
        let find = Some(((40, 2), 70));
        let history = Some(((10, 8), 60));
        assert_eq!(preedit_anchor(Some((1, 5)), None, find, 80),
            Some(PreeditAnchor { at: (40, 2), limit: 70, in_bar: true }));
        assert_eq!(preedit_anchor(Some((1, 5)), history, find, 80),
            Some(PreeditAnchor { at: (10, 8), limit: 60, in_bar: true }));
        assert_eq!(preedit_anchor(None, None, find, 80),
            Some(PreeditAnchor { at: (40, 2), limit: 70, in_bar: true }));
    }
}

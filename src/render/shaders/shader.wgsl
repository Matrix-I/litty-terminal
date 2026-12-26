// Instanced cell renderer: one quad (triangle strip, 4 vertices) per cell,
// the whole screen in a single draw call. Cell position comes from
// instance_index; glyph pixels come from the R8 atlas.
//
// shader.spv is generated from this file; `../shader_tests.rs` holds naga's
// options and checks that the two match. Regenerate with
// `LITTY_WRITE_SPV=1 cargo test regenerate_spirv -- --ignored`.
//
// Conditions use `&` and `|` on bools on purpose: naga turns each `&&` and `||` into a branch,
// which made shader.spv 18% larger, and that file is embedded in the Linux binary. Use `&&` or
// `||` only where the right side must not, or is too costly to, run when the left side decides.

struct Uniforms {
    screen: vec2<f32>,      // surface size in px
    cell: vec2<f32>,        // cell size in px
    atlas_size: vec2<f32>,  // atlas texture size in px
    offset: vec2<f32>,      // padding in px
    cols: u32,
    slots_per_row: u32,
    cursor: vec2<u32>,
    cursor_visible: u32,
    cursor_style: u32,      // 0 = block, 1 = bar, 2 = underline, 3 = block_hollow
    default_fg: u32,
    default_bg: u32,
    tab_info: u32,          // low 16 bits = tab_count (0 if single tab), high 16 bits = active_tab
    bg_opacity: f32,
    underline_y: f32,       // underline top, px from the cell top
    strike_y: f32,          // strikethrough center, px from the cell top
    cursor_color: u32,      // OSC 12 color as 0xRRGGBB00 | 1, or 0 for the built-in color
    unfocused_dim: f32,     // 1 - unfocused-split-opacity
    unfocused_fill: u32,    // 0xRRGGBB00 | 1, or 0 for the default background
    min_contrast: f32,      // minimum-contrast ratio, 1 = off
    progress: u32,          // OSC 9;4 of the active pane: state << 8 | percent, 0 = none
    progress_row: u32,      // active pane's first instance row,
    progress_col: u32,      // first column
    progress_cols: u32,     // and width
    bell_border: u32,       // 1 = outline the window (bell-features = border)
    flip_y: u32,            // 1 = draw upside down (into a custom-shader texture)
    layer: u32,             // 0 = everything, 1 = backgrounds only, 2 = text only (images under the text)
    pane_count: u32,
    tab_drag: u32,          // dragged tab + 1 (drawn above the others), 0 = none
    tab_flags: u32,         // bit 0 = a title bar band (window buttons, terminal-colored); bits 1..2 = bands at the top
    corner_radius: f32,     // rounded window corners in pixels (0 = square)
    tab_pad2: u32,
    tab_shifts: array<vec4<i32>, 4>, // column shift of each of the first 16 tabs from its equal-width slot
};

struct Viewport {
    col: u32,
    row: u32,
    cols: u32,
    rows: u32,
    extra_start: u32,
    shift: f32,
    top: f32,
    bottom: f32,
    divider: u32,
    pad: u32,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var color_atlas: texture_2d<f32>;  // premultiplied RGBA emoji, same slots
@group(0) @binding(4) var<storage, read> viewports: array<Viewport>;

struct Instance {
    glyph: u32,
    fg: u32,
    bg: u32,
};

// The vertex buffer again, to read a cell's neighbours.
@group(0) @binding(5) var<storage, read> instances: array<Instance>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
    @location(2) @interpolate(flat) fg: vec3<f32>,
    @location(3) @interpolate(flat) bg: vec3<f32>,
    // bits 0..3 = underline style, bit 3 = strikethrough, bits 4..7 = dividers, bit 7 = tab_bar_row,
    // bits 8..10 = cursor style, bit 11 = fixed bottom divider, bit 12 = unfocused split,
    // bit 13 = color glyph, bit 14 = scrollbar overlay, bits 16..31 = sxy.y
    @location(4) @interpolate(flat) flags: u32,
    @location(5) @interpolate(flat) col: u32,
    @location(6) @interpolate(flat) ul: vec3<f32>,
    @location(7) @interpolate(flat) row: u32,
    // Unstretched top-left of the cell in px and its atlas slot origin in uv:
    // edge quads may be stretched over the padding (bell border).
    @location(8) @interpolate(flat) origin: vec2<f32>,
    @location(9) @interpolate(flat) uv0: vec2<f32>,
    @location(10) @interpolate(flat) clip_y: vec2<f32>,
    // Italic glyphs of the left and right neighbours reaching into this cell:
    // their slot + 1 (0 = none) and text color.
    @location(11) @interpolate(flat) spill: vec2<u32>,
    @location(12) @interpolate(flat) spill_l: vec3<f32>,
    @location(13) @interpolate(flat) spill_r: vec3<f32>,
};

fn tab_shift(i: u32) -> i32 {
    return u.tab_shifts[i / 4u][i % 4u];
}

// Columns `count` tabs divide among themselves, as `tab_bar::shared_columns`: the whole window,
// or the strip left of the New Tab button once a slot is under 8 columns.
fn tab_shared_cols(cols: u32, count: u32) -> u32 {
    return select(cols, max(cols, 2u) - 2u, cols < 8u * count);
}

// Tab slot edges: `count` tabs share `cols` columns (`tab_shared_cols`), each edge rounded half
// up as `tab_bar::span` does (and as a 50/50 pane split rounds); the last tab ends where the
// New Tab button starts (`strip`); no tab reaches past it or ends before it starts.
fn tab_start(t: u32, count: u32, cols: u32) -> u32 {
    return (2u * t * cols + count) / (2u * count);
}

fn tab_end(t: u32, count: u32, cols: u32, strip: u32) -> u32 {
    var next = strip;
    if (t + 1u < count) {
        next = min(tab_start(t + 1u, count, cols), strip);
    }
    return max(next, tab_start(t, count, cols));
}

// Columns of tab `t` moved by `shift`, clipped to the strip as `tab_bar::shifted_span` does;
// empty (x >= y) when nothing of the tab is left.
fn tab_columns(t: u32, shift: i32, count: u32, cols: u32, strip: u32) -> vec2<i32> {
    let c0 = i32(tab_start(t, count, cols)) + shift;
    let c1 = i32(tab_end(t, count, cols, strip)) + shift;
    return clamp(vec2<i32>(c0, c1), vec2<i32>(0), vec2<i32>(i32(strip)));
}

fn unpack(c: u32) -> vec3<f32> {
    return vec3<f32>(f32((c >> 24u) & 255u), f32((c >> 16u) & 255u), f32((c >> 8u) & 255u)) / 255.0;
}

// Cursor color: set by OSC 12, else Ghostty's slate-lavender.
fn cursor_rgb() -> vec3<f32> {
    return select(vec3<f32>(0.44, 0.47, 0.59), unpack(u.cursor_color), (u.cursor_color & 1u) != 0u);
}

// `base` under a glyph of the title bar or tab strip: `ink` is premultiplied
// color for a color glyph, else coverage of `fg` in its red channel.
fn bar_text(base: vec3<f32>, fg: vec3<f32>, ink: vec4<f32>, is_color: bool) -> vec3<f32> {
    if (is_color) {
        return ink.rgb + base * (1.0 - ink.a);
    }
    if (ink.r >= 1.0) {
        return fg;
    }
    if (ink.r <= 0.0) {
        return base;
    }
    return linear_to_srgb(mix(srgb_to_linear(base), srgb_to_linear(fg), ink.r));
}

// WCAG relative luminance and contrast ratio.
fn luminance(c: vec3<f32>) -> f32 {
    return dot(srgb_to_linear(c), vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn contrast(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let la = luminance(a);
    let lb = luminance(b);
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05);
}

// Text color with at least `u.min_contrast` against `bg`: black or white,
// whichever contrasts more, when the color itself falls short.
fn ensure_contrast(fg: vec3<f32>, bg: vec3<f32>) -> vec3<f32> {
    if (u.min_contrast <= 1.0 || contrast(fg, bg) >= u.min_contrast) {
        return fg;
    }
    let white = contrast(vec3<f32>(1.0), bg);
    let black = contrast(vec3<f32>(0.0), bg);
    return select(vec3<f32>(0.0), vec3<f32>(1.0), white > black);
}

// Exact sRGB <-> Linear color conversions for gamma-correct alpha blending
// (matches Ghostty `alpha-blending = native/linear`, eliminates dark halos).
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let cutoff = c <= vec3<f32>(0.04045);
    let higher = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    let lower = c / 12.92;
    return select(higher, lower, cutoff);
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let cutoff = c <= vec3<f32>(0.0031308);
    let higher = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    let lower = c * 12.92;
    return select(higher, lower, cutoff);
}

// Coverage (0..1) of an underline of `style` (1 single, 2 double, 3 curly, 4 dotted,
// 5 dashed) at `px` inside the cell. Patterns repeat per cell so they tile seamlessly.
fn underline_coverage(style: u32, px: vec2<f32>, t: f32) -> f32 {
    if (style == 0u) {
        return 0.0;
    }
    // Room below the line: double needs two lines with a gap, curly needs its wave amplitude.
    let amp = max(1.0, floor(t * 1.25));
    let gap = max(2.0, 2.0 * t);
    var room = t;
    if (style == 2u) {
        room = 2.0 * t + gap;
    } else if (style == 3u) {
        room = 2.0 * amp + t;
    }
    let y0 = max(0.0, min(u.underline_y, u.cell.y - room));
    let in_line = (px.y >= y0) & (px.y < y0 + t);
    if (style == 2u) {
        let y1 = y0 + t + gap;
        return select(0.0, 1.0, in_line | ((px.y >= y1) & (px.y < y1 + t)));
    }
    if (style == 3u) {
        // One sine period per cell; distance to the curve, corrected for its slope, gives AA.
        let k = 6.2831853 / u.cell.x;
        let center = y0 + amp + t * 0.5;
        let wave = center - amp * sin(px.x * k);
        let slope = amp * k * cos(px.x * k);
        let d = abs(px.y - wave) / sqrt(1.0 + slope * slope);
        return clamp(t * 0.5 + 0.5 - d, 0.0, 1.0);
    }
    if (!in_line) {
        return 0.0;
    }
    if (style == 4u) {
        // Dots as long as the line is thick, with equal gaps.
        return select(0.0, 1.0, fract(floor(px.x / t) * 0.5) < 0.25);
    }
    if (style == 5u) {
        // One dash per cell, centered, with a gap on either side.
        let x = px.x / u.cell.x;
        return select(0.0, 1.0, (x >= 0.2) & (x < 0.8));
    }
    return 1.0;
}

@vertex
fn vs_main(
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) ii: u32,
    @location(0) glyph: u32,
    @location(1) fg: u32,
    @location(2) bg: u32,
) -> VsOut {
    let corner = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    // Extra instances follow the terminal cells and draw a capsule in pixel space.
    if ((bg & 255u) == 48u) {
        let origin = vec2<f32>(bitcast<f32>(glyph), bitcast<f32>(fg));
        let size = vec2<f32>(10.0, f32(bg >> 8u));
        let px = origin + corner * size;
        var bar: VsOut;
        bar.pos = vec4<f32>(px.x / u.screen.x * 2.0 - 1.0, 1.0 - px.y / u.screen.y * 2.0, 0.0, 1.0);
        if (u.flip_y != 0u) { bar.pos.y = -bar.pos.y; }
        bar.flags = 16384u;
        bar.origin = origin;
        bar.uv0 = size;
        return bar;
    }
    let cols = max(u.cols, 1u);
    var col = ii % cols;
    var row = ii / cols;
    var shift = 0.0;
    var clip_y = vec2<f32>(0.0, u.screen.y);
    var divider = 0u;
    // The row below a pane scrolled by part of a row. It shares its window row with the pane
    // below, whose cursor is not drawn in it; the progress bar stays out by the
    // row's clip rectangle, which ends where that pane starts.
    var below_pane = false;
    // The neighbours in the same pane, whose glyphs may reach into this cell.
    var has_left = false;
    var has_right = false;
    let is_preview = (bg & 16u) != 0u;
    if (!is_preview) {
        for (var i = 0u; i < u.pane_count; i++) {
            let pane = viewports[i];
            let extra = (ii >= pane.extra_start) & (ii < pane.extra_start + pane.cols);
            if (extra) {
                if (pane.shift == 0.0) {
                    var hidden: VsOut;
                    hidden.pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
                    return hidden;
                }
                col = pane.col + ii - pane.extra_start;
                row = pane.row + pane.rows;
                below_pane = true;
            }
            if (extra | ((col >= pane.col) & (col < pane.col + pane.cols) & (row >= pane.row) & (row < pane.row + pane.rows))) {
                shift = pane.shift;
                has_left = col > pane.col;
                has_right = col + 1u < pane.col + pane.cols;
                clip_y = vec2<f32>(pane.top, pane.bottom);
                if ((shift != 0.0) & ((pane.divider & 1u) != 0u)) {
                    divider = 2048u | select(0u, 64u, (pane.divider & 2u) != 0u);
                }
                break;
            }
        }
    }
    let tab_count = u.tab_info & 0xFFFFu;
    // Bands at the top, two cell rows each: the title bar and/or the tab strip.
    var bands = (u.tab_flags >> 1u) & 3u;
    if ((bands == 0u) & (tab_count > 0u)) {
        bands = 1u;
    }
    let is_tab_row = row < bands;

    var px: vec2<f32>;
    if (is_tab_row) {
        var x = (f32(col) + corner.x) * u.cell.x + u.offset.x;
        if ((col == 0u) & (corner.x == 0.0)) {
            x = 0.0;
        } else if ((u.cols > 0u) & (col == u.cols - 1u) & (corner.x == 1.0)) {
            x = u.screen.x;
        }
        let y0 = select(0.0, u.cell.y * 2.0 * f32(row) + u.offset.y, row > 0u);
        let y1 = u.cell.y * 2.0 * f32(row + 1u) + u.offset.y;
        px = vec2<f32>(x, mix(y0, y1, corner.y));
    } else if (bands > 0u) {
        // Shift terminal rows down by 2 cell rows per band so there is a clean gap below it.
        px = vec2<f32>(
            (f32(col) + corner.x) * u.cell.x + u.offset.x,
            (f32(row + bands) + corner.y) * u.cell.y + u.offset.y,
        );
    } else {
        px = (vec2<f32>(f32(col), f32(row)) + corner) * u.cell + u.offset;
    }
    px.y += shift;
    let origin = px - corner * u.cell;
    // Bell border: stretch the outermost cells over the padding so it can be drawn there.
    if ((u.bell_border != 0u) & !is_tab_row & !is_preview) {
        if ((col == 0u) & (corner.x == 0.0)) {
            px.x = 0.0;
        } else if ((corner.x == 1.0) & (px.x + u.cell.x > u.screen.x)) {
            px.x = u.screen.x;
        }
        if ((row == 0u) & (corner.y == 0.0)) {
            px.y = 0.0;
        } else if ((corner.y == 1.0) & (px.y + u.cell.y > u.screen.y)) {
            px.y = u.screen.y;
        }
    }

    var out: VsOut;
    out.pos = vec4<f32>(px.x / u.screen.x * 2.0 - 1.0, 1.0 - px.y / u.screen.y * 2.0, 0.0, 1.0);
    if (u.flip_y != 0u) {
        out.pos.y = -out.pos.y;
    }
    let slot = glyph & 0xFFFFu;
    let sxy = vec2<f32>(f32(slot % u.slots_per_row), f32(slot / u.slots_per_row));
    out.uv = (sxy + corner) * u.cell / u.atlas_size;
    out.local = corner;
    out.origin = origin;
    out.uv0 = sxy * u.cell / u.atlas_size;
    out.clip_y = clip_y;

    // fg low byte: bit 7 = explicit color, bits 0-1 = bold / italic (atlas variants),
    // bit 2 = color glyph.
    var f = select(unpack(fg), unpack(u.default_fg), (fg & 0x80u) == 0u);
    var b = select(unpack(bg), unpack(u.default_bg), (bg & 0x80u) == 0u);
    let is_cursor = !is_tab_row & !is_preview & !below_pane & (u.cursor_visible != 0u) & (col == u.cursor.x) & (row == u.cursor.y);
    if (is_cursor & (u.cursor_style == 0u)) {
        f = unpack(u.default_bg);
        b = cursor_rgb();
    }
    if (!is_tab_row & !is_preview) {
        f = ensure_contrast(f, b);
    }
    out.fg = f;
    out.bg = b;
    // fg bit 4 = a cell of a pane's text, bit 3 = its glyph reaches past it.
    if (!is_tab_row & ((fg & 16u) != 0u)) {
        if (has_left) {
            let n = instances[ii - 1u];
            if ((n.fg & 8u) != 0u) {
                out.spill.x = (n.glyph & 0xFFFFu) + 1u;
                out.spill_l = ensure_contrast(select(unpack(n.fg), unpack(u.default_fg), (n.fg & 0x80u) == 0u), b);
            }
        }
        if (has_right) {
            let n = instances[ii + 1u];
            if ((n.fg & 8u) != 0u) {
                out.spill.y = (n.glyph & 0xFFFFu) + 1u;
                out.spill_r = ensure_contrast(select(unpack(n.fg), unpack(u.default_fg), (n.fg & 0x80u) == 0u), b);
            }
        }
    }
    // Underline color: 4-bit RGB in glyph bits 19..31 when bit 31 is set, else the text color.
    let ul = (glyph >> 19u) & 0xFFFu;
    out.ul = select(f, vec3<f32>(f32(ul >> 8u), f32((ul >> 4u) & 15u), f32(ul & 15u)) / 15.0, (glyph >> 31u) != 0u);
    let cursor_flag = select(0u, (u.cursor_style + 1u) << 8u, is_cursor);
    let divider_flags = (glyph >> 16u) & 7u;
    out.flags = (bg & 15u) | (select(0u, 4096u, (bg & 64u) != 0u)) | (select(0u, 8192u, (fg & 4u) != 0u)) | (select(0u, 128u, is_tab_row)) | (divider_flags << 4u) | cursor_flag | divider | ((slot / u.slots_per_row) << 16u);
    out.col = col;
    out.row = row;
    return out;
}

// Rounded window corners: one full-screen pass over the finished frame that fades
// the pixels outside each corner arc to transparent (blend: dst * (1 - alpha)).
@vertex
fn vs_corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_corner(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let r = u.corner_radius;
    let half_size = u.screen * 0.5;
    let q = abs(pos.xy - half_size) - (half_size - vec2<f32>(r));
    if ((q.x <= 0.0) | (q.y <= 0.0)) {
        discard;
    }
    let cut = clamp(length(q) - r + 0.5, 0.0, 1.0);
    if (cut <= 0.0) {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, cut);
}

@fragment
fn fs_main(v: VsOut) -> @location(0) vec4<f32> {
    // Pixel position in screen space, top-left origin, even when drawing flipped.
    let fp = vec2<f32>(v.pos.x, select(v.pos.y, u.screen.y - v.pos.y, u.flip_y != 0u));
    if ((v.flags & 16384u) != 0u) {
        if (u.layer == 1u) { discard; }
        let half_size = v.uv0 * 0.5;
        let radius = min(half_size.x, half_size.y);
        let q = abs(fp - v.origin - half_size) - (half_size - vec2<f32>(radius));
        let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
        return vec4<f32>(0.62, 0.64, 0.70, 0.75 * clamp(0.5 - distance, 0.0, 1.0));
    }
    if ((fp.y < v.clip_y.x) | (fp.y >= v.clip_y.y)) { discard; }
    // Unseen bell: an amber outline around the window.
    if (u.bell_border != 0u) {
        let w = max(2.0, floor(u.cell.y / 8.0));
        let p = fp;
        if ((p.x < w) | (p.y < w) | (p.x >= u.screen.x - w) | (p.y >= u.screen.y - w)) {
            return vec4<f32>(0.96, 0.69, 0.25, 1.0);
        }
    }

    if ((v.flags & 128u) != 0u) {
        if (u.layer == 2u) {
            discard;
        }
        let tab_count = u.tab_info & 0xFFFFu;
        let active_tab = u.tab_info >> 16u;
        let bar_h = floor(u.cell.y * 1.56);
        let term_bg = unpack(u.default_bg);
        let titlebar = (u.tab_flags & 1u) != 0u;
        // With a title bar the first band is the title and the second the tab strip.
        let strip_top = u.cell.y * 2.0 + u.offset.y;
        let in_title = titlebar & (fp.y < strip_top);
        // Position inside the band, so both share one set of measurements.
        let fp = vec2<f32>(fp.x, select(fp.y, fp.y - strip_top, titlebar & !in_title));

        // Clean breathing gap between the bottom of the band and what follows it.
        if (fp.y >= bar_h) {
            return vec4<f32>(term_bg, 1.0);
        }

        // A title bar is the terminal's own background, so window and terminal read as one surface.
        let bar_bg = select(vec3<f32>(0.110, 0.114, 0.125), term_bg, titlebar); // #1c1d20 Ghostty tab bar backdrop
        var col_rgb = bar_bg;
        if ((fp.y >= bar_h - 1.0) & !titlebar) {
            return vec4<f32>(vec3<f32>(0.07, 0.075, 0.085), 1.0);
        }

        let cy = bar_h * 0.5;
        let half_h = floor(u.cell.y * 0.58);

        if (in_title) {
            // Window buttons (minimize, maximize, close) in the last six columns.
            if ((u.cols >= 6u) & (v.col + 6u >= u.cols)) {
                let slot = (v.col + 6u - u.cols) / 2u;
                let bx = u.offset.x + (f32(u.cols - 6u + slot * 2u) + 1.0) * u.cell.x;
                let d = fp - vec2<f32>(bx, cy);
                let arm = floor(u.cell.y * 0.30);
                let thick = max(1.0, round(u.cell.y / 12.0)) * 0.55;
                let luma = dot(term_bg, vec3<f32>(0.299, 0.587, 0.114));
                let icon = select(vec3<f32>(0.86, 0.87, 0.90), vec3<f32>(0.14, 0.14, 0.16), luma > 0.5);
                var cov = 0.0;
                if (slot == 0u) {
                    // Minimize: a low horizontal bar.
                    if ((abs(d.x) <= arm) & (abs(d.y - arm * 0.6) <= thick)) { cov = 1.0; }
                } else if (slot == 1u) {
                    // Maximize: a square outline.
                    let m = max(abs(d.x), abs(d.y));
                    if ((m <= arm) & (m >= arm - thick * 2.0)) { cov = 1.0; }
                } else {
                    // Close: two diagonals.
                    if (max(abs(d.x), abs(d.y)) <= arm) {
                        cov = clamp(1.0 - (abs(abs(d.x) - abs(d.y)) * 0.7071 - thick), 0.0, 1.0);
                    }
                }
                return vec4<f32>(mix(bar_bg, icon, cov), 1.0);
            }
            // The title: glyphs centered vertically in the band.
            let text_y0 = floor(cy - u.cell.y * 0.5);
            let gy = fp.y - text_y0;
            if ((gy >= 0.0) & (gy < u.cell.y)) {
                let luma = dot(term_bg, vec3<f32>(0.299, 0.587, 0.114));
                let title_fg = select(v.fg, vec3<f32>(0.12, 0.12, 0.14), luma > 0.5);
                let slot_y = f32(v.flags >> 16u);
                let uv = vec2<f32>(v.uv.x, (slot_y * u.cell.y + gy) / u.atlas_size.y);
                let is_color = (v.flags & 8192u) != 0u;
                let ink = select(textureSampleLevel(atlas, samp, uv, 0.0), textureSampleLevel(color_atlas, samp, uv, 0.0), is_color);
                col_rgb = bar_text(col_rgb, title_fg, ink, is_color);
            }
            return vec4<f32>(col_rgb, 1.0);
        }

        var tab_cols_total = 1u;
        if (u.cols > 2u) {
            tab_cols_total = u.cols - 2u;
        }
        let plus_cx = u.offset.x + (f32(tab_cols_total) + 1.0) * u.cell.x;

        // Right-side circular (+) button.
        let d_plus = length(fp - vec2<f32>(plus_cx, cy)) - half_h;
        if (d_plus < 1.0) {
            let fill_a = clamp(0.5 - d_plus, 0.0, 1.0);
            let border_a = clamp(1.0 - abs(d_plus + 0.6), 0.0, 1.0);
            let btn_fill = vec3<f32>(0.165, 0.169, 0.188);
            let btn_border = vec3<f32>(0.290, 0.298, 0.329);
            var btn_col = mix(btn_fill, btn_border, border_a);

            // Crisp '+' icon inside the circular button.
            let dp = abs(fp - vec2<f32>(plus_cx, cy));
            let arm = floor(u.cell.y * 0.22);
            let thick = max(1.0, round(u.cell.y / 16.0)) * 0.55;
            if (((dp.x <= arm) & (dp.y <= thick)) | ((dp.y <= arm) & (dp.x <= thick))) {
                btn_col = vec3<f32>(0.92, 0.92, 0.95);
            }
            col_rgb = mix(bar_bg, btn_col, fill_a);
            return vec4<f32>(col_rgb, 1.0);
        }

        // Equal-width rounded capsule pill tabs; the last one stops at tab_cols_total.
        // While a tab is dragged or settling, each one is moved by its column shift.
        let shared_cols = tab_shared_cols(u.cols, tab_count);
        var owner = 0u;
        var owned = false;
        var shift = 0;
        if (tab_count > 16u) {
            // Too many tabs to shift: plain equal slots.
            owner = min((v.col * tab_count) / max(shared_cols, 1u), tab_count - 1u);
            if (owner + 1u < tab_count && v.col >= tab_start(owner + 1u, tab_count, shared_cols)) {
                owner = owner + 1u;
            }
            if (owner > 0u && v.col < tab_start(owner, tab_count, shared_cols)) {
                owner = owner - 1u;
            }
            owned = true;
        } else {
            // Later tabs paint over earlier ones, and the dragged tab paints last.
            for (var i = 0u; i < tab_count + 1u; i = i + 1u) {
                var t = i;
                if (i == tab_count) {
                    if (u.tab_drag == 0u) { break; }
                    t = u.tab_drag - 1u;
                } else if (i + 1u == u.tab_drag) {
                    continue;
                }
                let s = tab_shift(t);
                let span = tab_columns(t, s, tab_count, shared_cols, tab_cols_total);
                if ((i32(v.col) >= span.x) & (i32(v.col) < span.y)) {
                    owner = t;
                    owned = true;
                    shift = s;
                }
            }
        }
        if ((v.col < tab_cols_total) & owned) {
            let tab_i = owner;
            let span = tab_columns(tab_i, shift, tab_count, shared_cols, tab_cols_total);

            let x0 = u.offset.x + f32(span.x) * u.cell.x + 3.0;
            let x1 = u.offset.x + f32(span.y) * u.cell.x - 3.0;
            let pill_cx = (x0 + x1) * 0.5;
            let half_w = max((x1 - x0) * 0.5, half_h);

            let q = abs(fp - vec2<f32>(pill_cx, cy)) - vec2<f32>(max(half_w - half_h, 0.0), 0.0);
            let d_pill = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - half_h;

            let is_active = tab_i == active_tab;
            let is_dragged = u.tab_drag == tab_i + 1u;
            var pill_fill = select(
                vec3<f32>(0.141, 0.145, 0.161), // #242529 inactive pill fill
                vec3<f32>(0.204, 0.208, 0.231), // #34353b active pill fill
                is_active,
            );
            var pill_border = select(
                vec3<f32>(0.208, 0.212, 0.235), // #35363c inactive subtle border
                vec3<f32>(0.365, 0.373, 0.412), // #5d5f69 active pill border
                is_active,
            );
            if (is_dragged) {
                pill_fill = vec3<f32>(0.255, 0.259, 0.290); // lifted above its neighbours
                pill_border = vec3<f32>(0.482, 0.490, 0.541);
            }

            let fill_a = clamp(0.5 - d_pill, 0.0, 1.0);
            let border_a = clamp(1.0 - abs(d_pill + 0.65), 0.0, 1.0);
            var pill_col = mix(pill_fill, pill_border, border_a);

            // Sample centered 1:1 glyph vertically inside the pill.
            let text_y0 = floor(cy - u.cell.y * 0.5);
            let gy = fp.y - text_y0;
            if ((gy >= 0.0) & (gy < u.cell.y) & (d_pill < -1.5)) {
                let slot_y = f32(v.flags >> 16u);
                let uv = vec2<f32>(v.uv.x, (slot_y * u.cell.y + gy) / u.atlas_size.y);
                let is_color = (v.flags & 8192u) != 0u;
                let ink = select(textureSampleLevel(atlas, samp, uv, 0.0), textureSampleLevel(color_atlas, samp, uv, 0.0), is_color);
                pill_col = bar_text(pill_col, v.fg, ink, is_color);
            }

            col_rgb = mix(bar_bg, pill_col, fill_a);
        }
        return vec4<f32>(col_rgb, 1.0);
    }

    // Position inside the cell, from the fragment itself (edge quads may be stretched).
    let local = (fp - v.origin) / u.cell;
    if (any(local < vec2<f32>(0.0)) | any(local >= vec2<f32>(1.0))) {
        // Padding covered by a stretched edge cell (the clear color already fills it in layers).
        if (u.layer != 0u) {
            discard;
        }
        return vec4<f32>(unpack(u.default_bg), u.bg_opacity);
    }
    let glyph_uv = v.uv0 + local * u.cell / u.atlas_size;
    var a = textureSampleLevel(atlas, samp, glyph_uv, 0.0).r;
    let is_color = (v.flags & 8192u) != 0u;
    var emoji = vec4<f32>(0.0);
    if (is_color) {
        emoji = textureSampleLevel(color_atlas, samp, glyph_uv, 0.0);
        a = emoji.a;
    }
    let px = local * u.cell;
    let thickness = max(1.0, floor(u.cell.y / 14.0));
    let struck = ((v.flags & 8u) != 0u) & (abs(px.y - u.strike_y) <= thickness * 0.5);
    if (struck) {
        a = 1.0;
    }
    if (u.layer == 1u) {
        a = 0.0;
    }
    // Text-only layer: the glyph is blended over what is already drawn, not over v.bg.
    var base_bg = select(v.bg, v.fg, u.layer == 2u);
    // A neighbour's overhang lies under this cell's own glyph, over its
    // background. Its slot holds what comes from the left neighbour in the left
    // half and what comes from the right one in the right half.
    var total = a;
    let from_slot = select(v.spill.y, v.spill.x, local.x < 0.5);
    if ((from_slot != 0u) & (u.layer != 1u) & !((u.layer == 2u) & is_color)) {
        let slot = from_slot - 1u;
        let sxy = vec2<f32>(f32(slot % u.slots_per_row), f32(slot / u.slots_per_row));
        let s = textureSampleLevel(color_atlas, samp, (sxy + local) * u.cell / u.atlas_size, 0.0).r;
        if (s > 0.0) {
            let s_fg = select(v.spill_r, v.spill_l, local.x < 0.5);
            total = a + s * (1.0 - a);
            if (u.layer == 2u) {
                base_bg = s_fg;
                a = a / total;
            } else {
                base_bg = linear_to_srgb(mix(srgb_to_linear(v.bg), srgb_to_linear(s_fg), s));
            }
        }
    }
    // Set by overlays that cover the pixel completely (cursor, dividers, bars).
    var solid = false;
    var cell_color: vec3<f32>;
    if (a <= 0.0) {
        cell_color = base_bg;
    } else if (a >= 1.0) {
        cell_color = v.fg;
    } else {
        let fg_lin = srgb_to_linear(v.fg);
        let bg_lin = srgb_to_linear(base_bg);
        let cell_lin = mix(bg_lin, fg_lin, a);
        cell_color = linear_to_srgb(cell_lin);
    }
    if (is_color & !struck & (a > 0.0)) {
        // Premultiplied over the background; the text layer blends it itself.
        cell_color = select(emoji.rgb + base_bg * (1.0 - a), emoji.rgb / a, u.layer == 2u);
    }

    // How much of the pixel is ink, the overhang included.
    a = select(max(a, total), total, u.layer == 2u);
    var ul_cov = 0.0;
    if (u.layer != 1u) {
        ul_cov = underline_coverage(v.flags & 7u, px, thickness);
    }
    if (ul_cov > 0.0) {
        cell_color = linear_to_srgb(mix(srgb_to_linear(cell_color), srgb_to_linear(v.ul), ul_cov));
        a = max(a, ul_cov);
    }

    // Non-block cursor styling (1=block handled in vs_main, 2=bar, 3=underline, 4=block_hollow)
    let c_style = (v.flags >> 8u) & 7u;
    if (c_style != 0u) {
        let cursor_color = cursor_rgb();
        if (c_style == 2u) {
            // Bar cursor: vertical beam on left edge of cell
            if (local.x * u.cell.x <= 2.0) {
                cell_color = cursor_color;
                solid = true;
            }
        } else if (c_style == 3u) {
            // Underline cursor: horizontal line at bottom of cell
            if (local.y * u.cell.y >= u.cell.y - 2.0) {
                cell_color = cursor_color;
                solid = true;
            }
        } else if (c_style == 4u) {
            // Block hollow: outline border
            let lx = local.x * u.cell.x;
            let ly = local.y * u.cell.y;
            if ((lx <= 1.5) | (lx >= u.cell.x - 1.5) | (ly <= 1.5) | (ly >= u.cell.y - 1.5)) {
                cell_color = cursor_color;
                solid = true;
            }
        }
    }


    var on_divider = false;
    let is_div_r = (v.flags & 16u) != 0u;
    let is_div_b = (v.flags & 32u) != 0u;
    let fixed_bottom = (v.flags & 2048u) != 0u;
    let is_div_act = (v.flags & 64u) != 0u;
    if (is_div_r | is_div_b | fixed_bottom) {
        let div_color = select(
            vec3<f32>(0.208, 0.212, 0.251), // #353640 subtle inactive divider
            vec3<f32>(0.420, 0.451, 0.549), // #6b738c active pane divider
            is_div_act,
        );
        let rx = local.x * u.cell.x;
        let ry = local.y * u.cell.y;
        if (is_div_r & (rx >= u.cell.x - 1.0)) {
            cell_color = div_color;
            on_divider = true;
        }
        if ((fixed_bottom & (fp.y >= v.clip_y.y - 1.0)) | (is_div_b & (ry >= u.cell.y - 1.0))) {
            cell_color = div_color;
            on_divider = true;
        }
    }

    // OSC 9;4 progress: a thin bar along the top of the active pane. Placed by
    // pixel, not by cell: the cells of a pane scrolled by part of a row move
    // under the bar, which stays at the top of the pane.
    let p_state = u.progress >> 8u;
    var bands = (u.tab_flags >> 1u) & 3u;
    if ((bands == 0u) & ((u.tab_info & 0xFFFFu) > 0u)) {
        bands = 1u;
    }
    let bar_y = fp.y - (f32(u.progress_row + bands) * u.cell.y + u.offset.y);
    if ((p_state != 0u) & ((v.flags & 128u) == 0u)
        & (u.progress_cols > 0u)
        & (v.col >= u.progress_col) & (v.col < u.progress_col + u.progress_cols)
        & (bar_y >= 0.0) & (bar_y < max(2.0, floor(u.cell.y / 8.0)))) {
        let x = (f32(v.col - u.progress_col) + local.x) / f32(max(u.progress_cols, 1u));
        // Indeterminate (3) has no percentage: a full, dimmer bar (no animation, 0% idle CPU).
        let filled = (p_state == 3u) | (x * 100.0 < f32(u.progress & 255u));
        var bar = vec3<f32>(0.36, 0.56, 0.98);
        if (p_state == 2u) {
            bar = vec3<f32>(0.93, 0.33, 0.36);
        } else if (p_state == 4u) {
            bar = vec3<f32>(0.95, 0.76, 0.30);
        } else if (p_state == 3u) {
            bar = vec3<f32>(0.30, 0.42, 0.68);
        }
        if (filled) {
            cell_color = bar;
            solid = true;
        }
    }

    // Unfocused splits fade toward the fill color.
    if (((v.flags & 4096u) != 0u) & (u.unfocused_dim > 0.0)) {
        let fill = select(unpack(u.default_bg), unpack(u.unfocused_fill), (u.unfocused_fill & 1u) != 0u);
        cell_color = mix(cell_color, fill, u.unfocused_dim);
    }

    var out_alpha = 1.0;
    let def_bg = unpack(u.default_bg);
    let default_cell = !on_divider & ((v.flags & 128u) == 0u) & (c_style != 1u)
        & (abs(v.bg.r - def_bg.r) < 0.002) & (abs(v.bg.g - def_bg.g) < 0.002) & (abs(v.bg.b - def_bg.b) < 0.002);
    if (u.layer == 2u) {
        // Only ink: glyph coverage, or full for the overlays.
        out_alpha = select(a, 1.0, solid | on_divider);
        if (out_alpha <= 0.0) {
            discard;
        }
    } else if (default_cell) {
        if ((u.layer == 1u) & !solid) {
            // The clear color is the default background; images below may show here.
            discard;
        }
        out_alpha = mix(u.bg_opacity, 1.0, a);
    }

    return vec4<f32>(cell_color, out_alpha);
}

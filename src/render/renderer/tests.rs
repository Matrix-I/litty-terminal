use super::ui::scrollbar::SCROLLBAR_OVERLAY;
use super::swapchain_outdated;
use crate::render::backend::{self, CommandEncoder, Texture, TextureFormat};

#[test]
#[ignore = "requires a Metal/Vulkan adapter; run explicitly for GPU pixel verification"]
fn precise_scroll_gpu_pixels() {
    let _gpu = crate::render::backend::TEST_GPU.lock();
    use super::*;
    let (device, queue) = backend::shared_device_and_queue();
    for flip_y in [0, 1] {
        let format = TextureFormat::Rgba8Unorm;
        let pipelines = backend::shared_pipelines(&device, format);
        let texture = Texture::new(&device, 64, 48, format, true);
        let dummy = backend::blank_texture(&device, &queue, 16, TextureFormat::R8Unorm);
        let dummy_color = backend::blank_texture(&device, &queue, 16, TextureFormat::Rgba8Unorm);
        let sampler = device.nearest_sampler();
        let uniforms = Uniforms {
            screen: [64.0, 48.0],
            cell: [16.0, 16.0],
            atlas_size: [16.0, 16.0],
            offset: [0.0, 8.0],
            cols: 4,
            slots_per_row: 1,
            bg_opacity: 1.0,
            pane_count: 2,
            flip_y,
            ..Default::default()
        };
        let viewports = [
            Viewport { cols: 3, rows: 2, extra_start: 8, shift: -12.0, top: 8.0, bottom: 40.0, divider: 1, ..Default::default() },
            Viewport { col: 3, cols: 1, rows: 2, extra_start: 11, top: 8.0, bottom: 40.0, ..Default::default() },
        ];
        let viewport_buf = HostBuffer::from_slice(&device, &viewports);
        let mut cells = Vec::new();
        for bg in [0xFF00_0080, 0x00FF_0080, 0x0000_FF80] {
            cells.extend([Instance { bg, ..Default::default() }; 4]);
        }
        cells.push(Instance { glyph: 54.0f32.to_bits(), fg: 12.0f32.to_bits(), bg: SCROLLBAR_OVERLAY | (24 << 8) });
        let instances = HostBuffer::from_slice(&device, &cells);
        let mut encoder = CommandEncoder::new(&queue);
        {
            let mut pass = encoder.begin_render_pass(texture.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0]));
            pass.draw_cells(
                &pipelines.cells,
                &instances,
                &uniforms,
                &viewport_buf,
                &dummy,
                &dummy_color,
                sampler,
                cells.len() as u32,
            );
        }
        encoder.submit_and_wait();
        let mut pixels = vec![0u8; 256 * 48];
        texture.read_pixels(&mut pixels, 256);
        let rgb = |x: usize, y: usize| {
            let y = if flip_y == 0 { y } else { 47 - y };
            pixels[y * 256 + x * 4..y * 256 + x * 4 + 3].to_vec()
        };
        assert_eq!(rgb(32, 7), [0, 0, 0]); // top clipping
        assert_eq!(rgb(32, 10), [255, 0, 0]);
        assert_eq!(rgb(32, 20), [0, 255, 0]);
        assert_eq!(rgb(32, 35), [0, 0, 255]); // additional bottom row
        assert_eq!(rgb(32, 39), [53, 54, 64]); // split divider stays fixed
        assert_eq!(rgb(32, 40), [0, 0, 0]); // bottom clipping
        assert_eq!(rgb(53, 20), [255, 0, 0]); // adjacent pane is stationary; exactly 10px width
        assert_ne!(rgb(63, 24), [0, 255, 0]); // flush against right edge
        assert_eq!(rgb(54, 12), [255, 0, 0]); // rounded top-left corner
        if flip_y == 0 && let Some(path) = std::env::var_os("LITTY_SCROLL_TEST_IMAGE") {
            let data = crate::terminal::graphics::png::encode_test_png(64, 48, 6, &pixels);
            std::fs::write(path, data).unwrap();
        }
    }
}

/// Two empty default-background cells, then two with an explicit red
/// background, drawn as `Renderer::submit` draws a frame at
/// `background-opacity` 0.5 over a #203040 default background, then its
/// `output_alpha` passes (`premultiply`, `corners`; none when both are
/// false). Returns the RGBA rows, top first; `None` without a GPU.
fn render_translucent_frame(premultiply: bool, corners: bool) -> Option<Vec<u8>> {
    let _gpu = crate::render::backend::TEST_GPU.lock();
    use super::*;
    let (device, queue) = backend::shared_device_and_queue();
    if !device.has_gpu() {
        eprintln!("no GPU; skipping");
        return None;
    }
    let format = TextureFormat::Rgba8Unorm;
    let pipelines = backend::shared_pipelines(&device, format);
    let texture = Texture::new(&device, 64, 16, format, true);
    let dummy = backend::blank_texture(&device, &queue, 16, TextureFormat::R8Unorm);
    let dummy_color = backend::blank_texture(&device, &queue, 16, TextureFormat::Rgba8Unorm);
    let sampler = device.nearest_sampler();
    let opacity = 0.5;
    let uniforms = Uniforms {
        screen: [64.0, 16.0],
        cell: [16.0, 16.0],
        atlas_size: [16.0, 16.0],
        cols: 4,
        slots_per_row: 1,
        bg_opacity: opacity,
        default_bg: 0x2030_4000,
        pane_count: 1,
        // As `Renderer::submit` passes `corner_radius` to the corner shader.
        tab_pad: [0, 6.0f32.to_bits(), 0],
        ..Default::default()
    };
    // No scroll-in row: `extra_start` past the cells.
    let viewports = [Viewport { cols: 4, rows: 1, extra_start: 4, bottom: 16.0, ..Default::default() }];
    let viewport_buf = HostBuffer::from_slice(&device, &viewports);
    let explicit_red = Instance { bg: 0xFF00_0080, ..Default::default() };
    let cells = [Instance::default(), Instance::default(), explicit_red, explicit_red];
    let instances = HostBuffer::from_slice(&device, &cells);
    let mut encoder = CommandEncoder::new(&queue);
    {
        // As `Renderer::submit` clears a translucent frame.
        let clear = [0x20 as f64 / 255.0, 0x30 as f64 / 255.0, 0x40 as f64 / 255.0, opacity as f64];
        let mut pass = encoder.begin_render_pass(texture.raw_ptr(), Some(clear));
        pass.draw_cells(&pipelines.cells, &instances, &uniforms, &viewport_buf, &dummy, &dummy_color, sampler, 4);
    }
    if premultiply || corners {
        let mut pass = encoder.begin_render_pass(texture.raw_ptr(), None);
        super::frame::output_alpha(&mut pass, &pipelines, &uniforms, premultiply, corners);
    }
    encoder.submit_and_wait();
    let mut pixels = vec![0u8; 256 * 16];
    texture.read_pixels(&mut pixels, 256);
    Some(pixels)
}

/// RGBA of pixel (`x`, `y`) of a 64-pixel-wide frame from `render_translucent_frame`.
fn rgba(frame: &[u8], x: usize, y: usize) -> &[u8] {
    &frame[y * 256 + x * 4..][..4]
}

fn near(got: &[u8], want: [u8; 4]) -> bool {
    got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1)
}

/// `background-opacity`: the frame is cleared to the default background at
/// that opacity, and empty default-background cells drawn over it must keep
/// it. Blending their alpha over the clear's stacked it (0.5 came out 0.75).
#[test]
fn default_background_cells_keep_the_configured_opacity() {
    let Some(frame) = render_translucent_frame(false, false) else { return };
    let alpha = rgba(&frame, 8, 8)[3];
    assert!(alpha.abs_diff(128) <= 1, "default background alpha {alpha}, expected about 128");
    assert_eq!(rgba(&frame, 8, 8)[..3], [0x20, 0x30, 0x40], "default background color");
    assert_eq!(rgba(&frame, 40, 8), [255, 0, 0, 255], "an explicit background stays opaque");
}

/// Compositors (premultiplied Vulkan surfaces, non-opaque `CAMetalLayer`s)
/// read the frame as premultiplied: a straight #203040 at half opacity
/// showed as #203040 plus half the desktop, brighter than configured.
/// Only a translucent frame on a compositor that reads premultiplied alpha
/// is premultiplied; straight-alpha compositors would show it too dark.
#[test]
fn only_a_translucent_frame_for_a_premultiplied_compositor_is_premultiplied() {
    use super::frame::needs_premultiply;
    assert!(needs_premultiply(0.5, true));
    assert!(!needs_premultiply(0.5, false), "straight-alpha compositor");
    assert!(!needs_premultiply(1.0, true), "opaque frame");
    assert!(!needs_premultiply(1.0, false));
}

#[test]
fn a_translucent_frame_is_presented_premultiplied() {
    let Some(frame) = render_translucent_frame(true, false) else { return };
    assert!(near(rgba(&frame, 8, 8), [0x10, 0x18, 0x20, 128]), "default background {:?}", rgba(&frame, 8, 8));
    assert_eq!(rgba(&frame, 40, 8), [255, 0, 0, 255], "opaque pixels are unchanged");
}

/// Corners fade after the premultiply, so every pixel of the default
/// background, the partly cut anti-aliased corner edge included, is the
/// background color times its alpha. Fading first would scale that edge's
/// color by the cut twice.
#[test]
fn rounded_corners_fade_a_premultiplied_frame() {
    let Some(frame) = render_translucent_frame(true, true) else { return };
    assert_eq!(rgba(&frame, 0, 0), [0, 0, 0, 0], "outside the rounded corner");
    let mut edge = 0;
    // The two default-background cells: x 0..32.
    for y in 0..16 {
        for x in 0..32 {
            let p = rgba(&frame, x, y);
            let a = u32::from(p[3]);
            for (c, straight) in p[..3].iter().zip([0x20u32, 0x30, 0x40]) {
                let want = (straight * a + 127) / 255;
                assert!(u32::from(*c).abs_diff(want) <= 1, "({x}, {y}) {p:?} is not premultiplied");
            }
            edge += usize::from(a > 0 && a < 128);
        }
    }
    assert!(edge > 0, "the corner has a partly cut edge to check");
}

#[test]
fn test_shader_compilation_and_pipelines() {
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, _queue) = backend::shared_device_and_queue();
    let _pipes_bgra = backend::shared_pipelines(&device, TextureFormat::Bgra8Unorm);
    let _pipes_rgba = backend::shared_pipelines(&device, TextureFormat::Rgba8Unorm);
}

#[test]
fn test_uniforms_layout_matches_shader() {
    assert_eq!(std::mem::size_of::<super::Uniforms>(), 208);
    assert_eq!(std::mem::size_of::<super::Viewport>(), 40);
    assert_eq!(std::mem::size_of::<super::Instance>(), 12);
    assert_eq!(std::mem::offset_of!(super::Uniforms, tab_shifts), 144, "uniform arrays need 16-byte alignment");
}

#[test]
fn test_tab_bar_action_variants() {
    use super::TabBarAction;
    assert_eq!(TabBarAction::Select(0), TabBarAction::Select(0));
    assert_eq!(TabBarAction::CloseTab(1), TabBarAction::CloseTab(1));
    assert_ne!(TabBarAction::Select(0), TabBarAction::CloseTab(0));
    assert_eq!(TabBarAction::NewTab, TabBarAction::NewTab);
}

/// Tab bar geometry of an 80-column window with 10x20 px cells and no title bar band (macOS).
fn strip_only(tabs: usize) -> super::TabBarHit {
    super::TabBarHit { titlebar: false, tabs, bar_h: 20.0 * super::TAB_BAR_CELLS, strip_top: 0.0, cols: 80, shifts: [0; super::MAX_SHIFTED_TABS], dragged: None }
}

#[test]
fn a_lone_tab_has_no_strip_to_click() {
    // macOS with one tab draws no strip: the first terminal row starts at the top
    // of the window, so its clicks (double-click to select, a click near the
    // traffic lights) must reach the terminal, not select or close the tab.
    let hit = strip_only(1);
    assert_eq!(hit.action(30, 10.0), None, "double-click on the first row");
    assert_eq!(hit.action(1, 10.0), None, "click under the close button must not close the tab");
}

#[test]
fn two_tabs_keep_their_strip_actions() {
    let hit = strip_only(2);
    assert_eq!(hit.action(1, 10.0), Some(super::TabBarAction::CloseTab(0)));
    assert_eq!(hit.action(50, 10.0), Some(super::TabBarAction::Select(1)));
    assert_eq!(hit.action(79, 10.0), Some(super::TabBarAction::NewTab));
    assert_eq!(hit.action(50, 40.0), None, "below the strip");
}

#[test]
fn the_last_tab_ends_where_the_new_tab_button_starts() {
    use super::TabBarAction::{CloseTab, NewTab, Select};
    // 80 columns, 3 tabs: 0..27, 27..53, 53..78, button 78..80.
    let hit = strip_only(3);
    assert_eq!(hit.action(26, 10.0), Some(Select(0)));
    assert_eq!(hit.action(27, 10.0), Some(CloseTab(1)));
    assert_eq!(hit.action(30, 10.0), Some(Select(1)));
    assert_eq!(hit.action(53, 10.0), Some(CloseTab(2)), "close button at the last tab's left edge");
    assert_eq!(hit.action(77, 10.0), Some(Select(2)), "last column of the shortened last tab");
    assert_eq!(hit.action(78, 10.0), Some(NewTab), "first button column");
    assert_eq!(hit.action(79, 10.0), Some(NewTab));
    // Two tabs split at the window's middle, like a 50/50 pane split.
    let hit = strip_only(2);
    assert_eq!(hit.action(39, 10.0), Some(Select(0)));
    assert_eq!(hit.action(43, 10.0), Some(Select(1)));
    assert_eq!(hit.action(40, 10.0), Some(CloseTab(1)));
}

#[test]
fn the_title_bar_band_stays_clickable_with_a_lone_tab() {
    let hit = super::TabBarHit { titlebar: true, ..strip_only(1) };
    assert_eq!(hit.action(30, 10.0), Some(super::TabBarAction::TitleBar));
    assert_eq!(hit.action(79, 10.0), Some(super::TabBarAction::Control(super::WindowControl::Close)));
    assert_eq!(hit.action(30, 50.0), None, "no strip under the title bar with one tab");
}

/// Skip a test that needs an X11 window and a presentable swapchain. CI
/// provides both (Xvfb, lavapipe) and sets `LITTY_REQUIRE_X11`, so there a
/// missing one fails instead of passing unnoticed.
#[cfg(target_os = "linux")]
fn skip_x11_test(reason: &str) {
    assert!(std::env::var_os("LITTY_REQUIRE_X11").is_none(), "LITTY_REQUIRE_X11 is set, but {reason}");
    eprintln!("{reason}; skipping");
}

/// On X11 the surface dictates the swapchain size, which can differ from the
/// size the last `Resized` event reported (the window moves on during a drag
/// resize). The frame must be laid out for the swapchain it is drawn into, or
/// its pixels are stretched over the viewport.
#[cfg(target_os = "linux")]
#[test]
fn the_frame_is_laid_out_for_the_swapchain_not_a_stale_window_size() {
    use std::sync::Arc;
    use crate::render::window::RenderWindow;
    let _gpu = crate::render::backend::TEST_GPU.lock();
    if std::env::var_os("DISPLAY").is_none() || std::env::var("LITTY_BACKEND").is_ok_and(|b| b == "wayland") {
        skip_x11_test("no X11 surface");
        return;
    }
    let Some(window) = crate::test_window::native_window("litty-extent-test", 200.0, 100.0) else {
        skip_x11_test("no X11 window");
        return;
    };
    let window: Arc<dyn RenderWindow> = Arc::from(window);
    let real = window.inner_size();
    let font = crate::render::atlas::load_font(&[]);
    let mut renderer = super::Renderer::new(Arc::clone(&window), font, 14.0, 1.0, 0);
    if (renderer.config.width, renderer.config.height) != real {
        skip_x11_test("no presentable swapchain here");
        return;
    }
    renderer.resize(real.0 + 120, real.1 + 40);
    assert_eq!((renderer.config.width, renderer.config.height), real,
        "the frame must use the swapchain's extent, which X11 keeps at the window's real size");
}

/// A window manager ends a drag resize with a ConfigureNotify of the size
/// already reported, and focus changes resize to the current size too.
/// Rebuilding the swapchain then waits for the GPU to go idle for nothing,
/// a visible stall right as the mouse is released.
#[cfg(target_os = "linux")]
#[test]
fn resizing_to_the_same_size_keeps_the_swapchain() {
    use std::sync::Arc;
    use crate::render::window::RenderWindow;
    let _gpu = crate::render::backend::TEST_GPU.lock();
    if std::env::var_os("DISPLAY").is_none() || std::env::var("LITTY_BACKEND").is_ok_and(|b| b == "wayland") {
        skip_x11_test("no X11 surface");
        return;
    }
    let Some(window) = crate::test_window::native_window("litty-same-size-test", 200.0, 100.0) else {
        skip_x11_test("no X11 window");
        return;
    };
    let window: Arc<dyn RenderWindow> = Arc::from(window);
    let real = window.inner_size();
    let font = crate::render::atlas::load_font(&[]);
    let mut renderer = super::Renderer::new(Arc::clone(&window), font, 14.0, 1.0, 0);
    let swapchain = renderer.surface.swapchain_for_test();
    if swapchain == 0 {
        skip_x11_test("no presentable swapchain here");
        return;
    }
    renderer.resize(real.0, real.1);
    assert_eq!(renderer.surface.swapchain_for_test(), swapchain, "the same size rebuilt the swapchain");
    // A size the window never reached: X11 keeps the swapchain at the real
    // size. Back at that size, the swapchain already fits: no rebuild, even
    // though the last requested size differs.
    renderer.resize(real.0 + 120, real.1 + 40);
    let fitted = renderer.surface.swapchain_for_test();
    renderer.resize(real.0, real.1);
    assert_eq!(renderer.surface.swapchain_for_test(), fitted, "a swapchain already at the size was rebuilt");
    renderer.shrink_drawables();
    assert_eq!(renderer.surface.swapchain_for_test(), 0, "shrinking releases the swapchain");
    renderer.resize(real.0, real.1);
    assert_ne!(renderer.surface.swapchain_for_test(), 0, "a shrunk window gets its drawables back at the same size");
}

#[test]
fn the_same_size_again_keeps_the_swapchain() {
    assert!(!swapchain_outdated((1600, 1000), (1600, 1000)));
}

#[test]
fn a_shrunk_window_gets_its_drawables_back() {
    assert!(swapchain_outdated((1, 1), (1600, 1000)));
}

#[test]
fn a_surface_left_at_a_size_the_drag_passed_through_is_rebuilt() {
    // X11 configured the drawables at the window's size mid-drag (1720x1040);
    // the drag ends back at the size last requested.
    assert!(swapchain_outdated((1720, 1040), (1600, 1000)));
}

/// An IME composition in the history bar: it changes the pixels of its cells at
/// the query caret and nothing else, and a frame without it restores them.
/// Builds the popup and composition as `collect_overlays` does.
#[test]
fn a_preedit_in_the_history_bar_is_drawn_and_cleared() {
    use super::*;
    use crate::render::atlas::{load_font, Atlas};
    use crate::terminal::history::SortMode;
    const COLS: usize = 60;
    const ROWS: usize = 16;
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = backend::shared_device_and_queue();
    if !device.has_gpu() {
        eprintln!("no GPU; skipping");
        return;
    }
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    let (cw, ch) = (atlas.cell_w as usize, atlas.cell_h as usize);
    let (width, height) = (COLS * cw, ROWS * ch);
    let format = TextureFormat::Rgba8Unorm;
    let pipelines = backend::shared_pipelines(&device, format);
    let texture = Texture::new(&device, width as u32, height as u32, format, true);
    let items = std::collections::VecDeque::new();
    let view = crate::render::HistoryView {
        is_open: true,
        query: "ls",
        selected: 0,
        scroll_offset: 0,
        sort_mode: SortMode::Relevance,
        items: &items,
        filtered: &[],
        notice: None,
    };
    let geometry = ui::history_popup::geometry(COLS, 0, ROWS).unwrap();
    let mut instances = vec![Instance::default(); COLS * ROWS];
    let mut render = |preedit: &str| {
        let mut dirty = ui::DirtyRows::NONE;
        let mut cells = ui::Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: COLS };
        let preedit_cells = ui::preedit::display_cells(preedit);
        let caret = ui::history_popup::build(&mut cells, geometry, ROWS, &view, preedit_cells, &mut dirty);
        let anchor = frame::preedit_anchor(Some((0, 0)), caret, None, COLS);
        frame::draw_preedit(&mut cells, preedit, anchor, ROWS, &mut dirty);
        let (underline_y, strike_y) = atlas.decoration_offsets();
        let uniforms = Uniforms {
            screen: [width as f32, height as f32],
            cell: [cw as f32, ch as f32],
            atlas_size: [atlas.size as f32; 2],
            cols: COLS as u32,
            slots_per_row: atlas.slots_per_row,
            bg_opacity: 1.0,
            underline_y,
            strike_y,
            pane_count: 1,
            ..Default::default()
        };
        let viewports = [Viewport { cols: COLS as u32, rows: ROWS as u32, extra_start: (COLS * ROWS) as u32, bottom: height as f32, ..Default::default() }];
        let viewport_buf = HostBuffer::from_slice(&device, &viewports);
        let instance_buf = HostBuffer::from_slice(&device, &instances);
        let mut encoder = CommandEncoder::new(&queue);
        {
            let mut pass = encoder.begin_render_pass(texture.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0]));
            pass.draw_cells(&pipelines.cells, &instance_buf, &uniforms, &viewport_buf, &atlas.texture, &atlas.color_texture, device.nearest_sampler(), (COLS * ROWS) as u32);
        }
        encoder.submit_and_wait();
        let mut pixels = vec![0u8; width * height * 4];
        texture.read_pixels(&mut pixels, (width * 4) as u32);
        (pixels, anchor.unwrap())
    };

    let (before, _) = render("");
    let (composing, anchor) = render("xy");
    let (after, _) = render("");
    assert!(anchor.in_bar, "the composition belongs to the bar");
    let (x0, y0, ..) = geometry;
    // The popup's second row, after the border, prompt and the query "ls".
    assert_eq!(anchor.at, (x0 + 6, y0 + 1));
    let cell = |frame: &[u8], col: usize, row: usize| -> Vec<u8> {
        (row * ch..(row + 1) * ch)
            .flat_map(|y| frame[(y * width + col * cw) * 4..][..cw * 4].to_vec())
            .collect()
    };
    for row in 0..ROWS {
        for col in 0..COLS {
            let composed = row == anchor.at.1 && (anchor.at.0..anchor.at.0 + 2).contains(&col);
            assert_eq!(cell(&before, col, row) != cell(&composing, col, row), composed, "cell ({col}, {row})");
        }
    }
    assert!(before == after, "clearing the composition restores the frame");
}

/// The history popup's notice replaces the separator below the query: whole
/// where it fits, cut before the right border on the narrowest popup.
#[test]
fn the_history_notice_stays_inside_the_popup() {
    use super::*;
    use crate::render::atlas::{load_font, Atlas};
    use crate::terminal::history::SortMode;
    const ROWS: usize = 12;
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = backend::shared_device_and_queue();
    if !device.has_gpu() {
        eprintln!("no GPU; skipping");
        return;
    }
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    let line = atlas.slot(&queue, '─' as u32) as u32;
    let items = std::collections::VecDeque::new();
    let notice = "Not found in the files Litty reads; your shell may save it";
    let padded = format!(" {notice} ");
    for (cols, shown) in [(30, 25), (100, padded.len())] {
        let geometry = ui::history_popup::geometry(cols, 0, ROWS).unwrap();
        let mut frame = |notice| {
            let view = crate::render::HistoryView {
                is_open: true, query: "ls", selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &[], notice,
            };
            let mut instances = vec![Instance::default(); cols * ROWS];
            let mut cells = ui::Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols };
            let mut dirty = ui::DirtyRows::NONE;
            ui::history_popup::build(&mut cells, geometry, ROWS, &view, 0, &mut dirty);
            instances.iter().map(|i| i.glyph).collect::<Vec<_>>()
        };
        let (plain, noticed) = (frame(None), frame(Some(notice)));
        let (x0, y0, popup_w, ..) = geometry;
        let row = (y0 + 2) * cols;
        assert!(plain[row + x0 + 1..row + x0 + popup_w - 1].iter().all(|&glyph| glyph == line), "{cols} columns: a plain separator");
        let mut expected = plain;
        for (i, c) in padded.chars().take(shown).enumerate() {
            expected[row + x0 + 2 + i] = atlas.slot(&queue, c as u32) as u32;
        }
        assert!(noticed == expected, "{cols} columns: only the notice's cells differ");
    }
}

/// Whole frames of a real `Renderer` with `custom-shader` files, read back
/// from the drawable it presents to. The window is a bare `NSView`, so no
/// screen (or screen recording permission) is needed.
#[cfg(target_os = "macos")]
mod custom_shader_pixels {
    use std::ffi::{c_char, c_void, CStr};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::sync::{Arc, Once};

    use super::super::{RenderPane, Renderer};
    use crate::render::window::{RawHandle, RenderWindow};
    use crate::render::PaneRect;
    use crate::terminal::grid::Grid;
    use crate::terminal::search::SearchBar;

    type Id = *mut c_void;

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_retain(obj: Id) -> Id;
        fn objc_release(obj: Id);
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra_bytes: usize) -> Id;
        fn objc_registerClassPair(class: Id);
        fn class_addMethod(class: Id, name: Id, imp: *const (), types: *const c_char) -> bool;
        fn class_getMethodImplementation(class: Id, name: Id) -> *const ();
        fn object_setClass(obj: Id, class: Id) -> Id;
    }

    /// The texture of the last drawable the watched layer handed out, retained.
    static DRAWN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    /// `-nextDrawable` of the watched layer: `CAMetalLayer`'s, keeping the
    /// texture so the test can read what the renderer then draws into it.
    unsafe extern "C" fn next_drawable(layer: Id, cmd: Id) -> Id {
        // SAFETY: `cmd` is `nextDrawable`, which `CAMetalLayer` implements;
        // the drawable's texture is retained until `draw` releases it.
        unsafe {
            let base = objc_getClass(c"CAMetalLayer".as_ptr());
            let f: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(class_getMethodImplementation(base, cmd));
            let drawable = f(layer, cmd);
            if !drawable.is_null() {
                let previous = DRAWN.swap(objc_retain(send(drawable, c"texture")), Ordering::SeqCst);
                if !previous.is_null() {
                    objc_release(previous);
                }
            }
            drawable
        }
    }

    /// Make `view`'s layer readable and watch its drawables. Only this layer
    /// changes class, so the renderer itself is untouched.
    fn watch_layer(view: Id) {
        static REGISTER: Once = Once::new();
        let name = c"LittyTestMetalLayer";
        // SAFETY: the subclass adds no instance variables, so an existing
        // `CAMetalLayer` may take it on.
        unsafe {
            REGISTER.call_once(|| {
                let class = objc_allocateClassPair(objc_getClass(c"CAMetalLayer".as_ptr()), name.as_ptr(), 0);
                assert!(!class.is_null());
                assert!(class_addMethod(class, sel(c"nextDrawable"), next_drawable as *const (), c"@@:".as_ptr()));
                objc_registerClassPair(class);
            });
            let layer = send(view, c"layer");
            object_setClass(layer, objc_getClass(name.as_ptr()));
            // A framebuffer-only drawable cannot be read back.
            let f: unsafe extern "C" fn(Id, Id, bool) = std::mem::transmute(objc_msgSend as *const ());
            f(layer, sel(c"setFramebufferOnly:"), false);
        }
    }

    fn sel(name: &CStr) -> Id {
        // SAFETY: registering a selector name is always valid.
        unsafe { sel_registerName(name.as_ptr()) }
    }

    /// `[receiver name]`, returning an object.
    unsafe fn send(receiver: Id, name: &CStr) -> Id {
        // SAFETY: the caller sends a selector that takes nothing and returns an object.
        unsafe {
            let f: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as *const ());
            f(receiver, sel(name))
        }
    }

    struct ViewWindow(Id);
    // SAFETY: the test uses the view on its own thread only.
    unsafe impl Send for ViewWindow {}
    unsafe impl Sync for ViewWindow {}

    impl RenderWindow for ViewWindow {
        fn raw_handle(&self) -> Option<RawHandle> {
            Some(RawHandle::AppKit { ns_view: self.0 })
        }
        fn scale_factor(&self) -> f64 {
            1.0
        }
        fn inner_size(&self) -> (u32, u32) {
            (W as u32, H as u32)
        }
        fn pre_present_notify(&self) {}
        fn present_skipped(&self) {}
    }

    const W: usize = 160;
    const H: usize = 96;

    /// Pixels of one frame, top row first.
    struct Frame(Vec<u8>);

    impl Frame {
        /// The three color channels (the alpha byte is left out).
        fn color(&self, x: usize, y: usize) -> [u8; 3] {
            let i = (y * W + x) * 4;
            [self.0[i], self.0[i + 1], self.0[i + 2]]
        }

        /// Every pixel is `want(y, plain pixel)` of `plain`'s at the same position.
        fn assert_maps(&self, plain: &Frame, what: &str, want: impl Fn(usize, u8) -> f32) {
            if let Some((worst, x, y)) = self.worst(plain, &want) {
                assert!(
                    worst <= 2.0,
                    "{what}: off by {worst} at ({x}, {y}): got {:?}, plain {:?}",
                    self.color(x, y),
                    plain.color(x, y)
                );
            }
        }

        /// The largest channel error against `want`, and where it is.
        fn worst(&self, plain: &Frame, want: &impl Fn(usize, u8) -> f32) -> Option<(f32, usize, usize)> {
            (0..H)
                .flat_map(|y| (0..W).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let error = (0..3)
                        .map(|c| (f32::from(self.color(x, y)[c]) - want(y, plain.color(x, y)[c])).abs())
                        .fold(0.0, f32::max);
                    (error, x, y)
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
        }

        /// The frame is `scanlines.glsl` over `input(plain)` at some `iTime`:
        /// the time of a real frame is not known, so any phase may fit.
        fn assert_scanlines(&self, plain: &Frame, what: &str, input: impl Fn(u8) -> f32) {
            let best = (0..630)
                .map(|step| {
                    let phase = step as f32 * 0.01;
                    let want = |y: usize, c: u8| {
                        // `fragCoord` counts from the bottom, at pixel centers.
                        let frag_y = H as f32 - (y as f32 + 0.5);
                        input(c) * (0.85 + 0.15 * (frag_y * 1.5 + phase).sin())
                    };
                    self.worst(plain, &want).map_or(f32::MAX, |w| w.0)
                })
                .fold(f32::MAX, f32::min);
            assert!(best <= 2.0, "{what}: no time fits, best error {best}");
        }
    }

    /// One frame as the app draws it, read back once the GPU is done.
    fn draw(renderer: &mut Renderer, panes: &[RenderPane]) -> Frame {
        let search = SearchBar::new();
        assert!(renderer.render_panes(panes, None, None, true, None, &search, "", None, &[], &[]));
        Frame(read_back(renderer, W, H))
    }

    /// The pixels of the `width` x `height` frame just drawn.
    fn read_back(renderer: &mut Renderer, width: usize, height: usize) -> Vec<u8> {
        assert!(renderer.surface.wait_gpu_idle(std::time::Duration::from_secs(5)), "the GPU failed the frame");
        let texture = DRAWN.swap(std::ptr::null_mut(), Ordering::SeqCst);
        assert!(!texture.is_null(), "the frame took no drawable");

        #[repr(C)]
        struct Region {
            origin: [usize; 3],
            size: [usize; 3],
        }
        let mut pixels = vec![0u8; width * height * 4];
        // SAFETY: the texture is `width` x `height` BGRA8 and `pixels` holds all of it.
        unsafe {
            let f: unsafe extern "C" fn(Id, Id, *mut c_void, usize, Region, usize) =
                std::mem::transmute(objc_msgSend as *const ());
            f(
                texture,
                sel(c"getBytes:bytesPerRow:fromRegion:mipmapLevel:"),
                pixels.as_mut_ptr().cast(),
                width * 4,
                Region { origin: [0; 3], size: [width, height, 1] },
                0,
            );
            objc_release(texture);
        }
        pixels
    }

    #[test]
    fn custom_shaders_render_upright_and_chain() {
        let _gpu = crate::render::backend::TEST_GPU.lock();

        let dir = std::env::temp_dir().join(format!("litty-postfx-pixels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, src: &str| {
            let path = dir.join(name);
            std::fs::write(&path, src).unwrap();
            path
        };
        let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/shaders");
        let invert = examples.join("invert.glsl");
        let scanlines = examples.join("scanlines.glsl");
        let dim = write(
            "dim.glsl",
            "void dim(inout vec4 c) { c *= 0.5; }\n\
             void mainImage(out vec4 o, in vec2 f) { o = texture(iChannel0, f / iResolution.xy); dim(o); }",
        );
        // Rejected when loaded, and rejected only by the Metal compiler.
        let unknown = write("unknown.glsl", "void mainImage(out vec4 o, in vec2 f) { o = nope; }");
        let mistyped = write("mistyped.glsl", "void mainImage(out vec4 o, in vec2 f) { o = vec3(1.0); }");

        // Colored blocks and text placed so that no flip or mirror maps the
        // picture onto itself.
        let mut grid = Grid::new(64, 16);
        let mut parser = vte::Parser::new();
        for byte in "\x1b[48;2;200;40;80m    \x1b[0m\r\n \x1b[38;2;230;230;230mLq7\x1b[0m\r\n\r\n      \x1b[48;2;40;180;90m   \x1b[0m".bytes() {
            grid.feed_byte(&mut parser, byte);
        }

        // SAFETY: `[NSView new]` returns a view this test owns and releases.
        let view = unsafe { send(objc_getClass(c"NSView".as_ptr()), c"new") };
        let window: Arc<dyn RenderWindow> = Arc::new(ViewWindow(view));
        let font = crate::render::atlas::load_font(&[]);
        let mut renderer = Renderer::new(Arc::clone(&window), font, 14.0, 1.0, 0);
        watch_layer(view);
        let (cols, rows) = renderer.grid_size_for_tabs(0);
        let panes = [RenderPane {
            id: 1,
            grid: Arc::new(parking_lot::Mutex::new(grid)),
            rect: PaneRect { id: 1, col: 0, row: 0, cols, rows, has_border_right: false, has_border_bottom: false },
            is_active: true,
        }];
        let mut with = |shaders: &[&PathBuf]| {
            let paths: Vec<PathBuf> = shaders.iter().map(|p| (*p).clone()).collect();
            renderer.set_custom_shaders(&paths, None, crate::render::postfx::load_deadline());
            draw(&mut renderer, &panes)
        };

        let plain = with(&[]);
        let differs = |map: fn(usize, usize) -> (usize, usize)| {
            (0..H).any(|y| (0..W).any(|x| {
                let (mx, my) = map(x, y);
                plain.color(x, y) != plain.color(mx, my)
            }))
        };
        assert!(differs(|x, y| (x, H - 1 - y)), "the plain frame must not be symmetric top to bottom");
        assert!(differs(|x, y| (W - 1 - x, y)), "the plain frame must not be symmetric left to right");

        let inverse = |c: u8| 255.0 - f32::from(c);
        with(&[&invert]).assert_maps(&plain, "invert", |_, c| inverse(c));
        with(&[&scanlines]).assert_scanlines(&plain, "scanlines", f32::from);
        with(&[&invert, &scanlines]).assert_scanlines(&plain, "invert then scanlines", inverse);
        // An even number of passes that undo each other: upright or bust.
        with(&[&invert, &invert]).assert_maps(&plain, "invert twice", |_, c| f32::from(c));
        with(&[&dim]).assert_maps(&plain, "inout dim", |_, c| f32::from(c) * 0.5);
        with(&[&unknown, &mistyped, &invert]).assert_maps(&plain, "broken then invert", |_, c| inverse(c));

        let load = renderer.set_custom_shaders(&[unknown.clone(), mistyped.clone(), invert.clone()], None, crate::render::postfx::load_deadline());
        assert!(!load.changed, "the same pass again");
        assert_eq!(renderer.shader_passes().len(), 1);
        let problems = load.problems;
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("unknown.glsl") && problems[0].contains("nope"), "{problems:?}");
        assert!(problems[1].contains("mistyped.glsl"), "{problems:?}");

        std::fs::remove_dir_all(&dir).unwrap();
        drop(renderer);
        drop(window);
        // SAFETY: the renderer, the view's last user, is gone.
        unsafe { objc_release(view) };
    }

    /// What `Renderer::submit` puts over what: overlays over inline images,
    /// and the IME composition with a hidden cursor.
    mod overlays {
        use std::collections::VecDeque;
        use std::sync::Arc;

        use base64_payload::{clear, payload};

        use super::super::super::{ui, HistoryPopupHit, RenderPane, Renderer, TabBarAction, TabBarView};
        use super::{objc_getClass, objc_release, read_back, send, watch_layer, Id};
        use crate::render::window::{RawHandle, RenderWindow};
        use crate::render::{HistoryView, PaneRect};
        use crate::terminal::graphics::Z_BELOW_BG;
        use crate::terminal::grid::{Grid, Hyperlink};
        use crate::terminal::history::SortMode;
        use crate::terminal::search::SearchBar;

        const WIDTH: usize = 640;
        const HEIGHT: usize = 384;
        /// The image's color, as BGR(A) is symmetric for magenta.
        const MAGENTA: [u8; 3] = [255, 0, 255];

        mod base64_payload {
            /// Base64 of four opaque magenta RGBA pixels (a 2x2 image).
            pub(super) fn payload() -> &'static str {
                "/wD///8A////AP///wD//w=="
            }

            /// The same, fully transparent.
            pub(super) fn clear() -> &'static str {
                "AAAAAAAAAAAAAAAAAAAAAA=="
            }
        }

        struct View(Id);
        // SAFETY: the test uses the view on its own thread only.
        unsafe impl Send for View {}
        unsafe impl Sync for View {}

        impl RenderWindow for View {
            fn raw_handle(&self) -> Option<RawHandle> {
                Some(RawHandle::AppKit { ns_view: self.0 })
            }
            fn scale_factor(&self) -> f64 {
                1.0
            }
            fn inner_size(&self) -> (u32, u32) {
                (WIDTH as u32, HEIGHT as u32)
            }
            fn pre_present_notify(&self) {}
            fn present_skipped(&self) {}
        }

        /// Cells `(col, row, width, height)`.
        type Cells = (usize, usize, usize, usize);

        #[derive(Clone, Copy, Default)]
        struct Shown<'a> {
            preedit: &'a str,
            find: bool,
            history: bool,
            inspector: bool,
            resize: bool,
            config: bool,
            link: bool,
            tabs: bool,
            /// A title bar band above the tab strip.
            titlebar: bool,
        }

        struct Stage {
            renderer: Renderer,
            view: Id,
            _window: Arc<dyn RenderWindow>,
            cols: usize,
            rows: usize,
            /// The window size in pixels.
            size: (usize, usize),
        }

        impl Drop for Stage {
            fn drop(&mut self) {
                // SAFETY: the view came from `[NSView new]`; its layer keeps what it needs.
                unsafe { objc_release(self.view) };
            }
        }

        fn lines(title: &str) -> Vec<String> {
            vec![title.to_string(), "first line of text".to_string(), "second".to_string()]
        }

        fn link() -> Hyperlink {
            Hyperlink { spans: Vec::new(), url: "https://example.org/a".to_string(), is_path: false }
        }

        impl Stage {
            fn new() -> Self {
                // SAFETY: `[NSView new]` returns a view this stage owns and releases.
                let view = unsafe { send(objc_getClass(c"NSView".as_ptr()), c"new") };
                let window: Arc<dyn RenderWindow> = Arc::new(View(view));
                let font = crate::render::atlas::load_font(&[]);
                let renderer = Renderer::new(Arc::clone(&window), font, 14.0, 1.0, 0);
                watch_layer(view);
                let (cols, rows) = renderer.grid_size_for_tabs(0);
                Stage { renderer, view, _window: window, cols, rows, size: (WIDTH, HEIGHT) }
            }

            /// One pane filling the window, showing `text`.
            fn full_pane(&self, text: &str) -> [RenderPane; 1] {
                let mut grid = Grid::new(self.cols, self.rows);
                feed(&mut grid, text);
                let rect = PaneRect { id: 1, col: 0, row: 0, cols: self.cols, rows: self.rows, has_border_right: false, has_border_bottom: false };
                [RenderPane { id: 1, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: true }]
            }

            /// A full redraw of `panes` with the overlays of `shown`.
            fn draw(&mut self, panes: &[RenderPane], shown: Shown) -> Vec<u8> {
                self.renderer.invalidate();
                self.redraw(panes, shown)
            }

            /// The frame the app would draw now.
            fn redraw(&mut self, panes: &[RenderPane], shown: Shown) -> Vec<u8> {
                let mut search = SearchBar::new();
                search.is_open = shown.find;
                let items = VecDeque::new();
                let history = HistoryView {
                    is_open: true, query: "ls", selected: 0, scroll_offset: 0,
                    sort_mode: SortMode::Relevance, items: &items, filtered: &[], notice: None,
                };
                let inspector = lines("Inspector");
                let config = if shown.config { lines("1 config problem") } else { Vec::new() };
                let link = link();
                let titles = ["one".to_string(), "two".to_string()];
                assert!(self.renderer.render_panes(
                    panes,
                    shown.tabs.then_some(TabBarView { titlebar: shown.titlebar, ..TabBarView::new(&titles, 0) }),
                    shown.link.then_some((1, &link)),
                    true,
                    shown.history.then_some(history),
                    &search,
                    shown.preedit,
                    shown.inspector.then_some(&inspector[..]),
                    if shown.resize { &[1] } else { &[] },
                    &config,
                ));
                read_back(&mut self.renderer, self.size.0, self.size.1)
            }

            /// Resize the window as the app does on `Resized`.
            fn resize(&mut self, width: usize, height: usize) {
                self.renderer.resize(width as u32, height as u32);
                self.size = (width, height);
                (self.cols, self.rows) = self.renderer.grid_size_for_tabs(0);
            }

            /// The cells the one box or label of `shown` covers.
            fn covered(&self, panes: &[RenderPane], shown: Shown) -> Cells {
                let (cols, rows) = (self.cols, self.rows);
                if shown.find {
                    let (x, y, w) = ui::search_box::geometry(cols, 0, rows).expect("find box fits");
                    (x, y, w, 3)
                } else if shown.history {
                    let (x, y, w, h, _) = ui::history_popup::geometry(cols, 0, rows).expect("history popup fits");
                    (x, y, w, h)
                } else if shown.inspector {
                    ui::inspector::geometry(&lines("Inspector"), cols, 0, rows).expect("inspector fits")
                } else if shown.config {
                    ui::config_notice::geometry(&lines("1 config problem"), cols, 0, rows).expect("config box fits")
                } else if shown.resize {
                    let text = ui::resize_label::text(&panes[0].rect);
                    let (x, y, w) = ui::resize_label::geometry(&panes[0].rect, 0, text.as_str().chars().count()).expect("label fits");
                    (x, y, w, 1)
                } else {
                    assert!(shown.link);
                    (0, rows - 1, link().url.len(), 1)
                }
            }

            /// The pixels of `cells` in `frame`.
            fn pixels(&self, frame: &[u8], (col, row, w, h): Cells) -> Vec<u8> {
                let (cw, ch) = self.renderer.cell_size();
                let (x, y) = self.renderer.cell_origin_px(row, col, 0);
                let (x, y, w, h) = (x as usize, y as usize, w * cw as usize, h * ch as usize);
                (y..y + h).flat_map(|y| frame[(y * WIDTH + x) * 4..][..w * 4].to_vec()).collect()
            }

            /// The color in the middle of cell `(col, row)`.
            fn middle(&self, frame: &[u8], col: usize, row: usize) -> [u8; 3] {
                let (cw, ch) = self.renderer.cell_size();
                let (x, y) = self.renderer.cell_origin_px(row, col, 0);
                let i = ((y as usize + ch as usize / 2) * WIDTH + x as usize + cw as usize / 2) * 4;
                [frame[i], frame[i + 1], frame[i + 2]]
            }
        }

        fn feed(grid: &mut Grid, text: &str) {
            let mut parser = vte::Parser::new();
            for byte in text.bytes() {
                grid.feed_byte(&mut parser, byte);
            }
        }

        /// The escape sequence placing a magenta image of `cols` x `rows`
        /// cells at column `col` of the top row, under the text for `z < 0`.
        fn image(id: u32, col: usize, cols: usize, rows: usize, z: i32) -> String {
            placed(payload(), id, col, cols, rows, z)
        }

        /// The same image with nothing to see: a frame with it is drawn in the
        /// same passes, so only the image's pixels differ.
        fn unseen(id: u32, col: usize, cols: usize, rows: usize, z: i32) -> String {
            placed(clear(), id, col, cols, rows, z)
        }

        fn placed(data: &str, id: u32, col: usize, cols: usize, rows: usize, z: i32) -> String {
            format!("\x1b[1;{}H\x1b_Ga=T,f=32,s=2,v=2,i={id},c={cols},r={rows},z={z},C=1,q=2;{data}\x1b\\", col + 1)
        }

        /// Two splits side by side, each with an opaque image and a transparent
        /// one on the top row, and cells of the image's color below.
        fn splits(stage: &Stage) -> [RenderPane; 2] {
            let half = stage.cols / 2;
            [1, 2].map(|id| {
                let (col, cols) = if id == 1 { (0, half) } else { (half, stage.cols - half) };
                let mut grid = Grid::new(cols, stage.rows);
                feed(&mut grid, "\x1b[?25l\x1b[3;1H\x1b[48;2;255;0;255m    ");
                feed(&mut grid, &image(id, 0, 3, 2, 0));
                feed(&mut grid, &unseen(id + 2, 5, 3, 2, 0));
                let rect = PaneRect { id: u64::from(id), col, row: 0, cols, rows: stage.rows, has_border_right: id == 1, has_border_bottom: false };
                RenderPane { id: rect.id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 1 }
            })
        }

        #[test]
        fn an_image_in_an_unfocused_split_fades_like_its_cells() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let mut panes = splits(&stage);
            // The default fill (the background) and a configured one.
            for (name, fill) in [("background", None), ("green", Some(0x00ff_0000))] {
                stage.renderer.set_contrast(0.5, fill, 1.0);
                for (step, focused) in [0, 1, 0].into_iter().enumerate() {
                    for (i, pane) in panes.iter_mut().enumerate() {
                        pane.is_active = i == focused;
                    }
                    // A new setting is drawn after `invalidate`, as in the app;
                    // a focus change redraws without it.
                    let frame = if step == 0 {
                        stage.draw(&panes, Shown::default())
                    } else {
                        stage.redraw(&panes, Shown::default())
                    };
                    for (i, pane) in panes.iter().enumerate() {
                        let at = |col, row| stage.middle(&frame, pane.rect.col + col, row);
                        let what = format!("{name} fill, pane {i}, pane {focused} focused");
                        assert_eq!(at(1, 0), at(1, 2), "{what}: image and cell differ");
                        assert_eq!(at(1, 0) == MAGENTA, i == focused, "{what}: {:?}", at(1, 0));
                        assert_eq!(at(6, 0), at(6, 4), "{what}: the transparent image shows");
                    }
                }
            }
            // Fading turned off.
            stage.renderer.set_contrast(1.0, Some(0x00ff_0000), 1.0);
            let frame = stage.draw(&panes, Shown::default());
            for pane in &panes {
                assert_eq!(stage.middle(&frame, pane.rect.col + 1, 0), MAGENTA);
            }
        }

        /// Every box and label of the app, one at a time.
        fn boxes() -> [(&'static str, Shown<'static>); 5] {
            let none = Shown::default();
            [
                ("find box", Shown { find: true, ..none }),
                ("history popup", Shown { history: true, ..none }),
                ("inspector", Shown { inspector: true, ..none }),
                ("config box", Shown { config: true, ..none }),
                ("resize label", Shown { resize: true, ..none }),
            ]
        }

        /// A stage with the cells of a 14 pt font on a Retina display.
        fn retina_stage() -> Stage {
            let mut stage = Stage::new();
            stage.renderer.set_font_px(28.0, 2.0);
            (stage.cols, stage.rows) = stage.renderer.grid_size_for_tabs(0);
            stage
        }

        /// How far the pixels of `frame` are from those of `blank`, in all.
        fn ink(frame: &[u8], blank: &[u8]) -> u64 {
            frame.iter().zip(blank).map(|(&a, &b)| u64::from(a.abs_diff(b))).sum()
        }

        /// The sheared glyph reaches past its cell; all of it is drawn.
        #[test]
        fn italic_glyphs_keep_the_ink_that_leaves_their_cell() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = retina_stage();
            let blank = stage.full_pane("\x1b[?25l");
            let blank = stage.draw(&blank, Shown::default());
            let mut cut = Vec::new();
            // Narrow, bold, double-width, and a cluster (base and mark).
            for text in ["M", "W", "m", "d", "f", "/", "\x1b[1mW", "中", "W\u{0332}"] {
                let mut drawn = |italic: &str| {
                    let panes = stage.full_pane(&format!("\x1b[?25l\x1b[2;4H{italic}{text}"));
                    ink(&stage.draw(&panes, Shown::default()), &blank)
                };
                let (upright, italic) = (drawn(""), drawn("\x1b[3m"));
                // Bold dilates the sheared shape, which adds a little or takes a little.
                let slack = if text.starts_with('\x1b') { upright / 50 } else { 0 };
                if italic + slack < upright {
                    cut.push(format!("{text:?} lost {:.1}%", 100.0 * (upright - italic) as f64 / upright as f64));
                }
            }
            assert!(cut.is_empty(), "{cut:?}");
        }

        /// The overhang is drawn over the neighbour's background, and a row
        /// built again alone leaves none of it behind.
        #[test]
        fn an_italic_overhang_lies_over_the_next_cell_and_leaves_no_trace() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = retina_stage();
            let show = |text: &str| format!("\x1b[?25l\x1b[2;4H{text}");
            let italic = stage.full_pane(&show("\x1b[3mW\x1b[0;41m \x1b[0m"));
            let plain = stage.full_pane(&show(" \x1b[41m \x1b[0m"));
            let with = stage.draw(&italic, Shown::default());
            let without = stage.draw(&plain, Shown::default());
            let next = (4, 1, 1, 1);
            assert_ne!(stage.pixels(&with, next), stage.pixels(&without, next), "the overhang shows on the red cell");

            // Text over an image is a pass of its own.
            let under = image(1, 4, 1, 1, -1).replace("\x1b[1;", "\x1b[2;");
            let italic_over = stage.full_pane(&format!("{under}{}", show("\x1b[3mW")));
            let upright_over = stage.full_pane(&format!("{under}{}", show("W")));
            let italic_over = stage.draw(&italic_over, Shown::default());
            let upright_over = stage.draw(&upright_over, Shown::default());
            assert_ne!(stage.pixels(&italic_over, next), stage.pixels(&upright_over, next), "the overhang shows on the image");

            // Only the row changes: first the glyph goes, then it comes back.
            for text in ["\x1b[2;4H ", "\x1b[2;4H\x1b[3mW\x1b[0m", "\x1b[2;5Hx", "\x1b[2;5H\x1b[41m "] {
                stage.draw(&italic, Shown::default());
                feed(&mut italic[0].grid.lock(), text);
                let incremental = stage.redraw(&italic, Shown::default());
                let full = stage.draw(&italic, Shown::default());
                assert!(incremental == full, "after {text:?}");
            }
        }

        /// Neither a split's divider nor a box drawn over the text is crossed.
        #[test]
        fn an_italic_overhang_stays_in_its_split_and_off_the_boxes() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = retina_stage();
            let half = stage.cols / 2;
            let split = |italic: &str| {
                [1u64, 2].map(|id| {
                    let (col, cols) = if id == 1 { (0, half) } else { (half, stage.cols - half) };
                    let mut grid = Grid::new(cols, stage.rows);
                    feed(&mut grid, "\x1b[?25l");
                    if id == 1 {
                        feed(&mut grid, &format!("\x1b[2;{cols}H{italic}W"));
                    }
                    let rect = PaneRect { id, col, row: 0, cols, rows: stage.rows, has_border_right: id == 1, has_border_bottom: false };
                    RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 1 }
                })
            };
            let (upright, italic) = (split(""), split("\x1b[3m"));
            let upright = stage.draw(&upright, Shown::default());
            let italic = stage.draw(&italic, Shown::default());
            let beyond = (half, 1, 1, 1);
            assert!(stage.pixels(&upright, beyond) == stage.pixels(&italic, beyond), "crossed the divider");

            let shown = Shown { inspector: true, ..Shown::default() };
            let (x, y, _, _) = ui::inspector::geometry(&lines("Inspector"), stage.cols, 0, stage.rows).expect("inspector fits");
            // An italic glyph in the column left of the box, on its title row.
            let beside = |italic: &str| stage.full_pane(&format!("\x1b[?25l\x1b[{};{x}H{italic}W", y + 2));
            let (upright, italic) = (beside(""), beside("\x1b[3m"));
            let upright = stage.draw(&upright, shown);
            let italic = stage.draw(&italic, shown);
            let edge = (x, y + 1, 1, 1);
            assert!(stage.pixels(&upright, edge) == stage.pixels(&italic, edge), "drawn over the box");
        }

        /// The render loop must not allocate once its buffers have grown:
        /// whole frames and one changed row, two panes, the tab strip, an
        /// image and the find box.
        #[test]
        fn a_warm_frame_allocates_nothing() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.renderer.grid_size_for_tabs(1).0, stage.renderer.grid_size_for_tabs(1).1);
            let half = cols / 2;
            let panes = [(1, 0, half), (2, half, cols - half)].map(|(id, col, width)| {
                let mut grid = Grid::new(width, rows);
                feed(&mut grid, &format!("hello world\r\n{}", image(id as u32, 0, 2, 2, 0)));
                let rect = PaneRect { id, col, row: 0, cols: width, rows, has_border_right: id == 1, has_border_bottom: false };
                RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 1 }
            });
            let titles = ["one".to_string(), "two".to_string()];
            let mut search = SearchBar::new();
            search.is_open = true;
            let renderer = &mut stage.renderer;
            let mut frames = || {
                for full in [true, false] {
                    if full {
                        renderer.invalidate();
                    } else {
                        panes[0].grid.lock().dirty.set(0, true);
                    }
                    let tabs = Some(TabBarView::new(&titles, 0));
                    assert!(renderer.render_panes(&panes, tabs, None, true, None, &search, "", None, &[], &[]));
                }
            };
            // Grows the glyph atlas, the textures and every reused buffer.
            for _ in 0..4 {
                frames();
            }
            assert_eq!(crate::test_alloc::allocations(|| (0..4).for_each(|_| frames())), 0);
        }

        #[test]
        fn an_image_keeps_its_order_with_the_text_without_a_popup() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let text = "\x1b[?25lMMMM\r\n";
            let plain = stage.full_pane(text);
            let plain = stage.draw(&plain, Shown::default());
            let over = stage.full_pane(&format!("{text}{}", image(1, 0, cols, rows, 0)));
            let over = stage.draw(&over, Shown::default());
            let under = stage.full_pane(&format!("{text}{}", image(1, 0, cols, rows, -1)));
            let under = stage.draw(&under, Shown::default());
            let line = (0, 0, 4, 1);
            assert!(stage.pixels(&over, line).chunks(4).all(|p| p[..3] == MAGENTA), "z = 0 covers the text");
            assert_ne!(stage.pixels(&under, line), stage.pixels(&plain, line), "the image is under the text");
            assert!(stage.pixels(&under, line).chunks(4).any(|p| p[..3] != MAGENTA), "z < 0 leaves the text on top");
            assert_eq!(stage.middle(&under, 10, 2), MAGENTA);
        }

        #[test]
        fn every_box_of_the_app_covers_an_image() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let mut failed = Vec::new();
            for z in [0, -1, Z_BELOW_BG - 1] {
                let with = stage.full_pane(&format!("\x1b[?25l{}", image(1, 0, cols, rows, z)));
                // Ids of its own: textures are cached by image, across grids.
                let without = stage.full_pane(&format!("\x1b[?25l{}", unseen(9, 0, cols, rows, z)));
                for (name, shown) in boxes() {
                    let cells = stage.covered(&with, shown);
                    let want = stage.draw(&without, shown);
                    let got = stage.draw(&with, shown);
                    if stage.pixels(&got, cells) != stage.pixels(&want, cells) {
                        failed.push(format!("{name} at z = {z}"));
                    }
                    assert_eq!(stage.middle(&got, 0, 0), MAGENTA, "{name}: the image stays around the box");
                }
            }
            assert!(failed.is_empty(), "drawn over or under the image: {failed:?}");
        }

        #[test]
        fn a_box_below_the_tab_bar_covers_an_image() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = stage.renderer.grid_size_for_tabs(1);
            stage.rows = rows;
            let shown = Shown { find: true, tabs: true, ..Shown::default() };
            let with = stage.full_pane(&format!("\x1b[?25l{}", image(1, 0, cols, rows, 0)));
            let without = stage.full_pane(&format!("\x1b[?25l{}", unseen(9, 0, cols, rows, 0)));
            let want = stage.draw(&without, shown);
            let got = stage.draw(&with, shown);
            let (x, y, w) = ui::search_box::geometry(cols, 1, rows + 1).expect("find box fits");
            // In cells below the band: `pixels` counts rows from the terminal.
            let (cw, ch) = stage.renderer.cell_size();
            let (px, py) = stage.renderer.cell_origin_px(y - 1, x, 1);
            let boxed = |frame: &[u8]| -> Vec<u8> {
                (py as usize..py as usize + 3 * ch as usize)
                    .flat_map(|y| frame[(y * WIDTH + px as usize) * 4..][..w * cw as usize * 4].to_vec())
                    .collect()
            };
            assert!(boxed(&got) == boxed(&want), "the image is over the find box");
        }

        /// With a pane scrolled by part of a row the shaders move its cells,
        /// but not boxes and labels: the image is cut where each one is drawn.
        #[test]
        fn an_image_is_cut_where_text_over_a_scrolled_pane_is_drawn() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let (cw, ch) = stage.renderer.cell_size();
            let (cw, ch) = (cw as usize, ch as usize);
            let history = "\r\n".repeat(rows * 2);
            let none = Shown::default();
            let label = stage.covered(&stage.full_pane(""), Shown { resize: true, ..none });
            // The cursor is on the third row; two rows up in history it is on
            // the fifth.
            let composition = (0, 4, 3, 1);
            let cases = [
                ("resize label", Shown { resize: true, ..none }, label, 0),
                ("link preview", Shown { link: true, ..none }, (0, rows - 1, link().url.len(), 1), 0),
                ("composition", Shown { preedit: "xin", ..none }, composition, ch / 2),
            ];
            let mut failed = Vec::new();
            for (name, shown, (col, row, w, _), shift) in cases {
                let [got, want, bare] = [
                    (image(1, 0, cols, rows, 0), shown),
                    (unseen(9, 0, cols, rows, 0), shown),
                    (unseen(9, 0, cols, rows, 0), none),
                ]
                .map(|(placed, shown)| {
                    let panes = stage.full_pane(&format!("\x1b[?25l{history}{placed}\x1b[3;1H"));
                    {
                        let mut grid = panes[0].grid.lock();
                        grid.scroll_display(2);
                        grid.scroll_fraction = 0.5;
                    }
                    stage.draw(&panes, shown)
                });
                let (x, y) = stage.renderer.cell_origin_px(row, col, 0);
                let (x, top) = (x as usize, y as usize - shift);
                let line = |frame: &[u8], y: usize| frame[(y * WIDTH + x) * 4..][..w * cw * 4].to_vec();
                // The text really is in these rows, and only there.
                let drawn: Vec<usize> = (top - ch..(top + 2 * ch).min(HEIGHT)).filter(|&y| line(&want, y) != line(&bare, y)).collect();
                assert!(!drawn.is_empty() && drawn.iter().all(|y| (top..top + ch).contains(y)), "{name} drawn at {drawn:?}, expected from {top}");
                let under: Vec<usize> = (top..top + ch).filter(|&y| line(&got, y) != line(&want, y)).collect();
                if !under.is_empty() {
                    failed.push(format!("{name}: the image is over rows {under:?} of {top}..{}", top + ch));
                }
                // The window's padding is below the last row: no image there.
                let outside = [Some(top - 1), (name != "link preview").then_some(top + ch)];
                for y in outside.into_iter().flatten() {
                    if line(&got, y)[..3] != MAGENTA {
                        failed.push(format!("{name}: the image is cut at y = {y}, outside it"));
                    }
                }
            }
            assert!(failed.is_empty(), "{failed:#?}");
        }

        /// The history popup of a short window starts right below the bands:
        /// the image is cut where the popup's cells are drawn and nowhere else.
        #[test]
        fn an_image_is_cut_where_a_history_popup_below_the_bands_is_drawn() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cw, ch) = stage.renderer.cell_size();
            let (cw, ch) = (cw as usize, ch as usize);
            // 14 rows of cells and a remainder.
            stage.resize(WIDTH, 14 * ch + 8 + 5);
            let height = stage.size.1;
            // The strip alone, then the title bar above it.
            for (bands, titlebar) in [(1, false), (2, true)] {
                // As the app does: the shaders place the strip by it.
                stage.renderer.set_titlebar(titlebar);
                let (cols, rows) = stage.renderer.grid_size_for_tabs(bands);
                (stage.cols, stage.rows) = (cols, rows);
                let (x0, y0, w, h, _) = ui::history_popup::geometry(cols, bands, rows + bands).expect("history popup fits");
                assert_eq!(y0, bands, "the popup starts in the first row below the bands");
                let shown = Shown { tabs: true, titlebar, history: true, ..Shown::default() };
                let [got, want, closed] = [
                    (image(1, 0, cols, rows, 0), shown),
                    (unseen(9, 0, cols, rows, 0), shown),
                    (unseen(9, 0, cols, rows, 0), Shown { history: false, ..shown }),
                ]
                .map(|(placed, shown)| {
                    let panes = stage.full_pane(&format!("\x1b[?25l{placed}"));
                    stage.draw(&panes, shown)
                });
                // The last frame with the popup, for the rectangle it cut.
                let panes = stage.full_pane(&format!("\x1b[?25l{}", image(1, 0, cols, rows, 0)));
                stage.draw(&panes, shown);
                let (left, pane_top) = stage.renderer.cell_origin_px(0, 0, bands);
                let (left, pane_top) = (left as usize, pane_top as usize);
                let (box_top, box_bottom) = (pane_top, pane_top + h * ch);
                let across = left + x0 * cw..left + (x0 + w) * cw;
                let (mut inside, mut outside) = (0, 0);
                for y in 0..height {
                    for x in left..left + cols * cw {
                        let i = (y * WIDTH + x) * 4;
                        if across.contains(&x) && (box_top..box_bottom).contains(&y) {
                            inside += usize::from(got[i..i + 4] != want[i..i + 4]);
                        } else if (pane_top..pane_top + rows * ch).contains(&y) {
                            outside += usize::from(got[i..i + 3] != MAGENTA);
                        }
                    }
                }
                assert_eq!((inside, outside), (0, 0), "{bands} bands: image pixels in the box, cut pixels outside it");
                let over_bands = (0..pane_top)
                    .any(|y| across.clone().any(|x| want[(y * WIDTH + x) * 4..][..4] != closed[(y * WIDTH + x) * 4..][..4]));
                assert!(!over_bands, "{bands} bands: the popup is drawn over a band");
                let cut = [across.start, box_top, across.len(), box_bottom - box_top].map(|v| v as u32);
                assert_eq!(stage.renderer.covers.iter().map(|c| c.rect).collect::<Vec<_>>(), [cut], "{bands} bands");
            }
        }

        /// A wide character that does not fit before the end of the row is not
        /// drawn, so the image is not cut there either.
        #[test]
        fn a_composition_cuts_an_image_only_where_it_is_drawn() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let (cw, ch) = stage.renderer.cell_size();
            let mut failed = Vec::new();
            // The composition, its column, and how many columns are drawn.
            for (preedit, at, drawn) in [("日", cols - 1, 0), ("ab日", cols - 3, 2)] {
                let shown = Shown { preedit, ..Shown::default() };
                let [got, want] = [image(1, 0, cols, rows, 0), unseen(9, 0, cols, rows, 0)].map(|placed| {
                    let panes = stage.full_pane(&format!("\x1b[?25l{placed}\x1b[3;{}H", at + 1));
                    stage.draw(&panes, shown)
                });
                for col in at..cols {
                    let (x, y) = stage.renderer.cell_origin_px(2, col, 0);
                    let (x, y) = (x as u32, y as u32);
                    let mut pixels = (y..y + ch).flat_map(|y| (x..x + cw).map(move |x| (y as usize * WIDTH + x as usize) * 4));
                    let right = if col < at + drawn {
                        pixels.all(|i| got[i..i + 4] == want[i..i + 4])
                    } else {
                        pixels.all(|i| got[i..i + 3] == MAGENTA)
                    };
                    if !right {
                        failed.push(format!("{preedit} at column {at}: column {col} of {cols}"));
                    }
                }
            }
            assert!(failed.is_empty(), "{failed:#?}");
        }

        /// A resize with an overlay open leaves nothing of the old size behind:
        /// every frame equals the first frame of a renderer that starts there.
        #[test]
        fn a_resize_with_an_overlay_open_leaves_nothing_behind() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cw, ch) = stage.renderer.cell_size();
            let (cw, ch) = (cw as usize, ch as usize);
            // A few pixels and no cell, remainders at the right and bottom,
            // fewer columns and rows, the same cell count in another shape,
            // and growing again.
            let sizes = [
                (WIDTH - 3, HEIGHT - 3),
                (WIDTH - cw / 2, HEIGHT - ch / 2),
                (WIDTH - cw, HEIGHT - ch),
                (WIDTH - 3 * cw - 5, HEIGHT - 2 * ch - 7),
                (WIDTH * 4 / 5, HEIGHT * 5 / 4),
                (WIDTH / 2 + 1, HEIGHT / 2 + 1),
                (WIDTH / 3, HEIGHT / 3),
                (WIDTH, HEIGHT),
            ];
            let none = Shown::default();
            let mut all = vec![("nothing", none), ("link preview", Shown { link: true, ..none }), ("composition", Shown { preedit: "xin", ..none })];
            all.extend(boxes());
            all.extend(boxes().map(|(name, shown)| (name, Shown { tabs: true, ..shown })));
            let text = "\x1b[41mred line of text\x1b[0m\r\n".repeat(40);
            let pane = |stage: &Stage, shown: Shown| {
                let (cols, rows) = stage.renderer.grid_size_for_tabs(usize::from(shown.tabs));
                let mut panes = stage.full_pane(&text);
                panes[0].grid.lock().resize(cols, rows);
                (panes[0].rect.cols, panes[0].rect.rows) = (cols, rows);
                panes
            };
            let mut failed = Vec::new();
            for (name, shown) in all {
                stage.resize(WIDTH, HEIGHT);
                let panes = pane(&stage, shown);
                stage.draw(&panes, shown);
                for (width, height) in sizes {
                    stage.resize(width, height);
                    let panes = pane(&stage, shown);
                    let got = stage.redraw(&panes, shown);
                    let mut fresh = Stage::new();
                    fresh.resize(width, height);
                    let panes = pane(&fresh, shown);
                    let want = fresh.redraw(&panes, shown);
                    let stray = got.chunks(4).zip(want.chunks(4)).filter(|(a, b)| a != b).count();
                    if stray != 0 {
                        failed.push(format!("{name}, tabs {}, {width}x{height}: {stray} pixels", shown.tabs));
                    }
                }
            }
            assert!(failed.is_empty(), "left over from the old size: {failed:#?}");
        }

        /// Closing the history popup of a short window under two bands must
        /// take all of it away.
        #[test]
        fn a_history_popup_closed_under_two_bands_leaves_nothing_behind() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (_, ch) = stage.renderer.cell_size();
            // 14 rows of cells and a remainder.
            stage.resize(WIDTH, 14 * ch as usize + 8 + 5);
            let (cols, rows) = stage.renderer.grid_size_for_tabs(2);
            stage.rows = rows;
            let panes = stage.full_pane("\x1b[?25l");
            panes[0].grid.lock().resize(cols, rows);
            let closed = Shown { tabs: true, titlebar: true, ..Shown::default() };
            let before = stage.draw(&panes, closed);
            let open = stage.draw(&panes, Shown { history: true, ..closed });
            assert!(open != before, "no popup drawn");
            assert!(stage.draw(&panes, closed) == before, "the popup left something behind");
        }

        /// Draws `panes` as the app would now; `false` if nothing was drawn.
        fn render(stage: &mut Stage, panes: &[RenderPane], search: &SearchBar, resize_labels: &[u64]) -> bool {
            stage.renderer.render_panes(panes, None, None, true, None, search, "", None, resize_labels, &[])
        }

        /// Fill the atlas, leaving the glyphs on screen the least recently used.
        fn fill_atlas(renderer: &mut Renderer) {
            renderer.atlas.begin_frame();
            for c in 33..127 {
                renderer.atlas.slot(&renderer.queue, c);
            }
            let mut fillers = [(false, false), (true, false), (false, true), (true, true)].into_iter().flat_map(|(bold, italic)| {
                (0x2500..0x25A0).chain(0x2800..0x2900).chain(0x100..0x250).chain(0x400..0x460)
                    .map(move |cp| (cp, crate::render::atlas::GlyphStyle { bold, italic }))
            });
            while !renderer.atlas.is_full() {
                let (cp, style) = fillers.next().expect("enough glyphs to fill the atlas");
                renderer.atlas.glyph_slots(&renderer.queue, cp, 1, style);
            }
            assert!(!renderer.atlas.take_evicted(), "filled without evicting");
        }

        /// The `n`th glyph of a run no other test text uses.
        fn new_glyph(n: usize) -> char {
            char::from_u32(0xAC00 + n as u32).expect("a Hangul syllable")
        }

        /// Two panes side by side below a tab strip: the first shows new glyphs
        /// on its top row, the second every kind of glyph (ASCII, wide, color,
        /// cluster, styled, and shaped where the font has ligatures).
        fn busy_and_still_pane(stage: &mut Stage) -> [RenderPane; 2] {
            let (cols, rows) = stage.renderer.grid_size_for_tabs(1);
            let half = cols / 2;
            // Below the find box.
            let still = "\r\n\r\n\r\n\r\n\r\nÀÉÎ plain\r\n漢字\r\n😀🚀\r\ne\u{301}o\u{308}\r\n\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m\r\n-> != === fi";
            [(1, 0, half, ""), (2, half, cols - half, still)].map(|(id, col, width, text)| {
                let mut grid = Grid::new(width, rows);
                feed(&mut grid, &format!("\x1b[?25l{text}"));
                let rect = PaneRect { id, col, row: 0, cols: width, rows, has_border_right: id == 1, has_border_bottom: false };
                RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 1 }
            })
        }

        /// What each cell of the tab strip and the panes shows: the glyph now in
        /// its slot, and whether it is drawn in color.
        fn shown_glyphs(renderer: &Renderer) -> Vec<(u32, bool)> {
            let (cols, rows) = renderer.grid_size_for_tabs(1);
            renderer.instances.as_slice()[..cols * (rows + 1)].iter()
                .map(|i| (i.glyph as u16, i.fg & crate::render::renderer::COLOR_GLYPH != 0))
                .map(|(slot, color)| (if slot == 0 { 0 } else { renderer.atlas.key_in(slot) }, color))
                .collect()
        }

        /// The bell mark and an emoji in a title look in the tab strip and in the
        /// title bar as they do in a pane with the same background.
        #[test]
        fn an_emoji_in_a_title_is_drawn_in_color() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            // As `window.rs` puts an unseen bell before a title. The first tab is
            // active, the second is not.
            let titles = ["🔔 one".to_string(), "🔔 two".to_string()];
            let search = SearchBar::new();
            let (cw, ch) = stage.renderer.cell_size();
            let (cw, ch) = (cw as usize, ch as usize);
            // The fills of `shader.metal`: active and inactive pill.
            let fills = [[0.204, 0.208, 0.231f32], [0.141, 0.145, 0.161]].map(|c| c.map(|v| (v * 255.0).round() as u8));
            let sgr = |[r, g, b]: [u8; 3]| format!("\x1b[48;2;{r};{g};{b}m🔔\x1b[0m");
            let panes = stage.full_pane(&format!("\x1b[?25l{}\r\n{}\r\n🔔", sgr(fills[0]), sgr(fills[1])));
            stage.renderer.set_titlebar(true);
            let view = TabBarView { titlebar: true, title: "🔔 window", ..TabBarView::new(&titles, 0) };
            let draw = |stage: &mut Stage| {
                stage.renderer.invalidate();
                assert!(stage.renderer.render_panes(&panes, Some(view), None, true, None, &search, "", None, &[], &[]));
            };
            draw(&mut stage);
            draw_until_settled(&mut stage, &draw);
            let _ = read_back(&mut stage.renderer, WIDTH, HEIGHT);
            draw(&mut stage);
            let frame = read_back(&mut stage.renderer, WIDTH, HEIGHT);

            let color_cells = |row: usize| -> Vec<usize> {
                stage.renderer.instances.as_slice()[row * stage.cols..(row + 1) * stage.cols].iter()
                    .enumerate()
                    .filter(|(_, i)| i.fg & crate::render::renderer::COLOR_GLYPH != 0)
                    .map(|(col, _)| col)
                    .collect()
            };
            let (title, strip) = (color_cells(0), color_cells(1));
            assert_eq!((title.len(), strip.len()), (2, 4), "two cells for each bell");
            // The first and last rows of a tab's text touch the pill's border.
            let block = |x: usize, y: usize| -> Vec<u8> {
                (y + 2..y + ch - 2).flat_map(|y| frame[(y * WIDTH + x) * 4..][..2 * cw * 4].to_vec()).collect()
            };
            let bar = (ch as f32 * 1.56).floor();
            let text_top = (bar * 0.5 - ch as f32 * 0.5).floor() as usize;
            let strip_top = stage.renderer.tab_strip_top() as usize;
            for (name, col, top, row) in [
                ("active tab", strip[0], strip_top, 0),
                ("inactive tab", strip[2], strip_top, 1),
                ("title bar", title[0], 0, 2),
            ] {
                let at = |row, col| {
                    let (x, y) = stage.renderer.cell_origin_px(row, col, 2);
                    (x as usize, y as usize)
                };
                let (x, y) = at(row, 0);
                let want = block(x, y);
                assert!(want.chunks(4).any(|p| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() > 60), "the bell has color");
                let got = block(at(0, col).0, top + text_top);
                let worst = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(worst <= Some(2), "{name}: off by {worst:?} from the bell in a pane");
            }
        }

        /// Every z of the Kitty protocol, a 32-bit number, is drawn, alone and
        /// in a frame with an image under the text.
        #[test]
        fn images_at_both_ends_of_the_z_range_are_drawn() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            for z in [i32::MAX, i32::MIN] {
                for under in ["", &unseen(9, 20, 1, 1, -1)] {
                    let panes = stage.full_pane(&format!("\x1b[?25l{under}{}", image(1, 2, 3, 2, z)));
                    let frame = stage.draw(&panes, Shown::default());
                    assert_eq!(stage.middle(&frame, 3, 0), MAGENTA, "z={z}, layered {}", !under.is_empty());
                }
            }
        }

        /// The line through struck text goes on over an emoji, also in the text
        /// layer of a frame with an image under the text.
        #[test]
        fn a_struck_emoji_shows_its_line() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            for under in ["", &unseen(1, 0, 1, 1, -1)] {
                let mut stage = Stage::new();
                let panes = stage.full_pane(&format!("\x1b[?25l{under}\x1b[2;1H\x1b[38;2;250;120;10;9m  🔔  \x1b[0m"));
                let search = SearchBar::new();
                assert!(render(&mut stage, &panes, &search, &[]));
                draw_until_settled(&mut stage, &|stage| assert!(render(stage, &panes, &search, &[])));
                let _ = read_back(&mut stage.renderer, WIDTH, HEIGHT);
                let frame = stage.draw(&panes, Shown::default());
                let cw = stage.renderer.cell_size().0 as usize;
                let (x, y) = stage.renderer.cell_origin_px(1, 0, 0);
                let y = (y as f32 + stage.renderer.atlas.decoration_offsets().1) as usize;
                let line = &frame[(y * WIDTH + x as usize) * 4..][..6 * cw * 4];
                assert_ne!(line[..3], frame[..3], "the line is drawn");
                let broken: Vec<_> = (0..6 * cw).filter(|x| line[x * 4..][..3] != line[..3]).collect();
                assert!(broken.is_empty(), "the line breaks at pixels {broken:?}, layered {}", !under.is_empty());
            }
        }

        /// A rebuild of every row pays for many new glyphs, not for one.
        #[test]
        fn new_glyphs_on_a_full_atlas_rarely_rebuild_every_row() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let panes = busy_and_still_pane(&mut stage);
            let titles = ["one".to_string(), "two".to_string()];
            let search = SearchBar::new();
            let draw = |stage: &mut Stage| {
                let tabs = Some(TabBarView::new(&titles, 0));
                assert!(stage.renderer.render_panes(&panes, tabs, None, true, None, &search, "", None, &[], &[]));
            };
            draw(&mut stage);
            draw_until_settled(&mut stage, &draw);
            fill_atlas(&mut stage.renderer);

            // A mark in a cell of the still pane's last row: only a rebuild removes it.
            const MARK: u32 = 0x1234_5600;
            let marked = stage.renderer.grid_size_for_tabs(1).0 * (panes[1].rect.rows + 1) - 1;
            let mut rebuilds = 0;
            for n in 0..100 {
                feed(&mut panes[0].grid.lock(), &format!("\x1b[1;1H{}", new_glyph(n)));
                stage.renderer.instances.as_mut_slice()[marked].fg = MARK;
                draw(&mut stage);
                rebuilds += u32::from(stage.renderer.instances.as_slice()[marked].fg != MARK);
                stage.renderer.force_full = false;
            }
            assert_eq!(rebuilds, 1, "rebuilds of every row for 100 new glyphs");
        }

        /// Fallback fonts are opened after a first frame that asks for another.
        fn draw_until_settled(stage: &mut Stage, draw: &dyn Fn(&mut Stage)) {
            for _ in 0..8 {
                if !stage.renderer.take_glyph_redraw() {
                    return;
                }
                draw(stage);
            }
            panic!("the fallback fonts never settle");
        }

        /// The frame that rebuilds every row draws again only the glyphs that
        /// lost their slot to a new one, not each glyph the rows show.
        #[test]
        fn a_rebuild_keeps_the_glyphs_of_unchanged_rows() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let count = stage.cols / 2 * (stage.rows - 1);
            let text: String = (0..count).map(|i| char::from_u32(0x4E00 + i as u32).expect("a CJK character")).collect();
            let panes = stage.full_pane(&format!("\x1b[?25l\x1b[2;1H{text}"));
            let search = SearchBar::new();
            assert!(render(&mut stage, &panes, &search, &[]));
            draw_until_settled(&mut stage, &|stage| assert!(render(stage, &panes, &search, &[])));
            fill_atlas(&mut stage.renderer);
            let keys = |renderer: &Renderer| -> Vec<u32> {
                let atlas = &renderer.atlas;
                (0..atlas.slots_per_row * (atlas.size / atlas.cell_h)).map(|slot| atlas.key_in(slot as u16)).collect()
            };
            let before = keys(&stage.renderer);

            feed(&mut panes[0].grid.lock(), &format!("\x1b[1;1H{}", new_glyph(0)));
            assert!(render(&mut stage, &panes, &search, &[]));
            let after = keys(&stage.renderer);
            assert_eq!(after.len(), before.len(), "the atlas grew");
            let drawn = before.iter().zip(&after).filter(|(a, b)| a != b).count();
            // Two halves of the new glyph, and of the one it replaced.
            assert_eq!(drawn, 4, "slots drawn in the rebuild frame, {count} wide glyphs on screen");
        }

        /// New glyphs take every slot of the atlas, twice over, from a pane
        /// or from the find box: after each frame, the rows that did not change
        /// (another pane and the tab strip) still show their own glyphs.
        #[test]
        fn new_glyphs_never_take_a_slot_a_row_shows() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            for from_overlay in [false, true] {
                let mut stage = Stage::new();
                let panes = busy_and_still_pane(&mut stage);
                let titles = ["one Ø".to_string(), "two Æ".to_string()];
                let mut search = SearchBar::new();
                let draw = |stage: &mut Stage, search: &SearchBar| {
                    let tabs = Some(TabBarView::new(&titles, 0));
                    assert!(stage.renderer.render_panes(&panes, tabs, None, true, None, search, "", None, &[], &[]));
                };
                search.is_open = from_overlay;
                draw(&mut stage, &search);
                draw_until_settled(&mut stage, &|stage| draw(stage, &search));
                fill_atlas(&mut stage.renderer);

                let (cols, rows) = stage.renderer.grid_size_for_tabs(1);
                // The tab strip, and the still pane below the find box.
                let still: Vec<usize> = (0..cols * (rows + 1))
                    .filter(|i| i / cols == 0 || (i % cols >= cols / 2 && i / cols > 4))
                    .collect();
                let want = shown_glyphs(&stage.renderer);
                assert!(still.iter().any(|&i| want[i].1), "a color glyph is checked");
                let atlas = &stage.renderer.atlas;
                let slots = (atlas.slots_per_row * (atlas.size / atlas.cell_h)) as usize;
                const PER_FRAME: usize = 8;
                for n in 0..slots / PER_FRAME {
                    let glyphs: String = (n * PER_FRAME..(n + 1) * PER_FRAME).map(new_glyph).collect();
                    if from_overlay {
                        search.query = glyphs;
                    } else {
                        feed(&mut panes[0].grid.lock(), &format!("\x1b[1;1H{glyphs}"));
                    }
                    draw(&mut stage, &search);
                    // Only evictions may bring a row back, not a font opened late.
                    stage.renderer.force_full = false;
                    let got = shown_glyphs(&stage.renderer);
                    let wrong: Vec<_> = still.iter().filter(|&&i| got[i] != want[i]).map(|i| (i / cols, i % cols)).collect();
                    assert!(wrong.is_empty(), "frame {n}, from overlay {from_overlay}: cells {wrong:?} show another glyph");
                }
            }
        }

        /// Scrolled down by part of a row from a whole one, the row below the
        /// pane comes into view although the first row stays the same.
        #[test]
        fn scrolling_down_by_part_of_a_row_draws_the_row_below_the_pane() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let text: String = (0..stage.rows * 2).map(|i| format!("line {i}\r\n")).collect();
            let panes = stage.full_pane(&text);
            let cell_height = f64::from(stage.renderer.cell_size().1);
            panes[0].grid.lock().scroll_display(5);
            stage.redraw(&panes, Shown::default());

            assert!(panes[0].grid.lock().scroll_pixels(-cell_height / 2.0, cell_height));
            let got = stage.redraw(&panes, Shown::default());
            let want = stage.draw(&panes, Shown::default());
            assert!(got == want, "the row below the pane is not the next line");
        }

        /// Back on a whole row, the last row of the upper split draws the line
        /// between the panes again.
        #[test]
        fn scrolling_back_to_a_whole_row_draws_the_divider_below_the_pane() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let half = stage.rows / 2;
            let text: String = (0..stage.rows * 2).map(|i| format!("line {i}\r\n")).collect();
            let panes = [(1, 0, half), (2, half, stage.rows - half)].map(|(id, row, rows)| {
                let mut grid = Grid::new(stage.cols, rows);
                feed(&mut grid, &text);
                let rect = PaneRect { id, col: 0, row, cols: stage.cols, rows, has_border_right: false, has_border_bottom: id == 1 };
                RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 1 }
            });
            let cell_height = f64::from(stage.renderer.cell_size().1);
            panes[0].grid.lock().scroll_display(5);
            stage.redraw(&panes, Shown::default());
            for part in [-0.5, 0.5] {
                assert!(panes[0].grid.lock().scroll_pixels(part * cell_height, cell_height));
                let got = stage.redraw(&panes, Shown::default());
                let want = stage.draw(&panes, Shown::default());
                assert!(got == want, "scrolled by {part} rows: not the frame of a full redraw");
            }
        }

        /// The row below an upper split scrolled by part of a row comes from the
        /// upper split: the cursor and the progress bar of the lower one, on the
        /// same window row, stay out of it.
        #[test]
        fn the_cursor_and_progress_of_a_split_stay_out_of_the_scrolled_split_above() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let half = stage.rows / 2;
            let text: String = (0..stage.rows * 2).map(|i| format!("line {i}\r\n")).collect();
            let panes = [(1, 0, half, text.as_str()), (2, half, stage.rows - half, "")].map(|(id, row, rows, text)| {
                let mut grid = Grid::new(stage.cols, rows);
                feed(&mut grid, text);
                let rect = PaneRect { id, col: 0, row, cols: stage.cols, rows, has_border_right: false, has_border_bottom: id == 1 };
                RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == 2 }
            });
            let cell_height = f64::from(stage.renderer.cell_size().1);
            panes[0].grid.lock().scroll_display(5);
            assert!(panes[0].grid.lock().scroll_pixels(-cell_height / 2.0, cell_height));
            let between = stage.renderer.cell_origin_px(half, 0, 0).1 as usize * WIDTH * 4;
            for style in [2, 4, 6] {
                feed(&mut panes[1].grid.lock(), &format!("\x1b[{style} q\x1b[?25l\x1b]9;4;0\x07"));
                let without = stage.draw(&panes, Shown::default());
                for (what, on) in [("cursor", "\x1b[?25h"), ("progress bar", "\x1b[?25l\x1b]9;4;1;100\x07")] {
                    feed(&mut panes[1].grid.lock(), on);
                    let with = stage.draw(&panes, Shown::default());
                    assert!(with[between..] != without[between..], "{what} is drawn, cursor style {style}");
                    assert!(with[..between] == without[..between], "{what} is drawn in the split above, cursor style {style}");
                }
            }
        }

        /// OSC 9;4 belongs to the pane, not to its text: it keeps its place
        /// while the pane's rows are scrolled by part of one.
        #[test]
        fn a_splits_progress_bar_is_whole_while_it_is_scrolled_in_part() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let half = stage.rows / 2;
            let text: String = (0..stage.rows * 2).map(|i| format!("line {i}\r\n")).collect();
            for active in [1, 2] {
                let panes = [(1, 0, half), (2, half, stage.rows - half)].map(|(id, row, rows)| {
                    let mut grid = Grid::new(stage.cols, rows);
                    feed(&mut grid, &format!("{text}\x1b]9;4;1;100\x07"));
                    let rect = PaneRect { id, col: 0, row, cols: stage.cols, rows, has_border_right: false, has_border_bottom: id == 1 };
                    RenderPane { id, grid: Arc::new(parking_lot::Mutex::new(grid)), rect, is_active: id == active }
                });
                let pane = &panes[active as usize - 1];
                let (cw, ch) = stage.renderer.cell_size();
                let (x, top) = stage.renderer.cell_origin_px(pane.rect.row, 0, 0);
                let (x, top, ch, cols) = (x as usize, top as usize, f64::from(ch), stage.cols);
                // As the shaders size it.
                let height = (ch / 8.0).floor().max(2.0) as usize;
                // The bar's rows of pixels (BGRA) and the one below them.
                let strip = |frame: &[u8]| -> Vec<u8> {
                    (top..top + height + 1)
                        .flat_map(|y| frame[(y * WIDTH + x) * 4..][..cols * cw as usize * 4].to_vec())
                        .collect()
                };
                pane.grid.lock().scroll_display(5);
                let whole = strip(&stage.draw(&panes, Shown::default()));
                let bar = &whole[..whole.len() / (height + 1) * height];
                assert!(bar.chunks(4).all(|p| p[..3] == bar[..3] && p[0] > 200), "pane {active}: no bar");
                for part in [0.1, 0.5, 0.9] {
                    pane.grid.lock().scroll_display(0);
                    assert!(pane.grid.lock().scroll_pixels(-part * ch, ch));
                    let got = strip(&stage.draw(&panes, Shown::default()));
                    assert!(got[..bar.len()] == *bar, "pane {active}: the bar is cut, scrolled by {part} rows");
                    let below = &got[bar.len()..];
                    assert!(below.chunks(4).any(|p| p[..3] != bar[..3]), "pane {active}: the bar grew, scrolled by {part} rows");
                }
            }
        }

        /// A dropped tab slides into its slot for a few frames: a click in one
        /// of them is on the tab that shows there, not on the slot's owner.
        #[test]
        fn a_click_on_a_sliding_tab_is_on_the_tab_as_drawn() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let cols = stage.renderer.grid_size().0;
            let (c0, _) = crate::render::renderer::tab_span(cols, 2, 1);
            let panes = stage.full_pane("");
            let titles = ["one".to_string(), "two".to_string()];
            // Tab 1, on its way out of slot 0, still covers most of it.
            let shifts = [0, 10 - c0 as i32];
            let view = TabBarView { shifts: &shifts, ..TabBarView::new(&titles, 0) };
            assert!(stage.renderer.render_panes(&panes, Some(view), None, true, None, &SearchBar::new(), "", None, &[], &[]));
            let cw = f64::from(stage.renderer.cell_size().0);
            let x = |col: usize| stage.renderer.cell_origin_px(0, col, 1).0 + cw / 2.0;
            let at = |col| stage.renderer.hit_test_tab_bar(x(col), 5.0, &titles);
            assert_eq!(at(20), Some(TabBarAction::Select(1)), "the tab drawn over slot 0");
            assert_eq!(at(11), Some(TabBarAction::CloseTab(1)), "its close button");
            assert_eq!(at(5), Some(TabBarAction::Select(0)), "the part of tab 0 left in sight");
        }

        /// The inspector is drawn over the history popup: a click on it must not
        /// reach a command of the list it hides.
        #[test]
        fn a_click_on_the_inspector_is_not_a_click_on_the_list_under_it() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let panes = stage.full_pane("");
            let items = VecDeque::new();
            let history = HistoryView {
                is_open: true, query: "", selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &[], notice: None,
            };
            let lines: Vec<String> = std::iter::once("Inspector".to_string())
                .chain((0..stage.rows - 8).map(|_| "x".repeat(30)))
                .collect();
            let draw = |stage: &mut Stage, inspector| {
                stage.renderer.invalidate();
                assert!(stage.renderer.render_panes(&panes, None, None, true, Some(history), &SearchBar::new(), "", inspector, &[], &[]));
            };
            let (x0, y0, w, ..) = stage.renderer.history_popup_geometry(&history, 0).expect("popup fits");
            let (ix, iy, ..) = ui::inspector::geometry(&lines, stage.cols, 0, stage.rows).expect("inspector fits");
            // In the list, inside both boxes.
            let (col, row) = (x0 + w - 2, iy.max(y0 + 3) + 1);
            assert!(col >= ix && row >= iy, "the inspector does not cover the list");
            let (cw, ch) = stage.renderer.cell_size();
            let (x, y) = stage.renderer.cell_origin_px(row, col, 0);
            let (x, y) = (x + f64::from(cw) / 2.0, y + f64::from(ch) / 2.0);
            let hit = |stage: &Stage| stage.renderer.history_popup_hit(&history, 0, x, y);
            draw(&mut stage, Some(&lines[..]));
            assert_eq!(hit(&stage), Some(HistoryPopupHit::Inside), "under the inspector");
            draw(&mut stage, None);
            assert_eq!(hit(&stage), Some(HistoryPopupHit::Row(row - y0 - 3)), "the inspector is gone");
        }

        /// The find box draws a glyph a full atlas has no room for, while the
        /// rows are not rebuilt: the slot it takes may be one a row shows.
        #[test]
        fn a_glyph_an_overlay_evicts_is_redrawn_in_the_same_frame() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let panes = stage.full_pane(&format!("\x1b[?25l\x1b[{};1HÀÉÎÕÜ", stage.rows));
            let mut search = SearchBar::new();
            search.is_open = true;
            assert!(render(&mut stage, &panes, &search, &[]));
            fill_atlas(&mut stage.renderer);

            search.query = "Øß".to_string();
            assert!(render(&mut stage, &panes, &search, &[]));
            let got = read_back(&mut stage.renderer, WIDTH, HEIGHT);
            stage.renderer.invalidate();
            assert!(render(&mut stage, &panes, &search, &[]));
            let want = read_back(&mut stage.renderer, WIDTH, HEIGHT);
            assert!(got == want, "a row shows another glyph until the next full frame");
        }

        /// A screen with more glyphs than the atlas can ever hold leaves some
        /// out, also those whose slots the size label takes, and must not ask
        /// for frame after frame to repair that.
        #[test]
        fn glyphs_that_never_fit_the_atlas_leave_the_window_idle() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            // Cells so large that the largest atlas holds fewer than 100.
            stage.renderer.set_font_px(600.0, 1.0);
            let (cw, ch) = stage.renderer.cell_size();
            stage.resize(10 * cw as usize + 16, 6 * ch as usize + 8);
            let atlas = &stage.renderer.atlas;
            let slots = (atlas.slots_per_row * (atlas.size / atlas.cell_h)) as usize;
            let text: String = (33u8..127).map(char::from).cycle().take(stage.cols * stage.rows).collect();
            assert!(slots < text.len().min(94), "{slots} slots");
            let panes = stage.full_pane(&format!("\x1b[?25l{text}\x1b[H"));
            let search = SearchBar::new();

            assert!(render(&mut stage, &panes, &search, &[1]));
            assert!(!stage.renderer.take_glyph_redraw(), "a frame was asked for");
            assert!(!render(&mut stage, &panes, &search, &[1]), "an unchanged window drew again");
            assert!(stage.renderer.atlas.is_starved(), "the rest still does not fit after the repair");
            assert!(!stage.renderer.atlas.take_evicted(), "no slot was taken from a glyph on screen");
            let cells = &stage.renderer.instances.as_slice()[..text.len()];
            let label = |i: &&crate::render::renderer::Instance| i.bg & 16 != 0;
            assert!(cells.iter().filter(label).filter(|i| i.glyph as u16 != 0).count() >= 3, "the size label is drawn");
            for (cell, want) in cells.iter().zip(text.bytes()).filter(|(cell, _)| !label(cell)) {
                let slot = cell.glyph as u16;
                assert!(slot == 0 || stage.renderer.atlas.key_in(slot) == u32::from(want), "slot {slot} is not {:?}", want as char);
            }
        }

        /// `count` different color clusters, two columns each.
        fn emoji_pairs(count: usize) -> String {
            let face = |i: usize| char::from_u32(0x1F600 + i as u32).expect("an emoji");
            (0..count).map(|i| format!("{}\u{200D}{}", face(i % 64), face(i / 64))).collect()
        }

        /// The atlas slots of the color cells of the window grid.
        fn color_slots(renderer: &Renderer, cells: std::ops::Range<usize>) -> Vec<u16> {
            renderer.instances.as_slice()[cells].iter()
                .filter(|i| i.fg & crate::render::renderer::COLOR_GLYPH != 0)
                .map(|i| i.glyph as u16)
                .collect()
        }

        /// A screen of more clusters than the atlas remembers at first, all of
        /// which it has room for: every one is drawn, and then nothing is.
        #[test]
        fn thousands_of_clusters_settle() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            stage.renderer.set_font_px(10.0, 1.0);
            stage.resize(1300, 900);
            let count = 4300;
            let panes = stage.full_pane(&format!("\x1b[?25l{}", emoji_pairs(count)));
            assert!(stage.cols / 2 * (stage.rows - 1) > count, "{}x{} cells", stage.cols, stage.rows);
            let search = SearchBar::new();
            assert!(render(&mut stage, &panes, &search, &[]));
            draw_until_settled(&mut stage, &|stage| assert!(render(stage, &panes, &search, &[])));
            assert!(!render(&mut stage, &panes, &search, &[]), "an unchanged window drew again");
            let mut slots = color_slots(&stage.renderer, 0..stage.cols * stage.rows);
            assert_eq!(slots.len(), 2 * count, "every cluster is drawn in color");
            slots.sort_unstable();
            slots.dedup();
            assert_eq!(slots.len(), 2 * count, "each with its own glyph");
        }

        /// With more color clusters than the largest atlas holds, those that fit
        /// are drawn, the others left blank, and the window goes idle. Once some
        /// are gone the others are drawn, also in rows that did not change.
        #[test]
        fn clusters_that_do_not_fit_are_left_out_until_there_is_room() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            stage.renderer.set_font_px(200.0, 1.0);
            let (cw, ch) = stage.renderer.cell_size();
            let side = 4096;
            let slots = (side / cw * (side / ch)) as usize;
            // More than fit, and than the lines CoreText's cache keeps.
            let count = slots / 2 + 40;
            assert!(count > 256, "{count} clusters");
            let cols = 30;
            let rows = count.div_ceil(cols / 2) + 1;
            stage.resize(cols * cw as usize + 16, rows * ch as usize + 8);
            assert_eq!((stage.cols, stage.rows), (cols, rows));
            let panes = stage.full_pane(&format!("\x1b[?25l{}", emoji_pairs(count)));
            let search = SearchBar::new();
            for labels in [&[][..], &[1]] {
                stage.renderer.invalidate();
                assert!(render(&mut stage, &panes, &search, labels));
                draw_until_settled(&mut stage, &|stage| assert!(render(stage, &panes, &search, labels)));
                assert!(!render(&mut stage, &panes, &search, labels), "an unchanged window drew again");
                let mut shown = color_slots(&stage.renderer, 0..cols * rows);
                assert!((slots - 40..slots).contains(&shown.len()), "{} of {slots} slots shown", shown.len());
                let drawn = shown.len();
                shown.sort_unstable();
                shown.dedup();
                assert_eq!(shown.len(), drawn, "a cluster shows the glyph of another");
            }

            // Rows 1 to 6 go, which makes room for the last ones.
            feed(&mut panes[0].grid.lock(), "\x1b[6;1H\x1b[1J");
            assert!(render(&mut stage, &panes, &search, &[]));
            draw_until_settled(&mut stage, &|stage| assert!(render(stage, &panes, &search, &[])));
            assert!(!render(&mut stage, &panes, &search, &[]), "an unchanged window drew again");
            let left = 2 * count - 5 * cols;
            let shown = color_slots(&stage.renderer, 0..cols * rows).len();
            assert!((left - 2..=left).contains(&shown), "{shown} of {left} cells of the clusters left are drawn");
        }

        /// Output that changes a row in place is seen while scrolled back, also
        /// in the row that a scroll by part of a row brings into view.
        #[test]
        fn a_row_changed_in_place_is_redrawn_while_scrolled_back() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let text: String = (0..stage.rows * 2).map(|i| format!("line {i}\r\n")).collect();
            let cell_height = f64::from(stage.renderer.cell_size().1);
            for (part, live) in [(0.0, 1), (-0.5, 1), (-0.5, stage.rows - 3)] {
                let panes = stage.full_pane(&text);
                panes[0].grid.lock().scroll_display(3);
                panes[0].grid.lock().scroll_pixels(part * cell_height, cell_height);
                let before = stage.draw(&panes, Shown::default());
                feed(&mut panes[0].grid.lock(), &format!("\x1b[{};1H50 %", live + 1));
                let got = stage.redraw(&panes, Shown::default());
                let want = stage.draw(&panes, Shown::default());
                assert!(want != before, "live row {live} is in view");
                assert!(got == want, "live row {live}, scrolled back 3 rows and {part}: the old text stays");
            }
        }

        /// The popup stays inside the grid below the title bar and the tab
        /// strip, and `history_popup_geometry` (mouse, scrolling) says what is
        /// drawn.
        #[test]
        fn the_history_popup_fits_the_grid_below_the_bands() {
            use crate::terminal::history::MatchResult;
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (_, ch) = stage.renderer.cell_size();
            let items: VecDeque<String> = (0..40).map(|i| format!("command {i}")).collect();
            let filtered: Vec<MatchResult> =
                (0..40).map(|item_index| MatchResult { item_index, score: 0, match_indices: vec![0] }).collect();
            let history = HistoryView {
                is_open: true, query: "c", selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &filtered, notice: None,
            };
            let titles = ["one".to_string(), "two".to_string()];
            let mut failed = Vec::new();
            for (window_rows, bands) in [9, 12, 14, 24].into_iter().flat_map(|h| [(h, 0), (h, 1), (h, 2)]) {
                stage.resize(WIDTH, window_rows * ch as usize + 8);
                stage.renderer.set_titlebar(bands == 2);
                let (cols, rows) = stage.renderer.grid_size_for_tabs(bands);
                (stage.cols, stage.rows) = (cols, rows);
                let panes = stage.full_pane("\x1b[?25l");
                let tabs = (bands > 0).then(|| TabBarView { titlebar: bands == 2, ..TabBarView::new(&titles, 0) });
                stage.renderer.invalidate();
                assert!(stage.renderer.render_panes(&panes, tabs, None, true, Some(history), &SearchBar::new(), "", None, &[], &[]));

                let (_, y0, _, h, visible) = stage.renderer.history_popup_geometry(&history, bands).expect("popup fits");
                let grid: Vec<_> = stage.renderer.instances.as_slice()[..cols * (rows + bands)].chunks(cols).collect();
                // The popup's own backgrounds, plain and selected.
                let drawn: Vec<usize> = (0..grid.len())
                    .filter(|&r| grid[r].iter().any(|i| [0x1819_2490, 0x3134_4C90].contains(&i.bg)))
                    .collect();
                // Each entry has one matched character in the match color.
                let entries = grid.iter().filter(|row| row.iter().any(|i| i.fg == 0xF9E2_AF80)).count();
                if y0 < bands || y0 + h > rows + bands || drawn != (y0..y0 + h).collect::<Vec<_>>() || entries != visible {
                    failed.push(format!(
                        "{window_rows} rows, {bands} bands: popup {y0}..{} of {bands}..{}, drawn {drawn:?}, {entries} of {visible} entries",
                        y0 + h, rows + bands,
                    ));
                }
            }
            assert!(failed.is_empty(), "{failed:#?}");
        }

        /// `history_notice_seen` against the cells of the frame, with an
        /// inspector as wide as the window and of every height.
        #[test]
        fn a_history_notice_counts_as_seen_only_where_the_frame_shows_it() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (_, ch) = stage.renderer.cell_size();
            let space = stage.renderer.atlas.slot(&stage.renderer.queue, ' ' as u32) as u32;
            let items = VecDeque::new();
            let history = HistoryView {
                is_open: true, query: "", selected: 0, scroll_offset: 0,
                sort_mode: SortMode::Relevance, items: &items, filtered: &[], notice: Some("Not found"),
            };
            let titles = ["one".to_string(), "two".to_string()];
            let mut wrong = Vec::new();
            let mut seen_and_hidden = [0; 2];
            for (window_rows, bands) in [8, 9, 12, 16, 24].into_iter().flat_map(|h| [(h, 0), (h, 1), (h, 2)]) {
                stage.resize(WIDTH, window_rows * ch as usize + 8);
                stage.renderer.set_titlebar(bands == 2);
                let (cols, rows) = stage.renderer.grid_size_for_tabs(bands);
                (stage.cols, stage.rows) = (cols, rows);
                let panes = stage.full_pane("\x1b[?25l");
                for body in 0..rows {
                    // No inspector, then one with 1, 2, ... lines below its title.
                    let lines: Vec<String> = std::iter::once("Inspector".to_string()).chain((0..body).map(|_| "x".repeat(cols))).collect();
                    let inspector = (body > 0).then_some(&lines[..]);
                    let tabs = (bands > 0).then(|| TabBarView { titlebar: bands == 2, ..TabBarView::new(&titles, 0) });
                    stage.renderer.invalidate();
                    assert!(stage.renderer.render_panes(&panes, tabs, None, true, Some(history), &SearchBar::new(), "", inspector, &[], &[]));
                    let shown = stage.renderer.instances.as_slice()[..cols * (rows + bands)].iter()
                        .any(|i| i.fg == 0xFAB3_8780 && i.glyph != space);
                    seen_and_hidden[usize::from(!shown)] += 1;
                    if stage.renderer.history_notice_seen(&history, bands, inspector) != shown {
                        wrong.push(format!("{window_rows} rows, {bands} bands, inspector of {body} lines: shown {shown}"));
                    }
                }
            }
            assert!(seen_and_hidden.iter().all(|&n| n > 0), "both outcomes occur: {seen_and_hidden:?}");
            assert!(wrong.is_empty(), "{wrong:#?}");
        }

        /// `history_selection_seen` against the cells of the frame, with
        /// inspectors of many sizes over the first and the last row drawn.
        #[test]
        fn a_history_selection_counts_as_seen_only_where_the_frame_shows_all_of_it() {
            use crate::terminal::history::MatchResult;
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (_, ch) = stage.renderer.cell_size();
            let titles = ["one".to_string(), "two".to_string()];
            let mut wrong = Vec::new();
            let mut seen_and_hidden = [0; 2];
            // The second one is cut, with an ellipsis in its last column.
            for length in [6, 200] {
                let items = VecDeque::from(vec!["x".repeat(length); 40]);
                let filtered: Vec<MatchResult> =
                    (0..40).map(|item_index| MatchResult { item_index, score: 0, match_indices: Vec::new() }).collect();
                for (window_rows, bands) in [(9, 0), (16, 2)] {
                    stage.resize(WIDTH, window_rows * ch as usize + 8);
                    stage.renderer.set_titlebar(bands == 2);
                    let (cols, rows) = stage.renderer.grid_size_for_tabs(bands);
                    (stage.cols, stage.rows) = (cols, rows);
                    let panes = stage.full_pane("\x1b[?25l");
                    let mut history = HistoryView {
                        is_open: true, query: "", selected: 0, scroll_offset: 3,
                        sort_mode: SortMode::Relevance, items: &items, filtered: &filtered, notice: None,
                    };
                    let (_, _, popup_w, _, visible) = stage.renderer.history_popup_geometry(&history, bands).expect("popup fits");
                    let whole = length.min(popup_w - 7);
                    // Above the rows drawn, the first, the last, and below them.
                    for selected in [2, 3, 2 + visible, 3 + visible] {
                        history.selected = selected;
                        for (body, width) in (0..rows).step_by(2).flat_map(|body| (0..cols).step_by(9).map(move |width| (body, width))) {
                            let lines: Vec<String> = std::iter::once("I".to_string()).chain((0..body).map(|_| "y".repeat(width))).collect();
                            let inspector = (body > 0).then_some(&lines[..]);
                            let tabs = (bands > 0).then(|| TabBarView { titlebar: bands == 2, ..TabBarView::new(&titles, 0) });
                            stage.renderer.invalidate();
                            assert!(stage.renderer.render_panes(&panes, tabs, None, true, Some(history), &SearchBar::new(), "", inspector, &[], &[]));
                            // The arrow has another color; the ellipsis is right of the last character.
                            let drawn = stage.renderer.instances.as_slice()[..cols * (rows + bands)].iter()
                                .filter(|i| i.fg == 0xFFFF_FF80 && i.bg == 0x3134_4C90).count();
                            let ellipsis = stage.renderer.instances.as_slice()[..cols * (rows + bands)].iter()
                                .any(|i| i.fg == 0x6C70_8680 && i.bg == 0x3134_4C90);
                            let shown = drawn == whole && ellipsis == (length > whole);
                            seen_and_hidden[usize::from(!shown)] += 1;
                            if stage.renderer.history_selection_seen(&history, bands, inspector) != shown {
                                wrong.push(format!("{length} characters, {window_rows} rows, {bands} bands, selected {selected}, inspector {body}x{width}: {drawn} of {whole} drawn, ellipsis {ellipsis}"));
                            }
                        }
                    }
                }
            }
            assert!(seen_and_hidden.iter().all(|&n| n > 0), "both outcomes occur: {seen_and_hidden:?}");
            assert!(wrong.is_empty(), "{} wrong, first: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
        }

        #[test]
        fn images_of_both_signs_are_cut_by_the_same_box() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let shown = Shown { history: true, ..Shown::default() };
            let half = cols / 2;
            let with = stage.full_pane(&format!(
                "\x1b[?25l{}{}",
                image(1, 0, half, rows, -1),
                image(2, half, cols - half, rows, 0)
            ));
            let without = stage.full_pane(&format!(
                "\x1b[?25l{}{}",
                unseen(9, 0, half, rows, -1),
                unseen(8, half, cols - half, rows, 0)
            ));
            let cells = stage.covered(&with, shown);
            let want = stage.draw(&without, shown);
            let got = stage.draw(&with, shown);
            assert!(stage.pixels(&got, cells) == stage.pixels(&want, cells), "an image shows in the popup");
            assert_eq!(stage.middle(&got, 0, rows - 1), MAGENTA);
            assert_eq!(stage.middle(&got, cols - 1, rows - 1), MAGENTA);
        }

        #[test]
        fn text_over_the_default_background_stays_readable_over_an_image() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let (cols, rows) = (stage.cols, stage.rows);
            let none = Shown::default();
            let with = stage.full_pane(&format!("\x1b[?25l{}\x1b[2;3H", image(1, 0, cols, rows, 0)));
            let without = stage.full_pane("\x1b[?25l\x1b[2;3H");
            for (name, shown, cells) in [
                ("link preview", Shown { link: true, ..none }, (0, rows - 1, link().url.len(), 1)),
                ("composition", Shown { preedit: "xin", ..none }, (2, 1, 3, 1)),
            ] {
                let want = stage.draw(&without, shown);
                let got = stage.draw(&with, shown);
                assert!(stage.pixels(&got, cells) == stage.pixels(&want, cells), "{name} is under the image");
                assert_eq!(stage.middle(&got, cols - 1, rows - 1), MAGENTA, "{name}: the rest keeps the image");
            }
        }

        #[test]
        fn a_composition_is_drawn_while_the_cursor_is_hidden() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let composing = Shown { preedit: "xin", ..Shown::default() };
            let visible = stage.full_pane("ab\r\ncd");
            let hidden = stage.full_pane("ab\r\ncd\x1b[?25l");
            let cells = (2, 1, 3, 1);
            let cursor = (2, 1, 1, 1);

            let blank = stage.draw(&hidden, Shown::default());
            let block = stage.draw(&visible, Shown::default());
            assert_ne!(stage.pixels(&block, cursor), stage.pixels(&blank, cursor), "a visible cursor is a block");
            assert_eq!(stage.pixels(&blank, cursor), stage.pixels(&blank, (10, 1, 1, 1)), "a hidden cursor is not drawn");

            let want = stage.draw(&visible, composing);
            let got = stage.draw(&hidden, composing);
            assert!(stage.pixels(&got, cells) == stage.pixels(&want, cells), "the composition is not drawn");
            // The cursor moves to the composition's end; hidden, it draws no
            // block there.
            assert_eq!(stage.pixels(&got, (5, 1, 1, 1)), stage.pixels(&blank, (10, 1, 1, 1)));
        }

        #[test]
        fn a_composition_follows_a_hidden_cursor() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let composing = Shown { preedit: "xin", ..Shown::default() };
            let panes = stage.full_pane("\x1b[?25l");
            let empty = stage.draw(&panes, Shown::default());
            stage.redraw(&panes, composing);
            // The cursor moves and no cell is written.
            feed(&mut panes[0].grid.lock(), "\x1b[3;5H");
            let moved = stage.redraw(&panes, composing);
            assert!(stage.pixels(&moved, (0, 0, 3, 1)) == stage.pixels(&empty, (0, 0, 3, 1)), "left behind");
            assert!(stage.pixels(&moved, (4, 2, 3, 1)) != stage.pixels(&empty, (4, 2, 3, 1)), "not moved");
        }

        #[test]
        fn a_cursor_scrolled_out_of_view_takes_no_composition() {
            let _gpu = crate::render::backend::TEST_GPU.lock();
            let mut stage = Stage::new();
            let text = format!("{}\x1b[?25l", "line\r\n".repeat(stage.rows * 2));
            let panes = stage.full_pane(&text);
            panes[0].grid.lock().scroll_display(stage.rows as isize);
            let empty = stage.draw(&panes, Shown::default());
            let got = stage.draw(&panes, Shown { preedit: "xin", ..Shown::default() });
            assert!(empty == got, "a composition was drawn without a cursor in view");
        }
    }
}

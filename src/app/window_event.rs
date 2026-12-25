//! Window event routing: `handle_window_event` and its per-event handlers.

use super::pointer::alt_screen_scroll;
use super::pointer::drag_scrollbar;
use super::pointer::pane_cell_at_mouse;
use super::pointer::{report_held, report_mouse};
use super::pointer::scrollbar_at_mouse;
use super::pointer::{link_under_pointer, update_hovered_link};
use crate::probe::{Wait, UI_WAIT};
use crate::tab::{HoveredPaneLink, Tab};
use super::tabs::close_last_window;
use super::tabs::close_tab_at;
use super::tabs::confirm_close;
use super::tabs::duplicate_active_tab;
use super::tabs::select_tab;
use super::tab_tearoff::{ping_drag, tear_off_if_dragged_out};
use super::tabs::begin_tab_drag;
use super::tabs::drag_tab;
use super::tabs::end_tab_drag;
use super::search_ui::history_payload;
use super::terminal_io::write_pane_input;
use super::terminal_io::write_pty;
use super::window::apply_system_appearance;
use super::window::refresh_tab_titles;
use super::window::{sync_size, sync_size_after_user_resize};
use super::{config_notice, App};
use super::ime::{drop_composition, finish_composition, handle_ime};
use super::keyboard::handle_key;

use crate::terminal::grid;
use crate::{config, mouse, scroll};
use crate::platform;

use crate::platform::gui::{ButtonState, MouseButton, PhysicalPosition, ScrollDelta, Theme, TouchPhase, WindowEvent, WindowId};

use crate::terminal::grid::Selection;
use crate::paste::{paste_payload, shell_quote};
use crate::platform::clipboard::{copy_to_clipboard, copy_to_primary, paste_from_primary};
use crate::platform::process::open_target;
use crate::render::renderer::{TabBarAction, WindowControl};
use super::csd::{update_corner_radius, edge_at_pointer, left_press_target, LeftPress, run_control, set_server_decorations, follow_window_state, toggle_maximized, update_edge_cursor};


impl App {
    pub(super) fn handle_window_event(&mut self, id: WindowId, event: WindowEvent) {
        let event = match event {
            WindowEvent::CursorMoved(position) => return self.on_cursor_moved(id, position),
            WindowEvent::MouseInput { state: btn_state, button } => return self.on_mouse_input(id, btn_state, button),
            WindowEvent::MouseWheel { delta, phase } => return self.on_mouse_wheel(id, delta, phase),
            WindowEvent::Focused(focused) => return self.on_focused(id, focused),
            WindowEvent::RedrawRequested => return self.on_redraw_requested(id),
            other => other,
        };
        let waker = self.waker.clone();
        let Some(s) = self.window_mut(id) else { return };
        match event {
            WindowEvent::CloseRequested => {
                if confirm_close(&s.config, s.tabs.iter().flat_map(|t| &t.panes), "this window") {
                    s.ai.clear();
                    s.tabs.clear();
                    close_last_window(s);
                }
            }

            WindowEvent::ModifiersChanged(m) => {
                s.mods = m;
                update_hovered_link(s);
            }

            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    s.renderer.resize(size.width, size.height);
                    update_corner_radius(s);
                    sync_size_after_user_resize(s);
                    s.window.request_redraw();
                }
            }

            WindowEvent::StateChanged { .. } => follow_window_state(s),

            // Only Linux draws its own frame; only Wayland sends this.
            WindowEvent::ServerDecorations(server) if cfg!(target_os = "linux") => set_server_decorations(s, server),

            WindowEvent::ScaleFactorChanged(scale_factor) => {
                let px = (s.font_pt * scale_factor as f32).round();
                s.renderer.set_font_px(px, scale_factor);
                super::window::keep_config_size(s, scale_factor);
                let sz = s.window.inner_size();
                s.renderer.resize(sz.width, sz.height);
                update_corner_radius(s);
                sync_size(s);
                platform::apply_window_config(&s.window, &(&s.config).into());
                s.window.request_redraw();
            }

            WindowEvent::KeyHeldSinceFocus(key) => s.held_shortcut.held_since_focus(key),

            WindowEvent::Key(event) => {
                if s.occluded {
                    s.occluded = false;
                    let sz = s.window.inner_size();
                    if sz.width > 0 && sz.height > 0 {
                        s.renderer.resize(sz.width, sz.height);
                    }
                    s.renderer.invalidate();
                }
                if event.pressed && s.renderer.set_bell_border(false) {
                    s.window.request_redraw();
                }
                // The key still goes to the program.
                if config_notice::is_typing(&event) && s.config_notice.close_on_typing() {
                    s.renderer.invalidate();
                    s.window.request_redraw();
                }
                if s.ime.preedit.is_empty() {
                    handle_key(s, &event, &waker);
                }
            }

            WindowEvent::Ime(ime) => {
                if config_notice::types_text(&ime) && s.config_notice.close_on_typing() {
                    s.renderer.invalidate();
                    s.window.request_redraw();
                }
                handle_ime(s, ime);
            }

            // Dropped files paste their shell-quoted paths, separated by spaces.
            WindowEvent::DroppedFile(path) => {
                if let Some(tab) = s.tabs.get(s.active)
                    && let Some(pane) = tab.active_pane() {
                        let bracketed = pane.grid.lock().modes.bracketed_paste;
                        let text = format!("{} ", shell_quote(&path.to_string_lossy()));
                        write_pane_input(pane,&mut s.ai,&paste_payload(&text, bracketed));
                    }
            }

            WindowEvent::ThemeChanged(theme) => {
                let dark = theme == Theme::Dark;
                if dark != grid::color_scheme_is_dark() {
                    grid::set_color_scheme_dark(dark);
                    apply_system_appearance(s);
                }
            }

            WindowEvent::Occluded(occluded) => {
                s.renderer.capture_occlusion(occluded);
                s.occluded = occluded;
                if occluded {
                    s.renderer.shrink_drawables();
                    platform::release_free_memory();
                } else {
                    let sz = s.window.inner_size();
                    if sz.width > 0 && sz.height > 0 {
                        s.renderer.resize(sz.width, sz.height);
                    }
                    s.renderer.invalidate();
                    s.window.request_redraw();
                }
            }

            _ => {}
        }
    }

    pub(super) fn on_cursor_moved(&mut self, id: WindowId, position: PhysicalPosition<f64>) {
        let Some(s) = self.window_mut(id) else { return };
        s.pointer.mouse_pos = (position.x, position.y);
        if s.tabs.is_empty() {
            return;
        }
        if s.pointer.mouse_hidden {
            s.window.set_cursor_visible(true);
            s.pointer.mouse_hidden = false;
        }
        if s.inspector.shown {
            s.window.request_redraw();
        }
        s.renderer.set_mouse(position.x, position.y);
        if s.csd
            && !s.pointer.selecting
            && s.pointer.scrollbar_drag.is_none()
            && s.pointer.tab_drag.is_none()
            && s.pointer.drag_holder.is_none()
        {
            let on_edge = update_edge_cursor(s);
            if on_edge != s.pointer.on_edge {
                s.pointer.on_edge = on_edge;
                if !on_edge {
                    s.window.set_cursor(s.pointer.pointer_icon);
                }
            }
            if on_edge {
                return;
            }
        }
        if s.pointer.drag_holder.is_some() {
            ping_drag(s);
            return;
        }
        if s.pointer.tab_drag.is_some() {
            drag_tab(s);
            if s.pointer.tab_drag.as_ref().is_some_and(|drag| drag.follower().is_some()) {
                ping_drag(s);
            }
            return;
        }
        if let Some(pane_id) = s.pointer.scrollbar_drag {
            drag_scrollbar(s, pane_id);
            return;
        }
        if !s.pointer.selecting && !s.history_search.is_open {
            let owned = match s.pointer.reported_presses.dragging() {
                Some((button, pane_id)) => report_held(s, pane_id, button, mouse::Action::Motion),
                None => report_mouse(s, mouse::Button::None, mouse::Action::Motion),
            };
            if owned {
                return;
            }
        }
        if s.pointer.selecting {
            if let (Some(start), Some(pane_id)) = (s.pointer.last_click_cell, s.pointer.active_click_pane_id) {
                let bands = s.bands();
                let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
                if let Some((cell_row, cell_col)) = s.renderer.pixel_to_cell(position.x, position.y, bands, cols, rows) {
                    let tab = &s.tabs[s.active];
                    let rects = tab.compute_pane_rects(cols, rows);
                    if let Some(target) = rects.iter().find(|r| r.id == pane_id) {
                        let pane_col = cell_col.saturating_sub(target.col).min(target.cols.saturating_sub(1));
                        let top = s.renderer.cell_origin_px(target.row, target.col, bands).1;
                        let (pane_row, pane_col) = tab.pane(pane_id).map_or((cell_row.saturating_sub(target.row), pane_col), |p| {
                            let g = p.grid.lock();
                            let row = g.viewport_row(position.y - top, s.renderer.cell_size().1 as f64);
                            (row, g.logical_col(row, pane_col))
                        });
                        let end = (pane_row, pane_col);
                        if s.pointer.extend_drag {
                            if let Some(pane) = tab.pane(pane_id) {
                                pane.grid.lock().set_selection_end(pane_row, pane_col);
                                s.window.request_redraw();
                            }
                        } else if end != start || s.pointer.drag_moved {
                            s.pointer.drag_moved = true;
                            if let Some(pane) = tab.pane(pane_id) {
                                pane.grid.lock().set_selection(Some(Selection { start, end }));
                                s.window.request_redraw();
                            }
                        }
                    }
                }
            }
        } else {
            update_hovered_link(s);
        }
    }

    pub(super) fn on_mouse_input(&mut self, id: WindowId, btn_state: ButtonState, button: MouseButton) {
        let waker = self.waker.clone();
        let Some(s) = self.window_mut(id) else { return };
        if s.tabs.is_empty() {
            return;
        }
        // The history popup's clicks act on the list its query found: a word added
        // to the query now would change what is under the pointer.
        if btn_state == ButtonState::Pressed && !s.history_search.is_open {
            finish_composition(s);
        }
        let reported = match button {
            MouseButton::Left => Some(mouse::Button::Left),
            MouseButton::Middle => Some(mouse::Button::Middle),
            MouseButton::Right => Some(mouse::Button::Right),
            MouseButton::Side(number) => Some(mouse::Button::Side(number)),
            MouseButton::Other => None,
        };
        // A release belongs to the pane that got the press, even one closed since:
        // the pane now under the pointer never saw that press. A press forgets one
        // whose release never came.
        if let Some(b) = reported
            && let Some(pane_id) = s.pointer.reported_presses.release(b)
            && btn_state == ButtonState::Released
        {
            report_held(s, pane_id, b, mouse::Action::Release);
            return;
        }
        if button == MouseButton::Left {
            // A release that never arrived (the new window grabbed the pointer) must not
            // leave the torn-off window following the pointer: a new press ends that drag.
            if btn_state == ButtonState::Pressed {
                if let Some(holder) = s.pointer.drag_holder.take() {
                    s.requests.drag_release = Some(holder);
                } else if s.pointer.tab_drag.as_ref().is_some_and(|drag| drag.is_detached()) {
                    end_tab_drag(s);
                }
                let scrollbar = if s.history_search.is_open { None } else { scrollbar_at_mouse(s) };
                let mut target = left_press_target(edge_at_pointer(s), scrollbar);
                if let LeftPress::Resize(direction) = target {
                    if s.window.drag_resize_window(direction).is_ok() {
                        return;
                    }
                    target = left_press_target(None, scrollbar);
                }
                if let LeftPress::Scrollbar(pane_id) = target {
                    s.pointer.scrollbar_drag = Some(pane_id);
                    drag_scrollbar(s, pane_id);
                    return;
                }
            }
            if btn_state == ButtonState::Released {
                let follower = s.pointer.tab_drag.as_ref().and_then(|drag| drag.follower());
                if let Some(holder) = s.pointer.drag_holder.take() {
                    s.requests.drag_release = Some(holder);
                    return;
                }
                // The tab must still be marked as dragged to be torn off.
                let torn_off = tear_off_if_dragged_out(s);
                let ended = end_tab_drag(s);
                if let Some(target) = follower {
                    s.requests.drag_release = Some(target);
                }
                if ended || torn_off {
                    return;
                }
            }
            if btn_state == ButtonState::Released && s.pointer.scrollbar_drag.take().is_some() {
                return;
            }
        }
        if let Some(b) = reported
            && btn_state == ButtonState::Pressed
            && !s.history_search.is_open
            && !s.pointer.selecting
            && report_mouse(s, b, mouse::Action::Press)
        {
            // The press made its pane the active one.
            let pane_id = s.tabs[s.active].active_pane_id;
            s.pointer.reported_presses.press(b, pane_id);
            return;
        }
        if button == MouseButton::Middle
            && btn_state == ButtonState::Pressed
            && !s.history_search.is_open
            && !s.search.is_open
            && let Some(text) = paste_from_primary().filter(|t| !t.is_empty())
        {
            super::actions::paste_text(s, &text);
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        if s.history_search.is_open {
            if btn_state == ButtonState::Pressed
                && let Some((x0, y0, popup_w, popup_h, visible_rows)) =
                    s.renderer.history_popup_geometry(&s.history_search.view(), s.bands())
                {
                    let bands = s.bands();
                    let (cols, rows) = s.renderer.grid_size_for_tabs(bands);
                    if let Some((cell_row, cell_col)) =
                        s.renderer.pixel_to_cell(s.pointer.mouse_pos.0, s.pointer.mouse_pos.1, bands, cols, rows)
                    {
                        let r = cell_row + bands;
                        let c = cell_col;
                        if c < x0 || c >= x0 + popup_w || r < y0 || r >= y0 + popup_h {
                            s.history_search.close();
                            drop_composition(s);
                            s.renderer.invalidate();
                            s.window.request_redraw();
                            return;
                        }
                        if r >= y0 + 3 && r < y0 + 3 + visible_rows {
                            let item_idx = s.history_search.scroll_offset + (r - (y0 + 3));
                            if item_idx < s.history_search.filtered.len() {
                                let now = std::time::Instant::now();
                                let quick = s.pointer.last_click_time.is_some_and(|t| now.duration_since(t).as_millis() <= 400);
                                s.pointer.last_click_time = Some(now);
                                if let Some(cmd) = s.history_search.click(item_idx, quick) {
                                    // The next click is the first one in the pane.
                                    s.pointer.last_click_time = None;
                                    drop_composition(s);
                                    if let Some(pane) = s.tabs[s.active].active_pane() {
                                        let payload = history_payload(&cmd, true, s.config.ai.trigger(), &pane.grid.lock());
                                        write_pane_input(pane,&mut s.ai,&payload);
                                    }
                                }
                                s.renderer.invalidate();
                                s.window.request_redraw();
                                return;
                            }
                        }
                    } else {
                        s.history_search.close();
                        drop_composition(s);
                        s.renderer.invalidate();
                        s.window.request_redraw();
                        return;
                    }
                }
            return;
        }
        match btn_state {
            ButtonState::Pressed => {
                #[cfg(target_os = "macos")]
                let cmd_pressed = s.mods.sup;
                #[cfg(not(target_os = "macos"))]
                let cmd_pressed = s.mods.ctrl || s.mods.sup;

                if cmd_pressed
                    // No hovered link may only mean that the lookup was slow.
                    && let Some(hovered) = s.pointer.hovered_link.clone()
                        .or_else(|| link_under_pointer(s, Wait::Action(UI_WAIT))) {
                        open_link(s.tabs.get_mut(s.active), &hovered, open_target);
                        return;
                    }

                if let Some(action) = s.renderer.hit_test_tab_bar(s.pointer.mouse_pos.0, s.pointer.mouse_pos.1, &s.tab_titles) {
                    match action {
                        TabBarAction::Select(idx) => {
                            select_tab(s, idx);
                            begin_tab_drag(s, idx);
                        },
                        TabBarAction::CloseTab(idx) => close_tab_at(s, idx),
                        TabBarAction::NewTab => duplicate_active_tab(s, &waker),
                        TabBarAction::Control(WindowControl::Close) => {
                            if confirm_close(&s.config, s.tabs.iter().flat_map(|t| &t.panes), "this window") {
                                s.ai.clear();
                                s.tabs.clear();
                                close_last_window(s);
                            }
                        }
                        TabBarAction::Control(control) => run_control(s, control),
                        TabBarAction::TitleBar => {
                            let now = std::time::Instant::now();
                            let double = s.pointer.last_title_click.take()
                                .is_some_and(|t| now.duration_since(t).as_millis() <= 400);
                            if double {
                                toggle_maximized(s);
                            } else {
                                s.pointer.last_title_click = Some(now);
                                let _ = s.window.drag_window();
                            }
                        }
                    }
                    return;
                }
                let mut switched_active_pane = false;
                {
                    let target = pane_cell_at_mouse(s);
                    let tab = &mut s.tabs[s.active];
                    if let Some((clicked_id, pane_row, pane_col)) = target {

                        if tab.active_pane_id != clicked_id {
                            tab.active_pane_id = clicked_id;
                            switched_active_pane = true;
                        }
                        s.pointer.active_click_pane_id = Some(clicked_id);

                        // Shift+Click extends the pane's selection to the mouse;
                        // dragging on keeps moving its end.
                        let extended = s.mods.shift
                            && tab.pane(clicked_id).is_some_and(|p| p.grid.lock().extend_selection(pane_row, pane_col));
                        s.pointer.extend_drag = extended;
                        if extended {
                            s.pointer.selecting = true;
                            s.pointer.drag_moved = true;
                            s.window.request_redraw();
                        }

                        let now = std::time::Instant::now();
                        let multi_click = !extended
                            && s.pointer.last_click_time.is_some_and(|t| now.duration_since(t).as_millis() <= 450)
                            && s.pointer.last_click_cell.is_some_and(|(lr, _)| lr == pane_row);

                        s.pointer.click_count = if multi_click {
                            (s.pointer.click_count % 3) + 1
                        } else {
                            1
                        };
                        // A Shift+Click never starts a double-click.
                        s.pointer.last_click_time = (!extended).then_some(now);
                        s.pointer.last_click_cell = Some((pane_row, pane_col));

                        if let Some(pane) = tab.pane(clicked_id).filter(|_| !extended) {
                            match s.pointer.click_count {
                                // Double-click selects a block of text; again on a
                                // selected block, the whole line.
                                2 => {
                                    let line_text = {
                                        let mut g = pane.grid.lock();
                                        if std::mem::take(&mut s.pointer.click_on_selected_block) {
                                            g.widen_block(pane_row, pane_col)
                                        } else {
                                            g.select_block(pane_row, pane_col)
                                        }
                                    };
                                    if !line_text.is_empty() {
                                        copy_to_primary(&line_text);
                                        if s.config.copy_on_select {
                                            copy_to_clipboard(&line_text);
                                        }
                                    }
                                    s.pointer.selecting = false;
                                    s.pointer.drag_moved = false;
                                    s.window.request_redraw();
                                }
                                3 => {
                                    let line_text = pane.grid.lock().select_line(pane_row);
                                    if !line_text.is_empty() {
                                        copy_to_primary(&line_text);
                                        if s.config.copy_on_select {
                                            copy_to_clipboard(&line_text);
                                        }
                                    }
                                    s.pointer.selecting = false;
                                    s.pointer.drag_moved = false;
                                    s.window.request_redraw();
                                }
                                _ => {
                                    let mut g = pane.grid.lock();
                                    s.pointer.click_on_selected_block = g.is_block_selected(pane_row, pane_col);
                                    g.set_selection(None);
                                    drop(g);
                                    s.pointer.selecting = true;
                                    s.pointer.drag_moved = false;
                                    s.window.request_redraw();
                                }
                            }
                        }
                    }
                }
                if switched_active_pane {
                    refresh_tab_titles(s);
                    s.renderer.invalidate();
                }
            }
            ButtonState::Released => {
                if s.pointer.selecting {
                    s.pointer.selecting = false;
                    if s.pointer.drag_moved {
                        if let Some(pane_id) = s.pointer.active_click_pane_id
                            && let Some(pane) = s.tabs.get(s.active).and_then(|t| t.pane(pane_id)) {
                                let text = pane.grid.lock().selected_text();
                                if let Some(t) = text {
                                    copy_to_primary(&t);
                                    if s.config.copy_on_select {
                                        copy_to_clipboard(&t);
                                    }
                                }
                            }
                    } else if s.pointer.click_count == 1 && !s.history_search.is_open
                        && let (Some(pane_id), Some((pane_row, pane_col))) =
                            (s.pointer.active_click_pane_id, s.pointer.last_click_cell)
                            && let Some(pane) = s.tabs.get(s.active).and_then(|t| t.pane(pane_id)) {
                                let move_bytes = pane
                                    .grid
                                    .lock()
                                    .calculate_cursor_movement_to(pane_row, pane_col);
                                if let Some(bytes) = move_bytes {
                                    write_pane_input(pane,&mut s.ai,&bytes);
                                    s.window.request_redraw();
                                }
                            }
                }
            }
        }
    }

    pub(super) fn on_mouse_wheel(&mut self, id: WindowId, delta: ScrollDelta, phase: TouchPhase) {
        let Some(s) = self.window_mut(id) else { return };
        if s.tabs.is_empty() {
            return;
        }
        if matches!(phase, TouchPhase::Started | TouchPhase::Cancelled) {
            s.pointer.wheel_scroll.reset();
        }
        if phase == TouchPhase::Cancelled {
            return;
        }
        let target_id = pane_cell_at_mouse(s).map_or(s.tabs[s.active].active_pane_id, |(id, _, _)| id);
        let target = if s.history_search.is_open { scroll::Target::History } else { scroll::Target::Pane(target_id) };
        let (amount, unit, precise) = match delta {
            ScrollDelta::Lines { y } => {
                let multiplier = if s.history_search.is_open { 1.0 } else { s.config.mouse_scroll_discrete };
                (y as f64 * multiplier, 1.0, false)
            }
            ScrollDelta::Pixels(p) => {
                let multiplier = if s.history_search.is_open { 1.0 } else { s.config.mouse_scroll_precision };
                (p.y * multiplier, s.renderer.cell_size().1.max(1) as f64, true)
            }
        };
        if precise && !s.history_search.is_open && !s.search.is_open && !s.inspector.shown
            && let Some(pane) = s.tabs[s.active].pane(target_id) {
                let mut g = pane.grid.lock();
                let local = g.modes.mouse_tracking == grid::MouseTracking::Off || s.mods.shift || s.mods.sup;
                if local && !g.alt_active {
                    let changed = g.scroll_pixels(amount, unit);
                    drop(g);
                    if changed { s.window.request_redraw(); }
                    return;
                }
            }
        let lines = s.pointer.wheel_scroll.push(amount, unit, target, precise);
        if s.history_search.is_open {
            let visible_rows = s.renderer.history_popup_geometry(&s.history_search.view(), s.bands()).map_or(10, |g| g.4);
            if lines > 0 {
                for _ in 0..lines.abs() {
                    s.history_search.select_prev();
                }
                s.renderer.invalidate();
                s.window.request_redraw();
            } else if lines < 0 {
                for _ in 0..lines.abs() {
                    s.history_search.select_next(visible_rows);
                }
                s.renderer.invalidate();
                s.window.request_redraw();
            }
            return;
        }
        if lines != 0 {
            let count = lines.unsigned_abs().min(20);
            let wheel = if lines > 0 { mouse::Button::WheelUp } else { mouse::Button::WheelDown };
            if report_mouse(s, wheel, mouse::Action::Press) {
                for _ in 1..count {
                    report_mouse(s, wheel, mouse::Action::Press);
                }
                return;
            }
            if alt_screen_scroll(s, lines) {
                return;
            }
            if let Some(pane) = s.tabs[s.active].pane(target_id) {
                pane.grid.lock().scroll_display(lines);
                s.window.request_redraw();
            }
        }
    }

    pub(super) fn on_focused(&mut self, id: WindowId, focused: bool) {
        // Another window forwards its pointer to this one: its drag outlives a focus change.
        let holds_forwarded_drag = self.windows.iter().any(|w| w.pointer.drag_holder == Some(id));
        let Some(s) = self.window_mut(id) else { return };
        if !focused {
            // Before the focus report: the word was typed while the pane had it.
            finish_composition(s);
            // Linux has no composition to end; its input method commits or drops it.
            // On macOS a word still here was ended by the input method itself, and
            // the event that takes or cancels it is on its way.
            if cfg!(target_os = "linux") {
                s.ime.preedit.clear();
            }
            // The new window of a torn-off tab takes focus, but the button is still
            // down here and this window keeps receiving the drag.
            if !holds_forwarded_drag && !s.pointer.tab_drag.as_ref().is_some_and(|drag| drag.is_detached()) {
                end_tab_drag(s);
            }
            s.pointer.wheel_scroll.reset();
        }
        s.focused = focused;
        if focused {
            s.focused_at = Some(std::time::Instant::now());
            s.occluded = false;
            let sz = s.window.inner_size();
            if sz.width > 0 && sz.height > 0 {
                s.renderer.resize(sz.width, sz.height);
            }
            s.renderer.invalidate();
            s.renderer.set_bell_border(false);
            platform::set_secure_input_menu_state(s.secure_input);
        }
        if s.secure_input {
            platform::set_secure_input(focused);
        }
        if let Some(tab) = s.tabs.get_mut(s.active).filter(|t| focused && t.bell) {
            tab.bell = false;
            refresh_tab_titles(s);
        }
        if let Some(tab) = s.tabs.get(s.active)
            && let Some(pane) = tab.active_pane() {
            let report_focus = pane.grid.lock().modes.focus_events;
            if report_focus {
                write_pty(pane, if focused { b"\x1b[I" } else { b"\x1b[O" });
            }
        }
        if focused {
            s.cursor_blink_epoch = std::time::Instant::now();
            let mtime = config::config_mtime();
            if mtime != s.config_mtime {
                s.requests.reload_config = true;
            }
        }
        if !s.tabs.is_empty() {
            s.window.request_redraw();
        }
    }

    pub(super) fn on_redraw_requested(&mut self, id: WindowId) {
        let Some(s) = self.windows.iter_mut().find(|s| s.window.id() == id) else { return };
        // A refused redraw is owed: the window asks again when it may draw.
        if s.occluded || !s.window.may_redraw() {
            return;
        }
        // The waker is left alone: output this draw misses is rendered by the
        // `WakeUp` already queued, or queues one.
        self.bench.render_observed(s);
    }
}

/// Open the link a click landed on, from its pane's directory if it needs one.
fn open_link(tab: Option<&mut Tab>, hovered: &HoveredPaneLink, open: impl FnOnce(&str, bool, Option<&std::path::Path>)) {
    let cwd = tab.and_then(|t| t.pane_mut(hovered.pane_id)).and_then(|p| p.link_cwd(&hovered.link));
    open(&hovered.link.url, hovered.link.is_path, cwd.as_deref().map(std::path::Path::new));
}

#[cfg(test)]
mod open_link_tests {
    use super::open_link;
    use crate::tab::{HoveredPaneLink, Pane, Tab};
    use crate::terminal::grid::{Grid, Hyperlink};
    use std::path::PathBuf;

    /// Where a click on `url` in a pane whose shell reported `/` opens it from,
    /// and whether the click waited for that directory.
    fn opened_from(url: &str) -> (Option<PathBuf>, bool) {
        let grid = std::sync::Arc::new(parking_lot::Mutex::new(Grid::new(80, 24)));
        grid.lock().reported_cwd = Some("/".into());
        let pty = crate::terminal::pty::Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
        let mut pane = Pane::new(1, grid, pty);
        pane.probe_wait = std::time::Duration::from_secs(30);
        let mut tab = Tab::new(2, pane);
        let link = Hyperlink { url: url.into(), is_path: true, spans: Vec::new() };
        let mut from = None;
        open_link(Some(&mut tab), &HoveredPaneLink { pane_id: 1, link }, |opened, is_path, cwd| {
            assert_eq!((opened, is_path), (url, true));
            from = Some(cwd.map(PathBuf::from));
        });
        (from.expect("the link is opened"), !tab.panes[0].cwd_waits_asked().is_zero())
    }

    #[test]
    fn a_click_asks_for_the_directory_only_for_a_relative_path() {
        assert_eq!(opened_from("./file"), (Some(PathBuf::from("/")), true));
        for url in ["/mnt/dead/file", "~/file"] {
            assert_eq!(opened_from(url), (None, false), "{url}");
        }
    }
}

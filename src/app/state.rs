//! Per-window state.

use super::keyboard::HeldShortcut;
use std::sync::Arc;

use crate::render::renderer;
use crate::{ai, config, scroll};
use crate::platform;
use crate::{HoveredPaneLink, Tab};

use crate::input::PhysicalKey;
use crate::platform::gui::{CursorIcon, LogicalPosition, Window, WindowId};

use super::history_ui::HistorySearch;
use crate::render::renderer::Renderer;
use crate::terminal::search::SearchBar;
use crate::split::PaneRect;

pub(super) struct State {
    pub(super) ai: std::collections::BTreeMap<u64, ai::PaneState>,
    /// Declared before `window`: fields drop in order, and the GPU surface
    /// must be destroyed while its window and display connection still exist.
    pub(super) renderer: Renderer,
    pub(super) window: Arc<Window>,
    pub(super) tabs: Vec<Tab>,
    pub(super) tab_titles: Vec<String>,
    /// Column offsets of tab-bar tabs while one is dragged or settling.
    pub(super) tab_anim: super::tab_anim::TabAnim,
    pub(super) pane_rects: Vec<PaneRect>,
    pub(super) render_panes: Vec<renderer::RenderPane>,
    pub(super) active: usize,
    pub(super) mods: crate::keymap::Mods,
    pub(super) font_pt: f32,
    pub(super) pointer: PointerState,
    /// Last desktop notification shown, to rate-limit OSC 9 / 777 floods.
    pub(super) last_notification: Option<std::time::Instant>,
    /// Secure Keyboard Entry requested (macOS); held only while focused.
    pub(super) secure_input: bool,
    pub(super) config: config::Config,
    /// The color scheme this window opened in or last applied, so a system
    /// appearance switch reaches it even after another window already set
    /// the global scheme (`switch_system_appearance`).
    pub(super) color_scheme_dark: bool,
    pub(super) config_mtime: Option<std::time::SystemTime>,
    /// The directory given to AppKit as the window's document, and its pane.
    #[cfg(target_os = "macos")]
    pub(super) represented_filename: Option<(u64, String)>,
    /// What the last config load found wrong, its shader files included, until
    /// the event loop took it.
    pub(super) config_problems: Option<Vec<String>>,
    /// Keys whose press Litty handled itself (shortcuts, search box), so their
    /// release is not reported to a Kitty-protocol application either.
    pub(super) consumed_keys: Vec<PhysicalKey>,
    /// Which shortcut press the arriving key repeats belong to.
    pub(super) held_shortcut: HeldShortcut,
    /// Caps / Num Lock inferred from key presses (`keymap::infer_locks`), for
    /// platforms that do not report them.
    pub(super) locks: u8,
    pub(super) cursor_blink_epoch: std::time::Instant,
    pub(super) focused: bool,
    /// When the window last got the focus, for a Dock click with none visible.
    pub(super) focused_at: Option<std::time::Instant>,
    pub(super) history_search: HistorySearch,
    /// Find-in-terminal box (`Cmd+F` / `Ctrl+Shift+F`).
    pub(super) search: SearchBar,
    pub(super) first_frame: bool,
    pub(super) ime: ImeState,
    /// A frame was skipped because an application is in synchronized output.
    pub(super) sync_pending: bool,
    /// Wake-ups for a held frame and for the custom shader's next one
    /// (`window::frame_deadline`).
    pub(super) held_frame_due: Option<std::time::Instant>,
    pub(super) shader_due: Option<std::time::Instant>,
    /// Panes to send SIGWINCH again once a resize burst settles.
    pub(super) winch: super::winch::WinchResignal,
    /// Tabs not shown are resized once a resize burst settles.
    pub(super) background_resize: super::winch::BackgroundResize,
    /// `cols × rows` labels of the panes the last user resize changed.
    pub(super) resize_overlay: super::resize_overlay::ResizeOverlay,
    /// The box that lists the config lines and shaders Litty skipped, or a
    /// failure.
    pub(super) config_notice: super::config_notice::ConfigNotice,
    /// When tab titles were last recomputed (they also refresh on OSC 0/2/7).
    pub(super) titles_refreshed_at: std::time::Instant,
    /// The tab whose title the window title currently shows.
    pub(super) titled_tab: usize,
    pub(super) requests: WindowRequests,
    /// The window is completely covered, minimized or on an inactive Space.
    pub(super) occluded: bool,
    /// The tab strip is this window's title bar (Linux, no native frame): always shown.
    pub(super) csd: bool,
    /// The logical size Litty last gave a config-sized window
    /// (`window-width` x `window-height`), kept in cells across scale
    /// changes; `None` once anything else resized it, or without a config size.
    pub(super) config_size: Option<crate::platform::gui::LogicalSize<f64>>,
    /// Title bar text: the active tab's title as `user@host:path`.
    pub(super) bar_title: String,
    pub(super) inspector: InspectorState,
}

/// Terminal inspector overlay.
pub(super) struct InspectorState {
    /// Terminal inspector overlay is shown.
    pub(super) shown: bool,
    /// Last key sent to the terminal and its bytes, for the inspector.
    pub(super) last_key: String,
}

impl State {
    /// Whether anything is drawn above the terminal: the tab strip with two or more
    /// tabs, or always the title bar.
    pub(super) fn show_bar(&self) -> bool {
        self.bands() > 0
    }

    /// Bands at the top of the window: the title bar (Linux, no native frame,
    /// not in full screen) and the tab strip (two or more tabs). Each takes
    /// two rows with its gap.
    pub(super) fn bands(&self) -> usize {
        self.bands_for(self.tabs.len())
    }

    /// `bands` as it will be once the window holds `tab_count` tabs.
    pub(super) fn bands_for(&self, tab_count: usize) -> usize {
        usize::from(self.renderer.titlebar()) + usize::from(tab_count > 1)
    }

    /// Say in this window, and on stderr, why something did not open. Not into
    /// the terminal, whose screen belongs to its program.
    pub(super) fn report_failure(&mut self, title: &str, error: &std::io::Error) {
        eprintln!("litty: {title}: {error}");
        self.config_notice.show_failure(title, &error.to_string());
        self.renderer.invalidate();
        self.window.request_redraw();
    }

    pub(super) fn invalidate_pane_state(&mut self, pane_id: u64) {
        self.ai.remove(&pane_id);
        if self.search.pane_id == Some(pane_id) {
            self.search.close();
        }
        if self.pointer.hovered_link.as_ref().is_some_and(|h| h.pane_id == pane_id) {
            self.pointer.hovered_link = None;
        }
        if self.pointer.scrollbar_drag == Some(pane_id) {
            self.pointer.scrollbar_drag = None;
        }
        if self.pointer.active_click_pane_id == Some(pane_id) {
            self.pointer.active_click_pane_id = None;
        }
        if self.pointer.last_mouse_report.as_ref().is_some_and(|(id, ..)| *id == pane_id) {
            self.pointer.last_mouse_report = None;
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        platform::cleanup_window(&self.window);
        if self.secure_input && self.focused {
            platform::set_secure_input(false);
            // The window focused next checks the menu item again if it has it.
            platform::set_secure_input_menu_state(false);
        }
    }
}

/// Input-method composition.
pub(super) struct ImeState {
    /// IME composition in progress (Telex, Pinyin, ...); keys belong to the IME while non-empty.
    pub(super) preedit: String,
    /// Last candidate rectangle in buffer pixels, including font and band geometry.
    pub(super) cursor_area: Option<[f64; 4]>,
}

impl ImeState {
    pub(super) fn cursor_area_changed(&mut self, area: [f64; 4]) -> bool {
        self.cursor_area.replace(area) != Some(area)
    }
}

/// Requests a window raises during an event; `App` acts on them afterwards.
pub(super) struct WindowRequests {
    /// The last tab closed; `App` removes the window (or hides the last one).
    pub(super) close: bool,
    /// A shortcut asked for a new window; `App` opens it after the event.
    pub(super) new_window: bool,
    /// New tab as a native macOS window tab (`macos-native-tabs`).
    pub(super) native_tab: bool,
    /// `Cmd+Q` / `Ctrl+Shift+Q`: `App` confirms across all windows, then exits.
    pub(super) quit: bool,
    /// Config reload requested; `App` propagates it to all windows.
    pub(super) reload_config: bool,
    /// A tab was dragged out of the tab bar; `App` opens it in a new window.
    pub(super) tear_off: Option<super::tab_tearoff::TornTab>,
    /// A torn-off tab's window should follow the pointer: (that window, its new top-left).
    pub(super) move_torn: Option<(WindowId, LogicalPosition<f64>)>,
    /// The pointer of a tab drag moved (screen position, logical pixels) while the tab is
    /// outside this window: `App` merges it into the tab bar under the pointer and drives
    /// the drag in the window that holds the tab.
    pub(super) drag_ping: Option<LogicalPosition<f64>>,
    /// The button of a drag held by another window was released: that window.
    pub(super) drag_release: Option<WindowId>,
}

/// Mouse pointer, click sequence and hover tracking.
pub(super) struct PointerState {
    pub(super) mouse_pos: (f64, f64),
    pub(super) selecting: bool,
    pub(super) drag_moved: bool,
    pub(super) last_click_time: Option<std::time::Instant>,
    /// Last press on an empty title bar, for the double-click that maximizes.
    pub(super) last_title_click: Option<std::time::Instant>,
    /// The pointer is on a resize edge of a window with its own frame.
    pub(super) on_edge: bool,
    pub(super) last_click_cell: Option<(usize, usize)>,
    pub(super) active_click_pane_id: Option<u64>,
    pub(super) click_count: u8,
    /// The press that started this click sequence landed on an already selected
    /// block, so the double-click widens the selection to the line.
    pub(super) click_on_selected_block: bool,
    /// The current drag started with Shift+Click and moves only the selection end.
    pub(super) extend_drag: bool,
    /// Pane whose scrollbar thumb is being dragged.
    pub(super) scrollbar_drag: Option<u64>,
    /// Tab title currently being dragged.
    pub(super) tab_drag: Option<super::tabs::TabDrag>,
    /// Another window holds the tab dragged from here: this window only forwards the
    /// pointer (it keeps receiving it while the button is down).
    pub(super) drag_holder: Option<WindowId>,
    pub(super) wheel_scroll: scroll::Accumulator,
    /// Mouse pointer outside links: the active pane's OSC 22 shape.
    pub(super) pointer_icon: CursorIcon,
    pub(super) hovered_link: Option<HoveredPaneLink>,
    pub(super) mouse_hidden: bool,
    /// Buttons held while the application tracks the mouse, for drag and release reports.
    pub(super) reported_presses: super::pointer::ReportedPresses,
    /// Last `(pane, row, col)` reported to a mouse-tracking application.
    pub(super) last_mouse_report: Option<(u64, usize, usize)>,
}

#[cfg(test)]
mod tests {
    use super::ImeState;

    #[test]
    fn ime_candidate_tracks_pixel_geometry_even_when_the_cell_is_unchanged() {
        let mut ime = ImeState { preedit: String::new(), cursor_area: None };
        assert!(ime.cursor_area_changed([4.0, 37.0, 9.0, 18.0]));
        assert!(!ime.cursor_area_changed([4.0, 37.0, 9.0, 18.0]));
        // The same grid cell after a zoom or output-scale change.
        assert!(ime.cursor_area_changed([6.0, 55.5, 13.5, 27.0]));
        // A changed title band moves the same cell too.
        assert!(ime.cursor_area_changed([6.0, 27.0, 13.5, 27.0]));
    }
}

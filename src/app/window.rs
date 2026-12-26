//! Window creation, sizing, config reload and per-frame rendering.

use crate::probe::{Wait, REFRESH_WAIT};
#[cfg(any(target_os = "macos", test))]
use crate::tab::Cwd;
use super::inspector::inspector_lines;
use super::search_ui::refresh_search;
use super::state::{ImeState, InspectorState, PointerState, State, WindowRequests};
use super::tab_tearoff::TornTab;
use super::terminal_io::write_pty;

use std::sync::Arc;

use crate::terminal::grid;
use crate::render::atlas;
use crate::{config, scroll};
use crate::platform;
use crate::{next_id, AppEvent, Pane, Tab, Waker};

use parking_lot::Mutex;
use crate::platform::gui::{LogicalPosition, LogicalSize, LoopCtx, PhysicalPosition, PhysicalSize, Theme, WindowSpec};
use crate::platform::gui::CursorIcon;

use crate::terminal::grid::Grid;
use super::history_ui::HistorySearch;
use crate::terminal::pty::Pty;
use crate::render::renderer::{Renderer, TabBarView};
use crate::terminal::search::SearchBar;

/// `font-feature` values as shaper features (validated when the config was parsed).
pub(super) fn font_features(cfg: &config::Config) -> Vec<atlas::FontFeature> {
    cfg.font_features.iter().filter_map(|f| atlas::parse_font_feature(f).ok()).collect()
}

/// Set the process-wide font tweaks and features from `cfg`; fonts loaded
/// afterwards use them. Main thread only, so a later config always wins.
pub(super) fn apply_font_settings(cfg: &config::Config) {
    atlas::set_font_tweaks(cfg.adjust_cell_width, cfg.adjust_cell_height, cfg.font_thicken);
    atlas::set_font_features(&font_features(cfg));
}

/// Create a window with one tab whose shell starts in `cwd`. Its shaders must
/// load by `shaders_by` (`postfx::load_deadline`).
pub(super) fn create_window(event_loop: &LoopCtx, waker: &Waker, cwd: Option<&str>, shaders_by: std::time::Instant) -> std::io::Result<State> {
    build_window(event_loop, waker, cwd, &mut None, false, shaders_by)
}

/// Open a window around a tab torn off another one. `torn` is emptied only once
/// the window exists, so on failure the caller can still put the tab back.
pub(super) fn create_window_for_tab(event_loop: &LoopCtx, waker: &Waker, torn: &mut Option<TornTab>, shaders_by: std::time::Instant) -> std::io::Result<State> {
    build_window(event_loop, waker, None, torn, false, shaders_by)
}

pub(super) fn create_activation_window(event_loop: &LoopCtx, waker: &Waker, cwd: &str, shaders_by: std::time::Instant) -> std::io::Result<State> {
    build_window(event_loop, waker, Some(cwd), &mut None, true, shaders_by)
}

fn build_window(
    event_loop: &LoopCtx,
    waker: &Waker,
    cwd: Option<&str>,
    adopt: &mut Option<TornTab>,
    strict_cwd: bool,
    shaders_by: std::time::Instant,
) -> std::io::Result<State> {
    let (cfg, mut problems) = config::Config::load_with_problems();
    // Before the shaders load, which can take seconds: an edit saved meanwhile
    // is a new one.
    let mut config_mtime = config::config_mtime();
    grid::set_default_colors(cfg.foreground, cfg.background, cfg.cursor_color);
    grid::set_palette(&cfg.palette);
    grid::set_scrollback_limit(cfg.scrollback_limit);
    grid::set_grapheme_default(cfg.grapheme_unicode);

    apply_font_settings(&cfg);
    let font = atlas::load_font(&cfg.font_family);
    // A torn-off tab keeps the zoom of the window it came from.
    let font_pt = adopt.as_ref().and_then(|torn| torn.zoom_pt).unwrap_or(cfg.font_size);

    // Linux draws its own title bar in the terminal's colors (the native frame
    // cannot be recolored); macOS makes its native title bar transparent instead.
    let own_frame = cfg!(target_os = "linux");
    let cell_pt = atlas::Atlas::cell_size_pt(&font, font_pt);
    let initial_inner_size = initial_inner_size(&cfg, cell_pt, own_frame);
    let (inner_size, position) = match adopt.as_ref() {
        // A torn-off tab keeps the size of its old window, so its grids do not reflow.
        Some(torn) => (torn.size, torn.position),
        None => (initial_inner_size, None),
    };
    let spec = window_spec(inner_size, position, own_frame, cfg.background_opacity < 1.0 || own_frame);
    let window = Arc::new(event_loop.create_window(&spec)?);
    // A Wayland compositor may frame the window anyway (sway does for tiled
    // ones); a second title bar inside its frame would only waste a row.
    let csd = own_frame && !window.server_decorations();
    let scale = window.scale_factor();
    let font_px = (font_pt * scale as f32).round();
    // The renderer's cell: the grid is laid out on it, not on `cell_pt`.
    let cell_px = atlas::Atlas::cell_size_pt(&font, font_px);
    let correction = config_size_correction(&cfg, cell_px, scale, own_frame, csd, adopt.is_some(), inner_size);
    if let Some(size) = correction {
        window.request_inner_size(size);
    }
    let config_size = kept_config_size(&cfg, cfg!(target_os = "linux"), adopt.is_some(), correction.unwrap_or(inner_size));
    platform::init_clipboard(&window);
    platform::set_tabbing_allowed(&window, false);
    window.set_visible(true);
    // Composed input (Vietnamese Telex/VNI, CJK) arrives as `WindowEvent::Ime`.
    window.set_ime_allowed(true);
    let dark = window.theme() != Some(Theme::Light);
    grid::set_color_scheme_dark(dark);
    // `theme = light:X,dark:Y` was parsed before the appearance was known.
    let cfg = if !dark && cfg.theme.as_deref().is_some_and(config::theme_is_conditional) {
        let second = config::Config::load_with_problems();
        config_mtime = config::config_mtime();
        let cfg = second.0;
        problems = second.1;
        grid::set_default_colors(cfg.foreground, cfg.background, cfg.cursor_color);
        grid::set_palette(&cfg.palette);
        cfg
    } else {
        cfg
    };

    platform::apply_window_config(&window, &(&cfg).into());
    platform::set_option_as_alt(cfg.macos_option_as_alt);

    let mut renderer = Renderer::new(
        window.clone(),
        font,
        font_px,
        cfg.background_opacity,
        cfg.cursor_style.shader_id(),
    );
    renderer.set_titlebar(csd);
    renderer.set_padding(cfg.window_padding_x, cfg.window_padding_y, cfg.window_padding_balance);
    renderer.set_colors(cfg.cursor_color, cfg.selection_background, cfg.selection_foreground);
    renderer.set_contrast(cfg.unfocused_split_opacity, cfg.unfocused_split_fill, cfg.minimum_contrast);
    // Also without shaders: that drops the translations kept for an old config.
    problems.extend(renderer.set_custom_shaders(&cfg.custom_shaders, cfg.custom_shader_animation, shaders_by).problems);

    let sz = window.inner_size();
    renderer.resize(sz.width, sz.height);

    let adopted = adopt.take();
    let is_adopted = adopted.is_some();
    // Held once the window reports the focus, as in any other window.
    let secure_input = adopted.as_ref().is_some_and(|torn| torn.secure_input);
    let (mut tab, ai) = match adopted {
        Some(torn) => (torn.tab, torn.ai.into_iter().collect()),
        None => {
            let (cols, rows) = renderer.grid_size_for_tabs(usize::from(csd));
            let (cw, ch) = renderer.cell_size();
            let pane = spawn_pane_with_directory(
                next_id(),
                cols,
                rows,
                (cw, ch),
                cwd.map(|path| (path, strict_cwd)),
                Some(cfg.shell_setup()),
                waker,
            )?;
            (Tab::new(next_id(), pane), std::collections::BTreeMap::new())
        }
    };
    let title = tab_title(&mut tab, std::time::Instant::now() + REFRESH_WAIT);
    let bar_title = if csd { let (user, host) = user_host(); title_with_host(&title, user, host) } else { String::new() };

    let mut state = State {
        ai,
        window,
        renderer,
        tabs: vec![tab],
        tab_titles: vec![title],
        tab_anim: Default::default(),
        pane_rects: Vec::new(),
        render_panes: Vec::new(),
        active: 0,
        mods: crate::keymap::Mods::default(),
        font_pt,
        pointer: PointerState {
            mouse_pos: (0.0, 0.0),
            selecting: false,
            drag_moved: false,
            last_click_time: None,
            last_title_click: None,
            on_edge: false,
            last_click_cell: None,
            active_click_pane_id: None,
            click_count: 0,
            click_on_selected_block: false,
            extend_drag: false,
            scrollbar_drag: None,
            tab_drag: None,
            drag_holder: None,
            wheel_scroll: scroll::Accumulator::default(),
            pointer_icon: CursorIcon::Default,
            hovered_link: None,
            mouse_hidden: false,
            reported_presses: Default::default(),
            last_mouse_report: None,
        },
        last_notification: None,
        secure_input,
        config: cfg,
        color_scheme_dark: dark,
        config_mtime,
        #[cfg(target_os = "macos")]
        represented_filename: None,
        config_problems: Some(problems),
        consumed_keys: Vec::new(),
        held_shortcut: Default::default(),
        locks: 0,
        cursor_blink_epoch: std::time::Instant::now(),
        // Only the window's focus report sets it: one that opens behind another
        // app gets none, and must not blink or take bells as seen.
        focused: false,
        focused_at: None,
        history_search: HistorySearch::new(waker.clone()),
        search: SearchBar::new(),
        first_frame: true,
        ime: ImeState { preedit: String::new(), cursor_area: None },
        sync_pending: false,
        held_frame_due: None,
        shader_due: None,
        winch: super::winch::WinchResignal::default(),
        background_resize: super::winch::BackgroundResize::default(),
        resize_overlay: super::resize_overlay::ResizeOverlay::default(),
        config_notice: Default::default(),
        titles_refreshed_at: std::time::Instant::now(),
        titled_tab: 0,
        requests: WindowRequests {
            close: false,
            new_window: false,
            native_tab: false,
            quit: false,
            reload_config: false,
            tear_off: None,
            move_torn: None,
            drag_ping: None,
            drag_release: None,
        },
        occluded: false,
        csd,
        config_size,
        bar_title,
        inspector: InspectorState { shown: false, last_key: String::new() },
    };
    super::csd::update_corner_radius(&mut state);
    if is_adopted {
        // The adopted panes were sized for the old window.
        sync_size(&mut state);
        // Its title changes no more, so nothing else would give it to the
        // window, with the lock of Secure Keyboard Entry.
        state.tab_titles.clear();
        refresh_tab_titles(&mut state);
    }
    Ok(state)
}

pub(super) fn spawn_pane(
    pane_id: u64, cols: usize, rows: usize, cell: (u32, u32), cwd: Option<&str>,
    shell: Option<crate::terminal::shell_integration::ShellSetup>, waker: &Waker,
) -> std::io::Result<Pane> {
    spawn_pane_with_directory(pane_id, cols, rows, cell, cwd.map(|path| (path, false)), shell, waker)
}

/// `litty -e`: the program the first pane runs instead of the shell.
pub(super) struct FirstPaneCommand {
    pub(super) program: std::path::PathBuf,
    pub(super) argv: Vec<std::ffi::OsString>,
    pub(super) cwd: Option<std::path::PathBuf>,
}

/// Set before the event loop starts and taken by the first pane, so later
/// windows, tabs and splits get the shell.
static FIRST_PANE_COMMAND: parking_lot::Mutex<Option<FirstPaneCommand>> = parking_lot::Mutex::new(None);

pub(super) fn set_first_pane_command(command: FirstPaneCommand) {
    *FIRST_PANE_COMMAND.lock() = Some(command);
}

fn take_first_pane_command() -> Option<FirstPaneCommand> {
    FIRST_PANE_COMMAND.lock().take()
}

/// The status `litty -e` exits with: the program's exit code once it ended
/// (137 when it had to be killed after letting go of its terminal), else 0
/// (it is still running, or the user ended it).
pub(super) struct ExecExit(Option<i32>);

impl ExecExit {
    const fn new() -> Self {
        Self(None)
    }

    /// `None` (the user ended the program) never replaces a recorded code.
    fn record(&mut self, code: Option<i32>) {
        if code.is_some() {
            self.0 = code;
        }
    }

    fn code(&self) -> i32 {
        self.0.unwrap_or(0)
    }
}

/// Process-global because `App` is dropped inside the event loop, which
/// returns nothing to `run_exec`.
static EXEC_EXIT: parking_lot::Mutex<ExecExit> = parking_lot::Mutex::new(ExecExit::new());

pub(super) fn record_exec_exit(code: Option<i32>) {
    let mut exit = EXEC_EXIT.lock();
    exit.record(code);
    // macOS may end the process without returning to `run_exec`.
    crate::platform::set_terminate_exit_code(exit.code());
}

pub(super) fn exec_exit_code() -> i32 {
    EXEC_EXIT.lock().code()
}

/// Only the pane that runs the `-e` program decides litty's exit status;
/// a shell in a later tab or split exiting with a code does not.
fn exec_code_for_pane(runs_exec: bool, code: Option<i32>) -> Option<i32> {
    code.filter(|_| runs_exec)
}

/// Gives the shell and the grid of a new pane a token of their own. Without one
/// the grid trusts no mark, and `yo` is off in that pane.
fn with_token(
    (kind, features, trigger, _): crate::terminal::shell_integration::ShellSetup, grid: &Mutex<Grid>,
) -> crate::terminal::shell_integration::ShellSetup {
    let token = crate::platform::random_token().unwrap_or_else(|e| {
        eprintln!("litty: no random token for the shell, AI questions are off in this pane: {e}");
        String::new()
    });
    grid.lock().ai.set_token(&token);
    (kind, features, trigger, token)
}

fn spawn_pane_with_directory(
    pane_id: u64,
    cols: usize,
    rows: usize,
    (cw, ch): (u32, u32),
    cwd: Option<(&str, bool)>,
    shell: Option<crate::terminal::shell_integration::ShellSetup>,
    waker: &Waker,
) -> std::io::Result<Pane> {
    let mut grid = Grid::new(cols, rows);
    // As the program is told below, so only a later change is one (`resize_tab`).
    grid.cell_px = (cw as u16, ch as u16);
    let grid = Arc::new(Mutex::new(grid));
    let shell = shell.map(|setup| with_token(setup, &grid));
    let first_pane_command = take_first_pane_command();
    let runs_exec = first_pane_command.is_some();
    let pty = if let Some(command) = first_pane_command {
        Pty::spawn_exec(&command.program, &command.argv, command.cwd.as_deref(), (cols as u16, rows as u16), (cw, ch))?
    } else {
        match super::gui_bench::take_pane_program() {
            Some(argv) => {
                let args: Vec<&str> = argv.iter().map(String::as_str).collect();
                Pty::spawn_program(&argv[0], &args, &[], (cols as u16, rows as u16), (cw, ch))?
            }
            None => match cwd {
                Some((path, true)) => Pty::spawn_in_checked(cols as u16, rows as u16, cw, ch, path, shell)?,
                _ => Pty::spawn_in(cols as u16, rows as u16, cw, ch, cwd.map(|(path, _)| path), shell)?,
            },
        }
    };
    let on_output = waker.clone();
    let proxy = waker.proxy.clone();
    pty.spawn_reader(grid.clone(), move || on_output.wake(), move |code| {
        let exec_code = exec_code_for_pane(runs_exec, code);
        let _ = proxy.send_event(AppEvent::ChildExit { pane: pane_id, exec_code });
    })?;
    Ok(Pane::new(pane_id, grid, pty))
}

/// `deadline` bounds the wait for the pane's directory, and is shared by all
/// the titles of one refresh.
pub(super) fn tab_title(tab: &mut Tab, deadline: std::time::Instant) -> String {
    let mut title = if let Some(active) = tab.active_pane_mut() {
        let grid_title = {
            let g = active.grid.lock();
            if !g.title.is_empty() {
                Some(g.title.clone())
            } else {
                None
            }
        };
        if let Some(t) = grid_title {
            t
        } else if let Some(cwd) = active.cwd_state(Wait::Refresh(deadline)).path().map(String::from) {
            static HOME_USER: std::sync::OnceLock<(Option<String>, String)> = std::sync::OnceLock::new();
            let (home, user) = HOME_USER.get_or_init(|| {
                let h = std::env::var("HOME").ok();
                let u = std::env::var("USER").unwrap_or_default();
                (h, u)
            });
            let short_dir = if let Some(home) = home {
                if &cwd == home {
                    "~".to_string()
                } else if let Some(rest) = cwd.strip_prefix(home) {
                    format!("~{rest}")
                } else {
                    cwd
                }
            } else {
                cwd
            };
            if user.is_empty() {
                short_dir
            } else {
                format!("{user}:{short_dir}")
            }
        } else {
            "shell".into()
        }
    } else {
        "shell".into()
    };

    if tab.zoomed_pane_id.is_some() {
        title.push_str(" [Z]");
    }
    // OSC 9;4 progress and an unseen bell show in front of the title.
    let progress = tab.active_pane().and_then(|p| p.grid.lock().progress);
    let prefix = match progress {
        Some((2, pct)) => format!("✖ {pct}% "),
        Some((3, _)) => "⋯ ".to_string(),
        Some((4, pct)) => format!("⏸ {pct}% "),
        Some((_, pct)) => format!("{pct}% "),
        None => String::new(),
    };
    let bell = if tab.bell { "🔔 " } else { "" };
    format!("{bell}{prefix}{title}")
}

/// `user@host` of this machine, for the title bar.
fn user_host() -> &'static (String, String) {
    static USER_HOST: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    USER_HOST.get_or_init(|| {
        let user = std::env::var("USER").unwrap_or_default();
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for `buf.len()` bytes; gethostname NUL-terminates within it or fails.
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let host = if ok { String::from_utf8_lossy(&buf[..len]).into_owned() } else { String::new() };
        (user, host)
    })
}

/// Title bar text: a bare directory (`~/dir`, `/dir`) or `user:dir` from a shell that
/// sends no host becomes `user@host:dir`, so every tab shows the same form. Titles that
/// already carry a host, and program titles (`vim`), are kept.
fn title_with_host(title: &str, user: &str, host: &str) -> String {
    let path = if title.starts_with('~') || title.starts_with('/') {
        title
    } else if let Some(rest) = title.strip_prefix(user).and_then(|r| r.strip_prefix(':')).filter(|_| !user.is_empty()) {
        rest
    } else {
        return title.to_string();
    };
    if user.is_empty() || host.is_empty() {
        return title.to_string();
    }
    format!("{user}@{host}:{path}")
}

/// The window title must be rewritten when a tab title changed or another tab became
/// active: switching tabs leaves every tab's own title untouched.
fn window_title_stale(titles_changed: bool, shown_tab: usize, active: usize) -> bool {
    titles_changed || shown_tab != active
}

pub(super) fn refresh_tab_titles(s: &mut State) {
    s.titles_refreshed_at = std::time::Instant::now();
    let mut changed = s.tab_titles.len() != s.tabs.len();
    s.tab_titles.resize_with(s.tabs.len(), String::new);
    let deadline = std::time::Instant::now() + REFRESH_WAIT;
    for (dst, tab) in s.tab_titles.iter_mut().zip(&mut s.tabs) {
        let new_title = tab_title(tab, deadline);
        if *dst != new_title {
            *dst = new_title;
            changed = true;
        }
    }
    if s.csd {
        let (user, host) = user_host();
        let bar = s.tab_titles.get(s.active).map_or_else(String::new, |t| title_with_host(t, user, host));
        if bar != s.bar_title {
            s.bar_title = bar;
            changed = true;
        }
    }
    let stale = window_title_stale(changed, s.titled_tab, s.active);
    if stale {
        s.titled_tab = s.active;
        if s.show_bar() {
            s.renderer.invalidate();
        }
        if let Some(active_title) = s.tab_titles.get(s.active) {
            let title = s.config.title.as_deref().unwrap_or(active_title);
            let lock = if s.secure_input { "🔒 " } else { "" };
            s.window.set_title(&format!("{lock}{title}"));
        }
    }
    // Outside the title check: a directory confirmed late changes no title.
    #[cfg(target_os = "macos")]
    if let Some(pane) = s.tabs.get_mut(s.active).and_then(|t| t.active_pane_mut()) {
        let id = pane.id;
        let set = s.represented_filename.as_ref().map(|(pane, dir)| (*pane, dir.as_str()));
        if stale || needs_directory(pane.cached_cwd(), set, id, pane.grid.lock().reported_cwd.as_deref()) {
            let cwd = pane.cwd_state(Wait::Refresh(deadline));
            if let Some(path) = represented_change(cwd, set.map(|(_, dir)| dir)) {
                platform::set_window_represented_filename(&s.window, path);
                if path.is_empty() {
                    s.represented_filename = None;
                }
            }
            if let Cwd::Confirmed(dir) = cwd {
                s.represented_filename = Some((id, dir.clone()));
            }
        }
    }
}

/// Whether the active pane's directory has to be asked for although the title
/// and tab are unchanged: unless it is the confirmed one already set, for this
/// pane, and the shell reports no other.
#[cfg(any(target_os = "macos", test))]
fn needs_directory(cached: &Cwd, set: Option<(u64, &str)>, pane: u64, reported: Option<&str>) -> bool {
    !matches!(cached, Cwd::Confirmed(dir)
        if set == Some((pane, dir.as_str())) && reported.is_none_or(|r| r == dir))
}

/// What to hand to AppKit, which `stat`s it on the UI thread, when it differs
/// from the path already set: a directory the probe found to exist, or an empty
/// string, which clears the icon, while another one is not confirmed.
#[cfg(any(target_os = "macos", test))]
fn represented_change<'a>(cwd: &'a Cwd, set: Option<&str>) -> Option<&'a str> {
    match cwd {
        Cwd::Confirmed(dir) => (set != Some(dir)).then_some(dir),
        _ => (set.is_some() && cwd.path() != set).then_some(""),
    }
}

pub(super) fn cursor_blinks(s: &State) -> bool {
    match s.config.cursor_style_blink {
        Some(b) => b,
        None => {
            if let Some(tab) = s.tabs.get(s.active) {
                if let Some(pane) = tab.active_pane() {
                    let g = pane.grid.lock();
                    // DECSCUSR odd values (and 0 = default) are the blinking styles.
                    matches!(g.modes.cursor_shape, 0 | 1 | 3 | 5)
                } else {
                    true
                }
            } else {
                true
            }
        }
    }
}

pub(super) fn cursor_is_visible_now(s: &State) -> bool {
    if !s.focused {
        return true;
    }
    if !cursor_blinks(s) {
        return true;
    }
    let elapsed = s.cursor_blink_epoch.elapsed().as_millis();
    (elapsed % 1000) < 500
}

/// The window's font set when a font was installed or removed since it was
/// loaded. Without that this only `stat`s the font directories and files: it
/// lists no directory and loads nothing.
pub(super) fn installed_fonts(s: &State) -> Option<Arc<atlas::FontSet>> {
    let fonts = atlas::load_font(&s.config.font_family);
    (!Arc::ptr_eq(&fonts, s.renderer.fonts())).then_some(fonts)
}

/// Draw with a font installed since the window's were loaded, on a reload that
/// changes no font setting. The zoom stays.
fn load_installed_fonts(s: &mut State) {
    let Some(fonts) = installed_fonts(s) else { return };
    // As for a changed font: a scale change must not resize the window.
    s.config_size = None;
    let font_px = (s.font_pt * s.window.scale_factor() as f32).round();
    s.renderer.set_fonts(fonts, font_px);
    sync_size(s);
    s.window.request_redraw();
}

pub(super) fn reload_config(s: &mut State, shaders_by: std::time::Instant) {
    let old = s.config.clone();
    let (new, mut problems) = config::Config::load_with_problems();
    // Before the shaders load, as for a new window.
    s.config_mtime = config::config_mtime();
    // Also when the config is the same: a shader file may have changed, or be
    // done compiling after it ran out of time.
    let shaders = s.renderer.set_custom_shaders(&new.custom_shaders, new.custom_shader_animation, shaders_by);
    problems.extend(shaders.problems);
    s.config_problems = Some(problems);
    if shaders.changed {
        s.window.request_redraw();
    }
    if new == old {
        load_installed_fonts(s);
        return;
    }

    grid::set_default_colors(new.foreground, new.background, new.cursor_color);
    grid::set_palette(&new.palette);

    platform::apply_window_config(&s.window, &(&new).into());
    platform::set_option_as_alt(new.macos_option_as_alt);

    s.renderer.set_bg_opacity(new.background_opacity);
    s.renderer.set_cursor_style(new.cursor_style.shader_id());
    s.renderer.set_colors(new.cursor_color, new.selection_background, new.selection_foreground);
    s.renderer.set_contrast(new.unfocused_split_opacity, new.unfocused_split_fill, new.minimum_contrast);
    // Applies to terminals created or resized from now on.
    grid::set_scrollback_limit(new.scrollback_limit);
    grid::set_grapheme_default(new.grapheme_unicode);
    let padding = (new.window_padding_x, new.window_padding_y, new.window_padding_balance);
    if padding != (old.window_padding_x, old.window_padding_y, old.window_padding_balance) {
        s.renderer.set_padding(padding.0, padding.1, padding.2);
        sync_size(s);
    }

    let font_changed = new.font_family != old.font_family;
    let size_changed = (new.font_size - old.font_size).abs() > 0.001;
    // Compared per window: another window may already have set the new tweaks.
    atlas::set_font_tweaks(new.adjust_cell_width, new.adjust_cell_height, new.font_thicken);
    atlas::set_font_features(&font_features(&new));
    let tweaks_changed = (new.adjust_cell_width, new.adjust_cell_height, new.font_thicken, &new.font_features)
        != (old.adjust_cell_width, old.adjust_cell_height, old.font_thicken, &old.font_features);
    if font_changed || size_changed || tweaks_changed
        || (new.window_width, new.window_height, new.window_padding_x, new.window_padding_y)
            != (old.window_width, old.window_height, old.window_padding_x, old.window_padding_y)
    {
        // A reload sizes nothing: a scale change must not resize the window to it.
        s.config_size = None;
    }
    if font_changed || size_changed || tweaks_changed {
        s.font_pt = new.font_size;
        let font = atlas::load_font(&new.font_family);
        let sf = s.window.scale_factor();
        let font_px = (s.font_pt * sf as f32).round();
        s.renderer.set_fonts(font, font_px);
        sync_size(s);
    } else {
        load_installed_fonts(s);
    }

    if !new.mouse_hide_while_typing && s.pointer.mouse_hidden {
        s.window.set_cursor_visible(true);
        s.pointer.mouse_hidden = false;
    }

    s.config = new;
    s.renderer.invalidate();
    s.window.request_redraw();
}

pub(super) fn render_active(s: &mut State) {
    if s.tabs.is_empty() {
        return;
    }
    if s.active >= s.tabs.len() {
        s.active = s.tabs.len() - 1;
    }
    if s.search.is_open {
        // Follow focus to another pane or tab; mirror the grid's match status.
        if s.search.pane_id != Some(s.tabs[s.active].active_pane_id) {
            refresh_search(s);
        }
        if let Some(pane) = s.tabs[s.active].active_pane() {
            (s.search.current, s.search.total) = pane.grid.lock().search_status();
        }
    }
    let syncing = s.tabs[s.active].panes.iter().any(|p| grid_defers_frame(&p.grid.lock())) || s.tabs[s.active].panes.iter().any(|p| s.ai.get(&p.id).is_some_and(|ai| ai.holds_render()));
    s.sync_pending = syncing;
    if syncing {
        return;
    }

    let mut titles_changed = false;
    for pane in s.tabs.iter().flat_map(|t| &t.panes) {
        titles_changed |= std::mem::take(&mut pane.grid.lock().title_changed);
    }
    if titles_changed || s.titles_refreshed_at.elapsed() >= std::time::Duration::from_secs(1) {
        refresh_tab_titles(s);
    }
    let inspector = s.inspector.shown.then(|| inspector_lines(s));
    let animating = s.tab_anim.tick(std::time::Instant::now(), s.tabs.len());
    let tab_anim_dirty = s.tab_anim.take_dirty();
    let tab_bar = s.show_bar().then(|| TabBarView {
        shifts: s.tab_anim.shifts(),
        dragged: s.tab_anim.dragged(),
        dirty: tab_anim_dirty,
        titlebar: s.renderer.titlebar(),
        title: s.config.title.as_deref().unwrap_or(&s.bar_title),
        ..TabBarView::new(&s.tab_titles, s.active)
    });
    let blink_on = cursor_is_visible_now(s);

    let bands = s.bands();
    let (total_cols, total_rows) = s.renderer.grid_size_for_tabs(bands);

    let tab = &s.tabs[s.active];
    tab.prepare_render_panes(total_cols, total_rows, &mut s.pane_rects, &mut s.render_panes);
    let render_panes = &s.render_panes;

    let hovered_link = s.pointer.hovered_link.as_ref().map(|l| (l.pane_id, &l.link));

    // The window can have become lower since the selection was made.
    if let Some((.., visible_rows)) = s.renderer.history_popup_geometry(&s.history_search.view(), bands) {
        s.history_search.scroll_to_selected(visible_rows);
    }
    let frame_drawn = s.renderer.render_panes(
        render_panes,
        tab_bar,
        hovered_link,
        blink_on,
        Some(s.history_search.view()),
        &s.search,
        &s.ime.preedit,
        inspector.as_deref(),
        s.resize_overlay.panes(),
        s.config_notice.lines(),
    );
    if frame_drawn && s.renderer.history_popup_geometry(&s.history_search.view(), bands).is_some() {
        let selection_seen = s.renderer.history_selection_seen(&s.history_search.view(), bands, inspector.as_deref());
        s.history_search.mark_list_drawn(selection_seen);
    }
    if frame_drawn && s.renderer.history_notice_seen(&s.history_search.view(), bands, inspector.as_deref()) {
        s.history_search.mark_notice_drawn();
    }
    if frame_drawn && s.renderer.config_notice_seen(s.config_notice.lines(), bands, &s.history_search.view(), inspector.as_deref()) {
        s.config_notice.mark_drawn();
    }
    // Tabs are still sliding, or glyphs drawn before their font was open
    // need their rows rebuilt: ask for the next frame (vsync paces it); idle
    // stops here.
    if s.renderer.take_glyph_redraw() || animating {
        s.window.request_redraw();
    }

    // Keep the IME candidate window next to the text cursor, or the open bar's
    // query caret, where the commit goes.
    let cursor_cell = render_panes.iter().find(|p| p.is_active).map(|p| {
        let (cx, cy) = p.grid.lock().drawn_input_pos();
        (p.rect.row + cy, p.rect.col + cx)
    });
    let ime_cell = super::ime::ime_area_cell(s.renderer.ime_bar_anchor(), cursor_cell);
    if let Some((row, col)) = ime_cell {
        let (x, y) = s.renderer.cell_origin_px(row, col, bands);
        let (cw, ch) = s.renderer.cell_size();
        if s.ime.cursor_area_changed([x, y, cw as f64, ch as f64]) {
            s.window.set_ime_cursor_area(PhysicalPosition::new(x, y), PhysicalSize::new(cw as f64, ch as f64));
        }
    }

    s.render_panes.clear();
    if s.first_frame {
        s.first_frame = false;
        platform::release_free_memory();
    }
}

/// Bring every pane of `tab` to its rect for a window of `size` cells, labelling the panes that changed in `overlay` when given. Returns whether a grid changed size.
fn resize_tab(
    tab: &Tab,
    size: (usize, usize),
    cell: (u32, u32),
    winch: &mut super::winch::WinchResignal,
    mut overlay: Option<&mut super::resize_overlay::ResizeOverlay>,
    now: std::time::Instant,
) -> bool {
    let (cw, ch) = cell;
    let cell_px = (cw as u16, ch as u16);
    let mut any = false;
    for rect in tab.compute_pane_rects(size.0, size.1) {
        let Some(p) = tab.panes.iter().find(|p| p.id == rect.id) else { continue };
        let (changed, cell_changed) = {
            let mut g = p.grid.lock();
            let cell_changed = std::mem::replace(&mut g.cell_px, cell_px) != cell_px;
            let changed = (g.cols, g.rows) != (rect.cols, rect.rows);
            if changed {
                g.resize(rect.cols, rect.rows);
            }
            (changed, cell_changed)
        };
        // The size in pixels can change alone, with the display's scale.
        if changed || cell_changed {
            p.pty.resize(rect.cols as u16, rect.rows as u16, cw, ch);
            winch.resized(p.id, now);
        }
        if changed {
            if let Some(overlay) = overlay.as_deref_mut() {
                overlay.resized(p.id, now);
            }
            any = true;
        }
    }
    any
}

/// Resize the visible tab now; the others follow once the burst settles
/// (`sync_all_tabs`), so a window drag re-wraps one tab per step.
pub(super) fn sync_size(s: &mut State) {
    sync_visible_size(s, false);
}

/// `sync_size` for a resize the user makes (split divider keys, window
/// edge): also label each visible pane whose size changed with its new size.
/// Not for the window's first sizing, as Ghostty's `after-first`.
pub(super) fn sync_size_after_user_resize(s: &mut State) {
    let label = !s.first_frame;
    sync_visible_size(s, label);
}

fn sync_visible_size(s: &mut State, label: bool) {
    let bands = s.bands();
    let size = s.renderer.grid_size_for_tabs(bands);
    let cell = s.renderer.cell_size();
    let now = std::time::Instant::now();
    if let Some(tab) = s.tabs.get(s.active) {
        let overlay = label.then_some(&mut s.resize_overlay);
        resize_tab(tab, size, cell, &mut s.winch, overlay, now);
    }
    if s.tabs.len() > 1 {
        s.background_resize.schedule(now);
    }
    // Reflow cleared the matches.
    if s.search.is_open {
        refresh_search(s);
    }
}

/// The resize burst settled: bring every tab to the window size. A no-op
/// for panes already there, the visible tab included.
pub(super) fn sync_all_tabs(s: &mut State) {
    let bands = s.bands();
    let size = s.renderer.grid_size_for_tabs(bands);
    let cell = s.renderer.cell_size();
    let now = std::time::Instant::now();
    let mut visible_changed = false;
    for (i, tab) in s.tabs.iter().enumerate() {
        let changed = resize_tab(tab, size, cell, &mut s.winch, None, now);
        visible_changed |= changed && i == s.active;
    }
    if visible_changed {
        if s.search.is_open {
            refresh_search(s);
        }
        s.window.request_redraw();
    }
}

pub(super) fn zoom(s: &mut State, delta_pt: f32) {
    // The cells changed, not the window: a scale change must not resize it.
    s.config_size = None;
    s.font_pt = if delta_pt == 0.0 {
        s.config.font_size
    } else {
        config::clamp_font_pt(s.font_pt + delta_pt)
    };
    let sf = s.window.scale_factor();
    s.renderer.set_font_px((s.font_pt * sf as f32).round(), sf);
    sync_size(s);
    s.window.request_redraw();
}

/// Follow a Light/Dark switch: re-resolve `theme = light:X,dark:Y` and tell
/// applications that set DECSET 2031.
pub(super) fn apply_system_appearance(s: &mut State) {
    s.color_scheme_dark = grid::color_scheme_is_dark();
    if s.config.theme.as_deref().is_some_and(config::theme_is_conditional) {
        s.requests.reload_config = true;
    }
    for pane in s.tabs.iter().flat_map(|t| &t.panes) {
        let report_scheme = pane.grid.lock().modes.color_scheme_reports;
        if report_scheme {
            write_pty(pane, grid::color_scheme_report());
        }
    }
}

/// Switch to the system appearance `dark`: the global scheme, then every
/// window still showing the other one. Compared per window, not with the
/// global scheme: a window opened after the switch (taking a late settings
/// portal's first answer itself) already set the global scheme, and the
/// windows opened before it would otherwise keep their config and never
/// report the change (2031).
pub(super) fn switch_system_appearance(windows: &mut [State], dark: bool) {
    grid::set_color_scheme_dark(dark);
    for_windows_showing_other(windows, dark, |s| s.color_scheme_dark, apply_system_appearance);
}

fn for_windows_showing_other<W>(windows: &mut [W], dark: bool, shown_dark: impl Fn(&W) -> bool, apply: impl FnMut(&mut W)) {
    windows.iter_mut().filter(|w| shown_dark(w) != dark).for_each(apply);
}

/// Rows of each band drawn above the grid (title bar, tab strip): see
/// `State::bands_for` and `Renderer::tab_strip_top`.
const BAND_ROWS: f64 = 2.0;

/// A new window's spec. With `own_frame` (Linux) it is undecorated, as
/// Litty draws its title bar, and created unmapped: `build_window` maps it
/// after a config-size correction, so the WM never sees the old size.
fn window_spec(inner_size: LogicalSize<f64>, position: Option<LogicalPosition<f64>>, own_frame: bool, transparent: bool) -> WindowSpec {
    WindowSpec { title: "Litty", decorations: !own_frame, visible: !own_frame, transparent, inner_size, position }
}

/// The window's first inner size: `window-width` x `window-height` cells
/// plus padding, or the default window.
fn initial_inner_size(cfg: &config::Config, (cw_pt, ch_pt): (f64, f64), own_frame: bool) -> LogicalSize<f64> {
    match (cfg.window_width, cfg.window_height) {
        (Some(cols), Some(rows)) => LogicalSize::new(
            f64::from(cols) * cw_pt + 2.0 * f64::from(cfg.window_padding_x),
            // Linux draws its title bar inside the window, above the grid.
            f64::from(rows) * ch_pt + 2.0 * f64::from(cfg.window_padding_y) + if own_frame { BAND_ROWS * ch_pt } else { 0.0 },
        ),
        _ => LogicalSize::new(960.0, 600.0),
    }
}

/// The size a config-sized window needs once the window exists and its
/// scale is known: the grid exactly as the renderer lays it out (cells of
/// `cell_px` measured at `round(pt × scale)` px, padding `round(pad × scale)`
/// per side, plus Litty's title band when it draws one), in logical pixels
/// rounded up so the backend's own rounding never loses a column. `None`
/// when the initial size already is that size.
fn config_size_correction(
    cfg: &config::Config,
    cell_px: (f64, f64),
    scale: f64,
    own_frame: bool,
    csd: bool,
    adopted: bool,
    initial: LogicalSize<f64>,
) -> Option<LogicalSize<f64>> {
    let (Some(cols), Some(rows)) = (cfg.window_width, cfg.window_height) else { return None };
    if adopted {
        return None;
    }
    let pad = |pt: f32| (f64::from(pt) * scale).round().max(0.0);
    let band = if own_frame && csd { BAND_ROWS } else { 0.0 };
    let width = f64::from(cols) * cell_px.0 + 2.0 * pad(cfg.window_padding_x);
    let height = (f64::from(rows) + band) * cell_px.1 + 2.0 * pad(cfg.window_padding_y);
    let wanted = LogicalSize::new((width / scale).ceil(), (height / scale).ceil());
    (wanted != initial).then_some(wanted)
}

/// The size `keep_config_size` holds in cells across scale changes (one may
/// only now report the real scale: sway) until something else resizes the
/// window. Linux only: macOS sizes a config-sized window once, at creation.
fn kept_config_size(cfg: &config::Config, linux: bool, adopted: bool, size: LogicalSize<f64>) -> Option<LogicalSize<f64>> {
    (linux && !adopted && cfg.window_width.is_some() && cfg.window_height.is_some()).then_some(size)
}

/// The size a config-sized window takes when its scale changes, while it is
/// still at `set`, the size Litty last gave it: the config size at the new
/// scale. `None` once anything else resized it (the user, a tiling WM), so
/// Litty stops keeping its size in cells.
fn rescaled_config_size(
    cfg: &config::Config,
    cell_px: (f64, f64),
    scale: f64,
    own_frame: bool,
    csd: bool,
    set: LogicalSize<f64>,
    current: LogicalSize<f64>,
) -> Option<LogicalSize<f64>> {
    // A backend reads a size back through its own pixel rounding.
    const ROUNDING: f64 = 1.0;
    if (current.width - set.width).abs() > ROUNDING || (current.height - set.height).abs() > ROUNDING {
        return None;
    }
    Some(config_size_correction(cfg, cell_px, scale, own_frame, csd, false, set).unwrap_or(set))
}

/// After a scale change, keep a config-sized window at its size in cells.
pub(super) fn keep_config_size(s: &mut State, scale: f64) {
    let Some(set) = s.config_size.take() else { return };
    let current = s.window.inner_size().to_logical(scale);
    let (w, h) = s.renderer.cell_size();
    s.config_size = rescaled_config_size(&s.config, (f64::from(w), f64::from(h)), scale, cfg!(target_os = "linux"), s.csd, set, current);
    if let Some(size) = s.config_size.filter(|size| *size != set) {
        s.window.request_inner_size(size);
    }
}

/// Whether a frame now would show a pane's screen half updated: during an
/// application's synchronized-output frame (DECSET 2026, at most 150ms), or
/// while the PTY reader gathers its redraw after a size change (it lets go
/// once the output goes quiet, within its batching cap).
fn grid_defers_frame(g: &crate::terminal::grid::Grid) -> bool {
    g.holding_redraw
        || g.modes.sync_output && g.modes.sync_started.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(150))
}

/// The wake-up for the next frame while one is `wanted`, about 60 a second.
/// `due` keeps it until the timer reaches it ([`take_due_frame`]): counted anew
/// on each cycle, events arriving faster than a frame would push it back for as
/// long as they keep coming. One already past ends the next wait at once.
pub(super) fn frame_deadline(due: &mut Option<std::time::Instant>, wanted: bool, now: std::time::Instant) -> Option<std::time::Instant> {
    *due = wanted.then(|| due.unwrap_or_else(|| now + std::time::Duration::from_millis(16)));
    *due
}

/// The wait reached its deadline and every window that may draw was asked to:
/// forget a frame that was due, so the next one is counted from now.
pub(super) fn take_due_frame(due: &mut Option<std::time::Instant>, now: std::time::Instant) {
    due.take_if(|at| *at <= now);
}

/// When to look again at a frame held back by [`grid_defers_frame`], if one is.
/// Never for a covered window: it does not draw, so nothing would clear the
/// hold and the loop would wake for it until the window is shown, which asks
/// for a frame itself.
pub(super) fn held_frame_deadline(due: &mut Option<std::time::Instant>, held: bool, occluded: bool, now: std::time::Instant) -> Option<std::time::Instant> {
    frame_deadline(due, held && !occluded, now)
}

#[cfg(test)]
mod appearance_tests {
    use super::for_windows_showing_other;

    /// A late settings portal: window 1 opened in the dark default, window
    /// 2 opened after the portal answered light and set the global scheme
    /// light itself. The switch to light still reaches window 1, which the
    /// global comparison skipped, and leaves window 2 alone.
    #[test]
    fn a_switch_reaches_windows_opened_before_another_set_the_scheme() {
        // (window, the scheme it shows: dark?)
        let mut windows = [(1, true), (2, false)];
        let mut switched = Vec::new();
        for_windows_showing_other(&mut windows, false, |w| w.1, |w| {
            w.1 = false;
            switched.push(w.0);
        });
        assert_eq!(switched, [1]);
        assert_eq!(windows, [(1, false), (2, false)]);

        switched.clear();
        for_windows_showing_other(&mut windows, false, |w| w.1, |w| switched.push(w.0));
        assert!(switched.is_empty(), "a repeated switch changes nothing");
    }
}

#[cfg(test)]
mod frame_gate_tests {
    use super::{frame_deadline, grid_defers_frame, held_frame_deadline, take_due_frame};
    use crate::terminal::grid::Grid;

    #[test]
    fn a_redraw_held_after_a_resize_defers_the_frame() {
        let mut g = Grid::new(80, 24);
        assert!(!grid_defers_frame(&g));
        g.holding_redraw = true;
        assert!(grid_defers_frame(&g));
    }

    #[test]
    fn a_synchronized_output_frame_defers_the_frame() {
        let mut g = Grid::new(80, 24);
        let mut parser = vte::Parser::new();
        let mut feed = |g: &mut Grid, bytes: &[u8]| {
            let mut offset = 0;
            while offset < bytes.len() { offset += g.feed_bytes(&mut parser, &bytes[offset..]); }
        };
        feed(&mut g, b"\x1b[?2026h");
        assert!(grid_defers_frame(&g));
        feed(&mut g, b"\x1b[?2026l");
        assert!(!grid_defers_frame(&g));
    }

    /// Mouse motion on a 120 Hz display ends a wait every 8 ms: a deadline
    /// counted from each of those cycles is never reached.
    #[test]
    fn events_do_not_push_back_a_held_frame() {
        let start = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut due = None;
        let first = held_frame_deadline(&mut due, true, false, start);
        assert_eq!(first, Some(start + ms(16)));
        for after in [8, 16, 24] {
            assert_eq!(held_frame_deadline(&mut due, true, false, start + ms(after)), first, "{after} ms later");
        }
    }

    /// The custom shader's frames use the same wake-up.
    #[test]
    fn a_frame_is_counted_anew_only_once_its_timer_reached_it() {
        let start = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut due = None;
        let first = frame_deadline(&mut due, true, start);
        take_due_frame(&mut due, start + ms(15));
        assert_eq!(frame_deadline(&mut due, true, start + ms(15)), first, "the timer of another deadline");
        take_due_frame(&mut due, start + ms(17));
        assert_eq!(frame_deadline(&mut due, true, start + ms(17)), Some(start + ms(33)));
        assert_eq!(frame_deadline(&mut due, false, start + ms(18)), None);
        assert_eq!(frame_deadline(&mut due, true, start + ms(90)), Some(start + ms(106)), "not the dropped one");
    }

    #[test]
    fn a_held_frame_wakes_the_loop_only_while_the_window_shows() {
        let now = std::time::Instant::now();
        let deadline = |held, occluded| held_frame_deadline(&mut None, held, occluded, now);
        assert!(deadline(true, false).is_some_and(|at| at > now));
        assert_eq!(deadline(true, true), None, "a covered window does not draw it");
        assert_eq!(deadline(false, false), None);
        assert_eq!(deadline(false, true), None);
    }
}

#[cfg(test)]
mod title_tests {
    use super::{needs_directory, represented_change, tab_title, title_with_host, window_title_stale};
    use crate::probe::Wait;
    use crate::tab::Cwd;
    use std::time::{Duration, Instant};

    #[test]
    fn a_removed_directory_is_not_shown_in_the_title() {
        let grid = std::sync::Arc::new(parking_lot::Mutex::new(crate::terminal::grid::Grid::new(80, 24)));
        let gone = "/litty/removed/directory";
        grid.lock().reported_cwd = Some(gone.into());
        let pty = crate::terminal::pty::Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
        let pane = crate::tab::Pane::new(1, grid, pty);
        let title = tab_title(&mut crate::tab::Tab::new(2, pane), Instant::now() + Duration::from_secs(30));
        assert!(!title.contains(gone), "{title}");
    }

    #[test]
    fn only_a_new_confirmed_directory_is_given_to_the_window() {
        let dir = || "/a".to_string();
        assert_eq!(represented_change(&Cwd::Unknown, None), None);
        assert_eq!(represented_change(&Cwd::Assumed(dir()), None), None);
        assert_eq!(represented_change(&Cwd::Confirmed(dir()), None), Some("/a"));
        assert_eq!(represented_change(&Cwd::Confirmed(dir()), Some("/b")), Some("/a"));
        assert_eq!(represented_change(&Cwd::Assumed(dir()), Some("/a")), None);
        assert_eq!(represented_change(&Cwd::Confirmed(dir()), Some("/a")), None);
    }

    #[test]
    fn an_unconfirmed_directory_clears_the_previous_icon() {
        assert_eq!(represented_change(&Cwd::Assumed("/b".into()), Some("/a")), Some(""));
        assert_eq!(represented_change(&Cwd::Unknown, Some("/a")), Some(""));
        assert_eq!(represented_change(&Cwd::Assumed("/a".into()), Some("/a")), None);
    }

    /// A shell-set title must not cost a directory check at every refresh.
    #[test]
    fn the_directory_is_asked_for_only_when_it_may_have_changed() {
        let confirmed = Cwd::Confirmed("/a".into());
        let set = Some((1, "/a"));
        assert!(!needs_directory(&confirmed, set, 1, None));
        assert!(!needs_directory(&confirmed, set, 1, Some("/a")));
        assert!(needs_directory(&confirmed, set, 1, Some("/b")), "a new report");
        assert!(needs_directory(&confirmed, set, 2, None), "another pane");
        assert!(needs_directory(&confirmed, None, 1, None), "nothing set yet");
        assert!(needs_directory(&Cwd::Assumed("/a".into()), set, 1, None), "unconfirmed");
        assert!(needs_directory(&Cwd::Unknown, None, 1, None));
    }

    static HUNG_MOUNT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    fn hung_check(_: &str) -> bool {
        let _wait = HUNG_MOUNT.lock();
        false
    }

    /// Ten hung tabs share one deadline: the waits asked for add up to no more
    /// than the 200 ms it allows, not 200 ms each.
    #[test]
    fn hung_tabs_share_the_wait_of_one_refresh() {
        let mount = HUNG_MOUNT.lock();
        let mut tabs: Vec<_> = (0..10).map(|id| {
            let grid = std::sync::Arc::new(parking_lot::Mutex::new(crate::terminal::grid::Grid::new(80, 24)));
            grid.lock().reported_cwd = Some("/mnt/dead".into());
            let pty = crate::terminal::pty::Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
            let mut pane = crate::tab::Pane::new(id, grid, pty);
            pane.dir_check = hung_check;
            crate::tab::Tab::new(id, pane)
        }).collect();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(200);
        for tab in &mut tabs {
            assert!(tab_title(tab, deadline).ends_with("/mnt/dead"));
        }
        let asked: Duration = tabs.iter().map(|tab| tab.panes[0].cwd_waits_asked()).sum();
        assert!(asked > Duration::ZERO && asked <= Duration::from_millis(200), "{asked:?}");
        drop(mount);
    }

    /// RV-110: the title and the document icon share one refresh. Asking again
    /// for the icon, with the deadline spent, replaced a late confirmation.
    #[test]
    fn one_refresh_asks_for_the_directory_once() {
        static DISK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        fn check(_: &str) -> bool {
            let _wait = DISK.lock();
            true
        }
        let disk = DISK.lock();
        let grid = std::sync::Arc::new(parking_lot::Mutex::new(crate::terminal::grid::Grid::new(80, 24)));
        grid.lock().reported_cwd = Some("/mnt/slow".into());
        let pty = crate::terminal::pty::Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap();
        let mut pane = crate::tab::Pane::new(1, grid, pty);
        pane.dir_check = check;
        let mut tab = crate::tab::Tab::new(2, pane);
        tab_title(&mut tab, Instant::now());
        drop(disk);
        let confirmed = Cwd::Confirmed("/mnt/slow".into());
        let give_up = Instant::now() + Duration::from_secs(30);
        // Refreshes until one takes the late confirmation.
        let deadline = loop {
            let deadline = Instant::now();
            tab_title(&mut tab, deadline);
            if tab.panes[0].cached_cwd() == &confirmed {
                break deadline;
            }
            assert!(Instant::now() < give_up, "the late answer never came");
            std::thread::yield_now();
        };
        let disk = DISK.lock();
        assert_eq!(tab.panes[0].cwd_state(Wait::Refresh(deadline)), &confirmed);
        drop(disk);
    }

    #[test]
    fn switching_tabs_rewrites_the_window_title() {
        assert!(window_title_stale(false, 0, 1));
        assert!(window_title_stale(true, 1, 1));
        assert!(!window_title_stale(false, 1, 1));
    }

    #[test]
    fn bare_directories_gain_user_and_host() {
        assert_eq!(title_with_host("~/Downloads", "me", "box"), "me@box:~/Downloads");
        assert_eq!(title_with_host("/etc", "me", "box"), "me@box:/etc");
        assert_eq!(title_with_host("me:~/src", "me", "box"), "me@box:~/src");
    }

    #[test]
    fn titles_with_a_host_or_a_program_are_kept() {
        assert_eq!(title_with_host("me@box:~/src", "me", "box"), "me@box:~/src");
        assert_eq!(title_with_host("root@srv:/var", "me", "box"), "root@srv:/var");
        assert_eq!(title_with_host("vim notes.md", "me", "box"), "vim notes.md");
        assert_eq!(title_with_host("shell", "me", "box"), "shell");
    }

    #[test]
    fn unknown_user_or_host_leaves_the_title_alone() {
        assert_eq!(title_with_host("~/x", "", "box"), "~/x");
        assert_eq!(title_with_host("~/x", "me", ""), "~/x");
    }
}

#[cfg(test)]
mod resize_tests {
    use super::resize_tab;
    use crate::app::resize_overlay::ResizeOverlay;
    use crate::app::winch::WinchResignal;
    use crate::split::{Direction, Rect, SplitDirection};
    use crate::terminal::grid::Grid;
    use crate::terminal::pty::Pty;
    use crate::{next_id, Pane, Tab};
    use parking_lot::Mutex;
    use std::sync::Arc;

    fn tab(cols: usize, rows: usize) -> Tab {
        let pty = Pty::spawn_program("/bin/cat", &["cat"], &[], (cols as u16, rows as u16), (8, 16)).expect("spawn pty");
        Tab::new(next_id(), Pane::new(next_id(), Arc::new(Mutex::new(Grid::new(cols, rows))), pty))
    }

    fn size(tab: &Tab) -> (usize, usize) {
        let g = tab.panes[0].grid.lock();
        (g.cols, g.rows)
    }

    #[test]
    fn resize_tab_resizes_that_tab_only_and_reports_changes() {
        let (shown, hidden) = (tab(80, 24), tab(80, 24));
        let mut winch = WinchResignal::default();
        let now = std::time::Instant::now();
        assert!(resize_tab(&shown, (100, 30), (8, 16), &mut winch, None, now));
        assert_eq!(size(&shown), (100, 30));
        assert_eq!(size(&hidden), (80, 24), "a background tab keeps its size until the burst settles");
        assert!(!resize_tab(&shown, (100, 30), (8, 16), &mut winch, None, now), "already at that size");
        assert!(resize_tab(&hidden, (100, 30), (8, 16), &mut winch, None, now));
        assert_eq!(size(&hidden), (100, 30));
    }

    fn pane(id: u64) -> Pane {
        Pane::new(id, Arc::new(Mutex::new(Grid::new(80, 24))),
            Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap())
    }

    fn sizes(tab: &Tab) -> Vec<(u64, usize, usize)> {
        tab.panes.iter().map(|p| { let g = p.grid.lock(); (p.id, g.cols, g.rows) }).collect()
    }

    #[test]
    fn resize_tab_labels_only_panes_whose_size_changed() {
        // 1 | (2 / 3) in a 100x50 window.
        let mut tab = Tab::new(10, pane(1));
        tab.panes.push(pane(2));
        tab.panes.push(pane(3));
        tab.layout.split_pane(1, 2, SplitDirection::Vertical);
        tab.layout.split_pane(2, 3, SplitDirection::Horizontal);
        let now = std::time::Instant::now();
        let (mut winch, mut overlay) = (WinchResignal::default(), ResizeOverlay::default());
        assert!(resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert_eq!(sizes(&tab), [(1, 50, 50), (2, 50, 25), (3, 50, 25)]);
        assert_eq!(overlay.panes(), [1, 2, 3], "every pane left 80x24");

        // Moving the stacked divider changes only panes 2 and 3.
        let mut overlay = ResizeOverlay::default();
        assert!(tab.layout.adjust_ratio(3, Direction::Up, Rect { col: 0, row: 0, cols: 100, rows: 50 }));
        assert!(resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert_eq!(sizes(&tab), [(1, 50, 50), (2, 50, 24), (3, 50, 26)]);
        assert_eq!(overlay.panes(), [2, 3], "pane 1 kept its size: no label");

        // Same size again: nothing changes, nothing is labelled.
        let mut overlay = ResizeOverlay::default();
        assert!(!resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert!(overlay.panes().is_empty());
    }

    /// A window that moves to a display with another scale keeps its columns
    /// and rows, but programs that draw images need the new cell size.
    #[test]
    fn a_new_cell_size_alone_reaches_every_program_once() {
        let mut tab = Tab::new(12, pane(6));
        tab.panes.push(pane(7));
        tab.layout.split_pane(6, 7, SplitDirection::Vertical);
        let now = std::time::Instant::now();
        resize_tab(&tab, (100, 30), (8, 16), &mut WinchResignal::default(), None, now);

        let (mut winch, mut overlay) = (WinchResignal::default(), ResizeOverlay::default());
        assert!(!resize_tab(&tab, (100, 30), (16, 32), &mut winch, Some(&mut overlay), now), "no grid changed size");
        for pane in &tab.panes {
            assert_eq!(pane.pty.size_for_test(), [50, 30, 50 * 16, 30 * 32], "pane {}", pane.id);
        }
        assert!(overlay.panes().is_empty(), "no label: columns and rows are the same");
        assert!(winch.deadline().is_some());

        let mut winch = WinchResignal::default();
        resize_tab(&tab, (100, 30), (16, 32), &mut winch, None, now);
        assert_eq!(winch.deadline(), None, "told again although nothing changed");
    }

    #[test]
    fn resize_tab_without_an_overlay_still_resizes() {
        let mut tab = Tab::new(11, pane(4));
        tab.panes.push(pane(5));
        tab.layout.split_pane(4, 5, SplitDirection::Vertical);
        let mut winch = WinchResignal::default();
        assert!(resize_tab(&tab, (120, 40), (8, 16), &mut winch, None, std::time::Instant::now()));
        assert_eq!(sizes(&tab), [(4, 60, 40), (5, 60, 40)]);
        assert!(winch.deadline().is_some(), "the panes were still signalled");
    }
}

#[cfg(test)]
mod spec_tests {
    use super::{window_spec, LogicalSize};

    #[test]
    fn linux_creates_its_window_undecorated_and_unmapped() {
        let spec = window_spec(LogicalSize::new(804.0, 518.0), None, true, true);
        assert!(!spec.visible, "mapped only after a config-size correction");
        assert!(!spec.decorations, "Litty draws its own title bar");
    }

    #[test]
    fn macos_creates_its_window_decorated_and_shown() {
        let spec = window_spec(LogicalSize::new(804.0, 486.0), None, false, false);
        assert!(spec.visible);
        assert!(spec.decorations);
    }
}

#[cfg(test)]
mod size_tests {
    use super::{config_size_correction, initial_inner_size, kept_config_size, rescaled_config_size, LogicalSize};
    use crate::config::Config;

    fn sized(cols: u32, rows: u32) -> Config {
        Config { window_width: Some(cols), window_height: Some(rows), window_padding_x: 2.0, window_padding_y: 3.0, ..Config::default() }
    }

    #[test]
    fn window_size_in_cells_includes_the_title_bar_litty_draws() {
        let size = initial_inner_size(&sized(100, 30), (8.0, 16.0), true);
        assert_eq!((size.width, size.height), (100.0 * 8.0 + 4.0, 30.0 * 16.0 + 6.0 + 2.0 * 16.0));
    }

    #[test]
    fn a_native_title_bar_adds_nothing() {
        let size = initial_inner_size(&sized(100, 30), (8.0, 16.0), false);
        assert_eq!((size.width, size.height), (804.0, 486.0));
    }

    #[test]
    fn without_a_size_in_cells_the_default_window_is_used() {
        let size = initial_inner_size(&Config::default(), (8.0, 16.0), true);
        assert_eq!((size.width, size.height), (960.0, 600.0));
    }

    fn logical(w: f64, h: f64) -> LogicalSize<f64> {
        LogicalSize::new(w, h)
    }

    #[test]
    fn only_linux_keeps_a_config_size_across_scale_changes() {
        let cfg = sized(100, 30);
        assert_eq!(kept_config_size(&cfg, true, false, logical(800.0, 480.0)), Some(logical(800.0, 480.0)), "Linux");
        assert_eq!(kept_config_size(&cfg, false, false, logical(800.0, 480.0)), None, "macOS");
        assert_eq!(kept_config_size(&cfg, true, true, logical(800.0, 480.0)), None, "torn-off tab");
        assert_eq!(kept_config_size(&Config::default(), true, false, logical(960.0, 600.0)), None, "default size");
    }

    #[test]
    fn hidpi_cell_rounding_corrects_the_config_size() {
        // Scale 2 on the dev host (2026-12-02, `30 94`): the sizing cell at the
        // point size is 8 px, the renderer's cell at round(2·pt) px is 17 px.
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), false);
        // 100·17 + 2·4 = 1708 px wide, 30·32 + 2·6 = 972 px high.
        assert_eq!(config_size_correction(&cfg, (17.0, 32.0), 2.0, false, false, false, initial), Some(logical(854.0, 486.0)));
    }

    #[test]
    fn hidpi_title_band_uses_the_renderer_cell() {
        // Litty draws its title band: BAND_ROWS rows of the renderer's 32 px
        // cell, so ((30 + 2)·32 + 2·6) / 2 = 518, not (30·32 + 2·16 + 12) / 2 = 502.
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), true);
        assert_eq!(config_size_correction(&cfg, (17.0, 32.0), 2.0, true, true, false, initial), Some(logical(854.0, 518.0)));
    }

    /// Sway reports the scale only after the window exists (2026-12-02:
    /// `window-width = 100` gave 94 columns at scale 2): the window Litty
    /// sized at scale 1 is resized for the renderer's cell at the new scale.
    #[test]
    fn a_late_scale_resizes_an_untouched_config_sized_window() {
        let cfg = sized(100, 30);
        let set = initial_inner_size(&cfg, (8.0, 16.0), false);
        // 100·17 + 2·4 = 1708 px wide, 30·32 + 2·6 = 972 px high, at scale 2.
        assert_eq!(rescaled_config_size(&cfg, (17.0, 32.0), 2.0, false, false, set, set), Some(logical(854.0, 486.0)));
    }

    #[test]
    fn a_scale_change_keeps_tracking_a_window_that_needs_no_correction() {
        let cfg = sized(100, 30);
        let set = initial_inner_size(&cfg, (8.0, 16.0), false);
        assert_eq!(rescaled_config_size(&cfg, (8.0, 16.0), 1.0, false, false, set, set), Some(set));
    }

    #[test]
    fn backend_rounding_still_counts_as_the_size_litty_set() {
        // A backend reads the size back through its pixel rounding (X11 at
        // 1.5 turns 807 logical px into 1211 px, read back as 807.33).
        let cfg = sized(100, 30);
        let set = initial_inner_size(&cfg, (8.0, 16.0), false);
        let read_back = logical(set.width + 0.34, set.height - 0.34);
        assert_eq!(rescaled_config_size(&cfg, (17.0, 32.0), 2.0, false, false, set, read_back), Some(logical(854.0, 486.0)));
    }

    #[test]
    fn a_window_resized_by_someone_else_keeps_its_size() {
        let cfg = sized(100, 30);
        let set = initial_inner_size(&cfg, (8.0, 16.0), false);
        let resized = logical(set.width + 40.0, set.height);
        assert_eq!(rescaled_config_size(&cfg, (17.0, 32.0), 2.0, false, false, set, resized), None);
    }

    #[test]
    fn fractional_scale_never_leaves_the_grid_a_pixel_short() {
        // s = 1.5, padding 3 → round(4.5) = 5 px per side: the grid needs
        // 100·12 + 10 = 1210 × 30·24 + 10 = 730 px. ceil(1210 / 1.5) = 807, which
        // X11 turns into round(1210.5) = 1211 px, enough for 100 columns.
        let cfg = Config { window_padding_x: 3.0, window_padding_y: 3.0, ..sized(100, 30) };
        let size = config_size_correction(&cfg, (12.0, 24.0), 1.5, false, false, false, logical(804.0, 486.0)).expect("a correction");
        assert_eq!(size, logical(807.0, 487.0));
        assert!((size.width * 1.5).round() >= 1210.0 && (size.height * 1.5).round() >= 730.0);
    }

    #[test]
    fn fractional_font_size_at_scale_1_is_corrected() {
        // Illustrative cells: e.g. 13.5 pt measures 8 × 16, the renderer draws at round(13.5) = 14 px → 9 × 17.
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), false);
        assert_eq!(config_size_correction(&cfg, (9.0, 17.0), 1.0, false, false, false, initial), Some(logical(904.0, 516.0)));
    }

    #[test]
    fn a_config_sized_window_the_compositor_frames_drops_the_title_rows() {
        let cfg = sized(100, 30);
        let initial = initial_inner_size(&cfg, (8.0, 16.0), true);
        assert_eq!(config_size_correction(&cfg, (8.0, 16.0), 1.0, true, false, false, initial), Some(logical(804.0, 486.0)));
    }

    #[test]
    fn no_correction_when_litty_draws_the_frame_or_the_size_is_not_from_config() {
        let cfg = sized(100, 30);
        let cell = (8.0, 16.0);
        let own = initial_inner_size(&cfg, cell, true);
        assert_eq!(config_size_correction(&cfg, cell, 1.0, true, true, false, own), None, "Litty's own title bar, scale 1");
        let native = initial_inner_size(&cfg, cell, false);
        assert_eq!(config_size_correction(&cfg, cell, 1.0, false, false, false, native), None, "no own frame (macOS), scale 1");
        assert_eq!(config_size_correction(&cfg, (17.0, 32.0), 2.0, true, true, true, own), None, "torn-off tab keeps its size");
        assert_eq!(config_size_correction(&Config::default(), (17.0, 32.0), 2.0, true, true, false, logical(960.0, 600.0)), None, "default size");
    }
}

/// Run by the `native_activation` executable: `NSWindow` needs the main thread.
/// The window is shown, as `build_window`'s is when it resizes it: AppKit
/// limits a hidden window differently.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn assert_hidpi_config_size_reaches_the_window(event_loop: &LoopCtx) {
    let (cols, rows, scale) = (100, 30, 2.0);
    // SF Mono at 14 pt (the macOS default): 8.65 pt advance and 16.71 pt line
    // at 14, 17.31 and 33.41 at 28 px, each rounded as `cell_size_pt` does.
    let (cell_pt, cell_px) = ((9.0, 17.0), (17.0, 34.0));
    let cfg = config::Config { window_width: Some(cols), window_height: Some(rows), ..config::Config::default() };
    let initial = initial_inner_size(&cfg, cell_pt, false);
    let spec = window_spec(initial, None, false, false);
    let window = event_loop.create_window(&spec).expect("window");
    // As `build_window` does once the scale is known.
    if let Some(size) = config_size_correction(&cfg, cell_px, scale, false, false, false, initial) {
        window.request_inner_size(size);
    }
    // In points, so the result does not depend on this host's display.
    let got = window.inner_size().to_logical(window.scale_factor());
    let fit = |points: f64, pad: f32, cell: f64| ((points - 2.0 * f64::from(pad)) * scale / cell).floor() as u32;
    assert_eq!(
        (fit(got.width, cfg.window_padding_x, cell_px.0), fit(got.height, cfg.window_padding_y, cell_px.1)),
        (cols, rows),
        "grid (cols, rows) at scale {scale} in a {}x{} pt window",
        got.width,
        got.height,
    );
    // More columns than the screen holds: the grid is cut to the screen, as rows are.
    let wide = config::Config { window_width: Some(500), ..cfg };
    let initial = initial_inner_size(&wide, cell_pt, false);
    if let Some(size) = config_size_correction(&wide, cell_px, scale, false, false, false, initial) {
        window.request_inner_size(size);
    }
    let factor = window.scale_factor();
    let got = window.inner_size().to_logical(factor);
    let screen = window.current_monitor().expect("a screen").size.to_logical(factor);
    assert!(got.width <= screen.width, "a {} pt window on a {} pt screen", got.width, screen.width);
    assert_eq!(fit(got.height, wide.window_padding_y, cell_px.1), rows, "rows of the cut window");
}

#[cfg(test)]
mod first_pane_command_tests {
    use super::{set_first_pane_command, take_first_pane_command, FirstPaneCommand};

    // No other test sets or takes the slot, and no test spawns panes through
    // `spawn_pane_with_directory`, so it is not shared with parallel tests.
    #[test]
    fn the_first_pane_command_is_taken_once() {
        set_first_pane_command(FirstPaneCommand { program: "/bin/true".into(), argv: vec!["true".into()], cwd: None });
        assert_eq!(take_first_pane_command().map(|c| c.program), Some("/bin/true".into()));
        assert!(take_first_pane_command().is_none(), "later panes get the shell");
    }
}

#[cfg(test)]
mod exec_exit_tests {
    use super::{exec_code_for_pane, ExecExit};

    #[test]
    fn only_the_exec_pane_passes_on_its_exit_code() {
        assert_eq!(exec_code_for_pane(false, Some(5)), None, "a later shell's exit code is not litty's");
        assert_eq!(exec_code_for_pane(true, Some(5)), Some(5));
        assert_eq!(exec_code_for_pane(true, None), None);
    }

    #[test]
    fn only_a_program_status_is_recorded_and_a_later_none_keeps_it() {
        let mut exit = ExecExit::new();
        assert_eq!(exit.code(), 0, "nothing recorded: success");
        exit.record(None);
        assert_eq!(exit.code(), 0, "ended by the user: no status of its own");
        exit.record(Some(3));
        assert_eq!(exit.code(), 3);
        exit.record(None);
        assert_eq!(exit.code(), 3, "a later None does not clear the status");
    }
}

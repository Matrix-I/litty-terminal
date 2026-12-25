//! User event handlers split out of `ApplicationHandler::user_event`.

use super::ime::drop_composition;
use super::tabs::duplicate_active_tab;
use super::tabs::open_fresh_tab;
use super::tabs::remove_split_pane;
use super::window::apply_system_appearance;
use super::window::record_exec_exit;
use super::window::refresh_tab_titles;
use super::window::sync_size;
use super::actions::{start_update_check, windowless_action, WindowlessAction};
use super::update_check::{end_check, record_check, report_running_install, NativeWindows};
use super::App;

use crate::terminal::grid;
use crate::{bench, config, keymap, update};
use crate::platform;


use crate::platform::process::spawn_detached;
#[cfg(target_os = "linux")]
use crate::platform::process::linux_open_command;

/// The window a Dock click or `open -a` brings back, given for each window
/// whether it is visible and when it last had the focus: the one used last.
/// None when one is visible: activation brings those up in their order, with
/// the keyboard where it was.
fn window_to_bring_back(windows: impl Iterator<Item = (bool, Option<std::time::Instant>)> + Clone) -> Option<usize> {
    if windows.clone().any(|(visible, _)| visible) {
        return None;
    }
    windows.enumerate().max_by_key(|(_, (_, focused_at))| *focused_at).map(|(i, _)| i)
}

impl App {
    pub(super) fn on_child_exit(&mut self, event_loop: &crate::platform::gui::LoopCtx, exited_id: u64, exec_code: Option<i32>) {
        // Its reader held the pane's grid until now, also after the user closed it.
        self.pane_release = Some(std::time::Instant::now() + super::PANE_RELEASE_DELAY);
        // A pane of a window that was already closed: nothing else to do.
        let Some(s) = self
            .windows
            .iter_mut()
            .find(|s| s.tabs.iter().any(|t| t.panes.iter().any(|p| p.id == exited_id)))
        else {
            return;
        };
        // Only a pane still open ended by itself; a closed one was ended by the user.
        record_exec_exit(exec_code);
        // Not into the shell that gets the input next. The history popup stays
        // open, and with it what is typed there.
        if !s.history_search.is_open && s.tabs.get(s.active).is_some_and(|t| t.active_pane_id == exited_id) {
            drop_composition(s);
        }
        if let Some(tab_pos) = s.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == exited_id)) {
            if s.tabs[tab_pos].panes.len() > 1 {
                remove_split_pane(s, tab_pos, exited_id);
                return;
            }

            s.invalidate_pane_state(exited_id);
            s.tabs.remove(tab_pos);
            if s.tabs.is_empty() {
                s.requests.close = true;
                self.process_window_requests(event_loop);
                return;
            }
            if s.active >= s.tabs.len() {
                s.active = s.tabs.len() - 1;
            } else if tab_pos < s.active {
                s.active -= 1;
            }
            sync_size(s);
            refresh_tab_titles(s);
            s.renderer.invalidate();
            s.window.request_redraw();
            platform::release_free_memory();
        }
    }

    pub(super) fn on_reopen(&mut self, event_loop: &crate::platform::gui::LoopCtx) {
        // A Light/Dark switch made while another app was in front.
        if cfg!(target_os = "macos") {
            let dark = platform::system_dark();
            if dark != grid::color_scheme_is_dark() {
                grid::set_color_scheme_dark(dark);
                self.windows.iter_mut().for_each(apply_system_appearance);
            }
        }
        if self.windows.is_empty() {
            self.open_window(event_loop);
            return;
        }
        let windows = self.windows.iter().map(|s| (s.window.is_visible() == Some(true), s.focused_at));
        let Some(s) = window_to_bring_back(windows).map(|i| &mut self.windows[i]) else { return };
        s.occluded = false;
        s.focused = true;
        let sz = s.window.inner_size();
        s.renderer.resize(sz.width, sz.height);
        s.window.restore_and_focus();
        platform::activate_app();
        s.renderer.invalidate();
        s.window.request_redraw();
    }

    /// A menu-bar action while no window is open (macOS, after the last one closed).
    pub(super) fn run_windowless_action(&mut self, event_loop: &crate::platform::gui::LoopCtx, action: keymap::Action) {
        match windowless_action(action) {
            WindowlessAction::OpenWindow => self.open_window(event_loop),
            WindowlessAction::Quit => event_loop.exit(),
            WindowlessAction::OpenConfig => config::open_config_in_editor(),
            WindowlessAction::CheckUpdate => {
                start_update_check(&self.waker, config::Config::load().auto_update_channel);
            }
            WindowlessAction::Ignore => {}
        }
    }

    pub(super) fn on_update_check_result(&mut self, result: Result<update::ReleaseInfo, String>) {
        record_check(&result, update::mark_checked);
        if !end_check(update::install_running(), &mut NativeWindows) {
            return;
        }
        match result {
            Err(err) => {
                platform::alert("Update Check Failed", &format!("Unable to check for updates:\n{err}"));
            }
            Ok(release) => {
                let current = update::Version::current();
                if release.version <= current {
                    platform::alert(
                        "Litty",
                        &format!("You're up to date!\n\nLitty v{current} is currently the newest version available."),
                    );
                } else {
                    let prompt = update::update_prompt(&release.version);
                    let index = platform::alert_choice("Update Available", &prompt.message, &prompt.labels());
                    match prompt.choice(index) {
                        update::UpdateChoice::Install => {
                            let text = format!("Downloading and installing Litty v{}…", release.version);
                            // The result event is handled after this one, so the dialog opens before it closes.
                            if update::start_install_update(release, self.waker.proxy.clone()) {
                                platform::show_progress_dialog("Updating Litty…", &text);
                            } else {
                                report_running_install(&mut NativeWindows);
                            }
                        }
                        update::UpdateChoice::ViewRelease => {
                            #[cfg(target_os = "macos")]
                            let _ = spawn_detached(std::process::Command::new("/usr/bin/open").arg("--").arg(&release.html_url));
                            #[cfg(not(target_os = "macos"))]
                            let _ = spawn_detached(&mut linux_open_command(&release.html_url));
                        }
                        update::UpdateChoice::Cancel => {}
                    }
                }
            }
        }
    }

    pub(super) fn on_bench_action(&mut self, event_loop: &crate::platform::gui::LoopCtx, cmd: crate::bench::BenchCommand) {
        match cmd {
            bench::BenchCommand::OpenTabInLastWindow => {
                if let Some(s) = self.windows.last_mut() {
                    if s.tabs.is_empty() {
                        open_fresh_tab(s, &self.waker);
                    } else {
                        duplicate_active_tab(s, &self.waker);
                    }
                    self.process_window_requests(event_loop);
                }
            }
            bench::BenchCommand::OpenWindow => {
                if let Some(s) = self.windows.last_mut() {
                    s.requests.new_window = true;
                    self.process_window_requests(event_loop);
                }
            }
            bench::BenchCommand::CloseLastWindow => {
                if self.windows.len() > 1 {
                    let mut s = self.windows.remove(self.windows.len() - 1);
                    s.renderer.shrink_drawables();
                    platform::release_free_memory();
                }
            }
            bench::BenchCommand::CloseExtraTabs => {
                for s in &mut self.windows {
                    while s.tabs.len() > 1 {
                        s.tabs.pop();
                    }
                    s.active = 0;
                    s.renderer.shrink_drawables();
                    let sz = s.window.inner_size();
                    s.renderer.resize(sz.width, sz.height);
                    sync_size(s);
                    refresh_tab_titles(s);
                }
                platform::release_free_memory();
            }
            bench::BenchCommand::ShowWindow => {
                if let Some(s) = self.windows.last() {
                    s.window.focus_window();
                    platform::activate_app();
                    // Activation is refused while the user is in another app,
                    // whose window then covers this one.
                    s.window.float_above();
                }
            }
            bench::BenchCommand::ReportWindowShown(reply) => {
                let shown = matches!(self.windows.as_slice(), [s] if s.tabs.len() == 1 && !s.occluded);
                let _ = reply.send(shown);
            }
            // The close a user's click asks for, so what stays is what the
            // app keeps.
            bench::BenchCommand::CloseAllWindows => {
                for s in &mut self.windows {
                    s.requests.close = true;
                }
                self.process_window_requests(event_loop);
            }
            bench::BenchCommand::Exit => {
                event_loop.exit();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::window_to_bring_back;
    use std::time::{Duration, Instant};

    #[test]
    fn a_dock_click_brings_back_the_window_used_last_only_when_none_is_visible() {
        let start = Instant::now();
        let at = |secs| Some(start + Duration::from_secs(secs));
        let pick = |windows: &[(bool, Option<Instant>)]| window_to_bring_back(windows.iter().copied());
        assert_eq!(pick(&[(false, at(1)), (false, at(3)), (false, at(2))]), Some(1));
        assert_eq!(pick(&[(false, at(1)), (false, None)]), Some(0), "one that never had the focus");
        assert_eq!(pick(&[(false, at(3)), (true, at(1))]), None);
        assert_eq!(pick(&[(false, None)]), Some(0));
        assert_eq!(pick(&[]), None);
    }
}

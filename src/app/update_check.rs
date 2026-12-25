//! The windows around an interactive update check. There is one progress
//! window, and a running install owns it, so a check must leave it alone.

use crate::platform;

/// The dialog calls of a check, so tests can stand in for the real windows.
pub(super) trait CheckWindows {
    fn show_progress(&mut self, title: &str, text: &str);
    fn close_progress(&mut self);
    fn alert(&mut self, title: &str, text: &str);
}

pub(super) struct NativeWindows;

impl CheckWindows for NativeWindows {
    fn show_progress(&mut self, title: &str, text: &str) {
        platform::show_progress_dialog(title, text);
    }

    fn close_progress(&mut self) {
        platform::close_progress_dialog();
    }

    fn alert(&mut self, title: &str, text: &str) {
        platform::alert(title, text);
    }
}

pub(super) fn report_running_install(windows: &mut impl CheckWindows) {
    windows.alert("Update In Progress", "Litty is already installing an update.");
}

/// "Check for Updates" was chosen; `check` starts the network request.
pub(super) fn begin_check(installing: bool, windows: &mut impl CheckWindows, check: impl FnOnce()) {
    if installing {
        report_running_install(windows);
        return;
    }
    windows.show_progress("Checking for Updates…", "Checking for new releases of Litty…");
    check();
}

/// A check has answered. Returns whether to show what it found. One that
/// started before an install may answer during it; its result is then dropped,
/// as offering or comparing versions would be stale.
pub(super) fn end_check(installing: bool, windows: &mut impl CheckWindows) -> bool {
    if installing {
        report_running_install(windows);
        return false;
    }
    windows.close_progress();
    true
}

/// `mark` puts the next automatic check a day off. A check without an answer
/// (no network, say) must not: nothing was learned about new releases.
pub(super) fn record_check<T, E>(answer: &Result<T, E>, mark: impl FnOnce()) {
    if answer.is_ok() {
        mark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: &str = "Updating Litty…";
    const CHECK: &str = "Checking for Updates…";

    /// One progress slot, as each platform has, and the alerts shown.
    #[derive(Default)]
    struct Windows {
        progress: Option<String>,
        alerts: Vec<String>,
    }

    impl CheckWindows for Windows {
        fn show_progress(&mut self, title: &str, _text: &str) {
            self.progress = Some(title.to_string());
        }

        fn close_progress(&mut self) {
            self.progress = None;
        }

        fn alert(&mut self, title: &str, _text: &str) {
            self.alerts.push(title.to_string());
        }
    }

    fn installing() -> Windows {
        Windows { progress: Some(INSTALL.to_string()), alerts: Vec::new() }
    }

    #[test]
    fn only_an_answered_check_puts_the_automatic_one_off() {
        let marks = |answer: Result<(), &str>| {
            let mut marked = false;
            record_check(&answer, || marked = true);
            marked
        };
        assert!(marks(Ok(())));
        assert!(!marks(Err("no network")));
    }

    #[test]
    fn a_check_requested_during_an_install_leaves_its_window_and_says_why() {
        let mut windows = installing();
        let mut started = false;
        begin_check(true, &mut windows, || started = true);
        assert_eq!(windows.progress.as_deref(), Some(INSTALL));
        assert_eq!(windows.alerts, ["Update In Progress"]);
        assert!(!started, "no request is made while installing");
    }

    #[test]
    fn a_check_answering_during_an_install_leaves_its_window_and_hides_the_answer() {
        let mut windows = installing();
        assert!(!end_check(true, &mut windows));
        assert_eq!(windows.progress.as_deref(), Some(INSTALL));
        assert_eq!(windows.alerts, ["Update In Progress"]);
    }

    #[test]
    fn without_an_install_a_check_opens_its_window_and_closes_it_on_the_answer() {
        let mut windows = Windows::default();
        let mut started = false;
        begin_check(false, &mut windows, || started = true);
        assert!(started);
        assert_eq!(windows.progress.as_deref(), Some(CHECK));
        assert!(end_check(false, &mut windows));
        assert_eq!(windows.progress, None);
        assert!(windows.alerts.is_empty());
    }
}

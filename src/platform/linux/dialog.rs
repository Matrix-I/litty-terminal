//! Modal alerts and the update progress window through zenity.

/// The `zenity` process of the progress window, while one is open.
static PROGRESS: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

/// Show a window with a moving bar that stays until `close_progress_dialog`.
/// Closing it by hand does not stop the work, as on macOS. Without `zenity`
/// the text is shown once as a desktop notification.
pub fn show_progress_dialog(title: &str, text: &str) {
    show_progress_with(&PROGRESS, zenity_bin(), title, text, crate::platform::process::show_notification);
}

pub fn close_progress_dialog() {
    close_progress_in(&PROGRESS);
}

/// `show_progress_dialog` with the slot, the tool and the notification
/// injected. A zenity that starts but cannot open a display shows nothing and
/// is not notified here; the result dialog reports the outcome later.
fn show_progress_with(
    slot: &std::sync::Mutex<Option<std::process::Child>>, bin: &str, title: &str, text: &str, notify: impl FnOnce(&str, &str),
) {
    close_progress_in(slot);
    let mut cmd = dialog_command(bin, progress_args(title, text));
    // The open pipe keeps the bar moving; when Litty exits it closes, and with
    // it the window (`--auto-close`).
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child),
        Err(e) => {
            eprintln!("litty: cannot start zenity: {e}");
            notify(title, text);
        }
    }
}

fn close_progress_in(slot: &std::sync::Mutex<Option<std::process::Child>>) {
    let child = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let Some(mut child) = child else { return };
    // It may have exited already, when the user closed the window; `wait` reaps it either way.
    if let Err(e) = child.kill().and_then(|()| child.wait()) {
        eprintln!("litty: cannot close the progress window: {e}");
    }
}

/// `--progress` has no `--no-markup`: its text is always read as Pango
/// markup, after C-style escapes. The ellipsis is spelled out in every locale.
fn progress_args(title: &str, text: &str) -> Vec<String> {
    let title = &title.replace('…', "...");
    let text = text.replace('…', "...").replace('\\', r"\\").replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    ["--progress", "--pulsate", "--auto-close", "--no-cancel", "--title", title, "--text", &text].into_iter().map(String::from).collect()
}

/// Returns the index of the chosen button. The first button is the default
/// action, the last one is Cancel, and any in between become extra buttons.
/// Closing the dialog, `Esc`, or a missing `zenity` all resolve to the last
/// button so a dismissal never triggers a side effect. When no dialog can be
/// shown, the title and text go to stderr and a desktop notification every
/// time: the caller asked a question the user never saw.
pub fn alert_choice(title: &str, text: &str, buttons: &[&str]) -> usize {
    alert_choice_with(zenity_bin(), title, text, buttons, report_no_dialog)
}

/// `alert_choice` with the dialog tool and the no-dialog report injected.
/// Its report always notifies: the caller asked a question the user never saw.
fn alert_choice_with(bin: &str, title: &str, text: &str, buttons: &[&str], notify: impl FnOnce(NoDialog)) -> usize {
    run_choice(bin, title, text, buttons).unwrap_or_else(|| {
        notify(NoDialog { title: title.to_string(), body: no_dialog_notice(text), always: true, error: None });
        buttons.len().saturating_sub(1)
    })
}

/// An alert that no dialog showed, as handed to the reporter.
#[derive(Debug, PartialEq)]
struct NoDialog {
    title: String,
    /// The alert text plus why no dialog appeared.
    body: String,
    /// Notify on every failure, not only the first one per title.
    always: bool,
    /// Why the dialog tool could not be started, if it could not.
    error: Option<String>,
}

/// Titles whose no-dialog notification was already shown by `alert`.
static NOTIFIED_TITLES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The message plus why it arrives as a notification instead of a dialog.
fn no_dialog_notice(text: &str) -> String {
    format!("{text}\n\nLitty could not show a dialog (zenity is missing or cannot open a window).")
}

/// Escapes control characters other than newline, so text from a remote
/// release note or a shell history file cannot drive the user's terminal.
fn escape_for_stderr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() && c != '\n' {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// True the first time `title` is seen, which records it. Keyed by title so
/// one failing alert cannot silence a different one.
fn first_for_title(seen: &std::sync::Mutex<Vec<String>>, title: &str) -> bool {
    // A poisoned lock only means another thread panicked mid-push; the list is still usable.
    let mut seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.iter().any(|t| t == title) {
        return false;
    }
    seen.push(title.to_string());
    true
}

/// Writes the alert to stderr every time and shows it as a desktop
/// notification as `report_no_dialog_with` decides.
fn report_no_dialog(report: NoDialog) {
    eprintln!("{}", stderr_report(&report));
    report_no_dialog_with(
        &NOTIFIED_TITLES,
        &report.title,
        &report.body,
        report.always,
        crate::platform::process::show_notification,
    );
}

/// The stderr line for `report`, control characters escaped.
fn stderr_report(report: &NoDialog) -> String {
    let mut line = format!("litty: {}: {}", escape_for_stderr(&report.title), escape_for_stderr(&report.body));
    if let Some(error) = &report.error {
        line.push_str(&format!(" (cannot start zenity: {})", escape_for_stderr(error)));
    }
    line
}

/// Calls `show` when `always` or the first time `title` is seen in `seen`,
/// so a repeating alert cannot flood the desktop while a different title is
/// still reported.
fn report_no_dialog_with(
    seen: &std::sync::Mutex<Vec<String>>, title: &str, body: &str, always: bool, show: impl FnOnce(&str, &str),
) {
    if always || first_for_title(seen, title) {
        show(title, body);
    }
}

/// `None` when the dialog tool cannot be started at all (not installed or
/// not executable) or ran without showing its dialog, so a caller can tell
/// that apart from a Cancel.
fn run_choice(bin: &str, title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    run_command(dialog_command(bin, zenity_args(title, text, buttons)), buttons)
}

/// A dialog command, its arguments fit for the user's locale, with stdout piped
/// and every inherited `ZENITY_*` and `DIALOG_*` variable removed: zenity reads
/// these for its exit codes, so an inherited `DIALOG_CANCEL=255` made a Cancel
/// read as "no dialog".
fn dialog_command(bin: &str, args: Vec<String>) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(crate::platform::zenity::args_for_locale(args, c""));
    cmd.stdout(std::process::Stdio::piped());
    for (key, _) in std::env::vars_os() {
        let bytes = key.as_encoded_bytes();
        if bytes.starts_with(b"ZENITY_") || bytes.starts_with(b"DIALOG_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

fn run_command(mut cmd: std::process::Command, buttons: &[&str]) -> Option<usize> {
    let out = cmd.output().ok()?;
    if !dialog_was_shown(out.status, &String::from_utf8_lossy(&out.stderr)) {
        return None;
    }
    Some(choice_index(out.status.success(), &String::from_utf8_lossy(&out.stdout), buttons))
}

/// zenity exits 1 both for Cancel and when GTK cannot open a display; only
/// GTK's message on stderr tells them apart ("cannot open display" in GTK 3,
/// "Failed to open display" in GTK 4). Any other exit code means no answer was
/// given. A signal counts as Cancel: the dialog may have been on screen.
fn dialog_was_shown(status: std::process::ExitStatus, stderr: &str) -> bool {
    match status.code() {
        Some(0) => true,
        Some(1) => !stderr.to_ascii_lowercase().contains("open display"),
        None => true,
        Some(_) => false,
    }
}

fn zenity_bin() -> &'static str {
    crate::platform::process::system_bin("zenity")
}

/// Ask with `button` and Cancel; `None` when no dialog can be shown.
pub fn confirm_if_available(title: &str, text: &str, button: &str) -> Option<bool> {
    run_choice(zenity_bin(), title, text, &[button, "Cancel"]).map(|i| i == 0)
}

fn zenity_args(title: &str, text: &str, buttons: &[&str]) -> Vec<String> {
    let mut args: Vec<String> =
        ["--question", "--title", title, "--text", text, "--no-markup"].into_iter().map(String::from).collect();
    if let Some(first) = buttons.first() {
        args.extend(["--ok-label".into(), first.to_string()]);
    }
    if buttons.len() > 1 {
        args.extend(["--cancel-label".into(), buttons[buttons.len() - 1].to_string()]);
    }
    if buttons.len() > 2 {
        for extra in &buttons[1..buttons.len() - 1] {
            args.extend(["--extra-button".into(), extra.to_string()]);
        }
    }
    args
}

/// zenity exits 0 for the OK button and 1 for everything else; an extra button
/// additionally prints its label on stdout.
fn choice_index(ok: bool, stdout: &str, buttons: &[&str]) -> usize {
    let cancel = buttons.len().saturating_sub(1);
    if ok {
        return 0;
    }
    let label = stdout.trim_end_matches(['\n', '\r']);
    if buttons.len() > 2
        && let Some(i) = buttons[1..cancel].iter().position(|b| *b == label)
    {
        return i + 1;
    }
    cancel
}

fn info_args(title: &str, text: &str) -> Vec<String> {
    ["--info", "--title", title, "--text", text, "--no-markup"].into_iter().map(String::from).collect()
}

/// Shows an informational dialog. When it cannot be shown, the title and
/// text go to stderr every time and to a desktop notification the first time
/// each title fails.
pub fn alert(title: &str, text: &str) {
    alert_with(zenity_bin(), title, text, report_no_dialog);
}

/// `alert` with the dialog tool and the no-dialog report injected. Its
/// report notifies once per title: an informational alert may repeat.
fn alert_with(bin: &str, title: &str, text: &str, notify: impl FnOnce(NoDialog)) {
    let error = match dialog_command(bin, info_args(title, text)).output() {
        Ok(out) if dialog_was_shown(out.status, &String::from_utf8_lossy(&out.stderr)) => return,
        Ok(_) => None,
        Err(e) => Some(e.to_string()),
    };
    notify(NoDialog { title: title.to_string(), body: no_dialog_notice(text), always: false, error });
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPDATE: [&str; 3] = ["Update Now", "View Release", "Cancel"];

    /// Removes a test fixture file when dropped.
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// An executable `/bin/sh` fixture named `litty-dialog-<name>-<pid>` next
    /// to the test binary (a `noexec` /tmp cannot stop it running). It touches
    /// the returned `.ran` marker first, then runs `body`. The guards remove
    /// both files.
    ///
    /// A child shell writes the file: had this process written it, a test
    /// thread forking at that moment could inherit the write descriptor and
    /// make the exec fail with ETXTBSY.
    fn script_fixture(name: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf, [Remove; 2]) {
        let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let path = dir.join(format!("litty-dialog-{name}-{}", std::process::id()));
        let marker = dir.join(format!("litty-dialog-{name}-{}.ran", std::process::id()));
        let guards = [Remove(path.clone()), Remove(marker.clone())];
        let script = format!("#!/bin/sh\n: > '{}'\n{body}", marker.display());
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh", &script])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "writing the fixture failed: {status}");
        (path, marker, guards)
    }

    /// Records every report a notify closure receives.
    type Calls = std::cell::RefCell<Vec<NoDialog>>;

    fn record(calls: &Calls) -> impl FnOnce(NoDialog) + '_ {
        |report| calls.borrow_mut().push(report)
    }

    /// The report `alert_choice_with` gives for title "T" and text "x".
    fn choice_report() -> NoDialog {
        NoDialog { title: "T".into(), body: no_dialog_notice("x"), always: true, error: None }
    }

    /// The report `alert_with` gives for title "T" and text "x".
    fn alert_report(error: Option<String>) -> NoDialog {
        NoDialog { title: "T".into(), body: no_dialog_notice("x"), always: false, error }
    }

    #[test]
    fn an_alert_choice_without_zenity_resolves_to_cancel_and_notifies() {
        let calls = Calls::default();
        assert_eq!(alert_choice_with("/nonexistent/zenity", "T", "x", &UPDATE, record(&calls)), 2);
        assert_eq!(*calls.borrow(), [choice_report()]);
    }

    #[test]
    fn an_alert_choice_that_cannot_open_a_display_notifies() {
        let (path, marker, _guards) =
            script_fixture("alert-nodisplay", "echo 'Gtk-WARNING **: Failed to open display' >&2\nexit 1\n");
        let calls = Calls::default();
        assert_eq!(alert_choice_with(path.to_str().unwrap(), "T", "x", &UPDATE, record(&calls)), 2);
        assert!(marker.exists(), "the dialog script must have run");
        assert_eq!(*calls.borrow(), [choice_report()]);
    }

    #[test]
    fn a_cancelled_alert_choice_does_not_notify() {
        let (path, marker, _guards) = script_fixture("alert-cancel", "exit 1\n");
        let calls = Calls::default();
        assert_eq!(alert_choice_with(path.to_str().unwrap(), "T", "x", &UPDATE, record(&calls)), 2);
        assert!(marker.exists(), "the dialog script must have run");
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
    }

    #[test]
    fn an_alert_notifies_only_when_it_cannot_be_shown() {
        let missing = Calls::default();
        alert_with("/nonexistent/zenity", "T", "x", record(&missing));
        let missing = missing.into_inner();
        assert_eq!(missing.len(), 1, "{missing:?}");
        let error = missing[0].error.clone();
        assert!(error.as_deref().is_some_and(|e| e.contains("No such file")), "{error:?}");
        assert_eq!(missing, [alert_report(error)]);

        let (path, marker, _guards) =
            script_fixture("alert-info-nodisplay", "echo 'Gtk-WARNING **: Failed to open display' >&2\nexit 1\n");
        let no_display = Calls::default();
        alert_with(path.to_str().unwrap(), "T", "x", record(&no_display));
        assert!(marker.exists(), "the dialog script must have run");
        assert_eq!(*no_display.borrow(), [alert_report(None)]);

        let (path, marker, _guards) = script_fixture("alert-ok", "exit 0\n");
        let shown = Calls::default();
        alert_with(path.to_str().unwrap(), "T", "x", record(&shown));
        assert!(marker.exists(), "the dialog script must have run");
        assert!(shown.borrow().is_empty(), "{:?}", shown.borrow());
    }

    #[test]
    fn a_report_that_always_notifies_shows_every_time() {
        let seen = std::sync::Mutex::new(Vec::new());
        let shown = std::cell::RefCell::new(Vec::new());
        for _ in 0..2 {
            report_no_dialog_with(&seen, "Update Available", "b", true, |t, b| shown.borrow_mut().push(format!("{t}|{b}")));
        }
        assert_eq!(*shown.borrow(), ["Update Available|b", "Update Available|b"]);
    }

    #[test]
    fn a_report_that_does_not_always_notify_shows_once_per_title() {
        let seen = std::sync::Mutex::new(Vec::new());
        let shown = std::cell::RefCell::new(Vec::new());
        for title in ["History", "History", "Update Check Failed"] {
            report_no_dialog_with(&seen, title, "b", false, |t, _| shown.borrow_mut().push(t.to_string()));
        }
        assert_eq!(*shown.borrow(), ["History", "Update Check Failed"]);
    }

    #[test]
    fn the_stderr_report_names_a_spawn_error_escaped() {
        let mut report = alert_report(None);
        report.title = "T\x1b".into();
        assert_eq!(stderr_report(&report), format!("litty: T\\u{{1b}}: {}", no_dialog_notice("x")));
        report.error = Some("No such file\x07".into());
        assert!(stderr_report(&report).ends_with(" (cannot start zenity: No such file\\u{7})"), "{}", stderr_report(&report));
    }

    #[test]
    fn the_no_dialog_notice_keeps_the_message_and_explains_why() {
        assert_eq!(
            no_dialog_notice("x"),
            "x\n\nLitty could not show a dialog (zenity is missing or cannot open a window)."
        );
    }

    #[test]
    fn control_characters_are_escaped_for_stderr_but_newlines_kept() {
        assert_eq!(escape_for_stderr("a\x1b]0;p\x07\nb"), "a\\u{1b}]0;p\\u{7}\nb");
    }

    #[test]
    fn each_title_is_notified_once_independently() {
        let seen = std::sync::Mutex::new(Vec::new());
        assert!(first_for_title(&seen, "History"));
        assert!(!first_for_title(&seen, "History"));
        // A history failure must not silence the update notice.
        assert!(first_for_title(&seen, "Update Check Failed"));
    }

    #[test]
    fn three_buttons_map_to_ok_extra_and_cancel() {
        let args = zenity_args("t", "x", &UPDATE);
        let tail = &args[6..];
        assert_eq!(
            tail,
            ["--ok-label", "Update Now", "--cancel-label", "Cancel", "--extra-button", "View Release"]
        );
    }

    #[test]
    fn markup_characters_in_text_reach_zenity_verbatim_with_markup_off() {
        // zenity parses --text as Pango markup; `<` or `&` would make it show its default text.
        let text = "if a < b && c > d";
        let args = zenity_args("t", text, &UPDATE);
        let at = args.iter().position(|a| a == "--text").unwrap();
        assert_eq!(args[at + 1], text);
        assert!(args.contains(&"--no-markup".to_string()), "{args:?}");
        let info = info_args("t", text);
        let at = info.iter().position(|a| a == "--text").unwrap();
        assert_eq!(info[at + 1], text);
        assert!(info.contains(&"--no-markup".to_string()), "{info:?}");
    }

    #[test]
    fn ok_extra_and_dismissal_resolve_to_distinct_indices() {
        assert_eq!(choice_index(true, "", &UPDATE), 0);
        assert_eq!(choice_index(false, "View Release\n", &UPDATE), 1);
        // Cancel button, Esc, window close and a missing zenity all land here.
        assert_eq!(choice_index(false, "", &UPDATE), 2);
    }

    #[test]
    fn two_button_dialog_dismissal_is_not_the_confirm_choice() {
        assert_eq!(choice_index(false, "", &["Install", "Cancel"]), 1);
        assert_eq!(choice_index(true, "", &["Install", "Cancel"]), 0);
    }

    #[test]
    fn a_two_button_choice_offers_no_extra_button_and_falls_back_to_cancel() {
        let buttons = ["View Release", "Cancel"];
        assert_eq!(zenity_args("t", "x", &buttons)[6..], ["--ok-label", "View Release", "--cancel-label", "Cancel"]);
        let calls = Calls::default();
        assert_eq!(alert_choice_with("/nonexistent/zenity", "T", "x", &buttons, record(&calls)), 1);
        assert_eq!(*calls.borrow(), [choice_report()]);
    }

    #[test]
    fn a_dialog_tool_that_cannot_start_is_reported_as_missing() {
        assert_eq!(run_choice("/nonexistent/zenity", "t", "x", &["Paste", "Cancel"]), None);
    }

    #[test]
    fn a_dialog_tool_that_runs_returns_the_choice() {
        assert_eq!(run_choice("/bin/true", "t", "x", &["Paste", "Cancel"]), Some(0));
        assert_eq!(run_choice("/bin/false", "t", "x", &["Paste", "Cancel"]), Some(1));
    }

    #[test]
    fn unknown_stdout_does_not_pick_a_button() {
        assert_eq!(choice_index(false, "Cancel", &UPDATE), 2);
        assert_eq!(choice_index(false, "Update Now", &UPDATE), 2);
    }

    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_display_failure_is_not_a_cancel() {
        let exit1 = std::process::ExitStatus::from_raw(1 << 8);
        assert!(!dialog_was_shown(exit1, "(zenity:1): Gtk-WARNING **: 23:12:38.021: Failed to open display\n"));
        assert!(!dialog_was_shown(exit1, "Gtk-WARNING **: cannot open display: :9\n"));
        // GTK prints accessibility-bus noise even when the dialog was shown and cancelled.
        assert!(dialog_was_shown(exit1, "Gtk-CRITICAL **: Unable to connect to the accessibility bus\n"));
        assert!(dialog_was_shown(exit1, ""));
        assert!(dialog_was_shown(std::process::ExitStatus::from_raw(0), ""));
    }

    #[test]
    fn unexpected_exit_codes_are_not_answers_but_a_kill_is_a_cancel() {
        assert!(!dialog_was_shown(std::process::ExitStatus::from_raw(255 << 8), ""));
        // Killing the dialog (pkill, xkill) is a dismissal, not a missing dialog.
        assert!(dialog_was_shown(std::process::ExitStatus::from_raw(libc::SIGKILL), ""));
    }

    #[test]
    fn a_dialog_tool_that_fails_to_open_is_reported_as_missing() {
        // The marker proves the script ran: an exec failure (e.g. ETXTBSY) must not pass the test.
        let (path, marker, _guards) =
            script_fixture("nodisplay", "echo 'Gtk-WARNING **: Failed to open display' >&2\nexit 1\n");
        assert_eq!(run_choice(path.to_str().unwrap(), "t", "x", &["Paste", "Cancel"]), None);
        assert!(marker.exists(), "the dialog script must have run");
        // The update dialog keeps resolving a failure to its last button.
        assert_eq!(run_choice(path.to_str().unwrap(), "t", "x", &UPDATE).unwrap_or(UPDATE.len() - 1), 2);
    }

    /// Child of `inherited_dialog_exit_code_variables_do_not_reach_zenity`:
    /// runs with `DIALOG_CANCEL` and `ZENITY_CANCEL` set to 255.
    #[test]
    #[ignore = "run in a child process by inherited_dialog_exit_code_variables_do_not_reach_zenity"]
    fn inherited_dialog_env_child() {
        let Some(path) = std::env::var_os("LITTY_DIALOG_FIXTURE") else { return };
        assert!(std::env::var_os("DIALOG_CANCEL").is_some(), "the variable must be inherited");
        assert_eq!(run_choice(path.to_str().unwrap(), "t", "x", &["Paste", "Cancel"]), Some(1));
    }

    #[test]
    fn inherited_dialog_exit_code_variables_do_not_reach_zenity() {
        // Exits like zenity's Cancel unless an inherited variable remaps it.
        let (path, marker, _guards) =
            script_fixture("inherited-env", "exit \"${DIALOG_CANCEL:-${ZENITY_CANCEL:-1}}\"\n");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::linux::dialog::tests::inherited_dialog_env_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("LITTY_DIALOG_FIXTURE", &path)
            .env("DIALOG_CANCEL", "255")
            .env("ZENITY_CANCEL", "255")
            .status()
            .unwrap();
        assert!(status.success(), "child failed: {status}");
        assert!(marker.exists(), "the dialog script must have run");
    }

    /// Child of `every_dialog_command_fits_the_locale`: runs with `LC_ALL=C`.
    #[test]
    #[ignore = "run in a child process by every_dialog_command_fits_the_locale"]
    fn dialog_locale_child() {
        assert_eq!(std::env::var("LC_ALL").as_deref(), Ok("C"), "the variable must be inherited");
        let cmd = dialog_command("zenity", vec!["a\u{2026}".into()]);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["a..."]);
    }

    #[test]
    fn every_dialog_command_fits_the_locale() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "platform::linux::dialog::tests::dialog_locale_child", "--ignored", "--test-threads=1"])
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn progress_text_is_escaped_for_zenitys_markup() {
        let args = progress_args("Updating…", r"a < b & c > d \n…");
        assert_eq!(
            args,
            ["--progress", "--pulsate", "--auto-close", "--no-cancel", "--title", "Updating...", "--text", r"a &lt; b &amp; c &gt; d \\n..."]
        );
    }

    #[test]
    fn closing_the_progress_window_ends_and_reaps_its_process() {
        let (path, _marker, _guards) = script_fixture("progress", "exec sleep 1000\n");
        let slot = std::sync::Mutex::new(None);
        show_progress_with(&slot, path.to_str().unwrap(), "T", "x", |_, _| panic!("zenity was there"));
        let pid = slot.lock().unwrap().as_ref().expect("a running window").id() as libc::pid_t;
        close_progress_in(&slot);
        assert!(slot.lock().unwrap().is_none());
        // SAFETY: signal 0 only asks whether the process, zombie or not, exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "process {pid} is gone and reaped");
        close_progress_in(&slot);
    }

    #[test]
    fn the_progress_windows_input_stays_open_until_litty_lets_go() {
        // Like zenity, the fixture reads its input and ends only at its end.
        let (path, _marker, _guards) = script_fixture("progress-stdin", "exec cat > /dev/null\n");
        let slot = std::sync::Mutex::new(None);
        show_progress_with(&slot, path.to_str().unwrap(), "T", "x", |_, _| panic!("zenity was there"));
        let mut child = slot.lock().unwrap().take().expect("a running window");
        let input = child.stdin.take().expect("Litty holds the window's input open");
        assert!(child.try_wait().unwrap().is_none(), "the window is still open");
        // What Litty's exit does to the pipe.
        drop(input);
        let status = child.wait().unwrap();
        assert!(status.success(), "{status}");
    }

    #[test]
    fn a_second_progress_window_replaces_the_first() {
        let (path, _marker, _guards) = script_fixture("progress-twice", "exec sleep 1000\n");
        let slot = std::sync::Mutex::new(None);
        let show = || show_progress_with(&slot, path.to_str().unwrap(), "T", "x", |_, _| panic!("zenity was there"));
        show();
        let first = slot.lock().unwrap().as_ref().unwrap().id();
        show();
        let second = slot.lock().unwrap().as_ref().unwrap().id();
        assert_ne!(first, second);
        // SAFETY: as above.
        assert_eq!(unsafe { libc::kill(first as libc::pid_t, 0) }, -1, "the first window is gone");
        close_progress_in(&slot);
    }

    #[test]
    fn progress_without_zenity_is_a_notification() {
        let slot = std::sync::Mutex::new(None);
        let shown = std::cell::RefCell::new(Vec::new());
        show_progress_with(&slot, "/nonexistent/zenity", "Updating Litty…", "Downloading", |t, x| {
            shown.borrow_mut().push((t.to_string(), x.to_string()));
        });
        assert_eq!(*shown.borrow(), [("Updating Litty…".to_string(), "Downloading".to_string())]);
        assert!(slot.lock().unwrap().is_none());
    }
}

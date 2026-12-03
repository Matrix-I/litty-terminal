//! Modal alerts through `zenity`; the update progress window has no Linux twin.

pub fn show_progress_dialog(_title: &str, _text: &str) {}

pub fn close_progress_dialog() {}

/// Returns the index of the chosen button. The first button is the default
/// action, the last one is Cancel, and any in between become extra buttons.
/// Closing the dialog, `Esc`, or a missing `zenity` all resolve to the last
/// button so a dismissal never triggers a side effect.
pub fn alert_choice(title: &str, text: &str, buttons: &[&str]) -> usize {
    run_choice(zenity_bin(), title, text, buttons).unwrap_or(buttons.len().saturating_sub(1))
}

/// `None` when the dialog tool cannot be started at all (not installed or
/// not executable) or ran without showing its dialog, so a caller can tell
/// that apart from a Cancel.
fn run_choice(bin: &str, title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    run_command(dialog_command(bin, zenity_args(title, text, buttons)), buttons)
}

/// A dialog command with stdout piped and every inherited `ZENITY_*` and
/// `DIALOG_*` variable removed: zenity reads these for its exit codes, so an
/// inherited `DIALOG_CANCEL=255` made a Cancel read as "no dialog".
fn dialog_command(bin: &str, args: Vec<String>) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args);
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

pub fn alert(title: &str, text: &str) {
    let _ = dialog_command(zenity_bin(), info_args(title, text)).status();
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPDATE: [&str; 3] = ["Update Now", "View Release", "Cancel"];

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
        use std::os::unix::fs::PermissionsExt;
        // Next to the test binary: a `noexec` /tmp cannot stop it running.
        let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let path = dir.join(format!("litty-dialog-nodisplay-{}", std::process::id()));
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let marker = dir.join(format!("litty-dialog-nodisplay-{}.ran", std::process::id()));
        let _remove_marker = Remove(marker.clone());
        // The marker proves the script ran: an exec failure (e.g. ETXTBSY) must not pass the test.
        std::fs::write(
            &path,
            format!("#!/bin/sh\n: > '{}'\necho 'Gtk-WARNING **: Failed to open display' >&2\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _remove = Remove(path.clone());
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
        use std::os::unix::fs::PermissionsExt;
        // Next to the test binary: a `noexec` /tmp cannot stop it running.
        let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let path = dir.join(format!("litty-dialog-inherited-env-{}", std::process::id()));
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let marker = dir.join(format!("litty-dialog-inherited-env-{}.ran", std::process::id()));
        let _remove_marker = Remove(marker.clone());
        // Exits like zenity's Cancel unless an inherited variable remaps it.
        std::fs::write(
            &path,
            format!("#!/bin/sh\n: > '{}'\nexit \"${{DIALOG_CANCEL:-${{ZENITY_CANCEL:-1}}}}\"\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _remove = Remove(path.clone());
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
}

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
/// not executable), so a caller can tell that apart from a Cancel.
fn run_choice(bin: &str, title: &str, text: &str, buttons: &[&str]) -> Option<usize> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(zenity_args(title, text, buttons));
    cmd.stdout(std::process::Stdio::piped());
    let out = cmd.output().ok()?;
    Some(choice_index(out.status.success(), &String::from_utf8_lossy(&out.stdout), buttons))
}

fn zenity_bin() -> &'static str {
    crate::platform::process::system_bin("zenity")
}

/// Like `confirm`, but `None` when no dialog can be shown.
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

#[allow(dead_code)] // Only macOS calls confirm (tabs.rs); the Linux twin keeps the API symmetric.
pub fn confirm(title: &str, text: &str, button: &str) -> bool {
    alert_choice(title, text, &[button, "Cancel"]) == 0
}

fn info_args(title: &str, text: &str) -> Vec<String> {
    ["--info", "--title", title, "--text", text, "--no-markup"].into_iter().map(String::from).collect()
}

pub fn alert(title: &str, text: &str) {
    let _ = std::process::Command::new(zenity_bin())
        .args(info_args(title, text))
        .status();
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
}

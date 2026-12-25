//! The box that lists the config lines Litty skipped, or says why a tab, split
//! or window did not open: someone who starts it from the Dock never sees stderr.

use crate::input::KeyInput;
use crate::platform::gui::Ime;

/// Problems listed before the rest is only counted.
const MAX_LISTED: usize = 5;

/// The box of one window. Its lines are built when it opens, so drawing it
/// allocates nothing.
#[derive(Default)]
pub(super) struct ConfigNotice {
    lines: Vec<String>,
    /// A frame showed the box. Until then no key closes it.
    drawn: bool,
}

impl ConfigNotice {
    /// Open the box with `problems`; none leave it closed.
    pub(super) fn show(&mut self, problems: &[String]) {
        self.lines = lines_for(problems);
        self.drawn = false;
    }

    /// Open the box with one failure: what did not work, and why.
    pub(super) fn show_failure(&mut self, title: &str, reason: &str) {
        self.lines = vec![title.into(), printable(reason), CLOSE_HINT.into()];
        self.drawn = false;
    }

    /// Title, problems and closing hint; empty when the box is closed.
    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }

    pub(super) fn mark_drawn(&mut self) {
        self.drawn = !self.lines.is_empty();
    }

    /// The user typed. True when that closed the box, so the window must be
    /// redrawn.
    pub(super) fn close_on_typing(&mut self) -> bool {
        self.drawn && self.clear()
    }

    /// Close the box. True when it was open.
    pub(super) fn clear(&mut self) -> bool {
        self.drawn = false;
        let open = !self.lines.is_empty();
        self.lines = Vec::new();
        open
    }
}

const CLOSE_HINT: &str = "Press any key to close";

/// `text` without the control characters it may hold.
fn printable(text: &str) -> String {
    text.replace(char::is_control, "\u{fffd}")
}

fn lines_for(problems: &[String]) -> Vec<String> {
    if problems.is_empty() {
        return Vec::new();
    }
    let plural = if problems.len() == 1 { "" } else { "s" };
    let mut lines = vec![format!("{} config problem{plural}", problems.len())];
    // A problem quotes the config line, which may hold anything.
    lines.extend(problems.iter().take(MAX_LISTED).map(|p| printable(p)));
    if problems.len() > MAX_LISTED {
        lines.push(format!("… and {} more", problems.len() - MAX_LISTED));
    }
    lines.push(CLOSE_HINT.into());
    lines
}

/// The problems shown last in any window, so that a new window or a reload
/// does not show the same ones again.
#[derive(Default)]
pub(super) struct ShownProblems(Vec<String>);

impl ShownProblems {
    /// Whether `problems` differ from the last ones, which they replace.
    pub(super) fn changed(&mut self, problems: &[String]) -> bool {
        if self.0 == problems {
            return false;
        }
        self.0 = problems.to_vec();
        true
    }
}

/// Which window shows the box, given which ones have the focus: the last
/// focused one, else the newest.
pub(super) fn window_to_show(focused: &[bool]) -> Option<usize> {
    focused.iter().rposition(|&f| f).or(focused.len().checked_sub(1))
}

/// Whether a key event is typing: not a release, a modifier on its own, or
/// the repeat of a key held since before the box opened.
pub(super) fn is_typing(event: &KeyInput) -> bool {
    event.pressed && !event.repeat && !crate::keymap::is_modifier_key(&event.logical)
}

/// Whether an input method event is typing, as opposed to a state change.
pub(super) fn types_text(ime: &Ime) -> bool {
    match ime {
        Ime::Preedit(text) => !text.is_empty(),
        Ime::Commit(_) | Ime::Accept => true,
        Ime::Enabled | Ime::Disabled => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Key, KeyLocation, NamedKey, PhysicalKey};

    fn problems(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("line {i}: bogus: unknown option")).collect()
    }

    #[test]
    fn the_box_lists_the_first_problems_and_counts_the_rest() {
        let mut notice = ConfigNotice::default();
        notice.show(&problems(1));
        assert_eq!(notice.lines(), ["1 config problem", "line 1: bogus: unknown option", "Press any key to close"]);
        notice.show(&problems(5));
        assert_eq!(notice.lines().len(), 7, "five fit without a count: {:?}", notice.lines());
        notice.show(&problems(7));
        assert_eq!(notice.lines()[0], "7 config problems");
        assert_eq!(notice.lines()[5], "line 5: bogus: unknown option");
        assert_eq!(notice.lines()[6..], ["… and 2 more", "Press any key to close"]);
    }

    #[test]
    fn a_failure_is_shown_with_its_reason_and_closed_like_problems() {
        let mut notice = ConfigNotice::default();
        notice.show_failure("Could not open a tab", "Too many\nopen files");
        assert_eq!(notice.lines(), ["Could not open a tab", "Too many\u{fffd}open files", "Press any key to close"]);
        assert!(!notice.close_on_typing(), "not drawn yet");
        notice.mark_drawn();
        assert!(notice.close_on_typing());
    }

    #[test]
    fn control_characters_of_a_config_line_are_not_drawn() {
        let mut notice = ConfigNotice::default();
        notice.show(&["line 1: got `a\u{1b}[31mb\tc`".to_string()]);
        assert_eq!(notice.lines()[1], "line 1: got `a\u{fffd}[31mb\u{fffd}c`");
    }

    #[test]
    fn a_key_closes_the_box_only_once_it_was_drawn() {
        let mut notice = ConfigNotice::default();
        assert!(!notice.close_on_typing(), "nothing to close");
        notice.show(&problems(1));
        assert!(!notice.close_on_typing(), "not drawn yet");
        assert_eq!(notice.lines().len(), 3);
        notice.mark_drawn();
        assert!(notice.close_on_typing());
        assert!(notice.lines().is_empty());
        assert!(!notice.close_on_typing(), "already closed");
    }

    #[test]
    fn new_problems_need_to_be_drawn_again_before_a_key_closes_them() {
        let mut notice = ConfigNotice::default();
        notice.show(&problems(1));
        notice.mark_drawn();
        notice.show(&problems(2));
        assert!(!notice.close_on_typing());
    }

    #[test]
    fn no_problems_leave_no_box() {
        let mut notice = ConfigNotice::default();
        assert!(!notice.clear());
        notice.show(&problems(1));
        assert!(notice.clear(), "there was a box to remove");
        notice.show(&[]);
        assert!(notice.lines().is_empty());
    }

    #[test]
    fn a_set_of_problems_is_shown_once_until_it_changes() {
        let mut shown = ShownProblems::default();
        assert!(!shown.changed(&[]), "a clean config at start");
        assert!(shown.changed(&problems(1)));
        assert!(!shown.changed(&problems(1)), "another window, or a reload");
        assert!(shown.changed(&problems(2)));
        assert!(shown.changed(&[]), "fixed: the box goes away");
        assert!(shown.changed(&problems(2)), "broken again");
    }

    #[test]
    fn only_a_fresh_press_of_a_key_counts_as_typing() {
        let key = |logical: Key, pressed, repeat| KeyInput {
            unshifted: logical.clone(),
            logical,
            physical: PhysicalKey::Unidentified(0),
            location: KeyLocation::Standard,
            text: None,
            pressed,
            repeat,
            composed: false,
            layout_c: None,
        };
        let comma = || Key::Character(",".into());
        assert!(is_typing(&key(comma(), true, false)));
        assert!(!is_typing(&key(comma(), false, false)), "released");
        assert!(!is_typing(&key(comma(), true, true)), "the reload shortcut still held must not close what it opened");
        assert!(!is_typing(&key(Key::Named(NamedKey::Super), true, false)), "a modifier on its own");
    }

    #[test]
    fn composed_input_counts_as_typing() {
        assert!(types_text(&Ime::Preedit("a".into())));
        assert!(types_text(&Ime::Commit("á".into())));
        assert!(types_text(&Ime::Accept));
        assert!(!types_text(&Ime::Preedit(String::new())), "sent when the input method resets");
        assert!(!types_text(&Ime::Enabled) && !types_text(&Ime::Disabled), "sent on a focus change");
    }

    #[test]
    fn the_last_focused_window_shows_the_box() {
        assert_eq!(window_to_show(&[false, true, false]), Some(1));
        assert_eq!(window_to_show(&[true, true]), Some(1), "a new window opens focused, at the end");
        assert_eq!(window_to_show(&[false, false]), Some(1), "Litty is in the background");
        assert_eq!(window_to_show(&[]), None);
    }
}

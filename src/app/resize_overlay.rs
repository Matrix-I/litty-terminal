//! The `cols × rows` labels shown in the panes a user resize changed (split
//! divider keys, window edge), hidden once the resizing pauses.

use std::time::{Duration, Instant};

/// How long the labels stay after the last resize (Ghostty's default
/// `resize-overlay-duration`).
pub(super) const SHOW_FOR: Duration = Duration::from_millis(750);

/// Panes labelled with their size, and when the labels go away.
#[derive(Default)]
pub(super) struct ResizeOverlay {
    due: Option<Instant>,
    /// Each pane once; bounded by the panes of a window. Cleared, not freed, on hide.
    panes: Vec<u64>,
}

impl ResizeOverlay {
    /// Pane `pane` changed size in a user resize: label it and restart the timer.
    pub(super) fn resized(&mut self, pane: u64, now: Instant) {
        if !self.panes.contains(&pane) {
            self.panes.push(pane);
        }
        self.due = Some(now + SHOW_FOR);
    }

    /// The panes to label this frame.
    pub(super) fn panes(&self) -> &[u64] {
        &self.panes
    }

    /// When the event loop must wake to hide the labels, if any are shown.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Hide the labels once `SHOW_FOR` has passed since the last resize.
    /// True when this call hid them, so the window must be redrawn.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if !self.due.is_some_and(|due| now >= due) {
            return false;
        }
        self.due = None;
        self.panes.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ResizeOverlay, SHOW_FOR};
    use std::time::{Duration, Instant};

    #[test]
    fn nothing_is_shown_before_a_resize() {
        let mut overlay = ResizeOverlay::default();
        assert!(overlay.panes().is_empty());
        assert_eq!(overlay.deadline(), None);
        assert!(!overlay.take_due(Instant::now()));
    }

    #[test]
    fn a_resized_pane_is_labelled_until_the_pause_ends() {
        let t0 = Instant::now();
        let mut overlay = ResizeOverlay::default();
        overlay.resized(4, t0);
        assert_eq!(overlay.panes(), [4]);
        assert_eq!(overlay.deadline(), Some(t0 + SHOW_FOR));
        assert_eq!(SHOW_FOR, Duration::from_millis(750));
        assert!(!overlay.take_due(t0 + SHOW_FOR - Duration::from_millis(1)), "still shown just before");
        assert_eq!(overlay.panes(), [4]);
        assert!(overlay.take_due(t0 + SHOW_FOR), "hidden at the deadline");
        assert!(overlay.panes().is_empty());
        assert_eq!(overlay.deadline(), None, "no wakeup left: the loop goes back to Wait");
        assert!(!overlay.take_due(t0 + SHOW_FOR * 2), "hides once");
    }

    #[test]
    fn a_burst_keeps_every_label_until_the_last_resize_settles() {
        let t0 = Instant::now();
        let mut overlay = ResizeOverlay::default();
        overlay.resized(1, t0);
        overlay.resized(2, t0 + Duration::from_millis(500));
        overlay.resized(1, t0 + Duration::from_millis(600));
        assert_eq!(overlay.panes(), [1, 2], "each pane once");
        assert!(!overlay.take_due(t0 + SHOW_FOR), "the deadline moved with the last resize");
        assert!(overlay.take_due(t0 + Duration::from_millis(600) + SHOW_FOR));
        assert!(overlay.panes().is_empty(), "the whole burst hides together");
    }
}

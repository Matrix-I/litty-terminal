//! Give freed heap back after a lot of image data was dropped. mimalloc purges
//! freed pages (after 1 s) only from a later allocator call, which an idle
//! process never makes, so the pixels of deleted images stayed in the
//! footprint.

use std::time::{Duration, Instant};

/// Dropped image bytes that are worth one wake-up: a release gives back about
/// what was dropped (measured from 4 to 70 MB), and this is a third of the
/// 50 MB idle budget.
pub(super) const LARGE_DROP: usize = 16 << 20;

/// Quiet time after the last drop: a program that keeps replacing images (a
/// video) puts the release off until it stops.
pub(super) const QUIET: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct ImageRelease {
    /// Image bytes dropped since the last release.
    dropped: usize,
    due: Option<Instant>,
}

impl ImageRelease {
    /// `bytes` of image data were just dropped (0: none were).
    pub(super) fn dropped(&mut self, bytes: usize, now: Instant) {
        if bytes == 0 {
            return;
        }
        self.dropped = self.dropped.saturating_add(bytes);
        // Once pending, the count stays large: every drop restarts the wait.
        if self.dropped >= LARGE_DROP {
            self.due = Some(now + QUIET);
        }
    }

    /// When the event loop must wake to release, if a release is pending.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// True once, when a large drop has been followed by [`QUIET`] without
    /// another.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if !self.due.is_some_and(|due| now >= due) {
            return false;
        }
        *self = ImageRelease::default();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_deadline_without_a_large_drop() {
        let mut r = ImageRelease::default();
        let t0 = Instant::now();
        r.dropped(0, t0);
        r.dropped(LARGE_DROP - 1, t0);
        r.dropped(0, t0 + QUIET);
        assert_eq!(r.deadline(), None);
        assert!(!r.take_due(t0 + QUIET * 10));
    }

    #[test]
    fn a_large_drop_releases_once_after_the_quiet_time() {
        let mut r = ImageRelease::default();
        let t0 = Instant::now();
        r.dropped(LARGE_DROP, t0);
        assert_eq!(r.deadline(), Some(t0 + QUIET));
        assert!(!r.take_due(t0 + QUIET - Duration::from_millis(1)));
        assert!(r.take_due(t0 + QUIET));
        assert_eq!(r.deadline(), None);
        assert!(!r.take_due(t0 + QUIET * 2));
        // The next one starts from nothing.
        r.dropped(1, t0 + QUIET * 2);
        assert_eq!(r.deadline(), None);
    }

    #[test]
    fn any_later_drop_puts_a_pending_release_off() {
        let mut r = ImageRelease::default();
        let t0 = Instant::now();
        r.dropped(LARGE_DROP, t0);
        r.dropped(1, t0 + QUIET / 2);
        assert!(!r.take_due(t0 + QUIET));
        // An iteration that dropped nothing does not.
        r.dropped(0, t0 + QUIET);
        assert_eq!(r.deadline(), Some(t0 + QUIET / 2 + QUIET));
        assert!(r.take_due(t0 + QUIET / 2 + QUIET));
    }

    #[test]
    fn small_drops_add_up_to_a_large_one() {
        let mut r = ImageRelease::default();
        let t0 = Instant::now();
        r.dropped(LARGE_DROP / 2, t0);
        assert_eq!(r.deadline(), None);
        r.dropped(LARGE_DROP / 2, t0 + QUIET);
        assert_eq!(r.deadline(), Some(t0 + QUIET * 2));
    }
}

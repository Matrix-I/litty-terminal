//! Interactive state of the history search popup (`Ctrl+R`): open / closed, query
//! edits, selection and scrolling. Loading, matching and deleting history lives
//! in `terminal::history`; the renderer only sees a borrowed [`HistoryView`].

use crate::render::HistoryView;
use crate::terminal::history::{DeletionNotice, HistoryStore, MatchResult, SortMode};
use std::time::{Duration, Instant};
#[cfg(not(test))]
use crate::platform::alert;

/// How long quitting waits for pending history deletions.
pub(super) const DELETION_EXIT_WAIT: Duration = Duration::from_secs(1);

/// What quitting says of a deletion with no result by then. Never names the
/// command: it may be a password.
const UNFINISHED_DELETION: &str = "A history deletion had not finished when Litty quit. The command may still be in your shell history file.";

#[cfg(test)]
thread_local! {
    static SHOWN_ALERTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Test builds record an alert instead of opening a dialog on the desktop of
/// whoever runs them.
#[cfg(test)]
fn alert(_title: &str, text: &str) {
    SHOWN_ALERTS.with_borrow_mut(|shown| shown.push(text.to_owned()));
}

/// The text of each alert this thread would have shown since the last call.
#[cfg(test)]
pub(super) fn take_alerts_for_test() -> Vec<String> {
    SHOWN_ALERTS.take()
}

/// The text `key` types into the query: a character key or Space without
/// Ctrl, Cmd or Alt.
pub(super) fn typed_text(key: &crate::input::Key, m: crate::keymap::Mods) -> Option<&str> {
    use crate::input::{Key, NamedKey};
    if m.ctrl || m.sup || m.alt {
        return None;
    }
    match key {
        Key::Named(NamedKey::Space) => Some(" "),
        Key::Character(ch) => Some(ch),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct HistorySearch {
    pub(super) is_open: bool,
    pub(super) query: String,
    pub(super) selected: usize,
    pub(super) scroll_offset: usize,
    sort_mode: SortMode,
    pub(super) filtered: Vec<MatchResult>,
    store: HistoryStore,
    /// What deletions left behind.
    notice: Option<DeletionNotice>,
    /// A frame has shown `notice`. Until then no key dismisses it.
    notice_drawn: bool,
    /// A reload changed the open list and no frame has shown it yet. Until then
    /// a click selects nothing: the user cannot know what is under the pointer.
    list_undrawn: bool,
    /// Nor has a frame shown what is selected since that reload: the inspector
    /// can cover it. Until then nothing is run, inserted or deleted.
    selection_unseen: bool,
    /// The command the last click selected; a quick second click on it runs it.
    clicked: Option<String>,
}

impl HistorySearch {
    pub(super) fn new(waker: crate::Waker) -> Self {
        let mut store = HistoryStore::new();
        if store.set_wake(std::sync::Arc::new(move || waker.wake())).is_err() {
            alert("History unavailable", "Unable to start the history worker.");
        }
        Self::with_store(store)
    }

    fn show_alerts(&mut self) {
        while let Some((title, text)) = self.next_alert() {
            alert(title, text);
        }
    }

    /// The next modal alert `(title, text)`. A deletion notice needs one only when
    /// the popup is closed; an open popup shows it itself.
    fn next_alert(&mut self) -> Option<(&'static str, &'static str)> {
        if let Some(error) = self.store.take_error() {
            return Some(("History operation failed", error));
        }
        let notice = self.store.take_notice()?;
        if !self.is_open {
            return Some(("History deletion", notice.text()));
        }
        let merged = DeletionNotice::merge(self.notice, Some(notice));
        if merged != self.notice {
            self.notice = merged;
            self.notice_drawn = false;
        }
        None
    }

    /// A frame has shown the popup's notice.
    pub(super) fn mark_notice_drawn(&mut self) {
        self.notice_drawn = self.notice.is_some();
    }

    /// Drop the notice if it was seen.
    pub(super) fn dismiss_notice(&mut self) {
        if std::mem::take(&mut self.notice_drawn) {
            self.notice = None;
        }
    }

    /// Take what the worker has sent. `visible_rows` is what the popup shows now.
    pub(super) fn poll(&mut self, visible_rows: usize) {
        if let Some(replaced) = self.store.poll()
            && self.is_open {
                let selected = self.filtered.get(self.selected).and_then(|m| replaced.get(m.item_index));
                self.refilter();
                self.reselect(selected.map(String::as_str), visible_rows);
                self.list_undrawn = true;
                self.selection_unseen = true;
            }
        self.show_alerts();
    }

    /// Select `command` where the new list has it, else what took its place.
    fn reselect(&mut self, command: Option<&str>, visible_rows: usize) {
        if let Some(command) = command
            && let Some(at) = self.filtered.iter().position(|m| self.store.items.get(m.item_index).is_some_and(|c| c == command)) {
                self.selected = at;
            }
        self.scroll_to_selected(visible_rows);
    }

    /// A frame has shown the popup, and the selected command if `selection_seen`.
    pub(super) fn mark_list_drawn(&mut self, selection_seen: bool) {
        self.list_undrawn = false;
        self.selection_unseen &= !selection_seen;
    }

    pub(super) fn with_store(store: HistoryStore) -> Self {
        Self {
            is_open: false,
            query: String::new(),
            selected: 0,
            scroll_offset: 0,
            sort_mode: SortMode::Relevance,
            filtered: Vec::new(),
            store,
            notice: None,
            notice_drawn: false,
            list_undrawn: false,
            selection_unseen: false,
            clicked: None,
        }
    }

    /// What the renderer draws.
    pub(super) fn view(&self) -> HistoryView<'_> {
        HistoryView {
            is_open: self.is_open,
            query: &self.query,
            selected: self.selected,
            scroll_offset: self.scroll_offset,
            sort_mode: self.sort_mode,
            items: &self.store.items,
            filtered: &self.filtered,
            notice: self.notice.map(DeletionNotice::text),
        }
    }

    /// Open or reopen the history search popup.
    ///
    /// If `initial_query` is provided (e.g. from the current shell prompt buffer),
    /// the search query is pre-populated and filtered immediately, matching fzf's `--query`.
    pub(super) fn open(&mut self, initial_query: Option<&str>) {
        self.store.reload_if_changed();
        self.show_alerts();
        self.dismiss_notice();
        self.is_open = true;
        self.query = initial_query.unwrap_or("").trim().to_string();
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter();
    }

    /// Close the history search popup. A notice it had no frame to show becomes
    /// an alert at the next poll.
    pub(super) fn close(&mut self) {
        self.is_open = false;
        self.query.clear();
        self.filtered = Vec::new();
        self.list_undrawn = false;
        self.selection_unseen = false;
        self.clicked = None;
        self.dismiss_notice();
        if let Some(notice) = self.notice.take() {
            self.store.return_notice(notice);
        }
    }

    /// Toggle visibility of the history search popup.
    #[allow(dead_code)]
    pub(super) fn toggle(&mut self) {
        if self.is_open {
            self.close();
        } else {
            self.open(None);
        }
    }

    /// Toggle sorting between Relevance (score) and Recency (chronological).
    pub(super) fn toggle_sort(&mut self) {
        self.sort_mode = match self.sort_mode {
            SortMode::Relevance => SortMode::Recency,
            SortMode::Recency => SortMode::Relevance,
        };
        self.refilter();
    }

    /// Record a newly executed command from the active shell session.
    pub(super) fn add_session_command(&mut self, cmd: &str) {
        self.store.add_session_command(cmd);
    }

    /// Close the popup and return the selected command, to run or insert it.
    /// Does nothing while a reload has selected what the user has not seen.
    pub(super) fn accept(&mut self) -> Option<String> {
        if self.selection_unseen {
            return None;
        }
        let command = self.selected_command().map(str::to_string);
        self.close();
        command
    }

    /// Select the result a click hit, unless the user has not seen it there.
    /// The second of two clicks, `quick` after the first, closes the popup and
    /// returns the command to run if both hit the same one: a reload in between
    /// can put another command under the pointer.
    pub(super) fn click(&mut self, index: usize, quick: bool) -> Option<String> {
        let first = self.clicked.take();
        if self.list_undrawn {
            return None;
        }
        self.selected = index;
        if quick && first.is_some() && first.as_deref() == self.selected_command() {
            return self.accept();
        }
        self.clicked = self.selected_command().map(str::to_string);
        None
    }

    /// Delete the currently selected command from memory and disk history.
    /// Does nothing while a reload has selected what the user has not seen.
    pub(super) fn delete_selected(&mut self) -> Option<String> {
        let removed = self.take_selected(HistoryStore::remove);
        self.show_alerts();
        removed
    }

    /// `delete_selected` for a key repeat: it does nothing, and says nothing, while
    /// too many deletions are pending.
    pub(super) fn delete_selected_while_held(&mut self) -> Option<String> {
        let removed = self.take_selected(HistoryStore::remove_while_held);
        self.show_alerts();
        removed
    }

    /// Delete the selected command with `remove`, without showing alerts.
    fn take_selected(&mut self, remove: fn(&mut HistoryStore, usize) -> Option<String>) -> Option<String> {
        if self.selection_unseen {
            return None;
        }
        let removed = remove(&mut self.store, self.filtered.get(self.selected)?.item_index)?;
        self.refilter();
        Some(removed)
    }

    /// Append a character to the search query and update results.
    pub(super) fn append_char(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        self.query.push(c);
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter();
    }

    /// Append committed text (paste, IME): only its first line, without control characters.
    pub(super) fn append_str(&mut self, text: &str) {
        self.dismiss_notice();
        self.query.extend(text.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()));
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter();
    }

    /// Type `key` into the query when it is text (see `typed_text`).
    pub(super) fn type_key(&mut self, key: &crate::input::Key, m: crate::keymap::Mods) {
        if let Some(text) = typed_text(key, m) {
            text.chars().for_each(|c| self.append_char(c));
        }
    }

    /// Remove the last character of the search query.
    pub(super) fn backspace(&mut self) {
        if self.query.pop().is_some() {
            self.selected = 0;
            self.scroll_offset = 0;
            self.refilter();
        }
    }

    /// Clear the entire search query.
    pub(super) fn clear_query(&mut self) {
        if !self.query.is_empty() {
            self.query.clear();
            self.selected = 0;
            self.scroll_offset = 0;
            self.refilter();
        }
    }

    /// Select the next matching result item.
    pub(super) fn select_next(&mut self, visible_rows: usize) {
        if self.filtered.is_empty() {
            return;
        }
        if self.selected + 1 < self.filtered.len() {
            self.selected += 1;
            if visible_rows > 0 && self.selected >= self.scroll_offset + visible_rows {
                self.scroll_offset = self.selected + 1 - visible_rows;
            }
        }
    }

    /// Select the previous matching result item.
    pub(super) fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            if self.selected < self.scroll_offset {
                self.scroll_offset = self.selected;
            }
        }
    }

    /// Jump forward by a page of visible results.
    pub(super) fn page_down(&mut self, visible_rows: usize) {
        if self.filtered.is_empty() {
            return;
        }
        let step = visible_rows.max(1);
        self.selected = (self.selected + step).min(self.filtered.len() - 1);
        if visible_rows > 0 && self.selected >= self.scroll_offset + visible_rows {
            self.scroll_offset = self.selected + 1 - visible_rows;
        }
    }

    /// Jump backward by a page of visible results.
    pub(super) fn page_up(&mut self, visible_rows: usize) {
        let step = visible_rows.max(1);
        self.selected = self.selected.saturating_sub(step);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        }
    }

    /// Jump to the first (top) result item.
    pub(super) fn select_first(&mut self) {
        self.selected = 0;
        self.scroll_offset = 0;
    }

    /// Jump to the last result item.
    pub(super) fn select_last(&mut self, visible_rows: usize) {
        if self.filtered.is_empty() {
            return;
        }
        self.selected = self.filtered.len() - 1;
        if visible_rows > 0 && self.selected >= self.scroll_offset + visible_rows {
            self.scroll_offset = self.selected + 1 - visible_rows;
        }
    }

    /// Return the currently selected command string, if any.
    pub(super) fn selected_command(&self) -> Option<&str> {
        self.view().selected_command()
    }

    /// Recompute matching results against the current query and keep the selection in range.
    fn refilter(&mut self) {
        self.filtered = self.store.filter(&self.query, self.sort_mode);
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }
        // A shorter list must not leave the selection above the rows drawn.
        self.scroll_offset = self.scroll_offset.min(self.selected);
    }

    /// Scroll as little as needed to show the selection.
    pub(super) fn scroll_to_selected(&mut self, visible_rows: usize) {
        self.scroll_offset = self.scroll_offset.min(self.selected);
        if visible_rows > 0 && self.selected >= self.scroll_offset + visible_rows {
            self.scroll_offset = self.selected + 1 - visible_rows;
        }
    }
}

/// The searches of closed windows whose deletions are not reported yet: a file
/// that could not be changed must not go unnoticed because its window is gone.
#[derive(Default)]
pub(super) struct ClosedSearches(Vec<HistorySearch>);

impl ClosedSearches {
    /// Take over `search` of a window about to close, if it has something to report.
    pub(super) fn keep(&mut self, search: &mut HistorySearch) {
        search.close();
        if search.store.has_unreported_deletion() {
            self.0.push(std::mem::replace(search, HistorySearch::with_store(HistoryStore::new())));
        }
    }

    /// The app is ending: take over the searches of the `open` windows, wait
    /// up to `bound` in total for pending deletions and report. A hung file
    /// system must not block quitting, so a deletion with no result by then,
    /// also from a worker that is gone, is reported as unfinished.
    pub(super) fn report_at_exit<'a>(&mut self, open: impl Iterator<Item = &'a mut HistorySearch>, bound: Duration, mut alert: impl FnMut(&str, &str)) {
        for search in open {
            self.keep(search);
        }
        let deadline = Instant::now() + bound;
        for search in &mut self.0 {
            search.store.wait_for_deletions(deadline);
        }
        self.poll_with(&mut alert);
        // What is left now only waits for a result, which nobody will read.
        if !std::mem::take(&mut self.0).is_empty() {
            alert("History deletion", UNFINISHED_DELETION);
        }
    }

    /// Report what has arrived; call it at every wake-up.
    pub(super) fn poll(&mut self) {
        self.poll_with(alert);
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool { self.0.is_empty() }

    fn poll_with(&mut self, mut alert: impl FnMut(&str, &str)) {
        self.0.retain_mut(|search| {
            search.store.poll();
            while let Some((title, text)) = search.next_alert() {
                alert(title, text);
            }
            search.store.has_unreported_deletion()
        });
    }
}

/// A search with a deletion of `echo hi` from `histfile` that the worker starts
/// only after a send on the first channel; the second receives its wake-ups.
/// It succeeds, so nothing opens an alert.
#[cfg(test)]
pub(super) fn search_with_pending_deletion(histfile: &std::path::Path) -> (HistorySearch, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
    let (go, gate) = std::sync::mpsc::channel();
    let (wake_tx, wakes) = std::sync::mpsc::channel();
    std::fs::write(histfile, "echo hi\npwd\n").unwrap();
    let file = histfile.to_owned();
    let mut store = HistoryStore::deleting_from(
        std::sync::Arc::new(move || { let _ = wake_tx.send(()); }),
        move || { gate.recv().unwrap(); vec![file.clone()] },
    );
    store.add_session_command("echo hi");
    let mut search = HistorySearch::with_store(store);
    search.is_open = true;
    search.refilter();
    assert_eq!(search.delete_selected().as_deref(), Some("echo hi"));
    (search, go, wakes)
}

/// An open popup that lists `cmd 0..40` less the deletions that fill the queue.
/// They wait as long as the second value lives.
#[cfg(test)]
pub(super) fn search_with_full_queue() -> (HistorySearch, impl FnMut()) {
    let (mut store, finish_one) = HistoryStore::unanswered();
    for i in 0..40 { store.add_session_command(&format!("cmd {i}")); }
    let mut search = HistorySearch::with_store(store);
    search.is_open = true;
    search.refilter();
    while search.take_selected(HistoryStore::remove_while_held).is_some() {}
    assert!((1..40).contains(&search.filtered.len()), "the queue is full before the list is empty");
    (search, finish_one)
}

/// An open popup over the real history file `file`, which another shell has
/// changed from `before` to `after`: it still lists `before`, and the reload
/// waits for `poll`. The channel receives the later wake-ups.
#[cfg(test)]
pub(super) fn search_with_pending_reload(file: &std::path::Path, before: &str, after: &str) -> (HistorySearch, std::sync::mpsc::Receiver<()>) {
    let (wake_tx, wakes) = std::sync::mpsc::channel();
    std::fs::write(file, before).unwrap();
    let mut s = HistorySearch::with_store(HistoryStore::backed_by(std::sync::Arc::new(move || { let _ = wake_tx.send(()); }), file.to_owned()));
    s.open(None);
    wakes.recv().unwrap();
    s.poll(5);
    s.close();
    std::fs::write(file, after).unwrap();
    s.open(None);
    wakes.recv().unwrap();
    (s, wakes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(items: &[&str]) -> HistorySearch {
        // Recorded oldest first so `items` ends up newest first, in the given order.
        let mut store = HistoryStore::isolated();
        for cmd in items.iter().rev() {
            store.add_session_command(cmd);
        }
        let mut s = HistorySearch::with_store(store);
        s.is_open = true;
        s.refilter();
        s
    }

    #[test]
    fn space_is_typed_into_the_query() {
        use crate::input::{Key, NamedKey};
        let mut s = search(&["zeta neg", "zeta ok"]);
        for c in "zeta !neg".chars() {
            let key = if c == ' ' { Key::Named(NamedKey::Space) } else { Key::Character(c.to_string()) };
            s.type_key(&key, crate::keymap::Mods::default());
        }
        assert_eq!(s.query, "zeta !neg");
        assert_eq!(s.view().match_count(), 1);
        assert_eq!(s.selected_command(), Some("zeta ok"));
        // Shortcuts are not text.
        let cmd = crate::keymap::Mods { sup: true, ..Default::default() };
        s.type_key(&Key::Character("v".into()), cmd);
        let ctrl = crate::keymap::Mods { ctrl: true, ..Default::default() };
        s.type_key(&Key::Named(NamedKey::Space), ctrl);
        assert_eq!(s.query, "zeta !neg");
    }

    #[test]
    fn only_unmodified_characters_and_space_type_text() {
        use crate::input::{Key, NamedKey};
        use crate::keymap::Mods;
        let a = Key::Character("a".into());
        let space = Key::Named(NamedKey::Space);
        assert_eq!(typed_text(&a, Mods::default()), Some("a"));
        assert_eq!(typed_text(&space, Mods::default()), Some(" "));
        assert_eq!(typed_text(&a, Mods { shift: true, ..Default::default() }), Some("a"));
        for m in [
            Mods { ctrl: true, ..Default::default() },
            Mods { alt: true, ..Default::default() },
            Mods { sup: true, ..Default::default() },
        ] {
            assert_eq!(typed_text(&a, m), None, "{m:?}");
            assert_eq!(typed_text(&space, m), None, "{m:?}");
        }
        assert_eq!(typed_text(&Key::Named(NamedKey::Enter), Mods::default()), None);
    }

    #[test]
    fn committed_text_keeps_only_its_first_line() {
        let mut s = search(&["ab one", "cd two"]);
        s.append_str("ab\ncd");
        assert_eq!(s.query, "ab");
    }

    #[test]
    fn committed_text_drops_control_characters() {
        let mut s = search(&["ab one", "cd two"]);
        s.append_str("a\x1bb");
        assert_eq!(s.query, "ab");
    }

    #[test]
    fn a_typed_line_break_leaves_the_query_unchanged() {
        let mut s = search(&["ab one", "cd two"]);
        s.append_str("ab");
        s.append_char('\n');
        assert_eq!(s.query, "ab");
    }

    #[test]
    fn committed_text_resets_selection_and_refilters() {
        let items = ["cmd 1", "cmd 2", "cmd 3", "zzz"];
        let mut s = search(&items);
        s.selected = 2;
        s.scroll_offset = 1;
        s.append_str("cmd");
        assert_eq!((s.selected, s.scroll_offset), (0, 0));
        let mut fresh = search(&items);
        fresh.query = "cmd".into();
        fresh.refilter();
        let rows = |h: &HistorySearch| h.filtered.iter().map(|m| (m.item_index, m.score)).collect::<Vec<_>>();
        assert_eq!(rows(&s).len(), 3);
        assert_eq!(rows(&s), rows(&fresh));
    }

    #[test]
    fn selection_follows_the_filtered_results() {
        let s = search(&["secret_token", "ls -la"]);
        assert_eq!(s.selected_command(), Some("secret_token"));
        assert_eq!(s.view().match_count(), 2);
        assert_eq!(s.view().total_items(), 2);
    }

    #[test]
    fn deleting_the_selection_keeps_the_next_result_selected() {
        let mut s = search(&["litty_test_unique_token_074", "ls -la"]);
        assert_eq!(s.delete_selected(), Some("litty_test_unique_token_074".into()));
        assert_eq!(s.view().match_count(), 1);
        assert_eq!(s.selected_command(), Some("ls -la"));
        // Deleting the last remaining result leaves nothing selected.
        s.select_last(5);
        s.delete_selected();
        assert_eq!(s.selected_command(), None);
        assert_eq!(s.delete_selected(), None);
    }

    #[test]
    fn a_held_delete_key_waits_for_room_and_shows_no_alert() {
        let (mut s, mut finish_one) = search_with_full_queue();
        let (left, selected) = (s.filtered.len(), s.selected_command().map(str::to_string));
        for _ in 0..3 {
            assert_eq!(s.take_selected(HistoryStore::remove_while_held), None);
            assert_eq!(s.next_alert(), None, "a repeat says nothing");
        }
        assert_eq!((s.filtered.len(), s.selected_command()), (left, selected.as_deref()), "nothing is deleted");
        finish_one();
        assert_eq!(s.take_selected(HistoryStore::remove_while_held), selected, "the next repeat goes on");
        assert_eq!(s.take_selected(HistoryStore::remove), None);
        assert!(s.next_alert().is_some_and(|(_, text)| text.contains("busy")), "a new press says why nothing happens");
        drop(finish_one);
        assert_eq!(s.take_selected(HistoryStore::remove_while_held), None);
        assert!(s.next_alert().is_some_and(|(_, text)| text.contains("unavailable")), "waiting would not help");
    }

    #[test]
    fn navigation_scrolls_with_the_selection() {
        let mut s = search(&["cmd 1", "cmd 2", "cmd 3", "cmd 4"]);
        assert_eq!(s.filtered.len(), 4);
        assert_eq!(s.selected, 0);

        s.select_next(2);
        assert_eq!(s.selected, 1);
        s.select_next(2);
        assert_eq!(s.selected, 2);
        assert_eq!(s.scroll_offset, 1);

        s.select_prev();
        assert_eq!(s.selected, 1);
        assert_eq!(s.scroll_offset, 1);

        s.select_prev();
        assert_eq!(s.selected, 0);
        assert_eq!(s.scroll_offset, 0);
    }

    #[test]
    fn paging_and_jumps_clamp_to_the_results() {
        let mut s = search(&["a", "b", "c", "d", "e"]);
        s.page_down(2);
        assert_eq!((s.selected, s.scroll_offset), (2, 1));
        s.page_down(10);
        assert_eq!((s.selected, s.scroll_offset), (4, 1));
        s.page_up(3);
        assert_eq!(s.selected, 1);
        s.select_last(2);
        assert_eq!((s.selected, s.scroll_offset), (4, 3));
        s.select_first();
        assert_eq!((s.selected, s.scroll_offset), (0, 0));
    }

    #[test]
    fn typing_filters_and_resets_the_selection() {
        let mut s = search(&["git status", "ls -la", "git stash"]);
        s.select_next(5);
        s.append_char('g');
        s.append_char('i');
        assert_eq!((s.selected, s.scroll_offset), (0, 0));
        assert_eq!(s.filtered.len(), 2);
        s.backspace();
        s.backspace();
        s.backspace(); // already empty: no change
        assert_eq!(s.filtered.len(), 3);
        s.append_char('z');
        assert!(s.filtered.is_empty());
        assert_eq!(s.selected_command(), None);
        s.clear_query();
        assert_eq!(s.filtered.len(), 3);
    }

    #[test]
    fn sort_toggle_switches_between_relevance_and_recency() {
        let mut s = search(&["xa", "a", "axxx"]);
        s.append_char('a');
        let relevance: Vec<_> = s.filtered.iter().map(|m| m.item_index).collect();
        s.toggle_sort();
        let recency: Vec<_> = s.filtered.iter().map(|m| m.item_index).collect();
        assert_eq!(recency, [0, 1, 2]);
        assert_ne!(relevance, recency, "relevance ranks the exact short match first");
        s.toggle_sort();
        assert_eq!(s.filtered.iter().map(|m| m.item_index).collect::<Vec<_>>(), relevance);
    }

    #[test]
    fn close_discards_the_query_and_results() {
        let mut s = search(&["ls"]);
        s.append_char('l');
        s.close();
        assert!(!s.is_open && s.query.is_empty() && s.filtered.is_empty());
        assert!(!s.view().is_open);
    }

    const NOT_FOUND: &str = DeletionNotice::NotFound.text();
    const ELSEWHERE: &str = DeletionNotice::StillElsewhere.text();

    /// A search whose first deletion found the entry in no history file; its
    /// result has arrived but was not looked at yet.
    fn search_after_unwritten_delete() -> HistorySearch {
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let mut store = HistoryStore::isolated_with_wake(std::sync::Arc::new(move || { let _ = wake_tx.send(()); }));
        store.add_session_command("ls");
        store.add_session_command("echo unwritten");
        let mut s = HistorySearch::with_store(store);
        s.is_open = true;
        s.refilter();
        s.delete_selected().unwrap();
        wake_rx.recv().unwrap();
        s
    }

    #[test]
    fn a_deletion_notice_shows_in_the_open_popup_without_an_alert() {
        let mut s = search_after_unwritten_delete();
        assert_eq!(s.view().notice, None);
        s.store.poll();
        assert_eq!(s.next_alert(), None);
        assert_eq!(s.view().notice, Some(NOT_FOUND));
        assert_eq!(s.selected_command(), Some("ls"));
    }

    #[test]
    fn a_deletion_notice_for_a_closed_popup_is_an_alert() {
        let mut s = search_after_unwritten_delete();
        s.close();
        s.store.poll();
        assert_eq!(s.next_alert(), Some(("History deletion", NOT_FOUND)));
        assert_eq!(s.next_alert(), None, "shown once");
        s.open(None);
        assert_eq!(s.view().notice, None);
    }

    /// Deliver a deletion result to `s` without showing an alert.
    fn receive(s: &mut HistorySearch, outcome: Option<DeletionNotice>) {
        s.store.report_deletion(outcome);
        s.store.poll();
        assert_eq!(s.next_alert(), None);
    }

    #[test]
    fn reopening_and_committed_text_dismiss_a_drawn_notice_only() {
        let dismissals: [fn(&mut HistorySearch); 2] = [|s| s.open(None), |s| s.append_str("l")];
        for (i, dismiss) in dismissals.iter().enumerate() {
            let mut s = search(&["ls"]);
            receive(&mut s, Some(DeletionNotice::NotFound));
            dismiss(&mut s);
            assert_eq!(s.view().notice, Some(NOT_FOUND), "not drawn yet, dismissal {i}");
            s.mark_notice_drawn();
            dismiss(&mut s);
            assert_eq!(s.view().notice, None, "dismissal {i}");
        }
    }

    #[test]
    fn a_later_different_outcome_joins_the_notice_and_must_be_drawn_again() {
        use DeletionNotice::{NotFound, StillElsewhere};
        for (first, second) in [(StillElsewhere, NotFound), (NotFound, StillElsewhere)] {
            let mut s = search(&["ls"]);
            receive(&mut s, Some(first));
            s.mark_notice_drawn();
            receive(&mut s, Some(second));
            assert_eq!(s.view().notice, Some(DeletionNotice::Both.text()), "{first:?}, {second:?}");
            s.dismiss_notice();
            assert_eq!(s.view().notice, Some(DeletionNotice::Both.text()), "only {first:?} was drawn");
            s.mark_notice_drawn();
            receive(&mut s, Some(second));
            s.dismiss_notice();
            assert_eq!(s.view().notice, None, "the same text was already seen");
        }
    }

    #[test]
    fn an_equal_or_complete_outcome_leaves_the_drawn_notice_as_it_is() {
        for outcome in [Some(DeletionNotice::StillElsewhere), None] {
            let mut s = search(&["ls"]);
            receive(&mut s, Some(DeletionNotice::StillElsewhere));
            s.mark_notice_drawn();
            receive(&mut s, outcome);
            assert_eq!(s.view().notice, Some(ELSEWHERE), "{outcome:?}");
            s.dismiss_notice();
            assert_eq!(s.view().notice, None, "{outcome:?}: already seen");
        }
    }

    #[test]
    fn a_notice_that_was_never_drawn_is_an_alert_after_close() {
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let mut s = HistorySearch::with_store(HistoryStore::isolated_with_wake(std::sync::Arc::new(move || { let _ = wake_tx.send(()); })));
        s.is_open = true;
        receive(&mut s, Some(DeletionNotice::StillElsewhere));
        s.close();
        assert!(wake_rx.try_recv().is_ok(), "the event loop must run for the alert");
        assert_eq!(s.view().notice, None);
        assert_eq!(s.next_alert(), Some(("History deletion", ELSEWHERE)));
        assert_eq!(s.next_alert(), None, "shown once");
        s.is_open = true;
        receive(&mut s, Some(DeletionNotice::StillElsewhere));
        s.mark_notice_drawn();
        s.close();
        assert!(wake_rx.try_recv().is_err());
        assert_eq!(s.view().notice, None);
        assert_eq!(s.next_alert(), None, "already seen in the popup");
    }

    /// `search_with_pending_reload` over a file of its own.
    struct Reopened {
        s: HistorySearch,
        file: std::path::PathBuf,
        wakes: std::sync::mpsc::Receiver<()>,
    }

    impl Reopened {
        fn new(name: &str, before: &str, after: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("litty_history_ui_{name}_{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(".bash_history");
            let (s, wakes) = search_with_pending_reload(&file, before, after);
            Self { s, file, wakes }
        }

        /// What the file holds once the worker is done with everything asked of it.
        fn into_file(self) -> String {
            let Self { mut s, file, wakes } = self;
            while s.store.has_unreported_deletion() {
                wakes.recv().unwrap();
                s.store.poll();
                assert_eq!((s.store.take_error(), s.store.take_notice()), (None, None));
            }
            let content = std::fs::read_to_string(&file).unwrap();
            std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
            content
        }
    }

    #[test]
    fn a_reload_in_the_open_popup_does_not_change_what_is_deleted() {
        let mut popup = Reopened::new("delete", "one\ntwo\nthree\n", "one\ntwo\nthree\nfour\n");
        popup.s.select_next(5);
        assert_eq!(popup.s.selected_command(), Some("two"));
        popup.s.poll(5);
        assert_eq!(popup.s.filtered.len(), 4, "the reload arrived");
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.delete_selected().as_deref(), Some("two"));
        assert_eq!(popup.into_file(), "one\nthree\nfour\n");
    }

    #[test]
    fn a_reload_in_the_open_popup_does_not_change_what_is_run() {
        let mut popup = Reopened::new("run", "one\ntwo\nthree\n", "one\ntwo\nthree\nfour\n");
        popup.s.select_next(5);
        popup.s.poll(5);
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.accept().as_deref(), Some("two"));
        assert!(!popup.s.is_open);
        assert_eq!(popup.into_file(), "one\ntwo\nthree\nfour\n");
    }

    #[test]
    fn a_selection_that_is_gone_after_a_reload_is_not_replaced_unseen() {
        let mut popup = Reopened::new("gone", "one\ntwo\nthree\n", "one\nthree\n");
        popup.s.select_next(5);
        assert_eq!(popup.s.selected_command(), Some("two"));
        popup.s.poll(5);
        assert_eq!(popup.s.delete_selected(), None);
        assert_eq!(popup.s.accept(), None);
        assert!(popup.s.is_open, "the user can press the key again");
        // Nor what a key or click selects in the list nobody has seen.
        popup.s.select_prev();
        assert_eq!(popup.s.delete_selected(), None);
        let before = popup.s.selected;
        assert_eq!(popup.s.click(1, false), None);
        assert_eq!(popup.s.selected, before);
        popup.s.select_last(5);
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.delete_selected().as_deref(), Some("one"));
        assert_eq!(popup.into_file(), "three\n");
    }

    #[test]
    fn a_reloaded_selection_under_the_inspector_is_not_used() {
        let mut popup = Reopened::new("covered", "one\ntwo\nthree\n", "one\nthree\n");
        popup.s.select_next(5);
        popup.s.poll(5);
        assert_eq!(popup.s.selected_command(), Some("one"), "in the place of `two`");
        popup.s.mark_list_drawn(false);
        assert_eq!(popup.s.accept(), None);
        assert_eq!(popup.s.delete_selected(), None);
        assert!(popup.s.is_open);
        // The list itself was drawn, so a click selects a row that shows.
        assert_eq!(popup.s.click(0, false), None);
        assert_eq!(popup.s.selected_command(), Some("three"));
        assert_eq!(popup.s.accept(), None, "no frame has shown this selection either");
        popup.s.mark_list_drawn(true);
        // Seen once is enough, as before a reload.
        popup.s.select_next(5);
        popup.s.mark_list_drawn(false);
        assert_eq!(popup.s.accept().as_deref(), Some("one"));
        assert_eq!(popup.into_file(), "one\nthree\n");
    }

    #[test]
    fn two_quick_clicks_on_a_result_run_it() {
        let mut s = search(&["a", "b", "c"]);
        assert_eq!(s.click(1, false), None);
        assert_eq!(s.selected_command(), Some("b"));
        assert_eq!(s.click(2, true), None, "another result");
        assert_eq!(s.click(2, false), None, "too slow");
        assert!(s.is_open);
        assert_eq!(s.click(2, true).as_deref(), Some("c"));
        assert!(!s.is_open);
    }

    #[test]
    fn a_double_click_across_a_reload_runs_only_what_was_clicked_first() {
        // The first click comes before the new list is drawn, so it is ignored.
        let mut popup = Reopened::new("click_ignored", "one\ntwo\nthree\n", "one\ntwo\nthree\nfour\n");
        popup.s.select_first();
        popup.s.poll(5);
        assert_eq!(popup.s.click(1, false), None);
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.click(1, true), None);
        assert_eq!(popup.s.selected_command(), Some("three"), "the second click only selects");
        popup.into_file();
        // What the first click selected is gone, and another entry is in its row.
        let mut popup = Reopened::new("click_gone", "one\ntwo\nthree\n", "one\nthree\n");
        assert_eq!(popup.s.click(1, false), None);
        assert_eq!(popup.s.selected_command(), Some("two"));
        popup.s.poll(5);
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.click(1, true), None);
        assert_eq!(popup.s.selected_command(), Some("one"));
        popup.into_file();
        // It only moved, and the second click hits it.
        let mut popup = Reopened::new("click_moved", "one\ntwo\n", "one\ntwo\nthree\n");
        assert_eq!(popup.s.click(1, false), None);
        popup.s.poll(5);
        popup.s.mark_list_drawn(true);
        assert_eq!(popup.s.click(2, true).as_deref(), Some("one"));
        popup.into_file();
    }

    /// Every output of a shell wakes the popup up.
    #[test]
    fn a_wake_up_without_a_reload_copies_nothing() {
        let mut s = search(&["ls", "pwd"]);
        assert_eq!(s.selected_command(), Some("ls"));
        assert_eq!(crate::test_alloc::allocations(|| s.poll(5)), 0);
    }

    #[test]
    fn a_reload_scrolls_only_as_far_as_the_selection_needs() {
        // At the top, the newer entries stay in view.
        let mut popup = Reopened::new("top", "a\nb\nc\n", "a\nb\nc\nd\n");
        popup.s.poll(2);
        assert_eq!((popup.s.selected_command(), popup.s.scroll_offset), (Some("c"), 0));
        popup.into_file();
        let mut popup = Reopened::new("down", "a\nb\nc\n", "a\nb\nc\nd\ne\n");
        popup.s.poll(2);
        assert_eq!((popup.s.selected_command(), popup.s.scroll_offset), (Some("c"), 1));
        popup.into_file();
        let mut popup = Reopened::new("up", "a\nb\nc\nd\n", "a\n");
        popup.s.select_last(2);
        popup.s.poll(2);
        assert_eq!((popup.s.selected_command(), popup.s.scroll_offset), (Some("a"), 0));
        popup.into_file();
    }

    #[test]
    fn a_reload_of_a_closed_popup_does_not_hold_back_the_next_one() {
        let mut popup = Reopened::new("closed", "one\n", "one\ntwo\n");
        popup.s.close();
        popup.s.poll(5);
        assert!(popup.s.filtered.is_empty(), "a closed popup keeps no results");
        popup.s.open(None);
        assert_eq!(popup.s.accept().as_deref(), Some("two"));
        popup.into_file();
    }

    #[test]
    fn deleting_the_last_results_keeps_the_selection_in_view() {
        let mut s = search(&["a", "b", "c", "d"]);
        s.select_last(2);
        assert_eq!((s.selected, s.scroll_offset), (3, 2));
        for _ in 0..2 { s.delete_selected().unwrap(); }
        assert_eq!((s.selected, s.scroll_offset), (1, 1), "the renderer draws from the offset down");
    }

    /// What `closed` reports now.
    fn reports(closed: &mut ClosedSearches) -> Vec<String> {
        let mut reports = Vec::new();
        closed.poll_with(|_, text| reports.push(text.to_string()));
        reports
    }

    /// Longer than any deletion here takes: a wait ends with the result.
    const PLENTY: std::time::Duration = std::time::Duration::from_secs(30);

    /// What quitting reports, with `open` the searches of the open windows.
    fn quit(closed: &mut ClosedSearches, open: &mut [HistorySearch], bound: std::time::Duration) -> Vec<String> {
        let mut reports = Vec::new();
        closed.report_at_exit(open.iter_mut(), bound, |_, text| reports.push(text.to_string()));
        reports
    }

    /// A search with a pending deletion that fails once the channel receives.
    fn pending_failing_deletion() -> (HistorySearch, std::sync::mpsc::Sender<()>) {
        let (go, gate) = std::sync::mpsc::channel();
        let missing = std::env::temp_dir().join("litty-no-such-directory/.zsh_history");
        let mut store = HistoryStore::deleting_from(std::sync::Arc::new(|| {}), move || {
            let _ = gate.recv();
            vec![missing.clone()]
        });
        store.add_session_command("ls");
        let mut search = HistorySearch::with_store(store);
        search.is_open = true;
        search.refilter();
        assert_eq!(search.delete_selected().as_deref(), Some("ls"));
        (search, go)
    }

    #[test]
    fn quitting_waits_for_a_pending_deletion_and_reports_its_failure() {
        for closed_before in [false, true] {
            let (search, go) = pending_failing_deletion();
            let mut closed = ClosedSearches::default();
            let mut open = vec![search];
            if closed_before {
                closed.keep(&mut open.remove(0));
            }
            let worker = std::thread::spawn(move || go.send(()));
            let reports = quit(&mut closed, &mut open, PLENTY);
            worker.join().unwrap().unwrap();
            assert_eq!(reports.len(), 1, "closed before: {closed_before}: {reports:?}");
            assert_eq!(quit(&mut closed, &mut open, PLENTY), Vec::<String>::new(), "reported twice");
        }
    }

    #[test]
    fn quitting_waits_for_a_deletion_that_succeeds_and_shows_nothing() {
        let dir = std::env::temp_dir().join(format!("litty-quit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let histfile = dir.join(".zsh_history");
        let (search, go, _wakes) = search_with_pending_deletion(&histfile);
        let worker = std::thread::spawn(move || go.send(()));
        let reports = quit(&mut ClosedSearches::default(), &mut [search], PLENTY);
        worker.join().unwrap().unwrap();
        let left = std::fs::read(&histfile).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(reports, Vec::<String>::new());
        assert_eq!(left, b"pwd\n", "quit went on before the deletion ended");
    }

    #[test]
    fn quitting_goes_on_when_a_deletion_never_answers_and_says_so_once() {
        let (hung, go) = pending_failing_deletion();
        let (mut with_notice, go_too) = pending_failing_deletion();
        with_notice.store.return_notice(DeletionNotice::NotFound);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut closed = ClosedSearches::default();
            let mut open = [hung, with_notice];
            let first = quit(&mut closed, &mut open, std::time::Duration::ZERO);
            done.send((first, quit(&mut closed, &mut open, std::time::Duration::ZERO)))
        });
        // The limit only turns a hang into a failure.
        let (first, second) = finished.recv_timeout(PLENTY).expect("quit hangs");
        assert_eq!(first, [DeletionNotice::NotFound.text(), UNFINISHED_DELETION]);
        assert_eq!(second, Vec::<String>::new(), "reported twice");
        drop((go, go_too));
    }

    #[test]
    fn quitting_reports_a_deletion_whose_worker_is_gone() {
        let mut store = HistoryStore::deleting_from(std::sync::Arc::new(|| {}), || panic!("the history worker dies, as this test wants"));
        store.add_session_command("ls");
        let mut gone = HistorySearch::with_store(store);
        gone.is_open = true;
        gone.refilter();
        assert_eq!(gone.delete_selected().as_deref(), Some("ls"));
        let reports = quit(&mut ClosedSearches::default(), &mut [gone], std::time::Duration::ZERO);
        assert_eq!(reports, [UNFINISHED_DELETION]);
    }

    #[test]
    fn quitting_reports_a_notice_no_frame_showed_once() {
        let mut unseen = search(&["ls"]);
        unseen.store.return_notice(DeletionNotice::NotFound);
        unseen.poll(5);
        let mut seen = search(&["ls"]);
        seen.store.return_notice(DeletionNotice::StillElsewhere);
        seen.poll(5);
        seen.mark_notice_drawn();
        let mut closed = ClosedSearches::default();
        let mut open = [unseen, seen];
        assert_eq!(quit(&mut closed, &mut open, PLENTY), [DeletionNotice::NotFound.text()]);
        assert_eq!(quit(&mut closed, &mut open, PLENTY), Vec::<String>::new(), "reported twice");
    }

    #[test]
    fn a_deletion_that_fails_after_its_window_closed_is_still_reported() {
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        // The worker cannot start the deletion before the window is gone. Its
        // file does not exist, so it fails.
        let missing = std::env::temp_dir().join("litty-no-such-directory/.zsh_history");
        let mut store = HistoryStore::deleting_from(
            std::sync::Arc::new(move || { let _ = wake_tx.send(()); }),
            move || { go_rx.recv().unwrap(); vec![missing.clone()] },
        );
        store.add_session_command("ls");
        let mut window = HistorySearch::with_store(store);
        window.open(None);
        wake_rx.recv().unwrap(); // the reload
        assert_eq!(window.delete_selected().as_deref(), Some("ls"));
        let mut closed = ClosedSearches::default();
        closed.keep(&mut window);
        drop(window);
        assert_eq!(reports(&mut closed), Vec::<String>::new(), "not decided yet");
        go_tx.send(()).unwrap();
        wake_rx.recv().expect("the result reaches a consumer");
        assert_eq!(reports(&mut closed), ["Unable to save the history deletion. Reopen history to refresh."]);
        assert!(closed.0.is_empty(), "nothing is left to wait for");
    }

    #[test]
    fn a_closed_window_hands_over_only_a_notice_nobody_saw() {
        for (drawn, expected) in [(false, vec![ELSEWHERE.to_string()]), (true, Vec::new())] {
            let mut window = search(&["ls"]);
            receive(&mut window, Some(DeletionNotice::StillElsewhere));
            if drawn { window.mark_notice_drawn(); }
            let mut closed = ClosedSearches::default();
            closed.keep(&mut window);
            assert_eq!(closed.0.len(), expected.len(), "drawn: {drawn}");
            assert_eq!(reports(&mut closed), expected, "drawn: {drawn}");
            assert!(closed.0.is_empty());
        }
    }

    #[test]
    fn selection_is_clamped_when_the_results_shrink() {
        let mut s = search(&["aa", "ab", "ac"]);
        s.select_last(5);
        assert_eq!(s.selected, 2);
        s.append_char('b'); // resets to the top, one match left
        assert_eq!((s.selected, s.filtered.len()), (0, 1));
    }
}

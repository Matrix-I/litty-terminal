//! Tab and Split-Pane models, pane rect calculations and working directory tracking.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use parking_lot::Mutex;

use crate::terminal::grid::{Grid, Hyperlink, HyperlinkCandidate};
use crate::terminal::pty::{CwdQuery, Pty};
use crate::probe::{Probe, Wait, UI_WAIT};
use crate::split::{find_directional_neighbor, Direction, PaneRect, Rect, SplitNode};

/// Tab and pane ids are unique across windows, so `ChildExit` finds its pane.
pub fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct Pane {
    pub id: u64,
    pub grid: Arc<Mutex<Grid>>,
    pub pty: Pty,
    cached_cwd: Cwd,
    pub last_cwd_check: std::time::Instant,
    pub cached_running: bool,
    pub last_running_check: std::time::Instant,
    cwd_probe: Probe<CwdQuestion, Cwd>,
    /// The OS query on its own: behind a check that hangs it would never be sent.
    os_probe: Probe<CwdQuestion, Cwd>,
    /// The deadline of the last refresh that asked for the directory.
    cwd_refresh: Option<Instant>,
    link_probe: Probe<LinkQuestion, Option<Hyperlink>>,
    /// Whether a directory exists; a field so tests can replace it.
    pub(crate) dir_check: fn(&str) -> bool,
    /// Whether a hovered path exists; a field so tests can replace it.
    path_check: fn(&std::path::Path) -> bool,
    /// Asks the OS for a directory; a field so tests can replace it.
    pub(crate) os_query: fn(CwdQuery) -> Option<String>,
    /// How long `cwd` and `os_cwd` wait; a field so tests can change it.
    pub probe_wait: Duration,
}

/// A pane's directory, and how far it can be trusted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Cwd {
    #[default]
    Unknown,
    /// Not checked: the UI thread must do nothing with it that could block.
    Assumed(String),
    /// The probe found this directory to exist.
    Confirmed(String),
}

impl Cwd {
    pub fn path(&self) -> Option<&str> {
        match self {
            Cwd::Unknown => None,
            Cwd::Assumed(dir) | Cwd::Confirmed(dir) => Some(dir),
        }
    }
}

/// The directory the shell reported, if any, and how to ask the OS otherwise.
#[derive(Clone)]
struct CwdQuestion {
    reported: Option<String>,
    is_dir: fn(&str) -> bool,
    os: CwdQuery,
    /// Runs `os`; a field so tests can replace it.
    run: fn(CwdQuery) -> Option<String>,
}

impl PartialEq for CwdQuestion {
    fn eq(&self, other: &Self) -> bool {
        self.reported == other.reported && self.os == other.os
    }
}

#[derive(Clone)]
struct LinkQuestion {
    candidate: HyperlinkCandidate,
    cwd: Option<String>,
    exists: fn(&std::path::Path) -> bool,
}

impl PartialEq for LinkQuestion {
    fn eq(&self, other: &Self) -> bool {
        self.candidate == other.candidate && self.cwd == other.cwd
    }
}

/// Runs on the probe thread: both the check and, on macOS, the OS query look at
/// the file system the directory is on.
fn resolve_cwd(question: CwdQuestion) -> Cwd {
    if let Some(dir) = question.reported.filter(|d| (question.is_dir)(d)) {
        return Cwd::Confirmed(dir);
    }
    match (question.run)(question.os) {
        Some(dir) if (question.is_dir)(&dir) => Cwd::Confirmed(dir),
        Some(dir) => Cwd::Assumed(dir),
        None => Cwd::Unknown,
    }
}

fn is_dir(path: &str) -> bool {
    std::path::Path::new(path).is_dir()
}

impl Pane {
    pub fn new(id: u64, grid: Arc<Mutex<Grid>>, pty: Pty) -> Self {
        let past = std::time::Instant::now() - std::time::Duration::from_secs(10);
        Pane {
            id,
            grid,
            pty,
            cached_cwd: Cwd::Unknown,
            last_cwd_check: past,
            cached_running: false,
            last_running_check: past,
            cwd_probe: Probe::new(resolve_cwd),
            os_probe: Probe::new(resolve_cwd),
            cwd_refresh: None,
            link_probe: Probe::new(|q: LinkQuestion| {
                q.candidate.resolve_with(q.cwd.as_deref().map(std::path::Path::new), q.exists)
            }),
            dir_check: is_dir,
            path_check: std::path::Path::exists,
            os_query: CwdQuery::run,
            probe_wait: UI_WAIT,
        }
    }

    /// The directory for something the user asked for.
    pub fn cwd(&mut self) -> Option<String> {
        self.action_cwd(self.probe_wait)
    }

    /// A report has to be checked before it is believed. Without one the OS's
    /// directory is the answer, which needs no check.
    fn action_cwd(&mut self, limit: Duration) -> Option<String> {
        if self.grid.lock().reported_cwd.is_none() {
            return self.os_cwd_within(limit);
        }
        self.cwd_state(Wait::Action(limit)).path().map(String::from)
    }

    /// The pane's directory, asked for again after 500 ms. Without an answer it
    /// is `Assumed` and the next refresh or user action asks again.
    pub fn cwd_state(&mut self, wait: Wait) -> &Cwd {
        if self.last_cwd_check.elapsed().as_millis() < 500 {
            return &self.cached_cwd;
        }
        // The title and the document icon share a refresh. A second question
        // would find its deadline spent and drop what the first one got.
        if let Wait::Refresh(deadline) = wait
            && self.cwd_refresh.replace(deadline) == Some(deadline)
        {
            return &self.cached_cwd;
        }
        // Prefer the directory the shell reports via OSC 7; fall back to asking the OS.
        let reported = self.grid.lock().reported_cwd.clone();
        let question = CwdQuestion { reported: reported.clone(), is_dir: self.dir_check, os: self.pty.cwd_query(), run: self.os_query };
        match self.cwd_probe.ask(question, wait) {
            Some(answer) => {
                self.cached_cwd = answer;
                // A late answer is shown but not cached as current: the next
                // call asks again.
                if !self.cwd_probe.was_late() {
                    self.last_cwd_check = std::time::Instant::now();
                }
            }
            // Take the shell's word, else keep the last path.
            None => {
                let path = reported.or_else(|| self.cached_cwd.path().map(String::from));
                self.cached_cwd = path.map_or(Cwd::Unknown, Cwd::Assumed);
            }
        }
        &self.cached_cwd
    }

    /// The foreground program's directory as the OS knows it, ignoring what the
    /// shell reported. A living process's directory needs no check; the query
    /// itself can block for a dead one. Without an answer: the report, else the
    /// last path.
    pub fn os_cwd(&mut self) -> Option<String> {
        self.os_cwd_within(self.probe_wait)
    }

    fn os_cwd_within(&mut self, limit: Duration) -> Option<String> {
        let question = CwdQuestion { reported: None, is_dir: |_| false, os: self.pty.cwd_query(), run: self.os_query };
        self.os_probe.ask(question, Wait::Action(limit))
            .and_then(|answer| answer.path().map(String::from))
            .or_else(|| self.grid.lock().reported_cwd.clone())
            .or_else(|| self.cached_cwd.path().map(String::from))
    }

    /// The link under the pointer. A path that has to exist is looked up off
    /// this thread; without an answer within `wait` there is no link yet.
    pub fn resolve_link(&mut self, candidate: HyperlinkCandidate, wait: Wait) -> Option<Hyperlink> {
        match candidate.without_file_check() {
            Ok(link) => link,
            Err(candidate) => {
                let start = std::time::Instant::now();
                let cwd = match wait {
                    Wait::Action(limit) => self.action_cwd(limit),
                    refresh => self.cwd_state(refresh).path().map(String::from),
                };
                let question = LinkQuestion { candidate, cwd, exists: self.path_check };
                // Both questions of a user action share its limit.
                let wait = match wait {
                    Wait::Action(limit) => Wait::Action(limit.saturating_sub(start.elapsed())),
                    refresh => refresh,
                };
                self.link_probe.ask(question, wait).flatten()
            }
        }
    }

    /// The directory to open `link` from. Only a relative path needs one, so
    /// nothing else makes a click wait for it.
    pub fn link_cwd(&mut self, link: &Hyperlink) -> Option<String> {
        // The cases `open_target` resolves without a directory.
        let relative = link.is_path
            && std::path::Path::new(&link.url).is_relative()
            && link.url != "~"
            && !link.url.starts_with("~/");
        if relative { self.cwd() } else { None }
    }

    /// What the last `cwd_state` found, without asking.
    pub fn cached_cwd(&self) -> &Cwd {
        &self.cached_cwd
    }

    #[cfg(test)]
    pub(crate) fn cwd_waits_asked(&self) -> Duration {
        self.cwd_probe.asked
    }

    pub fn has_running_process(&mut self) -> bool {
        if self.last_running_check.elapsed().as_millis() < 500 {
            return self.cached_running;
        }
        self.cached_running = self.pty.has_running_process();
        self.last_running_check = std::time::Instant::now();
        self.cached_running
    }
}

pub struct Tab {
    #[allow(dead_code)]
    pub id: u64,
    pub panes: Vec<Pane>,
    pub layout: SplitNode,
    pub active_pane_id: u64,
    pub zoomed_pane_id: Option<u64>,
    /// A pane rang the bell while this tab was not in front.
    pub bell: bool,
}

impl Tab {
    pub fn new(id: u64, pane: Pane) -> Self {
        let pane_id = pane.id;
        Tab {
            id,
            panes: vec![pane],
            layout: SplitNode::new_leaf(pane_id),
            active_pane_id: pane_id,
            zoomed_pane_id: None,
            bell: false,
        }
    }

    /// Resolve notifications by stable identity after tab/window moves. A stale
    /// target leaves the selection untouched and never creates a session.
    pub(crate) fn select_pane(&mut self, id: u64) -> bool {
        if !self.panes.iter().any(|pane| pane.id == id) { return false; }
        self.active_pane_id = id;
        if self.zoomed_pane_id != Some(id) { self.zoomed_pane_id = None; }
        self.bell = false;
        true
    }

    /// Remove a split pane, whether it was closed or its program exited. The
    /// focus moves only if the pane had it. `total_cols` and `total_rows` size
    /// the tab, to find the pane's neighbors. The caller closes the whole tab
    /// instead of removing its last pane.
    pub(crate) fn remove_pane(&mut self, id: u64, total_cols: usize, total_rows: usize) {
        let next = (self.active_pane_id == id)
            .then(|| self.focus_after_closing(id, total_cols, total_rows));
        self.panes.retain(|p| p.id != id);
        self.layout.remove_pane(id);
        if self.zoomed_pane_id == Some(id) {
            self.zoomed_pane_id = None;
        }
        if let Some(next) = next
            && let Some(pane) = next.and_then(|n| self.pane(n)).or_else(|| self.panes.first())
        {
            self.active_pane_id = pane.id;
        }
    }

    /// The neighbor above, then left, then the previous (or, for the first, the
    /// next) pane in layout order, then right, then below.
    fn focus_after_closing(&self, id: u64, total_cols: usize, total_rows: usize) -> Option<u64> {
        // The split layout, not `compute_pane_rects`: a zoomed pane covers the
        // whole tab there and has no neighbors.
        let mut rects = Vec::with_capacity(self.panes.len());
        self.layout.compute_rects(Rect { col: 0, row: 0, cols: total_cols, rows: total_rows }, &mut rects);
        // `compute_rects` lists the panes in layout order.
        let in_order = rects.iter().position(|r| r.id == id).and_then(|i| {
            rects.get(if i > 0 { i - 1 } else { 1 }).map(|r| r.id)
        });
        let neighbor = |direction| find_directional_neighbor(&rects, id, direction);
        neighbor(Direction::Up)
            .or_else(|| neighbor(Direction::Left))
            .or(in_order)
            .or_else(|| neighbor(Direction::Right))
            .or_else(|| neighbor(Direction::Down))
    }

    pub fn active_pane(&self) -> Option<&Pane> {
        self.panes
            .iter()
            .find(|p| p.id == self.active_pane_id)
            .or_else(|| self.panes.first())
    }

    #[allow(dead_code)]
    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        let id = self.active_pane_id;
        if let Some(pos) = self.panes.iter().position(|p| p.id == id) {
            self.panes.get_mut(pos)
        } else {
            self.panes.first_mut()
        }
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    pub fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    pub fn prepare_render_panes(&self, cols: usize, rows: usize, rects: &mut Vec<PaneRect>, out: &mut Vec<crate::render::renderer::RenderPane>) {
        self.compute_pane_rects_into(cols, rows, rects);
        out.clear();
        out.extend(rects.iter().filter_map(|&rect| {
            self.pane(rect.id).map(|pane| crate::render::renderer::RenderPane {
                id: pane.id,
                grid: Arc::clone(&pane.grid),
                rect,
                is_active: pane.id == self.active_pane_id,
            })
        }));
    }

    pub fn compute_pane_rects(&self, total_cols: usize, total_rows: usize) -> Vec<PaneRect> {
        let mut rects = Vec::with_capacity(self.panes.len());
        self.compute_pane_rects_into(total_cols, total_rows, &mut rects);
        rects
    }

    pub fn compute_pane_rects_into(&self, total_cols: usize, total_rows: usize, rects: &mut Vec<PaneRect>) {
        rects.clear();
        if let Some(z_id) = self.zoomed_pane_id
            && self.panes.iter().any(|p| p.id == z_id) {
                rects.push(PaneRect {
                    id: z_id,
                    col: 0,
                    row: 0,
                    cols: total_cols,
                    rows: total_rows,
                    has_border_right: false,
                    has_border_bottom: false,
                });
                return;
            }
        let area = Rect {
            col: 0,
            row: 0,
            cols: total_cols,
            rows: total_rows,
        };
        self.layout.compute_rects(area, rects);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoveredPaneLink {
    pub pane_id: u64,
    pub link: Hyperlink,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat_pane(id: u64) -> Pane {
        Pane::new(id, Arc::new(Mutex::new(Grid::new(80, 24))),
            Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap())
    }

    thread_local! {
        static CHECKS_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Generous, so a loaded test machine still gets every answer.
    fn patient_pane() -> Pane {
        let mut pane = cat_pane(1);
        pane.probe_wait = Duration::from_secs(30);
        pane
    }

    fn report(pane: &mut Pane, dir: &str) {
        pane.grid.lock().reported_cwd = Some(dir.into());
        pane.last_cwd_check -= Duration::from_secs(1);
    }

    fn counting_check(path: &str) -> bool {
        CHECKS_ON_THIS_THREAD.with(|count| count.set(count.get() + 1));
        is_dir(path)
    }

    /// RV-39: `is_dir` on a dead network mount blocks, so it must not run on
    /// the thread that asks for the title.
    #[test]
    fn the_reported_directory_is_not_checked_on_the_calling_thread() {
        let mut pane = patient_pane();
        report(&mut pane, "/");
        pane.dir_check = counting_check;
        assert_eq!(pane.cwd().as_deref(), Some("/"));
        assert_eq!(CHECKS_ON_THIS_THREAD.with(std::cell::Cell::get), 0);
    }

    static HUNG_MOUNT: Mutex<()> = Mutex::new(());

    fn hung_check(path: &str) -> bool {
        let _wait = HUNG_MOUNT.lock();
        is_dir(path)
    }

    fn hung_path_check(path: &std::path::Path) -> bool {
        let _wait = HUNG_MOUNT.lock();
        path.exists()
    }

    /// A pane whose checks hang while `HUNG_MOUNT` is held, and that does not
    /// wait for them.
    fn hung_pane() -> Pane {
        let mut pane = cat_pane(1);
        pane.dir_check = hung_check;
        pane.path_check = hung_path_check;
        pane.probe_wait = Duration::ZERO;
        pane
    }

    #[test]
    fn a_hung_check_leaves_the_reported_directory_unconfirmed() {
        let mount = HUNG_MOUNT.lock();
        let mut pane = hung_pane();
        for dir in ["/mnt/dead/a", "/mnt/dead/b"] {
            report(&mut pane, dir);
            assert_eq!(pane.cwd_state(Wait::refresh()), &Cwd::Assumed(dir.into()));
        }
        drop(mount);
    }

    static HUNG_QUERY: Mutex<()> = Mutex::new(());
    static QUERY_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    thread_local! {
        static QUERIES_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn hung_query(_: CwdQuery) -> Option<String> {
        QUERIES_ON_THIS_THREAD.with(|count| count.set(count.get() + 1));
        QUERY_ENTERED.store(true, Ordering::SeqCst);
        // Not on the calling thread, which holds the lock in the test below.
        let _wait = HUNG_QUERY.try_lock_for(Duration::from_secs(60));
        None
    }

    /// The OS query blocks for a process in a dead directory.
    #[test]
    fn a_hung_os_query_is_left_on_its_thread_and_the_report_is_used() {
        let query = HUNG_QUERY.lock();
        let mount = HUNG_MOUNT.lock();
        let mut pane = hung_pane();
        report(&mut pane, "/mnt/dead/a");
        pane.cwd();
        pane.os_query = hung_query;
        report(&mut pane, "/mnt/dead/b");
        for split in ["first", "second"] {
            assert_eq!(pane.os_cwd().as_deref(), Some("/mnt/dead/b"), "{split}");
        }
        let give_up = std::time::Instant::now() + Duration::from_secs(30);
        while !QUERY_ENTERED.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < give_up, "the split never asked the OS");
            std::thread::yield_now();
        }
        assert_eq!(QUERIES_ON_THIS_THREAD.with(std::cell::Cell::get), 0);
        drop((query, mount));
    }

    fn mount_query(_: CwdQuery) -> Option<String> {
        Some("/mnt/os".into())
    }

    static SPLIT_DISK: Mutex<()> = Mutex::new(());
    static SPLIT_CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn split_check(_: &str) -> bool {
        SPLIT_CHECKED.store(true, Ordering::SeqCst);
        let _wait = SPLIT_DISK.lock();
        true
    }

    /// RV-117: a split needs no check, so it neither runs one nor queues
    /// behind one that a refresh is stuck in.
    #[test]
    fn a_split_takes_the_os_directory_without_a_check() {
        let mut pane = patient_pane();
        pane.os_query = mount_query;
        pane.dir_check = split_check;
        report(&mut pane, "/mnt/elsewhere");
        assert_eq!(pane.os_cwd().as_deref(), Some("/mnt/os"));
        assert!(!SPLIT_CHECKED.load(Ordering::SeqCst), "a split ran a check");

        let disk = SPLIT_DISK.lock();
        pane.cwd_state(Wait::Refresh(std::time::Instant::now()));
        while !SPLIT_CHECKED.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        for split in ["right after a refresh", "second"] {
            assert_eq!(pane.os_cwd().as_deref(), Some("/mnt/os"), "{split}");
        }
        drop(disk);
    }

    fn manifest_query(_: CwdQuery) -> Option<String> {
        Some(env!("CARGO_MANIFEST_DIR").into())
    }

    /// RV-117: without a report, what the user asks for takes the OS's
    /// directory, which no slow check can take away.
    #[test]
    fn a_user_action_without_a_report_needs_no_check() {
        let mount = HUNG_MOUNT.lock();
        let mut pane = patient_pane();
        pane.dir_check = hung_check;
        pane.os_query = manifest_query;
        assert_eq!(pane.cwd().as_deref(), Some(env!("CARGO_MANIFEST_DIR")), "new tab");
        let relative = candidate(&pane, "./Cargo.toml");
        let click = Wait::Action(Duration::from_secs(30));
        assert_eq!(pane.resolve_link(relative, click).map(|l| l.url).as_deref(), Some("./Cargo.toml"));
        drop(mount);
    }

    static LATE_DISK: Mutex<()> = Mutex::new(());

    fn late_check(_: &str) -> bool {
        let _wait = LATE_DISK.lock();
        true
    }

    /// RV-117: the inspector and a hover ask what the title refresh asks. A
    /// late answer one of them takes must still reach the next refresh, which
    /// sets the document icon.
    #[test]
    fn a_late_answer_is_not_used_up_by_the_inspector_or_a_hover() {
        for hover in [false, true] {
            let disk = LATE_DISK.lock();
            let mut pane = cat_pane(1);
            pane.dir_check = late_check;
            report(&mut pane, "/mnt/slow");
            let relative = candidate(&pane, "./file");
            let confirmed = Cwd::Confirmed("/mnt/slow".into());
            let now = || Wait::Refresh(std::time::Instant::now());
            assert_ne!(pane.cwd_state(now()), &confirmed, "the title refresh asks");
            drop(disk);
            let give_up = std::time::Instant::now() + Duration::from_secs(30);
            while pane.cached_cwd() != &confirmed {
                assert!(std::time::Instant::now() < give_up, "the late answer never came");
                if hover {
                    pane.resolve_link(relative.clone(), now());
                } else {
                    pane.cwd_state(now());
                }
                std::thread::yield_now();
            }
            // A new question would hang.
            let disk = LATE_DISK.lock();
            assert_eq!(pane.cwd_state(now()), &confirmed, "the next title refresh, hover: {hover}");
            drop(disk);
        }
    }

    fn candidate(pane: &Pane, text: &str) -> HyperlinkCandidate {
        let mut parser = vte::Parser::new();
        let mut grid = pane.grid.lock();
        for &byte in format!("\x1b[2K\r{text}").as_bytes() {
            grid.feed_byte(&mut parser, byte);
        }
        grid.find_hyperlink_candidate_at(0, 1).expect("a candidate")
    }

    #[test]
    fn a_hovered_path_is_looked_up_off_this_thread_and_others_at_once() {
        let mount = HUNG_MOUNT.lock();
        let mut pane = hung_pane();
        report(&mut pane, env!("CARGO_MANIFEST_DIR"));
        let soon = Wait::refresh;
        let relative = candidate(&pane, "./Cargo.toml");
        assert_eq!(pane.resolve_link(relative, soon()), None, "looking it up hangs");
        for text in ["/mnt/dead/file", "~/dead-file"] {
            let link = candidate(&pane, text);
            assert_eq!(pane.resolve_link(link, soon()).map(|l| l.url).as_deref(), Some(text));
        }
        drop(mount);
    }

    #[test]
    fn a_hovered_relative_path_resolves_on_a_healthy_disk() {
        let mut pane = patient_pane();
        report(&mut pane, env!("CARGO_MANIFEST_DIR"));
        let relative = candidate(&pane, "./Cargo.toml");
        let wait = Wait::Refresh(std::time::Instant::now() + Duration::from_secs(30));
        assert_eq!(pane.resolve_link(relative, wait).map(|l| l.url).as_deref(), Some("./Cargo.toml"));
    }

    /// A still pointer whose lookup was too slow has no link; the click asks
    /// again and waits, without taking the answer to the hover.
    #[test]
    fn a_click_finds_the_link_a_hover_missed() {
        static DISK: Mutex<()> = Mutex::new(());
        static LOOKUPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        /// The hover's lookup is slow and finds nothing; later ones succeed.
        fn check(path: &std::path::Path) -> bool {
            if LOOKUPS.fetch_add(1, Ordering::SeqCst) == 0 {
                let _wait = DISK.lock();
                return false;
            }
            path.exists()
        }
        let disk = DISK.lock();
        let mut pane = patient_pane();
        pane.path_check = check;
        report(&mut pane, env!("CARGO_MANIFEST_DIR"));
        // Confirmed beforehand, so only the path lookup is slow.
        pane.cwd();
        let relative = candidate(&pane, "./Cargo.toml");
        assert_eq!(pane.resolve_link(relative.clone(), Wait::refresh()), None);
        drop(disk);
        let click = Wait::Action(Duration::from_secs(30));
        assert_eq!(pane.resolve_link(relative, click).map(|l| l.url).as_deref(), Some("./Cargo.toml"));
    }

    #[test]
    fn a_reported_directory_that_exists_wins_over_the_os() {
        let mut pane = patient_pane();
        report(&mut pane, "/");
        assert_eq!(pane.cwd_state(Wait::Action(pane.probe_wait)), &Cwd::Confirmed("/".into()));
    }

    /// Until `dir` is where the pane's shell is.
    fn wait_for_shell_in(pane: &Pane, dir: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while pane.pty.cwd().as_deref() != Some(dir) {
            assert!(std::time::Instant::now() < deadline, "the shell never reached {dir}");
            std::thread::yield_now();
        }
    }

    static SLOW_DISK: Mutex<()> = Mutex::new(());
    static SLOW_CHECK_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn slow_check(path: &str) -> bool {
        SLOW_CHECK_ENTERED.store(true, Ordering::SeqCst);
        let _wait = SLOW_DISK.lock();
        is_dir(path)
    }

    /// One answer missed in `/usr`, then the shell moves to `/`. A refresh may
    /// still show the late answer; what the user asks for must not.
    #[test]
    fn a_late_answer_does_not_put_a_user_action_in_the_old_directory() {
        for refresh_picks_it_up in [false, true] {
            let disk = SLOW_DISK.lock();
            SLOW_CHECK_ENTERED.store(false, Ordering::SeqCst);
            let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", "cd /usr; read x; cd /; read y"], &[], (80, 24), (8, 16)).unwrap();
            let mut pane = Pane::new(1, Arc::new(Mutex::new(Grid::new(80, 24))), pty);
            wait_for_shell_in(&pane, "/usr");
            pane.dir_check = slow_check;
            // The check of this question is the slow one.
            pane.cwd_state(Wait::Action(Duration::ZERO));
            while !SLOW_CHECK_ENTERED.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            pane.pty.write(b"\n").unwrap();
            wait_for_shell_in(&pane, "/");
            drop(disk);
            pane.probe_wait = Duration::from_secs(30);
            if refresh_picks_it_up {
                while !matches!(pane.cwd_state(Wait::Refresh(std::time::Instant::now())), Cwd::Confirmed(_)) {
                    std::thread::yield_now();
                }
            }
            assert_eq!(pane.cwd().as_deref(), Some("/"), "new tab, refresh first: {refresh_picks_it_up}");
            assert_eq!(pane.os_cwd().as_deref(), Some("/"), "split, refresh first: {refresh_picks_it_up}");
        }
    }

    /// RV-110: a click waits for the directory only when the link needs it.
    #[test]
    fn only_a_relative_path_asks_for_the_directory_of_a_link() {
        let mut pane = patient_pane();
        report(&mut pane, "/");
        let link = |url: &str, is_path| Hyperlink { spans: Default::default(), url: url.into(), is_path };
        for (url, is_path) in [("https://example.com", false), ("/etc/hosts", true), ("~", true), ("~/notes", true)] {
            assert_eq!(pane.link_cwd(&link(url, is_path)), None, "{url}");
        }
        assert_eq!(pane.cwd_waits_asked(), Duration::ZERO);
        assert_eq!(pane.link_cwd(&link("./notes", true)).as_deref(), Some("/"));
    }

    /// New tabs, splits and the title all start from `cwd()`.
    #[test]
    fn a_removed_or_never_existing_report_gives_the_os_directory() {
        let dir = std::env::temp_dir().join(format!("litty-rv39-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // `spawn_program` returns before the child has entered its start
        // directory, so the pane's process moves to a known one and is waited for.
        let pty = Pty::spawn_program("/bin/sh", &["sh", "-c", "cd /usr; read x"], &[], (80, 24), (8, 16)).unwrap();
        let mut pane = Pane::new(1, Arc::new(Mutex::new(Grid::new(80, 24))), pty);
        pane.probe_wait = Duration::from_secs(30);
        wait_for_shell_in(&pane, "/usr");
        let os = pane.os_cwd().expect("directory of the pane's process");
        assert_eq!(os, "/usr");
        let reported = dir.to_str().unwrap();
        report(&mut pane, reported);
        assert_eq!(pane.cwd().as_deref(), Some(reported));
        std::fs::remove_dir(&dir).unwrap();
        for gone in [reported, "/litty/never/existed"] {
            report(&mut pane, gone);
            assert_eq!(pane.cwd().as_deref(), Some(os.as_str()), "{gone}");
        }
    }

    #[test]
    fn pane_selection_follows_identity_and_reveals_hidden_split() {
        let mut tab = Tab::new(10, cat_pane(1));
        tab.panes.push(cat_pane(2));
        tab.layout.split_pane(1, 2, crate::split::SplitDirection::Vertical);
        tab.zoomed_pane_id = Some(2);
        tab.bell = true;
        assert!(tab.select_pane(1));
        assert_eq!(tab.active_pane_id, 1);
        assert_eq!(tab.zoomed_pane_id, None);
        assert!(!tab.bell);
        let mut tabs = [Tab::new(20, cat_pane(3)), tab];
        tabs.swap(0, 1);
        assert_eq!(tabs.iter_mut().position(|tab| tab.select_pane(2)), Some(0));
        tabs[0].panes.retain(|pane| pane.id != 2);
        tabs[0].active_pane_id = 1;
        assert!(!tabs[0].select_pane(2));
        assert_eq!(tabs[0].active_pane_id, 1, "stale click must preserve selection");
    }

    #[test]
    fn render_buffers_allocate_only_when_growing() {
        let pane = |id| Pane::new(id, Arc::new(Mutex::new(Grid::new(80, 24))),
            Pty::spawn_in(80, 24, 8, 16, None, None).unwrap());
        let mut tab = Tab::new(1, pane(1));
        let mut rects = Vec::new();
        let mut render = Vec::new();
        tab.prepare_render_panes(160, 50, &mut rects, &mut render);
        let allocations = crate::test_alloc::allocations(|| {
            for _ in 0..1000 { tab.prepare_render_panes(160, 50, &mut rects, &mut render); }
        });
        assert_eq!(allocations, 0, "single-pane CPU render preparation");
        tab.layout.split_pane(1, 2, crate::split::SplitDirection::Vertical);
        tab.panes.push(pane(2));
        tab.prepare_render_panes(160, 50, &mut rects, &mut render);
        assert_eq!(rects.len(), 2);
        let allocations = crate::test_alloc::allocations(|| {
            for _ in 0..1000 { tab.prepare_render_panes(160, 50, &mut rects, &mut render); }
        });
        assert_eq!(allocations, 0, "split-pane CPU render preparation");
        tab.zoomed_pane_id = Some(2);
        tab.prepare_render_panes(160, 50, &mut rects, &mut render);
        assert_eq!(render.len(), 1);
        assert_eq!(render[0].id, 2);
        assert_eq!(render[0].rect.cols, 160);
        tab.zoomed_pane_id = Some(99); // stale zoom falls back to the split layout
        tab.prepare_render_panes(160, 50, &mut rects, &mut render);
        assert_eq!(render.len(), 2);
        render.clear();
    }

    /// 1 over 3 on the left, 2 on the right; layout order 1, 3, 2.
    fn three_panes() -> Tab {
        use crate::split::SplitDirection::{Horizontal, Vertical};
        let mut tab = Tab::new(1, cat_pane(1));
        tab.layout.split_pane(1, 2, Vertical);
        tab.layout.split_pane(1, 3, Horizontal);
        tab.panes.push(cat_pane(2));
        tab.panes.push(cat_pane(3));
        tab
    }

    fn assert_panes(tab: &Tab, ids: &[u64]) {
        let mut in_layout = Vec::new();
        tab.layout.all_pane_ids(&mut in_layout);
        assert_eq!(in_layout, ids);
        assert_eq!(tab.panes.len(), ids.len());
        assert!(ids.iter().all(|&id| tab.pane(id).is_some()));
    }

    #[test]
    fn closing_the_focused_pane_prefers_the_neighbor_to_the_left() {
        let mut tab = three_panes();
        tab.active_pane_id = 2;
        tab.remove_pane(2, 100, 40);
        // Pane 1, not pane 3 which precedes 2 in layout order.
        assert_eq!(tab.active_pane_id, 1);
        assert_panes(&tab, &[1, 3]);
    }

    #[test]
    fn closing_the_focused_pane_prefers_the_neighbor_above_in_nested_splits() {
        use crate::split::SplitDirection::{Horizontal, Vertical};
        // 1 and 2 side by side over 3.
        let mut tab = Tab::new(1, cat_pane(1));
        tab.layout.split_pane(1, 3, Horizontal);
        tab.layout.split_pane(1, 2, Vertical);
        tab.panes.push(cat_pane(2));
        tab.panes.push(cat_pane(3));
        tab.active_pane_id = 3;
        tab.remove_pane(3, 100, 40);
        // Pane 1 above, not pane 2 which precedes 3 in layout order.
        assert_eq!(tab.active_pane_id, 1);
        assert_panes(&tab, &[1, 2]);
    }

    #[test]
    fn closing_the_first_or_last_pane_in_order_focuses_its_neighbor() {
        use crate::split::SplitDirection::Vertical;
        for (closed, focused, left) in [(1, 2, [2, 3]), (3, 2, [1, 2])] {
            let mut tab = Tab::new(1, cat_pane(1));
            tab.layout.split_pane(1, 2, Vertical);
            tab.layout.split_pane(2, 3, Vertical);
            tab.panes.push(cat_pane(2));
            tab.panes.push(cat_pane(3));
            tab.active_pane_id = closed;
            tab.remove_pane(closed, 100, 40);
            assert_eq!(tab.active_pane_id, focused, "closing {closed}");
            assert_panes(&tab, &left);
        }
    }

    #[test]
    fn removing_an_unfocused_pane_keeps_the_focus() {
        let mut tab = three_panes();
        tab.active_pane_id = 3;
        tab.remove_pane(2, 100, 40);
        assert_eq!(tab.active_pane_id, 3);
        assert_panes(&tab, &[1, 3]);
    }

    #[test]
    fn closing_a_zoomed_pane_focuses_its_neighbor_in_the_split_layout() {
        let mut tab = three_panes();
        tab.active_pane_id = 2;
        tab.zoomed_pane_id = Some(2);
        tab.remove_pane(2, 100, 40);
        assert_eq!(tab.active_pane_id, 1);
        assert_eq!(tab.zoomed_pane_id, None);
        assert_panes(&tab, &[1, 3]);
    }

    #[test]
    fn removing_a_hidden_pane_keeps_the_zoomed_pane() {
        let mut tab = three_panes();
        tab.active_pane_id = 3;
        tab.zoomed_pane_id = Some(3);
        tab.remove_pane(2, 100, 40);
        assert_eq!(tab.active_pane_id, 3);
        assert_eq!(tab.zoomed_pane_id, Some(3));
        assert_panes(&tab, &[1, 3]);
    }
}

//! Tab and Split-Pane models, pane rect calculations and working directory tracking.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use parking_lot::Mutex;

use crate::terminal::grid::{Grid, Hyperlink};
use crate::terminal::pty::Pty;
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
    pub cached_cwd: Option<String>,
    pub last_cwd_check: std::time::Instant,
    pub cached_running: bool,
    pub last_running_check: std::time::Instant,
}

impl Pane {
    pub fn new(id: u64, grid: Arc<Mutex<Grid>>, pty: Pty) -> Self {
        let past = std::time::Instant::now() - std::time::Duration::from_secs(10);
        Pane {
            id,
            grid,
            pty,
            cached_cwd: None,
            last_cwd_check: past,
            cached_running: false,
            last_running_check: past,
        }
    }

    pub fn cwd(&mut self) -> Option<String> {
        if self.last_cwd_check.elapsed().as_millis() < 500 {
            return self.cached_cwd.clone();
        }
        // Prefer the directory the shell reports via OSC 7; fall back to asking the OS.
        let reported = self.grid.lock().reported_cwd.clone();
        self.cached_cwd = reported.filter(|d| std::path::Path::new(d).is_dir()).or_else(|| self.pty.cwd());
        self.last_cwd_check = std::time::Instant::now();
        self.cached_cwd.clone()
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

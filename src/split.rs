//! Split tree layout management for Ghostty-compatible terminal panes.
//!
//! Supports arbitrary recursive horizontal and vertical splits, pane focus,
//! directional navigation (left/right/up/down), split zoom (maximize),
//! ratio resizing, and equalization.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    Vertical,   // Left | Right (vertical divider)
    Horizontal, // Top / Bottom (horizontal divider)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub col: usize,
    pub row: usize,
    pub cols: usize,
    pub rows: usize,
}

pub use crate::render::PaneRect;

/// Bounds of a split ratio that a resize keypress can reach.
const MIN_RATIO: f32 = 0.15;
const MAX_RATIO: f32 = 0.85;

/// Cells of `total` given to a split's first child. `compute_rects` and
/// `adjust_ratio` must round the same way, or a press would move the divider
/// by zero or two cells.
fn first_cells(total: usize, ratio: f32) -> usize {
    let max = (total.saturating_sub(1) as f32).max(1.0);
    ((total as f32) * ratio).round().clamp(1.0, max) as usize
}

/// The areas of a split's two children, tiling `area` along `direction`.
fn child_areas(direction: SplitDirection, ratio: f32, area: Rect) -> (Rect, Rect) {
    match direction {
        SplitDirection::Vertical => {
            let first = first_cells(area.cols, ratio);
            let second = area.cols.saturating_sub(first).max(1);
            (Rect { cols: first, ..area }, Rect { col: area.col + first, cols: second, ..area })
        }
        SplitDirection::Horizontal => {
            let first = first_cells(area.rows, ratio);
            let second = area.rows.saturating_sub(first).max(1);
            (Rect { rows: first, ..area }, Rect { row: area.row + first, rows: second, ..area })
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SplitNode {
    Leaf(u64),
    Split {
        direction: SplitDirection,
        ratio: f32, // fraction of space given to first child (0.1..=0.9, default 0.5)
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    pub fn new_leaf(id: u64) -> Self {
        SplitNode::Leaf(id)
    }

    /// Recursively calculate bounding rectangles and divider borders for all leaf panes.
    pub fn compute_rects(&self, area: Rect, out: &mut Vec<PaneRect>) {
        match self {
            SplitNode::Leaf(id) => {
                out.push(PaneRect {
                    id: *id,
                    col: area.col,
                    row: area.row,
                    cols: area.cols,
                    rows: area.rows,
                    has_border_right: false,
                    has_border_bottom: false,
                });
            }
            SplitNode::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let (first_area, second_area) = child_areas(*direction, *ratio, area);
                let start_first = out.len();
                first.compute_rects(first_area, out);
                // Mark the divider on the leaves along the boundary between the children.
                for p in &mut out[start_first..] {
                    match direction {
                        SplitDirection::Vertical if p.col + p.cols == first_area.col + first_area.cols => {
                            p.has_border_right = true;
                        }
                        SplitDirection::Horizontal if p.row + p.rows == first_area.row + first_area.rows => {
                            p.has_border_bottom = true;
                        }
                        _ => {}
                    }
                }
                second.compute_rects(second_area, out);
            }
        }
    }

    /// Split a specific leaf pane into two. Returns true if target was found and split.
    pub fn split_pane(&mut self, target_id: u64, new_id: u64, direction: SplitDirection) -> bool {
        match self {
            SplitNode::Leaf(id) => {
                if *id == target_id {
                    *self = SplitNode::Split {
                        direction,
                        ratio: 0.5,
                        first: Box::new(SplitNode::Leaf(target_id)),
                        second: Box::new(SplitNode::Leaf(new_id)),
                    };
                    true
                } else {
                    false
                }
            }
            SplitNode::Split { first, second, .. } => {
                first.split_pane(target_id, new_id, direction)
                    || second.split_pane(target_id, new_id, direction)
            }
        }
    }

    /// Remove a pane from the tree. Returns true if removed, and the tree is simplified.
    pub fn remove_pane(&mut self, target_id: u64) -> bool {
        match self {
            SplitNode::Leaf(id) => *id == target_id,
            SplitNode::Split { first, second, .. } => {
                if let SplitNode::Leaf(id) = **first
                    && id == target_id {
                        *self = *second.clone();
                        return true;
                    }
                if let SplitNode::Leaf(id) = **second
                    && id == target_id {
                        *self = *first.clone();
                        return true;
                    }
                if first.remove_pane(target_id) {
                    return true;
                }
                if second.remove_pane(target_id) {
                    return true;
                }
                false
            }
        }
    }

    /// Collect all pane IDs in traversal order.
    pub fn all_pane_ids(&self, out: &mut Vec<u64>) {
        match self {
            SplitNode::Leaf(id) => out.push(*id),
            SplitNode::Split { first, second, .. } => {
                first.all_pane_ids(out);
                second.all_pane_ids(out);
            }
        }
    }

    pub fn contains(&self, target_id: u64) -> bool {
        match self {
            SplitNode::Leaf(id) => *id == target_id,
            SplitNode::Split { first, second, .. } => {
                first.contains(target_id) || second.contains(target_id)
            }
        }
    }

    /// Reset all split ratios to equal (0.5).
    pub fn equalize(&mut self) {
        if let SplitNode::Split {
            ratio,
            first,
            second,
            ..
        } = self
        {
            *ratio = 0.5;
            first.equalize();
            second.equalize();
        }
    }

    /// Move the divider of the innermost split that encloses `target_id` on
    /// the arrow's axis one cell in the arrow's direction, whichever side the
    /// pane is on. `area` is the cell area this node is laid out in, as passed
    /// to `compute_rects`. Returns false if no enclosing split has that axis.
    pub fn adjust_ratio(&mut self, target_id: u64, arrow: Direction, area: Rect) -> bool {
        let SplitNode::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        let (first_area, second_area) = child_areas(*direction, *ratio, area);
        if first.adjust_ratio(target_id, arrow, first_area) || second.adjust_ratio(target_id, arrow, second_area) {
            return true;
        }
        let (axis, forward) = match arrow {
            Direction::Left => (SplitDirection::Vertical, false),
            Direction::Right => (SplitDirection::Vertical, true),
            Direction::Up => (SplitDirection::Horizontal, false),
            Direction::Down => (SplitDirection::Horizontal, true),
        };
        if *direction != axis || !(first.contains(target_id) || second.contains(target_id)) {
            return false;
        }
        let span = match axis {
            SplitDirection::Vertical => area.cols,
            SplitDirection::Horizontal => area.rows,
        };
        if span < 2 {
            return true; // no cell boundary to move to
        }
        // `first_cells` keeps the current position in 1..span, so this never underflows.
        let current = first_cells(span, *ratio);
        let next = if forward { current + 1 } else { current - 1 };
        // On the cell boundary: the next press moves exactly one more cell,
        // and a window resize keeps the proportion.
        *ratio = (next as f32 / span as f32).clamp(MIN_RATIO, MAX_RATIO);
        true
    }
}

/// Find spatial neighbor pane in a given direction from the active pane.
pub fn find_directional_neighbor(
    rects: &[PaneRect],
    active_id: u64,
    direction: Direction,
) -> Option<u64> {
    let active = rects.iter().find(|p| p.id == active_id)?;
    let mut best: Option<(u64, usize)> = None;

    for p in rects {
        if p.id == active_id {
            continue;
        }
        match direction {
            Direction::Left => {
                if p.col + p.cols <= active.col {
                    // Check vertical overlap
                    let top = p.row.max(active.row);
                    let bot = (p.row + p.rows).min(active.row + active.rows);
                    if top < bot {
                        let dist = active.col - (p.col + p.cols);
                        if best.is_none_or(|(_, d)| dist < d) {
                            best = Some((p.id, dist));
                        }
                    }
                }
            }
            Direction::Right => {
                if p.col >= active.col + active.cols {
                    let top = p.row.max(active.row);
                    let bot = (p.row + p.rows).min(active.row + active.rows);
                    if top < bot {
                        let dist = p.col - (active.col + active.cols);
                        if best.is_none_or(|(_, d)| dist < d) {
                            best = Some((p.id, dist));
                        }
                    }
                }
            }
            Direction::Up => {
                if p.row + p.rows <= active.row {
                    let left = p.col.max(active.col);
                    let right = (p.col + p.cols).min(active.col + active.cols);
                    if left < right {
                        let dist = active.row - (p.row + p.rows);
                        if best.is_none_or(|(_, d)| dist < d) {
                            best = Some((p.id, dist));
                        }
                    }
                }
            }
            Direction::Down => {
                if p.row >= active.row + active.rows {
                    let left = p.col.max(active.col);
                    let right = (p.col + p.cols).min(active.col + active.cols);
                    if left < right {
                        let dist = p.row - (active.row + active.rows);
                        if best.is_none_or(|(_, d)| dist < d) {
                            best = Some((p.id, dist));
                        }
                    }
                }
            }
        }
    }

    best.map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_leaf() {
        let node = SplitNode::new_leaf(1);
        let area = Rect {
            col: 0,
            row: 0,
            cols: 100,
            rows: 50,
        };
        let mut rects = Vec::new();
        node.compute_rects(area, &mut rects);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].id, 1);
        assert_eq!(rects[0].cols, 100);
        assert_eq!(rects[0].rows, 50);
        assert!(!rects[0].has_border_right);
        assert!(!rects[0].has_border_bottom);
    }

    #[test]
    fn test_vertical_split() {
        let mut node = SplitNode::new_leaf(1);
        assert!(node.split_pane(1, 2, SplitDirection::Vertical));

        let area = Rect {
            col: 0,
            row: 0,
            cols: 100,
            rows: 50,
        };
        let mut rects = Vec::new();
        node.compute_rects(area, &mut rects);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].id, 1);
        assert_eq!(rects[0].col, 0);
        assert_eq!(rects[0].cols, 50);
        assert!(rects[0].has_border_right);
        assert!(!rects[0].has_border_bottom);

        assert_eq!(rects[1].id, 2);
        assert_eq!(rects[1].col, 50);
        assert_eq!(rects[1].cols, 50);
        assert!(!rects[1].has_border_right);

        // Directional navigation
        assert_eq!(
            find_directional_neighbor(&rects, 1, Direction::Right),
            Some(2)
        );
        assert_eq!(find_directional_neighbor(&rects, 2, Direction::Left), Some(1));
        assert_eq!(find_directional_neighbor(&rects, 1, Direction::Up), None);
    }

    #[test]
    fn test_horizontal_split() {
        let mut node = SplitNode::new_leaf(1);
        assert!(node.split_pane(1, 2, SplitDirection::Horizontal));

        let area = Rect {
            col: 0,
            row: 0,
            cols: 100,
            rows: 50,
        };
        let mut rects = Vec::new();
        node.compute_rects(area, &mut rects);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].id, 1);
        assert_eq!(rects[0].row, 0);
        assert_eq!(rects[0].rows, 25);
        assert!(rects[0].has_border_bottom);
        assert!(!rects[0].has_border_right);

        assert_eq!(rects[1].id, 2);
        assert_eq!(rects[1].row, 25);
        assert_eq!(rects[1].rows, 25);
        assert!(!rects[1].has_border_bottom);

        // Directional navigation
        assert_eq!(find_directional_neighbor(&rects, 1, Direction::Down), Some(2));
        assert_eq!(find_directional_neighbor(&rects, 2, Direction::Up), Some(1));
    }

    #[test]
    fn test_remove_pane() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);
        node.split_pane(2, 3, SplitDirection::Horizontal);

        assert!(node.remove_pane(2));
        let mut ids = Vec::new();
        node.all_pane_ids(&mut ids);
        assert_eq!(ids, vec![1, 3]);
    }

    #[test]
    fn test_remove_second_child_of_two_panes() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);

        // Crucial test: closing the second pane (id 2) must leave node as Leaf(1)
        assert!(node.remove_pane(2));
        assert_eq!(node, SplitNode::Leaf(1));
    }

    #[test]
    fn test_remove_first_child_of_two_panes() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);

        // Closing first pane (id 1) must leave node as Leaf(2)
        assert!(node.remove_pane(1));
        assert_eq!(node, SplitNode::Leaf(2));
    }

    #[test]
    fn test_adjust_ratio_nested_splits() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);
        node.split_pane(2, 3, SplitDirection::Horizontal);

        // 100x50: pane 1 | (2 / 3); the inner split spans 50 rows.
        assert!(node.adjust_ratio(2, Direction::Down, AREA));
        if let SplitNode::Split { ratio: root_ratio, second, .. } = &node {
            assert_eq!(*root_ratio, 0.5, "root ratio untouched when adjusting nested split");
            if let SplitNode::Split { ratio: inner_ratio, .. } = second.as_ref() {
                assert!((*inner_ratio - 26.0 / 50.0).abs() < 1e-6, "inner divider one row down: 26 of 50 rows");
            } else {
                panic!("second child should be Split");
            }
        } else {
            panic!("root should be Split");
        }

        // Adjusting pane 1 should adjust the root split
        assert!(node.adjust_ratio(1, Direction::Right, AREA));
        if let SplitNode::Split { ratio: root_ratio, .. } = &node {
            assert!((*root_ratio - 51.0 / 100.0).abs() < 1e-6, "root divider one column right: 51 of 100");
        }
    }

    /// The layout area the resize tests use.
    const AREA: Rect = Rect { col: 0, row: 0, cols: 100, rows: 50 };

    /// `(col, row)` origin of pane `probe` laid out in `area`.
    fn origin_in(node: &SplitNode, area: Rect, probe: u64) -> (usize, usize) {
        let mut rects = Vec::new();
        node.compute_rects(area, &mut rects);
        let pane = rects.iter().find(|p| p.id == probe).expect("probe pane exists");
        (pane.col, pane.row)
    }

    /// Press Cmd+Ctrl+arrow with `focused` active, as the macOS shortcut does,
    /// and return the resulting `(col, row)` origin of pane `probe`.
    fn origin_after_resize(node: &mut SplitNode, focused: u64, arrow: crate::input::NamedKey, probe: u64) -> (usize, usize) {
        use crate::keymap::{resolve, Action, Mods, Platform};

        let mods = Mods { ctrl: true, alt: false, shift: false, sup: true };
        let Some(Action::ResizeSplit(dir)) = resolve(Platform::MacOs, &crate::input::Key::Named(arrow), mods, false) else {
            panic!("Cmd+Ctrl+arrow should resize a split");
        };
        node.adjust_ratio(focused, dir, AREA);
        origin_in(node, AREA, probe)
    }

    #[test]
    fn test_resize_arrow_moves_divider_that_way_from_either_side() {
        use crate::input::NamedKey::{ArrowLeft, ArrowRight};

        for (focused, arrow, divider_col) in [(1, ArrowRight, 51), (1, ArrowLeft, 49), (2, ArrowRight, 51), (2, ArrowLeft, 49)] {
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Vertical);
            let (col, _) = origin_after_resize(&mut node, focused, arrow, 2);
            assert_eq!(col, divider_col, "pane {focused} focused, {arrow:?}: divider column");
        }
    }

    #[test]
    fn test_resize_up_down_leaves_side_by_side_divider() {
        use crate::input::NamedKey::{ArrowDown, ArrowUp};

        for (focused, arrow) in [(1, ArrowUp), (1, ArrowDown), (2, ArrowUp), (2, ArrowDown)] {
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Vertical);
            let (col, _) = origin_after_resize(&mut node, focused, arrow, 2);
            assert_eq!(col, 50, "pane {focused} focused, {arrow:?}: divider column");
        }
    }

    #[test]
    fn test_resize_left_right_in_stacked_split_moves_outer_divider() {
        use crate::input::NamedKey::{ArrowLeft, ArrowRight};

        for (focused, arrow, divider_col) in [(2, ArrowRight, 51), (2, ArrowLeft, 49), (3, ArrowRight, 51), (3, ArrowLeft, 49)] {
            // 1 | (2 / 3)
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Vertical);
            node.split_pane(2, 3, SplitDirection::Horizontal);
            let origin = origin_after_resize(&mut node, focused, arrow, 3);
            assert_eq!(origin, (divider_col, 25), "pane {focused} focused, {arrow:?}: origin of pane 3");
        }
    }

    #[test]
    fn test_resize_up_down_moves_stacked_divider_from_either_side() {
        use crate::input::NamedKey::{ArrowDown, ArrowUp};

        // 50 rows: the divider at row 25 moves one row.
        for (focused, arrow, divider_row) in [(1, ArrowUp, 24), (1, ArrowDown, 26), (2, ArrowUp, 24), (2, ArrowDown, 26)] {
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Horizontal);
            let (_, row) = origin_after_resize(&mut node, focused, arrow, 2);
            assert_eq!(row, divider_row, "pane {focused} focused, {arrow:?}: divider row");
        }
    }

    #[test]
    fn test_tiny_dimensions_clamp_no_panic() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);
        node.split_pane(2, 3, SplitDirection::Horizontal);

        for cols in [0, 1, 2] {
            for rows in [0, 1, 2] {
                let mut rects = Vec::new();
                node.compute_rects(Rect { col: 0, row: 0, cols, rows }, &mut rects);
                assert_eq!(rects.len(), 3);
            }
        }
    }

    /// The pane divider of a 50/50 split must sit on the boundary between two tabs.
    #[test]
    fn two_tab_boundary_aligns_with_the_vertical_split_divider() {
        for cols in [80usize, 81, 120, 121, 200, 201] {
            let mut rects = Vec::new();
            let node = SplitNode::Split {
                direction: SplitDirection::Vertical,
                ratio: 0.5,
                first: Box::new(SplitNode::Leaf(1)),
                second: Box::new(SplitNode::Leaf(2)),
            };
            node.compute_rects(Rect { col: 0, row: 0, cols, rows: 24 }, &mut rects);
            let divider_col = rects[0].cols;
            let (_, tab_boundary_col) = crate::render::renderer::tab_span(cols, 2, 0);
            assert_eq!(
                divider_col, tab_boundary_col,
                "cols {cols}: divider at column {divider_col}, tab boundary at {tab_boundary_col} \
                 ({} cells apart)",
                divider_col.abs_diff(tab_boundary_col)
            );
        }
    }

    #[test]
    fn resize_moves_the_divider_one_cell_per_press_at_any_width() {
        for cols in [80usize, 81, 100, 121, 200] {
            let area = Rect { col: 0, row: 0, cols, rows: 24 };
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Vertical);
            let (start, _) = origin_in(&node, area, 2);
            for press in 1..=5 {
                assert!(node.adjust_ratio(1, Direction::Right, area));
                assert_eq!(origin_in(&node, area, 2).0, start + press, "{cols} cols, right press {press}");
            }
            for press in 1..=10 {
                assert!(node.adjust_ratio(2, Direction::Left, area));
                assert_eq!(origin_in(&node, area, 2).0, start + 5 - press, "{cols} cols, left press {press}");
            }
        }
    }

    #[test]
    fn resize_steps_a_nested_split_by_one_of_its_own_cells() {
        // 100 cols: pane 1 | (2 | 3); the inner split spans 50 columns from col 50.
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);
        node.split_pane(2, 3, SplitDirection::Vertical);
        assert_eq!(origin_in(&node, AREA, 3), (75, 0));
        for _ in 0..10 {
            assert!(node.adjust_ratio(3, Direction::Right, AREA));
        }
        assert_eq!(origin_in(&node, AREA, 3), (85, 0), "ten presses move the inner divider ten columns");
        assert_eq!(origin_in(&node, AREA, 2), (50, 0), "the outer divider stays");
    }

    #[test]
    fn resize_stops_at_the_ratio_bounds() {
        let mut node = SplitNode::new_leaf(1);
        node.split_pane(1, 2, SplitDirection::Vertical);
        for _ in 0..60 {
            assert!(node.adjust_ratio(1, Direction::Left, AREA), "an enclosing split still exists");
        }
        assert_eq!(origin_in(&node, AREA, 2).0, 15, "stops at 15% of 100 columns");
        for _ in 0..100 {
            assert!(node.adjust_ratio(1, Direction::Right, AREA));
        }
        assert_eq!(origin_in(&node, AREA, 2).0, 85, "stops at 85% of 100 columns");
    }

    #[test]
    fn resize_in_a_tiny_area_does_not_panic() {
        for cols in [0usize, 1, 2] {
            let area = Rect { col: 0, row: 0, cols, rows: cols };
            let mut node = SplitNode::new_leaf(1);
            node.split_pane(1, 2, SplitDirection::Vertical);
            node.split_pane(2, 3, SplitDirection::Horizontal);
            for dir in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
                assert!(node.adjust_ratio(2, dir, area), "{cols} cells, {dir:?}");
            }
            let mut rects = Vec::new();
            node.compute_rects(area, &mut rects);
            assert_eq!(rects.len(), 3);
        }
    }
}

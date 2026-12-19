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

/// Share of a split that one resize keypress moves its divider by.
const RESIZE_STEP: f32 = 0.05;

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
            } => match direction {
                SplitDirection::Vertical => {
                    let max_cols = (area.cols.saturating_sub(1) as f32).max(1.0);
                    let first_cols = ((area.cols as f32) * ratio)
                        .round()
                        .clamp(1.0, max_cols)
                        as usize;
                    let second_cols = area.cols.saturating_sub(first_cols).max(1);

                    let first_area = Rect {
                        col: area.col,
                        row: area.row,
                        cols: first_cols,
                        rows: area.rows,
                    };
                    let second_area = Rect {
                        col: area.col + first_cols,
                        row: area.row,
                        cols: second_cols,
                        rows: area.rows,
                    };

                    let start_first = out.len();
                    first.compute_rects(first_area, out);
                    let end_first = out.len();
                    // Mark right border for leaves on the boundary between first and second
                    for p in &mut out[start_first..end_first] {
                        if p.col + p.cols == area.col + first_cols {
                            p.has_border_right = true;
                        }
                    }

                    second.compute_rects(second_area, out);
                }
                SplitDirection::Horizontal => {
                    let max_rows = (area.rows.saturating_sub(1) as f32).max(1.0);
                    let first_rows = ((area.rows as f32) * ratio)
                        .round()
                        .clamp(1.0, max_rows)
                        as usize;
                    let second_rows = area.rows.saturating_sub(first_rows).max(1);

                    let first_area = Rect {
                        col: area.col,
                        row: area.row,
                        cols: area.cols,
                        rows: first_rows,
                    };
                    let second_area = Rect {
                        col: area.col,
                        row: area.row + first_rows,
                        cols: area.cols,
                        rows: second_rows,
                    };

                    let start_first = out.len();
                    first.compute_rects(first_area, out);
                    let end_first = out.len();
                    // Mark bottom border for leaves on the boundary between first and second
                    for p in &mut out[start_first..end_first] {
                        if p.row + p.rows == area.row + first_rows {
                            p.has_border_bottom = true;
                        }
                    }

                    second.compute_rects(second_area, out);
                }
            },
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

    /// Move a divider of `target_id` towards `arrow`: that of the innermost
    /// enclosing split on the arrow's axis, whichever side the pane is on.
    /// Returns false if no enclosing split has that axis.
    pub fn adjust_ratio(&mut self, target_id: u64, arrow: Direction) -> bool {
        let SplitNode::Split {
            direction,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        if first.adjust_ratio(target_id, arrow) || second.adjust_ratio(target_id, arrow) {
            return true;
        }
        let (axis, step) = match arrow {
            Direction::Left => (SplitDirection::Vertical, -RESIZE_STEP),
            Direction::Right => (SplitDirection::Vertical, RESIZE_STEP),
            Direction::Up => (SplitDirection::Horizontal, -RESIZE_STEP),
            Direction::Down => (SplitDirection::Horizontal, RESIZE_STEP),
        };
        if *direction != axis || !(first.contains(target_id) || second.contains(target_id)) {
            return false;
        }
        *ratio = (*ratio + step).clamp(0.15, 0.85);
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

        // Adjusting pane 2 should adjust the inner split between 2 and 3, not root
        assert!(node.adjust_ratio(2, Direction::Down));
        if let SplitNode::Split { ratio: root_ratio, second, .. } = &node {
            assert_eq!(*root_ratio, 0.5, "root ratio untouched when adjusting nested split");
            if let SplitNode::Split { ratio: inner_ratio, .. } = second.as_ref() {
                assert!((*inner_ratio - 0.55).abs() < 1e-4, "inner ratio adjusted to 0.55");
            } else {
                panic!("second child should be Split");
            }
        } else {
            panic!("root should be Split");
        }

        // Adjusting pane 1 should adjust the root split
        assert!(node.adjust_ratio(1, Direction::Right));
        if let SplitNode::Split { ratio: root_ratio, .. } = &node {
            assert!((*root_ratio - 0.55).abs() < 1e-4, "root ratio adjusted to 0.55");
        }
    }

    /// Press Cmd+Ctrl+arrow with `focused` active, as the macOS shortcut does,
    /// and return the resulting `(col, row)` origin of pane `probe`.
    fn origin_after_resize(node: &mut SplitNode, focused: u64, arrow: crate::input::NamedKey, probe: u64) -> (usize, usize) {
        use crate::keymap::{resolve, Action, Mods, Platform};

        let mods = Mods { ctrl: true, alt: false, shift: false, sup: true };
        let Some(Action::ResizeSplit(dir)) = resolve(Platform::MacOs, &crate::input::Key::Named(arrow), mods, false) else {
            panic!("Cmd+Ctrl+arrow should resize a split");
        };
        node.adjust_ratio(focused, dir);

        let mut rects = Vec::new();
        node.compute_rects(Rect { col: 0, row: 0, cols: 100, rows: 50 }, &mut rects);
        let pane = rects.iter().find(|p| p.id == probe).expect("probe pane exists");
        (pane.col, pane.row)
    }

    #[test]
    fn test_resize_arrow_moves_divider_that_way_from_either_side() {
        use crate::input::NamedKey::{ArrowLeft, ArrowRight};

        for (focused, arrow, divider_col) in [(1, ArrowRight, 55), (1, ArrowLeft, 45), (2, ArrowRight, 55), (2, ArrowLeft, 45)] {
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

        for (focused, arrow, divider_col) in [(2, ArrowRight, 55), (2, ArrowLeft, 45), (3, ArrowRight, 55), (3, ArrowLeft, 45)] {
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

        // 50 rows: 0.45 and 0.55 round to 23 and 28.
        for (focused, arrow, divider_row) in [(1, ArrowUp, 23), (1, ArrowDown, 28), (2, ArrowUp, 23), (2, ArrowDown, 28)] {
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
}

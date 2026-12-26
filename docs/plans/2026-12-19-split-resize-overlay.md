# Split Resize Step and Size Overlay Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** Two changes to split resizing.
- `Cmd+Ctrl+Arrow` / `resize_split:<dir>` moves the divider by exactly one cell: one column for Left/Right, one row for Up/Down. Today it moves by 5% of the split.
- After a user resize, each visible pane whose grid size changed shows a Ghostty-style `cols × rows` label (e.g. `80 × 24`) centred in the pane. A user resize means the split divider keys (`Cmd+Ctrl+Arrow` / `resize_split`) or dragging the window edge; equalize splits shows no label. The label disappears 750 ms after the last resize.

**Architecture:**
- `src/split.rs`: `SplitNode::adjust_ratio` takes the layout's cell area. It finds the innermost enclosing split on the arrow's axis, works out that split's own cell span (the same `child_areas` recursion `compute_rects` uses), and sets the ratio to `(first_cells ± 1) / span`. That value lands exactly on a cell boundary, clamped to the existing 0.15–0.85 bounds.
- `src/app/resize_overlay.rs` (new, pure): `ResizeOverlay` holds the labelled pane ids and the hide deadline.
  - `resize_tab` records each pane whose grid size changed. It does this only when called from `sync_size_after_user_resize`, which is wired to `resize_active_split` and `WindowEvent::Resized`.
  - `about_to_wait` hides the labels at the deadline and merges the deadline into `ControlFlow::WaitUntil`, so idle CPU stays 0% once the labels are gone.
- `src/render/renderer/ui/resize_label.rs` (new): a one-row label (dark translucent background, one cell of padding each side, no border, as in the user's Ghostty recording), drawn as cell instances by `collect_overlays` for the panes whose ids `render_panes` receives in its new `resize_labels: &[u64]` argument. The text is formatted into the stack `Label`, so nothing is allocated per frame.
- Layering is unchanged: `render` receives plain pane ids from `app`.

No ADR: the user chose the behavior in chat on 2026-12-19, and the design stays inside existing module boundaries.

**Tech Stack:** Rust; existing overlay builders (`ui::Cells`, `ui::Label`, `Atlas::glyph_slots`); winit-style `ControlFlow::WaitUntil` through `about_to_wait`.

**Branch:** `fix/split-resize-overlay`, from `origin/main` at `ebe546a`. The user treats this as a fix for behavior the splits should always have had (chat, 2026-12-19), so the commits use `fix(...)`.

**Plan review:** Approved, round 2 (round 1: 1 Critical + 3 Important, all fixed; Task 2 revised to the video's one-row label during round 2 and covered by it); rejected: none

## Confirmed Requirements
The user answered these in chat on 2026-12-19:
1. Each keypress moves the divider by exactly one cell: Left/Right one column, Up/Down one row. The number in `resize_split:left,10` stays ignored.
2. The overlay shows on every pane whose size changed: both sides of the divider, and nested panes inside the resized side.
3. The overlay shows on split resize and on window resize.
4. The format is columns × rows, e.g. `80 × 24`, with no labels or prefixes.
5. There is no new config key. The label hides 750 ms after the last resize (Ghostty's default `resize-overlay-duration`). The user accepted this in the format question's text.
6. `equalize_splits` (`Cmd+Ctrl+=` / `Cmd+Option+=`) shows no label. Of the split actions, only `Cmd+Ctrl+Arrow` (`resize_split`) does.

## Decision Log
- The step is 1 cell per press, the overlay appears on split and window resize, and the format is `cols × rows`. Decided by the user in chat on 2026-12-19. Not posted: no ticket; the PR description carries it.
- `equalize_splits` shows no overlay; only `Cmd+Ctrl+Arrow` does. Decided by the user in chat on 2026-12-19. Not posted: no ticket.
- Treated as a fix (branch `fix/split-resize-overlay`, `fix(...)` commits): the user said the behavior should always have existed (chat, 2026-12-19). Not posted: no ticket.
- Expected look and timing follow the user's Ghostty recording `~/Desktop/Screen Recording 2026-12-19 at 21.02.17.mov` (chat, 2026-12-19). Not posted: no ticket.

## Scope Map
Invariant: a `Cmd+Ctrl+Arrow` split resize, or any window resize after the window's first frame, labels exactly the visible panes whose grid size changed, and no other code path labels anything; each split-resize keypress moves that split's divider by one cell, unless the ratio bound stops it.

| Path | In / out |
|---|---|
| `resize_active_split` (`src/app/tabs.rs:428`), the keybinding / `resize_split` action | in (Task 1 step, Task 3 label) |
| `equalize_splits` (`src/app/tabs.rs:414`) | out (user excluded, Confirmed Requirement 6): keeps plain `sync_size`; E2E item 5 in Task 4 |
| `WindowEvent::Resized` (`src/app/window_event.rs:67-73`), window drag, native fullscreen | in (Task 3) |
| `Resized` the user did not drag: the macOS native tab bar appearing or disappearing (`macos-native-tabs`, `src/app/actions.rs:98`), `keep_config_size`'s `request_inner_size` after a DPI change (`src/app/window.rs:851-857`), fullscreen | in, intended (Task 3): each one is a window resize that changes pane sizes, and Ghostty's `after-first` labels any resize after the first. Task 4 E2E item 10 |
| First sizing of a new window (startup, `Cmd+N`, tab tear-off) | out by design: guarded by `State::first_frame`, like Ghostty's `after-first`. E2E check in Task 4 |
| `ScaleFactorChanged` (`window_event.rs:~85-93`), font zoom (`zoom`), new split, close pane, toggle split zoom, tab switch, config reload | out (follow-up: label on these too if wanted; outside requested scope). They keep calling plain `sync_size` |
| Background tabs resized later by `sync_all_tabs` | out: not visible; `resize_tab` gets `None` there |
| Mouse drag of a divider | out: not implemented in code (`grep -rn -i "divider\|ratio =" src/app src/mouse.rs src/tab.rs` finds nothing); `docs/plans/2026-11-23-full-test-plan.md:208` (B-16) claims it. Follow-up: check B-16 |
| `resize_split:<dir>,<n>` amount | out (user decision 1: stays ignored) |
| Linux (`Super+Ctrl+Arrows`, `Ctrl+Alt+Shift+Arrows`) | in: same code path, nothing platform-specific; checked by `cargo check --target x86_64-unknown-linux-gnu` |

## Impact Map
| Changed shared symbol | Caller | Before / after | Status |
|---|---|---|---|
| `SplitNode::adjust_ratio(target, arrow)` → `(target, arrow, area: Rect)` | `resize_active_split` (`tabs.rs:436`) | before: ±0.05 of the ratio; after: ±1 cell of the enclosing split | intended (Task 1, `resize_moves_the_divider_one_cell_per_press_at_any_width`) |
| same | `split.rs` tests `test_adjust_ratio_nested_splits`, `origin_after_resize` (and the 4 tests using it) | expectations tied to 0.05 (55/45, rows 23/28) become ±1 cell (51/49, rows 24/26) | intended (Task 1): new behavior, not a weakened test |
| `SplitNode::compute_rects` (now via `child_areas` / `first_cells`) | `Tab::compute_pane_rects_into` (`tab.rs:~136-156`), tab strip alignment (`ui/tab_bar.rs:278` doc) | unchanged: same rounding and clamping, refactored into helpers | unchanged (pinned by the existing `test_vertical_split`, `test_horizontal_split`, `test_tiny_dimensions_clamp_no_panic`, `two_tab_boundary_aligns_with_the_vertical_split_divider`) |
| `resize_tab(…, winch, now)` → `(…, winch, overlay: Option<&mut ResizeOverlay>, now)` | `src/app/window.rs` `mod resize_tests` (`resize_tab_resizes_that_tab_only_and_reports_changes`, 3 calls at ~982–986) | gets `None`: behavior and assertions unchanged | unchanged (Task 3 updates the calls; the test still pins the old behavior) |
| same | `sync_size` / `sync_size_after_user_resize` (`window.rs:690`), `sync_all_tabs` (`window.rs:~712`) | `sync_all_tabs` and plain `sync_size` pass `None`, so their behavior is unchanged | intended (Task 3, `resize_tab_labels_only_panes_whose_size_changed`) |
| `Renderer::render_panes(…, inspector)` → `(…, inspector, resize_labels: &[u64])` | `render_active` (`window.rs:617`, the only caller) | passes `&[]` in Task 2, then `s.resize_overlay.panes()` in Task 3 | intended (Tasks 2–3) |
| `Renderer::collect_overlays(ctx, …)` → `(panes, ctx, …)` | `render_panes` (`frame.rs:~177`) | also draws the size labels, under the other overlays | intended (Task 2) |
| `RenderPane::id` `#[allow(dead_code)]` (`renderer/mod.rs:30`) | — | now read by `resize_label::labelled`; the allow is dead and removed | intended (Task 2) |

## Existing Data & States
| State | Behavior | Task / test |
|---|---|---|
| Saved ratios not on a cell boundary (0.5 on an odd span, or after a window resize) | The first press snaps to the boundary one cell away from the current rounded position (81 cols at 0.5: 41 → 42) | Task 1, `resize_moves_the_divider_one_cell_per_press_at_any_width` (cols 81, 121) |
| A ratio already at 0.15 / 0.85 | A press toward the bound changes nothing and still returns `true` (an enclosing split exists), as today | Task 1, `resize_stops_at_the_ratio_bounds` |
| A split span under 2 cells | The ratio is untouched, no panic, returns `true` | Task 1, `resize_in_a_tiny_area_does_not_panic` |
| A tab zoomed to one pane (`zoomed_pane_id`) | The hidden layout ratio still moves by one cell of the full layout area (today it moves 5%). No visible pane changes size, so no label | Task 1 (area = full layout); Task 3 (only changed grids are labelled) |
| Labels showing when the user switches tab, closes a pane or opens the inspector | Ids that are not in the drawn tab draw nothing; the labels hide at the deadline. The inspector and find box draw over them | Task 2 `labelled_picks_only_listed_panes`; Task 3 `ResizeOverlay` tests |
| A window occluded or minimized while labels show | The deadline is still processed (before the `occluded` skip), so labels never get stuck and the event loop goes back to `Wait` | Task 3 wiring; E2E in Task 4 |

## Global Constraints
- Project rules: `/Users/dev/Desktop/litty-terminal/CLAUDE.md`.
  - Zero heap allocation in the render loop, so the label uses `ui::Label`.
  - 0% idle CPU: no deadline remains once the labels are hidden.
  - Never hold a grid lock during blocking I/O. `resize_tab` already releases it before `pty.resize`; keep it so.
  - Layering: `render` gets `&[u64]`, no `app` types.
- Global rules: `/Users/dev/.claude/CLAUDE.md` (Coding Rules, Testing, Before reporting done).
- Platform parity: there is no OS-specific code, and both targets must compile.
- Verification, from the project CLAUDE.md, run outside the sandbox for PTY tests:
  - `cargo check`
  - `cargo check --target x86_64-unknown-linux-gnu`
  - `cargo test`
  - `cargo clippy --all-targets -- -D warnings`
  - `git diff --check`
- GPU tests are `#[ignore]` and run explicitly on macOS: `cargo test --bin litty resize_label_draws -- --ignored` and `cargo test --bin litty warm_overlay_builders_do_not_allocate -- --ignored`. CI runs a named list of them on Linux (Xvfb, lavapipe; `.github/workflows/ci.yml:117-125`); Task 2 adds the new one to that list.
- The crate is bin-only (`Cargo.toml:8` `[[bin]]`), so test commands use `--bin litty`, never `--lib`.
- Commits: only when the user asks. Every task ends with a `Ready to commit` checkpoint; each commit must build and pass on its own. Stage files explicitly.

## Technical Defaults
- **Label box.** One row with one space of padding each side of the text and no border, on the inspector / find box background `0x1819_2490`, with text `0xF2F2_F780`. Reason: it matches the user's recording of Ghostty (`~/Desktop/Screen Recording 2026-12-19 at 21.02.17.mov`): a small dark translucent pill, no border, tight padding, centred in each pane. Pixel-rounded corners are out: overlays are cell instances.
- **Centring.** Over the pane's content area, excluding its divider column/row (`has_border_right` / `has_border_bottom`). If the box does not fit, it is not drawn. Reason: the label stays inside the pane and never covers a divider.
- **Label numbers.** The pane's grid size (`PaneRect.cols/rows`, which `resize_tab` gives the grid and the PTY). Reason: it equals `tput cols` / `tput lines` in that pane.
- **Draw order.** The size label is drawn first in `collect_overlays`, so the link preview, find box, history popup, preedit and inspector draw over it. Reason: those are interactive.
- **After-first guard.** `!s.first_frame`. Reason: the closest existing "the window has been shown" signal (`window.rs:650`).
- **Ratio bounds.** They stay 0.15–0.85 (`MIN_RATIO` / `MAX_RATIO`, replacing `RESIZE_STEP`). Reason: unchanged behavior at the edges.
- **README.md.** Unchanged: it does not describe split resizing; the user guide does (`docs/guide/shortcuts.md`, `keybinding-actions.md`, `features.md`). `ROADMAP.md` has no item for this.

## Risks & Rollback
- **Startup label.** winit may deliver a `Resized` after the first frame on macOS, so a label would show when a window opens. Mitigation: the Task 4 E2E check opens new windows. If a label appears, report it as a deviation; do not invent a different guard.
- **Redraw.** Labels could stay drawn after hiding. Mitigation: the hide path calls `renderer.invalidate()` + `request_redraw()`, and showing goes through `invalidate()` (split) or `renderer.resize` (window), both of which set `force_full`.
- **Behavior change.** Users used to 5% steps now need more presses. That is intended (user decision 1).
- **Non-drag window resizes.** The native tab bar appearing, or a DPI change on a config-sized window, labels the panes. That is intended, as in Ghostty (Scope Map). If the user finds it noisy, the follow-up is to pass the label flag only from a user drag.
- **Accepted rendering details.** The text cursor (drawn by uniforms) can show over the label box when it falls inside it. The label is not snapped for fractional scroll. Both last at most 750 ms.
- **Unverified on Linux.** The startup guard is only E2E-checked on macOS; on Linux a startup label would go unnoticed. The Task 4 report must say so.
- **Rollback.** Revert the branch's commits. There is no persisted data, config or format change.

### Task 1: Move the split divider by exactly one cell per press
**Type:** feature · **Test level:** unit

**Files:**
- `src/split.rs` (lines 31–32 `RESIZE_STEP`; 51–135 `compute_rects`; 223–251 `adjust_ratio`; tests 442–535)
- `src/app/tabs.rs` (428–441 `resize_active_split`)

**Interfaces:**
- Produces: `pub fn adjust_ratio(&mut self, target_id: u64, arrow: Direction, area: Rect) -> bool`
- Produces, private: `fn first_cells(total: usize, ratio: f32) -> usize` and `fn child_areas(direction: SplitDirection, ratio: f32, area: Rect) -> (Rect, Rect)`
- Consumes: `Renderer::grid_size_for_tabs(bands) -> (usize, usize)`, `State::bands()`

- [x] **Update the existing tests to the new signature and one-cell expectations, and add the new tests.** In `src/split.rs` `mod tests`, make these changes:
  - `test_adjust_ratio_nested_splits`: replace the body after the two `split_pane` calls with:

```rust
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
```

  - Add above `origin_after_resize`:

```rust
    /// The layout area the resize tests use.
    const AREA: Rect = Rect { col: 0, row: 0, cols: 100, rows: 50 };

    /// `(col, row)` origin of pane `probe` laid out in `area`.
    fn origin_in(node: &SplitNode, area: Rect, probe: u64) -> (usize, usize) {
        let mut rects = Vec::new();
        node.compute_rects(area, &mut rects);
        let pane = rects.iter().find(|p| p.id == probe).expect("probe pane exists");
        (pane.col, pane.row)
    }
```

  - In `origin_after_resize`, replace everything from `node.adjust_ratio(focused, dir);` to the end with:

```rust
        node.adjust_ratio(focused, dir, AREA);
        origin_in(node, AREA, probe)
```

  - Expected values in the existing tests:
    - `test_resize_arrow_moves_divider_that_way_from_either_side`: the array becomes `[(1, ArrowRight, 51), (1, ArrowLeft, 49), (2, ArrowRight, 51), (2, ArrowLeft, 49)]`.
    - `test_resize_left_right_in_stacked_split_moves_outer_divider`: the array becomes `[(2, ArrowRight, 51), (2, ArrowLeft, 49), (3, ArrowRight, 51), (3, ArrowLeft, 49)]`.
    - `test_resize_up_down_moves_stacked_divider_from_either_side`: replace the comment with `// 50 rows: the divider at row 25 moves one row.` and the array becomes `[(1, ArrowUp, 24), (1, ArrowDown, 26), (2, ArrowUp, 24), (2, ArrowDown, 26)]`.
    - `test_resize_up_down_leaves_side_by_side_divider`: unchanged, still 50.
  - Add these new tests at the end of `mod tests`:

```rust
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
```

  `Direction` derives `Debug` (`src/split.rs:13`).
- [x] **Run `cargo test --bin litty split::` and expect a FAIL.** It is a compile error: `adjust_ratio` takes 2 arguments, but 3 are given.
- [x] **Implement in `src/split.rs`.**
  - Replace lines 31–32 with:

```rust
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
```

  - Replace the whole `SplitNode::Split { … } => match direction { … }` arm of `compute_rects` (lines ~64–135) with:

```rust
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
```

  - Replace `adjust_ratio` (its doc comment from `/// … enclosing split on the arrow's axis` through the closing brace, lines ~223–251) with:

```rust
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
```

  - In `src/app/tabs.rs`, replace `resize_active_split` with:

```rust
pub(super) fn resize_active_split(s: &mut State, dir: Direction) {
    if s.tabs.is_empty() {
        return;
    }
    // The area `sync_size` lays the tab out in, so one press is one cell.
    let (cols, rows) = s.renderer.grid_size_for_tabs(s.bands());
    let area = split::Rect { col: 0, row: 0, cols, rows };
    let tab = &mut s.tabs[s.active];
    if tab.panes.len() <= 1 {
        return;
    }
    if tab.layout.adjust_ratio(tab.active_pane_id, dir, area) {
        sync_size(s);
        s.renderer.invalidate();
        s.window.request_redraw();
    }
}
```

    `split` is already imported at `tabs.rs:13`.
- [x] **Run `cargo test --bin litty split::` and expect a PASS** (all split tests, old and new). Then run `cargo clippy --all-targets -- -D warnings` and expect no warnings: `RESIZE_STEP` is gone, and no dead code is left.
- [x] **Wiring check.** The fact that `resize_active_split` passes the `sync_size` area cannot be unit tested: there is no `State` without a window (`src/test_window.rs` is Linux-only and makes only a native window). Task 4's E2E step covers it: `tput cols` must change by 1 per press.
- [x] **Ready to commit:** `src/split.rs src/app/tabs.rs` — `fix(split): move the divider one cell per resize keypress`

### Task 2: Draw a centred `cols × rows` label in listed panes
**Type:** feature · **Test level:** unit (geometry, text, selection) + GPU integration (`#[ignore]`, run explicitly)

**Files:**
- `src/render/renderer/ui/resize_label.rs` (new)
- `src/render/renderer/ui/mod.rs` (lines 9–15 module list; the GPU test after line ~141)
- `src/render/renderer/frame.rs` (84–90 `OverlayInputs`; 107–117 `render_panes` signature; ~177 the `collect_overlays` call; 438–447 `collect_overlays`)
- `src/render/renderer/mod.rs` (line 30 `#[allow(dead_code)]` on `RenderPane::id`)
- `.github/workflows/ci.yml` (lines 117–125, the named `--include-ignored` test list)
- `src/app/window.rs` (617–626 the `render_panes` call)

**Interfaces:**
- Produces:
  - `pub(in crate::render::renderer) fn text(rect: &PaneRect) -> Label`
  - `pub(in crate::render::renderer) fn geometry(rect: &PaneRect, top_rows: usize, text_cols: usize) -> Option<(usize, usize, usize)>`
  - `pub(in crate::render::renderer) fn labelled<'a>(panes: &'a [RenderPane], ids: &'a [u64]) -> impl Iterator<Item = &'a PaneRect> + 'a`
  - `pub(in crate::render::renderer) fn build(cells: &mut Cells, top_rows: usize, total_rows: usize, rect: &PaneRect, dirty: &mut DirtyRows)`
  - `Renderer::render_panes(…, inspector: Option<&[String]>, resize_labels: &[u64])`
- Consumes: `ui::{Cells, DirtyRows, Label}`, `Atlas::glyph_slots(queue, cp: u32, width: usize, style) -> (u16, u16)`, `crate::terminal::grid::char_width`

- [x] **Write the failing tests.** Create `src/render/renderer/ui/resize_label.rs` containing only the module doc, the imports and this test module:

```rust
//! Pane size label ("80 × 24") centred in a pane after a user resize.

#[cfg(test)]
mod tests {
    use super::{geometry, labelled, text};
    use crate::render::renderer::RenderPane;
    use crate::render::PaneRect;
    use crate::terminal::grid::Grid;

    fn rect(id: u64, col: usize, cols: usize, rows: usize, borders: bool) -> PaneRect {
        PaneRect { id, col, row: 0, cols, rows, has_border_right: borders, has_border_bottom: borders }
    }

    #[test]
    fn text_is_columns_by_rows() {
        assert_eq!(text(&rect(1, 0, 80, 24, false)).as_str(), "80 × 24");
        assert_eq!(text(&rect(1, 0, 132, 7, true)).as_str(), "132 × 7");
    }

    #[test]
    fn geometry_centres_the_box_in_the_pane_content() {
        // 7 text cells + 2 padding cells = 9 wide, 1 row tall.
        assert_eq!(geometry(&rect(1, 10, 81, 25, false), 1, 7), Some((10 + 36, 1 + 12, 9)));
        // The divider column and row are not content: 80 x 24 to centre in.
        assert_eq!(geometry(&rect(1, 10, 81, 25, true), 1, 7), Some((10 + 35, 1 + 11, 9)));
    }

    #[test]
    fn geometry_needs_room_for_the_whole_box() {
        assert_eq!(geometry(&rect(1, 4, 9, 1, false), 2, 7), Some((4, 2, 9)), "exact fit");
        assert_eq!(geometry(&rect(1, 4, 8, 1, false), 2, 7), None, "one column short");
        assert_eq!(geometry(&rect(1, 4, 9, 0, false), 2, 7), None, "no row");
        assert_eq!(geometry(&rect(1, 4, 10, 1, true), 2, 7), None, "the divider row takes the only row");
        assert_eq!(geometry(&rect(1, 0, 0, 0, true), 0, 7), None, "empty pane");
    }

    #[test]
    fn labelled_picks_only_listed_panes() {
        let pane = |id: u64| RenderPane {
            id,
            grid: std::sync::Arc::new(parking_lot::Mutex::new(Grid::new(4, 2))),
            rect: rect(id, id as usize * 10, 10, 5, false),
            is_active: id == 1,
        };
        let panes = [pane(1), pane(2), pane(3)];
        let ids: Vec<u64> = labelled(&panes, &[3, 1]).map(|r| r.id).collect();
        assert_eq!(ids, [1, 3], "listed panes, in drawing order");
        assert_eq!(labelled(&panes, &[]).count(), 0);
        assert_eq!(labelled(&panes, &[9]).count(), 0, "a pane of another tab draws nothing");
    }
}
```

  - Add `pub(super) mod resize_label;` to the module list in `ui/mod.rs` (alphabetically, after `preedit`).
  - Add this GPU test right after `warm_overlay_builders_do_not_allocate`'s closing brace in `ui/mod.rs`:

```rust
#[cfg(test)]
#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn resize_label_draws_the_size_centred_in_its_pane() {
    use crate::render::atlas::{load_font, Atlas, GlyphStyle};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    const SENTINEL: Instance = Instance { glyph: 7, fg: 0x1111_1180, bg: 0x2222_2280 };
    let mut instances = vec![SENTINEL; 160 * 40];
    let mut dirty = DirtyRows::NONE;
    let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 160 };
    let rect = crate::render::PaneRect { id: 1, col: 10, row: 0, cols: 80, rows: 24, has_border_right: false, has_border_bottom: false };
    let label = resize_label::text(&rect);
    let text_cols = label.as_str().chars().map(|c| char_width(c).max(1)).sum();
    let (x0, y0, w) = resize_label::geometry(&rect, 1, text_cols).expect("an 80x24 pane holds the label");

    for _ in 0..3 {
        resize_label::build(&mut cells, 1, 40, &rect, &mut dirty);
    }
    assert_eq!(crate::test_alloc::allocations(|| resize_label::build(&mut cells, 1, 40, &rect, &mut dirty)), 0);

    let glyph = |cells: &mut Cells, ch: char| u32::from(cells.atlas.glyph_slots(cells.queue, ch as u32, 1, GlyphStyle::default()).0);
    let at = |cells: &Cells, x: usize, y: usize| { let i = cells.instances[y * 160 + x]; (i.glyph, i.fg, i.bg) };
    let pad = (glyph(&mut cells, ' '), 0xF2F2_F780, 0x1819_2490);
    assert_eq!(at(&cells, x0, y0), pad, "left padding");
    assert_eq!(at(&cells, x0 + 1, y0), (glyph(&mut cells, '8'), 0xF2F2_F780, 0x1819_2490));
    assert_eq!(at(&cells, x0 + 2, y0).0, glyph(&mut cells, '0'));
    assert_eq!(at(&cells, x0 + w - 1, y0), pad, "right padding");
    let untouched = (SENTINEL.glyph, SENTINEL.fg, SENTINEL.bg);
    assert_eq!(at(&cells, x0 - 1, y0), untouched, "left of the label");
    assert_eq!(at(&cells, x0 + w, y0), untouched, "right of the label");
    assert_eq!(at(&cells, x0, y0 - 1), untouched, "above the label");
    assert_eq!(at(&cells, x0, y0 + 1), untouched, "below the label");
    assert_eq!(dirty, DirtyRows { lo: y0, hi: y0 });
}
```

- [x] **Run `cargo test --bin litty resize_label` and expect a FAIL.** It is a compile error: `geometry`, `labelled` and `text` are not found in `super`.
- [x] **Implement.**
  - In `resize_label.rs`, between the module doc and `#[cfg(test)]`:

```rust
use std::fmt::Write as _;

use super::super::{Instance, RenderPane};
use super::{Cells, DirtyRows, Label};
use crate::render::atlas::GlyphStyle;
use crate::render::PaneRect;
use crate::terminal::grid::char_width;

const BOX_BG: u32 = 0x1819_2490;
const TEXT_FG: u32 = 0xF2F2_F780;
/// One space of padding on each side of the text.
const PAD_COLS: usize = 2;
const BOX_ROWS: usize = 1;

/// "<cols> × <rows>" of the pane's grid, formatted without allocating.
pub(in crate::render::renderer) fn text(rect: &PaneRect) -> Label {
    let mut label = Label::new();
    write!(label, "{} × {}", rect.cols, rect.rows).expect("two usize values fit the 128-byte label");
    label
}

/// Top-left window cell `(x0, y0)` and width of a box `text_cols` wide
/// centred in `rect`'s content (its divider column and row excluded), or
/// `None` when the pane cannot hold the whole box.
pub(in crate::render::renderer) fn geometry(rect: &PaneRect, top_rows: usize, text_cols: usize) -> Option<(usize, usize, usize)> {
    let inner_cols = rect.cols.saturating_sub(usize::from(rect.has_border_right));
    let inner_rows = rect.rows.saturating_sub(usize::from(rect.has_border_bottom));
    let w = text_cols + PAD_COLS;
    if w > inner_cols || BOX_ROWS > inner_rows {
        return None;
    }
    Some((rect.col + (inner_cols - w) / 2, top_rows + rect.row + (inner_rows - BOX_ROWS) / 2, w))
}

/// Rects of the panes in `panes` whose id is listed in `ids`, in drawing order.
pub(in crate::render::renderer) fn labelled<'a>(panes: &'a [RenderPane], ids: &'a [u64]) -> impl Iterator<Item = &'a PaneRect> + 'a {
    panes.iter().filter(move |p| ids.contains(&p.id)).map(|p| &p.rect)
}

/// Draw `rect`'s size label centred in it; nothing when it does not fit.
pub(in crate::render::renderer) fn build(cells: &mut Cells, top_rows: usize, total_rows: usize, rect: &PaneRect, dirty: &mut DirtyRows) {
    let label = text(rect);
    let text = label.as_str();
    let text_cols: usize = text.chars().map(|c| char_width(c).max(1)).sum();
    let cols = cells.cols;
    let Some((x0, y0, w)) = geometry(rect, top_rows, text_cols) else { return };
    if x0 + w > cols || y0 + BOX_ROWS > total_rows {
        return;
    }
    let queue = cells.queue;
    let atlas = &mut *cells.atlas;
    let instances = &mut *cells.instances;
    let mut put = |col: usize, ch: char| {
        let width = char_width(ch).max(1);
        if col + width > w {
            return;
        }
        let (left, right) = atlas.glyph_slots(queue, ch as u32, width, GlyphStyle::default());
        let (fg, i) = (TEXT_FG, y0 * cols + x0 + col);
        instances[i] = Instance { glyph: left as u32, fg, bg: BOX_BG };
        if width == 2 {
            instances[i + 1] = Instance { glyph: right as u32, fg, bg: BOX_BG };
        }
    };
    for c in 0..w {
        put(c, ' ');
    }
    let mut col = PAD_COLS / 2;
    for ch in text.chars() {
        put(col, ch);
        col += char_width(ch).max(1);
    }
    dirty.mark(y0, y0 + BOX_ROWS - 1);
}
```

  - In `src/render/renderer/mod.rs`, delete the `#[allow(dead_code)]` line above `pub id: u64,` in `RenderPane`, since `labelled` now reads `id`.
  - In `frame.rs`:
    - `OverlayInputs`: add the field

      ```rust
          /// Panes showing their size after a user resize.
          resize_labels: &'a [u64],
      ```

    - `render_panes`: add the parameter `resize_labels: &[u64],` after `inspector: Option<&[String]>,`.
    - Change the call at ~177 to

      ```rust
      let overlays = OverlayInputs { preedit, search, history_search, inspector, resize_labels };
      let cursor = self.collect_overlays(panes, &ctx, active.cursor, &overlays, &mut dirty);
      ```

    - `collect_overlays`:
      - Change the doc to `/// Size labels, link preview, find box, history popup, IME preedit and inspector; returns the cursor to draw.`
      - Make the signature `fn collect_overlays(&mut self, panes: &[RenderPane], ctx: &FrameCtx, active_cur: Option<(usize, usize)>, overlays: &OverlayInputs, dirty: &mut DirtyRows) -> Option<(usize, usize)>`.
      - Change the destructuring to `let OverlayInputs { preedit, search, history_search, inspector, resize_labels } = *overlays;`.
      - Immediately after that line insert:

      ```rust
              // Drawn first: the interactive overlays below cover them.
              for rect in ui::resize_label::labelled(panes, resize_labels) {
                  ui::resize_label::build(&mut self.cells(cols), top_rows, total_rows, rect, dirty);
              }
      ```

      `RenderPane` is already in scope in `frame.rs` (it is the type of `render_panes`' `panes`). If it is not, add `use super::RenderPane;`.
  - Deviated (checkpoint 1): the extended ci.yml comment reads "…checks, which need a GPU adapter" (plural verb) and was re-wrapped over three lines.
  - In `.github/workflows/ci.yml`, in the `X11 swapchain tests (Xvfb, lavapipe)` step, add the line `render::renderer::ui::resize_label_draws_the_size_centred_in_its_pane` right after `render::renderer::ui::warm_overlay_builders_do_not_allocate`. Also extend the step's comment `Also runs the warm overlay builders' zero-allocation check` to `Also runs the warm overlay builders' and the size label's zero-allocation checks`.
  - In `src/app/window.rs` `render_active`, add `&[],` as the last argument of `s.renderer.render_panes(…)`, after `inspector.as_deref(),`. Task 3 replaces it.
- [x] **Run the tests and expect a PASS.**
  - `cargo test --bin litty resize_label` (4 unit tests).
  - On macOS, also run the GPU tests: `cargo test --bin litty resize_label_draws -- --ignored`, then `cargo test --bin litty warm_overlay_builders_do_not_allocate -- --ignored` (unchanged, still passes).
  - `cargo clippy --all-targets -- -D warnings`: no warnings.
- [x] **Wiring check.** `collect_overlays` and `render_panes` need a swapchain and have no headless test. The selection they call (`labelled`) is unit tested, and the drawing (`build`) is GPU tested. Task 4's E2E step proves the call site draws.
- [x] **Ready to commit:** `src/render/renderer/ui/resize_label.rs src/render/renderer/ui/mod.rs src/render/renderer/frame.rs src/render/renderer/mod.rs src/app/window.rs .github/workflows/ci.yml` — `fix(render): draw a cols × rows label in listed panes`

### Task 3: Label panes resized by the user and hide the labels after 750 ms
**Type:** feature · **Test level:** unit (`ResizeOverlay`) + integration with real PTYs (`resize_tab`)

**Files:**
- `src/app/resize_overlay.rs` (new)
- `src/app/mod.rs` (line 19 module list, after `mod render_window;`; `about_to_wait` ~556–568)
- `src/app/state.rs` (after line 62 `background_resize`)
- `src/app/window.rs` (204–205 the `State` literal; 656–702 `resize_tab` / `sync_size`; ~706 `sync_all_tabs`; 617–626 the `render_panes` call; `mod resize_tests` ~957–989)
- `src/app/tabs.rs` (line 6 import; `resize_active_split`)
- `src/app/window_event.rs` (line 22 import; line 71 in `WindowEvent::Resized`)

**Interfaces:**
- Produces:
  - `pub(super) struct ResizeOverlay` with `resized(&mut self, pane: u64, now: Instant)`, `panes(&self) -> &[u64]`, `deadline(&self) -> Option<Instant>`, `take_due(&mut self, now: Instant) -> bool`
  - `pub(super) const SHOW_FOR: Duration`
  - `pub(super) fn sync_size_after_user_resize(s: &mut State)`
  - `resize_tab(tab, size, cell, winch, overlay: Option<&mut ResizeOverlay>, now) -> bool`
- Consumes: `Renderer::render_panes(…, resize_labels: &[u64])` (Task 2); `State::first_frame`

- [x] **Write the failing tests.**
  - Create `src/app/resize_overlay.rs` with this test module only (plus the module doc):

```rust
//! The `cols × rows` labels shown in the panes a user resize changed (split
//! divider keys, window edge), hidden once the resizing pauses.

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
```

  - Add `mod resize_overlay;` to `src/app/mod.rs` after `mod render_window;`.
  - In `src/app/window.rs` `mod resize_tests` (~line 957):
    - Change the three existing `resize_tab(…, &mut winch, now)` calls in `resize_tab_resizes_that_tab_only_and_reports_changes` to `resize_tab(…, &mut winch, None, now)`. Their assertions stay unchanged.
    - Replace its imports with the block below.
    - Add the `pane` / `sizes` helpers and the two tests below after the existing test.

```rust
    // Imports of `mod resize_tests` (replacing its current `use` lines):
    use super::resize_tab;
    use crate::app::resize_overlay::ResizeOverlay;
    use crate::app::winch::WinchResignal;
    use crate::split::{Direction, Rect, SplitDirection};
    use crate::terminal::grid::Grid;
    use crate::terminal::pty::Pty;
    use crate::{next_id, Pane, Tab};
    use parking_lot::Mutex;
    use std::sync::Arc;

    // New helpers and tests, after `resize_tab_resizes_that_tab_only_and_reports_changes`:
    fn pane(id: u64) -> Pane {
        Pane::new(id, Arc::new(Mutex::new(Grid::new(80, 24))),
            Pty::spawn_program("/bin/cat", &["cat"], &[], (80, 24), (8, 16)).unwrap())
    }

    fn sizes(tab: &Tab) -> Vec<(u64, usize, usize)> {
        tab.panes.iter().map(|p| { let g = p.grid.lock(); (p.id, g.cols, g.rows) }).collect()
    }

    #[test]
    fn resize_tab_labels_only_panes_whose_size_changed() {
        // 1 | (2 / 3) in a 100x50 window.
        let mut tab = Tab::new(10, pane(1));
        tab.panes.push(pane(2));
        tab.panes.push(pane(3));
        tab.layout.split_pane(1, 2, SplitDirection::Vertical);
        tab.layout.split_pane(2, 3, SplitDirection::Horizontal);
        let now = std::time::Instant::now();
        let (mut winch, mut overlay) = (WinchResignal::default(), ResizeOverlay::default());
        assert!(resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert_eq!(sizes(&tab), [(1, 50, 50), (2, 50, 25), (3, 50, 25)]);
        assert_eq!(overlay.panes(), [1, 2, 3], "every pane left 80x24");

        // Moving the stacked divider changes only panes 2 and 3.
        let mut overlay = ResizeOverlay::default();
        assert!(tab.layout.adjust_ratio(3, Direction::Up, Rect { col: 0, row: 0, cols: 100, rows: 50 }));
        assert!(resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert_eq!(sizes(&tab), [(1, 50, 50), (2, 50, 24), (3, 50, 26)]);
        assert_eq!(overlay.panes(), [2, 3], "pane 1 kept its size: no label");

        // Same size again: nothing changes, nothing is labelled.
        let mut overlay = ResizeOverlay::default();
        assert!(!resize_tab(&tab, (100, 50), (8, 16), &mut winch, Some(&mut overlay), now));
        assert!(overlay.panes().is_empty());
    }

    #[test]
    fn resize_tab_without_an_overlay_still_resizes() {
        let mut tab = Tab::new(11, pane(4));
        tab.panes.push(pane(5));
        tab.layout.split_pane(4, 5, SplitDirection::Vertical);
        let mut winch = WinchResignal::default();
        assert!(resize_tab(&tab, (120, 40), (8, 16), &mut winch, None, std::time::Instant::now()));
        assert_eq!(sizes(&tab), [(4, 60, 40), (5, 60, 40)]);
        assert!(winch.deadline().is_some(), "the panes were still signalled");
    }
```

  `Tab::new(id, pane)` and `Pane::new` are used the same way in `src/tab.rs:176-181` and by the module's own `tab()` helper. The fixed pane ids (1–5) are local to these tests: `resize_tab` only matches ids within the tab.
- [x] **Run `cargo test --bin litty resize_overlay` and `cargo test --bin litty app::window::resize_tests` and expect a FAIL.** Both are compile errors: `ResizeOverlay` and `SHOW_FOR` are not found, and `resize_tab` takes 5 arguments, but 6 are given.
- [x] **Implement.**
  - In `src/app/resize_overlay.rs`, between the module doc and `#[cfg(test)]`:

```rust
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
```

  - In `src/app/state.rs`, after the `background_resize` field, add:

```rust
    /// `cols × rows` labels of the panes the last user resize changed.
    pub(super) resize_overlay: super::resize_overlay::ResizeOverlay,
```

  - In `src/app/window.rs`:
    - In the `State` literal after `background_resize: …,` (line ~205), add `resize_overlay: super::resize_overlay::ResizeOverlay::default(),`.
    - In `resize_tab`, add the parameter `mut overlay: Option<&mut super::resize_overlay::ResizeOverlay>,` between `winch` and `now`. Update the doc to: `/// Bring every pane of `tab` to its rect for a window of `size` cells, labelling the panes that changed in `overlay` when given. Returns whether a grid changed size.`. Inside `if changed {`, after `winch.resized(p.id, now);`, add:

      ```rust
                  if let Some(overlay) = overlay.as_deref_mut() {
                      overlay.resized(p.id, now);
                  }
      ```

    - Replace `sync_size` with:

```rust
/// Resize the visible tab now; the others follow once the burst settles
/// (`sync_all_tabs`), so a window drag re-wraps one tab per step.
pub(super) fn sync_size(s: &mut State) {
    sync_visible_size(s, false);
}

/// `sync_size` for a resize the user makes (split divider keys, window
/// edge): also label each visible pane whose size changed with its new size.
/// Not for the window's first sizing, as Ghostty's `after-first`.
pub(super) fn sync_size_after_user_resize(s: &mut State) {
    let label = !s.first_frame;
    sync_visible_size(s, label);
}

fn sync_visible_size(s: &mut State, label: bool) {
    let bands = s.bands();
    let size = s.renderer.grid_size_for_tabs(bands);
    let cell = s.renderer.cell_size();
    let now = std::time::Instant::now();
    if let Some(tab) = s.tabs.get(s.active) {
        let overlay = label.then_some(&mut s.resize_overlay);
        resize_tab(tab, size, cell, &mut s.winch, overlay, now);
    }
    if s.tabs.len() > 1 {
        s.background_resize.schedule(now);
    }
    // Reflow cleared the matches.
    if s.search.is_open {
        refresh_search(s);
    }
}
```

    - In `sync_all_tabs`, change the call to `resize_tab(tab, size, cell, &mut s.winch, None, now)`.
    - In `render_active`, replace Task 2's `&[],` with `s.resize_overlay.panes(),`.
  - In `src/app/tabs.rs`:
    - Change line 6 to `use super::window::{sync_size, sync_size_after_user_resize};`.
    - In `resize_active_split`, replace `sync_size(s);` with `sync_size_after_user_resize(s);`. Leave `equalize_splits` on `sync_size(s);` (Confirmed Requirement 6).
  - In `src/app/window_event.rs`:
    - Change line 22 to `use super::window::{sync_size, sync_size_after_user_resize};`.
    - In the `WindowEvent::Resized` arm (line 71), replace `sync_size(s);` with `sync_size_after_user_resize(s);`.
    - Leave the `ScaleFactorChanged` call (line 91) as `sync_size(s);`. If `sync_size` becomes unused in this file, import only `sync_size_after_user_resize`.
  - Deviated (review round 1, fixed and re-reviewed): the `take_due` hide runs in its own `for s in &mut self.windows` loop above `if self.waker.is_queued()`, because that early return skipped it while output kept the loop polling (labels stayed up during streaming output). The later loop keeps only the `deadline()` merge. The snippet below is the pre-review version; the code is authoritative.
  - In `src/app/mod.rs` `about_to_wait`, directly after the `s.winch.deadline()` block and before `if s.sync_pending {`, add:

```rust
            // Hide the size labels once resizing pauses, even while occluded,
            // so no wakeup is left behind.
            if s.resize_overlay.take_due(now) {
                s.renderer.invalidate();
                s.window.request_redraw();
            }
            if let Some(hide) = s.resize_overlay.deadline() {
                deadline = Some(deadline.map_or(hide, |d| d.min(hide)));
            }
```

- [x] **Run `cargo test --bin litty resize_overlay` and `cargo test --bin litty app::window::resize_tests` and expect a PASS** (5 new tests plus the updated `resize_tab_resizes_that_tab_only_and_reports_changes`). They spawn `/bin/cat` PTYs, so run them outside the sandbox. Then run `cargo clippy --all-targets -- -D warnings` and expect no warnings.
- [x] **Wiring check.** These pieces live in the OS event loop and need a `State` with a real window, which no test helper provides:
  - the `about_to_wait` hide and deadline,
  - the three `sync_size_after_user_resize` call sites,
  - the `first_frame` guard,
  - `render_active` passing `panes()`.

  The decisions they call are tested (`ResizeOverlay`, `resize_tab`). Task 4's E2E steps check each wiring point, with the expected evidence stated there.
- [x] **Ready to commit:** `src/app/resize_overlay.rs src/app/mod.rs src/app/state.rs src/app/window.rs src/app/tabs.rs src/app/window_event.rs` — `fix(app): show pane sizes after split and window resizes`

### Task 4: Verification & Docs
**Type:** docs · **Test level:** e2e (manual, real app on macOS)

**Files:**
- `docs/guide/shortcuts.md` (line 16)
- `docs/guide/keybinding-actions.md` (line 26)
- `docs/guide/features.md` (line 10)
- `docs/plans/2026-11-23-full-test-plan.md` (line 205, B-13)
- this plan

**Interfaces:** none

- [x] **Docs.** `RED: n/a — no executable behavior, checked by a diff review and `git diff --check`.`
  - `shortcuts.md:16`: replace the last cell `Moves the active pane's split divider in the arrow's direction` with `Moves the active pane's split divider one cell in the arrow's direction; each resized pane briefly shows its new size (`cols × rows`)`.
  - `keybinding-actions.md:26`: replace `Move the active pane's split divider in the named direction` with `Move the active pane's split divider one cell in the named direction (a trailing amount, as in `resize_split:left,10`, is ignored)`.
  - `features.md:10`: replace `resize splits (`Cmd+Ctrl+Arrows`)` with `resize splits one cell at a time (`Cmd+Ctrl+Arrows`) with a Ghostty-style `cols × rows` size overlay, also shown while the window is resized`.
  - `full-test-plan.md:205` (B-13):
    - Replace `Divider moves 5% per press in the arrow's direction` with `Divider moves one cell per press in the arrow's direction; each resized pane shows `cols × rows` centred until 750 ms after the last press`.
    - Replace the two result cells with `not re-run since the one-cell step` (both platforms).
- [x] **Full verification**, run outside the sandbox, quoting each command and its result:
  - `cargo check`
  - `cargo check --target x86_64-unknown-linux-gnu`
  - `cargo test`
  - `cargo clippy --all-targets -- -D warnings`
  - `git diff --check`
  - On macOS: `cargo test resize_label_draws -- --ignored` and `cargo test warm_overlay_builders_do_not_allocate -- --ignored`.
  - CI does not run `#[ignore]` GPU tests unless its workflow says so; check `.github/workflows/`. If it does not, the PR must say so and quote the local run.
- [x] **E2E check on macOS** with the real app (`cargo run --release`). Expected evidence is a screenshot or a short note per item. Report any item that cannot run, with the reason.
  1. Press `Cmd+D`, then run `tput cols` in each pane. Then press `Cmd+Ctrl+Right` 5 times with the left pane focused. `tput cols` changes by exactly +5 (left) and −5 (right), and the divider moves one column per press. (Task 1 wiring.)
  2. During those presses, both panes show `<cols> × <rows>` centred on a small dark background without a border, as in the recording. The numbers equal each pane's `tput cols` / `tput lines`. (Task 2 call site, Task 3 `render_active`.)
  3. About 0.75 s after the last press, the labels disappear without any input. Afterwards the CPU is 0% idle: `top -pid <pid> -l 3 -stats cpu` reads 0.0 on the last sample. (`about_to_wait` wiring.)
  4. Split down (`Cmd+Shift+D`) in one pane, then press `Cmd+Ctrl+Up`. Only the two stacked panes show labels; the other pane does not. (Changed panes only.)
  5. Press `Cmd+Ctrl+=` (equalize) after an uneven resize. The panes resize and show no label. (Confirmed Requirement 6.)
  6. Drag the window edge. Every pane shows its live size, and the labels hide 0.75 s after releasing. (`WindowEvent::Resized` wiring.)
  7. Open a new window (`Cmd+N`) and relaunch the app. No label appears on first show. (`first_frame` guard. If a label appears, report it as a deviation; see Risks.)
  8. Press `Cmd+Ctrl+Right` and immediately minimize. After restoring, no label is stuck. (Occluded hide.)
  9. Font zoom (`Cmd+=`) shows no label: out of scope, as designed.
  10. With `macos-native-tabs` enabled, open a second native tab so the tab bar appears. The first window's panes show their new (shorter) size once, then hide. (Intended non-drag resize; Scope Map.)
  11. Linux startup is not E2E-checked. Report this as a verification gap.
- [x] **Final gate** per `/Users/dev/.claude/CLAUDE.md` "Before reporting done": read the full diff, run self-review, then `code-review-strict` for the whole branch. Update this plan's `- [x]` progress.
- [x] **Ready to commit:** `docs/guide/shortcuts.md docs/guide/keybinding-actions.md docs/guide/features.md docs/plans/2026-11-23-full-test-plan.md docs/plans/2026-12-19-split-resize-overlay.md` — `docs(guide): document the one-cell split step and size overlay` _(committed in #198)_

QA 1 at cd4a9d3a77abde73859733a2dfbbb989c6962273: E2E run by the user on the release build (macOS, 2026-12-19): "tested, very good" — PASS against the checklist (one-cell step, labels on both panes, 750 ms hide, window drag, no label on equalize / new window / font zoom). Not run by a `qa` agent: the checks need keyboard input and a real display. Verification gap: Linux startup not E2E-checked; `cargo check --target x86_64-unknown-linux-gnu` passes only with the rustup toolchain (Homebrew cargo lacks the Linux std).

Review: `code-review-strict`, general reviewer (no lens: not high-risk), Approved in round 2. Round 1 finding "labels stay up while output streams" re-rated Important and fixed (`src/app/mod.rs` `about_to_wait`). Open Minors for the user: Linux startup label unverified; event-loop wiring has no automated test (user E2E covers it); `resize_tab` doc line length. Out of scope: stale `ratio` comment in `src/split.rs` (says 0.1..=0.9); full-test-plan B-16 claims a mouse divider drag that does not exist.

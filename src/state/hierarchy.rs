//! Hierarchy resolution — computes absolute positions and handle bounds for all nodes.
//!
//! Two entry points, both leaving the same result:
//!
//! - [`resolve_hierarchy_from()`](Flow::resolve_hierarchy_from) — after a change to one
//!   node (a drag, a resize or a single-node setter). Touches only that node's subtree
//!   and its parent chain.
//! - [`resolve_hierarchy()`](Flow::resolve_hierarchy) — after a change that can reach
//!   anything (building a flow, `set_nodes`, a batch of positions, a layout, a removal).
//!   It runs a 3-phase algorithm:
//!
//!   1. **Top-down BFS** — compute absolute positions, apply extent constraints.
//!   2. **Bottom-up expansion** — expand parents to contain `expand_parent` children.
//!   3. **Re-resolve positions** — propagate updated positions after expansion.

use std::collections::HashMap;

use crate::content::{EdgeContent, NodeContent};
use crate::types::{
    CoordinateExtent, NodeExtent, Position, Rect as FlowRect, get_position_with_origin,
};

use super::Flow;

impl<N: NodeContent, E: EdgeContent> Flow<N, E> {
    /// Brings the hierarchy up to date after one node changed, its position,
    /// its size or its parent: its absolute position, its descendants', the
    /// node grown to hold what it holds, and each parent up the chain grown to
    /// hold it, as [`resolve_hierarchy`](Self::resolve_hierarchy) would leave
    /// them, without walking the whole flow.
    ///
    /// What one node's change can reach is its subtree and the parents above
    /// it, so that is all this touches. Every change resolves as it happens and
    /// as far as it reaches: one node's here, the whole flow's in
    /// `resolve_hierarchy`, for a change that can reach anything.
    pub(crate) fn resolve_hierarchy_from(&mut self, node_id: &str) {
        let Some(&idx) = self.node_lookup.get(node_id) else {
            return;
        };
        let (mut held, mut children) = self.place_subtree(idx);
        // The node grown to hold what it holds: resized smaller, it may no
        // longer; then each parent up the chain grown to hold it, for as long
        // as the child doing the stretching asks to.
        let mut grown = Vec::new();
        if self.grow_to_hold(idx, &held) {
            grown.push(idx);
        }
        let mut child = idx;
        while self.nodes[child].node.expand_parent {
            let Some(parent) = self.parent_of(child) else {
                break;
            };
            let holds = self.children_of(parent);
            if !self.grow_to_hold(parent, &holds) {
                break;
            }
            held = holds;
            grown.push(parent);
            child = parent;
        }
        // A node that grew left or up has moved, which can take it past its
        // own extent and its children past theirs, so it is placed again, as
        // the whole resolve places everything again after growing. Only what
        // that can change: from the highest node that grew, down into a node
        // that grew or one its placing moved; anything else is where it was.
        // `held` is what the highest one holds, found when it grew.
        if let Some(&top) = grown.last() {
            self.place(top);
            let mut to_place = vec![top];
            while let Some(at) = to_place.pop() {
                let (pos, w, h) = (
                    self.nodes[at].position_absolute,
                    self.nodes[at].node.width,
                    self.nodes[at].node.height,
                );
                let held = if at == top {
                    std::mem::take(&mut held)
                } else {
                    children
                        .get_or_insert_with(|| self.build_hierarchy_maps().0)
                        .get(&at)
                        .cloned()
                        .unwrap_or_default()
                };
                for child in held {
                    let was = self.nodes[child].position_absolute;
                    self.place_in_parent(child, pos, w, h);
                    if grown.contains(&child) || self.nodes[child].position_absolute != was {
                        to_place.push(child);
                    }
                }
            }
        }
    }

    /// Places a node from its parent's place and size, and what it holds, at
    /// any depth, after it.
    ///
    /// Returns what the node holds, and every node's children by parent if it
    /// held any and the walk needed them.
    fn place_subtree(&mut self, idx: usize) -> (Vec<usize>, Option<HashMap<usize, Vec<usize>>>) {
        self.place(idx);
        let held = self.children_of(idx);
        if held.is_empty() {
            return (held, None);
        }
        // Every node's children in one pass over the flow: asked for node by
        // node, each one placed would cost a pass of its own.
        let (children, _) = self.build_hierarchy_maps();
        let mut to_place = vec![idx];
        while let Some(at) = to_place.pop() {
            let Some(held) = children.get(&at) else {
                continue;
            };
            let (pos, w, h) = (
                self.nodes[at].position_absolute,
                self.nodes[at].node.width,
                self.nodes[at].node.height,
            );
            for &child in held {
                self.place_in_parent(child, pos, w, h);
                to_place.push(child);
            }
        }
        (held, Some(children))
    }

    /// Places one node from its parent's place and size, or as a root.
    fn place(&mut self, idx: usize) {
        match self.parent_of(idx) {
            Some(p) => {
                let (pos, w, h) = (
                    self.nodes[p].position_absolute,
                    self.nodes[p].node.width,
                    self.nodes[p].node.height,
                );
                self.place_in_parent(idx, pos, w, h);
            }
            None => {
                let node = &mut self.nodes[idx];
                node.position_absolute = get_position_with_origin(&node.node);
                node.update_handle_bounds();
            }
        }
    }

    fn parent_of(&self, idx: usize) -> Option<usize> {
        self.nodes[idx]
            .node
            .parent_id
            .as_ref()
            .and_then(|p| self.node_lookup.get(p.as_str()).copied())
    }

    fn children_of(&self, idx: usize) -> Vec<usize> {
        let id = self.nodes[idx].node.id.as_str();
        (0..self.nodes.len())
            .filter(|&c| self.nodes[c].node.parent_id.as_deref() == Some(id))
            .collect()
    }

    /// Resolves the node hierarchy, computing absolute positions and handle bounds for all nodes.
    ///
    /// This also enforces extent constraints (e.g., `NodeExtent::Parent`) to ensure
    /// child nodes stay within their allowed bounds, and expands parent nodes when
    /// children have `expand_parent = true`.
    ///
    /// Three phases:
    /// 1. **Top-down BFS** — compute absolute positions, apply extent constraints,
    ///    collect BFS levels and detect `expand_parent` usage.
    /// 2. **Bottom-up expansion** — iterate levels deepest-first, expanding parents
    ///    to contain their `expand_parent` children. Only runs if any node uses
    ///    `expand_parent`.
    /// 3. **Re-resolve positions** — re-run phase 1 to propagate updated positions
    ///    after expansion. Only runs if phase 2 actually changed something.
    pub(crate) fn resolve_hierarchy(&mut self) {
        let (parent_children, root_nodes) = self.build_hierarchy_maps();
        let (has_expand_parent, levels) =
            self.resolve_positions_top_down(&parent_children, &root_nodes);

        if has_expand_parent {
            let expansion_occurred = self.expand_parents_bottom_up(&parent_children, &levels);

            if expansion_occurred {
                // Re-resolve all positions after expansion
                self.resolve_positions_top_down(&parent_children, &root_nodes);
            }
        }
    }

    /// Places a child from its parent's absolute position and size: its own
    /// absolute position, clamped to its extent, and its handle bounds.
    ///
    /// `NodeExtent::Parent` does not clamp an `expand_parent` child, which
    /// pushes its parent instead.
    fn place_in_parent(
        &mut self,
        child_idx: usize,
        parent_pos: Position,
        parent_w: f64,
        parent_h: f64,
    ) {
        let child = &mut self.nodes[child_idx];
        child.update_position_from_parent(parent_pos);
        if let Some(extent) = &child.node.extent {
            let should_clamp = match extent {
                NodeExtent::Parent => !child.node.expand_parent,
                NodeExtent::Coordinates(_) => true,
            };
            if should_clamp {
                let coords = match extent {
                    NodeExtent::Parent => CoordinateExtent::from_coords(
                        0.0,
                        0.0,
                        (parent_w - child.node.width).max(0.0),
                        (parent_h - child.node.height).max(0.0),
                    ),
                    NodeExtent::Coordinates(c) => *c,
                };
                let clamped_relative = child.node.position.clamp(&coords);
                if clamped_relative != child.node.position {
                    child.node.position = clamped_relative;
                    child.update_position_from_parent(parent_pos);
                }
            }
        }
        child.update_handle_bounds();
    }

    /// Grows a parent to hold its `expand_parent` children, keeping every
    /// child where it is on screen. Returns whether it grew.
    ///
    /// Origin-aware: a parent growing left or up moves its own position by the
    /// growth and its children's back by as much, their coordinate extents
    /// with them.
    fn grow_to_hold(&mut self, parent_idx: usize, children: &[usize]) -> bool {
        let parent = &self.nodes[parent_idx];
        let parent_rect = FlowRect::new(parent.position_absolute, parent.dimensions());
        let mut expanded_rect = parent_rect;
        for &child_idx in children {
            if self.nodes[child_idx].node.expand_parent {
                let child = &self.nodes[child_idx];
                let child_rect = FlowRect::new(child.position_absolute, child.dimensions());
                expanded_rect = expanded_rect.union(&child_rect);
            }
        }
        // A parent kept to coordinates grows only as far as they let its own
        // position go, and what it holds past that sticks out: grown further,
        // placing it would clamp it back and leave it outside its own parent.
        if let Some(NodeExtent::Coordinates(c)) = self.nodes[parent_idx].node.extent
            && let Some(gp) = self.parent_of(parent_idx)
        {
            let at = self.nodes[gp].position_absolute;
            let origin = self.nodes[parent_idx].node.origin;
            let (left, right) = keep_to(
                (expanded_rect.x(), expanded_rect.right()),
                origin.x,
                (at.x + c.min.x, at.x + c.max.x),
                (parent_rect.x(), parent_rect.right()),
            );
            let (top, bottom) = keep_to(
                (expanded_rect.y(), expanded_rect.bottom()),
                origin.y,
                (at.y + c.min.y, at.y + c.max.y),
                (parent_rect.y(), parent_rect.bottom()),
            );
            expanded_rect = FlowRect::from_coords(left, top, right - left, bottom - top);
        }
        if expanded_rect == parent_rect {
            return false;
        }

        let x_shift = parent_rect.x() - expanded_rect.x();
        let y_shift = parent_rect.y() - expanded_rect.y();
        let old_w = self.nodes[parent_idx].node.width;
        let old_h = self.nodes[parent_idx].node.height;
        let new_w = expanded_rect.width();
        let new_h = expanded_rect.height();

        self.nodes[parent_idx].node.width = new_w;
        self.nodes[parent_idx].node.height = new_h;

        let origin = self.nodes[parent_idx].node.origin;
        let width_change = (new_w - old_w) * origin.x;
        let height_change = (new_h - old_h) * origin.y;
        self.nodes[parent_idx].node.position.x += width_change - x_shift;
        self.nodes[parent_idx].node.position.y += height_change - y_shift;

        // The parent's own absolute position, so a parent above it grows to
        // the right box.
        let origin_pos = get_position_with_origin(&self.nodes[parent_idx].node);
        let gp_idx = self.nodes[parent_idx]
            .node
            .parent_id
            .as_ref()
            .and_then(|gid| self.node_lookup.get(gid.as_str()).copied());
        self.nodes[parent_idx].position_absolute = match gp_idx {
            Some(idx) => self.nodes[idx].position_absolute + origin_pos,
            None => origin_pos,
        };
        self.nodes[parent_idx].update_handle_bounds();

        // Every child back by the shift, so each stays where it is on screen,
        // and its coordinates with it: they are measured from the corner that
        // just moved, and left behind they would let the child out further
        // with every growth instead of stopping it.
        for &child_idx in children {
            let child = &mut self.nodes[child_idx].node;
            child.position.x += x_shift;
            child.position.y += y_shift;
            if let Some(NodeExtent::Coordinates(c)) = &mut child.extent {
                c.min.x += x_shift;
                c.min.y += y_shift;
                c.max.x += x_shift;
                c.max.y += y_shift;
            }
        }
        true
    }

    /// Builds parent->children index mapping and identifies root nodes.
    fn build_hierarchy_maps(&self) -> (HashMap<usize, Vec<usize>>, Vec<usize>) {
        let mut parent_children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut root_nodes: Vec<usize> = Vec::new();

        for (idx, node) in self.nodes.iter().enumerate() {
            if let Some(parent_id) = &node.node.parent_id {
                if let Some(&parent_idx) = self.node_lookup.get(parent_id) {
                    parent_children.entry(parent_idx).or_default().push(idx);
                } else {
                    root_nodes.push(idx);
                }
            } else {
                root_nodes.push(idx);
            }
        }

        (parent_children, root_nodes)
    }

    /// Phase 1: Top-down BFS to compute absolute positions and handle bounds.
    ///
    /// Returns `(has_expand_parent, levels)` where `levels` contains parent indices
    /// per BFS level (for the bottom-up pass).
    fn resolve_positions_top_down(
        &mut self,
        parent_children: &HashMap<usize, Vec<usize>>,
        root_nodes: &[usize],
    ) -> (bool, Vec<Vec<usize>>) {
        let mut has_expand_parent = false;
        let mut levels: Vec<Vec<usize>> = Vec::new();

        // Update root nodes
        for &idx in root_nodes {
            let node = &mut self.nodes[idx];
            node.position_absolute = get_position_with_origin(&node.node);
            node.update_handle_bounds();
        }

        // BFS level by level
        let mut to_process: Vec<usize> = root_nodes.to_vec();

        while !to_process.is_empty() {
            let mut next_level: Vec<usize> = Vec::new();
            // Collect parents that have children at this level
            let mut level_parents: Vec<usize> = Vec::new();

            for &parent_idx in &to_process {
                let parent_pos = self.nodes[parent_idx].position_absolute;
                let parent_w = self.nodes[parent_idx].node.width;
                let parent_h = self.nodes[parent_idx].node.height;

                if let Some(children) = parent_children.get(&parent_idx) {
                    if !children.is_empty() {
                        level_parents.push(parent_idx);
                    }

                    for &child_idx in children {
                        // Track expand_parent flag
                        if self.nodes[child_idx].node.expand_parent {
                            has_expand_parent = true;
                        }

                        self.place_in_parent(child_idx, parent_pos, parent_w, parent_h);
                        next_level.push(child_idx);
                    }
                }
            }

            if !level_parents.is_empty() {
                levels.push(level_parents);
            }
            to_process = next_level;
        }

        (has_expand_parent, levels)
    }

    /// Phase 2: Bottom-up expansion of parents to contain their `expand_parent` children.
    ///
    /// Returns `true` if any parent was expanded.
    fn expand_parents_bottom_up(
        &mut self,
        parent_children: &HashMap<usize, Vec<usize>>,
        levels: &[Vec<usize>],
    ) -> bool {
        let mut expansion_occurred = false;

        // Iterate from deepest level to shallowest
        for level in levels.iter().rev() {
            for &parent_idx in level {
                let children = parent_children
                    .get(&parent_idx)
                    .map_or(&[][..], Vec::as_slice);
                if self.grow_to_hold(parent_idx, children) {
                    expansion_occurred = true;
                }
            }
        }

        expansion_occurred
    }
}

/// One axis of a grown box, `(start, end)`, cut back so the point its
/// position names, `origin` of the way along, stays within `(min, max)`; never
/// smaller than the box it grew from.
fn keep_to(
    (mut start, mut end): (f64, f64),
    origin: f64,
    (min, max): (f64, f64),
    (from_start, from_end): (f64, f64),
) -> (f64, f64) {
    let at = start + origin * (end - start);
    if at < min && origin < 1.0 {
        start = (min - origin * end) / (1.0 - origin);
    } else if at > max && origin > 0.0 {
        end = (max - (1.0 - origin) * start) / origin;
    }
    (start.min(from_start), end.max(from_end))
}

#[cfg(test)]
mod tests {
    use crate::state::Flow;
    use crate::types::{Node, Position};
    use crate::ui::{StepEdge, TextContent};

    #[test]
    fn test_hierarchy_resolution_single_level() {
        let parent = Node::new(
            "parent",
            Position::new(10.0, 20.0),
            (50.0, 30.0),
            TextContent::from("Parent"),
        );

        let child = Node::new(
            "child",
            Position::new(5.0, 5.0),
            (10.0, 5.0),
            TextContent::from("Child"),
        )
        .with_parent("parent");

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let parent_node = state.nodes.iter().find(|n| n.id() == "parent").unwrap();
        let child_node = state.nodes.iter().find(|n| n.id() == "child").unwrap();

        assert_eq!(parent_node.position_absolute.x, 10.0);
        assert_eq!(parent_node.position_absolute.y, 20.0);

        assert_eq!(child_node.position_absolute.x, 15.0);
        assert_eq!(child_node.position_absolute.y, 25.0);
    }

    #[test]
    fn test_hierarchy_resolution_multi_level() {
        let root = Node::new(
            "root",
            Position::new(0.0, 0.0),
            (100.0, 100.0),
            TextContent::from("Root"),
        );

        let child = Node::new(
            "child",
            Position::new(10.0, 10.0),
            (50.0, 50.0),
            TextContent::from("Child"),
        )
        .with_parent("root");

        let grandchild = Node::new(
            "grandchild",
            Position::new(5.0, 5.0),
            (10.0, 10.0),
            TextContent::from("Grandchild"),
        )
        .with_parent("child");

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![root, child, grandchild], vec![]).unwrap();

        let grandchild_node = state.nodes.iter().find(|n| n.id() == "grandchild").unwrap();

        assert_eq!(grandchild_node.position_absolute.x, 15.0);
        assert_eq!(grandchild_node.position_absolute.y, 15.0);
    }

    #[test]
    fn test_extent_constraint_enforced_on_dimension_change() {
        use crate::types::NodeExtent;

        let parent = Node::new(
            "parent",
            Position::new(25.0, 2.0),
            (35.0, 18.0),
            TextContent::from("Parent"),
        );

        let child = Node::new(
            "child",
            Position::new(5.0, 5.0),
            (15.0, 6.0),
            TextContent::from("Child"),
        )
        .with_parent("parent")
        .with_extent(NodeExtent::Parent);

        let mut state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let child_node = state.internal_node("child").unwrap();
        assert_eq!(child_node.position_absolute.x, 30.0);
        assert_eq!(child_node.position_absolute.y, 7.0);
        assert_eq!(child_node.node.position.x, 5.0);
        assert_eq!(child_node.node.position.y, 5.0);

        state.set_node_dimensions("child", 999.0, 999.0);

        let child_node = state.internal_node("child").unwrap();
        assert_eq!(child_node.node.width, 999.0);
        assert_eq!(child_node.node.height, 999.0);
        assert_eq!(child_node.node.position.x, 0.0);
        assert_eq!(child_node.node.position.y, 0.0);
        assert_eq!(child_node.position_absolute.x, 25.0);
        assert_eq!(child_node.position_absolute.y, 2.0);
    }

    #[test]
    fn test_extent_constraint_clamps_within_parent() {
        use crate::types::NodeExtent;

        let parent = Node::new(
            "parent",
            Position::new(0.0, 0.0),
            (100.0, 100.0),
            TextContent::from("Parent"),
        );

        let child = Node::new(
            "child",
            Position::new(80.0, 80.0),
            (10.0, 10.0),
            TextContent::from("Child"),
        )
        .with_parent("parent")
        .with_extent(NodeExtent::Parent);

        let mut state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let child_node = state.internal_node("child").unwrap();
        assert_eq!(child_node.node.position.x, 80.0);
        assert_eq!(child_node.node.position.y, 80.0);

        state.set_node_dimensions("child", 30.0, 30.0);

        let child_node = state.internal_node("child").unwrap();
        assert_eq!(child_node.node.position.x, 70.0);
        assert_eq!(child_node.node.position.y, 70.0);
        assert_eq!(child_node.position_absolute.x, 70.0);
        assert_eq!(child_node.position_absolute.y, 70.0);
        assert_eq!(child_node.node.width, 30.0);
        assert_eq!(child_node.node.height, 30.0);
    }

    // --- expand_parent tests ---

    #[test]
    fn test_expand_parent_rightward_downward() {
        let parent = Node::new("parent", (0.0, 0.0), (100.0, 100.0), TextContent::from("P"));
        let child = Node::new("child", (60.0, 60.0), (60.0, 60.0), TextContent::from("C"))
            .with_parent("parent")
            .with_expand_parent(true);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 120.0);
        assert_eq!(p.node.height, 120.0);
        assert_eq!(p.position_absolute.x, 0.0);
        assert_eq!(p.position_absolute.y, 0.0);

        let c = state.internal_node("child").unwrap();
        assert_eq!(c.position_absolute.x, 60.0);
        assert_eq!(c.position_absolute.y, 60.0);
    }

    #[test]
    fn test_expand_parent_leftward_upward() {
        let parent = Node::new(
            "parent",
            (50.0, 50.0),
            (100.0, 100.0),
            TextContent::from("P"),
        );
        let child = Node::new(
            "child",
            (-20.0, -20.0),
            (40.0, 40.0),
            TextContent::from("C"),
        )
        .with_parent("parent")
        .with_expand_parent(true);
        let sibling = Node::new(
            "sibling",
            (10.0, 10.0),
            (20.0, 20.0),
            TextContent::from("S"),
        )
        .with_parent("parent");

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child, sibling], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 120.0);
        assert_eq!(p.node.height, 120.0);
        assert_eq!(p.position_absolute.x, 30.0);
        assert_eq!(p.position_absolute.y, 30.0);

        let c = state.internal_node("child").unwrap();
        assert_eq!(c.position_absolute.x, 30.0);
        assert_eq!(c.position_absolute.y, 30.0);

        let s = state.internal_node("sibling").unwrap();
        assert_eq!(s.position_absolute.x, 60.0);
        assert_eq!(s.position_absolute.y, 60.0);
    }

    #[test]
    fn test_expand_parent_multiple_children() {
        let parent = Node::new(
            "parent",
            (50.0, 50.0),
            (100.0, 100.0),
            TextContent::from("P"),
        );
        let child_left = Node::new("left", (-10.0, 0.0), (30.0, 30.0), TextContent::from("L"))
            .with_parent("parent")
            .with_expand_parent(true);
        let child_right = Node::new("right", (90.0, 0.0), (30.0, 30.0), TextContent::from("R"))
            .with_parent("parent")
            .with_expand_parent(true);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child_left, child_right], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 130.0);
        assert_eq!(p.node.height, 100.0);
        assert_eq!(p.position_absolute.x, 40.0);
        assert_eq!(p.position_absolute.y, 50.0);
    }

    #[test]
    fn test_expand_parent_bottom_up_cascade() {
        let grandparent = Node::new("gp", (0.0, 0.0), (100.0, 100.0), TextContent::from("GP"));
        let parent = Node::new("p", (10.0, 10.0), (50.0, 50.0), TextContent::from("P"))
            .with_parent("gp")
            .with_expand_parent(true);
        let child = Node::new("c", (40.0, 40.0), (30.0, 30.0), TextContent::from("C"))
            .with_parent("p")
            .with_expand_parent(true);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![grandparent, parent, child], vec![]).unwrap();

        let p = state.internal_node("p").unwrap();
        assert_eq!(p.node.width, 70.0);
        assert_eq!(p.node.height, 70.0);

        let gp = state.internal_node("gp").unwrap();
        assert_eq!(gp.node.width, 100.0);
        assert_eq!(gp.node.height, 100.0);

        let c = state.internal_node("c").unwrap();
        assert_eq!(c.position_absolute.x, 50.0);
        assert_eq!(c.position_absolute.y, 50.0);
    }

    #[test]
    fn test_expand_parent_with_center_origin() {
        use crate::types::NodeOrigin;

        let parent = Node::new(
            "parent",
            (50.0, 50.0),
            (100.0, 100.0),
            TextContent::from("P"),
        )
        .with_origin(NodeOrigin::CENTER);
        let child = Node::new("child", (60.0, 60.0), (60.0, 60.0), TextContent::from("C"))
            .with_parent("parent")
            .with_expand_parent(true);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 120.0);
        assert_eq!(p.node.height, 120.0);
        assert_eq!(p.node.position.x, 60.0);
        assert_eq!(p.node.position.y, 60.0);
        assert_eq!(p.position_absolute.x, 0.0);
        assert_eq!(p.position_absolute.y, 0.0);
    }

    #[test]
    fn test_expand_parent_bypasses_parent_extent() {
        use crate::types::NodeExtent;

        let parent = Node::new("parent", (0.0, 0.0), (100.0, 100.0), TextContent::from("P"));
        let child = Node::new("child", (80.0, 80.0), (40.0, 40.0), TextContent::from("C"))
            .with_parent("parent")
            .with_expand_parent(true)
            .with_extent(NodeExtent::Parent);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let c = state.internal_node("child").unwrap();
        assert_eq!(c.node.position.x, 80.0);
        assert_eq!(c.node.position.y, 80.0);
        assert_eq!(c.position_absolute.x, 80.0);
        assert_eq!(c.position_absolute.y, 80.0);

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 120.0);
        assert_eq!(p.node.height, 120.0);
    }

    #[test]
    fn test_expand_parent_settles_against_coordinates() {
        use crate::types::{CoordinateExtent, NodeExtent, NodeOrigin};

        // Sixteen rows tall, reaching sixteen above its parent's top: the
        // parent grows once to hold it, its coordinates move with it, and
        // resolving again changes nothing.
        let parent = Node::new("parent", (0.0, 0.0), (2.0, 2.0), TextContent::from("P"));
        let child = Node::new("child", (0.0, 0.0), (1.0, 16.0), TextContent::from("C"))
            .with_parent("parent")
            .with_expand_parent(true)
            .with_origin(NodeOrigin::BOTTOM_RIGHT)
            .with_extent(NodeExtent::Coordinates(CoordinateExtent::from_coords(
                -5.0, -5.0, 30.0, 15.0,
            )));

        let mut state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();
        for _ in 0..3 {
            state.resolve_hierarchy();
            let p = state.internal_node("parent").unwrap();
            assert_eq!((p.position_absolute.y, p.node.height), (-16.0, 18.0));
            let c = state.internal_node("child").unwrap();
            assert_eq!(c.position_absolute.y, -16.0);
        }
    }

    #[test]
    fn test_expand_parent_no_expansion_needed() {
        let parent = Node::new("parent", (0.0, 0.0), (100.0, 100.0), TextContent::from("P"));
        let child = Node::new("child", (10.0, 10.0), (20.0, 20.0), TextContent::from("C"))
            .with_parent("parent")
            .with_expand_parent(true);

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 100.0);
        assert_eq!(p.node.height, 100.0);
        assert_eq!(p.position_absolute.x, 0.0);
        assert_eq!(p.position_absolute.y, 0.0);
    }

    #[test]
    fn test_child_without_expand_parent_does_not_expand() {
        let parent = Node::new("parent", (0.0, 0.0), (100.0, 100.0), TextContent::from("P"));
        let child = Node::new("child", (80.0, 80.0), (60.0, 60.0), TextContent::from("C"))
            .with_parent("parent");

        let state: Flow<TextContent, StepEdge> =
            Flow::with_graph(vec![parent, child], vec![]).unwrap();

        let p = state.internal_node("parent").unwrap();
        assert_eq!(p.node.width, 100.0);
        assert_eq!(p.node.height, 100.0);
    }
}

/// The one-node resolve held to the whole one, on random hierarchies.
#[cfg(test)]
mod one_node_resolve {
    use proptest::prelude::*;

    use crate::state::Flow;
    use crate::types::{CoordinateExtent, Edge, Node, NodeExtent, NodeOrigin, Position};
    use crate::ui::{StepEdge, TextContent};

    /// One node as generated: its parent among the nodes before it, where it
    /// sits, its size, whether it stretches its parent, how it is kept, and
    /// which point of it its position names.
    #[derive(Debug, Clone)]
    struct Spec {
        parent: Option<usize>,
        at: (i32, i32),
        size: (u8, u8),
        expand_parent: bool,
        extent: u8,
        origin: u8,
    }

    /// One change to one node, as the public setters make it.
    #[derive(Debug, Clone)]
    enum Change {
        SetPosition(usize, (i32, i32)),
        Move(usize, (i32, i32)),
        Resize(usize, (u8, u8)),
        Reparent(usize, Option<usize>),
    }

    fn spec(index: usize) -> impl Strategy<Value = Spec> {
        let parent = if index == 0 {
            Just(None).boxed()
        } else {
            proptest::option::weighted(0.6, 0..index).boxed()
        };
        (
            parent,
            (-20i32..40, -10i32..20),
            (2u8..24, 2u8..12),
            any::<bool>(),
            0u8..3,
            0u8..3,
        )
            .prop_map(|(parent, at, size, expand_parent, extent, origin)| Spec {
                parent,
                at,
                size,
                expand_parent,
                extent,
                origin,
            })
    }

    fn flow_and_changes() -> impl Strategy<Value = (Vec<Spec>, Vec<Change>)> {
        (2usize..12).prop_flat_map(|n| {
            let specs: Vec<_> = (0..n).map(spec).collect();
            let change = prop_oneof![
                (0..n, (-30i32..50, -15i32..25)).prop_map(|(i, at)| Change::SetPosition(i, at)),
                (0..n, (-20i32..20, -10i32..10)).prop_map(|(i, by)| Change::Move(i, by)),
                (0..n, (1u8..40, 1u8..20)).prop_map(|(i, size)| Change::Resize(i, size)),
                (0..n, proptest::option::of(0..n)).prop_map(|(i, p)| Change::Reparent(i, p)),
            ];
            (specs, proptest::collection::vec(change, 1..5))
        })
    }

    fn build(specs: &[Spec]) -> Flow {
        let nodes = specs
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut node = Node::new(
                    format!("n{i}"),
                    Position::new(s.at.0 as f64, s.at.1 as f64),
                    (s.size.0 as f64, s.size.1 as f64),
                    TextContent::from(""),
                )
                .with_expand_parent(s.expand_parent)
                .with_origin(
                    [
                        NodeOrigin::TOP_LEFT,
                        NodeOrigin::CENTER,
                        NodeOrigin::BOTTOM_RIGHT,
                    ][s.origin as usize],
                );
                node = match s.extent {
                    1 => node.with_extent(NodeExtent::Parent),
                    2 => node.with_extent(NodeExtent::Coordinates(CoordinateExtent::from_coords(
                        -5.0, -5.0, 30.0, 15.0,
                    ))),
                    _ => node,
                };
                if let Some(p) = s.parent {
                    node = node.with_parent(format!("n{p}"));
                }
                node
            })
            .collect();
        Flow::with_graph(nodes, Vec::<Edge<StepEdge>>::new()).unwrap()
    }

    /// Every node as the hierarchy leaves it.
    fn snapshot(flow: &Flow) -> Vec<String> {
        flow.nodes
            .iter()
            .map(|n| {
                format!(
                    "{} {:?} {}x{} {:?} {:?}",
                    n.node.id,
                    n.node.position,
                    n.node.width,
                    n.node.height,
                    n.position_absolute,
                    n.handle_bounds
                )
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        /// After each change to one node, the hierarchy is what resolving
        /// the whole flow would make it, and resolving it again changes
        /// nothing.
        #[test]
        fn a_change_to_one_node_resolves_as_the_whole_flow_would(
            (specs, changes) in flow_and_changes()
        ) {
            let mut flow = build(&specs);
            for change in &changes {
                let id = |i: &usize| format!("n{i}");
                match change {
                    Change::SetPosition(i, (x, y)) => {
                        flow.set_node_position(&id(i), Position::new(*x as f64, *y as f64));
                    }
                    Change::Move(i, (dx, dy)) => flow.move_node(&id(i), (*dx as f64, *dy as f64)),
                    Change::Resize(i, (w, h)) => {
                        flow.set_node_dimensions(&id(i), *w as f64, *h as f64);
                    }
                    Change::Reparent(i, p) => {
                        // A cycle is refused, and leaves the flow as it was.
                        let _ = flow.set_node_parent(&id(i), p.map(|p| id(&p)).as_deref());
                    }
                }
                let after = snapshot(&flow);
                flow.resolve_hierarchy();
                prop_assert_eq!(&after, &snapshot(&flow), "after {:?}", change);
                // And settled: resolving again moves nothing.
                flow.resolve_hierarchy();
                prop_assert_eq!(&after, &snapshot(&flow), "settled after {:?}", change);
            }
        }
    }
}

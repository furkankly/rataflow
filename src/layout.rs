//! Built-in layout algorithms for automatic node positioning.
//!
//! [`Sugiyama`] needs the `sugiyama` feature and [`Dagre`] the `dagre` feature.
//! Computing positions with your own algorithm needs nothing from here: apply
//! the result with [`Flow::set_node_positions`], which writes the whole batch
//! and resolves the hierarchy once.
//!
//! A layout places nodes and hands off: it runs once, and the flow is edited
//! from there. Edges always route from where their nodes are now, never from
//! what a layout planned, since a node can be moved after it.
//!
//! # Sugiyama layout (requires `sugiyama` feature)
//!
//! ```no_run
//! # use rataflow::{Edge, Flow, Node, StepEdge, Sugiyama};
//! # fn main() -> Result<(), rataflow::Error> {
//! # let nodes = vec![Node::from_text("a", (0.0, 0.0), "A")];
//! # let edges: Vec<Edge<StepEdge>> = vec![];
//! let mut flow = Flow::with_graph(nodes, edges)?;
//! flow.apply_layout(Sugiyama::vertical());
//! # Ok(())
//! # }
//! ```
//!
//! ## Node dimensions and spacing
//!
//! Sugiyama spacing is derived from **existing node dimensions**:
//!
//! - It reads `max_width` and `max_height` from nodes in the graph
//! - Default spacing is direction-aware: gaps are proportional to the relevant dimension
//!   (e.g., horizontal gaps use width, vertical gaps use height)
//! - This means nodes must have dimensions set before calling `apply_layout()`
//! - Handle positions are set automatically based on layout direction
//!
//! `from_edges()` uses uniform dimensions (based on the longest label)
//! to ensure consistent spacing and straight edge alignment.
//!
//! # Dagre layout (requires `dagre` feature)
//!
//! [`Dagre`] sizes what it places: each node takes its own width and height,
//! and each edge label gets a box of its own that the ranks make room for.
//!
//! ```no_run
//! # #![allow(unused)]
//! # use rataflow::Flow;
//! # let mut flow: Flow = Flow::new();
//! # #[cfg(feature = "dagre")]
//! # {
//! # use rataflow::Dagre;
//! flow.apply_layout(Dagre::vertical().with_rank_spacing(3.0));
//! # }
//! ```
//!
//! It also lays out groups. A node with a `parent_id` is placed inside its
//! parent, which is sized to hold it with a cell clear on every side, at any
//! depth, and is at least as wide as the width it was given, which is how a
//! caller makes room for a name written in it; [`Dagre::with_group_header`]
//! keeps rows free inside a group's top border for one. An edge to or from a
//! group is ranked against everything the group holds.
//!
//! [`Dagre::plan`] lays a flow out without applying it, returning a
//! [`DagrePlan`]: where the nodes go, where dagre kept room for each edge
//! label, and the points it ran each edge through.
//! [`apply_layout`](Flow::apply_layout) uses the nodes and drops the rest. A
//! caller drawing a flow nobody will move can keep the rest for its own edge
//! content; the library's edges never see it.

#[cfg(feature = "sugiyama")]
use std::collections::HashMap;

#[cfg(feature = "sugiyama")]
use crate::content::{EdgeContent, NodeContent};
#[cfg(feature = "sugiyama")]
use crate::state::Flow;
#[cfg(feature = "sugiyama")]
use crate::types::Position;

#[cfg(feature = "sugiyama")]
use crate::types::{Connection, Edge, Node};

#[cfg(feature = "sugiyama")]
use crate::ui::{StepEdge, TextContent};

#[cfg(feature = "sugiyama")]
use crate::error::Error;

// ============================================================================
// Core API (always available)
// ============================================================================

// ============================================================================
// Shared by the built-in layouts
// ============================================================================

#[cfg(any(feature = "sugiyama", feature = "dagre"))]
mod shared {
    use crate::content::{EdgeContent, NodeContent};
    use crate::state::Flow;
    use crate::types::HandlePosition;
    use sealed::Sealed;

    /// Direction of the layout flow.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum LayoutDirection {
        /// Nodes flow from top to bottom.
        #[default]
        TopToBottom,
        /// Nodes flow from left to right.
        LeftToRight,
        /// Nodes flow from bottom to top.
        BottomToTop,
        /// Nodes flow from right to left.
        RightToLeft,
    }

    impl LayoutDirection {
        pub(crate) fn source_position(self) -> HandlePosition {
            match self {
                LayoutDirection::TopToBottom => HandlePosition::Bottom,
                LayoutDirection::LeftToRight => HandlePosition::Right,
                LayoutDirection::BottomToTop => HandlePosition::Top,
                LayoutDirection::RightToLeft => HandlePosition::Left,
            }
        }

        pub(crate) fn target_position(self) -> HandlePosition {
            self.source_position().opposite()
        }
    }

    /// A built-in way of placing a flow's nodes, applied with
    /// [`Flow::apply_layout`].
    ///
    /// Implemented by [`Sugiyama`](crate::Sugiyama) and
    /// [`Dagre`](crate::Dagre), and sealed. Positions computed elsewhere need
    /// no implementation: [`Flow::set_node_positions`] applies them.
    pub trait Layout: Sealed {}

    /// Keeps [`Layout`] to the built-in layouts, and what it does out of
    /// reach: other crates can name it, not implement or call it.
    pub(crate) mod sealed {
        use crate::content::{EdgeContent, NodeContent};
        use crate::state::Flow;

        pub trait Sealed {
            /// Places the nodes of `flow`.
            fn apply_to<N: NodeContent, E: EdgeContent>(self, flow: &mut Flow<N, E>);
        }
    }

    impl<N: NodeContent, E: EdgeContent> Flow<N, E> {
        /// Positions every node with `layout`.
        ///
        /// # Example
        ///
        /// ```no_run
        /// # use rataflow::Flow;
        /// use rataflow::Sugiyama;
        ///
        /// # let mut flow: Flow = Flow::new();
        /// flow.apply_layout(Sugiyama::vertical());
        /// ```
        pub fn apply_layout(&mut self, layout: impl Layout) {
            layout.apply_to(self);
        }
    }
}

#[cfg(any(feature = "sugiyama", feature = "dagre"))]
pub use shared::{Layout, LayoutDirection};

// ============================================================================
// Sugiyama layout (feature-gated)
// ============================================================================

#[cfg(feature = "sugiyama")]
mod sugiyama {
    use super::*;
    use crate::layout::shared::sealed::Sealed;
    use crate::layout::{Layout, LayoutDirection};
    use rust_sugiyama::from_edges;

    /// Sugiyama layout algorithm (layered graph drawing).
    ///
    /// Arranges nodes in layers to minimize edge crossings.
    /// Well-suited for DAGs like flowcharts and dependency graphs.
    ///
    /// # Spacing defaults
    ///
    /// When `node_spacing`, `rank_spacing`, or `margin` are `None` (the default),
    /// values are derived from existing node dimensions with direction-aware logic:
    ///
    /// - `node_spacing`: equals the dimension perpendicular to flow
    /// - `rank_spacing`: equals the dimension along the flow
    ///
    /// For example, in a horizontal layout with 8×3 nodes:
    /// `node_spacing` defaults to 3 (height-based), `rank_spacing` to 8 (width-based).
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use rataflow::Flow;
    /// use rataflow::Sugiyama;
    ///
    /// # let mut flow: Flow = Flow::new();
    /// // Auto spacing (derived from node dimensions)
    /// flow.apply_layout(Sugiyama::vertical());
    ///
    /// // Custom spacing
    /// flow.apply_layout(Sugiyama::vertical().with_node_spacing(10.0));
    /// ```
    #[derive(Debug, Clone, Default)]
    pub struct Sugiyama {
        /// Layout flow direction (default: top-to-bottom).
        pub direction: LayoutDirection,
        /// Gap between nodes in the same rank. None = auto (perpendicular dimension).
        pub node_spacing: Option<f64>,
        /// Gap between ranks. None = auto (flow dimension).
        pub rank_spacing: Option<f64>,
        /// Margin around the graph. None = auto (smaller node dimension).
        pub margin: Option<f64>,
        /// If true, nodes in `from_edges` are sized to fit their content.
        /// If false (default), all nodes use uniform dimensions for cleaner alignment.
        pub auto_size: bool,
    }

    impl Sugiyama {
        /// Creates a new layout with default settings (top-to-bottom).
        pub fn new() -> Self {
            Self::default()
        }

        /// Creates a top-to-bottom layout (same as `new`).
        pub fn vertical() -> Self {
            Self::default()
        }

        /// Creates a left-to-right layout.
        pub fn horizontal() -> Self {
            Self {
                direction: LayoutDirection::LeftToRight,
                ..Default::default()
            }
        }

        /// Sets the layout direction.
        pub fn with_direction(mut self, direction: LayoutDirection) -> Self {
            self.direction = direction;
            self
        }

        /// Sets the gap between nodes in the same rank.
        pub fn with_node_spacing(mut self, spacing: f64) -> Self {
            self.node_spacing = Some(spacing);
            self
        }

        /// Sets the gap between ranks.
        pub fn with_rank_spacing(mut self, spacing: f64) -> Self {
            self.rank_spacing = Some(spacing);
            self
        }

        /// Sets the margin around the graph.
        pub fn with_margin(mut self, margin: f64) -> Self {
            self.margin = Some(margin);
            self
        }

        /// Sizes each node to its label in `from_edges`.
        /// Default is uniform dimensions (longest label) for cleaner edges.
        pub fn with_auto_size(mut self) -> Self {
            self.auto_size = true;
            self
        }
    }

    impl Layout for Sugiyama {}

    impl Sealed for Sugiyama {
        fn apply_to<N: NodeContent, E: EdgeContent>(self, flow: &mut Flow<N, E>) {
            let layout = self;
            if flow.nodes.is_empty() {
                return;
            }

            let id_to_idx: HashMap<&str, usize> = flow
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (n.id(), i))
                .collect();

            let graph_edges: Vec<(u32, u32)> = flow
                .edges
                .iter()
                .filter_map(|e| {
                    let source = *id_to_idx.get(e.source.as_str())?;
                    let target = *id_to_idx.get(e.target.as_str())?;
                    // A self-loop ranks nothing, and the engine takes one for a
                    // cycle it failed to remove.
                    (source != target).then_some((source as u32, target as u32))
                })
                .collect();

            let max_width = flow.nodes.iter().map(|n| n.node.width).fold(0.0, f64::max);
            let max_height = flow.nodes.iter().map(|n| n.node.height).fold(0.0, f64::max);

            // Direction-aware dimensions:
            // - perpendicular: siblings arranged along this axis
            // - parallel: layers stacked along this axis
            let (perpendicular_dim, parallel_dim) = match layout.direction {
                LayoutDirection::TopToBottom | LayoutDirection::BottomToTop => {
                    (max_width, max_height)
                }
                LayoutDirection::LeftToRight | LayoutDirection::RightToLeft => {
                    (max_height, max_width)
                }
            };

            let node_spacing = layout.node_spacing.unwrap_or(perpendicular_dim);
            let rank_spacing = layout.rank_spacing.unwrap_or(parallel_dim);
            let margin = layout.margin.unwrap_or(max_width.min(max_height));

            // Center-to-center spacing
            let sibling_spacing = perpendicular_dim + node_spacing;
            let rank_spacing_total = parallel_dim + rank_spacing;

            let config = rust_sugiyama::configure::Config {
                vertex_spacing: 1.0,
                ..Default::default()
            };
            let layouts = from_edges(&graph_edges, &config);

            for (result, _, _) in &layouts {
                // Sugiyama orders siblings to minimise edge crossings, but where
                // orderings tie — a plain fan-out, where every arrangement crosses
                // nothing — the tie-break lands reversed from the order the nodes
                // were declared in, so `a --> b, a --> c` renders c before b.
                // Mirroring a whole component is a reflection: it preserves the
                // crossing count exactly, so the minimisation is untouched and only
                // the tie-break flips back to declaration order.
                let sibling_extent = result.iter().map(|(_, (x, _))| *x).fold(f64::MIN, f64::max);

                for (vertex_id, (x, y)) in result {
                    if *vertex_id >= flow.nodes.len() {
                        continue;
                    }

                    let sibling = sibling_extent - *x;

                    // sugiyama x = sibling position, y = rank/layer
                    let (pos_x, pos_y) = match layout.direction {
                        LayoutDirection::TopToBottom => (
                            sibling * sibling_spacing + margin,
                            *y * rank_spacing_total + margin,
                        ),
                        LayoutDirection::BottomToTop => (
                            sibling * sibling_spacing + margin,
                            -*y * rank_spacing_total + margin,
                        ),
                        LayoutDirection::LeftToRight => (
                            *y * rank_spacing_total + margin,
                            sibling * sibling_spacing + margin,
                        ),
                        LayoutDirection::RightToLeft => (
                            -*y * rank_spacing_total + margin,
                            sibling * sibling_spacing + margin,
                        ),
                    };

                    let node = &mut flow.nodes[*vertex_id];
                    node.node.position = Position::new(pos_x, pos_y);
                    node.node.source_position = layout.direction.source_position();
                    node.node.target_position = layout.direction.target_position();
                }
            }

            flow.resolve_hierarchy();
        }
    }

    /// Conversion trait for edge tuples in [`Flow::from_edges`].
    ///
    /// Accepts `(&str, &str)` for unlabelled edges or `(&str, &str, &str)` for labelled edges,
    /// following the same pattern as petgraph's `IntoWeightedEdge`.
    pub trait IntoEdge<'a> {
        /// Converts into a `(source, target, optional_label)` tuple.
        fn into_edge(self) -> (&'a str, &'a str, Option<&'a str>);
    }

    impl<'a> IntoEdge<'a> for (&'a str, &'a str) {
        fn into_edge(self) -> (&'a str, &'a str, Option<&'a str>) {
            (self.0, self.1, None)
        }
    }

    impl<'a> IntoEdge<'a> for (&'a str, &'a str, &'a str) {
        fn into_edge(self) -> (&'a str, &'a str, Option<&'a str>) {
            (self.0, self.1, Some(self.2))
        }
    }

    impl Flow<TextContent, StepEdge> {
        /// Creates a graph from edge tuples with Sugiyama layout.
        ///
        /// Each tuple defines an edge between two nodes. Nodes are created automatically
        /// from the unique names, with the name used as both the node ID and display text.
        /// Nodes use [`TextContent`] and edges use [`StepEdge`] as defaults.
        ///
        /// Accepts `(&str, &str)` for unlabelled edges or `(&str, &str, &str)` to set
        /// edge labels inline.
        ///
        /// For custom content types, use [`Flow::with_graph`] + [`Flow::apply_layout`]
        /// instead.
        ///
        /// Handle positions are set automatically based on layout direction
        /// (e.g., vertical uses Bottom→Top).
        ///
        /// By default, all nodes use **uniform dimensions** (longest name width)
        /// for clean edge alignment. Use `.with_auto_size()` for per-node sizing.
        ///
        /// # Arguments
        ///
        /// * `edges` - Slice of `(source, target)` or `(source, target, label)` tuples
        /// * `layout` - Sugiyama layout configuration
        ///
        /// # Example
        ///
        /// ```no_run
        /// use rataflow::{Flow, Sugiyama};
        ///
        /// # fn main() -> Result<(), rataflow::Error> {
        /// // Unlabelled edges
        /// let flow: Flow = Flow::from_edges(
        ///     &[("Start", "Process"), ("Process", "End")],
        ///     Sugiyama::vertical(),
        /// )?;
        ///
        /// // Labelled edges
        /// let flow: Flow = Flow::from_edges(
        ///     &[("Start", "Process", "step 1"), ("Process", "End", "step 2")],
        ///     Sugiyama::vertical(),
        /// )?;
        /// # Ok(())
        /// # }
        /// ```
        pub fn from_edges<'a, D: IntoEdge<'a> + Copy>(
            edges: &[D],
            layout: Sugiyama,
        ) -> Result<Self, Error> {
            let mut labels: Vec<&str> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for edge in edges {
                let (source, target, _) = (*edge).into_edge();
                if seen.insert(source) {
                    labels.push(source);
                }
                if seen.insert(target) {
                    labels.push(target);
                }
            }

            let nodes: Vec<Node<TextContent>> = if layout.auto_size {
                // Each node sized to its own content
                labels
                    .iter()
                    .map(|label| Node::from_text(*label, (0.0, 0.0), *label))
                    .collect()
            } else {
                // Uniform dimensions from longest label
                let max_width = labels.iter().map(|l| l.len()).max().unwrap_or(0) + 2;
                let height = 3;
                labels
                    .iter()
                    .map(|label| {
                        Node::new(
                            *label,
                            (0.0, 0.0),
                            (max_width as f64, height as f64),
                            TextContent::from(*label),
                        )
                    })
                    .collect()
            };

            let flow_edges: Vec<Edge<StepEdge>> = edges
                .iter()
                .map(|edge| {
                    let (src, tgt, label) = (*edge).into_edge();
                    let conn = Connection::new(src, None, tgt, None);
                    let mut e = Edge::new(conn.edge_id(), src, tgt);
                    if let Some(l) = label {
                        e = e.with_label(l);
                    }
                    e
                })
                .collect();

            let mut state = Self::with_graph(nodes, flow_edges)?;
            state.apply_layout(layout);
            Ok(state)
        }
    }
}

#[cfg(feature = "sugiyama")]
pub use sugiyama::{IntoEdge, Sugiyama};

// ============================================================================
// Dagre layout (feature-gated)
// ============================================================================

#[cfg(feature = "dagre")]
mod dagre {
    use std::collections::{HashMap, HashSet};

    use dugong::graphlib::{Graph, GraphOptions};
    use dugong::{EdgeLabel, GraphLabel, NodeLabel, RankDir};
    use ratatui::text::Line;

    use crate::content::{EdgeContent, NodeContent};
    use crate::layout::shared::sealed::Sealed;
    use crate::layout::{Layout, LayoutDirection};
    use crate::state::Flow;
    use crate::types::Position;

    /// Dagre's layered layout, through [`dugong`], its Rust port.
    ///
    /// It places nodes and nothing else, as [`Sugiyama`](crate::Sugiyama)
    /// does: what it adds is that it sizes what it places. Each node takes its
    /// own width and height rather than a cell of a uniform grid, and each edge
    /// label is a box of its own text that the ranks make room for, so a label
    /// has space between the nodes it sits between. Edges route themselves from
    /// their handles as always; dagre's own edge routes are not used.
    ///
    /// Distances are in world units, a cell each when the viewport is unzoomed.
    ///
    /// A nested node (one with a `parent_id`) is laid out inside its parent,
    /// and the parent is sized to hold its children with a cell clear on every
    /// side, and to at least the width it was given. An edge to or from a
    /// parent is ranked against every node it holds, since dagre ranks none
    /// that ends on a group. [`with_group_header`](Self::with_group_header)
    /// keeps rows free inside a parent's top border.
    ///
    /// Where dagre kept room for each label, and the points it ran each edge
    /// through, are not applied; [`plan`](Self::plan) returns them.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use rataflow::Flow;
    /// use rataflow::Dagre;
    ///
    /// # let mut flow: Flow = Flow::new();
    /// flow.apply_layout(Dagre::vertical().with_rank_spacing(4.0));
    /// ```
    #[derive(Debug, Clone)]
    pub struct Dagre {
        /// Layout flow direction (default: top-to-bottom).
        pub direction: LayoutDirection,
        /// Gap between neighbouring nodes in a rank. Default 2.
        pub node_spacing: f64,
        /// Gap between ranks. Default 4. With any edge label present, half of
        /// it is the gap between a rank of nodes and a rank of labels.
        pub rank_spacing: f64,
        /// Gap between neighbouring edges in a rank. Default 1.
        pub edge_spacing: f64,
        /// Margin around the graph. Default 1.
        pub margin: f64,
        /// Rows kept free just inside a group's top border, above what it
        /// holds, for a name drawn there. Default 0.
        pub group_header: f64,
    }

    impl Default for Dagre {
        fn default() -> Self {
            Self {
                direction: LayoutDirection::default(),
                node_spacing: 2.0,
                rank_spacing: 4.0,
                edge_spacing: 1.0,
                margin: 1.0,
                group_header: 0.0,
            }
        }
    }

    impl Dagre {
        /// Creates a top-to-bottom layout.
        pub fn new() -> Self {
            Self::default()
        }

        /// Creates a top-to-bottom layout (same as `new`).
        pub fn vertical() -> Self {
            Self::default()
        }

        /// Creates a left-to-right layout.
        pub fn horizontal() -> Self {
            Self {
                direction: LayoutDirection::LeftToRight,
                ..Self::default()
            }
        }

        /// Sets the layout direction.
        pub fn with_direction(mut self, direction: LayoutDirection) -> Self {
            self.direction = direction;
            self
        }

        /// Sets the gap between nodes in the same rank.
        pub fn with_node_spacing(mut self, spacing: f64) -> Self {
            self.node_spacing = spacing;
            self
        }

        /// Sets the gap between ranks.
        pub fn with_rank_spacing(mut self, spacing: f64) -> Self {
            self.rank_spacing = spacing;
            self
        }

        /// Sets the gap between edges in the same rank.
        pub fn with_edge_spacing(mut self, spacing: f64) -> Self {
            self.edge_spacing = spacing;
            self
        }

        /// Sets the margin around the graph.
        pub fn with_margin(mut self, margin: f64) -> Self {
            self.margin = margin;
            self
        }

        /// Sets the rows kept free just inside a group's top border.
        pub fn with_group_header(mut self, rows: f64) -> Self {
            self.group_header = rows;
            self
        }
    }

    /// What a [`Dagre`] layout decided, before it is applied: where each node
    /// goes, where dagre kept room for each edge label, and the points it ran
    /// each edge through.
    ///
    /// [`Flow::apply_layout`] uses the nodes and drops the rest, because a flow
    /// is edited after: once a node moves, a place kept for a label beside it
    /// may be taken, and no edge should depend on how the nodes got where they
    /// are. A caller drawing a flow nobody will move can keep the rest from
    /// [`Dagre::plan`] and use it in its own edge content.
    #[derive(Debug, Clone)]
    pub struct DagrePlan {
        direction: LayoutDirection,
        /// Top-left corner in the world and size, by node id.
        placed: HashMap<String, (Position, f64, f64)>,
        /// The middle of the room kept for each labelled edge's label, by
        /// edge id, in the world.
        labels: HashMap<String, Position>,
        /// The points dagre ran each edge through, by edge id, in the world.
        paths: HashMap<String, Vec<Position>>,
    }

    impl DagrePlan {
        /// The middle of the room dagre kept for this edge's label, in world
        /// coordinates, as [`Path::label_position`](crate::Path::label_position)
        /// holds one. `None` for an edge with no label, or one dagre did not
        /// lay out.
        pub fn label_position(&self, edge_id: &str) -> Option<Position> {
            self.labels.get(edge_id).copied()
        }

        /// The points dagre ran this edge through, in world coordinates, from
        /// where it leaves its source to where it meets its target: one at
        /// every rank it crosses, its label's among them, in the order across
        /// each rank dagre chose to keep edges from crossing.
        ///
        /// Made for a curve through them, not a grid: consecutive points can
        /// sit at a slant, and two edges' points can sit closer than a cell.
        /// An edge to a group runs to the node in it that stood in for the
        /// group. `None` for an edge dagre did not lay out, such as one
        /// between a group and what it holds.
        pub fn edge_points(&self, edge_id: &str) -> Option<&[Position]> {
            self.paths.get(edge_id).map(Vec::as_slice)
        }

        /// Moves the nodes of `flow` where the plan puts them.
        pub fn apply<N: NodeContent, E: EdgeContent>(&self, flow: &mut Flow<N, E>) {
            let placed = &self.placed;
            for n in &mut flow.nodes {
                let Some(&(at, w, h)) = placed.get(&n.node.id) else {
                    continue;
                };
                let parent = n.node.parent_id.as_deref().and_then(|p| placed.get(p));
                n.node.position = match parent {
                    Some((p, ..)) => Position::new(at.x - p.x, at.y - p.y),
                    None => at,
                };
                (n.node.width, n.node.height) = (w, h);
                n.node.source_position = self.direction.source_position();
                n.node.target_position = self.direction.target_position();
            }
            flow.resolve_hierarchy();
        }
    }

    impl Layout for Dagre {}

    impl Sealed for Dagre {
        fn apply_to<N: NodeContent, E: EdgeContent>(self, flow: &mut Flow<N, E>) {
            if let Some(plan) = self.plan(flow) {
                plan.apply(flow);
            }
        }
    }

    impl Dagre {
        /// Lays `flow` out without moving it: what [`Flow::apply_layout`] would
        /// do, and where dagre kept room for the labels. `None` for an empty
        /// flow, or one dagre could not lay out.
        pub fn plan<N: NodeContent, E: EdgeContent>(&self, flow: &Flow<N, E>) -> Option<DagrePlan> {
            if flow.nodes.is_empty() {
                return None;
            }

            let ids: HashSet<&str> = flow.nodes.iter().map(|n| n.node.id.as_str()).collect();
            // How many groups each node sits in. Dagre draws a group tight
            // around what it holds, so a node is laid out larger for each
            // group around it, and each group is then shrunk by as much for
            // each group around it in turn: every border keeps a cell clear
            // of what is inside, at every depth, and a group only ever
            // shrinks from where dagre put it, so it cannot reach a node
            // outside. Across the flow that is a cell a side per group; along
            // it, half that, since ranks are already apart: measured on seven
            // grouped graphs, one to three deep, both directions, half held a
            // cell clear in all of them and saved up to seven rows.
            let parent_of: HashMap<&str, &str> = flow
                .nodes
                .iter()
                .filter_map(|n| {
                    let parent = n.node.parent_id.as_deref().filter(|p| ids.contains(p))?;
                    Some((n.node.id.as_str(), parent))
                })
                .collect();
            let depth = |id: &str| {
                let mut at = id;
                let mut depth = 0;
                while let Some(&parent) = parent_of.get(at) {
                    depth += 1;
                    at = parent;
                    if depth > ids.len() {
                        break;
                    }
                }
                depth as f64
            };
            // Whether `outer` holds `inner`, at any depth.
            let holds = |outer: &str, inner: &str| {
                let mut at = inner;
                for _ in 0..ids.len() {
                    match parent_of.get(at) {
                        Some(&parent) if parent == outer => return true,
                        Some(&parent) => at = parent,
                        None => break,
                    }
                }
                false
            };
            let groups: HashSet<&str> = parent_of.values().copied().collect();
            let vertical = matches!(
                self.direction,
                LayoutDirection::TopToBottom | LayoutDirection::BottomToTop
            );
            // Whole cells across the flow and along it, for a node this deep.
            let margins = |depth: f64| (2.0 * depth, depth);
            fn leaves_of(
                g: &Graph<NodeLabel, EdgeLabel, GraphLabel>,
                id: &str,
                out: &mut Vec<String>,
            ) {
                let children = g.children(id);
                if children.is_empty() {
                    out.push(id.to_string());
                }
                for child in children {
                    leaves_of(g, child, out);
                }
            }
            let run = || {
                let mut g: Graph<NodeLabel, EdgeLabel, GraphLabel> = Graph::new(GraphOptions {
                    multigraph: true,
                    compound: true,
                    directed: true,
                });
                g.set_graph(GraphLabel {
                    rankdir: match self.direction {
                        LayoutDirection::TopToBottom => RankDir::TB,
                        LayoutDirection::BottomToTop => RankDir::BT,
                        LayoutDirection::LeftToRight => RankDir::LR,
                        LayoutDirection::RightToLeft => RankDir::RL,
                    },
                    nodesep: self.node_spacing,
                    ranksep: self.rank_spacing,
                    edgesep: self.edge_spacing,
                    marginx: self.margin,
                    marginy: self.margin,
                    ..Default::default()
                });

                for n in &flow.nodes {
                    let id = n.node.id.as_str();
                    let (across, along) = if groups.contains(id) {
                        (0.0, 0.0)
                    } else {
                        margins(depth(id))
                    };
                    let (mw, mh) = if vertical {
                        (across, along)
                    } else {
                        (along, across)
                    };
                    g.set_node(
                        n.node.id.clone(),
                        NodeLabel {
                            width: n.node.width + mw,
                            height: n.node.height + mh,
                            ..Default::default()
                        },
                    );
                }
                for n in &flow.nodes {
                    if let Some(parent) = n.node.parent_id.as_deref().filter(|p| ids.contains(p)) {
                        g.set_parent(n.node.id.clone(), parent);
                    }
                }
                // Dagre ranks no edge that ends on a group, so one is laid out as
                // edges to every node the group holds, at any depth: an edge out
                // of a group puts its target after all of them, one into it puts
                // all of them after its source. Only the layout sees these; the
                // edge is still drawn to the group.
                let leaves = |id: &str| {
                    let mut out = Vec::new();
                    leaves_of(&g, id, &mut out);
                    out
                };
                let mut stand_ins = Vec::new();
                // Each edge's first stand-in, which carries its name and label.
                let mut named = Vec::new();
                for e in &flow.edges {
                    if !ids.contains(e.source.as_str()) || !ids.contains(e.target.as_str()) {
                        continue;
                    }
                    // Between a group and what it holds, an edge ranks nothing:
                    // its stand-ins would rank the group's nodes against each
                    // other, against the order their own edges give them.
                    if holds(&e.source, &e.target) || holds(&e.target, &e.source) {
                        continue;
                    }
                    // A label is a box of its text with a cell of room either side.
                    let (width, height) = e.label.as_deref().map_or((0.0, 0.0), |l| {
                        let widest = l.lines().map(|l| Line::raw(l).width()).max().unwrap_or(0);
                        (widest as f64 + 2.0, l.lines().count().max(1) as f64)
                    });
                    let pairs = leaves(&e.source)
                        .into_iter()
                        .flat_map(|s| leaves(&e.target).into_iter().map(move |t| (s.clone(), t)));
                    for (i, (source, target)) in pairs.enumerate() {
                        // The label rides on the first; the rest are bare.
                        let (width, height) = if i == 0 { (width, height) } else { (0.0, 0.0) };
                        let name = if i == 0 {
                            e.id.clone()
                        } else {
                            format!("{}#{i}", e.id)
                        };
                        if i == 0 {
                            named.push((e.id.clone(), source.clone(), target.clone(), width > 0.0));
                        }
                        stand_ins.push((source, target, name, width, height));
                    }
                }
                for (source, target, name, width, height) in stand_ins {
                    g.set_edge_named(
                        source,
                        target,
                        Some(name),
                        Some(EdgeLabel {
                            width,
                            height,
                            weight: 1.0,
                            ..Default::default()
                        }),
                    );
                }

                dugong::layout(&mut g).ok()?;
                Some((g, named))
            };

            let (g, named) = run()?;
            let mut labels: HashMap<String, Position> = HashMap::new();
            let mut paths: HashMap<String, Vec<Position>> = HashMap::new();
            for (id, source, target, is_labelled) in &named {
                let Some(edge) = g.edge(source, target, Some(id)) else {
                    continue;
                };
                if let (true, Some(x), Some(y)) = (*is_labelled, edge.x, edge.y) {
                    labels.insert(id.clone(), Position::new(x, y));
                }
                let points: Vec<Position> = edge
                    .points
                    .iter()
                    .map(|p| Position::new(p.x, p.y))
                    .collect();
                if points.len() >= 2 {
                    paths.insert(id.clone(), points);
                }
            }

            // Top-left corners in the world, on whole units so every border
            // lands on a cell, and the size of each: a group's is dagre's.
            let mut placed: HashMap<String, (Position, f64, f64)> = HashMap::new();
            for n in &flow.nodes {
                let Some(label) = g.node(&n.node.id) else {
                    continue;
                };
                let (Some(x), Some(y)) = (label.x, label.y) else {
                    continue;
                };
                let (w, h) = if g.children(&n.node.id).is_empty() {
                    (n.node.width, n.node.height)
                } else {
                    let (across, along) = margins(depth(&n.node.id));
                    let (iw, ih) = if vertical {
                        (across, along)
                    } else {
                        (along, across)
                    };
                    (label.width.round() - iw, label.height.round() - ih)
                };
                let corner = Position::new((x - w / 2.0).round(), (y - h / 2.0).round());
                placed.insert(n.node.id.clone(), (corner, w, h));
            }
            // A group is at least as wide as it was given, which is how a
            // caller makes room for a title in its border; dagre sizes it by
            // what it holds alone. One short of its width gets the columns it
            // lacks, half just inside each border: everything right of a new
            // column moves right, and every group spanning it grows, which is
            // the group and each group around it. Nothing beside it can be
            // run into, since it moves with the rest, and the group's own
            // nodes stay centred. Deepest first, so a group that grows is
            // measured again as part of the one around it.
            let mut short: Vec<(&str, f64)> = flow
                .nodes
                .iter()
                .filter(|n| groups.contains(n.node.id.as_str()))
                .map(|n| (n.node.id.as_str(), n.node.width))
                .collect();
            short.sort_by(|a, b| depth(b.0).total_cmp(&depth(a.0)));
            // Room inserted at `at` along one axis: what starts past it moves
            // on, and a group spanning it grows.
            let insert = |placed: &mut HashMap<String, (Position, f64, f64)>,
                          labels: &mut HashMap<String, Position>,
                          paths: &mut HashMap<String, Vec<Position>>,
                          across: bool,
                          at: f64,
                          d: f64| {
                for point in labels.values_mut().chain(paths.values_mut().flatten()) {
                    let start = if across { &mut point.x } else { &mut point.y };
                    if *start >= at {
                        *start += d;
                    }
                }
                for (id, (corner, w, h)) in placed.iter_mut() {
                    let (start, size) = if across {
                        (&mut corner.x, w)
                    } else {
                        (&mut corner.y, h)
                    };
                    if *start >= at {
                        *start += d;
                    } else if *start + *size > at && groups.contains(id.as_str()) {
                        *size += d;
                    }
                }
            };
            for (id, given) in short {
                let Some(&(corner, w, _)) = placed.get(id) else {
                    continue;
                };
                let lack = (given - w).ceil();
                if lack <= 0.0 {
                    continue;
                }
                let left = (lack / 2.0).floor();
                insert(
                    &mut placed,
                    &mut labels,
                    &mut paths,
                    true,
                    corner.x + 0.5,
                    left,
                );
                insert(
                    &mut placed,
                    &mut labels,
                    &mut paths,
                    true,
                    corner.x + w + left - 0.5,
                    lack - left,
                );
            }
            // The header, in the same way: rows just inside each group's top
            // border, deepest first, so what it holds moves down clear of it.
            if self.group_header > 0.0 {
                let mut deepest: Vec<&str> = groups.iter().copied().collect();
                deepest.sort_by(|a, b| depth(b).total_cmp(&depth(a)).then(a.cmp(b)));
                for id in deepest {
                    if let Some(&(corner, ..)) = placed.get(id) {
                        insert(
                            &mut placed,
                            &mut labels,
                            &mut paths,
                            false,
                            corner.y + 0.5,
                            self.group_header,
                        );
                    }
                }
            }

            Some(DagrePlan {
                direction: self.direction,
                placed,
                labels,
                paths,
            })
        }
    }
}

#[cfg(feature = "dagre")]
pub use dagre::{Dagre, DagrePlan};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Node;
    use crate::ui::TextContent;

    #[cfg(feature = "sugiyama")]
    mod sugiyama_tests {
        use super::*;
        use crate::layout::Sugiyama;
        use crate::types::{Edge, HandlePosition};
        use crate::ui::StepEdge;

        #[test]
        fn vertical_layout_sets_bottom_top_handles() {
            let nodes = vec![
                Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("A")),
                Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("B")),
            ];
            let edges: Vec<Edge<StepEdge>> = vec![Edge::new("e1", "a", "b")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Sugiyama::vertical());

            let a = flow.node("a").unwrap();
            let b = flow.node("b").unwrap();
            assert_eq!(a.source_position, HandlePosition::Bottom);
            assert_eq!(a.target_position, HandlePosition::Top);
            assert_eq!(b.source_position, HandlePosition::Bottom);
            assert_eq!(b.target_position, HandlePosition::Top);
        }

        #[test]
        fn siblings_keep_declaration_order() {
            // A fan-out has no crossings to minimise, so every sibling ordering
            // ties and the layout is free to pick any of them. It should pick the
            // one the caller wrote down.
            let ids = ["a", "b", "c", "d", "e"];
            let nodes: Vec<Node<TextContent>> = std::iter::once("root")
                .chain(ids)
                .map(|id| Node::new(id, (0.0, 0.0), (10.0, 3.0), TextContent::from(id)))
                .collect();
            let edges: Vec<Edge<StepEdge>> = ids
                .iter()
                .enumerate()
                .map(|(i, id)| Edge::new(format!("e{i}"), "root", *id))
                .collect();

            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Sugiyama::vertical());

            let xs: Vec<f64> = ids
                .iter()
                .map(|id| flow.node(id).unwrap().position.x)
                .collect();
            assert!(
                xs.windows(2).all(|w| w[0] < w[1]),
                "siblings should run left to right in declaration order, got {xs:?}"
            );

            // Horizontal flow stacks siblings on the other axis; same rule applies.
            flow.apply_layout(Sugiyama::horizontal());
            let ys: Vec<f64> = ids
                .iter()
                .map(|id| flow.node(id).unwrap().position.y)
                .collect();
            assert!(
                ys.windows(2).all(|w| w[0] < w[1]),
                "siblings should run top to bottom in declaration order, got {ys:?}"
            );
        }

        #[test]
        fn horizontal_layout_sets_right_left_handles() {
            let nodes = vec![
                Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("A")),
                Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("B")),
            ];
            let edges: Vec<Edge<StepEdge>> = vec![Edge::new("e1", "a", "b")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Sugiyama::horizontal());

            let a = flow.node("a").unwrap();
            assert_eq!(a.source_position, HandlePosition::Right);
            assert_eq!(a.target_position, HandlePosition::Left);
        }

        #[test]
        fn layout_positions_nodes_distinctly() {
            let nodes = vec![
                Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("A")),
                Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("B")),
                Node::new("c", (0.0, 0.0), (10.0, 3.0), TextContent::from("C")),
            ];
            let edges: Vec<Edge<StepEdge>> =
                vec![Edge::new("e1", "a", "b"), Edge::new("e2", "a", "c")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Sugiyama::vertical());

            let a = flow.node("a").unwrap().position;
            let b = flow.node("b").unwrap().position;
            let c = flow.node("c").unwrap().position;

            // All three should have distinct positions
            assert!(
                a != b && a != c && b != c,
                "Nodes should have distinct positions: a={a:?}, b={b:?}, c={c:?}"
            );

            // "a" is the root, "b" and "c" are children → a should be in an earlier rank
            assert!(
                a.y < b.y,
                "Root should be above children in vertical layout"
            );
            assert!(
                a.y < c.y,
                "Root should be above children in vertical layout"
            );
        }

        #[test]
        fn a_self_loop_does_not_change_the_layout() {
            let plain = Flow::from_edges(&[("A", "B"), ("B", "C")], Sugiyama::vertical()).unwrap();
            let looped =
                Flow::from_edges(&[("A", "B"), ("B", "B"), ("B", "C")], Sugiyama::vertical())
                    .unwrap();

            for id in ["A", "B", "C"] {
                assert_eq!(
                    looped.node(id).unwrap().position,
                    plain.node(id).unwrap().position
                );
            }
        }

        #[test]
        fn from_edges_deduplicates_nodes() {
            let flow =
                Flow::from_edges(&[("A", "B"), ("B", "C"), ("A", "C")], Sugiyama::vertical())
                    .unwrap();

            // 3 unique nodes despite "A", "B", "C" appearing multiple times in edges
            assert_eq!(flow.nodes().count(), 3);
            assert!(flow.node("A").is_some());
            assert!(flow.node("B").is_some());
            assert!(flow.node("C").is_some());
        }

        #[test]
        fn from_edges_with_labels() {
            let flow = Flow::from_edges(
                &[("A", "B", "label1"), ("B", "C", "label2")],
                Sugiyama::vertical(),
            )
            .unwrap();

            assert_eq!(flow.edges().len(), 2);
            assert_eq!(flow.edges()[0].label.as_deref(), Some("label1"));
            assert_eq!(flow.edges()[1].label.as_deref(), Some("label2"));
        }
    }

    #[cfg(feature = "dagre")]
    mod dagre_tests {
        use super::*;
        use crate::layout::Dagre;
        use crate::types::Edge;
        use crate::ui::StepEdge;

        fn flow(edges: &[(&str, &str, Option<&str>)]) -> Flow<TextContent, StepEdge> {
            let mut ids: Vec<&str> = Vec::new();
            for (a, b, _) in edges {
                for id in [a, b] {
                    if !ids.contains(id) {
                        ids.push(id);
                    }
                }
            }
            let nodes = ids
                .iter()
                .map(|id| Node::new(*id, (0.0, 0.0), (10.0, 3.0), TextContent::from(*id)))
                .collect();
            let edges = edges
                .iter()
                .enumerate()
                .map(|(i, (a, b, label))| {
                    let e = Edge::new(format!("e{i}"), *a, *b);
                    match label {
                        Some(l) => e.with_label(*l),
                        None => e,
                    }
                })
                .collect();
            Flow::with_graph(nodes, edges).unwrap()
        }

        #[test]
        fn a_label_widens_the_gap_it_sits_in() {
            // Left to right, a label runs along the gap between two ranks: the
            // gap has to be at least as wide as the label.
            let label = "a fairly long label";
            let mut flow = flow(&[("a", "b", Some(label))]);
            flow.apply_layout(Dagre::horizontal());
            let a = flow.node_bounds("a").unwrap();
            let b = flow.node_bounds("b").unwrap();
            let gap = b.position.x - a.right();
            assert!(
                gap >= label.len() as f64,
                "a gap of {gap} for a label of {}",
                label.len()
            );
        }

        #[test]
        fn ranks_run_with_the_direction() {
            let mut flow = flow(&[("a", "b", None)]);
            flow.apply_layout(Dagre::vertical());
            let (a, b) = (
                flow.node_bounds("a").unwrap(),
                flow.node_bounds("b").unwrap(),
            );
            assert!(b.position.y >= a.bottom());
            flow.apply_layout(Dagre::vertical().with_direction(LayoutDirection::BottomToTop));
            let (a, b) = (
                flow.node_bounds("a").unwrap(),
                flow.node_bounds("b").unwrap(),
            );
            assert!(a.position.y >= b.bottom());
        }

        #[test]
        fn a_nested_node_is_placed_inside_its_parent() {
            let nodes = vec![
                Node::new("group", (0.0, 0.0), (1.0, 1.0), TextContent::from("")),
                Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("a"))
                    .with_parent("group"),
                Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("b"))
                    .with_parent("group"),
                Node::new("c", (0.0, 0.0), (10.0, 3.0), TextContent::from("c")),
            ];
            let edges: Vec<Edge<StepEdge>> =
                vec![Edge::new("e0", "a", "b"), Edge::new("e1", "b", "c")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Dagre::vertical());
            let group = flow.node_bounds("group").unwrap();
            for id in ["a", "b"] {
                let node = flow.node_bounds(id).unwrap();
                assert!(
                    group.contains(&node),
                    "{id} at {node:?} is outside {group:?}"
                );
            }
            assert!(!group.intersects(&flow.node_bounds("c").unwrap()));
        }

        /// A group header keeps its rows free above everything the group holds.
        #[test]
        fn a_group_header_keeps_its_rows_free() {
            let nodes = vec![
                Node::new("group", (0.0, 0.0), (1.0, 1.0), TextContent::from("")),
                Node::new("a", (0.0, 0.0), (5.0, 3.0), TextContent::from("a")).with_parent("group"),
                Node::new("b", (0.0, 0.0), (5.0, 3.0), TextContent::from("b")),
            ];
            let edges: Vec<Edge<StepEdge>> = vec![Edge::new("e0", "a", "b")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Dagre::vertical().with_group_header(1.0));
            let (group, a) = (
                flow.node_bounds("group").unwrap(),
                flow.node_bounds("a").unwrap(),
            );
            // The border, the header row, and the cell every group keeps clear.
            assert!(a.y() >= group.y() + 3.0, "{a:?} in {group:?}");
            assert!(group.contains(&a));
            assert!(!group.intersects(&flow.node_bounds("b").unwrap()));
        }

        /// A group is at least as wide as it was given, with what it holds
        /// still inside and clear of whatever sits beside it.
        #[test]
        fn a_group_is_as_wide_as_it_was_given() {
            for layout in [Dagre::vertical(), Dagre::horizontal()] {
                let nodes = vec![
                    Node::new("group", (0.0, 0.0), (40.0, 1.0), TextContent::from("")),
                    Node::new("a", (0.0, 0.0), (5.0, 3.0), TextContent::from("a"))
                        .with_parent("group"),
                    Node::new("b", (0.0, 0.0), (5.0, 3.0), TextContent::from("b"))
                        .with_parent("group"),
                    Node::new("c", (0.0, 0.0), (5.0, 3.0), TextContent::from("c")),
                    Node::new("d", (0.0, 0.0), (5.0, 3.0), TextContent::from("d")),
                ];
                let edges: Vec<Edge<StepEdge>> = vec![
                    Edge::new("e0", "a", "b"),
                    Edge::new("e1", "c", "a"),
                    Edge::new("e2", "b", "d"),
                ];
                let mut flow = Flow::with_graph(nodes, edges).unwrap();
                flow.apply_layout(layout);
                let group = flow.node_bounds("group").unwrap();
                assert!(group.width() >= 40.0, "{group:?}");
                for id in ["a", "b"] {
                    assert!(group.contains(&flow.node_bounds(id).unwrap()), "{id}");
                }
                for id in ["c", "d"] {
                    assert!(!group.intersects(&flow.node_bounds(id).unwrap()), "{id}");
                }
            }
        }

        /// An edge from a group puts what it points at after everything the
        /// group holds, and the group keeps a cell clear of what it holds.
        #[test]
        fn an_edge_from_a_group_ranks_after_all_it_holds() {
            let nodes = vec![
                Node::new("group", (0.0, 0.0), (1.0, 1.0), TextContent::from("")),
                Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("a"))
                    .with_parent("group"),
                Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("b"))
                    .with_parent("group"),
                Node::new("c", (0.0, 0.0), (10.0, 3.0), TextContent::from("c")),
            ];
            let edges: Vec<Edge<StepEdge>> =
                vec![Edge::new("e0", "a", "b"), Edge::new("e1", "group", "c")];
            let mut flow = Flow::with_graph(nodes, edges).unwrap();
            flow.apply_layout(Dagre::vertical());
            let group = flow.node_bounds("group").unwrap();
            let c = flow.node_bounds("c").unwrap();
            assert!(
                c.y() >= group.y() + group.height(),
                "{c:?} is not below {group:?}"
            );
            for id in ["a", "b"] {
                let node = flow.node_bounds(id).unwrap();
                assert!(
                    node.x() > group.x()
                        && node.x() + node.width() < group.x() + group.width()
                        && node.y() > group.y()
                        && node.y() + node.height() < group.y() + group.height(),
                    "{id} at {node:?} touches {group:?}"
                );
            }
        }

        /// An edge between a group and a node inside it ranks nothing, so what
        /// the group holds keeps its own order: here, `a` above `b`. Listed
        /// ahead of `a` and its edge, `b` is where dagre would break a cycle
        /// such an edge made.
        #[test]
        fn an_edge_within_a_group_leaves_its_order() {
            for (source, target) in [
                ("group", "a"),
                ("b", "group"),
                ("group", "b"),
                ("a", "group"),
            ] {
                let nodes = vec![
                    Node::new("group", (0.0, 0.0), (1.0, 1.0), TextContent::from("")),
                    Node::new("b", (0.0, 0.0), (10.0, 3.0), TextContent::from("b"))
                        .with_parent("group"),
                    Node::new("a", (0.0, 0.0), (10.0, 3.0), TextContent::from("a"))
                        .with_parent("group"),
                ];
                let edges: Vec<Edge<StepEdge>> =
                    vec![Edge::new("e0", source, target), Edge::new("e1", "a", "b")];
                let mut flow = Flow::with_graph(nodes, edges).unwrap();
                flow.apply_layout(Dagre::vertical());
                let (a, b) = (
                    flow.node_bounds("a").unwrap(),
                    flow.node_bounds("b").unwrap(),
                );
                assert!(
                    b.y() >= a.y() + a.height(),
                    "with {source} -> {target}, {b:?} is not below {a:?}"
                );
            }
        }
    }
}

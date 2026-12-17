// Copyright 2023 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{Rect, Role};
use core::cell::RefCell;
use hashbrown::HashMap;

use crate::node::{FullNodeId, NodeRef};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum FilterResult {
    Include,
    ExcludeNode,
    ExcludeSubtree,
}

/// What the filter says of `node` from the node alone, if that settles it.
/// `is_hidden` says whether the node or an ancestor is hidden.
fn common_filter_base_with(
    node: &NodeRef,
    is_hidden: &impl Fn(&NodeRef) -> bool,
) -> Option<FilterResult> {
    if node.is_focused() {
        return Some(FilterResult::Include);
    }

    if is_hidden(node) {
        return Some(FilterResult::ExcludeSubtree);
    }

    // Graft nodes are transparent containers pointing to a subtree
    if node.is_graft() {
        return Some(FilterResult::ExcludeNode);
    }

    let role = node.role();
    if role == Role::GenericContainer || role == Role::TextRun {
        return Some(FilterResult::ExcludeNode);
    }

    None
}

fn is_first_sibling_in_parent_bbox<'a>(
    mut siblings: impl Iterator<Item = NodeRef<'a>>,
    parent_bbox: Rect,
) -> bool {
    siblings.next().is_some_and(|sibling| {
        sibling
            .bounding_box()
            .is_some_and(|bbox| !bbox.intersect(parent_bbox).is_empty())
    })
}

pub fn common_filter(node: &NodeRef) -> FilterResult {
    common_filter_with_parent(node, &mut |parent| common_filter(parent))
}

/// [`common_filter`] for many nodes of one tree state, such as every node an
/// update changed: each ancestor is judged once, where [`common_filter`]
/// judges the whole chain of ancestors again for every node.
#[derive(Debug, Default)]
pub struct FilterCache {
    results: HashMap<FullNodeId, FilterResult>,
    /// Whether each node or an ancestor is hidden. Every node the filter looks
    /// at asks this, and on its own it walks up to the root.
    hidden: RefCell<HashMap<FullNodeId, bool>>,
}

impl FilterCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The same result as [`common_filter`]. Use one cache per tree state.
    pub fn common_filter(&mut self, node: &NodeRef) -> FilterResult {
        cached_filter(node, &mut self.results, &self.hidden)
    }
}

fn cached_filter(
    node: &NodeRef,
    results: &mut HashMap<FullNodeId, FilterResult>,
    hidden: &RefCell<HashMap<FullNodeId, bool>>,
) -> FilterResult {
    if let Some(result) = results.get(&node.id()) {
        return *result;
    }
    let is_hidden = |node: &NodeRef| is_hidden_cached(node, hidden);
    let result = common_filter_with_parent_and(
        node,
        &mut |parent| cached_filter(parent, results, hidden),
        &is_hidden,
    );
    results.insert(node.id(), result);
    result
}

fn is_hidden_cached(node: &NodeRef, hidden: &RefCell<HashMap<FullNodeId, bool>>) -> bool {
    if let Some(result) = hidden.borrow().get(&node.id()) {
        return *result;
    }
    let result = node.data().is_hidden()
        || node
            .parent()
            .is_some_and(|parent| is_hidden_cached(&parent, hidden));
    hidden.borrow_mut().insert(node.id(), result);
    result
}

fn common_filter_with_parent(
    node: &NodeRef,
    parent_filter: &mut dyn FnMut(&NodeRef) -> FilterResult,
) -> FilterResult {
    common_filter_with_parent_and(node, parent_filter, &|node| node.is_hidden())
}

fn common_filter_with_parent_and(
    node: &NodeRef,
    parent_filter: &mut dyn FnMut(&NodeRef) -> FilterResult,
    is_hidden: &impl Fn(&NodeRef) -> bool,
) -> FilterResult {
    if let Some(result) = common_filter_base_with(node, is_hidden) {
        return result;
    }
    let without_parent_checks =
        |node: &NodeRef| common_filter_base_with(node, is_hidden).unwrap_or(FilterResult::Include);

    if let Some(parent) = node.parent() {
        if parent_filter(&parent) == FilterResult::ExcludeSubtree {
            return FilterResult::ExcludeSubtree;
        }
    }

    if let Some(parent) = node.filtered_parent(&without_parent_checks) {
        if parent.clips_children() {
            // If the parent clips its children, then exclude this subtree
            // if this child's bounding box isn't inside the parent's bounding
            // box, and if the previous or next filtered sibling isn't inside
            // the parent's bounding box either. The latter condition is meant
            // to allow off-screen items to be seen by consumers so they can be
            // scrolled into view.
            if let Some(bbox) = node.bounding_box() {
                if let Some(parent_bbox) = parent.bounding_box() {
                    if bbox.intersect(parent_bbox).is_empty()
                        && !(is_first_sibling_in_parent_bbox(
                            node.following_filtered_siblings(&without_parent_checks),
                            parent_bbox,
                        ) || is_first_sibling_in_parent_bbox(
                            node.preceding_filtered_siblings(&without_parent_checks),
                            parent_bbox,
                        ))
                    {
                        return FilterResult::ExcludeSubtree;
                    }
                }
            }
        }
    }

    FilterResult::Include
}

pub fn common_filter_with_root_exception(node: &NodeRef) -> FilterResult {
    if node.is_root() {
        return FilterResult::Include;
    }
    common_filter(node)
}

#[cfg(test)]
mod tests {
    use accesskit::{Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};
    use alloc::{vec, vec::Vec};

    use super::{
        FilterResult::{self, *},
        common_filter, common_filter_with_root_exception,
    };
    use crate::tests::nid;

    #[track_caller]
    fn assert_filter_result(expected: FilterResult, tree: &crate::Tree, id: NodeId) {
        assert_eq!(
            expected,
            common_filter(&tree.state().node_by_id(nid(id)).unwrap())
        );
    }

    #[test]
    fn normal() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::Window);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(Include, &tree, NodeId(1));
    }

    #[test]
    fn hidden() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::Window);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), {
                    let mut node = Node::new(Role::Button);
                    node.set_hidden();
                    node
                }),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(ExcludeSubtree, &tree, NodeId(1));
    }

    #[test]
    fn hidden_but_focused() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::Window);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), {
                    let mut node = Node::new(Role::Button);
                    node.set_hidden();
                    node
                }),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        };
        let tree = crate::Tree::new(update, true);
        assert_filter_result(Include, &tree, NodeId(1));
    }

    #[test]
    fn generic_container() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::GenericContainer);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(ExcludeNode, &tree, NodeId(0));
        assert_eq!(
            Include,
            common_filter_with_root_exception(&tree.state().node_by_id(nid(NodeId(0))).unwrap())
        );
        assert_filter_result(Include, &tree, NodeId(1));
    }

    #[test]
    fn hidden_parent() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::GenericContainer);
                    node.set_hidden();
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(ExcludeSubtree, &tree, NodeId(0));
        assert_filter_result(ExcludeSubtree, &tree, NodeId(1));
    }

    #[test]
    fn hidden_parent_but_focused() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::GenericContainer);
                    node.set_hidden();
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        };
        let tree = crate::Tree::new(update, true);
        assert_filter_result(ExcludeSubtree, &tree, NodeId(0));
        assert_filter_result(Include, &tree, NodeId(1));
    }

    #[test]
    fn text_run() {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::TextInput);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), Node::new(Role::TextRun)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(ExcludeNode, &tree, NodeId(1));
    }

    fn clipped_children_test_tree() -> crate::Tree {
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::ScrollView);
                    node.set_clips_children();
                    node.set_bounds(Rect::new(0.0, 0.0, 30.0, 30.0));
                    node.set_children(vec![
                        NodeId(1),
                        NodeId(2),
                        NodeId(3),
                        NodeId(4),
                        NodeId(5),
                        NodeId(6),
                        NodeId(7),
                        NodeId(8),
                        NodeId(9),
                        NodeId(10),
                        NodeId(11),
                    ]);
                    node
                }),
                (NodeId(1), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, -30.0, 30.0, -20.0));
                    node
                }),
                (NodeId(2), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, -20.0, 30.0, -10.0));
                    node
                }),
                (NodeId(3), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, -10.0, 30.0, 0.0));
                    node
                }),
                (NodeId(4), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_hidden();
                    node
                }),
                (NodeId(5), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 0.0, 30.0, 10.0));
                    node
                }),
                (NodeId(6), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 10.0, 30.0, 20.0));
                    node
                }),
                (NodeId(7), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 20.0, 30.0, 30.0));
                    node
                }),
                (NodeId(8), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_hidden();
                    node
                }),
                (NodeId(9), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 30.0, 30.0, 40.0));
                    node
                }),
                (NodeId(10), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 40.0, 30.0, 50.0));
                    node
                }),
                (NodeId(11), {
                    let mut node = Node::new(Role::Unknown);
                    node.set_bounds(Rect::new(0.0, 50.0, 30.0, 60.0));
                    node
                }),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        crate::Tree::new(update, false)
    }

    #[test]
    fn clipped_children_excluded_above() {
        let tree = clipped_children_test_tree();
        assert_filter_result(ExcludeSubtree, &tree, NodeId(1));
        assert_filter_result(ExcludeSubtree, &tree, NodeId(2));
    }

    #[test]
    fn clipped_children_included_above() {
        let tree = clipped_children_test_tree();
        assert_filter_result(Include, &tree, NodeId(3));
    }

    #[test]
    fn clipped_children_hidden() {
        let tree = clipped_children_test_tree();
        assert_filter_result(ExcludeSubtree, &tree, NodeId(4));
        assert_filter_result(ExcludeSubtree, &tree, NodeId(8));
    }

    #[test]
    fn clipped_children_visible() {
        let tree = clipped_children_test_tree();
        assert_filter_result(Include, &tree, NodeId(5));
        assert_filter_result(Include, &tree, NodeId(6));
        assert_filter_result(Include, &tree, NodeId(7));
    }

    #[test]
    fn clipped_children_included_below() {
        let tree = clipped_children_test_tree();
        assert_filter_result(Include, &tree, NodeId(9));
    }

    #[test]
    fn clipped_children_excluded_below() {
        let tree = clipped_children_test_tree();
        assert_filter_result(ExcludeSubtree, &tree, NodeId(10));
        assert_filter_result(ExcludeSubtree, &tree, NodeId(11));
    }

    fn nested_clipped_tree() -> crate::Tree {
        let node = |role, bounds: Option<Rect>, children: Vec<NodeId>| {
            let mut node = Node::new(role);
            if let Some(bounds) = bounds {
                node.set_bounds(bounds);
            }
            node.set_children(children);
            node
        };
        let mut hidden = node(Role::Group, None, vec![NodeId(8)]);
        hidden.set_hidden();
        let mut scroll = node(
            Role::ScrollView,
            Some(Rect::new(0.0, 0.0, 30.0, 30.0)),
            vec![NodeId(4), NodeId(5), NodeId(6)],
        );
        scroll.set_clips_children();
        let update = TreeUpdate {
            nodes: vec![
                (
                    NodeId(0),
                    node(Role::Window, None, vec![NodeId(1), NodeId(2)]),
                ),
                (
                    NodeId(1),
                    node(Role::GenericContainer, None, vec![NodeId(3)]),
                ),
                (NodeId(2), hidden),
                (NodeId(3), scroll),
                (
                    NodeId(4),
                    node(Role::Group, Some(Rect::new(0.0, 0.0, 30.0, 10.0)), vec![]),
                ),
                (
                    NodeId(5),
                    node(Role::Group, Some(Rect::new(0.0, 40.0, 30.0, 50.0)), vec![]),
                ),
                (
                    NodeId(6),
                    node(
                        Role::Group,
                        Some(Rect::new(0.0, 50.0, 30.0, 60.0)),
                        vec![NodeId(7)],
                    ),
                ),
                (
                    NodeId(7),
                    node(Role::Button, Some(Rect::new(0.0, 50.0, 30.0, 60.0)), vec![]),
                ),
                (NodeId(8), node(Role::Button, None, vec![])),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        crate::Tree::new(update, false)
    }

    #[test]
    fn cache_matches_common_filter() {
        for (tree, count) in [
            (clipped_children_test_tree(), 12),
            (nested_clipped_tree(), 9),
        ] {
            let state = tree.state();
            let node = |i| state.node_by_id(nid(NodeId(i))).unwrap();
            // Leaves first fills the cache from below, the root first from above.
            for order in [(0..count).rev().collect::<Vec<_>>(), (0..count).collect()] {
                let mut cache = super::FilterCache::new();
                for &i in &order {
                    assert_eq!(
                        common_filter(&node(i)),
                        cache.common_filter(&node(i)),
                        "node {i}"
                    );
                }
            }
        }
        let tree = nested_clipped_tree();
        let mut cache = super::FilterCache::new();
        let node = |i| tree.state().node_by_id(nid(NodeId(i))).unwrap();
        assert_eq!(cache.common_filter(&node(7)), ExcludeSubtree);
        assert_eq!(cache.common_filter(&node(8)), ExcludeSubtree);
        assert_eq!(cache.common_filter(&node(4)), Include);
        assert_eq!(cache.common_filter(&node(5)), Include);
    }

    fn hidden_tree(focus: NodeId) -> crate::Tree {
        let node = |role, hidden, children: Vec<NodeId>| {
            let mut node = Node::new(role);
            if hidden {
                node.set_hidden();
            }
            node.set_children(children);
            node
        };
        let update = TreeUpdate {
            nodes: vec![
                (
                    NodeId(0),
                    node(Role::Window, false, vec![NodeId(1), NodeId(5)]),
                ),
                (
                    NodeId(1),
                    node(Role::GenericContainer, true, vec![NodeId(2)]),
                ),
                (
                    NodeId(2),
                    node(Role::Button, false, vec![NodeId(3), NodeId(4)]),
                ),
                (NodeId(3), node(Role::Label, false, vec![])),
                (NodeId(4), node(Role::GenericContainer, false, vec![])),
                (NodeId(5), node(Role::Group, false, vec![NodeId(6)])),
                (NodeId(6), node(Role::Label, true, vec![NodeId(7)])),
                (NodeId(7), node(Role::Label, false, vec![])),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus,
        };
        // The host has focus, so the focused node counts.
        crate::Tree::new(update, true)
    }

    #[test]
    fn cache_matches_common_filter_with_hidden_ancestors() {
        for focus in [NodeId(0), NodeId(2), NodeId(6)] {
            let tree = hidden_tree(focus);
            let state = tree.state();
            let node = |i| state.node_by_id(nid(NodeId(i))).unwrap();
            for order in [(0..8).rev().collect::<Vec<_>>(), (0..8).collect()] {
                let mut cache = super::FilterCache::new();
                for &i in &order {
                    assert_eq!(
                        common_filter(&node(i)),
                        cache.common_filter(&node(i)),
                        "node {i}, focus {focus:?}"
                    );
                }
            }
        }
        let tree = hidden_tree(NodeId(2));
        let mut cache = super::FilterCache::new();
        let node = |i| tree.state().node_by_id(nid(NodeId(i))).unwrap();
        assert_eq!(cache.common_filter(&node(2)), Include);
        assert_eq!(cache.common_filter(&node(3)), ExcludeSubtree);
        assert_eq!(cache.common_filter(&node(7)), ExcludeSubtree);
    }

    #[test]
    fn graft_node() {
        use accesskit::Uuid;

        let subtree_id = TreeId(Uuid::from_u128(1));
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), {
                    let mut node = Node::new(Role::Window);
                    node.set_children(vec![NodeId(1)]);
                    node
                }),
                (NodeId(1), {
                    let mut node = Node::new(Role::GenericContainer);
                    node.set_tree_id(subtree_id);
                    node
                }),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = crate::Tree::new(update, false);
        assert_filter_result(ExcludeNode, &tree, NodeId(1));
    }
}

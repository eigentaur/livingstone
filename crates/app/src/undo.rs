//! A table tab's undo tree of unsaved changes.
//!
//! Every change to the staged edits is a node holding the edits as they were after
//! it. Undo moves to the parent, redo back down the branch last taken. A change made
//! after an undo starts a new branch and the old one is kept, so nothing is lost.
//! [`UndoTree::jump`] goes to any state, on any branch. Saving starts afresh.

/// What the tree holds: the staged edits (or, in tests, a number).
pub trait Snapshot: Clone {
    fn same(&self, other: &Self) -> bool;
}

impl Snapshot for db::EditState {
    fn same(&self, other: &Self) -> bool {
        self.same_edits(other)
    }
}

/// Changes to the same thing this close together are one step (typing in a field).
const MERGE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1200);

pub struct Node<S> {
    pub parent: Option<usize>,
    /// Newest last.
    pub children: Vec<usize>,
    /// The child redo goes to: the one last made or moved through.
    redo_to: Option<usize>,
    pub state: S,
    /// What the change was, for the history list ("Edit name", "Delete 2 rows").
    pub label: String,
    /// Edits with the same key, made in a row within [`MERGE_WINDOW`], are merged.
    merge_key: Option<String>,
    at: db::time::Instant,
}

pub struct UndoTree<S> {
    /// In the order they were made: an index is also the node's place in time.
    nodes: Vec<Node<S>>,
    current: usize,
}

impl<S: Snapshot> UndoTree<S> {
    /// A tree whose only state is `start` (usually no edits).
    pub fn new(start: S) -> Self {
        let root = Node { parent: None, children: Vec::new(), redo_to: None, state: start, label: "Opened".into(), merge_key: None, at: db::time::Instant::now() };
        Self { nodes: vec![root], current: 0 }
    }

    /// Forget every state but the current one, which becomes the start.
    pub fn collapse(&mut self, label: String) {
        let state = self.nodes[self.current].state.clone();
        *self = Self::new(state);
        self.nodes[0].label = label;
    }

    pub fn nodes(&self) -> &[Node<S>] {
        &self.nodes
    }

    pub fn current(&self) -> usize {
        self.current
    }

    /// Record the edits as they are now. Nothing if they are the current state's;
    /// merged into the current node when it is the same kind of edit just made (and
    /// nothing branches from it); otherwise a new child of the current node.
    pub fn record(&mut self, state: S, label: String, merge_key: Option<String>) {
        let cur = &self.nodes[self.current];
        if cur.state.same(&state) {
            return;
        }
        let now = db::time::Instant::now();
        let merge = merge_key.is_some() && cur.merge_key == merge_key && cur.children.is_empty() && cur.parent.is_some() && now.duration_since(cur.at) < MERGE_WINDOW;
        if merge {
            let cur = &mut self.nodes[self.current];
            cur.state = state;
            cur.at = now;
            // Typed back to how it was before: the step is gone.
            let parent = cur.parent.expect("merged nodes have a parent");
            if self.nodes[parent].state.same(&self.nodes[self.current].state) && self.current == self.nodes.len() - 1 {
                self.nodes.pop();
                self.nodes[parent].children.retain(|&c| c != self.current);
                self.nodes[parent].redo_to = self.nodes[parent].children.last().copied();
                self.current = parent;
            }
            return;
        }
        let ix = self.nodes.len();
        self.nodes.push(Node { parent: Some(self.current), children: Vec::new(), redo_to: None, state, label, merge_key, at: now });
        let parent = &mut self.nodes[self.current];
        parent.children.push(ix);
        parent.redo_to = Some(ix);
        self.current = ix;
    }

    /// Back one step. The state to put back, or `None` at the start.
    pub fn undo(&mut self) -> Option<&S> {
        let parent = self.nodes[self.current].parent?;
        self.nodes[parent].redo_to = Some(self.current);
        self.current = parent;
        Some(&self.nodes[parent].state)
    }

    /// Forward one step, down the branch last taken.
    pub fn redo(&mut self) -> Option<&S> {
        let next = self.nodes[self.current].redo_to?;
        self.current = next;
        Some(&self.nodes[next].state)
    }

    /// Go to any state (a click in the history). Redo from its ancestors then leads
    /// back down to it.
    pub fn jump(&mut self, ix: usize) -> Option<&S> {
        if ix >= self.nodes.len() {
            return None;
        }
        let mut node = ix;
        while let Some(p) = self.nodes[node].parent {
            self.nodes[p].redo_to = Some(node);
            node = p;
        }
        self.current = ix;
        Some(&self.nodes[ix].state)
    }

    /// Depth of each node (0 for the start) and whether it starts a branch (its
    /// parent has another, older child), in time order, for drawing the history.
    pub fn layout(&self) -> Vec<(usize, bool)> {
        let mut depth = vec![0usize; self.nodes.len()];
        let mut out = Vec::with_capacity(self.nodes.len());
        for (ix, n) in self.nodes.iter().enumerate() {
            let (d, branch) = match n.parent {
                None => (0, false),
                Some(p) => {
                    let first = self.nodes[p].children.first() == Some(&ix);
                    (depth[p] + if first { 0 } else { 1 }, !first)
                }
            };
            depth[ix] = d;
            out.push((d, branch));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Snapshot for i32 {
        fn same(&self, other: &Self) -> bool {
            self == other
        }
    }

    #[test]
    fn undo_redo_and_branches() {
        let mut t = UndoTree::new(0);
        t.record(1, "a".into(), None);
        t.record(2, "b".into(), None);
        assert_eq!(t.undo(), Some(&1));
        assert_eq!(t.undo(), Some(&0));
        assert_eq!(t.undo(), None);
        assert_eq!(t.redo(), Some(&1));
        // A new change after an undo branches; the old branch is kept.
        t.record(3, "c".into(), None);
        assert_eq!(t.nodes().len(), 4);
        assert_eq!(t.layout().iter().map(|l| l.0).collect::<Vec<_>>(), vec![0, 0, 0, 1]);
        // Redo from the fork goes down the branch last taken (the new one).
        t.undo();
        assert_eq!(t.redo(), Some(&3));
        // A click in the history goes to the old branch.
        assert_eq!(t.jump(2), Some(&2));
        assert_eq!(t.current(), 2);
        // Redo from the fork now leads to the old branch, since it was visited last.
        t.undo();
        assert_eq!(t.redo(), Some(&2));
        assert_eq!(t.jump(4), None);
    }

    #[test]
    fn a_discard_leaves_one_step_back() {
        let mut t = UndoTree::new(0);
        t.record(1, "a".into(), None);
        t.record(2, "b".into(), None);
        t.collapse("before".into());
        t.record(0, "discard".into(), None);
        assert_eq!(t.nodes().len(), 2);
        assert_eq!(t.undo(), Some(&2));
        assert_eq!(t.undo(), None);
        assert_eq!(t.redo(), Some(&0));
    }

    #[test]
    fn typing_merges_and_unchanged_is_ignored() {
        let mut t = UndoTree::new(0);
        t.record(0, "nothing".into(), None);
        assert_eq!(t.nodes().len(), 1);
        t.record(1, "type".into(), Some("k".into()));
        t.record(2, "type".into(), Some("k".into()));
        assert_eq!(t.nodes().len(), 2);
        assert_eq!(t.nodes()[1].state, 2);
        // Another field: a step of its own.
        t.record(3, "type".into(), Some("other".into()));
        assert_eq!(t.nodes().len(), 3);
        // Typed back to how it was: the step disappears.
        t.record(2, "type".into(), Some("other".into()));
        assert_eq!(t.nodes().len(), 2);
        assert_eq!(t.current(), 1);
    }
}

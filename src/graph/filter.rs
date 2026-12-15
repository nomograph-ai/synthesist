//! Flag filters -> the set of node ids to emit.
//!
//! Filters AND together. Structural filters (`--tree`, `--spec`,
//! `--spec-status`) remove a spec together with its tasks; task filters
//! (`--task-status`, `--ready`, `--gated`) remove tasks. When a task or
//! spec filter is active, specs left with no tasks and trees left with
//! no specs are pruned so the result shows only what was asked for.
//! `--search-mode filter` then narrows what the flag filters left to
//! matched nodes plus ancestors: it never brings back a node another
//! filter removed. Closed trees are excluded unless
//! `--include closed-trees` is given or `--tree` / `--spec` names them.
//!
//! Ghosts (one-hop context neighbours) are decided in `project`, from
//! the final selection.

use std::collections::{HashMap, HashSet};

use super::build::{GSpec, GTask, GTree, Graph};
use super::{Options, SearchMode, ids};

/// Node ids selected for output (ghosts excluded).
#[derive(Debug, Default)]
pub struct Selection {
    pub trees: HashSet<String>,
    pub specs: HashSet<String>,
    pub tasks: HashSet<String>,
    pub discoveries: HashSet<String>,
}

fn spec_passes(spec: &GSpec, opts: &Options) -> bool {
    if !opts.specs.is_empty()
        && !opts
            .specs
            .iter()
            .any(|(t, s)| *t == spec.tree && *s == spec.id)
    {
        return false;
    }
    if !opts.spec_status.is_empty() {
        let status = spec.rec.as_ref().and_then(|r| r.status.as_deref());
        if !status.is_some_and(|s| opts.spec_status.iter().any(|f| f == s)) {
            return false;
        }
    }
    true
}

fn task_passes(task: &GTask, opts: &Options) -> bool {
    if !opts.task_status.is_empty() && !opts.task_status.contains(&task.rec.status) {
        return false;
    }
    if opts.ready && !task.ready {
        return false;
    }
    if opts.gated && !task.gated {
        return false;
    }
    true
}

pub fn select(
    graph: &Graph,
    opts: &Options,
    matched: Option<&HashMap<String, Vec<String>>>,
) -> Selection {
    let task_filter = !opts.task_status.is_empty() || opts.ready || opts.gated;
    let spec_filter = task_filter || !opts.specs.is_empty() || !opts.spec_status.is_empty();
    let search_filter = match (matched, opts.search_mode) {
        (Some(m), SearchMode::Filter) => Some(m),
        _ => None,
    };
    let is_match = |id: &str| search_filter.is_none_or(|m| m.contains_key(id));

    let mut sel = Selection::default();
    for tree in &graph.trees {
        if !tree_passes(tree, opts) {
            continue;
        }
        // Specs surviving the flag filters (before search), and the
        // subset that also survives the search filter.
        let mut passed_specs = 0usize;
        let mut kept_specs = 0usize;
        for spec in &tree.specs {
            if !spec_passes(spec, opts) {
                continue;
            }
            let tasks: Vec<&String> = spec
                .tasks
                .iter()
                .filter(|t| task_passes(t, opts))
                .map(|t| &t.node_id)
                .collect();
            if task_filter && tasks.is_empty() {
                continue;
            }
            passed_specs += 1;
            // Search narrows what the flag filters left; it never
            // resurrects a spec or task they removed.
            let tasks: Vec<&String> = tasks.into_iter().filter(|id| is_match(id)).collect();
            let discs: Vec<String> = if opts.include_discoveries {
                spec.discoveries
                    .iter()
                    .map(|d| ids::disc_id(&spec.tree, &spec.id, &d.id))
                    .filter(|id| is_match(id))
                    .collect()
            } else {
                Vec::new()
            };
            if search_filter.is_some()
                && !is_match(&spec.node_id)
                && tasks.is_empty()
                && discs.is_empty()
            {
                continue;
            }
            kept_specs += 1;
            sel.specs.insert(spec.node_id.clone());
            sel.tasks.extend(tasks.into_iter().cloned());
            sel.discoveries.extend(discs);
        }
        let tree_survives_flags = !(spec_filter && passed_specs == 0);
        let keep_tree = if search_filter.is_some() {
            kept_specs > 0 || (tree_survives_flags && is_match(&tree.node_id))
        } else {
            tree_survives_flags
        };
        if keep_tree {
            sel.trees.insert(tree.node_id.clone());
        }
    }
    sel
}

/// Closed trees are excluded by default, unless `--include closed-trees`
/// is given or the tree is named explicitly by `--tree` or `--spec`
/// (an explicit request beats the default exclusion).
fn tree_passes(tree: &GTree, opts: &Options) -> bool {
    let named = opts.trees.contains(&tree.name) || opts.specs.iter().any(|(t, _)| *t == tree.name);
    if tree.closed && !opts.include_closed_trees && !named {
        return false;
    }
    opts.trees.is_empty() || opts.trees.contains(&tree.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::build::build;
    use crate::graph::build::tests::task;
    use crate::graph::load::{Meta, Records, TaskRec, TreeRec};
    use crate::graph::search::search;

    fn in_tree(tree: &str, mut t: TaskRec) -> TaskRec {
        t.tree = tree.into();
        t
    }

    fn tree_rec(name: &str, status: &str) -> TreeRec {
        TreeRec {
            name: name.into(),
            status: Some(status.into()),
            description: None,
            meta: Meta::default(),
        }
    }

    /// Trees alpha (spec x: pending t1) and beta (spec betaspec: done t1).
    fn alpha_beta(beta_status: &str) -> Graph {
        build(Records {
            trees: vec![tree_rec("alpha", "active"), tree_rec("beta", beta_status)],
            tasks: vec![
                in_tree("alpha", task("x", "t1", "pending", &[])),
                in_tree("beta", task("betaspec", "t1", "done", &[])),
            ],
            ..Records::default()
        })
    }

    fn run(g: &Graph, opts: &Options) -> Selection {
        let m = opts.search.as_deref().map(|q| search(g, q, false));
        select(g, opts, m.as_ref())
    }

    fn filter_search(q: &str) -> Options {
        Options {
            search: Some(q.into()),
            search_mode: SearchMode::Filter,
            ..Options::default()
        }
    }

    #[test]
    fn search_filter_cannot_resurrect_a_tree_removed_by_spec() {
        let g = alpha_beta("active");
        let sel = run(
            &g,
            &Options {
                specs: vec![("alpha".into(), "x".into())],
                ..filter_search("beta")
            },
        );
        assert!(sel.trees.is_empty() && sel.specs.is_empty() && sel.tasks.is_empty());
    }

    #[test]
    fn search_filter_cannot_resurrect_a_spec_removed_by_ready() {
        let g = alpha_beta("active");
        let sel = run(
            &g,
            &Options {
                ready: true,
                ..filter_search("beta")
            },
        );
        assert!(!sel.specs.contains("spec:beta/betaspec"));
        assert!(sel.trees.is_empty());
    }

    #[test]
    fn search_filter_still_narrows_surviving_nodes() {
        let g = alpha_beta("active");
        let sel = run(&g, &filter_search("betaspec"));
        assert_eq!(sel.specs.len(), 1);
        assert!(sel.specs.contains("spec:beta/betaspec"));
        assert!(sel.trees.contains("tree:beta"));
        assert!(sel.tasks.is_empty(), "spec text match keeps no tasks");
    }

    #[test]
    fn explicit_tree_or_spec_includes_a_closed_tree() {
        let g = alpha_beta("closed");
        assert!(!run(&g, &Options::default()).trees.contains("tree:beta"));
        let by_tree = run(
            &g,
            &Options {
                trees: vec!["beta".into()],
                ..Options::default()
            },
        );
        assert!(by_tree.trees.contains("tree:beta"));
        assert!(by_tree.tasks.contains("task:beta/betaspec/t1"));
        let by_spec = run(
            &g,
            &Options {
                specs: vec![("beta".into(), "betaspec".into())],
                ..Options::default()
            },
        );
        assert!(by_spec.specs.contains("spec:beta/betaspec"));
    }
}

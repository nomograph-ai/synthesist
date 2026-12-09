//! Flag filters -> the set of node ids to emit.
//!
//! Filters AND together. Structural filters (`--tree`, `--spec`,
//! `--spec-status`) remove a spec together with its tasks; task filters
//! (`--task-status`, `--ready`, `--gated`) remove tasks. When a task or
//! spec filter is active, specs left with no tasks and trees left with
//! no specs are pruned so the result shows only what was asked for.
//! `--search-mode filter` then narrows to matched nodes plus ancestors.
//!
//! Ghosts (one-hop context neighbours) are decided in `project`, from
//! the final selection.

use std::collections::{HashMap, HashSet};

use super::build::{GSpec, GTask, Graph};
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
        if tree.closed && !opts.include_closed_trees {
            continue;
        }
        if !opts.trees.is_empty() && !opts.trees.contains(&tree.name) {
            continue;
        }
        let mut kept_specs = 0usize;
        for spec in &tree.specs {
            if !spec_passes(spec, opts) {
                continue;
            }
            let tasks: Vec<&String> = spec
                .tasks
                .iter()
                .filter(|t| task_passes(t, opts) && is_match(&t.node_id))
                .map(|t| &t.node_id)
                .collect();
            let discs: Vec<String> = if opts.include_discoveries {
                spec.discoveries
                    .iter()
                    .map(|d| ids::disc_id(&spec.tree, &spec.id, &d.id))
                    .filter(|id| is_match(id))
                    .collect()
            } else {
                Vec::new()
            };
            let keep = if search_filter.is_some() {
                is_match(&spec.node_id) || !tasks.is_empty() || !discs.is_empty()
            } else {
                !(task_filter && tasks.is_empty())
            };
            if !keep {
                continue;
            }
            kept_specs += 1;
            sel.specs.insert(spec.node_id.clone());
            sel.tasks.extend(tasks.into_iter().cloned());
            sel.discoveries.extend(discs);
        }
        let keep_tree = if search_filter.is_some() {
            is_match(&tree.node_id) || kept_specs > 0
        } else {
            !(spec_filter && kept_specs == 0)
        };
        if keep_tree {
            sel.trees.insert(tree.node_id.clone());
        }
    }
    sel
}

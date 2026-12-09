//! Graph + selection -> output nodes and edges.
//!
//! Node order: trees (by name), specs (by tree, then id), tasks and
//! ghosts (by tree, spec, then natural id), discoveries (by tree, spec,
//! id). Edge order: kind, source, target.
//!
//! Rollups are taken from `build`, which computes them over each spec's
//! FULL task set, never the filtered one, so a status bar drawn from a
//! filtered document still tells the truth about the whole spec.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::Options;
use super::build::{GSpec, GTask, GTree, Graph};
use super::filter::Selection;
use super::ids;
use super::model::{DiscoveryNode, Edge, GhostNode, Match, Node, SpecNode, TaskNode, TreeNode};

const LABEL_MAX_CHARS: usize = 120;

pub fn project(
    graph: &Graph,
    sel: &Selection,
    opts: &Options,
    matched: Option<&HashMap<String, Vec<String>>>,
) -> (Vec<Node>, Vec<Edge>) {
    let match_of = |id: &str| {
        matched.map(|m| {
            let fields = m.get(id).cloned().unwrap_or_default();
            Match {
                matched: !fields.is_empty(),
                fields,
            }
        })
    };

    let mut tree_nodes = Vec::new();
    let mut spec_nodes = Vec::new();
    let mut task_nodes = Vec::new();
    let mut disc_nodes = Vec::new();
    let mut edges = Vec::new();

    for tree in graph
        .trees
        .iter()
        .filter(|t| sel.trees.contains(&t.node_id))
    {
        tree_nodes.push(Node::Tree(tree_node(tree, opts, match_of(&tree.node_id))));
        for spec in tree.specs.iter().filter(|s| sel.specs.contains(&s.node_id)) {
            edges.push(Edge::new(
                "contains",
                tree.node_id.clone(),
                spec.node_id.clone(),
            ));
            spec_nodes.push(Node::Spec(spec_node(spec, opts, match_of(&spec.node_id))));
            spec_relation_edges(spec, sel, &mut edges);
            task_nodes.extend(spec_tasks(spec, sel, opts, &match_of, &mut edges));
            for d in &spec.discoveries {
                let id = ids::disc_id(&spec.tree, &spec.id, &d.id);
                if !sel.discoveries.contains(&id) {
                    continue;
                }
                edges.push(Edge::new("contains", spec.node_id.clone(), id.clone()));
                disc_nodes.push(Node::Discovery(DiscoveryNode {
                    matched: match_of(&id),
                    id,
                    kind: "discovery",
                    parent: spec.node_id.clone(),
                    label: truncate(d.finding.as_deref().unwrap_or(&d.id)),
                    date: d.date.clone(),
                    claim_iri: d.meta.claim_iri.clone(),
                    conflict: !d.meta.rivals.is_empty(),
                    claim_iris: rivals(&d.meta.rivals),
                    detail: opts.detail.then(
                        || json!({"finding": d.finding, "impact": d.impact, "action": d.action}),
                    ),
                }));
            }
        }
    }

    let mut nodes = tree_nodes;
    nodes.extend(spec_nodes);
    nodes.extend(task_nodes);
    nodes.extend(disc_nodes);
    edges.sort();
    edges.dedup();
    (nodes, edges)
}

fn rivals(r: &[String]) -> Option<Vec<String>> {
    (!r.is_empty()).then(|| r.to_vec())
}

fn truncate(s: &str) -> String {
    if s.chars().count() <= LABEL_MAX_CHARS {
        return s.to_string();
    }
    let mut out: String = s.chars().take(LABEL_MAX_CHARS - 3).collect();
    out.push_str("...");
    out
}

fn tree_node(tree: &GTree, opts: &Options, matched: Option<Match>) -> TreeNode {
    let rec = tree.rec.as_ref();
    let description = rec.and_then(|r| r.description.clone());
    TreeNode {
        id: tree.node_id.clone(),
        kind: "tree",
        label: tree.name.clone(),
        status: rec.map(|r| r.status.clone().unwrap_or_else(|| "active".to_string())),
        claim_iri: rec.map(|r| r.meta.claim_iri.clone()),
        rollup: tree.rollup.clone(),
        implicit: rec.is_none(),
        duplicate: rec.is_some_and(|r| !r.meta.rivals.is_empty()),
        claim_iris: rec.and_then(|r| rivals(&r.meta.rivals)),
        matched,
        detail: opts.detail.then(|| json!({"description": description})),
        description,
    }
}

fn spec_node(spec: &GSpec, opts: &Options, matched: Option<Match>) -> SpecNode {
    let rec = spec.rec.as_ref();
    let outcome = spec.outcome.as_ref().map(|o| {
        let mut m = Map::new();
        m.insert("status".into(), json!(o.status));
        if let Some(n) = &o.note {
            m.insert("note".into(), json!(n));
        }
        if let Some(l) = &o.linked_spec {
            m.insert("linked_spec".into(), json!(l));
            // The node id the reference resolves to (it may not be in
            // this document), so viewers need not re-encode it.
            m.insert("linked_spec_id".into(), json!(spec_ref(&spec.tree, l)));
        }
        Value::Object(m)
    });
    let campaign = spec.campaign.as_ref().map(|c| {
        let mut m = Map::new();
        m.insert("kind".into(), json!(c.kind));
        if let Some(t) = &c.title {
            m.insert("title".into(), json!(t));
        }
        if let Some(s) = &c.summary {
            m.insert("summary".into(), json!(s));
        }
        Value::Object(m)
    });
    SpecNode {
        id: spec.node_id.clone(),
        kind: "spec",
        parent: spec.tree_node_id.clone(),
        label: spec.id.clone(),
        status: rec.and_then(|r| r.status.clone()),
        effective_state: spec.effective_state.clone(),
        outcome,
        campaign,
        discovery_count: spec.discoveries.len(),
        claim_iri: rec.map(|r| r.meta.claim_iri.clone()),
        rollup: spec.rollup.clone(),
        implicit: rec.is_none(),
        conflict: rec.is_some_and(|r| !r.meta.rivals.is_empty()),
        claim_iris: rec.and_then(|r| rivals(&r.meta.rivals)),
        matched,
        detail: opts.detail.then(|| {
            json!({
                "goal": rec.and_then(|r| r.goal.clone()),
                "constraints": rec.and_then(|r| r.constraints.clone()),
                "decisions": rec.and_then(|r| r.decisions.clone()),
            })
        }),
    }
}

/// Resolve a spec reference that is either `tree/spec` or a bare spec
/// id in `default_tree`.
fn spec_ref(default_tree: &str, r: &str) -> String {
    match r.split_once('/') {
        Some((t, s)) => ids::spec_id(t, s),
        None => ids::spec_id(default_tree, r),
    }
}

/// `superseded_by` and campaign `blocked_by` edges. Emitted only when
/// both specs are in the output (no ghost specs).
fn spec_relation_edges(spec: &GSpec, sel: &Selection, edges: &mut Vec<Edge>) {
    if let Some(o) = &spec.outcome
        && o.status == "superseded_by"
        && let Some(linked) = &o.linked_spec
    {
        let target = spec_ref(&spec.tree, linked);
        if sel.specs.contains(&target) {
            edges.push(Edge::new("superseded_by", spec.node_id.clone(), target));
        }
    }
    if let Some(c) = &spec.campaign {
        for b in &c.blocked_by {
            let source = spec_ref(&spec.tree, b);
            if sel.specs.contains(&source) {
                edges.push(Edge::new("blocked_by", source, spec.node_id.clone()));
            }
        }
    }
}

fn task_node(task: &GTask, parent: &str, opts: &Options, matched: Option<Match>) -> TaskNode {
    let r = &task.rec;
    TaskNode {
        id: task.node_id.clone(),
        kind: "task",
        parent: parent.to_string(),
        label: r.summary.clone().unwrap_or_else(|| r.id.clone()),
        task_id: r.id.clone(),
        status: r.status.clone(),
        gate: r.gate.clone(),
        owner: r.owner.clone(),
        ready: task.ready,
        gated: task.gated,
        blocked_by: task.blocked_by(),
        claim_iri: r.meta.claim_iri.clone(),
        cycle: task.in_cycle,
        conflict: !r.meta.rivals.is_empty(),
        claim_iris: rivals(&r.meta.rivals),
        matched,
        detail: opts.detail.then(|| {
            json!({
                "description": r.description,
                "files": r.files,
                "acceptance": r.acceptance,
            })
        }),
    }
}

/// Kept tasks, ghosts and depends_on edges for one spec, in natural id
/// order. Ghosts are one hop only: a filtered-out task touching a kept
/// task, or a missing dependency id of a kept task.
fn spec_tasks(
    spec: &GSpec,
    sel: &Selection,
    opts: &Options,
    match_of: &dyn Fn(&str) -> Option<Match>,
    edges: &mut Vec<Edge>,
) -> Vec<Node> {
    let kept = |t: &GTask| sel.tasks.contains(&t.node_id);
    let mut out: Vec<(String, Node)> = Vec::new();
    let mut ghosts: HashSet<String> = HashSet::new();
    let mut add_ghost =
        |out: &mut Vec<(String, Node)>, id: &str, status: Option<String>, kind: &'static str| {
            let node_id = ids::task_id(&spec.tree, &spec.id, id);
            if ghosts.insert(node_id.clone()) {
                out.push((
                    id.to_string(),
                    Node::Ghost(GhostNode {
                        id: node_id,
                        kind: "task",
                        parent: spec.node_id.clone(),
                        status,
                        ghost: kind,
                    }),
                ));
            }
        };

    for task in &spec.tasks {
        let task_kept = kept(task);
        if task_kept {
            out.push((
                task.rec.id.clone(),
                Node::Task(task_node(
                    task,
                    &spec.node_id,
                    opts,
                    match_of(&task.node_id),
                )),
            ));
            edges.push(Edge::new(
                "contains",
                spec.node_id.clone(),
                task.node_id.clone(),
            ));
        }
        for dep in &task.deps {
            let dep_task = dep.index.map(|j| &spec.tasks[j]);
            let dep_kept = dep_task.is_some_and(kept);
            let mut edge = Edge::new("depends_on", dep.node_id.clone(), task.node_id.clone());
            edge.cycle = dep.cycle;
            match (task_kept, dep_task, dep_kept) {
                (true, Some(_), true) => edges.push(edge),
                (true, Some(d), false) if !opts.no_ghosts => {
                    add_ghost(&mut out, &d.rec.id, Some(d.rec.status.clone()), "filtered");
                    edges.push(edge);
                }
                (true, None, _) if !opts.no_ghosts => {
                    add_ghost(&mut out, &dep.id, None, "missing");
                    edge.dangling = true;
                    edges.push(edge);
                }
                (false, Some(_), true) if !opts.no_ghosts => {
                    add_ghost(
                        &mut out,
                        &task.rec.id,
                        Some(task.rec.status.clone()),
                        "filtered",
                    );
                    edges.push(edge);
                }
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| ids::natural_cmp(&a.0, &b.0));
    out.into_iter().map(|(_, n)| n).collect()
}

//! Records -> the full estate graph with derived fields.
//!
//! Builds the Tree > Spec > Task hierarchy (synthesising implicit specs
//! and trees for orphans), then derives per-task readiness, gating,
//! blockers and dependency cycles, and per-spec / per-tree rollups.
//! Everything here is computed over the FULL estate; filtering happens
//! afterwards in `filter`, so derived fields never depend on flags.

use std::collections::{BTreeMap, HashMap};

use super::ids;
use super::load::{CampaignRec, DiscoveryRec, OutcomeRec, Records, SpecRec, TaskRec, TreeRec};
use super::model::Rollup;

pub struct Graph {
    /// Sorted by tree name.
    pub trees: Vec<GTree>,
    /// Discoveries, outcomes and campaigns naming a spec that has neither
    /// a Spec claim nor tasks; they have no node to attach to.
    pub orphan_records: usize,
}

pub struct GTree {
    pub name: String,
    pub node_id: String,
    /// `None` for an implicit tree (specs exist, no Tree claim).
    pub rec: Option<TreeRec>,
    pub closed: bool,
    /// Sorted by spec id.
    pub specs: Vec<GSpec>,
    pub rollup: Rollup,
}

pub struct GSpec {
    pub tree: String,
    pub id: String,
    pub node_id: String,
    pub tree_node_id: String,
    /// `None` for an implicit spec (tasks exist, no Spec claim).
    pub rec: Option<SpecRec>,
    pub outcome: Option<OutcomeRec>,
    pub campaign: Option<CampaignRec>,
    /// Sorted by discovery id.
    pub discoveries: Vec<DiscoveryRec>,
    /// Natural id order (`t2 < t10`).
    pub tasks: Vec<GTask>,
    pub rollup: Rollup,
    pub effective_state: Option<String>,
}

pub struct GTask {
    pub rec: TaskRec,
    pub node_id: String,
    pub ready: bool,
    pub gated: bool,
    pub in_cycle: bool,
    pub deps: Vec<GDep>,
}

/// One stored `depends_on` entry, resolved within the spec.
pub struct GDep {
    pub id: String,
    pub node_id: String,
    /// Index into the spec's `tasks`, or `None` when no such task exists.
    pub index: Option<usize>,
    pub done: bool,
    /// The edge dep -> task lies on a dependency cycle (incl. self-loop).
    pub cycle: bool,
}

impl GTask {
    /// Node ids of dependencies that are not done (missing and
    /// cancelled dependencies count as not done).
    pub fn blocked_by(&self) -> Vec<String> {
        self.deps
            .iter()
            .filter(|d| !d.done)
            .map(|d| d.node_id.clone())
            .collect()
    }
}

pub fn build(records: Records) -> Graph {
    let Records {
        trees,
        specs,
        tasks,
        discoveries,
        outcomes,
        campaigns,
        ..
    } = records;

    // tree -> spec -> parts
    let mut spec_recs: BTreeMap<(String, String), SpecRec> = BTreeMap::new();
    for s in specs {
        spec_recs.insert((s.tree.clone(), s.id.clone()), s);
    }
    let mut task_groups: BTreeMap<(String, String), Vec<TaskRec>> = BTreeMap::new();
    for t in tasks {
        task_groups
            .entry((t.tree.clone(), t.spec.clone()))
            .or_default()
            .push(t);
    }
    let mut disc_groups: HashMap<(String, String), Vec<DiscoveryRec>> = HashMap::new();
    for d in discoveries {
        disc_groups
            .entry((d.tree.clone(), d.spec.clone()))
            .or_default()
            .push(d);
    }
    let mut outcome_by: HashMap<(String, String), OutcomeRec> = outcomes
        .into_iter()
        .map(|o| ((o.tree.clone(), o.spec.clone()), o))
        .collect();
    let mut campaign_by: HashMap<(String, String), CampaignRec> = campaigns
        .into_iter()
        .map(|c| ((c.tree.clone(), c.spec.clone()), c))
        .collect();

    // Spec keys = explicit specs plus implicit ones implied by tasks.
    let mut spec_keys: Vec<(String, String)> = spec_recs.keys().cloned().collect();
    spec_keys.extend(task_groups.keys().cloned());
    spec_keys.sort();
    spec_keys.dedup();

    let mut tree_recs: BTreeMap<String, TreeRec> =
        trees.into_iter().map(|t| (t.name.clone(), t)).collect();
    let mut by_tree: BTreeMap<String, Vec<GSpec>> = BTreeMap::new();
    for name in tree_recs.keys() {
        by_tree.entry(name.clone()).or_default();
    }

    for key in spec_keys {
        let rec = spec_recs.remove(&key);
        let task_recs = task_groups.remove(&key).unwrap_or_default();
        let mut discs = disc_groups.remove(&key).unwrap_or_default();
        discs.sort_by(|a, b| a.id.cmp(&b.id));
        let outcome = outcome_by.remove(&key);
        let campaign = campaign_by.remove(&key);
        let (tree, id) = key;
        let tasks = derive_tasks(&tree, &id, task_recs);
        let rollup = rollup_of(&tasks);
        let effective_state = outcome
            .as_ref()
            .map(|o| o.status.clone())
            .or_else(|| rec.as_ref().and_then(|r| r.status.clone()));
        by_tree.entry(tree.clone()).or_default().push(GSpec {
            node_id: ids::spec_id(&tree, &id),
            tree_node_id: ids::tree_id(&tree),
            tree,
            id,
            rec,
            outcome,
            campaign,
            discoveries: discs,
            tasks,
            rollup,
            effective_state,
        });
    }

    let orphan_records =
        disc_groups.values().map(Vec::len).sum::<usize>() + outcome_by.len() + campaign_by.len();
    let trees = by_tree
        .into_iter()
        .map(|(name, specs)| {
            let rec = tree_recs.remove(&name);
            let closed = rec.as_ref().and_then(|r| r.status.as_deref()) == Some("closed");
            let rollup = sum_rollups(specs.iter().map(|s| &s.rollup));
            GTree {
                node_id: ids::tree_id(&name),
                name,
                rec,
                closed,
                specs,
                rollup,
            }
        })
        .collect();
    Graph {
        trees,
        orphan_records,
    }
}

fn derive_tasks(tree: &str, spec: &str, mut recs: Vec<TaskRec>) -> Vec<GTask> {
    recs.sort_by(|a, b| ids::natural_cmp(&a.id, &b.id));
    let index: HashMap<String, usize> = recs
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i))
        .collect();
    // adjacency: dep index -> dependent index
    let adj: Vec<Vec<usize>> = {
        let mut adj = vec![Vec::new(); recs.len()];
        for (i, t) in recs.iter().enumerate() {
            for d in &t.depends_on {
                if let Some(&j) = index.get(d) {
                    adj[j].push(i);
                }
            }
        }
        adj
    };
    let scc = scc_ids(&adj);
    let mut scc_size: HashMap<usize, usize> = HashMap::new();
    for &c in &scc {
        *scc_size.entry(c).or_default() += 1;
    }

    let statuses: Vec<String> = recs.iter().map(|t| t.status.clone()).collect();
    recs.into_iter()
        .enumerate()
        .map(|(i, rec)| {
            let deps: Vec<GDep> = rec
                .depends_on
                .iter()
                .map(|d| {
                    let idx = index.get(d).copied();
                    GDep {
                        id: d.clone(),
                        node_id: ids::task_id(tree, spec, d),
                        index: idx,
                        done: idx.is_some_and(|j| statuses[j] == "done"),
                        cycle: idx.is_some_and(|j| scc[j] == scc[i]),
                    }
                })
                .collect();
            let self_loop = deps.iter().any(|d| d.index == Some(i));
            let in_cycle = self_loop || scc_size[&scc[i]] > 1;
            // Same rule as `task ready` (gate ignored), plus: a task on a
            // dependency cycle can never become ready.
            let ready = rec.status == "pending" && !in_cycle && deps.iter().all(|d| d.done);
            let gated = rec.gate.as_deref() == Some("human");
            GTask {
                node_id: ids::task_id(tree, spec, &rec.id),
                rec,
                ready,
                gated,
                in_cycle,
                deps,
            }
        })
        .collect()
}

/// Strongly connected component id per node (iterative Kosaraju, so
/// pathological inputs cannot overflow the stack).
fn scc_ids(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for start in 0..n {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some((v, i)) = stack.pop() {
            if i < adj[v].len() {
                stack.push((v, i + 1));
                let w = adj[v][i];
                if !seen[w] {
                    seen[w] = true;
                    stack.push((w, 0));
                }
            } else {
                order.push(v);
            }
        }
    }
    let mut radj = vec![Vec::new(); n];
    for (v, outs) in adj.iter().enumerate() {
        for &w in outs {
            radj[w].push(v);
        }
    }
    let mut comp = vec![usize::MAX; n];
    let mut c = 0;
    for &root in order.iter().rev() {
        if comp[root] != usize::MAX {
            continue;
        }
        comp[root] = c;
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            for &w in &radj[v] {
                if comp[w] == usize::MAX {
                    comp[w] = c;
                    stack.push(w);
                }
            }
        }
        c += 1;
    }
    comp
}

fn ratio(by_status: &BTreeMap<String, usize>, total: usize) -> f64 {
    let done = by_status.get("done").copied().unwrap_or(0);
    let cancelled = by_status.get("cancelled").copied().unwrap_or(0);
    let denom = total.saturating_sub(cancelled);
    if denom == 0 {
        return 0.0;
    }
    ((done as f64 / denom as f64) * 100.0).round() / 100.0
}

fn rollup_of(tasks: &[GTask]) -> Rollup {
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    for t in tasks {
        *by_status.entry(t.rec.status.clone()).or_default() += 1;
    }
    Rollup {
        total: tasks.len(),
        done_ratio: ratio(&by_status, tasks.len()),
        by_status,
        ready: tasks.iter().filter(|t| t.ready).count(),
        gated: tasks.iter().filter(|t| t.gated).count(),
    }
}

fn sum_rollups<'a>(rollups: impl Iterator<Item = &'a Rollup>) -> Rollup {
    let mut out = Rollup {
        total: 0,
        by_status: BTreeMap::new(),
        ready: 0,
        gated: 0,
        done_ratio: 0.0,
    };
    for r in rollups {
        out.total += r.total;
        out.ready += r.ready;
        out.gated += r.gated;
        for (k, v) in &r.by_status {
            *out.by_status.entry(k.clone()).or_default() += v;
        }
    }
    out.done_ratio = ratio(&out.by_status, out.total);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::graph::load::Meta;

    pub fn task(spec: &str, id: &str, status: &str, deps: &[&str]) -> TaskRec {
        TaskRec {
            tree: "tr".into(),
            spec: spec.into(),
            id: id.into(),
            summary: Some(format!("summary {id}")),
            status: status.into(),
            gate: None,
            owner: None,
            description: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            files: vec![],
            acceptance: vec![],
            meta: Meta {
                claim_iri: format!("synthesist:claim/{spec}{id}"),
                ..Meta::default()
            },
        }
    }

    fn spec_of(g: &Graph) -> &GSpec {
        &g.trees[0].specs[0]
    }

    fn graph(tasks: Vec<TaskRec>) -> Graph {
        build(Records {
            tasks,
            ..Records::default()
        })
    }

    #[test]
    fn implicit_spec_and_tree_are_synthesised() {
        let g = graph(vec![task("s", "t1", "pending", &[])]);
        assert_eq!(g.trees.len(), 1);
        assert!(g.trees[0].rec.is_none());
        assert!(spec_of(&g).rec.is_none());
        assert_eq!(spec_of(&g).tasks.len(), 1);
    }

    #[test]
    fn ready_requires_pending_and_all_deps_done() {
        let g = graph(vec![
            task("s", "t1", "done", &[]),
            task("s", "t2", "pending", &["t1"]),
            task("s", "t3", "pending", &["t2"]),
            task("s", "t4", "pending", &["t1", "gone"]),
            task("s", "t5", "in_progress", &[]),
        ]);
        let ready: Vec<bool> = spec_of(&g).tasks.iter().map(|t| t.ready).collect();
        assert_eq!(ready, vec![false, true, false, false, false]);
        let t4 = &spec_of(&g).tasks[3];
        assert_eq!(t4.blocked_by(), vec!["task:tr/s/gone"]);
        assert!(t4.deps[1].index.is_none());
    }

    #[test]
    fn cancelled_dependency_is_not_done() {
        let g = graph(vec![
            task("s", "t1", "cancelled", &[]),
            task("s", "t2", "pending", &["t1"]),
        ]);
        assert!(!spec_of(&g).tasks[1].ready);
        assert_eq!(spec_of(&g).tasks[1].blocked_by(), vec!["task:tr/s/t1"]);
    }

    #[test]
    fn cycles_and_self_loops_are_marked_and_not_ready() {
        let g = graph(vec![
            task("s", "t1", "done", &["t2"]),
            task("s", "t2", "pending", &["t1"]),
            task("s", "t3", "pending", &["t3"]),
            task("s", "t4", "pending", &["t1"]),
        ]);
        let ts = &spec_of(&g).tasks;
        assert!(ts[0].in_cycle && ts[1].in_cycle && ts[2].in_cycle);
        assert!(!ts[3].in_cycle);
        assert!(ts[0].deps[0].cycle && ts[1].deps[0].cycle && ts[2].deps[0].cycle);
        assert!(!ts[3].deps[0].cycle);
        assert!(!ts[1].ready, "t2 deps done but on a cycle");
        assert!(!ts[2].ready, "self-loop");
        assert!(ts[3].ready);
    }

    #[test]
    fn tasks_sort_naturally() {
        let g = graph(vec![
            task("s", "t10", "pending", &[]),
            task("s", "t2", "pending", &[]),
            task("s", "t1", "pending", &[]),
        ]);
        let order: Vec<&str> = spec_of(&g)
            .tasks
            .iter()
            .map(|t| t.rec.id.as_str())
            .collect();
        assert_eq!(order, vec!["t1", "t2", "t10"]);
    }

    #[test]
    fn rollup_excludes_cancelled_from_ratio_denominator() {
        let g = graph(vec![
            task("s", "t1", "done", &[]),
            task("s", "t2", "cancelled", &[]),
            task("s", "t3", "pending", &[]),
            task("s", "t4", "pending", &[]),
        ]);
        let r = &spec_of(&g).rollup;
        assert_eq!(r.total, 4);
        assert_eq!(r.done_ratio, 0.33);
        assert_eq!(r.by_status.get("cancelled"), Some(&1));
        assert_eq!(r.ready, 2);
        let only_cancelled = graph(vec![task("s", "t1", "cancelled", &[])]);
        assert_eq!(spec_of(&only_cancelled).rollup.done_ratio, 0.0);
    }

    #[test]
    fn tree_rollup_sums_specs() {
        let g = graph(vec![
            task("a", "t1", "done", &[]),
            task("b", "t1", "done", &[]),
            task("b", "t2", "pending", &[]),
        ]);
        let r = &g.trees[0].rollup;
        assert_eq!(r.total, 3);
        assert_eq!(r.by_status.get("done"), Some(&2));
        assert_eq!(r.done_ratio, 0.67);
    }
}

//! `synthesist graph`: project the whole estate as one
//! `synthesist.graph/1` document for visual renderers and agents.
//!
//! Pipeline (each stage a pure function over in-memory data, except the
//! first):
//!
//! 1. `load::load_dir` -- streams the logs on disk through
//!    `load::Collector` (live-head anti-join, typed records,
//!    duplicate-head collapse). Never opens the gamma index, never writes.
//! 2. `build::build` -- hierarchy, implicit parents, readiness, cycles,
//!    rollups (always over the full estate).
//! 3. `search::search` -- optional `--search` matches.
//! 4. `filter::select` -- flags -> selected node ids.
//! 5. `project::project` -- selection -> nodes/edges incl. ghosts.
//! 6. `render::render` -- document -> json / html / dot / mermaid
//!    (`render_*.rs`, one pure function per format).

pub mod build;
pub mod filter;
pub mod ids;
pub mod labels;
pub mod load;
pub mod model;
pub mod project;
pub mod render;
pub mod render_dot;
pub mod render_html;
pub mod render_mermaid;
pub mod search;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use model::{Anomalies, Counts, Document, EstateInfo, Node};

/// How `--search` affects the node set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    /// Keep every node; annotate matches.
    #[default]
    Highlight,
    /// Keep matched nodes, their ancestors and one-hop ghosts.
    Filter,
}

/// Projection options (already validated by the CLI layer).
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub trees: Vec<String>,
    /// `(tree, spec)` pairs.
    pub specs: Vec<(String, String)>,
    pub task_status: Vec<String>,
    pub spec_status: Vec<String>,
    pub ready: bool,
    pub gated: bool,
    pub search: Option<String>,
    pub search_mode: SearchMode,
    pub include_discoveries: bool,
    pub include_closed_trees: bool,
    pub detail: bool,
    pub no_ghosts: bool,
}

/// Read the estate at `claims_dir` and project it.
pub fn project_dir(claims_dir: &Path, opts: &Options, filters: Value) -> Result<Document> {
    let (records, stats) = load::load_dir(claims_dir)?;
    let estate = EstateInfo {
        asserters: stats.asserters,
        claims: stats.claims,
        unparsed_lines: stats.unparsed_lines,
        unreadable_logs: stats.unreadable_logs,
        ..EstateInfo::default()
    };
    Ok(project_records(records, estate, opts, filters))
}

/// Pure: typed records -> document.
pub fn project_records(
    records: load::Records,
    mut estate: EstateInfo,
    opts: &Options,
    filters: Value,
) -> Document {
    estate.ignored_empty_deps = records.ignored_empty_deps;
    estate.skipped_records = records.skipped_records;
    estate.expanded_iri_types = records.forms.expanded_iri_types;
    estate.expanded_iri_supersedes = records.forms.expanded_iri_supersedes;
    estate.duplicate_claim_ids = records.forms.duplicate_claim_ids;
    let graph = build::build(records);
    estate.orphan_records = graph.orphan_records;
    let matched = opts
        .search
        .as_deref()
        .map(|q| search::search(&graph, q, opts.include_discoveries));
    let sel = filter::select(&graph, opts, matched.as_ref());
    let (nodes, edges) = project::project(&graph, &sel, opts, matched.as_ref());
    Document {
        schema: model::SCHEMA,
        generated_at: generated_now(),
        synthesist_version: env!("CARGO_PKG_VERSION"),
        estate,
        filters,
        counts: counts(&nodes, &edges),
        edge_kinds: model::edge_kinds(),
        nodes,
        edges,
    }
}

fn counts(nodes: &[Node], edges: &[model::Edge]) -> Counts {
    let mut by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut edges_by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ghosts = 0;
    let mut a = Anomalies::default();
    for n in nodes {
        match n {
            Node::Ghost(_) => {
                ghosts += 1;
                continue;
            }
            Node::Tree(t) => {
                a.implicit_trees += usize::from(t.implicit);
                a.duplicate_trees += usize::from(t.duplicate);
            }
            Node::Spec(s) => {
                a.implicit_specs += usize::from(s.implicit);
                a.conflict_nodes += usize::from(s.conflict);
                a.unknown_spec_statuses += usize::from(
                    s.status
                        .as_deref()
                        .is_some_and(|st| !crate::schema::spec::STATUSES.contains(&st)),
                );
                a.unknown_outcome_statuses += usize::from(
                    s.outcome
                        .as_ref()
                        .and_then(|o| o.get("status"))
                        .and_then(Value::as_str)
                        .is_some_and(|st| !crate::schema::outcome::STATUSES.contains(&st)),
                );
            }
            Node::Task(t) => {
                a.conflict_nodes += usize::from(t.conflict);
                a.unknown_task_statuses +=
                    usize::from(!crate::schema::task::STATUSES.contains(&t.status.as_str()));
            }
            Node::Discovery(d) => a.conflict_nodes += usize::from(d.conflict),
        }
        *by_kind.entry(n.kind()).or_default() += 1;
    }
    for e in edges {
        *edges_by_kind.entry(e.kind).or_default() += 1;
        a.cycle_edges += usize::from(e.cycle);
        a.dangling_edges += usize::from(e.dangling);
    }
    Counts {
        nodes: nodes.len(),
        edges: edges.len(),
        ghosts,
        by_kind,
        edges_by_kind,
        anomalies: a,
    }
}

/// The current UTC time to the second, e.g. `2026-12-09T05:53:57Z`.
fn generated_now() -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
    time::OffsetDateTime::now_utc()
        .format(fmt)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::build::tests::task;
    use super::*;
    use serde_json::json;

    fn doc(tasks: Vec<load::TaskRec>, opts: &Options) -> Value {
        let records = load::Records {
            tasks,
            ..load::Records::default()
        };
        let d = project_records(records, EstateInfo::default(), opts, Value::Null);
        serde_json::to_value(&d).unwrap()
    }

    fn ids_of(v: &Value) -> Vec<String> {
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect()
    }

    fn sample() -> Vec<load::TaskRec> {
        vec![
            task("s", "t1", "done", &[]),
            task("s", "t2", "pending", &["t1"]),
            task("s", "t3", "pending", &["t2", "nope"]),
        ]
    }

    #[test]
    fn depends_on_edges_point_prerequisite_to_dependent() {
        let v = doc(sample(), &Options::default());
        let deps: Vec<(String, String)> = v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "depends_on")
            .map(|e| {
                (
                    e["source"].as_str().unwrap().to_string(),
                    e["target"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert!(deps.contains(&("task:tr/s/t1".into(), "task:tr/s/t2".into())));
        assert!(deps.contains(&("task:tr/s/nope".into(), "task:tr/s/t3".into())));
    }

    #[test]
    fn missing_dependency_becomes_dangling_ghost() {
        let v = doc(sample(), &Options::default());
        let ghost = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "task:tr/s/nope")
            .unwrap();
        assert_eq!(ghost["ghost"], "missing");
        assert_eq!(v["counts"]["anomalies"]["dangling_edges"], 1);
        assert_eq!(v["counts"]["ghosts"], 1);
    }

    #[test]
    fn task_filter_keeps_one_hop_ghosts_and_full_rollup() {
        let opts = Options {
            task_status: vec!["pending".into()],
            ..Options::default()
        };
        let v = doc(sample(), &opts);
        let nodes = v["nodes"].as_array().unwrap();
        let t1 = nodes.iter().find(|n| n["id"] == "task:tr/s/t1").unwrap();
        assert_eq!(t1["ghost"], "filtered");
        assert_eq!(t1["status"], "done");
        let spec = nodes.iter().find(|n| n["kind"] == "spec").unwrap();
        assert_eq!(spec["rollup"]["total"], 3, "rollup ignores filters");

        let no_ghosts = doc(
            sample(),
            &Options {
                no_ghosts: true,
                ..opts
            },
        );
        assert_eq!(no_ghosts["counts"]["ghosts"], 0);
        assert!(
            !ids_of(&no_ghosts).contains(&"task:tr/s/t1".to_string()),
            "ghost dropped"
        );
        assert!(
            no_ghosts["edges"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["source"] != "task:tr/s/t1"),
            "ghost edges dropped"
        );
    }

    #[test]
    fn search_filter_keeps_matches_and_ancestors() {
        let opts = Options {
            search: Some("SUMMARY T2".into()),
            search_mode: SearchMode::Filter,
            ..Options::default()
        };
        let v = doc(sample(), &opts);
        let ids = ids_of(&v);
        assert!(ids.contains(&"tree:tr".to_string()));
        assert!(ids.contains(&"spec:tr/s".to_string()));
        assert!(ids.contains(&"task:tr/s/t2".to_string()));
        // t1 and t3 survive only as one-hop ghosts.
        for n in v["nodes"].as_array().unwrap() {
            if n["id"] == "task:tr/s/t1" || n["id"] == "task:tr/s/t3" {
                assert_eq!(n["ghost"], "filtered");
                assert!(n.get("match").is_none(), "ghosts carry no match");
            }
        }
        let t2 = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "task:tr/s/t2")
            .unwrap();
        assert_eq!(t2["match"], json!({"matched": true, "fields": ["label"]}));
    }

    #[test]
    fn ready_and_gated_filters() {
        let mut ts = sample();
        ts[2].gate = Some("human".into());
        let ready = doc(
            ts.clone(),
            &Options {
                ready: true,
                no_ghosts: true,
                ..Options::default()
            },
        );
        assert_eq!(ids_of(&ready), vec!["tree:tr", "spec:tr/s", "task:tr/s/t2"]);
        let gated = doc(
            ts,
            &Options {
                gated: true,
                no_ghosts: true,
                ..Options::default()
            },
        );
        assert_eq!(ids_of(&gated), vec!["tree:tr", "spec:tr/s", "task:tr/s/t3"]);
    }

    #[test]
    fn statuses_outside_the_schema_are_counted_and_kept_raw() {
        let mut ts = sample();
        ts[0].status = "x\" onfocus=\"alert(1)".into();
        ts[1].status = String::new();
        let v = doc(ts, &Options::default());
        let a = &v["counts"]["anomalies"];
        assert_eq!(a["unknown_task_statuses"], 2);
        assert_eq!(a["unknown_spec_statuses"], 0);
        let t1 = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "task:tr/s/t1")
            .unwrap();
        assert_eq!(t1["status"], "x\" onfocus=\"alert(1)", "raw value kept");
    }

    #[test]
    fn empty_estate_is_a_valid_document() {
        let v = doc(vec![], &Options::default());
        assert_eq!(v["schema"], "synthesist.graph/1");
        assert_eq!(v["counts"]["nodes"], 0);
        assert_eq!(v["nodes"], json!([]));
        assert_eq!(v["edges"], json!([]));
    }
}

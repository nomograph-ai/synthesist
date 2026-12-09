//! Serde model of the `synthesist.graph/1` document.
//!
//! Field order in these structs is the serialized key order, so the
//! output is byte-stable for identical input (apart from
//! `generated_at`). Maps are `BTreeMap` for the same reason.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

pub const SCHEMA: &str = "synthesist.graph/1";

#[derive(Debug, Serialize)]
pub struct Document {
    pub schema: &'static str,
    pub generated_at: String,
    pub synthesist_version: &'static str,
    pub estate: EstateInfo,
    pub filters: Value,
    pub counts: Counts,
    pub edge_kinds: BTreeMap<&'static str, &'static str>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Default, Serialize)]
pub struct EstateInfo {
    pub asserters: usize,
    /// Total parsed claims across the log union (every type, live or not).
    pub claims: usize,
    pub unparsed_lines: usize,
    /// Logs that could not be opened or read to the end (permissions,
    /// I/O errors, a directory named `log.jsonl`).
    pub unreadable_logs: usize,
    pub ignored_empty_deps: usize,
    /// Live tree/spec/task/discovery/outcome/campaign heads skipped for
    /// lacking a key field.
    pub skipped_records: usize,
    /// Discoveries / outcomes / campaigns naming a spec with neither a
    /// Spec claim nor tasks (no node to attach to).
    pub orphan_records: usize,
    /// Claims whose `@type` names a graph type as a full IRI
    /// (`https://nomograph.org/synthesist/Task`): not graph records to
    /// any synthesist command, so not drawn.
    pub expanded_iri_types: usize,
    /// `synthesist:supersedes` values spelled as a full claim IRI: they
    /// supersede only a claim whose `@id` is spelled the same way, as
    /// in every other command.
    pub expanded_iri_supersedes: usize,
    /// `@id`s on more than one line with differing content; the last
    /// line read wins, as in the index.
    pub duplicate_claim_ids: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    /// Every node in `nodes`, ghosts included.
    pub nodes: usize,
    pub edges: usize,
    pub ghosts: usize,
    /// Non-ghost nodes per kind.
    pub by_kind: BTreeMap<&'static str, usize>,
    pub edges_by_kind: BTreeMap<&'static str, usize>,
    /// Dirty-data markers present in this document.
    pub anomalies: Anomalies,
}

#[derive(Debug, Default, Serialize)]
pub struct Anomalies {
    pub conflict_nodes: usize,
    pub duplicate_trees: usize,
    pub implicit_trees: usize,
    pub implicit_specs: usize,
    pub cycle_edges: usize,
    pub dangling_edges: usize,
    /// Tasks whose status is not one of the task statuses (the empty
    /// string included: no status). The raw value stays on the node.
    pub unknown_task_statuses: usize,
    /// Specs whose `status` is set but not one of the spec statuses.
    pub unknown_spec_statuses: usize,
    /// Specs whose outcome status is not one of the outcome statuses.
    pub unknown_outcome_statuses: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rollup {
    pub total: usize,
    pub by_status: BTreeMap<String, usize>,
    pub ready: usize,
    pub gated: usize,
    pub done_ratio: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Match {
    pub matched: bool,
    pub fields: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Node {
    Tree(TreeNode),
    Spec(SpecNode),
    Task(TaskNode),
    Ghost(GhostNode),
    Discovery(DiscoveryNode),
}

impl Node {
    pub fn kind(&self) -> &'static str {
        match self {
            Node::Tree(_) => "tree",
            Node::Spec(_) => "spec",
            Node::Task(_) | Node::Ghost(_) => "task",
            Node::Discovery(_) => "discovery",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TreeNode {
    pub id: String,
    pub kind: &'static str,
    pub label: String,
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub claim_iri: Option<String>,
    pub rollup: Rollup,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub duplicate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_iris: Option<Vec<String>>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matched: Option<Match>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct SpecNode {
    pub id: String,
    pub kind: &'static str,
    pub parent: String,
    pub label: String,
    pub status: Option<String>,
    pub effective_state: Option<String>,
    pub outcome: Option<Value>,
    pub campaign: Option<Value>,
    pub discovery_count: usize,
    pub claim_iri: Option<String>,
    pub rollup: Rollup,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_iris: Option<Vec<String>>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matched: Option<Match>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct TaskNode {
    pub id: String,
    pub kind: &'static str,
    pub parent: String,
    pub label: String,
    pub task_id: String,
    pub status: String,
    pub gate: Option<String>,
    pub owner: Option<String>,
    pub ready: bool,
    pub gated: bool,
    pub blocked_by: Vec<String>,
    pub claim_iri: String,
    /// The task sits on a dependency cycle (self-loop included).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cycle: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_iris: Option<Vec<String>>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matched: Option<Match>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// A task shown only for context: `ghost` is `"filtered"` (exists but
/// removed by a filter, kept one hop from a kept task) or `"missing"`
/// (a dependency id with no task claim).
#[derive(Debug, Serialize)]
pub struct GhostNode {
    pub id: String,
    pub kind: &'static str,
    pub parent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub ghost: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DiscoveryNode {
    pub id: String,
    pub kind: &'static str,
    pub parent: String,
    pub label: String,
    pub date: Option<String>,
    pub claim_iri: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_iris: Option<Vec<String>>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matched: Option<Match>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Edge {
    // Field order doubles as the sort key: kind, source, target.
    #[serde(skip)]
    pub sort_kind: &'static str,
    pub source: String,
    pub target: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cycle: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dangling: bool,
}

impl Edge {
    pub fn new(kind: &'static str, source: String, target: String) -> Self {
        Self {
            sort_kind: kind,
            source,
            target,
            kind,
            cycle: false,
            dangling: false,
        }
    }
}

/// Direction legend: every edge points the way its arrow is drawn.
pub fn edge_kinds() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("contains", "parent->child"),
        ("depends_on", "prerequisite->dependent"),
        ("superseded_by", "old_spec->absorbing_spec"),
        ("blocked_by", "blocking_spec->campaign_spec"),
    ])
}

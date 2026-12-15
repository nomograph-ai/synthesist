//! Log union -> typed live records, with the dirty-data rules applied.
//!
//! Reads straight from the per-asserter logs (the same sources and line
//! rule as [`nomograph_claim::log::LogReader`], see [`load_dir`]); the
//! gamma index is never opened (it takes an exclusive lock and rebuilds
//! after any write). Liveness is
//! an in-memory anti-join with exactly the index's rules (see
//! [`Collector`]), so the graph and every other command agree on which
//! claims are live.
//!
//! [`Collector`] is pure so the dirty-data handling (duplicate
//! live heads, empty dependency ids, missing key fields) is unit-tested
//! without touching disk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use crate::wire_format as wf;

/// Load accounting reported in the document envelope.
#[derive(Debug, Default)]
pub struct LoadStats {
    pub asserters: usize,
    /// Parsed claims across the log union (every type, live or not).
    pub claims: usize,
    pub unparsed_lines: usize,
    /// Logs that could not be opened or read to the end.
    pub unreadable_logs: usize,
}

/// Stream every log under `claims_dir` into typed live records. Lines
/// that fail to parse (bad JSON, missing `@id`, invalid UTF-8, git
/// conflict markers) are counted, not dropped silently; a log that
/// cannot be opened or read (permissions, I/O error, a directory named
/// `log.jsonl`) is counted in `unreadable_logs` and the remaining logs
/// are still read.
///
/// The sources are the ones the substrate's `LogReader` reads, in the
/// same order (`genesis.jsonld`, then `<asserter>/log.jsonl` for every
/// direct child directory not starting with `_` or `.`, sorted), and a
/// line is a claim under the same rule (JSON with a string `@id`). The
/// substrate's iterator is not used here because it silently skips a
/// log it fails to open, and a persistent read error (e.g. `log.jsonl`
/// being a directory) makes it return the same error forever without
/// advancing, so a caller can neither finish nor skip just that log.
pub fn load_dir(claims_dir: &Path) -> Result<(Records, LoadStats)> {
    let mut collector = Collector::default();
    let mut stats = LoadStats::default();
    for (path, is_asserter) in log_sources(claims_dir) {
        let mut claims = 0usize;
        let res = read_log(&path, &mut |raw| {
            claims += 1;
            collector.push(raw);
        });
        stats.claims += claims;
        match res {
            Ok(unparsed) => {
                stats.unparsed_lines += unparsed;
                stats.asserters += usize::from(is_asserter);
            }
            Err(unparsed) => {
                stats.unparsed_lines += unparsed;
                stats.unreadable_logs += 1;
            }
        }
    }
    Ok((collector.finish(), stats))
}

/// Log files in the substrate's read order; `true` marks an asserter
/// log (as opposed to the top-level `genesis.jsonld`).
fn log_sources(claims_dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let genesis = claims_dir.join("genesis.jsonld");
    if genesis.exists() {
        out.push((genesis, false));
    }
    let Ok(entries) = std::fs::read_dir(claims_dir) else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                !n.starts_with('_') && !n.starts_with('.')
            })
        })
        .collect();
    dirs.sort();
    for d in dirs {
        let log = d.join("log.jsonl");
        if log.exists() {
            out.push((log, true));
        }
    }
    out
}

/// Feed each claim in one log to `sink`. Returns the count of unparsed
/// lines, as `Err` when the log could not be opened or a read failed
/// (reading of that log stops there; claims before it are kept).
fn read_log(path: &Path, sink: &mut dyn FnMut(Value)) -> std::result::Result<usize, usize> {
    use std::io::BufRead;
    let file = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => std::fs::File::open(path).map_err(|_| 0usize)?,
        _ => return Err(0),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut buf = Vec::new();
    let mut unparsed = 0usize;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => return Ok(unparsed),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(unparsed),
        }
        let Ok(line) = std::str::from_utf8(&buf) else {
            unparsed += 1;
            continue;
        };
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.get("@id").is_some_and(Value::is_string) => sink(v),
            _ => unparsed += 1,
        }
    }
}

/// Provenance of the live head chosen for one key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Meta {
    /// `@id` of the chosen head as stored.
    pub claim_iri: String,
    /// `prov:generatedAtTime` of the chosen head.
    pub generated_at: String,
    /// Every live `@id` for the key, sorted, when there is more than one
    /// (duplicate live heads with no supersession between them). Empty
    /// otherwise.
    pub rivals: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeRec {
    pub name: String,
    pub status: Option<String>,
    pub description: Option<String>,
    pub meta: Meta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpecRec {
    pub tree: String,
    pub id: String,
    pub status: Option<String>,
    pub goal: Option<String>,
    pub constraints: Option<String>,
    pub decisions: Option<String>,
    pub meta: Meta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRec {
    pub tree: String,
    pub spec: String,
    pub id: String,
    pub summary: Option<String>,
    pub status: String,
    pub gate: Option<String>,
    pub owner: Option<String>,
    pub description: Option<String>,
    /// Dependency ids, de-duplicated, empty strings removed.
    pub depends_on: Vec<String>,
    pub files: Vec<String>,
    /// `[{criterion, verify_cmd}]`, read from the doc directly.
    pub acceptance: Vec<Value>,
    pub meta: Meta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveryRec {
    pub tree: String,
    pub spec: String,
    pub id: String,
    pub date: Option<String>,
    pub finding: Option<String>,
    pub impact: Option<String>,
    pub action: Option<String>,
    pub meta: Meta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeRec {
    pub tree: String,
    pub spec: String,
    pub status: String,
    pub note: Option<String>,
    pub linked_spec: Option<String>,
    pub meta: Meta,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CampaignRec {
    pub tree: String,
    pub spec: String,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub blocked_by: Vec<String>,
    pub meta: Meta,
}

/// Typed live records, one per key, plus load accounting.
#[derive(Debug, Default)]
pub struct Records {
    pub trees: Vec<TreeRec>,
    pub specs: Vec<SpecRec>,
    pub tasks: Vec<TaskRec>,
    pub discoveries: Vec<DiscoveryRec>,
    /// Latest live Outcome per (tree, spec).
    pub outcomes: Vec<OutcomeRec>,
    /// Latest live Campaign per (tree, spec).
    pub campaigns: Vec<CampaignRec>,
    /// Empty-string dependency ids dropped from live task heads.
    pub ignored_empty_deps: usize,
    /// Live graph-type heads skipped for lacking a key field
    /// (tree name, spec/task id, ...).
    pub skipped_records: usize,
    /// Claim forms the CLI (and so the graph) reads literally.
    pub forms: FormCounts,
}

// Bare (snake_case) property keys, read from the doc after the same
// envelope strip and prefix rewrite every other read command applies
// (`store::bare_props`), so a field the CLI sees is the field the graph
// sees.
const K_NAME: &str = "name";
const K_STATUS: &str = "status";
const K_DESCRIPTION: &str = "description";
const K_TREE: &str = "tree";
const K_SPEC: &str = "spec";
const K_ID: &str = "id";
const K_GOAL: &str = "goal";
const K_CONSTRAINTS: &str = "constraints";
const K_DECISIONS: &str = "decisions";
const K_SUMMARY: &str = "summary";
const K_GATE: &str = "gate";
const K_OWNER: &str = "owner";
const K_DEPENDS_ON: &str = "depends_on";
const K_FILES: &str = "files";
const K_ACCEPTANCE: &str = "acceptance";
const K_DATE: &str = "date";
const K_FINDING: &str = "finding";
const K_IMPACT: &str = "impact";
const K_ACTION: &str = "action";
const K_NOTE: &str = "note";
const K_LINKED_SPEC: &str = "linked_spec";
const K_KIND: &str = "kind";
const K_TITLE: &str = "title";
const K_BLOCKED_BY: &str = "blocked_by";

type Props = serde_json::Map<String, Value>;

fn str_field(doc: &Props, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Member predicates may be stored as an array or a single string.
/// Returns (non-empty values de-duplicated in order, empty-string count).
fn member_field(doc: &Props, key: &str) -> (Vec<String>, usize) {
    let mut out: Vec<String> = Vec::new();
    let mut empty = 0usize;
    let mut push = |s: &str| {
        if s.is_empty() {
            empty += 1;
        } else if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    match doc.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str()).for_each(&mut push),
        Some(Value::String(s)) => push(s),
        _ => {}
    }
    (out, empty)
}

fn acceptance_field(doc: &Props) -> Vec<Value> {
    let Some(arr) = doc.get(K_ACCEPTANCE).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let get = |keys: &[&str]| {
                keys.iter()
                    .find_map(|k| item.get(*k).and_then(|v| v.as_str()))
                    .unwrap_or_default()
                    .to_string()
            };
            let criterion = get(&["criterion", "synthesist:criterion"]);
            let verify = get(&["verify_cmd", "verifyCmd", "synthesist:verifyCmd"]);
            if criterion.is_empty() && verify.is_empty() {
                return None;
            }
            Some(serde_json::json!({"criterion": criterion, "verify_cmd": verify}))
        })
        .collect()
}

fn meta_of(doc: &Value) -> Meta {
    Meta {
        claim_iri: doc
            .get("@id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        generated_at: doc
            .get(wf::GENERATED_AT_PRED)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        rivals: Vec::new(),
    }
}

/// Order two `prov:generatedAtTime` values. A strict total order (so the
/// newest of any number of duplicate heads does not depend on input
/// order): a value that does not parse as RFC 3339 sorts before every
/// value that does; two parsed values compare as instants (offsets and
/// fractional seconds handled), then as strings; two unparsed values
/// compare as strings. Callers break the remaining tie on claim id.
fn cmp_generated(a: &str, b: &str) -> std::cmp::Ordering {
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;
    let key = |s: &str| OffsetDateTime::parse(s, &Rfc3339).ok();
    match (key(a), key(b)) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// Collapse live heads sharing a key into one record: the head with the
/// latest `generatedAtTime` wins (tie-break: greatest claim id); when
/// more than one head was live, every live id is kept in `meta.rivals`.
fn collapse<K: Ord, T>(items: Vec<(K, T)>, meta: impl Fn(&mut T) -> &mut Meta) -> Vec<T> {
    let mut groups: BTreeMap<K, Vec<T>> = BTreeMap::new();
    for (k, v) in items {
        groups.entry(k).or_default().push(v);
    }
    let mut out = Vec::with_capacity(groups.len());
    for (_, mut group) in groups {
        let mut ids: Vec<String> = group
            .iter_mut()
            .map(|t| meta(t).claim_iri.clone())
            .collect();
        ids.sort();
        let mut best = 0usize;
        for i in 1..group.len() {
            let (bm, cm) = (meta(&mut group[best]).clone(), meta(&mut group[i]).clone());
            let newer = cmp_generated(&cm.generated_at, &bm.generated_at)
                .then_with(|| cm.claim_iri.cmp(&bm.claim_iri));
            if newer.is_gt() {
                best = i;
            }
        }
        let multiple = group.len() > 1;
        let mut chosen = group.swap_remove(best);
        if multiple {
            meta(&mut chosen).rivals = ids;
        }
        out.push(chosen);
    }
    out
}

/// Keep only the latest record per key (no conflict reporting): used for
/// Outcome and Campaign, which are expected to accumulate.
fn latest<K: Ord, T>(items: Vec<(K, T)>, meta: impl Fn(&mut T) -> &mut Meta) -> Vec<T> {
    collapse(items, &meta)
        .into_iter()
        .map(|mut t| {
            meta(&mut t).rivals.clear();
            t
        })
        .collect()
}

/// One typed record extracted from a doc, before the liveness check.
#[derive(Debug, PartialEq)]
enum Candidate {
    Tree(TreeRec),
    Spec(SpecRec),
    /// The task plus its count of empty-string dependency ids.
    Task(TaskRec, usize),
    Discovery(DiscoveryRec),
    Outcome(OutcomeRec),
    Campaign(CampaignRec),
    /// A graph-type claim lacking a key field.
    Skipped,
}

/// The graph's claim types, exactly as the CLI queries them
/// (`wf::type_iri`, compact form), each with its bit in a type mask.
const GRAPH_TYPES: [(&str, u8); 6] = [
    ("Tree", 1),
    ("Spec", 2),
    ("Task", 4),
    ("Discovery", 8),
    ("Outcome", 16),
    ("Campaign", 32),
];

/// The values the gamma index records for one predicate of a claim
/// (`scalar_members` in `claim/src/gamma.rs`): a string is one member,
/// each string element of an array is a member, a bool or number is its
/// string form, anything else has none.
fn index_members(v: Option<&Value>) -> Vec<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    match v {
        Some(Value::String(s)) => vec![Cow::Borrowed(s.as_str())],
        Some(Value::Bool(b)) => vec![Cow::Owned(b.to_string())],
        Some(Value::Number(n)) => vec![Cow::Owned(n.to_string())],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(Cow::Borrowed))
            .collect(),
        _ => Vec::new(),
    }
}

/// Load-time counts of claim forms that every synthesist read command,
/// and therefore the graph, does NOT interpret the way their spelling
/// suggests. Reported in the document's `estate` block.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FormCounts {
    /// `@type` values naming a graph type as a full IRI
    /// (`https://nomograph.org/synthesist/Task`). The index matches
    /// `@type` exactly against the compact form, so these claims are
    /// not trees/specs/tasks/... to any command; the graph ignores them
    /// too.
    pub expanded_iri_types: usize,
    /// `synthesist:supersedes` values in the full-IRI form
    /// (`https://nomograph.org/synthesist/claim/<hash>`). Supersession
    /// matches the `@id` string exactly, so such a value does not
    /// supersede the compact-form claim with the same hash.
    pub expanded_iri_supersedes: usize,
    /// `@id`s carried by more than one line whose graph records differ.
    /// As in the index, the LAST line read wins (and the claim has the
    /// union of the lines' types and supersedes values).
    pub duplicate_claim_ids: usize,
}

/// Per-`@id` state: the union of graph types over every line with that
/// id, the candidates extracted from the LAST such line, and whether
/// the lines disagreed.
struct Head {
    types: u8,
    candidates: Vec<Candidate>,
    differing: bool,
}

/// Streaming accumulator: each doc is reduced to its supersedes values
/// and (for graph types) its typed candidates, then dropped, so the
/// projection never holds the whole log union as JSON values.
///
/// Liveness and typing follow the gamma index exactly
/// (`claim/src/gamma.rs`: `rebuild`, `live_heads`), because every other
/// command reads through it:
/// - a claim's types are the members of its `@type` (string, or each
///   string in an array) compared EXACTLY with `synthesist:<Type>`;
/// - a claim is superseded when some line carries its `@id`, compared
///   EXACTLY, as a member of `synthesist:supersedes` (string or array);
/// - an `@id` on several lines is one claim: the union of the lines'
///   types and supersedes values, with the fields of the LAST line read
///   (the index's docs table overwrites on insert).
#[derive(Default)]
pub struct Collector {
    superseded: HashSet<String>,
    heads: HashMap<String, Head>,
    forms: FormCounts,
}

impl Collector {
    pub fn push(&mut self, d: Value) {
        for s in index_members(d.get(wf::SUPERSEDES_PRED)) {
            if s.starts_with(EXPANDED_CLAIM_PREFIX) {
                self.forms.expanded_iri_supersedes += 1;
            }
            self.superseded.insert(s.into_owned());
        }
        let Some(id) = d.get("@id").and_then(|v| v.as_str()) else {
            return;
        };
        let mut mask = 0u8;
        for t in index_members(d.get("@type")) {
            if let Some(rest) = t.strip_prefix("synthesist:") {
                mask |= type_bit(rest);
            } else if let Some(rest) = t.strip_prefix(wf::NAMESPACE_IRI)
                && type_bit(rest) != 0
            {
                self.forms.expanded_iri_types += 1;
            }
        }
        let prev = self.heads.get(id).map(|h| h.types);
        if mask == 0 && prev.is_none() {
            return;
        }
        let types = mask | prev.unwrap_or(0);
        let bare = crate::store::bare_props(&d);
        let candidates: Vec<Candidate> = GRAPH_TYPES
            .iter()
            .filter(|(_, bit)| types & bit != 0)
            .map(|(name, _)| candidate(name, &bare, &d))
            .collect();
        match self.heads.get_mut(id) {
            Some(h) => {
                h.differing |= h.candidates != candidates;
                h.types = types;
                h.candidates = candidates;
            }
            None => {
                self.heads.insert(
                    id.to_string(),
                    Head {
                        types,
                        candidates,
                        differing: false,
                    },
                );
            }
        }
    }

    /// Anti-join (drop superseded candidates) and collapse duplicates.
    pub fn finish(self) -> Records {
        let mut rec = Records {
            forms: self.forms,
            ..Records::default()
        };
        let mut trees = Vec::new();
        let mut specs = Vec::new();
        let mut tasks = Vec::new();
        let mut discs = Vec::new();
        let mut outcomes = Vec::new();
        let mut campaigns = Vec::new();
        for (id, head) in self.heads {
            rec.forms.duplicate_claim_ids += usize::from(head.differing);
            if self.superseded.contains(&id) {
                continue;
            }
            for c in head.candidates {
                match c {
                    Candidate::Tree(t) => trees.push((t.name.clone(), t)),
                    Candidate::Spec(s) => specs.push(((s.tree.clone(), s.id.clone()), s)),
                    Candidate::Task(t, empty) => {
                        rec.ignored_empty_deps += empty;
                        tasks.push(((t.tree.clone(), t.spec.clone(), t.id.clone()), t));
                    }
                    Candidate::Discovery(d) => {
                        discs.push(((d.tree.clone(), d.spec.clone(), d.id.clone()), d))
                    }
                    Candidate::Outcome(o) => outcomes.push(((o.tree.clone(), o.spec.clone()), o)),
                    Candidate::Campaign(c) => campaigns.push(((c.tree.clone(), c.spec.clone()), c)),
                    Candidate::Skipped => rec.skipped_records += 1,
                }
            }
        }
        rec.trees = collapse(trees, |t: &mut TreeRec| &mut t.meta);
        rec.specs = collapse(specs, |t: &mut SpecRec| &mut t.meta);
        rec.tasks = collapse(tasks, |t: &mut TaskRec| &mut t.meta);
        rec.discoveries = collapse(discs, |t: &mut DiscoveryRec| &mut t.meta);
        rec.outcomes = latest(outcomes, |t: &mut OutcomeRec| &mut t.meta);
        rec.campaigns = latest(campaigns, |t: &mut CampaignRec| &mut t.meta);
        rec
    }
}

/// Full-IRI spelling of a claim id (`wf::NAMESPACE_IRI` + `claim/`).
const EXPANDED_CLAIM_PREFIX: &str = "https://nomograph.org/synthesist/claim/";

fn type_bit(name: &str) -> u8 {
    GRAPH_TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(0, |(_, b)| *b)
}

/// Pure: log docs -> typed live records (test convenience over
/// [`Collector`]).
#[cfg(test)]
pub fn records_from_docs(docs: impl IntoIterator<Item = Value>) -> Records {
    let mut c = Collector::default();
    for d in docs {
        c.push(d);
    }
    c.finish()
}

/// Extract the record of graph type `ty` from a claim's bare props
/// (`doc` supplies the envelope: `@id`, `prov:generatedAtTime`).
fn candidate(ty: &str, b: &Props, doc: &Value) -> Candidate {
    let s = |k: &str| str_field(b, k);
    match ty {
        "Tree" => {
            let Some(name) = s(K_NAME) else {
                return Candidate::Skipped;
            };
            Candidate::Tree(TreeRec {
                name,
                status: s(K_STATUS),
                description: s(K_DESCRIPTION),
                meta: meta_of(doc),
            })
        }
        "Spec" => {
            let (Some(tree), Some(id)) = (s(K_TREE), s(K_ID)) else {
                return Candidate::Skipped;
            };
            Candidate::Spec(SpecRec {
                tree,
                id,
                status: s(K_STATUS),
                goal: s(K_GOAL),
                constraints: s(K_CONSTRAINTS),
                decisions: s(K_DECISIONS),
                meta: meta_of(doc),
            })
        }
        "Task" => {
            let (Some(tree), Some(spec), Some(id)) = (s(K_TREE), s(K_SPEC), s(K_ID)) else {
                return Candidate::Skipped;
            };
            let (depends_on, empty) = member_field(b, K_DEPENDS_ON);
            Candidate::Task(
                TaskRec {
                    tree,
                    spec,
                    id,
                    summary: s(K_SUMMARY),
                    // As `task list` reports it: a missing or non-string
                    // status is the empty string.
                    status: s(K_STATUS).unwrap_or_default(),
                    gate: s(K_GATE),
                    owner: s(K_OWNER),
                    description: s(K_DESCRIPTION),
                    depends_on,
                    files: member_field(b, K_FILES).0,
                    acceptance: acceptance_field(b),
                    meta: meta_of(doc),
                },
                empty,
            )
        }
        "Discovery" => {
            let (Some(tree), Some(spec), Some(id)) = (s(K_TREE), s(K_SPEC), s(K_ID)) else {
                return Candidate::Skipped;
            };
            Candidate::Discovery(DiscoveryRec {
                tree,
                spec,
                id,
                date: s(K_DATE),
                finding: s(K_FINDING),
                impact: s(K_IMPACT),
                action: s(K_ACTION),
                meta: meta_of(doc),
            })
        }
        "Outcome" => {
            let (Some(tree), Some(spec), Some(status)) = (s(K_TREE), s(K_SPEC), s(K_STATUS)) else {
                return Candidate::Skipped;
            };
            Candidate::Outcome(OutcomeRec {
                tree,
                spec,
                status,
                // Same precedence as `outcome list`: summary, then note.
                note: s(K_SUMMARY).or_else(|| s(K_NOTE)),
                linked_spec: s(K_LINKED_SPEC),
                meta: meta_of(doc),
            })
        }
        "Campaign" => {
            let (Some(tree), Some(spec)) = (s(K_TREE), s(K_SPEC)) else {
                return Candidate::Skipped;
            };
            Candidate::Campaign(CampaignRec {
                tree,
                spec,
                kind: s(K_KIND),
                title: s(K_TITLE),
                summary: s(K_SUMMARY),
                blocked_by: member_field(b, K_BLOCKED_BY).0,
                meta: meta_of(doc),
            })
        }
        _ => Candidate::Skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(id: &str, at: &str, tid: &str, status: &str, sup: Option<&str>) -> Value {
        let mut d = json!({
            "@id": format!("synthesist:claim/{id}"),
            "@type": "synthesist:Task",
            "prov:generatedAtTime": at,
            "synthesist:tree": "t", "synthesist:spec": "s", "synthesist:id": tid,
            "synthesist:summary": "x", "synthesist:status": status,
            "synthesist:dependsOn": ["a", "", "a", "b"],
        });
        if let Some(s) = sup {
            d["synthesist:supersedes"] = json!(format!("synthesist:claim/{s}"));
        }
        d
    }

    #[test]
    fn bare_keys_match_wire_format() {
        // Every key the graph reads is what `bare_props` makes of the
        // predicate the write path emits.
        for k in [
            K_NAME,
            K_STATUS,
            K_DESCRIPTION,
            K_TREE,
            K_SPEC,
            K_ID,
            K_GOAL,
            K_CONSTRAINTS,
            K_DECISIONS,
            K_SUMMARY,
            K_GATE,
            K_OWNER,
            K_DEPENDS_ON,
            K_FILES,
            K_ACCEPTANCE,
            K_DATE,
            K_FINDING,
            K_IMPACT,
            K_ACTION,
            K_NOTE,
            K_LINKED_SPEC,
            K_KIND,
            K_TITLE,
            K_BLOCKED_BY,
        ] {
            let doc = json!({ wf::predicate_iri(k): "v" });
            assert!(crate::store::bare_props(&doc).contains_key(k), "{k}");
        }
    }

    fn statuses(r: &Records) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = r
            .tasks
            .iter()
            .map(|t| (t.id.clone(), t.status.clone()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn expanded_iri_supersedes_does_not_supersede_the_compact_id() {
        // The review repro: the index compares supersedes values with
        // `@id` exactly, so k3 stays live next to k4.
        let mut k4 = task("k4", "2026-01-02T00:00:00Z", "A", "done", None);
        k4["synthesist:supersedes"] = json!("https://nomograph.org/synthesist/claim/k3");
        let r = records_from_docs([task("k3", "2026-01-01T00:00:00Z", "A", "pending", None), k4]);
        assert_eq!(r.tasks.len(), 1, "one key, two live heads");
        assert_eq!(
            r.tasks[0].meta.rivals,
            vec!["synthesist:claim/k3", "synthesist:claim/k4"]
        );
        assert_eq!(r.forms.expanded_iri_supersedes, 1);
    }

    #[test]
    fn expanded_iri_type_is_not_a_graph_type() {
        let mut k5 = task("k5", "2026-01-01T00:00:00Z", "B", "pending", None);
        k5["@type"] = json!("https://nomograph.org/synthesist/Task");
        let r = records_from_docs([k5]);
        assert!(r.tasks.is_empty());
        assert_eq!(r.forms.expanded_iri_types, 1);
        assert_eq!(r.skipped_records, 0);
    }

    #[test]
    fn type_may_be_an_array_of_compact_types() {
        let mut d = task("k6", "2026-01-01T00:00:00Z", "C", "pending", None);
        d["@type"] = json!(["prov:Entity", "synthesist:Task"]);
        let r = records_from_docs([d]);
        assert_eq!(statuses(&r), vec![("C".into(), "pending".into())]);
    }

    #[test]
    fn repeated_id_keeps_the_last_line_and_the_union_of_supersedes() {
        // Same @id twice with different content: the last line read wins
        // (the index's docs table overwrites), and a supersedes value on
        // either line counts.
        let first = task("dup", "2026-01-01T00:00:00Z", "A", "pending", Some("old"));
        let last = task("dup", "2026-01-01T00:00:00Z", "A", "done", None);
        let old = task("old", "2026-01-01T00:00:00Z", "A", "blocked", None);
        let r = records_from_docs([old, first, last]);
        assert_eq!(statuses(&r), vec![("A".into(), "done".into())]);
        assert!(r.tasks[0].meta.rivals.is_empty());
        assert_eq!(r.forms.duplicate_claim_ids, 1);
        // A type seen on an earlier line still applies to the last line.
        let mut typed = task("x", "2026-01-01T00:00:00Z", "T", "pending", None);
        let mut untyped = typed.clone();
        untyped["@type"] = json!("synthesist:Note");
        untyped["synthesist:status"] = json!("waiting");
        typed["synthesist:status"] = json!("pending");
        let r = records_from_docs([typed, untyped]);
        assert_eq!(statuses(&r), vec![("T".into(), "waiting".into())]);
    }

    #[test]
    fn identical_repeated_lines_are_not_counted_as_duplicates() {
        let a = task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None);
        let r = records_from_docs([a.clone(), a]);
        assert_eq!(r.forms.duplicate_claim_ids, 0);
    }

    #[test]
    fn missing_status_is_empty_as_in_task_list() {
        let mut d = task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None);
        d.as_object_mut().unwrap().remove("synthesist:status");
        let r = records_from_docs([d]);
        assert_eq!(r.tasks[0].status, "");
    }

    #[test]
    fn newest_of_three_heads_is_independent_of_input_order() {
        // One unparseable timestamp mixed with two parseable ones. A
        // fallback to string comparison whenever one side fails to parse
        // is not transitive here (b > a as instants, a > c and c > b as
        // strings), so the winner depended on input order.
        let heads = [
            task("aaaa", "2026-01-01T10:00:00+02:00", "t1", "pending", None),
            task("bbbb", "2026-01-01T09:00:00Z", "t1", "done", None),
            task("cccc", "2026-01-01T09:30", "t1", "blocked", None),
        ];
        let perms = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for p in perms {
            let r = records_from_docs(p.iter().map(|&i| heads[i].clone()));
            assert_eq!(r.tasks[0].status, "done", "order {p:?}");
            assert_eq!(r.tasks[0].meta.rivals.len(), 3);
        }
        assert!(cmp_generated("zzzz", "2026-01-01T00:00:00Z").is_lt());
        assert!(cmp_generated("2026-01-01T00:00:00Z", "zzzz").is_gt());
        // Equal instants spelled differently still order strictly.
        assert!(cmp_generated("2026-01-01T00:00:00Z", "2026-01-01T00:00:00+00:00").is_ne());
    }

    #[test]
    fn superseded_heads_are_dropped() {
        let docs = vec![
            task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None),
            task("bbbb", "2026-01-02T00:00:00Z", "t1", "done", Some("aaaa")),
        ];
        let r = records_from_docs(docs);
        assert_eq!(r.tasks.len(), 1);
        assert_eq!(r.tasks[0].status, "done");
        assert_eq!(r.tasks[0].meta.claim_iri, "synthesist:claim/bbbb");
        assert!(r.tasks[0].meta.rivals.is_empty());
    }

    #[test]
    fn supersedes_may_be_an_array() {
        let mut d = task("cccc", "2026-01-03T00:00:00Z", "t1", "done", None);
        d["synthesist:supersedes"] = json!(["synthesist:claim/aaaa", "synthesist:claim/bbbb"]);
        let docs = vec![
            task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None),
            task("bbbb", "2026-01-02T00:00:00Z", "t1", "pending", None),
            d,
        ];
        let r = records_from_docs(docs);
        assert_eq!(r.tasks.len(), 1);
        assert!(r.tasks[0].meta.rivals.is_empty());
    }

    #[test]
    fn duplicate_live_heads_collapse_to_latest_with_rivals() {
        let docs = vec![
            task("bbbb", "2026-01-01T00:00:00Z", "t1", "pending", None),
            task("aaaa", "2026-01-05T00:00:00Z", "t1", "done", None),
        ];
        let r = records_from_docs(docs);
        assert_eq!(r.tasks.len(), 1);
        assert_eq!(r.tasks[0].status, "done");
        assert_eq!(
            r.tasks[0].meta.rivals,
            vec!["synthesist:claim/aaaa", "synthesist:claim/bbbb"]
        );
    }

    #[test]
    fn repeated_claim_id_is_one_claim_not_a_conflict() {
        let a = task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None);
        let r = records_from_docs([a.clone(), a.clone()]);
        assert_eq!(r.tasks.len(), 1);
        assert!(r.tasks[0].meta.rivals.is_empty(), "same @id twice");
        // A real rival plus a repeated line: two distinct ids, each once.
        let b = task("bbbb", "2026-01-02T00:00:00Z", "t1", "done", None);
        let r = records_from_docs([a.clone(), b, a]);
        assert_eq!(
            r.tasks[0].meta.rivals,
            vec!["synthesist:claim/aaaa", "synthesist:claim/bbbb"]
        );
    }

    #[test]
    fn duplicate_heads_compare_generated_at_as_instants() {
        // As strings "10:00+02:00" > "09:00Z", but it is the earlier instant.
        let r = records_from_docs([
            task("aaaa", "2026-01-01T10:00:00+02:00", "t1", "pending", None),
            task("bbbb", "2026-01-01T09:00:00Z", "t1", "done", None),
        ]);
        assert_eq!(r.tasks[0].status, "done");
        // As strings "00Z" > "00.100Z", but the fractional one is later.
        let r = records_from_docs([
            task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None),
            task("bbbb", "2026-01-01T00:00:00.100Z", "t1", "done", None),
        ]);
        assert_eq!(r.tasks[0].status, "done");
        // Two unparseable values compare as strings.
        let r = records_from_docs([
            task("aaaa", "2026-02", "t1", "done", None),
            task("bbbb", "2026-01", "t1", "pending", None),
        ]);
        assert_eq!(r.tasks[0].status, "done");
    }

    #[test]
    fn unreadable_log_is_counted_and_other_logs_still_load() {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path();
        // `a` sorts first: its log.jsonl is a directory.
        std::fs::create_dir_all(claims.join("a/log.jsonl")).unwrap();
        std::fs::create_dir_all(claims.join("b")).unwrap();
        let line = task("aaaa", "2026-01-01T00:00:00Z", "t1", "pending", None);
        let mut body = format!("{line}\nnot json\n\n").into_bytes();
        body.extend_from_slice(b"\xff\xfe\n");
        std::fs::write(claims.join("b/log.jsonl"), body).unwrap();
        let (r, stats) = load_dir(claims).unwrap();
        assert_eq!(stats.unreadable_logs, 1);
        assert_eq!(stats.asserters, 1);
        assert_eq!(stats.claims, 1);
        assert_eq!(stats.unparsed_lines, 2, "bad JSON and invalid UTF-8");
        assert_eq!(r.tasks.len(), 1);
    }

    #[test]
    fn empty_deps_are_counted_and_dupes_removed() {
        let r = records_from_docs([task("aaaa", "2026", "t1", "pending", None)]);
        assert_eq!(r.tasks[0].depends_on, vec!["a", "b"]);
        assert_eq!(r.ignored_empty_deps, 1);
    }

    #[test]
    fn records_missing_key_fields_are_skipped() {
        let r = records_from_docs([json!({
            "@id": "synthesist:claim/x", "@type": "synthesist:Spec",
            "synthesist:tree": "t"
        })]);
        assert!(r.specs.is_empty());
        assert_eq!(r.skipped_records, 1);
    }

    #[test]
    fn outcome_text_prefers_summary_then_note() {
        let o = |id: &str, props: Value| {
            let mut d = json!({"@id": id, "@type": "synthesist:Outcome",
                "prov:generatedAtTime": "2026-01-01T00:00:00Z",
                "synthesist:tree": "t", "synthesist:spec": "s", "synthesist:status": "completed"});
            for (k, v) in props.as_object().unwrap() {
                d[k] = v.clone();
            }
            d
        };
        let both = records_from_docs([o(
            "synthesist:claim/1",
            json!({"synthesist:summary": "the summary", "synthesist:note": "the note"}),
        )]);
        assert_eq!(both.outcomes[0].note.as_deref(), Some("the summary"));
        let note_only = records_from_docs([o(
            "synthesist:claim/1",
            json!({"synthesist:note": "the note"}),
        )]);
        assert_eq!(note_only.outcomes[0].note.as_deref(), Some("the note"));
    }

    #[test]
    fn latest_outcome_wins_without_conflict() {
        let o = |id: &str, at: &str, st: &str| {
            json!({"@id": id, "@type": "synthesist:Outcome", "prov:generatedAtTime": at,
                   "synthesist:tree": "t", "synthesist:spec": "s", "synthesist:status": st})
        };
        let r = records_from_docs([
            o("synthesist:claim/1", "2026-02-01", "completed"),
            o("synthesist:claim/2", "2026-01-01", "deferred"),
        ]);
        assert_eq!(r.outcomes.len(), 1);
        assert_eq!(r.outcomes[0].status, "completed");
        assert!(r.outcomes[0].meta.rivals.is_empty());
    }
}

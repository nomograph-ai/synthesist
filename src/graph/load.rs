//! Log union -> typed live records, with the dirty-data rules applied.
//!
//! Reads straight from the per-asserter logs (the same sources and line
//! rule as [`nomograph_claim::log::LogReader`], see [`load_dir`]); the
//! gamma index is never opened (it takes an exclusive lock and rebuilds
//! after any write). Liveness is
//! an in-memory anti-join: a claim is live when no claim in the union
//! names its `@id` in `synthesist:supersedes`.
//!
//! [`Collector`] is pure so the dirty-data handling (duplicate
//! live heads, empty dependency ids, missing key fields) is unit-tested
//! without touching disk.

use std::collections::{BTreeMap, HashSet};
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
}

/// Strip the compact / expanded claim-IRI prefix so `@id` and
/// `synthesist:supersedes` values compare on the bare hash.
fn iri_key(iri: &str) -> &str {
    iri.strip_prefix("https://nomograph.org/synthesist/claim/")
        .or_else(|| iri.strip_prefix("synthesist:claim/"))
        .unwrap_or(iri)
}

// Stored predicate keys (lowerCamel JSON-LD). Literals rather than
// `wf::predicate_iri` calls on the hot path; a unit test pins each to
// the wire-format builder.
const P_NAME: &str = "synthesist:name";
const P_STATUS: &str = "synthesist:status";
const P_DESCRIPTION: &str = "synthesist:description";
const P_TREE: &str = "synthesist:tree";
const P_SPEC: &str = "synthesist:spec";
const P_ID: &str = "synthesist:id";
const P_GOAL: &str = "synthesist:goal";
const P_CONSTRAINTS: &str = "synthesist:constraints";
const P_DECISIONS: &str = "synthesist:decisions";
const P_SUMMARY: &str = "synthesist:summary";
const P_GATE: &str = "synthesist:gate";
const P_OWNER: &str = "synthesist:owner";
const P_DEPENDS_ON: &str = "synthesist:dependsOn";
const P_FILES: &str = "synthesist:files";
const P_ACCEPTANCE: &str = "synthesist:acceptance";
const P_DATE: &str = "synthesist:date";
const P_FINDING: &str = "synthesist:finding";
const P_IMPACT: &str = "synthesist:impact";
const P_ACTION: &str = "synthesist:action";
const P_NOTE: &str = "synthesist:note";
const P_LINKED_SPEC: &str = "synthesist:linkedSpec";
const P_KIND: &str = "synthesist:kind";
const P_TITLE: &str = "synthesist:title";
const P_BLOCKED_BY: &str = "synthesist:blockedBy";

fn str_field(doc: &Value, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Member predicates may be stored as an array or a single string.
/// Returns (non-empty values de-duplicated in order, empty-string count).
fn member_field(doc: &Value, key: &str) -> (Vec<String>, usize) {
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

fn acceptance_field(doc: &Value) -> Vec<Value> {
    let Some(arr) = doc.get(P_ACCEPTANCE).and_then(|v| v.as_array()) else {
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

/// Order two `prov:generatedAtTime` values: as instants when both parse
/// as RFC 3339 (so offsets and fractional seconds compare correctly),
/// otherwise as strings.
fn cmp_generated(a: &str, b: &str) -> std::cmp::Ordering {
    use chrono::DateTime;
    match (
        DateTime::parse_from_rfc3339(a),
        DateTime::parse_from_rfc3339(b),
    ) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.cmp(b),
    }
}

/// Collapse live heads sharing a key into one record: the head with the
/// latest `generatedAtTime` wins (tie-break: greatest claim id); when
/// more than one head was live, every live id is kept in `meta.rivals`.
/// The same `@id` seen more than once (a repeated line, or one line in
/// two logs) is one claim, not a conflict.
fn collapse<K: Ord, T>(items: Vec<(K, T)>, meta: impl Fn(&mut T) -> &mut Meta) -> Vec<T> {
    let mut groups: BTreeMap<K, Vec<T>> = BTreeMap::new();
    for (k, v) in items {
        groups.entry(k).or_default().push(v);
    }
    let mut out = Vec::with_capacity(groups.len());
    for (_, mut group) in groups {
        let mut seen = HashSet::new();
        group.retain_mut(|t| seen.insert(iri_key(&meta(t).claim_iri).to_string()));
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

/// Streaming accumulator: each doc is reduced to its supersedes targets
/// and (for graph types) one typed candidate, then dropped, so the
/// projection never holds the whole log union as JSON values.
#[derive(Default)]
pub struct Collector {
    superseded: HashSet<String>,
    candidates: Vec<(String, Candidate)>,
}

impl Collector {
    pub fn push(&mut self, d: Value) {
        match d.get(wf::SUPERSEDES_PRED) {
            Some(Value::String(s)) => {
                self.superseded.insert(iri_key(s).to_string());
            }
            Some(Value::Array(items)) => {
                for s in items.iter().filter_map(|v| v.as_str()) {
                    self.superseded.insert(iri_key(s).to_string());
                }
            }
            _ => {}
        }
        let Some(id) = d.get("@id").and_then(|v| v.as_str()) else {
            return;
        };
        if let Some(c) = candidate(&d) {
            self.candidates.push((iri_key(id).to_string(), c));
        }
    }

    /// Anti-join (drop superseded candidates) and collapse duplicates.
    pub fn finish(self) -> Records {
        let mut rec = Records::default();
        let mut trees = Vec::new();
        let mut specs = Vec::new();
        let mut tasks = Vec::new();
        let mut discs = Vec::new();
        let mut outcomes = Vec::new();
        let mut campaigns = Vec::new();
        for (key, c) in self.candidates {
            if self.superseded.contains(&key) {
                continue;
            }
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
        rec.trees = collapse(trees, |t: &mut TreeRec| &mut t.meta);
        rec.specs = collapse(specs, |t: &mut SpecRec| &mut t.meta);
        rec.tasks = collapse(tasks, |t: &mut TaskRec| &mut t.meta);
        rec.discoveries = collapse(discs, |t: &mut DiscoveryRec| &mut t.meta);
        rec.outcomes = latest(outcomes, |t: &mut OutcomeRec| &mut t.meta);
        rec.campaigns = latest(campaigns, |t: &mut CampaignRec| &mut t.meta);
        rec
    }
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

fn candidate(d: &Value) -> Option<Candidate> {
    let ty = d.get("@type").and_then(|v| v.as_str()).unwrap_or_default();
    let ty = ty
        .strip_prefix("synthesist:")
        .or_else(|| ty.strip_prefix(wf::NAMESPACE_IRI))?;
    let s = |k: &str| str_field(d, k);
    let c = match ty {
        "Tree" => {
            let Some(name) = s(P_NAME) else {
                return Some(Candidate::Skipped);
            };
            Candidate::Tree(TreeRec {
                name,
                status: s(P_STATUS),
                description: s(P_DESCRIPTION),
                meta: meta_of(d),
            })
        }
        "Spec" => {
            let (Some(tree), Some(id)) = (s(P_TREE), s(P_ID)) else {
                return Some(Candidate::Skipped);
            };
            Candidate::Spec(SpecRec {
                tree,
                id,
                status: s(P_STATUS),
                goal: s(P_GOAL),
                constraints: s(P_CONSTRAINTS),
                decisions: s(P_DECISIONS),
                meta: meta_of(d),
            })
        }
        "Task" => {
            let (Some(tree), Some(spec), Some(id)) = (s(P_TREE), s(P_SPEC), s(P_ID)) else {
                return Some(Candidate::Skipped);
            };
            let (depends_on, empty) = member_field(d, P_DEPENDS_ON);
            Candidate::Task(
                TaskRec {
                    tree,
                    spec,
                    id,
                    summary: s(P_SUMMARY),
                    status: s(P_STATUS).unwrap_or_else(|| "unknown".to_string()),
                    gate: s(P_GATE),
                    owner: s(P_OWNER),
                    description: s(P_DESCRIPTION),
                    depends_on,
                    files: member_field(d, P_FILES).0,
                    acceptance: acceptance_field(d),
                    meta: meta_of(d),
                },
                empty,
            )
        }
        "Discovery" => {
            let (Some(tree), Some(spec), Some(id)) = (s(P_TREE), s(P_SPEC), s(P_ID)) else {
                return Some(Candidate::Skipped);
            };
            Candidate::Discovery(DiscoveryRec {
                tree,
                spec,
                id,
                date: s(P_DATE),
                finding: s(P_FINDING),
                impact: s(P_IMPACT),
                action: s(P_ACTION),
                meta: meta_of(d),
            })
        }
        "Outcome" => {
            let (Some(tree), Some(spec), Some(status)) = (s(P_TREE), s(P_SPEC), s(P_STATUS)) else {
                return Some(Candidate::Skipped);
            };
            Candidate::Outcome(OutcomeRec {
                tree,
                spec,
                status,
                // Same precedence as `outcome list`: summary, then note.
                note: s(P_SUMMARY).or_else(|| s(P_NOTE)),
                linked_spec: s(P_LINKED_SPEC),
                meta: meta_of(d),
            })
        }
        "Campaign" => {
            let (Some(tree), Some(spec)) = (s(P_TREE), s(P_SPEC)) else {
                return Some(Candidate::Skipped);
            };
            Candidate::Campaign(CampaignRec {
                tree,
                spec,
                kind: s(P_KIND),
                title: s(P_TITLE),
                summary: s(P_SUMMARY),
                blocked_by: member_field(d, P_BLOCKED_BY).0,
                meta: meta_of(d),
            })
        }
        _ => return None,
    };
    Some(c)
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
    fn predicate_literals_match_wire_format() {
        for (lit, snake) in [
            (P_NAME, "name"),
            (P_STATUS, "status"),
            (P_DESCRIPTION, "description"),
            (P_TREE, "tree"),
            (P_SPEC, "spec"),
            (P_ID, "id"),
            (P_GOAL, "goal"),
            (P_CONSTRAINTS, "constraints"),
            (P_DECISIONS, "decisions"),
            (P_SUMMARY, "summary"),
            (P_GATE, "gate"),
            (P_OWNER, "owner"),
            (P_DEPENDS_ON, "depends_on"),
            (P_FILES, "files"),
            (P_ACCEPTANCE, "acceptance"),
            (P_DATE, "date"),
            (P_FINDING, "finding"),
            (P_IMPACT, "impact"),
            (P_ACTION, "action"),
            (P_NOTE, "note"),
            (P_LINKED_SPEC, "linked_spec"),
            (P_KIND, "kind"),
            (P_TITLE, "title"),
            (P_BLOCKED_BY, "blocked_by"),
        ] {
            assert_eq!(lit, wf::predicate_iri(snake));
        }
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
        // Unparseable values fall back to string order.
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

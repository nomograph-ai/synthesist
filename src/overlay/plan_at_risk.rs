//! Plan-at-risk overlay: flag specs whose agreed plan has changed.
//!
//! A spec pins the plan a human agreed to as `synthesist:agreeSnapshot`,
//! a set of Task claim IRIs. Ordinary progress supersedes those claims
//! (claim, done, block, reset all write a new Task claim), so
//! supersession alone says nothing. The overlay follows each pinned
//! claim to its live successor and compares the fields that make up the
//! plan:
//!
//!   summary, description, depends_on, files, gate, acceptance
//!
//! It reports, for the live head of each spec only:
//!
//!   - `changed`:   a pinned task whose plan fields differ now
//!   - `cancelled`: a pinned task that has been cancelled
//!   - `added`:     a live task of the spec created after agreement and
//!     not descended from any pinned claim
//!
//! One hit per task. Status, owner and the other bookkeeping fields are
//! ignored, so a healthy plan stays quiet from the first claim to the
//! last done. Pinning a new snapshot (after REPLAN) resets the baseline.
//!
//! ```text
//! subject   = spec IRI (the live spec head)
//! predicate = "synthesist:planAtRisk"
//! object    = the live Task claim that differs from the agreed plan
//! detail    = {"reason", "task_id", "changed_fields", "old_claim",
//!              "stakeholder", "new_at", "spec_id", "tree"}
//! ```
//!
//! ## Baseline
//!
//! The agreement time is the timestamp of the earliest spec claim, in
//! the live head's supersession chain, that carries the current
//! snapshot; later `spec update`s that keep the snapshot do not move it.
//! A pinned claim that was already superseded at that time is compared
//! from its newest version at agreement, so a stale pin does not count
//! as a change.
//!
//! ## spec_id in detail
//!
//! `task ready` matches overlay hits against task records by raw spec
//! id, which is why `detail.spec_id` carries the spec's `synthesist:id`
//! (empty string when the spec has none).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use nomograph_claim::gamma::Gamma;
use serde_json::{Value, json};

use super::{Overlay, OverlayResult};
use crate::wire_format as wf;

/// Detects specs whose agreed plan no longer matches the live tasks.
pub struct PlanAtRiskOverlay;

impl Overlay for PlanAtRiskOverlay {
    fn name(&self) -> &str {
        "plan-at-risk"
    }

    fn description(&self) -> &str {
        "Flag specs whose agreed plan changed: a pinned task was edited or cancelled, \
         or a task was added after agreement."
    }

    fn run(&self, gamma: &Gamma) -> Result<Vec<OverlayResult>> {
        let chains = Chains::load(gamma)?;
        // Read once, on first need: most estates have far more tasks
        // than pinned specs, and reading every task per spec made this
        // overlay quadratic.
        let mut live_tasks: Option<LiveTasks> = None;
        let mut out = Vec::new();
        for spec in gamma.live_heads(&wf::type_iri("spec"), wf::SUPERSEDES_PRED)? {
            let Some(spec_doc) = gamma.doc(&spec)? else {
                continue;
            };
            let snapshot: BTreeSet<String> =
                strings(&spec_doc, "agree_snapshot").into_iter().collect();
            if snapshot.is_empty() {
                continue;
            }
            let Some(agreed_at) = agreed_at(gamma, &chains, &spec, &snapshot)? else {
                continue;
            };
            let scope = SpecScope {
                iri: &spec,
                tree: text(&spec_doc, "tree"),
                id: text(&spec_doc, "id"),
            };
            pinned_hits(gamma, &chains, &scope, &snapshot, &agreed_at, &mut out)?;
            let tasks = match &live_tasks {
                Some(tasks) => tasks,
                None => live_tasks.insert(LiveTasks::load(gamma)?),
            };
            added_hits(
                gamma, &chains, &scope, tasks, &snapshot, &agreed_at, &mut out,
            )?;
        }
        Ok(out)
    }
}

/// Live task heads that are not cancelled, grouped by `(tree, spec)`.
struct LiveTasks(BTreeMap<(String, String), Vec<(String, Value)>>);

impl LiveTasks {
    fn load(gamma: &Gamma) -> Result<Self> {
        let mut by_spec: BTreeMap<(String, String), Vec<(String, Value)>> = BTreeMap::new();
        for head in gamma.live_heads(&wf::type_iri("task"), wf::SUPERSEDES_PRED)? {
            let Some(doc) = gamma.doc(&head)? else {
                continue;
            };
            if text(&doc, "status").as_deref() == Some("cancelled") {
                continue;
            }
            let (Some(tree), Some(spec)) = (text(&doc, "tree"), text(&doc, "spec")) else {
                continue;
            };
            by_spec.entry((tree, spec)).or_default().push((head, doc));
        }
        Ok(Self(by_spec))
    }

    fn of(&self, tree: &str, spec: &str) -> &[(String, Value)] {
        self.0
            .get(&(tree.to_string(), spec.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// The spec a snapshot belongs to.
struct SpecScope<'a> {
    iri: &'a str,
    tree: Option<String>,
    id: Option<String>,
}

impl SpecScope<'_> {
    fn hit(&self, head: &str, head_doc: &Value, detail: Value) -> OverlayResult {
        let mut detail = detail;
        detail["spec_id"] = json!(self.id.clone().unwrap_or_default());
        detail["tree"] = json!(self.tree.clone().unwrap_or_default());
        detail["task_id"] = json!(text(head_doc, "id").unwrap_or_default());
        detail["stakeholder"] = json!(scalar(head_doc, wf::ATTRIBUTED_TO_PRED).unwrap_or_default());
        detail["new_at"] = json!(scalar(head_doc, wf::GENERATED_AT_PRED).unwrap_or_default());
        OverlayResult::with_detail(self.iri, "synthesist:planAtRisk", head, detail)
    }
}

/// Supersession edges, both directions.
struct Chains {
    /// prior -> the claims that supersede it
    superseders: BTreeMap<String, Vec<String>>,
    /// superseder -> the claim it supersedes
    prior: BTreeMap<String, String>,
}

impl Chains {
    fn load(gamma: &Gamma) -> Result<Self> {
        let mut superseders: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut prior = BTreeMap::new();
        for (superseder, old) in gamma.supersedes_edges(wf::SUPERSEDES_PRED)? {
            superseders
                .entry(old.clone())
                .or_default()
                .push(superseder.clone());
            prior.insert(superseder, old);
        }
        Ok(Self { superseders, prior })
    }

    /// Live descendants of `claim` (itself, when nothing supersedes it).
    fn live_heads_of(&self, claim: &str) -> Vec<String> {
        let mut heads = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut stack = vec![claim.to_string()];
        while let Some(node) = stack.pop() {
            if !seen.insert(node.clone()) {
                continue;
            }
            match self.superseders.get(&node) {
                Some(next) if !next.is_empty() => stack.extend(next.iter().cloned()),
                _ => {
                    heads.insert(node);
                }
            }
        }
        heads.into_iter().collect()
    }

    /// `claim` and every claim it descends from, newest first.
    fn ancestry(&self, claim: &str) -> Vec<String> {
        let mut chain = vec![claim.to_string()];
        let mut seen: BTreeSet<&str> = BTreeSet::from([claim]);
        let mut cur = claim;
        while let Some(prev) = self.prior.get(cur) {
            if !seen.insert(prev) {
                break;
            }
            chain.push(prev.clone());
            cur = prev;
        }
        chain
    }
}

/// When the current snapshot was agreed: the timestamp of the earliest
/// spec claim in the head's chain that carries exactly this snapshot,
/// walking back from the head while the snapshot is unchanged.
fn agreed_at(
    gamma: &Gamma,
    chains: &Chains,
    spec_head: &str,
    snapshot: &BTreeSet<String>,
) -> Result<Option<String>> {
    let mut at = None;
    for claim in chains.ancestry(spec_head) {
        let Some(doc) = gamma.doc(&claim)? else {
            break;
        };
        let pinned: BTreeSet<String> = strings(&doc, "agree_snapshot").into_iter().collect();
        if &pinned != snapshot {
            break;
        }
        at = scalar(&doc, wf::GENERATED_AT_PRED).or(at);
    }
    Ok(at)
}

/// Hits for pinned tasks that changed or were cancelled.
fn pinned_hits(
    gamma: &Gamma,
    chains: &Chains,
    scope: &SpecScope<'_>,
    snapshot: &BTreeSet<String>,
    agreed_at: &str,
    out: &mut Vec<OverlayResult>,
) -> Result<()> {
    let task_type = wf::type_iri("task");
    for member in snapshot {
        let Some(member_doc) = gamma.doc(member)? else {
            continue;
        };
        if member_doc.get("@type").and_then(|v| v.as_str()) != Some(task_type.as_str()) {
            continue;
        }
        let (baseline, baseline_doc) = version_at(gamma, chains, member, member_doc, agreed_at)?;
        let agreed = PlanFields::of(&baseline_doc);
        for head in chains.live_heads_of(&baseline) {
            if head == baseline {
                continue;
            }
            let Some(head_doc) = gamma.doc(&head)? else {
                continue;
            };
            let changed = agreed.differing(&PlanFields::of(&head_doc));
            let cancelled = text(&head_doc, "status").as_deref() == Some("cancelled");
            if !cancelled && changed.is_empty() {
                continue;
            }
            let reason = if cancelled { "cancelled" } else { "changed" };
            out.push(scope.hit(
                &head,
                &head_doc,
                json!({
                    "reason": reason,
                    "changed_fields": changed,
                    "old_claim": member,
                }),
            ));
            // One hit per pinned task.
            break;
        }
    }
    Ok(())
}

/// The newest version of a pinned claim that already existed when the
/// snapshot was agreed: the claim itself, or the latest link of its
/// supersession chain written at or before `agreed_at`.
fn version_at(
    gamma: &Gamma,
    chains: &Chains,
    member: &str,
    member_doc: Value,
    agreed_at: &str,
) -> Result<(String, Value)> {
    let mut current = (member.to_string(), member_doc);
    let mut seen = BTreeSet::from([member.to_string()]);
    loop {
        let mut next: Option<(String, Value, String)> = None;
        for candidate in chains.superseders.get(&current.0).into_iter().flatten() {
            let Some(doc) = gamma.doc(candidate)? else {
                continue;
            };
            let Some(at) = scalar(&doc, wf::GENERATED_AT_PRED) else {
                continue;
            };
            // Lexical compare is chronological for the canonical format.
            if at.as_str() <= agreed_at && next.as_ref().is_none_or(|(_, _, best)| at > *best) {
                next = Some((candidate.clone(), doc, at));
            }
        }
        match next {
            Some((id, doc, _)) if seen.insert(id.clone()) => current = (id, doc),
            _ => return Ok(current),
        }
    }
}

/// Hits for live tasks of the spec that were created after agreement
/// and do not descend from a pinned claim.
fn added_hits(
    gamma: &Gamma,
    chains: &Chains,
    scope: &SpecScope<'_>,
    tasks: &LiveTasks,
    snapshot: &BTreeSet<String>,
    agreed_at: &str,
    out: &mut Vec<OverlayResult>,
) -> Result<()> {
    // Without a tree and id the spec's tasks cannot be identified.
    let (Some(tree), Some(spec_id)) = (&scope.tree, &scope.id) else {
        return Ok(());
    };
    for (head, head_doc) in tasks.of(tree, spec_id) {
        let ancestry = chains.ancestry(head);
        if ancestry.iter().any(|claim| snapshot.contains(claim)) {
            continue;
        }
        let root = ancestry.last().map(String::as_str).unwrap_or(head.as_str());
        let created_at = match gamma.doc(root)? {
            Some(doc) => scalar(&doc, wf::GENERATED_AT_PRED),
            None => None,
        };
        if created_at.is_some_and(|at| at.as_str() > agreed_at) {
            out.push(scope.hit(
                head,
                head_doc,
                json!({
                    "reason": "added",
                    "changed_fields": [],
                    "old_claim": Value::Null,
                }),
            ));
        }
    }
    Ok(())
}

/// The fields of a Task claim that make up the agreed plan.
#[derive(Debug, PartialEq, Eq)]
struct PlanFields {
    summary: Option<String>,
    description: Option<String>,
    depends_on: BTreeSet<String>,
    files: BTreeSet<String>,
    gate: Option<String>,
    acceptance: Vec<(String, String)>,
}

impl PlanFields {
    fn of(doc: &Value) -> Self {
        let acceptance = doc
            .get(wf::predicate_iri("acceptance").as_str())
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let field = |keys: &[&str]| -> String {
                            keys.iter()
                                .find_map(|k| item.get(*k).and_then(|v| v.as_str()))
                                .unwrap_or_default()
                                .to_string()
                        };
                        (
                            field(&["criterion", "synthesist:criterion"]),
                            field(&["verify_cmd", "verifyCmd", "synthesist:verifyCmd"]),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            summary: text(doc, "summary"),
            description: text(doc, "description"),
            depends_on: strings(doc, "depends_on").into_iter().collect(),
            files: strings(doc, "files").into_iter().collect(),
            gate: text(doc, "gate"),
            acceptance,
        }
    }

    /// Names of the fields that differ between `self` and `other`.
    fn differing(&self, other: &Self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.summary != other.summary {
            out.push("summary");
        }
        if self.description != other.description {
            out.push("description");
        }
        if self.depends_on != other.depends_on {
            out.push("depends_on");
        }
        if self.files != other.files {
            out.push("files");
        }
        if self.gate != other.gate {
            out.push("gate");
        }
        if self.acceptance != other.acceptance {
            out.push("acceptance");
        }
        out
    }
}

/// A non-empty string value stored under an envelope predicate.
fn scalar(doc: &Value, pred: &str) -> Option<String> {
    doc.get(pred)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// A non-empty string property, by its bare snake_case name.
fn text(doc: &Value, key: &str) -> Option<String> {
    scalar(doc, &wf::predicate_iri(key))
}

/// A string-set property, by its bare snake_case name. A one-member
/// set may be stored as a bare string.
fn strings(doc: &Value, key: &str) -> Vec<String> {
    match doc.get(wf::predicate_iri(key).as_str()) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use nomograph_claim::log::LogWriter;
    use serde_json::{Value, json};
    use std::time::Instant;
    use tempfile::TempDir;

    /// Inline @context shared by all test fixture documents.
    fn ctx() -> serde_json::Value {
        crate::wire_format::jsonld_context()
    }

    /// Build a gamma index over the logs under `dir`.
    fn gamma_for(dir: &std::path::Path) -> Gamma {
        let mut g = Gamma::open_in_memory().unwrap();
        g.sync(dir).unwrap();
        g
    }

    // ------------------------------------------------------------------
    // Spec with agreeSnapshot referencing 3 claims; later supersession
    // of one of them. Overlay reports exactly 1 hit naming the spec and
    // the superseding claim.
    // ------------------------------------------------------------------
    #[test]
    fn one_hit_when_snapshot_claim_is_superseded() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        for id in ["claim-a", "claim-b", "claim-c"] {
            let doc = json!({
                "@context": ctx(),
                "@id": format!("synthesist:{}", id),
                "@type": "synthesist:Task",
                "prov:generatedAtTime": "2026-05-01T00:00:00.000Z",
                "prov:wasAttributedTo": "asserter:user:local:agd",
                "synthesist:summary": format!("Original {}", id),
            });
            writer.append("user:local:agd", &doc).unwrap();
        }

        let spec_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:spec-alpha",
            "@type": "synthesist:Spec",
            "prov:generatedAtTime": "2026-05-05T12:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Alpha spec",
            "synthesist:agreeSnapshot": ["synthesist:claim-a", "synthesist:claim-b", "synthesist:claim-c"],
        });
        writer.append("user:local:agd", &spec_doc).unwrap();

        let superseder = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-b-v2",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-10T09:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:bob",
            "synthesist:summary": "Revised claim-b",
            "synthesist:supersedes": "synthesist:claim-b",
        });
        writer.append("user:local:agd", &superseder).unwrap();

        let gamma = gamma_for(tmp.path());
        let overlay = PlanAtRiskOverlay;
        let hits = overlay.run(&gamma).unwrap();

        assert_eq!(
            hits.len(),
            1,
            "expected 1 hit (claim-b superseded after AGREE), got {}: {:?}",
            hits.len(),
            hits
        );
        assert!(
            hits[0].subject.ends_with("spec-alpha"),
            "subject should be spec-alpha, got: {}",
            hits[0].subject
        );
        assert!(
            hits[0].object.ends_with("claim-b-v2"),
            "object should be claim-b-v2 (the superseder), got: {}",
            hits[0].object
        );
        assert_eq!(hits[0].predicate, "synthesist:planAtRisk");
        let old = hits[0]
            .detail
            .get("old_claim")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(
            old.ends_with("claim-b"),
            "detail.old_claim should end with claim-b, got: {}",
            old
        );
    }

    // ------------------------------------------------------------------
    // spec_id surfaces in detail when synthesist:id is present.
    // ------------------------------------------------------------------
    #[test]
    fn spec_id_surfaces_in_detail_when_present() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        let claim_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-for-id-test",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-01T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Claim for id test",
        });
        writer.append("user:local:agd", &claim_doc).unwrap();

        let spec_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:spec-with-id",
            "@type": "synthesist:Spec",
            "synthesist:id": "my-spec",
            "prov:generatedAtTime": "2026-05-05T12:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Spec with id",
            "synthesist:agreeSnapshot": ["synthesist:claim-for-id-test"],
        });
        writer.append("user:local:agd", &spec_doc).unwrap();

        let superseder = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-for-id-test-v2",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-10T09:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Revised",
            "synthesist:supersedes": "synthesist:claim-for-id-test",
        });
        writer.append("user:local:agd", &superseder).unwrap();

        let gamma = gamma_for(tmp.path());
        let overlay = PlanAtRiskOverlay;
        let hits = overlay.run(&gamma).unwrap();

        assert_eq!(hits.len(), 1, "expected 1 hit, got {:?}", hits);
        let spec_id = hits[0]
            .detail
            .get("spec_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert_eq!(
            spec_id, "my-spec",
            "detail.spec_id should be 'my-spec', got: {}",
            spec_id
        );
    }

    // ------------------------------------------------------------------
    // Spec with no agreeSnapshot returns zero hits.
    // ------------------------------------------------------------------
    #[test]
    fn no_hits_when_spec_has_no_agree_snapshot() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        let spec_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:spec-no-snapshot",
            "@type": "synthesist:Spec",
            "prov:generatedAtTime": "2026-05-05T12:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Spec without a snapshot",
        });
        writer.append("user:local:agd", &spec_doc).unwrap();

        let superseder = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-x-v2",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-10T09:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:supersedes": "synthesist:claim-x",
        });
        writer.append("user:local:agd", &superseder).unwrap();

        let gamma = gamma_for(tmp.path());
        let overlay = PlanAtRiskOverlay;
        let hits = overlay.run(&gamma).unwrap();

        assert!(
            hits.is_empty(),
            "expected no hits for spec without agreeSnapshot, got {:?}",
            hits
        );
    }

    // ------------------------------------------------------------------
    // Latency under 50 ms against a populated index.
    // ------------------------------------------------------------------
    #[test]
    fn latency_under_50ms_on_300_claim_view() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        for i in 0..300usize {
            let doc = json!({
                "@context": ctx(),
                "@id": format!("synthesist:claim-bulk-{:04}", i),
                "@type": "synthesist:Task",
                "prov:generatedAtTime": "2026-05-01T00:00:00.000Z",
                "prov:wasAttributedTo": "asserter:user:local:agd",
                "synthesist:summary": format!("Bulk task {}", i),
            });
            writer.append("user:local:agd", &doc).unwrap();
        }

        for id in ["snap-1", "snap-2", "snap-3"] {
            let doc = json!({
                "@context": ctx(),
                "@id": format!("synthesist:claim-{}", id),
                "@type": "synthesist:Task",
                "prov:generatedAtTime": "2026-05-01T00:00:00.000Z",
                "prov:wasAttributedTo": "asserter:user:local:agd",
                "synthesist:summary": format!("Snap claim {}", id),
            });
            writer.append("user:local:agd", &doc).unwrap();
        }
        let spec_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:spec-perf",
            "@type": "synthesist:Spec",
            "prov:generatedAtTime": "2026-05-05T12:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Perf spec",
            "synthesist:agreeSnapshot": ["synthesist:claim-snap-1", "synthesist:claim-snap-2", "synthesist:claim-snap-3"],
        });
        writer.append("user:local:agd", &spec_doc).unwrap();

        let gamma = gamma_for(tmp.path());
        let overlay = PlanAtRiskOverlay;
        let start = Instant::now();
        let hits = overlay.run(&gamma).unwrap();
        let elapsed_ms = start.elapsed().as_millis();

        assert!(
            hits.is_empty(),
            "expected no hits in perf fixture, got {:?}",
            hits
        );
        assert!(
            elapsed_ms < 50,
            "overlay latency {}ms exceeded 50ms budget (304-claim index)",
            elapsed_ms
        );
    }

    // ------------------------------------------------------------------
    // Supersession that predates the AGREE timestamp must NOT trigger.
    // ------------------------------------------------------------------
    #[test]
    fn no_hit_when_supersession_predates_agree() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        let orig = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-old",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-04-01T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Original old claim",
        });
        writer.append("user:local:agd", &orig).unwrap();

        let superseder = json!({
            "@context": ctx(),
            "@id": "synthesist:claim-old-v2",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-04-15T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:supersedes": "synthesist:claim-old",
        });
        writer.append("user:local:agd", &superseder).unwrap();

        let spec_doc = json!({
            "@context": ctx(),
            "@id": "synthesist:spec-early-super",
            "@type": "synthesist:Spec",
            "prov:generatedAtTime": "2026-05-01T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:summary": "Spec with early supersession",
            "synthesist:agreeSnapshot": ["synthesist:claim-old"],
        });
        writer.append("user:local:agd", &spec_doc).unwrap();

        let gamma = gamma_for(tmp.path());
        let overlay = PlanAtRiskOverlay;
        let hits = overlay.run(&gamma).unwrap();

        assert!(
            hits.is_empty(),
            "supersession before AGREE should not be at-risk, got {:?}",
            hits
        );
    }

    // ------------------------------------------------------------------
    // Fixture helpers for the plan-field tests below.
    // ------------------------------------------------------------------

    /// A Task claim for `k/s` with the given id, time and extra props.
    fn task(id: &str, at: &str, supersedes: Option<&str>, extra: serde_json::Value) -> Value {
        let mut doc = json!({
            "@context": ctx(),
            "@id": format!("synthesist:{id}"),
            "@type": "synthesist:Task",
            "prov:generatedAtTime": at,
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:tree": "k",
            "synthesist:spec": "s",
            "synthesist:id": "t1",
            "synthesist:summary": "do the thing",
            "synthesist:status": "pending",
            "synthesist:dependsOn": ["t0"],
            "synthesist:files": ["a.rs"],
        });
        if let Some(prior) = supersedes {
            doc["synthesist:supersedes"] = json!(format!("synthesist:{prior}"));
        }
        for (k, v) in extra.as_object().unwrap() {
            doc[k.as_str()] = v.clone();
        }
        doc
    }

    /// A Spec claim for `k/s` pinning `snapshot`.
    fn spec(id: &str, at: &str, supersedes: Option<&str>, snapshot: &[&str]) -> Value {
        let members: Vec<String> = snapshot.iter().map(|m| format!("synthesist:{m}")).collect();
        let mut doc = json!({
            "@context": ctx(),
            "@id": format!("synthesist:{id}"),
            "@type": "synthesist:Spec",
            "prov:generatedAtTime": at,
            "prov:wasAttributedTo": "asserter:user:local:agd",
            "synthesist:tree": "k",
            "synthesist:id": "s",
            "synthesist:agreeSnapshot": members,
        });
        if let Some(prior) = supersedes {
            doc["synthesist:supersedes"] = json!(format!("synthesist:{prior}"));
        }
        doc
    }

    fn hits_for(docs: &[Value]) -> Vec<OverlayResult> {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        for doc in docs {
            writer.append("user:local:agd", doc).unwrap();
        }
        PlanAtRiskOverlay.run(&gamma_for(tmp.path())).unwrap()
    }

    const T0: &str = "2026-05-01T00:00:00.000Z";
    const AGREED: &str = "2026-05-05T00:00:00.000Z";
    const LATER: &str = "2026-05-10T00:00:00.000Z";
    const LATEST: &str = "2026-05-11T00:00:00.000Z";

    // ------------------------------------------------------------------
    // Ordinary progress (status, owner, reasons) is not a plan change.
    // ------------------------------------------------------------------
    #[test]
    fn no_hit_for_status_and_owner_supersessions() {
        let hits = hits_for(&[
            task("a1", T0, None, json!({})),
            spec("sp", AGREED, None, &["a1"]),
            task(
                "a2",
                LATER,
                Some("a1"),
                json!({"synthesist:status": "in_progress", "synthesist:owner": "s1"}),
            ),
            task(
                "a3",
                LATEST,
                Some("a2"),
                json!({"synthesist:status": "done", "synthesist:owner": "s1",
                       "synthesist:verifySkipped": true, "synthesist:resetReason": "x"}),
            ),
        ]);
        assert!(hits.is_empty(), "{hits:?}");
    }

    // ------------------------------------------------------------------
    // Each plan field, changed on its own, gives exactly one hit naming
    // that field.
    // ------------------------------------------------------------------
    #[test]
    fn one_hit_per_changed_plan_field() {
        let cases: [(&str, serde_json::Value); 6] = [
            ("summary", json!({"synthesist:summary": "do another thing"})),
            (
                "description",
                json!({"synthesist:description": "now with detail"}),
            ),
            ("depends_on", json!({"synthesist:dependsOn": ["t0", "t9"]})),
            ("files", json!({"synthesist:files": []})),
            ("gate", json!({"synthesist:gate": "human"})),
            (
                "acceptance",
                json!({"synthesist:acceptance": [{"criterion": "c", "verify_cmd": "true"}]}),
            ),
        ];
        for (field, change) in cases {
            let hits = hits_for(&[
                task("a1", T0, None, json!({})),
                spec("sp", AGREED, None, &["a1"]),
                // A status change first, then the plan change on top.
                task(
                    "a2",
                    LATER,
                    Some("a1"),
                    json!({"synthesist:status": "in_progress"}),
                ),
                task("a3", LATEST, Some("a2"), change),
            ]);
            assert_eq!(hits.len(), 1, "{field}: {hits:?}");
            let detail = &hits[0].detail;
            assert_eq!(detail["reason"], "changed", "{field}");
            assert_eq!(detail["changed_fields"], json!([field]));
            assert_eq!(detail["task_id"], "t1");
            assert_eq!(detail["spec_id"], "s");
            assert!(hits[0].object.ends_with("a3"), "{}", hits[0].object);
            assert!(detail["old_claim"].as_str().unwrap().ends_with("a1"));
        }
    }

    #[test]
    fn cancelled_pinned_task_is_one_hit() {
        let hits = hits_for(&[
            task("a1", T0, None, json!({})),
            spec("sp", AGREED, None, &["a1"]),
            task(
                "a2",
                LATER,
                Some("a1"),
                json!({"synthesist:status": "cancelled"}),
            ),
        ]);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].detail["reason"], "cancelled");
    }

    // ------------------------------------------------------------------
    // A task created after agreement is a hit; one that existed before
    // agreement but was left out of the snapshot is not, and neither is
    // an added task that was cancelled again.
    // ------------------------------------------------------------------
    #[test]
    fn task_added_after_agreement_is_one_hit() {
        let other = |id: &str, at: &str, sup: Option<&str>, status: &str, task_id: &str| {
            task(
                id,
                at,
                sup,
                json!({"synthesist:id": task_id, "synthesist:status": status}),
            )
        };
        let hits = hits_for(&[
            task("a1", T0, None, json!({})),
            other("unpinned", T0, None, "pending", "t2"),
            spec("sp", AGREED, None, &["a1"]),
            other("b1", LATER, None, "pending", "t3"),
            other("b2", LATEST, Some("b1"), "in_progress", "t3"),
            other("c1", LATER, None, "pending", "t4"),
            other("c2", LATEST, Some("c1"), "cancelled", "t4"),
        ]);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].detail["reason"], "added");
        assert_eq!(hits[0].detail["task_id"], "t3");
        assert!(hits[0].object.ends_with("b2"));
    }

    // ------------------------------------------------------------------
    // Only the live spec head is evaluated, and updating the spec
    // without touching the snapshot does not move the agreement time.
    // ------------------------------------------------------------------
    #[test]
    fn superseded_spec_versions_do_not_repeat_hits() {
        let hits = hits_for(&[
            task("a1", T0, None, json!({})),
            spec("sp1", AGREED, None, &["a1"]),
            task(
                "a2",
                LATER,
                Some("a1"),
                json!({"synthesist:summary": "changed"}),
            ),
            // Two later spec updates that keep the snapshot.
            spec("sp2", LATEST, Some("sp1"), &["a1"]),
            spec("sp3", "2026-05-12T00:00:00.000Z", Some("sp2"), &["a1"]),
        ]);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].subject.ends_with("sp3"), "{}", hits[0].subject);
    }

    // ------------------------------------------------------------------
    // Re-pinning after a replan makes the new claims the baseline.
    // ------------------------------------------------------------------
    #[test]
    fn repinning_the_changed_plan_clears_the_hit() {
        let hits = hits_for(&[
            task("a1", T0, None, json!({})),
            spec("sp1", AGREED, None, &["a1"]),
            task(
                "a2",
                LATER,
                Some("a1"),
                json!({"synthesist:summary": "changed"}),
            ),
            spec("sp2", LATEST, Some("sp1"), &["a2"]),
            task(
                "a3",
                "2026-05-12T00:00:00.000Z",
                Some("a2"),
                json!({"synthesist:summary": "changed", "synthesist:status": "done"}),
            ),
        ]);
        assert!(hits.is_empty(), "{hits:?}");
    }
}

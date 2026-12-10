//! `synthesist check` warnings for history the current rules would
//! refuse.
//!
//! The lifecycle rules (`crate::task_rules`, `crate::parents`) judge new
//! writes only, so an estate written before them keeps working: reads
//! never fail on it. These checks make the leftovers visible instead.
//! Everything here is a warning; none of it fails `check`.
//!
//! - `illegal_transition`: a task was moved between two statuses by a
//!   step no command accepts now (for example pending -> done).
//! - `done_with_unmet_dependencies`: a done task depends on a task that
//!   is not done.
//! - `dependency_cycle`: tasks of a spec depend on each other in a loop.
//! - `duplicate_head`: a tree name or spec path has several live heads.
//! - `unstarted_session`: a session wrote claims without ever being
//!   started.
//! - `dangling_link`: an outcome's linked spec or a campaign entry's
//!   blocker does not exist.
//! - `orphan_tree` / `orphan_spec`: live claims name a tree with no Tree
//!   claim, or a spec with no Spec claim.
//! - `abandoned_task`: in-progress tasks owned by a session that is not
//!   open.
//! - `cancelled_dependency`: an open task depends on a cancelled task.
//! - `unowned_task`: an in-progress task has no owner.
//! - `acceptance_not_a_command`: an open task has a verify command that
//!   does not start with a command found on this machine.
//!
//! Every warning is annotated with what to do about it
//! (`crate::upgrade_guide`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use serde_json::{Value, json};

use crate::integrity::{doc_id, v3_to_v2_props};
use crate::store::{SynthStore, bare_props, short_claim_id};
use crate::task_rules;
use crate::wire_format as wf;

/// Append every history warning for `store` to `issues`.
pub fn check_history(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    illegal_transitions(store, issues)?;
    done_with_unmet_dependencies(store, issues)?;
    blocking(store, issues)?;
    unowned_tasks(store, issues)?;
    unrunnable_acceptance(store, issues)?;
    unstarted_sessions(store, issues)?;
    for (kind, path, target) in crate::link_rules::dangling(store)? {
        let field = if kind == "outcome" {
            "linked_spec"
        } else {
            "blocked_by"
        };
        issues.push(json!({
            "level": "warn",
            "kind": "dangling_link",
            "claim_type": kind,
            "message": format!(
                "{kind} for {path} names {target} in {field}, but no such spec exists"
            ),
        }));
    }
    crate::upgrade_guide::annotate(issues);
    Ok(())
}

/// The warnings that block work until someone acts, annotated. These
/// read live heads only, so `synthesist status` can afford them.
pub fn needs_attention(store: &SynthStore) -> Result<Vec<Value>> {
    let mut issues = Vec::new();
    blocking(store, &mut issues)?;
    crate::upgrade_guide::annotate(&mut issues);
    Ok(issues)
}

/// Flag open tasks that can never be claimed as they stand, because a
/// dependency was cancelled. (A dependency that does not exist is
/// already an error, `dangling_depends_on`.)
fn cancelled_dependencies(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let tasks = crate::cmd_init::live_task_props(store)?;
    let status: HashMap<(&str, &str, &str), &str> = tasks
        .iter()
        .map(|t| {
            (
                (str_of(t, "tree"), str_of(t, "spec"), str_of(t, "id")),
                str_of(t, "status"),
            )
        })
        .collect();
    let mut found: Vec<(String, Value)> = Vec::new();
    for task in &tasks {
        if matches!(str_of(task, "status"), "done" | "cancelled" | "in_progress") {
            continue;
        }
        let (tree, spec, id) = (
            str_of(task, "tree"),
            str_of(task, "spec"),
            str_of(task, "id"),
        );
        let deps: Vec<&str> = task
            .get("depends_on")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
            .collect();
        let cancelled: Vec<&str> = deps
            .iter()
            .copied()
            .filter(|d| status.get(&(tree, spec, *d)) == Some(&"cancelled"))
            .collect();
        if cancelled.is_empty() {
            continue;
        }
        let kept: Vec<&str> = deps
            .iter()
            .copied()
            .filter(|d| !cancelled.contains(d))
            .collect();
        let path = format!("{tree}/{spec}/{id}");
        found.push((
            path.clone(),
            json!({
                "level": "warn",
                "kind": "cancelled_dependency",
                "claim_type": "task",
                "message": format!(
                    "task {path} depends on cancelled task(s) {} and cannot be claimed; in \
                     PLAN or REPLAN, drop them with `synthesist task update {tree}/{spec} {id} \
                     --depends-on={}`, or point it at their replacement",
                    cancelled.join(", "),
                    kept.join(",")
                ),
            }),
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    issues.extend(found.into_iter().map(|(_, issue)| issue));
    Ok(())
}

/// Flag in-progress tasks with no owner. Releases before the ownership
/// rule did not always record one, so any session may complete them.
fn unowned_tasks(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let mut found: Vec<String> = Vec::new();
    for (_, doc) in store.live_docs(&wf::type_iri("task"))? {
        let task = Value::Object(bare_props(&doc));
        if str_of(&task, "status") == "in_progress" && str_of(&task, "owner").is_empty() {
            found.push(format!(
                "{}/{}/{}",
                str_of(&task, "tree"),
                str_of(&task, "spec"),
                str_of(&task, "id")
            ));
        }
    }
    found.sort();
    for path in found {
        let (tree_spec, id) = path.rsplit_once('/').unwrap_or((&path, ""));
        issues.push(json!({
            "level": "warn",
            "kind": "unowned_task",
            "claim_type": "task",
            "message": format!(
                "task {path} is in_progress with no owner; any session in EXECUTE can \
                 complete it. To give it an owner first, run `synthesist task reset \
                 {tree_spec} {id}`, then claim it"
            ),
        }));
    }
    Ok(())
}

/// Flag open tasks with an acceptance criterion whose verify command
/// does not start with anything `sh` could run on this machine.
/// Criteria written under 3.0.x never ran, and some are descriptions.
fn unrunnable_acceptance(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let mut found: Vec<(String, Value)> = Vec::new();
    for (_, doc) in store.live_docs(&wf::type_iri("task"))? {
        let task = Value::Object(bare_props(&doc));
        if matches!(str_of(&task, "status"), "done" | "cancelled") {
            continue;
        }
        let criteria = match task.get("acceptance") {
            Some(Value::Array(items)) => items.clone(),
            Some(one @ Value::Object(_)) => vec![one.clone()],
            _ => continue,
        };
        let bad: Vec<String> = criteria
            .iter()
            .enumerate()
            .filter(|(_, c)| !crate::acceptance::starts_with_a_command(str_of(c, "verify_cmd")))
            .map(|(i, _)| (i + 1).to_string())
            .collect();
        if bad.is_empty() {
            continue;
        }
        let (tree, spec, id) = (
            str_of(&task, "tree"),
            str_of(&task, "spec"),
            str_of(&task, "id"),
        );
        let path = format!("{tree}/{spec}/{id}");
        found.push((
            path.clone(),
            json!({
                "level": "warn",
                "kind": "acceptance_not_a_command",
                "claim_type": "task",
                "claim_count": bad.len(),
                "message": format!(
                    "task {path}: acceptance criterion {} of {} does not start with a command \
                     found on this machine; `task done` runs it with sh and would fail. See \
                     them with `synthesist task show {tree}/{spec} {id}`",
                    bad.join(", "),
                    criteria.len()
                ),
            }),
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    issues.extend(found.into_iter().map(|(_, issue)| issue));
    Ok(())
}

fn blocking(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    abandoned_tasks(store, issues)?;
    cancelled_dependencies(store, issues)?;
    dependency_cycles(store, issues)?;
    orphans(store, issues)?;
    duplicate_heads(store, issues)
}

/// Flag in-progress tasks whose owning session is closed or was never
/// started: nobody is working on them and nobody else may, until they
/// are released. One warning per owning session.
fn abandoned_tasks(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let mut by_owner: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (_, doc) in store.live_docs(&wf::type_iri("task"))? {
        let task = Value::Object(bare_props(&doc));
        let owner = str_of(&task, "owner");
        if str_of(&task, "status") != "in_progress" || owner.is_empty() {
            continue;
        }
        by_owner.entry(owner.to_string()).or_default().push(format!(
            "{}/{}/{}",
            str_of(&task, "tree"),
            str_of(&task, "spec"),
            str_of(&task, "id")
        ));
    }
    if by_owner.is_empty() {
        return Ok(());
    }
    // Read the open sessions once, not once per owner.
    let mut open: BTreeSet<String> = BTreeSet::new();
    for opener in store.live_session_openers()? {
        if let Some(doc) = store.doc(&opener)? {
            open.insert(str_of(&Value::Object(bare_props(&doc)), "id").to_string());
        }
    }
    for (owner, mut tasks) in by_owner {
        if open.contains(&owner) {
            continue;
        }
        tasks.sort();
        issues.push(json!({
            "level": "warn",
            "kind": "abandoned_task",
            "claim_type": "task",
            "claim_count": tasks.len(),
            "message": format!(
                "{} in_progress task(s) belong to session {owner}, which is not open: {}; \
                 release them with `synthesist --force task reset --owned-by {owner}`",
                tasks.len(),
                tasks.join(", ")
            ),
        }));
    }
    Ok(())
}

fn str_of<'a>(props: &'a Value, key: &str) -> &'a str {
    props.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// Walk every Task claim that supersedes another Task claim and flag
/// the status steps the transition table does not contain.
fn illegal_transitions(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let task_type = wf::type_iri("task");
    let tasks: Vec<Value> = store
        .iter_claims()?
        .filter(|doc| doc.get("@type").and_then(|v| v.as_str()) == Some(task_type.as_str()))
        .collect();
    let by_id: HashMap<String, Value> = tasks
        .iter()
        .map(|doc| (doc_id(doc), v3_to_v2_props(doc)))
        .collect();

    let mut found: Vec<(String, Value)> = Vec::new();
    for doc in &tasks {
        let Some(prior_iri) = doc.get(wf::SUPERSEDES_PRED).and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(prior) = by_id.get(&short_claim_id(prior_iri)) else {
            continue;
        };
        let props = v3_to_v2_props(doc);
        let (old, new) = (str_of(prior, "status"), str_of(&props, "status"));
        // `task separate` moves a head to a new id and changes nothing
        // else; that is not a step in the task's life.
        let renumbered = str_of(prior, "id") != str_of(&props, "id") && old == new;
        if renumbered || task_rules::step_is_legal(old, new) {
            continue;
        }
        let path = format!(
            "{}/{}/{}",
            str_of(&props, "tree"),
            str_of(&props, "spec"),
            str_of(&props, "id")
        );
        let (old, new) = (
            task_rules::effective_status(old),
            task_rules::effective_status(new),
        );
        let message = if old == new {
            format!("task {path} was rewritten while {old}; the current rules treat {old} as final")
        } else {
            format!(
                "task {path} went from {old} to {new}; no command accepts that step under the current rules"
            )
        };
        found.push((
            format!("{path} {}", doc_id(doc)),
            json!({
                "level": "warn",
                "kind": "illegal_transition",
                "claim_id": doc_id(doc),
                "claim_type": "task",
                "message": message,
            }),
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    issues.extend(found.into_iter().map(|(_, issue)| issue));
    Ok(())
}

/// Flag live done tasks with a live dependency that is not done. A
/// dependency that does not exist at all is already an error
/// (`dangling_depends_on`).
fn done_with_unmet_dependencies(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let tasks = crate::cmd_init::live_task_props(store)?;
    let status: HashMap<(&str, &str, &str), &str> = tasks
        .iter()
        .map(|t| {
            (
                (str_of(t, "tree"), str_of(t, "spec"), str_of(t, "id")),
                str_of(t, "status"),
            )
        })
        .collect();
    let mut found: Vec<(String, Value)> = Vec::new();
    for task in tasks.iter().filter(|t| str_of(t, "status") == "done") {
        let (tree, spec, id) = (
            str_of(task, "tree"),
            str_of(task, "spec"),
            str_of(task, "id"),
        );
        let unmet: Vec<String> = task
            .get("depends_on")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
            .filter_map(|d| match status.get(&(tree, spec, d)) {
                Some(s) if *s != "done" => {
                    Some(format!("{d} is {}", task_rules::effective_status(s)))
                }
                _ => None,
            })
            .collect();
        if unmet.is_empty() {
            continue;
        }
        let path = format!("{tree}/{spec}/{id}");
        found.push((
            path.clone(),
            json!({
                "level": "warn",
                "kind": "done_with_unmet_dependencies",
                "claim_type": "task",
                "message": format!("task {path} is done but depends on: {}", unmet.join(", ")),
            }),
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    issues.extend(found.into_iter().map(|(_, issue)| issue));
    Ok(())
}

/// Flag dependency loops among a spec's live tasks. No task in a loop
/// can ever be claimed.
fn dependency_cycles(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let tasks = crate::cmd_init::live_task_props(store)?;
    let mut by_spec: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
    // A loop blocks nothing once its tasks are finished or cancelled.
    for task in tasks
        .iter()
        .filter(|t| !matches!(str_of(t, "status"), "done" | "cancelled"))
    {
        by_spec
            .entry((str_of(task, "tree").into(), str_of(task, "spec").into()))
            .or_default()
            .push(task);
    }
    for ((tree, spec), members) in by_spec {
        let graph = crate::dep_rules::graph_of(members);
        for cycle in crate::dep_rules::cycles(&graph) {
            issues.push(json!({
                "level": "warn",
                "kind": "dependency_cycle",
                "claim_type": "task",
                "message": format!(
                    "tasks in {tree}/{spec} depend on each other in a cycle: {}; none of them \
                     can be claimed until `synthesist task update {tree}/{spec} <id> \
                     --depends-on <ids>` breaks it",
                    cycle.join(" -> ")
                ),
            }));
        }
    }
    Ok(())
}

/// Flag trees and specs that live claims refer to but that have no
/// claim of their own. One warning per missing parent, with a count of
/// the claims under it.
fn orphans(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let names = |type_name: &str, key: &str, with_tree: bool| -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for (_, doc) in store.live_docs(&wf::type_iri(type_name))? {
            let props = bare_props(&doc);
            let name = props.get(key).and_then(|v| v.as_str()).unwrap_or("");
            let tree = props.get("tree").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            out.insert(if with_tree {
                format!("{tree}/{name}")
            } else {
                name.to_string()
            });
        }
        Ok(out)
    };
    // A closed tree still exists; only a tree with no claim is missing.
    let trees = names("tree", "name", false)?;
    let specs = names("spec", "id", true)?;

    let mut missing_trees: BTreeMap<String, usize> = BTreeMap::new();
    let mut missing_specs: BTreeMap<String, usize> = BTreeMap::new();
    for type_name in ["spec", "task", "discovery", "outcome", "campaign"] {
        for (_, doc) in store.live_docs(&wf::type_iri(type_name))? {
            let props = bare_props(&doc);
            let tree = props.get("tree").and_then(|v| v.as_str()).unwrap_or("");
            if tree.is_empty() {
                continue;
            }
            if !trees.contains(tree) {
                *missing_trees.entry(tree.to_string()).or_default() += 1;
                continue;
            }
            // A backlog campaign entry may name a spec not yet written.
            let needs_spec = match type_name {
                "spec" => false,
                "campaign" => props.get("kind").and_then(|v| v.as_str()) != Some("backlog"),
                _ => true,
            };
            let spec = props.get("spec").and_then(|v| v.as_str()).unwrap_or("");
            let path = format!("{tree}/{spec}");
            if needs_spec && !spec.is_empty() && !specs.contains(&path) {
                *missing_specs.entry(path).or_default() += 1;
            }
        }
    }
    for (tree, count) in missing_trees {
        issues.push(json!({
            "level": "warn",
            "kind": "orphan_tree",
            "claim_count": count,
            "message": format!(
                "tree {tree} has no Tree claim but {count} live claim(s) are filed under it; \
                 create it with `synthesist tree add {tree} --description <text>`"
            ),
        }));
    }
    for (path, count) in missing_specs {
        issues.push(json!({
            "level": "warn",
            "kind": "orphan_spec",
            "claim_count": count,
            "message": format!(
                "spec {path} has no Spec claim but {count} live claim(s) are filed under it; \
                 create it with `synthesist spec add {path} --goal <text>`"
            ),
        }));
    }
    Ok(())
}

/// Flag tree names and spec paths with more than one live head. The
/// `add` commands refuse a second one, but two writers adding the same
/// name in separate logs cannot be stopped at write time.
fn duplicate_heads(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let mut task_heads: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for (_, doc) in store.live_docs(&wf::type_iri("task"))? {
        let props = Value::Object(bare_props(&doc));
        let key = (
            str_of(&props, "tree").to_string(),
            str_of(&props, "spec").to_string(),
            str_of(&props, "id").to_string(),
        );
        if !key.2.is_empty() {
            *task_heads.entry(key).or_default() += 1;
        }
    }
    for ((tree, spec, id), count) in task_heads.into_iter().filter(|(_, n)| *n > 1) {
        issues.push(json!({
            "level": "warn",
            "kind": "duplicate_head",
            "claim_type": "task",
            "claim_count": count,
            "message": format!(
                "task {tree}/{spec}/{id} has {count} live heads; it was added more than once, \
                 and commands reach only one of them. Give each its own id, in PLAN or \
                 REPLAN, with `synthesist task separate {tree}/{spec} {id}`"
            ),
        }));
    }
    for (type_name, noun) in [("tree", "tree"), ("spec", "spec")] {
        let mut heads: BTreeMap<String, usize> = BTreeMap::new();
        let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, doc) in store.live_docs(&wf::type_iri(type_name))? {
            let props = bare_props(&doc);
            let text = |key: &str| props.get(key).and_then(|v| v.as_str()).unwrap_or("");
            // A closed head of a tree is a duplicate that was dealt
            // with; only open heads count.
            if type_name == "tree" && text("status") == "closed" {
                continue;
            }
            let path = if type_name == "tree" {
                text("name").to_string()
            } else {
                format!("{}/{}", text("tree"), text("id"))
            };
            ids.entry(path.clone())
                .or_default()
                .push(short_claim_id(&id));
            *heads.entry(path).or_default() += 1;
        }
        for (path, count) in heads.into_iter().filter(|(_, n)| *n > 1) {
            let exit = if type_name == "tree" {
                let extra = &ids[&path][1..];
                format!(
                    "close the extra head(s) with {}",
                    extra
                        .iter()
                        .map(|id| format!("`synthesist tree close {path} --start-id {id}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                format!(
                    "collapse them with `synthesist spec update {path}`, which keeps the \
                     newest head's fields"
                )
            };
            issues.push(json!({
                "level": "warn",
                "kind": "duplicate_head",
                "claim_type": type_name,
                "claim_count": count,
                "message": format!(
                    "{noun} {path} has {count} live heads; it was added more than once. \
                     Reads show one of them; {exit}"
                ),
            }));
        }
    }
    Ok(())
}

/// Flag sessions that wrote claims but have no Session claim. A session
/// asserter is `user:local:<user>:<session>`; asserters of any other
/// shape (migrated estates, imports) are not sessions and are skipped.
fn unstarted_sessions(store: &SynthStore, issues: &mut Vec<Value>) -> Result<()> {
    let session_type = wf::type_iri("session");
    let mut started: BTreeSet<String> = BTreeSet::new();
    let mut wrote: BTreeMap<String, usize> = BTreeMap::new();
    for doc in store.iter_claims()? {
        let asserter = crate::session_rules::asserter_of(&doc).to_string();
        if doc.get("@type").and_then(|v| v.as_str()) == Some(session_type.as_str()) {
            started.insert(asserter);
        } else {
            *wrote.entry(asserter).or_default() += 1;
        }
    }
    for (asserter, count) in wrote {
        if started.contains(&asserter) {
            continue;
        }
        let Some(session) = asserter
            .strip_prefix("user:local:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(_, session)| session)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        issues.push(json!({
            "level": "warn",
            "kind": "unstarted_session",
            "claim_count": count,
            "message": format!(
                "session {session} ({asserter}) wrote {count} claim(s) but was never started; \
                 new writes from it are refused until `synthesist session start {session}`"
            ),
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claim_type::ClaimType;
    use tempfile::tempdir;

    fn store() -> (tempfile::TempDir, SynthStore) {
        let dir = tempdir().unwrap();
        let store = SynthStore::init_at(&dir.path().join("claims"))
            .unwrap()
            .with_asserter("user:local:test:s1");
        let mut store = store;
        store
            .append(ClaimType::Session, json!({"id": "s1"}), None)
            .unwrap();
        (dir, store)
    }

    #[test]
    fn in_progress_tasks_of_a_session_that_is_not_open_are_abandoned() {
        let (_dir, mut store) = store();
        let owned = |id: &str, status: &str, owner: &str| {
            json!({"tree": "k", "spec": "s", "id": id, "summary": "x",
                   "status": status, "depends_on": [], "owner": owner})
        };
        for props in [
            owned("t1", "in_progress", "gone"),
            owned("t2", "in_progress", "gone"),
            owned("t3", "in_progress", "s1"),
            owned("t4", "pending", "gone"),
        ] {
            store.append(ClaimType::Task, props, None).unwrap();
        }
        let issues = needs_attention(&store).unwrap();
        let abandoned: Vec<&Value> = issues
            .iter()
            .filter(|i| i["kind"] == "abandoned_task")
            .collect();
        assert_eq!(abandoned.len(), 1, "{issues:?}");
        assert_eq!(
            abandoned[0]["message"],
            "2 in_progress task(s) belong to session gone, which is not open: k/s/t1, k/s/t2; \
             release them with `synthesist --force task reset --owned-by gone`"
        );
        assert_eq!(abandoned[0]["needs_action"], true);
    }

    #[test]
    fn open_task_with_a_cancelled_dependency_is_flagged_with_the_fix() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending", "cancelled"], &[]);
        chain(&mut store, "t2", &["pending", "in_progress", "done"], &[]);
        chain(&mut store, "t3", &["pending"], &["t1", "t2"]);
        chain(&mut store, "t4", &["pending"], &["t1"]);
        // A finished task is not blocked by anything.
        chain(
            &mut store,
            "t5",
            &["pending", "in_progress", "done"],
            &["t1"],
        );
        let issues: Vec<Value> = needs_attention(&store)
            .unwrap()
            .into_iter()
            .filter(|i| i["kind"] == "cancelled_dependency")
            .collect();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(
            issues[0]["message"],
            "task k/s/t3 depends on cancelled task(s) t1 and cannot be claimed; in PLAN or \
             REPLAN, drop them with `synthesist task update k/s t3 --depends-on=t2`, or point \
             it at their replacement"
        );
        assert!(
            issues[1]["message"]
                .as_str()
                .unwrap()
                .contains("`synthesist task update k/s t4 --depends-on=`")
        );
        assert_eq!(issues[0]["needs_action"], true);
    }

    #[test]
    fn unowned_in_progress_and_prose_acceptance_are_reported_without_blocking() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending", "in_progress"], &[]);
        let with = |id: &str, status: &str, cmds: &[&str]| {
            let acceptance: Vec<Value> = cmds
                .iter()
                .map(|c| json!({"criterion": "c", "verify_cmd": c}))
                .collect();
            json!({"tree": "k", "spec": "s", "id": id, "summary": "x", "status": status,
                   "depends_on": [], "owner": "s1", "acceptance": acceptance})
        };
        for props in [
            with(
                "t2",
                "pending",
                &["true", "unit tests cover the new path", "FOO=1 test -f x"],
            ),
            with("t3", "pending", &["cd sub && make check", "./run.sh"]),
            with("t4", "done", &["manual: ask the team"]),
        ] {
            store.append(ClaimType::Task, props, None).unwrap();
        }
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        let of =
            |kind: &str| -> Vec<&Value> { issues.iter().filter(|i| i["kind"] == kind).collect() };
        let unowned = of("unowned_task");
        assert_eq!(unowned.len(), 1, "{issues:?}");
        assert!(
            unowned[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("task k/s/t1 is in_progress with no owner")
        );
        assert_eq!(unowned[0]["needs_action"], false);
        let prose = of("acceptance_not_a_command");
        assert_eq!(prose.len(), 1, "{issues:?}");
        assert!(
            prose[0]["message"].as_str().unwrap().starts_with(
                "task k/s/t2: acceptance criterion 2 of 3 does not start with a command"
            )
        );
        // Neither is in what `status` shows as blocking.
        assert!(needs_attention(&store).unwrap().is_empty());
    }

    fn task(id: &str, status: &str, deps: &[&str]) -> Value {
        json!({"tree": "k", "spec": "s", "id": id, "summary": "x",
               "status": status, "depends_on": deps})
    }

    /// Append a chain of Task claims for `id`, one per status.
    fn chain(store: &mut SynthStore, id: &str, statuses: &[&str], deps: &[&str]) {
        let mut prior = None;
        for status in statuses {
            prior = Some(
                store
                    .append(ClaimType::Task, task(id, status, deps), prior)
                    .unwrap(),
            );
        }
    }

    fn parents(store: &mut SynthStore) {
        store
            .append(
                ClaimType::Tree,
                json!({"name": "k", "description": "d"}),
                None,
            )
            .unwrap();
        store
            .append(
                ClaimType::Spec,
                json!({"tree": "k", "id": "s", "goal": "g", "status": "active", "topics": ["s"]}),
                None,
            )
            .unwrap();
    }

    fn kinds(issues: &[Value]) -> Vec<&str> {
        issues.iter().map(|i| i["kind"].as_str().unwrap()).collect()
    }

    #[test]
    fn clean_history_has_no_warnings() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending", "in_progress", "done"], &[]);
        chain(
            &mut store,
            "t2",
            &[
                "pending",
                "in_progress",
                "blocked",
                "pending",
                "in_progress",
                "in_progress",
                "done",
            ],
            &["t1"],
        );
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn flags_each_illegal_step_once() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending", "done"], &[]);
        chain(
            &mut store,
            "t2",
            &["pending", "in_progress", "done", "cancelled"],
            &[],
        );
        chain(
            &mut store,
            "t3",
            &["pending", "in_progress", "done", "done"],
            &[],
        );
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert_eq!(kinds(&issues), ["illegal_transition"; 3], "{issues:?}");
        assert!(issues.iter().all(|i| i["level"] == "warn"));
        let messages: Vec<&str> = issues
            .iter()
            .map(|i| i["message"].as_str().unwrap())
            .collect();
        assert!(messages[0].contains("task k/s/t1 went from pending to done"));
        assert!(messages[1].contains("task k/s/t2 went from done to cancelled"));
        assert!(messages[2].contains("task k/s/t3 was rewritten while done"));
    }

    #[test]
    fn flags_done_task_with_unmet_dependency() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending"], &[]);
        chain(
            &mut store,
            "t2",
            &["pending", "in_progress", "done"],
            &["t1"],
        );
        chain(&mut store, "t3", &["pending", "in_progress"], &["t1"]);
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        // t3 is in progress with no owner, which is reported separately.
        assert_eq!(
            kinds(&issues),
            ["done_with_unmet_dependencies", "unowned_task"],
            "{issues:?}"
        );
        assert_eq!(
            issues[0]["message"],
            "task k/s/t2 is done but depends on: t1 is pending"
        );
    }

    #[test]
    fn flags_duplicate_tree_and_spec_heads() {
        let (_dir, mut store) = store();
        parents(&mut store);
        store
            .append(
                ClaimType::Tree,
                json!({"name": "k", "description": "again"}),
                None,
            )
            .unwrap();
        store
            .append(
                ClaimType::Spec,
                json!({"tree": "k", "id": "s", "goal": "again", "status": "active",
                       "topics": ["s"]}),
                None,
            )
            .unwrap();
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert_eq!(kinds(&issues), ["duplicate_head"; 2], "{issues:?}");
        assert!(
            issues[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("tree k has 2 live heads")
        );
        assert!(
            issues[1]["message"]
                .as_str()
                .unwrap()
                .starts_with("spec k/s has 2 live heads")
        );
    }

    #[test]
    fn flags_sessions_that_wrote_without_starting() {
        let (dir, mut store) = store();
        parents(&mut store);
        drop(store);
        let mut ghost = SynthStore::open_at(&dir.path().join("claims"))
            .unwrap()
            .with_asserter("user:local:test:ghost");
        chain(&mut ghost, "t1", &["pending", "in_progress"], &[]);
        // Not a session asserter: no session segment.
        let mut base = SynthStore::open_at(&dir.path().join("claims"))
            .unwrap()
            .with_asserter("user:local:test");
        chain(&mut base, "t2", &["pending"], &[]);

        let mut issues = Vec::new();
        check_history(&base, &mut issues).unwrap();
        issues.retain(|i| i["kind"] != "unowned_task");
        assert_eq!(kinds(&issues), ["unstarted_session"], "{issues:?}");
        assert_eq!(issues[0]["claim_count"], 2);
        assert!(
            issues[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("session ghost (user:local:test:ghost) wrote 2 claim(s)")
        );
    }

    #[test]
    fn flags_links_to_specs_that_do_not_exist() {
        let (_dir, mut store) = store();
        parents(&mut store);
        store
            .append(
                ClaimType::Outcome,
                json!({"tree": "k", "spec": "s", "status": "superseded_by",
                       "linked_spec": "k/gone", "date": "2026-01-01"}),
                None,
            )
            .unwrap();
        store
            .append(
                ClaimType::Campaign,
                json!({"tree": "k", "spec": "s", "kind": "active",
                       "blocked_by": ["later", "nowhere"]}),
                None,
            )
            .unwrap();
        // `later` is planned: it has a backlog entry.
        store
            .append(
                ClaimType::Campaign,
                json!({"tree": "k", "spec": "later", "kind": "backlog", "title": "t"}),
                None,
            )
            .unwrap();
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert_eq!(kinds(&issues), ["dangling_link"; 2], "{issues:?}");
        assert_eq!(
            issues[0]["message"],
            "campaign for k/s names k/nowhere in blocked_by, but no such spec exists"
        );
        assert_eq!(
            issues[1]["message"],
            "outcome for k/s names k/gone in linked_spec, but no such spec exists"
        );
    }

    #[test]
    fn flags_dependency_cycles() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending"], &["t2"]);
        chain(&mut store, "t2", &["pending"], &["t1"]);
        chain(&mut store, "t3", &["pending"], &["t1"]);
        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert_eq!(kinds(&issues), ["dependency_cycle"], "{issues:?}");
        assert!(
            issues[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("tasks in k/s depend on each other in a cycle: t1 -> t2 -> t1;")
        );
    }

    #[test]
    fn flags_missing_trees_and_specs_once_each() {
        let (_dir, mut store) = store();
        parents(&mut store);
        chain(&mut store, "t1", &["pending"], &[]);
        // Two tasks and a discovery under a spec that was never created.
        for id in ["t1", "t2"] {
            store
                .append(
                    ClaimType::Task,
                    json!({"tree": "k", "spec": "ghost", "id": id, "summary": "x",
                           "status": "pending"}),
                    None,
                )
                .unwrap();
        }
        store
            .append(
                ClaimType::Discovery,
                json!({"tree": "k", "spec": "ghost", "id": "d-1", "date": "2026-01-01",
                       "finding": "f"}),
                None,
            )
            .unwrap();
        // A spec and a task under a tree that was never created.
        store
            .append(
                ClaimType::Spec,
                json!({"tree": "nowhere", "id": "s", "goal": "g", "status": "active", "topics": ["s"]}),
                None,
            )
            .unwrap();
        store
            .append(
                ClaimType::Task,
                json!({"tree": "nowhere", "spec": "s", "id": "t1", "summary": "x",
                       "status": "pending"}),
                None,
            )
            .unwrap();
        // A backlog campaign entry for a future spec is not an orphan.
        store
            .append(
                ClaimType::Campaign,
                json!({"tree": "k", "spec": "later", "kind": "backlog", "title": "t"}),
                None,
            )
            .unwrap();

        let mut issues = Vec::new();
        check_history(&store, &mut issues).unwrap();
        assert_eq!(kinds(&issues), ["orphan_tree", "orphan_spec"], "{issues:?}");
        assert_eq!(issues[0]["claim_count"], 2);
        assert!(
            issues[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("tree nowhere has no Tree claim")
        );
        assert_eq!(issues[1]["claim_count"], 3);
        assert!(
            issues[1]["message"]
                .as_str()
                .unwrap()
                .starts_with("spec k/ghost has no Spec claim")
        );
    }
}

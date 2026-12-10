//! Task DAG commands -- ported to the v3 redb-gamma substrate.
//!
//! Reference port (Stage 1). `cmd_task_ready` is the load-bearing one
//! and the gamma-index pattern subsequent task ports will mimic.

use std::collections::HashMap;

use crate::claim_type::ClaimType;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::acceptance;
use crate::cli::TaskCmd;
use crate::dep_rules;
use crate::store::{SynthStore, json_out, parse_tree_spec};
use crate::task_read::{find_task, live_tasks, owned_in_progress};
use crate::task_rules::{self, Actor, TaskAction};

/// Load the live head of a task and check that `action` may act on it
/// (see `crate::task_rules`). Every writing task command starts here.
fn load_for(
    store: &SynthStore,
    tree: &str,
    spec: &str,
    task_id: &str,
    action: TaskAction,
    actor: &Actor<'_>,
) -> Result<(String, Value)> {
    let (prior_id, mut props) = find_task(store, tree, spec, task_id)?.with_context(|| {
        format!(
            "task {tree}/{spec}/{task_id} not found; \
             list tasks with `synthesist task list {tree}/{spec}`"
        )
    })?;
    let status = props.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let path = format!("{tree}/{spec}/{task_id}");
    let owner = props.get("owner").and_then(|v| v.as_str());
    let owner_state = |id: &str| crate::session_rules::describe_owner(store, id);
    if action == TaskAction::Claim && status == "in_progress" {
        return Err(task_rules::refuse_claim_of_held(
            &path,
            owner,
            actor,
            owner_state,
        ));
    }
    task_rules::check_transition(&path, status, action)?;
    if task_rules::check_owner(&path, owner, action, actor, owner_state)? {
        // Forced takeover: the task now belongs to the acting session.
        props["owner"] = json!(actor.session_id().unwrap_or_default());
    }
    Ok((prior_id, props))
}

/// Set the status `action` results in, if it changes the status.
fn apply_status(props: &mut Value, action: TaskAction) {
    if let Some(status) = action.resulting_status() {
        props["status"] = json!(status);
    }
}

pub fn run(cmd: &TaskCmd, actor: &Actor<'_>) -> Result<()> {
    match cmd {
        TaskCmd::Add {
            tree_spec,
            summary,
            id,
            depends_on,
            gate,
            files,
            description,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_add(
                &tree,
                &spec,
                summary,
                id.as_deref(),
                depends_on,
                gate.as_deref(),
                files,
                description.as_deref(),
                actor,
            )
        }
        TaskCmd::List {
            tree_spec,
            human,
            active,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_list(&tree, &spec, *active, *human)
        }
        TaskCmd::Show { tree_spec, task_id } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_show(&tree, &spec, task_id)
        }
        TaskCmd::Update {
            tree_spec,
            task_id,
            summary,
            description,
            files,
            depends_on,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_update(
                &tree,
                &spec,
                task_id,
                summary.as_deref(),
                description.as_deref(),
                files.as_deref(),
                depends_on.as_deref(),
                actor,
            )
        }
        TaskCmd::Claim {
            tree_spec,
            task_id,
            approved_by,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_claim(&tree, &spec, task_id, approved_by.as_deref(), actor)
        }
        TaskCmd::Done {
            tree_spec,
            task_id,
            skip_verify,
            verify_timeout,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_done(&tree, &spec, task_id, *skip_verify, *verify_timeout, actor)
        }
        TaskCmd::Separate { tree_spec, task_id } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            crate::task_separate::cmd_task_separate(&tree, &spec, task_id, actor)
        }
        TaskCmd::Reset {
            tree_spec,
            task_id,
            owned_by,
            reason,
        } => cmd_task_reset(
            tree_spec.as_deref(),
            task_id.as_deref(),
            owned_by.as_deref(),
            reason.as_deref(),
            actor,
        ),
        TaskCmd::Block { tree_spec, task_id } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_status_transition(&tree, &spec, task_id, TaskAction::Block, None, actor)
        }
        TaskCmd::Wait {
            tree_spec,
            task_id,
            reason,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_status_transition(
                &tree,
                &spec,
                task_id,
                TaskAction::Wait,
                Some(("wait_reason", reason.as_str())),
                actor,
            )
        }
        TaskCmd::Cancel {
            tree_spec,
            task_id,
            reason,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            let reason_pair = reason.as_deref().map(|r| ("failure_note", r));
            cmd_task_status_transition(
                &tree,
                &spec,
                task_id,
                TaskAction::Cancel,
                reason_pair,
                actor,
            )
        }
        TaskCmd::Ready { tree_spec } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_ready(&tree, &spec)
        }
        TaskCmd::Acceptance {
            tree_spec,
            task_id,
            criterion,
            verify,
            clear,
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            if *clear {
                return cmd_task_acceptance_clear(&tree, &spec, task_id, actor);
            }
            cmd_task_acceptance(
                &tree,
                &spec,
                task_id,
                criterion.as_deref().unwrap_or(""),
                verify.as_deref().unwrap_or(""),
                actor,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_task_add(
    tree: &str,
    spec: &str,
    summary: &str,
    id: Option<&str>,
    depends_on: &[String],
    gate: Option<&str>,
    files: &[String],
    description: Option<&str>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    crate::parents::require_spec(&store, tree, spec)?;
    let existing = live_tasks(&store, tree, spec)?;
    let task_id = match id {
        Some(s) => s.to_string(),
        None => {
            let max_n = existing
                .iter()
                .filter_map(|(_, p)| p.get("id").and_then(|v| v.as_str()))
                .filter_map(|s| s.strip_prefix('t').and_then(|n| n.parse::<u64>().ok()))
                .max()
                .unwrap_or(0);
            format!("t{}", max_n + 1)
        }
    };
    if existing
        .iter()
        .any(|(_, p)| p.get("id").and_then(|v| v.as_str()) == Some(task_id.as_str()))
    {
        bail!(
            "task {tree}/{spec}/{task_id} already exists; \
             use `synthesist task show {tree}/{spec} {task_id}` to inspect it"
        );
    }
    let depends_on: Vec<String> = depends_on
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect();
    let graph = dep_rules::graph_of(existing.iter().map(|(_, p)| p));
    dep_rules::check(tree, spec, &task_id, &depends_on, &graph)?;
    let mut props = json!({
        "tree": tree,
        "spec": spec,
        "id": task_id,
        "summary": summary,
        "status": "pending",
        "depends_on": depends_on,
        "files": files,
    });
    if let Some(desc) = description {
        props["description"] = json!(desc);
    }
    if let Some(g) = gate {
        props["gate"] = json!(g);
    }
    store.append(ClaimType::Task, props.clone(), None)?;
    json_out(&props)
}

/// `synthesist task list <tree>/<spec> [--active] [--human]`.
/// `--active` hides cancelled tasks; `--human` prints a text table
/// instead of JSON.
fn cmd_task_list(tree: &str, spec: &str, active_only: bool, human: bool) -> Result<()> {
    let store = SynthStore::discover()?;
    let tasks: Vec<Value> = live_tasks(&store, tree, spec)?
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| !active_only || p.get("status").and_then(|v| v.as_str()) != Some("cancelled"))
        .collect();
    if human {
        print!("{}", crate::task_table::render(&tasks));
        return Ok(());
    }
    json_out(&json!({ "tasks": tasks }))
}

fn cmd_task_show(tree: &str, spec: &str, task_id: &str) -> Result<()> {
    let store = SynthStore::discover()?;
    match find_task(&store, tree, spec, task_id)? {
        Some((_id, props)) => json_out(&props),
        None => bail!(
            "task {tree}/{spec}/{task_id} not found; \
             list tasks with `synthesist task list {tree}/{spec}`"
        ),
    }
}

fn cmd_task_claim(
    tree: &str,
    spec: &str,
    task_id: &str,
    approved_by: Option<&str>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let (prior_id, mut props) = load_for(&store, tree, spec, task_id, TaskAction::Claim, actor)?;
    let path = format!("{tree}/{spec}/{task_id}");

    let statuses: HashMap<String, String> = live_tasks(&store, tree, spec)?
        .into_iter()
        .filter_map(|(_, p)| {
            let id = p.get("id").and_then(|v| v.as_str())?.to_string();
            let status = p.get("status").and_then(|v| v.as_str())?.to_string();
            Some((id, status))
        })
        .collect();
    let deps: Vec<(String, Option<String>)> = props
        .get("depends_on")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|id| (id.to_string(), statuses.get(id).cloned()))
        .collect();
    task_rules::check_dependencies(&path, &deps)?;

    let gate = props.get("gate").and_then(|v| v.as_str());
    task_rules::check_gate(&path, gate, approved_by)?;
    if gate.is_some()
        && let Some(name) = approved_by
    {
        props["gate_approved_by"] = json!(name.trim());
    }

    apply_status(&mut props, TaskAction::Claim);
    let owner = actor
        .session
        .clone()
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "unknown".into()));
    props["owner"] = json!(owner);
    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    json_out(&props)
}

/// `synthesist task done <tree>/<spec> <task_id> [--skip-verify]
/// [--verify-timeout <seconds>]`.
///
/// Runs every acceptance criterion (see `crate::acceptance`) and
/// refuses to complete the task when one fails. `--skip-verify`
/// completes it without running them and records `verify_skipped` on
/// the claim.
fn cmd_task_done(
    tree: &str,
    spec: &str,
    task_id: &str,
    skip_verify: bool,
    verify_timeout: u64,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let (prior_id, mut props) = load_for(&store, tree, spec, task_id, TaskAction::Done, actor)?;
    let acceptance = props
        .get("acceptance")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut verification: Vec<Value> = Vec::new();
    if skip_verify {
        if !acceptance.is_empty() {
            props["verify_skipped"] = json!(true);
        }
    } else {
        let timeout = std::time::Duration::from_secs(verify_timeout);
        let outcomes = acceptance::run_all(&acceptance, timeout)?;
        if outcomes.iter().any(|o| o.blocks()) {
            bail!(
                "{}",
                acceptance::failure_report(&format!("{tree}/{spec}/{task_id}"), &outcomes, timeout)
            );
        }
        verification = outcomes.iter().map(|o| o.to_json()).collect();
    }

    apply_status(&mut props, TaskAction::Done);
    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    let mut out = props;
    if !verification.is_empty() {
        out["verification"] = Value::Array(verification);
    }
    json_out(&out)
}

fn cmd_task_status_transition(
    tree: &str,
    spec: &str,
    task_id: &str,
    action: TaskAction,
    extra_field: Option<(&str, &str)>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let (prior_id, mut props) = load_for(&store, tree, spec, task_id, action, actor)?;
    apply_status(&mut props, action);
    if let Some((k, v)) = extra_field {
        props[k] = json!(v);
    }
    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    json_out(&props)
}

/// Reference port: `synthesist task ready <tree>/<spec>`. Returns the
/// tasks whose status is pending and whose every depends_on entry
/// resolves to a live task with status=done in the same (tree, spec).
fn cmd_task_ready(tree: &str, spec: &str) -> Result<()> {
    let store = SynthStore::discover()?;
    let tasks: Vec<Value> = live_tasks(&store, tree, spec)?
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    let status_by_id: std::collections::HashMap<String, String> = tasks
        .iter()
        .filter_map(|t| {
            let id = t.get("id").and_then(|v| v.as_str())?.to_string();
            let s = t.get("status").and_then(|v| v.as_str())?.to_string();
            Some((id, s))
        })
        .collect();
    let mut ready: Vec<Value> = tasks
        .into_iter()
        .filter(|t| {
            let s = t.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if s != "pending" {
                return false;
            }
            let deps = t
                .get("depends_on")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            deps.iter()
                .filter_map(|d| d.as_str())
                .all(|d| status_by_id.get(d).map(|s| s.as_str()) == Some("done"))
        })
        .collect();

    // Annotate each ready task with plan_at_risk: true when its parent
    // spec is flagged by the plan-at-risk overlay.
    if let Some(at_risk_set) = build_at_risk_set(&store, tree) {
        for task in &mut ready {
            let task_spec = task.get("spec").and_then(|v| v.as_str()).unwrap_or("");
            if at_risk_set.contains(task_spec) {
                task["plan_at_risk"] = json!(true);
            }
        }
    }

    json_out(&json!({ "ready": ready }))
}

/// Spec ids in `tree` that the plan-at-risk overlay flags. Runs the
/// overlay on the command's own index handle: the index takes an
/// exclusive lock, so a second handle could not be opened here.
/// Best-effort: `task ready` still answers if the overlay fails.
fn build_at_risk_set(store: &SynthStore, tree: &str) -> Option<std::collections::HashSet<String>> {
    let overlay = crate::overlay::find("plan-at-risk")?;
    let mut hits = store.run_overlay(overlay.as_ref()).ok()?;
    hits.retain(|hit| {
        let hit_tree = hit
            .detail
            .get("tree")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        hit_tree.is_empty() || hit_tree == tree
    });
    Some(at_risk_set_from_hits(&hits))
}

fn at_risk_set_from_hits(
    hits: &[crate::overlay::OverlayResult],
) -> std::collections::HashSet<String> {
    let mut at_risk = std::collections::HashSet::new();
    for hit in hits {
        let raw_id = hit
            .detail
            .get("spec_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !raw_id.is_empty() {
            at_risk.insert(raw_id);
        }
    }
    at_risk
}

/// `synthesist task update <tree>/<spec> <task_id> [--summary] [--description]
/// [--files a,b,c] [--depends_on t1,t2]`
///
/// Loads the live head, overlays any provided deltas, validates the new
/// `depends_on` set (existence, no self-dep, no cycles), and appends a
/// superseding Task claim. `files` and `depends_on` are full replacements
/// rather than additive: an empty Vec clears the field.
#[allow(clippy::too_many_arguments)]
fn cmd_task_update(
    tree: &str,
    spec: &str,
    task_id: &str,
    summary: Option<&str>,
    description: Option<&str>,
    files: Option<&[String]>,
    depends_on: Option<&[String]>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let live = live_tasks(&store, tree, spec)?;
    let (prior_id, mut props) = load_for(&store, tree, spec, task_id, TaskAction::Update, actor)?;

    let mut warnings: Vec<String> = Vec::new();

    if let Some(s) = summary {
        props["summary"] = json!(s);
    }
    if let Some(d) = description {
        props["description"] = json!(d);
    }
    if let Some(fs) = files {
        let arr: Vec<Value> = fs
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.clone()))
            .collect();
        props["files"] = Value::Array(arr);
    }
    if let Some(deps) = depends_on {
        let new_deps: Vec<String> = deps.iter().filter(|s| !s.is_empty()).cloned().collect();

        let graph = dep_rules::graph_of(live.iter().map(|(_, p)| p));
        dep_rules::check(tree, spec, task_id, &new_deps, &graph)?;
        for dep in &new_deps {
            let cancelled = live.iter().any(|(_, p)| {
                p.get("id").and_then(|v| v.as_str()) == Some(dep.as_str())
                    && p.get("status").and_then(|v| v.as_str()) == Some("cancelled")
            });
            if cancelled {
                warnings.push(format!(
                    "dependency {dep} is currently cancelled; the rewire is allowed but the task remains gated"
                ));
            }
        }

        let arr: Vec<Value> = new_deps.into_iter().map(Value::String).collect();
        props["depends_on"] = Value::Array(arr);
    }

    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    if warnings.is_empty() {
        json_out(&props)
    } else {
        let mut out = props.clone();
        if let Some(map) = out.as_object_mut() {
            map.insert(
                "warnings".into(),
                Value::Array(warnings.into_iter().map(Value::String).collect()),
            );
        }
        json_out(&out)
    }
}

/// `synthesist task reset <tree>/<spec> <task_id>` -- reset one task
/// to pending and clear its owner.
///
/// `synthesist task reset [--owned-by <session>]` -- bulk variant.
/// Resets every live in_progress task owned by the calling session, or
/// by `--owned-by` when given. Either way the calling session writes
/// the claims and is the one the phase gate judged; resetting another
/// session's tasks is an ownership takeover and so needs `--force`
/// (see `task_rules::check_owner`).
fn cmd_task_reset(
    tree_spec: Option<&str>,
    task_id: Option<&str>,
    owned_by: Option<&str>,
    reason: Option<&str>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;

    let targets: Vec<(String, String, String)> = match (tree_spec, task_id) {
        (Some(tree_spec), Some(task_id)) => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            vec![(tree, spec, task_id.to_string())]
        }
        _ => {
            let owner = owned_by
                .or(actor.session.as_deref())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "task reset needs a session: name a task (<tree/spec> <task_id>), \
                         or pass --session <id> to reset that session's own tasks"
                    )
                })?;
            let mut owned = owned_in_progress(&store, owner)?;
            owned.sort();
            owned
        }
    };
    let bulk = task_id.is_none();

    let mut reset: Vec<Value> = Vec::new();
    for (tree, spec, id) in targets {
        let previous_owner = find_task(&store, &tree, &spec, &id)?
            .and_then(|(_, p)| p.get("owner").and_then(|v| v.as_str()).map(str::to_string));
        let (prior_id, mut props) = load_for(&store, &tree, &spec, &id, TaskAction::Reset, actor)?;
        apply_status(&mut props, TaskAction::Reset);
        if let Some(map) = props.as_object_mut() {
            map.remove("owner");
        }
        if let Some(r) = reason {
            props["reset_reason"] = json!(r);
        }
        store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
        if bulk {
            props["previous_owner"] = json!(previous_owner);
        }
        reset.push(props);
    }
    if !bulk {
        return json_out(&reset[0]);
    }
    json_out(&json!({
        "reset": reset,
        "owned_by": owned_by.or(actor.session.as_deref()),
        "reset_by": actor.session,
    }))
}

/// `synthesist task acceptance <tree>/<spec> <task_id> --criterion ...
/// --verify ...` -- append a new acceptance criterion to a task.
///
/// The live head already carries the existing criteria (see
/// `crate::task_read`); the new one is appended to that list.
fn cmd_task_acceptance(
    tree: &str,
    spec: &str,
    task_id: &str,
    criterion: &str,
    verify: &str,
    actor: &Actor<'_>,
) -> Result<()> {
    if criterion.is_empty() {
        bail!("--criterion must be non-empty");
    }
    if verify.is_empty() {
        bail!("--verify must be non-empty");
    }

    let mut store = SynthStore::discover_for(actor.session)?;
    let (prior_id, mut props) =
        load_for(&store, tree, spec, task_id, TaskAction::Acceptance, actor)?;

    let mut acceptance = props
        .get("acceptance")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    acceptance.push(json!({
        "criterion": criterion,
        "verify_cmd": verify,
    }));
    props["acceptance"] = Value::Array(acceptance);

    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    json_out(&props)
}

/// `task acceptance --clear`: remove every criterion from a task, so
/// criteria that were never commands can be replaced.
fn cmd_task_acceptance_clear(
    tree: &str,
    spec: &str,
    task_id: &str,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let (prior_id, mut props) =
        load_for(&store, tree, spec, task_id, TaskAction::Acceptance, actor)?;
    let removed = props
        .get("acceptance")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    if removed == 0 {
        bail!(
            "task {tree}/{spec}/{task_id} has no acceptance criteria; \
             `task acceptance --clear` has nothing to remove."
        );
    }
    if let Some(map) = props.as_object_mut() {
        map.remove("acceptance");
    }
    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    let mut out = props;
    out["cleared"] = json!(removed);
    json_out(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::OverlayResult;
    use serde_json::json;

    #[test]
    fn at_risk_set_includes_spec_id_from_hit_detail() {
        let hit = OverlayResult::with_detail(
            "https://nomograph.org/synthesist/claim/abc123",
            "synthesist:planAtRisk",
            "https://nomograph.org/synthesist/claim/xyz",
            json!({
                "old_claim": "https://nomograph.org/synthesist/claim/old",
                "stakeholder": "asserter:user:local:agd",
                "new_at": "2026-05-10T09:00:00.000Z",
                "spec_id": "deploy",
            }),
        );

        let set = at_risk_set_from_hits(&[hit]);
        assert!(set.contains("deploy"));
    }

    #[test]
    fn at_risk_set_omits_entry_when_spec_id_absent() {
        let hit_no_id = OverlayResult::with_detail(
            "https://nomograph.org/synthesist/claim/abc",
            "synthesist:planAtRisk",
            "https://nomograph.org/synthesist/claim/new",
            json!({
                "old_claim": "https://nomograph.org/synthesist/claim/old",
                "new_at": "2026-05-10T09:00:00.000Z",
            }),
        );
        let hit_empty_id = OverlayResult::with_detail(
            "https://nomograph.org/synthesist/claim/def",
            "synthesist:planAtRisk",
            "https://nomograph.org/synthesist/claim/new2",
            json!({
                "old_claim": "https://nomograph.org/synthesist/claim/old2",
                "new_at": "2026-05-11T09:00:00.000Z",
                "spec_id": "",
            }),
        );
        let set = at_risk_set_from_hits(&[hit_no_id, hit_empty_id]);
        assert!(set.is_empty());
    }

    #[test]
    fn at_risk_set_deduplicates_same_spec_id() {
        let make_hit = |spec_id: &str| {
            OverlayResult::with_detail(
                "https://nomograph.org/synthesist/claim/some-spec",
                "synthesist:planAtRisk",
                "https://nomograph.org/synthesist/claim/new",
                json!({ "spec_id": spec_id }),
            )
        };
        let hits = vec![make_hit("cms"), make_hit("cms"), make_hit("deploy")];
        let set = at_risk_set_from_hits(&hits);
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn at_risk_set_from_empty_hits_is_empty() {
        assert!(at_risk_set_from_hits(&[]).is_empty());
    }
}

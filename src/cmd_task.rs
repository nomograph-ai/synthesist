//! Task DAG commands -- ported to the v3 redb-gamma substrate.
//!
//! Reference port (Stage 1). `cmd_task_ready` is the load-bearing one
//! and the gamma-index pattern subsequent task ports will mimic.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::claim_type::ClaimType;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::acceptance;
use crate::cli::TaskCmd;
use crate::store::{SynthStore, bare_props, json_out, parse_tree_spec};
use crate::task_read::{find_task, live_tasks};
use crate::task_rules::{self, Actor, TaskAction};
use crate::wire_format as wf;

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
    task_rules::check_transition(&path, status, action)?;
    let owner = props.get("owner").and_then(|v| v.as_str());
    if task_rules::check_owner(&path, owner, action, actor)? {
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
        TaskCmd::Reset {
            tree_spec,
            task_id,
            session: bulk_session,
            reason,
        } => cmd_task_reset(
            tree_spec.as_deref(),
            task_id.as_deref(),
            bulk_session.as_deref(),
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
        } => {
            let (tree, spec) = parse_tree_spec(tree_spec)?;
            cmd_task_acceptance(&tree, &spec, task_id, criterion, verify, actor)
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
    if let Some(at_risk_set) = build_at_risk_set() {
        for task in &mut ready {
            let task_spec = task.get("spec").and_then(|v| v.as_str()).unwrap_or("");
            if at_risk_set.contains(task_spec) {
                task["plan_at_risk"] = json!(true);
            }
        }
    }

    json_out(&json!({ "ready": ready }))
}

fn build_at_risk_set() -> Option<std::collections::HashSet<String>> {
    // The plan-at-risk overlay opens its OWN gamma index on this hot
    // path (`task ready`), bypassing the command's SynthStore. H10.
    let gamma = open_gamma_best_effort()?;
    let overlay = crate::overlay::find("plan-at-risk")?;
    let hits = overlay.run(&gamma).ok()?;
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

fn open_gamma_best_effort() -> Option<nomograph_claim::gamma::Gamma> {
    let start = std::env::current_dir().ok()?;
    let claims_dir = {
        let mut cur = start.as_path();
        loop {
            let candidate = cur.join("claims");
            if candidate.is_dir() {
                break Some(candidate);
            }
            match cur.parent() {
                Some(p) => cur = p,
                None => break None,
            }
        }
    }?;
    let view_dir = crate::store::gamma_view_path(&claims_dir);
    nomograph_claim::gamma::Gamma::open(&view_dir, &claims_dir).ok()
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

        // Build (id -> deps, status) maps across the live spec for the
        // self-dep / existence / cycle checks.
        let mut deps_by_id: HashMap<String, Vec<String>> = HashMap::new();
        let mut status_by_id: HashMap<String, String> = HashMap::new();
        for (_, p) in &live {
            let id = p
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if id.is_empty() {
                continue;
            }
            let ds: Vec<String> = p
                .get("depends_on")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let st = p
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            deps_by_id.insert(id.clone(), ds);
            status_by_id.insert(id, st);
        }
        // Apply the proposed deps for the cycle walk.
        deps_by_id.insert(task_id.to_string(), new_deps.clone());

        for dep in &new_deps {
            if dep == task_id {
                bail!(
                    "task {tree}/{spec}/{task_id} cannot depend on itself; \
                     drop {dep} from --depends_on"
                );
            }
            if !status_by_id.contains_key(dep) {
                bail!(
                    "dependency {dep} does not exist in {tree}/{spec}; \
                     run `synthesist task list {tree}/{spec}` to see live task IDs"
                );
            }
            if status_by_id.get(dep).map(|s| s.as_str()) == Some("cancelled") {
                warnings.push(format!(
                    "dependency {dep} is currently cancelled; the rewire is allowed but the task remains gated"
                ));
            }
        }

        if let Some(cycle_dep) = first_cycle_inducing_dep(task_id, &new_deps, &deps_by_id) {
            bail!(
                "adding dependency {cycle_dep} to {tree}/{spec}/{task_id} would create a cycle; \
                 inspect transitively-dependent tasks with `synthesist task list {tree}/{spec}`"
            );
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

/// Returns the first dep in `new_deps` whose addition would create a
/// cycle reaching back to `task_id`. Walks the proposed `deps_by_id`
/// map (which already has the candidate edges installed for `task_id`)
/// breadth-first.
///
/// Tractable because the live Task corpus for any one spec is small
/// (storr-scale: tens of tasks per spec, team-scale: low hundreds).
/// The walk is O(V + E) per candidate dep so worst case is
/// O(d * (V + E)) where d is the number of new deps; still well under
/// a millisecond for any realistic spec.
fn first_cycle_inducing_dep(
    task_id: &str,
    new_deps: &[String],
    deps_by_id: &HashMap<String, Vec<String>>,
) -> Option<String> {
    for dep in new_deps {
        let mut seen: HashSet<String> = HashSet::new();
        let mut frontier: VecDeque<String> = VecDeque::new();
        frontier.push_back(dep.clone());
        while let Some(node) = frontier.pop_front() {
            if node == task_id {
                return Some(dep.clone());
            }
            if !seen.insert(node.clone()) {
                continue;
            }
            if let Some(parents) = deps_by_id.get(&node) {
                for p in parents {
                    frontier.push_back(p.clone());
                }
            }
        }
    }
    None
}

/// `synthesist task reset <tree>/<spec> <task_id>` -- reset a single
/// task in_progress -> pending and clear `owner`.
///
/// `synthesist task reset --session <id>` -- bulk variant. Reset every
/// live Task whose `owner` matches the session id and whose status is
/// `in_progress`.
fn cmd_task_reset(
    tree_spec: Option<&str>,
    task_id: Option<&str>,
    bulk_session: Option<&str>,
    reason: Option<&str>,
    actor: &Actor<'_>,
) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;

    // The global `--session` and this subcommand's `--session` are one
    // clap value, so `bulk_session` is set on every attributed call.
    // Positional arguments therefore decide: with a task named, reset
    // that task; with none, reset everything the session owns.
    if let (None, None, Some(owner_id)) = (tree_spec, task_id, bulk_session) {
        // Find live (tree, spec, id) tuples whose owner is `owner_id`
        // and status is `in_progress`. Then reset each via the
        // single-task path.
        let mut targets: Vec<(String, String, String)> = Vec::new();
        for (_, doc) in store.live_docs(&wf::type_iri("task"))? {
            let bare = bare_props(&doc);
            if bare.get("status").and_then(|v| v.as_str()) != Some("in_progress")
                || bare.get("owner").and_then(|v| v.as_str()) != Some(owner_id)
            {
                continue;
            }
            let t = bare.get("tree").and_then(|v| v.as_str()).unwrap_or("");
            let s = bare.get("spec").and_then(|v| v.as_str()).unwrap_or("");
            let i = bare.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if t.is_empty() || s.is_empty() || i.is_empty() {
                continue;
            }
            targets.push((t.to_string(), s.to_string(), i.to_string()));
        }
        targets.sort();

        let mut reset: Vec<Value> = Vec::new();
        for (t, s, i) in targets {
            let (prior_id, mut props) = load_for(&store, &t, &s, &i, TaskAction::Reset, actor)?;
            apply_status(&mut props, TaskAction::Reset);
            if let Some(map) = props.as_object_mut() {
                map.remove("owner");
            }
            if let Some(r) = reason {
                props["reset_reason"] = json!(r);
            }
            store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
            reset.push(props);
        }
        return json_out(&json!({ "reset": reset, "session": owner_id }));
    }

    let tree_spec = tree_spec.ok_or_else(|| {
        anyhow!(
            "task reset requires either <tree/spec> <task_id> or --session <id>; \
             run `synthesist task reset --help` for usage"
        )
    })?;
    let task_id = task_id.ok_or_else(|| {
        anyhow!(
            "task reset requires <task_id> after <tree/spec>; \
             use --session <id> for bulk reset instead"
        )
    })?;
    let (tree, spec) = parse_tree_spec(tree_spec)?;
    let (prior_id, mut props) = load_for(&store, &tree, &spec, task_id, TaskAction::Reset, actor)?;
    apply_status(&mut props, TaskAction::Reset);
    if let Some(map) = props.as_object_mut() {
        map.remove("owner");
    }
    if let Some(r) = reason {
        props["reset_reason"] = json!(r);
    }
    store.append(ClaimType::Task, props.clone(), Some(prior_id))?;
    json_out(&props)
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

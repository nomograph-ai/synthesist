//! `task separate`: give each live head of one task id its own id.
//!
//! Two writers who each ran `task add` in the same spec before seeing
//! the other's log both get the next free id, so one id ends up with
//! several live heads. Task commands reach only one of them. This
//! command keeps the oldest head under the id and moves every other
//! head to a fresh id, superseding it with the same properties. Nothing
//! is merged and nothing is lost.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::claim_type::ClaimType;
use crate::store::{SynthStore, json_out};
use crate::task_read::live_tasks;
use crate::task_rules::Actor;
use crate::wire_format as wf;

/// Live heads grouped by task id, for the ids of `tree/spec` that have
/// more than one. Each group is oldest first.
pub fn duplicated(store: &SynthStore, tree: &str, spec: &str) -> Result<Vec<Vec<(String, Value)>>> {
    let mut groups: std::collections::BTreeMap<String, Vec<(String, String, Value)>> =
        std::collections::BTreeMap::new();
    // `live_tasks` gives short claim ids; timestamps are on the documents.
    let mut written: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (iri, doc) in store.live_docs(&wf::type_iri("task"))? {
        if let Some(at) = doc.get(wf::GENERATED_AT_PRED).and_then(|v| v.as_str()) {
            written.insert(crate::store::short_claim_id(&iri), at.to_string());
        }
    }
    for (claim_id, props) in live_tasks(store, tree, spec)? {
        let id = props["id"].as_str().unwrap_or("").to_string();
        let written_at = written.get(&claim_id).cloned().unwrap_or_default();
        groups
            .entry(id)
            .or_default()
            .push((written_at, claim_id, props));
    }
    Ok(groups
        .into_values()
        .filter(|heads| heads.len() > 1)
        .map(|mut heads| {
            heads.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            heads
                .into_iter()
                .map(|(_, id, props)| (id, props))
                .collect()
        })
        .collect())
}

pub fn cmd_task_separate(tree: &str, spec: &str, task_id: &str, actor: &Actor<'_>) -> Result<()> {
    let mut store = SynthStore::discover_for(actor.session)?;
    let path = format!("{tree}/{spec}/{task_id}");
    let all = live_tasks(&store, tree, spec)?;
    let Some(heads) = duplicated(&store, tree, spec)?
        .into_iter()
        .find(|heads| heads[0].1["id"] == task_id)
    else {
        if all.iter().any(|(_, p)| p["id"] == task_id) {
            bail!(
                "task {path} has one live head; `task separate` is accepted only for a task \
                 id with several. There is nothing to do."
            );
        }
        bail!("task {path} not found; list tasks with `synthesist task list {tree}/{spec}`");
    };

    let mut next = all
        .iter()
        .filter_map(|(_, p)| p["id"].as_str())
        .filter_map(|s| s.strip_prefix('t').and_then(|n| n.parse::<u64>().ok()))
        .max()
        .unwrap_or(0);
    let kept = &heads[0].1;
    let mut separated = Vec::new();
    for (claim_id, props) in &heads[1..] {
        next += 1;
        let new_id = format!("t{next}");
        let mut moved = props.clone();
        moved["id"] = json!(new_id);
        store.append(ClaimType::Task, moved, Some(claim_id.clone()))?;
        separated.push(json!({
            "id": new_id,
            "status": props["status"],
            "summary": props["summary"],
        }));
    }
    json_out(&json!({
        "task": path,
        "kept": {"id": task_id, "status": kept["status"], "summary": kept["summary"]},
        "separated": separated,
    }))
}

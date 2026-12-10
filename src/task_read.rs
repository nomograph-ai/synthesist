//! Live Task reads: the one projection every task command starts from.
//!
//! A task command reads the live head, changes a field or two, and
//! appends the result as a superseding claim. Whatever this projection
//! leaves out is therefore lost on the next write. It carries every
//! stored property through and only normalises the shapes the commands
//! rely on (`status`, `depends_on`, `files`, `acceptance`).

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::store::{SynthStore, bare_props, short_claim_id};
use crate::wire_format as wf;

/// Live Task heads for `(tree, spec)`, sorted by task id. Returns
/// `(prior_claim_id, props)` for each.
pub fn live_tasks(store: &SynthStore, tree: &str, spec: &str) -> Result<Vec<(String, Value)>> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (claim_id, doc) in store.live_docs(&wf::type_iri("task"))? {
        let bare = bare_props(&doc);
        if bare.get("tree").and_then(|v| v.as_str()) != Some(tree)
            || bare.get("spec").and_then(|v| v.as_str()) != Some(spec)
        {
            continue;
        }
        if let Some(props) = project_task(&bare) {
            out.push((short_claim_id(&claim_id), props));
        }
    }
    out.sort_by(|a, b| task_id_of(&a.1).cmp(task_id_of(&b.1)));
    Ok(out)
}

/// The live head of one task, if it exists.
pub fn find_task(
    store: &SynthStore,
    tree: &str,
    spec: &str,
    task_id: &str,
) -> Result<Option<(String, Value)>> {
    Ok(live_tasks(store, tree, spec)?
        .into_iter()
        .find(|(_, p)| task_id_of(p) == task_id))
}

/// Live in_progress tasks whose owner is `owner`, as (tree, spec, id).
pub fn owned_in_progress(store: &SynthStore, owner: &str) -> Result<Vec<(String, String, String)>> {
    let mut out = Vec::new();
    for (_, doc) in store.live_docs(&crate::wire_format::type_iri("task"))? {
        let bare = crate::store::bare_props(&doc);
        let text = |key: &str| bare.get(key).and_then(|v| v.as_str()).unwrap_or("");
        if text("status") != "in_progress" || text("owner") != owner {
            continue;
        }
        if text("tree").is_empty() || text("spec").is_empty() || text("id").is_empty() {
            continue;
        }
        out.push((text("tree").into(), text("spec").into(), text("id").into()));
    }
    Ok(out)
}

fn task_id_of(props: &Value) -> &str {
    props.get("id").and_then(|v| v.as_str()).unwrap_or("")
}

/// Project the bare props of a stored Task claim into the shape the
/// command surface reads and writes back. Returns `None` for a claim
/// with no usable `id`.
///
/// Every stored property is kept. Nulls and empty strings are dropped,
/// `status` is always a string, `depends_on` and `files` are always
/// arrays of non-empty strings, and `acceptance` (when present) is an
/// array of `{criterion, verify_cmd}` objects.
pub fn project_task(bare: &Map<String, Value>) -> Option<Value> {
    let id = bare
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?;

    let mut props = Map::new();
    for (key, value) in bare {
        let empty = match value {
            Value::Null => true,
            Value::String(s) => s.is_empty(),
            _ => false,
        };
        if !empty {
            props.insert(key.clone(), value.clone());
        }
    }

    props.insert("id".into(), json!(id));
    let status = bare.get("status").and_then(|v| v.as_str()).unwrap_or("");
    props.insert("status".into(), json!(status));
    props.insert(
        "depends_on".into(),
        Value::Array(string_members(bare.get("depends_on"))),
    );
    props.insert(
        "files".into(),
        Value::Array(string_members(bare.get("files"))),
    );
    let acceptance = acceptance_items(bare.get("acceptance"));
    if acceptance.is_empty() {
        props.remove("acceptance");
    } else {
        props.insert("acceptance".into(), Value::Array(acceptance));
    }
    Some(Value::Object(props))
}

/// A stored string-set property as an array of non-empty strings. The
/// substrate may hand a single-member set back as a bare string.
fn string_members(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_string()))
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![Value::String(s.clone())],
        _ => Vec::new(),
    }
}

/// Acceptance criteria as `{criterion, verify_cmd}` objects. The write
/// path stores the inner keys bare (`criterion`, `verify_cmd`); older
/// or foreign writers may have used the prefixed or camel-case forms.
fn acceptance_items(value: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let field = |item: &Value, keys: &[&str]| -> String {
        keys.iter()
            .find_map(|k| item.get(*k).and_then(|v| v.as_str()))
            .unwrap_or_default()
            .to_string()
    };
    items
        .iter()
        .filter_map(|item| {
            let criterion = field(item, &["criterion", "synthesist:criterion"]);
            let verify_cmd = field(item, &["verify_cmd", "verifyCmd", "synthesist:verifyCmd"]);
            if criterion.is_empty() && verify_cmd.is_empty() {
                return None;
            }
            Some(json!({ "criterion": criterion, "verify_cmd": verify_cmd }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn keeps_every_stored_property() {
        let props = project_task(&bare(json!({
            "tree": "k", "spec": "s", "id": "t1", "summary": "do x",
            "status": "waiting", "owner": "alice", "gate": "human",
            "wait_reason": "MR !1", "failure_note": "nope",
            "reset_reason": "crash", "description": "long",
            "depends_on": ["t0"], "files": ["a.rs"],
            "acceptance": [{"criterion": "tests", "verify_cmd": "true"}],
            "future_field": 7,
        })))
        .unwrap();
        for key in [
            "owner",
            "gate",
            "wait_reason",
            "failure_note",
            "reset_reason",
            "description",
            "future_field",
        ] {
            assert!(props.get(key).is_some(), "{key} was dropped: {props}");
        }
        assert_eq!(
            props["acceptance"],
            json!([{"criterion": "tests", "verify_cmd": "true"}])
        );
        assert_eq!(props["depends_on"], json!(["t0"]));
    }

    #[test]
    fn normalises_shapes_and_drops_empties() {
        let props = project_task(&bare(json!({
            "tree": "k", "spec": "s", "id": "t1", "summary": "x",
            "depends_on": "t0", "owner": "", "gate": null,
            "acceptance": [{"synthesist:criterion": "c", "verifyCmd": "v"}, {}],
        })))
        .unwrap();
        assert_eq!(props["status"], json!(""));
        assert_eq!(props["depends_on"], json!(["t0"]));
        assert_eq!(props["files"], json!([]));
        assert!(props.get("owner").is_none());
        assert!(props.get("gate").is_none());
        assert_eq!(
            props["acceptance"],
            json!([{"criterion": "c", "verify_cmd": "v"}])
        );
    }

    #[test]
    fn claim_without_id_is_skipped() {
        assert!(project_task(&bare(json!({"tree": "k", "spec": "s", "id": ""}))).is_none());
        assert!(project_task(&bare(json!({"tree": "k", "spec": "s"}))).is_none());
    }
}

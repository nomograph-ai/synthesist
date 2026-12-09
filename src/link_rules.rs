//! Rules for claims that point at other specs.
//!
//! Two fields name a spec other than the claim's own parent:
//!
//! - `outcome add --linked-spec` names the spec that absorbed this one,
//!   as `tree/id` (a bare id means the same tree);
//! - `campaign add --blocked-by` lists the specs, in the same tree, that
//!   must land first. A blocker may be a spec that exists or one that is
//!   only planned, that is, already has a campaign entry.
//!
//! Neither may point at nothing, or at the claim's own spec. There is
//! no override. [`dangling`] reports existing claims that break these
//! rules, for `synthesist check` to warn about.

use std::collections::BTreeSet;

use anyhow::{Result, bail};

use crate::store::{SynthStore, bare_props};
use crate::wire_format as wf;

/// `tree/id` paths of every live claim of `type_name`.
fn paths(store: &SynthStore, type_name: &str, id_key: &str) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (_, doc) in store.live_docs(&wf::type_iri(type_name))? {
        let props = bare_props(&doc);
        let text = |key: &str| props.get(key).and_then(|v| v.as_str()).unwrap_or("");
        if !text("tree").is_empty() && !text(id_key).is_empty() {
            out.insert(format!("{}/{}", text("tree"), text(id_key)));
        }
    }
    Ok(out)
}

/// Resolve a `--linked-spec` value to a `tree/id` path. A bare id
/// refers to a spec in `tree`.
fn linked_path(tree: &str, linked: &str) -> String {
    if linked.contains('/') {
        linked.to_string()
    } else {
        format!("{tree}/{linked}")
    }
}

/// Refuse `linked` as the absorbing spec of `tree/spec` unless it names
/// another spec that exists.
pub fn check_linked_spec(store: &SynthStore, tree: &str, spec: &str, linked: &str) -> Result<()> {
    let target = linked_path(tree, linked);
    if target == format!("{tree}/{spec}") {
        bail!(
            "outcome for {tree}/{spec} cannot link to its own spec; \
             `--linked-spec` accepts only another existing spec, as <tree>/<id>."
        );
    }
    if !paths(store, "spec", "id")?.contains(&target) {
        bail!(
            "outcome for {tree}/{spec} cannot link to {target}: that spec does not exist. \
             `--linked-spec` accepts only an existing spec, as <tree>/<id>; \
             list them with `synthesist spec list <tree>`."
        );
    }
    Ok(())
}

/// Refuse `blockers` for the campaign entry `tree/spec` unless each is
/// another spec of the tree that exists or has a campaign entry.
pub fn check_blocked_by(
    store: &SynthStore,
    tree: &str,
    spec: &str,
    blockers: &[String],
) -> Result<()> {
    let blockers: Vec<&str> = blockers
        .iter()
        .map(String::as_str)
        .filter(|b| !b.is_empty())
        .collect();
    if blockers.is_empty() {
        return Ok(());
    }
    if blockers.contains(&spec) {
        bail!(
            "campaign entry {tree}/{spec} cannot be blocked by itself; \
             `--blocked-by` accepts only other spec ids of tree {tree}."
        );
    }
    let mut known = paths(store, "spec", "id")?;
    known.extend(paths(store, "campaign", "spec")?);
    let missing: Vec<&str> = blockers
        .iter()
        .copied()
        .filter(|b| !known.contains(&format!("{tree}/{b}")))
        .collect();
    if !missing.is_empty() {
        bail!(
            "campaign entry {tree}/{spec} cannot be blocked by {}: no such spec or campaign \
             entry in tree {tree}. `--blocked-by` accepts only ids of existing specs or \
             campaign entries; list them with `synthesist spec list {tree}` and \
             `synthesist campaign list {tree}`.",
            missing.join(", ")
        );
    }
    Ok(())
}

/// Every live outcome or campaign entry whose link target is missing,
/// as (claim kind, the claim's own path, the missing target).
pub fn dangling(store: &SynthStore) -> Result<Vec<(&'static str, String, String)>> {
    let specs = paths(store, "spec", "id")?;
    let mut planned = specs.clone();
    planned.extend(paths(store, "campaign", "spec")?);

    let mut out = Vec::new();
    for (_, doc) in store.live_docs(&wf::type_iri("outcome"))? {
        let props = bare_props(&doc);
        let text = |key: &str| props.get(key).and_then(|v| v.as_str()).unwrap_or("");
        if text("linked_spec").is_empty() {
            continue;
        }
        let target = linked_path(text("tree"), text("linked_spec"));
        if !specs.contains(&target) {
            out.push((
                "outcome",
                format!("{}/{}", text("tree"), text("spec")),
                target,
            ));
        }
    }
    for (_, doc) in store.live_docs(&wf::type_iri("campaign"))? {
        let props = bare_props(&doc);
        let text = |key: &str| props.get(key).and_then(|v| v.as_str()).unwrap_or("");
        // A single-member list is stored as a bare string.
        let blockers: Vec<&str> = match props.get("blocked_by") {
            Some(serde_json::Value::Array(items)) => {
                items.iter().filter_map(|v| v.as_str()).collect()
            }
            Some(serde_json::Value::String(one)) => vec![one.as_str()],
            _ => Vec::new(),
        };
        for blocker in blockers {
            let target = format!("{}/{blocker}", text("tree"));
            if !planned.contains(&target) {
                out.push((
                    "campaign",
                    format!("{}/{}", text("tree"), text("spec")),
                    target,
                ));
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

//! Existence checks for the `add` commands.
//!
//! Two questions are answered here: does the parent of a new claim
//! exist, and does the thing being added exist already.
//!
//! A claim names its parents by string (`tree`, `spec`), so nothing in
//! the substrate stops a write under a tree or spec that was never
//! created. These checks run before every such write. They apply to new
//! writes only: reads never consult them, so orphans already in an
//! estate stay readable.

use anyhow::{Result, bail};

use crate::store::{SynthStore, bare_props};
use crate::wire_format as wf;

/// Fail unless `tree` has a live Tree claim that is not closed.
pub fn require_open_tree(store: &SynthStore, tree: &str) -> Result<()> {
    let mut found = false;
    for (_, doc) in store.live_docs(&wf::type_iri("tree"))? {
        let props = bare_props(&doc);
        if props.get("name").and_then(|v| v.as_str()) != Some(tree) {
            continue;
        }
        if props.get("status").and_then(|v| v.as_str()) != Some("closed") {
            return Ok(());
        }
        found = true;
    }
    if found {
        bail!(
            "tree {tree} is closed; writes are accepted only under an open tree. \
             Reopen it with `synthesist tree reopen {tree}`, \
             or list open trees with `synthesist tree list`."
        );
    }
    bail!(
        "tree {tree} does not exist; create it first with \
         `synthesist tree add {tree} --description <text>`, \
         or list existing trees with `synthesist tree list`."
    );
}

/// Fail unless `tree` is open and has a live Spec claim with id `spec`.
pub fn require_spec(store: &SynthStore, tree: &str, spec: &str) -> Result<()> {
    require_open_tree(store, tree)?;
    for (_, doc) in store.live_docs(&wf::type_iri("spec"))? {
        let props = bare_props(&doc);
        if props.get("tree").and_then(|v| v.as_str()) == Some(tree)
            && props.get("id").and_then(|v| v.as_str()) == Some(spec)
        {
            return Ok(());
        }
    }
    bail!(
        "spec {tree}/{spec} does not exist; create it first with \
         `synthesist spec add {tree}/{spec} --goal <text>`, \
         or list existing specs with `synthesist spec list {tree}`."
    );
}

/// Fail if any live Tree claim is named `tree`, open or closed.
/// `tree add` would otherwise append a second live head for the name.
pub fn require_new_tree(store: &SynthStore, tree: &str) -> Result<()> {
    for (_, doc) in store.live_docs(&wf::type_iri("tree"))? {
        let props = bare_props(&doc);
        if props.get("name").and_then(|v| v.as_str()) != Some(tree) {
            continue;
        }
        if props.get("status").and_then(|v| v.as_str()) == Some("closed") {
            bail!(
                "tree {tree} already exists and is closed; `tree add` is accepted only for \
                 a new name. Reopen it with `synthesist tree reopen {tree}`, \
                 or choose another name."
            );
        }
        bail!(
            "tree {tree} already exists; `tree add` is accepted only for a new name. \
             Inspect it with `synthesist tree show {tree}`."
        );
    }
    Ok(())
}

/// Fail if `tree` already has a live Spec claim with id `spec`.
/// `spec add` would otherwise append a second live head for it.
pub fn require_new_spec(store: &SynthStore, tree: &str, spec: &str) -> Result<()> {
    for (_, doc) in store.live_docs(&wf::type_iri("spec"))? {
        let props = bare_props(&doc);
        if props.get("tree").and_then(|v| v.as_str()) == Some(tree)
            && props.get("id").and_then(|v| v.as_str()) == Some(spec)
        {
            bail!(
                "spec {tree}/{spec} already exists; `spec add` is accepted only for a new id. \
                 Change it with `synthesist spec update {tree}/{spec}`, \
                 or inspect it with `synthesist spec show {tree}/{spec}`."
            );
        }
    }
    Ok(())
}

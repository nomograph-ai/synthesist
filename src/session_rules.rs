//! Which sessions may write.
//!
//! A session id is only a string on the command line, so nothing in the
//! substrate stops a write from a session that was never started or has
//! been closed. These rules run before every attributed write:
//!
//! - a write is accepted only from a session that was started and is
//!   still open, under the caller's own asserter (`user:local:<user>:<id>`;
//!   the same id under another user's asserter is a different session);
//! - `session start` is refused for an id that is already open;
//! - `session close` is refused while the session owns in_progress tasks.
//!
//! `--force` overrides none of them. Reads never consult them.

use anyhow::{Result, bail};

use crate::store::{SynthStore, bare_props};
use crate::wire_format as wf;

/// Where a session stands for one asserter.
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Closed,
    NeverStarted,
}

/// The asserter a claim document is attributed to, without the
/// `asserter:` scheme prefix.
pub fn asserter_of(doc: &serde_json::Value) -> &str {
    let raw = doc
        .get(wf::ATTRIBUTED_TO_PRED)
        .and_then(|v| v.as_str())
        .unwrap_or("");
    raw.strip_prefix("asserter:").unwrap_or(raw)
}

fn session_id_of(doc: &serde_json::Value) -> String {
    bare_props(doc)
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// State of session `id` as written by `asserter`.
pub fn state(store: &SynthStore, asserter: &str, id: &str) -> Result<State> {
    for opener in store.live_session_openers()? {
        let Some(doc) = store.doc(&opener)? else {
            continue;
        };
        if asserter_of(&doc) == asserter && session_id_of(&doc) == id {
            return Ok(State::Open);
        }
    }
    // Not open. Only now pay for a walk of the logs to tell a closed
    // session from one that never existed.
    let session_type = wf::type_iri("session");
    for doc in store.iter_claims()? {
        if doc.get("@type").and_then(|v| v.as_str()) == Some(session_type.as_str())
            && asserter_of(&doc) == asserter
            && session_id_of(&doc) == id
        {
            return Ok(State::Closed);
        }
    }
    Ok(State::NeverStarted)
}

/// Fail unless `id` names a session the store's asserter started and
/// has not closed. `command` is the command being attempted.
pub fn require_open(store: &SynthStore, id: &str, command: &str) -> Result<()> {
    if id.is_empty() {
        bail!(
            "session id is empty; `{command}` is accepted only from a started, open session. \
             Start one with `synthesist session start <id>` and pass --session <id>."
        );
    }
    let asserter = store.asserted_by().unwrap_or("");
    match state(store, asserter, id)? {
        State::Open => Ok(()),
        State::Closed => bail!(
            "session {id} is closed; `{command}` is accepted only from a started, open session. \
             Start it again with `synthesist session start {id}`, \
             or see open sessions with `synthesist session list`."
        ),
        State::NeverStarted => {
            let others = other_starters(store, asserter, id)?;
            if others.is_empty() {
                bail!(
                    "session {id} was never started; `{command}` is accepted only from a \
                     started, open session. Start it with `synthesist session start {id}`, \
                     or see open sessions with `synthesist session list`."
                );
            }
            let me = asserter
                .strip_prefix("user:local:")
                .and_then(|rest| rest.split_once(':'))
                .map_or(asserter, |(user, _)| user);
            bail!(
                "session {id} was started by {}, not by you ({me}); `{command}` is accepted \
                 only from a session you started, and a session belongs to the user who \
                 started it. Start your own with `synthesist session start {id}`, or pick \
                 another id.",
                others.join(", ")
            );
        }
    }
}

/// Fail if `asserter` already has session `id` open.
pub fn require_not_open(store: &SynthStore, asserter: &str, id: &str) -> Result<()> {
    if state(store, asserter, id)? == State::Open {
        bail!(
            "session {id} is already open; `session start` is accepted only for a session \
             that is not open. Keep using it with --session {id}, \
             or close it first with `synthesist session close {id}`."
        );
    }
    Ok(())
}

/// Fail if session `id` still owns in_progress tasks.
pub fn require_no_open_work(store: &SynthStore, id: &str) -> Result<()> {
    let mut owned: Vec<String> = crate::task_read::owned_in_progress(store, id)?
        .into_iter()
        .map(|(tree, spec, task)| format!("{tree}/{spec}/{task}"))
        .collect();
    if owned.is_empty() {
        return Ok(());
    }
    owned.sort();
    bail!(
        "session {id} still owns {} in_progress task(s): {}; `session close` is accepted only \
         when the session owns none. Complete them from that session, or release them \
         from any open session with `synthesist --force task reset --owned-by {id}`.",
        owned.len(),
        owned.join(", ")
    );
}

/// A sentence about session `id` for a refusal that names it as a
/// task's owner. Looks at every writer's sessions with that id, since
/// the owner recorded on a task is only the id.
pub fn describe_owner(store: &SynthStore, id: &str) -> String {
    let open = store.session_is_live(id).unwrap_or(false);
    if open {
        let last = last_write(store, id)
            .map(|at| format!(" and last wrote on {at}"))
            .unwrap_or_default();
        return format!(
            "Session {id} is still open{last}: check with whoever is running it before \
             taking its work."
        );
    }
    let session_type = wf::type_iri("session");
    let existed = store.iter_claims().is_ok_and(|mut claims| {
        claims.any(|doc| {
            doc.get("@type").and_then(|v| v.as_str()) == Some(session_type.as_str())
                && session_id_of(&doc) == id
        })
    });
    if existed {
        format!("Session {id} is closed, so it will not finish the task.")
    } else {
        format!("Session {id} was never started, so it will not finish the task.")
    }
}

/// The date (`YYYY-MM-DD`) of the newest claim any writer attributed to
/// session `id`. Lets a reader judge whether an open session is still
/// in use.
fn last_write(store: &SynthStore, id: &str) -> Option<String> {
    let suffix = format!(":{id}");
    store
        .iter_claims()
        .ok()?
        .filter(|doc| asserter_of(doc).ends_with(&suffix))
        .filter_map(|doc| {
            doc.get(wf::GENERATED_AT_PRED)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .max()
        .map(|at| at.chars().take(10).collect())
}

/// Users other than `asserter`'s who have session `id` open.
fn other_starters(store: &SynthStore, asserter: &str, id: &str) -> Result<Vec<String>> {
    let mut users = Vec::new();
    for opener in store.live_session_openers()? {
        let Some(doc) = store.doc(&opener)? else {
            continue;
        };
        let theirs = asserter_of(&doc);
        if theirs == asserter || session_id_of(&doc) != id {
            continue;
        }
        let user = theirs
            .strip_prefix("user:local:")
            .and_then(|rest| rest.split_once(':'))
            .map_or(theirs, |(user, _)| user);
        if !users.iter().any(|u| u == user) {
            users.push(user.to_string());
        }
    }
    users.sort();
    Ok(users)
}

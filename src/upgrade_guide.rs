//! What to do with an estate written before the lifecycle rules.
//!
//! One source for the text an upgrading agent sees: `synthesist check`
//! attaches an action to every warning, `synthesist status` lists the
//! warnings that need one, `synthesist check --help` prints the guide,
//! and the skill file quotes it (a test keeps the two identical).

use serde_json::{Value, json};

/// What to do about one kind of `check` warning.
pub struct Advice {
    pub kind: &'static str,
    /// Whether work is blocked until someone acts.
    pub needs_action: bool,
    pub action: &'static str,
}

/// Advice for every warning kind `crate::history_check` emits.
pub const ADVICE: [Advice; 12] = [
    Advice {
        kind: "abandoned_task",
        needs_action: true,
        action: "Release the tasks from any open session with the `task reset --owned-by` \
                 command in the message, then claim them as usual.",
    },
    Advice {
        kind: "cancelled_dependency",
        needs_action: true,
        action: "In PLAN or REPLAN, run the `task update --depends-on` in the message to drop \
                 the cancelled dependency, or name its replacement instead. Until then the \
                 task cannot be claimed.",
    },
    Advice {
        kind: "dependency_cycle",
        needs_action: true,
        action: "In PLAN or REPLAN, break the loop with `synthesist task update <tree/spec> \
                 <id> --depends-on <ids>` (an empty value clears the list). Until then none \
                 of the tasks in it can be claimed.",
    },
    Advice {
        kind: "duplicate_head",
        needs_action: true,
        action: "Run the command in the message once. It leaves one live head per name.",
    },
    Advice {
        kind: "orphan_tree",
        needs_action: true,
        action: "Run the `tree add` in the message once. Until then nothing can be added \
                 under that tree; tasks already there can still be claimed and completed.",
    },
    Advice {
        kind: "orphan_spec",
        needs_action: true,
        action: "Run the `spec add` in the message once. Until then nothing can be added \
                 under that spec; tasks already there can still be claimed and completed.",
    },
    Advice {
        kind: "unowned_task",
        needs_action: false,
        action: "None needed. The task was left in progress by a release that did not record \
                 an owner, so any session in EXECUTE may complete it with `task done`. To \
                 give it an owner first, run the `task reset` in the message, then claim it.",
    },
    Advice {
        kind: "acceptance_not_a_command",
        needs_action: false,
        action: "None until the task is completed, but review it first: `task done` runs \
                 every verify command with sh in the directory it is called from, and \
                 criteria written under 3.0.x never ran. In PLAN or REPLAN, replace them \
                 with `task acceptance <tree/spec> <id> --clear` and add real commands, or \
                 complete the task with `task done --skip-verify`.",
    },
    Advice {
        kind: "illegal_transition",
        needs_action: false,
        action: "None. History is accepted as written; the rules judge a task by its \
                 current status only.",
    },
    Advice {
        kind: "done_with_unmet_dependencies",
        needs_action: false,
        action: "None. The task stays done.",
    },
    Advice {
        kind: "unstarted_session",
        needs_action: false,
        action: "None, unless that session will write again: then its user runs the \
                 `session start` in the message. Other sessions are not affected.",
    },
    Advice {
        kind: "dangling_link",
        needs_action: false,
        action: "None. The record stays as written; creating the named spec clears the \
                 warning.",
    },
];

fn advice_for(kind: &str) -> Option<&'static Advice> {
    ADVICE.iter().find(|a| a.kind == kind)
}

/// Add `needs_action` and `action` to every issue whose kind has advice.
pub fn annotate(issues: &mut [Value]) {
    for issue in issues {
        let Some(advice) = issue["kind"].as_str().and_then(advice_for) else {
            continue;
        };
        issue["needs_action"] = json!(advice.needs_action);
        issue["action"] = json!(advice.action);
    }
}

/// Per-kind totals of the annotated warnings, kinds that need action
/// first.
pub fn summary(issues: &[Value]) -> Value {
    let rows: Vec<Value> = ADVICE
        .iter()
        .filter_map(|advice| {
            let count = issues.iter().filter(|i| i["kind"] == advice.kind).count();
            (count > 0).then(|| {
                json!({
                    "kind": advice.kind,
                    "count": count,
                    "needs_action": advice.needs_action,
                    "action": advice.action,
                })
            })
        })
        .collect();
    Value::Array(rows)
}

/// Where the full guide is printed.
pub const POINTER: &str = "Each warning carries an `action`. For every stuck state and its way \
                           out, run `synthesist check --help`, or read \"Working on an estate \
                           written before these rules\" in `synthesist skill`.";

/// The guide. Quoted verbatim by the skill file.
pub const GUIDE: &str = r#"Nothing has to be migrated. History written by an older release is
accepted as it is: reads never fail on it, and each task is judged by
its current status only. The rules apply to what you write next. When
a command is refused, the error names the legal next step; follow it.

After upgrading, run `synthesist check`. Every warning has an
`action`, and `summary` groups them. Only warnings with
`needs_action: true` block work. `synthesist status` lists those under
`needs_attention`. Run it again after fixing: creating a missing tree
can reveal specs missing under it.

| What you find | Way out |
|---|---|
| Your session id is refused as never started, or as started by someone else | `synthesist session start <id>`. A session belongs to the user who started it; `session list` shows who that is. |
| A session is in ORIENT and every write is refused | `phase set plan`, `phase set agree`, wait for the human, `phase set execute`. A session that never set a phase is in ORIENT, even if it was working before the upgrade. |
| A task is in_progress under a session that is closed or was never started | `synthesist --force task reset --owned-by <session>`, then `task claim`. |
| A task is in_progress under a session that is open but silent | The refusal says when that session last wrote. Ask the human; if it is abandoned, release its tasks as above. |
| An open session nobody will return to | Release its tasks as above, then `synthesist session close <id>`. Anyone may close it. |
| A waiting or blocked task that is in fact finished | `task reset`, `task claim`, `task done`. |
| A pending task that was in fact done earlier | `task claim`, `task done`. |
| A done or cancelled task that needs more work | Add a new task, in PLAN or REPLAN. `done` and `cancelled` are final. |
| A task with gate=human | Ask the human, then `task claim --approved-by <name>`. |
| A task is in_progress with no owner | An older release did not record one. Any session in EXECUTE may complete it with `task done`; or `task reset`, then `task claim`, to own it first. |
| A task depends on a cancelled or missing task, or on itself | In PLAN or REPLAN, `task update <tree/spec> <id> --depends-on <ids>`. An empty value clears the list. `check` prints the exact command. |
| A task has acceptance criteria written under 3.0.x | They never ran before; `task done` now runs each one with `sh` in the directory you call it from. Read them with `task show` first. Some are descriptions, not commands: in PLAN or REPLAN, `task acceptance <tree/spec> <id> --clear`, then add real commands. |
| Acceptance criteria fail, or cannot run on this machine | Fix the failure, or `task done --skip-verify`; the skip is recorded on the task. |
| Claims sit under a tree or spec that was never created | `tree add <name> --description <text>`, `spec add <tree/spec> --goal <text>`, once. |
| A closed tree still needs work | `synthesist tree reopen <name>`. |
| A tree or spec was added twice | `tree close <name> --start-id <id>` for the extra tree head; `spec update <tree/spec>` with no fields for the spec. `check` prints the exact command. |
| One task id has several live heads | Two writers added a task under the same id, and commands reach only one. In PLAN or REPLAN, `synthesist task separate <tree/spec> <id>`: the oldest keeps the id, each other head gets a new one, nothing is merged. |
| A spec's agree snapshot is empty | 3.0.0 dropped it on `spec update`. Pin it again in PLAN or REPLAN with `spec update <tree/spec> --agree-snapshot <ids>`. |
| `illegal_transition`, `done_with_unmet_dependencies`, `dangling_link`, another user's `unstarted_session` | Nothing. They describe the past. |
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_one_piece_of_advice() {
        let mut kinds: Vec<&str> = ADVICE.iter().map(|a| a.kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), ADVICE.len());
        for advice in &ADVICE {
            assert!(!advice.action.is_empty());
            // Advice that needs no action says so first.
            assert_eq!(advice.action.starts_with("None"), !advice.needs_action);
        }
    }

    #[test]
    fn annotate_and_summary_use_the_advice() {
        let mut issues = vec![
            json!({"level": "warn", "kind": "orphan_tree", "message": "m"}),
            json!({"level": "warn", "kind": "illegal_transition", "message": "m"}),
            json!({"level": "warn", "kind": "illegal_transition", "message": "m"}),
            json!({"level": "error", "kind": "schema", "message": "m"}),
        ];
        annotate(&mut issues);
        assert_eq!(issues[0]["needs_action"], true);
        assert_eq!(issues[1]["needs_action"], false);
        assert!(issues[3].get("action").is_none());
        let summary = summary(&issues);
        assert_eq!(summary[0]["kind"], "orphan_tree");
        assert_eq!(summary[1]["count"], 2);
        assert_eq!(summary.as_array().unwrap().len(), 2);
    }
}

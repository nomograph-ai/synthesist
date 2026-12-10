//! Task lifecycle rules: the one place that decides whether a task
//! command may act on a task in its current state.
//!
//! Every writing task command calls into this module before it appends.
//! The rules judge a new write against the task's current live head
//! only; they never look at how the task got there, so an estate whose
//! history predates them keeps working.
//!
//! Transition table (`done` and `cancelled` are final):
//!
//! | Command              | Accepted from                           | Result      |
//! |----------------------|-----------------------------------------|-------------|
//! | claim                | pending                                 | in_progress |
//! | done                 | in_progress                             | done        |
//! | reset                | in_progress, blocked, waiting           | pending     |
//! | block                | pending, in_progress, waiting           | blocked     |
//! | wait                 | pending, in_progress, blocked           | waiting     |
//! | cancel               | pending, in_progress, blocked, waiting  | cancelled   |
//! | update, acceptance   | pending, in_progress, blocked, waiting  | (unchanged) |

use anyhow::{Result, bail};

/// A task command that writes a superseding Task claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    Claim,
    Done,
    Reset,
    Block,
    Wait,
    Cancel,
    Update,
    Acceptance,
}

const OPEN: &[&str] = &["pending", "in_progress", "blocked", "waiting"];

impl TaskAction {
    pub const ALL: [TaskAction; 8] = [
        TaskAction::Claim,
        TaskAction::Done,
        TaskAction::Reset,
        TaskAction::Block,
        TaskAction::Wait,
        TaskAction::Cancel,
        TaskAction::Update,
        TaskAction::Acceptance,
    ];

    /// The subcommand name, as typed after `synthesist task`.
    pub fn command(self) -> &'static str {
        match self {
            TaskAction::Claim => "claim",
            TaskAction::Done => "done",
            TaskAction::Reset => "reset",
            TaskAction::Block => "block",
            TaskAction::Wait => "wait",
            TaskAction::Cancel => "cancel",
            TaskAction::Update => "update",
            TaskAction::Acceptance => "acceptance",
        }
    }

    /// Statuses the command is accepted from.
    pub fn accepted_from(self) -> &'static [&'static str] {
        match self {
            TaskAction::Claim => &["pending"],
            TaskAction::Done => &["in_progress"],
            TaskAction::Reset => &["in_progress", "blocked", "waiting"],
            TaskAction::Block => &["pending", "in_progress", "waiting"],
            TaskAction::Wait => &["pending", "in_progress", "blocked"],
            TaskAction::Cancel | TaskAction::Update | TaskAction::Acceptance => OPEN,
        }
    }

    /// The status the command leaves the task in; `None` when it keeps
    /// the current one.
    pub fn resulting_status(self) -> Option<&'static str> {
        match self {
            TaskAction::Claim => Some("in_progress"),
            TaskAction::Done => Some("done"),
            TaskAction::Reset => Some("pending"),
            TaskAction::Block => Some("blocked"),
            TaskAction::Wait => Some("waiting"),
            TaskAction::Cancel => Some("cancelled"),
            TaskAction::Update | TaskAction::Acceptance => None,
        }
    }
}

/// The status a stored task counts as. A claim written without a status
/// is treated as `pending`.
pub fn effective_status(status: &str) -> &str {
    if status.is_empty() { "pending" } else { status }
}

/// Check `action` against the transition table. `path` is the full
/// `tree/spec/id` of the task and `status` its current live status.
pub fn check_transition(path: &str, status: &str, action: TaskAction) -> Result<()> {
    let status = effective_status(status);
    let accepted = action.accepted_from();
    if accepted.contains(&status) {
        return Ok(());
    }
    bail!(
        "task {path} is {status}; `task {}` is accepted only from: {}.{}",
        action.command(),
        accepted.join(", "),
        direction(path, status, action),
    );
}

/// The refusal for `task claim` on a task that is already in progress.
/// It says who holds the task, because what to do next depends on it.
/// `owner_state` describes the owning session, as for `check_owner`.
pub fn refuse_claim_of_held(
    path: &str,
    owner: Option<&str>,
    actor: &Actor<'_>,
    owner_state: impl FnOnce(&str) -> String,
) -> anyhow::Error {
    let (tree_spec, id) = path.rsplit_once('/').unwrap_or((path, ""));
    let next = match owner.filter(|o| !o.is_empty()) {
        Some(owner) if actor.session_id() == Some(owner) => format!(
            "It is already yours; run `synthesist task done {tree_spec} {id}` when the work \
             is finished."
        ),
        Some(owner) => format!(
            "It is held by session {owner}. {} To take it over, run \
             `synthesist --force task reset {tree_spec} {id}`, then claim it.",
            owner_state(owner)
        ),
        None => format!(
            "It has no owner (it was written by an older release): complete it with \
             `synthesist task done {tree_spec} {id}`, or run \
             `synthesist task reset {tree_spec} {id}` and claim it."
        ),
    };
    anyhow::anyhow!(
        "task {path} is in_progress; `task claim` is accepted only from: pending. {next}"
    )
}

/// What to do instead, for a command the transition table refused: the
/// commands that lead from `status` to one the command is accepted
/// from. Derived from the table, so it cannot drift from it.
fn direction(path: &str, status: &str, action: TaskAction) -> String {
    if matches!(status, "done" | "cancelled") {
        return format!(" A {status} task is final; add a new task instead.");
    }
    if action.resulting_status() == Some(status) {
        return format!(" The task is already {status}; there is nothing to do.");
    }
    let Some(steps) = route(status, action) else {
        return String::new();
    };
    let (tree_spec, id) = path.rsplit_once('/').unwrap_or((path, ""));
    let steps: Vec<String> = steps
        .iter()
        .map(|step| format!("`synthesist task {} {tree_spec} {id}`", step.command()))
        .collect();
    format!(
        " To get there, run {}; then run `task {}` again.",
        steps.join(", then "),
        action.command()
    )
}

/// The shortest sequence of `reset` and `claim` that takes a task from
/// `status` to a status `action` is accepted from. `None` when there is
/// none (the status is final).
fn route(status: &str, action: TaskAction) -> Option<Vec<TaskAction>> {
    const MOVES: [TaskAction; 2] = [TaskAction::Reset, TaskAction::Claim];
    let mut frontier: Vec<(&str, Vec<TaskAction>)> = vec![(status, Vec::new())];
    let mut seen = vec![status];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for (at, steps) in frontier {
            if action.accepted_from().contains(&at) {
                return Some(steps);
            }
            for step in MOVES {
                let Some(to) = step.resulting_status() else {
                    continue;
                };
                if step.accepted_from().contains(&at) && !seen.contains(&to) {
                    seen.push(to);
                    let mut longer = steps.clone();
                    longer.push(step);
                    next.push((to, longer));
                }
            }
        }
        frontier = next;
    }
    None
}

/// Whether some command moves a task from status `old` to `new` under
/// the transition table. Used to audit history written before the
/// rules existed; a step that keeps the status is legal when a
/// status-preserving command (update, acceptance) accepts it.
pub fn step_is_legal(old: &str, new: &str) -> bool {
    let (old, new) = (effective_status(old), effective_status(new));
    TaskAction::ALL.iter().any(|action| {
        action.accepted_from().contains(&old) && action.resulting_status().unwrap_or(old) == new
    })
}

/// Who is running a task command: the session it is attributed to and
/// whether `--force` was passed.
#[derive(Debug, Clone, Copy)]
pub struct Actor<'a> {
    pub session: &'a Option<String>,
    pub force: bool,
}

impl Actor<'_> {
    /// The session id, when one is set and non-empty.
    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref().filter(|s| !s.is_empty())
    }
}

/// Check that `actor` may act on a task owned by `owner`.
///
/// A task belongs to the session that claimed it until it is reset.
/// Another session's command on it is refused; `--force` takes the task
/// over. `claim` is exempt: it is how a task gets an owner. Returns
/// `true` when the write is a forced takeover. `owner_state` describes
/// the owning session ("is closed", "is still open", ...) for the
/// refusal message; it is only called when the command is refused.
pub fn check_owner(
    path: &str,
    owner: Option<&str>,
    action: TaskAction,
    actor: &Actor<'_>,
    owner_state: impl FnOnce(&str) -> String,
) -> Result<bool> {
    let Some(owner) = owner.filter(|o| !o.is_empty()) else {
        return Ok(false);
    };
    if action == TaskAction::Claim || actor.session_id() == Some(owner) {
        return Ok(false);
    }
    if actor.force {
        return Ok(true);
    }
    bail!(
        "task {path} already owned by {owner}; `task {}` is accepted only from the \
         owning session. {} Pass --force to take the task over.",
        action.command(),
        owner_state(owner),
    );
}

/// Check that every dependency of a task being claimed is done.
/// `deps` pairs each dependency id with its live status, `None` when no
/// such task exists. A cancelled dependency is unmet.
pub fn check_dependencies(path: &str, deps: &[(String, Option<String>)]) -> Result<()> {
    let unmet: Vec<String> = deps
        .iter()
        .filter(|(_, status)| status.as_deref() != Some("done"))
        .map(|(id, status)| match status.as_deref() {
            Some(s) => format!("dependency {id} is {}, not done", effective_status(s)),
            None => format!("dependency {id} does not exist"),
        })
        .collect();
    if unmet.is_empty() {
        return Ok(());
    }
    bail!(
        "task {path} cannot be claimed: {}. `task claim` is accepted only when every \
         dependency is done; complete them first, or change the list with \
         `synthesist task update <tree/spec> <id> --depends-on <ids>`.",
        unmet.join("; "),
    );
}

/// Check the human gate on a task being claimed. A task with
/// `gate=human` needs the name of the person who approved it; the
/// caller records that name on the claim. `--force` does not lift this.
pub fn check_gate(path: &str, gate: Option<&str>, approved_by: Option<&str>) -> Result<()> {
    if gate != Some("human") || approved_by.is_some_and(|a| !a.trim().is_empty()) {
        return Ok(());
    }
    bail!(
        "task {path} has gate=human; `task claim` is accepted only with \
         --approved-by <name>, naming the person who approved starting it. \
         Stop and ask the human; do not supply a name yourself."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `check_owner` with a fixed description of the owning session.
    fn own(path: &str, owner: Option<&str>, action: TaskAction, actor: &Actor<'_>) -> Result<bool> {
        check_owner(path, owner, action, actor, |id| {
            format!("Session {id} is closed, so it will not finish the task.")
        })
    }

    const STATUSES: [&str; 6] = [
        "pending",
        "in_progress",
        "done",
        "blocked",
        "waiting",
        "cancelled",
    ];

    #[test]
    fn table_matches_the_agreed_rules() {
        // One row per action, one column per status in STATUSES order.
        let expected: [(TaskAction, [bool; 6]); 8] = [
            (TaskAction::Claim, [true, false, false, false, false, false]),
            (TaskAction::Done, [false, true, false, false, false, false]),
            (TaskAction::Reset, [false, true, false, true, true, false]),
            (TaskAction::Block, [true, true, false, false, true, false]),
            (TaskAction::Wait, [true, true, false, true, false, false]),
            (TaskAction::Cancel, [true, true, false, true, true, false]),
            (TaskAction::Update, [true, true, false, true, true, false]),
            (
                TaskAction::Acceptance,
                [true, true, false, true, true, false],
            ),
        ];
        for (action, row) in expected {
            for (status, allowed) in STATUSES.iter().zip(row) {
                assert_eq!(
                    check_transition("k/s/t1", status, action).is_ok(),
                    allowed,
                    "{action:?} from {status}"
                );
            }
        }
    }

    #[test]
    fn refusals_give_the_commands_that_lead_there() {
        let err = |status, action| {
            check_transition("k/s/t1", status, action)
                .unwrap_err()
                .to_string()
        };
        assert!(
            err("waiting", TaskAction::Done).ends_with(
                "To get there, run `synthesist task reset k/s t1`, then \
                 `synthesist task claim k/s t1`; then run `task done` again."
            ),
            "{}",
            err("waiting", TaskAction::Done)
        );
        assert!(err("blocked", TaskAction::Done).contains("task reset k/s t1`, then"));
        assert!(
            err("blocked", TaskAction::Claim)
                .ends_with("run `synthesist task reset k/s t1`; then run `task claim` again.")
        );
        for (status, action) in [
            ("in_progress", TaskAction::Claim),
            ("pending", TaskAction::Reset),
            ("blocked", TaskAction::Block),
            ("waiting", TaskAction::Wait),
        ] {
            assert!(
                err(status, action).ends_with(&format!(
                    "The task is already {status}; there is nothing to do."
                )),
                "{action:?} from {status}"
            );
        }
        assert!(err("done", TaskAction::Done).ends_with("add a new task instead."));
    }

    /// Following the printed route always ends in a status the command
    /// is accepted from, for every refused cell that has a route.
    #[test]
    fn every_route_ends_where_the_command_is_accepted() {
        for action in TaskAction::ALL {
            for status in STATUSES {
                let Some(steps) = route(status, action) else {
                    assert!(
                        matches!(status, "done" | "cancelled"),
                        "{action:?} from {status}"
                    );
                    continue;
                };
                let mut at = status;
                for step in steps {
                    assert!(step.accepted_from().contains(&at));
                    at = step.resulting_status().unwrap();
                }
                assert!(
                    action.accepted_from().contains(&at),
                    "{action:?} from {status}"
                );
            }
        }
    }

    #[test]
    fn claim_of_a_held_task_names_the_holder() {
        let me = Some("me".to_string());
        let closed = |id: &str| format!("Session {id} is closed, so it will not finish the task.");
        let say = |owner| {
            refuse_claim_of_held("k/s/t1", owner, &actor(&me, false), closed).to_string()
        };
        assert_eq!(
            say(None),
            "task k/s/t1 is in_progress; `task claim` is accepted only from: pending. It has \
             no owner (it was written by an older release): complete it with `synthesist task \
             done k/s t1`, or run `synthesist task reset k/s t1` and claim it."
        );
        assert!(say(Some("")).contains("It has no owner"));
        assert!(say(Some("me")).ends_with(
            "It is already yours; run `synthesist task done k/s t1` when the work is finished."
        ));
        assert!(say(Some("gone")).ends_with(
            "It is held by session gone. Session gone is closed, so it will not finish the \
             task. To take it over, run `synthesist --force task reset k/s t1`, then claim it."
        ));
    }

    #[test]
    fn terminal_statuses_accept_nothing() {
        for action in TaskAction::ALL {
            assert!(check_transition("k/s/t1", "done", action).is_err());
            assert!(check_transition("k/s/t1", "cancelled", action).is_err());
        }
    }

    #[test]
    fn error_names_path_status_and_accepted_statuses() {
        let err = check_transition("k/s/t1", "done", TaskAction::Cancel)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "task k/s/t1 is done; `task cancel` is accepted only from: \
             pending, in_progress, blocked, waiting. A done task is final; add a new task instead."
        );
        let err = check_transition("k/s/t1", "pending", TaskAction::Done)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "task k/s/t1 is pending; `task done` is accepted only from: in_progress. \
             To get there, run `synthesist task claim k/s t1`; then run `task done` again."
        );
    }

    #[test]
    fn step_legality_follows_the_table() {
        assert!(step_is_legal("pending", "in_progress"));
        assert!(step_is_legal("in_progress", "done"));
        assert!(step_is_legal("blocked", "pending"));
        assert!(step_is_legal("in_progress", "in_progress"));
        assert!(step_is_legal("", "in_progress"));
        assert!(!step_is_legal("pending", "done"));
        assert!(!step_is_legal("done", "cancelled"));
        assert!(!step_is_legal("done", "done"));
        assert!(!step_is_legal("cancelled", "pending"));
        assert!(step_is_legal("pending", "pending"));
    }

    #[test]
    fn missing_status_counts_as_pending() {
        assert!(check_transition("k/s/t1", "", TaskAction::Claim).is_ok());
        assert!(check_transition("k/s/t1", "", TaskAction::Done).is_err());
    }

    fn actor(session: &Option<String>, force: bool) -> Actor<'_> {
        Actor { session, force }
    }

    #[test]
    fn owner_rules() {
        let me = Some("me".to_string());
        let nobody = None;
        // Unowned tasks and the owner's own tasks pass.
        assert!(!own("p", None, TaskAction::Done, &actor(&me, false)).unwrap());
        assert!(!own("p", Some(""), TaskAction::Done, &actor(&me, false)).unwrap());
        assert!(!own("p", Some("me"), TaskAction::Done, &actor(&me, false)).unwrap());
        // Claim never checks the previous owner.
        assert!(!own("p", Some("x"), TaskAction::Claim, &actor(&me, false)).unwrap());
        // Everything else on another session's task is refused...
        for action in TaskAction::ALL {
            if action == TaskAction::Claim {
                continue;
            }
            let err = own("k/s/t1", Some("x"), action, &actor(&me, false))
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("task k/s/t1 already owned by x; "), "{err}");
            assert!(own("p", Some("x"), action, &actor(&nobody, false)).is_err());
            // ...unless forced, which is reported as a takeover.
            assert!(own("p", Some("x"), action, &actor(&me, true)).unwrap());
        }
    }

    #[test]
    fn dependency_rules() {
        let dep = |id: &str, status: Option<&str>| (id.to_string(), status.map(String::from));
        assert!(check_dependencies("p", &[]).is_ok());
        assert!(check_dependencies("p", &[dep("t1", Some("done"))]).is_ok());
        let err = check_dependencies(
            "k/s/t4",
            &[
                dep("t1", Some("done")),
                dep("t2", Some("pending")),
                dep("t3", Some("cancelled")),
                dep("t9", None),
            ],
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with(
                "task k/s/t4 cannot be claimed: dependency t2 is pending, not done; \
                 dependency t3 is cancelled, not done; dependency t9 does not exist."
            ),
            "{err}"
        );
    }

    #[test]
    fn gate_rules() {
        assert!(check_gate("p", None, None).is_ok());
        assert!(check_gate("p", Some("human"), Some("josh")).is_ok());
        assert!(check_gate("p", Some("human"), None).is_err());
        assert!(check_gate("p", Some("human"), Some("  ")).is_err());
    }
}

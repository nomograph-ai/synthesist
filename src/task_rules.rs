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
    #[cfg(test)]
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
    let hint = match status {
        "done" | "cancelled" => format!(" A {status} task is final; add a new task instead."),
        _ => String::new(),
    };
    bail!(
        "task {path} is {status}; `task {}` is accepted only from: {}.{hint}",
        action.command(),
        accepted.join(", "),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "task k/s/t1 is pending; `task done` is accepted only from: in_progress."
        );
    }

    #[test]
    fn missing_status_counts_as_pending() {
        assert!(check_transition("k/s/t1", "", TaskAction::Claim).is_ok());
        assert!(check_transition("k/s/t1", "", TaskAction::Done).is_err());
    }
}

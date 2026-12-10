//! Workflow phase rules: which phase may follow which, and which writes
//! each phase accepts.
//!
//! Transition graph (a session with no Phase claim is in ORIENT):
//!
//! ```text
//! orient -> plan -> agree -> execute <-> reflect -> replan -> agree
//!                            execute, reflect -> report (end)
//! ```
//!
//! `--force` lifts both the transition graph and the per-phase write
//! table, with one exception: EXECUTE is entered only from AGREE or
//! REFLECT, forced or not, so no session reaches EXECUTE without having
//! passed AGREE.
//!
//! Write table (`outcome add` is accepted in every phase; `session`,
//! `phase` and `import` commands are not subject to it):
//!
//! | Phase   | Accepted writes                                              |
//! |---------|--------------------------------------------------------------|
//! | orient  | none                                                         |
//! | plan    | all except task claim, done, block                           |
//! | agree   | none                                                         |
//! | execute | all except spec add; task add, cancel, update, acceptance    |
//! | reflect | all except task claim, done, update, acceptance, add, cancel |
//! | replan  | all except task claim, done                                  |
//! | report  | discovery add, spec update                                   |

use anyhow::{Result, bail};

use crate::cmd_phase::Phase;

pub const ALL_PHASES: [Phase; 7] = [
    Phase::Orient,
    Phase::Plan,
    Phase::Agree,
    Phase::Execute,
    Phase::Reflect,
    Phase::Replan,
    Phase::Report,
];

/// Check the transition `current -> target`. `current` is ORIENT for a
/// session that has never set a phase.
pub fn check_transition(current: Phase, target: Phase, force: bool) -> Result<()> {
    if current.can_transition_to(target) {
        return Ok(());
    }
    let enters_execute_unagreed =
        target == Phase::Execute && !matches!(current, Phase::Agree | Phase::Reflect);
    if force && !enters_execute_unagreed {
        return Ok(());
    }
    let valid: Vec<&str> = current
        .valid_transitions()
        .iter()
        .map(|p| p.as_str())
        .collect();
    let valid = if valid.is_empty() {
        "none".to_string()
    } else {
        valid.join(", ")
    };
    let note = if enters_execute_unagreed {
        ". EXECUTE is entered only from agree or reflect; --force does not skip AGREE"
    } else {
        ""
    };
    bail!(
        "invalid phase transition: {} -> {} (valid: {valid}){note}. {}",
        current.as_str(),
        target.as_str(),
        transition_direction(current, target),
    );
}

/// The shortest sequence of legal transitions from `from` to a phase
/// satisfying `wanted`, both ends included. `None` when no such phase
/// can be reached.
fn route(from: Phase, wanted: impl Fn(Phase) -> bool) -> Option<Vec<Phase>> {
    let mut frontier = vec![vec![from]];
    let mut seen = vec![from];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for path in frontier {
            let at = *path.last().expect("paths are never empty");
            if wanted(at) {
                return Some(path);
            }
            for to in at.valid_transitions() {
                if !seen.contains(to) {
                    seen.push(*to);
                    let mut longer = path.clone();
                    longer.push(*to);
                    next.push(longer);
                }
            }
        }
        frontier = next;
    }
    None
}

fn arrows(path: &[Phase]) -> String {
    path.iter()
        .map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join(" -> ")
}

const AGREE_NOTE: &str = " AGREE is the human's approval of the plan: present it and wait \
                          for their answer before `phase set execute`.";
const NEW_SESSION_NOTE: &str = "start a new session to continue \
                                (`synthesist session start <id>`).";

/// What to do instead of a refused transition: the legal sequence of
/// phases that reaches the target.
fn transition_direction(current: Phase, target: Phase) -> String {
    if current == target {
        return format!("The session is already in {}.", current.as_str());
    }
    match route(current, |p| p == target) {
        Some(path) => {
            let through_agree = path[1..].contains(&Phase::Agree);
            format!(
                "Legal path: {}, one `synthesist phase set <phase>` at a time.{}",
                arrows(&path),
                if through_agree { AGREE_NOTE } else { "" }
            )
        }
        None => format!(
            "No path leads from {} to {} in this session; {NEW_SESSION_NOTE}",
            current.as_str(),
            target.as_str()
        ),
    }
}

/// How to reach a phase that accepts `<top> <sub>` from `phase`.
fn write_direction(phase: Phase, top: &str, sub: &str) -> String {
    match route(phase, |p| accepts(p, top, sub)) {
        Some(path) => {
            let goal = *path.last().expect("paths are never empty");
            let replans = matches!(goal, Phase::Plan | Phase::Replan)
                && matches!(phase, Phase::Agree | Phase::Execute | Phase::Reflect);
            let note = if replans {
                " That changes the agreed plan, so the human must agree again before \
                 work resumes (replan -> agree -> execute)."
            } else if path[1..].contains(&Phase::Agree) {
                AGREE_NOTE
            } else {
                ""
            };
            format!(" Path from here: {}.{note}", arrows(&path))
        }
        None => format!(
            " No phase reachable from {} accepts it; {NEW_SESSION_NOTE}",
            phase.as_str()
        ),
    }
}

/// Whether `phase` accepts the write `<top> <sub>` (e.g. `task claim`).
pub fn accepts(phase: Phase, top: &str, sub: &str) -> bool {
    if top == "outcome" {
        return true;
    }
    let task = |subs: &[&str]| top == "task" && subs.contains(&sub);
    match phase {
        Phase::Orient | Phase::Agree => false,
        Phase::Plan => !task(&["claim", "done", "block"]),
        Phase::Execute => {
            !(task(&["add", "cancel", "update", "acceptance", "separate"])
                || (top == "spec" && sub == "add"))
        }
        // REFLECT can return straight to EXECUTE, so nothing that changes
        // the task plan is accepted here: that goes through REPLAN and
        // AGREE. Reset, block and wait only record what happened.
        Phase::Reflect => !task(&[
            "claim",
            "done",
            "update",
            "acceptance",
            "add",
            "cancel",
            "separate",
        ]),
        Phase::Replan => !task(&["claim", "done"]),
        Phase::Report => matches!((top, sub), ("discovery", "add") | ("spec", "update")),
    }
}

/// Check the write `<top> <sub>` against the phase's write table.
pub fn check_write(phase: Phase, top: &str, sub: &str) -> Result<()> {
    if accepts(phase, top, sub) {
        return Ok(());
    }
    let accepted_in: Vec<&str> = ALL_PHASES
        .iter()
        .filter(|p| accepts(**p, top, sub))
        .map(|p| p.as_str())
        .collect();
    let name = phase.as_str();
    let upper = name.to_uppercase();
    let command = format!("{top} {sub}");
    let command = command.trim();
    let extra = match phase {
        Phase::Agree => {
            " AGREE accepts no writes: present the plan and wait for human approval. \
             Pin the agree snapshot while still in PLAN \
             (`synthesist spec update <tree/spec> --agree-snapshot ...`)."
        }
        _ => "",
    };
    bail!(
        "phase violation ({name}): `{command}` is not accepted in {upper}; \
         it is accepted in: {}.{extra}{} Change phase with `synthesist phase set <phase>`, \
         or pass --force to override the phase gate.",
        accepted_in.join(", "),
        write_direction(phase, top, sub),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use Phase::*;

    #[test]
    fn refused_transitions_print_the_legal_path() {
        let err = |from, to| check_transition(from, to, true).unwrap_err().to_string();
        // Resuming agreed work in a fresh session.
        let resume = err(Orient, Execute);
        assert!(
            resume.contains("Legal path: orient -> plan -> agree -> execute, one"),
            "{resume}"
        );
        assert!(
            resume.contains("AGREE is the human's approval of the plan"),
            "{resume}"
        );
        assert!(
            err(Replan, Execute).contains("Legal path: replan -> agree -> execute"),
            "{}",
            err(Replan, Execute)
        );
        assert!(err(Execute, Execute).ends_with("The session is already in execute."));
        assert!(err(Report, Execute).contains("No path leads from report to execute"));

        let unforced = check_transition(Execute, Replan, false)
            .unwrap_err()
            .to_string();
        assert!(
            unforced.ends_with("Legal path: execute -> reflect -> replan, one `synthesist phase set <phase>` at a time."),
            "{unforced}"
        );
    }

    #[test]
    fn refused_writes_print_the_path_to_a_phase_that_accepts_them() {
        let err = |phase, sub| check_write(phase, "task", sub).unwrap_err().to_string();
        let change = err(Execute, "update");
        assert!(
            change.contains(
                "Path from here: execute -> reflect -> replan. That changes the agreed plan, \
                 so the human must agree again before work resumes (replan -> agree -> execute)."
            ),
            "{change}"
        );
        assert!(err(Reflect, "add").contains("Path from here: reflect -> replan."));
        let claim = err(Orient, "claim");
        assert!(
            claim.contains("Path from here: orient -> plan -> agree -> execute. AGREE is"),
            "{claim}"
        );
        assert!(err(Replan, "done").contains("Path from here: replan -> agree -> execute."));
        assert!(err(Report, "claim").contains("No phase reachable from report accepts it"));
    }

    #[test]
    fn unforced_transitions_follow_the_graph() {
        let edges: [(Phase, &[Phase]); 7] = [
            (Orient, &[Plan]),
            (Plan, &[Agree]),
            (Agree, &[Execute]),
            (Execute, &[Reflect, Report]),
            (Reflect, &[Execute, Replan, Report]),
            (Replan, &[Agree]),
            (Report, &[]),
        ];
        for (from, allowed) in edges {
            for to in ALL_PHASES {
                assert_eq!(
                    check_transition(from, to, false).is_ok(),
                    allowed.contains(&to),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn force_lifts_every_edge_except_unagreed_execute() {
        for from in ALL_PHASES {
            for to in ALL_PHASES {
                let expected = to != Execute || matches!(from, Agree | Reflect);
                assert_eq!(
                    check_transition(from, to, true).is_ok(),
                    expected,
                    "forced {from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn transition_errors_name_both_phases_and_the_valid_targets() {
        let err = check_transition(Plan, Execute, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("invalid phase transition: plan -> execute (valid: agree)"),
            "{err}"
        );
        let err = check_transition(Orient, Execute, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--force does not skip AGREE"), "{err}");
        let err = check_transition(Report, Plan, false)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "invalid phase transition: report -> plan (valid: none). No path leads from report to \
             plan in this session; start a new session to continue \
             (`synthesist session start <id>`)."
        );
    }

    const WRITES: [(&str, &str); 15] = [
        ("tree", "add"),
        ("tree", "close"),
        ("spec", "add"),
        ("spec", "update"),
        ("task", "add"),
        ("task", "update"),
        ("task", "claim"),
        ("task", "done"),
        ("task", "reset"),
        ("task", "block"),
        ("task", "wait"),
        ("task", "cancel"),
        ("task", "acceptance"),
        ("discovery", "add"),
        ("campaign", "add"),
    ];

    /// The full command-by-phase table, one row per phase; each row
    /// lists the writes that phase refuses.
    #[test]
    fn write_table_matches_the_agreed_rules() {
        let refused: [(Phase, &[(&str, &str)]); 7] = [
            (Orient, &WRITES),
            (
                Plan,
                &[("task", "claim"), ("task", "done"), ("task", "block")],
            ),
            (Agree, &WRITES),
            (
                Execute,
                &[
                    ("spec", "add"),
                    ("task", "add"),
                    ("task", "cancel"),
                    ("task", "update"),
                    ("task", "acceptance"),
                ],
            ),
            (
                Reflect,
                &[
                    ("task", "claim"),
                    ("task", "done"),
                    ("task", "update"),
                    ("task", "acceptance"),
                    ("task", "add"),
                    ("task", "cancel"),
                ],
            ),
            (Replan, &[("task", "claim"), ("task", "done")]),
            (
                Report,
                &[
                    ("tree", "add"),
                    ("tree", "close"),
                    ("spec", "add"),
                    ("task", "add"),
                    ("task", "update"),
                    ("task", "claim"),
                    ("task", "done"),
                    ("task", "reset"),
                    ("task", "block"),
                    ("task", "wait"),
                    ("task", "cancel"),
                    ("task", "acceptance"),
                    ("campaign", "add"),
                ],
            ),
        ];
        for (phase, refused) in refused {
            for write in WRITES {
                assert_eq!(
                    accepts(phase, write.0, write.1),
                    !refused.contains(&write),
                    "{phase:?}: {} {}",
                    write.0,
                    write.1
                );
            }
            assert!(accepts(phase, "outcome", "add"), "{phase:?}: outcome add");
        }
    }

    #[test]
    fn task_done_only_in_execute_and_plan_edits_only_in_plan_and_replan() {
        for phase in ALL_PHASES {
            assert_eq!(accepts(phase, "task", "done"), phase == Execute);
            for sub in ["update", "acceptance"] {
                assert_eq!(
                    accepts(phase, "task", sub),
                    matches!(phase, Plan | Replan),
                    "{phase:?}: task {sub}"
                );
            }
        }
    }

    #[test]
    fn write_errors_name_the_phase_command_and_where_it_is_accepted() {
        let err = check_write(Plan, "task", "claim").unwrap_err().to_string();
        assert!(
            err.starts_with(
                "phase violation (plan): `task claim` is not accepted in PLAN; \
                 it is accepted in: execute."
            ),
            "{err}"
        );
        let err = check_write(Report, "task", "add").unwrap_err().to_string();
        assert!(err.contains("it is accepted in: plan, replan."), "{err}");
        let err = check_write(Agree, "spec", "update")
            .unwrap_err()
            .to_string();
        assert!(err.contains("--agree-snapshot"), "{err}");
    }
}

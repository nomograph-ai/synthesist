//! `--search` matching.
//!
//! PROVISIONAL: the search semantics are awaiting the owner's sign-off.
//! The matching rule lives in exactly one function, [`matches`]; which
//! fields are searched per node kind lives in [`search`]. Change either
//! without touching filtering or projection.

use std::collections::HashMap;

use super::build::Graph;
use super::ids;

/// The matching rule: case-insensitive substring over each named field.
/// Returns the names of the fields that matched, in input order. An
/// empty query matches nothing.
pub fn matches(fields: &[(&str, Option<&str>)], query: &str) -> Vec<String> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    fields
        .iter()
        .filter(|(_, text)| text.is_some_and(|t| t.to_lowercase().contains(&q)))
        .map(|(name, _)| (*name).to_string())
        .collect()
}

/// Matched fields per node id, for every node with at least one match.
///
/// Searched fields: tree label/description; spec label/goal; task
/// label/task_id/description; and, only when `include_discoveries`,
/// discovery finding/impact/action. A discovery match also marks its
/// parent spec with `discovery:<d-id>/<field>`.
pub fn search(
    graph: &Graph,
    query: &str,
    include_discoveries: bool,
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let mut put = |id: &str, fields: Vec<String>| {
        if !fields.is_empty() {
            out.entry(id.to_string()).or_default().extend(fields);
        }
    };
    for tree in &graph.trees {
        let desc = tree.rec.as_ref().and_then(|r| r.description.as_deref());
        put(
            &tree.node_id,
            matches(&[("label", Some(&tree.name)), ("description", desc)], query),
        );
        for spec in &tree.specs {
            let goal = spec.rec.as_ref().and_then(|r| r.goal.as_deref());
            put(
                &spec.node_id,
                matches(&[("label", Some(&spec.id)), ("goal", goal)], query),
            );
            for task in &spec.tasks {
                let r = &task.rec;
                put(
                    &task.node_id,
                    matches(
                        &[
                            ("label", r.summary.as_deref()),
                            ("task_id", Some(&r.id)),
                            ("description", r.description.as_deref()),
                        ],
                        query,
                    ),
                );
            }
            if include_discoveries {
                for d in &spec.discoveries {
                    let fields = matches(
                        &[
                            ("finding", d.finding.as_deref()),
                            ("impact", d.impact.as_deref()),
                            ("action", d.action.as_deref()),
                        ],
                        query,
                    );
                    let on_spec: Vec<String> = fields
                        .iter()
                        .map(|f| format!("discovery:{}/{f}", ids::encode_segment(&d.id)))
                        .collect();
                    put(&ids::disc_id(&spec.tree, &spec.id, &d.id), fields);
                    put(&spec.node_id, on_spec);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_is_case_insensitive_substring() {
        let f = [("label", Some("Fix the Parser")), ("description", None)];
        assert_eq!(matches(&f, "parser"), vec!["label"]);
        assert_eq!(matches(&f, "PARS"), vec!["label"]);
        assert!(matches(&f, "lexer").is_empty());
        assert!(matches(&f, "").is_empty());
    }

    #[test]
    fn reports_every_matching_field() {
        let f = [("label", Some("auth")), ("goal", Some("oauth flow"))];
        assert_eq!(matches(&f, "auth"), vec!["label", "goal"]);
    }
}

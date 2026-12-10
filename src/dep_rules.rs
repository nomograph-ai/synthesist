//! Rules for a task's `depends_on` list.
//!
//! One place decides what a dependency list may contain; `task add` and
//! `task update` both consult it before writing. A list is refused when
//! it names the task itself, names a task that does not exist in the
//! spec, or closes a cycle. There is no override.
//!
//! [`cycles`] finds loops already present in a spec, for `synthesist
//! check` to warn about.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde_json::Value;

/// Dependency edges of one spec: task id -> the ids it depends on.
pub type Graph = BTreeMap<String, Vec<String>>;

/// Build the dependency graph of a spec from its live task properties.
pub fn graph_of<'a>(tasks: impl IntoIterator<Item = &'a Value>) -> Graph {
    let mut graph = Graph::new();
    for props in tasks {
        let Some(id) = props.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let deps = props
            .get("depends_on")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str().map(str::to_string))
            .collect();
        graph.insert(id.to_string(), deps);
    }
    graph
}

/// Refuse `deps` as the dependency list of `task_id` unless every entry
/// is another existing task of the spec and no entry leads back to
/// `task_id`. `graph` is the spec as it stands, without the new list.
pub fn check(tree: &str, spec: &str, task_id: &str, deps: &[String], graph: &Graph) -> Result<()> {
    let path = format!("{tree}/{spec}/{task_id}");
    if deps.iter().any(|d| d == task_id) {
        bail!(
            "task {path} cannot depend on itself; \
             `--depends-on` accepts only ids of other tasks in {tree}/{spec}."
        );
    }
    let missing: Vec<&str> = deps
        .iter()
        .filter(|d| !graph.contains_key(d.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        bail!(
            "task {path} cannot depend on {}: {} not exist in {tree}/{spec}. \
             `--depends-on` accepts only ids of existing tasks; \
             list them with `synthesist task list {tree}/{spec}`.",
            missing.join(", "),
            if missing.len() == 1 {
                "it does"
            } else {
                "they do"
            },
        );
    }
    for dep in deps {
        if let Some(route) = route(graph, dep, task_id) {
            // route is dep -> ... -> task_id; the new edge closes it.
            let mut cycle = vec![task_id.to_string()];
            cycle.extend(route);
            bail!(
                "task {path} cannot depend on {dep}: that would close the cycle {}. \
                 `--depends-on` accepts only tasks that do not already depend on {task_id}.",
                cycle.join(" -> ")
            );
        }
    }
    Ok(())
}

/// The dependency route from `from` to `to`, both ends included, if
/// `from` depends on `to` directly or through other tasks.
fn route(graph: &Graph, from: &str, to: &str) -> Option<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![vec![from.to_string()]];
    while let Some(path) = stack.pop() {
        let node = path.last().expect("paths are never empty");
        if node == to {
            return Some(path);
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        for next in graph.get(node).into_iter().flatten() {
            let mut longer = path.clone();
            longer.push(next.clone());
            stack.push(longer);
        }
    }
    None
}

/// Every dependency cycle in `graph`, each reported once, starting at
/// its smallest id and ending where it began (`[t1, t2, t1]`).
pub fn cycles(graph: &Graph) -> Vec<Vec<String>> {
    let mut found: BTreeSet<Vec<String>> = BTreeSet::new();
    for id in graph.keys() {
        for dep in &graph[id] {
            let Some(back) = route(graph, dep, id) else {
                continue;
            };
            // id -> dep -> ... -> id, rotated to start at the smallest.
            let mut ring = vec![id.clone()];
            ring.extend(back[..back.len() - 1].iter().cloned());
            let start = (0..ring.len()).min_by_key(|i| &ring[*i]).unwrap_or(0);
            ring.rotate_left(start);
            ring.push(ring[0].clone());
            found.insert(ring);
        }
    }
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graph(edges: &[(&str, &[&str])]) -> Graph {
        graph_of(
            &edges
                .iter()
                .map(|(id, deps)| json!({"id": id, "depends_on": deps}))
                .collect::<Vec<_>>(),
        )
    }

    fn deps(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn accepts_a_diamond() {
        let g = graph(&[("t1", &[]), ("t2", &["t1"]), ("t3", &["t1"])]);
        check("k", "s", "t4", &deps(&["t2", "t3"]), &g).unwrap();
        check("k", "s", "t2", &deps(&["t1"]), &g).unwrap();
        check("k", "s", "t2", &[], &g).unwrap();
    }

    #[test]
    fn refuses_self_dependency() {
        let g = graph(&[("t1", &[])]);
        let err = check("k", "s", "t1", &deps(&["t1"]), &g)
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("task k/s/t1 cannot depend on itself"),
            "{err}"
        );
    }

    #[test]
    fn refuses_missing_ids_naming_all_of_them() {
        let g = graph(&[("t1", &[])]);
        let err = check("k", "s", "t2", &deps(&["t1", "t8", "t9"]), &g)
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("task k/s/t2 cannot depend on t8, t9: they do not exist in k/s."),
            "{err}"
        );
        let err = check("k", "s", "t2", &deps(&["t8"]), &g)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cannot depend on t8: it does not exist in k/s."),
            "{err}"
        );
    }

    #[test]
    fn refuses_a_cycle_and_prints_the_loop() {
        let g = graph(&[("t1", &[]), ("t2", &["t1"]), ("t3", &["t2"])]);
        let err = check("k", "s", "t1", &deps(&["t3"]), &g)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cannot depend on t3: that would close the cycle t1 -> t3 -> t2 -> t1."),
            "{err}"
        );
    }

    #[test]
    fn finds_each_existing_cycle_once() {
        let g = graph(&[
            ("t1", &["t3"]),
            ("t2", &["t1"]),
            ("t3", &["t2"]),
            ("t4", &["t1"]),
            ("t5", &["t6"]),
            ("t6", &["t5"]),
            ("t7", &[]),
        ]);
        assert_eq!(
            cycles(&g),
            vec![deps(&["t1", "t3", "t2", "t1"]), deps(&["t5", "t6", "t5"])]
        );
        assert!(cycles(&graph(&[("t1", &[]), ("t2", &["t1"])])).is_empty());
    }
}

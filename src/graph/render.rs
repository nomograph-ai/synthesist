//! Output formats for a projected [`Document`].
//!
//! Every format consumes the same document, so the projection never
//! changes shape per format. Each renderer is a pure function
//! `Document -> String` in its own file.

use anyhow::{Context, Result};

use super::labels::shorten;
use super::model::{Document, Match};
use super::{render_dot, render_html, render_mermaid};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Html,
    Dot,
    Mermaid,
}

impl Format {
    /// Every accepted `--format` value, for CLI validation and help.
    pub const NAMES: &'static [&'static str] = &["json", "html", "dot", "mermaid"];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "json" => Some(Format::Json),
            "html" => Some(Format::Html),
            "dot" => Some(Format::Dot),
            "mermaid" => Some(Format::Mermaid),
            _ => None,
        }
    }
}

/// Render `doc` in `format`. The returned string has no trailing newline.
pub fn render(doc: &Document, format: Format) -> Result<String> {
    match format {
        Format::Json => serde_json::to_string(doc).context("serialize graph document"),
        Format::Html => render_html::render(doc),
        Format::Dot => Ok(render_dot::render(doc)),
        Format::Mermaid => render_mermaid::render(doc),
    }
}

/// How to select less, for every message about size. Name a new
/// narrowing option here.
pub(super) const NARROW: &str = "Narrow it with --spec <tree/spec>, --tree <name>, \
     --task-status, --ready, --gated, --search <text> --search-mode filter, or --no-ghosts";

/// Above this many task nodes a DOT drawing is too large to read:
/// Graphviz still lays it out, so it is a warning and not a limit.
pub const DOT_WARN_TASK_NODES: usize = 500;

/// Task nodes in the document, ghosts included: each is drawn.
pub(super) fn task_nodes(doc: &Document) -> usize {
    doc.nodes.iter().filter(|n| n.kind() == "task").count()
}

/// A warning for stderr when `format` will render `doc` but a person
/// will hardly be able to read the drawing.
pub fn size_warning(doc: &Document, format: Format) -> Option<String> {
    let n = task_nodes(doc);
    (format == Format::Dot && n > DOT_WARN_TASK_NODES).then(|| {
        format!(
            "this selection has {n} task nodes (ghosts included); above {DOT_WARN_TASK_NODES}, \
             a drawing made from --format dot is usually too large to read. {NARROW}; or use \
             --format html"
        )
    })
}

/// The text that marks a `--search` match in the text formats, naming the
/// matched fields since the diagram may not show them. `None` for a node
/// that does not match, and in `--search-mode filter`, where the
/// selection itself is the answer.
pub(super) fn match_mark(doc: &Document, matched: Option<&Match>) -> Option<String> {
    let m = matched.filter(|m| m.matched)?;
    if doc.filters["search_mode"] == "filter" {
        return None;
    }
    Some(format!("★ match: {}", shorten(&m.fields.join(", "), 40)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dot_above_the_threshold_warns() {
        let at = fixtures::wide(DOT_WARN_TASK_NODES);
        let over = fixtures::wide(DOT_WARN_TASK_NODES + 1);
        assert_eq!(size_warning(&at, Format::Dot), None);
        for f in [Format::Json, Format::Html, Format::Mermaid] {
            assert_eq!(size_warning(&over, f), None, "{f:?}");
        }
        let w = size_warning(&over, Format::Dot).unwrap();
        assert!(w.contains("501 task nodes") && w.contains(NARROW), "{w}");
    }
}

/// Small hand-built documents for the renderer unit tests.
#[cfg(test)]
pub(crate) mod fixtures {
    use serde_json::Value;

    use crate::graph::build::tests::task;
    use crate::graph::load::{Meta, Records, SpecRec, TaskRec, TreeRec};
    use crate::graph::model::{Document, EstateInfo};
    use crate::graph::{Options, project_records};

    /// A label that tries to break out of every output format.
    pub const HOSTILE: &str = "</script><img src=x onerror=alert(1)> \"q\" \\back\nnew\u{2028}line # & `tick` [x] {y} |z| --> end";

    fn in_tree(tree: &str, mut t: TaskRec) -> TaskRec {
        t.tree = tree.into();
        t
    }

    /// Tree `tr`: spec `s` with t1 done -> t2 pending -> t3 (human gate,
    /// depends on a missing `nope`), t4 cancelled; tree `x"y\z` with a
    /// hostile spec and task.
    pub fn doc() -> Document {
        let mut t3 = task("s", "t3", "pending", &["t2", "nope"]);
        t3.gate = Some("human".into());
        t3.description = Some(HOSTILE.into());
        let mut evil = in_tree("x\"y\\z", task(HOSTILE, "t1", "blocked", &[]));
        evil.summary = Some(HOSTILE.into());
        let records = Records {
            trees: vec![TreeRec {
                name: "tr".into(),
                status: Some("active".into()),
                description: Some("the tree".into()),
                meta: Meta::default(),
            }],
            specs: vec![SpecRec {
                tree: "tr".into(),
                id: "s".into(),
                status: Some("active".into()),
                goal: Some("ship it".into()),
                constraints: None,
                decisions: None,
                meta: Meta::default(),
            }],
            tasks: vec![
                task("s", "t1", "done", &[]),
                task("s", "t2", "pending", &["t1"]),
                t3,
                task("s", "t4", "cancelled", &[]),
                evil,
            ],
            ..Records::default()
        };
        let opts = Options {
            detail: true,
            ..Options::default()
        };
        project_records(records, EstateInfo::default(), &opts, Value::Null)
    }

    /// One spec with `n` independent pending tasks.
    pub fn wide(n: usize) -> Document {
        let tasks = (1..=n)
            .map(|i| task("s", &format!("t{i}"), "pending", &[]))
            .collect();
        let records = Records {
            tasks,
            ..Records::default()
        };
        project_records(
            records,
            EstateInfo::default(),
            &Options::default(),
            Value::Null,
        )
    }
}

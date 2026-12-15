//! `--format dot`: Graphviz `digraph`, left to right.
//!
//! One cluster per tree containing one cluster per spec. Each spec
//! cluster holds a small spec node (the anchor for `superseded_by` /
//! `blocked_by` edges) and its task, ghost and discovery nodes.
//! `contains` edges are expressed by the clusters, not drawn.
//!
//! Status is encoded by fill colour AND shape / style / peripheries,
//! and the label always carries a glyph and the status word, so the
//! output reads correctly in monochrome. Every id and label is a
//! quoted, escaped DOT string.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::labels::{shorten, status_glyph, status_word, wrap};
use super::model::{Document, Edge, GhostNode, Node, SpecNode, TaskNode};
use super::render::match_mark;

/// Quote and escape a DOT string: backslash and double quote escaped,
/// newlines become `\n` line breaks, other control characters a space.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quote a string Graphviz displays (a label or tooltip). As [`quote`],
/// with `&` written `&amp;`: Graphviz decodes HTML entities in ordinary
/// labels, so claim text such as `&lt;` would otherwise be drawn as `<`.
/// Not for ids, which Graphviz compares without decoding.
pub fn quote_text(s: &str) -> String {
    quote(&s.replace('&', "&amp;"))
}

/// `(shape, style, fillcolor, color, penwidth)` for a task status.
fn status_attrs(
    status: &str,
    ready: bool,
) -> (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
) {
    match status {
        "done" => ("box", "rounded,filled", "#d8f0e0", "#2e8b57", "1"),
        "in_progress" => ("box", "filled,bold", "#dde7fb", "#2659c9", "2.5"),
        "pending" if ready => ("box", "rounded,filled", "#ffffff", "#555555", "1.2"),
        "pending" => ("box", "rounded,filled,dashed", "#ffffff", "#555555", "1.2"),
        "blocked" => ("octagon", "filled,bold", "#f9dcd8", "#c0392b", "2"),
        "waiting" => ("hexagon", "filled", "#f8eed2", "#b8860b", "1.5"),
        "cancelled" => ("box", "filled,diagonals", "#eeeeee", "#999999", "1"),
        // Not a task status: drawn visibly as unknown (the label says
        // `? <raw status>`); the raw value never reaches an attribute.
        _ => ("box", "filled,dashed,bold", "#fff4d6", "#c0392b", "2"),
    }
}

fn task_line(t: &TaskNode) -> String {
    let mut s = format!(
        "{} {} · {}",
        status_glyph(&t.status),
        t.task_id,
        status_word(&t.status)
    );
    if t.ready {
        s.push_str(" · ready");
    }
    s
}

fn task_stmt(t: &TaskNode, mark: Option<String>) -> String {
    let (shape, style, fill, color, pen) = status_attrs(&t.status, t.ready);
    let mut lines: Vec<String> = Vec::from_iter(mark);
    if t.gated {
        lines.push("⚑ HUMAN GATE".into());
    }
    lines.extend(wrap(&t.label, 32, 2));
    lines.push(task_line(t));
    let mut flags = Vec::new();
    if t.cycle {
        flags.push("⟳ on a dependency cycle");
    }
    if t.conflict {
        flags.push("⚠ conflicting live heads");
    }
    lines.extend(flags.iter().map(|f| f.to_string()));
    let mut attrs = format!(
        "shape={shape}, style={}, fillcolor={}, color={}, penwidth={pen}",
        quote(style),
        quote(fill),
        quote(color)
    );
    if t.gated {
        attrs.push_str(", peripheries=2, color=\"#8a4fc4\", penwidth=2.5");
    }
    if t.cycle || t.conflict {
        attrs.push_str(", color=\"#c0392b\", penwidth=3");
    }
    let tooltip = shorten(&format!("{} [{}] {}", t.task_id, t.status, t.label), 300);
    format!(
        "{} [label={}, tooltip={}, {attrs}];",
        quote(&t.id),
        quote_text(&lines.join("\n")),
        quote_text(&tooltip)
    )
}

fn ghost_stmt(g: &GhostNode) -> String {
    let task_id = g.id.rsplit('/').next().unwrap_or(&g.id);
    let why = match (g.ghost, g.status.as_deref()) {
        ("missing", _) => "missing: no such task".to_string(),
        (kind, Some(st)) => format!("{kind}: {} {}", status_glyph(st), status_word(st)),
        (kind, None) => kind.to_string(),
    };
    format!(
        "{} [label={}, shape=box, style=\"rounded,dashed\", color=\"#999999\", fontcolor=\"#777777\"];",
        quote(&g.id),
        quote_text(&format!("{task_id}\n({why})"))
    )
}

fn spec_stmt(s: &SpecNode, mark: Option<String>) -> String {
    let state = s
        .effective_state
        .as_deref()
        .or(s.status.as_deref())
        .unwrap_or("no status");
    let done = s.rollup.by_status.get("done").copied().unwrap_or(0);
    let mut lines = vec![
        format!("spec {}", shorten(&s.label, 40)),
        format!(
            "{} {} · {done}/{} done",
            status_glyph(state),
            status_word(state),
            s.rollup.total
        ),
    ];
    if s.implicit {
        lines.push("implicit: tasks without a Spec claim".into());
    }
    if s.conflict {
        lines.push("⚠ conflicting live heads".into());
    }
    lines.extend(mark);
    let style = if s.implicit { "dashed" } else { "solid" };
    format!(
        "{} [label={}, shape=folder, style={}, color=\"#666666\"];",
        quote(&s.id),
        quote_text(&lines.join("\n")),
        quote(style)
    )
}

fn edge_stmt(e: &Edge, ghosts: &std::collections::HashSet<&str>) -> Option<String> {
    let attrs = match e.kind {
        "depends_on" if e.dangling => {
            "style=dashed, color=\"#c0392b\", arrowhead=empty, label=\"missing\"".to_string()
        }
        "depends_on" if e.cycle => {
            "style=bold, color=\"#c0392b\", penwidth=2.5, label=\"cycle\"".to_string()
        }
        "depends_on"
            if ghosts.contains(e.source.as_str()) || ghosts.contains(e.target.as_str()) =>
        {
            "style=dotted, color=\"#999999\"".to_string()
        }
        "depends_on" => "color=\"#555555\"".to_string(),
        "superseded_by" => {
            "style=dashed, color=\"#777777\", label=\"superseded by\", constraint=false".to_string()
        }
        "blocked_by" => {
            "style=dashed, color=\"#b8860b\", label=\"blocks\", constraint=false".to_string()
        }
        _ => return None, // contains: drawn as clusters
    };
    Some(format!(
        "  {} -> {} [{attrs}];",
        quote(&e.source),
        quote(&e.target)
    ))
}

pub fn render(doc: &Document) -> String {
    // parent id -> child nodes, in document order.
    let mut kids: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
    let mut ghosts = std::collections::HashSet::new();
    for n in &doc.nodes {
        let parent = match n {
            Node::Tree(_) => continue,
            Node::Spec(s) => &s.parent,
            Node::Task(t) => &t.parent,
            Node::Ghost(g) => {
                ghosts.insert(g.id.as_str());
                &g.parent
            }
            Node::Discovery(d) => &d.parent,
        };
        kids.entry(parent.as_str()).or_default().push(n);
    }

    let mut out = String::new();
    out.push_str("digraph \"synthesist\" {\n");
    let _ = writeln!(
        out,
        "  graph [rankdir=LR, compound=true, newrank=true, fontname=\"Helvetica\", label={}, labelloc=t];",
        quote_text(&format!(
            "synthesist graph · generated {}",
            doc.generated_at
        ))
    );
    out.push_str("  node [fontname=\"Helvetica\", fontsize=10];\n");
    out.push_str("  edge [fontname=\"Helvetica\", fontsize=9, arrowsize=0.7];\n");
    let mut cluster = 0usize;
    for n in &doc.nodes {
        let Node::Tree(t) = n else { continue };
        cluster += 1;
        let mut tlabel = format!("tree {}", t.label);
        if let Some(st) = &t.status {
            let _ = write!(tlabel, " ({st})");
        }
        if t.implicit {
            tlabel.push_str(" · implicit");
        }
        if t.duplicate {
            tlabel.push_str(" · ⚠ duplicate tree claims");
        }
        if let Some(mark) = match_mark(doc, t.matched.as_ref()) {
            let _ = write!(tlabel, " · {mark}");
        }
        let _ = writeln!(out, "  subgraph \"cluster_{cluster}\" {{");
        let _ = writeln!(
            out,
            "    label={}; style=\"rounded{}\"; color=\"#444444\"; fontsize=14;",
            quote_text(&tlabel),
            if t.implicit { ",dashed" } else { "" }
        );
        let specs = kids.get(t.id.as_str()).cloned().unwrap_or_default();
        if specs.is_empty() {
            let _ = writeln!(
                out,
                "    {} [label=\"(no specs selected)\", shape=plaintext];",
                quote(&t.id)
            );
        }
        for sn in specs {
            let Node::Spec(s) = sn else { continue };
            cluster += 1;
            let _ = writeln!(out, "    subgraph \"cluster_{cluster}\" {{");
            let _ = writeln!(
                out,
                "      label=\"\"; style=\"rounded{}\"; color=\"#aaaaaa\";",
                if s.implicit { ",dashed" } else { "" }
            );
            let _ = writeln!(
                out,
                "      {}",
                spec_stmt(s, match_mark(doc, s.matched.as_ref()))
            );
            for c in kids
                .get(s.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let stmt = match c {
                    Node::Task(t) => task_stmt(t, match_mark(doc, t.matched.as_ref())),
                    Node::Ghost(g) => ghost_stmt(g),
                    Node::Discovery(d) => format!(
                        "{} [label={}, shape=note, style=filled, fillcolor=\"#fffbe6\", color=\"#b8a24a\"];",
                        quote(&d.id),
                        quote_text(&format!(
                            "{}finding{}\n{}",
                            match_mark(doc, d.matched.as_ref())
                                .map(|m| format!("{m}\n"))
                                .unwrap_or_default(),
                            d.date
                                .as_deref()
                                .map(|x| format!(" {x}"))
                                .unwrap_or_default(),
                            wrap(&d.label, 32, 2).join("\n")
                        ))
                    ),
                    _ => continue,
                };
                let _ = writeln!(out, "      {stmt}");
            }
            out.push_str("    }\n");
        }
        out.push_str("  }\n");
    }
    for e in &doc.edges {
        if let Some(line) = edge_stmt(e, &ghosts) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::render::fixtures;

    /// Minimal DOT lexer check: strings close on the line they open
    /// (newlines inside labels are `\n` escapes), and braces / brackets
    /// outside strings balance.
    fn assert_well_formed(dot: &str) {
        let (mut brace, mut bracket) = (0i64, 0i64);
        for (no, line) in dot.lines().enumerate() {
            let mut in_str = false;
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                match (in_str, c) {
                    (true, '\\') => {
                        chars.next();
                    }
                    (_, '"') => in_str = !in_str,
                    (false, '{') => brace += 1,
                    (false, '}') => brace -= 1,
                    (false, '[') => bracket += 1,
                    (false, ']') => bracket -= 1,
                    _ => {}
                }
                assert!(brace >= 0 && bracket >= 0, "line {no}: {line}");
            }
            assert!(!in_str, "unterminated string on line {no}: {line}");
            assert_eq!(bracket, 0, "line {no}: {line}");
        }
        assert_eq!(brace, 0);
    }

    #[test]
    fn quote_escapes_quotes_backslashes_newlines_and_controls() {
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(quote("x\ny\tz"), r#""x\ny z""#);
        assert_eq!(quote("café ✓"), "\"café ✓\"");
        assert_eq!(quote("\\"), r#""\\""#);
    }

    /// Graphviz decodes HTML entities in ordinary labels (checked against
    /// Graphviz 12.2.1: `&lt;b&gt; &#65; &amp;` is drawn `<b> A &`), so
    /// displayed text escapes `&`. Ids are compared undecoded and keep it.
    #[test]
    fn displayed_text_escapes_ampersand_and_ids_do_not() {
        assert_eq!(quote_text("a &lt; b & c"), r#""a &amp;lt; b &amp; c""#);
        assert_eq!(quote_text(r#"x"y\z"#), quote(r#"x"y\z"#));
        let mut doc = fixtures::doc();
        for n in &mut doc.nodes {
            if let Node::Task(t) = n
                && t.id == "task:tr/s/t2"
            {
                t.id = "task:tr/s/t&2".to_string();
                t.label = "say &amp; not &lt;b&gt;".to_string();
            }
        }
        let dot = render(&doc);
        assert_well_formed(&dot);
        let line = dot
            .lines()
            .find(|l| l.trim_start().starts_with(r#""task:tr/s/t&2" ["#))
            .expect("id keeps its bare ampersand");
        // In the label (followed by the status line) and in the tooltip.
        assert!(
            line.contains(r"say &amp;amp; not &amp;lt;b&amp;gt;\n"),
            "{line}"
        );
        assert!(
            line.contains(r#"say &amp;amp; not &amp;lt;b&amp;gt;", shape="#),
            "{line}"
        );
    }

    #[test]
    fn output_is_well_formed_with_hostile_names() {
        let doc = fixtures::doc();
        let dot = render(&doc);
        assert!(dot.starts_with("digraph \"synthesist\" {"));
        assert!(dot.contains("rankdir=LR"));
        assert_well_formed(&dot);
        // Every node of the document is declared under its quoted id.
        for n in serde_json::to_value(&doc).unwrap()["nodes"]
            .as_array()
            .unwrap()
        {
            if n["kind"] == "tree" {
                continue; // trees are clusters
            }
            let id = n["id"].as_str().unwrap();
            assert!(dot.contains(&format!("{} [", quote(id))), "{id}");
        }
        assert!(dot.contains(r#"tree x\"y\\z"#), "hostile tree name quoted");
    }

    #[test]
    fn edges_point_prerequisite_to_dependent_and_flag_dangling() {
        let dot = render(&fixtures::doc());
        assert!(dot.contains(r#""task:tr/s/t1" -> "task:tr/s/t2" ["#));
        assert!(!dot.contains(r#""task:tr/s/t2" -> "task:tr/s/t1""#));
        let dangling = dot
            .lines()
            .find(|l| l.contains(r#""task:tr/s/nope" -> "task:tr/s/t3""#))
            .unwrap();
        assert!(dangling.contains("style=dashed") && dangling.contains("missing"));
    }

    #[test]
    fn status_is_not_colour_alone() {
        let dot = render(&fixtures::doc());
        let line = |id: &str| {
            dot.lines()
                .find(|l| l.trim_start().starts_with(&quote(id)))
                .unwrap()
                .to_string()
        };
        assert!(line("task:tr/s/t1").contains("done"));
        let gated = line("task:tr/s/t3");
        assert!(gated.contains("peripheries=2") && gated.contains("HUMAN GATE"));
        assert!(line("task:tr/s/t4").contains("diagonals"));
        assert!(line("task:tr/s/nope").contains("dashed"), "ghost dashed");
    }

    #[test]
    fn unknown_status_is_drawn_as_unknown_and_only_quoted() {
        let mut doc = fixtures::doc();
        let hostile = "x\", shape=none, URL=\"javascript:alert(1)";
        for n in &mut doc.nodes {
            if let Node::Task(t) = n
                && t.id == "task:tr/s/t2"
            {
                t.status = hostile.to_string();
            }
        }
        let dot = render(&doc);
        assert_well_formed(&dot);
        let line = dot
            .lines()
            .find(|l| l.trim_start().starts_with(&quote("task:tr/s/t2")))
            .unwrap();
        assert!(!dot.contains("URL=\"javascript"), "{line}");
        assert!(
            line.contains("filled,dashed,bold") && line.contains("? t2"),
            "{line}"
        );
    }
}

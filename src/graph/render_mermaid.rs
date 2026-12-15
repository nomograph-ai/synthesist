//! `--format mermaid`: `flowchart LR` with one subgraph per tree
//! containing one subgraph per spec.
//!
//! Mermaid node ids must be `[A-Za-z0-9_]`, so each document id maps
//! deterministically to a readable sanitized form plus a short hash of
//! the full id (collisions after that get a numeric suffix in document
//! order). Labels are quoted with Mermaid's `#<code>;` entities for
//! every character that could end or reinterpret a quoted label.
//!
//! Status is encoded by shape AND class (fill), and each label carries
//! a glyph and the status word. GitLab / GitHub cap Mermaid diagram
//! size, so a selection with more than [`MAX_TASK_NODES`] task nodes
//! (ghosts included) is refused with advice on narrowing it.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Result, bail};

use super::labels::{shorten, status_glyph, status_word, wrap};
use super::model::{Document, Node};
use super::render::match_mark;

pub const MAX_TASK_NODES: usize = 100;

/// FNV-1a, 32-bit: a stable, dependency-free short hash for ids.
fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Deterministic Mermaid-safe ids for document ids.
#[derive(Default)]
struct Ids {
    map: HashMap<String, String>,
    used: HashSet<String>,
}

impl Ids {
    fn get(&mut self, id: &str) -> String {
        if let Some(m) = self.map.get(id) {
            return m.clone();
        }
        let body: String = id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(40)
            .collect();
        let base = format!("n_{body}_{:08x}", fnv1a(id));
        let mut cand = base.clone();
        let mut i = 2;
        while !self.used.insert(cand.clone()) {
            cand = format!("{base}_{i}");
            i += 1;
        }
        self.map.insert(id.to_string(), cand.clone());
        cand
    }
}

/// U+2060 WORD JOINER as a Mermaid entity: invisible, zero width, and
/// neither white space nor punctuation to a Markdown parser.
const JOINER: &str = "#8288;";

/// Does this line open a Markdown block (list, heading, quote, rule,
/// setext underline)?
fn opens_markdown_block(s: &str) -> bool {
    let rest = s.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() < s.len() {
        return rest.starts_with(['.', ')']);
    }
    s.starts_with(['-', '+', '*', '#', '>', '='])
}

/// Escape one line of text for a quoted Mermaid label.
///
/// Characters that could close the quote, start an entity, start a `%%`
/// comment or be read as markup become `#<code>;`; control characters
/// become spaces. That is not enough, because Mermaid also interprets a
/// label after decoding its entities, and scans whole source lines with
/// regular expressions that ignore quotes. Each rule below was needed to
/// get the text back unchanged from a real Mermaid (10.9.1, 11.4.1,
/// 11.12.0 and 12.2.0):
///
/// - `direction TB` anywhere on a line is a direction statement, and a
///   syntax error after a label: the `d` becomes an entity.
/// - `$$..$$` is KaTeX math, `fa:fa-x` an icon, `\n` a line break, and
///   `https://`, `www.`, `a@b.c` and `[a](b)` are links: a joiner splits
///   them. So are Mermaid's own entity markers, `\u{fb02}\u{b0}` and `\u{b6}\u{df}`.
/// - `style ..:..#40;` and `classDef ..:..#40;` lose a semicolon, which
///   corrupts the last entity: such a colon becomes an entity.
/// - Mermaid 11 reads labels as Markdown. A joiner stops a line from
///   opening a block; backtick, `~` and `*` become lookalikes, since
///   nothing else survives there. `_` pairs are left alone: 11 drops the
///   markers but keeps the text.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    if opens_markdown_block(s) {
        out.push_str(JOINER);
    }
    for (i, c) in s.char_indices() {
        let rest = &s[i + c.len_utf8()..];
        match c {
            '`' => out.push('\u{02cb}'),
            '~' => out.push('\u{223c}'),
            '*' => out.push('\u{2217}'),
            '\\' | '$' | '@' | '\u{fb02}' | '\u{b6}' => {
                let _ = write!(out, "#{};{JOINER}", u32::from(c));
            }
            ':' if !rest.starts_with(' ') => {
                let _ = write!(out, "#{};{JOINER}", u32::from(c));
            }
            '.' if s[..i].to_ascii_lowercase().ends_with("www") => {
                out.push_str(JOINER);
                out.push(c);
            }
            'd' | 'D'
                if rest.len() > 8
                    && rest.is_char_boundary(8)
                    && rest[..8].eq_ignore_ascii_case("irection")
                    && rest[8..].starts_with(char::is_whitespace) =>
            {
                let _ = write!(out, "#{};", u32::from(c));
            }
            ']' if rest.starts_with('(') => {
                let _ = write!(out, "#{};{JOINER}", u32::from(c));
            }
            '"' | '#' | '<' | '>' | '&' | '|' | '{' | '}' | '[' | ']' | '(' | ')' | '%' => {
                let _ = write!(out, "#{};", u32::from(c));
            }
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn label(lines: &[String]) -> String {
    lines
        .iter()
        .map(|l| escape(l))
        .collect::<Vec<_>>()
        .join("<br/>")
}

/// Draw a stand-in inside an empty group and return its id. Mermaid gives
/// a subgraph without nodes no size, so the titles of neighbouring empty
/// groups are drawn on top of each other.
fn placeholder(out: &mut String, ids: &mut Ids, group: &str, text: &str) -> String {
    let mid = ids.get(&format!("empty:{group}"));
    let _ = writeln!(out, "      {mid}[\"{}\"]", escape(text));
    mid
}

/// Node shape by task status: `(open, close)` around the quoted label.
fn shape(status: &str) -> (&'static str, &'static str) {
    match status {
        "done" => ("([", "])"),
        "in_progress" => ("[[", "]]"),
        "blocked" => ("{{", "}}"),
        "waiting" => ("[/", "/]"),
        "cancelled" => ("[\\", "\\]"),
        _ => ("[", "]"),
    }
}

const CLASS_DEFS: &str = "  classDef pending fill:#ffffff,stroke:#555555,color:#111111
  classDef in_progress fill:#dde7fb,stroke:#2659c9,stroke-width:3px,color:#111111
  classDef done fill:#d8f0e0,stroke:#2e8b57,color:#111111
  classDef blocked fill:#f9dcd8,stroke:#c0392b,stroke-width:2px,color:#111111
  classDef waiting fill:#f8eed2,stroke:#b8860b,color:#111111
  classDef cancelled fill:#eeeeee,stroke:#999999,color:#666666
  classDef unknown fill:#fff4d6,stroke:#c0392b,stroke-width:2px,stroke-dasharray:4 2,color:#111111
  classDef gated stroke:#8a4fc4,stroke-width:4px
  classDef flagged stroke:#c0392b,stroke-width:3px
  classDef ghost fill:none,stroke:#999999,stroke-dasharray:5 5,color:#777777
  classDef discovery fill:#fffbe6,stroke:#b8a24a,color:#111111
  classDef spec fill:none,stroke:#666666
  classDef empty fill:none,stroke:none,color:#777777
";

pub fn render(doc: &Document) -> Result<String> {
    let task_nodes = doc.nodes.iter().filter(|n| n.kind() == "task").count();
    if task_nodes > MAX_TASK_NODES {
        bail!(
            "--format mermaid is limited to {MAX_TASK_NODES} task nodes (GitLab and GitHub \
             refuse larger diagrams); this selection has {task_nodes} (ghosts included). \
             Narrow it with --spec <tree/spec>, --tree <name>, --task-status, --ready, \
             --gated, --search <text> --search-mode filter, or --no-ghosts; or use \
             --format html or --format dot for large graphs"
        );
    }
    let mut ids = Ids::default();
    let mut kids: HashMap<&str, Vec<&Node>> = HashMap::new();
    let mut ghosts: HashSet<&str> = HashSet::new();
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

    let mut out = String::from("flowchart LR\n");
    let mut classes: Vec<(String, &str)> = Vec::new();
    for n in &doc.nodes {
        let Node::Tree(t) = n else { continue };
        let mut title = format!("tree {}", t.label);
        if let Some(st) = &t.status {
            let _ = write!(title, " ({st})");
        }
        if t.duplicate {
            title.push_str(" ⚠ duplicate tree claims");
        }
        if let Some(mark) = match_mark(doc, t.matched.as_ref()) {
            let _ = write!(title, " · {mark}");
        }
        let _ = writeln!(out, "  subgraph {}[\"{}\"]", ids.get(&t.id), escape(&title));
        out.push_str("    direction LR\n");
        let specs = kids.get(t.id.as_str()).cloned().unwrap_or_default();
        if specs.is_empty() {
            classes.push((
                placeholder(&mut out, &mut ids, &t.id, "(no specs selected)"),
                "empty",
            ));
        }
        for sn in specs {
            let Node::Spec(s) = sn else { continue };
            let state = s
                .effective_state
                .as_deref()
                .or(s.status.as_deref())
                .unwrap_or("no status");
            let done = s.rollup.by_status.get("done").copied().unwrap_or(0);
            let mut title = format!(
                "spec {} · {} {} · {done}/{} done",
                shorten(&s.label, 40),
                status_glyph(state),
                status_word(state),
                s.rollup.total
            );
            if s.implicit {
                title.push_str(" · implicit");
            }
            if s.conflict {
                title.push_str(" · ⚠ conflict");
            }
            if let Some(mark) = match_mark(doc, s.matched.as_ref()) {
                let _ = write!(title, " · {mark}");
            }
            let _ = writeln!(
                out,
                "    subgraph {}[\"{}\"]",
                ids.get(&s.id),
                escape(&title)
            );
            out.push_str("      direction LR\n");
            let members = kids
                .get(s.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default();
            if members.is_empty() {
                classes.push((
                    placeholder(&mut out, &mut ids, &s.id, "(no tasks selected)"),
                    "empty",
                ));
            }
            for c in members {
                match c {
                    Node::Task(t) => {
                        let mut lines = Vec::from_iter(match_mark(doc, t.matched.as_ref()));
                        if t.gated {
                            lines.push("⚑ HUMAN GATE".to_string());
                        }
                        lines.extend(wrap(&t.label, 30, 2));
                        let mut meta = format!(
                            "{} {} · {}",
                            status_glyph(&t.status),
                            t.task_id,
                            status_word(&t.status)
                        );
                        if t.ready {
                            meta.push_str(" · ready");
                        }
                        lines.push(meta);
                        if t.cycle {
                            lines.push("⟳ dependency cycle".into());
                        }
                        if t.conflict {
                            lines.push("⚠ conflicting heads".into());
                        }
                        let (o, cl) = shape(&t.status);
                        let mid = ids.get(&t.id);
                        let _ = writeln!(out, "      {mid}{o}\"{}\"{cl}", label(&lines));
                        let status_class = match t.status.as_str() {
                            s @ ("pending" | "in_progress" | "done" | "blocked" | "waiting"
                            | "cancelled") => s,
                            // Not a task status: a fixed class, never the raw value.
                            _ => "unknown",
                        };
                        classes.push((mid.clone(), status_class));
                        if t.gated {
                            classes.push((mid.clone(), "gated"));
                        }
                        if t.cycle || t.conflict {
                            classes.push((mid, "flagged"));
                        }
                    }
                    Node::Ghost(g) => {
                        let task_id = g.id.rsplit('/').next().unwrap_or(&g.id);
                        let why = match (g.ghost, g.status.as_deref()) {
                            ("missing", _) => "missing: no such task".to_string(),
                            (k, Some(st)) => format!("{k}: {}", status_word(st)),
                            (k, None) => k.to_string(),
                        };
                        let mid = ids.get(&g.id);
                        let _ = writeln!(
                            out,
                            "      {mid}(\"{}\")",
                            label(&[task_id.to_string(), format!("({why})")])
                        );
                        classes.push((mid, "ghost"));
                    }
                    Node::Discovery(d) => {
                        let mut lines = Vec::from_iter(match_mark(doc, d.matched.as_ref()));
                        lines.push(format!(
                            "finding{}",
                            d.date
                                .as_deref()
                                .map(|x| format!(" {x}"))
                                .unwrap_or_default()
                        ));
                        lines.extend(wrap(&d.label, 30, 2));
                        let mid = ids.get(&d.id);
                        let _ = writeln!(out, "      {mid}>\"{}\"]", label(&lines));
                        classes.push((mid, "discovery"));
                    }
                    _ => {}
                }
            }
            out.push_str("    end\n");
        }
        out.push_str("  end\n");
    }
    for e in &doc.edges {
        let arrow = match e.kind {
            "depends_on" if e.dangling => "-. missing .->",
            "depends_on" if e.cycle => "== cycle ==>",
            "depends_on"
                if ghosts.contains(e.source.as_str()) || ghosts.contains(e.target.as_str()) =>
            {
                "-.->"
            }
            "depends_on" => "-->",
            "superseded_by" => "-. superseded by .->",
            "blocked_by" => "-. blocks .->",
            _ => continue,
        };
        let _ = writeln!(
            out,
            "  {} {arrow} {}",
            ids.get(&e.source),
            ids.get(&e.target)
        );
    }
    out.push_str(CLASS_DEFS);
    // `class a,b name` lines, grouped by class, in first-use order.
    let mut by_class: Vec<(&str, Vec<String>)> = Vec::new();
    for (mid, class) in classes {
        match by_class.iter_mut().find(|(c, _)| *c == class) {
            Some((_, v)) => v.push(mid),
            None => by_class.push((class, vec![mid])),
        }
    }
    for (class, mids) in by_class {
        let _ = writeln!(out, "  class {} {class}", mids.join(","));
    }
    Ok(out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::render::fixtures;

    fn safe(id: &str) -> bool {
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    #[test]
    fn ids_are_safe_deterministic_and_unique() {
        let doc = fixtures::doc();
        let a = render(&doc).unwrap();
        assert_eq!(a, render(&doc).unwrap(), "deterministic");
        let mut ids = Ids::default();
        let mut seen = HashSet::new();
        for n in serde_json::to_value(&doc).unwrap()["nodes"]
            .as_array()
            .unwrap()
        {
            let m = ids.get(n["id"].as_str().unwrap());
            assert!(safe(&m), "{m}");
            assert!(seen.insert(m));
        }
        // Edge endpoints and class lines use only safe ids.
        for line in a.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("class ") {
                let (list, _) = rest.rsplit_once(' ').unwrap();
                assert!(list.split(',').all(safe), "{line}");
            } else if line.contains("-->") || line.contains("==>") || line.contains(".->") {
                let first = line.split_whitespace().next().unwrap();
                let last = line.split_whitespace().last().unwrap();
                assert!(safe(first) && safe(last), "{line}");
            }
        }
    }

    #[test]
    fn hostile_labels_are_escaped() {
        let out = render(&fixtures::doc()).unwrap();
        assert!(out.starts_with("flowchart LR\n"));
        for line in out.lines() {
            // Each quoted label opens and closes once: no raw quote inside.
            if let Some(i) = line.find("[\"").or_else(|| line.find("(\"")) {
                let rest = &line[i + 2..];
                assert_eq!(rest.matches('"').count(), 1, "{line}");
            }
        }
        assert!(!out.contains("<script") && !out.contains("</script"));
        assert!(!out.contains("<img"));
        assert!(out.contains("#60;/script#62;"));
        assert_eq!(escape("a\"b#c<d>&|"), "a#34;b#35;c#60;d#62;#38;#124;");
        assert_eq!(escape("x\ny"), "x y");
        // `%%` would start a comment and swallow the rest of the line.
        assert_eq!(escape("50%% done"), "50#37;#37; done");
    }

    /// Text that real Mermaid reinterpreted or refused, see [`escape`].
    #[test]
    fn text_mermaid_would_interpret_is_defused() {
        for (text, want) in [
            ("set direction TB", "set #100;irection TB"),
            ("Direction\u{a0}LR", "#68;irection\u{a0}LR"),
            ("directions", "directions"),
            ("$$x$$", "#36;#8288;#36;#8288;x#36;#8288;#36;#8288;"),
            ("fa:fa-car", "fa#58;#8288;fa-car"),
            ("C:\\new", "C#58;#8288;#92;#8288;new"),
            ("missing: no", "missing: no"),
            ("ends:", "ends#58;#8288;"),
            ("see www.a.b", "see www#8288;.a.b"),
            ("me@a.b", "me#64;#8288;a.b"),
            ("[a](b)", "#91;a#93;#8288;#40;b#41;"),
            ("1. one", "#8288;1. one"),
            ("12) one", "#8288;12#41; one"),
            ("12 one", "12 one"),
            ("- one", "#8288;- one"),
            ("# one", "#8288;#35; one"),
            ("a - b", "a - b"),
            (
                "run `x` ~y~ *z*",
                "run \u{2cb}x\u{2cb} \u{223c}y\u{223c} \u{2217}z\u{2217}",
            ),
            ("\u{fb02}\u{b0}35", "#64258;#8288;\u{b0}35"),
            ("\u{b6}\u{df}", "#182;#8288;\u{df}"),
        ] {
            assert_eq!(escape(text), want, "{text}");
        }
    }

    #[test]
    fn unknown_status_gets_a_fixed_class_not_its_raw_value() {
        let mut doc = fixtures::doc();
        let hostile = "x:::evil\nclassDef evil fill:red %%";
        for n in &mut doc.nodes {
            if let Node::Task(t) = n {
                t.status = hostile.to_string();
            }
        }
        let out = render(&doc).unwrap();
        // The raw value only ever appears inside a quoted label.
        assert!(!out.contains("%%"), "{out}");
        for line in out.lines() {
            let outside: String = line.split('"').step_by(2).collect();
            assert!(
                !outside.contains("evil") && !outside.contains(":::"),
                "{line}"
            );
        }
        let class_lines: Vec<&str> = out
            .lines()
            .filter(|l| l.trim_start().starts_with("class "))
            .collect();
        assert!(
            class_lines.iter().any(|l| l.ends_with(" unknown")),
            "{class_lines:?}"
        );
        for l in &class_lines {
            let name = l.rsplit(' ').next().unwrap();
            assert!(out.contains(&format!("classDef {name} ")), "{l}");
        }
    }

    /// Every group holds a node: see [`placeholder`].
    #[test]
    fn empty_groups_get_a_placeholder() {
        let mut doc = fixtures::doc();
        doc.edges.clear();
        doc.nodes
            .retain(|n| matches!(n, Node::Tree(_) | Node::Spec(_)));
        let specs = doc.nodes.iter().filter(|n| n.kind() == "spec").count();
        let out = render(&doc).unwrap();
        assert!(specs > 0);
        assert_eq!(out.matches("no tasks selected").count(), specs, "{out}");

        doc.nodes.retain(|n| matches!(n, Node::Tree(_)));
        let out = render(&doc).unwrap();
        assert_eq!(
            out.matches("no specs selected").count(),
            doc.nodes.len(),
            "{out}"
        );
        assert!(out.lines().any(|l| l.ends_with(" empty")), "{out}");
        // A group with members gets none.
        let full = render(&fixtures::wide(3)).unwrap();
        assert!(!full.contains("selected"), "{full}");
    }

    #[test]
    fn edges_point_prerequisite_to_dependent() {
        let doc = fixtures::doc();
        let out = render(&doc).unwrap();
        let mut ids = Ids::default();
        let (t1, t2) = (ids.get("task:tr/s/t1"), ids.get("task:tr/s/t2"));
        assert!(out.contains(&format!("{t1} --> {t2}")));
    }

    #[test]
    fn refuses_more_than_one_hundred_task_nodes() {
        assert!(render(&fixtures::wide(MAX_TASK_NODES)).is_ok());
        let err = render(&fixtures::wide(MAX_TASK_NODES + 1))
            .unwrap_err()
            .to_string();
        assert!(err.contains("limited to 100 task nodes"), "{err}");
        assert!(err.contains("--spec") && err.contains("--tree"), "{err}");
    }
}

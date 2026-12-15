//! `--format html`: one self-contained, offline HTML page.
//!
//! The page is assembled from real asset files under `assets/graph/`
//! (template, stylesheet, script), embedded at compile time. The
//! document is inlined as JSON in a `<script type="application/json">`
//! block with `<`, `>`, `&`, U+2028 and U+2029 written as JSON `\u`
//! escapes, so no data can close the block or start markup; the
//! script reads it with `JSON.parse`. A restrictive
//! Content-Security-Policy forbids every network request and allows
//! exactly the page's own inline script and stylesheet, by SHA-256
//! hash: no `'unsafe-inline'`, so injected markup can neither run an
//! event-handler attribute nor apply a `style` attribute. (A meta CSP
//! cannot stop top-level navigation; the real defence is that the
//! script never turns document text into markup unescaped.)
//!
//! A `<noscript>` outline (trees > specs > tasks, HTML-escaped) keeps
//! the file readable with scripting disabled.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::labels::{status_glyph, status_word};
use super::model::{Document, Node};

const TEMPLATE: &str = include_str!("../../assets/graph/graph.html");
const CSS: &str = include_str!("../../assets/graph/graph.css");
const JS: &str = include_str!("../../assets/graph/graph.js");

const MARK_CSP: &str = "@CSP@";
const MARK_CSS: &str = "/*@CSS@*/";
const MARK_DATA: &str = "@DATA@";
const MARK_NOSCRIPT: &str = "@NOSCRIPT@";
const MARK_JS: &str = "/*@JS@*/";

/// Escape `&`, `<`, `>`, `"` and `'` for HTML text and attributes.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Make serialized JSON safe inside a `<script>` element. These
/// characters can only occur inside JSON strings, where the `\u`
/// escapes decode to the same text.
pub fn escape_script_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Standard base64 (RFC 4648, padded) of `bytes`.
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(A[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// CSP source expression for an inline element's exact text.
fn csp_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("'sha256-{}'", base64(&Sha256::digest(text.as_bytes())))
}

/// The page's Content-Security-Policy: nothing from the network, and
/// only the inline script and style whose hashes are given. The JSON
/// data block is `type="application/json"`, never executed, so it
/// needs no hash.
fn csp(script: &str, style: &str) -> String {
    format!(
        "default-src 'none'; script-src {}; style-src {}; img-src data:; \
         base-uri 'none'; form-action 'none'",
        csp_hash(script),
        csp_hash(style)
    )
}

/// Replace each marker, in order, exactly once. Markers are searched
/// in the template only, never in substituted text.
fn fill(template: &str, parts: &[(&str, &str)]) -> Result<String> {
    let extra: usize = parts.iter().map(|(_, v)| v.len()).sum();
    let mut out = String::with_capacity(template.len() + extra);
    let mut rest = template;
    for (mark, value) in parts {
        let Some(i) = rest.find(mark) else {
            bail!("graph html template is missing marker {mark} (or markers out of order)");
        };
        out.push_str(&rest[..i]);
        out.push_str(value);
        rest = &rest[i + mark.len()..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Static outline for `<noscript>`: trees > specs > tasks (ghosts and
/// findings included), every node with its id.
fn outline(doc: &Document) -> String {
    let mut by_parent: std::collections::HashMap<&str, Vec<&Node>> =
        std::collections::HashMap::new();
    for n in &doc.nodes {
        let parent = match n {
            Node::Tree(_) => continue,
            Node::Spec(s) => &s.parent,
            Node::Task(t) => &t.parent,
            Node::Ghost(g) => &g.parent,
            Node::Discovery(d) => &d.parent,
        };
        by_parent.entry(parent.as_str()).or_default().push(n);
    }
    let mut out = String::from(
        "<div class=\"noscript\"><p>JavaScript is off: showing a static outline. \
         Enable scripting for the interactive views.</p><ul>",
    );
    for n in &doc.nodes {
        let Node::Tree(t) = n else { continue };
        let _ = write!(
            out,
            "<li id=\"{}\"><b>{}</b><ul>",
            escape_html(&t.id),
            escape_html(&t.label)
        );
        for sn in by_parent.get(t.id.as_str()).cloned().unwrap_or_default() {
            let Node::Spec(s) = sn else { continue };
            let state = s.effective_state.as_deref().unwrap_or("no status");
            let _ = write!(
                out,
                "<li id=\"{}\">{} <span>[{} {}]</span><ul>",
                escape_html(&s.id),
                escape_html(&s.label),
                status_glyph(state),
                escape_html(&status_word(state))
            );
            for c in by_parent.get(s.id.as_str()).cloned().unwrap_or_default() {
                let (id, text, meta) = match c {
                    Node::Task(task) => (
                        &task.id,
                        format!("{} {}", status_glyph(&task.status), task.label),
                        format!("{} {}", task.task_id, status_word(&task.status)),
                    ),
                    Node::Ghost(g) => (&g.id, String::new(), format!("ghost ({})", g.ghost)),
                    Node::Discovery(d) => (&d.id, d.label.clone(), "finding".to_string()),
                    _ => continue,
                };
                let _ = write!(
                    out,
                    "<li id=\"{}\">{} <small>{}</small></li>",
                    escape_html(id),
                    escape_html(&text),
                    escape_html(&meta),
                );
            }
            out.push_str("</ul></li>");
        }
        out.push_str("</ul></li>");
    }
    out.push_str("</ul></div>");
    out
}

pub fn render(doc: &Document) -> Result<String> {
    let json = serde_json::to_string(doc).context("serialize graph document")?;
    let data = escape_script_json(&json);
    fill(
        TEMPLATE,
        &[
            (MARK_CSP, &csp(JS, CSS)),
            (MARK_CSS, CSS),
            (MARK_NOSCRIPT, &outline(doc)),
            (MARK_DATA, &data),
            (MARK_JS, JS),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::render::fixtures;

    fn data_block(html: &str) -> &str {
        let open = "<script id=\"graph-data\" type=\"application/json\">";
        let start = html.find(open).unwrap() + open.len();
        let len = html[start..].find("</script>").unwrap();
        &html[start..start + len]
    }

    #[test]
    fn assets_cannot_close_their_own_elements() {
        assert!(!CSS.to_ascii_lowercase().contains("</style"));
        assert!(!JS.to_ascii_lowercase().contains("</script"));
        for mark in [MARK_CSP, MARK_CSS, MARK_NOSCRIPT, MARK_DATA, MARK_JS] {
            assert_eq!(TEMPLATE.matches(mark).count(), 1, "{mark}");
        }
    }

    #[test]
    fn page_is_offline_and_self_contained() {
        let html = render(&fixtures::doc()).unwrap();
        // The SVG namespace name (createElementNS) is an identifier, not
        // a fetch; nothing else may name a URL.
        let lower = html
            .to_ascii_lowercase()
            .replace("\"http://www.w3.org/2000/svg\"", "");
        assert!(!lower.contains("http://") && !lower.contains("https://"));
        assert!(!lower.contains("<script src") && !lower.contains("<link"));
        assert!(!lower.contains("@import"));
        // Only same-document fragment references (SVG markers).
        assert_eq!(
            lower.matches("url(").count(),
            lower.matches("url(#").count()
        );
        assert!(html.contains("http-equiv=\"Content-Security-Policy\""));
        assert!(html.contains("default-src 'none'"));
    }

    #[test]
    fn embedded_json_round_trips() {
        let doc = fixtures::doc();
        let html = render(&doc).unwrap();
        let v: serde_json::Value = serde_json::from_str(data_block(&html)).unwrap();
        assert_eq!(v["nodes"].as_array().unwrap().len(), doc.nodes.len());
        let back = serde_json::to_value(&doc).unwrap();
        assert_eq!(v["nodes"], back["nodes"], "escaping is lossless");
    }

    #[test]
    fn every_node_id_and_label_is_present_html_escaped() {
        let doc = fixtures::doc();
        let html = render(&doc).unwrap();
        for n in serde_json::to_value(&doc).unwrap()["nodes"]
            .as_array()
            .unwrap()
        {
            let id = n["id"].as_str().unwrap();
            assert!(
                html.contains(&format!("id=\"{}\"", escape_html(id))),
                "{id}"
            );
            if let Some(label) = n["label"].as_str() {
                assert!(html.contains(&escape_html(label)), "{label}");
            }
        }
    }

    /// Text between the first `open` (an element's whole start tag) and
    /// the next `close`.
    fn element_text<'a>(html: &'a str, open: &str, close: &str) -> &'a str {
        let start = html.find(open).unwrap() + open.len();
        let len = html[start..].find(close).unwrap();
        &html[start..start + len]
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
        // SHA-256 of "abc" (FIPS 180-2), base64.
        assert_eq!(
            csp_hash("abc"),
            "'sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0='"
        );
    }

    #[test]
    fn csp_hashes_match_the_emitted_inline_blocks() {
        let html = render(&fixtures::doc()).unwrap();
        let policy = element_text(
            &html,
            "<meta http-equiv=\"Content-Security-Policy\" content=\"",
            "\">",
        );
        let script = element_text(&html, "<script>", "</script>");
        let style = element_text(&html, "<style>", "</style>");
        assert_eq!(script, JS);
        assert_eq!(style, CSS);
        assert!(
            policy.contains(&format!("script-src {};", csp_hash(script))),
            "{policy}"
        );
        assert!(
            policy.contains(&format!("style-src {};", csp_hash(style))),
            "{policy}"
        );
        for directive in [
            "default-src 'none'",
            "base-uri 'none'",
            "form-action 'none'",
        ] {
            assert!(policy.contains(directive), "{policy}");
        }
        assert!(!policy.contains("unsafe"), "{policy}");
        // Exactly one executable inline script and one style element.
        let lower = html.to_ascii_lowercase();
        assert_eq!(lower.matches("<script>").count(), 1);
        assert_eq!(lower.matches("<style").count(), 1);
        // Inline handlers and style attributes would be blocked; the
        // assets must not rely on them.
        for asset in [TEMPLATE, JS] {
            let a = asset.to_ascii_lowercase();
            assert!(
                !a.contains(" style=\""),
                "inline style attribute in an asset"
            );
            assert!(
                !a.contains(" onclick=") && !a.contains(" onload="),
                "inline handler"
            );
        }
    }

    #[test]
    fn hostile_label_cannot_break_out() {
        let html = render(&fixtures::doc()).unwrap();
        let lower = html.to_ascii_lowercase();
        // Only the page's own two script elements open or close.
        assert_eq!(lower.matches("<script").count(), 2);
        assert_eq!(lower.matches("</script").count(), 2);
        assert!(!lower.contains("<img"));
        assert!(
            !lower.contains("</noscript><"),
            "noscript closes once, at the end"
        );
        assert_eq!(lower.matches("</noscript>").count(), 1);
        let data = data_block(&html);
        assert!(!data.contains('<') && !data.contains('\u{2028}'));
        assert!(data.contains("\\u003c/script\\u003e"));
    }
}

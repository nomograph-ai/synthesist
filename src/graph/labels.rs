//! Text helpers shared by the text renderers (dot, mermaid, html
//! fallback): status glyphs and words, and label shortening.
//!
//! Status is always rendered as glyph + word, never colour alone.

pub fn status_glyph(status: &str) -> &'static str {
    match status {
        "done" => "✓",
        "in_progress" => "▶",
        "pending" => "○",
        "blocked" => "⊘",
        "waiting" => "‖",
        "cancelled" => "✕",
        // spec / outcome states
        "active" => "●",
        "draft" => "✎",
        "superseded" | "superseded_by" => "↷",
        "completed" => "✓",
        "abandoned" => "✕",
        "deferred" => "‖",
        _ => "?",
    }
}

/// `in_progress` -> `in progress`; the empty status -> `no status`.
pub fn status_word(status: &str) -> String {
    if status.is_empty() {
        return "no status".to_string();
    }
    status.replace('_', " ")
}

/// Collapse whitespace runs (including newlines) to one space and cut
/// to at most `max` characters, ending in `…` when cut.
pub fn shorten(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

/// Word-wrap `s` (whitespace-collapsed) into at most `lines` lines of
/// about `width` characters; the last line is shortened with `…` when
/// text remains. Words longer than `width` are cut.
pub fn wrap(s: &str, width: usize, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let cur_len = cur.chars().count();
        let w_len = w.chars().count();
        if cur.is_empty() || cur_len + 1 + w_len <= width {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(w);
            i += 1;
            continue;
        }
        if out.len() + 1 == lines {
            break;
        }
        out.push(std::mem::take(&mut cur));
    }
    let rest = words[i..].join(" ");
    if !rest.is_empty() {
        cur = shorten(&format!("{cur} {rest}"), width);
    } else if cur.chars().count() > width {
        cur = shorten(&cur, width);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorten_collapses_whitespace_and_cuts() {
        assert_eq!(shorten("a\n  b", 10), "a b");
        assert_eq!(shorten("abcdefghij", 5), "abcd…");
        assert_eq!(shorten("ééééé", 5), "ééééé");
    }

    #[test]
    fn wrap_limits_lines_and_width() {
        assert_eq!(wrap("one two three", 7, 2), vec!["one two", "three"]);
        assert_eq!(wrap("one two three four", 7, 2), vec!["one two", "three…"]);
        assert_eq!(wrap("", 7, 2), Vec::<String>::new());
        let long = wrap("supercalifragilistic", 6, 2);
        assert_eq!(long, vec!["super…"]);
    }

    #[test]
    fn every_task_status_has_a_glyph() {
        for s in crate::schema::task::STATUSES {
            assert_ne!(status_glyph(s), "?");
        }
    }
}

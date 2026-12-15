//! Node identifiers and orderings for the graph projection.
//!
//! Node ids are `kind:` prefixed paths (`tree:<t>`, `spec:<t>/<s>`,
//! `task:<t>/<s>/<id>`, `disc:<t>/<s>/<d>`). Each path segment is
//! percent-encoded for `/ % : #`, whitespace and control characters so
//! the separators stay unambiguous; everything else passes verbatim.

use std::cmp::Ordering;

/// Percent-encode one path segment (`/ % : #`, whitespace, control).
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '/' | '%' | ':' | '#') || c.is_whitespace() || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `tree:<name>`
pub fn tree_id(tree: &str) -> String {
    format!("tree:{}", encode_segment(tree))
}

/// `spec:<tree>/<spec>`
pub fn spec_id(tree: &str, spec: &str) -> String {
    format!("spec:{}/{}", encode_segment(tree), encode_segment(spec))
}

/// `task:<tree>/<spec>/<task>`
pub fn task_id(tree: &str, spec: &str, task: &str) -> String {
    format!(
        "task:{}/{}/{}",
        encode_segment(tree),
        encode_segment(spec),
        encode_segment(task)
    )
}

/// `disc:<tree>/<spec>/<discovery>`
pub fn disc_id(tree: &str, spec: &str, disc: &str) -> String {
    format!(
        "disc:{}/{}/{}",
        encode_segment(tree),
        encode_segment(spec),
        encode_segment(disc)
    )
}

/// Natural ordering: digit runs compare numerically, so `t2 < t10`.
/// Falls back to plain byte order to stay total and deterministic.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.char_indices().peekable(), b.char_indices().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((_, ca)), Some((_, cb))) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let da = take_digits(&mut ai);
                    let db = take_digits(&mut bi);
                    let ta = da.trim_start_matches('0');
                    let tb = db.trim_start_matches('0');
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let ord = ca.cmp(&cb);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::CharIndices<'_>>) -> String {
    let mut s = String::new();
    while let Some((_, c)) = it.peek().copied() {
        if !c.is_ascii_digit() {
            break;
        }
        s.push(c);
        it.next();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved_characters_only() {
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        assert_eq!(encode_segment("50%"), "50%25");
        assert_eq!(encode_segment("x:y#z"), "x%3Ay%23z");
        assert_eq!(encode_segment("two words"), "two%20words");
        assert_eq!(encode_segment("tab\there"), "tab%09here");
        assert_eq!(encode_segment("café-ok_.~"), "café-ok_.~");
    }

    #[test]
    fn node_ids_compose_encoded_segments() {
        assert_eq!(tree_id("a b"), "tree:a%20b");
        assert_eq!(spec_id("t", "s/x"), "spec:t/s%2Fx");
        assert_eq!(task_id("t", "s", "t:1"), "task:t/s/t%3A1");
        assert_eq!(disc_id("t", "s", "d1"), "disc:t/s/d1");
    }

    #[test]
    fn natural_order_sorts_numbers_numerically() {
        let mut v = vec!["t10", "t2", "t1", "t1a", "a", "t02", "t"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["a", "t", "t1", "t1a", "t02", "t2", "t10"]);
    }
}

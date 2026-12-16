//! Status glyphs and words for the html page's static outline.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_status_has_a_glyph() {
        for s in crate::schema::task::STATUSES {
            assert_ne!(status_glyph(s), "?");
        }
    }
}

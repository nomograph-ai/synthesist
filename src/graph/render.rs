//! Output formats for a projected [`Document`].
//!
//! Only `json` exists today. Renderers for html / dot / mermaid slot in
//! as further [`Format`] variants consuming the same document, so the
//! projection never changes shape per format.

use anyhow::{Context, Result};

use super::model::Document;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
}

impl Format {
    /// Every accepted `--format` value, for CLI validation and help.
    pub const NAMES: &'static [&'static str] = &["json"];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "json" => Some(Format::Json),
            _ => None,
        }
    }
}

/// Render `doc` in `format`. The returned string has no trailing newline.
pub fn render(doc: &Document, format: Format) -> Result<String> {
    match format {
        Format::Json => serde_json::to_string(doc).context("serialize graph document"),
    }
}

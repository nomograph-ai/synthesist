//! Plain-text table for `task list --human`.

use serde_json::Value;

const HEADERS: [&str; 6] = ["ID", "STATUS", "GATE", "OWNER", "DEPENDS ON", "SUMMARY"];

/// Render task props as an aligned text table, one task per line, with
/// a header row. Missing values print as `-`.
pub fn render(tasks: &[Value]) -> String {
    let rows: Vec<[String; 6]> = tasks.iter().map(row).collect();
    let mut widths = HEADERS.map(str::len);
    for r in &rows {
        for (w, cell) in widths.iter_mut().zip(r) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    push_line(&mut out, &HEADERS.map(String::from), &widths);
    for r in &rows {
        push_line(&mut out, r, &widths);
    }
    out
}

fn row(task: &Value) -> [String; 6] {
    let text = |key: &str| -> String {
        task.get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("-")
            .to_string()
    };
    let deps: Vec<&str> = task
        .get("depends_on")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let deps = if deps.is_empty() {
        "-".to_string()
    } else {
        deps.join(",")
    };
    [
        text("id"),
        text("status"),
        text("gate"),
        text("owner"),
        deps,
        text("summary"),
    ]
}

/// Pad every column except the last, so lines carry no trailing spaces.
fn push_line(out: &mut String, cells: &[String; 6], widths: &[usize; 6]) {
    let last = cells.len() - 1;
    for (i, cell) in cells.iter().enumerate() {
        if i == last {
            out.push_str(cell);
        } else {
            let pad = widths[i] - cell.chars().count() + 2;
            out.push_str(cell);
            out.extend(std::iter::repeat_n(' ', pad));
        }
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_aligned_rows_with_placeholders() {
        let table = render(&[
            json!({"id": "t1", "status": "done", "summary": "first", "depends_on": []}),
            json!({"id": "t10", "status": "in_progress", "gate": "human", "owner": "s1",
                   "summary": "second", "depends_on": ["t1", "t2"]}),
        ]);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "ID   STATUS       GATE   OWNER  DEPENDS ON  SUMMARY"
        );
        assert_eq!(
            lines[1],
            "t1   done         -      -      -           first"
        );
        assert_eq!(
            lines[2],
            "t10  in_progress  human  s1     t1,t2       second"
        );
    }

    #[test]
    fn empty_list_prints_only_the_header() {
        assert_eq!(render(&[]).lines().count(), 1);
    }
}

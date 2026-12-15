//! `synthesist graph` -- CLI glue only.
//!
//! Validates flags, resolves the estate WITHOUT creating it or opening
//! the gamma index, and hands off to the pure projection in
//! [`crate::graph`]. Read-only: no session, no phase gate, no writes.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cli::GraphArgs;
use crate::graph::render::{self, Format};
use crate::graph::{Options, SearchMode};
use crate::store::{find_claims_dir, parse_tree_spec};

pub fn run(args: &GraphArgs) -> Result<()> {
    let (opts, format) = options_from_args(args)?;
    let claims_dir = find_claims_dir()?;
    let doc = crate::graph::project_dir(&claims_dir, &opts, filters_echo(args))?;
    let rendered = render::render(&doc, format)?;
    if let Some(warning) = render::size_warning(&doc, format) {
        eprintln!("warning: {warning}");
    }
    let Some(path) = &args.output else {
        println!("{rendered}");
        return Ok(());
    };
    std::fs::write(path, format!("{rendered}\n"))
        .with_context(|| format!("cannot write {}", path.display()))?;
    let receipt = json!({
        "written": path,
        "format": args.format,
        "bytes": rendered.len() + 1,
        "opened": args.open,
    });
    if args.open {
        open_in_default_app(path)?;
    }
    println!("{receipt}");
    Ok(())
}

/// Hand `path` to the platform's opener (`xdg-open`, `open`, `start`)
/// without waiting for it. No new dependency, nothing over the network.
fn open_in_default_app(path: &Path) -> Result<()> {
    let (program, lead): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(target_os = "windows") {
        ("cmd", &["/C", "start", ""])
    } else {
        ("xdg-open", &[])
    };
    Command::new(program)
        .args(lead)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| {
            format!(
                "wrote {} but could not run `{program}` to open it; open the file yourself",
                path.display()
            )
        })?;
    Ok(())
}

/// Reject values outside `allowed`, naming the accepted set.
fn check_statuses(flag: &str, given: &[String], allowed: &[&str]) -> Result<()> {
    for v in given {
        if !allowed.contains(&v.as_str()) {
            bail!(
                "invalid {flag} value `{v}`; accepted values: {}",
                allowed.join(", ")
            );
        }
    }
    Ok(())
}

fn options_from_args(args: &GraphArgs) -> Result<(Options, Format)> {
    let task_status: Vec<String> = args
        .task_status
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let spec_status: Vec<String> = args
        .spec_status
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    check_statuses("--task-status", &task_status, crate::schema::task::STATUSES)?;
    check_statuses("--spec-status", &spec_status, crate::schema::spec::STATUSES)?;
    let specs = args
        .specs
        .iter()
        .map(|s| parse_tree_spec(s))
        .collect::<Result<Vec<_>>>()?;
    let search = match args.search.as_deref().map(str::trim) {
        Some("") => bail!("--search requires non-empty text"),
        other => other.map(str::to_string),
    };
    if args.search_mode.is_some() && search.is_none() {
        bail!(
            "--search-mode has no effect without --search <TEXT>; add --search or drop --search-mode"
        );
    }
    let search_mode = match args.search_mode.as_deref() {
        Some("filter") => SearchMode::Filter,
        _ => SearchMode::Highlight,
    };
    let Some(format) = Format::parse(&args.format) else {
        bail!(
            "invalid --format `{}`; accepted values: {}",
            args.format,
            Format::NAMES.join(", ")
        );
    };
    let opts = Options {
        trees: args.trees.clone(),
        specs,
        task_status,
        spec_status,
        ready: args.ready,
        gated: args.gated,
        search,
        search_mode,
        include_discoveries: args.include.iter().any(|i| i == "discoveries"),
        include_closed_trees: args.include.iter().any(|i| i == "closed-trees"),
        // The html page's detail panel and search need the text fields.
        detail: args.detail || format == Format::Html,
        no_ghosts: args.no_ghosts,
    };
    Ok((opts, format))
}

/// Echo every flag as given (`null` / `[]` / `false` when unset).
fn filters_echo(args: &GraphArgs) -> Value {
    json!({
        "tree": args.trees,
        "spec": args.specs,
        "task_status": args.task_status,
        "spec_status": args.spec_status,
        "ready": args.ready,
        "gated": args.gated,
        "search": args.search,
        "search_mode": args.search_mode,
        "include": args.include,
        "detail": args.detail,
        "no_ghosts": args.no_ghosts,
        "format": args.format,
    })
}

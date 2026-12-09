//! Deterministic generator for a production-shaped synthetic estate.
//!
//! Writes `claims/<asserter>/log.jsonl` files directly, line for line in
//! the shape `synthesist`'s write path produces (see
//! `SynthStore::append` / `build_jsonld_doc` in `src/store.rs`): the
//! same inline `@context`, the same compact predicates, the same
//! blake3-over-canonical-tuple claim id, the same timestamp form, and
//! the same per-command prop sets (`tree add`, `spec add`, `task add`,
//! `task claim`, `task done`, `discovery add`, `phase set`,
//! `session start`, `session close`). Writing directly is orders of
//! magnitude faster than driving the CLI, which rebuilds the index
//! after every write. `tests/substrate_estate.rs` proves the CLI reads
//! a generated estate back with the counts recorded in [`Manifest`],
//! and compares generated lines field by field with lines the CLI
//! writes.
//!
//! Every value is derived from [`EstateParams::seed`] through a
//! splitmix64 stream; the same params always produce byte-identical
//! logs. No private data: all text comes from a fixed word list.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

/// `$USER` every harness process runs with; asserters are
/// `user:local:<USER>:<session>`.
pub const USER: &str = "bench";

/// Size and shape knobs for a generated estate.
#[derive(Clone, Debug)]
pub struct EstateParams {
    /// Preset name, echoed in reports.
    pub name: &'static str,
    /// Seed for every random choice.
    pub seed: u64,
    /// Number of trees.
    pub trees: usize,
    /// Specs per tree.
    pub specs_per_tree: usize,
    /// Tasks planned per spec.
    pub tasks_per_spec: usize,
    /// Background sessions; each is its own asserter log. Must be at
    /// least `trees * specs_per_tree` (every spec has a planner session).
    pub sessions: usize,
    /// Percent of tasks driven to `done` (a pending -> in_progress ->
    /// done supersession chain of three claims).
    pub done_pct: u32,
    /// Average discoveries per session, times ten.
    pub discoveries_x10: u32,
    /// Percent of background sessions left open (not closed).
    pub open_session_pct: u32,
    /// Text length scale in percent; 100 = production-like lengths.
    pub text_scale_pct: u32,
    /// Reserved worker slots for the multi-process tests: each slot is
    /// an open session in EXECUTE with its own spec of pending tasks.
    pub storm_slots: usize,
    /// Pending tasks per storm slot.
    pub storm_tasks: usize,
}

impl EstateParams {
    /// Fast preset for the default `cargo test` run (~1.4k claims).
    pub fn small() -> Self {
        Self {
            name: "small",
            seed: 0x5eed_0001,
            trees: 4,
            specs_per_tree: 5,
            tasks_per_spec: 8,
            sessions: 60,
            done_pct: 70,
            discoveries_x10: 15,
            open_session_pct: 5,
            text_scale_pct: 100,
            storm_slots: 8,
            storm_tasks: 24,
        }
    }

    /// Production-scale preset: ~2,300 logs, ~39k claims, ~50 MB.
    pub fn large() -> Self {
        Self {
            name: "large",
            seed: 0x5eed_0002,
            trees: 40,
            specs_per_tree: 15,
            tasks_per_spec: 12,
            sessions: 2_292,
            done_pct: 75,
            discoveries_x10: 15,
            open_session_pct: 3,
            text_scale_pct: 180,
            storm_slots: 8,
            storm_tasks: 24,
        }
    }

    /// Preset by name (`small` | `large`).
    pub fn preset(name: &str) -> Self {
        match name {
            "large" => Self::large(),
            "small" => Self::small(),
            other => panic!("unknown estate preset {other:?}; use small or large"),
        }
    }

    /// Preset named by `SUBSTRATE_ESTATE` (default `small`), with at
    /// least `SUBSTRATE_N` storm slots (extra slots are generated after
    /// everything else, so the rest of the estate is unchanged).
    pub fn from_env() -> Self {
        let mut p = Self::preset(
            std::env::var("SUBSTRATE_ESTATE")
                .as_deref()
                .unwrap_or("small"),
        );
        if let Some(n) = std::env::var("SUBSTRATE_N")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            p.storm_slots = p.storm_slots.max(n);
        }
        p
    }
}

/// A reserved worker slot (see [`EstateParams::storm_slots`]).
#[derive(Clone, Debug)]
pub struct StormSlot {
    pub tree: String,
    pub spec: String,
    pub session: String,
    /// Pending task ids, claimable in order.
    pub tasks: Vec<String>,
}

/// What the generator wrote: the expected read-back of the estate.
#[derive(Clone, Debug, Default)]
pub struct Manifest {
    /// Raw claim count per claim type (`status.claim_counts` shape).
    pub claim_counts: BTreeMap<String, usize>,
    pub total_claims: usize,
    /// Asserter logs written.
    pub logs: usize,
    /// Total bytes across all logs.
    pub bytes: u64,
    /// Live task status per `tree/spec` -> task id.
    pub live_tasks: BTreeMap<String, BTreeMap<String, String>>,
    /// Discoveries per `tree/spec`.
    pub discoveries: BTreeMap<String, usize>,
    /// Session ids left open (background + storm slots).
    pub open_sessions: Vec<String>,
    /// Tree names.
    pub trees: Vec<String>,
    pub storm: Vec<StormSlot>,
}

// ---------------------------------------------------------------------
// Deterministic randomness and text
// ---------------------------------------------------------------------

/// splitmix64: tiny, fast, good enough for shaping test data.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Uniform in `lo..=hi`.
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next_u64() % ((hi - lo + 1) as u64)) as usize
    }
    /// True with probability `pct` percent.
    pub fn pct(&mut self, pct: u32) -> bool {
        (self.next_u64() % 100) < pct as u64
    }
    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[(self.next_u64() % xs.len() as u64) as usize]
    }
}

const WORDS: &[&str] = &[
    "index",
    "rebuild",
    "session",
    "writer",
    "reader",
    "lock",
    "cache",
    "claim",
    "log",
    "supersede",
    "phase",
    "agree",
    "execute",
    "reflect",
    "report",
    "spec",
    "task",
    "tree",
    "discovery",
    "outcome",
    "campaign",
    "gamma",
    "redb",
    "heads",
    "signal",
    "append",
    "rename",
    "fsync",
    "durable",
    "atomic",
    "concurrent",
    "process",
    "latency",
    "throughput",
    "p95",
    "budget",
    "regression",
    "baseline",
    "fixture",
    "harness",
    "migration",
    "schema",
    "shape",
    "validate",
    "predicate",
    "subject",
    "object",
    "triple",
    "query",
    "scan",
    "prefix",
    "range",
    "table",
    "page",
    "compaction",
    "growth",
    "estate",
    "union",
    "asserter",
    "provenance",
    "attribution",
    "timestamp",
    "canonical",
    "hash",
    "blake3",
    "deterministic",
    "seed",
    "agent",
    "harness",
    "operator",
    "review",
    "merge",
    "request",
    "pipeline",
    "release",
    "tag",
    "docs",
    "changelog",
    "readme",
    "contract",
    "surface",
    "command",
    "flag",
    "output",
    "json",
    "parse",
    "error",
    "message",
    "retry",
    "backoff",
    "jitter",
    "timeout",
    "deadline",
    "budget",
    "memory",
    "allocation",
    "buffer",
    "stream",
    "iterator",
    "batch",
    "incremental",
    "full",
    "partial",
    "stale",
    "fresh",
    "warm",
    "cold",
    "start",
    "stop",
    "close",
    "open",
    "list",
    "show",
    "update",
    "claim",
    "done",
    "block",
    "wait",
    "cancel",
    "ready",
    "acceptance",
    "criterion",
    "verify",
    "dependency",
    "cycle",
    "graph",
    "edge",
    "node",
    "overlay",
    "plan",
    "risk",
    "drift",
    "audit",
    "the",
    "a",
    "and",
    "of",
    "to",
    "in",
    "for",
    "with",
    "on",
    "when",
    "after",
    "before",
    "under",
    "across",
    "between",
    "without",
    "every",
    "each",
    "one",
    "two",
    "three",
    "many",
    "few",
];

const EXTS: &[&str] = &["rs", "md", "toml", "sh", "json"];
const DIRS: &[&str] = &["src", "claim/src", "tests", "docs", "scripts"];

/// A sentence-ish string of roughly `lo..=hi` characters (scaled).
fn text(rng: &mut Rng, lo: usize, hi: usize, scale_pct: u32) -> String {
    let lo = (lo * scale_pct as usize / 100).max(4);
    let hi = (hi * scale_pct as usize / 100).max(lo);
    let target = rng.range(lo, hi);
    let mut s = String::with_capacity(target + 16);
    let mut first = true;
    while s.len() < target {
        let w = *rng.pick(WORDS);
        if !first {
            s.push(if rng.pct(8) { ',' } else { ' ' });
            if s.ends_with(',') {
                s.push(' ');
            }
        }
        if first {
            let mut c = w.chars();
            if let Some(h) = c.next() {
                s.extend(h.to_uppercase());
                s.push_str(c.as_str());
            }
        } else {
            s.push_str(w);
        }
        first = false;
    }
    s.push('.');
    s
}

fn file_list(rng: &mut Rng) -> Vec<Value> {
    let n = rng.range(0, 3);
    (0..n)
        .map(|_| {
            let d = *rng.pick(DIRS);
            let w = *rng.pick(&WORDS[..60]);
            let e = *rng.pick(EXTS);
            Value::String(format!("{d}/{w}.{e}"))
        })
        .collect()
}

// ---------------------------------------------------------------------
// Wire format (mirrors src/wire_format.rs and src/store.rs)
// ---------------------------------------------------------------------

/// The inline `@context` every synthesist claim carries.
pub fn jsonld_context() -> Value {
    json!({
        "nomograph":  "https://nomograph.org/v3/",
        "synthesist": "https://nomograph.org/synthesist/",
        "prov":       "http://www.w3.org/ns/prov#",
        "xsd":        "http://www.w3.org/2001/XMLSchema#",
        "prov:generatedAtTime":  {"@type": "xsd:dateTime"},
        "prov:wasAttributedTo":  {"@type": "@id"},
        "prov:wasRevisionOf":    {"@type": "@id"},
        "nomograph:parentAsserter": {"@type": "@id"},
        "synthesist:supersedes": {"@type": "@id"},
        "synthesist:agreeSnapshot": {"@type": "@id", "@container": "@set"}
    })
}

fn lower_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut up = false;
    for c in s.chars() {
        if c == '_' || c == '-' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(h) => h.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Recursively key-sorted JSON (mirrors `write_canonical` in src/store.rs).
fn write_canonical(v: &Value, buf: &mut Vec<u8>) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            buf.push(b'{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    buf.push(b',');
                }
                buf.extend_from_slice(serde_json::to_string(k).unwrap().as_bytes());
                buf.push(b':');
                write_canonical(&map[*k], buf);
            }
            buf.push(b'}');
        }
        Value::Array(items) => {
            buf.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    buf.push(b',');
                }
                write_canonical(item, buf);
            }
            buf.push(b']');
        }
        other => buf.extend_from_slice(serde_json::to_string(other).unwrap().as_bytes()),
    }
}

/// Full 64-hex claim hash (mirrors `compute_claim_id` in src/store.rs).
pub fn claim_hash(claim_type: &str, props: &Value, asserter: &str, at: &str) -> String {
    let canon = json!({
        "claim_type": claim_type,
        "props": props,
        "asserter": asserter,
        "generated_at": at,
    });
    let mut bytes = Vec::with_capacity(512);
    write_canonical(&canon, &mut bytes);
    blake3::hash(&bytes).to_hex().to_string()
}

/// Build the JSON-LD document `synthesist` writes for one claim.
/// Returns `(short_id, doc)`.
pub fn build_doc(
    claim_type: &str,
    props: &Value,
    asserter: &str,
    at: &str,
    supersedes: Option<&str>,
) -> (String, Value) {
    let short = claim_hash(claim_type, props, asserter, at)[..16].to_string();
    let mut doc = Map::new();
    doc.insert("@context".into(), jsonld_context());
    doc.insert(
        "@id".into(),
        Value::String(format!("synthesist:claim/{short}")),
    );
    doc.insert(
        "@type".into(),
        Value::String(format!("synthesist:{}", title_case(claim_type))),
    );
    doc.insert("prov:generatedAtTime".into(), Value::String(at.into()));
    doc.insert(
        "prov:wasAttributedTo".into(),
        Value::String(format!("asserter:{asserter}")),
    );
    if let Some(s) = supersedes {
        doc.insert(
            "synthesist:supersedes".into(),
            Value::String(format!("synthesist:claim/{s}")),
        );
    }
    if let Some(m) = props.as_object() {
        for (k, v) in m {
            doc.insert(format!("synthesist:{}", lower_camel(k)), v.clone());
        }
    }
    (short, Value::Object(doc))
}

/// Discovery id (mirrors `discovery_id` in src/cmd_discovery.rs).
pub fn discovery_id(finding: &str, date: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    "discovery".hash(&mut h1);
    finding.hash(&mut h1);
    date.hash(&mut h1);
    let a = h1.finish();
    let mut h2 = std::collections::hash_map::DefaultHasher::new();
    "v2".hash(&mut h2);
    date.hash(&mut h2);
    finding.hash(&mut h2);
    let b = h2.finish();
    let hex = format!("{a:016x}{b:016x}");
    format!("d-{}", &hex[..12])
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a unix time in milliseconds.
pub fn iso_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let milli = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Howard Hinnant's days -> (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------
// Generator
// ---------------------------------------------------------------------

/// Accumulates log lines per asserter plus the expected read-back.
struct Writer {
    logs: BTreeMap<String, String>,
    clock_ms: i64,
    manifest: Manifest,
}

impl Writer {
    /// Append one claim to `session`'s log; returns its short id.
    fn emit(
        &mut self,
        session: &str,
        claim_type: &str,
        props: &Value,
        sup: Option<&str>,
    ) -> String {
        // ~40 s between claims, strictly increasing: lexical order of
        // the timestamps is chronological order, as the index requires.
        self.clock_ms += 40_000 + (self.clock_ms % 7) * 113;
        let at = iso_millis(self.clock_ms);
        let asserter = format!("user:local:{USER}:{session}");
        let (short, doc) = build_doc(claim_type, props, &asserter, &at, sup);
        let line = serde_json::to_string(&doc).unwrap();
        let buf = self
            .logs
            .entry(format!("user-local-{USER}-{session}"))
            .or_default();
        buf.push_str(&line);
        buf.push('\n');
        *self
            .manifest
            .claim_counts
            .entry(claim_type.to_string())
            .or_default() += 1;
        self.manifest.total_claims += 1;
        short
    }

    fn date(&self) -> String {
        iso_millis(self.clock_ms)[..10].to_string()
    }
}

/// Live task head during generation.
struct TaskHead {
    id: String,
    claim: String,
    props: Value,
}

fn task_key(tree: &str, spec: &str) -> String {
    format!("{tree}/{spec}")
}

/// Phase chain helper: emits `names` in order, each superseding the last.
fn phases(w: &mut Writer, session: &str, prior: Option<String>, names: &[&str]) -> Option<String> {
    let mut prev = prior;
    for n in names {
        let props = json!({"session_id": session, "name": n});
        prev = Some(w.emit(session, "phase", &props, prev.as_deref()));
    }
    prev
}

/// Generate an estate under `data_dir/claims/`. `data_dir` is what the
/// CLI takes as `--data-dir`. Returns the expected read-back.
pub fn generate(data_dir: &Path, p: &EstateParams) -> Manifest {
    let n_specs = p.trees * p.specs_per_tree;
    assert!(
        p.sessions >= n_specs,
        "sessions ({}) must cover every spec ({n_specs})",
        p.sessions
    );
    let mut rng = Rng::new(p.seed);
    let scale = p.text_scale_pct;
    let mut w = Writer {
        logs: BTreeMap::new(),
        // 2026-01-05T00:00:00.000Z
        clock_ms: 1_767_571_200_000,
        manifest: Manifest::default(),
    };

    let tree_names: Vec<String> = (0..p.trees).map(|t| format!("tree{t:02}")).collect();
    let specs: Vec<(String, String)> = (0..n_specs)
        .map(|i| {
            (
                tree_names[i / p.specs_per_tree].clone(),
                format!("spec{:03}", i % p.specs_per_tree),
            )
        })
        .collect();
    let mut tree_made = vec![false; p.trees];
    let mut heads: Vec<Vec<TaskHead>> = (0..n_specs).map(|_| Vec::new()).collect();
    let sessions_for: Vec<usize> = (0..n_specs)
        .map(|s| p.sessions / n_specs + usize::from(s < p.sessions % n_specs))
        .collect();
    let mut seen_for = vec![0usize; n_specs];
    let done_target = p.tasks_per_spec * p.done_pct as usize / 100;

    for i in 0..p.sessions {
        let si = i % n_specs;
        let (tree, spec) = specs[si].clone();
        let sid = format!("gen-{i:05}");
        let slot = seen_for[si];
        seen_for[si] += 1;

        let mut sprops = Map::new();
        sprops.insert("id".into(), json!(sid));
        sprops.insert("tree".into(), json!(tree));
        sprops.insert("spec".into(), json!(spec));
        sprops.insert("summary".into(), json!(text(&mut rng, 30, 110, scale)));
        let sprops = Value::Object(sprops);
        let start = w.emit(&sid, "session", &sprops, None);
        let mut phase = phases(&mut w, &sid, None, &["plan"]);

        if slot == 0 {
            // Planner: tree (first spec of the tree), spec, tasks.
            let ti = si / p.specs_per_tree;
            if !tree_made[ti] {
                tree_made[ti] = true;
                let props = json!({"name": tree, "description": text(&mut rng, 40, 160, scale)});
                w.emit(&sid, "tree", &props, None);
            }
            let mut props = Map::new();
            props.insert("tree".into(), json!(tree));
            props.insert("id".into(), json!(spec));
            props.insert("goal".into(), json!(text(&mut rng, 80, 320, scale)));
            props.insert("status".into(), json!("active"));
            props.insert("topics".into(), json!([spec]));
            if rng.pct(60) {
                props.insert("constraints".into(), json!(text(&mut rng, 80, 400, scale)));
            }
            if rng.pct(30) {
                props.insert("decisions".into(), json!(text(&mut rng, 80, 400, scale)));
            }
            w.emit(&sid, "spec", &Value::Object(props), None);
            for t in 1..=p.tasks_per_spec {
                let deps: Vec<String> = if t > 1 && rng.pct(40) {
                    vec![format!("t{}", t - 1)]
                } else {
                    vec![]
                };
                let mut props = json!({
                    "tree": tree, "spec": spec, "id": format!("t{t}"),
                    "summary": text(&mut rng, 30, 120, scale),
                    "status": "pending",
                    "depends_on": deps,
                    "files": file_list(&mut rng),
                });
                if rng.pct(70) {
                    props["description"] = json!(text(&mut rng, 150, 900, scale));
                }
                let claim = w.emit(&sid, "task", &props, None);
                heads[si].push(TaskHead {
                    id: format!("t{t}"),
                    claim,
                    props,
                });
            }
        }
        phase = phases(&mut w, &sid, phase, &["agree", "execute"]);

        // Work: this session's share of the tasks driven to done.
        let n = sessions_for[si];
        let chunk = done_target.div_ceil(n);
        let lo = (slot * chunk).min(done_target);
        let hi = ((slot + 1) * chunk).min(done_target);
        let mut work: Vec<(usize, bool)> = (lo..hi).map(|t| (t, true)).collect();
        if slot + 1 == n && done_target < p.tasks_per_spec && rng.pct(50) {
            work.push((done_target, false)); // leave one in_progress
        }
        for (t, finish) in work {
            let h = &mut heads[si][t];
            let mut props = h.props.clone();
            props["status"] = json!("in_progress");
            props["owner"] = json!(sid);
            h.claim = w.emit(&sid, "task", &props, Some(&h.claim));
            if let Some(m) = props.as_object_mut() {
                m.remove("owner");
            }
            h.props = props;
            if finish {
                let mut props = h.props.clone();
                props["status"] = json!("done");
                h.claim = w.emit(&sid, "task", &props, Some(&h.claim));
                h.props = props;
            }
        }

        let nd =
            p.discoveries_x10 as usize / 10 + usize::from(rng.pct((p.discoveries_x10 % 10) * 10));
        for _ in 0..nd {
            let finding = text(&mut rng, 100, 600, scale);
            let date = w.date();
            let mut props = Map::new();
            props.insert("tree".into(), json!(tree));
            props.insert("spec".into(), json!(spec));
            props.insert("id".into(), json!(discovery_id(&finding, &date)));
            props.insert("date".into(), json!(date));
            props.insert("finding".into(), json!(finding));
            if rng.pct(50) {
                props.insert(
                    "impact".into(),
                    json!(*rng.pick(&["low", "medium", "high"])),
                );
            }
            if rng.pct(30) {
                props.insert("action".into(), json!(text(&mut rng, 40, 200, scale)));
            }
            w.emit(&sid, "discovery", &Value::Object(props), None);
            *w.manifest
                .discoveries
                .entry(task_key(&tree, &spec))
                .or_default() += 1;
        }

        if rng.pct(p.open_session_pct) {
            w.manifest.open_sessions.push(sid);
            continue;
        }
        phases(&mut w, &sid, phase, &["reflect", "report"]);
        w.emit(&sid, "session", &sprops, Some(&start));
    }

    for (si, hs) in heads.iter().enumerate() {
        let (tree, spec) = &specs[si];
        let m = w
            .manifest
            .live_tasks
            .entry(task_key(tree, spec))
            .or_default();
        for h in hs {
            m.insert(
                h.id.clone(),
                h.props["status"].as_str().unwrap().to_string(),
            );
        }
    }

    // Storm slots: open sessions in EXECUTE, each with its own spec of
    // independent pending tasks, so concurrent workers never contend
    // for the same task.
    for k in 0..p.storm_slots {
        let sid = format!("storm-w{k}");
        let tree = "storm".to_string();
        let spec = format!("w{k}");
        let sprops = json!({"id": sid, "tree": tree, "spec": spec, "summary": "storm worker slot"});
        w.emit(&sid, "session", &sprops, None);
        let phase = phases(&mut w, &sid, None, &["plan"]);
        if k == 0 {
            let props = json!({"name": tree, "description": "Reserved worker slots for the substrate harness."});
            w.emit(&sid, "tree", &props, None);
        }
        let props = json!({
            "tree": tree, "id": spec, "goal": text(&mut rng, 80, 200, scale),
            "status": "active", "topics": [spec],
        });
        w.emit(&sid, "spec", &props, None);
        let mut ids = Vec::new();
        let mut live = BTreeMap::new();
        for t in 1..=p.storm_tasks {
            let props = json!({
                "tree": tree, "spec": spec, "id": format!("t{t}"),
                "summary": text(&mut rng, 30, 120, scale),
                "status": "pending", "depends_on": [], "files": [],
            });
            w.emit(&sid, "task", &props, None);
            ids.push(format!("t{t}"));
            live.insert(format!("t{t}"), "pending".into());
        }
        w.manifest.live_tasks.insert(task_key(&tree, &spec), live);
        phases(&mut w, &sid, phase, &["agree", "execute"]);
        w.manifest.open_sessions.push(sid.clone());
        w.manifest.storm.push(StormSlot {
            tree,
            spec,
            session: sid,
            tasks: ids,
        });
    }

    let mut trees: Vec<String> = tree_names;
    if p.storm_slots > 0 {
        trees.push("storm".into());
    }
    trees.sort();
    w.manifest.trees = trees;

    let claims = data_dir.join("claims");
    fs::create_dir_all(&claims).unwrap();
    for (dir, body) in &w.logs {
        let d = claims.join(dir);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("log.jsonl"), body).unwrap();
        w.manifest.bytes += body.len() as u64;
    }
    w.manifest.logs = w.logs.len();
    w.manifest
}

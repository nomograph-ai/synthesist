//! Incremental indexing equals a full rebuild: a seeded, randomised
//! differential test of the on-disk gamma index.
//!
//! Each seed builds an estate of per-asserter logs (and sometimes a
//! `genesis.jsonld`) and runs a sequence of steps. Every step changes
//! the logs at random (appends, torn trailing lines and their
//! completion, added logs, removed logs, rewrites, untouched rewrites,
//! blank and malformed lines, duplicate `@id`s within and across logs),
//! then brings the shared index current, in this process or in a child
//! process, and compares it with an index built from scratch:
//!
//! - every table, row by row (`pos`, `pso`, `docs`, `docpos`, `meta`),
//!   and the stored per-log records (length, hash, line end);
//! - the typed query surface (counts, live heads, H7 dangling edges,
//!   H9 diamonds, every doc and a scalar per id);
//! - the docs against `LogReader` (the last line for an id wins).
//!
//! Most steps are pure appends, so most opens are updates; the others
//! force full rebuilds and check the switch between the two. Re-opening
//! an index that is current is a no-op and re-checked.
//!
//! `differential_*` cover the copy and in-place update methods (the
//! in-place test re-runs this binary with `NOMOGRAPH_INDEX_COPY_MAX=0`);
//! child-process opens pick a method at random, so both write one file.
//! `concurrent_*` runs several processes appending and opening at once.
//!
//! Short by default. Long run: `GAMMA_DIFF_SEEDS=500 GAMMA_DIFF_STEPS=20
//! cargo test -p nomograph-claim --release --test gamma_incremental`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use nomograph_claim::gamma::Gamma;
use nomograph_claim::log::{LogReader, LogWriter};
use redb::{ReadableDatabase, ReadableTable, TableDefinition};
use serde_json::{Value, json};

const CHILD_OPEN_ENV: &str = "GAMMA_DIFF_OPEN";
const IN_PLACE_ENV: &str = "GAMMA_DIFF_IN_PLACE";
const CONC_ENV: &str = "GAMMA_DIFF_CONC";
const COPY_MAX_ENV: &str = "NOMOGRAPH_INDEX_COPY_MAX";
const SUP: &str = "synthesist:supersedes";
const TYPES: [&str; 2] = ["synthesist:Task", "synthesist:Discovery"];
const IDS: usize = 10;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// splitmix64.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

fn id(n: usize) -> String {
    format!("synthesist:claim/c{n}")
}

/// One claim line (terminated), from a small pool of ids so that ids
/// repeat within and across logs.
fn claim_line(rng: &mut Rng) -> String {
    let status = ["pending", "done", "blocked"][rng.below(3)];
    let mut doc = json!({
        "@id": id(rng.below(IDS)),
        "@type": TYPES[rng.below(TYPES.len())],
        "synthesist:status": status,
        "synthesist:tags": [format!("t{}", rng.below(3)), "x"],
        "prov:generatedAtTime": if rng.chance(90) {
            "2026-12-09T00:00:00.000Z"
        } else {
            "yesterday"
        },
    });
    if rng.chance(40) {
        doc[SUP] = json!(id(rng.below(IDS + 3)));
    }
    format!("{doc}\n")
}

/// A claim `LogWriter` accepts (it requires the PROV envelope).
fn env_doc(cid: &str, ty: &str, extra: Option<(&str, &str)>) -> Value {
    let mut d = json!({
        "@id": cid,
        "@type": ty,
        "prov:generatedAtTime": "2026-12-09T00:00:00.000Z",
        "prov:wasAttributedTo": "asserter:user:local:t",
    });
    if let Some((k, v)) = extra {
        d[k] = json!(v);
    }
    d
}

/// Bytes to append: claim lines, sometimes a blank or malformed line.
fn chunk(rng: &mut Rng) -> Vec<u8> {
    let mut out = String::new();
    for _ in 0..1 + rng.below(4) {
        match rng.below(12) {
            0 => out.push_str("   \n"),
            1 => out.push_str("{\"no\": \"id\"}\n"),
            2 => out.push_str("not json\n"),
            _ => out.push_str(&claim_line(rng)),
        }
    }
    out.into_bytes()
}

/// The estate: log key (relative path) -> bytes, mirrored on disk.
struct Estate {
    claims: PathBuf,
    logs: BTreeMap<String, Vec<u8>>,
    /// The rest of a torn line, per log.
    torn: BTreeMap<String, Vec<u8>>,
}

impl Estate {
    fn path(&self, key: &str) -> PathBuf {
        self.claims.join(key)
    }

    fn write(&mut self, key: &str, bytes: Vec<u8>) {
        let p = self.path(key);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, &bytes).unwrap();
        self.logs.insert(key.to_string(), bytes);
    }

    fn append(&mut self, key: &str, bytes: &[u8]) {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(self.path(key))
            .unwrap();
        f.write_all(bytes).unwrap();
        self.logs.get_mut(key).unwrap().extend_from_slice(bytes);
    }

    fn pick(&self, rng: &mut Rng) -> Option<String> {
        let keys: Vec<&String> = self.logs.keys().collect();
        (!keys.is_empty()).then(|| keys[rng.below(keys.len())].clone())
    }

    fn new_key(rng: &mut Rng) -> String {
        if rng.chance(8) {
            return "genesis.jsonld".to_string();
        }
        // Names chosen so byte order and per-component order differ.
        let names = ["a", "a-b", "aa", "b", "user-local-z", "Z", "a0"];
        format!("{}/log.jsonl", names[rng.below(names.len())])
    }

    /// One random change. Returns whether it was a pure append.
    fn mutate(&mut self, rng: &mut Rng) -> &'static str {
        let roll = rng.below(100);
        let Some(key) = self.pick(rng).filter(|_| roll >= 8) else {
            let key = Self::new_key(rng);
            if self.logs.contains_key(&key) {
                return "noop";
            }
            self.write(&key, chunk(rng));
            return "add";
        };
        match roll {
            8..=59 => {
                if let Some(rest) = self.torn.remove(&key) {
                    if rng.chance(if rest == b"\n" { 60 } else { 15 }) {
                        // Completed by other bytes: the tail (perhaps a
                        // whole claim) becomes a malformed line.
                        self.append(&key, b" junk\n");
                        "spoil-torn"
                    } else {
                        self.append(&key, &rest);
                        "complete-torn"
                    }
                } else {
                    let c = chunk(rng);
                    self.append(&key, &c);
                    "append"
                }
            }
            60..=71 => {
                if self.torn.contains_key(&key) {
                    return "noop";
                }
                // A torn line: a prefix of a claim line, or (sometimes)
                // a whole claim without its newline, which parses.
                let line = claim_line(rng).into_bytes();
                let cut = if rng.chance(30) {
                    line.len() - 1
                } else {
                    1 + rng.below(line.len() - 2)
                };
                self.append(&key, &line[..cut]);
                self.torn.insert(key, line[cut..].to_vec());
                "torn"
            }
            72..=77 => {
                self.torn.remove(&key);
                fs::remove_file(self.path(&key)).unwrap();
                self.logs.remove(&key);
                "remove"
            }
            78..=85 => {
                self.torn.remove(&key);
                let mut b = self.logs[&key].clone();
                if b.is_empty() || rng.chance(30) {
                    b = chunk(rng);
                } else if rng.chance(50) {
                    // Truncate to a random length.
                    b.truncate(rng.below(b.len()));
                } else {
                    // Same length, one byte changed: an edit only the
                    // hash notices.
                    let i = rng.below(b.len());
                    b[i] = if b[i] == b'1' { b'2' } else { b'1' };
                }
                self.write(&key, b);
                "rewrite"
            }
            86..=91 => {
                // Rewrite with identical bytes: metadata moves, content
                // does not.
                let b = self.logs[&key].clone();
                self.write(&key, b);
                "touch"
            }
            _ => {
                // Appends to several logs at once.
                for _ in 0..2 {
                    if let Some(k) = self.pick(rng)
                        && !self.torn.contains_key(&k)
                    {
                        let c = chunk(rng);
                        self.append(&k, &c);
                    }
                }
                "multi-append"
            }
        }
    }
}

const TABLES: [&str; 5] = ["pos", "pso", "docs", "docpos", "meta"];

/// Every table of the index file at `path`, as sorted rows.
fn dump(path: &Path) -> BTreeMap<&'static str, Vec<(String, String)>> {
    let mut b = redb::Builder::new();
    b.set_concurrency_mode(redb::ConcurrencyMode::SingleWriter);
    let db = b.open_read_only(path).unwrap();
    let r = db.begin_read().unwrap();
    let mut out = BTreeMap::new();
    for name in TABLES {
        let rows = if name == "pos" || name == "pso" {
            let t = r.open_table(TableDefinition::<&str, ()>::new(name)).unwrap();
            t.iter()
                .unwrap()
                .map(|e| (e.unwrap().0.value().to_string(), String::new()))
                .collect()
        } else {
            let t = r.open_table(TableDefinition::<&str, &str>::new(name)).unwrap();
            t.iter()
                .unwrap()
                .map(|e| {
                    let (k, v) = e.unwrap();
                    (k.value().to_string(), v.value().to_string())
                })
                .collect()
        };
        out.insert(name, rows);
    }
    out
}

/// The query surface of `g`, rendered for comparison.
fn queries(g: &Gamma) -> Vec<String> {
    let mut out = vec![format!("total {}", g.count_total().unwrap())];
    for t in TYPES {
        out.push(format!("type {t} {}", g.count_by_type(t).unwrap()));
        out.push(format!("live {t} {:?}", g.live_heads(t, SUP).unwrap()));
        for s in ["pending", "done", "blocked"] {
            let n = g
                .count_by_type_and_value(t, "synthesist:status", s)
                .unwrap();
            out.push(format!("status {t} {s} {n}"));
        }
    }
    out.push(format!("dangling {:?}", g.dangling_supersedes(SUP).unwrap()));
    out.push(format!("diamonds {:?}", g.diamond_conflicts(SUP).unwrap()));
    for n in 0..IDS + 3 {
        out.push(format!("doc {n} {:?}", g.doc(&id(n)).unwrap()));
        out.push(format!(
            "status {n} {:?}",
            g.scalar(&id(n), "synthesist:status").unwrap()
        ));
    }
    out
}

/// Stored per-log records without the volatile metadata.
fn records(g: &Gamma) -> Vec<(String, u64, String, u64)> {
    g.stored_signal()
        .unwrap()
        .expect("signal")
        .logs
        .into_iter()
        .map(|(k, r)| (k, r.len, r.hash, r.line_end))
        .collect()
}

/// Docs by `LogReader`: the last line for an id wins.
fn reader_docs(claims: &Path) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for c in LogReader::new(claims).unwrap().iter_claims().flatten() {
        out.insert(c.id.0, c.raw);
    }
    out
}

/// Bring the shared index current in a child process (this binary,
/// `child_open`), with a random update method.
fn open_in_child(index: &Path, claims: &Path, rng: &mut Rng) {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", "child_open", "--nocapture", "--test-threads", "1"])
        .env(CHILD_OPEN_ENV, format!("{}\n{}", index.display(), claims.display()));
    if rng.chance(50) {
        cmd.env(COPY_MAX_ENV, "0");
    } else {
        cmd.env_remove(COPY_MAX_ENV);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "child open failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Child-mode entry point: open one index. No-op unless asked.
#[test]
fn child_open() {
    let Ok(v) = std::env::var(CHILD_OPEN_ENV) else {
        return;
    };
    let (index, claims) = v.split_once('\n').unwrap();
    Gamma::open(Path::new(index), Path::new(claims)).unwrap();
}

/// Compare the shared index with one built from scratch, and with
/// `LogReader`. `ctx` names the seed and step.
fn compare(index: &Path, claims: &Path, scratch_dir: &Path, ctx: &str) {
    let inc = Gamma::open(index, claims).unwrap();
    let fresh_path = scratch_dir.join(format!("fresh-{}.gamma", rand_suffix()));
    let fresh = Gamma::open(&fresh_path, claims).unwrap();
    assert_eq!(queries(&inc), queries(&fresh), "{ctx}: queries differ");
    assert_eq!(records(&inc), records(&fresh), "{ctx}: log records differ");
    let expected = reader_docs(claims);
    for n in 0..IDS + 3 {
        assert_eq!(
            inc.doc(&id(n)).unwrap().as_ref(),
            expected.get(&id(n)),
            "{ctx}: doc {n} is not the last line for its id"
        );
    }
    drop(inc);
    drop(fresh);
    let (a, b) = (dump(index), dump(&fresh_path));
    for t in TABLES {
        assert_eq!(a[t], b[t], "{ctx}: table {t} differs");
    }
    fs::remove_file(&fresh_path).unwrap();
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[derive(Default, Debug)]
struct Tally {
    seeds: u64,
    steps: u64,
    ops: BTreeMap<&'static str, u64>,
    updates: u64,
    rebuilds: u64,
    current: u64,
    child_opens: u64,
}

/// Run the differential over `GAMMA_DIFF_SEEDS` seeds (from `base`).
fn run_differential(base: u64, label: &str) {
    let seeds = env_u64("GAMMA_DIFF_SEEDS", 12);
    let steps = env_u64("GAMMA_DIFF_STEPS", 10);
    let child_pct = env_u64("GAMMA_DIFF_CHILD_PCT", 25) as usize;
    let mut tally = Tally::default();
    for seed in base..base + seeds {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path().join("claims");
        fs::create_dir_all(&claims).unwrap();
        let index = claims.join("_view2.gamma");
        let mut rng = Rng(seed);
        let mut e = Estate {
            claims: claims.clone(),
            logs: BTreeMap::new(),
            torn: BTreeMap::new(),
        };
        for _ in 0..1 + rng.below(3) {
            e.mutate(&mut rng);
        }
        let mut g = Gamma::open(&index, &claims).unwrap();
        for step in 0..steps {
            for _ in 0..1 + rng.below(3) {
                let op = e.mutate(&mut rng);
                *tally.ops.entry(op).or_default() += 1;
            }
            let ctx = format!("{label} seed {seed} step {step}");
            if rng.chance(child_pct) {
                open_in_child(&index, &claims, &mut rng);
                tally.child_opens += 1;
            }
            match g.sync(&claims).unwrap() {
                None => tally.current += 1,
                // A rebuild indexes every claim line; fewer is an update.
                // (A report, not an assertion: an update of a log that
                // was empty also indexes every line.)
                Some(s) if s.claims_loaded < count_claims(&claims) => tally.updates += 1,
                Some(_) => tally.rebuilds += 1,
            }
            // Re-opening a current index changes nothing.
            assert!(g.sync(&claims).unwrap().is_none(), "{ctx}: not idempotent");
            compare(&index, &claims, tmp.path(), &ctx);
            tally.steps += 1;
        }
        tally.seeds += 1;
    }
    println!("GAMMA_DIFF {label} {tally:?}");
}

fn count_claims(claims: &Path) -> usize {
    LogReader::new(claims)
        .unwrap()
        .iter_claims()
        .filter(|c| c.is_ok())
        .count()
}

/// Updates on a copy (the default for small indexes); child processes
/// update in place or on a copy at random.
#[test]
fn differential_copy_matches_a_full_rebuild() {
    run_differential(0, "copy");
}

/// Updates in place: re-runs this test in a child process with
/// `NOMOGRAPH_INDEX_COPY_MAX=0` (the setting is read per open, and the
/// environment of a multi-threaded test process must not be changed).
#[test]
fn differential_in_place_matches_a_full_rebuild() {
    if std::env::var(IN_PLACE_ENV).is_ok() {
        run_differential(1_000_000, "in-place");
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "differential_in_place_matches_a_full_rebuild",
            "--nocapture",
        ])
        .env(IN_PLACE_ENV, "1")
        .env(COPY_MAX_ENV, "0")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    for l in stdout.lines().filter(|l| l.starts_with("GAMMA_DIFF")) {
        println!("{l}");
    }
    assert!(
        out.status.success(),
        "in-place differential failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A torn trailing line is not indexed while torn, and is indexed once
/// completed, by an update.
#[test]
fn torn_line_is_indexed_once_completed() {
    for in_place in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path().join("claims");
        let index = claims.join("_view2.gamma");
        fs::create_dir_all(&claims).unwrap();
        let w = LogWriter::new(&claims).unwrap();
        w.append("user:local:t", &env_doc(&id(1), TYPES[0], None))
            .unwrap();
        let log = claims.join("user-local-t/log.jsonl");
        let line = format!("{}\n", env_doc(&id(2), TYPES[0], None));
        let (head, tail) = line.split_at(line.len() / 2);
        let mut g = Gamma::open(&index, &claims).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(head.as_bytes())
            .unwrap();
        if in_place {
            open_in_place(&index, &claims);
        }
        g.sync(&claims).unwrap();
        assert_eq!(g.doc(&id(2)).unwrap(), None, "a torn line was indexed");
        assert_eq!(g.count_total().unwrap(), 1);
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(tail.as_bytes())
            .unwrap();
        if in_place {
            open_in_place(&index, &claims);
        }
        let stats = g.sync(&claims).unwrap();
        if !in_place {
            assert_eq!(stats.expect("updated").claims_loaded, 1, "not an update");
        }
        assert!(g.doc(&id(2)).unwrap().is_some(), "the completed line was lost");
        assert_eq!(g.count_total().unwrap(), 2);
        let ctx = format!("torn in_place={in_place}");
        compare(&index, &claims, tmp.path(), &ctx);
    }
}

fn open_in_place(index: &Path, claims: &Path) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_open", "--nocapture"])
        .env(CHILD_OPEN_ENV, format!("{}\n{}", index.display(), claims.display()))
        .env(COPY_MAX_ENV, "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Child mode for the concurrent test: append `n` claims to this
/// child's own log, opening the shared index after each, and check that
/// each open sees the write (read-your-own-writes across processes).
#[test]
fn child_concurrent() {
    let Ok(v) = std::env::var(CONC_ENV) else {
        return;
    };
    let mut parts = v.split('\n');
    let (dir, child, n) = (
        PathBuf::from(parts.next().unwrap()),
        parts.next().unwrap().to_string(),
        parts.next().unwrap().parse::<usize>().unwrap(),
    );
    let claims = dir.join("claims");
    let index = claims.join("_view2.gamma");
    fs::create_dir_all(&claims).unwrap();
    let w = LogWriter::new(&claims).unwrap();
    let asserter = format!("user:local:conc{child}");
    for i in 0..n {
        let cid = format!("synthesist:claim/conc-{child}-{i}");
        w.append(&asserter, &env_doc(&cid, TYPES[0], None))
            .unwrap();
        // Also rewrite a shared id now and then: last line wins.
        if i % 3 == 0 {
            w.append(
                &asserter,
                &env_doc(&id(0), TYPES[1], Some(("synthesist:status", "done"))),
            )
            .unwrap();
        }
        let g = Gamma::open(&index, &claims).unwrap();
        assert!(
            g.doc(&cid).unwrap().is_some(),
            "child {child}: own write {i} not visible"
        );
    }
}

/// Several processes append and open the one index at once (half of
/// them updating in place, half on a copy); the result equals a full
/// rebuild.
#[test]
fn concurrent_updates_match_a_full_rebuild() {
    let rounds = env_u64("GAMMA_DIFF_CONC_ROUNDS", 2);
    let children = env_u64("GAMMA_DIFF_CONC_N", 4);
    let n = env_u64("GAMMA_DIFF_CONC_APPENDS", 8);
    for round in 0..rounds {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path().join("claims");
        let index = claims.join("_view2.gamma");
        fs::create_dir_all(&claims).unwrap();
        let w = LogWriter::new(&claims).unwrap();
        w.append("user:local:seed", &env_doc(&id(0), TYPES[0], None))
            .unwrap();
        drop(Gamma::open(&index, &claims).unwrap());
        let procs: Vec<_> = (0..children)
            .map(|c| {
                let mut cmd = Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", "child_concurrent", "--nocapture"]).env(
                    CONC_ENV,
                    format!("{}\n{c}\n{n}", tmp.path().display()),
                );
                if c % 2 == 0 {
                    cmd.env(COPY_MAX_ENV, "0");
                } else {
                    cmd.env_remove(COPY_MAX_ENV);
                }
                cmd.stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for p in procs {
            let out = p.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "round {round}: a child failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        compare(&index, &claims, tmp.path(), &format!("concurrent round {round}"));
        let ids: BTreeSet<String> = reader_docs(&claims).into_keys().collect();
        assert_eq!(ids.len() as u64, 1 + children * n);
    }
}

const CRASH_ENV: &str = "GAMMA_DIFF_CRASH";

/// Child mode for the crash test: open the index for writing as an
/// in-place update does (redb `SingleWriter`), write junk into `docs`,
/// and abort the process before the commit (`before`) or after it,
/// before the clean close (`after`).
#[test]
fn child_crash_mid_update() {
    let Ok(v) = std::env::var(CRASH_ENV) else {
        return;
    };
    let (index, when) = v.split_once('\n').unwrap();
    let mut b = redb::Builder::new();
    b.set_concurrency_mode(redb::ConcurrencyMode::SingleWriter);
    let db = b.open(index).unwrap();
    let w = db.begin_write().unwrap();
    {
        let mut t = w
            .open_table(TableDefinition::<&str, &str>::new("docs"))
            .unwrap();
        t.insert("synthesist:claim/junk", "{}").unwrap();
    }
    if when == "after" {
        w.commit().unwrap();
    }
    std::process::abort();
}

/// An updater that dies mid-update, before or after its commit, never
/// leaves an index that is served wrong: the next open rebuilds it (the
/// file is unclean with no live writer) and it equals a full rebuild,
/// while a reader that had it open keeps its snapshot.
#[test]
fn crashed_in_place_update_is_rebuilt() {
    for when in ["before", "after"] {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path().join("claims");
        fs::create_dir_all(&claims).unwrap();
        let index = claims.join("_view2.gamma");
        let w = LogWriter::new(&claims).unwrap();
        w.append("user:local:t", &env_doc(&id(1), TYPES[0], None))
            .unwrap();
        let held = Gamma::open(&index, &claims).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_crash_mid_update", "--nocapture"])
            .env(CRASH_ENV, format!("{}\n{when}", index.display()))
            .stderr(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{when}: the child did not crash");
        assert_eq!(held.count_total().unwrap(), 1, "{when}: snapshot changed");
        w.append("user:local:t", &env_doc(&id(2), TYPES[0], None))
            .unwrap();
        let g = Gamma::open(&index, &claims).unwrap();
        assert_eq!(g.doc("synthesist:claim/junk").unwrap(), None, "{when}");
        assert_eq!(g.count_total().unwrap(), 2, "{when}");
        drop(g);
        drop(held);
        compare(&index, &claims, tmp.path(), &format!("crash {when}"));
    }
}

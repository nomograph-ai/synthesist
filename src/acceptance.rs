//! Acceptance criteria: run a task's verify commands before `task done`.
//!
//! Each criterion's command runs with `sh -c` in the directory the CLI
//! was invoked from (the code under test, which need not be where the
//! estate lives), with no stdin, a per-command timeout, and its output
//! captured. Every criterion runs even after one fails, so one attempt
//! reports everything that is wrong.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// Default per-command timeout for `task done`.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// How much captured output a failure report carries.
const TAIL_LINES: usize = 20;
const TAIL_BYTES: usize = 4000;

/// How one criterion's command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    /// Exited non-zero; `None` when killed by a signal.
    Failed(Option<i32>),
    TimedOut,
    /// The criterion has no command to run. It does not block.
    NoCommand,
}

/// The result of checking one criterion.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub criterion: String,
    pub verify_cmd: String,
    pub verdict: Verdict,
    /// Tail of the command's combined stdout and stderr.
    pub output_tail: String,
}

impl Outcome {
    pub fn blocks(&self) -> bool {
        matches!(self.verdict, Verdict::Failed(_) | Verdict::TimedOut)
    }

    /// Machine-readable summary for the command's JSON output.
    pub fn to_json(&self) -> Value {
        let result = match self.verdict {
            Verdict::Passed => "passed",
            Verdict::Failed(_) => "failed",
            Verdict::TimedOut => "timed_out",
            Verdict::NoCommand => "not_run",
        };
        json!({
            "criterion": self.criterion,
            "verify_cmd": self.verify_cmd,
            "result": result,
        })
    }
}

/// Run every criterion in `acceptance` (an array of
/// `{criterion, verify_cmd}` objects) and return one outcome each, in
/// order.
pub fn run_all(acceptance: &[Value], timeout: Duration) -> Result<Vec<Outcome>> {
    let mut outcomes = Vec::with_capacity(acceptance.len());
    for (index, item) in acceptance.iter().enumerate() {
        let text = |key: &str| -> String {
            item.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let criterion = text("criterion");
        let verify_cmd = text("verify_cmd");
        let (verdict, output_tail) = if verify_cmd.trim().is_empty() {
            (Verdict::NoCommand, String::new())
        } else {
            run_one(&verify_cmd, timeout, index)
                .with_context(|| format!("run acceptance command `{verify_cmd}`"))?
        };
        outcomes.push(Outcome {
            criterion,
            verify_cmd,
            verdict,
            output_tail,
        });
    }
    Ok(outcomes)
}

/// The message `task done` fails with when any criterion blocks.
/// `path` is the task's `tree/spec/id`.
pub fn failure_report(path: &str, outcomes: &[Outcome], timeout: Duration) -> String {
    let failed = outcomes.iter().filter(|o| o.blocks()).count();
    let mut msg = format!(
        "task {path} stays in_progress: {failed} of {} acceptance criteria failed.\n",
        outcomes.len()
    );
    for (i, o) in outcomes.iter().enumerate().filter(|(_, o)| o.blocks()) {
        let how = match o.verdict {
            Verdict::TimedOut => format!("timed out after {}s", timeout.as_secs()),
            Verdict::Failed(Some(code)) => format!("exited with status {code}"),
            _ => "was killed by a signal".to_string(),
        };
        msg.push_str(&format!(
            "  [{}] {}: `{}` {how}\n",
            i + 1,
            o.criterion,
            o.verify_cmd
        ));
        for line in o.output_tail.lines() {
            msg.push_str(&format!("      | {line}\n"));
        }
    }
    if outcomes
        .iter()
        .any(|o| matches!(o.verdict, Verdict::Failed(Some(127))))
    {
        msg.push_str(
            "Status 127 means the shell found no such command: the criterion may be a \
             description, not a command. Replace it in PLAN or REPLAN with \
             `synthesist task acceptance <tree/spec> <id> --clear`, then add real commands.\n",
        );
    }
    msg.push_str(
        "`task done` is accepted only when every verify command exits 0. Fix the failures \
         and run it again, raise the limit with --verify-timeout <seconds>, or pass \
         --skip-verify to complete the task with the skip recorded on it.",
    );
    msg
}

/// Whether `verify_cmd` starts with something `sh` could run here: a
/// shell builtin or keyword, a path, or a program on `PATH`. Leading
/// `NAME=value` assignments are skipped. A `false` means `task done`
/// would fail with "command not found" on this machine, which is what
/// a criterion written as a description does.
pub fn starts_with_a_command(verify_cmd: &str) -> bool {
    const SHELL_WORDS: [&str; 24] = [
        "!", "(", "{", "[", "[[", ".", ":", "cd", "command", "echo", "eval", "exec", "exit",
        "export", "false", "for", "if", "printf", "set", "source", "test", "true", "type", "while",
    ];
    let is_assignment = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let Some(word) = verify_cmd
        .split_whitespace()
        .find(|word| !is_assignment(word))
    else {
        return false;
    };
    let word = word.trim_start_matches('(');
    if word.is_empty() || SHELL_WORDS.contains(&word) || word.contains('/') {
        return true;
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(word).is_file()))
}

fn run_one(verify_cmd: &str, timeout: Duration, index: usize) -> Result<(Verdict, String)> {
    // Output goes to a file, not a pipe: a pipe would keep us waiting on
    // any grandchild that outlives a timed-out command.
    let capture = CaptureFile::create(index)?;
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(verify_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(capture.handle()?))
        .stderr(Stdio::from(capture.handle()?));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so a timeout can stop the whole command.
        command.process_group(0);
    }
    let mut child = command.spawn().context("start `sh -c`")?;

    let started = Instant::now();
    let verdict = loop {
        if let Some(status) = child.try_wait()? {
            break if status.success() {
                Verdict::Passed
            } else {
                Verdict::Failed(status.code())
            };
        }
        if started.elapsed() >= timeout {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            break Verdict::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok((verdict, capture.tail()))
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

/// A temporary file collecting one command's output; removed on drop.
struct CaptureFile {
    path: PathBuf,
}

impl CaptureFile {
    fn create(index: usize) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Unique per capture within the process, and per process by pid.
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "synthesist-verify-{}-{}-{index}.out",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("create {}", path.display()))?;
        Ok(Self { path })
    }

    fn handle(&self) -> Result<File> {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))
    }

    fn tail(&self) -> String {
        let mut bytes = Vec::new();
        if let Ok(mut f) = File::open(&self.path) {
            let _ = f.read_to_end(&mut bytes);
        }
        tail_of(&String::from_utf8_lossy(&bytes))
    }
}

impl Drop for CaptureFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The last `TAIL_LINES` lines of `text`, capped at `TAIL_BYTES`.
fn tail_of(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let mut tail = lines[start..].join("\n");
    if tail.len() > TAIL_BYTES {
        let mut cut = tail.len() - TAIL_BYTES;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail = tail[cut..].to_string();
    }
    tail
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crit(name: &str, cmd: &str) -> Value {
        json!({"criterion": name, "verify_cmd": cmd})
    }

    #[test]
    fn runs_every_criterion_and_reports_each_verdict() {
        let outcomes = run_all(
            &[
                crit("ok", "echo fine"),
                crit("bad", "echo to-out; echo to-err >&2; exit 3"),
                crit("manual", ""),
                crit("also bad", "false"),
            ],
            Duration::from_secs(30),
        )
        .unwrap();
        let verdicts: Vec<&Verdict> = outcomes.iter().map(|o| &o.verdict).collect();
        assert_eq!(
            verdicts,
            [
                &Verdict::Passed,
                &Verdict::Failed(Some(3)),
                &Verdict::NoCommand,
                &Verdict::Failed(Some(1)),
            ]
        );
        assert_eq!(outcomes[0].output_tail, "fine");
        assert!(outcomes[1].output_tail.contains("to-out"));
        assert!(outcomes[1].output_tail.contains("to-err"));
        assert!(!outcomes[2].blocks());

        let report = failure_report("k/s/t1", &outcomes, Duration::from_secs(30));
        assert!(
            report
                .starts_with("task k/s/t1 stays in_progress: 2 of 4 acceptance criteria failed.\n")
        );
        assert!(
            report.contains("[2] bad: `echo to-out; echo to-err >&2; exit 3` exited with status 3")
        );
        assert!(report.contains("      | to-err"));
        assert!(report.contains("[4] also bad: `false` exited with status 1"));
        assert!(!report.contains("[1]"));
        assert!(report.contains("--skip-verify"));
    }

    #[test]
    fn times_out_without_waiting_for_the_command() {
        let started = Instant::now();
        let outcomes = run_all(
            &[crit("slow", "echo started; sleep 30")],
            Duration::from_millis(300),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(outcomes[0].verdict, Verdict::TimedOut);
        assert_eq!(outcomes[0].output_tail, "started");
    }

    #[test]
    fn tail_keeps_the_last_lines() {
        let text: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let tail = tail_of(&text);
        assert_eq!(tail.lines().count(), TAIL_LINES);
        assert!(tail.starts_with("line 31"));
        assert!(tail.ends_with("line 50"));
        assert!(tail_of(&"x".repeat(TAIL_BYTES * 2)).len() <= TAIL_BYTES);
    }
}

//! Best-effort Herdr integration.
//!
//! Inside a Herdr pane, eirene reports its agent lifecycle state so Herdr
//! lists it as an agent: sidebar state and rollups, notifications when a turn
//! finishes or needs a decision, `herdr agent wait` automation, and the saved
//! session back after a Herdr restart. Herdr sets HERDR_ENV, HERDR_BIN_PATH,
//! and HERDR_PANE_ID on every process in a pane; outside Herdr the
//! integration does nothing. Reports are fire-and-forget: eirene never
//! blocks on or fails because of Herdr.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Herdr's report identity for eirene. A source must not start with "herdr:",
/// which Herdr's own integrations use.
const SOURCE: &str = "eirene";

/// The Herdr pane eirene runs in.
#[derive(Clone)]
pub struct Pane {
    bin: PathBuf,
    id: String,
}

impl Pane {
    /// The pane from Herdr's environment. None outside Herdr: HERDR_ENV must
    /// be 1 and both the owning binary and the pane ID must be present.
    pub fn from_env() -> Option<Self> {
        let env = std::env::var("HERDR_ENV").ok()?;
        let bin = std::env::var("HERDR_BIN_PATH").ok()?;
        let id = std::env::var("HERDR_PANE_ID").ok()?;
        Self::new(&env, &bin, &id)
    }

    fn new(env: &str, bin: &str, id: &str) -> Option<Self> {
        if env == "1" && !bin.is_empty() && !id.is_empty() {
            Some(Self {
                bin: PathBuf::from(bin),
                id: id.to_owned(),
            })
        } else {
            None
        }
    }

    /// Report the agent state, attaching the resume command for a saved
    /// session so Herdr restores it after a restart. The first state report
    /// is what lets Herdr accept a resume command from this source.
    pub fn report(&self, state: &str, session: Option<&str>) {
        let args = report_args(&self.id, report_state(state), session, next_seq());
        self.dispatch(vec![args]);
    }

    /// Report a state after the saved session is gone: release first drops
    /// the resume command Herdr would restore, then the report
    /// re-establishes the agent without it. Both run in order on one thread.
    pub fn report_without_session(&self, state: &str) {
        self.dispatch(vec![
            release_args(&self.id, next_seq()),
            report_args(&self.id, report_state(state), None, next_seq()),
        ]);
    }

    /// Clear eirene's name, state, and resume command from the pane. Herdr
    /// also clears an agent that exits without releasing once the pane is
    /// back at its shell prompt.
    pub fn release(&self) {
        self.dispatch(vec![release_args(&self.id, next_seq())]);
    }

    /// Fire-and-forget: the calls run in order on a small background thread,
    /// so they never block eirene and never interleave. A missing or broken
    /// Herdr binary simply stops the reports.
    fn dispatch(&self, steps: Vec<Vec<String>>) {
        let bin = self.bin.clone();
        let _ = std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                for args in steps {
                    let spawned = Command::new(&bin)
                        .args(&args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                    match spawned {
                        Ok(mut child) => {
                            let _ = child.wait();
                        }
                        Err(_) => break,
                    }
                }
            });
    }
}

/// Herdr's report vocabulary has no "done": a finished turn reports idle,
/// which Herdr shows as done until the person views it.
fn report_state(state: &str) -> &str {
    if state == "done" { "idle" } else { state }
}

fn report_args(id: &str, state: &str, session: Option<&str>, seq: i64) -> Vec<String> {
    let mut args = vec![
        "pane".to_owned(),
        "report-agent".to_owned(),
        id.to_owned(),
        "--source".to_owned(),
        SOURCE.to_owned(),
        "--agent".to_owned(),
        SOURCE.to_owned(),
        "--state".to_owned(),
        state.to_owned(),
        "--seq".to_owned(),
        seq.to_string(),
    ];
    if let Some(session) = session {
        args.extend([
            "--agent-session-id".to_owned(),
            session.to_owned(),
            "--".to_owned(),
            "eirene".to_owned(),
            "--resume".to_owned(),
            session.to_owned(),
        ]);
    }
    args
}

fn release_args(id: &str, seq: i64) -> Vec<String> {
    vec![
        "pane".to_owned(),
        "release-agent".to_owned(),
        id.to_owned(),
        "--source".to_owned(),
        SOURCE.to_owned(),
        "--agent".to_owned(),
        SOURCE.to_owned(),
        "--seq".to_owned(),
        seq.to_string(),
    ]
}

/// Strictly increasing report number. Herdr ignores reports that do not
/// advance its sequence, and two state changes can share a millisecond.
static LAST_SEQ: AtomicI64 = AtomicI64::new(0);

fn next_seq() -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default();
    let mut previous = LAST_SEQ.load(Ordering::Relaxed);
    loop {
        let candidate = now.max(previous + 1);
        match LAST_SEQ.compare_exchange_weak(
            previous,
            candidate,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return candidate,
            Err(current) => previous = current,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";

    #[test]
    fn pane_requires_the_full_herdr_environment() {
        assert!(Pane::new("1", "/bin/herdr", "w1:p1").is_some());
        assert!(Pane::new("0", "/bin/herdr", "w1:p1").is_none());
        assert!(Pane::new("", "/bin/herdr", "w1:p1").is_none());
        assert!(Pane::new("1", "", "w1:p1").is_none());
        assert!(Pane::new("1", "/bin/herdr", "").is_none());
    }

    #[test]
    fn done_reports_as_idle() {
        assert_eq!(report_state("done"), "idle");
        assert_eq!(report_state("working"), "working");
        assert_eq!(report_state("blocked"), "blocked");
        assert_eq!(report_state("idle"), "idle");
    }

    #[test]
    fn report_args_carry_the_source_state_and_sequence() {
        let args = report_args("w1:p1", "working", None, 42);
        let expected: Vec<String> = [
            "pane",
            "report-agent",
            "w1:p1",
            "--source",
            "eirene",
            "--agent",
            "eirene",
            "--state",
            "working",
            "--seq",
            "42",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn report_args_attach_the_resume_command_for_a_saved_session() {
        let args = report_args("w1:p1", "idle", Some(SESSION), 43);
        let expected: Vec<String> = [
            "pane",
            "report-agent",
            "w1:p1",
            "--source",
            "eirene",
            "--agent",
            "eirene",
            "--state",
            "idle",
            "--seq",
            "43",
            "--agent-session-id",
            SESSION,
            "--",
            "eirene",
            "--resume",
            SESSION,
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn release_args_carry_the_source_and_sequence() {
        let args = release_args("w1:p1", 7);
        let expected: Vec<String> = [
            "pane",
            "release-agent",
            "w1:p1",
            "--source",
            "eirene",
            "--agent",
            "eirene",
            "--seq",
            "7",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn sequence_numbers_strictly_increase() {
        let first = next_seq();
        let second = next_seq();
        assert!(second > first);
    }

    #[test]
    fn reports_ignore_a_missing_herdr_binary() {
        let pane = Pane::new("1", "/nonexistent/herdr-binary", "w1:p1").unwrap();
        pane.report("idle", None);
        pane.report("working", Some(SESSION));
        pane.report_without_session("idle");
        pane.release();
        // Nothing to assert beyond "no panic": the thread swallows spawn errors.
    }
}

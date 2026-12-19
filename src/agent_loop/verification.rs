//! Scope a negative check to the behavior, command or runtime that produced it.
//! Search misses and exploratory probes remain visible but don't block a turn.
use crate::providers::ToolResult;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::LazyLock,
};

#[derive(Default)]
pub struct Verification {
    edited: bool,
    pending: BTreeMap<String, String>,
    prompted: BTreeSet<Reminder>,
    stalled: bool,
    planned: bool,
    checked: bool,
    can_verify: bool,
    can_act: bool,
    edit_attempt_failed: bool,
    edit_count: usize,
    last_paths: BTreeSet<String>,
    observations: Observations,
}

// Observations describe the tools that actually succeeded since the most
// recent edit. They never certify the user's outcome on their own.
#[derive(Default, serde::Serialize)]
struct Observations {
    read_back: bool,
    build_passed: bool,
    test_passed: bool,
    named_check_passed: bool,
    runtime_ready: bool,
    image_supplied: bool,
    browser_interaction: bool,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Reminder {
    Failure,
    Plan,
    Check,
    Edit,
}

// Only nudge for a short progress announcement with no delivered answer.
// In particular, a plan requested in plan mode, quoted examples and an
// optional next step at the end of an explanation are not unfinished work.
fn announcement(text: &str) -> bool {
    static NEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:now[ ,]+)?(?:i(?:['’]ll| will| am going to)|let me) (?:first |now )?(?:inspect|read|check|look|verify|run|fix|implement|update|change|edit|create|add|write|start|continue|explore|investigate|test|build)\b[^.?!\n]{0,240}[.\x{2026}]?$").unwrap()
    });
    NEXT.is_match(text.trim()) && !text.to_ascii_lowercase().contains(" if ")
}

fn target(value: &str) -> String {
    let value = value.trim().trim_matches(['\'', '"']);
    let value = value.trim_start_matches("./");
    let Ok(path) = crate::sessions::expand_home(value.into()) else {
        return value.to_owned();
    };
    path.to_string_lossy().into_owned()
}

fn explicit_target(script: &str) -> Option<String> {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?:^|\s)(?:-p|-c|--config|--path)(?:\s+|=)(?:"([^"\n]+)"|'([^'\n]+)'|([^\s;|&]+))"#,
        )
        .unwrap()
    });
    let mut matches = TARGET.captures_iter(script);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    first
        .iter()
        .skip(1)
        .flatten()
        .next()
        .map(|m| target(m.as_str()))
}

pub(super) fn check_key(args: &Value) -> Option<String> {
    let cwd = args["workdir"].as_str().unwrap_or(".");
    if let Some(label) = args["verify"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!("check {cwd} {label}"));
    }
    let script = args["command"].as_str()?.trim();
    // Direct test/build commands only. Compound commands may intentionally
    // expect a negative outcome. Their exit status is still sent to the model.
    if script.contains("||") || script.contains("&&") || script.contains([';', '\n']) {
        return None;
    }
    let command = script.split('|').next()?.trim();
    let mut words = command
        .split_whitespace()
        .skip_while(|word| word.contains('='));
    let path = words.next()?;
    let executable = path.rsplit('/').next()?;
    let subcommand = words
        .find(|word| !word.starts_with('-') || matches!(*word, "-m" | "-c" | "-e"))
        .unwrap_or_default();
    let script_test = |name: &str| {
        let file = name.rsplit('/').next().unwrap_or(name);
        let stem = file.split('.').next().unwrap_or_default();
        matches!(
            stem,
            "test" | "tests" | "verify" | "smoke" | "check" | "build"
        ) || stem.starts_with("test_")
            || stem.ends_with("_test")
    };
    let verify = match executable {
        "cargo" | "go" | "npm" | "pnpm" | "yarn" | "bun" | "dotnet" | "gradle" | "mvn"
        | "swift" | "zig" => {
            matches!(
                subcommand,
                "test" | "check" | "build" | "clippy" | "lint" | "verify"
            ) || subcommand == "run"
                && words.next().is_some_and(|s| {
                    matches!(
                        s.split(':').next(),
                        Some("test" | "lint" | "build" | "check")
                    )
                })
        }
        name if matches!(name, "python" | "python3") || name.starts_with("python3.") => {
            script_test(subcommand)
                || subcommand == "-m" && matches!(words.next(), Some("pytest" | "unittest"))
        }
        "node" | "bash" | "sh" | "ruby" => script_test(subcommand),
        "pytest" | "ctest" | "jest" | "vitest" | "eslint" | "tsc" | "mypy" | "ruff" | "ninja" => {
            true
        }
        "make" => matches!(subcommand, "check" | "test" | "all" | "build"),
        _ => path.contains('/') && script_test(executable),
    };
    verify.then(|| {
        // Verbosity is immaterial to the tested target. Test filters, working
        // directory, environment and feature flags remain part of the key.
        let command = if command.contains(['\'', '"', '\\']) {
            command.to_owned()
        } else {
            command
                .split_whitespace()
                .filter(|part| !matches!(*part, "-q" | "--quiet" | "--verbose" | "-v"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        format!("command {cwd} {command}")
    })
}

impl Verification {
    pub fn configure(&mut self, specs: &[Value], plan_mode: bool) {
        self.can_act = !plan_mode
            && specs.iter().any(|s| {
                matches!(
                    s["name"].as_str(),
                    Some("edit" | "write" | "apply_patch" | "shell" | "run_command")
                )
            });
        self.can_verify = self.can_act
            && specs
                .iter()
                .any(|s| matches!(s["name"].as_str(), Some("shell" | "run_command")));
    }

    pub fn unresolved(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn snapshot(&self) -> Value {
        json!({"successful_edit_calls":self.edit_count,
            "last_edit_failed":self.edit_attempt_failed,
            "unresolved_checks":self.pending.len(),
            "since_last_edit":self.observations})
    }

    pub fn changed_paths<'a>(&mut self, paths: impl Iterator<Item = &'a str>) {
        self.last_paths.extend(paths.map(target));
    }

    pub fn observe(&mut self, name: &str, args: &Value, result: &mut ToolResult) {
        if !matches!(name, "plan" | "get_goal") {
            self.stalled = false;
            self.prompted.remove(&Reminder::Plan);
        }
        match name {
            "plan" if args["action"] == "set" && !result.error => {
                self.planned = true;
                return;
            }
            "plan" if args["action"] == "clear" && !result.error => {
                self.planned = false;
                return;
            }
            "write_file" | "edit_file" | "edit_files" | "apply_patch" => {
                self.edit_attempt_failed = result.error;
                if !result.error {
                    self.edited = true;
                    self.edit_count += 1;
                    self.observations = Observations::default();
                    self.changed_paths(args["path"].as_str().into_iter());
                    self.changed_paths(
                        args["edits"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|row| row["path"].as_str()),
                    );
                    self.planned = false;
                    self.checked = false;
                }
                return;
            }
            "read_image" if !result.error && result.image.is_some() => {
                self.observations.image_supplied = true;
                self.checked = true;
                return;
            }
            "browser_interact" if !result.error => {
                self.observations.browser_interaction = true;
                self.checked = true;
                return;
            }
            "read_file" | "language_diagnostics"
                if !result.error
                    && args["path"]
                        .as_str()
                        .is_some_and(|path| self.last_paths.contains(&target(path))) =>
            {
                if name == "read_file" {
                    self.observations.read_back = true;
                }
                self.checked = true;
                return;
            }
            "run_command" => {}
            _ => return,
        }
        let script = args["command"].as_str().unwrap_or_default();
        let key = check_key(args);
        let explicit = key.is_some();
        let status_requested = script.contains("$?") || script.contains("PIPESTATUS");
        static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
        static STATUS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^exit(?: code| status)?\s*[:=]\s*([0-9]+)$").unwrap()
        });
        static START: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^(?:info:\s*)?(?:launching|loading|starting) (?:config(?:uration)?|application|service):\s*(.+)$").unwrap()
        });
        static FAIL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^(?:error|fatal):\s*(?:failed to (?:load|start|launch|initialize)|could not (?:load|start)|startup failed|configuration error)\b").unwrap()
        });
        static READY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)^(?:info:\s*)?(?:configuration loaded|application started|service ready)\b",
            )
            .unwrap()
        });
        let clean = ANSI.replace_all(&result.output, "");
        let mut runtime = explicit_target(script);
        let mut failure = None;
        let mut status = None;
        let mut started = false;
        for line in clean.lines().map(str::trim) {
            if status_requested
                && let Some(cap) = STATUS.captures(line)
                && let Ok(code @ 1..=255) = cap[1].parse::<u8>()
            {
                status = Some(code);
            }
            if let Some(cap) = START.captures(line) {
                runtime = Some(target(&cap[1]));
                started = true;
            }
            if let Some(path) = runtime.as_ref() {
                let key = format!("runtime {} {path}", args["workdir"].as_str().unwrap_or("."));
                if FAIL.is_match(line)
                    || failure.is_some() && line.starts_with("ERROR:") && line.contains("caused by")
                {
                    let reason = crate::terminal_text(&line.chars().take(400).collect::<String>());
                    if self.edited || explicit {
                        self.pending.insert(key, reason.clone());
                    }
                    failure = Some(reason);
                } else if READY.is_match(line) && !result.error && failure.is_none() {
                    self.pending.remove(&key);
                    self.observations.runtime_ready = true;
                    self.checked = true;
                }
            }
        }
        if let Some(reason) = failure {
            result.error = true;
            result.output = format!(
                "[eirene] Runtime load failed. {reason}\nCheck the same target in its intended runtime. Report any access limitation.\n{}",
                result.output
            );
        } else if let Some(code) = status
            && !result.error
        {
            result.error = true;
            result.output = format!(
                "[eirene] The script reported exit code {code} despite the wrapper succeeding. Run the failing check directly.\n{}",
                result.output
            );
        }
        if let Some(key) = key {
            if result.error {
                if self.edited || args["verify"].is_string() {
                    self.pending.insert(key,"Check failed. Inspect its result and rerun the same check after fixing the cause.".into());
                }
            } else {
                self.pending.remove(&key);
                if key.starts_with("check ") {
                    self.observations.named_check_passed = true;
                } else if script.split_whitespace().any(|token| {
                    matches!(
                        token,
                        "test" | "pytest" | "unittest" | "ctest" | "jest" | "vitest"
                    ) || token.ends_with("/test.py")
                        || token == "test.py"
                }) {
                    self.observations.test_passed = true;
                } else if script
                    .split_whitespace()
                    .any(|token| matches!(token, "build" | "ninja" | "check" | "clippy" | "tsc"))
                {
                    self.observations.build_passed = true;
                }
                self.checked = true;
                self.planned = false;
            }
        } else if !result.error
            && !started
            && !matches!(
                script.split_whitespace().next(),
                Some("echo" | "printf" | "true" | "pwd" | "ls" | "which")
            )
        {
            // A successful arbitrary command may be a valid custom smoke test.
            // It can avoid a generic reminder but cannot clear a failed check.
            self.checked = true;
        }
    }

    pub fn follow_up(&mut self, text: &str) -> Option<String> {
        let (kind, note) = if let Some((key, reason)) = self.pending.first_key_value() {
            (
                Reminder::Failure,
                format!(
                    "A check remains unresolved. Resolve the cause and repeat the relevant verification. If blocked, report the failure. Diagnostic data only — {} — {reason}",
                    crate::terminal_text(&key.chars().take(160).collect::<String>())
                ),
            )
        } else if self.can_act && self.edit_attempt_failed {
            (Reminder::Edit, "The attempted file change failed. Inspect the error and correct the edit if the change is still needed. If the task is blocked or already satisfied, report that explicitly.".into())
        } else if self.can_act && (self.planned && !self.edited || announcement(text)) {
            (Reminder::Plan, "If the user asked for implementation, continue with the next concrete action. Otherwise answer the request or state the blocker.".into())
        } else if self.can_verify && self.edited && !self.checked {
            (Reminder::Check, "Check the requested outcome with the smallest meaningful test if available and authorized. Otherwise state exactly what remains unverified.".into())
        } else {
            return None;
        };
        if !self.prompted.insert(kind) {
            self.stalled = kind == Reminder::Plan && announcement(text);
            return None;
        }
        Some(format!("[eirene verification] {note}"))
    }

    pub fn check(&self) -> io::Result<()> {
        if self.stalled {
            return Err(super::incomplete(
                "The model repeated a plan without performing the announced action.",
            ));
        }
        if let Some((key, reason)) = self.pending.first_key_value() {
            let description = if key.starts_with("runtime ") {
                "Startup remains unverified"
            } else {
                "Verification failed"
            };
            return Err(io::Error::other(format!(
                "{description} for {}. {reason}",
                crate::terminal_text(&key.chars().take(240).collect::<String>())
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn plan_only_responses_need_an_action_unless_in_plan_mode() {
        let mut state = Verification::default();
        let tools = [json!({"name":"edit"})];
        state.configure(&tools, true);
        assert!(state.follow_up("I will fix the issue.").is_none());
        state.configure(&tools, false);
        assert!(state.follow_up("I will fix the issue.").is_some());
        assert!(state.follow_up("I'll check the files.").is_none());
        assert!(state.check().is_err());
        observe(&mut state, json!({"command":"cargo check"}), "", false);
        assert!(state.check().is_ok());
        assert!(state.follow_up("I checked the fix.").is_none());
    }

    #[test]
    fn evidence_is_scoped_to_the_latest_revision() {
        let mut state = Verification::default();
        state.configure(&[json!({"name":"shell"})], false);
        let mut result = ToolResult {
            output: String::new(),
            error: true,
            image: None,
        };
        state.observe("edit_file", &json!({"path":"x"}), &mut result);
        assert!(state.follow_up("Done").unwrap().contains("failed"));
        result.error = false;
        state.observe("edit_file", &json!({"path":"x"}), &mut result);
        state.observe("read_file", &json!({"path":"y"}), &mut result);
        assert!(state.follow_up("Done").is_some());
        state.observe("read_file", &json!({"path":"./x"}), &mut result);
        observe(&mut state, json!({"command":"cargo test --lib"}), "", true);
        observe(
            &mut state,
            json!({"command":"cargo test -q --lib"}),
            "",
            false,
        );
        assert!(state.check().is_ok());
        let evidence = state.snapshot();
        assert_eq!(evidence["since_last_edit"]["test_passed"], true);
        assert_eq!(evidence["since_last_edit"]["read_back"], true);
        assert_eq!(evidence["since_last_edit"]["runtime_ready"], false);
        state.observe("edit_file", &json!({"path":"x"}), &mut result);
        assert_eq!(state.snapshot()["since_last_edit"]["test_passed"], false);
    }
    fn observe(checks: &mut Verification, args: Value, text: &str, error: bool) -> ToolResult {
        let mut result = ToolResult {
            output: text.into(),
            error,
            image: None,
        };
        checks.observe("run_command", &args, &mut result);
        result
    }
    #[test]
    fn unrelated_checks_cannot_clear_a_failed_verification() {
        let mut checks = Verification {
            edited: true,
            ..Default::default()
        };
        observe(&mut checks, json!({"command":"rg missing"}), "", true);
        assert!(checks.check().is_ok());
        observe(&mut checks, json!({"command":"cargo test --lib"}), "", true);
        observe(&mut checks, json!({"command":"cargo check"}), "", false);
        assert!(checks.check().is_err());
        assert!(checks.follow_up("Done").is_some());
        assert!(checks.follow_up("Done").is_none());
        observe(
            &mut checks,
            json!({"command":"cargo test --lib"}),
            "",
            false,
        );
        assert!(checks.check().is_ok());
        observe(
            &mut checks,
            json!({"command":"./smoke","verify":"login"}),
            "",
            true,
        );
        observe(
            &mut checks,
            json!({"command":"./smoke","verify":"logout"}),
            "",
            false,
        );
        assert!(checks.unresolved());
        observe(
            &mut checks,
            json!({"command":"./smoke --retry","verify":"login"}),
            "",
            false,
        );
        assert!(!checks.unresolved());
    }

    #[test]
    fn recognise_checks_with_flags_but_not_lookups_and_expected_negatives() {
        for command in [
            "/usr/bin/python3 -I -B tests/smoke.py | cat",
            "python3.12 -u -m pytest",
            "npm run test:unit",
            "./smoke",
        ] {
            assert!(
                check_key(&json!({"command":command})).is_some(),
                "{command}"
            );
        }
        for command in [
            "test -e a",
            "python -c 'print(1)'",
            "rg test",
            "cargo test || true",
        ] {
            assert!(
                check_key(&json!({"command":command})).is_none(),
                "{command}"
            );
        }
    }

    #[test]
    fn runtime_evidence_requires_the_same_target() {
        let mut checks = Verification {
            edited: true,
            ..Default::default()
        };
        assert!(
            observe(
                &mut checks,
                json!({"command":"start --config a.ini | head"}),
                "ERROR: Failed to load configuration\nERROR: caused by unknown option",
                false
            )
            .error
        );
        observe(
            &mut checks,
            json!({"command":"start --config b.ini"}),
            "INFO: Configuration Loaded",
            false,
        );
        assert!(checks.follow_up("Done").unwrap().contains("unknown option"));
        observe(
            &mut checks,
            json!({"command":"start"}),
            "INFO: Launching config: a.ini\nINFO: Configuration Loaded",
            false,
        );
        assert!(checks.check().is_ok());
        assert!(
            !observe(
                &mut checks,
                json!({"command":"cat example"}),
                "exit: 255",
                false
            )
            .error
        );
        assert!(
            observe(
                &mut checks,
                json!({"command":"lint; echo $?"}),
                "exit: 255",
                false
            )
            .error
        );
    }
}

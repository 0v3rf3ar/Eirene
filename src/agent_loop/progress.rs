//! Evidence refers only to successful results still in the active request.
//! Re-execute through the normal permission path before comparing evidence.
use crate::providers::ToolResult;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;

fn fingerprint(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn path(args: &Value) -> &str {
    let mut value = args["path"].as_str().unwrap_or(".");
    while let Some(rest) = value.strip_prefix("./") {
        value = rest;
    }
    if value.is_empty() { "." } else { value }
}

fn lookup_key(name: &str, args: &Value) -> u64 {
    let mut fields = args.clone();
    if let Some(fields) = fields.as_object_mut() {
        fields.insert("path".into(), Value::from(path(args)));
        let limit = if matches!(name, "read" | "read_file") {
            2000
        } else {
            100
        };
        for (key, default) in [
            ("offset", if name == "read_file" { 0 } else { 1 }),
            ("context", 0),
            ("limit", limit),
        ] {
            if fields.get(key).and_then(Value::as_u64) == Some(default) {
                fields.remove(key);
            }
        }
        for (key, default) in [
            ("tail", false),
            ("includeIgnored", false),
            ("literal", false),
            ("caseSensitive", true),
        ] {
            if fields.get(key) == Some(&Value::Bool(default)) {
                fields.remove(key);
            }
        }
        if matches!(name, "grep" | "search_text" | "glob")
            && let Some(pattern) = fields.get("pattern").and_then(Value::as_str)
        {
            // Only canonicalize equivalent pattern syntax. Never infer case
            // or regex equivalence from similar-looking expressions alone.
            if name == "glob" && pattern.starts_with("./") {
                fields.insert("pattern".into(), pattern.trim_start_matches("./").into());
            } else if name != "glob" && fields.get("literal") == Some(&Value::Bool(true)) {
                let escaped = regex::escape(pattern);
                fields.insert("pattern".into(), escaped.into());
                fields.remove("literal");
            }
        }
    }
    fingerprint((name, fields.to_string()))
}

#[derive(Default)]
pub(crate) struct Progress {
    results: HashMap<u64, u64>,
    files: HashMap<String, BTreeMap<usize, u64>>,
    // Keep the cycle detector through compaction, but no references to discarded text.
    recent: VecDeque<(u64, u64)>,
    stalled: usize,
    advised: bool,
    // A provider can send many overlapping reads at once. Count at most
    // one unproductive round, and only if none of its calls made progress.
    round: Option<Round>,
}

#[derive(Default)]
struct Round {
    productive: bool,
    counted: bool,
}

impl Progress {
    pub fn begin_exchange(&mut self) {
        self.round = Some(Round::default());
    }

    pub fn invalidate(&mut self) {
        self.results.clear();
        self.files.clear();
    }

    pub fn check(&self) -> io::Result<()> {
        if self.stalled >= 12 {
            Err(super::incomplete(
                "Repeated actions returned unchanged evidence after recovery guidance. Work is incomplete. Resume with a different approach.",
            ))
        } else {
            Ok(())
        }
    }

    fn observe_lines(&mut self, args: &Value, output: &str) -> (usize, usize, String, bool) {
        let lines = self.files.entry(path(args).to_owned()).or_default();
        let mut unchanged = 0;
        let mut observed = Vec::new();
        let mut changed = false;
        let mut last = 0;
        for line in output.lines() {
            let Some((number, text)) = line.split_once(": ") else {
                continue;
            };
            let Ok(number) = number.parse::<usize>() else {
                continue;
            };
            if number <= last {
                continue;
            }
            let digest = fingerprint(text);
            match lines.get(&number) {
                Some(&previous) if previous == digest => unchanged += 1,
                Some(_) => changed = true,
                None => {}
            }
            observed.push((number, digest));
            last = number;
        }
        // A single changed overlapping line means older offsets might all
        // have shifted. Start a new version even for an external revert.
        if changed {
            lines.clear();
            unchanged = 0;
        }
        let total = observed.len();
        let range = observed
            .first()
            .map(|(n, _)| {
                if total == last - *n + 1 {
                    format!(" lines {n}-{last}")
                } else {
                    format!(" {total} matches within lines {n}-{last}")
                }
            })
            .unwrap_or_default();
        lines.extend(observed);
        (unchanged, total, range, changed)
    }

    pub fn observe(&mut self, name: &str, args: &Value, result: &mut ToolResult) -> String {
        let lookup = matches!(name, "read" | "glob" | "grep" | "read_file" | "search_text");
        let shell = matches!(name, "shell" | "run_command");
        let command = args["command"].as_str().unwrap_or_default().trim();
        let inspecting = shell
            && (matches!(
                command.split_whitespace().next(),
                Some(
                    "ls" | "cat"
                        | "head"
                        | "tail"
                        | "grep"
                        | "rg"
                        | "find"
                        | "wc"
                        | "stat"
                        | "pwd"
                        | "tree"
                        | "echo"
                        | "printf"
                        | "true"
                        | "which"
                        | "type"
                        | "command"
                )
            ) || command.starts_with("git status")
                || command.starts_with("git diff")
                || super::verification::check_key(args).is_some());
        let mut range = String::new();
        if !result.error
            && !lookup
            && !inspecting
            && !matches!(
                name,
                "plan"
                    | "get_goal"
                    | "load_skill"
                    | "read_image"
                    | "read_attachment"
                    | "language_diagnostics"
                    | "symbol_info"
            )
        {
            // Commands can mutate arbitrary files. Never suppress their execution.
            self.recent.clear();
            self.stalled = 0;
            self.advised = false;
            if let Some(round) = &mut self.round {
                round.productive = true;
            }
            if !shell && name != "ask_user" {
                self.invalidate();
            }
            return range;
        }
        let key = lookup_key(name, args);
        let digest = fingerprint((
            result.error,
            &result.output,
            result.image.as_ref().map(|image| image["data"].as_str()),
        ));
        let mut repeated = self.recent.contains(&(key, digest));
        if lookup && !result.error && result.image.is_none() {
            let mut same = self.results.insert(key, digest) == Some(digest);
            let mut overlap = false;
            if matches!(name, "read" | "read_file") {
                let (unchanged, total, observed, changed) =
                    self.observe_lines(args, &result.output);
                if changed {
                    repeated = false;
                    same = false;
                    self.results.clear();
                    self.recent.clear();
                    self.results.insert(key, digest);
                }
                range = observed;
                overlap = total > 2 && unchanged == total;
                if !same && !overlap && unchanged > 0 && unchanged * 4 >= total * 3 && !self.advised
                {
                    result.output.push_str(&format!("\n[{unchanged} of {total} lines unchanged from previous reads. Target new ranges or use the existing evidence.]"));
                    self.advised = true;
                }
            }
            if same || overlap {
                // Short references are useful only for large payloads. Keep pagination
                // hints and short exact edit contexts available on every request.
                repeated = true;
                if result.output.len() > 1024 {
                    let end = result.output.ceil_char_boundary(result.output.len() - 256);
                    let start = result.output.floor_char_boundary(256);
                    result.output.replace_range(
                        start..end,
                        &format!(
                            "\n[Unchanged{range}. Full content already in this conversation.]\n"
                        ),
                    );
                }
            }
        }
        if repeated {
            if let Some(round) = &mut self.round {
                if round.productive || round.counted {
                    return range;
                }
                round.counted = true;
            }
            self.stalled += 1;
            if matches!(self.stalled, 2 | 7) {
                result.output.push_str(if result.error {
                    "\n[Repeated failure. Fix the cause or change the approach before retrying.]"
                } else {
                    "\n[No new evidence. Use the existing results to act, verify or answer. If blocked, identify the missing fact.]"
                });
            }
        } else {
            if let Some(round) = &mut self.round {
                round.productive = true;
            }
            self.stalled = 0;
            self.advised = false;
        }
        self.recent.push_back((key, digest));
        if self.recent.len() > 64 {
            self.recent.pop_front();
        }
        range
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn result(start: usize, end: usize, ch: char) -> ToolResult {
        ToolResult {
            output: (start..=end)
                .map(|n| format!("{n}: {}\n", ch.to_string().repeat(400)))
                .collect(),
            error: false,
            image: None,
        }
    }

    #[test]
    fn exact_and_overlapping_evidence_is_revalidated_and_expires() {
        let mut p = Progress::default();
        p.observe("read", &json!({"path":"./a"}), &mut result(1, 10, 'x'));
        let args = json!({"path":"a","offset":3,"limit":5});
        let mut second = result(3, 7, 'x');
        p.observe("read", &args, &mut second);
        assert!(second.output.contains("Unchanged lines 3-7"));
        let mut external = result(3, 7, 'y');
        p.observe("read", &args, &mut external);
        assert!(!external.output.contains("Unchanged"));
        p.invalidate();
        p.observe("read", &args, &mut external);
        assert!(!external.output.contains("Unchanged"));
        let mut shifted = result(4, 8, 'y');
        p.observe("read", &json!({"path":"a","offset":4}), &mut shifted);
        assert!(shifted.output.contains("8: y"));
        assert!(shifted.output.contains("4 of 5"));
    }

    #[test]
    fn only_a_stalled_sequence_stops() {
        let mut p = Progress::default();
        for n in 1..1000 {
            p.observe(
                "read",
                &json!({"path":"a","offset":n}),
                &mut result(n, n, 'x'),
            );
            p.check().unwrap();
        }
        for n in 1..20 {
            p.observe(
                "edit",
                &json!({"path":n%2}),
                &mut ToolResult {
                    output: "mismatch".into(),
                    error: true,
                    image: None,
                },
            );
        }
        assert!(p.check().is_err());
        p.observe("edit", &json!({"path":"a"}), &mut result(1, 1, 'b'));
        p.check().unwrap();
    }

    #[test]
    fn a_reverted_file_is_exposed_as_new_evidence_at_all_offsets() {
        let mut p = Progress::default();
        let full = json!({"path":"example"});
        p.observe("read", &full, &mut result(1, 8, 'x'));
        p.observe(
            "read",
            &json!({"path":"example","offset":3,"limit":1}),
            &mut result(3, 3, 'y'),
        );
        let mut reverted = result(1, 8, 'x');
        let original = reverted.output.clone();
        p.observe("read", &full, &mut reverted);
        assert_eq!(reverted.output, original);
    }

    #[test]
    fn aliases_and_explicit_defaults_have_one_lookup_key() {
        assert_eq!(
            lookup_key(
                "grep",
                &json!({"pattern":"name","literal":true,"path":"./src","caseSensitive":true,"includeIgnored":false,"limit":100})
            ),
            lookup_key("grep", &json!({"pattern":"name","path":"src"}))
        );
        assert_ne!(
            lookup_key("grep", &json!({"pattern":"name","caseSensitive":false})),
            lookup_key("grep", &json!({"pattern":"name"}))
        );
    }

    #[test]
    fn one_batch_cannot_exhaust_progress_and_new_results_reset_the_cycle() {
        let mut p = Progress::default();
        for i in 1..40 {
            p.begin_exchange();
            for _ in 0..32 {
                p.observe("read", &json!({"path":"a"}), &mut result(1, 1, 'x'));
            }
            p.observe(
                "read",
                &json!({"path":"b","offset":i}),
                &mut result(i, i, 'y'),
            );
            p.check().unwrap();
        }
        for _ in 0..15 {
            p.begin_exchange();
            p.observe("read", &json!({"path":"a"}), &mut result(1, 1, 'x'));
        }
        assert!(p.check().is_err());
    }
}

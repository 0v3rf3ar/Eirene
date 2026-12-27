use super::*;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

struct Fixture {
    root: PathBuf,
    work: PathBuf,
    task: Task,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("eirene-tools-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let work = root.join("work");
        fs::create_dir(&work).unwrap();
        Self {
            root,
            work,
            task: Task::default(),
        }
    }

    fn tools(&self) -> Tools<'_> {
        Tools::new(&self.task, &self.work)
    }

    fn ok(&self, name: &str, args: Value) -> String {
        let result = self.tools().call(name, &args);
        assert!(!result.error, "{name} {args} failed: {}", result.output);
        result.output
    }

    fn fail(&self, name: &str, args: Value) -> String {
        let result = self.tools().call(name, &args);
        assert!(
            result.error,
            "{name} {args} unexpectedly succeeded: {}",
            result.output
        );
        result.output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn numbered_pages_continue_without_repeating_lines() {
    let f = Fixture::new();
    fs::write(
        f.work.join("data"),
        format!("{}tail\n\nfinal", "line\r\n".repeat(2000)),
    )
    .unwrap();
    let first = f.ok("read_file", json!({"path":"data"}));
    assert!(first.starts_with("1: line\n2: line"));
    assert!(first.contains("2000: line\n[More content. Continue at offset 2001.]"));
    let next = f.ok("read_file", json!({"path":"data","offset":2000}));
    assert_eq!(next, "2001: tail\n2002: \n2003: final");
    assert_eq!(
        next,
        f.ok("read_file", json!({"path":"data","tail":true,"limit":3}))
    );
    assert_eq!(
        f.ok("read_file", json!({"path":"data","pattern":"tail|final"})),
        "2001: tail\n2003: final"
    );
    assert!(
        f.ok("read_file", json!({"path":"data","offset":9999}))
            .contains("2003 lines")
    );
    fs::write(f.work.join("data"), "").unwrap();
    assert_eq!(f.ok("read_file", json!({"path":"data"})), "[Empty file.]");
}

#[test]
fn oversized_lines_cannot_hide_the_following_page() {
    let f = Fixture::new();
    let path = f.work.join("utf8");
    fs::write(&path, format!("{}\nlast", "λ".repeat(70_000))).unwrap();
    let result = f.ok("read_file", json!({"path":"utf8"}));
    assert!(result.contains("oversized line excerpt") && result.ends_with("2: last"));
    assert!(result.len() < 5_000 && !result.contains('\u{fffd}'));
    fs::write(
        &path,
        format!("{}\n{}\nfinal", "λ".repeat(20_000), "λ".repeat(10_000)),
    )
    .unwrap();
    let page = f.ok("read_file", json!({"path":"utf8"}));
    assert!(page.contains("Continue at offset 2.") && page.len() < 51_200);
    let next = f.ok("read_file", json!({"path":"utf8","offset":1}));
    assert!(next.starts_with("2: λ") && next.ends_with("3: final"));
}

#[test]
fn directory_ranges_and_detected_images_are_distinct_from_binary_files() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let f = Fixture::new();
    fs::create_dir(f.work.join("a")).unwrap();
    fs::write(f.work.join("b.png"), "plain text").unwrap();
    let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR42mNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==").unwrap();
    fs::write(f.work.join("c.data"), png).unwrap();
    assert!(
        f.ok("read_file", json!({"path":".","limit":1}))
            .starts_with("a/\n[More content. Continue at offset 2.")
    );
    assert_eq!(
        f.ok("read_file", json!({"path":".","offset":1})),
        "b.png\nc.data"
    );
    assert!(
        f.fail("read_file", json!({"path":"c.data"}))
            .contains("Binary file")
    );
    assert!(
        f.fail("read_image", json!({"path":"b.png"}))
            .contains("image data")
    );
    let image = f
        .tools()
        .call("read_image", &json!({"path":"c.data"}))
        .image
        .unwrap();
    assert_eq!(image["mime_type"], "image/png");
    assert_eq!(image["width"], 1);
}

#[cfg(unix)]
#[test]
fn nested_creation_follows_only_in_scope_symlinks() {
    let f = Fixture::new();
    fs::create_dir(f.work.join("checkout")).unwrap();
    symlink("checkout", f.work.join("config")).unwrap();
    symlink(&f.root, f.work.join("outside")).unwrap();
    symlink("missing", f.work.join("dangling")).unwrap();
    f.ok(
        "write_file",
        json!({"path":"config/nested/path/file","content":"new"}),
    );
    assert_eq!(
        fs::read_to_string(f.work.join("checkout/nested/path/file")).unwrap(),
        "new"
    );
    assert_eq!(
        f.ok("read_file", json!({"path":"config/nested/path/file"})),
        "1: new"
    );
    f.fail(
        "write_file",
        json!({"path":"outside/escape","content":"must fail"}),
    );
    f.fail(
        "write_file",
        json!({"path":"dangling/file","content":"must fail"}),
    );
    assert!(!f.root.join("escape").exists() && !f.work.join("missing").exists());
    symlink("checkout", f.work.join(".git")).unwrap();
    f.fail(
        "write_file",
        json!({"path":"config/metadata","content":"must fail"}),
    );
    assert!(!f.work.join("checkout/metadata").exists());
}

#[cfg(unix)]
#[test]
fn read_tools_reach_outside_the_workspace_but_protected_paths_stay_denied() {
    let f = Fixture::new();
    fs::write(f.root.join("sibling.txt"), "outside\n").unwrap();
    fs::create_dir(f.root.join("sibling")).unwrap();
    fs::write(f.root.join("sibling/nested.txt"), "nested\n").unwrap();
    symlink(&f.root, f.work.join("link")).unwrap();
    let root = f.root.to_str().unwrap().to_owned();

    // Absolute, relative and symlinked reads outside the workspace work,
    // matching the shell sandbox's read-only root.
    assert_eq!(
        f.ok("read_file", json!({"path": format!("{root}/sibling.txt")})),
        "1: outside"
    );
    assert_eq!(
        f.ok("read_file", json!({"path":"../sibling/nested.txt"})),
        "1: nested"
    );
    assert_eq!(
        f.ok("read_file", json!({"path":"link/sibling.txt"})),
        "1: outside"
    );
    assert_eq!(
        f.ok("read_file", json!({"path":"../"})),
        "sibling/\nsibling.txt\nwork/"
    );
    assert_eq!(
        f.ok("glob", json!({"pattern":"*.txt","path":root})),
        format!("{root}/sibling.txt\n{root}/sibling/nested.txt")
    );
    assert!(
        f.ok(
            "search_text",
            json!({"pattern":"nested","path": format!("{root}/sibling")})
        )
        .contains("nested.txt:1:nested")
    );

    // Writes never leave the workspace.
    f.fail("write_file", json!({"path":"../escape.txt","content":"x"}));
    assert!(!f.root.join("escape.txt").exists());

    // The eirene data root and protected home entries stay denied.
    let policy = crate::sandbox::ReadPolicy::new(&f.work);
    if let Ok(data) = crate::sessions::data_dir().and_then(|path| path.canonicalize()) {
        assert!(policy.check(&data).is_err());
        assert!(policy.check(&data.join("sessions")).is_err());
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        let home = home.canonicalize().unwrap_or(home);
        assert!(policy.check(&home.join(".ssh")).is_err());
    }
}

#[cfg(unix)]
#[test]
fn patch_aliases_and_malformed_operations_fail_before_any_writes() {
    let f = Fixture::new();
    fs::write(f.work.join("target"), "old\n").unwrap();
    symlink("target", f.work.join("alias")).unwrap();
    for section in [
        "*** Delete File: alias",
        "*** Update File: alias\n@@\n-old\n+new",
        "*** Update File: target\n@@\n-absent\n+new",
        "*** Update File: target\n*** Move to: ../escape",
    ] {
        let patch =
            format!("*** Begin Patch\n*** Add File: other\n+created\n{section}\n*** End Patch");
        f.fail("apply_patch", json!({"patch": patch}));
        assert!(!f.work.join("other").exists());
        assert!(f.work.join("alias").is_symlink());
        assert_eq!(fs::read_to_string(f.work.join("target")).unwrap(), "old\n");
    }
}

#[cfg(unix)]
#[test]
fn a_link_inserted_after_path_validation_cannot_redirect_an_open_or_mkdir() {
    let f = Fixture::new();
    let dir = f.work.join("path");
    fs::create_dir(&dir).unwrap();
    fs::write(f.root.join("private"), "sensitive").unwrap();
    let planned = crate::workspace_path::resolve(&f.work, "path/nested/file", true).unwrap();
    fs::remove_dir(&dir).unwrap();
    symlink(&f.root, &dir).unwrap();
    assert!(files::parent(&f.work, &planned, false, true).is_err());
    assert!(!f.root.join("nested").exists());
    assert!(open_workspace_path(&f.work, &dir.join("private")).is_err());
    assert!(open_workspace_path(&f.work, &f.work.join("../private")).is_err());
}

#[cfg(unix)]
#[test]
fn edits_preserve_endings_permissions_and_concurrent_changes() {
    let f = Fixture::new();
    let path = f.work.join("script");
    fs::write(&path, "x\r\n  note\r\nx\r\ny\r\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    let error = f.fail(
        "edit_file",
        json!({"path":"script","old_string":"x","new_string":"z"}),
    );
    assert!(error.contains("2 matches") && error.contains("lines 1, 3"));
    let error = f.fail(
        "edit_file",
        json!({"path":"script","old_string":"   note\nx","new_string":"z"}),
    );
    assert!(error.contains("No match") && error.contains("2:   note"));
    f.ok(
        "edit_file",
        json!({"path":"script","old_string":"  note\nx","new_string":"  info\nfirst\nsecond"}),
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "x\r\n  info\r\nfirst\r\nsecond\r\ny\r\n"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    f.fail(
        "edit_file",
        json!({"path":"script","old_string":"x","new_string":"x"}),
    );
    f.fail(
        "edit_file",
        json!({"path":"script","old_string":"x","new_string":"y".repeat(files::MAX_EDIT_BYTES)}),
    );
    let dir = files::parent(&f.work, &path, false, false).unwrap();
    let before = fs::read(&path).unwrap();
    fs::write(&path, "external change").unwrap();
    assert!(files::commit(&dir, path.file_name().unwrap(), b"race", Some(&before)).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "external change");
    assert_eq!(fs::read_dir(&f.work).unwrap().count(), 1);
}

#[test]
fn grep_scans_past_half_a_megabyte_and_groups_overlapping_context() {
    let f = Fixture::new();
    let dir = f.work.join("src");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(f.work.join("target")).unwrap();
    fs::write(f.work.join("target/generated.rs"), "A[b]").unwrap();
    fs::write(dir.join("ignore.txt"), "A[b]").unwrap();
    fs::write(
        dir.join("sample.rs"),
        format!("{}before\nA[b]\na[B]\nafter\n", "other\n".repeat(100_000)),
    )
    .unwrap();
    let result = f.ok("search_text", json!({"include":"*.{rs,toml}","pattern":"A[b]","context":1,"caseSensitive":false,"literal":true}));
    assert!(result.replace('\\', "/").contains(
        "src/sample.rs:100002\n 100001  before\n>100002  A[b]\n>100003  a[B]\n 100004  after"
    ));
    assert_eq!(result.matches("before").count(), 1);
    assert!(!result.contains("generated") && !result.contains("ignore.txt"));
    assert_eq!(
        f.ok("glob", json!({"pattern":"**/s?mple.[r]s"}))
            .replace('\\', "/"),
        "src/sample.rs"
    );
    assert!(
        f.ok("glob", json!({"pattern":"*.rs","includeIgnored":true}))
            .replace('\\', "/")
            .contains("target/generated.rs")
    );
    f.fail("glob", json!({"pattern":"[abc"}));
    f.fail("search_text", json!({"pattern":"[abc"}));
    let line = format!("{}needle{}", "λ".repeat(10000), "λ".repeat(10000));
    fs::write(f.work.join("long"), line).unwrap();
    let needle = f.ok("search_text", json!({"pattern":"needle","path":"long"}));
    assert!(needle.len() < 500 && needle.contains("needle"));
}

#[test]
fn shell_exposes_unhandled_pipeline_and_wrapper_failures_but_respects_guards() {
    if !Path::new("/bin/bash").is_file() {
        return;
    }
    let mut f = Fixture::new();
    f.task.access = "full-access".into();
    let pipe = f.fail("run_command", json!({"command":"false | cat"}));
    assert!(pipe.contains("exit status: 1"));
    let wrapped = f.fail("run_command", json!({"command":"false; echo done"}));
    assert!(wrapped.contains("earlier unhandled failure") && wrapped.contains("done"));
    let wrapped = f.fail("run_command", json!({"command":"(exit 7); echo done"}));
    assert!(wrapped.contains("exit status: 7"));
    let last = f.fail("run_command", json!({"command":"(exit 7); exit 9"}));
    assert!(last.contains("exit status: 9"));
    assert_eq!(
        f.ok(
            "run_command",
            json!({"command":"trap 'echo cleanup' EXIT; false; echo ok"})
        ),
        "ok\ncleanup"
    );
    assert_eq!(
        f.ok(
            "run_command",
            json!({"command":"echo '[eirene shell] command failed (exit 4)' >&2"})
        ),
        "[eirene shell] command failed (exit 4)"
    );
    assert_eq!(
        f.ok(
            "run_command",
            json!({"command":"if false; then exit 9; fi; false || printf expected"})
        ),
        "expected"
    );
    assert_eq!(
        f.ok(
            "run_command",
            json!({"command":"trap 'echo handled' ERR; false; echo ok"})
        ),
        "handled\nok"
    );
    let signaled = f.fail("run_command", json!({"command":"kill -TERM $$"}));
    assert!(signaled.contains("signal: 15"));
}

#[test]
fn malformed_timeouts_and_workdirs_never_launch_a_command() {
    let mut f = Fixture::new();
    f.task.access = "full-access".into();
    for mut args in [
        json!({"timeout":0}),
        json!({"timeout":-1}),
        json!({"timeout":3601}),
        json!({"timeout":"20"}),
        json!({"timeout_ms":1.5}),
        json!({"timeout_ms":0}),
        json!({"timeout_ms":3_600_001}),
        json!({"timeout_ms":1,"timeout":5}),
        json!({"workdir":42}),
        json!({"sandbox_permissions":"unknown"}),
        json!({"sandbox_permissions":"require_escalated","justification":" "}),
    ] {
        args["command"] = json!("echo unexpected > must-not-exist");
        f.fail("run_command", args);
    }
    assert!(!f.work.join("must-not-exist").exists());
    assert_eq!(
        f.ok(
            "run_command",
            json!({
                "command": if cfg!(windows) { "[Console]::Write('ok')" } else { "printf ok" },
                "timeout":null, "workdir":null, "sandbox_permissions":null,
            })
        ),
        "ok"
    );
    assert_eq!(
        crate::sandbox::command_timeout(&json!({"timeout_ms":1001, "timeout":2})).unwrap(),
        Duration::from_millis(1001)
    );
    assert_eq!(
        crate::sandbox::command_timeout(&json!({"timeout":2})).unwrap(),
        Duration::from_secs(2)
    );
}

#[test]
fn cancellation_prevents_execution_and_timeouts_keep_partial_diagnostics() {
    let mut f = Fixture::new();
    f.task.access = "full-access".into();
    let stop = crate::cancellation::Cancellation::default();
    stop.cancel();
    let result = f.tools().call_cancellable(
        "run_command",
        &json!({"command":"echo unexpected > changed"}),
        Some(&stop),
        None,
    );
    assert!(result.error && !f.work.join("changed").exists());
    let backgrounded = f.ok(
        "run_command",
        if cfg!(windows) {
            json!({"command":"[Console]::WriteLine('partial'); Start-Sleep -Seconds 5","timeout_ms":2500})
        } else {
            json!({"command":"printf partial; sleep 2","timeout_ms":150})
        },
    );
    assert!(backgrounded.contains("background") && backgrounded.contains("partial"));
    let output = f.ok(
        "run_command",
        json!({"command": if cfg!(windows) {
            "[Console]::Write('begin' + ('x' * 60000) + 'end')"
        } else { "printf 'begin%60000send' x" }}),
    );
    assert!(
        output.starts_with("begin") && output.contains("bytes omitted") && output.ends_with("end")
    );
    assert!(output.len() < 34_000);
}

#[test]
fn long_commands_survive_their_timeout_and_wake_the_session_once() {
    let mut f = Fixture::new();
    f.task.access = "full-access".into();
    let launch = |marker: &str| {
        let command = if cfg!(windows) {
            format!("'early'; Start-Sleep -Milliseconds 500; '{marker}'")
        } else {
            format!("printf early; sleep 0.5; printf {marker}")
        };
        f.ok("run_command", json!({"command":command,"timeout_ms":100}))
    };
    let started = launch("late-marker");
    assert!(started.contains("background"));
    let id = started
        .split_once("process ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .expect("process id")
        .trim_end_matches('.')
        .to_owned();
    // The session counts it as running work, not a completion yet.
    assert_eq!(crate::process_menu::running(&f.work), 1);
    assert!(crate::process_menu::completions(&f.work).is_empty());
    // Once it finishes, an idle session is woken with the result exactly once.
    let until = Instant::now() + Duration::from_secs(5);
    let done = loop {
        let done = crate::process_menu::completions(&f.work);
        if !done.is_empty() || Instant::now() >= until {
            break done;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(done.len(), 1, "{}", done.join("\n"));
    assert!(done[0].contains("late-marker"));
    assert!(done[0].contains(&id));
    assert!(crate::process_menu::completions(&f.work).is_empty());
    // A completion the model already polled is acknowledged without a wake-up.
    let started = launch("poll-marker");
    let id = started
        .split_once("process ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .expect("process id")
        .trim_end_matches('.')
        .to_owned();
    let until = Instant::now() + Duration::from_secs(5);
    let report = loop {
        let report = crate::process_menu::poll(&id, &f.work);
        if let Ok(report) = &report
            && report.contains(if cfg!(windows) {
                "exit code: 0"
            } else {
                "exit status: 0"
            })
        {
            break report.clone();
        }
        assert!(Instant::now() < until, "process did not finish: {report:?}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(report.contains("poll-marker"));
    assert!(crate::process_menu::completions(&f.work).is_empty());
}

#[test]
fn managed_failures_are_reported_when_polled() {
    let mut f = Fixture::new();
    f.task.access = "full-access".into();
    let command = if Path::new("/bin/bash").is_file() {
        "(exit 13); echo done"
    } else {
        "exit 13"
    };
    let start = f.ok("start_process", json!({"command":command}));
    let id = start.strip_prefix("Process started: ").unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let report = f.tools().call("poll_process", &json!({"process_id":id}));
        if report.error {
            assert!(report.output.contains(if cfg!(windows) {
                "exit code: 13"
            } else {
                "exit status: 13"
            }));
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn gpt_native_prompt_size() {
    let mut f = Fixture::new();
    f.task.tools = vec!["commands".into(), "edit".into()];
    let mut specs = f.tools().specs();
    crate::agent_loop::select_tools(&mut specs, "gpt-5", false);
    let system = crate::agent_loop::system_prompt(&specs);
    let schemas = serde_json::to_vec(&specs).unwrap();
    eprintln!(
        "{} tools, {} instruction bytes, {} schema bytes",
        specs.len(),
        system.len(),
        schemas.len()
    );
    assert!(specs.iter().any(|s| s["name"] == "apply_patch"));
    assert!(system.len() + schemas.len() < 5500);
}

#[cfg(windows)]
#[test]
fn windows_include_ignored_preserves_nested_protections() {
    let f = Fixture::new();
    for folder in ["target", "src/.GiT", "src/.ssh", "src/.aws", "src/.codex"] {
        let dir = f.work.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let value = if folder == "target" {
            "match-public"
        } else {
            "match-protected"
        };
        fs::write(dir.join("sample.txt"), value).unwrap();
    }
    let results = f.ok(
        "search_text",
        json!({"includeIgnored":true, "pattern":"match-"}),
    );
    assert!(results.contains("match-public"));
    assert!(!results.contains("match-protected"));
    let files = f.ok("glob", json!({"includeIgnored":true, "pattern":"*.txt"}));
    assert_eq!(files.matches("sample.txt").count(), 1);
    assert!(files.contains("target"));
}

#[cfg(windows)]
#[test]
fn windows_context_keeps_snippets_without_host_enrichment() {
    let f = Fixture::new();
    fs::write(f.work.join("sample.rs"), "fn sample() {}").unwrap();
    let output = f.ok(
        "workspace_context",
        json!({"pattern":"sample", "include_diff":true, "symbol":{"path":"sample.rs"}}),
    );
    assert!(output.contains("fn sample()"));
    assert!(output.contains("cannot launch host Git"));
    assert!(output.contains("cannot launch a language server"));
}

#[cfg(windows)]
#[test]
fn windows_edit_and_read_round_trip() {
    let f = Fixture::new();
    f.ok(
        "write_file",
        json!({"path":"src/سلام.txt","content":"first\r\nsecond\r\n"}),
    );
    f.ok(
        "edit_file",
        json!({"path":"src/سلام.txt","old_string":"second","new_string":"updated"}),
    );
    assert_eq!(
        fs::read_to_string(f.work.join("src/سلام.txt")).unwrap(),
        "first\r\nupdated\r\n"
    );
    assert!(
        f.ok("read_file", json!({"path":"src/سلام.txt"}))
            .contains("updated")
    );
    for path in ["../escape", ".GiT/config", ".ssh/key", "name:stream"] {
        f.fail("write_file", json!({"path":path,"content":"blocked"}));
    }
}

#[test]
fn patch_preview_lists_files_and_leaves_contents_untouched_until_applied() {
    let f = Fixture::new();
    fs::write(f.work.join("source"), "old\n").unwrap();
    fs::write(f.work.join("obsolete"), "gone\n").unwrap();
    let patch = "*** Begin Patch\n*** Update File: source\n@@\n-old\n+new\n*** Delete File: obsolete\n*** Add File: added\n+created\n*** End Patch";
    let diff = preview_patch(
        &f.work,
        patch,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .unwrap();
    for input in [patch, &diff] {
        patch_paths(&f.work, input, Duration::from_secs(5)).unwrap();
        assert_eq!(
            crate::tool_cards::label("apply_patch", &json!({"patch": input}), &f.work),
            "added, obsolete, source"
        );
    }
    let cards = crate::tool_cards::patch_changes(&diff, "fallback");
    assert_eq!(cards.len(), 3);
    for path in ["source", "obsolete", "added"] {
        assert!(
            cards
                .iter()
                .any(|card| card["path"] == path && card["action"] == "Waiting")
        );
    }
    assert!(diff.contains("-old\n+new"));
    assert!(diff.contains("-gone"));
    assert!(diff.contains("+created"));
    assert_eq!(fs::read_to_string(f.work.join("source")).unwrap(), "old\n");
    assert!(f.work.join("obsolete").exists());
    assert!(!f.work.join("added").exists());
    f.ok("apply_patch", json!({"patch": diff}));
    assert_eq!(fs::read_to_string(f.work.join("source")).unwrap(), "new\n");
    assert!(!f.work.join("obsolete").exists());
    assert_eq!(
        fs::read_to_string(f.work.join("added")).unwrap(),
        "created\n"
    );
}

#[test]
fn approval_previews_do_not_mutate_files_and_detect_stale_sources() {
    let f = Fixture::new();
    let preview = |name, args| preview_edit(&f.work, name, &args, false, || Ok(())).unwrap();
    let (creation, cards) = preview("write_file", json!({"path":"nested/new","content":"hello"}));
    assert_eq!(cards[0]["action"], "Create");
    assert_eq!(cards[0]["added"], 1);
    assert!(!f.work.join("nested").exists());
    creation.verify(&f.work, false).unwrap();
    fs::create_dir(f.work.join("nested")).unwrap();
    fs::write(f.work.join("nested/new"), "other").unwrap();
    assert!(creation.verify(&f.work, false).is_err());

    let path = f.work.join("file");
    fs::write(&path, "old\nold\n").unwrap();
    let edit = json!({"path":"file","old_string":"old","new_string":"new","replace_all":true});
    let (review, cards) = preview("edit_file", edit.clone());
    assert_eq!(cards[0]["removed"], 2);
    assert_eq!(cards[0]["added"], 2);
    let (_, batch) = preview(
        "edit_files",
        json!({"edits":[edit,
        {"path":"file","old_string":"new","new_string":"final","replace_all":true}]}),
    );
    let (_, overwrite) = preview(
        "write_file",
        json!({"path":"file","content":"final\nfinal\n"}),
    );
    assert_eq!(batch, overwrite);
    assert_eq!(batch[0]["action"], "Update");
    assert_eq!(fs::read_to_string(&path).unwrap(), "old\nold\n");
    fs::write(path, "changed").unwrap();
    assert!(review.verify(&f.work, false).is_err());
}

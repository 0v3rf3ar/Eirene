//! Preflight for recognizable operations. Native processes are not confined.
use super::*;
#[cfg(any(windows, test))]
mod scan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Decision {
    Default,
    Allow,
    ConfirmCommand,
    Ask,
    Deny,
}
use Decision::*;

fn matches(pattern: &str, value: &str) -> bool {
    let normalize = |s: &str| {
        if cfg!(windows) {
            s.replace('\\', "/").to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let re = regex::escape(&normalize(pattern))
        .replace(r"\*", ".*")
        .replace(r"\?", ".");
    regex::Regex::new(&format!("(?s)^{re}$")).is_ok_and(|r| r.is_match(&normalize(value)))
}

fn sensitive(command: &str) -> bool {
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
        r"(?i)(?:^|[\s/\\])(sudo|doas|runas|rm|rmdir|del|remove-item|mkfs|shutdown|reboot|docker|podman|git\s+(push|clean|reset\s+--hard)|gh\s+\S+\s+(create|delete|merge|close|edit|upload|rerun|cancel)|npm\s+(publish|unpublish)|cargo\s+publish|twine\s+upload|(?:apt|apt-get|dnf|pacman|brew|winget)\s+(install|remove|upgrade))(?:\.exe)?(?:\s|$)|(?:npm|pnpm)\s+(?:i|install)\s+(-g|--global)\b|gh\s+api\s+.*(?:-[fFX]|--method|--field)|curl\s+.*(?:-X\s*|--request\s+)(?:DELETE|PUT|PATCH|POST)").unwrap()
    });
    SENSITIVE.is_match(command)
}

fn evaluate(
    rules: &Value,
    workspace: &Path,
    agent: &str,
    session: &str,
    name: &str,
    args: &Value,
) -> io::Result<Decision> {
    let shell = matches!(name, "run_command" | "start_process");
    let command = args["command"].as_str().unwrap_or_default();
    let mut resources = Vec::new();
    if shell {
        resources.push(command.trim().to_owned());
        resources.extend(
            command
                .split([';', '|', '&', '\n', '(', ')'])
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != command.trim())
                .map(str::to_owned),
        );
    } else {
        if name == "apply_patch" && rules.as_array().is_some_and(|r| !r.is_empty()) {
            for path in native_tools::patch_paths(
                workspace,
                args["patch"].as_str().unwrap_or_default(),
                Duration::from_secs(5),
            )? {
                resources.push(workspace.join(&path).display().to_string());
                resources.push(path);
            }
        }
        for item in std::iter::once(args).chain(args["edits"].as_array().into_iter().flatten()) {
            if let Some(path) = item["path"].as_str() {
                resources.push(path.to_owned());
                let absolute = workspace.join(path);
                resources.push(
                    absolute
                        .canonicalize()
                        .unwrap_or(absolute)
                        .display()
                        .to_string(),
                );
            }
        }
        if resources.is_empty() {
            resources.push(name.into())
        }
    }
    let mut decision = Default;
    for resource in resources {
        let mut current = Default;
        for rule in rules.as_array().into_iter().flatten() {
            if [
                ("workspace", workspace.to_string_lossy().as_ref()),
                ("agent", agent),
                ("session", session),
                ("tool", name),
                ("pattern", &resource),
            ]
            .iter()
            .any(|(key, value)| {
                rule.get(*key)
                    .is_some_and(|p| !p.as_str().is_some_and(|s| matches(s, value)))
            }) {
                continue;
            }
            current = match rule["action"].as_str() {
                Some("deny") => return Ok(Deny),
                Some("ask") => Ask,
                Some("allow") => Allow,
                _ => return Err(error("Invalid permission rule action")),
            };
        }
        if shell && sensitive(&resource) && current == Default {
            current = ConfirmCommand
        }
        decision = decision.max(current);
    }
    Ok(decision)
}

pub(super) fn check(
    workspace: &Path,
    task: &Task,
    session: &str,
    name: &str,
    args: &Value,
) -> io::Result<Decision> {
    let config = crate::config::Config::load()?;
    check_config(&config, workspace, task, session, name, args)
}

pub(super) fn check_config(
    config: &crate::config::Config,
    workspace: &Path,
    task: &Task,
    session: &str,
    name: &str,
    args: &Value,
) -> io::Result<Decision> {
    let rules = config.setting("permissions");
    if !rules.is_null() && !rules.is_array() {
        return Err(error("permissions must be an ordered array"));
    }
    let decision = evaluate(rules, workspace, &task.name, session, name, args)?;
    #[cfg(windows)]
    let decision = if matches!(name, "run_command" | "start_process")
        && !config.isolate_network()
        && task.access != "full-access"
        && task.tools.iter().any(|s| s == "edit")
    {
        let scan = scan::analyze(
            args,
            config
                .setting("windows_shell")
                .as_str()
                .unwrap_or("powershell"),
        )?;
        let mut result = decision;
        for operation in &scan.commands {
            result = result.max(evaluate(
                rules,
                workspace,
                &task.name,
                session,
                name,
                &json!({"command":operation}),
            )?);
        }
        if scan.opaque
            && rules.as_array().into_iter().flatten().any(|rule| {
                rule["action"] == "deny"
                    && [
                        ("workspace", workspace.to_string_lossy().as_ref()),
                        ("agent", task.name.as_str()),
                        ("session", session),
                        ("tool", name),
                    ]
                    .iter()
                    .all(|(k, v)| {
                        rule.get(*k)
                            .is_none_or(|p| p.as_str().is_some_and(|s| matches(s, v)))
                    })
            })
        {
            return Ok(Deny);
        }
        let cwd = workspace
            .join(args["workdir"].as_str().unwrap_or("."))
            .canonicalize()?;
        let external = match crate::sandbox::windows::external_paths(workspace, &cwd, &scan.paths) {
            Ok(value) => value,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => return Ok(Deny),
            Err(err) => return Err(err),
        };
        if external
            || scan.opaque
            || scan.compound
            || !args["arguments"].is_null()
            || scan.commands.iter().any(|op| sensitive(op))
        {
            result = result.max(ConfirmCommand);
        }
        result
    } else {
        decision
    };
    if (decision == ConfirmCommand
        || (cfg!(windows)
            && decision == Default
            && matches!(name, "run_command" | "start_process")
            && !config.isolate_network()
            && task.access != "full-access"
            && task.tools.iter().any(|s| s == "edit")))
        && config.extension("command_approvals")
            [command_key(config, workspace, task, session, name, args)?]
            == true
    {
        return Ok(Allow);
    }
    Ok(decision)
}

pub(super) fn command_key(
    _config: &crate::config::Config,
    workspace: &Path,
    task: &Task,
    _session: &str,
    name: &str,
    args: &Value,
) -> io::Result<String> {
    #[cfg(not(windows))]
    let input =
        serde_json::to_vec(&(workspace, &task.name, &task.access, &task.tools, name, args))?;
    #[cfg(windows)]
    let input = {
        let cwd = workspace
            .join(args["workdir"].as_str().unwrap_or("."))
            .canonicalize()?;
        let scan = scan::analyze(
            args,
            _config
                .setting("windows_shell")
                .as_str()
                .unwrap_or("powershell"),
        )?;
        let scope = crate::sandbox::windows::path_scope(workspace, &cwd, &scan.paths)?;
        serde_json::to_vec(&(
            "windows-command-v2",
            scope,
            workspace,
            cwd,
            &task.name,
            &task.access,
            &task.tools,
            name,
            args,
            _config.isolate_network(),
            _config.setting("windows_shell"),
            &_config.setting("session_environment")[_session],
            _config.setting("permissions"),
        ))?
    };
    Ok(crate::identity::sha256(&input)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(super) fn remember(key: &str) -> io::Result<()> {
    crate::config::Config::edit_extensions(|ext| {
        crate::mcp::extension_map(ext, "command_approvals")?.insert(key.to_owned(), json!(true));
        Ok(())
    })
}

#[test]
fn compound_denials_and_scope() {
    let rules = json!([{"action":"deny","pattern":"git push *"},{"action":"allow","pattern":"*"},{"session":"review","action":"ask","pattern":"custom *"}]);
    let check = |s| {
        evaluate(
            &rules,
            Path::new("."),
            "",
            "review",
            "run_command",
            &json!({"command":s}),
        )
        .unwrap()
    };
    assert_eq!(check("echo hi && git push origin"), Deny);
    assert_eq!(check("custom test | cat"), Ask);
    assert_eq!(check("another-compiler test"), Allow);
    #[cfg(windows)]
    {
        let mut samples = Vec::new();
        for _ in 0..101 {
            let start = std::time::Instant::now();
            assert_eq!(check("cargo test"), Allow);
            samples.push(start.elapsed());
        }
        samples.sort();
        eprintln!(
            "permission rules median={:?} p95={:?}",
            samples[50], samples[95]
        );
    }
    assert!(sensitive("sudo apt install x"));
    assert!(!sensitive("cargo test"));
    let deny =
        json!([{"action":"deny","tool":"edit_files","pattern":"private/*","agent":"writer"}]);
    let batch = json!({"edits":[{"path":"ok"},{"path":"private/file"}]});
    assert_eq!(
        evaluate(&deny, Path::new("."), "writer", "s", "edit_files", &batch).unwrap(),
        Deny
    );
    assert_eq!(
        evaluate(&deny, Path::new("."), "reader", "s", "edit_files", &batch).unwrap(),
        Default
    );
    assert_eq!(
        evaluate(
            &json!([{"action":"ask"}]),
            Path::new("."),
            "",
            "",
            "run_command",
            &json!({"command":"git push origin"})
        )
        .unwrap(),
        Ask
    );
}

// Recognize only literal destinations. Dynamic paths remain subject to the OS sandbox.
pub(super) fn external_write(workspace: &Path, script: &str) -> io::Result<bool> {
    if script.contains([';', '&', '|', '\n', '$', '`', '(', ')', '*', '?']) {
        return Ok(false);
    }
    let words = script.split_ascii_whitespace().collect::<Vec<_>>();
    let destination = match words.as_slice() {
        [
            "mkdir" | "touch" | "cp" | "mv" | "install" | "tee",
            ..,
            dest,
        ] => *dest,
        [.., ">" | ">>", dest] => *dest,
        _ => return Ok(false),
    };
    let path = Path::new(destination.trim_matches(['\'', '"']));
    if !path.is_absolute()
        || path.starts_with(workspace)
        || path.starts_with("/tmp")
        || path == Path::new("/dev/null")
    {
        return Ok(false);
    }
    let policy = crate::sandbox::ReadPolicy::new(workspace);
    policy.check(path)?;
    if let Some(resolved) = path.ancestors().find_map(|p| p.canonicalize().ok()) {
        policy.check(&resolved)?;
    }
    Ok(true)
}

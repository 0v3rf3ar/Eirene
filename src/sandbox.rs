use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

pub fn escalation(args: &serde_json::Value) -> io::Result<Option<&str>> {
    match args.get("sandbox_permissions") {
        None => Ok(None),
        Some(value) if value == "use_default" => Ok(None),
        Some(value) if value == "require_escalated" => args["justification"]
            .as_str()
            .map(str::trim)
            .filter(|reason| !reason.is_empty() && reason.len() <= 500)
            .map(Some)
            .ok_or_else(|| io::Error::other("escalation requires a short justification")),
        _ => Err(io::Error::other("invalid sandbox_permissions value")),
    }
}

pub fn command_spec() -> serde_json::Value {
    serde_json::json!({"name":"run_command","description":"Run a shell command under the active sandbox. If additional access is needed, request require_escalated with a justification for one foreground command.",
        "parameters":{"type":"object","properties":{"command":{"type":"string"},
            "timeout":{"type":"integer","minimum":1,"maximum":3600},
            "sandbox_permissions":{"type":"string","enum":["use_default","require_escalated"]},
            "justification":{"type":"string","maxLength":500}},
            "required":["command"]}})
}

pub fn platform() -> &'static str {
    if cfg!(windows) {
        "Eirene sandbox / Windows"
    } else if cfg!(target_os = "macos") {
        "Eirene sandbox / macOS"
    } else {
        "Eirene sandbox / Linux"
    }
}

pub fn shell(workspace: &Path, script: &str, writable: bool, network: bool) -> io::Result<Command> {
    let mut cmd = command(workspace, writable, network, None)?;
    #[cfg(unix)]
    cmd.args(["/bin/sh", "-c", script]);
    #[cfg(windows)]
    powershell(&mut cmd, script, true)?;
    Ok(cmd)
}

struct Grants<'a> {
    reads: &'a [PathBuf],
    writes: &'a [PathBuf],
}

fn command(
    workspace: &Path,
    writable: bool,
    network: bool,
    grants: Option<Grants<'_>>,
) -> io::Result<Command> {
    let workspace = workspace.canonicalize()?;
    if workspace.parent().is_none() {
        return Err(io::Error::other(
            "sandbox requires a workspace below the filesystem root",
        ));
    }
    let exe = launcher(&workspace)?;
    let data = crate::sessions::data_dir()?;
    fs::create_dir_all(&data)?;
    let data = data.canonicalize()?;
    let home = data.join("sandbox-runtime");
    fs::create_dir_all(&home)?;
    if home.canonicalize()? != home {
        return Err(io::Error::other(
            "sandbox runtime directory cannot be a symlink",
        ));
    }
    let mut cmd = Command::new(&exe);
    // Use an independent config stack so the target project cannot select a weaker profile.
    // Managed Codex policy still participates in resolution.
    let capability = if writable { ":workspace" } else { ":read-only" };
    let data_path = quoted_path(&data)?;
    let mut protected = vec![format!("{data_path} = \"deny\"")];
    if let Some(home) = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        let home = PathBuf::from(home);
        for name in [
            ".ssh",
            ".aws",
            ".codex/auth.json",
            ".codex/config.toml",
            ".codex/sessions",
            ".codex/archived_sessions",
            ".codex/log",
            ".codex/history.jsonl",
        ] {
            let path = quoted_path(&home.join(name))?;
            if path != data_path {
                protected.push(format!("{path} = \"deny\""));
            }
        }
    }
    let profile = if let Some(grants) = grants {
        let mut access = std::collections::BTreeMap::new();
        access.insert(quoted_path(&exe)?, "read");
        access.insert(
            quoted_path(&workspace)?,
            if writable { "write" } else { "read" },
        );
        for path in grants.reads {
            access.entry(quoted_path(path)?).or_insert("read");
        }
        for path in grants.writes {
            if path.starts_with(&home) || home.starts_with(path) {
                return Err(io::Error::other(
                    "sandbox runtime data cannot be granted to a helper",
                ));
            }
            access.insert(quoted_path(path)?, "write");
        }
        access.insert(quoted_path(&home)?, "deny");
        let paths = access
            .into_iter()
            .map(|(path, mode)| format!(r#"{path} = "{mode}""#))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"permissions.eirene = {{ filesystem = {{ ":minimal" = "read", {paths} }}, network = {{ enabled = {network} }} }}"#
        )
    } else {
        let fs = protected.join(", ");
        format!(
            r#"permissions.eirene = {{ extends = "{capability}", filesystem = {{ {fs} }}, network = {{ enabled = {network} }} }}"#
        )
    };
    cmd.env_clear()
        .env("CODEX_HOME", &home)
        .current_dir(&workspace);
    // Preserve the user's toolchain lookup without forwarding API keys or agent sockets.
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_RUNTIME_DIR",
        "LANG",
        "LC_ALL",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(windows)]
    {
        let backend = env::var("EIRENE_WINDOWS_SANDBOX").unwrap_or_else(|_| "mxc".into());
        if !matches!(backend.as_str(), "mxc" | "elevated") {
            return Err(io::Error::other(
                "EIRENE_WINDOWS_SANDBOX must be mxc or elevated",
            ));
        }
        cmd.args(["-c", &format!("windows.sandbox={backend}")]);
    }
    cmd.args(["sandbox", "--include-managed-config", "-P", "eirene", "-c"])
        .arg(profile)
        .arg("-C")
        .arg(command_path(&workspace)?)
        .arg("--");
    Ok(cmd)
}

#[cfg(unix)]
pub fn helper(
    workspace: &Path,
    working: &Path,
    writable: bool,
    reads: &[PathBuf],
    writes: &[PathBuf],
    variables: &[(&str, &str)],
    network: bool,
) -> io::Result<Command> {
    let mut cmd = command(workspace, writable, network, Some(Grants { reads, writes }))?;
    // Restore helper environment variables after the sandbox has started.
    cmd.args([
        "/bin/sh",
        "-c",
        r#"
        set -eu
        cd "$1"; shift
        export PATH=/usr/bin:/bin HOME=/var/empty
        i=0
        while [ "$1" != "--" ]; do
            eval 'value=${EIRENE_HELPER_'"$i"'}'
            unset "EIRENE_HELPER_$i"
            export "$1=$value"
            shift
            i=$((i+1))
        done
        shift
        exec "$@"
    "#,
        "eirene-helper",
    ])
    .arg(working);
    for (index, (name, value)) in variables.iter().enumerate() {
        if !name
            .bytes()
            .next()
            .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
            || !name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            || name.starts_with("EIRENE_HELPER_")
            || value.contains('\0')
        {
            return Err(io::Error::other("invalid sandbox helper variable"));
        }
        cmd.env(format!("EIRENE_HELPER_{index}"), value).arg(name);
    }
    cmd.arg("--");
    Ok(cmd)
}

fn command_path(path: &Path) -> io::Result<String> {
    let value = path
        .to_str()
        .ok_or_else(|| io::Error::other("sandbox path must be UTF-8"))?;
    #[cfg(windows)]
    {
        if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
            return Ok(format!(r"\\{unc}"));
        }
        if let Some(drive) = value.strip_prefix(r"\\?\") {
            return Ok(drive.to_owned());
        }
    }
    Ok(value.to_owned())
}

fn quoted_path(path: &Path) -> io::Result<String> {
    Ok(serde_json::to_string(&command_path(path)?)?)
}

pub fn available() -> bool {
    env::current_dir().is_ok_and(|cwd| launcher(&cwd).is_ok())
}

fn launcher(workspace: &Path) -> io::Result<PathBuf> {
    if let Some(configured) =
        env::var_os("EIRENE_SANDBOX_EXECUTABLE").or_else(|| env::var_os("EIRENE_CODEX_SANDBOX"))
    {
        let configured = PathBuf::from(configured);
        if !configured.is_absolute() {
            return Err(io::Error::other(
                "EIRENE_SANDBOX_EXECUTABLE must name an absolute executable path",
            ));
        }
        let path = configured.canonicalize()?;
        if !path.is_file() || path.starts_with(workspace) {
            return Err(io::Error::other("invalid sandbox executable"));
        }
        return Ok(path);
    }
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    env::var_os("PATH").into_iter().flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join(name).canonicalize().ok())
        .find(|path| path.is_file() && !path.starts_with(workspace) && !path.starts_with(env::temp_dir()))
        .ok_or_else(|| io::Error::other("Sandbox launcher is unavailable. Check the installation or set EIRENE_SANDBOX_EXECUTABLE."))
}

#[cfg(unix)]
pub fn check_write(workspace: &Path, path: &Path) -> io::Result<()> {
    if path
        .strip_prefix(workspace)
        .ok()
        .and_then(|p| p.components().next())
        .is_some_and(|first| {
            matches!(
                first.as_os_str().to_str(),
                Some(".git" | ".agents" | ".codex" | ".aws" | ".eirene")
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace metadata is read-only in the sandbox",
        ));
    }
    if let Ok(data) = crate::sessions::data_dir().and_then(|p| p.canonicalize())
        && path.starts_with(&data)
        && !(workspace.parent() == Some(data.join("agent-worktrees").as_path())
            && workspace
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok()))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Eirene runtime data is protected",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn probe() -> io::Result<String> {
    let workspace = env::current_dir()?;
    let command = shell(&workspace, "exit 0", false, false)?;
    let (output, exit) = capture_windows(command, std::time::Duration::from_secs(10), None)?;
    if !exit.success() {
        return Err(io::Error::other(format!(
            "Sandbox probe failed: {exit}\n{output}"
        )));
    }
    Ok(format!("{} · Ready", platform()))
}

#[cfg(windows)]
fn powershell(command: &mut Command, script: &str, append_executable: bool) -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    if append_executable {
        command.arg(powershell_path()?);
    }
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(STANDARD.encode(bytes));
    Ok(())
}

#[cfg(windows)]
fn powershell_path() -> io::Result<PathBuf> {
    let root =
        env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot is unavailable"))?;
    Ok(PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
}

#[cfg(windows)]
pub fn windows_specs(ui: &crate::turn::ToolUi<'_>) -> Vec<serde_json::Value> {
    let enabled = ui.mode != "plan"
        && ui
            .options
            .groups
            .as_ref()
            .is_none_or(|groups| groups.iter().any(|group| group == "commands"));
    if !enabled {
        return Vec::new();
    }
    vec![command_spec()]
}

#[cfg(windows)]
pub fn windows_call(
    workspace: &Path,
    args: &serde_json::Value,
    ui: &crate::turn::ToolUi<'_>,
    deadline: std::time::Instant,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<crate::ollama::ToolResult> {
    use crate::ollama::ToolResult;
    use std::time::{Duration, Instant};
    let invalid = |output: String| ToolResult {
        output,
        error: true,
        image: None,
    };
    let Some(script) = args["command"].as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(invalid("expected command".into()));
    };
    let reason = match escalation(args) {
        Ok(reason) => reason,
        Err(error) => return Ok(invalid(error.to_string())),
    };
    let escalate = reason.is_some() && !ui.full_access;
    if escalate || ui.mode == "manual" {
        let Some(approve) = ui.approve else {
            return Ok(invalid("This action requires interactive approval.".into()));
        };
        let title = if escalate {
            "Run outside the sandbox"
        } else {
            "Run command"
        };
        if approve(crate::turn::Approval {
            title: format!("{title}: {}", crate::terminal_text(script)),
            reason: reason.unwrap_or_default().into(),
            tool: if escalate {
                "request_full_access"
            } else {
                "run_command"
            }
            .into(),
            choices: vec![
                ("yes".into(), "Run once".into()),
                ("no".into(), "Cancel".into()),
            ],
        })?
        .as_deref()
            != Some("yes")
        {
            return Ok(invalid("Denied by the user.".into()));
        }
    }
    let timeout = Duration::from_secs(args["timeout"].as_u64().unwrap_or(300).clamp(1, 3600));
    let build = || {
        if ui.full_access || escalate {
            let mut command = Command::new(powershell_path()?);
            command.current_dir(workspace);
            powershell(&mut command, script, false)?;
            Ok(command)
        } else {
            let writable = !ui.options.sandbox_read_only
                && ui
                    .options
                    .groups
                    .as_ref()
                    .is_none_or(|groups| groups.iter().any(|group| group == "edit"));
            shell(
                workspace,
                script,
                writable,
                !crate::config::Config::load()?.isolate_network(),
            )
        }
    };
    match build().and_then(|command| {
        capture_windows(
            command,
            deadline
                .saturating_duration_since(Instant::now())
                .min(timeout),
            cancel,
        )
    }) {
        Ok((output, status)) => Ok(ToolResult {
            output: format!("{output}\n{status}"),
            error: !status.success(),
            image: None,
        }),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
        Err(err) => Ok(invalid(err.to_string())),
    }
}

#[cfg(windows)]
fn capture_windows(
    mut command: Command,
    timeout: std::time::Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<(String, std::process::ExitStatus)> {
    use std::{
        io::Read,
        process::Stdio,
        time::{Duration, Instant},
    };
    if timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "sandbox command deadline reached",
        ));
    }
    let mut process = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = process.stdout.take().unwrap();
    let stderr = process.stderr.take().unwrap();
    fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<io::Result<Vec<u8>>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            (&mut pipe).take(1024 * 1024).read_to_end(&mut bytes)?;
            io::copy(&mut pipe, &mut io::sink())?;
            Ok(bytes)
        })
    }
    let started = Instant::now();
    let out = drain(stdout);
    let err = drain(stderr);
    let status = loop {
        let checked = cancel
            .map_or(Ok(()), crate::cancellation::Cancellation::check)
            .and_then(|()| {
                if started.elapsed() >= timeout {
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "sandbox command timed out",
                    ))
                } else {
                    process.try_wait()
                }
            });
        match checked {
            Ok(Some(status)) if out.is_finished() && err.is_finished() => break status,
            Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(e);
            }
        }
    };
    let collect = |reader: std::thread::JoinHandle<io::Result<Vec<u8>>>| {
        reader
            .join()
            .map_err(|_| io::Error::other("sandbox output reader stopped"))?
    };
    let output = collect(out)?;
    let errors = collect(err)?;
    Ok((
        format!(
            "{}{}",
            String::from_utf8_lossy(&output),
            String::from_utf8_lossy(&errors)
        ),
        status,
    ))
}

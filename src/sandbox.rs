pub(crate) mod output;
#[cfg(unix)]
pub(crate) mod runtime;

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

// Keep native reads and shell masks in sync, including when HOME is the
// workspace. Deny both the named entry and a resolved symlink target.
const SENSITIVE_HOME: &[&str] = &[
    ".ssh",
    ".config/gh",
    ".config/gcloud",
    ".azure",
    ".pypirc",
    ".config/containers/auth.json",
    #[cfg(target_os = "macos")]
    "Library/Keychains",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".docker/config.json",
    ".kube/config",
    ".gnupg",
    ".aws",
    ".codex/auth.json",
    ".codex/config.toml",
    ".codex/sessions",
    ".codex/archived_sessions",
    ".codex/log",
    ".codex/history.jsonl",
];

#[cfg(unix)]
const PRIVATE_DATA: &[&str] = &[
    "attachments",
    "sessions",
    "chatgpt",
    "checkpoints-rust",
    "checkpoints",
    "config.json",
    "memory",
    "mcp-oauth",
    "tls",
    "sandbox-runtime",
];

// Project metadata directories stay visible but read-only inside the sandbox.
const WORKSPACE_METADATA: &[&str] = &[".git", ".agents", ".codex", ".aws", ".eirene"];

// Read-only system roots for the minimal helper profile. The full shell
// profile binds the whole root read-only instead.
#[cfg(target_os = "linux")]
const SYSTEM_ROOTS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/run", "/var",
    "/nix",
];

fn managed_worktree(workspace: &Path, data: &Path) -> bool {
    let Ok(relative) = workspace.strip_prefix(data) else {
        return false;
    };
    let mut parts = relative
        .iter()
        .map(|name| name.to_str().unwrap_or_default());
    let valid = match (parts.next(), parts.next()) {
        (Some("agent-worktrees"), Some(id)) => uuid::Uuid::parse_str(id).is_ok(),
        (Some("task-worktrees"), Some(task)) => {
            !task.is_empty()
                && task.len() <= 120
                && task
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                && parts
                    .next()
                    .and_then(|run| run.split_once('-'))
                    .is_some_and(|(stamp, id)| {
                        stamp.len() == 16
                            && stamp.bytes().all(|c| c.is_ascii_digit())
                            && uuid::Uuid::parse_str(id).is_ok()
                    })
        }
        _ => false,
    };
    valid && !parts.any(|part| matches!(part, ".git" | ".agents" | ".codex" | ".aws" | ".eirene"))
}

fn user_home() -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(if cfg!(windows) {
        "USERPROFILE"
    } else {
        "HOME"
    })?);
    Some(path.canonicalize().unwrap_or(path))
}

#[cfg(unix)]
pub fn scope_guidance() -> &'static str {
    " External reads allowed except protected data. Process visibility may be limited."
}

pub fn escalation(args: &serde_json::Value) -> io::Result<Option<&str>> {
    match args.get("sandbox_permissions") {
        None | Some(serde_json::Value::Null) => Ok(None),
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

/// Public shell timeouts are milliseconds. The original run_command
/// interface accepts seconds. A malformed limit must never start a command
/// using a longer default timeout.
pub(crate) fn command_timeout(args: &serde_json::Value) -> io::Result<std::time::Duration> {
    use std::time::Duration;
    if !args["timeout_ms"].is_null() {
        let ms = args["timeout_ms"]
            .as_u64()
            .filter(|n| (1..=3_600_000).contains(n))
            .ok_or_else(|| {
                io::Error::other("shell expects timeout between 1 and 3600000 milliseconds")
            })?;
        if !args["timeout"].is_null() && args["timeout"].as_u64() != Some(ms.div_ceil(1000)) {
            return Err(io::Error::other("conflicting command timeouts"));
        }
        return Ok(Duration::from_millis(ms));
    }
    if args["timeout"].is_null() {
        return Ok(Duration::from_secs(300));
    }
    args["timeout"]
        .as_u64()
        .filter(|n| (1..=3600).contains(n))
        .map(Duration::from_secs)
        .ok_or_else(|| io::Error::other("run_command expects timeout between 1 and 3600 seconds"))
}

pub fn command_spec() -> serde_json::Value {
    serde_json::json!({"name":"run_command","description":"Run a shell command under the active sandbox. If additional access is needed, request require_escalated with a justification for one foreground command. A command that outlives its timeout keeps running in the background; manage it with poll_process, write_stdin or stop_process.",
        "parameters":{"type":"object","properties":{"command":{"type":"string"},
            "timeout":{"type":"integer","minimum":1,"maximum":3600,"description":"Timeout in seconds"},
            "verify":{"type":"string","maxLength":160,"description":"Optional stable label for the behavior being tested. Reuse it for retries, e.g. login smoke test."},
            "sandbox_permissions":{"type":"string","enum":["use_default","require_escalated"]},
            "justification":{"type":"string","maxLength":500}},
            "required":["command"]}})
}

pub fn platform() -> &'static str {
    if cfg!(windows) {
        "eirene sandbox / Windows"
    } else if cfg!(target_os = "macos") {
        "eirene sandbox / macOS"
    } else {
        "eirene sandbox / Linux"
    }
}

/// Resolve the platform sandbox launcher. On Linux this is Bubblewrap. The
/// override must name an absolute executable outside the workspace and the
/// temporary directories, so a project cannot supply its own "sandbox".
#[cfg(target_os = "linux")]
fn sandbox_launcher(workspace: &Path) -> io::Result<PathBuf> {
    if let Some(configured) = env::var_os("EIRENE_SANDBOX_EXECUTABLE") {
        let configured = PathBuf::from(configured);
        if !configured.is_absolute() {
            return Err(io::Error::other(
                "EIRENE_SANDBOX_EXECUTABLE must name an absolute executable path",
            ));
        }
        let path = configured.canonicalize()?;
        if !path.is_file() || path.starts_with(workspace) || path.starts_with(env::temp_dir()) {
            return Err(io::Error::other("invalid sandbox executable"));
        }
        return Ok(path);
    }
    let from_path = env::var_os("PATH")
        .into_iter()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join("bwrap").canonicalize().ok())
        .find(|path| {
            path.is_file() && !path.starts_with(workspace) && !path.starts_with(env::temp_dir())
        });
    from_path.ok_or_else(|| {
        io::Error::other(
            "Bubblewrap is unavailable. Install your distribution's bubblewrap package or set EIRENE_SANDBOX_EXECUTABLE.",
        )
    })
}

#[cfg(target_os = "macos")]
fn sandbox_launcher(_workspace: &Path) -> io::Result<PathBuf> {
    let path = PathBuf::from("/usr/bin/sandbox-exec");
    if path.is_file() {
        Ok(path)
    } else {
        Err(io::Error::other(
            "The macOS sandbox launcher /usr/bin/sandbox-exec is unavailable.",
        ))
    }
}

pub fn available() -> bool {
    sandbox_available()
}

#[cfg(unix)]
fn sandbox_available() -> bool {
    env::current_dir().is_ok_and(|cwd| sandbox_launcher(&cwd).is_ok())
}

#[cfg(windows)]
fn sandbox_available() -> bool {
    powershell_path().is_ok_and(|p| p.is_file())
}

#[cfg(unix)]
pub(crate) struct Grants<'a> {
    pub(crate) aliases: &'a [(PathBuf, PathBuf)],
    pub(crate) reads: &'a [PathBuf],
    pub(crate) writes: &'a [PathBuf],
}

/// Shared workspace and data-directory validation for every unix sandbox.
#[cfg(unix)]
fn prepare(workspace: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let workspace = workspace.canonicalize()?;
    if workspace.parent().is_none() {
        return Err(io::Error::other(
            "sandbox requires a workspace below the filesystem root",
        ));
    }
    let data = crate::sessions::data_dir()?;
    fs::create_dir_all(&data)?;
    let data = data.canonicalize()?;
    if workspace == data
        || PRIVATE_DATA
            .iter()
            .any(|name| workspace.starts_with(data.join(name)))
    {
        return Err(io::Error::other(
            "eirene's private data cannot be a command workspace",
        ));
    }
    Ok((workspace, data))
}

#[cfg(unix)]
fn apply_worktree_grants<'a>(
    workspace: &Path,
    data: &Path,
    writable: bool,
    grants: Option<Grants<'a>>,
) -> Option<Grants<'a>> {
    // A read-only child of a denied directory is hidden by the ancestor
    // mount. Expose just this checkout via a minimal profile. Other runtime
    // data, including adjacent checkouts, remains outside that profile.
    if !writable && grants.is_none() && managed_worktree(workspace, data) {
        Some(Grants {
            aliases: &[],
            reads: &[],
            writes: &[],
        })
    } else {
        grants
    }
}

/// Forward only the user's toolchain lookup variables; never API keys or
/// agent sockets. The launcher inherits this environment and passes it to
/// the sandboxed command.
#[cfg(unix)]
fn filtered_environment(cmd: &mut Command) {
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
        "JAVA_HOME",
        "GOROOT",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "DOTNET_ROOT",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
        "SDKROOT",
        "DEVELOPER_DIR",
        "MACOSX_DEPLOYMENT_TARGET",
        "TOOLCHAINS",
        "HOMEBREW_PREFIX",
        "HOMEBREW_CELLAR",
        "HOMEBREW_REPOSITORY",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "NVM_DIR",
        "PYENV_ROOT",
        "GOPATH",
        "CC",
        "CXX",
        "CFLAGS",
        "CXXFLAGS",
        "LDFLAGS",
        "PKG_CONFIG_PATH",
        "LANG",
        "LC_ALL",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

// ---------------------------------------------------------------------------
// Linux: Bubblewrap
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
struct MaskPlan {
    /// Read-only empty masks applied over these paths.
    targets: Vec<PathBuf>,
    /// Targets that did not exist when the plan was built. Bubblewrap
    /// creates them on the host as mount points; the launcher wrapper
    /// removes them again once the sandbox exits.
    created: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
fn add_mask(plan: &mut MaskPlan, target: PathBuf) {
    if plan.targets.iter().any(|path| target.starts_with(path)) {
        // Already hidden by a broader mask.
        return;
    }
    plan.targets.retain(|path| !target.starts_with(&path));
    let created = !target.exists();
    plan.targets.push(target.clone());
    if created {
        plan.created.push(target);
    }
}

#[cfg(target_os = "linux")]
fn shell_quote(path: &Path) -> String {
    let Some(text) = path.to_str() else {
        return String::new();
    };
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Resolve one protected home entry to its mask target. `None` means the
/// entry is absent and cannot safely be created by the sandbox.
#[cfg(target_os = "linux")]
fn resolve_protected(
    path: &Path,
    workspace: &Path,
    writable: bool,
    grants: Option<&Grants<'_>>,
) -> io::Result<Option<PathBuf>> {
    if path.is_symlink() {
        let canonical = path.canonicalize().map_err(|_| {
            io::Error::other(format!(
                "protected credential path {} is a broken symlink",
                path.display()
            ))
        })?;
        // The shell mounts a private tmpfs before restoring the workspace.
        // When both entries are hidden, creating the same names in scratch
        // cannot replace the host link or reveal its target. Helpers can
        // have additional mounts and must still use the full checks.
        let hidden = |p: &Path| {
            p.starts_with("/tmp") && !p.starts_with(workspace) && !workspace.starts_with(p)
        };
        if grants.is_none() && hidden(path) && hidden(&canonical) {
            return Ok(None);
        }
        let mutable = (writable && path.starts_with(workspace))
            || grants.is_some_and(|g| g.writes.iter().any(|root| path.starts_with(root)))
            || (grants.is_none()
                && (path.starts_with("/tmp")
                    || env::temp_dir()
                        .canonicalize()
                        .is_ok_and(|dir| path.starts_with(&dir))));
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid credential path"))?;
        // Restrict writable profiles to single-hop aliases. A second link
        // could otherwise be replaced from a writable subtree.
        let stable =
            parent.canonicalize()? == parent && parent.join(fs::read_link(path)?) == canonical;
        if writable && (mutable || !stable) {
            return Err(io::Error::other(format!(
                "protected credential path {} is a writable symlink; refusing to sandbox",
                path.display()
            )));
        }
        return Ok(Some(canonical));
    }
    if path.is_dir() {
        return Ok(Some(path.to_path_buf()));
    }
    if path.is_file() {
        return Ok(Some(path.to_path_buf()));
    }
    // Absent entry. Only the writable workspace can create it; read-only
    // ancestors already deny creation. Mask the topmost missing component so
    // one bind covers the whole entry.
    let mut ancestor = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid credential path"))?;
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| io::Error::other("invalid credential path"))?;
    }
    if WORKSPACE_METADATA
        .iter()
        .any(|name| ancestor.starts_with(workspace.join(name)))
    {
        return Ok(None);
    }
    if writable && ancestor.starts_with(workspace) {
        if path.starts_with(workspace.join(".config")) {
            return Ok(Some(path.to_owned()));
        }
        let relative = path
            .strip_prefix(ancestor)
            .map_err(|_| io::Error::other("invalid credential path"))?;
        let Some(component) = relative.components().next() else {
            return Ok(None);
        };
        return Ok(Some(ancestor.join(component.as_os_str())));
    }
    Ok(None)
}

/// Prepare the eirene-owned empty directory used as the mask source, and
/// verify it is a real, empty, non-symlink directory.
#[cfg(target_os = "linux")]
fn mask_source(data: &Path) -> io::Result<PathBuf> {
    let runtime = data.join("sandbox-runtime");
    fs::create_dir_all(&runtime)?;
    if runtime.canonicalize()? != runtime {
        return Err(io::Error::other(
            "sandbox runtime directory cannot be a symlink",
        ));
    }
    let source = runtime.join("empty");
    fs::create_dir_all(&source)?;
    if source.canonicalize()? != source {
        return Err(io::Error::other("sandbox mask source cannot be a symlink"));
    }
    if source.read_dir()?.next().is_some() {
        return Err(io::Error::other("sandbox mask source must stay empty"));
    }
    Ok(source)
}

#[cfg(target_os = "linux")]
fn sandbox_command(
    workspace: &Path,
    writable: bool,
    network: bool,
    grants: Option<Grants<'_>>,
    runtime: Option<&Path>,
) -> io::Result<Command> {
    let (workspace, data) = prepare(workspace)?;
    let grants = apply_worktree_grants(&workspace, &data, writable, grants);
    let exe = sandbox_launcher(&workspace)?;
    let source = mask_source(&data)?;

    // Protected credential paths and eirene data become read-only empty
    // masks. Check the workspace against them before adding the data mask:
    // managed agent worktrees legitimately live inside the data directory.
    let mut plan = MaskPlan {
        targets: Vec::new(),
        created: Vec::new(),
    };
    let shell = grants.is_none();
    if shell {
        for socket in [
            "/run/user",
            "/run/docker.sock",
            "/run/podman/podman.sock",
            "/run/containerd/containerd.sock",
        ] {
            if Path::new(socket).exists() {
                add_mask(&mut plan, PathBuf::from(socket));
            }
        }
    }
    if let Some(home) = user_home() {
        for &name in SENSITIVE_HOME {
            if let Some(target) =
                resolve_protected(&home.join(name), &workspace, writable, grants.as_ref())?
                && (!target.starts_with("/tmp")
                    || target.starts_with(&workspace)
                    || workspace.starts_with(&target))
            {
                // The private /tmp mask already isolates temporary paths.
                add_mask(&mut plan, target);
            }
        }
    }
    if let Some(grants) = grants.as_ref() {
        for path in grants.writes {
            if path.starts_with(&source) || source.starts_with(path) {
                return Err(io::Error::other(
                    "sandbox runtime data cannot be granted to a helper",
                ));
            }
            if path.starts_with(&data) || data.starts_with(path) {
                return Err(io::Error::other("protected eirene data in helper grant"));
            }
            for target in &plan.targets {
                if path.starts_with(target) {
                    return Err(io::Error::other(
                        "protected credential path in helper grant",
                    ));
                }
            }
        }
        // The minimal profile only binds the workspace and explicit grants.
        // Masks outside that set would be invisible anyway.
        plan.targets.retain(|target| {
            target.starts_with(&workspace)
                || grants
                    .reads
                    .iter()
                    .chain(grants.writes.iter())
                    .any(|root| target.starts_with(root))
        });
    }
    if plan
        .targets
        .iter()
        .any(|target| workspace.starts_with(target))
    {
        return Err(io::Error::other(
            "A protected credential path cannot be a command workspace",
        ));
    }
    // Hide eirene runtime data. The minimal profile only binds the workspace
    // and explicit grants, so the data mask matters only when it is visible
    // through one of those roots.
    let data_visible = grants.is_none()
        || data.starts_with(&workspace)
        || grants.as_ref().is_some_and(|g| {
            g.reads
                .iter()
                .chain(g.writes.iter())
                .any(|root| data.starts_with(root))
        });
    if data_visible {
        add_mask(&mut plan, data.clone());
    }

    // A mask over a directory that contains the workspace would make the
    // workspace bind unreachable. Apply those ancestors as plain tmpfs first
    // so Bubblewrap recreates the bind path inside them, then freeze them
    // read-only after the bind exists (--remount-ro is not recursive).
    let (ancestors, mut rest): (Vec<_>, Vec<_>) = plan.targets.into_iter().partition(|target| {
        workspace.starts_with(target)
            && target.as_path() != workspace.as_path()
            && target.as_path() != Path::new("/tmp")
    });
    rest.sort();

    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let push = |args: &mut Vec<std::ffi::OsString>, value: &str| {
        args.push(std::ffi::OsString::from(value));
    };
    let push_path = |args: &mut Vec<std::ffi::OsString>, path: &Path| {
        args.push(path.as_os_str().to_os_string());
    };
    if shell {
        // Full shell profile: the whole root read-only, then targeted masks.
        push(&mut args, "--ro-bind");
        push(&mut args, "/");
        push(&mut args, "/");
    } else {
        for dir in SYSTEM_ROOTS {
            if *dir != "/run" && Path::new(dir).is_dir() {
                push(&mut args, "--ro-bind");
                push(&mut args, dir);
                push(&mut args, dir);
            }
        }
    }
    // A private scratch space replaces the host /tmp before the workspace is
    // bound, so a workspace below /tmp stays visible.
    push(&mut args, "--tmpfs");
    push(&mut args, "/tmp");
    if let Some(root) = runtime {
        push(&mut args, "--bind");
        push_path(&mut args, &root.join("files"));
        push_path(
            &mut args,
            &Path::new("/tmp").join(root.file_name().unwrap()),
        );
    }
    for target in &ancestors {
        push(&mut args, "--tmpfs");
        push_path(&mut args, target);
    }
    push(&mut args, if writable { "--bind" } else { "--ro-bind" });
    push_path(&mut args, &workspace);
    push_path(&mut args, &workspace);
    for name in WORKSPACE_METADATA {
        let path = workspace.join(name);
        if path.exists() {
            push(&mut args, "--ro-bind");
            push_path(&mut args, &path);
            push_path(&mut args, &path);
        }
    }
    // The minimal profile must also bind the explicit grants, otherwise a
    // helper whose executable or data lives outside the workspace is
    // invisible inside the sandbox and fails to spawn. Masks below stay in
    // effect: they are applied after these binds and win on overlap.
    if let Some(grants) = grants.as_ref() {
        for path in grants.reads {
            push(&mut args, "--ro-bind");
            push_path(&mut args, path);
            push_path(&mut args, path);
        }
        for path in grants.writes {
            push(&mut args, "--bind");
            push_path(&mut args, path);
            push_path(&mut args, path);
        }
        // A launcher may refer to a granted resource by its symlink name.
        // Recreate that name only in the private filesystem, never inside
        // a host bind. Point at the canonical mount so masks still apply.
        let mut links = std::collections::BTreeMap::new();
        for (alias, target) in grants.aliases {
            if alias.starts_with(&workspace)
                || SYSTEM_ROOTS.iter().any(|root| alias.starts_with(root))
                || ["/dev", "/proc"].iter().any(|root| alias.starts_with(root))
                || grants
                    .reads
                    .iter()
                    .chain(grants.writes)
                    .any(|root| alias.starts_with(root))
            {
                continue;
            }
            links.insert(alias, target);
        }
        let mut created = Vec::<&PathBuf>::new();
        for (alias, target) in links {
            if created.iter().any(|parent| alias.starts_with(parent)) {
                continue;
            }
            push(&mut args, "--symlink");
            push_path(&mut args, target);
            push_path(&mut args, alias);
            created.push(alias);
        }
    }
    for target in &rest {
        push(&mut args, "--ro-bind");
        push_path(
            &mut args,
            if target.exists() && !target.is_dir() {
                Path::new("/dev/null")
            } else {
                &source
            },
        );
        push_path(&mut args, target);
    }
    for target in &ancestors {
        push(&mut args, "--remount-ro");
        push_path(&mut args, target);
    }
    push(&mut args, "--proc");
    push(&mut args, "/proc");
    push(&mut args, "--dev");
    push(&mut args, "/dev");
    push(&mut args, "--unshare-pid");
    push(&mut args, "--unshare-ipc");
    if !network {
        push(&mut args, "--unshare-net");
    }
    push(&mut args, "--die-with-parent");
    push(&mut args, "--new-session");

    // Bubblewrap creates missing mask mount points through the writable
    // workspace bind. Run it behind a small host-side wrapper that removes
    // those empty directories again once the sandbox exits. The wrapper uses
    // the verified launcher path rather than a fresh PATH lookup.
    let mut cmd = if plan.created.is_empty() {
        Command::new(&exe)
    } else {
        // Pass the launcher as an argument, including non-UTF-8 paths. One
        // rmdir invocation attempts every empty mount point in order.
        let mut wrapper = String::from("\"$@\"\nrc=$?\n/bin/rmdir --");
        for target in &plan.created {
            wrapper.push(' ');
            wrapper.push_str(&shell_quote(target));
        }
        wrapper.push_str(" 2>/dev/null || true\nexit $rc\n");
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(wrapper).arg("eirene").arg(&exe);
        command
    };
    cmd.args(&args).arg("--");
    cmd.env_clear();
    filtered_environment(&mut cmd);
    cmd.current_dir(&workspace);
    Ok(cmd)
}

// ---------------------------------------------------------------------------
// macOS: Seatbelt
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", all(test, unix)))]
mod seatbelt;

#[cfg(target_os = "macos")]
fn sandbox_command(
    workspace: &Path,
    writable: bool,
    network: bool,
    grants: Option<Grants<'_>>,
    runtime: Option<&Path>,
) -> io::Result<Command> {
    let (workspace, data) = prepare(workspace)?;
    let exe = sandbox_launcher(&workspace)?;
    let mut profile = seatbelt::profile(
        &workspace,
        &data,
        user_home().as_deref(),
        writable,
        network,
        grants,
    )?;
    if let Some(root) = runtime {
        seatbelt::runtime(&mut profile, &root.join("files"))?;
    }
    let mut cmd = Command::new(&exe);
    cmd.arg("-p").arg(profile);
    cmd.env_clear();
    filtered_environment(&mut cmd);
    cmd.current_dir(&workspace);
    Ok(cmd)
}

// ---------------------------------------------------------------------------
// Unix shell and helper entry points
// ---------------------------------------------------------------------------

#[cfg(unix)]
pub fn unix_shell(
    workspace: &Path,
    working: &Path,
    script: &str,
    writable: bool,
    network: bool,
    full: bool,
) -> io::Result<Command> {
    session_shell(workspace, working, script, writable, network, full, None)
}

#[cfg(unix)]
pub fn session_shell(
    workspace: &Path,
    working: &Path,
    script: &str,
    writable: bool,
    network: bool,
    full: bool,
    session: Option<&str>,
) -> io::Result<Command> {
    let executable = if Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else {
        "/bin/sh"
    };
    let mut cmd = if full {
        let mut cmd = Command::new(executable);
        cmd.current_dir(working);
        cmd
    } else {
        let config = crate::config::Config::load()?;
        let strict = config.strict();
        let storage = if writable && !strict {
            session
                .map(|id| runtime::acquire(workspace, id))
                .transpose()?
        } else {
            None
        };
        let minimal = strict.then_some(Grants {
            reads: &[],
            writes: &[],
            aliases: &[],
        });
        let mut cmd = sandbox_command(
            workspace,
            writable,
            network && !strict,
            minimal,
            storage.as_deref(),
        )?;
        if let Some(root) = storage {
            let path = if cfg!(target_os = "linux") {
                Path::new("/tmp").join(root.file_name().unwrap())
            } else {
                root.join("files")
            };
            runtime::configure(&mut cmd, &path);
            if let Some(id) = session {
                runtime::overrides(&mut cmd, &config.setting("session_environment")[id])?;
            }
        }
        cmd.arg(executable);
        cmd
    };
    if !full && working != workspace {
        // Keep the sandbox rooted at the workspace. Pass the directory as
        // a positional argument so spaces and shell syntax are literal.
        cmd.args([
            "-c",
            r#"cd "$1" || exit 1
shift
exec "$@""#,
            "eirene",
        ])
        .arg(working)
        .arg(executable);
    }
    // Apply pipefail to the actual command, including the nested workdir
    // shell. Keep normal conditional and diagnostic command semantics.
    if executable == "/bin/bash" {
        cmd.args(["--noprofile", "--norc", "-o", "pipefail"]);
        // Bash suppresses ERR for conditional tests, &&/|| guards and !.
        // Carry the first unhandled status through a trailing success without
        // set -e, parsing command output, or overriding the script's traps.
        // Keep this prologue on one line so LINENO - 1 is the command line.
        const GUARD: &str = concat!(
            r#"trap '__eirene_rc=$?; trap - ERR; if [[ -z $(trap -p EXIT) ]]; then "#,
            r#"trap "if (( \$? == 0 )); then "#,
            r#"echo \"[eirene shell] earlier unhandled failure on line $((LINENO-1)) (exit $__eirene_rc)\" >&2; "#,
            r#"exit $__eirene_rc; fi" EXIT; fi; unset __eirene_rc' ERR"#,
        );
        cmd.arg("-c").arg(format!("{GUARD}\n{script}"));
    } else {
        cmd.args(["-c", script]);
    }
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
    helper_with_grants(
        workspace,
        working,
        writable,
        Grants {
            reads,
            writes,
            aliases: &[],
        },
        variables,
        network,
    )
}

#[cfg(unix)]
pub(crate) fn helper_with_grants(
    workspace: &Path,
    working: &Path,
    writable: bool,
    grants: Grants<'_>,
    variables: &[(&str, &str)],
    network: bool,
) -> io::Result<Command> {
    let mut cmd = sandbox_command(workspace, writable, network, Some(grants), None)?;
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

// ---------------------------------------------------------------------------
// Native file-tool policies
// ---------------------------------------------------------------------------

pub(crate) struct ReadPolicy {
    denied: Vec<PathBuf>,
    exempt: Vec<PathBuf>,
}

impl ReadPolicy {
    // Compute once per search, never once per visited file. A workspace may
    // itself be a checkout under a custom data root, as with agent worktrees.
    // Reads may reach outside the workspace, so the data root is denied
    // outright; a managed checkout keeps only its own tree exempt.
    pub(crate) fn new(workspace: &Path) -> Self {
        let mut denied = Vec::new();
        let mut exempt = Vec::new();
        if let Ok(data) = crate::sessions::data_dir().and_then(|path| path.canonicalize()) {
            if workspace.starts_with(&data) && workspace != data {
                exempt.push(workspace.to_path_buf());
            }
            denied.push(data);
        }
        if let Some(home) = user_home() {
            for name in SENSITIVE_HOME {
                let path = home.join(name);
                if let Ok(actual) = path.canonicalize()
                    && actual != path
                {
                    denied.push(actual);
                }
                denied.push(path);
            }
        }
        Self { denied, exempt }
    }

    pub(crate) fn check(&self, path: &Path) -> io::Result<()> {
        if self.exempt.iter().any(|root| path.starts_with(root)) {
            return Ok(());
        }
        if self.denied.iter().any(|root| path.starts_with(root)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "This path contains protected credentials or agent data and cannot be accessed in the sandbox.",
            ));
        }
        Ok(())
    }

    pub(crate) fn overlaps(&self, path: &Path) -> bool {
        self.denied
            .iter()
            .any(|root| path.starts_with(root) || root.starts_with(path))
    }
}

pub fn check_write(workspace: &Path, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    windows::validate_path(workspace, path)?;
    ReadPolicy::new(workspace).check(path)?;
    if [".git", ".agents", ".codex", ".aws", ".eirene"]
        .into_iter()
        .any(|name| {
            let metadata = workspace.join(name);
            path.starts_with(&metadata)
                || metadata
                    .canonicalize()
                    .is_ok_and(|resolved| path.starts_with(resolved))
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace metadata is read-only in the sandbox",
        ));
    }
    if let Ok(data) = crate::sessions::data_dir().and_then(|p| p.canonicalize())
        && path.starts_with(&data)
        && !(managed_worktree(workspace, &data) && path.starts_with(workspace))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "eirene runtime data is protected",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Windows: AppContainer sandbox and explicitly approved host commands.
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub fn probe(workspace: &Path, writable: bool, full: bool) -> io::Result<String> {
    if full {
        return Ok("Host (no isolation) · Full access".to_string());
    }
    windows::files(
        workspace,
        "list_directory",
        &serde_json::json!({"path":"."}),
    )?;
    let mode = if writable {
        "workspace-write"
    } else {
        "read-only"
    };
    #[cfg(not(test))]
    windows::container::probe()?;
    let config = crate::config::Config::load()?;
    let profile = if config.strict() {
        "Strict"
    } else {
        "Developer (AppContainer fallback)"
    };
    let network = if config.isolate_network() {
        "offline"
    } else {
        "enabled"
    };
    Ok(format!(
        "Windows AppContainer · {mode} · {profile} · network {network}"
    ))
}

#[cfg(windows)]
pub(crate) fn powershell(command: &mut Command, script: &str) -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // Windows PowerShell normally exits zero even after a failing native
    // executable. Keep explicit exit statements and propagate native status.
    let script = format!(
        "if ([Console]::In.ReadLine() -ne 'start') {{ exit 125 }}\n\
         [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n\
         $ErrorActionPreference = 'Stop'\n{script}\n\
         if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}\n"
    );
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();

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
pub(crate) fn powershell_path() -> io::Result<PathBuf> {
    let root =
        env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot is unavailable"))?;
    Ok(PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
}

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(windows)]
pub(crate) fn capture_windows(
    mut command: Command,
    timeout: std::time::Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<(String, std::process::ExitStatus)> {
    use std::{io::Read, process::Stdio, time::Duration};
    if timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "sandbox command deadline reached",
        ));
    }
    if let Some(cancel) = cancel {
        cancel.check()?;
    }
    let mut process = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // PowerShell waits for this line before evaluating the user script.
    use std::io::Write;
    let job = match windows::job(&process).and_then(|job| {
        process.stdin.take().unwrap().write_all(b"start\n")?;
        Ok(job)
    }) {
        Ok(job) => job,
        Err(e) => {
            let _ = process.kill();
            let _ = process.wait();
            return Err(e);
        }
    };
    let stdout = process.stdout.take().unwrap();
    let stderr = process.stderr.take().unwrap();
    fn drain(
        mut pipe: impl Read + Send + 'static,
        cap: usize,
    ) -> std::thread::JoinHandle<io::Result<Vec<u8>>> {
        std::thread::spawn(move || {
            let mut bytes = output::CapturedStream::new(cap, true);
            let mut buffer = [0; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => bytes.push(&buffer[..n], None),
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            Ok(bytes.finish())
        })
    }
    let started = std::time::Instant::now();
    let out = drain(stdout, output::SHELL_STDOUT);
    let err = drain(stderr, output::SHELL_STDERR);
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
            Ok(Some(status)) => break status,
            Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(e);
            }
        }
    };
    // Close the job before joining readers. Descendants may still hold pipes.
    drop(job);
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

#[cfg(windows)]
pub fn scope_guidance() -> &'static str {
    " Use Windows PowerShell. Sandboxed commands run in an isolated workspace snapshot."
}
#[cfg(windows)]
pub fn unix_shell(
    workspace: &Path,
    working: &Path,
    script: &str,
    writable: bool,
    network: bool,
    full: bool,
) -> io::Result<Command> {
    let mut command = if full {
        Command::new(powershell_path()?)
    } else {
        // AppContainer still controls access to these locations. Do not change host ACLs.
        let config = crate::config::Config::load()?;
        let mut values = Vec::new();
        if !config.strict() {
            for key in [
                "PATH",
                "JAVA_HOME",
                "DOTNET_ROOT",
                "RUSTUP_HOME",
                "GOROOT",
                "ANDROID_HOME",
                "VCToolsInstallDir",
                "WindowsSdkDir",
                "INCLUDE",
                "LIB",
                "LIBPATH",
            ] {
                if let Ok(value) = env::var(key) {
                    values.push((key, value));
                }
            }
        }
        let vars = values
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>();
        let mut cmd = helper(
            workspace,
            working,
            writable,
            &[],
            &[],
            &vars,
            network && !config.isolate_network(),
        )?;
        cmd.arg(powershell_path()?);
        cmd
    };
    command.current_dir(working);
    // PowerShell module discovery may try to enumerate ancestors of the
    // workspace. Load the built-in Windows cmdlets directly from the GAC.
    let modules = if full {
        ""
    } else {
        r#"
foreach ($assemblyName in 'Microsoft.PowerShell.Commands.Management','Microsoft.PowerShell.Commands.Utility') {
    $assembly = [Reflection.Assembly]::LoadWithPartialName($assemblyName)
    if ($null -ne $assembly) { Import-Module -Assembly $assembly -ErrorAction SilentlyContinue }
}
# PowerShell's provider location is separate from the process cwd. The
# AppContainer cannot enumerate drive roots during provider initialization.
$ErrorActionPreference = 'Stop'
[Environment]::CurrentDirectory = $env:EIRENE_SANDBOX_CWD
try {
    Set-Location -LiteralPath $env:EIRENE_SANDBOX_CWD
} catch {
    $null = New-PSDrive -Name Workspace -PSProvider FileSystem -Root $env:EIRENE_SANDBOX_CWD
    Set-Location -LiteralPath 'Workspace:\'
}
"#
    };
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n{modules}\n$ErrorActionPreference = 'Stop'\n{script}\nif ($null -ne $LASTEXITCODE) {{ exit $LASTEXITCODE }}"
    );
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
        &encoded,
    ]);
    Ok(command)
}
#[cfg(windows)]
pub use windows::container::helper;

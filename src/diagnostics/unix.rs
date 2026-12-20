use super::*;

pub(super) fn platform_checks(
    checks: &mut Checks,
    report: &mut Value,
    workspace: &Path,
    config: &Config,
    valid: bool,
    live: bool,
) {
    use crate::routines::scheduler::Backend;
    let home = Path::new(report["data_home"].as_str().unwrap_or_default()).to_path_buf();
    use std::os::unix::fs::MetadataExt;
    let tls = home.join("tls");
    if let Ok(meta) = fs::symlink_metadata(&tls) {
        let private =
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0;
        checks.require(
            "Remote control TLS",
            private,
            "TLS directory is private",
            "Check ownership and restrict the tls directory to mode 0700.",
        );
    } else {
        checks.add(
            "Remote control TLS",
            "info",
            "No local TLS directory detected.",
        );
    }
    if valid {
        let search = config.search_tool_available();
        report["search_configured"] = json!(search);
        checks.add(
            "Web search",
            if config.search_api_configured() && !search {
                "warning"
            } else {
                "info"
            },
            if search {
                "Credential configured, connectivity not tested"
            } else {
                "No search credential detected"
            },
        );
    }
    let shell = if Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else {
        "/bin/sh"
    };
    let runner = Path::new(shell).is_file() && access(shell.into(), 1);
    report["command_runner"] = json!({"program":shell,"available":runner});
    checks.require(
        "Command runner",
        runner,
        shell,
        "Install /bin/bash or /bin/sh",
    );
    let backend = Backend::detect();
    let tool = match backend {
        Backend::Systemd => "systemctl",
        Backend::Cron => "crontab",
        Backend::Launchd => "launchctl",
        Backend::Unsupported => "",
    };
    let found = !tool.is_empty() && on_path(tool);
    report["scheduler"] = json!(backend.name());
    match crate::routines::routine_counts() {
        Ok((count, enabled, missing)) => {
            report["routines"] =
                json!({"total":count,"enabled":enabled,"missing_workspaces":missing});
            let status = if missing > 0 || (!found && enabled > 0) {
                "error"
            } else if !found {
                "warning"
            } else {
                "ok"
            };
            checks.add(
                "Scheduled runner",
                status,
                format!(
                    "{} · {count} saved, {enabled} enabled, {missing} missing workspaces{}",
                    backend.name(),
                    if found {
                        ""
                    } else {
                        " · scheduler unavailable"
                    }
                ),
            );
        }
        Err(_) => checks.add(
            "Scheduled runner",
            "error",
            "Cannot load routines. Check tasks.json and schedule definitions.",
        ),
    }
    let engine = if cfg!(target_os = "macos") {
        "Seatbelt"
    } else {
        "Bubblewrap"
    };
    let ready = report["sandbox_launcher_available"] == true
        && crate::routines::native_tools::sandbox_status(workspace, false, false).1 == "Ready";
    report["sandbox_ready"] = json!(ready);
    if ready {
        report["execution_isolation"] = json!(engine);
        checks.add(
            "Sandbox",
            "ok",
            format!(
                "{engine} read-only launch passed · network isolation configured: {}",
                config.isolate_network()
            ),
        );
    } else {
        let hint = if cfg!(target_os = "macos") {
            "Check /usr/bin/sandbox-exec and workspace permissions."
        } else {
            "Check bwrap installation, user namespaces and workspace permissions."
        };
        checks.add(
            "Sandbox",
            "warning",
            format!("{engine} launch unavailable. {hint}"),
        );
    }

    super::extensions::check(checks, report, workspace, config, valid, live, &home);
}

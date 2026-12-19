use super::*;

pub(super) fn platform_checks(
    checks: &mut Checks,
    report: &mut Value,
    workspace: &Path,
    config: &Config,
    valid: bool,
    live: bool,
) {
    use crate::routines::{extensions, scheduler::Backend};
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

    let plugin_dir = home.join("plugins");
    match crate::mcp::plugins() {
        Ok(plugins) => {
            let mut rows = Vec::new();
            for (name, plugin) in &plugins {
                let state = if !valid {
                    "unknown"
                } else if config.extension("plugins")[name] == false {
                    "disabled"
                } else if crate::mcp::trusted(config, name) {
                    "trusted"
                } else {
                    "untrusted"
                };
                let manifest_ok = plugin.manifest.is_object()
                    && (plugin.manifest["name"].is_null() || plugin.manifest["name"].is_string());
                rows.push(json!({"name":name,"state":state,"valid":manifest_ok}));
            }
            // The runtime skips invalid manifests and duplicate names during discovery.
            let roots = plugins
                .values()
                .map(|p| &p.root)
                .collect::<std::collections::HashSet<_>>();
            for entry in fs::read_dir(&plugin_dir).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir())
                    && !entry
                        .path()
                        .canonicalize()
                        .is_ok_and(|root| roots.contains(&root))
                {
                    rows.push(json!({"name":entry.file_name().to_string_lossy(),"state":"unrecognized","valid":false}));
                }
            }
            let bad = rows.iter().filter(|r| r["valid"] == false).count();
            checks.add(
                "Plugins",
                if bad == 0 { "ok" } else { "warning" },
                format!(
                    "{} discovered, {bad} invalid or duplicate manifests",
                    rows.len()
                ),
            );
            report["plugins"] = json!(rows);
        }
        Err(_) => checks.add("Plugins", "error", "Cannot read the plugins directory."),
    }
    if !valid {
        checks.add(
            "MCP",
            "skipped",
            "Fix config.json before checking server settings.",
        );
        checks.add("Skills", "skipped", "Configuration unavailable.");
        return;
    }
    match extensions::skill_files() {
        Ok(files) => {
            report["skills"] = json!(files.len());
            checks.add("Skills", "ok", format!("{} discovered", files.len()))
        }
        Err(_) => checks.add("Skills", "warning", "Cannot read the skill catalog."),
    }
    check_mcp(checks, report, workspace, config, live);
}

fn check_mcp(
    checks: &mut Checks,
    report: &mut Value,
    workspace: &Path,
    config: &Config,
    live: bool,
) {
    use crate::routines::extensions;
    let project = workspace.join(".mcp.json");
    let valid_map = |v: &Value| {
        v.as_object()
            .is_some_and(|map| map.values().all(Value::is_object))
    };
    if project.exists()
        && (!project.is_file()
            || !fs::read(&project)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .is_some_and(|v| valid_map(&v["mcpServers"])))
    {
        checks.add(
            "Project MCP",
            "error",
            "Check .mcp.json for a valid mcpServers object.",
        );
        if !project.is_file() {
            return;
        }
    }
    for value in [
        config.extension("mcp_servers"),
        &config.extension("workspace_mcp_servers")[extensions::workspace_key(workspace)],
    ] {
        if !value.is_null() && !valid_map(value) {
            checks.add(
                "MCP configuration",
                "error",
                "Invalid server definitions in config.json.",
            );
            break;
        }
    }
    let Ok(servers) = extensions::available_servers(Some(workspace)) else {
        checks.add("MCP", "error", "Cannot load server definitions or plugins.");
        return;
    };
    let mut rows = Vec::new();
    let mut failed = false;
    let mut warnings = false;
    for (name, (def, enabled)) in servers {
        let remote = def["url"].is_string();
        let transport = if !remote {
            "stdio"
        } else if def["transport"] == "sse" || def["type"] == "sse" {
            "sse"
        } else {
            "http"
        };
        let issue = if remote {
            let url = def["url"].as_str().unwrap_or_default();
            if !url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .is_some_and(|rest| {
                    !rest.is_empty()
                        && !rest.starts_with('/')
                        && !rest.contains(char::is_whitespace)
                })
            {
                Some("invalid URL")
            } else {
                None
            }
        } else {
            let cwd = workspace.join(def["cwd"].as_str().unwrap_or(""));
            match extensions::stdio_argv(&def) {
                Err(_) => Some("invalid command"),
                Ok(_)
                    if !cwd.is_dir()
                        || !cwd.canonicalize().is_ok_and(|p| p.starts_with(workspace)) =>
                {
                    Some("invalid working directory")
                }
                Ok(argv) if argv[0].contains('/') => {
                    let path = cwd.join(argv[0]);
                    if !path.is_file() {
                        Some("command missing")
                    } else if !access(path, 1) {
                        Some("command not executable")
                    } else {
                        None
                    }
                }
                Ok(argv) if !on_path(argv[0]) => Some("command missing"),
                _ => None,
            }
        };
        let mut tools = None;
        let status = if let Some(problem) = issue {
            failed |= enabled;
            warnings |= !enabled;
            problem
        } else if def["_plugin_untrusted"] == true {
            "untrusted plugin"
        } else if !enabled {
            "disabled"
        } else if !live {
            "configured, not contacted"
        } else {
            match extensions::test_server(&def, workspace, false) {
                Ok(count) => {
                    tools = Some(count);
                    "connected"
                }
                Err(e) => {
                    failed = true;
                    if extensions::needs_sign_in(&e.to_string()) {
                        "authentication required"
                    } else {
                        "connection failed"
                    }
                }
            }
        };
        rows.push(json!({"name":name,"transport":transport,"enabled":enabled,"status":status,"tools":tools}));
    }
    let enabled = rows.iter().filter(|r| r["enabled"] == true).count();
    checks.add(
        "MCP",
        if failed {
            "error"
        } else if warnings {
            "warning"
        } else {
            "ok"
        },
        format!(
            "{} servers, {enabled} enabled · {}",
            rows.len(),
            if live {
                "live checks"
            } else {
                "local checks only"
            }
        ),
    );
    report["mcp_servers"] = json!(rows);
}

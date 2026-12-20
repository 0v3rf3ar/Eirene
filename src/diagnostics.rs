mod extensions;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use unix::platform_checks;
#[cfg(windows)]
use windows::platform_checks;

use crate::config::{Config, PROVIDERS};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

const SCHEMA: u64 = 6;

#[derive(Debug)]
pub struct NotReady;

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("diagnostics found problems")
    }
}

impl std::error::Error for NotReady {}

pub fn slash(workspace: &Path, args: &str) -> io::Result<(String, bool)> {
    let command =
        crate::parse_doctor(args.split_whitespace().map(Into::into)).map_err(io::Error::other)?;
    let crate::Command::Doctor { json, live_mcp } = command else {
        return Ok((crate::HELP.trim_end().into(), true));
    };
    let report = collect(workspace, live_mcp)?;
    let mut output = Vec::new();
    if json {
        crate::write_json(&mut output, &report)?;
    } else {
        render_report(&report, &mut output, false)?;
    }
    let text = String::from_utf8(output).map_err(io::Error::other)?;
    Ok((text.trim_end().into(), report["ok"] == true))
}

pub fn collect(workspace: &Path, live_mcp: bool) -> io::Result<Value> {
    let home = crate::sessions::data_dir()?;
    let loaded = Config::load();
    let mut valid = loaded.is_ok();
    let config = loaded.unwrap_or_default();
    let active = config.setting("provider").as_str().unwrap_or_default();
    let supported = active.is_empty() || crate::providers::Protocol::parse(active).is_some();
    let known = supported || PROVIDERS.iter().any(|(key, _)| *key == active);
    let can_write = writable(&home);
    let version = config.setting("version").as_u64().unwrap_or(SCHEMA);
    let mut configured = Vec::new();
    if let Some(entries) = config.setting("providers").as_object() {
        for (name, entry) in entries {
            configured.push(json!({
                "name": name,
                "has_key": entry["api_key"].as_str().is_some_and(|key| !key.is_empty()),
                "has_url": entry["base_url"].as_str().is_some_and(|url| !url.is_empty()),
                "model": entry["model"].as_str().unwrap_or_default(),
            }));
        }
    }
    let mut crashes: Vec<_> = files(&home.join("logs/crashes"), "txt")
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("crash-"))
        .map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
            (modified, entry.path())
        })
        .collect();
    crashes.sort_unstable_by(|a, b| b.cmp(a));
    let crash_reports: Vec<_> = crashes.into_iter().take(5).map(|(_, path)| path).collect();
    let scheduler_tools: serde_json::Map<_, _> = ["systemctl", "crontab", "launchctl", "schtasks"]
        .into_iter()
        .map(|tool| (tool.to_owned(), json!(on_path(tool))))
        .collect();

    let mut report = json!({
        "plugins":[], "mcp_servers":[], "live_mcp":live_mcp,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": format!("{}-{}", env::consts::OS, env::consts::ARCH),
        "executable": env::current_exe()?,
        "data_home": home,
        "data_home_exists": home.is_dir(),
        "data_home_writable": can_write,
        "config_version": version,
        "expected_config_version": SCHEMA,
        "active_provider": active,
        "active_provider_known": known,
        "active_provider_supported": supported,
        "providers": configured,
        "sessions": files(&home.join("sessions"), "jsonl").count(),
        "skills": files(&home.join("skills"), "md").count(),
        "runtime_log": home.join("logs/eirene.jsonl"),
        "crash_reports": crash_reports,
        "scheduler_tools": scheduler_tools,
        "execution_isolation": "none",
        "seatbelt_available": cfg!(target_os = "macos") && crate::sandbox::available(),
        "native_windows_approval_required": cfg!(windows),
        "appcontainer_available": false,
        "windows_workspace_file_tools": cfg!(windows),
        "sandbox_launcher_available": crate::sandbox::available(),
        "credential_store": config.setting("credential_store").as_str().unwrap_or("file"),

        "curl_available": on_path("curl"),
    });
    let mut checks = Checks::default();
    checks.require(
        "Data home",
        can_write,
        "Writable",
        "Check data directory permissions or EIRENE_HOME.",
    );
    let config_file = home.join("config.json");
    if !valid {
        checks.add(
            "Config",
            "error",
            "Cannot read config.json. Check permissions and JSON syntax.",
        );
        report["config_version"] = Value::Null;
    } else if !config_file.exists() {
        checks.add("Config", "ok", "Using defaults. No saved config.json yet.");
    } else if !config.setting("providers").is_null() && !config.setting("providers").is_object()
        || !config.setting("provider").is_null() && !config.setting("provider").is_string()
        || !config.setting("model").is_null() && !config.setting("model").is_string()
    {
        valid = false;
        checks.add(
            "Config",
            "error",
            "Check the provider, model and providers field types in config.json.",
        );
    } else if version != SCHEMA
        || (!config.setting("version").is_null() && !config.setting("version").is_u64())
    {
        checks.add(
            "Config",
            "error",
            format!("Check config.json schema. Expected version {SCHEMA}."),
        );
    } else {
        checks.add("Config", "ok", format!("Schema {SCHEMA}"));
    }
    if !valid {
        checks.add("Provider", "skipped", "Configuration unavailable.")
    } else if !supported {
        checks.add(
            "Provider",
            "error",
            "Unknown or unsupported provider. Run eirene --list-providers.",
        )
    } else if active.is_empty() {
        checks.add(
            "Provider",
            "warning",
            "No provider selected. Start eirene to configure one.",
        )
    } else if let Some(protocol) = crate::providers::Protocol::parse(active) {
        let entry = &config.setting("providers")[protocol.key()];
        let model = entry["model"]
            .as_str()
            .or_else(|| config.setting("model").as_str())
            .unwrap_or_default();
        // Resolving a keyring reference may prompt the user. Leave it to the provider.
        if entry["api_key_ref"] != "keyring" && config.connection(Some(active)).is_err() {
            checks.add(
                "Provider settings",
                "error",
                "Check the provider API key, environment variables and required base URL.",
            );
        }
        let has_model = !model.is_empty();
        checks.add(
            "Provider",
            if has_model { "ok" } else { "warning" },
            format!(
                "{active} · {} · connectivity not tested",
                if has_model { model } else { "no saved model" }
            ),
        );
    }
    let store = config
        .setting("credential_store")
        .as_str()
        .unwrap_or("file");
    let keyring = cfg!(any(windows, target_os = "macos")) || on_path("secret-tool");
    report["keyring_available"] = json!(keyring);
    checks.add(
        "Credentials",
        if store == "keyring" && !keyring {
            "warning"
        } else {
            "ok"
        },
        format!(
            "{store} · keyring backend {} · secrets not displayed",
            if keyring { "detected" } else { "not detected" }
        ),
    );
    checks.require(
        "HTTP client",
        report["curl_available"] == true,
        "curl found",
        "Install curl and add it to PATH.",
    );
    for tool in ["git", "rg", "fd", "node", "python3"] {
        report["tools"][tool] = json!(on_path(tool));
    }
    let found = report["tools"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, v)| **v == true)
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>();
    checks.add(
        "Optional tools",
        "info",
        format!(
            "Found {}",
            if found.is_empty() {
                "none".into()
            } else {
                found.join(", ")
            }
        ),
    );
    match crate::artifacts::list(None, "") {
        Ok(rows) => {
            report["artifacts"] = json!(rows.len());
            checks.add(
                "Artifacts",
                "ok",
                format!("{} readable manifests", rows.len()),
            )
        }
        Err(_) => checks.add("Artifacts", "warning", "Cannot read artifact storage."),
    }
    check_completions(&mut checks, &mut report);
    for dir in ["sessions", "logs", "plugins", "skills"] {
        let path = home.join(dir);
        if path.exists() && (!writable(&path) || fs::read_dir(&path).is_err()) {
            checks.add(
                dir,
                "warning",
                "Check directory type and read/write permissions.",
            );
        }
    }
    if !crash_reports.is_empty() {
        checks.add(
            "Crash logs",
            "warning",
            "Review the most recent crash reports.",
        )
    }
    let workspace = workspace.canonicalize()?;
    report["workspace"] = json!(workspace);
    checks.require(
        "Workspace",
        fs::read_dir(&workspace).is_ok(),
        "Readable",
        "Check current directory permissions.",
    );
    platform_checks(
        &mut checks,
        &mut report,
        &workspace,
        &config,
        valid,
        live_mcp,
    );
    let errors = checks.0.iter().filter(|c| c["status"] == "error").count();
    let warnings = checks.0.iter().filter(|c| c["status"] == "warning").count();
    report["ok"] = json!(errors == 0);
    report["errors"] = json!(errors);
    report["warnings"] = json!(warnings);
    report["checks"] = json!(checks.0);
    Ok(report)
}
#[derive(Default)]
struct Checks(Vec<Value>);

impl Checks {
    fn add(&mut self, name: &str, status: &str, detail: impl AsRef<str>) {
        self.0
            .push(json!({"name":name,"status":status,"detail":detail.as_ref()}));
    }
    fn require(&mut self, name: &str, ok: bool, success: &str, failure: &str) {
        if ok {
            self.add(name, "ok", success)
        } else {
            self.add(name, "error", failure)
        }
    }
}

pub fn render(report: &Value, mut output: impl Write) -> io::Result<()> {
    let color = io::stdout().is_terminal()
        && env::var_os("NO_COLOR").is_none()
        && env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"));
    #[cfg(windows)]
    let console = color.then(windows::enable_color).flatten();
    #[cfg(windows)]
    let color = console.is_some();
    render_report(report, &mut output, color)
}

fn render_report(report: &Value, mut output: impl Write, color: bool) -> io::Result<()> {
    let style = |code: &'static str| if color { code } else { "" };
    let reset = style("\x1b[0m");
    let bold = style("\x1b[1m");
    let tone = |status: &str| {
        style(match status {
            "ok" => "\x1b[1;32m",
            "warning" => "\x1b[1;33m",
            "error" => "\x1b[1;31m",
            "info" => "\x1b[1;36m",
            _ => "\x1b[2m",
        })
    };
    writeln!(output, "{}eirene diagnostics{reset}", tone("info"))?;
    for (label, key) in [
        ("Version", "version"),
        ("Platform", "platform"),
        ("Data", "data_home"),
    ] {
        writeln!(output, "  {label}: {}", display(&report[key]))?;
    }
    writeln!(output, "  Workspace: {}", display(&report["workspace"]))?;
    for check in report["checks"].as_array().into_iter().flatten() {
        writeln!(
            output,
            "  {}{:<8}{reset} {bold}{:<18}{reset} {}",
            tone(check["status"].as_str().unwrap_or_default()),
            display(&check["status"]).to_uppercase(),
            display(&check["name"]),
            display(&check["detail"])
        )?;
        if check["name"] == "Plugins" {
            for row in report["plugins"].as_array().into_iter().flatten() {
                writeln!(
                    output,
                    "           {} · {}{}",
                    display(&row["name"]),
                    display(&row["state"]),
                    if row["valid"] == false {
                        " · invalid manifest"
                    } else {
                        ""
                    }
                )?;
            }
        }
        if check["name"] == "MCP" {
            for row in report["mcp_servers"].as_array().into_iter().flatten() {
                writeln!(
                    output,
                    "           {} ({}) · {}",
                    display(&row["name"]),
                    display(&row["transport"]),
                    display(&row["status"])
                )?;
            }
        }
    }
    for (label, key) in [
        ("Sessions", "sessions"),
        ("Skills", "skills"),
        ("Log", "runtime_log"),
    ] {
        writeln!(output, "  {label}: {}", display(&report[key]))?;
    }
    if let Some(crashes) = report["crash_reports"].as_array()
        && !crashes.is_empty()
    {
        writeln!(
            output,
            "  Recent crash reports ({}, newest first):",
            crashes.len()
        )?;
        for path in crashes {
            writeln!(output, "    {}", display(path))?;
        }
    }
    let (status, result) = if report["ok"] == false {
        ("error", "problems found")
    } else if report["warnings"] != 0 {
        ("warning", "ready with warnings")
    } else {
        ("ok", "ready")
    };
    writeln!(
        output,
        "  {bold}Result:{reset} {}{result}{reset} · {} errors, {} warnings",
        tone(status),
        report["errors"],
        report["warnings"]
    )
}

fn check_completions(checks: &mut Checks, report: &mut Value) {
    let config = env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !cfg!(windows) && !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".config")));
    let Some(config) = config else {
        checks.add("Tab completion", "skipped", "No shell config directory.");
        return;
    };
    let root = config.join("eirene/completions");
    let mut installed = Vec::new();
    for (shell, path) in [
        ("bash", root.join("eirene.bash")),
        ("zsh", root.join("eirene.zsh")),
        ("fish", config.join("fish/completions/eirene.fish")),
        ("powershell", root.join("eirene.ps1")),
    ] {
        if path.is_file() && fs::read_to_string(path).is_ok_and(|s| s.contains("__complete")) {
            installed.push(shell)
        }
    }
    report["completion_scripts"] = json!(installed);
    checks.add(
        "Tab completion",
        "info",
        if installed.is_empty() {
            "No installer scripts found. Use eirene completions SHELL.".into()
        } else {
            format!("Scripts found for {}", installed.join(", "))
        },
    );
}

fn display(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), super::plain)
}

fn files(path: &Path, extension: &'static str) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(move |entry| {
            entry.path().extension().is_some_and(|ext| ext == extension)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
}

fn on_path(tool: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|directory| {
            let binary = directory.join(tool);
            if cfg!(windows) {
                binary.with_extension("exe").is_file()
            } else {
                binary.is_file() && access(binary, 1)
            }
        })
    })
}

fn writable(path: &Path) -> bool {
    let candidate = path
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("."));
    candidate.is_dir() && access(candidate.to_owned(), 2)
}

#[cfg(unix)]
fn access(path: PathBuf, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        // The CString remains alive throughout the call.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), mode) == 0 })
}

#[cfg(not(unix))]
fn access(path: PathBuf, _mode: i32) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    };
    // Ask Windows for directory creation rights without writing a probe file.
    fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_preserves_report_alignment_and_plain_output() {
        let checks = ["ok", "warning", "error", "info", "skipped"]
            .map(|status| json!({"status":status, "name":"Test", "detail":"detail"}));
        let report = json!({"checks": checks, "ok":false, "errors":1, "warnings":1});
        let render = |color| {
            let mut out = Vec::new();
            render_report(&report, &mut out, color).unwrap();
            String::from_utf8(out).unwrap()
        };
        let plain = render(false);
        assert!(!plain.contains('\x1b'));
        let mut colored = render(true);
        assert!(colored.contains("\x1b[1;31mproblems found\x1b[0m"));
        for (code, label) in [
            ("1;32", "OK"),
            ("1;33", "WARNING"),
            ("1;31", "ERROR"),
            ("1;36", "INFO"),
            ("2", "SKIPPED"),
        ] {
            let escape = format!("\x1b[{code}m");
            assert!(colored.contains(&format!("{escape}{label}")));
            colored = colored.replace(&escape, "");
        }
        assert_eq!(colored.replace("\x1b[0m", "").replace("\x1b[1m", ""), plain);
    }
}

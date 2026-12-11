use crate::config::{Config, PROVIDERS};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, Write};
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

pub fn collect() -> io::Result<Value> {
    let home = crate::sessions::data_dir()?;
    let config = Config::load()?;
    let active = config.setting("provider").as_str().unwrap_or_default();
    let supported = active.is_empty() || crate::ollama::Protocol::parse(active).is_some();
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

    Ok(json!({
        "ok": can_write && supported && version == SCHEMA && on_path("curl"),
        "rust_port": env!("CARGO_PKG_VERSION"),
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
        "seatbelt_available": cfg!(target_os = "macos") && on_path("sandbox-exec"),
        "native_windows_approval_required": false,
        "appcontainer_available": cfg!(windows) && on_path("icacls"),
        "sandbox_launcher_available": crate::sandbox::available(),
        "credential_store": config.setting("credential_store").as_str().unwrap_or("file"),
        "keyring_available": false,
        "curl_available": on_path("curl"),
    }))
}

pub fn render(report: &Value, mut output: impl Write) -> io::Result<()> {
    writeln!(output, "eirene diagnostics")?;
    for (label, key) in [
        ("Rust port", "rust_port"),
        ("Platform", "platform"),
        ("Data", "data_home"),
    ] {
        writeln!(output, "  {label}: {}", display(&report[key]))?;
    }
    writeln!(
        output,
        "  Config schema: {} (expected {})",
        report["config_version"], report["expected_config_version"]
    )?;
    let provider = report["active_provider"].as_str().unwrap_or_default();
    writeln!(
        output,
        "  Provider: {}",
        if provider.is_empty() {
            "not configured".to_owned()
        } else {
            display(&report["active_provider"])
        }
    )?;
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
    for (key, message) in [
        ("data_home_writable", "data directory is not writable"),
        ("active_provider_known", "active provider is unknown"),
        (
            "active_provider_supported",
            "active provider is unavailable in the Rust port",
        ),
        ("curl_available", "curl is required for Ollama requests"),
    ] {
        if report[key] == false {
            writeln!(output, "  WARNING: {message}")?;
        }
    }
    writeln!(
        output,
        "  Result: {}",
        if report["ok"] == true {
            "ready"
        } else {
            "problems found"
        }
    )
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
    let candidate = if path.exists() {
        path
    } else {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    };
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
    path.metadata()
        .is_ok_and(|meta| !meta.permissions().readonly())
}

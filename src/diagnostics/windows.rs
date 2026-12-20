use super::*;

pub(super) fn platform_checks(
    checks: &mut Checks,
    report: &mut Value,
    workspace: &Path,
    config: &Config,
    valid: bool,
    live: bool,
) {
    let runner = crate::sandbox::powershell_path().is_ok_and(|path| path.is_file());
    report["command_runner"] = json!({"program":"powershell.exe","available":runner});
    checks.require(
        "Command runner",
        runner,
        "Windows PowerShell found. Host commands require approval.",
        "Check SystemRoot and Windows PowerShell installation.",
    );
    let ready = crate::sandbox::probe(workspace, false, false).is_ok();
    report["sandbox_ready"] = json!(ready);
    checks.require(
        "Sandbox",
        ready,
        "Workspace file tools passed. Host commands have no process isolation.",
        "Workspace file tool probe failed. Check directory access.",
    );

    let home = Path::new(report["data_home"].as_str().unwrap_or_default()).to_path_buf();
    let tls = home.join("tls");
    match fs::symlink_metadata(tls) {
        Ok(meta) => {
            use std::os::windows::fs::MetadataExt;
            checks.require(
                "Remote control TLS",
                meta.is_dir() && meta.file_attributes() & 0x400 == 0,
                "Local TLS directory found",
                "Invalid TLS directory or reparse point",
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => checks.add(
            "Remote control TLS",
            "info",
            "No local TLS directory detected.",
        ),
        Err(_) => checks.add(
            "Remote control TLS",
            "error",
            "Cannot inspect TLS directory.",
        ),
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

    let backend = crate::routines::scheduler::Backend::detect();
    let found = backend.available().is_ok();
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

    super::extensions::check(checks, report, workspace, config, valid, live, &home);
}
use windows_sys::Win32::System::Console::{
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
    SetConsoleMode,
};

pub(super) struct ConsoleMode(u32);

pub(super) fn enable_color() -> Option<ConsoleMode> {
    let mut mode = 0;
    // SAFETY: stdout is a borrowed process handle and mode is a valid output buffer.
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if GetConsoleMode(handle, &mut mode) == 0
            || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) == 0
        {
            return None;
        }
    }
    Some(ConsoleMode(mode))
}

impl Drop for ConsoleMode {
    fn drop(&mut self) {
        // SAFETY: restore the mode obtained from the same standard output handle.
        unsafe {
            SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), self.0);
        }
    }
}

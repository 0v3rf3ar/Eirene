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
        "Windows PowerShell found.",
        "Check SystemRoot and Windows PowerShell installation.",
    );
    let ready = crate::sandbox::probe(workspace, false, false).is_ok();
    if ready {
        report["execution_isolation"] = json!("AppContainer");
    }
    report["appcontainer_available"] = json!(ready);
    report["sandbox_launcher_available"] = json!(ready);
    let native = !config.isolate_network();
    report["native_windows_approval_required"] = json!(config.strict());
    report["writable_command_backend"] = if native {
        json!({"profile":"Developer","backend":"Native","workspace":"Direct","process_management":"Windows Job Object","filesystem_isolation":"None (application checks only)","network_isolation":"None","credential_filtering":true,"workspace_size_limit":null})
    } else {
        json!({"profile":"Strict","backend":"AppContainer","workspace":"Snapshot","workspace_size_limit":1073741824})
    };
    report["scheduler_tools"] = json!({});
    report["sandbox_ready"] = json!(ready);
    checks.require(
        "Sandbox",
        ready,
        "Windows AppContainer and workspace file tools passed.",
        "Check AppContainer support and directory access with /sandbox.",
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

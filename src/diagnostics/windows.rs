use super::*;

pub(super) fn platform_checks(
    checks: &mut Checks,
    report: &mut Value,
    workspace: &Path,
    _config: &Config,
    _valid: bool,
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
    for name in [
        "Scheduled runner",
        "MCP",
        "Plugins",
        "Skills",
        "Remote control TLS",
        "Web search",
    ] {
        checks.add(
            name,
            if live && name == "MCP" {
                "error"
            } else {
                "skipped"
            },
            "Unavailable in this native Windows build.",
        );
    }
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

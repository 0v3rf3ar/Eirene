use super::*;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Component,
};
use windows_sys::Win32::{Storage::FileSystem::*, System::JobObjects::*};

const LIMIT: usize = 256 * 1024;

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Protected or unsupported Windows workspace path",
    )
}

// Keep directories open without write/delete sharing while walking the path.
// Never follow a junction, short-name alias or final symlink.
fn open(path: &Path, directory: bool, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(write)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT
                | if directory {
                    FILE_FLAG_BACKUP_SEMANTICS
                } else {
                    0
                },
        );
    let file = match options.open(path) {
        Err(e) if write && e.kind() == io::ErrorKind::NotFound => {
            options.create_new(true).open(path)?
        }
        result => result?,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns a live handle and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
        || path.canonicalize()? != path
    {
        return Err(denied());
    }
    Ok(file)
}

fn validate(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains([':', '~', '\0'])
        || WORKSPACE_METADATA
            .iter()
            .chain(&[".ssh"])
            .any(|n| n.eq_ignore_ascii_case(name))
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn files(root: &Path, tool: &str, args: &serde_json::Value) -> io::Result<String> {
    let list = tool == "list_directory";
    let write = tool == "write_file";
    let content = if write {
        args["content"]
            .as_str()
            .filter(|s| s.len() <= LIMIT)
            .ok_or_else(|| io::Error::other("Expected content up to 256 KiB"))?
    } else {
        ""
    };
    let relative = args["path"].as_str().ok_or_else(denied)?;
    let mut path = root.canonicalize()?;
    if path.parent().is_none()
        || !matches!(path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(denied());
    }
    // A first-run /sandbox probe may precede the creation of EIRENE_HOME.
    let data = std::path::absolute(crate::sessions::data_dir()?)?;
    let mut existing = data.as_path();
    while !existing.try_exists()? {
        existing = existing.parent().ok_or_else(denied)?;
    }
    let data = existing
        .canonicalize()?
        .join(data.strip_prefix(existing).map_err(|_| denied())?);
    let mut protected = vec![data];
    let home = user_home().ok_or_else(denied)?;
    for item in SENSITIVE_HOME {
        let entry = home.join(item);
        if let Ok(actual) = entry.canonicalize() {
            protected.push(actual);
        }
        protected.push(entry);
    }
    let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_uppercase());
    let protected: Vec<_> = protected.iter().map(|d| fold(d)).collect();
    let check = |p: &Path| {
        let folded = fold(p);
        if protected.iter().any(|d| folded.starts_with(d)) {
            Err(denied())
        } else {
            Ok(())
        }
    };
    check(&path)?;
    let mut locks = vec![open(&path, true, false)?];
    let mut parts = Path::new(relative).components().peekable();
    let mut file = None;
    while let Some(part) = parts.next() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(name) = part else {
            return Err(denied());
        };
        validate(name.to_str().ok_or_else(denied)?)?;
        path.push(name);
        check(&path)?;
        if parts.peek().is_some() || list {
            locks.push(open(&path, true, false)?);
        } else {
            file = Some(open(&path, false, write)?);
        }
    }
    if list {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)?.take(1000) {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if validate(&name).is_ok() && check(&entry.path()).is_ok() {
                entries.push(name);
            }
        }
        entries.sort();
        return Ok(serde_json::json!(entries).to_string());
    }
    let mut file = file.ok_or_else(denied)?;
    if file.metadata()?.len() > LIMIT as u64 {
        return Err(io::Error::other("File exceeds 256 KiB"));
    }
    if write {
        file.write_all(content.as_bytes())?;
        file.set_len(content.len() as u64)?;
        return Ok(format!("Wrote {} bytes", content.len()));
    }
    let mut text = String::new();
    file.take(LIMIT as u64).read_to_string(&mut text)?;
    Ok(text)
}

pub(super) fn job(process: &std::process::Child) -> io::Result<OwnedHandle> {
    // SAFETY: unnamed, non-inheritable job. OwnedHandle closes it on every exit.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, process.as_raw_handle()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn workspace_boundaries() -> io::Result<()> {
        let root = env::temp_dir().join(format!("eirene test {}", uuid::Uuid::new_v4()));
        fs::create_dir_all(crate::sessions::data_dir()?)?;
        fs::create_dir_all(root.join("src"))?;
        let file = json!({"path":"src/سلام.txt","content":"hello"});
        files(&root, "write_file", &file)?;
        assert_eq!(files(&root, "read_file", &file)?, "hello");
        files(
            &root,
            "write_file",
            &json!({"path":"src/سلام.txt","content":"ok"}),
        )?;
        assert_eq!(files(&root, "read_file", &file)?, "ok");
        assert!(probe(&root, true, false)?.contains("workspace-write"));
        let junction = root.join("redirect");
        let status = Command::new("cmd.exe")
            .current_dir(&root)
            .args(["/d", "/c", "mklink", "/J", "redirect", "src"])
            .status()?;
        assert!(status.success());
        assert!(files(&root, "read_file", &json!({"path":"redirect/سلام.txt"})).is_err());
        fs::remove_dir(junction)?;
        fs::hard_link(root.join("src/سلام.txt"), root.join("alias"))?;
        for path in [
            "../escape",
            r"C:\file",
            r"\\server\share",
            "alias",
            "src/سلام.txt:ads",
            ".GiT/config",
            ".ssh/key",
            "name.",
        ] {
            let args = json!({"path":path,"content":"blocked"});
            assert!(files(&root, "write_file", &args).is_err(), "{path}");
        }
        assert_eq!(fs::read_to_string(root.join("alias"))?, "ok");
        fs::remove_dir_all(root)
    }

    #[test]
    fn permissions() {
        let mut ui = crate::turn::ToolUi {
            mode: "plan",
            artifacts: false,
            meter: None,
            options: Default::default(),
            full_access: true,
            files: &[],
            ask: None,
            approve: None,
            activity: &|_| {},
        };
        assert_eq!(windows_specs(&ui).len(), 2);
        ui.mode = "auto";
        ui.options.sandbox_read_only = true;
        assert_eq!(windows_specs(&ui).len(), 2);
        ui.options.sandbox_read_only = false;
        ui.full_access = false;
        assert!(
            !windows_specs(&ui)
                .iter()
                .any(|s| s["name"] == "run_command")
        );
        ui.options.groups = Some(vec!["commands".into()]);
        assert!(windows_specs(&ui).is_empty());
    }

    #[test]
    fn foreground_powershell() -> io::Result<()> {
        let run = |script, timeout| {
            let mut command = Command::new(powershell_path()?);
            powershell(&mut command, script)?;
            capture_windows(command, timeout, None)
        };
        let (output, status) = run(
            "Write-Output 'سلام'; cmd.exe /c exit 7",
            Duration::from_secs(30),
        )?;
        assert!(output.contains("سلام"), "{output}");
        assert_eq!(status.code(), Some(7));
        assert_eq!(
            run("Start-Sleep 30", Duration::from_secs(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        Ok(())
    }
}

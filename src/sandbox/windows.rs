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

pub(crate) mod container;
const LIMIT: usize = 256 * 1024;

pub(crate) mod native;

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Protected or unsupported Windows workspace path",
    )
}

// Pin directories against rename and deletion. Windows opens the destination
// directory for writing when atomically renaming a staged file into it.
// Regular files remain protected against concurrent writes and deletion.
// Never follow a junction, short-name alias or final symlink.
pub(crate) fn open(path: &Path, directory: bool, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(write)
        .share_mode(if directory {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ
        })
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

pub(crate) fn validate(name: &str) -> io::Result<()> {
    // DOS devices remain reserved with an extension or spaces before the dot.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
        || stem.split_at_checked(3).is_some_and(|(prefix, suffix)| {
            (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
                && matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
        });
    if name.is_empty()
        || device
        || name.ends_with([' ', '.'])
        || name.contains([':', '~', '\\', '/', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(|ch| ch < ' ')
        || WORKSPACE_METADATA
            .iter()
            .chain(&[
                ".ssh",
                ".gnupg",
                ".azure",
                ".git-credentials",
                ".netrc",
                "id_rsa",
                "id_ed25519",
            ])
            .any(|n| n.eq_ignore_ascii_case(name))
        || [".pem", ".pfx", ".key"]
            .iter()
            .any(|suffix| name.to_ascii_lowercase().ends_with(suffix))
    {
        return Err(denied());
    }
    Ok(())
}

fn check_protected(path: &Path, protected: &[PathBuf]) -> io::Result<()> {
    let folded = PathBuf::from(path.to_string_lossy().to_uppercase());
    if protected.iter().any(|d| folded.starts_with(d)) {
        return Err(denied());
    }
    Ok(())
}
pub(crate) fn external_paths(root: &Path, cwd: &Path, words: &[String]) -> io::Result<bool> {
    Ok(path_scope(root, cwd, words)?.0)
}

// Include canonical external targets in approvals, not just their spellings.
pub(crate) fn path_scope(
    root: &Path,
    cwd: &Path,
    words: &[String],
) -> io::Result<(bool, Vec<PathBuf>)> {
    let mut targets = Vec::new();
    let protected = protected_paths(root)?;
    let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_uppercase());
    let workspace = fold(&root.canonicalize()?);
    let mut external = !fold(cwd).starts_with(&workspace);
    for word in words {
        let value = word
            .split_once('=')
            .filter(|(k, _)| !k.contains(['/', '\\', ':']))
            .map_or(word.as_str(), |(_, v)| v);
        let normalized = value.replace('/', "\\");
        let lower = normalized.to_lowercase();
        if lower.split('\\').any(|p| {
            matches!(
                p,
                ".ssh"
                    | ".aws"
                    | ".azure"
                    | ".gnupg"
                    | ".netrc"
                    | ".npmrc"
                    | "id_rsa"
                    | "id_ed25519"
                    | ".git-credentials"
            ) || p.ends_with(".pem")
                || p.ends_with(".pfx")
                || p.ends_with(".key")
        }) {
            return Err(denied());
        }
        let literal = normalized.strip_prefix(r"\\?\").unwrap_or(&normalized);
        if literal.starts_with(r"\\")
            || literal.to_uppercase().starts_with(r"UNC\")
            || literal.starts_with('~')
        {
            // Never contact a remote server just to obtain approval.
            external = true;
            continue;
        }
        let path = Path::new(literal);
        if !path.is_absolute() && (path.has_root() || literal.contains(':')) {
            external = true;
        }
        let joined = cwd.join(path);
        if let Some(resolved) = joined.ancestors().find_map(|p| p.canonicalize().ok()) {
            check_protected(&resolved, &protected)?;
            if !fold(&resolved).starts_with(&workspace) {
                external = true;
                targets.push(resolved);
            }
        } else {
            external = true;
        }
    }
    Ok((external, targets))
}
fn protected_paths(root: &Path) -> io::Result<Vec<PathBuf>> {
    let path = root.canonicalize()?;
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
    check_protected(&path, &protected)?;
    Ok(protected)
}
pub(crate) fn validate_path(workspace: &Path, path: &Path) -> io::Result<()> {
    let protected = protected_paths(workspace)?;
    let mut current = workspace.to_owned();
    for component in path
        .strip_prefix(workspace)
        .map_err(|_| denied())?
        .components()
    {
        let Component::Normal(name) = component else {
            return Err(denied());
        };
        validate(name.to_str().ok_or_else(denied)?)?;
        current.push(name);
        check_protected(&current, &protected)?;
        use std::os::windows::fs::MetadataExt;
        match fs::symlink_metadata(&current) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return Err(denied());
            }
            Ok(m) if m.is_file() => {
                open(&current, false, false)?;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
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
    let protected = protected_paths(&path)?;
    let check = |p: &Path| check_protected(p, &protected);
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

pub(crate) fn job(process: &std::process::Child) -> io::Result<OwnedHandle> {
    job_handle(process.as_raw_handle())
}
fn job_handle(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<OwnedHandle> {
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
            || AssignProcessToJobObject(raw, process) == 0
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
    fn component_validation_rejects_devices_and_aliases() {
        for name in [
            "Con",
            "PRN.txt",
            "aux .rs",
            "NuL",
            "CONin$",
            "CONOUT$.log",
            "COM1",
            "lpt9.rs",
            "LPT²",
            "com³.md",
            "data:stream",
            "short~1",
            "x/y",
            "x\\y",
            "a\nb",
            "trailing.",
            "trailing ",
            ".SeCreT\\..",
        ] {
            assert!(validate(name).is_err(), "{name:?}");
        }
        for name in [
            "compile.rs",
            "console",
            "COM10",
            "lpt1-test",
            ".config",
            "سلام.txt",
        ] {
            assert!(validate(name).is_ok(), "{name:?}");
        }
    }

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
    fn native_paths_resolve_aliases_and_protected_entries() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("project λ");
        let other = tmp.path().join("outside");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let root = root.canonicalize()?;
        let check = |word: &str| external_paths(&root, &root, &[word.to_owned()]);
        assert!(!check("local file.txt")?);
        assert!(!check(&root.join("new").to_string_lossy())?);
        assert!(check(r"..\outside\new")?);
        assert!(check(r"\\host\share\unicode λ")?);
        assert!(check(r"\\?\UNC\host\share\file")?);
        assert!(check(r".SsH\id_rsa").is_err());
        assert!(
            Command::new("cmd.exe")
                .current_dir(&root)
                .args(["/d", "/c", "mklink", "/J", "link", r"..\outside"])
                .status()?
                .success()
        );
        assert!(check("link/new file")?);
        assert!(validate_path(&root, &root.join("link")).is_err());
        Ok(())
    }

    #[test]
    fn permissions() {
        let cwd = env::current_dir().unwrap();
        for writable in [false, true] {
            assert_eq!(
                unix_shell(&cwd, &cwd, "exit 0", writable, true, false)
                    .unwrap()
                    .get_program(),
                env::current_exe().unwrap()
            );
        }
        assert!(unix_shell(&cwd, &cwd, "exit 0", true, true, true).is_ok());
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

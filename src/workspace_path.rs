use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub fn resolve(workspace: &Path, input: &str, for_write: bool) -> io::Result<PathBuf> {
    let resolved = resolve_tool(workspace, input, for_write, false)?;
    if resolved == workspace || (!for_write && !resolved.is_file()) {
        return Err(io::Error::other("expected a regular file in the workspace"));
    }
    Ok(resolved)
}

/// Read-only tools may reach outside the workspace, mirroring the shell
/// sandbox's read-only root. Protected credentials and eirene data remain
/// denied through the read policy. Writes never leave the workspace.
pub fn resolve_read(workspace: &Path, input: &str, full: bool) -> io::Result<PathBuf> {
    let candidate = candidate(workspace, input)?;
    #[cfg(windows)]
    if !full {
        crate::sandbox::windows::validate_path(workspace, &candidate)?;
    }
    let resolved = candidate
        .canonicalize()
        .map_err(|err| io::Error::new(err.kind(), format!("{input}: {err}")))?;
    if !full {
        if !resolved.starts_with(workspace) && crate::config::Config::load()?.strict() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Strict profile limits file reads to the workspace",
            ));
        }
        let policy = crate::sandbox::ReadPolicy::new(workspace);
        policy.check(&candidate)?;
        policy.check(&resolved)?;
    }
    Ok(resolved)
}

/// All native file tools use the same path expansion and symlink policy.
/// The workspace is canonicalized once by the caller when a turn starts.
pub fn resolve_tool(
    workspace: &Path,
    input: &str,
    for_write: bool,
    full: bool,
) -> io::Result<PathBuf> {
    let candidate = candidate(workspace, input)?;
    #[cfg(windows)]
    if !full {
        crate::sandbox::windows::validate_path(workspace, &candidate)?;
    }
    let resolved = if for_write {
        resolve_write_path(&candidate)
    } else {
        candidate.canonicalize()
    }
    .map_err(|err| io::Error::new(err.kind(), format!("{input}: {err}")))?;
    if !full && !resolved.starts_with(workspace) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{input} resolves outside workspace {}", workspace.display()),
        ));
    }
    if for_write && (resolved == workspace || resolved.file_name().is_none()) {
        return Err(io::Error::other("a file path is required for writing"));
    }
    if !full {
        if for_write {
            if candidate != resolved {
                crate::sandbox::check_write(workspace, &candidate)?;
            }
            crate::sandbox::check_write(workspace, &resolved)?;
        } else {
            let policy = crate::sandbox::ReadPolicy::new(workspace);
            policy.check(&candidate)?;
            policy.check(&resolved)?;
        }
    }
    Ok(resolved)
}

pub(crate) fn candidate(workspace: &Path, input: &str) -> io::Result<PathBuf> {
    let name = unquote(input.trim())?;
    if name.is_empty() {
        return Err(io::Error::other("expected a workspace file path"));
    }
    Ok(workspace.join(crate::sessions::expand_home(PathBuf::from(name))?))
}

fn unquote(path: &str) -> io::Result<&str> {
    match path.as_bytes().first() {
        Some(b'\'' | b'"')
            if path.len() >= 2 && path.as_bytes().last() == path.as_bytes().first() =>
        {
            Ok(&path[1..path.len() - 1])
        }
        Some(b'\'' | b'"') => Err(io::Error::other("unterminated quoted file path")),
        _ => Ok(path),
    }
}

fn resolve_write_path(path: &Path) -> io::Result<PathBuf> {
    let mut current = path;
    let mut missing = Vec::new();
    loop {
        match current.canonicalize() {
            Ok(mut resolved) => {
                for name in missing.into_iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if fs::symlink_metadata(current).is_ok() {
                    return Err(error);
                }
                let name = current.file_name().ok_or(error)?;
                missing.push(name);
                current = current
                    .parent()
                    .ok_or_else(|| io::Error::other("no existing parent directory"))?;
            }
            Err(error) => return Err(error),
        }
    }
}

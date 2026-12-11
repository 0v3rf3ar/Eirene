use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub fn resolve(workspace: &Path, input: &str, for_write: bool) -> io::Result<PathBuf> {
    let input = input.trim();
    if input.is_empty() {
        return Err(io::Error::other("expected a workspace file path"));
    }
    let name = unquote(input)?;
    let candidate = workspace.join(crate::sessions::expand_home(PathBuf::from(name))?);
    let resolved = if for_write {
        resolve_write_path(&candidate)?
    } else {
        candidate.canonicalize()?
    };
    if resolved == workspace || !resolved.starts_with(workspace) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "path is outside the workspace or names its root",
        ));
    }
    if !for_write && !resolved.is_file() {
        return Err(io::Error::other("import path must name a regular file"));
    }
    Ok(resolved)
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

use super::{File, Path, error, io};
use crate::sandbox::windows::{open, validate};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::windows::{ffi::OsStringExt, fs::MetadataExt, io::AsRawHandle},
    path::{Component, PathBuf},
};
pub(super) const MAX_EDIT_BYTES: usize = 4 * 1024 * 1024;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileType {
    RegularFile,
    Directory,
}

fn path(file: &File) -> io::Result<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 32768];
    let n = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..n]).into())
}
fn child(dir: &File, name: &OsStr) -> io::Result<PathBuf> {
    if Path::new(name).file_name() != Some(name) {
        return Err(error("Expected one filename"));
    }
    validate(name.to_str().ok_or_else(|| error("Invalid filename"))?)?;
    Ok(path(dir)?.join(name))
}
fn walk(root: &Path, target: &Path, create: bool) -> io::Result<File> {
    crate::sandbox::windows::validate_path(root, target)?;
    let mut guards = vec![open(root, true, false)?];
    let mut current = root.to_owned();
    for part in target
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .components()
    {
        let Component::Normal(name) = part else {
            return Err(error("Invalid workspace path"));
        };
        validate(name.to_str().ok_or_else(|| error("Invalid path"))?)?;
        current.push(name);
        if create && !current.try_exists()? {
            fs::create_dir(&current)?;
        }
        guards.push(open(
            &current,
            current != target || create || current.is_dir(),
            false,
        )?);
    }
    Ok(guards.pop().unwrap())
}
pub(crate) fn open_workspace_path(workspace: &Path, target: &Path) -> io::Result<File> {
    walk(workspace, target, false)
}
pub(super) fn open_path(workspace: &Path, target: &Path, full: bool) -> io::Result<File> {
    if full {
        open(target, target.is_dir(), false)
    } else {
        open_workspace_path(workspace, target)
    }
}
pub(super) fn parent(
    workspace: &Path,
    target: &Path,
    full: bool,
    create: bool,
) -> io::Result<File> {
    let dir = target
        .parent()
        .ok_or_else(|| error("Expected a file path"))?;
    if full {
        if create {
            fs::create_dir_all(dir)?
        }
        open(dir, true, false)
    } else {
        walk(workspace, dir, create)
    }
}
pub(super) fn entries(
    dir: &File,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Vec<(OsString, FileType)>> {
    let mut rows = vec![];
    for item in fs::read_dir(path(dir)?)? {
        check()?;
        let item = item?;
        if child(dir, &item.file_name()).is_err() {
            continue;
        }
        let meta = item.metadata()?;
        if meta.file_attributes() & 0x400 != 0 {
            continue;
        }
        rows.push((
            item.file_name(),
            if meta.is_dir() {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
        ));
    }
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(rows)
}
pub(super) fn open_child(dir: &File, name: &OsStr) -> io::Result<File> {
    let p = child(dir, name)?;
    open(&p, p.is_dir(), false)
}
pub(crate) fn read_at(dir: &File, name: &OsStr, limit: usize) -> io::Result<Vec<u8>> {
    let file = open(&child(dir, name)?, false, false)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(error("File exceeds size limit"));
    }
    Ok(bytes)
}
pub(crate) fn write_at(dir: &File, name: &OsStr, contents: &[u8]) -> io::Result<()> {
    commit(dir, name, contents, None)
}
pub(super) fn commit(
    dir: &File,
    name: &OsStr,
    contents: &[u8],
    expected: Option<&[u8]>,
) -> io::Result<()> {
    if contents.len() > MAX_EDIT_BYTES {
        return Err(error("file content exceeds the 4 MiB edit limit"));
    }
    let target = child(dir, name)?;
    crate::storage::replace(&target, contents, || {
        // Check the pinned parent again before publishing the staged file.
        if child(dir, name)? != target || dir.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(error("Destination directory changed during editing"));
        }
        if let Some(expected) = expected {
            if read_at(dir, name, MAX_EDIT_BYTES)? != expected {
                return Err(error("File changed during editing"));
            }
        } else if target.try_exists()? {
            open(&target, false, false)?;
        }
        Ok(())
    })
}
pub(crate) fn remove_at(dir: &File, name: &OsStr) -> io::Result<()> {
    let target = child(dir, name)?;
    open(&target, false, false)?;
    fs::remove_file(target)
}

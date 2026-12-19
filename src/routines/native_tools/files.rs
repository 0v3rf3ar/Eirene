//! Descriptor-relative access for native tools and the recovery journal.
//! Resolve an intentional in-workspace symlink once, then refuse all symlinks
//! while walking the canonical target. A concurrent replacement cannot redirect
//! individual opens, directory listings or atomic commits to its new target.
use super::{File, Path, error, io};
use rustix::fs::{
    self, AtFlags, Dir, FileType, Mode, OFlags, fchmod, mkdirat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use std::{
    ffi::{OsStr, OsString},
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::Component,
};

pub(super) const MAX_EDIT_BYTES: usize = 4 * 1024 * 1024;

fn read_flags() -> OFlags {
    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK
}

pub(crate) fn open_workspace_path(workspace: &Path, path: &Path) -> io::Result<File> {
    walk(workspace, path, false)
}

pub(super) fn open_path(workspace: &Path, path: &Path, full: bool) -> io::Result<File> {
    if full {
        Ok(File::from(fs::open(path, read_flags(), Mode::empty())?))
    } else if path.starts_with(workspace) {
        open_workspace_path(workspace, path)
    } else {
        // Reads outside the workspace walk from the filesystem root so every
        // component is opened descriptor-relative and no symlink is followed,
        // mirroring the sandbox's read-only root.
        walk(Path::new("/"), path, false)
    }
}

pub(super) fn parent(workspace: &Path, path: &Path, full: bool, create: bool) -> io::Result<File> {
    let dir = path.parent().ok_or_else(|| error("Expected a file path"))?;
    if full {
        if create {
            std::fs::create_dir_all(dir)?;
        }
        Ok(File::from(fs::open(
            dir,
            read_flags() | OFlags::DIRECTORY,
            Mode::empty(),
        )?))
    } else if create {
        walk(workspace, dir, true)
    } else {
        open_workspace_path(workspace, dir)
    }
}

fn walk(root: &Path, path: &Path, mkdir: bool) -> io::Result<File> {
    let relative = path.strip_prefix(root).map_err(io::Error::other)?;
    let dir_flags = read_flags() | OFlags::DIRECTORY;
    let mut dir = fs::open(root, dir_flags, Mode::empty())?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(error("Workspace path is not canonical"));
        };
        let flags = if mkdir || parts.peek().is_some() {
            dir_flags
        } else {
            read_flags()
        };
        dir = match openat(&dir, name, flags, Mode::empty()) {
            Err(Errno::NOENT) if mkdir => {
                match mkdirat(&dir, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(err) => return Err(err.into()),
                }
                openat(&dir, name, dir_flags, Mode::empty())?
            }
            result => result?,
        };
    }
    Ok(File::from(dir))
}

pub(super) fn entries(
    dir: &File,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Vec<(OsString, FileType)>> {
    let mut entries = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if entries.len().is_multiple_of(256) {
            check()?;
        }
        let kind = match entry.file_type() {
            FileType::Unknown => match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(metadata) => FileType::from_raw_mode(metadata.st_mode),
                Err(Errno::NOENT) => continue,
                Err(err) => return Err(err.into()),
            },
            kind => kind,
        };
        entries.push((OsStr::from_bytes(name.to_bytes()).to_owned(), kind));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn check_name(name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(error("Expected a single filename"));
    }
    Ok(())
}

pub(crate) fn read_at(dir: &File, name: &OsStr, limit: usize) -> io::Result<Vec<u8>> {
    let file = open_child(dir, name)?;
    if !file.metadata()?.is_file() {
        return Err(error("expected a regular file"));
    }
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(error("file is too large to edit in one operation"));
    }
    Ok(bytes)
}

pub(super) fn open_child(dir: &File, name: &OsStr) -> io::Result<File> {
    check_name(name)?;
    Ok(File::from(openat(dir, name, read_flags(), Mode::empty())?))
}

pub(crate) fn write_at(dir: &File, name: &OsStr, contents: &[u8]) -> io::Result<()> {
    commit(dir, name, contents, None)
}

/// Stage a private file and recheck the expected source before atomic rename.
/// Preserve regular permission bits but never carry setuid/setgid onto new code.
pub(super) fn commit(
    dir: &File,
    name: &OsStr,
    contents: &[u8],
    expected: Option<&[u8]>,
) -> io::Result<()> {
    check_name(name)?;
    if contents.len() > MAX_EDIT_BYTES {
        return Err(error("file content exceeds the 4 MiB edit limit"));
    }
    let mode = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => {
            Mode::from_raw_mode(stat.st_mode & 0o777)
        }
        Ok(_) => return Err(error("destination must be a regular file")),
        Err(Errno::NOENT) => Mode::RUSR | Mode::WUSR,
        Err(err) => return Err(err.into()),
    };
    let temp = format!(".eirene-edit-{}", uuid::Uuid::new_v4());
    let mut file = File::from(openat(
        dir,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let result = (|| {
        file.write_all(contents)?;
        fchmod(&file, mode)?;
        file.sync_all()?;
        if let Some(expected) = expected
            && read_at(dir, name, MAX_EDIT_BYTES)? != expected
        {
            return Err(error(
                "The file changed during editing. Read the affected range and retry using its current text.",
            ));
        }
        renameat(dir, temp.as_str(), dir, name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
    }
    result
}

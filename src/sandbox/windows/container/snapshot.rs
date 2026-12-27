use super::*;
use std::{
    hash::{BuildHasher, RandomState},
    os::windows::fs::MetadataExt,
};
// None records a directory, including empty directories.
type Index = BTreeMap<PathBuf, Option<u64>>;
const LIMIT_BYTES: u64 = 1024 * 1024 * 1024;
fn staging_limit() -> io::Error {
    io::Error::other(
        "Windows sandbox snapshot exceeds 1 GiB. Use native read, glob, grep or enabled edit tools, or reduce the workspace size.",
    )
}
type Grant = (PathBuf, PathBuf, Index, Vec<PathBuf>);
pub(super) struct Snapshot {
    pub root: PathBuf,
    mappings: Vec<(PathBuf, PathBuf)>,
    writable: Vec<Grant>,
    hash: RandomState,
    remaining: u64,
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Snapshot {
    pub fn new() -> io::Result<Self> {
        // Short 8.3 aliases require ancestor enumeration that AppContainer denies.
        let temp = env::temp_dir().canonicalize()?;
        let root = Path::new(
            temp.to_str()
                .ok_or_else(denied)?
                .trim_start_matches(r"\\?\"),
        )
        .join(format!("eirene-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        Ok(Self {
            root,
            mappings: Vec::new(),
            writable: Vec::new(),
            hash: RandomState::new(),
            remaining: LIMIT_BYTES,
        })
    }
    fn scan(
        &mut self,
        src: &Path,
        dest: Option<&Path>,
        protected: &[PathBuf],
        index: &mut Index,
    ) -> io::Result<()> {
        let meta = fs::symlink_metadata(src)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(denied());
        }
        if meta.is_dir() {
            let _guard = checked_open(src, true)?;
            index.insert(dest.unwrap_or(src).to_owned(), None);
            if let Some(dir) = dest {
                fs::create_dir(dir)?;
            }
            for entry in fs::read_dir(src)? {
                let entry = entry?;
                let path = entry.path();
                if validate(entry.file_name().to_str().ok_or_else(denied)?).is_err()
                    || check_protected(&path, protected).is_err()
                    || entry.file_type()?.is_symlink()
                {
                    continue;
                }
                self.scan(
                    &path,
                    dest.map(|p| p.join(entry.file_name())).as_deref(),
                    protected,
                    index,
                )?;
            }
        } else {
            let file = checked_open(src, false)?;
            // Reject oversized artifacts before allocating or copying their contents.
            // Retain the bounded read and actual byte count in case the file grows.
            if file.metadata()?.len() > self.remaining {
                return Err(staging_limit());
            }
            let mut data = Vec::new();
            file.take(self.remaining + 1).read_to_end(&mut data)?;
            self.remaining = self
                .remaining
                .checked_sub(data.len() as u64)
                .ok_or_else(staging_limit)?;
            if let Some(to) = dest {
                fs::write(to, &data)?;
            }
            index.insert(
                dest.unwrap_or(src).to_owned(),
                Some(self.hash.hash_one(&data)),
            );
        }
        Ok(())
    }
    pub fn add(&mut self, profile: &Profile, src: &Path, write: bool) -> io::Result<()> {
        let src = src.canonicalize()?;
        let data = crate::sessions::data_dir()?.canonicalize().ok();
        let runtime = data.as_ref().is_some_and(|p| {
            src.starts_with(p.join("mcp-runtime")) && src != p.join("mcp-runtime")
        });
        let protected = if runtime {
            vec![]
        } else {
            protected_paths(&src)?
        };
        if src.components().any(|part| match part {
            Component::Normal(name) => [".ssh", ".aws", ".codex", ".git", ".agents"]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n)),
            _ => false,
        }) {
            return Err(denied());
        }
        let mut index = Index::new();
        let dest = if let Some((from, to)) =
            self.mappings.iter().find(|(from, _)| src.starts_with(from))
        {
            if !write || self.writable.iter().any(|(p, _, _, _)| src.starts_with(p)) {
                return Ok(());
            }
            validate_path(from, &src)?;
            let dest = to.join(src.strip_prefix(from).unwrap());
            self.scan(&dest, None, &[], &mut index)?;
            dest
        } else {
            if self.root.canonicalize()?.starts_with(&src) {
                return Err(denied());
            }
            let folder = self.root.join(self.mappings.len().to_string());
            fs::create_dir(&folder)?;
            let dest = folder.join(src.file_name().ok_or_else(denied)?);
            self.scan(&src, Some(&dest), &protected, &mut index)?;
            self.mappings.push((src.clone(), dest.clone()));
            dest
        };
        profile.grant(&dest, write)?;
        if write {
            self.writable.push((src, dest, index, protected));
        }
        Ok(())
    }
    pub fn map(&self, path: &Path) -> Option<PathBuf> {
        self.mappings.iter().find_map(|(from, to)| {
            path.strip_prefix(from).ok().map(|rest| {
                if rest.as_os_str().is_empty() {
                    to.clone()
                } else {
                    to.join(rest)
                }
            })
        })
    }
    pub fn rewrite(&self, s: &str) -> String {
        let mut result = s.to_string();
        for (src, dest) in &self.mappings {
            let src = src.to_string_lossy();
            let normal = src.trim_start_matches(r"\\?\");
            for variant in [src.as_ref(), normal, &normal.replace('\\', "/")] {
                result = result.replace(variant, &dest.to_string_lossy());
            }
        }
        result
    }
    // Never follow a child-created reparse point, overwrite a concurrent
    // host edit, or replay a change outside a writable grant.
    pub fn sync(&mut self) -> io::Result<()> {
        self.remaining = LIMIT_BYTES;
        for (root, stage, mut before, protected) in std::mem::take(&mut self.writable) {
            let mut after = Index::new();
            self.scan(&stage, None, &[], &mut after)?;
            // BTreeMap orders parents before children. Remove in reverse.
            for (file, hash) in after {
                let old = before.remove(&file);
                if old == Some(hash) {
                    continue;
                }
                let (path, _pins) = pin(&root, &stage, &file, &protected)?;
                if hash.is_none() {
                    if old.is_some() {
                        return Err(denied());
                    }
                    fs::create_dir(&path)?;
                    continue;
                }
                let mut bytes = Vec::new();
                checked_open(&file, false)?
                    .take(LIMIT_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if Some(self.hash.hash_one(&bytes)) != hash {
                    return Err(denied());
                }
                if let Some(expected) = old {
                    crate::storage::replace(&path, &bytes, || {
                        self.unchanged(&path, expected.ok_or_else(denied)?)
                    })?;
                } else {
                    let mut out = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&path)?;
                    out.write_all(&bytes)?;
                }
            }
            for (file, hash) in before.into_iter().rev() {
                let (path, _pins) = pin(&root, &stage, &file, &protected)?;
                if let Some(expected) = hash {
                    self.unchanged(&path, expected)?;
                    fs::remove_file(path)?;
                } else if path != root {
                    open(&path, true, false)?;
                    fs::remove_dir(path)?;
                }
            }
        }
        Ok(())
    }
    fn unchanged(&self, path: &Path, expected: u64) -> io::Result<()> {
        let mut bytes = Vec::new();
        open(path, false, false)?
            .take(LIMIT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if self.hash.hash_one(&bytes) != expected {
            return Err(io::Error::other("Concurrent workspace edit"));
        }
        Ok(())
    }
}

// Use the original name with OPEN_REPARSE_POINT. Canonicalizing a child
// before opening it could follow a junction substituted since enumeration.
fn checked_open(path: &Path, dir: bool) -> io::Result<File> {
    let s = path.to_str().ok_or_else(denied)?;
    if s.starts_with(r"\\?\") {
        open(path, dir, false)
    } else {
        open(Path::new(&format!(r"\\?\{s}")), dir, false)
    }
}

fn pin(
    root: &Path,
    stage: &Path,
    file: &Path,
    protected: &[PathBuf],
) -> io::Result<(PathBuf, Vec<File>)> {
    let mut path = root.to_owned();
    let mut pins = Vec::new();
    for part in file.strip_prefix(stage).map_err(|_| denied())?.components() {
        pins.push(open(&path, true, false)?);
        validate(part.as_os_str().to_str().ok_or_else(denied)?)?;
        path.push(part);
        check_protected(&path, protected)?;
    }
    Ok((path, pins))
}

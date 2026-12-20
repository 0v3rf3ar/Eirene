use super::*;
use std::{
    hash::{BuildHasher, RandomState},
    os::windows::fs::MetadataExt,
};
type Index = BTreeMap<PathBuf, u64>;
pub(super) struct Snapshot {
    pub root: PathBuf,
    mappings: Vec<(PathBuf, PathBuf)>,
    writable: Vec<(PathBuf, PathBuf, Index)>,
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
            remaining: 1024 * 1024 * 1024,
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
            let _guard = open(&src.canonicalize()?, true, false)?;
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
            let file = open(&src.canonicalize()?, false, false)?;
            let mut data = Vec::new();
            file.take(self.remaining + 1).read_to_end(&mut data)?;
            self.remaining = self
                .remaining
                .checked_sub(data.len() as u64)
                .ok_or_else(|| io::Error::other("Windows sandbox snapshot exceeds 1 GiB"))?;
            if let Some(to) = dest {
                fs::write(to, &data)?;
            }
            index.insert(dest.unwrap_or(src).to_owned(), self.hash.hash_one(&data));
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
        if src.components().any(|c|matches!(c,Component::Normal(s) if s.eq_ignore_ascii_case(".ssh")||s.eq_ignore_ascii_case(".aws"))){return Err(denied())}
        let mut index = Index::new();
        let dest = if let Some((from, to)) =
            self.mappings.iter().find(|(from, _)| src.starts_with(from))
        {
            if !write || self.writable.iter().any(|(p, _, _)| src.starts_with(p)) {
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
            self.writable.push((src, dest, index));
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
        self.remaining = 1024 * 1024 * 1024;
        for (root, stage, mut before) in std::mem::take(&mut self.writable) {
            let mut after = Index::new();
            self.scan(&stage, None, &[], &mut after)?;
            for (file, hash) in after {
                let old = before.remove(&file);
                if old == Some(hash) {
                    continue;
                }
                let mut path = root.clone();
                let mut pins = Vec::new();
                for part in file
                    .strip_prefix(&stage)
                    .map_err(|_| denied())?
                    .components()
                {
                    if !path.exists() {
                        fs::create_dir(&path)?;
                    }
                    pins.push(open(&path, true, false)?);
                    validate(part.as_os_str().to_str().ok_or_else(denied)?)?;
                    path.push(part);
                }
                let mut out = if let Some(expected) = old {
                    if !path.try_exists()? {
                        return Err(denied());
                    }
                    let mut handle = open(&path, false, true)?;
                    let mut bytes = Vec::new();
                    handle.read_to_end(&mut bytes)?;
                    if self.hash.hash_one(&bytes) != expected {
                        return Err(io::Error::other("Concurrent workspace edit"));
                    }
                    use std::io::Seek;
                    handle.rewind()?;
                    handle.set_len(0)?;
                    handle
                } else {
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(&path)?
                };
                io::copy(&mut open(&file.canonicalize()?, false, false)?, &mut out)?;
            }
        }
        Ok(())
    }
}

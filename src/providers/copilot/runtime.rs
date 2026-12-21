use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

static FILES: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/copilot.rs"));

fn verified(path: &Path, expected: &str) -> io::Result<bool> {
    if !path.is_file() || path.is_symlink() {
        return Ok(false);
    }
    let mut file = fs::File::open(path)?;
    let mut digest = openssl::sha::Sha256::new();
    let mut buffer = [0; 32768];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest
        .finish()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        == expected)
}

pub(super) fn library() -> io::Result<PathBuf> {
    let dir = crate::sessions::data_dir()?
        .join("copilot-runtime")
        .join(env!("EIRENE_RUNTIME_ID"));
    fs::create_dir_all(&dir)?;
    install(&dir.canonicalize()?)
}

fn install(dir: &Path) -> io::Result<PathBuf> {
    let mut library = None;
    for &(name, hash, compressed) in FILES {
        let path = dir.join(name);
        if !verified(&path, hash)? {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            zstd::stream::copy_decode(compressed, tmp.as_file_mut())?;
            if !verified(tmp.path(), hash)? {
                return Err(io::Error::other("invalid embedded Copilot runtime"));
            }
            if let Err(error) = tmp.persist(&path)
                && !verified(&path, hash)?
            {
                return Err(error.error);
            }
        }
        if name.starts_with("libcopilot_runtime.") || name == "copilot_runtime.dll" {
            library = Some(path)
        }
    }
    library.ok_or_else(|| io::Error::other("missing Copilot runtime library"))
}

#[test]
fn reuses_and_repairs_cached_library() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = install(dir.path())?;
    let original = fs::metadata(&path)?;
    assert_eq!(install(dir.path())?, path);
    assert_eq!(fs::metadata(&path)?.modified()?, original.modified()?);
    fs::write(&path, b"broken")?;
    install(dir.path())?;
    assert_eq!(fs::metadata(path)?.len(), original.len());
    Ok(())
}

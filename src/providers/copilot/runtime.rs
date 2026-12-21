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
    #[cfg(feature = "external-copilot")]
    if FILES
        .iter()
        .any(|(name, hash, _)| !verified(&dir.join(name), hash).unwrap_or(false))
    {
        fetch_runtime(dir)?;
    }
    let mut library = None;
    for &(name, hash, compressed) in FILES {
        let path = dir.join(name);
        if compressed.is_empty() && !verified(&path, hash)? {
            return Err(io::Error::other(
                "missing or invalid external Copilot library",
            ));
        }
        if !compressed.is_empty() && !verified(&path, hash)? {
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

#[cfg(feature = "external-copilot")]
fn fetch_runtime(dir: &Path) -> io::Result<()> {
    let mut archive = tempfile::NamedTempFile::new_in(dir)?;
    if let Some(path) = std::env::var_os("EIRENE_COPILOT_ARCHIVE") {
        io::copy(&mut fs::File::open(path)?, &mut archive)?;
    } else {
        crate::update::download(
            env!("COPILOT_ARCHIVE_URL"),
            std::time::Duration::from_secs(300),
            512 * 1024 * 1024,
            &mut archive,
            &mut |_| {},
        )?;
    }
    if !verified(archive.path(), env!("COPILOT_ARCHIVE_HASH"))? {
        return Err(io::Error::other("invalid Copilot archive checksum"));
    }
    let reader = flate2::read::GzDecoder::new(archive.reopen()?);
    for entry in tar::Archive::new(reader).entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        if !entry.header().entry_type().is_file()
            || path.components().count() != 4
            || !path.starts_with("package/prebuilds")
        {
            continue;
        }
        let Some((name, hash, _)) = FILES.iter().find(|(name, _, _)| {
            let source =
                if name.starts_with("libcopilot_runtime.") || *name == "copilot_runtime.dll" {
                    "runtime.node"
                } else {
                    *name
                };
            path.ends_with(source)
        }) else {
            continue;
        };
        let dest = dir.join(name);
        if !verified(&dest, hash)? {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            io::copy(&mut entry, &mut tmp)?;
            if !verified(tmp.path(), hash)? {
                return Err(io::Error::other("invalid Copilot runtime file"));
            }
            if let Err(error) = tmp.persist(&dest)
                && !verified(&dest, hash)?
            {
                return Err(error.error);
            }
        }
    }
    Ok(())
}

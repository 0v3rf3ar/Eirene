use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    bundle_copilot().expect("could not bundle Copilot runtime");
    embed_skills().expect("could not bundle eirene skills");
    println!("cargo:rerun-if-changed=assets/icons/windows.rc");
    println!("cargo:rerun-if-changed=assets/icons/eirene.ico");
    println!("cargo:rerun-if-env-changed=RC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let destination =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("eirene.res");
    let compiler = env::var_os("RC").map(PathBuf::from).unwrap_or_else(|| {
        if cfg!(windows) {
            windows_sdk_compiler().unwrap_or_else(|| PathBuf::from("rc.exe"))
        } else {
            PathBuf::from("llvm-rc")
        }
    });
    let resource = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
    let status = Command::new(&compiler)
        .current_dir(resource)
        .arg("/nologo")
        .arg("/d")
        .arg(format!(
            "VERSION_NUM={},0",
            env!("CARGO_PKG_VERSION")
                .split(['-', '+'])
                .next()
                .unwrap()
                .replace('.', ",")
        ))
        .arg("/d")
        .arg(format!("VERSION_STR=\"{}\"", env!("CARGO_PKG_VERSION")))
        .arg("/fo")
        .arg(&destination)
        .arg("windows.rc")
        .status()
        .unwrap_or_else(|error| panic!("could not start {}: {error}", compiler.display()));
    assert!(status.success(), "could not compile eirene's Windows icon");
    println!("cargo:rustc-link-arg-bin=eirene={}", destination.display());
}

fn windows_sdk_compiler() -> Option<PathBuf> {
    let kits = PathBuf::from(env::var_os("ProgramFiles(x86)")?)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    std::fs::read_dir(kits)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(arch).join("rc.exe"))
        .filter(|candidate| candidate.is_file())
        .max()
}

fn embed_skills() -> io::Result<()> {
    fn files(dir: &Path, output: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if name == "__pycache__"
                || name == ".pytest_cache"
                || entry.path().extension().is_some_and(|ext| ext == "pyc")
            {
                continue;
            }
            if kind.is_dir() {
                files(&entry.path(), output)?;
            } else if kind.is_file() {
                output.push(entry.path());
            } else {
                return Err(io::Error::other(
                    "bundled skills must contain only regular files",
                ));
            }
        }
        Ok(())
    }
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets manifest dir"))
        .join("plugins/eirene-skills");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut paths = Vec::new();
    files(&root, &mut paths)?;
    paths.sort();
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let mut output = std::fs::File::create(output.join("bundled_skills.rs"))?;
    writeln!(output, "&[")?;
    for path in paths {
        let relative = path
            .strip_prefix(&root)
            .expect("bundle file is under bundle root");
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            path.metadata()?.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = path.extension().is_some_and(|ext| ext == "sh");
        writeln!(
            output,
            "({relative:?}, include_bytes!({path:?}), {executable}),"
        )?;
    }
    writeln!(output, "]")
}

fn bundle_copilot() -> io::Result<()> {
    use ring::digest::{SHA256, digest};
    use std::fs;
    use std::io::Read;
    println!("cargo:rerun-if-env-changed=EIRENE_COPILOT_ARCHIVE");
    println!("cargo:rerun-if-changed=assets/copilot-runtime.txt");
    let os = match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "macos" => "darwin",
        "windows" => "win32",
        "linux" if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") => "linuxmusl",
        "linux" => "linux",
        other => panic!("unsupported Copilot OS {other}"),
    };
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => panic!("unsupported Copilot architecture {other}"),
    };
    let platform = format!("{os}-{arch}");
    let lookup = |key: &str| {
        include_str!("assets/copilot-runtime.txt")
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(k, _)| *k == key)
            .unwrap()
            .1
    };
    let version = lookup("version");
    let expected = lookup(&format!("copilot-{platform}"));
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let filename = format!("github-copilot-{version}-{platform}.tgz");
    let path = if let Some(path) = env::var_os("EIRENE_COPILOT_ARCHIVE") {
        let path = PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        path
    } else {
        let path = out.join(&filename);
        if !path.exists() {
            let tmp = path.with_extension("part");
            let url = format!(
                "https://github.com/github/copilot-cli/releases/download/v{version}/{filename}"
            );
            let status = Command::new("curl")
                .args(["-fsSL", "--retry", "3", "-o"])
                .arg(&tmp)
                .arg(url)
                .status()?;
            assert!(status.success(), "failed to download {filename}");
            fs::rename(tmp, &path)?;
        }
        path
    };
    let bytes = fs::read(&path)?;
    let hash = |data: &[u8]| {
        digest(&SHA256, data)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    assert_eq!(
        hash(&bytes),
        expected,
        "invalid Copilot archive {}",
        path.display()
    );
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
    let mut manifest = String::from("&[\n");
    let mut found = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !entry.header().entry_type().is_file()
            || path.components().count() != 4
            || !path.starts_with("package/prebuilds")
        {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        let name = if name == "runtime.node" {
            assert!(!found);
            found = true;
            match os {
                "win32" => "copilot_runtime.dll",
                "darwin" => "libcopilot_runtime.dylib",
                _ => "libcopilot_runtime.so",
            }
        } else if name.ends_with(".dll") || name.ends_with(".dylib") || name.ends_with(".txt") {
            name
        } else {
            continue;
        };
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        let sha = hash(&data);
        if cfg!(feature = "external-copilot") {
            manifest.push_str(&format!("({name:?}, {sha:?}, &[]),\n"));
            continue;
        }
        let level = if env::var("PROFILE").unwrap() == "release" {
            19
        } else {
            3
        };
        let blob = format!("{sha}-{level}.zst");
        let dest = out.join(&blob);
        if !dest.exists() {
            let tmp = dest.with_extension("part");
            zstd::stream::copy_encode(data.as_slice(), fs::File::create(&tmp)?, level)?;
            fs::rename(tmp, dest)?;
        }
        manifest.push_str(&format!("({name:?}, {sha:?}, include_bytes!({blob:?})),\n"));
    }
    assert!(found, "missing runtime.node");
    manifest.push(']');
    println!("cargo:rustc-env=COPILOT_ARCHIVE_HASH={expected}");
    println!(
        "cargo:rustc-env=COPILOT_ARCHIVE_URL=https://github.com/github/copilot-cli/releases/download/v{version}/{filename}"
    );
    println!("cargo:rustc-env=EIRENE_RUNTIME_ID={version}-{platform}-{expected}");
    fs::write(out.join("copilot.rs"), manifest)
}

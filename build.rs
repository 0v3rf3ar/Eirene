use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("unix") {
        embed_skills().expect("could not bundle Eirene skills");
    }
    println!("cargo:rerun-if-changed=assets/icons/windows.rc");
    println!("cargo:rerun-if-changed=assets/icons/Eirene.ico");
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
        .args(["/nologo", "/fo"])
        .arg(&destination)
        .arg("windows.rc")
        .status()
        .unwrap_or_else(|error| panic!("could not start {}: {error}", compiler.display()));
    assert!(status.success(), "could not compile Eirene's Windows icon");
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
        .join("eirene/plugins/eirene-skills");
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

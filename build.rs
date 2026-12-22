use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    build_voice().expect("could not build voice support");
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

fn build_voice() -> io::Result<()> {
    use ring::digest::{SHA256, digest};
    use std::fs;
    println!("cargo:rerun-if-changed=native/voice");
    println!("cargo:rerun-if-env-changed=EIRENE_VOICE_SOURCES");
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let sources = env::var_os("EIRENE_VOICE_SOURCES")
        .map(PathBuf::from)
        .unwrap_or_else(|| out.clone());
    for (name, url, hash) in [
        (
            "whisper-1.9.5.tar.gz",
            "https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/refs/tags/v1.9.5",
            "ff1a9053feb509ff9d7729703355541ae9690073a6b1c40eb692c962e0dc1720",
        ),
        (
            "miniaudio-0.11.23.h",
            "https://raw.githubusercontent.com/mackron/miniaudio/0.11.23/miniaudio.h",
            "7e4f3f13c8fe66df2080ac3dd12a89193e3c2463cb7f067c798abd7331cd8ee6",
        ),
    ] {
        let path = sources.join(name);
        if !path.exists() {
            let tmp = out.join("voice.part");
            assert!(
                Command::new("curl")
                    .args(["-fsSL", "--retry", "3", "-o"])
                    .arg(&tmp)
                    .arg(url)
                    .status()?
                    .success(),
                "failed to download {name}"
            );
            fs::rename(tmp, &path)?;
        }
        let bytes = fs::read(&path)?;
        let actual: String = digest(&SHA256, &bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(actual, hash, "invalid {name}");
        if name.ends_with(".gz") {
            tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice())).unpack(&out)?;
        } else {
            // Miniaudio 0.11.23's ARM macro returns a value from a void
            // function (MSVC C2562). Use the full-barrier exchange instead.
            let header = String::from_utf8(bytes).expect("verified miniaudio header is UTF-8");
            let header = header.replace(
                "MA_ATOMIC_MSVC_ARM_INTRINSIC(dst, 0, order, _InterlockedExchange, ma_atomic_flag, long);",
                "(void)order; (void)_InterlockedExchange((volatile long*)dst, (long)0);",
            );
            fs::write(out.join("miniaudio.h"), header)?;
        }
    }
    let build = out.join("voice-build");
    let mut cmake = Command::new("cmake");
    cmake
        .args(["-S", "native/voice", "-B"])
        .arg(&build)
        .arg("-DCMAKE_BUILD_TYPE=Release")
        .arg(format!("-DSOURCE_DIR={}", out.display()));
    cmake.arg(
        if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") {
            "-DEIRENE_MUSL=ON"
        } else {
            "-DEIRENE_MUSL=OFF"
        },
    );
    if env::var("TARGET").unwrap() == "aarch64-pc-windows-msvc" {
        cmake.args(["-A", "ARM64"]);
    }
    assert!(cmake.status()?.success(), "voice configuration failed");
    assert!(
        Command::new("cmake")
            .arg("--build")
            .arg(&build)
            .args([
                "--config",
                "Release",
                "--target",
                "eirene_voice",
                "--parallel",
                "4"
            ])
            .status()?
            .success(),
        "voice compilation failed"
    );
    println!(
        "cargo:rustc-link-search=native={}",
        build.join("lib").display()
    );
    let backend = fs::read_to_string(build.join("backend"))?;
    for lib in ["eirene_voice", "whisper", "ggml"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    if backend != "cpu" {
        println!("cargo:rustc-link-lib=static=ggml-{backend}");
    }
    if backend == "metal" {
        for framework in ["Foundation", "Metal", "MetalKit"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rustc-link-lib=objc");
    }
    for lib in ["ggml-cpu", "ggml-base"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    match env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "macos" => println!("cargo:rustc-link-lib=c++"),
        "linux" => println!("cargo:rustc-link-lib=stdc++"),
        _ => {}
    }
    Ok(())
}

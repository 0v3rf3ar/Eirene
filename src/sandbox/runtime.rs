use super::*;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

struct Runtime {
    directory: tempfile::TempDir,
    _lease: fs::File,
}
type Sessions = HashMap<(PathBuf, String), Runtime>;
static SESSIONS: LazyLock<Mutex<Sessions>> = LazyLock::new(Default::default);

pub(crate) fn release(workspace: &Path, session: &str) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        let path = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_owned());
        sessions.remove(&(path, session.to_owned()));
    }
}

pub(crate) fn cleanup() {
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.clear()
    }
}

pub(super) fn acquire(workspace: &Path, session: &str) -> io::Result<PathBuf> {
    let key = (workspace.canonicalize()?, session.to_owned());
    let mut sessions = SESSIONS
        .lock()
        .map_err(|_| io::Error::other("Runtime manager unavailable"))?;
    if let Some(rt) = sessions.get(&key) {
        return rt.directory.path().canonicalize();
    }
    let data = crate::sessions::data_dir()?;
    fs::create_dir_all(&data)?;
    let root = data.canonicalize()?.join("sandbox-runtime");
    fs::create_dir_all(&root)?;
    if root.canonicalize()? != root {
        return Err(io::Error::other("Unsafe runtime root"));
    }
    let manager = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(root.join("manager.lock"))?;
    manager.lock()?;
    // A locked descriptor distinguishes active processes from crashed owners.
    for entry in root.read_dir()?.flatten() {
        if entry.file_name().to_string_lossy().starts_with("dev-")
            && entry.file_type()?.is_dir()
            && let Ok(lock) = fs::File::open(entry.path().join("lease"))
            && lock.try_lock().is_ok()
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let directory = tempfile::Builder::new().prefix("dev-").tempdir_in(&root)?;
    let lease = fs::File::create_new(directory.path().join("lease"))?;
    lease.lock()?;
    let path = directory.path().to_owned();
    fs::create_dir(path.join("files"))?;
    sessions.insert(
        key,
        Runtime {
            directory,
            _lease: lease,
        },
    );
    Ok(path)
}

// Arguments to env are interpreted after entering the sandbox. Never install
// user-selected loader or shell settings on the launcher itself.
#[cfg(unix)]
pub(super) fn overrides(cmd: &mut Command, settings: &serde_json::Value) -> io::Result<()> {
    if settings.is_null() {
        return Ok(());
    }
    let map = settings
        .as_object()
        .ok_or_else(|| io::Error::other("Expected a session environment object"))?;
    cmd.arg("/usr/bin/env").arg("--");
    for (key, v) in map {
        let value = v
            .as_str()
            .ok_or_else(|| io::Error::other("Expected a string environment value"))?;
        if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || value.contains('\0')
        {
            return Err(io::Error::other("Invalid session environment variable"));
        }
        cmd.arg(format!("{key}={value}"));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn configure(cmd: &mut Command, dir: &Path) {
    for key in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(key, dir);
    }
    for (key, subdir) in [
        ("XDG_CACHE_HOME", "cache"),
        ("CLANG_MODULE_CACHE_PATH", "clang-modules"),
        ("SWIFT_MODULECACHE_PATH", "swift-modules"),
        ("HOMEBREW_CACHE", "brew"),
        ("GEM_HOME", "gems"),
        ("BUNDLE_USER_CACHE", "bundler"),
        ("COMPOSER_CACHE_DIR", "composer"),
        ("POETRY_CACHE_DIR", "poetry"),
        ("PNPM_HOME", "pnpm"),
        ("COREPACK_HOME", "corepack"),
        ("CARGO_HOME", "cargo"),
        ("GOCACHE", "go-build"),
        ("GOMODCACHE", "go-mod"),
        ("PIP_CACHE_DIR", "pip"),
        ("UV_CACHE_DIR", "uv"),
        ("npm_config_cache", "npm"),
        ("YARN_CACHE_FOLDER", "yarn"),
        ("GRADLE_USER_HOME", "gradle"),
        ("DOTNET_CLI_HOME", "dotnet"),
        ("NUGET_PACKAGES", "nuget"),
        ("DENO_DIR", "deno"),
        ("BUN_INSTALL_CACHE_DIR", "bun"),
        ("ZIG_GLOBAL_CACHE_DIR", "zig"),
        ("PYTHONPYCACHEPREFIX", "pycache"),
    ] {
        cmd.env(key, dir.join(subdir));
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires native sandbox, loopback and installed development tools"]
fn developer_compatibility() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let work = dir.path().join("work space λ");
    fs::create_dir(&work)?;
    fs::create_dir(work.join(".git"))?;
    let run = |session, script| -> io::Result<()> {
        let started = std::time::Instant::now();
        let output = super::session_shell(&work, &work, script, true, true, false, Some(session))?
            .output()?;
        eprintln!(
            "{session} {:?} {}{}",
            started.elapsed(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{script}");
        Ok(())
    };
    run(
        "first",
        r#"set -eu
printf '#!/bin/sh\nprintf "%%s\\n" "$1" > "$2"\n' > nova-compiler
printf '#!/bin/sh\ncat "$1"\n' > nova-vm
chmod +x nova-compiler nova-vm
./nova-compiler hello "$TMPDIR/program"
test "$(./nova-vm "$TMPDIR/program")" = hello
if touch .git/denied || test -w /usr; then exit 1; fi
touch ../denied || true
for tool in python3 node tsc gcc g++ rustc go javac dotnet blood rattle; do
  if ! command -v "$tool"; then echo "UNAVAILABLE $tool"; fi
done"#,
    )?;
    run("other", r#"test ! -f "$TMPDIR/program""#)?;
    run(
        "first",
        r#"set -eu
test "$(cat "$TMPDIR/program")" = hello
if command -v python3; then
 if ! python3 -m venv "$TMPDIR/venv"; then
   # venv captures ensurepip stderr. Print the underlying error for CI.
   "$TMPDIR/venv/bin/python" -m ensurepip --upgrade --default-pip -v
   exit 1
 fi
 python3 - <<'WHEEL'
from zipfile import ZipFile
with ZipFile("localfixture-1.0-py3-none-any.whl","w") as wheel:
    base="localfixture-1.0.dist-info/"
    wheel.writestr("localfixture.py","answer = 42")
    wheel.writestr(base+"METADATA","Metadata-Version: 2.1\nName: localfixture\nVersion: 1.0\n")
    wheel.writestr(base+"WHEEL","Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
    wheel.writestr(base+"RECORD","localfixture.py,,\n")
WHEEL
 "$TMPDIR/venv/bin/python" -m pip install --no-index ./localfixture-1.0-py3-none-any.whl
 "$TMPDIR/venv/bin/python" -c 'import localfixture; assert localfixture.answer==42'
 python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); s.listen(); c=socket.create_connection(s.getsockname()); a,_=s.accept(); c.sendall(b"x"); assert a.recv(1)==b"x"'
fi
if command -v node; then node -e 'require("assert").equal(2+2,4)'; fi
if command -v tsc; then echo 'const x: number = 1;' > x.ts; tsc x.ts; fi
for cc in gcc g++; do if command -v "$cc"; then echo 'int main(){return 0;}' > x.c; "$cc" x.c -o app; ./app; fi; done
if test "$(uname -s)" = Darwin; then
 xcrun --show-sdk-path
 echo 'int main(void){return 0;}' > objc.m
 xcrun clang objc.m -o "$TMPDIR/objc"
 "$TMPDIR/objc"
 echo 'print("swift-ok")' > sample.swift
 xcrun swiftc sample.swift -o "$TMPDIR/swift-app"
 test "$("$TMPDIR/swift-app")" = swift-ok
 if command -v brew; then brew --prefix; else echo "UNAVAILABLE brew"; fi
fi
if command -v rustc; then echo 'fn main(){}' > x.rs; rustc x.rs; ./x; fi
if command -v javac; then echo 'class X {public static void main(String[] a){}}' > X.java; javac X.java; java X; fi
if command -v go; then printf 'package main\nfunc main(){}\n' > x.go; go run x.go; fi
if command -v dotnet; then dotnet new console -o demo; dotnet run --project demo; fi
for tool in blood rattle; do if command -v "$tool"; then "$tool" --version; fi; done"#,
    )?;
    assert!(!work.join(".git/denied").exists());
    assert!(!dir.path().join("denied").exists());
    Ok(())
}

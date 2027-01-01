//! Current-user execution, never a fallback for a failed sandbox. The broker
//! owns the inner kill-on-close job; the scheduler owns the broker's lifetime.
use super::*;
use crate::config::Config;
use serde_json::Value;
use std::{collections::BTreeMap, io::IsTerminal, os::windows::ffi::OsStrExt};

pub(crate) fn dispatch() -> Option<io::Result<i32>> {
    match env::args_os().nth(1)?.to_str()? {
        "--internal-native-developer" => Some(run()),
        "--windows-native" if env::args_os().len() == 2 => Some(consent()),
        _ => None,
    }
}

fn consent() -> io::Result<i32> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(io::Error::other(
            "Run eirene --windows-native in an interactive terminal",
        ));
    }
    eprintln!(
        "Enable Native Developer mode for this user configuration (all projects)?\nCommands will run directly on Windows with your account's permissions.\nEirene checks command permissions, restricts built-in file tools and manages child processes.\nApproved programs can still access files, credentials and network resources available to your account.\nUse only with trusted projects and dependencies. Strict provides stronger OS isolation through AppContainer.\n1. Enable Native Developer\n2. Keep Strict mode (revoke native authorization)\n3. Cancel"
    );
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    match input.trim() {
        "1" => Config::set_native(true)?,
        "2" => Config::set_native(false)?,
        _ => return Ok(0),
    }
    eprintln!("Windows execution setting saved. Read-only and offline commands still use Strict.");
    Ok(0)
}

fn inherit(key: &str) -> bool {
    matches!(
        key,
        "SYSTEMROOT"
            | "WINDIR"
            | "SYSTEMDRIVE"
            | "COMSPEC"
            | "PATH"
            | "PATHEXT"
            | "PSMODULEPATH"
            | "OS"
            | "USERPROFILE"
            | "HOMEDRIVE"
            | "HOMEPATH"
            | "HOME"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "PROGRAMDATA"
            | "PROGRAMFILES"
            | "PROGRAMFILES(X86)"
            | "PROGRAMW6432"
            | "COMMONPROGRAMFILES"
            | "COMMONPROGRAMFILES(X86)"
            | "COMMONPROGRAMW6432"
            | "USERNAME"
            | "COMPUTERNAME"
            | "NUMBER_OF_PROCESSORS"
            | "PROCESSOR_ARCHITECTURE"
            | "JAVA_HOME"
            | "JDK_HOME"
            | "DOTNET_ROOT"
            | "DOTNET_ROOT(X86)"
            | "NUGET_PACKAGES"
            | "GOPATH"
            | "GOROOT"
            | "GOMODCACHE"
            | "RUSTUP_HOME"
            | "CARGO_HOME"
            | "VIRTUAL_ENV"
            | "CONDA_PREFIX"
            | "NVM_HOME"
            | "NVM_SYMLINK"
            | "ANDROID_HOME"
            | "ANDROID_SDK_ROOT"
            | "INCLUDE"
            | "LIB"
            | "LIBPATH"
            | "VCINSTALLDIR"
            | "VCTOOLSINSTALLDIR"
            | "VSINSTALLDIR"
            | "WINDOWSSDKDIR"
            | "WINDOWSSDKVERSION"
            | "UNIVERSALCRTSDKDIR"
            | "UCRTVERSION"
            | "CC"
            | "CXX"
            | "CMAKE_PREFIX_PATH"
            | "LANG"
    )
}

fn executable(name: &str, cwd: &Path) -> io::Result<PathBuf> {
    let path = Path::new(name);
    let path = if path.components().count() > 1 {
        cwd.join(path)
    } else {
        let file = if path.extension().is_none() {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|p| p.join(&file))
            .find(|p| p.is_file())
            .ok_or_else(|| io::Error::other("Native executable not found on PATH"))?
    };
    if !path.is_file()
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe") || s.eq_ignore_ascii_case("com"))
    {
        return Err(io::Error::other(
            "Expected a native executable; use an interpreter for scripts",
        ));
    }
    Ok(path)
}

pub(crate) fn command(
    workspace: &Path,
    working: &Path,
    session: &str,
    params: &Value,
    config: &Config,
) -> io::Result<Command> {
    if config.isolate_network() {
        return Err(denied());
    }
    validate_path(workspace, working)?;
    let script = params["command"].as_str().ok_or_else(denied)?;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.current_dir(working)
        .arg("--internal-native-developer")
        .env_clear();
    for (k, v) in env::vars_os() {
        if inherit(&k.to_string_lossy().to_ascii_uppercase()) {
            cmd.env(k, v);
        }
    }
    let dir = runtime::acquire(workspace, session)?;
    let tmp = dir.join("files");
    let cache = dir.parent().ok_or_else(denied)?.join("caches");
    fs::create_dir_all(&cache)?;
    cmd.env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env("TMPDIR", &tmp)
        .env("PIP_CACHE_DIR", cache.join("pip"))
        .env("npm_config_cache", cache.join("npm"))
        .env("GOCACHE", cache.join("go-build"));
    cmd.env("EIRENE_HOME", crate::sessions::data_dir()?.canonicalize()?)
        .env("EIRENE_NATIVE_SESSION", session);
    if !params["arguments"].is_null() {
        cmd.arg(executable(script, working)?);
        for arg in params["arguments"].as_array().ok_or_else(denied)? {
            cmd.arg(arg.as_str().ok_or_else(denied)?);
        }
    } else {
        let shell = config
            .setting("windows_shell")
            .as_str()
            .unwrap_or("powershell");
        let exe = if shell.eq_ignore_ascii_case("powershell") {
            powershell_path()?
        } else {
            executable(shell, working)?
        };
        cmd.arg(&exe);
        match exe
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "powershell" | "pwsh" => {
                use base64::Engine;
                let text = format!(
                    "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)\n$ErrorActionPreference='Stop'\n{script}\nif ($null -ne $LASTEXITCODE) {{exit $LASTEXITCODE}}"
                );
                cmd.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-EncodedCommand",
                ])
                .arg(
                    base64::engine::general_purpose::STANDARD.encode(
                        text.encode_utf16()
                            .flat_map(u16::to_le_bytes)
                            .collect::<Vec<_>>(),
                    ),
                );
            }
            "cmd" => {
                cmd.args(["/d", "/s", "/c", script]);
            }
            "bash" => {
                cmd.args(["--noprofile", "--norc", "-o", "pipefail", "-c", script]);
            }
            _ => {
                cmd.args(["-c", script]);
            }
        }
    }
    Ok(cmd)
}

fn run() -> io::Result<i32> {
    let config = Config::load()?;
    if config.isolate_network() {
        return Err(denied());
    }
    let session = env::var("EIRENE_NATIVE_SESSION").map_err(|_| denied())?;
    let args: Vec<_> = env::args().skip(2).collect();
    if args.is_empty() || !Path::new(&args[0]).is_absolute() {
        return Err(denied());
    }
    let mut values = BTreeMap::new();
    for (name, value) in env::vars_os() {
        let key = name.to_string_lossy().to_uppercase();
        if inherit(&key)
            || matches!(
                key.as_str(),
                "TEMP" | "TMP" | "TMPDIR" | "PIP_CACHE_DIR" | "NPM_CONFIG_CACHE" | "GOCACHE"
            )
        {
            values.insert(key, value);
        }
    }
    let settings = &config.setting("session_environment")[&session];
    if !settings.is_null() {
        for (k, v) in settings.as_object().ok_or_else(denied)? {
            let value = v.as_str().ok_or_else(denied)?;
            if k.is_empty()
                || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || value.contains('\0')
            {
                return Err(denied());
            }
            values.insert(k.to_ascii_uppercase(), value.into());
        }
    }
    let mut block = Vec::new();
    for (k, v) in values {
        block.extend(k.encode_utf16());
        block.push('=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    container::launch_native(&args, &env::current_dir()?, &block)
}

#[test]
fn environment_is_allowlisted() {
    for key in [
        "OPENAI_API_KEY",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "CUSTOM_PASSWORD",
        "EIRENE_HOME",
    ] {
        assert!(!inherit(key));
    }
    for key in ["WINDOWSSDKDIR", "PATH", "USERPROFILE", "JAVA_HOME"] {
        assert!(inherit(key));
    }
}

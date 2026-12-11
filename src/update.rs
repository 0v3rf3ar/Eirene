use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const REPO: &str = "0v3rf3ar/Eirene";
const VERSION: &str = env!("CARGO_PKG_VERSION");

static EXECUTABLE: OnceLock<PathBuf> = OnceLock::new();

pub fn remember_executable() {
    if let Ok(path) = std::env::current_exe().and_then(|path| path.canonicalize()) {
        let _ = EXECUTABLE.set(path);
    }
}

fn executable() -> io::Result<&'static Path> {
    EXECUTABLE
        .get()
        .map(PathBuf::as_path)
        .ok_or_else(|| io::Error::other("could not locate the running Eirene executable"))
}

fn release_version(tag: &str) -> Option<([u64; 3], Option<&str>)> {
    let version = tag.strip_prefix('v')?.split('+').next()?;
    let (core, pre) = version
        .split_once('-')
        .map_or((version, None), |(core, pre)| (core, Some(pre)));
    let fields = core
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u64>, _>>()
        .ok()?;
    Some((fields.try_into().ok()?, pre))
}

fn newer(tag: &str, current: &str) -> bool {
    let Some((core, pre)) = release_version(tag) else {
        return false;
    };
    let Some((installed, installed_pre)) = release_version(current) else {
        return false;
    };
    core > installed
        || (core == installed
            && match (pre, installed_pre) {
                (None, Some(_)) => true,
                (Some(a), Some(b)) => {
                    fn precedence(a: &str, b: &str) -> std::cmp::Ordering {
                        match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(a), Ok(b)) => a.cmp(&b),
                            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                            _ => a.cmp(b),
                        }
                    }
                    a.split('.')
                        .zip(b.split('.'))
                        .map(|(a, b)| precedence(a, b))
                        .find(|ordering| !ordering.is_eq())
                        .unwrap_or_else(|| a.split('.').count().cmp(&b.split('.').count()))
                        .is_gt()
                }
                _ => false,
            })
}

pub fn arguments(args: &str) -> io::Result<(bool, bool)> {
    let mut edge = false;
    let mut check = false;
    for arg in args.split_whitespace() {
        match arg {
            "edge" if !edge => edge = true,
            "check" if !check => check = true,
            _ => return Err(io::Error::other("use /update [edge] [check]")),
        }
    }
    Ok((edge, check))
}

fn target() -> io::Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("Windows-amd64", "zip")),
        ("windows", "aarch64") => Ok(("Windows-arm64", "zip")),
        ("macos", "aarch64") => Ok(("MacOS-silicon", "tar.gz")),
        ("macos", "x86_64") => Ok(("MacOS-intel", "tar.gz")),
        ("linux", "x86_64") if cfg!(target_env = "musl") => Ok(("Linux-musl-amd64", "tar.gz")),
        ("linux", "aarch64") if cfg!(target_env = "musl") => Ok(("Linux-musl-arm64", "tar.gz")),
        ("linux", "x86_64") => Ok(("Linux-amd64", "tar.gz")),
        ("linux", "aarch64") => Ok(("Linux-arm64", "tar.gz")),
        _ => Err(io::Error::other("no release archive for this platform")),
    }
}

fn output(command: &mut Command) -> io::Result<Vec<u8>> {
    let result = command.stdin(Stdio::null()).output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{} failed ({}): {}",
            command.get_program().to_string_lossy(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim(),
        )));
    }
    Ok(result.stdout)
}

fn curl(url: &str) -> Command {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command.args([
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "10",
        "--max-time",
        "90",
        "--max-filesize",
        "134217728",
        url,
    ]);
    command
}

fn find_release(edge: bool, target: &str, extension: &str) -> io::Result<Option<(String, String)>> {
    for page in 1..=5 {
        let releases: Vec<Value> = serde_json::from_slice(&output(&mut curl(&format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=50&page={page}"
        )))?)?;
        for release in &releases {
            if release["draft"] != false || (!edge && release["prerelease"] != false) {
                continue;
            }
            let Some(tag) = release["tag_name"].as_str().filter(|tag| {
                tag.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte))
                    && newer(tag, &format!("v{VERSION}"))
            }) else {
                continue;
            };
            let asset = format!("eirene-{target}-{}.{extension}", &tag[1..]);
            if release["assets"].as_array().is_some_and(|assets| {
                [asset.as_str(), "SHA256SUMS"]
                    .into_iter()
                    .all(|name| assets.iter().any(|entry| entry["name"] == name))
            }) {
                return Ok(Some((tag.to_owned(), asset)));
            }
        }
        if releases.len() < 50 {
            break;
        }
    }
    Ok(None)
}

fn checksum(path: &Path) -> io::Result<String> {
    let bytes = if cfg!(windows) {
        output(
            Command::new("certutil.exe")
                .args(["-hashfile"])
                .arg(path)
                .arg("SHA256"),
        )?
    } else if cfg!(target_os = "macos") {
        output(Command::new("shasum").args(["-a", "256"]).arg(path))?
    } else {
        output(Command::new("sha256sum").arg(path))?
    };
    String::from_utf8_lossy(&bytes)
        .split_whitespace()
        .find(|field| field.len() == 64 && field.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("could not read archive checksum"))
}

pub enum Status {
    Message(String),
    #[cfg(windows)]
    ExitForInstall(String),
}

pub fn run(args: &str) -> io::Result<Status> {
    let (edge, check) = arguments(args)?;
    let (platform, extension) = target()?;
    let Some((tag, asset)) = find_release(edge, platform, extension)? else {
        return Ok(Status::Message(format!(
            "No newer {} release for {platform}. Eirene {VERSION} is installed.",
            if edge { "edge" } else { "stable" }
        )));
    };
    if check {
        return Ok(Status::Message(format!(
            "Eirene {tag} is available for {platform}. Installed version is {VERSION}."
        )));
    }
    let executable = executable()?;
    let temp = executable.with_file_name(format!(".eirene-update-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&temp)?;
    let result = install(executable, &temp, &tag, &asset);
    #[cfg(windows)]
    if matches!(result, Ok(Status::ExitForInstall(_))) {
        return result;
    }
    let _ = fs::remove_dir_all(&temp);
    result
}

fn install(executable: &Path, temp: &Path, tag: &str, asset: &str) -> io::Result<Status> {
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let archive = temp.join(asset);
    output(
        curl(&format!("{base}/{asset}"))
            .arg("--output")
            .arg(&archive),
    )?;
    let manifest = output(&mut curl(&format!("{base}/SHA256SUMS")))?;
    let manifest = String::from_utf8_lossy(&manifest);
    let mut hashes = manifest.lines().filter_map(|line| {
        let (hash, name) = line.split_once("  ")?;
        (name == asset && hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then_some(hash)
    });
    let expected = hashes
        .next()
        .filter(|_| hashes.next().is_none())
        .ok_or_else(|| {
            io::Error::other("release contains no unique SHA-256 checksum for this archive")
        })?;
    if !checksum(&archive)?.eq_ignore_ascii_case(expected) {
        return Err(io::Error::other("release archive checksum does not match"));
    }
    let member = if cfg!(windows) {
        "eirene.exe"
    } else {
        "eirene"
    };
    output(
        Command::new(if cfg!(windows) { "tar.exe" } else { "tar" })
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(temp)
            .arg(member),
    )?;
    let staged = temp.join(member);
    if !fs::symlink_metadata(&staged)?.is_file() {
        return Err(io::Error::other(
            "release does not contain a regular executable",
        ));
    }
    let version = output(Command::new(&staged).arg("--version"))?;
    let version = String::from_utf8_lossy(&version);
    let version = version.trim();
    if version != format!("eirene {}", &tag[1..]) && version != format!("eirene-rust {}", &tag[1..])
    {
        return Err(io::Error::other(
            "release executable version does not match the selected Rust release",
        ));
    }
    output(Command::new(&staged).arg("--help"))?;
    #[cfg(unix)]
    {
        fs::rename(staged, executable)?;
        Ok(Status::Message(format!(
            "Installed Eirene {tag}. Run /restart to load it."
        )))
    }
    #[cfg(windows)]
    {
        // Windows locks an executing image. The installer waits for this process to exit.
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", r#"
                $ErrorActionPreference = 'Stop'
                try {
                    Wait-Process -Id ([int]$env:EIRENE_UPDATE_PID) -Timeout 30 -ErrorAction SilentlyContinue
                    [IO.File]::Replace($env:EIRENE_UPDATE_STAGED, $env:EIRENE_UPDATE_EXE, $null)
                    Write-Host 'Eirene updated. Run eirene to start the new version.'
                } finally {
                    Remove-Item -LiteralPath $env:EIRENE_UPDATE_TEMP -Recurse -Force
                }
            "#])
            .env("EIRENE_UPDATE_PID", std::process::id().to_string())
            .env("EIRENE_UPDATE_STAGED", staged)
            .env("EIRENE_UPDATE_EXE", executable)
            .env("EIRENE_UPDATE_TEMP", temp)
            .spawn()?;
        Ok(Status::ExitForInstall(format!(
            "Verified Eirene {tag}. Installing after this process exits."
        )))
    }
}

pub fn restart(
    workspace: &Path,
    resume: Option<&str>,
    provider: Option<&str>,
    model: Option<&str>,
    reduce_motion: bool,
) -> io::Result<()> {
    let mut command = Command::new(executable()?);
    command.arg("-C").arg(workspace);
    if let Some(id) = resume {
        command.args(["--resume", id]);
    }
    if let Some(provider) = provider {
        command.args(["--provider", provider]);
    }
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    if reduce_motion {
        command.arg("--reduce-motion");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        if command.status()?.success() {
            Ok(())
        } else {
            Err(io::Error::other("restarted Eirene exited with an error"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_releases_without_downgrading() {
        assert!(newer("v1.0.0", "v1.0.0-rc.1"));
        assert!(newer("v1.0.0-rc.10", "v1.0.0-rc.2"));
        assert!(!newer("v1.0.0-rc.10", "v1.0.0"));
        assert!(!newer("v0.9.9", "v1.0.0"));
        assert!(arguments("check edge").is_ok());
        assert!(arguments("edge edge").is_err());
    }
}

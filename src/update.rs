use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const REPO: &str = "0v3rf3ar/eirene";
const VERSION: &str = env!("CARGO_PKG_VERSION");

static EXECUTABLE: OnceLock<PathBuf> = OnceLock::new();

pub fn remember_executable() {
    let path = std::env::current_exe();
    // Windows PowerShell and Process.Path use ordinary Win32 paths.
    #[cfg(unix)]
    let path = path.and_then(|path| path.canonicalize());
    if let Ok(path) = path {
        let _ = EXECUTABLE.set(path);
    }
}

fn executable() -> io::Result<&'static Path> {
    EXECUTABLE
        .get()
        .map(PathBuf::as_path)
        .ok_or_else(|| io::Error::other("could not locate the running eirene executable"))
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
        ("linux", "x86_64") if cfg!(target_env = "musl") => Ok(("Linux-musl-amd64", "tar.gz")),
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Ok(("Linux-amd64", "tar.gz")),
        ("linux", "aarch64") if cfg!(target_env = "musl") => Ok(("Linux-musl-arm64", "tar.gz")),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => Ok(("Linux-arm64", "tar.gz")),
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

const ARCHIVE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

pub enum Progress {
    Stage(&'static str),
    Download {
        bytes: u64,
        total: Option<u64>,
        elapsed: Duration,
    },
}

impl Progress {
    pub fn lines(&self, width: usize) -> Vec<String> {
        let (bytes, total, elapsed) = match *self {
            Self::Stage(stage) => return vec![stage.to_owned()],
            Self::Download {
                bytes,
                total,
                elapsed,
            } => (bytes, total, elapsed),
        };
        let mb = |n: u64| format!("{:.1}", n as f64 / 1048576.0);

        let Some(total) = total.filter(|&n| n > 0) else {
            let spin = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
            return vec![format!(
                "{} Downloading  {} MB",
                spin[(elapsed.as_millis() / 100 % 10) as usize],
                mb(bytes)
            )];
        };
        let cells = width.saturating_sub(6).min(28);
        let got = bytes.min(total);
        let fill = (got * cells as u64 * 8 / total) as usize;
        let part = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][fill % 8];
        let bar = format!(
            "{}{}{}  {:3}%",
            "█".repeat(fill / 8),
            part,
            "─".repeat(cells - fill.div_ceil(8)),
            got * 100 / total
        );
        let mut lines = vec![bar, format!("{} / {} MB", mb(bytes), mb(total))];
        if bytes > 0 && elapsed.as_secs() > 0 {
            let rate = bytes as f64 / elapsed.as_secs_f64();
            lines.push(format!(
                "{} MB/s  {}s left",
                mb(rate as u64),
                ((total - got) as f64 / rate).ceil() as u64
            ));
        }
        lines
    }
}

fn download(
    url: &str,
    timeout: Duration,
    limit: u64,
    mut dest: impl io::Write,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<()> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(timeout))
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .header("User-Agent", concat!("eirene/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(io::Error::other)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "Update download failed: {}",
            response.status()
        )));
    }
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let mut reader = response.body_mut().with_config().limit(limit).reader();
    copy_download(&mut reader, &mut dest, total, progress)?;
    dest.flush()
}

fn copy_download(
    mut reader: impl io::Read,
    mut dest: impl io::Write,
    total: Option<u64>,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<()> {
    let start = Instant::now();
    let mut last = Duration::ZERO;
    let mut bytes = 0;
    let mut buf = [0; 32768];
    loop {
        let n = match reader.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        dest.write_all(&buf[..n])?;
        bytes += n as u64;
        let elapsed = start.elapsed();
        if n == 0 || bytes == n as u64 || elapsed - last >= Duration::from_millis(100) {
            progress(Progress::Download {
                bytes,
                total,
                elapsed,
            });
            last = elapsed;
        }
        if n == 0 {
            return Ok(());
        }
    }
}

fn metadata(url: &str) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    download(
        url,
        Duration::from_secs(90),
        128 * 1024 * 1024,
        &mut bytes,
        &mut |_| {},
    )?;
    Ok(bytes)
}

pub fn available_stable() -> io::Result<Option<String>> {
    let (platform, extension) = target()?;
    Ok(find_release(false, platform, extension)?.map(|(tag, _)| tag))
}

fn find_release(edge: bool, target: &str, extension: &str) -> io::Result<Option<(String, String)>> {
    for page in 1..=5 {
        let releases: Vec<Value> = serde_json::from_slice(&metadata(&format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=50&page={page}"
        ))?)?;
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

#[cfg(any(windows, test))]
fn windows_command(path: &str, edge: bool) -> String {
    // PowerShell treats typographic apostrophes as quotes too.
    let mut escaped = String::new();
    for c in path.chars() {
        if matches!(c, '\'' | '‘' | '’' | '‚' | '‛') {
            escaped.push('\'');
        }
        escaped.push(c);
    }
    let path = escaped;
    let channel = if edge { "edge" } else { "stable" };
    format!(
        "Start-Process -Wait -NoNewWindow -FilePath '{path}' -ArgumentList '--apply-update','{channel}'"
    )
}

pub fn run(args: &str, mut progress: impl FnMut(Progress)) -> io::Result<String> {
    let (edge, check) = arguments(args)?;
    #[cfg(windows)]
    if !check {
        let path = executable()?;
        let path = path
            .to_str()
            .ok_or_else(|| io::Error::other("invalid executable path"))?;
        return Ok(windows_command(path, edge));
    }
    apply(edge, check, &mut progress)
}

#[cfg(windows)]
pub fn apply_windows(channel: &str) -> io::Result<String> {
    let edge = match channel {
        "stable" => false,
        "edge" => true,
        _ => return Err(io::Error::other("expected stable or edge")),
    };
    apply(edge, false, &mut |_| {})
}

fn apply(edge: bool, check: bool, progress: &mut dyn FnMut(Progress)) -> io::Result<String> {
    let (platform, extension) = target()?;
    let Some((tag, asset)) = find_release(edge, platform, extension)? else {
        return Ok(format!(
            "No newer {} release for {platform}. eirene {VERSION} is installed.",
            if edge { "edge" } else { "stable" }
        ));
    };
    if check {
        return Ok(format!(
            "eirene {tag} is available for {platform}. Installed version is {VERSION}."
        ));
    }
    let executable = executable()?;
    let temp = executable.with_file_name(format!(".eirene-update-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&temp)?;
    let result = install(executable, &temp, &tag, &asset, progress);
    #[cfg(windows)]
    // The PowerShell child owns cleanup after a successful spawn.
    if result.is_ok() {
        return result;
    }
    let _ = fs::remove_dir_all(&temp);
    result
}

fn install(
    executable: &Path,
    temp: &Path,
    tag: &str,
    asset: &str,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<String> {
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let archive = temp.join(asset);
    progress(Progress::Stage("Starting download…"));
    download(
        &format!("{base}/{asset}"),
        Duration::from_secs(1800),
        ARCHIVE_LIMIT,
        fs::File::create_new(&archive)?,
        progress,
    )?;
    progress(Progress::Stage("Verifying SHA-256…"));
    let manifest = metadata(&format!("{base}/SHA256SUMS"))?;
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
    progress(Progress::Stage("Installing Eirene…"));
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
    if version != format!("eirene {}", &tag[1..]) {
        return Err(io::Error::other(
            "release executable version does not match the selected Rust release",
        ));
    }
    output(Command::new(&staged).arg("--help"))?;
    #[cfg(unix)]
    {
        fs::rename(staged, executable)?;
        Ok(format!("Installed eirene {tag}. Run /restart to load it."))
    }
    #[cfg(windows)]
    {
        // Windows locks an executing image. The installer waits for this process to exit.
        windows_installer(executable, temp, &staged).spawn()?;
        Ok(format!(
            "Verified eirene {tag}. Closing active sessions and installing."
        ))
    }
}

#[cfg(windows)]
fn windows_installer(executable: &Path, temp: &Path, staged: &Path) -> Command {
    let mut command = Command::new("powershell.exe");
    command
            .args(["-NoProfile", "-NonInteractive", "-Command", r#"
                $ErrorActionPreference = 'Stop'
                try {
                    $parent = Get-Process -Id ([int]$env:EIRENE_UPDATE_PID) -ErrorAction SilentlyContinue
                    if ($parent -and -not $parent.WaitForExit(30000)) { throw 'Updater did not exit.' }
                    $target = $env:EIRENE_UPDATE_EXE
                    $name = [IO.Path]::GetFileNameWithoutExtension($target)
                    $sessions = @(Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object {
                        $_.Path -and $_.Path -ieq $target
                    })
                    foreach ($session in $sessions) {
                        if (-not $session.HasExited) { $session.Kill() }
                    }
                    foreach ($session in $sessions) {
                        if (-not $session.WaitForExit(10000)) { throw 'Could not stop eirene.' }
                    }
                    [IO.File]::Replace($env:EIRENE_UPDATE_STAGED, $target, [NullString]::Value)
                    Write-Host 'eirene updated. Run eirene to start the new version.'
                } finally {
                    Remove-Item -LiteralPath $env:EIRENE_UPDATE_TEMP -Recurse -Force
                }
            "#])
            .env("EIRENE_UPDATE_PID", std::process::id().to_string())
            .env("EIRENE_UPDATE_STAGED", staged)
            .env("EIRENE_UPDATE_EXE", executable)
            .env("EIRENE_UPDATE_TEMP", temp);
    command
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
            Err(io::Error::other("restarted eirene exited with an error"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_meter_tracks_written_bytes_and_handles_unknown_size() {
        let bytes = vec![42u8; 100_000];
        let mut dest = Vec::new();
        let mut frames = vec![];
        copy_download(&bytes[..], &mut dest, Some(bytes.len() as u64), &mut |p| {
            frames.push(p.lines(34))
        })
        .unwrap();
        assert_eq!(bytes, dest);
        assert!(frames.first().unwrap()[0].ends_with("32%"));
        assert_eq!(
            frames.last().unwrap()[0],
            format!("{}  100%", "█".repeat(28))
        );
        let mut progress = Progress::Download {
            bytes: 1048576,
            total: Some(4194304),
            elapsed: Duration::from_millis(1250),
        };
        let lines = progress.lines(34);
        assert!(lines[0].starts_with("███████─"));
        assert_eq!(lines[1], "1.0 / 4.0 MB");
        assert_eq!(lines[2], "0.8 MB/s  4s left");
        if let Progress::Download { total, .. } = &mut progress {
            *total = None;
        }
        assert!(progress.lines(34)[0].ends_with("1.0 MB"));
    }

    #[test]
    fn windows_update_is_one_copyable_command() {
        let path = r"C:\User's Apps\eirene.exe";
        assert_eq!(
            windows_command(path, false),
            r"Start-Process -Wait -NoNewWindow -FilePath 'C:\User''s Apps\eirene.exe' -ArgumentList '--apply-update','stable'"
        );
        assert!(windows_command(path, true).ends_with("'--apply-update','edge'"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_installer_stops_only_sessions_of_the_selected_copy() {
        let root = std::env::temp_dir().join(format!("eirene update {}", uuid::Uuid::new_v4()));
        let temp = root.join("stage");
        let other = root.join("other");
        fs::create_dir_all(&temp).unwrap();
        fs::create_dir(&other).unwrap();
        let target = root.join("eirene.exe");
        let staged = temp.join("eirene.exe");
        fs::write(&staged, b"new version").unwrap();
        let shell = std::env::var_os("ComSpec").unwrap();
        let launch = |path: &Path| {
            Command::new(path)
                .args(["/d", "/q"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        fs::copy(&shell, &target).unwrap();
        fs::copy(&shell, other.join("eirene.exe")).unwrap();
        let mut unrelated = launch(&other.join("eirene.exe"));
        let mut sessions = [launch(&target), launch(&target)];
        let result = windows_installer(&target, &temp, &staged)
            .env("EIRENE_UPDATE_PID", "2147483647")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            sessions
                .iter_mut()
                .all(|child| child.try_wait().unwrap().is_some())
        );
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new version");
        assert!(!temp.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_plain_http() {
        assert!(
            matches!(metadata("http://localhost/"), Err(err) if err.to_string().contains("HTTPS") || err.to_string().contains("https"))
        );
    }

    #[test]
    #[ignore = "requires GitHub access"]
    fn downloads_release_manifest() {
        let bytes = metadata(&format!(
            "https://github.com/{REPO}/releases/download/v0.2.0/SHA256SUMS"
        ))
        .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("eirene-Linux-amd64-0.2.0.tar.gz"));
    }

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

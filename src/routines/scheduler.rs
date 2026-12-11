use super::*;
use std::process::{Output, Stdio};

pub fn checked(command: &mut Command, limit: Duration) -> io::Result<String> {
    checked_with_input(command, limit, Stdio::null())
}

pub fn checked_with_input(
    command: &mut Command,
    limit: Duration,
    input: Stdio,
) -> io::Result<String> {
    let output = capture_with_input(command, limit, input)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr);
        Err(error(format!(
            "{:?}: {} {}",
            command.get_program(),
            output.status,
            detail.trim()
        )))
    }
}

pub fn command_output(
    command: &mut Command,
    timeout: Duration,
    input: Stdio,
) -> io::Result<Output> {
    capture_with_input(command, timeout, input)
}

pub fn checked_bytes(command: &mut Command, timeout: Duration, cap: usize) -> io::Result<Vec<u8>> {
    let output = capture_limited(
        command,
        timeout,
        Stdio::null(),
        cap.saturating_add(1),
        None,
        None,
    )?;
    if output.status.success() && output.stdout.len() <= cap {
        Ok(output.stdout)
    } else {
        Err(error(
            "external command failed or exceeded its output limit",
        ))
    }
}

pub fn checked_cancelled(
    command: &mut Command,
    timeout: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    checked_streaming(command, timeout, cancel, None)
}

pub(super) fn checked_streaming(
    command: &mut Command,
    timeout: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
    stream: Option<&dyn Fn(&str)>,
) -> io::Result<String> {
    let output = capture_limited(command, timeout, Stdio::null(), 2_097_152, cancel, stream)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(format!("{text}{diagnostics}").trim().to_owned())
    } else {
        Err(error(format!(
            "{}
{text}{diagnostics}",
            output.status
        )))
    }
}

pub fn user_shell(
    command: &mut Command,
    cancel: &crate::cancellation::Cancellation,
    emit: &dyn Fn(&str),
) -> io::Result<std::process::ExitStatus> {
    use std::os::unix::process::CommandExt;

    cancel.check()?;
    // The TUI owns the terminal. Commands needing a password or confirmation
    // must fail or use their noninteractive behavior instead of reading its keys.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    capture_group(
        command,
        Duration::from_secs(3600),
        Stdio::null(),
        16 * 1024,
        Some(cancel),
        Some(emit),
    )
    .map(|output| output.status)
}

fn capture(command: &mut Command, limit: Duration) -> io::Result<Output> {
    capture_with_input(command, limit, Stdio::null())
}

fn capture_with_input(command: &mut Command, limit: Duration, input: Stdio) -> io::Result<Output> {
    capture_limited(command, limit, input, 2_097_152, None, None)
}

pub(super) fn capture_limited(
    command: &mut Command,
    limit: Duration,
    input: Stdio,
    cap: usize,
    cancel: Option<&crate::cancellation::Cancellation>,
    stream: Option<&dyn Fn(&str)>,
) -> io::Result<Output> {
    use std::os::unix::process::CommandExt;
    capture_group(command.process_group(0), limit, input, cap, cancel, stream)
}

fn capture_group(
    command: &mut Command,
    limit: Duration,
    input: Stdio,
    cap: usize,
    cancel: Option<&crate::cancellation::Cancellation>,
    stream: Option<&dyn Fn(&str)>,
) -> io::Result<Output> {
    let mut child = command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let group = -(child.id() as i32);
    let result = (|| {
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        for fd in [out.as_raw_fd(), err.as_raw_fd()] {
            if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let started = std::time::Instant::now();
        loop {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            drain(&mut out, &mut stdout, cap, stream)?;
            drain(&mut err, &mut stderr, 128 * 1024, stream)?;
            if let Some(status) = child.try_wait()? {
                drain(&mut out, &mut stdout, cap, stream)?;
                drain(&mut err, &mut stderr, 128 * 1024, stream)?;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            if started.elapsed() >= limit {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
    let _ = child.wait();
    result
}

fn drain(
    stream: &mut impl io::Read,
    data: &mut Vec<u8>,
    cap: usize,
    emit: Option<&dyn Fn(&str)>,
) -> io::Result<()> {
    let mut buffer = [0; 8192];
    for _ in 0..128 {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                let fresh = &buffer[..n.min(cap.saturating_sub(data.len()))];
                data.extend_from_slice(fresh);
                if let Some(emit) = emit
                    && !fresh.is_empty()
                {
                    emit(&String::from_utf8_lossy(fresh));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn run(command: &mut Command) -> io::Result<String> {
    checked(command, Duration::from_secs(15))
}

pub fn find(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|path| path.join(name))
        .find(|path| {
            use std::os::unix::fs::PermissionsExt;
            path.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

#[derive(Clone, Copy)]
pub enum Backend {
    Systemd,
    Cron,
    Launchd,
    Unsupported,
}

impl Backend {
    pub fn detect() -> Self {
        if cfg!(target_os = "linux") {
            if Path::new("/run/systemd/system").is_dir()
                || fs::read_to_string("/proc/1/comm").is_ok_and(|s| s.trim() == "systemd")
            {
                return Self::Systemd;
            }
            if find("crontab").is_some() {
                return Self::Cron;
            }
        }
        if cfg!(target_os = "macos") && find("launchctl").is_some() {
            return Self::Launchd;
        }
        Self::Unsupported
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Cron => "cron",
            Self::Launchd => "launchd",
            Self::Unsupported => "unsupported",
        }
    }

    pub fn available(self) -> io::Result<()> {
        if matches!(self, Self::Unsupported) {
            Err(error("no supported system scheduler is available"))
        } else {
            Ok(())
        }
    }

    pub fn install(self, task: &Task) -> io::Result<String> {
        self.available()?;
        match self {
            Self::Systemd => {
                let service = unit(task, "service")?;
                let timer = unit(task, "timer")?;
                fs::create_dir_all(service.parent().unwrap())?;
                let argv = argv(task)?;
                let args = argv
                    .iter()
                    .map(|arg| systemd_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                let body = format!(
                    "[Unit]\nDescription=Eirene task {}\nAfter=network-online.target\n[Service]\nType=oneshot\nExecStart={args}\nTimeoutStartSec={}\n",
                    task.id,
                    task.budget()
                );
                let timing = match task.schedule.kind.as_str() {
                    "boot" => "OnBootSec=2min".into(),
                    "interval" => format!(
                        "OnActiveSec={}min\nOnUnitActiveSec={}min",
                        task.schedule.minutes, task.schedule.minutes
                    ),
                    kind => {
                        let schedule = &task.schedule;
                        let timezone = if task.timezone == "local" {
                            ""
                        } else {
                            &task.timezone
                        };
                        if timezone.chars().any(char::is_whitespace) {
                            return Err(error("invalid timezone"));
                        }
                        let calendar = match kind {
                            "hourly" => "*-*-* *:00:00".to_owned(),
                            "weekly" => format!(
                                "{} *-*-* {:02}:{:02}:00",
                                DAYS[schedule.weekday], schedule.hour, schedule.minute
                            ),
                            _ => format!("*-*-* {:02}:{:02}:00", schedule.hour, schedule.minute),
                        };
                        format!("OnCalendar={}", format!("{calendar} {timezone}").trim_end())
                    }
                };
                let timer_body = format!(
                    "[Unit]\nDescription=Eirene schedule {}\n[Timer]\n{timing}\nPersistent=true\nUnit={}.service\n[Install]\nWantedBy=timers.target\n",
                    task.id,
                    task.unit()
                );
                replace_registration(
                    &[(&service, body.as_bytes()), (&timer, timer_body.as_bytes())],
                    || {
                        systemctl(&["daemon-reload"])?;
                        self.enable(task, task.enabled)
                    },
                )
                .inspect_err(|_| {
                    let _ = systemctl(&["daemon-reload"]);
                })?;
                Ok(format!("installed {}.timer", task.unit()))
            }
            Self::Cron => {
                if task.timezone != "local" {
                    return Err(error("cron runs in the system time zone"));
                }
                let path = script(task)?;
                let mut body = "#!/bin/sh\n".to_owned();
                body.push_str(&format!(
                    "export PATH={}\n",
                    shell_quote(&std::env::var("PATH").unwrap_or("/usr/bin:/bin".into()))
                ));
                let fields = cron_fields(&task.schedule);
                if task.schedule.kind == "boot" {
                    body.push_str("[ -n \"$EIRENE_FORCE\" ] || sleep 120\n");
                }
                let args = argv(task)?
                    .iter()
                    .map(|arg| shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                if task.schedule.kind == "interval" && fields == "* * * * *" {
                    body.push_str(&format!("if [ -n \"$EIRENE_FORCE\" ]; then exec {args}; fi\nexec {args} --scheduled\n"));
                } else {
                    body.push_str(&format!("exec {args}\n"));
                }
                let mut table = read_cron()?
                    .lines()
                    .filter(|line| !owns(line, task))
                    .map(|line| format!("{line}\n"))
                    .collect::<String>();
                let quoted = shell_quote(&path.to_string_lossy()).replace('%', "\\%");
                if quoted.contains(['\r', '\n']) {
                    return Err(error("routine path contains a line break"));
                }
                if !task.enabled {
                    table.push_str("#paused# ");
                }
                table.push_str(&format!(
                    "{fields} /bin/sh {quoted} >/dev/null 2>&1 #eirene:{}\n",
                    task.id
                ));
                replace_registration(&[(&path, body.as_bytes())], || write_cron(&table))?;
                Ok(format!("installed cron entry {}", task.unit()))
            }
            Self::Launchd => launchd_install(task),
            Self::Unsupported => unreachable!(),
        }
    }

    pub fn enable(self, task: &Task, enabled: bool) -> io::Result<()> {
        self.available()?;
        match self {
            Self::Systemd => {
                systemctl(&[
                    if enabled { "enable" } else { "disable" },
                    "--now",
                    &format!("{}.timer", task.unit()),
                ])?;
            }
            Self::Cron => {
                let table = read_cron()?;
                let mut found = false;
                let mut body = String::new();
                for line in table.lines() {
                    if owns(line, task) {
                        found = true;
                        if !enabled {
                            body.push_str("#paused# ");
                        }
                        body.push_str(line.strip_prefix("#paused# ").unwrap_or(line));
                    } else {
                        body.push_str(line);
                    }
                    body.push('\n');
                }
                if !found {
                    return Err(error("routine is missing from the crontab"));
                }
                write_cron(&body)?;
            }
            Self::Launchd => launchd_enable(task, enabled)?,
            Self::Unsupported => unreachable!(),
        }
        Ok(())
    }

    pub fn remove(self, task: &Task) -> io::Result<String> {
        self.available()?;
        match self {
            Self::Systemd => {
                self.enable(task, false)?;
                for suffix in ["timer", "service"] {
                    remove_file(&unit(task, suffix)?)?;
                }
                systemctl(&["daemon-reload"])?;
                let _ = systemctl(&["reset-failed", &format!("{}.service", task.unit())]);
            }
            Self::Cron => {
                let table = read_cron()?;
                let body = table
                    .lines()
                    .filter(|line| !owns(line, task))
                    .map(|line| format!("{line}\n"))
                    .collect::<String>();
                if body != table {
                    write_cron(&body)?;
                }
                let path = script(task)?;
                remove_file(&path)?;
                remove_file(&path.with_extension("stamp"))?;
            }
            Self::Launchd => {
                let _ = launchctl(&["bootout", &domain(), &plist(task)?.to_string_lossy()]);
                let _ = launchctl(&["enable", &target(task)]);
                remove_file(&plist(task)?)?;
            }
            Self::Unsupported => unreachable!(),
        }
        Ok(format!("removed {}", task.unit()))
    }

    pub fn status(self, task: &Task) -> String {
        match self {
            Self::Systemd => capture(
                Command::new("systemctl").args([
                    "--user",
                    "is-active",
                    &format!("{}.timer", task.unit()),
                ]),
                Duration::from_secs(4),
            )
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or("unknown".into()),
            Self::Cron => match read_cron() {
                Ok(table) => table
                    .lines()
                    .find(|line| owns(line, task))
                    .map_or("missing", |line| {
                        if line.starts_with("#paused# ") {
                            "disabled"
                        } else {
                            "active"
                        }
                    })
                    .into(),
                Err(error) => error.to_string(),
            },
            Self::Launchd => {
                if !task.enabled {
                    return "disabled".into();
                }
                match launchctl(&["print", &target(task)]) {
                    Ok(output) => output
                        .lines()
                        .find_map(|line| line.trim().strip_prefix("state = "))
                        .unwrap_or("loaded")
                        .into(),
                    Err(_)
                        if task.schedule.kind == "boot"
                            && plist(task).is_ok_and(|path| path.is_file()) =>
                    {
                        "loads at your next login".into()
                    }
                    Err(_) => "not loaded".into(),
                }
            }
            Self::Unsupported => "unsupported".into(),
        }
    }
}

fn argv(task: &Task) -> io::Result<Vec<String>> {
    Ok(vec![
        utf8_path(std::env::current_exe()?)?,
        "--routine-home".into(),
        utf8_path(home()?)?,
        "--task".into(),
        task.id.clone(),
    ])
}

fn systemd_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    )
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

fn unit(task: &Task, suffix: &str) -> io::Result<PathBuf> {
    Ok(std::env::home_dir()
        .ok_or_else(|| error("home directory is unavailable"))?
        .join(".config/systemd/user")
        .join(format!("{}.{suffix}", task.unit())))
}
fn systemctl(args: &[&str]) -> io::Result<String> {
    run(Command::new("systemctl").arg("--user").args(args))
}
fn script(task: &Task) -> io::Result<PathBuf> {
    let dir = home()?.join("task-scripts");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{}.sh", task.unit())))
}
fn owns(line: &str, task: &Task) -> bool {
    line.trim_end().ends_with(&format!("#eirene:{}", task.id))
}

fn read_cron() -> io::Result<String> {
    let out = capture(Command::new("crontab").arg("-l"), Duration::from_secs(15))?;
    let detail = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else if detail.to_ascii_lowercase().contains("no crontab") {
        Ok(String::new())
    } else {
        Err(error(format!("could not read crontab: {detail}")))
    }
}

fn write_cron(table: &str) -> io::Result<()> {
    let path = home()?.join(format!(".crontab-{}", uuid::Uuid::new_v4()));
    let mut file = crate::storage::private_file()
        .create_new(true)
        .open(&path)?;
    let result = file
        .write_all(table.as_bytes())
        .and_then(|()| run(Command::new("crontab").arg(&path)));
    let _ = fs::remove_file(path);
    result.map(drop)
}

fn cron_fields(schedule: &Schedule) -> String {
    let (hour, minute, minutes) = (schedule.hour, schedule.minute, schedule.minutes);
    match schedule.kind.as_str() {
        "boot" => "@reboot".into(),
        "hourly" => "0 * * * *".into(),
        "weekly" => format!("{minute} {hour} * * {}", (schedule.weekday + 1) % 7),
        "daily" => format!("{minute} {hour} * * *"),
        "interval" if minutes < 60 && 60 % minutes == 0 => format!("*/{minutes} * * * *"),
        "interval" if minutes % 60 == 0 && 24 % (minutes / 60) == 0 => {
            format!("0 */{} * * *", minutes / 60)
        }
        _ => "* * * * *".into(),
    }
}

fn utf8_path(path: PathBuf) -> io::Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| error("scheduler path must be UTF-8"))
}

fn replace_registration(
    files: &[(&Path, &[u8])],
    apply: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let backups = files
        .iter()
        .map(|(path, _)| match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        })
        .collect::<io::Result<Vec<_>>>()?;
    let result = (|| {
        for (path, body) in files {
            crate::storage::replace(path, body, || Ok(()))?;
        }
        apply()
    })();
    if let Err(original) = result {
        for ((path, _), previous) in files.iter().zip(backups) {
            let restored = match previous {
                Some(bytes) => crate::storage::replace(path, &bytes, || Ok(())),
                None => remove_file(path),
            };
            if let Err(err) = restored {
                return Err(error(format!(
                    "{}; restoring {} failed: {err}",
                    original,
                    path.display()
                )));
            }
        }
        return Err(original);
    }
    Ok(())
}

fn domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}
fn label(task: &Task) -> String {
    format!("com.eirene.{}", task.id)
}
fn target(task: &Task) -> String {
    format!("{}/{}", domain(), label(task))
}

fn plist(task: &Task) -> io::Result<PathBuf> {
    Ok(std::env::home_dir()
        .ok_or_else(|| error("home directory is unavailable"))?
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", label(task))))
}

fn launchctl(args: &[&str]) -> io::Result<String> {
    run(Command::new("launchctl").args(args))
}

fn launchd_enable(task: &Task, enabled: bool) -> io::Result<()> {
    let path = plist(task)?;
    launchctl(&[if enabled { "enable" } else { "disable" }, &target(task)])?;
    let _ = launchctl(&["bootout", &domain(), &path.to_string_lossy()]);
    if enabled && task.schedule.kind != "boot" {
        launchctl(&["bootstrap", &domain(), &path.to_string_lossy()])?;
    }
    Ok(())
}

fn launchd_install(task: &Task) -> io::Result<String> {
    if task.timezone != "local" {
        return Err(error("launchd uses the system time zone"));
    }
    let path = plist(task)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array>",
        label(task)
    );
    for arg in argv(task)? {
        body.push_str(&format!(
            "<string>{}</string>",
            arg.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        ));
    }
    body.push_str("</array><key>ProcessType</key><string>Background</string>");
    let schedule = &task.schedule;
    match schedule.kind.as_str() {
        "boot" => body.push_str("<key>RunAtLoad</key><true/>"),
        "interval" => body.push_str(&format!(
            "<key>StartInterval</key><integer>{}</integer>",
            schedule.minutes * 60
        )),
        kind => {
            body.push_str("<key>StartCalendarInterval</key><dict>");
            body.push_str(&format!(
                "<key>Minute</key><integer>{}</integer>",
                if kind == "hourly" { 0 } else { schedule.minute }
            ));
            if kind != "hourly" {
                body.push_str(&format!(
                    "<key>Hour</key><integer>{}</integer>",
                    schedule.hour
                ));
            }
            if kind == "weekly" {
                body.push_str(&format!(
                    "<key>Weekday</key><integer>{}</integer>",
                    (schedule.weekday + 1) % 7
                ));
            }
            body.push_str("</dict>");
        }
    }
    body.push_str("</dict></plist>\n");
    let existed = path.is_file();
    let result = replace_registration(&[(&path, body.as_bytes())], || {
        launchd_enable(task, task.enabled)
    });
    if result.is_err() && existed {
        let _ = launchd_enable(task, task.enabled);
    }
    result?;
    Ok(format!("installed {}", path.display()))
}

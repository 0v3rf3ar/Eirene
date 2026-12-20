use crossterm::event::KeyCode;
#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::io;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();

pub struct Directory(PathBuf);

impl Directory {
    pub fn open() -> io::Result<Self> {
        let path =
            std::env::temp_dir().join(format!("eirene-ps-{}", uuid::Uuid::new_v4().simple()));
        #[cfg(unix)]
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        #[cfg(windows)]
        fs::create_dir(&path)?;
        let _ = DIRECTORY.set(path.clone());
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = stop_all();
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
pub fn directory() -> Option<&'static Path> {
    DIRECTORY.get().map(PathBuf::as_path)
}

#[cfg(unix)]
fn request(socket: &Path, message: Value) -> io::Result<Value> {
    let mut stream = UnixStream::connect(socket)?;
    let timeout = if message["action"] == "stop-all" {
        Duration::from_secs(10)
    } else {
        Duration::from_millis(150)
    };
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(Duration::from_millis(150)))?;
    serde_json::to_writer(&mut stream, &message)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

pub fn stop_all() -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let processes = MANAGED
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    for process in &processes {
        process.stop.store(true, Ordering::Relaxed);
    }
    while processes
        .iter()
        .any(|process| process.status.lock().unwrap().is_none())
    {
        if Instant::now() >= deadline {
            return Err(io::Error::other("managed processes did not stop"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    #[cfg(unix)]
    {
        let Some(directory) = directory() else {
            return Ok(());
        };
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_socket() {
                match request(&entry.path(), json!({"action": "stop-all"})) {
                    Ok(Value::Bool(true)) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                        ) => {}
                    Err(error) => return Err(error),
                    _ => {
                        return Err(io::Error::other(
                            "managed processes did not acknowledge stop",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn summary() -> Option<String> {
    let commands = MANAGED
        .lock()
        .unwrap()
        .values()
        .filter(|process| process.status.lock().unwrap().is_none())
        .map(|process| {
            format!(
                "{} {:.0}s",
                process.label,
                process.started.elapsed().as_secs_f64()
            )
        })
        .collect::<Vec<_>>();
    #[cfg(unix)]
    let mut commands = commands;
    #[cfg(unix)]
    let entries = directory().and_then(|directory| fs::read_dir(directory).ok());
    #[cfg(unix)]
    commands.extend(
        entries
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()))
            .filter_map(|entry| request(&entry.path(), json!({"action": "summary"})).ok())
            .filter_map(|reply| serde_json::from_value::<Vec<String>>(reply).ok())
            .flatten(),
    );
    if commands.is_empty() {
        return None;
    }
    let count = commands.len();
    let shown = commands
        .iter()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    let extra = if count > 2 {
        format!(" · +{} more", count - 2)
    } else {
        String::new()
    };
    Some(format!(
        "  ● {count} background · {shown}{extra} · view/stop"
    ))
}

pub fn list() -> Vec<(String, String)> {
    let mut results = MANAGED
        .lock()
        .unwrap()
        .iter()
        .map(|(id, process)| (process.label.clone(), format!("native/view:{id}")))
        .collect::<Vec<_>>();
    #[cfg(unix)]
    {
        let Some(entries) = directory().and_then(|path| fs::read_dir(path).ok()) else {
            return results;
        };
        for entry in entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()))
        {
            let Ok(rows) = request(&entry.path(), json!({"action": "list"})) else {
                continue;
            };
            if let Some(rows) = rows.as_array() {
                for row in rows {
                    if let (Some(label), Some(id)) = (row[0].as_str(), row[1].as_str()) {
                        results.push((
                            label.to_owned(),
                            format!("{}/{id}", entry.file_name().to_string_lossy()),
                        ));
                    }
                }
            }
        }
    }
    results.sort();
    results
}

#[cfg(unix)]
pub fn stop_foreground(key: &str) -> Option<io::Result<String>> {
    let (socket, action) = key.split_once('/')?;
    let id = action.strip_prefix("foreground:")?;
    let socket = directory()?.join(socket);
    Some(
        request(&socket, json!({"action": "foreground", "id": id}))
            .map(|row| row.as_str().unwrap_or("command stopped").to_owned()),
    )
}

pub fn hint(key: &str) -> &'static str {
    if key
        .split_once('/')
        .is_some_and(|(_, action)| action.starts_with("foreground:"))
    {
        "Stop foreground command"
    } else {
        "View output · S stops it"
    }
}

pub struct View {
    #[cfg(unix)]
    socket: Option<PathBuf>,
    id: String,
    next_refresh: Instant,
    pub title: String,
    pub output: String,
    pub offset: usize,
}

impl View {
    pub fn open(key: &str) -> Option<Self> {
        let (socket, id) = key.split_once('/')?;
        #[cfg(windows)]
        if socket != "native" {
            return None;
        }
        let mut view = Self {
            #[cfg(unix)]
            socket: if socket == "native" {
                None
            } else {
                Some(directory()?.join(socket))
            },
            id: id.strip_prefix("view:")?.into(),
            next_refresh: Instant::now(),
            title: id.into(),
            output: String::new(),
            offset: 0,
        };
        view.refresh();
        Some(view)
    }

    pub fn key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char('s' | 'S') => {
                #[cfg(windows)]
                let stopped = stop(&self.id, None);
                #[cfg(unix)]
                let stopped = match &self.socket {
                    Some(socket) => {
                        request(socket, json!({"action":"stop", "id":self.id})).map(drop)
                    }
                    None => stop(&self.id, None),
                };
                if let Err(error) = stopped {
                    self.output.push_str(&format!("\n{error}"));
                }
                self.next_refresh = Instant::now();
            }
            KeyCode::Up => {
                self.offset = self
                    .offset
                    .saturating_add(1)
                    .min(self.output.lines().count())
            }
            KeyCode::Down => self.offset = self.offset.saturating_sub(1),
            KeyCode::PageUp => {
                self.offset = self
                    .offset
                    .saturating_add(10)
                    .min(self.output.lines().count())
            }
            KeyCode::PageDown => self.offset = self.offset.saturating_sub(10),
            KeyCode::End => self.offset = 0,
            _ => {}
        }
    }

    pub fn refresh(&mut self) -> bool {
        if Instant::now() < self.next_refresh {
            return false;
        }
        self.next_refresh = Instant::now() + Duration::from_millis(500);
        let native = || {
            native_process(&self.id, None).map(|process| {
                let status = process.status.lock().unwrap();
                let output = process.output.lock().unwrap();
                json!({"command":process.label,"state":status.as_ref().map_or("running", |state| state.summary.as_str()),"output":*output})
            })
        };
        #[cfg(windows)]
        let row = native();
        #[cfg(unix)]
        let row = match &self.socket {
            Some(socket) => request(socket, json!({"action":"view", "id":self.id})),
            None => native(),
        };
        let Ok(row) = row else {
            return false;
        };
        let title = format!(
            "{} · {}",
            row["command"].as_str().unwrap_or(&self.id),
            row["state"].as_str().unwrap_or("finished")
        );
        let output = row["output"].as_str().unwrap_or("");
        let changed = title != self.title || output != self.output;
        if changed {
            self.title = title;
            self.output = output.into();
        }
        changed
    }
}

use std::{
    collections::BTreeMap,
    process::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

struct ProcessExit {
    summary: String,
    success: bool,
}

struct Managed {
    label: String,
    workspace: PathBuf,
    started: Instant,
    output: Mutex<String>,
    status: Mutex<Option<ProcessExit>>,
    stop: AtomicBool,
    input: Mutex<Option<Vec<u8>>>,
    // Set when a finished process has not been observed through poll yet, so
    // an idle session can wake the model with the result.
    wake: AtomicBool,
}

static MANAGED: Mutex<BTreeMap<String, Arc<Managed>>> = Mutex::new(BTreeMap::new());

fn reserve(processes: &mut BTreeMap<String, Arc<Managed>>) -> io::Result<()> {
    let completed = processes
        .iter()
        .filter(|(_, process)| process.status.lock().unwrap().is_some())
        .min_by_key(|(_, process)| process.started)
        .map(|(id, _)| id.clone());
    if processes.len() >= 32 {
        if let Some(id) = completed {
            processes.remove(&id);
        } else {
            return Err(io::Error::other("managed process limit reached"));
        }
    }
    Ok(())
}

pub fn start(
    mut command: Command,
    workspace: &Path,
    label: &str,
    timeout: Duration,
    interactive: bool,
) -> io::Result<String> {
    let mut processes = MANAGED.lock().unwrap();
    reserve(&mut processes)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let process = Arc::new(Managed {
        label: crate::terminal_text(label).chars().take(240).collect(),
        workspace: workspace.into(),
        started: Instant::now(),
        output: Mutex::new(String::new()),
        status: Mutex::new(None),
        stop: AtomicBool::new(false),
        input: Mutex::new(interactive.then(Vec::new)),
        wake: AtomicBool::new(false),
    });
    #[cfg(windows)]
    use crate::windows_process::ProcessGroup;
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    let mut child = command
        .process_group(0)
        .stdin(if interactive {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(unix)]
    if let Some(input) = &child.stdin {
        #[cfg(unix)]
        use std::os::fd::AsRawFd;
        if unsafe { libc::fcntl(input.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            let err = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    }
    #[cfg(unix)]
    let pid = child.id() as i32;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    #[cfg(windows)]
    let pid = crate::windows_process::Process::new(child)?;
    processes.insert(id.clone(), process.clone());
    std::thread::spawn(move || supervise(pid, stdin, stdout, stderr, &process, timeout));
    Ok(id)
}

/// Take over a process spawned by a foreground command so it keeps running
/// (and stays pollable) after the command outlives its foreground limit.
pub fn adopt(
    #[cfg(unix)] pid: i32,
    #[cfg(windows)] pid: crate::windows_process::Process,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: ChildStderr,
    workspace: &Path,
    label: &str,
    timeout: Duration,
) -> io::Result<String> {
    let mut processes = MANAGED.lock().unwrap();
    reserve(&mut processes)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let process = Arc::new(Managed {
        label: crate::terminal_text(label).chars().take(240).collect(),
        workspace: workspace.into(),
        started: Instant::now(),
        output: Mutex::new(String::new()),
        status: Mutex::new(None),
        stop: AtomicBool::new(false),
        input: Mutex::new(stdin.is_some().then(Vec::new)),
        wake: AtomicBool::new(false),
    });
    processes.insert(id.clone(), process.clone());
    std::thread::spawn(move || supervise(pid, stdin, stdout, stderr, &process, timeout));
    Ok(id)
}

fn supervise(
    #[cfg(unix)] pid: i32,
    #[cfg(windows)] pid: crate::windows_process::Process,
    mut stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: ChildStderr,
    process: &Managed,
    timeout: Duration,
) {
    use std::io::{Read, Write};
    #[cfg(unix)]
    use std::os::fd::AsRawFd;
    #[cfg(unix)]
    let (mut stdout, mut stderr) = (stdout, stderr);
    #[cfg(windows)]
    let (mut pid, mut stdout, mut stderr) = (
        pid,
        crate::windows_process::Pipe(stdout),
        crate::windows_process::Pipe(stderr),
    );
    let result = (|| -> io::Result<ProcessExit> {
        #[cfg(unix)]
        for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
            if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut buffer = [0; 8192];
        loop {
            if let Some(stdin) = &mut stdin {
                let mut input = process.input.lock().unwrap();
                if let Some(bytes) = input.as_mut().filter(|bytes| !bytes.is_empty()) {
                    match stdin.write(bytes) {
                        Ok(written) => {
                            bytes.drain(..written);
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => {
                            *input = None;
                        }
                    }
                }
            }
            for stream in [&mut stdout as &mut dyn Read, &mut stderr as &mut dyn Read] {
                for _ in 0..32 {
                    let count = match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => count,
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => return Err(err),
                    };
                    let mut output = process.output.lock().unwrap();
                    output.push_str(&String::from_utf8_lossy(&buffer[..count]));
                    if output.len() > 256 * 1024 {
                        let mut start = output.len() - 256 * 1024;
                        while !output.is_char_boundary(start) {
                            start += 1;
                        }
                        output.drain(..start);
                    }
                }
            }
            #[cfg(windows)]
            if let Some(status) = pid.child.try_wait()? {
                return Ok(ProcessExit {
                    summary: status.to_string(),
                    success: status.success(),
                });
            }
            #[cfg(unix)]
            {
                let mut code = 0;
                let reaped = unsafe { libc::waitpid(pid, &mut code, libc::WNOHANG) };
                if reaped == pid {
                    let status: std::process::ExitStatus =
                        std::os::unix::process::ExitStatusExt::from_raw(code);
                    return Ok(ProcessExit {
                        summary: status.to_string(),
                        success: status.success(),
                    });
                }
                if reaped == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            if process.stop.load(Ordering::Relaxed) {
                return Ok(ProcessExit {
                    summary: "stopped".into(),
                    success: false,
                });
            }
            if process.started.elapsed() >= timeout {
                return Ok(ProcessExit {
                    summary: "timed out".into(),
                    success: false,
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })();
    #[cfg(unix)]
    unsafe {
        libc::kill(-pid, libc::SIGKILL)
    };
    #[cfg(unix)]
    {
        let mut code = 0;
        loop {
            if unsafe { libc::waitpid(pid, &mut code, 0) } != -1
                || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                break;
            }
        }
    }
    #[cfg(windows)]
    drop(pid);
    *process.input.lock().unwrap() = None;
    let exit = result.unwrap_or_else(|err| ProcessExit {
        summary: err.to_string(),
        success: false,
    });
    process.wake.store(true, Ordering::Relaxed);
    *process.status.lock().unwrap() = Some(exit);
}

fn native_process(id: &str, workspace: Option<&Path>) -> io::Result<Arc<Managed>> {
    MANAGED
        .lock()
        .unwrap()
        .get(id)
        .filter(|process| workspace.is_none_or(|workspace| process.workspace == workspace))
        .cloned()
        .ok_or_else(|| io::Error::other("managed process not found"))
}

pub fn poll(id: &str, workspace: &Path) -> io::Result<String> {
    let process = native_process(id, Some(workspace))?;
    let status = process.status.lock().unwrap();
    let finished = status.is_some();
    let output = process.output.lock().unwrap();
    let report = format!(
        "{} · {}\n{output}",
        process.label,
        status
            .as_ref()
            .map_or("running", |state| state.summary.as_str())
    );
    let failed = status.as_ref().is_some_and(|state| !state.success);
    drop(output);
    drop(status);
    // Reading a finished report is observing the process, so it no longer
    // needs a completion wake-up. Clear it only after seeing the finish so a
    // process completing mid-poll still wakes the idle session.
    if finished {
        process.wake.store(false, Ordering::Relaxed);
    }
    if failed {
        return Err(io::Error::other(report));
    }
    Ok(report)
}

/// Current state, success and output of a process without acknowledging it.
/// The transcript watcher streams this into a command card, so it must not
/// clear the completion wake-up like poll does.
pub fn peek(id: &str, workspace: &Path) -> io::Result<(String, bool, String)> {
    let process = native_process(id, Some(workspace))?;
    let status = process.status.lock().unwrap();
    let (state, success) = status.as_ref().map_or_else(
        || ("running".to_owned(), true),
        |state| (state.summary.clone(), state.success),
    );
    drop(status);
    let output = process.output.lock().unwrap().clone();
    Ok((state, success, output))
}

/// Keep the final part of a long output. A wake-up notice only needs enough
/// context to recognize the result; poll_process carries the full report.
fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// Reports for processes that finished since the last observation, each
/// cleared from the wake set. An idle session uses these to wake the model
/// with the results; a process the model already polled never appears here.
pub fn completions(workspace: &Path) -> Vec<String> {
    let mut reports = Vec::new();
    let processes = MANAGED.lock().unwrap();
    for (id, process) in processes.iter() {
        if process.workspace != workspace || !process.wake.load(Ordering::Relaxed) {
            continue;
        }
        let finished = process.status.lock().unwrap();
        let Some(state) = finished.as_ref() else {
            continue;
        };
        let report = format!(
            "process {id} '{}' finished: {}\n{}",
            process.label,
            state.summary,
            tail(&process.output.lock().unwrap(), 4000)
        );
        process.wake.store(false, Ordering::Relaxed);
        reports.push(report);
    }
    reports
}

/// Managed processes in the workspace that have not finished yet. A session
/// with running commands is idle rather than completely finished.
pub fn running(workspace: &Path) -> usize {
    MANAGED
        .lock()
        .unwrap()
        .values()
        .filter(|process| process.workspace == workspace)
        .filter(|process| process.status.lock().unwrap().is_none())
        .count()
}

pub fn write_stdin(id: &str, workspace: &Path, input: &str) -> io::Result<String> {
    let process = native_process(id, Some(workspace))?;
    let mut queue = process.input.lock().unwrap();
    let bytes = queue
        .as_mut()
        .filter(|_| !process.stop.load(Ordering::Relaxed))
        .ok_or_else(|| {
            io::Error::other("process stdin is closed or interactive input was not enabled")
        })?;
    if input.len() > (64usize * 1024).saturating_sub(bytes.len()) {
        return Err(io::Error::other("process stdin queue is full"));
    }
    bytes.extend_from_slice(input.as_bytes());
    Ok(format!(
        "Queued {} bytes. Use poll_process to read output.",
        input.len()
    ))
}

pub fn stop(id: &str, workspace: Option<&Path>) -> io::Result<()> {
    native_process(id, workspace)?
        .stop
        .store(true, Ordering::Relaxed);
    Ok(())
}

pub fn workspace_list(workspace: &Path) -> String {
    let processes = MANAGED.lock().unwrap();
    let rows = processes
        .iter()
        .filter(|(_, process)| process.workspace == workspace)
        .map(|(id, process)| {
            let status = process.status.lock().unwrap();
            format!(
                "{id} {} · {}",
                process.label,
                status
                    .as_ref()
                    .map_or("running", |state| state.summary.as_str())
            )
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        "No managed processes in this workspace.".into()
    } else {
        rows.join("\n")
    }
}

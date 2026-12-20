//! A foreground launcher waits until the TUI exits or releases its console.
//! Reattachment uses a local named pipe. Crossterm caches the original input
//! handle, so the attaching process reads keys and forwards structured events.
use crossterm::event::{self, Event};
use std::os::windows::fs::OpenOptionsExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, WAIT_OBJECT_0},
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
    System::{
        Console::{AttachConsole, FreeConsole},
        Pipes::*,
        Threading::*,
    },
};

const RELEASE: &str = "EIRENE_WINDOWS_LAUNCHER";
const TICK: Duration = Duration::from_millis(20);

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub id: String,
    pub workspace: PathBuf,
    pub status: String,
}
pub struct Background {
    release: Option<OwnedHandle>,
    endpoint: Option<Endpoint>,
    detached: bool,
    attached: Option<File>,
    session: Option<String>,
    input: Vec<u8>,
}
struct Endpoint {
    path: PathBuf,
    id: String,
    pipe: File,
}

fn directory() -> io::Result<PathBuf> {
    Ok(crate::sessions::data_dir()?.join("windows-background"))
}
fn pipe_name(key: Uuid) -> String {
    format!(r"\\.\pipe\eirene-{key}")
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn broken() -> io::Error {
    io::Error::other("background session is no longer available")
}

impl Endpoint {
    fn open(id: &str) -> io::Result<Self> {
        let dir = directory()?;
        fs::create_dir_all(&dir)?;
        let key = Uuid::new_v4();
        let path = dir.join(format!("{id}.{key}"));
        let name = wide(&pipe_name(key));
        // The default Windows security descriptor restricts duplex access to
        // the creator and administrators. Reject remote pipe clients entirely.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                std::ptr::null(),
            )
        };
        if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let pipe = unsafe { File::from_raw_handle(handle) };
        File::create_new(&path)?;
        Ok(Self {
            path,
            id: id.into(),
            pipe,
        })
    }
    fn accept(&mut self, workspace: &Path, busy: bool) -> io::Result<bool> {
        let raw = self.pipe.as_raw_handle();
        if unsafe { ConnectNamedPipe(raw, std::ptr::null_mut()) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                if err.raw_os_error() == Some(232) {
                    unsafe { DisconnectNamedPipe(raw) };
                }
                return Ok(false);
            }
        }
        let mut action = [0];
        if self.pipe.read_exact(&mut action).is_err() {
            return Ok(false);
        }
        if action == [b'?'] {
            let row = Session {
                id: crate::sessions::short_id(&self.id),
                workspace: workspace.into(),
                status: if busy { "running" } else { "idle" }.into(),
            };
            let mut line = serde_json::to_vec(&row)?;
            line.push(b'\n');
            let _ = self.pipe.write_all(&line);
            // The peer closes the pipe after reading the response.
            return Ok(false);
        }
        let mut pid = 0;
        if action != [b'A']
            || unsafe { GetNamedPipeClientProcessId(raw, &mut pid) } == 0
            || unsafe { AttachConsole(pid) } == 0
        {
            let _ = self.pipe.write_all(b"N");
            return Ok(false);
        }
        Ok(true)
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn clients(prefix: &str) -> io::Result<Vec<(String, File)>> {
    let mut clients = vec![];
    let dir = match fs::read_dir(directory()?) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(clients),
        Err(e) => return Err(e),
    };
    for entry in dir {
        let entry = entry?;
        let name = entry.file_name();
        let Some((id, key)) = name.to_str().and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        if !id.starts_with(prefix) {
            continue;
        }
        let Ok(key) = Uuid::parse_str(key) else {
            continue;
        };
        if let Ok(file) = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION)
            .open(pipe_name(key))
        {
            clients.push((id.into(), file));
        }
    }
    Ok(clients)
}
fn response(pipe: &mut File) -> io::Result<Vec<u8>> {
    let start = Instant::now();
    let mut bytes = vec![0; 65536];
    loop {
        match crate::windows_process::read_available(pipe, &mut bytes) {
            Ok(0) => return Err(broken()),
            Ok(n) => {
                bytes.truncate(n);
                return Ok(bytes);
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(3) =>
            {
                std::thread::sleep(TICK)
            }
            Err(e) => return Err(e),
        }
    }
}
pub fn list(workspace: Option<&Path>) -> io::Result<Vec<Session>> {
    let mut rows = vec![];
    for (_, mut pipe) in clients("")? {
        if pipe.write_all(b"?").is_ok()
            && let Ok(reply) = response(&mut pipe)
            && let Ok(row) = serde_json::from_slice::<Session>(&reply)
            && workspace.is_none_or(|root| root == row.workspace)
        {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rows)
}
pub fn attach(id: &str) -> io::Result<bool> {
    let mut matching = clients(id)?;
    matching.sort_by_key(|(name, _)| name != id);
    if matching.len() > 1 && matching[0].0 != id {
        return Err(io::Error::other("ambiguous background session ID"));
    }
    let Some((_, mut pipe)) = matching.into_iter().next() else {
        return Ok(false);
    };
    pipe.write_all(b"A")?;
    if response(&mut pipe)? != b"A" {
        return Err(broken());
    }
    loop {
        let raw = pipe.as_raw_handle();
        if unsafe {
            PeekNamedPipe(
                raw,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            break;
        }
        if event::poll(TICK)? {
            let mut bytes = serde_json::to_vec(&event::read()?)?;
            bytes.push(b'\n');
            if pipe.write_all(&bytes).is_err() {
                break;
            }
        }
    }
    Ok(true)
}

impl Background {
    pub fn supervise() -> io::Result<Self> {
        let mut host = Self {
            release: None,
            endpoint: None,
            detached: false,
            attached: None,
            session: None,
            input: vec![],
        };
        if std::env::var_os("EIRENE_NO_DETACH").is_some() {
            return Ok(host);
        }
        if let Some(key) = std::env::var(RELEASE)
            .ok()
            .and_then(|s| Uuid::parse_str(&s).ok())
        {
            let name = wide(&format!(r"Local\eirene-{key}"));
            let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
            if !event.is_null() {
                host.release = Some(unsafe { OwnedHandle::from_raw_handle(event) });
                return Ok(host);
            }
        }
        let key = Uuid::new_v4();
        let name = wide(&format!(r"Local\eirene-{key}"));
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let release = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(std::env::args_os().skip(1))
            .env(RELEASE, key.to_string())
            .spawn()?;
        loop {
            if let Some(status) = child.try_wait()? {
                std::process::exit(status.code().unwrap_or(1))
            }
            if unsafe { WaitForSingleObject(release.as_raw_handle(), 50) } == WAIT_OBJECT_0 {
                std::process::exit(0)
            }
        }
    }
    pub fn prepare(&mut self, id: &str) -> io::Result<()> {
        if self.release.is_none() && self.attached.is_none() {
            return Err(io::Error::other("/bg is not available on this terminal"));
        }
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return Err(io::Error::other("invalid background session ID"));
        }
        self.endpoint = Some(Endpoint::open(id)?);
        self.session = Some(id.into());
        Ok(())
    }
    pub fn detach(&mut self) -> io::Result<()> {
        if self.endpoint.is_none()
            && let Some(id) = &self.session
        {
            self.endpoint = Some(Endpoint::open(id)?);
        }
        if unsafe { FreeConsole() } == 0 && self.attached.is_none() {
            return Err(io::Error::last_os_error());
        }
        self.detached = true;
        self.attached = None;
        self.input.clear();
        if let Some(release) = self.release.take() {
            unsafe { SetEvent(release.as_raw_handle()) };
        }
        Ok(())
    }
    pub fn is_detached(&self) -> bool {
        self.detached
    }
    pub fn lost_terminal(&mut self) -> bool {
        self.attached.as_ref().is_some_and(|file| unsafe {
            PeekNamedPipe(
                file.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == 0
        })
    }
    pub fn poll(&mut self, workspace: &Path, busy: bool) -> io::Result<bool> {
        if self.detached
            && let Some(endpoint) = &mut self.endpoint
            && endpoint.accept(workspace, busy)?
        {
            self.attached = Some(endpoint.pipe.try_clone()?);
            self.endpoint = None;
            self.detached = false;
            return Ok(true);
        }
        Ok(false)
    }
    pub fn ready(&mut self) -> io::Result<()> {
        if let Some(pipe) = &mut self.attached {
            pipe.write_all(b"A")?;
        }
        Ok(())
    }
    pub fn event(&mut self, wait: Duration) -> io::Result<Option<Event>> {
        let Some(pipe) = &mut self.attached else {
            return if event::poll(wait)? {
                event::read().map(Some)
            } else {
                Ok(None)
            };
        };
        let start = Instant::now();
        loop {
            if let Some(end) = self.input.iter().position(|b| *b == b'\n') {
                let event = serde_json::from_slice(&self.input[..end])?;
                self.input.drain(..=end);
                return Ok(Some(event));
            }
            if self.input.len() > 1024 * 1024 {
                return Err(io::Error::other("oversized console input"));
            }
            let mut bytes = [0; 8192];
            match crate::windows_process::read_available(pipe, &mut bytes) {
                Ok(0) => return Ok(None),
                Ok(n) => self.input.extend_from_slice(&bytes[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let left = wait.saturating_sub(start.elapsed());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    std::thread::sleep(TICK.min(left));
                }
                Err(_) => return Ok(None),
            }
        }
    }
}

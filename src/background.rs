use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Background {
    release: Option<File>,
    listener: Option<UnixListener>,
    connection: Option<UnixStream>,
    path: Option<PathBuf>,
    detached: bool,
}

fn directory(create: bool) -> io::Result<PathBuf> {
    let path = crate::sessions::data_dir()?.join("rust-background");
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "background socket directory must be private",
        ));
    }
    Ok(path)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub id: String,
    pub workspace: PathBuf,
    pub status: String,
}

fn probe(path: &Path) -> Option<Session> {
    let mut socket = UnixStream::connect(path).ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    socket.write_all(b"status\n").ok()?;
    decode_status(socket, path)
}

fn decode_status(socket: impl Read, path: &Path) -> Option<Session> {
    let mut row: Session = serde_json::from_reader(socket.take(65536)).ok()?;
    if path.file_stem()? != row.id.as_str() {
        return None;
    }
    row.id = crate::sessions::short_id(&row.id);
    Some(row)
}

pub fn list(workspace: Option<&Path>) -> io::Result<Vec<Session>> {
    let root = match directory(false) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut rows = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "sock")
            && let Some(row) = probe(&path)
            && workspace.is_none_or(|folder| folder == row.workspace)
        {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rows)
}

pub fn attach(id: &str) -> io::Result<bool> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Ok(false);
    }
    let directory = match directory(false) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut paths = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.strip_suffix(".sock")
                    .is_some_and(|name| name.starts_with(id))
            })
        })
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    paths.sort_by_key(|path| path.file_stem().is_none_or(|stem| stem != id));
    if paths.len() > 1 && paths[0].file_stem().is_none_or(|stem| stem != id) {
        return Err(io::Error::other("ambiguous background session ID"));
    }
    let Some(path) = paths.first() else {
        return Ok(false);
    };
    let mut socket = match UnixStream::connect(path) {
        Ok(socket) => socket,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let mut tty = [0u8; 1024];
    // ttyname_r writes a NUL-terminated device name into the provided buffer.
    let result = unsafe { libc::ttyname_r(0, tty.as_mut_ptr().cast(), tty.len()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let end = tty.iter().position(|byte| *byte == 0).unwrap_or(tty.len());
    socket.write_all(&tty[..end])?;
    socket.write_all(b"\n")?;
    let mut reply = [0];
    socket.read_exact(&mut reply)?;
    if reply[0] != b'A' {
        return Err(io::Error::other(
            "background session is already attached or could not open this terminal",
        ));
    }
    io::copy(&mut socket, &mut io::sink())?;
    Ok(true)
}

impl Background {
    // Called before the TUI starts any threads. The parent holds the foreground job
    // until the worker exits or explicitly releases the shell.
    pub fn supervise() -> io::Result<Self> {
        let mut host = Self {
            release: None,
            listener: None,
            connection: None,
            path: None,
            detached: false,
        };
        if std::env::var_os("EIRENE_NO_DETACH").is_some() {
            return Ok(host);
        }
        let (mut parent, child) = UnixStream::pair()?;
        // Only the child returns to Rust application code.
        let pid = unsafe { libc::fork() };
        match pid {
            -1 => Err(io::Error::last_os_error()),
            0 => {
                drop(parent);
                // Provider and tool children may still belong to the original foreground
                // process group when its terminal goes away.
                unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
                host.release = Some(File::from(std::os::fd::OwnedFd::from(child)));
                Ok(host)
            }
            _ => {
                drop(child);
                // A foreground shell command can receive terminal Ctrl-C. The
                // supervisor must stay alive while the UI handles that interrupt.
                unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
                let mut flag = [0];
                if parent.read_exact(&mut flag).is_ok() && flag[0] == b'D' {
                    unsafe { libc::_exit(0) };
                }
                let mut status = 0;
                loop {
                    if unsafe { libc::waitpid(pid, &mut status, 0) } >= 0 {
                        break;
                    }
                    if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        unsafe { libc::_exit(1) };
                    }
                }
                let code = if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    128 + libc::WTERMSIG(status)
                };
                unsafe { libc::_exit(code) };
            }
        }
    }

    pub fn prepare(&mut self, id: &str) -> io::Result<()> {
        if self.release.is_none() && self.connection.is_none() {
            return Err(io::Error::other("/bg is not available on this terminal"));
        }
        let path = directory(true)?.join(format!("{id}.sock"));
        if self.path.as_ref() == Some(&path) {
            return Ok(());
        }
        let listener = UnixListener::bind(&path)?;
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        if let Some(old) = self.path.replace(path) {
            let _ = fs::remove_file(old);
        }
        self.listener = Some(listener);
        Ok(())
    }

    pub fn detach(&mut self) -> io::Result<()> {
        let sink = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")?;
        if self.release.is_some() && unsafe { libc::setsid() } < 0 {
            return Err(io::Error::last_os_error());
        }
        replace_stdio(&sink)?;
        self.detached = true;
        self.connection = None;
        if let Some(mut release) = self.release.take() {
            let _ = release.write_all(b"D");
        }
        Ok(())
    }

    pub fn is_detached(&self) -> bool {
        self.detached
    }

    pub fn lost_terminal(&mut self) -> bool {
        self.connection.as_mut().is_some_and(|connection| {
            let mut probe = [0];
            !matches!(connection.read(&mut probe), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        })
    }

    pub fn poll(&mut self, workspace: &Path, busy: bool) -> io::Result<bool> {
        let Some(listener) = &self.listener else {
            return Ok(false);
        };
        let (mut connection, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error),
        };
        if !self.detached {
            let _ = connection.write_all(b"B");
            return Ok(false);
        }
        connection.set_read_timeout(Some(Duration::from_millis(250)))?;
        let mut name = Vec::new();
        let tty = (&connection).take(1024);
        let read = BufReader::new(tty).read_until(b'\n', &mut name);
        if read.is_ok() && name == b"status\n" {
            if let Some(path) = &self.path {
                let _ = write_status(&connection, path, workspace, busy);
            }
            return Ok(false);
        }
        let opened = read.and_then(|_| {
            if name.pop() != Some(b'\n') || !name.starts_with(b"/dev/") {
                return Err(io::Error::other("invalid terminal path"));
            }
            use std::os::unix::ffi::OsStrExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(Path::new(std::ffi::OsStr::from_bytes(&name)))?;
            if unsafe { libc::isatty(file.as_raw_fd()) } != 1 {
                return Err(io::Error::other("attachment requires a terminal"));
            }
            Ok(file)
        });
        let Ok(file) = opened else {
            let _ = connection.write_all(b"B");
            return Ok(false);
        };
        if connection.write_all(b"A").is_err() {
            return Ok(false);
        }
        connection.set_nonblocking(true)?;
        replace_stdio(&file)?;
        self.detached = false;
        self.connection = Some(connection);
        Ok(true)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

fn replace_stdio(file: &File) -> io::Result<()> {
    for fd in 0..=2 {
        if unsafe { libc::dup2(file.as_raw_fd(), fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn write_status(output: impl Write, path: &Path, workspace: &Path, busy: bool) -> io::Result<()> {
    let id = path
        .file_stem()
        .ok_or_else(|| io::Error::other("missing session ID"))?;
    serde_json::to_writer(
        output,
        &Session {
            id: id.to_string_lossy().into_owned(),
            workspace: workspace.to_owned(),
            status: if busy { "running" } else { "idle" }.into(),
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_accepts_matching_status_and_excludes_busy_or_stale_sockets() {
        let path = Path::new("9581c355-a44e-4d5a-bf81-48c05c530e23.sock");
        let workspace = Path::new("/workspace");
        for busy in [true, false] {
            let mut response = Vec::new();
            write_status(&mut response, path, workspace, busy).unwrap();
            let row = decode_status(response.as_slice(), path).unwrap();
            assert_eq!(row.id, "9581c355");
            assert_eq!(row.workspace, workspace);
            assert_eq!(row.status, if busy { "running" } else { "idle" });
            assert!(decode_status(response.as_slice(), Path::new("other.sock")).is_none());
        }
        assert!(decode_status(&b"B"[..], path).is_none());
        assert!(decode_status(io::empty(), path).is_none());
    }
}

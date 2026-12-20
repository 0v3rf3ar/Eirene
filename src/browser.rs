//! Launch each web link independently, without a shell or shared URL state.
use std::io;

pub fn open(url: &str) -> io::Result<()> {
    validate(url)?;
    launch(url)
}

fn validate(url: &str) -> io::Result<()> {
    if url.split_once("://").is_some_and(|(scheme, rest)| {
        (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            && !rest.is_empty()
            && !rest.starts_with(['/', '?', '#'])
    }) && !url.contains(|c: char| c.is_control() || c.is_whitespace() || c == '"')
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid web URL",
        ))
    }
}

#[cfg(windows)]
fn launch(url: &str) -> io::Result<()> {
    use std::ptr::null;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide: Vec<u16> = url.encode_utf16().chain([0]).collect();
    // SAFETY: wide is NUL terminated and alive for the call. Null verb selects
    // the registered default handler. There are no command-line parameters.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            null(),
            wide.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        return Err(io::Error::other(format!(
            "Browser launch failed ({result})"
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn launch(url: &str) -> io::Result<()> {
    open_external(url.as_ref())
}

#[cfg(unix)]
pub fn open_external(target: &std::ffi::OsStr) -> io::Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    spawn_link_opener(std::process::Command::new(opener).arg(target))
}

pub fn spawn_link_opener(command: &mut std::process::Command) -> io::Result<()> {
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn accepts_web_links_only() {
        for url in [
            "https://example.org/login?state=a%20b&redirect_uri=http%3A%2F%2Flocalhost",
            "http://127.0.0.1:12345/gallery/",
            "https://192.168.1.1:56789/pair/#token",
        ] {
            super::validate(url).unwrap();
        }
        for url in [
            "file:///tmp/x",
            "--help",
            "https:///",
            "http://a\n",
            "http://a\0b",
        ] {
            assert!(super::validate(url).is_err());
        }
    }
}

#[cfg(windows)]
pub fn open_external(target: &std::ffi::OsStr) -> io::Result<()> {
    let path = std::path::Path::new(target);
    if let Some(url) = target
        .to_str()
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
    {
        return open(url);
    }
    // Never execute a workspace file through its registered shell verb.
    let editor = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?,
    )
    .join("System32/notepad.exe");
    spawn_link_opener(std::process::Command::new(editor).arg(path.canonicalize()?))
}

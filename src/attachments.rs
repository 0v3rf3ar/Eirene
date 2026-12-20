use crate::{providers::ToolResult, sessions, storage};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub(crate) fn path(id: &str) -> io::Result<PathBuf> {
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid attachment ID"));
    }
    Ok(sessions::data_dir()?
        .join("attachments")
        .join(format!("{id}.bin")))
}

fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" | "md" | "rs" | "toml" | "csv" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn store(name: &str, data: &[u8], limit: usize) -> io::Result<Value> {
    if data.len() > limit {
        return Err(io::Error::other(
            "attachment exceeds the configured size limit",
        ));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let target = path(&id)?;
    fs::create_dir_all(target.parent().unwrap())?;
    storage::replace(&target, data, || Ok(()))?;
    Ok(json!({"id":id,"name":name,"size":data.len(),"mime_type":mime(name)}))
}

pub fn remote_file(name: &str, encoded: &str) -> io::Result<Value> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(200)
        .collect();
    if name.is_empty() || encoded.len() > 2_796_204 {
        return Err(io::Error::other("Invalid attachment or file exceeds 2 MiB"));
    }
    let bytes = STANDARD.decode(encoded).map_err(io::Error::other)?;
    store(
        &name,
        &bytes,
        crate::config::Config::load()?
            .attachment_limit()
            .min(2 * 1024 * 1024),
    )
}

fn dropped(value: &str, workspace: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let value = value.trim_matches('"');
    let decoded;
    let value = if let Some(uri) = value.strip_prefix("file://") {
        let uri = uri
            .strip_prefix("localhost/")
            .map_or(uri.to_owned(), |path| format!("/{path}"));
        if !uri.starts_with('/') || uri.contains(['?', '#']) {
            return None;
        }
        let mut bytes = Vec::new();
        let mut chars = uri.as_bytes().iter().copied();
        while let Some(byte) = chars.next() {
            if byte == b'%' {
                let high = (chars.next()? as char).to_digit(16)?;
                let low = (chars.next()? as char).to_digit(16)?;
                bytes.push((high * 16 + low) as u8);
            } else {
                bytes.push(byte);
            }
        }
        decoded = String::from_utf8(bytes).ok()?;
        decoded.as_str()
    } else {
        value
    };
    #[cfg(windows)]
    let value = value
        .strip_prefix('/')
        .filter(|v| Path::new(v).is_absolute())
        .unwrap_or(value);
    if !(cfg!(windows) && Path::new(value).is_absolute())
        && !value.starts_with(['/', '~'])
        && !value.starts_with("./")
        && !value.starts_with("../")
    {
        return None;
    }
    let path = sessions::expand_home(PathBuf::from(value)).ok()?;
    let path = workspace.join(path).canonicalize().ok()?;
    path.is_file().then_some(path)
}

pub fn paste(workspace: &Path, mut text: Option<String>, remaining: usize) -> io::Result<Value> {
    let limit = crate::config::Config::load()?.attachment_limit();
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    if text.is_none() {
        #[cfg(windows)]
        {
            let mut command = Command::new(crate::sandbox::powershell_path()?);
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                r#"
           Add-Type -AssemblyName System.Windows.Forms
           $clip=[System.Windows.Forms.Clipboard]
           if ($clip::ContainsImage()) {
               $bitmap=$clip::GetImage()
               $stream=New-Object System.IO.MemoryStream
               $bitmap.Save($stream,[System.Drawing.Imaging.ImageFormat]::Png)
               $stream.WriteTo([Console]::OpenStandardOutput())
           } else {
               [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
               [Console]::Write($clip::GetText())
           }
           "#,
            ]);
            let bytes = crate::routines::scheduler::checked_bytes(
                &mut command,
                Duration::from_secs(8),
                limit + 1,
            )?;
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                if remaining == 0 {
                    warnings.push("attach up to 10 files per message".into())
                } else {
                    files.push(store("clipboard.png", &bytes, limit)?);
                }
            } else {
                text = String::from_utf8(bytes).ok();
            }
        }
        #[cfg(unix)]
        {
            let mut commands = Vec::new();
            if cfg!(target_os = "macos") {
                commands.push(("pngpaste", vec!["-"]));
            } else {
                if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    commands.push(("wl-paste", vec!["--type", "image/png"]));
                }
                if std::env::var_os("DISPLAY").is_some() {
                    commands.push((
                        "xclip",
                        vec!["-selection", "clipboard", "-t", "image/png", "-o"],
                    ));
                }
            }
            let mut image = false;
            for (program, args) in commands {
                if let Ok(bytes) = crate::routines::scheduler::checked_bytes(
                    Command::new(program).args(args),
                    Duration::from_secs(3),
                    limit + 1,
                ) && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                {
                    image = true;
                    if remaining == 0 {
                        warnings.push("attach up to 10 files per message".into());
                    } else {
                        match store("clipboard.png", &bytes, limit) {
                            Ok(file) => files.push(file),
                            Err(err) => warnings.push(err.to_string()),
                        }
                    }
                    break;
                }
            }
            if !image {
                let mut command = if cfg!(target_os = "macos") {
                    Command::new("pbpaste")
                } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    let mut command = Command::new("wl-paste");
                    command.args(["--no-newline", "--type", "text"]);
                    command
                } else {
                    let mut command = Command::new("xclip");
                    command.args(["-selection", "clipboard", "-t", "UTF8_STRING", "-o"]);
                    command
                };
                text = crate::routines::scheduler::checked_bytes(
                    &mut command,
                    Duration::from_secs(3),
                    64 * 1024,
                )
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok());
            }
        }
    }
    if let Some(raw) = &text {
        let raw = raw.trim();
        let paths = if let Some(single) = dropped(raw, workspace) {
            Some(vec![single])
        } else {
            crate::tui::editor_arguments(raw).and_then(|parts| {
                parts
                    .iter()
                    .map(|part| dropped(part, workspace))
                    .collect::<Option<Vec<_>>>()
            })
        };
        if let Some(paths) = paths.filter(|paths| !paths.is_empty()) {
            text = None;
            let mut seen = std::collections::HashSet::new();
            for file in paths.into_iter().filter(|file| seen.insert(file.clone())) {
                if files.len() >= remaining {
                    warnings.push("attach up to 10 files per message".into());
                    break;
                }
                let result = (|| {
                    #[cfg(unix)]
                    use std::os::unix::fs::OpenOptionsExt;
                    #[cfg(unix)]
                    let file_handle = fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&file)?;
                    #[cfg(windows)]
                    let file_handle = {
                        use std::os::windows::fs::OpenOptionsExt;
                        fs::OpenOptions::new().read(true).custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT).open(&file)?
                    };
                    if !file_handle.metadata()?.is_file() {
                        return Err(io::Error::other("attachment must be a regular file"));
                    }
                    let mut data = Vec::new();
                    file_handle
                        .take((limit + 1) as u64)
                        .read_to_end(&mut data)?;
                    store(
                        &file.file_name().unwrap_or_default().to_string_lossy(),
                        &data,
                        limit,
                    )
                })();
                match result {
                    Ok(file) => files.push(file),
                    Err(err) => warnings.push(err.to_string()),
                }
            }
        }
    }
    Ok(json!({"files":files,"warnings":warnings,"text":text}))
}

pub fn manifest(files: &[Value]) -> io::Result<Option<String>> {
    let rows = files
        .iter()
        .filter_map(|file| {
            Some(format!(
                "- {}: attachment_id={}, {} bytes, {}",
                file["name"].as_str()?,
                file["id"].as_str()?,
                file["size"].as_u64()?,
                file["mime_type"].as_str()?
            ))
        })
        .collect::<Vec<_>>();
    Ok((!rows.is_empty()).then(|| {
        format!(
            "\n\nAttached files (use read_attachment):\n{}",
            rows.join("\n")
        )
    }))
}

pub fn read(args: &Value, files: &[Value]) -> io::Result<ToolResult> {
    let id = args["attachment_id"]
        .as_str()
        .or(args["id"].as_str())
        .unwrap_or("");
    let result = (|| {
        let file = files
            .iter()
            .find(|file| file["id"] == id)
            .ok_or_else(|| io::Error::other("attachment is not in this session"))?;
        let name = file["name"].as_str().unwrap_or("attachment");
        let kind = file["mime_type"]
            .as_str()
            .unwrap_or("application/octet-stream");
        let encoding = args["encoding"].as_str().unwrap_or("auto");
        if !matches!(encoding, "auto" | "text" | "base64") {
            return Err(io::Error::other("expected auto, text or base64"));
        }
        let mut input = fs::File::open(path(id)?)?;
        let size = input.metadata()?.len();
        if encoding == "auto"
            && matches!(
                kind,
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            )
            && size <= 10_000_000
        {
            let mut bytes = Vec::new();
            input.take(10_000_000).read_to_end(&mut bytes)?;
            return Ok(ToolResult {
                output: format!("Loaded attached image {name}."),
                error: false,
                image: Some(json!({"mime_type":kind,"data":STANDARD.encode(bytes)})),
            });
        }
        let start = args["offset"].as_u64().unwrap_or(0).min(size);
        input.seek(SeekFrom::Start(start))?;
        let mut chunk = Vec::new();
        input
            .take(args["limit"].as_u64().unwrap_or(4096).clamp(4, 8192))
            .read_to_end(&mut chunk)?;
        let mut end = start + chunk.len() as u64;
        let body = match std::str::from_utf8(&chunk) {
            Ok(text) if encoding != "base64" && !chunk.contains(&0) => text.to_owned(),
            Err(err)
                if encoding != "base64"
                    && err.error_len().is_none()
                    && end < size
                    && err.valid_up_to() > 0
                    && !chunk.contains(&0) =>
            {
                end = start + err.valid_up_to() as u64;
                String::from_utf8_lossy(&chunk[..err.valid_up_to()]).into_owned()
            }
            _ if encoding == "text" => {
                return Err(io::Error::other("attachment is binary; request base64"));
            }
            _ => format!("(base64) {}", STANDARD.encode(&chunk)),
        };
        Ok(ToolResult {
            output: format!("Attachment {name}: bytes {start}-{end} of {size}\n{body}"),
            error: false,
            image: None,
        })
    })();
    Ok(result.unwrap_or_else(|err: io::Error| ToolResult {
        output: err.to_string(),
        error: true,
        image: None,
    }))
}

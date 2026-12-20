use super::*;
use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, ChildStdin, Stdio},
    sync::mpsc,
    time::Instant,
};

/// Read one Content-Length framed JSON-RPC message from a language server.
fn read_frame(input: &mut impl BufRead) -> io::Result<Value> {
    let mut length = None;
    for _ in 0..16 {
        let mut line = String::new();
        if input.take(4096).read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "language server closed its connection",
            ));
        }
        if matches!(line.as_str(), "\r\n" | "\n") {
            let length = length
                .filter(|length| *length <= 16 * 1024 * 1024)
                .ok_or_else(|| io::Error::other("invalid language server message length"))?;
            let mut bytes = vec![0; length];
            input.read_exact(&mut bytes)?;
            return Ok(serde_json::from_slice(&bytes)?);
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    Err(io::Error::other("invalid language server frame header"))
}

pub(super) fn specs() -> [Value; 2] {
    [
        json!({"name":"language_diagnostics","description":"Get diagnostics for a workspace file from its installed language server.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}),
        json!({"name":"symbol_info","description":"Get a definition or references for a symbol in a workspace file.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"name":{"type":"string"},"line":{"type":"integer"},"column":{"type":"integer"},"kind":{"type":"string","enum":["definition","references"]}},"required":["path"]}}),
    ]
}

pub(super) fn available() -> bool {
    ["file.rs", "file.ts", "file.py", "file.go", "file.c"]
        .iter()
        .filter_map(|path| server(Path::new(path)).ok())
        .any(|(_, command)| scheduler::find(command[0]).is_some())
}

fn server(path: &Path) -> io::Result<(&'static str, &'static [&'static str])> {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "rs" => Ok(("rust", &["rust-analyzer"])),
        "ts" => Ok(("typescript", &["typescript-language-server", "--stdio"])),
        "tsx" => Ok((
            "typescriptreact",
            &["typescript-language-server", "--stdio"],
        )),
        "js" => Ok(("javascript", &["typescript-language-server", "--stdio"])),
        "jsx" => Ok((
            "javascriptreact",
            &["typescript-language-server", "--stdio"],
        )),
        "py" | "pyi" => Ok(("python", &["pyright-langserver", "--stdio"])),
        "go" => Ok(("go", &["gopls"])),
        "c" | "h" => Ok(("c", &["clangd"])),
        "cc" | "cpp" | "hpp" => Ok(("cpp", &["clangd"])),
        _ => Err(error("no language server mapping for this file")),
    }
}

fn uri(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| error("language server path must be UTF-8"))?;
    let encoded = path
        .split('/')
        .map(crate::providers::percent_encode)
        .collect::<Vec<_>>()
        .join("/");
    Ok(format!("file://{encoded}"))
}

pub(super) fn call(
    name: &str,
    args: &Value,
    workspace: &Path,
    deadline: Instant,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let path = crate::workspace_path::resolve(
        workspace,
        args["path"].as_str().unwrap_or_default(),
        false,
    )?;
    let (language, argv) = server(&path)?;
    let executable = scheduler::find(argv[0])
        .ok_or_else(|| error(format!("install {} to use this language tool", argv[0])))?;
    let mut command = native_tools::isolated(workspace, false)?;
    command.arg(executable).args(&argv[1..]);
    let deadline = deadline.min(Instant::now() + Duration::from_secs(25));
    let mut lsp = Client::open(command, deadline, cancel)?;
    let root = uri(workspace)?;
    let initial = lsp.request("initialize",json!({"processId":std::process::id(),"rootUri":root,
        "capabilities":{"textDocument":{"publishDiagnostics":{"relatedInformation":false},"diagnostic":{}}},
        "workspaceFolders":[{"uri":root,"name":workspace.file_name().and_then(|name| name.to_str()).unwrap_or("workspace")}]}))?;
    lsp.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}))?;
    let document = uri(&path)?;
    let mut text = String::new();
    super::native_tools::open_workspace_path(workspace, &path)?
        .take(2_000_001)
        .read_to_string(&mut text)?;
    if text.len() > 2_000_000 {
        return Err(error("file exceeds language tool size limit"));
    }
    lsp.send(
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":
        {"uri":document,"languageId":language,"version":1,"text":text}}}),
    )?;
    let value = if name == "language_diagnostics" {
        if initial["capabilities"]["diagnosticProvider"].is_object() {
            lsp.request(
                "textDocument/diagnostic",
                json!({"textDocument":{"uri":document}}),
            )?["items"]
                .clone()
        } else {
            loop {
                let row = lsp.receive()?;
                if row["method"] == "textDocument/publishDiagnostics"
                    && row["params"]["uri"] == document
                {
                    break row["params"]["diagnostics"].clone();
                }
                lsp.server_request(&row)?;
            }
        }
    } else {
        let (line, column) = position(&text, args)?;
        let references = args["kind"] == "references";
        let mut params =
            json!({"textDocument":{"uri":document},"position":{"line":line,"character":column}});
        if references {
            params["context"] = json!({"includeDeclaration":true});
        }
        lsp.request(
            if references {
                "textDocument/references"
            } else {
                "textDocument/definition"
            },
            params,
        )?
    };
    Ok(serde_json::to_string_pretty(&value)?
        .chars()
        .take(24_000)
        .collect())
}

fn position(text: &str, args: &Value) -> io::Result<(usize, usize)> {
    if let Some(line) = args["line"]
        .as_u64()
        .and_then(|line| line.checked_sub(1))
        .and_then(|line| usize::try_from(line).ok())
    {
        let column = args["column"].as_u64().unwrap_or(1).saturating_sub(1);
        return Ok((line, usize::try_from(column).map_err(io::Error::other)?));
    }
    let name = args["name"]
        .as_str()
        .filter(|name| !name.is_empty() && name.len() <= 250)
        .ok_or_else(|| error("supply a symbol name or a one-based line and column"))?;
    let symbol =
        regex::Regex::new(&format!(r"\b{}\b", regex::escape(name))).map_err(io::Error::other)?;
    for (index, line) in text.lines().enumerate() {
        if let Some(found) = symbol.find(line) {
            return Ok((index, line[..found.start()].encode_utf16().count()));
        }
    }
    Err(error("symbol not found in the requested file"))
}

struct Client<'a> {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Value>,
    id: u64,
    deadline: Instant,
    cancel: Option<&'a crate::cancellation::Cancellation>,
}

impl<'a> Client<'a> {
    fn open(
        mut command: Command,
        deadline: Instant,
        cancel: Option<&'a crate::cancellation::Cancellation>,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        use crate::windows_process::ProcessGroup;
        #[cfg(unix)]
        use std::os::unix::process::CommandExt;
        let mut child = command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let (send, output) = mpsc::sync_channel(32);
        std::thread::spawn(move || {
            while let Ok(frame) = read_frame(&mut reader) {
                if send.send(frame).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
            id: 0,
            deadline,
            cancel,
        })
    }
    fn send(&mut self, value: Value) -> io::Result<()> {
        let value = serde_json::to_vec(&value)?;
        write!(self.input, "Content-Length: {}\r\n\r\n", value.len())?;
        self.input.write_all(&value)?;
        self.input.flush()
    }
    fn receive(&self) -> io::Result<Value> {
        loop {
            if let Some(cancel) = self.cancel {
                cancel.check()?;
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(error("language server timed out"));
            }
            match self
                .output
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(row) => return Ok(row),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(error("language server disconnected"));
                }
            }
        }
    }
    fn server_request(&mut self, row: &Value) -> io::Result<()> {
        if row["method"].is_string() && !row["id"].is_null() {
            let reply = if row["method"] == "workspace/configuration" {
                json!({"jsonrpc":"2.0","id":row["id"],"result":vec![Value::Null;row["params"]["items"].as_array().map_or(0,Vec::len).min(256)]})
            } else {
                json!({"jsonrpc":"2.0","id":row["id"],"error":{"code":-32601,"message":"Request unavailable"}})
            };
            self.send(reply)?;
        }
        Ok(())
    }
    fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))?;
        loop {
            let row = self.receive()?;
            if row["id"] == self.id && row["method"].is_null() {
                if row["error"].is_object() {
                    return Err(error(format!("language server rejected {method}")));
                }
                return Ok(row["result"].clone());
            }
            self.server_request(&row)?;
        }
    }
}
impl Drop for Client<'_> {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = self.child.kill();
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_utf16_character_offsets_in_symbol_queries() {
        assert_eq!(
            position("first line\n🦀 subject", &json!({"name":"subject"})).unwrap(),
            (1, 3)
        );
        assert_eq!(position("", &json!({"line":4,"column":8})).unwrap(), (3, 7));
    }
}

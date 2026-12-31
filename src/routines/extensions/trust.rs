use super::*;
use openssl::sha::Sha256;
use std::io::Read;

pub(super) fn launch(d: &Value, cwd: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let working = cwd.join(d["cwd"].as_str().unwrap_or("")).canonicalize()?;
    let argv = stdio_argv(d)?;
    let name = argv[0];
    let path = if Path::new(name).components().count() > 1 {
        Some(working.join(crate::sessions::expand_home(name.into())?))
    } else {
        #[cfg(unix)]
        let result = mac_mcp_command(name, d["env"]["PATH"].as_str(), &working);
        #[cfg(windows)]
        let result = {
            let path = d["env"]["PATH"]
                .as_str()
                .map(std::ffi::OsString::from)
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            std::env::split_paths(&path)
                .flat_map(|dir| {
                    [
                        working.join(&dir).join(name),
                        working.join(dir).join(format!("{name}.exe")),
                    ]
                })
                .find(|p| p.is_file())
        };
        result
    }
    .ok_or_else(|| error("MCP executable is not on PATH"))?;
    Ok((working, path))
}

fn config_id(d: &Value, cwd: &Path) -> io::Result<String> {
    Ok(
        openssl::sha::sha256(&serde_json::to_vec(&(workspace_key(cwd), d))?)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn fingerprint(d: &Value, cwd: &Path) -> io::Result<Value> {
    let mut hash = Sha256::new();
    hash.update(&serde_json::to_vec(&(workspace_key(cwd), d))?);
    if !d["url"].is_string() {
        let (working, exe) = launch(d, cwd)?;
        hash.update(&serde_json::to_vec(&(&working, &exe))?);
        let argv = stdio_argv(d)?;
        for (i, path) in std::iter::once(exe)
            .chain(argv.iter().skip(1).map(|a| working.join(a)))
            .enumerate()
        {
            if i > 0 && !path.is_file() {
                continue;
            }
            let resolved = path.canonicalize()?;
            if !resolved.is_file() {
                return Err(error("Expected regular MCP executable"));
            }
            let mut f = fs::File::open(&resolved)?;
            let mut file = Sha256::new();
            let mut buf = [0; 65536];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                file.update(&buf[..n]);
            }
            hash.update(&serde_json::to_vec(&(i, resolved))?);
            hash.update(&file.finish());
        }
    }
    Ok(
        json!({"config":config_id(d,cwd)?,"launch":hash.finish().iter().map(|b|format!("{b:02x}")).collect::<String>()}),
    )
}

pub(super) fn annotate(
    config: &crate::config::Config,
    d: &mut Value,
    cwd: &Path,
    enabled: &mut bool,
) {
    d.as_object_mut().unwrap().remove("_native_trusted");
    let stored = &config.extension("native_mcp_trust")[d["_name"].as_str().unwrap()];
    let trusted = d["_plugin_untrusted"] != true
        && config_id(d, cwd).is_ok_and(|key| stored["config"] == key)
        && fingerprint(d, cwd).is_ok_and(|id| id == *stored);
    d["_native_trusted"] = json!(trusted);
    *enabled &= trusted;
}

pub fn review(d: &Value, cwd: &Path) -> io::Result<(String, Value)> {
    if d["_plugin_untrusted"] == true {
        return Err(error("Trust the plugin first"));
    }
    let mut raw = d.clone();
    raw.as_object_mut().unwrap().remove("_native_trusted");
    let id = fingerprint(&raw, cwd)?;
    let (dir, command) = if let Some(url) = d["url"].as_str() {
        (cwd.to_owned(), format!("{url:?}"))
    } else {
        let (dir, exe) = launch(d, cwd)?;
        (dir, format!("{exe:?} {:?}", &stdio_argv(d)?[1..]))
    };
    let keys = d["env"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .collect::<Vec<_>>();
    let (target, risk) = if d["url"].is_string() {
        (
            "Endpoint",
            "Enabling connects to an external service. It receives tool inputs, any files or data you send and configured authentication. It can retain or share data and act on linked accounts with the permissions you granted.",
        )
    } else {
        (
            "Command",
            "Enabling runs this program outside the sandbox with your account permissions. It can read, change or delete files, access credentials, run other programs and send data over the network. A malicious server could compromise your account.",
        )
    };
    let env = if keys.is_empty() {
        "none".to_owned()
    } else {
        format!("{keys:?} (values hidden)")
    };
    Ok((
        format!(
            "Server  {}   Source  {}\n{risk}\nEirene’s command restrictions do not limit the server. Only proceed if you trust this configuration and its source.\n{target}  {command}\nWorking directory  {dir:?}\nEnvironment  {env}\nTrust and Enable saves approval for this workspace. Eirene can start or connect automatically and offer its tools to the model.\nTrust Only saves approval and leaves the server disabled. Cancel keeps the current settings.\nUse /mcp revoke NAME to stop future access. Revoking cannot undo past actions or retrieve shared data.",
            d["_name"], d["_origin"]
        ),
        id,
    ))
}

pub fn save(name: &str, id: Option<Value>, enabled: bool) -> io::Result<()> {
    crate::config::Config::edit_extensions(|ext| {
        let map = crate::mcp::extension_map(ext, "native_mcp_trust")?;
        if let Some(id) = id {
            map.insert(name.into(), id);
        } else {
            map.remove(name);
        }
        crate::mcp::extension_map(ext, "mcp_enabled")?.insert(name.into(), json!(enabled));
        Ok(())
    })
}

pub fn check(d: &Value, cwd: &Path) -> io::Result<()> {
    let name = d["_name"]
        .as_str()
        .ok_or_else(|| error("Unknown MCP identity"))?;
    if !selected_servers(Some(cwd), Some(name))?
        .get(name)
        .is_some_and(|(current, on)| *on && current == d)
    {
        return Err(error("MCP server requires native trust and enablement"));
    }
    Ok(())
}

// Keep a handle to the actual child. A PID alone could be recycled after exit.
#[cfg(windows)]
type ServerProcess = crate::windows_process::Process;
#[cfg(unix)]
type ServerProcess = Child;

pub(super) struct Monitored(std::sync::Arc<std::sync::Mutex<Option<ServerProcess>>>);

impl Monitored {
    pub(super) fn new(child: Child, d: &Value) -> io::Result<Self> {
        #[cfg(windows)]
        let child = ServerProcess::new(child)?;
        let owner = Self(std::sync::Arc::new(std::sync::Mutex::new(Some(child))));
        let weak = std::sync::Arc::downgrade(&owner.0);
        let name = d["_name"]
            .as_str()
            .ok_or_else(|| error("Missing MCP name"))?
            .to_owned();
        let approved = crate::config::Config::load()?.extension("native_mcp_trust")[&name].clone();
        std::thread::Builder::new()
            .name("mcp-revocation".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let Some(handle) = weak.upgrade() else { return };
                    if !crate::config::Config::load().is_ok_and(|c| {
                        approved.is_object()
                            && c.extension("native_mcp_trust")[&name] == approved
                            && c.extension("mcp_enabled")[&name] == true
                    }) {
                        Self::stop(&handle);
                        return;
                    }
                }
            })?;
        Ok(owner)
    }
    fn stop(handle: &std::sync::Mutex<Option<ServerProcess>>) {
        let process = handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        #[cfg(windows)]
        drop(process);
        #[cfg(unix)]
        if let Some(mut child) = process {
            // Both launch sites start a fresh group. Taking the unreaped
            // child once prevents a second signal after PID reuse.
            if let Ok(pid) = i32::try_from(child.id())
                && pid > 1
            {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Drop for Monitored {
    fn drop(&mut self) {
        Self::stop(&self.0)
    }
}

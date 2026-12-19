use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs, io,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const LABEL: &str = "⧉ Artifacts";
const MAX_HTML: usize = 4 * 1024 * 1024;
const MAX_STATE: usize = 256 * 1024;
const POLICY: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; base-uri 'none'; form-action 'none'";
const BRIDGE: &str = r#"<script>
let artifactRequest = 0;
const artifactPending = new Map();
addEventListener('message', event => {
  if (event.source !== parent || !artifactPending.has(event.data?.id)) return;
  const [resolve, reject] = artifactPending.get(event.data.id);
  artifactPending.delete(event.data.id);
  if (event.data.ok) resolve(event.data.value);
  else reject(new Error('Artifact state is unavailable'));
});
function artifactState(op, value) {
  return new Promise((resolve, reject) => {
    const id = ++artifactRequest;
    artifactPending.set(id, [resolve, reject]);
    parent.postMessage({id, op, value}, '*');
  });
}
addEventListener('message', event => {
  if (event.source === parent && (event.data?.theme === 'light' || event.data?.theme === 'dark')) {
    document.documentElement.dataset.theme = event.data.theme;
    document.documentElement.style.colorScheme = event.data.theme;
  }
});
window.eireneArtifact = {load: () => artifactState('load'), save: value => artifactState('save', value)};
</script>"#;

#[derive(Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: Uuid,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<Icon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon_path: Option<String>,
    pub session: String,
    #[serde(default)]
    pub last_session: String,
    pub workspace: String,
    pub provider: String,
    pub model: String,
    pub revision: u64,
    pub created: u64,
    pub updated: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Icon {
    Library,
    Document,
    Image,
    Chart,
    Calendar,
    Code,
    Calculator,
    Game,
    Music,
    Map,
    Book,
    Checklist,
    Tool,
}

impl Icon {
    fn svg(self) -> String {
        let path = match self {
            Self::Library => "M12 2 2 7l10 5 10-5-10-5ZM2 12l10 5 10-5M2 17l10 5 10-5",
            Self::Document => "M6 3h8l4 4v14H6zM14 3v5h4M9 12h6m-6 4h6",
            Self::Image => "M3 5h18v14H3zM3 16l5-5 4 4 3-3 6 5M16 9h.01",
            Self::Chart => "M4 4v16h16M8 16v-4m4 4V8m4 8v-6",
            Self::Calendar => "M4 6h16v14H4zM8 4v4m8-4v4M4 10h16m-11 4h2m2 0h2",
            Self::Code => "m8 7-5 5 5 5m8-10 5 5-5 5m-2-12-4 14",
            Self::Calculator => "M6 3h12v18H6zM9 7h6m-6 5h.01m6 0h.01M9 16h.01m6 0h.01",
            Self::Game => {
                "M8 8h8c2 0 3 1 4 4l1 4c.5 2-1 3-3 2l-3-2H9l-3 2c-2 1-3.5 0-3-2l1-4c1-3 2-4 4-4zM8 10v4m-2-2h4m5-1h.01m3 2h.01"
            }
            Self::Music => "M9 17V6l10-2v11M9 17c0 2-5 3-5 1s5-3 5-1zm10-2c0 2-5 3-5 1s5-3 5-1z",
            Self::Map => "m3 6 6-2 6 2 6-2v14l-6 2-6-2-6 2zM9 4v14m6-12v14",
            Self::Book => "M12 6c-3-2-6-2-9-1v14c3-1 6-1 9 1 3-2 6-2 9-1V5c-3-1-6-1-9 1zm0 0v14",
            Self::Checklist => "M9 6h11M9 12h11M9 18h11M3 6l1 1 2-2m-3 7 1 1 2-2m-3 7 1 1 2-2",
            Self::Tool => "M14 5a5 5 0 0 0-6 6L3 16l5 5 5-5a5 5 0 0 0 6-6l-3 3-3-3 3-3z",
        };
        icon_svg(path)
    }
}

fn icon_svg(path: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" aria-hidden="true"><path d="{path}" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
    )
}

fn valid_icon_path(path: &str) -> bool {
    let path = path.trim();
    path.len() <= 512
        && path.starts_with(['M', 'm'])
        && path.bytes().any(|byte| b"LlHhVvCcSsQqTtAa".contains(&byte))
        && path
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"MmZzLlHhVvCcSsQqTtAaEe-+., ".contains(&byte))
}

impl Artifact {
    fn icon_svg(&self) -> String {
        self.icon_path
            .as_deref()
            .filter(|path| valid_icon_path(path))
            .map_or_else(|| self.icon.unwrap_or(Icon::Document).svg(), icon_svg)
    }
}

fn root() -> io::Result<PathBuf> {
    if let Some(home) = std::env::var_os("EIRENE_HOME").filter(|value| !value.is_empty()) {
        return Ok(crate::sessions::expand_home(home.into())?.join("artifacts"));
    }
    crate::sessions::expand_home("~/.eirene/artifacts".into())
}

fn directory(id: Uuid) -> io::Result<PathBuf> {
    Ok(root()?.join(id.to_string()))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn id(value: &str) -> io::Result<Uuid> {
    Uuid::parse_str(value).map_err(|_| invalid("Invalid artifact ID"))
}

fn manifest(id: Uuid) -> io::Result<Artifact> {
    let artifact: Artifact =
        serde_json::from_slice(&fs::read(directory(id)?.join("manifest.json"))?)?;
    if artifact.id != id {
        return Err(invalid("Artifact manifest ID does not match its folder"));
    }
    Ok(artifact)
}

fn revision_path(id: Uuid, revision: u64) -> io::Result<PathBuf> {
    Ok(directory(id)?.join(format!("{revision}.html")))
}

pub fn list(session: Option<&str>, query: &str) -> io::Result<Vec<Artifact>> {
    let entries = match fs::read_dir(root()?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let query = query.to_lowercase();
    let mut rows: Vec<_> = entries
        .flatten()
        .filter_map(|entry| id(entry.file_name().to_str()?).ok())
        .filter_map(|id| manifest(id).ok())
        .filter(|row| {
            format!("{} {} {} {}", row.title, row.session, row.workspace, row.id)
                .to_lowercase()
                .contains(&query)
        })
        .collect();
    rows.sort_by_key(|row| {
        (
            session != Some(row.session.as_str()) && session != Some(row.last_session.as_str()),
            std::cmp::Reverse(row.updated),
            row.id,
        )
    });
    Ok(rows)
}

pub fn specs(writable: bool) -> Vec<Value> {
    let get = json!({"name":"read_artifact","description":"Read a saved eirene artifact by ID, including the latest HTML and revision.","parameters":{"type":"object","required":["artifact_id"],"properties":{"artifact_id":{"type":"string"}}}});
    let mut publish = json!({"name":"publish_artifact","description":"Publish a polished standalone HTML app or revise an artifact attached to this session. Build real interactions with inline CSS and vanilla JavaScript. For picture requests include original artwork and working editing and export controls. Read the latest revision before updating.","parameters":{"type":"object","required":["title","html"],"properties":{"title":{"type":"string"},"icon_path":{"type":"string","maxLength":512,"description":"Original SVG path d for a 24×24 page icon. Required for new artifacts. Use path commands and coordinates only, with a small inset. Omit on revision to keep the current icon."},"icon":{"type":"string","description":"Choose the icon that best matches the artifact.","enum":["document","image","chart","calendar","code","calculator","game","music","map","book","checklist","tool"]},"html":{"type":"string"},"artifact_id":{"type":"string"},"base_revision":{"type":"integer"}}}});
    if writable {
        let design = json!({"name":"prepare_artifact","description":"Choose relevant disciplines before designing. Core direction, frontend, type, accessibility and QA always load.","parameters":{"type":"object","properties":{"skills":{"type":"array","items":{"type":"string","enum":["product","interaction","icons","charts","visual-studio","editorial"]}}}}});
        let preview = json!({"name":"preview_artifact","description":"Check offline HTML in temporary Chromium. Omit html to reuse this turn's latest draft. Optional CSS selectors are clicked in order after load.","parameters":{"type":"object","properties":{"html":{"type":"string"},"mobile":{"type":"boolean"},"dark":{"type":"boolean"},"clicks":{"type":"array","items":{"type":"string"}}}}});
        publish["parameters"]["required"] = json!(["title"]);
        publish["parameters"]["properties"]["html"]["description"] =
            json!("Omit to publish the last previewed draft in this turn.");
        vec![get, publish, design, preview]
    } else {
        vec![get]
    }
}

// Adapts the reference's standalone deliverables and revision workflow to eirene's HTML tools.
pub const GUIDANCE: &str = "Use an artifact when explicitly requested or for a standalone deliverable such as a substantial visual report, interactive experiment or small app. Keep explanations in chat. Call prepare_artifact before designing or revising one. For revisions read the current artifact and retain its ID. Check drafts with preview_artifact before publishing. If rendering fails, review the source and disclose the limitation. Publish a complete offline HTML document with inline assets and no external requests.";

pub fn design_skills(args: &Value) -> String {
    let mut parts = vec![include_str!("artifact_guidance.md")];
    let requested = args["skills"].as_array();
    for (name, core, skill) in [
        (
            "direction",
            true,
            include_str!("artifact_skills/artifact-direction/SKILL.md"),
        ),
        (
            "frontend",
            true,
            include_str!("artifact_skills/artifact-frontend/SKILL.md"),
        ),
        (
            "typography",
            true,
            include_str!("artifact_skills/artifact-typography/SKILL.md"),
        ),
        (
            "accessibility",
            true,
            include_str!("artifact_skills/artifact-accessibility/SKILL.md"),
        ),
        (
            "qa",
            true,
            include_str!("artifact_skills/artifact-qa/SKILL.md"),
        ),
        (
            "product",
            false,
            include_str!("artifact_skills/artifact-product/SKILL.md"),
        ),
        (
            "interaction",
            false,
            include_str!("artifact_skills/artifact-interaction/SKILL.md"),
        ),
        (
            "icons",
            false,
            include_str!("artifact_skills/artifact-icons/SKILL.md"),
        ),
        (
            "charts",
            false,
            include_str!("artifact_skills/artifact-charts/SKILL.md"),
        ),
        (
            "visual-studio",
            false,
            include_str!("artifact_skills/artifact-visual-studio/SKILL.md"),
        ),
        (
            "editorial",
            false,
            include_str!("artifact_skills/artifact-editorial/SKILL.md"),
        ),
    ] {
        if core || requested.is_none_or(|list| list.iter().any(|v| v == name)) {
            parts.push(skill);
        }
    }
    parts.join("\n\n")
}

fn source_valid(html: &str) -> bool {
    let start = html.trim_start().get(..15).unwrap_or_default();
    start.eq_ignore_ascii_case("<!doctype html>") && html.len() <= MAX_HTML && !html.contains('\0')
}

#[cfg(unix)]
fn create_directory(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(windows)]
fn create_directory(path: &std::path::Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

fn attached(row: &Artifact, session: &str) -> bool {
    row.session == session
        || (id(session).is_ok()
            && directory(row.id).is_ok_and(|path| path.join(format!("attach-{session}")).is_file()))
}

pub fn publish(
    args: &Value,
    session: &str,
    workspace: &str,
    provider: &str,
    model: &str,
) -> io::Result<Artifact> {
    let title = args["title"].as_str().unwrap_or_default().trim();
    let html = args["html"].as_str().unwrap_or_default();
    if title.is_empty()
        || title.chars().count() > 120
        || title.chars().any(char::is_control)
        || !source_valid(html)
    {
        return Err(invalid(
            "Use a title of 1–120 characters and a standalone HTML document starting with <!doctype html>, up to 4 MiB",
        ));
    }
    let icon = if args["icon"].is_null() {
        None
    } else {
        Some(
            serde_json::from_value::<Icon>(args["icon"].clone())
                .map_err(|_| invalid("Choose a supported artifact icon"))?,
        )
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let previous = args["artifact_id"].as_str().map(id).transpose()?;
    let icon_path = match args.get("icon_path") {
        Some(Value::String(path)) if valid_icon_path(path) => Some(path.trim().to_owned()),
        None | Some(Value::Null) if previous.is_some() => None,
        _ => {
            return Err(invalid(
                "Supply an original icon_path using SVG path commands and coordinates in a 24×24 viewBox. Use at most 512 characters.",
            ));
        }
    };
    let artifact_id = previous.unwrap_or_else(Uuid::new_v4);
    let folder = directory(artifact_id)?;
    if previous.is_none() {
        create_directory(&root()?)?;
        fs::create_dir(&folder)?;
    }
    let lock = crate::storage::private_file()
        .create(true)
        .open(folder.join(".lock"))?;
    lock.lock()?;
    let mut artifact = if previous.is_some() {
        let saved = manifest(artifact_id)?;
        if !attached(&saved, session) {
            return Err(invalid(
                "Attach the artifact to this session through /artifacts first",
            ));
        }
        if args["base_revision"].as_u64() != Some(saved.revision) {
            return Err(invalid(
                "Artifact changed. Read the latest revision and retry",
            ));
        }
        saved
    } else {
        Artifact {
            id: artifact_id,
            title: String::new(),
            icon: None,
            icon_path: None,
            session: session.into(),
            last_session: String::new(),
            workspace: workspace.into(),
            provider: provider.into(),
            model: model.into(),
            revision: 0,
            created: now,
            updated: now,
        }
    };
    artifact.title = title.into();
    artifact.icon = icon.or(artifact.icon);
    artifact.icon_path = icon_path.or(artifact.icon_path);
    artifact.last_session = session.into();
    artifact.revision += 1;
    artifact.updated = now;
    crate::storage::replace(
        &revision_path(artifact_id, artifact.revision)?,
        html.as_bytes(),
        || Ok(()),
    )?;
    crate::storage::replace(
        &folder.join("manifest.json"),
        &serde_json::to_vec(&artifact)?,
        || Ok(()),
    )?;
    Ok(artifact)
}

pub fn read(args: &Value, session: &str) -> io::Result<String> {
    let artifact = manifest(id(args["artifact_id"].as_str().unwrap_or_default())?)?;
    if !attached(&artifact, session) {
        return Err(invalid(
            "Attach the artifact to this session through /artifacts first",
        ));
    }
    let html = fs::read_to_string(revision_path(artifact.id, artifact.revision)?)?;
    Ok(json!({"artifact": artifact, "html": html}).to_string())
}

pub(crate) fn bundled_font(asset: &str) -> Option<(&'static str, &'static [u8])> {
    match asset {
        "fonts/geist.ttf" => Some((
            "font/ttf",
            include_bytes!("../assets/fonts/Geist.ttf").as_slice(),
        )),
        "fonts/geist-mono.ttf" => Some((
            "font/ttf",
            include_bytes!("../assets/fonts/GeistMono.ttf").as_slice(),
        )),
        "fonts/license.txt" => Some((
            "text/plain; charset=utf-8",
            include_bytes!("../assets/fonts/Geist-OFL.txt").as_slice(),
        )),
        _ => None,
    }
}

#[cfg(unix)]
pub fn remote_list(session: &str) -> io::Result<Vec<(Uuid, String)>> {
    if !crate::config::Config::artifacts_enabled() {
        return Ok(Vec::new());
    }
    Ok(list(Some(session), "")?
        .into_iter()
        .filter(|artifact| attached(artifact, session))
        .map(|artifact| (artifact.id, artifact.title))
        .collect())
}

#[cfg(unix)]
pub fn remote_html(artifact_id: &str, session: &str) -> io::Result<String> {
    require_enabled()?;
    let artifact = manifest(id(artifact_id)?)?;
    if !attached(&artifact, session) {
        return Err(invalid("Artifact belongs to another session"));
    }
    fs::read_to_string(revision_path(artifact.id, artifact.revision)?)
}

type Routes = Mutex<std::collections::HashMap<Uuid, Uuid>>;
#[derive(Debug)]
struct Site {
    host: String,
    origin: String,
    local: String,
    prefix: String,
    library: String,
}

fn configured_port(value: &Value) -> io::Result<Option<u16>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n != 0)
        .map(Some)
        .ok_or_else(|| invalid("Expected a port from 1 to 65535"))
}

impl Site {
    fn new(settings: &Value, port: u16) -> io::Result<Self> {
        use crate::server_address::{domain_name, lan_address, pairing_path};
        let local = if port == 80 {
            "127.0.0.1".to_string()
        } else {
            format!("127.0.0.1:{port}")
        };
        let (scheme, host) = match settings["mode"].as_str().unwrap_or("localhost") {
            "localhost" => ("http", local.clone()),
            "lan" => {
                let address = lan_address()?;
                (
                    "http",
                    if port == 80 {
                        address.to_string()
                    } else {
                        format!("{address}:{port}")
                    },
                )
            }
            "proxy" => {
                let domain = domain_name(settings["domain"].as_str().unwrap_or_default())?;
                let public = configured_port(&settings["proxy_port"])?.unwrap_or(443);
                (
                    "https",
                    if public == 443 {
                        domain
                    } else {
                        format!("{domain}:{public}")
                    },
                )
            }
            _ => return Err(invalid("Invalid artifact server mode")),
        };
        let (prefix, library) = match settings["path"].as_str() {
            Some(path) => {
                let path = pairing_path(path)?;
                (path.trim_end_matches('/').to_owned(), path)
            }
            None => (String::new(), format!("/{}/", Uuid::new_v4())),
        };
        Ok(Self {
            origin: format!("{scheme}://{host}"),
            host,
            local,
            prefix,
            library,
        })
    }

    fn base(&self) -> String {
        format!("{}{}", self.origin, self.prefix)
    }
}

struct Server {
    site: std::sync::Arc<Site>,
    routes: std::sync::Arc<Routes>,
    stopping: std::sync::Arc<AtomicBool>,
    listener: std::thread::JoinHandle<()>,
}
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn require_enabled() -> io::Result<()> {
    if !crate::config::Config::artifacts_enabled() {
        return Err(invalid(
            "Artifacts are off. Use /artifacts on to enable previews.",
        ));
    }
    Ok(())
}

fn server_link(artifact: Option<Uuid>) -> io::Result<String> {
    let mut server = SERVER.lock().unwrap();
    require_enabled()?;
    if server.is_none() {
        let config = crate::config::Config::load()?;
        let settings = config.artifact_server();
        let bind = if settings["mode"] == "lan" {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let listener = if let Some(port) = configured_port(&settings["port"])? {
            TcpListener::bind((bind, port))?
        } else {
            (0..128)
                .find_map(|_| {
                    let bytes = Uuid::new_v4().into_bytes();
                    let port = 10_000 + u16::from_be_bytes([bytes[0], bytes[1]]) % 55_536;
                    TcpListener::bind((bind, port)).ok()
                })
                .ok_or_else(|| io::Error::other("No available five-digit artifact port"))?
        };
        let port = listener.local_addr()?.port();
        let routes = std::sync::Arc::new(Routes::default());
        let active = routes.clone();
        let site = std::sync::Arc::new(Site::new(settings, port)?);
        let serving = site.clone();
        listener.set_nonblocking(true)?;
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let shutdown = stopping.clone();
        let listener = std::thread::Builder::new()
            .name("eirene-artifacts".into())
            .spawn(move || {
                static CLIENTS: AtomicUsize = AtomicUsize::new(0);
                while !shutdown.load(Ordering::Acquire) {
                    let stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::park_timeout(Duration::from_millis(25));
                            continue;
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    if CLIENTS.fetch_add(1, Ordering::Relaxed) >= 16 {
                        CLIENTS.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let active = active.clone();
                    let stopped = shutdown.clone();
                    let site = serving.clone();
                    if std::thread::Builder::new()
                        .spawn(move || {
                            let _ = serve(stream, &site, &active, &stopped);
                            CLIENTS.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        CLIENTS.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            })?;
        *server = Some(Server {
            site,
            routes,
            stopping,
            listener,
        });
    }
    let server = server.as_ref().unwrap();
    Ok(match artifact {
        Some(id) => format!("{}/{}/", server.site.base(), register(&server.routes, id)),
        None => format!("{}{}", server.site.origin, server.site.library),
    })
}

fn register(routes: &Routes, id: Uuid) -> Uuid {
    *routes
        .lock()
        .unwrap()
        .entry(id)
        .or_insert_with(Uuid::new_v4)
}

pub fn running() -> bool {
    SERVER.lock().unwrap().is_some()
}

pub fn close() -> io::Result<bool> {
    let mut server = SERVER.lock().unwrap();
    let Some(server) = server.take() else {
        return Ok(false);
    };
    server.stopping.store(true, Ordering::Release);
    server.listener.thread().unpark();
    server
        .listener
        .join()
        .map_err(|_| io::Error::other("Artifact server stopped unexpectedly"))?;
    Ok(true)
}

pub fn link(id: Uuid) -> io::Result<String> {
    manifest(id)?;
    server_link(Some(id))
}

pub fn gallery_link() -> io::Result<String> {
    server_link(None)
}

fn response(
    stream: &mut impl Write,
    status: &str,
    kind: &str,
    headers: &str,
    bytes: &[u8],
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{headers}\r\n",
        bytes.len()
    )?;
    stream.write_all(bytes)
}

fn serve(stream: TcpStream, site: &Site, routes: &Routes, stopped: &AtomicBool) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let local = stream.peer_addr()?.ip().is_loopback();
    handle_request(
        BufReader::new(stream.try_clone()?),
        stream,
        local,
        site,
        routes,
        stopped,
    )
}

fn handle_request(
    mut reader: impl BufRead,
    mut stream: impl Write,
    local: bool,
    site: &Site,
    routes: &Routes,
    stopped: &AtomicBool,
) -> io::Result<()> {
    let mut header = String::new();
    let mut input = (&mut reader).take(8192);
    loop {
        let size = input.read_line(&mut header)?;
        if size == 0 {
            return Ok(());
        }
        if header.ends_with("\r\n\r\n") {
            break;
        }
    }
    // A browser may have preconnected before the listener was closed.
    if stopped.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut lines = header.lines();
    let mut request = lines.next().unwrap_or_default().split_whitespace();
    let method = request.next().unwrap_or_default();
    let path = request.next().unwrap_or_default();
    let route = path
        .strip_prefix(&site.prefix)
        .and_then(|p| p.strip_prefix('/'))
        .and_then(|p| p.split_once('/'));
    let fields: Vec<_> = lines.filter_map(|line| line.split_once(':')).collect();
    let field = |name: &str| {
        let mut values = fields
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let first = values.next().map(|(_, value)| value.trim());
        if values.next().is_none() { first } else { None }
    };
    // Chromium renders thumbnails locally even behind an authenticated proxy.
    let snapshot = local
        && field("Host") == Some(site.local.as_str())
        && method == "GET"
        && matches!(route, Some((_, "snapshot" | "snapshot-frame")));
    let origin = if snapshot {
        format!("http://{}", site.local)
    } else {
        site.origin.clone()
    };
    let base = format!("{origin}{}", site.prefix);
    if (!snapshot && field("Host") != Some(site.host.as_str()))
        || fields
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("Transfer-Encoding"))
    {
        return response(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            "",
            b"Invalid request",
        );
    }
    if method == "GET" && !site.prefix.is_empty() && path == site.prefix {
        return response(
            &mut stream,
            "308 Permanent Redirect",
            "text/plain",
            &format!("Location: {}\r\n", site.library),
            b"",
        );
    }
    let library = path.strip_prefix(&site.library);
    if method == "GET" {
        let asset = library.or_else(|| {
            let (token, asset) = route?;
            let token = id(token).ok()?;
            routes
                .lock()
                .unwrap()
                .values()
                .any(|key| *key == token)
                .then_some(asset)
        });
        if let Some((mime, bytes)) = asset.and_then(bundled_font) {
            return response(&mut stream, "200 OK", mime, "", bytes);
        }
    }
    if let Some(tail) = library {
        if method == "GET" && tail.is_empty() {
            return response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                PAGE_HEADERS,
                gallery(&base, routes)?.as_bytes(),
            );
        }
        if method == "GET" && tail == "portrait.png" {
            return response(
                &mut stream,
                "200 OK",
                "image/png",
                "",
                include_bytes!("artifact_ui/portrait.png"),
            );
        }
        if method == "GET" && tail == "icon.svg" {
            return response(
                &mut stream,
                "200 OK",
                "image/svg+xml",
                "",
                Icon::Library.svg().as_bytes(),
            );
        }
        if method == "POST"
            && field("Origin") == Some(origin.as_str())
            && field("Content-Type") == Some("application/json")
            && let Some(key) = tail.strip_prefix("remove/")
            && let Ok(id) = id(key)
        {
            let (status, message) = match remove(id) {
                Ok(()) => ("200 OK", "Removed"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    ("404 Not Found", "Artifact already removed")
                }
                Err(_) => ("500 Internal Server Error", "Could not remove artifact"),
            };
            return response(
                &mut stream,
                status,
                "text/plain; charset=utf-8",
                "",
                message.as_bytes(),
            );
        }
    }
    let artifact = route.and_then(|(token, tail)| {
        let token = id(token).ok()?;
        let artifact = routes
            .lock()
            .unwrap()
            .iter()
            .find_map(|(artifact, key)| (*key == token).then_some(*artifact))?;
        Some((manifest(artifact).ok()?, tail, token))
    });
    let Some((row, tail, token)) = artifact else {
        return response(
            &mut stream,
            "404 Not Found",
            "text/plain",
            "",
            b"Artifact not found",
        );
    };
    if method == "GET" && (tail == "download" || tail.starts_with("download/")) {
        let revision = tail
            .strip_prefix("download/")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(row.revision);
        if revision == 0 || revision > row.revision {
            return response(
                &mut stream,
                "404 Not Found",
                "text/plain",
                "",
                b"Revision not found",
            );
        }
        let output = portable(row.id, revision)?;
        return response(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            "Content-Disposition: attachment; filename=artifact.html\r\n",
            output.as_bytes(),
        );
    }
    let mut row = row;
    let tail = if let Some(n) = tail.strip_prefix("frame?revision=") {
        row.revision = n
            .parse::<u64>()
            .ok()
            .filter(|v| *v > 0 && *v <= row.revision)
            .ok_or_else(|| invalid("Invalid revision"))?;
        "frame"
    } else {
        tail
    };
    match (method, tail) {
        ("GET", "icon.svg") => response(
            &mut stream,
            "200 OK",
            "image/svg+xml",
            "",
            row.icon_svg().as_bytes(),
        ),
        ("GET", "thumbnail") => {
            let snapshot = format!("http://{}{}/{token}/snapshot", site.local, site.prefix);
            match thumbnail(&row, &snapshot) {
                Ok(Some(png)) => response(&mut stream, "200 OK", "image/png", "", &png),
                Ok(None) => response(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain",
                    "",
                    b"Thumbnail renderer is busy",
                ),
                Err(_) => response(
                    &mut stream,
                    "404 Not Found",
                    "text/plain",
                    "",
                    b"No screenshot available",
                ),
            }
        }
        ("GET", "snapshot") => {
            let headers = format!(
                "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src {base}/{token}/snapshot-frame; base-uri 'none'; frame-ancestors 'none'\r\n"
            );
            response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &headers,
                include_bytes!("artifact_ui/snapshot.html"),
            )
        }
        ("GET", "") => {
            let headers = format!(
                "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src {base}/{token}/frame; connect-src 'self'; img-src 'self'; font-src 'self'; base-uri 'none'; frame-ancestors 'none'\r\n"
            );
            response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &headers,
                viewer(&row, &site.library).as_bytes(),
            )
        }
        ("GET", "frame" | "snapshot-frame") => {
            let html = fs::read_to_string(revision_path(row.id, row.revision)?)?;
            let html = html.trim_start();
            if !source_valid(html) {
                return Err(invalid("Invalid artifact source"));
            }
            let rendered = format!("{}{BRIDGE}{}", &html[..15], &html[15..]);
            let downloads = if tail == "frame" {
                " allow-downloads"
            } else {
                ""
            };
            let headers = format!(
                "Content-Security-Policy: {POLICY}; sandbox allow-scripts{downloads}; frame-ancestors {origin}\r\n"
            );
            response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &headers,
                rendered.as_bytes(),
            )
        }
        ("GET", "revision") => response(
            &mut stream,
            "200 OK",
            "application/json",
            "",
            row.revision.to_string().as_bytes(),
        ),
        ("GET", "state") => {
            let state = fs::read(directory(row.id)?.join("state.json"))
                .unwrap_or_else(|_| b"null".to_vec());
            response(&mut stream, "200 OK", "application/json", "", &state)
        }
        ("POST", "state")
            if field("Origin") == Some(origin.as_str())
                && field("Content-Type") == Some("application/json") =>
        {
            let length = field("Content-Length")
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|length| *length <= MAX_STATE);
            if let Some(length) = length {
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                if serde_json::from_slice::<Value>(&body).is_ok() {
                    crate::storage::replace(&directory(row.id)?.join("state.json"), &body, || {
                        Ok(())
                    })?;
                    return response(&mut stream, "200 OK", "application/json", "", b"null");
                }
            }
            response(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                "",
                b"Invalid artifact state",
            )
        }
        _ => response(&mut stream, "404 Not Found", "text/plain", "", b"Not found"),
    }
}

const PAGE_HEADERS: &str = "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' blob:; font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n";
const CHROME_CSS: &str = include_str!("artifact_ui/chrome.css");
const THEME_JS: &str = include_str!("artifact_ui/theme.js");
const THEME_CONTROL: &str = include_str!("artifact_ui/themes.html");

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn remove(id: Uuid) -> io::Result<()> {
    let folder = directory(id)?;
    if !fs::symlink_metadata(&folder)?.is_dir() {
        return Err(invalid("Artifact folder must be a directory"));
    }
    let lock = crate::storage::private_file()
        .create(true)
        .open(folder.join(".lock"))?;
    lock.lock()?;
    manifest(id)?;
    let retired = folder.with_file_name(format!(".removed-{}", Uuid::new_v4()));
    fs::rename(&folder, &retired)?;
    drop(lock);
    fs::remove_dir_all(retired)
}

fn thumbnail(row: &Artifact, snapshot: &str) -> io::Result<Option<Vec<u8>>> {
    static CAPTURE: Mutex<()> = Mutex::new(());
    let path = directory(row.id)?.join(format!("thumbnail-{}.png", row.revision));
    if let Ok(png) = fs::read(&path) {
        return Ok(Some(png));
    }
    let Ok(_capture) = CAPTURE.try_lock() else {
        return Ok(None);
    };
    if let Ok(png) = fs::read(&path) {
        return Ok(Some(png));
    }
    let scratch = std::env::temp_dir().join(format!("eirene-thumbnail-{}", Uuid::new_v4()));
    create_directory(&scratch)?;
    let result = (|| {
        let png = capture_thumbnail(snapshot, &scratch, false, false)?.0;
        crate::storage::replace(&path, &png, || {
            if manifest(row.id)?.revision == row.revision {
                Ok(())
            } else {
                Err(io::Error::other("Artifact changed during capture"))
            }
        })?;
        for file in fs::read_dir(directory(row.id)?)?.flatten() {
            if file.path() != path
                && file.file_name().to_str().is_some_and(|name| {
                    name.strip_prefix("thumbnail-")
                        .and_then(|name| name.strip_suffix(".png"))
                        .is_some_and(|revision| revision.parse::<u64>().is_ok())
                })
            {
                let _ = fs::remove_file(file.path());
            }
        }
        Ok(Some(png))
    })();
    let _ = fs::remove_dir_all(scratch);
    result
}

pub fn preview(html: &str, args: &Value) -> io::Result<(Vec<u8>, String)> {
    if !source_valid(html) {
        return Err(invalid("Provide a complete HTML draft"));
    }
    let scratch = std::env::temp_dir().join(format!("eirene-draft-{}", Uuid::new_v4()));
    create_directory(&scratch)?;
    let result = (|| {
        let file = scratch.join("preview.html");
        let clicks = args["clicks"].as_array().cloned().unwrap_or_default();
        if clicks.len() > 16
            || clicks
                .iter()
                .any(|entry| entry.as_str().is_none_or(|s| s.len() > 256))
        {
            return Err(invalid("Use up to 16 selectors of at most 256 bytes each"));
        }
        let clicks = json!(clicks).to_string().replace('<', "\\u003c");
        let html = html.trim_start();
        let theme = if args["dark"] == true {
            "dark"
        } else {
            "light"
        };
        let inner = format!(
            r#"<!doctype html><meta http-equiv="Content-Security-Policy" content="{POLICY}">{BRIDGE}<script>document.documentElement.dataset.theme='{theme}';window.previewClicks={clicks};{}</script>{}"#,
            include_str!("artifact_ui/probe.js"),
            &html[15..]
        );
        fs::write(
            &file,
            include_str!("artifact_ui/draft.html").replace("DRAFT", &escape_html(&inner)),
        )?;
        capture_thumbnail(
            &file.to_string_lossy(),
            &scratch,
            args["mobile"] == true,
            true,
        )
    })();
    let _ = fs::remove_dir_all(scratch);
    result
}

fn capture_thumbnail(
    url: &str,
    scratch: &std::path::Path,
    mobile: bool,
    draft: bool,
) -> io::Result<(Vec<u8>, String)> {
    use std::process::{Command, Stdio};
    let mut candidates: Vec<PathBuf> = std::env::var_os("EIRENE_CHROMIUM")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    #[cfg(target_os = "macos")]
    candidates.extend(
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
        .map(PathBuf::from),
    );
    #[cfg(windows)]
    for root in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
    {
        let root = PathBuf::from(root);
        candidates.push(root.join(r"Google\Chrome\Application\chrome.exe"));
        candidates.push(root.join(r"Microsoft\Edge\Application\msedge.exe"));
    }
    candidates.extend(
        [
            "chromium",
            "chromium-browser",
            "google-chrome",
            "microsoft-edge",
        ]
        .map(PathBuf::from),
    );
    let mut child = candidates
        .into_iter()
        .find_map(|browser| {
            let mut profile = std::ffi::OsString::from("--user-data-dir=");
            profile.push(scratch.join("profile"));
            Command::new(browser)
                .args([
                    "--headless",
                    "--disable-background-networking",
                    "--disable-extensions",
                    "--disable-sync",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--proxy-server=http://127.0.0.1:9",
                    if mobile {
                        "--window-size=375,812"
                    } else {
                        "--window-size=960,600"
                    },
                    "--hide-scrollbars",
                    "--virtual-time-budget=1500",
                    "--screenshot=thumbnail.png",
                ])
                .args(draft.then_some("--dump-dom"))
                .arg(profile)
                .arg(url)
                .current_dir(scratch)
                .stdin(Stdio::null())
                .stdout(if draft {
                    Stdio::from(fs::File::create(scratch.join("dom")).ok()?)
                } else {
                    Stdio::null()
                })
                .stderr(Stdio::null())
                .spawn()
                .ok()
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Install Chromium to capture artifact thumbnails",
            )
        })?;
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::other("Chromium could not capture the artifact"));
            }
        }
    }
    let png = fs::read(scratch.join("thumbnail.png"))?;
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.len() > 4 * 1024 * 1024 {
        return Err(io::Error::other("Invalid artifact screenshot"));
    }
    let report = if draft {
        let dom = fs::read_to_string(scratch.join("dom")).unwrap_or_default();
        dom.split_once("<title>")
            .and_then(|(_, v)| v.split_once("</title>"))
            .map(|(r, _)| r.chars().take(512).collect())
            .unwrap_or_else(|| "Browser diagnostics unavailable".into())
    } else {
        String::new()
    };
    Ok((png, report))
}

fn gallery(origin: &str, routes: &Routes) -> io::Result<String> {
    use std::fmt::Write as _;
    let mut cards = String::new();
    for row in list(None, "")? {
        let [title, model, provider, workspace, session] = [
            &row.title,
            &row.model,
            &row.provider,
            &row.workspace,
            &row.session,
        ]
        .map(|s| escape_html(s));
        let url = format!("{origin}/{}/", register(routes, row.id));
        let id = row.id;
        let revision = row.revision;
        let updated = row.updated;
        let icon = row.icon_svg();
        let _ = write!(
            cards,
            r#"<article class="card" data-id="{id}">
<div class="card-media">
<a class="thumbnail" href="{url}" aria-label="Open {title}">
<span class="thumbnail-fallback" aria-hidden="true">{icon}</span><img alt="" width="960" height="600" data-thumbnail="{url}thumbnail" hidden>
</a>
<div class="card-actions" role="group" aria-label="Actions for {title}">
<a class="button primary card-action" href="{url}">Open<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 17 17 7M7 7h10v10"/></svg></a>
<a class="button card-action" href="{url}download" download aria-label="Export HTML" title="Export HTML"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3v12m-4-4 4 4 4-4M4 16v4h16v-4"/></svg></a>
<button class="danger card-action" type="button" data-remove aria-label="Remove {title}" title="Remove artifact"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5m4-5v5"/></svg></button>
</div></div>
<div class="card-body"><div class="card-heading"><h2><a class="artifact-title" href="{url}">{icon}<span>{title}</span></a></h2><time data-ms="{updated}"></time></div>

<details class="meta"><summary>Revision {revision} · Details</summary>{provider} · {model}<br><span class="workspace" title="{workspace}">{workspace}</span><br>Session {session}</details></div></article>"#
        );
    }
    let gallery_script = include_str!("artifact_ui/library.js");
    let studio = include_str!("artifact_ui/studio.svg");
    Ok(format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Artifact library · eirene</title>
<link rel="icon" href="icon.svg" type="image/svg+xml">
<style>{CHROME_CSS}</style>
<main class="library">
<header class="masthead">
<div class="library-title">
<div class="wordmark"><svg viewBox="0 0 32 32" aria-hidden="true"><path d="M3 25 15 3h7L10 25zm11 0L26 3h3L17 25zM4 29l24-2v2Z"/></svg>eirene</div>
<h1>Artifact library</h1>
<span id="count" role="status"></span>
</div>
{studio}
</header>
<div class="collection">
<label class="search"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="10" cy="10" r="7"/><path d="m15 15 6 6"/></svg><input aria-label="Search artifacts" placeholder="Search artifacts" id="search" type="search" autocomplete="off" aria-keyshortcuts="/"><kbd>/</kbd></label>
<select id="workspace" aria-label="Filter by workspace"><option value="">All workspaces</option></select>
<select id="order" aria-label="Sort artifacts"><option value="recent">Recently updated</option><option value="name">Name A–Z</option><option value="oldest">Oldest update</option></select>
<div class="density" role="group" aria-label="Card size">
<button aria-label="Large cards" title="Large cards" aria-pressed="true" data-size="large"><svg viewBox="0 0 20 20" aria-hidden="true"><path d="M2 2h7v7H2zM11 2h7v7h-7zM2 11h7v7H2zM11 11h7v7h-7z"/></svg></button>
<button aria-label="Compact cards" title="Compact cards" aria-pressed="false" data-size="compact"><svg viewBox="0 0 20 20" aria-hidden="true"><path d="M2 2h4v4H2zM8 2h4v4H8zM14 2h4v4h-4zM2 8h4v4H2zM8 8h4v4H8zM14 8h4v4h-4zM2 14h4v4H2zM8 14h4v4H8zM14 14h4v4h-4z"/></svg></button>
</div>
<div class="appearance-picker" role="group" aria-label="Theme">
<button data-theme-choice="system" aria-label="System theme" title="System theme"><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="13" rx="2"/><path d="M12 17v4m-4 0h8"/></svg></button>
<button data-theme-choice="light" aria-label="Light theme" title="Light theme"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/></svg></button>
<button data-theme-choice="dark" aria-label="Dark theme" title="Dark theme"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M21 13.2A9 9 0 0 1 10.8 3 9 9 0 1 0 21 13.2Z"/></svg></button>
</div></div>
<div class="grid">{cards}</div><div id="empty" hidden><p></p><button id="clear" hidden>Clear filters</button></div></main>
<dialog aria-labelledby="remove-title"><form method="dialog">
<h2 id="remove-title">Remove artifact?</h2><p>Remove <strong></strong> and its revisions and saved data from this machine?</p>
<p role="status"></p><div class="actions"><button value="cancel" autofocus>Cancel</button><button class="danger" value="remove">Remove</button></div></form></dialog>
<script>{THEME_JS}
for (const time of document.querySelectorAll('time[data-ms]')) {{
  const date = new Date(Number(time.dataset.ms));
  if (!Number.isNaN(date.getTime())) {{
    time.dateTime = date.toISOString();
    time.textContent = date.toLocaleDateString(undefined, {{day:'numeric', month:'short',year:'numeric'}});
  }}
}}
{gallery_script}</script></html>"#,
    ))
}

fn viewer(row: &Artifact, gallery: &str) -> String {
    let title = escape_html(&row.title);
    let versions = revisions(&row.id.to_string())
        .unwrap_or_else(|_| vec![row.revision])
        .iter()
        .map(|n| format!(r#"<option value="{n}">Revision {n}</option>"#))
        .collect::<String>();
    let controls = include_str!("artifact_ui/viewer.js");
    let icon = row.icon_svg();
    let mark = Icon::Library.svg();
    format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · eirene</title>
<link rel="icon" href="icon.svg" type="image/svg+xml">
<style>{CHROME_CSS}</style><body class="viewer">
<header class="bar">
<a class="brand" href="{gallery}" aria-label="Back to artifact library" title="Artifact library">{mark}<span>Library</span></a>
<strong class="title artifact-title" title="{title}">{icon}<span dir="auto">{title}</span></strong>
<button hidden id="update" aria-label="Load latest revision" title="Load latest revision"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M20 10a8 8 0 1 0-1 7M20 4v6h-6"/></svg><span>Update</span></button>
<a id="export" class="button primary" href="download/{revision}" download aria-label="Export HTML" title="Export HTML"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4"/></svg><span>Export HTML</span></a>
<button id="options" popovertarget="settings" aria-label="Preview settings" title="Preview settings"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7h3m6 0h9M3 17h9m6 0h3"/><circle cx="9" cy="7" r="3"/><circle cx="15" cy="17" r="3"/></svg></button>
<section popover id="settings" aria-label="Preview settings">
<strong dir="auto">{title}</strong>
<label for="versions">Version<select id="versions">{versions}</select></label>
<div class="appearance">Theme{THEME_CONTROL}</div>
<button hidden id="size" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="2" width="14" height="20" rx="3"/><path d="M11 18h2"/></svg>Phone preview</button>
<button id="expand"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 9V3h6m6 0h6v6M3 15v6h6m6 0h6v-6"/></svg>Fullscreen</button>
</section></header>
<div id="stage"><div id="device">
<div class="status-strip" aria-hidden="true">
<span>9:41</span><i></i>
<svg viewBox="0 0 74 16" width="74" height="16">
<path fill="currentColor" d="M1 14V10H4V14ZM6 14V7H9V14ZM11 14V4H14V14ZM16 14V1H19V14Z"/>
<path stroke="currentColor" stroke-width="2.5" fill="none" d="M25 5q8-7 16 0M28 8q5-4 10 0M31 11q2-1.6 4 0M33 13v1"/>
<rect x="47" y="2" width="24" height="12" rx="3" stroke="currentColor" fill="none" opacity=".55"/>
<path stroke="currentColor" d="M73 6v4"/><rect x="49" y="4" width="20" height="8" rx="1.5" fill="currentColor"/></svg>
</div>
<iframe title="Artifact preview" src="frame?revision={revision}" sandbox="allow-scripts allow-downloads"></iframe>
</div></div>
<script>{THEME_JS}
const frame = document.querySelector('iframe');
{controls}
const update = document.querySelector('#update');
update.onclick = () => location.reload();
setInterval(async () => {{
  try {{ const r = await fetch('revision'); if (r.ok) update.hidden = (await r.json()) === {revision}; }} catch {{}}
}}, 2000);
addEventListener('message', async event => {{
  if (event.source !== frame.contentWindow || event.origin !== 'null') return;
  const msg = event.data;
  if (!Number.isSafeInteger(msg?.id) || !['load', 'save'].includes(msg.op)) return;
  let reply = {{id: msg.id, ok: false}};
  if (msg.op === 'save' && Number(versions.value) !== {revision}) {{
    event.source.postMessage(reply, '*');
    return;
  }}
  try {{
    const options = msg.op === 'load' ? undefined : {{method:'POST', headers:{{'Content-Type':'application/json'}}, body:JSON.stringify(msg.value)}};
    const response = await fetch('state', options);
    if (response.ok) reply = {{id: msg.id, ok:true, value:await response.json()}};
  }} catch {{}}
  event.source.postMessage(reply, '*');
}});
</script></html>"#,
        revision = row.revision
    )
}

pub fn open(url: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut opener = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut opener = std::process::Command::new("xdg-open");
    #[cfg(windows)]
    let mut opener = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    let mut child = opener
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn portable(id: Uuid, revision: u64) -> io::Result<String> {
    let html = fs::read_to_string(revision_path(id, revision)?)?;
    let html = html.trim_start();
    if !source_valid(html) {
        return Err(invalid("Invalid artifact source"));
    }
    use base64::Engine as _;
    let icon = base64::engine::general_purpose::STANDARD.encode(manifest(id)?.icon_svg());
    Ok(format!(
        "{}<link rel=\"icon\" href=\"data:image/svg+xml;base64,{icon}\"><meta http-equiv=\"Content-Security-Policy\" content=\"{POLICY}\">{}",
        &html[..15],
        &html[15..]
    ))
}

pub fn context(session: &str) -> String {
    list(Some(session), "")
        .unwrap_or_default()
        .into_iter()
        .filter(|artifact| attached(artifact, session))
        .take(20)
        .map(|row| format!("{} revision {}", row.id, row.revision))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn revisions(value: &str) -> io::Result<Vec<u64>> {
    let artifact = manifest(id(value)?)?;
    let mut revisions: Vec<_> = fs::read_dir(directory(artifact.id)?)?
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_suffix(".html")?
                .parse::<u64>()
                .ok()
        })
        .filter(|revision| *revision > 0 && *revision <= artifact.revision)
        .collect();
    revisions.sort_unstable_by(|left, right| right.cmp(left));
    Ok(revisions)
}

pub fn action(args: &str, session: Option<&str>) -> io::Result<String> {
    let (action, arg) = args.split_once(' ').unwrap_or((args, ""));
    let arg = arg.trim();
    if matches!(action, "on" | "off" | "status") && arg.is_empty() {
        if action != "status" {
            crate::config::Config::save_artifacts(action == "on")?;
            if action == "off" {
                close()?;
            }
        }
        return Ok(format!(
            "Artifacts {}",
            if crate::config::Config::artifacts_enabled() {
                "ON"
            } else {
                "OFF"
            }
        ));
    }
    if action == "restore" {
        let (key, num) = arg
            .split_once(' ')
            .ok_or_else(|| invalid("Use restore ID REVISION"))?;
        let row = manifest(id(key)?)?;
        let n = num
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= row.revision)
            .ok_or_else(|| invalid("Unknown revision"))?;
        let html = fs::read_to_string(revision_path(row.id, n)?)?;
        let restored = publish(
            &json!({"artifact_id":key,"base_revision":row.revision,"title":row.title,"html":html}),
            &row.session,
            &row.workspace,
            &row.provider,
            &row.model,
        )?;
        return Ok(format!(
            "Restored revision {n} as revision {}",
            restored.revision
        ));
    }
    if action == "close" && arg.is_empty() {
        return Ok(if close()? {
            "Artifact server closed."
        } else {
            "Artifact server is already closed."
        }
        .into());
    }
    if matches!(action, "gallery" | "gallery-link") {
        let url = gallery_link()?;
        if action == "gallery" {
            open(&url)?;
        }
        return Ok(url);
    }
    if action == "revisions" {
        return Ok(revisions(arg)?
            .into_iter()
            .map(|revision| revision.to_string())
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if matches!(action, "link" | "open" | "export" | "attach") {
        let (key, remainder) = arg.split_once(' ').unwrap_or((arg, ""));
        let row = manifest(id(key)?)?;
        return match action {
            "export" => {
                if remainder.trim().is_empty() {
                    return Err(invalid("Use /artifacts export ID PATH"));
                }
                let path = crate::sessions::expand_home(remainder.trim().into())?;
                let output = portable(row.id, row.revision)?;
                crate::storage::private_file()
                    .create_new(true)
                    .open(&path)?
                    .write_all(output.as_bytes())?;
                Ok(format!("Exported {}", path.display()))
            }
            "attach" => {
                let session = session
                    .ok_or_else(|| invalid("Start a session before attaching an artifact"))?;
                id(session)?;
                crate::storage::replace(
                    &directory(row.id)?.join(format!("attach-{session}")),
                    b"",
                    || Ok(()),
                )?;
                Ok(format!(
                    "Attached {}. Ask the model to revise artifact {}.",
                    row.title, row.id
                ))
            }
            _ => {
                let url = link(row.id)?;
                if action == "open" {
                    let suffix = remainder.trim();
                    if suffix == "download"
                        || suffix
                            .strip_prefix("download/")
                            .is_some_and(|v| v.parse::<u64>().is_ok())
                    {
                        open(&format!("{url}{suffix}"))?;
                    } else {
                        open(&url)?;
                    }
                }
                Ok(url)
            }
        };
    }
    let rows = list(session, if action == "search" { arg } else { args })?;
    if rows.is_empty() {
        return Ok("No artifacts found.".into());
    }
    Ok(rows
        .iter()
        .map(|row| {
            format!(
                "⧉ {} · {} · revision {}\n  {} · {} · session {}\n  {}",
                row.title,
                row.id,
                row.revision,
                row.provider,
                row.model,
                row.session,
                row.workspace
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_server_addresses() {
        let local = Site::new(&Value::Null, 12345).unwrap();
        assert_eq!(local.base(), "http://127.0.0.1:12345");
        assert_ne!(
            local.library,
            Site::new(&Value::Null, 12345).unwrap().library
        );
        let proxy = json!({"mode":"proxy", "domain":"art.example.org", "path":"work/apps"});
        let site = Site::new(&proxy, 8300).unwrap();
        assert_eq!(site.base(), "https://art.example.org/work/apps");
        assert_eq!(site.library, "/work/apps/");
        assert_eq!(site.local, "127.0.0.1:8300");
        assert!(Site::new(&json!({"path":"../bad"}), 8300).is_err());
        assert!(Site::new(&json!({"mode":"proxy","domain":"bad/path"}), 8300).is_err());
        assert!(configured_port(&json!(0)).is_err());
        assert!(configured_port(&json!(65536)).is_err());
        assert_eq!(configured_port(&json!(8080)).unwrap(), Some(8080));
        assert_eq!(configured_port(&Value::Null).unwrap(), None);
    }

    #[test]
    fn validates_custom_icon_paths() {
        assert!(valid_icon_path("M4 17 9 7l4 8 3-5 4 7zM6 20h12"));
        assert!(!valid_icon_path("M4 4"));
        assert!(!valid_icon_path(r#"M4 4h12" onload="x"#));
        assert!(!valid_icon_path(&"M4 4h12".repeat(100)));
    }

    #[test]
    fn toggle_and_restore() {
        // Re-run in a child so other parallel tests keep their own configuration.
        if std::env::var_os("EIRENE_ARTIFACT_TEST_HOME").is_none() {
            let home = std::env::temp_dir().join(format!("eirene-test-{}", Uuid::new_v4()));
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "artifacts::tests::toggle_and_restore"])
                .env("EIRENE_ARTIFACT_TEST_HOME", "1")
                .env("EIRENE_HOME", &home)
                .status()
                .unwrap();
            let _ = fs::remove_dir_all(home);
            assert!(status.success());
            return;
        }
        assert_eq!(action("status", None).unwrap(), "Artifacts OFF");
        action("on", None).unwrap();
        assert_eq!(action("status", None).unwrap(), "Artifacts ON");
        let row = publish(
            &json!({"title":"Test","icon_path":"M2 3L4 5","html":"<!doctype html>First"}),
            "session",
            "project",
            "provider",
            "model",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use crate::config::{Config, ServerSetup};
            ServerSetup::Remote
                .save(json!({"port":9001,"path":"/phone/"}))
                .unwrap();
            ServerSetup::Artifacts.save(json!({"mode":"proxy","domain":"art.example.org","port":8300,"proxy_port":8443,"path":"/work/apps/"})).unwrap();
            let config = Config::load().unwrap();
            assert_eq!(config.remote_tls()["port"], 9001);
            assert_eq!(config.remote_tls()["path"], "/phone/");
            let site = Site::new(config.artifact_server(), 8300).unwrap();
            let routes = Routes::default();
            let request = |path: &str, host: &str| {
                let input = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
                let mut output = Vec::new();
                handle_request(
                    input.as_bytes(),
                    &mut output,
                    false,
                    &site,
                    &routes,
                    &AtomicBool::new(false),
                )
                .unwrap();
                String::from_utf8_lossy(&output).into_owned()
            };
            let host = "art.example.org:8443";
            assert!(request("/work/apps", host).contains("Location: /work/apps/\r\n"));
            let library = request("/work/apps/", host);
            let token = register(&routes, row.id);
            let url = format!("https://{host}/work/apps/{token}/");
            assert!(library.contains(&url));
            assert!(library.contains(r#"id="workspace""#));
            assert!(library.contains(r#"href="portrait.png""#));
            assert!(request("/work/apps/portrait.png", host).contains("Content-Type: image/png"));
            assert!(request("/portrait.png", host).starts_with("HTTP/1.1 404"));
            assert_eq!(library.matches("<button data-theme-choice=").count(), 3);
            assert!(library.contains(r#"data-size="compact""#));
            assert!(library.contains(&format!(r#"data-thumbnail="{url}thumbnail""#)));
            assert!(library.contains(&format!(r#"href="{url}download""#)));
            let viewer = request(&format!("/work/apps/{token}/"), host);
            assert!(viewer.contains(&format!("frame-src {url}frame")));
            assert!(viewer.contains("href=\"/work/apps/\""));
            assert!(request("/work/apps/", "other.example.org").starts_with("HTTP/1.1 400"));
            assert!(request(&format!("/{token}/"), host).starts_with("HTTP/1.1 404"));
            ServerSetup::Artifacts
                .save(json!({"mode":"localhost","port":null,"path":null}))
                .unwrap();
        }
        let key = row.id.to_string();
        publish(&json!({"title":"Test","artifact_id":key,"base_revision":1,"html":"<!doctype html>Second"}),"session","project","provider","model").unwrap();
        let preview = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
            Ok(_) => {
                let url = gallery_link().unwrap();
                let address = url.split('/').nth(2).unwrap().to_string();
                TcpStream::connect(&address).unwrap();
                assert!(link(row.id).is_ok());
                Some(address)
            }
            Err(e)
                if e.kind() == io::ErrorKind::PermissionDenied
                    && std::env::var_os("EIRENE_TEST_LOOPBACK").is_none() =>
            {
                // Exercise shutdown even when the sandbox denies loopback sockets.
                let stopping = std::sync::Arc::new(AtomicBool::new(false));
                let shutdown = stopping.clone();
                *SERVER.lock().unwrap() = Some(Server {
                    site: Site::new(&Value::Null, 12345).unwrap().into(),
                    routes: Default::default(),
                    stopping,
                    listener: std::thread::spawn(move || {
                        std::thread::park_timeout(Duration::from_secs(3));
                        assert!(shutdown.load(Ordering::Acquire));
                    }),
                });
                assert!(gallery_link().is_ok());
                None
            }
            Err(e) => panic!("{e}"),
        };
        action("off", None).unwrap();
        assert!(!running());
        if let Some(address) = preview {
            assert!(TcpStream::connect(address).is_err());
        }
        assert!(gallery_link().is_err());
        assert!(link(row.id).is_err());
        assert!(!running());
        #[cfg(unix)]
        {
            assert!(remote_list("session").unwrap().is_empty());
            assert!(remote_html(&key, "session").is_err());
        }
        assert_eq!(action("status", None).unwrap(), "Artifacts OFF");
        action(&format!("restore {key} 1"), None).unwrap();
        assert_eq!(revisions(&key).unwrap(), vec![3, 2, 1]);
        assert!(portable(row.id, 3).unwrap().contains("First"));
        assert!(portable(row.id, 2).unwrap().contains("Second"));
        assert!(viewer(&manifest(row.id).unwrap(), "/library/").contains("frame?revision=3"));
    }

    #[test]
    fn selected_skills_keep_core() {
        let skills = design_skills(&json!({"skills":["charts"]}));
        assert!(skills.contains("artifact-charts"));
        assert!(skills.contains("artifact-frontend"));
        assert!(!skills.contains("artifact-visual-studio"));
        assert!(design_skills(&json!({})).contains("artifact-visual-studio"));
        assert_eq!(specs(true)[3]["name"], "preview_artifact");
    }

    #[test]
    #[ignore = "requires Chromium"]
    fn draft_browser() {
        for mobile in [false, true] {
            let (png,report)=preview("<!doctype html><button onclick='document.body.style.width=\"2000px\"'>Test</button>",&json!({"mobile":mobile,"clicks":["button"]})).unwrap();
            assert!(png.len() > 100);
            assert!(report.contains("\"overflow\":true"), "{report}");
        }
    }

    #[test]
    fn validates_source_and_gates_publication() {
        assert!(source_valid("  <!DOCTYPE HTML><html><p>Preview</p>"));
        assert!(!source_valid("<p>HTML fragment</p>"));
        assert!(!source_valid("<!doctype html>\0"));
        assert_eq!(specs(false)[0]["name"], "read_artifact");
        assert_eq!(specs(false).len(), 1);
        assert_eq!(specs(true)[1]["name"], "publish_artifact");
    }

    #[test]
    fn rejects_untrusted_hosts_and_unregistered_urls() {
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
            Ok(listener) => listener,
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && std::env::var_os("EIRENE_TEST_LOOPBACK").is_none() =>
            {
                return;
            }
            Err(error) => panic!("could not bind loopback listener: {error}"),
        };
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                serve(
                    stream,
                    &Site::new(&Value::Null, address.port()).unwrap(),
                    &Routes::default(),
                    &AtomicBool::new(false),
                )
                .unwrap();
            }
        });
        for (host, expected) in [("example.test".into(), "400"), (address.to_string(), "404")] {
            let mut client = TcpStream::connect(address).unwrap();
            write!(
                client,
                "GET /{}/ HTTP/1.1\r\nHost: {host}\r\n\r\n",
                Uuid::new_v4()
            )
            .unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {expected}")));
        }
        server.join().unwrap();
    }
}

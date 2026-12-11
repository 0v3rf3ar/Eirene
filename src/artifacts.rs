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
            Self::Library => "M8 8h12v12H8zM16 4H4v12",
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
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" aria-hidden="true"><rect width="24" height="24" rx="6" fill="#343a40"/><path d="{path}" fill="none" stroke="#f8f9fa" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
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
    let get = json!({"name":"read_artifact","description":"Read a saved Eirene artifact by ID, including the latest HTML and revision.","parameters":{"type":"object","required":["artifact_id"],"properties":{"artifact_id":{"type":"string"}}}});
    let publish = json!({"name":"publish_artifact","description":"Publish a polished standalone HTML app or revise an artifact attached to this session. Build real interactions with inline CSS and vanilla JavaScript. For picture requests include original artwork and working editing and export controls. Read the latest revision before updating.","parameters":{"type":"object","required":["title","html"],"properties":{"title":{"type":"string"},"icon_path":{"type":"string","maxLength":512,"description":"Original SVG path d for a 24×24 page icon. Required for new artifacts. Use path commands and coordinates only, with a small inset. Omit on revision to keep the current icon."},"icon":{"type":"string","description":"Choose the icon that best matches the artifact.","enum":["document","image","chart","calendar","code","calculator","game","music","map","book","checklist","tool"]},"html":{"type":"string"},"artifact_id":{"type":"string"},"base_revision":{"type":"integer"}}}});
    if writable {
        let design = json!({"name":"prepare_artifact","description":"Load Eirene's bundled artifact skills for responsive apps, SVG icons, charts, and visual studios before creating or revising any artifact.","parameters":{"type":"object","properties":{}}});
        vec![get, publish, design]
    } else {
        vec![get]
    }
}

// Adapts the reference's standalone deliverables and revision workflow to Eirene's HTML tools.
pub const GUIDANCE: &str = include_str!("artifact_guidance.md");

pub fn design_skills() -> String {
    [
        include_str!("artifact_skills/artifact-frontend/SKILL.md"),
        include_str!("artifact_skills/artifact-interaction/SKILL.md"),
        include_str!("artifact_skills/artifact-icons/SKILL.md"),
        include_str!("artifact_skills/artifact-charts/SKILL.md"),
        include_str!("artifact_skills/artifact-visual-studio/SKILL.md"),
    ]
    .join("\n\n")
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

#[cfg(unix)]
pub fn remote_list(session: &str) -> io::Result<Vec<(Uuid, String)>> {
    Ok(list(Some(session), "")?
        .into_iter()
        .filter(|artifact| attached(artifact, session))
        .map(|artifact| (artifact.id, artifact.title))
        .collect())
}

#[cfg(unix)]
pub fn remote_html(artifact_id: &str, session: &str) -> io::Result<String> {
    let artifact = manifest(id(artifact_id)?)?;
    if !attached(&artifact, session) {
        return Err(invalid("Artifact belongs to another session"));
    }
    fs::read_to_string(revision_path(artifact.id, artifact.revision)?)
}

type Routes = Mutex<std::collections::HashMap<Uuid, Uuid>>;
struct Server {
    port: u16,
    routes: std::sync::Arc<Routes>,
    gallery: Uuid,
    stopping: std::sync::Arc<AtomicBool>,
    listener: std::thread::JoinHandle<()>,
}
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn server_link(artifact: Option<Uuid>) -> io::Result<String> {
    let mut server = SERVER.lock().unwrap();
    if server.is_none() {
        let listener = (0..128)
            .find_map(|_| {
                let bytes = Uuid::new_v4().into_bytes();
                let port = 10_000 + u16::from_be_bytes([bytes[0], bytes[1]]) % 55_536;
                TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()
            })
            .ok_or_else(|| io::Error::other("No available five-digit artifact port"))?;
        let port = listener.local_addr()?.port();
        let routes = std::sync::Arc::new(Routes::default());
        let active = routes.clone();
        let gallery = Uuid::new_v4();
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
                    if std::thread::Builder::new()
                        .spawn(move || {
                            let _ = serve(stream, port, &active, gallery);
                            CLIENTS.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        CLIENTS.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            })?;
        *server = Some(Server {
            port,
            routes,
            gallery,
            stopping,
            listener,
        });
    }
    let server = server.as_ref().unwrap();
    let token = artifact.map_or(server.gallery, |id| register(&server.routes, id));
    Ok(format!("http://127.0.0.1:{}/{token}/", server.port))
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
    stream: &mut TcpStream,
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

fn serve(mut stream: TcpStream, port: u16, routes: &Routes, gallery_token: Uuid) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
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
    let mut lines = header.lines();
    let mut request = lines.next().unwrap_or_default().split_whitespace();
    let method = request.next().unwrap_or_default();
    let path = request.next().unwrap_or_default();
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    let fields: Vec<_> = lines.filter_map(|line| line.split_once(':')).collect();
    let field = |name: &str| {
        let mut values = fields
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let first = values.next().map(|(_, value)| value.trim());
        if values.next().is_none() { first } else { None }
    };
    if field("Host") != Some(host.as_str())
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
    let route = path.strip_prefix('/').and_then(|path| path.split_once('/'));
    if method == "GET"
        && let Some((token, asset)) = route
    {
        let font = match asset {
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
        };
        if let Some((mime, bytes)) = font
            && let Ok(token) = id(token)
            && (token == gallery_token || routes.lock().unwrap().values().any(|key| *key == token))
        {
            return response(&mut stream, "200 OK", mime, "", bytes);
        }
    }
    if let Some((token, tail)) = route
        && id(token).ok() == Some(gallery_token)
    {
        if method == "GET" && tail.is_empty() {
            return response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                PAGE_HEADERS,
                gallery(&origin, routes)?.as_bytes(),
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
    match (method, tail) {
        ("GET", "icon.svg") => response(
            &mut stream,
            "200 OK",
            "image/svg+xml",
            "",
            row.icon_svg().as_bytes(),
        ),
        ("GET", "thumbnail") => {
            let snapshot = format!("{origin}/{token}/snapshot");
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
                "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src {origin}/{token}/snapshot-frame; base-uri 'none'; frame-ancestors 'none'\r\n"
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
                "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src {origin}/{token}/frame; connect-src 'self'; img-src 'self'; font-src 'self'; base-uri 'none'; frame-ancestors 'none'\r\n"
            );
            response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &headers,
                viewer(&row, gallery_token).as_bytes(),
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
        let png = capture_thumbnail(snapshot, &scratch)?;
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

fn capture_thumbnail(url: &str, scratch: &std::path::Path) -> io::Result<Vec<u8>> {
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
                    "--window-size=960,600",
                    "--hide-scrollbars",
                    "--virtual-time-budget=1500",
                    "--screenshot=thumbnail.png",
                ])
                .arg(profile)
                .arg(url)
                .current_dir(scratch)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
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
    Ok(png)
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
<p class="meta">{provider} · {model} · Revision {revision}</p>
<p class="meta"><span class="workspace" title="{workspace}">{workspace}</span><br>Session {session}</p></div></article>"#
        );
    }
    let gallery_script = include_str!("artifact_ui/library.js");
    Ok(format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Artifact library · Eirene</title>
<link rel="icon" href="icon.svg" type="image/svg+xml">
<style>{CHROME_CSS}</style><header class="bar"><span class="brand">{mark}<span>Artifacts</span></span>{THEME_CONTROL}</header>
<main><div class="library-heading"><h1>Artifact library</h1><label class="search">Search artifacts<input id="search" type="search" autocomplete="off"></label></div>
<div class="grid">{cards}</div><p id="empty" hidden></p></main>
<dialog aria-labelledby="remove-title"><form method="dialog">
<h2 id="remove-title">Remove artifact?</h2><p>Remove <strong></strong> and its revisions and saved data from this machine?</p>
<p role="status"></p><div class="actions"><button value="cancel" autofocus>Cancel</button><button class="danger" value="remove">Remove</button></div></form></dialog>
<script>{THEME_JS}
for (const time of document.querySelectorAll('time[data-ms]')) {{
  const date = new Date(Number(time.dataset.ms));
  if (!Number.isNaN(date.getTime())) {{
    time.dateTime = date.toISOString();
    time.textContent = date.toLocaleDateString();
  }}
}}
{gallery_script}</script></html>"#,
        mark = Icon::Library.svg(),
    ))
}

fn viewer(row: &Artifact, gallery: Uuid) -> String {
    let title = escape_html(&row.title);
    let icon = row.icon_svg();
    let mark = Icon::Library.svg();
    format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · Eirene</title>
<link rel="icon" href="icon.svg" type="image/svg+xml">
<style>{CHROME_CSS}</style><body class="viewer">
<header class="bar"><a class="brand" href="/{gallery}/">{mark}<span>Artifacts</span></a><strong class="title artifact-title">{icon}<span>{title}</span></strong><div class="actions">{THEME_CONTROL}<a class="button" href="download" download>Export HTML</a><button hidden id="update">Load latest revision</button></div></header>
<iframe title="Artifact preview" src="frame" sandbox="allow-scripts allow-downloads"></iframe>
<script>{THEME_JS}
const frame = document.querySelector('iframe');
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
    fn validates_custom_icon_paths() {
        assert!(valid_icon_path("M4 17 9 7l4 8 3-5 4 7zM6 20h12"));
        assert!(!valid_icon_path("M4 4"));
        assert!(!valid_icon_path(r#"M4 4h12" onload="x"#));
        assert!(!valid_icon_path(&"M4 4h12".repeat(100)));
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
                serve(stream, address.port(), &Routes::default(), Uuid::new_v4()).unwrap();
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

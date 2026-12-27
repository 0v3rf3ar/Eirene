use crate::server_address::{domain_name, lan_address, pairing_path};
use crate::{artifacts, config::Config, remote_tls};
use openssl::ssl::{SslAcceptor, SslFiletype, SslMethod, SslVersion};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

const PAGE: &str = include_str!("remote_control.html");
const SCRIPT: &str = include_str!("remote_control.js");
const PAIR_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Resize { columns: u16, rows: u16 },
    Scroll { lines: i16 },
    Latest,
    Dismiss,
    Send {
        text: String,
        file: Option<Upload>,
        #[serde(default)]
        files: Vec<Upload>,
    },
    StopTurn,
    Choose { prompt: String, choice: String },
    Answer { prompt: String, text: String },
}

#[derive(Deserialize)]
pub struct Upload {
    pub name: String,
    pub data: String,
}

pub struct Pairing {
    pub code: String,
    pub device: String,
    pub peer: String,
    pub browser: String,
    cookie: Uuid,
}

struct State {
    pairing: Option<Pairing>,
    approved: std::collections::BTreeMap<Uuid, String>,
    snapshot: Arc<[u8]>,
    revision: u64,
    started: Instant,
    last_poll: Option<Instant>,
    offline: bool,
}

pub struct Remote {
    pub session: String,
    pub link: String,
    pub title: String,
    pub proxy_target: Option<String>,
    pub ca: Option<std::path::PathBuf>,
    pub actions: mpsc::Receiver<Action>,
    state: Arc<Mutex<State>>,
}

fn acceptor(cert: &std::path::Path, key: &std::path::Path) -> io::Result<SslAcceptor> {
    let mut tls = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server())?;
    tls.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    tls.set_private_key_file(key, SslFiletype::PEM)?;
    tls.set_certificate_chain_file(cert)?;
    tls.check_private_key()?;
    Ok(tls.build())
}

impl Remote {
    pub fn start(session: String, title: String) -> io::Result<Self> {
        let config = Config::load()?;
        let settings = config.remote_tls();
        let domain = settings["domain"].as_str();
        let mode =
            settings["mode"]
                .as_str()
                .unwrap_or(if domain.is_some() { "domain" } else { "lan" });
        let port = settings["port"]
            .as_u64()
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(0);
        let (bind, hostname, secure, tls, ca) = match mode {
            "localhost" => (
                Ipv4Addr::LOCALHOST,
                "localhost".to_owned(),
                false,
                None,
                None,
            ),
            "domain" | "proxy" => {
                let hostname = domain_name(domain.unwrap_or_default())?;
                let proxy = mode == "proxy";
                let bind = if proxy {
                    Ipv4Addr::LOCALHOST
                } else {
                    Ipv4Addr::UNSPECIFIED
                };
                (bind, hostname, proxy, None, None)
            }
            "lan" => {
                let address = lan_address()?;
                let (cert, key, ca) = remote_tls::local_files(address)?;
                (
                    Ipv4Addr::UNSPECIFIED,
                    address.to_string(),
                    true,
                    Some(acceptor(&cert, &key)?),
                    Some(ca),
                )
            }
            _ => return Err(io::Error::other("Unknown remote-control address mode.")),
        };
        let listener = crate::server_address::bind_service(bind, port, "Remote control")?;
        listener.set_nonblocking(true)?;
        let service_port = listener.local_addr()?.port();
        let public_port = if mode == "proxy" {
            settings["proxy_port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|&port| port != 0)
                .ok_or_else(|| io::Error::other("Configure the proxy port in /rc setup."))?
        } else {
            service_port
        };
        let scheme = if secure { "https" } else { "http" };
        let host = if (scheme == "https" && public_port == 443)
            || (scheme == "http" && public_port == 80)
        {
            hostname
        } else {
            format!("{hostname}:{public_port}")
        };
        let path = match config.remote_tls()["path"].as_str() {
            Some(path) => pairing_path(path)?,
            None => format!("/{}/", Uuid::new_v4().simple()),
        };
        let link = if mode == "proxy" && public_port == 443 {
            format!("{scheme}://{host}:{public_port}{path}")
        } else {
            format!("{scheme}://{host}{path}")
        };
        let state = Arc::new(Mutex::new(State {
            pairing: None,
            approved: std::collections::BTreeMap::new(),
            snapshot: Arc::from(&b"null"[..]),
            revision: 0,
            started: Instant::now(),
            last_poll: None,
            offline: false,
        }));
        let (send, actions) = mpsc::sync_channel(8);
        let shared = state.clone();
        let scoped_session = session.clone();
        std::thread::Builder::new()
            .name("eirene-remote-control".into())
            .spawn(move || {
                while !shared.lock().unwrap().offline {
                    let (stream, peer) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        Err(_) => break,
                    };
                    let timeout = Some(Duration::from_secs(2));
                    if stream.set_read_timeout(timeout).is_err()
                        || stream.set_write_timeout(timeout).is_err()
                    {
                        continue;
                    }
                    let peer = peer.ip().to_string();
                    let endpoint = Endpoint {
                        host: &host,
                        scheme,
                        path: &path,
                    };
                    if let Some(tls) = &tls {
                        if let Ok(stream) = tls.accept(stream) {
                            let _ =
                                serve(stream, &endpoint, &scoped_session, &peer, &shared, &send);
                        }
                    } else {
                        let _ = serve(stream, &endpoint, &scoped_session, &peer, &shared, &send);
                    }
                }
            })?;
        Ok(Self {
            session,
            link,
            title,
            proxy_target: (mode == "proxy").then(|| format!("http://127.0.0.1:{service_port}")),
            ca,
            actions,
            state,
        })
    }

    pub fn accepts_pairing(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.started.elapsed() < PAIR_LIFETIME && state.approved.len() < 8
    }

    pub fn pairing(&self) -> Option<(String, String)> {
        let state = self.state.lock().unwrap();
        let request = state.pairing.as_ref()?;
        Some((
            request.code.clone(),
            format!(
                "Pair device · code {} · {} · {} · {}",
                request.code,
                crate::plain(&request.device),
                request.peer,
                crate::plain(&request.browser),
            ),
        ))
    }

    pub fn decide(&self, code: &str, approve: bool) {
        let mut state = self.state.lock().unwrap();
        if state
            .pairing
            .as_ref()
            .is_some_and(|request| request.code == code)
        {
            let request = state.pairing.take().unwrap();
            if approve && state.started.elapsed() < PAIR_LIFETIME {
                state.approved.insert(request.cookie, request.device);
            }
        }
    }

    pub fn recently_polled(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .last_poll
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
    }

    pub fn publish(&self, snapshot: Value) {
        let Ok(bytes) = serde_json::to_vec(&snapshot) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if *state.snapshot != bytes {
            state.snapshot = bytes.into();
            state.revision += 1;
        }
    }

    pub fn device(&self) -> Option<String> {
        let state = self.state.lock().unwrap();
        (!state.approved.is_empty()).then(|| {
            state
                .approved
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .join(" · ")
        })
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.state.lock().unwrap().offline = true;
    }
}

fn reply(
    mut stream: impl Write,
    status: &str,
    content_type: &str,
    headers: &str,
    bytes: &[u8],
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{headers}\r\n",
        bytes.len()
    )?;
    stream.write_all(bytes)
}

// Compress changed snapshots on the HTTP thread, outside the state lock.
fn reply_snapshot(stream: impl Write, tag: &str, bytes: &[u8], gzip: bool) -> io::Result<()> {
    let mut headers = format!("ETag: {tag}\r\nVary: Accept-Encoding\r\n");
    let compressed;
    let body = if gzip && bytes.len() > 1024 {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes)?;
        compressed = encoder.finish()?;
        headers.push_str("Content-Encoding: gzip\r\n");
        compressed.as_slice()
    } else {
        bytes
    };
    reply(stream, "200 OK", "application/json", &headers, body)
}

struct Endpoint<'a> {
    host: &'a str,
    scheme: &'a str,
    path: &'a str,
}

fn serve(
    mut stream: impl Read + Write,
    endpoint: &Endpoint<'_>,
    session: &str,
    peer: &str,
    shared: &Mutex<State>,
    actions: &mpsc::SyncSender<Action>,
) -> io::Result<()> {
    let Endpoint { host, scheme, path } = *endpoint;
    let mut reader = BufReader::new(&mut stream);
    let mut header = String::new();
    {
        let mut limited = (&mut reader).take(8192);
        while !header.ends_with("\r\n\r\n") {
            if limited.read_line(&mut header)? == 0 {
                return Ok(());
            }
        }
    }
    let mut lines = header.lines();
    let mut request = lines.next().unwrap_or("").split_ascii_whitespace();
    let method = request.next().unwrap_or("");
    let url = request.next().unwrap_or("");
    let fields = lines
        .filter_map(|line| line.split_once(':'))
        .collect::<Vec<_>>();
    let field = |name: &str| {
        let mut values = fields
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let (_, value) = values.next()?;
        values.next().is_none().then_some(value.trim())
    };
    if matches!(method, "GET" | "HEAD")
        && field("Host") == Some(host)
        && matches!(
            url,
            "/eirene-touch-180.png"
                | "/apple-touch-icon.png"
                | "/apple-touch-icon-precomposed.png"
                | "/apple-touch-icon-180x180.png"
                | "/apple-touch-icon-180x180-precomposed.png"
        )
    {
        let icon = include_bytes!("../img/eirene-apple-touch-180.png");
        if method == "HEAD" {
            return write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
                icon.len()
            );
        }
        return reply(stream, "200 OK", "image/png", "", icon);
    }
    if method == "GET" && field("Host") == Some(host) && path.strip_suffix('/') == Some(url) {
        return reply(
            stream,
            "308 Permanent Redirect",
            "text/plain",
            &format!("Location: {path}\r\n"),
            b"",
        );
    }
    let route = url.strip_prefix(path);
    let origin = format!("{scheme}://{host}");
    if field("Host") != Some(host)
        || route.is_none()
        || fields
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("Transfer-Encoding"))
        || (method == "POST" && field("Origin") != Some(origin.as_str()))
    {
        return reply(stream, "404 Not Found", "text/plain", "", b"Not found");
    }
    let cookie = field("Cookie")
        .and_then(|cookies| {
            cookies
                .split(';')
                .find_map(|cookie| cookie.trim().strip_prefix("eirene_remote="))
        })
        .and_then(|id| Uuid::parse_str(id).ok());
    let max_body = if method == "POST" && route == Some("action") {
        let state = shared.lock().unwrap();
        if !state.offline && cookie.is_some_and(|id| state.approved.contains_key(&id)) {
            27_000_000
        } else {
            65536
        }
    } else {
        65536
    };
    let mut body = Vec::new();
    if method == "POST" {
        let Some(length) = field("Content-Length")
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&n| n <= max_body)
        else {
            return reply(stream, "400 Bad Request", "text/plain", "", b"Invalid body");
        };
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }
    let route = route.unwrap();
    let csp = "Content-Security-Policy: default-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'; frame-src 'self'; object-src 'none'; base-uri 'none'\r\n";
    if method == "GET" && route.is_empty() {
        return reply(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            csp,
            PAGE.as_bytes(),
        );
    }
    if method == "GET"
        && let Some((mime, bytes)) = artifacts::bundled_font(route)
    {
        return reply(stream, "200 OK", mime, "", bytes);
    }
    if method == "GET" && route == "app.webmanifest" {
        return reply(
            stream,
            "200 OK",
            "application/manifest+json",
            "",
            include_bytes!("remote_control.webmanifest"),
        );
    }
    if method == "GET" && route == "apple-touch-icon.png" {
        return reply(
            stream,
            "200 OK",
            "image/png",
            "",
            include_bytes!("../img/eirene-apple-touch-180.png"),
        );
    }
    if method == "GET" && route == "icon.png" {
        return reply(
            stream,
            "200 OK",
            "image/png",
            "",
            include_bytes!("../img/eirene.png"),
        );
    }
    if method == "GET" && route == "app.js" {
        return reply(
            stream,
            "200 OK",
            "text/javascript; charset=utf-8",
            "",
            SCRIPT.as_bytes(),
        );
    }
    let mut state = shared.lock().unwrap();
    if state.offline {
        drop(state);
        return reply(
            stream,
            "410 Gone",
            "text/plain",
            "",
            b"Remote control stopped",
        );
    }
    let approved = cookie.is_some_and(|id| state.approved.contains_key(&id));
    match (method, route) {
        ("GET", "state") => {
            if approved {
                state.last_poll = Some(Instant::now());
                let tag = format!("\"{}\"", state.revision);
                let bytes = state.snapshot.clone();
                drop(state);
                return if field("If-None-Match") == Some(tag.as_str()) {
                    reply(stream, "304 Not Modified", "application/json", "", b"")
                } else {
                    let gzip = field("Accept-Encoding").is_some_and(|value| {
                        value
                            .split(',')
                            .any(|encoding| encoding.trim().eq_ignore_ascii_case("gzip"))
                    });
                    reply_snapshot(stream, &tag, &bytes, gzip)
                };
            }
            let value = if let Some(pairing) = &state.pairing
                && Some(pairing.cookie) == cookie
                && state.started.elapsed() < PAIR_LIFETIME
            {
                json!({"status":"waiting","code":pairing.code})
            } else {
                let available = state.started.elapsed() < PAIR_LIFETIME && state.approved.len() < 8;
                json!({"status":match (available, state.pairing.is_some()) {
                    (true, false) => "pair",
                    (true, true) => "occupied",
                    _ => "closed",
                }})
            };
            drop(state);
            reply(
                stream,
                "200 OK",
                "application/json",
                "",
                &serde_json::to_vec(&value)?,
            )
        }
        ("POST", "pair")
            if !approved
                && state.approved.len() < 8
                && state.pairing.is_none()
                && state.started.elapsed() < PAIR_LIFETIME =>
        {
            let value: Value = serde_json::from_slice(&body)?;
            let device: String = value["device"]
                .as_str()
                .unwrap_or("Phone")
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            let browser: String = field("User-Agent")
                .unwrap_or("Unknown browser")
                .chars()
                .filter(|c| !c.is_control())
                .take(180)
                .collect();
            let cookie = Uuid::new_v4();
            let bytes = *Uuid::new_v4().as_bytes();
            let code = format!(
                "{:06}",
                u32::from_be_bytes(bytes[..4].try_into().unwrap()) % 1_000_000
            );
            state.pairing = Some(Pairing {
                device,
                peer: peer.into(),
                browser,
                code,
                cookie,
            });
            let secure = if scheme == "https" { "; Secure" } else { "" };
            let header = format!(
                "Set-Cookie: eirene_remote={cookie}; Path={path}{secure}; HttpOnly; SameSite=Strict\r\n"
            );
            drop(state);
            reply(stream, "204 No Content", "text/plain", &header, b"")
        }
        ("POST", "action") if approved => {
            let action = serde_json::from_slice::<Action>(&body)?;
            drop(state);
            if let Action::Send { file, files, .. } = &action {
                let uploads = file.iter().chain(files);
                if uploads.clone().count() > 12
                    || uploads
                        .map(|item| {
                            let padding = if item.data.ends_with("==") {
                                2
                            } else {
                                usize::from(item.data.ends_with('='))
                            };
                            (item.data.len() / 4 * 3).saturating_sub(padding)
                        })
                        .sum::<usize>()
                        > 20_000_000
                {
                    return reply(
                        stream,
                        "413 Payload Too Large",
                        "text/plain",
                        "",
                        b"Up to 12 files and 20 MB per message",
                    );
                }
            }
            if actions.try_send(action).is_ok() {
                reply(stream, "204 No Content", "text/plain", "", b"")
            } else {
                reply(stream, "409 Conflict", "text/plain", "", b"Try again")
            }
        }
        ("GET", asset) if approved && asset.starts_with("artifact/") => {
            drop(state);
            let id = asset.trim_start_matches("artifact/");
            if let Ok(html) = artifacts::remote_html(id, session) {
                let sandbox = "Content-Security-Policy: sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' https:; style-src 'unsafe-inline' https:; img-src data: https:; font-src data: https:; connect-src https:; base-uri 'none'; form-action 'none'\r\n";
                reply(
                    stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    sandbox,
                    html.as_bytes(),
                )
            } else {
                reply(
                    stream,
                    "404 Not Found",
                    "text/plain",
                    "",
                    b"Artifact unavailable",
                )
            }
        }
        _ => {
            drop(state);
            reply(stream, "403 Forbidden", "text/plain", "", b"Access denied")
        }
    }
}

pub fn pairing_qr(link: &str) -> io::Result<Vec<String>> {
    use qrcodegen::{QrCode, QrCodeEcc};

    let qr = QrCode::encode_text(link, QrCodeEcc::Low)
        .map_err(|_| io::Error::other("Could not create QR code. Choose Copy link."))?;
    // get_module returns white outside the symbol, including partial Braille cells.
    const MARGIN: i32 = 2;
    let size = qr.size() + 2 * MARGIN;
    let dark = |x, y| qr.get_module(x - MARGIN, y - MARGIN);
    let mut lines = Vec::new();
    for y in (0..size).step_by(4) {
        let mut line = String::new();
        for x in (0..size).step_by(2) {
            // Unicode Braille numbers dots down each column, with 7 and 8 last.
            let mut bits = 0;
            for (dy, pair) in [[0, 3], [1, 4], [2, 5], [6, 7]].iter().enumerate() {
                for (dx, bit) in pair.iter().enumerate() {
                    if dark(x + dx as i32, y + dy as i32) {
                        bits |= 1u32 << bit;
                    }
                }
            }
            line.push(char::from_u32(0x2800 + bits).unwrap());
        }
        lines.push(line);
    }
    Ok(lines)
}

#[test]
fn remote_snapshot_compression_round_trips() {
    let payload = br#"{"text":"a repeated transcript row"}"#.repeat(128);
    for gzip in [true, false] {
        let mut response = Vec::new();
        reply_snapshot(&mut response, "\"7\"", &payload, gzip).unwrap();
        let boundary = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let headers = std::str::from_utf8(&response[..boundary]).unwrap();
        let body = &response[boundary + 4..];
        assert_eq!(headers.contains("Content-Encoding: gzip"), gzip);
        assert!(headers.contains("ETag: \"7\""));
        if gzip {
            assert!(body.len() < payload.len());
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(body)
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, payload);
        } else {
            assert_eq!(body, payload);
        }
    }
}

#[test]
fn remote_control_qr_sizes() {
    let link = "https://192.168.1.100:8443/0123456789abcdef0123456789abcdef/";
    let lines = pairing_qr(link).unwrap();
    assert_eq!(lines.len(), 10);
    assert!(lines.iter().all(|line| {
        line.chars().count() == 19
            && line
                .chars()
                .all(|ch| (0x2800..=0x28ff).contains(&(ch as u32)))
    }));
    // The top-left finder pattern starts after two blank modules.
    assert!(lines[0].starts_with("⠀⡤⠤⠤⡄"));
    assert!(lines[1].starts_with("⠀⡇⠿⠇⡇"));
}

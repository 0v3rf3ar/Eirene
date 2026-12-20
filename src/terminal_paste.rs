use std::io::{self, Write};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use serde_json::{Value, json};

pub const ENABLE: &str = "\x1b[?5522h";
pub const DISABLE: &str = "\x1b[?5522l";
const PACKET_LIMIT: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(12);

pub fn supported_terminal() -> bool {
    std::env::var_os("TMUX").is_none()
        && std::env::var_os("STY").is_none()
        && (std::env::var_os("KITTY_WINDOW_ID").is_some()
            || std::env::var("TERM").is_ok_and(|term| term == "xterm-kitty"))
}

pub enum Action {
    Pass,
    Consumed,
    Request(String),
    Text(String),
    Image {
        mime: &'static str,
        extension: &'static str,
        bytes: Vec<u8>,
    },
    Warning(&'static str),
}

#[derive(Default)]
pub struct Paste {
    packet: Option<String>,
    offer: Option<Offer>,
    transfer: Option<Transfer>,
}

struct Offer {
    password: String,
    primary: bool,
    types: Vec<u8>,
}

struct Transfer {
    id: String,
    mime: String,
    image: Option<(&'static str, &'static str)>,
    bytes: Vec<u8>,
    deadline: Instant,
    limit: usize,
}

const IMAGES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

impl Paste {
    pub fn reading(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn expire(&mut self) -> bool {
        if self
            .transfer
            .as_ref()
            .is_some_and(|read| Instant::now() >= read.deadline)
        {
            self.transfer = None;
            self.packet = None;
            self.offer = None;
            return true;
        }
        false
    }

    // Crossterm exposes OSC replies on Unix as Alt+] followed by character
    // events. Consume only OSC 5522 and leave bracketed pastes and keys alone.
    pub fn event(&mut self, event: &Event, images: bool, limit: usize) -> Action {
        let Event::Key(key) = event else {
            return Action::Pass;
        };
        if key.kind == KeyEventKind::Release {
            return Action::Pass;
        }
        if key.code == KeyCode::Char(']') && key.modifiers == KeyModifiers::ALT {
            self.packet = Some(String::new());
            return Action::Consumed;
        }
        let Some(packet) = &mut self.packet else {
            return Action::Pass;
        };
        if (key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::ALT)
            || (key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL)
        {
            let packet = self.packet.take().expect("packet exists");
            return self.receive(&packet, images, limit);
        }
        if let KeyCode::Char(ch) = key.code
            && ch.is_ascii()
            && !ch.is_ascii_control()
            && (key.modifiers - KeyModifiers::SHIFT).is_empty()
            && packet.len() < PACKET_LIMIT
        {
            packet.push(ch);
            if "5522;".starts_with(packet.as_str()) || packet.starts_with("5522;") {
                return Action::Consumed;
            }
        }
        self.packet = None;
        Action::Pass
    }

    fn receive(&mut self, packet: &str, images: bool, limit: usize) -> Action {
        let Some(packet) = packet.strip_prefix("5522;") else {
            return Action::Consumed;
        };
        let (meta, data) = packet.split_once(';').unwrap_or((packet, ""));
        let field = |key| {
            meta.split(':')
                .filter_map(|pair| pair.split_once('='))
                .find_map(|(name, value)| (name == key).then_some(value))
        };
        if field("type") != Some("read") {
            return Action::Consumed;
        }
        let status = field("status");
        if let Some(id) = field("id") {
            let Some(read) = self.transfer.as_mut().filter(|read| read.id == id) else {
                return Action::Consumed;
            };
            read.deadline = Instant::now() + TIMEOUT;
            match status {
                Some("OK") => {}
                Some("DATA") => {
                    let mime = field("mime").and_then(|mime| STANDARD.decode(mime).ok());
                    if mime.as_deref() != Some(read.mime.as_bytes()) {
                        self.transfer = None;
                        return Action::Warning("Terminal returned an unexpected clipboard type");
                    }
                    let Ok(bytes) = STANDARD.decode(data) else {
                        self.transfer = None;
                        return Action::Warning("Terminal returned invalid clipboard data");
                    };
                    if bytes.len() > read.limit.saturating_sub(read.bytes.len()) {
                        self.transfer = None;
                        return Action::Warning("Clipboard data exceeds the attachment size limit");
                    }
                    read.bytes.extend(bytes);
                }
                Some("DONE") => {
                    let read = self.transfer.take().expect("matching transfer");
                    if read.bytes.is_empty() {
                        return Action::Warning("No image or text found on the clipboard");
                    }
                    return match read.image {
                        Some((mime, extension)) => Action::Image {
                            mime,
                            extension,
                            bytes: read.bytes,
                        },
                        None => Action::Text(String::from_utf8_lossy(&read.bytes).into_owned()),
                    };
                }
                _ => {
                    self.transfer = None;
                    return Action::Warning("Terminal could not read the clipboard");
                }
            }
            return Action::Consumed;
        }

        // A terminal-initiated offer has a one-time password and no request ID.
        let Some(password) =
            field("pw")
                .filter(|password| password.len() <= 256)
                .filter(|password| {
                    STANDARD
                        .decode(password)
                        .is_ok_and(|decoded| !decoded.is_empty())
                })
        else {
            return Action::Consumed;
        };
        match status {
            Some("OK") => {
                self.offer = Some(Offer {
                    password: password.to_owned(),
                    primary: field("loc") == Some("primary"),
                    types: Vec::new(),
                })
            }
            Some("DATA") if field("mime") == Some("Lg==") => {
                if let Some(offer) = self
                    .offer
                    .as_mut()
                    .filter(|offer| offer.password == password)
                    && let Ok(data) = STANDARD.decode(data)
                    && offer.types.len() + data.len() <= PACKET_LIMIT
                {
                    offer.types.extend(data);
                }
            }
            Some("DONE") => {
                if let Some(offer) = self.offer.take().filter(|offer| offer.password == password) {
                    return self.request(offer, images, limit);
                }
            }
            _ => {}
        }
        Action::Consumed
    }

    fn request(&mut self, offer: Offer, images: bool, limit: usize) -> Action {
        let Ok(types) = std::str::from_utf8(&offer.types) else {
            return Action::Consumed;
        };
        let image = images
            .then(|| {
                IMAGES
                    .into_iter()
                    .find(|(mime, _)| types.split_whitespace().any(|item| item == *mime))
            })
            .flatten();
        let mime = image.map(|(mime, _)| mime).or_else(|| {
            ["text/plain;charset=utf-8", "text/plain", "text/uri-list"]
                .into_iter()
                .find(|mime| types.split_whitespace().any(|item| item == *mime))
        });
        let Some(mime) = mime else {
            return Action::Warning("No image or text found on the clipboard");
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let primary = if offer.primary { ":loc=primary" } else { "" };
        let request = format!(
            "\x1b]5522;type=read:id={id}{primary}:pw={}:name={};{}\x1b\\",
            offer.password,
            STANDARD.encode("Paste event"),
            STANDARD.encode(mime),
        );
        self.transfer = Some(Transfer {
            id,
            mime: mime.to_owned(),
            image,
            bytes: Vec::new(),
            deadline: Instant::now() + TIMEOUT,
            limit: if image.is_some() { limit } else { 20_000_000 },
        });
        Action::Request(request)
    }
}

pub fn store_image(mime: &str, extension: &str, bytes: &[u8]) -> io::Result<Value> {
    #[cfg(unix)]
    use std::fs::DirBuilder;
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;

    let attachment_id = uuid::Uuid::new_v4().simple().to_string();
    let dir = crate::sessions::data_dir()?.join("attachments");
    #[cfg(windows)]
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(format!("{attachment_id}.bin"));
    let mut file = crate::storage::private_file()
        .create_new(true)
        .open(&path)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(json!({
        "id": attachment_id,
        "name": format!("pasted-image.{extension}"),
        "size": bytes.len(),
        "mime_type": mime,
    }))
}

#[cfg(test)]
mod tests {
    use super::{Action, Paste};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    fn packet(paste: &mut Paste, body: &str, images: bool) -> Action {
        let key = |ch, modifiers| Event::Key(KeyEvent::new(KeyCode::Char(ch), modifiers));
        assert!(matches!(
            paste.event(&key(']', KeyModifiers::ALT), images, 100),
            Action::Consumed
        ));
        for ch in body.chars() {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            assert!(matches!(
                paste.event(&key(ch, mods), images, 100),
                Action::Consumed
            ));
        }
        paste.event(&key('\\', KeyModifiers::ALT), images, 100)
    }

    #[test]
    fn native_paste_uses_the_terminal_offer_and_matches_the_response() {
        for (images, mime) in [(true, "aW1hZ2UvcG5n"), (false, "dGV4dC9wbGFpbg==")] {
            let mut paste = Paste::default();
            packet(&mut paste, "5522;type=read:status=OK:pw=dGVzdA==", images);
            packet(
                &mut paste,
                "5522;type=read:status=DATA:mime=Lg==:pw=dGVzdA==;aW1hZ2UvcG5nIHRleHQvcGxhaW4=",
                images,
            );
            let Action::Request(request) =
                packet(&mut paste, "5522;type=read:status=DONE:pw=dGVzdA==", images)
            else {
                panic!("expected clipboard read request");
            };
            assert!(request.ends_with(&format!(";{mime}\x1b\\")));
            let id = request
                .split_once(":id=")
                .unwrap()
                .1
                .split(':')
                .next()
                .unwrap();
            packet(
                &mut paste,
                &format!("5522;type=read:status=DATA:id={id}:mime={mime};cGFzdGU="),
                images,
            );
            let result = packet(
                &mut paste,
                &format!("5522;type=read:status=DONE:id={id}"),
                images,
            );
            match result {
                Action::Image { bytes, .. } if images => assert_eq!(bytes, b"paste"),
                Action::Text(text) if !images => assert_eq!(text, "paste"),
                _ => panic!("expected the requested clipboard data"),
            }
            assert!(!paste.reading());
        }
    }
}

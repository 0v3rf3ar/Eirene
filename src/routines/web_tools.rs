use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    net::{IpAddr, TcpListener, ToSocketAddrs},
    process::{Child, Stdio},
    time::Instant,
};

pub(super) fn specs(full: bool) -> Vec<Value> {
    let spec = |name, description, properties, required| {
        json!({"name":name,"description":description,
        "parameters":{"type":"object","properties":properties,"required":required}})
    };
    let mut tools = vec![spec(
        "web_fetch",
        "Read one public HTTP page as text.",
        json!({"url":{"type":"string"}}),
        vec!["url"],
    )];
    if full {
        tools.extend([
            spec("http_request","Send an explicit HTTP request to a user-authorized service.",json!({"url":{"type":"string"},"method":{"type":"string"},"body":{"type":"string"},"headers":{"type":"object"}}),vec!["url","method"]),
            spec("browser_inspect","Open a page in a fresh Chromium profile and inspect its visible text.",json!({"url":{"type":"string"}}),vec!["url"]),
            spec("browser_screenshot","Capture a page as a PNG in the workspace.",json!({"url":{"type":"string"},"path":{"type":"string"}}),vec!["url","path"]),
            spec("browser_interact","Run a bounded sequence of Chromium actions. Select elements with CSS selectors.",json!({"url":{"type":"string"},"actions":{"type":"array","items":{"type":"object","properties":{"action":{"type":"string"},"url":{"type":"string"},"selector":{"type":"string"},"text":{"type":"string"},"milliseconds":{"type":"integer"},"expression":{"type":"string"}},"required":["action"]}}}),vec!["url","actions"]),
        ]);
    }
    tools
}

fn checked_url(url: &str) -> io::Result<(&str, u16)> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| error("expected an HTTP URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority.contains(['@', '%'])
        || url
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" \\".contains(&byte))
    {
        return Err(error("invalid HTTP URL"));
    }
    let default = if scheme == "https" { 443 } else { 80 };
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest
            .split_once(']')
            .ok_or_else(|| error("invalid IPv6 authority"))?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(io::Error::other)?;
        Ok((
            host,
            if port.is_empty() {
                default
            } else {
                port.strip_prefix(':')
                    .and_then(|port| port.parse().ok())
                    .ok_or_else(|| error("invalid HTTP port"))?
            },
        ))
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, Some(default)), |(host, port)| {
                (host, port.parse().ok())
            });
        if host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        {
            return Err(error("invalid HTTP host"));
        }
        Ok((host, port.ok_or_else(|| error("invalid HTTP port"))?))
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !ip.is_documentation()
                && a != 0
                && a < 224
                && a != 192
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 198 && matches!(b, 18 | 19))
        }
        IpAddr::V6(ip) => {
            let blocks = ip.segments();
            (blocks[0] & 0xe000 == 0x2000)
                && !(blocks[0] == 0x2001 && blocks[1] < 0x200)
                && !(blocks[0] == 0x2001 && blocks[1] == 0xdb8)
                && blocks[0] != 0x2002
        }
    }
}

fn fetch(url: &str, remaining: Duration) -> io::Result<String> {
    let (host, port) = checked_url(url)?;
    let address = (host, port)
        .to_socket_addrs()?
        .find(|address| public(address.ip()))
        .ok_or_else(|| error("web_fetch requires a public network address"))?;
    let ip = address.ip();
    let ip_text = match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--fail",
        "--proto",
        "=http,https",
        "--noproxy",
        "*",
        "--max-filesize",
        "1048576",
        "--url",
        url,
    ]);
    if host.parse::<IpAddr>().is_err() {
        command.args(["--resolve", &format!("{host}:{port}:{ip_text}")]);
    }
    let output = scheduler::checked_bytes(
        &mut command,
        remaining.min(Duration::from_secs(20)),
        1_048_576,
    )?;
    let text = String::from_utf8_lossy(&output);
    if !text.trim_start().starts_with('<') {
        return Ok(text.chars().take(24_000).collect());
    }
    use std::sync::LazyLock;
    static HIDDEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?is)<(?:script|style)\b[^>]*>.*?</(?:script|style)\s*>|<!--.*?-->")
            .unwrap()
    });
    static TAGS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)<[^>]*>").unwrap());
    let visible = HIDDEN.replace_all(&text, " ");
    Ok(TAGS
        .replace_all(&visible, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(24_000)
        .collect())
}

fn http_request(args: &Value, remaining: Duration) -> io::Result<String> {
    let url = args["url"]
        .as_str()
        .ok_or_else(|| error("expected a URL"))?;
    checked_url(url)?;
    let method = args["method"]
        .as_str()
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(error("unsupported HTTP method"));
    }
    let mut config = format!("url = {}\nrequest = {}\n", json!(url), json!(method));
    if let Some(body) = args["body"].as_str() {
        if body.len() > 1_048_576 {
            return Err(error("HTTP request body is too large"));
        }
        config.push_str(&format!("data-binary = {}\n", json!(body)));
    }
    for (name, value) in args["headers"].as_object().into_iter().flatten() {
        let value = value
            .as_str()
            .ok_or_else(|| error("expected an HTTP header value"))?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || value.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(error("invalid HTTP header"));
        }
        config.push_str(&format!("header = {}\n", json!(format!("{name}: {value}"))));
    }
    let output = scheduler::command_output(
        Command::new("curl").args([
            "--disable",
            "--silent",
            "--proto",
            "=https,http",
            "--max-filesize",
            "1048576",
            "--write-out",
            "\nHTTP %{http_code}",
            "--config",
            "-",
        ]),
        remaining.min(Duration::from_secs(20)),
        extensions::private_input(config.as_bytes())?,
    )?;
    if !output.status.success() {
        return Err(error("HTTP transport failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .chars()
        .take(24_000)
        .collect())
}

pub(super) fn call(
    name: &str,
    args: &Value,
    workspace: &Path,
    full: bool,
    deadline: Instant,
) -> io::Result<String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if name == "web_fetch" {
        return fetch(args["url"].as_str().unwrap_or_default(), remaining);
    }
    if !full {
        return Err(error("this tool requires explicit full access"));
    }
    if name == "http_request" {
        return http_request(args, remaining);
    }
    let url = args["url"]
        .as_str()
        .ok_or_else(|| error("expected a browser URL"))?;
    checked_url(url)?;
    let deadline = deadline.min(Instant::now() + Duration::from_secs(60));
    let browser = Browser::open(deadline)?;
    if name == "browser_screenshot" {
        let width = args["width"].as_u64().unwrap_or(1200).clamp(200, 2400);
        let height = args["height"].as_u64().unwrap_or(900).clamp(200, 1800);
        browser.request(
            "POST",
            "/window/rect",
            Some(json!({"width":width,"height":height})),
        )?;
    }
    browser.request("POST", "/url", Some(json!({"url":url})))?;
    if name == "browser_screenshot" {
        let path = crate::workspace_path::resolve(
            workspace,
            args["path"].as_str().unwrap_or_default(),
            true,
        )?;
        crate::sandbox::check_write(workspace, &path)?;
        let data = browser.request("GET", "/screenshot", None)?;
        let bytes = STANDARD
            .decode(
                data.as_str()
                    .ok_or_else(|| error("browser returned no screenshot"))?,
            )
            .map_err(io::Error::other)?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.len() > 4 * 1024 * 1024 {
            return Err(error("invalid or oversized browser screenshot"));
        }
        super::native_tools::write_at(
            &super::native_tools::open_workspace_path(workspace, path.parent().unwrap())?,
            path.file_name().unwrap(),
            &bytes,
        )?;
        return Ok(format!("Saved {}", path.display()));
    }
    let mut observations = Vec::new();
    for step in args["actions"].as_array().into_iter().flatten().take(25) {
        match step["action"].as_str() {
            Some("navigate") => {
                let url = step["url"]
                    .as_str()
                    .ok_or_else(|| error("navigate requires a URL"))?;
                checked_url(url)?;
                browser.request("POST", "/url", Some(json!({"url":url})))?;
            }
            Some(operation @ ("click" | "type" | "text")) => {
                let selector = step["selector"]
                    .as_str()
                    .ok_or_else(|| error("browser action requires a CSS selector"))?;
                let element = browser.element(selector)?;
                match operation {
                    "click" => {
                        browser.request(
                            "POST",
                            &format!("/element/{element}/click"),
                            Some(json!({})),
                        )?;
                    }
                    "type" => {
                        browser.request(
                            "POST",
                            &format!("/element/{element}/value"),
                            Some(json!({"text":step["text"]})),
                        )?;
                    }
                    _ => observations.push(
                        browser
                            .request("GET", &format!("/element/{element}/text"), None)?
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                }
            }
            Some("wait") => std::thread::sleep(Duration::from_millis(
                step["milliseconds"].as_u64().unwrap_or(100).min(2000),
            )),
            Some("evaluate") => {
                let expression = step["expression"]
                    .as_str()
                    .filter(|source| source.len() <= 16_000)
                    .ok_or_else(|| error("evaluate requires a bounded JavaScript expression"))?;
                let value = browser.request(
                    "POST",
                    "/execute/sync",
                    Some(json!({"script":format!("return ({expression});"),"args":[]})),
                )?;
                observations.push(value.to_string().chars().take(12_000).collect());
            }
            Some("dom") => observations.push(
                browser
                    .request("GET", "/source", None)?
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(12_000)
                    .collect(),
            ),
            _ => return Err(error("unknown browser action")),
        }
    }
    let body = browser.element("body")?;
    observations.push(
        browser
            .request("GET", &format!("/element/{body}/text"), None)?
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    );
    Ok(observations.join("\n\n").chars().take(24_000).collect())
}

struct Browser {
    child: Child,
    profile: PathBuf,
    url: String,
    id: String,
    deadline: Instant,
}

impl Browser {
    fn open(deadline: Instant) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let profile = std::env::temp_dir().join(format!("eirene-browser-{}", uuid::Uuid::new_v4()));
        #[cfg(windows)]
        use crate::windows_process::ProcessGroup;
        #[cfg(unix)]
        use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
        #[cfg(unix)]
        fs::DirBuilder::new().mode(0o700).create(&profile)?;
        #[cfg(windows)]
        fs::create_dir(&profile)?;
        drop(listener);
        let child = Command::new("chromedriver")
            .arg(format!("--port={port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
        let mut browser = match child {
            Ok(child) => Self {
                child,
                profile,
                url: format!("http://127.0.0.1:{port}"),
                id: String::new(),
                deadline,
            },
            Err(err) => {
                let _ = fs::remove_dir_all(profile);
                return Err(err);
            }
        };
        loop {
            if browser.raw("GET", "/status", None).is_ok() {
                break;
            }
            if browser.child.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(error("ChromeDriver did not start"));
            }
            std::thread::sleep(Duration::from_millis(75));
        }
        let mut options = json!({"args":["--headless=new","--no-first-run","--disable-background-networking",
            "--disable-extensions","--disable-sync","--disable-dev-shm-usage",
            format!("--user-data-dir={}", browser.profile.display())]});
        if let Some(path) = std::env::var_os("EIRENE_CHROMIUM") {
            options["binary"] = json!(path);
        }
        let reply = browser.raw("POST","/session",Some(json!({"capabilities":{"alwaysMatch":{
            "browserName":"chrome","timeouts":{"pageLoad":20000,"script":10000},"goog:chromeOptions":options
        }}})))?;
        browser.id = identifier(&reply, "sessionId")?.to_owned();
        Ok(browser)
    }
    fn raw(&self, method: &str, route: &str, body: Option<Value>) -> io::Result<Value> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(error("browser deadline reached"));
        }
        let mut command = Command::new("curl");
        command.args([
            "--disable",
            "--silent",
            "--fail",
            "--noproxy",
            "*",
            "--proto",
            "=http",
            "--request",
            method,
            "--max-filesize",
            "8388608",
            "--url",
            &format!("{}{}", self.url, route),
        ]);
        let input = if let Some(body) = body {
            command.args([
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
            ]);
            extensions::private_input(body.to_string().as_bytes())?
        } else {
            Stdio::null()
        };
        let output =
            scheduler::command_output(&mut command, remaining.min(Duration::from_secs(25)), input)?;
        if !output.status.success() {
            return Err(error("ChromeDriver command failed"));
        }
        // The transport is bounded separately from the model-facing text.
        let reply: Value = serde_json::from_slice(&output.stdout)?;
        Ok(reply["value"].clone())
    }
    fn request(&self, method: &str, route: &str, body: Option<Value>) -> io::Result<Value> {
        self.raw(method, &format!("/session/{}{route}", self.id), body)
    }
    fn element(&self, selector: &str) -> io::Result<String> {
        let value = self.request(
            "POST",
            "/element",
            Some(json!({"using":"css selector","value":selector})),
        )?;
        Ok(identifier(&value, "element-6066-11e4-a52e-4f735466cecf")?.to_owned())
    }
}

fn identifier<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value[name]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
        .ok_or_else(|| error("ChromeDriver returned an invalid identifier"))
}

impl Drop for Browser {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = self.child.kill();
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.profile);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_checks_addresses_and_rejects_ambiguous_authorities() {
        for address in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.1",
            "100.100.0.1",
            "192.168.1.1",
            "::1",
            "fc00::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public(address.parse().unwrap()), "{address}");
        }
        assert!(public("8.8.8.8".parse().unwrap()));
        assert!(checked_url("https://public.example@127.0.0.1/").is_err());
        assert!(checked_url("file:///etc/passwd").is_err());
        assert_eq!(
            checked_url("http://[::1]:9000/path").unwrap(),
            ("::1", 9000)
        );
    }
}

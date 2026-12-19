use crate::{
    mcp::valid_name,
    providers::chatgpt::auth::{form, wait_for_callback},
    routines::{extensions::private_input, scheduler},
    sessions, storage,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    fs, io,
    net::TcpListener,
    path::PathBuf,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn origin(url: &str) -> io::Result<&str> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| error("invalid OAuth URL"))?;
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        || url
            .bytes()
            .any(|b| b.is_ascii_control() || b" \\#".contains(&b))
        || !(scheme == "https"
            || (scheme == "http"
                && (host == "127.0.0.1"
                    || host.starts_with("127.0.0.1:")
                    || host == "[::1]"
                    || host.starts_with("[::1]:"))))
    {
        return Err(error(
            "OAuth endpoints require HTTPS or a local loopback address",
        ));
    }
    Ok(&url[..scheme.len() + 3 + host.len()])
}

fn request(url: &str, verb: &str, content: Option<(&str, &str)>) -> io::Result<(String, Value)> {
    origin(url)?;
    let mut config = format!("url = {}\nrequest = {}\n", json!(url), json!(verb));
    if let Some((mime, content)) = content {
        config.push_str(&format!(
            "header = {}\ndata-binary = {}\n",
            json!(format!("Content-Type: {mime}")),
            json!(content)
        ));
    }
    let mut curl = Command::new("curl");
    curl.args([
        "--disable",
        "--silent",
        "--include",
        "--proto",
        "=https,http",
        "--max-filesize",
        "524288",
        "--config",
        "-",
    ]);
    let output = scheduler::command_output(
        &mut curl,
        Duration::from_secs(20),
        private_input(config.as_bytes())?,
    )?;
    if !output.status.success() {
        return Err(error("OAuth HTTP request failed"));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    let mut body = text;
    let mut headers = "";
    while body.starts_with("HTTP/") {
        let (block, rest) = body
            .split_once("\r\n\r\n")
            .or_else(|| body.split_once("\n\n"))
            .ok_or_else(|| error("invalid OAuth HTTP response"))?;
        headers = block;
        body = rest;
    }
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    let value = serde_json::from_str(body).unwrap_or(Value::Null);
    if status.starts_with('2') || status == "401" {
        Ok((headers.to_owned(), value))
    } else {
        Err(error(format!("OAuth endpoint returned HTTP {status}")))
    }
}

fn endpoint(metadata: &Value, name: &str) -> io::Result<String> {
    let url = metadata[name]
        .as_str()
        .ok_or_else(|| error(format!("authorization server omitted {name}")))?;
    origin(url)?;
    Ok(url.into())
}

fn record_path(name: &str) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(error("invalid MCP server name"));
    }
    let dir = sessions::data_dir()?.join("mcp-oauth");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{name}.json")))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The OAuth discovery a browser sign-in starts from: where the resource's
/// protection lives, which authorization server guards it, and the endpoints
/// the flow needs.
struct Discovery {
    resource: String,
    issuer: String,
    authorization: String,
    token: String,
    metadata: Value,
    scopes: Vec<String>,
}

fn discover(definition: &Value) -> io::Result<Discovery> {
    let resource = definition["url"]
        .as_str()
        .ok_or_else(|| error("OAuth requires a remote MCP server"))?
        .to_owned();
    let server = origin(&resource)?;
    let resource_path = resource[server.len()..]
        .split('?')
        .next()
        .unwrap_or_default();
    let challenge = request(&resource, "GET", None)
        .ok()
        .and_then(|(headers, _)| {
            headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find_map(|(key, value)| {
                    if !key.eq_ignore_ascii_case("www-authenticate") {
                        return None;
                    }
                    let value = value
                        .split_once("resource_metadata=\"")?
                        .1
                        .split_once('"')?
                        .0;
                    Some(value.to_owned())
                })
        });
    let known = format!("{server}/.well-known/oauth-protected-resource{resource_path}");
    let fallback = format!("{server}/.well-known/oauth-protected-resource");
    let (_, protected) = request(challenge.as_deref().unwrap_or(&known), "GET", None)
        .or_else(|_| request(&fallback, "GET", None))?;
    if protected["resource"] != resource {
        return Err(error("OAuth metadata identifies a different MCP resource"));
    }
    let issuer = protected["authorization_servers"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(Value::as_str)
        .ok_or_else(|| error("MCP server did not advertise an authorization server"))?
        .to_owned();
    let authority = origin(&issuer)?;
    if issuer.contains('?') {
        return Err(error("invalid OAuth issuer"));
    }
    let suffix = issuer[authority.len()..].trim_end_matches('/');
    let (_, metadata) = request(
        &format!("{authority}/.well-known/oauth-authorization-server{suffix}"),
        "GET",
        None,
    )
    .or_else(|_| {
        request(
            &format!(
                "{}/.well-known/openid-configuration",
                issuer.trim_end_matches('/')
            ),
            "GET",
            None,
        )
    })?;
    if metadata["issuer"] != issuer
        || !metadata["code_challenge_methods_supported"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|method| method == "S256"))
    {
        return Err(error(
            "authorization metadata issuer or PKCE capability did not match",
        ));
    }
    let authorization = endpoint(&metadata, "authorization_endpoint")?;
    let token = endpoint(&metadata, "token_endpoint")?;
    let scopes = protected["scopes_supported"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(Discovery {
        resource,
        issuer,
        authorization,
        token,
        metadata,
        scopes,
    })
}

/// Whether the resource advertises an OAuth authorization server — the
/// discovery a browser sign-in starts from. `Ok(false)` when the server
/// answers but offers no OAuth, so a Bearer token is the way in instead;
/// `Err` when it cannot be reached or its metadata does not line up.
pub fn advertises_oauth(definition: &Value) -> io::Result<bool> {
    match discover(definition) {
        Ok(_) => Ok(true),
        Err(err) if offers_no_oauth(&err.to_string()) => Ok(false),
        Err(err) => Err(err),
    }
}

/// The errors a server gives when it simply has no OAuth page: it answered,
/// but its protected-resource metadata is missing, names a different
/// resource, or leaves out an endpoint. Everything else (a dead endpoint,
/// broken metadata) stays an error so an outage is not mistaken for "no
/// OAuth" and answered with a token prompt that could never work.
fn offers_no_oauth(text: &str) -> bool {
    text.contains("did not advertise an authorization server")
        || text.contains("identifies a different MCP resource")
        || text.contains("returned HTTP 404")
        || text.contains("omitted ")
}

pub fn login(
    name: &str,
    definition: &Value,
    announce: impl FnOnce(&str) -> io::Result<()>,
    check: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let discovery = discover(definition)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let redirect = format!(
        "http://127.0.0.1:{}/auth/callback",
        listener.local_addr()?.port()
    );
    let client_id = if let Some(client) = definition["oauth"]["client_id"].as_str() {
        client.to_owned()
    } else {
        let registration = endpoint(&discovery.metadata, "registration_endpoint")?;
        let body = json!({"client_name":"eirene","redirect_uris":[redirect],"grant_types":["authorization_code","refresh_token"],
            "response_types":["code"],"token_endpoint_auth_method":"none"}).to_string();
        let (_, client) = request(&registration, "POST", Some(("application/json", &body)))?;
        if client["token_endpoint_auth_method"]
            .as_str()
            .is_some_and(|method| method != "none")
            || client["redirect_uris"]
                .as_array()
                .is_some_and(|uris| !uris.iter().any(|uri| uri == &redirect))
        {
            return Err(error(
                "OAuth server did not register a public loopback client",
            ));
        }
        client["client_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| error("OAuth registration returned no client ID"))?
            .into()
    };
    let random = || {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    };
    let state = random();
    let verifier = random();
    let pkce = URL_SAFE_NO_PAD.encode(crate::identity::sha256(verifier.as_bytes()));
    let scope = definition["oauth"]["scope"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| discovery.scopes.join(" "));
    let params = form(&[
        ("client_id", &client_id),
        ("redirect_uri", &redirect),
        ("resource", &discovery.resource),
        ("response_type", "code"),
        ("code_challenge", &pkce),
        ("code_challenge_method", "S256"),
        ("state", &state),
        ("scope", &scope),
    ]);
    announce(&format!(
        "{}{}{params}",
        discovery.authorization,
        if discovery.authorization.contains('?') {
            "&"
        } else {
            "?"
        }
    ))?;
    let callback = wait_for_callback(listener, &state, check)?;
    if callback
        .get("iss")
        .is_some_and(|received| received != &discovery.issuer)
    {
        return Err(error("OAuth issuer returned in callback did not match"));
    }
    let code = callback
        .get("code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| error("OAuth authorization was declined"))?;
    let body = form(&[
        ("grant_type", "authorization_code"),
        ("client_id", &client_id),
        ("code", code),
        ("redirect_uri", &redirect),
        ("code_verifier", &verifier),
        ("resource", &discovery.resource),
    ]);
    let (_, granted) = request(
        &discovery.token,
        "POST",
        Some(("application/x-www-form-urlencoded", &body)),
    )?;
    let mut record = json!({"url":discovery.resource,"issuer":discovery.issuer,"client_id":client_id,"token_endpoint":discovery.token});
    apply_token(&mut record, &granted)?;
    let path = record_path(name)?;
    let lock = storage::private_file()
        .create(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock()?;
    storage::replace(&path, &serde_json::to_vec(&record)?, || Ok(()))
}

fn apply_token(record: &mut Value, granted: &Value) -> io::Result<()> {
    let access = granted["access_token"]
        .as_str()
        .filter(|value| !value.is_empty() && !value.bytes().any(|b| b.is_ascii_control()))
        .ok_or_else(|| error("OAuth response returned no usable access token"))?;
    if !granted["token_type"]
        .as_str()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
    {
        return Err(error("unsupported OAuth token type"));
    }
    record["access"] = json!(access);
    record["expires_at"] = json!(
        granted["expires_in"]
            .as_u64()
            .map(|seconds| now().saturating_add(seconds))
    );
    if let Some(token) = granted["refresh_token"].as_str() {
        record["refresh"] = json!(token);
    }
    Ok(())
}

pub fn bearer(name: &str, resource: &str) -> io::Result<Option<String>> {
    let path = record_path(name)?;
    if !path.is_file() {
        return Ok(None);
    }
    let lock = storage::private_file()
        .create(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock()?;
    let mut record: Value = serde_json::from_slice(&fs::read(&path)?)?;
    if record["url"] != resource {
        return Ok(None);
    }
    if record["expires_at"]
        .as_u64()
        .is_some_and(|time| time <= now().saturating_add(30))
    {
        let refresh = record["refresh"]
            .as_str()
            .ok_or_else(|| error(format!("MCP credentials expired; run /mcp login {name}")))?;
        let token = record["token_endpoint"]
            .as_str()
            .ok_or_else(|| error("missing OAuth token endpoint"))?;
        let client = record["client_id"]
            .as_str()
            .ok_or_else(|| error("missing OAuth client ID"))?;
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("refresh_token", refresh),
            ("resource", resource),
        ]);
        let (_, granted) = request(
            token,
            "POST",
            Some(("application/x-www-form-urlencoded", &body)),
        )?;
        apply_token(&mut record, &granted)?;
        storage::replace(&path, &serde_json::to_vec(&record)?, || Ok(()))?;
    }
    Ok(record["access"].as_str().map(str::to_owned))
}

pub fn forget(name: &str) -> io::Result<()> {
    let path = record_path(name)?;
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_tls_and_restricts_insecure_oauth_to_loopback() {
        assert_eq!(
            origin("https://server.example/mcp").unwrap(),
            "https://server.example"
        );
        assert_eq!(
            origin("http://127.0.0.1:8080/mcp").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(origin("http://server.example/mcp").is_err());
        assert!(origin("https://server.example@other.example/mcp").is_err());
        assert!(origin("https://server.example/path#fragment").is_err());
    }

    #[test]
    fn tells_no_oauth_offers_from_real_errors() {
        // The server answered but has no OAuth page: a Bearer token is the
        // way in instead.
        assert!(offers_no_oauth("OAuth endpoint returned HTTP 404"));
        assert!(offers_no_oauth(
            "MCP server did not advertise an authorization server"
        ));
        assert!(offers_no_oauth(
            "OAuth metadata identifies a different MCP resource"
        ));
        assert!(offers_no_oauth(
            "authorization server omitted token_endpoint"
        ));
        // An outage or broken metadata must stay an error, so no token
        // prompt is offered for a server that cannot be reached at all.
        assert!(!offers_no_oauth("OAuth HTTP request failed"));
        assert!(!offers_no_oauth(
            "OAuth endpoints require HTTPS or a local loopback address"
        ));
        assert!(!offers_no_oauth("OAuth endpoint returned HTTP 500"));
        assert!(!offers_no_oauth("connection refused"));
    }

    #[test]
    fn refresh_retains_the_previous_refresh_token_if_omitted() {
        let mut record = json!({"refresh":"previous"});
        apply_token(
            &mut record,
            &json!({"access_token":"replacement","token_type":"Bearer","expires_in":60}),
        )
        .unwrap();
        assert_eq!(record["access"], "replacement");
        assert_eq!(record["refresh"], "previous");
        assert!(record["expires_at"].as_u64().unwrap() > now());
        assert!(
            apply_token(
                &mut record,
                &json!({"access_token":"invalid\r\nvalue","token_type":"Bearer"})
            )
            .is_err()
        );
    }
}

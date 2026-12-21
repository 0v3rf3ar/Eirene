//! ChatGPT account selection, browser sign-in and local credential storage.

use super::CHATGPT_RESOURCE as RESOURCE;
use crate::{cancellation::Cancellation, storage};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ISSUER: &str = "https://auth.openai.com";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

pub enum AccountAction {
    Select(String),
    New,
    Reauthenticate(String),
    Logout(String),
}

pub fn account_choices() -> io::Result<(Vec<(String, AccountAction)>, usize)> {
    let store = load(&auth_path()?)?;
    let active = store["active"].as_str();
    let mut selected = None;
    let mut choices = Vec::new();
    for (id, record) in store["accounts"].as_object().unwrap() {
        let identity = ["email", "subject"]
            .iter()
            .filter_map(|field| record[*field].as_str())
            .find(|value| !value.is_empty())
            .unwrap_or(id);
        let suffix: String = id
            .chars()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let state = if Some(id.as_str()) == active {
            selected = Some(choices.len());
            if signed_in(record) {
                "active"
            } else {
                "active, signed out"
            }
        } else if signed_in(record) {
            "saved ChatGPT account"
        } else {
            "signed out"
        };
        let label = format!("{identity} ({suffix}) · {state}")
            .chars()
            .filter(|ch| !ch.is_control())
            .collect();
        choices.push((label, AccountAction::Select(id.clone())));
    }
    let new_index = choices.len();
    choices.push(("sign in to another account".into(), AccountAction::New));
    if let Some(id) = active.filter(|_| selected.is_some()) {
        choices.push((
            "sign in again to the active account".into(),
            AccountAction::Reauthenticate(id.into()),
        ));
        choices.push((
            "sign out of the active account".into(),
            AccountAction::Logout(id.into()),
        ));
    }
    Ok((choices, selected.unwrap_or(new_index)))
}

fn signed_in(record: &Value) -> bool {
    record["refresh_token"]
        .as_str()
        .is_some_and(|token| !token.is_empty())
}

fn auth_path() -> io::Result<std::path::PathBuf> {
    Ok(crate::sessions::data_dir()?.join("chatgpt/auth.json"))
}

pub fn select(id: &str, cancel: &Cancellation) -> io::Result<bool> {
    let path = auth_path()?;
    let _lock = lock(&path, cancel)?;
    let mut store = load(&path)?;
    let record = account(&store, id)?;
    if !signed_in(record) {
        return Ok(false);
    }
    store["active"] = json!(id);
    storage::replace(&path, &serde_json::to_vec_pretty(&store)?, || Ok(()))?;
    Ok(true)
}

fn account<'a>(store: &'a Value, id: &str) -> io::Result<&'a Value> {
    store["accounts"]
        .get(id)
        .filter(|record| record.is_object())
        .ok_or_else(|| io::Error::other("ChatGPT account is no longer saved"))
}

pub fn logout(id: &str, cancel: &Cancellation) -> io::Result<bool> {
    let path = auth_path()?;
    let _lock = lock(&path, cancel)?;
    let mut store = load(&path)?;
    if store["active"].as_str() != Some(id) {
        return Err(io::Error::other(
            "The active ChatGPT account changed; reopen the account menu",
        ));
    }
    let record = account(&store, id)?;
    let confirmed = if let Some(token) = record["refresh_token"]
        .as_str()
        .filter(|token| !token.is_empty())
    {
        (|| {
            let discovery = http_json("/.well-known/openid-configuration", None).ok()?;
            let endpoint = discovery["revocation_endpoint"]
                .as_str()?
                .strip_prefix(ISSUER)?;
            if !endpoint.starts_with('/') {
                return None;
            }
            let body = form(&[
                ("token", token),
                ("token_type_hint", "refresh_token"),
                ("client_id", record["client_id"].as_str()?),
            ]);
            http_request(endpoint, Some(&body), true).ok()
        })()
        .is_some()
    } else {
        true
    };
    let record = store["accounts"][id].as_object_mut().unwrap();
    for field in [
        "access_token",
        "refresh_token",
        "id_token",
        "scopes",
        "expires_at",
    ] {
        record.remove(field);
    }
    storage::replace(&path, &serde_json::to_vec_pretty(&store)?, || Ok(()))?;
    Ok(confirmed)
}

pub fn login(
    previous_id: Option<&str>,
    cancel: &Cancellation,
    show: impl FnOnce(String) -> io::Result<()>,
) -> io::Result<()> {
    let path = auth_path()?;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let (host, previous) = {
        let _lock = lock(&path, cancel)?;
        let mut store = load(&path)?;
        let previous = previous_id
            .map(|id| account(&store, id).cloned())
            .transpose()?;
        if store["host_id"].as_str().is_none() {
            store["host_id"] = json!(format!("urn:uuid:{}", uuid::Uuid::new_v4()));
            storage::replace(&path, &serde_json::to_vec_pretty(&store)?, || Ok(()))?;
        }
        (store["host_id"].as_str().unwrap().to_owned(), previous)
    };
    let registered_client = previous
        .as_ref()
        .and_then(|record| record["client_id"].as_str());
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let redirect = format!(
        "http://127.0.0.1:{}/auth/callback",
        listener.local_addr()?.port()
    );
    let random = || {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    };
    let state = random();
    let nonce = random();
    let verifier = format!("{}{}", random(), random());
    let challenge = URL_SAFE_NO_PAD.encode(crate::identity::sha256(verifier.as_bytes()));
    let mut params = vec![
        (
            "client_id",
            registered_client.unwrap_or("dynamic_agent_client"),
        ),
        ("ext_agent_host_id", &host),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("scope", SCOPES),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ];
    if let Some(previous) = &previous {
        if let Some(email) = previous["email"].as_str().filter(|email| !email.is_empty()) {
            params.push(("login_hint", email));
        }
    } else {
        params.push(("agent_name_hint", "eirene"));
    }
    let query = form(&params);
    show(format!("{ISSUER}/api/accounts/authorize?{query}"))?;
    let callback = wait_callback(listener, &state, cancel)?;
    if callback.contains_key("error") {
        return Err(io::Error::other("ChatGPT sign-in was declined"));
    }
    let client = callback
        .get("client_id")
        .map(String::as_str)
        .or(registered_client)
        .filter(|id| !id.is_empty() && *id != "dynamic_agent_client")
        .filter(|id| registered_client.is_none_or(|expected| *id == expected))
        .ok_or_else(|| io::Error::other("ChatGPT did not register a client ID"))?;
    let code = callback
        .get("code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| io::Error::other("ChatGPT authorization code is missing"))?;
    let tokens = http_json(
        "/api/accounts/oauth/token",
        Some(&form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client),
            ("code", code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", RESOURCE),
        ])),
    )?;
    let jwt = tokens["id_token"]
        .as_str()
        .ok_or_else(|| io::Error::other("ChatGPT returned no identity token"))?;
    let claims = verify(jwt, client, &nonce, || {
        http_json("/.well-known/jwks.json", None)
    })?;
    if previous
        .as_ref()
        .is_some_and(|record| claims["sub"] != record["subject"])
    {
        return Err(io::Error::other(
            "Sign-in returned a different ChatGPT account",
        ));
    }
    let scopes = tokens["scope"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>();
    if !scopes.contains(&"resource.invoke")
        || !scopes.contains(&"chatgpt.tokens.use.direct")
        || tokens["access_token"].as_str().is_none_or(str::is_empty)
        || tokens["refresh_token"].as_str().is_none_or(str::is_empty)
        || !tokens["token_type"]
            .as_str()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
    {
        return Err(io::Error::other(
            "ChatGPT did not grant plan access and refresh credentials",
        ));
    }
    let lifetime = tokens["expires_in"]
        .as_u64()
        .or_else(|| tokens["expires_in"].as_str()?.parse().ok())
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| io::Error::other("ChatGPT returned invalid credential expiry"))?;
    let _lock = lock(&path, cancel)?;
    let mut store = load(&path)?;
    if let (Some(id), Some(previous)) = (previous_id, previous.as_ref())
        && account(&store, id)? != previous
    {
        return Err(io::Error::other(
            "ChatGPT credentials changed during sign-in; try again",
        ));
    }
    store["accounts"][client] = json!({
        "client_id":client, "subject":claims["sub"], "email":claims["email"], "issuer":ISSUER,
        "access_token":tokens["access_token"], "refresh_token":tokens["refresh_token"], "id_token":jwt,
        "scopes":scopes, "expires_at":now().saturating_add(lifetime),
    });
    store["active"] = json!(client);
    storage::replace(&path, &serde_json::to_vec_pretty(&store)?, || Ok(()))
}

fn load(path: &Path) -> io::Result<Value> {
    match fs::read(path) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            if !value["accounts"].is_object() {
                return Err(io::Error::other("invalid ChatGPT credential store"));
            }
            Ok(value)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(json!({"accounts":{}})),
        Err(err) => Err(err),
    }
}

fn lock(path: &Path, cancel: &Cancellation) -> io::Result<fs::File> {
    let file = storage::private_file()
        .create(true)
        .open(path.with_extension("lock"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        cancel.check()?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25))
            }
            Err(err) => return Err(io::Error::other(err)),
        }
    }
}

pub(crate) fn form(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{key}={}", crate::providers::percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn decode(value: &str) -> Option<String> {
    let mut chars = value.bytes();
    let mut data = Vec::new();
    while let Some(byte) = chars.next() {
        data.push(match byte {
            b'%' => {
                ((chars.next()? as char).to_digit(16)? * 16
                    + (chars.next()? as char).to_digit(16)?) as u8
            }
            b'+' => b' ',
            byte => byte,
        });
    }
    String::from_utf8(data).ok()
}

fn query(target: &str, state: &str) -> Option<BTreeMap<String, String>> {
    let (_, raw) = target
        .split_once('?')
        .filter(|(path, _)| *path == "/auth/callback")?;
    let mut values = BTreeMap::new();
    for entry in raw.split('&') {
        let (key, value) = entry.split_once('=')?;
        if values.insert(decode(key)?, decode(value)?).is_some() {
            return None;
        }
    }
    let returned = values.get("state")?;
    if returned.len() != state.len()
        || returned
            .bytes()
            .zip(state.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            != 0
    {
        return None;
    }
    Some(values)
}

fn wait_callback(
    listener: TcpListener,
    state: &str,
    cancel: &Cancellation,
) -> io::Result<BTreeMap<String, String>> {
    wait_for_callback(listener, state, || cancel.check())
}

pub(crate) fn wait_for_callback(
    listener: TcpListener,
    state: &str,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<BTreeMap<String, String>> {
    let expiry = Instant::now() + Duration::from_secs(300);
    while Instant::now() < expiry {
        check()?;
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(err) => return Err(err),
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut request = String::new();
        let parsed = BufReader::new(&stream)
            .take(8192)
            .read_line(&mut request)
            .ok()
            .filter(|_| request.ends_with('\n'))
            .and_then(|_| {
                let mut fields = request.split_whitespace();
                if fields.next()? != "GET" {
                    return None;
                }
                query(fields.next()?, state)
            });
        let (status, body) = if parsed.is_some() {
            ("200 OK", "Sign-in received. Return to eirene.")
        } else {
            ("400 Bad Request", "Invalid sign-in callback.")
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if let Some(values) = parsed {
            return Ok(values);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "OAuth sign-in timed out",
    ))
}

fn http_json(endpoint: &str, form: Option<&str>) -> io::Result<Value> {
    Ok(serde_json::from_slice(&http_request(
        endpoint, form, false,
    )?)?)
}

fn http_request(endpoint: &str, form: Option<&str>, revocation: bool) -> io::Result<Vec<u8>> {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command
        .args([
            "--disable",
            "--silent",
            "--globoff",
            "--fail",
            "--proto",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "25",
            "--max-filesize",
            "262144",
            "--url",
            &format!("{ISSUER}{endpoint}"),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if revocation {
        command.args(["--write-out", "%{http_code}"]);
    }
    let output = if let Some(form) = form {
        command.args([
            "--header",
            "Content-Type: application/x-www-form-urlencoded",
            "--data-binary",
            "@-",
        ]);
        let mut child = command.stdin(Stdio::piped()).spawn()?;
        let sent = child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(form.as_bytes());
        let output = child.wait_with_output()?;
        sent?;
        output
    } else {
        command.stdin(Stdio::null()).output()?
    };
    if !output.status.success() || (revocation && !output.stdout.ends_with(b"200")) {
        return Err(io::Error::other(
            "ChatGPT sign-in service rejected the request",
        ));
    }
    Ok(output.stdout)
}

fn verify(
    jwt: &str,
    client: &str,
    nonce: &str,
    fetch_keys: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    let failure = || io::Error::other("ChatGPT identity token could not be verified");
    let (message, signature) = jwt.rsplit_once('.').ok_or_else(failure)?;
    let (header, claims) = message.split_once('.').ok_or_else(failure)?;
    let decode = |text| URL_SAFE_NO_PAD.decode(text).map_err(|_| failure());
    let header: Value = serde_json::from_slice(&decode(header)?)?;
    if header["alg"] != "RS256" || !header["kid"].is_string() {
        return Err(failure());
    }
    let keys = fetch_keys()?;
    let key = keys["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|key| key["kid"] == header["kid"] && key["kty"] == "RSA")
        .ok_or_else(failure)?;
    let integer = |name: &str| -> io::Result<Vec<u8>> {
        let bytes = decode(key[name].as_str().ok_or_else(failure)?)?;
        if bytes.is_empty() || bytes.len() > 1024 {
            return Err(failure());
        }
        Ok(bytes)
    };
    verify_rsa(
        &integer("n")?,
        &integer("e")?,
        message.as_bytes(),
        &decode(signature)?,
    )
    .map_err(|_| failure())?;
    let claims: Value = serde_json::from_slice(&decode(claims)?)?;
    let audience = &claims["aud"];
    if !(audience == client
        || audience.as_array().is_some_and(|items| {
            items.iter().any(|item| item == client) && (items.len() == 1 || claims["azp"] == client)
        }))
        || claims["iss"] != ISSUER
        || claims["nonce"] != nonce
        || claims["sub"].as_str().is_none_or(str::is_empty)
        || claims["exp"]
            .as_u64()
            .is_none_or(|time| time.saturating_add(5) < now())
        || claims["iat"]
            .as_u64()
            .is_none_or(|time| time > now().saturating_add(5))
    {
        return Err(failure());
    }
    Ok(claims)
}

#[cfg(unix)]
fn verify_rsa(modulus: &[u8], exponent: &[u8], message: &[u8], signature: &[u8]) -> io::Result<()> {
    use openssl::{
        bn::BigNum,
        hash::MessageDigest,
        pkey::PKey,
        rsa::{Padding, Rsa},
        sign::Verifier,
    };

    let rsa =
        Rsa::from_public_components(BigNum::from_slice(modulus)?, BigNum::from_slice(exponent)?)?;
    let key = PKey::from_rsa(rsa)?;
    let mut verifier = Verifier::new(MessageDigest::sha256(), &key)?;
    verifier.set_rsa_padding(Padding::PKCS1)?;
    verifier.update(message)?;
    if !verifier.verify(signature)? {
        return Err(io::Error::other("Invalid RS256 signature"));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_rsa(modulus: &[u8], exponent: &[u8], message: &[u8], signature: &[u8]) -> io::Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_PAD_PKCS1, BCRYPT_PKCS1_PADDING_INFO, BCRYPT_RSA_ALGORITHM, BCRYPT_RSAPUBLIC_BLOB,
        BCRYPT_RSAPUBLIC_MAGIC, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
        BCryptDestroyKey, BCryptImportKeyPair, BCryptOpenAlgorithmProvider, BCryptVerifySignature,
    };
    let mut blob = [
        BCRYPT_RSAPUBLIC_MAGIC,
        modulus.len() as u32 * 8,
        exponent.len() as u32,
        modulus.len() as u32,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect::<Vec<_>>();
    blob.extend(exponent);
    blob.extend(modulus);
    let mut algorithm = null_mut();
    let mut key = null_mut();
    let opened =
        unsafe { BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_RSA_ALGORITHM, null(), 0) };
    if opened < 0 {
        return Err(io::Error::other("could not open Windows RSA provider"));
    }
    let imported = unsafe {
        BCryptImportKeyPair(
            algorithm,
            null_mut(),
            BCRYPT_RSAPUBLIC_BLOB,
            &mut key,
            blob.as_ptr(),
            blob.len() as u32,
            0,
        )
    };
    let result = if imported < 0 {
        Err(io::Error::other("could not import the ChatGPT RSA key"))
    } else {
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        let digest = crate::identity::sha256(message);
        let verified = unsafe {
            BCryptVerifySignature(
                key,
                std::ptr::from_ref(&padding).cast(),
                digest.as_ptr(),
                digest.len() as u32,
                signature.as_ptr(),
                signature.len() as u32,
                BCRYPT_PAD_PKCS1,
            )
        };
        unsafe { BCryptDestroyKey(key) };
        if verified < 0 {
            Err(io::Error::other("invalid ChatGPT signature"))
        } else {
            Ok(())
        }
    };
    unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
    result
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_callback_to_the_expected_state() {
        let response = query(
            "/auth/callback?state=expected&code=a%2Bb&client_id=fixture",
            "expected",
        )
        .unwrap();
        assert_eq!(response["code"], "a+b");
        assert!(query("/auth/callback?state=expected&state=other", "expected").is_none());
        assert!(query("/auth/callback?state=unexpected", "expected").is_none());
        assert!(query("/other?state=expected", "expected").is_none());
    }

    #[test]
    fn verifies_signed_identity_and_rejects_modified_tokens() {
        use openssl::{hash::MessageDigest, pkey::PKey, rsa::Rsa, sign::Signer};

        let rsa = Rsa::generate(2048).unwrap();
        let keys = json!({"keys": [{"kid":"test", "kty":"RSA",
            "n":URL_SAFE_NO_PAD.encode(rsa.n().to_vec()),
            "e":URL_SAFE_NO_PAD.encode(rsa.e().to_vec())}]});
        let key = PKey::from_rsa(rsa).unwrap();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"test"}"#);
        let claims = json!({"iss":ISSUER,"aud":"client","nonce":"expected",
            "sub":"account","iat":now(),"exp":now()+300});
        let message = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let mut signer = Signer::new(MessageDigest::sha256(), &key).unwrap();
        signer.update(message.as_bytes()).unwrap();
        let mut signature = signer.sign_to_vec().unwrap();
        let token = format!("{message}.{}", URL_SAFE_NO_PAD.encode(&signature));
        let check = |jwt: &str, nonce: &str| verify(jwt, "client", nonce, || Ok(keys.clone()));
        assert_eq!(check(&token, "expected").unwrap(), claims);
        assert!(check(&token, "wrong").is_err());
        signature[0] ^= 1;
        let modified = format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature));
        assert!(check(&modified, "expected").is_err());
    }
}

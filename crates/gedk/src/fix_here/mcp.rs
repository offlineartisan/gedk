//! Client for an agent host's MCP endpoint, written against `std` alone.
//!
//! It covers what the popup needs: OAuth discovery (RFC 9728 and RFC 8414), client registration
//! (RFC 7591), the authorization-code grant with PKCE over a loopback redirect, JSON-RPC tool
//! calls over Streamable HTTP, and byte uploads. It speaks plain `http://` to this machine only:
//! a bearer token never leaves the loopback interface.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::json::{JsonVal, parse_json};

const PROTOCOL_VERSION: &str = "2025-06-18";

// ---------------------------------------------------------------------------------------------
// SHA-256, base64url, random bytes, percent-encoding
// ---------------------------------------------------------------------------------------------

pub(super) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *chunk = word.to_be_bytes();
    }
    out
}

/// Base64 with the URL-safe alphabet and no padding (RFC 4648 §5).
pub(super) fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match *chunk {
            [a, b, c] => (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c),
            [a, b] => (u32::from(a) << 16) | (u32::from(b) << 8),
            [a] => u32::from(a) << 16,
            _ => 0,
        };
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> shift) & 63) as usize] as char);
            }
        }
    }
    out
}

/// Bytes for the PKCE verifier and the `state` value.
pub(super) fn random_bytes(len: usize) -> Vec<u8> {
    #[cfg(unix)]
    {
        let mut buf = vec![0u8; len];
        if std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut buf))
            .is_ok()
        {
            return buf;
        }
    }
    // No random device to read. `RandomState` keys come from the OS random source, so hash
    // fresh ones together with the clock and the process id.
    let mut out = Vec::with_capacity(len + 32);
    let mut counter = 0u64;
    while out.len() < len {
        let mut seed = Vec::with_capacity(64);
        for _ in 0..4 {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(counter);
            seed.extend_from_slice(&hasher.finish().to_le_bytes());
            counter += 1;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        seed.extend_from_slice(&nanos.to_le_bytes());
        seed.extend_from_slice(&std::process::id().to_le_bytes());
        out.extend_from_slice(&sha256(&seed));
    }
    out.truncate(len);
    out
}

pub(super) fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(super) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// HTTP/1.1 over a loopback TcpStream
// ---------------------------------------------------------------------------------------------

/// An `http://` URL on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HttpUrl {
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl HttpUrl {
    pub(super) fn parse(url: &str) -> Result<Self, String> {
        let url = url.trim();
        let rest = url.strip_prefix("http://").ok_or_else(|| {
            format!("Can't reach {url}: only an http:// agent host on this machine is supported.")
        })?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (host, tail) = v6
                .split_once(']')
                .ok_or_else(|| format!("Malformed host in {url}"))?;
            (host, tail.strip_prefix(':'))
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        let port = match port {
            Some(text) => text
                .parse::<u16>()
                .map_err(|_| format!("Malformed port in {url}"))?,
            None => 80,
        };
        let parsed = Self {
            host: host.to_string(),
            port,
            path: path.to_string(),
        };
        if !parsed.is_loopback() {
            return Err(format!(
                "Can't reach {url}: the agent host must listen on this machine (127.0.0.1)."
            ));
        }
        Ok(parsed)
    }

    fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    pub(super) fn origin(&self) -> String {
        if self.host.contains(':') {
            format!("http://[{}]:{}", self.host, self.port)
        } else {
            format!("http://{}:{}", self.host, self.port)
        }
    }

    pub(super) fn with_path(&self, path: &str) -> Self {
        Self {
            host: self.host.clone(),
            port: self.port,
            path: path.to_string(),
        }
    }

    pub(super) fn same_origin(&self, other: &Self) -> bool {
        self.port == other.port && self.host.eq_ignore_ascii_case(&other.host)
    }
}

impl std::fmt::Display for HttpUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.origin(), self.path)
    }
}

#[derive(Debug)]
pub(super) struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Result<JsonVal, String> {
        parse_json(&self.text())
    }
}

/// Decodes as much of a chunked body as `raw` holds. Returns the bytes and whether the final
/// chunk was seen.
fn decode_chunked(raw: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let Some(line_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return (out, false);
        };
        let size_text = String::from_utf8_lossy(&raw[pos..pos + line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            return (out, true);
        };
        let start = pos + line_end + 2;
        if size == 0 {
            return (out, true);
        }
        if raw.len() < start + size {
            out.extend_from_slice(&raw[start.min(raw.len())..]);
            return (out, false);
        }
        out.extend_from_slice(&raw[start..start + size]);
        pos = start + size + 2;
        if pos > raw.len() {
            return (out, false);
        }
    }
}

/// Sends one request and reads the reply. `done`, when given, ends the read early once the body
/// so far satisfies it: an event stream stays open after the event the caller wants.
pub(super) fn http_request(
    url: &HttpUrl,
    method: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
    done: Option<&dyn Fn(&[u8]) -> bool>,
) -> Result<HttpResponse, String> {
    let deadline = Instant::now() + timeout;
    let unreachable = |err: std::io::Error| format!("Can't reach {}: {err}", url.origin());
    let addr = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(unreachable)?
        .next()
        .ok_or_else(|| format!("Can't resolve {}", url.origin()))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5)))
        .map_err(unreachable)?;
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));

    let host = if url.host.contains(':') {
        format!("[{}]:{}", url.host, url.port)
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let mut request = format!(
        "{method} {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        url.path,
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).map_err(unreachable)?;
    stream.write_all(body).map_err(unreachable)?;

    let mut raw = Vec::new();
    let mut parsed: Option<(u16, Vec<(String, String)>, usize)> = None;
    let mut buf = [0u8; 16 * 1024];
    let mut eof = false;
    loop {
        if parsed.is_none()
            && let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&raw[..end]).into_owned();
            let mut lines = head.split("\r\n");
            let status = lines
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse::<u16>().ok())
                .ok_or_else(|| format!("{} sent a malformed reply.", url.origin()))?;
            let headers = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                .collect();
            parsed = Some((status, headers, end + 4));
        }
        if let Some((status, headers, body_start)) = &parsed {
            let header = |name: &str| {
                headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.as_str())
            };
            let chunked = header("transfer-encoding")
                .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
            let length = header("content-length").and_then(|v| v.parse::<usize>().ok());
            let (decoded, complete) = if chunked {
                decode_chunked(&raw[*body_start..])
            } else {
                let have = &raw[*body_start..];
                match length {
                    Some(len) if have.len() >= len => (have[..len].to_vec(), true),
                    _ => (have.to_vec(), false),
                }
            };
            if complete || eof || done.is_some_and(|check| check(&decoded)) {
                return Ok(HttpResponse {
                    status: *status,
                    headers: headers.clone(),
                    body: decoded,
                });
            }
        } else if eof {
            return Err(format!("{} closed the connection early.", url.origin()));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{} did not answer within {}s.",
                url.origin(),
                timeout.as_secs()
            ));
        }
        match stream.read(&mut buf) {
            Ok(0) => eof = true,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(unreachable(err)),
        }
    }
}

/// `data:` payloads of the complete events in a `text/event-stream` body.
fn sse_payloads(body: &str) -> Vec<String> {
    let normalized = body.replace("\r\n", "\n");
    let mut payloads = Vec::new();
    let mut parts: Vec<&str> = normalized.split("\n\n").collect();
    // The text after the last blank line is an event still being written.
    parts.pop();
    for event in parts {
        let data: Vec<&str> = event
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect();
        if !data.is_empty() {
            payloads.push(data.join("\n"));
        }
    }
    payloads
}

// ---------------------------------------------------------------------------------------------
// OAuth: discovery, registration, PKCE authorization over a loopback redirect
// ---------------------------------------------------------------------------------------------

fn get_json(url: &HttpUrl, timeout: Duration) -> Result<JsonVal, String> {
    let resp = http_request(
        url,
        "GET",
        &[("Accept", "application/json")],
        &[],
        timeout,
        None,
    )?;
    if resp.status != 200 {
        return Err(format!("{url} answered HTTP {}.", resp.status));
    }
    resp.json().map_err(|err| format!("{url}: {err}"))
}

fn oauth_error(resp: &HttpResponse) -> String {
    let detail = resp.json().ok().and_then(|val| {
        val.str_field("error_description")
            .or_else(|| val.str_field("message"))
            .or_else(|| val.str_field("error"))
            .map(str::to_string)
    });
    detail.unwrap_or_else(|| format!("HTTP {}", resp.status))
}

/// A started authorization: the page to open and the listener the agent host redirects to.
pub(super) struct PendingAuthorization {
    /// Page where the user approves the connection.
    pub url: String,
    /// The MCP endpoint the token is for.
    pub mcp: HttpUrl,
    listener: TcpListener,
    redirect_uri: String,
    client_id: String,
    verifier: String,
    state: String,
    token_url: HttpUrl,
    revocation: Option<HttpUrl>,
    resource: String,
    client_name: String,
}

/// What an approved authorization yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Grant {
    pub token: String,
    pub client_id: String,
    pub mcp: HttpUrl,
    /// Where the token can be revoked, when the agent host offers that.
    pub revocation: Option<HttpUrl>,
}

impl Grant {
    /// Asks the agent host to revoke the token (RFC 7009). Best effort.
    pub(super) fn revoke(&self, timeout: Duration) {
        let Some(url) = &self.revocation else {
            return;
        };
        let form = form_encode(&[
            ("token", self.token.as_str()),
            ("token_type_hint", "access_token"),
            ("client_id", self.client_id.as_str()),
        ]);
        let _ = http_request(
            url,
            "POST",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            form.as_bytes(),
            timeout,
            None,
        );
    }
}

/// Reads the agent host's OAuth metadata, registers this app as a public client and builds the
/// authorization URL. Nothing is granted until the user approves that page.
pub(super) fn begin_authorization(
    origin: &HttpUrl,
    client_name: &str,
    timeout: Duration,
) -> Result<PendingAuthorization, String> {
    let resource_meta = get_json(
        &origin.with_path("/.well-known/oauth-protected-resource"),
        timeout,
    )?;
    let resource = resource_meta
        .str_field("resource")
        .ok_or("The agent host does not name an MCP endpoint.")?
        .to_string();
    let mcp = HttpUrl::parse(&resource)?;
    let issuer = resource_meta
        .get("authorization_servers")
        .and_then(JsonVal::as_array)
        .and_then(|servers| servers.first())
        .and_then(JsonVal::as_str)
        .ok_or("The agent host does not name an authorization server.")?;
    let issuer = HttpUrl::parse(issuer)?;
    let server_meta = get_json(
        &issuer.with_path("/.well-known/oauth-authorization-server"),
        timeout,
    )?;
    let endpoint = |name: &str| -> Result<HttpUrl, String> {
        let url = server_meta
            .str_field(name)
            .ok_or_else(|| format!("The agent host's OAuth metadata has no {name}."))?;
        HttpUrl::parse(url)
    };
    let authorization = endpoint("authorization_endpoint")?;
    let token_url = endpoint("token_endpoint")?;
    let registration = endpoint("registration_endpoint")?;
    let revocation = endpoint("revocation_endpoint").ok();
    if let Some(methods) = server_meta
        .get("code_challenge_methods_supported")
        .and_then(JsonVal::as_array)
        && !methods.iter().any(|m| m.as_str() == Some("S256"))
    {
        return Err("The agent host does not support PKCE with S256.".to_string());
    }
    let scopes = resource_meta
        .get("scopes_supported")
        .and_then(JsonVal::as_array)
        .map(|scopes| {
            scopes
                .iter()
                .filter_map(JsonVal::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|err| format!("Can't open a local port for the sign-in reply: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("Can't read the local port: {err}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let registration_body = JsonVal::Object(vec![
        (
            "client_name".to_string(),
            JsonVal::Str(client_name.to_string()),
        ),
        (
            "redirect_uris".to_string(),
            JsonVal::Array(vec![JsonVal::Str(redirect_uri.clone())]),
        ),
        (
            "grant_types".to_string(),
            JsonVal::Array(vec![JsonVal::Str("authorization_code".to_string())]),
        ),
        (
            "response_types".to_string(),
            JsonVal::Array(vec![JsonVal::Str("code".to_string())]),
        ),
        (
            "token_endpoint_auth_method".to_string(),
            JsonVal::Str("none".to_string()),
        ),
        ("scope".to_string(), JsonVal::Str(scopes.clone())),
    ])
    .to_json();
    let registered = http_request(
        &registration,
        "POST",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
        ],
        registration_body.as_bytes(),
        timeout,
        None,
    )?;
    if !(200..300).contains(&registered.status) {
        return Err(format!(
            "The agent host refused to register this app: {}",
            oauth_error(&registered)
        ));
    }
    let client_id = registered
        .json()?
        .str_field("client_id")
        .ok_or("The agent host returned no client id.")?
        .to_string();

    let verifier = base64url(&random_bytes(32));
    let challenge = base64url(&sha256(verifier.as_bytes()));
    let state = base64url(&random_bytes(16));
    let mut query = vec![
        ("response_type", "code"),
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("state", state.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("resource", resource.as_str()),
    ];
    if !scopes.is_empty() {
        query.push(("scope", scopes.as_str()));
    }
    let separator = if authorization.path.contains('?') {
        '&'
    } else {
        '?'
    };
    let url = format!("{authorization}{separator}{}", form_encode(&query));

    Ok(PendingAuthorization {
        url,
        mcp,
        listener,
        redirect_uri,
        client_id,
        verifier,
        state,
        token_url,
        revocation,
        resource,
        client_name: client_name.to_string(),
    })
}

fn reply_page(stream: &mut TcpStream, status: &str, heading: &str, detail: &str) {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{h}</title>\
         <body style=\"font-family:sans-serif;margin:3rem\"><h1>{h}</h1><p>{d}</p></body>",
        h = escape(heading),
        d = escape(detail)
    );
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
}

/// Reads the request target (`/callback?code=…`) of one incoming connection.
fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") && raw.len() < 16 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let head = String::from_utf8_lossy(&raw);
    let mut parts = head.lines().next()?.split_whitespace();
    (parts.next()? == "GET").then(|| parts.next().map(str::to_string))?
}

impl PendingAuthorization {
    /// Waits for the agent host to redirect the browser back, then trades the code for an
    /// access token. `cancel` ends the wait.
    pub(super) fn wait(self, timeout: Duration, cancel: &AtomicBool) -> Result<Grant, String> {
        let deadline = Instant::now() + timeout;
        self.listener
            .set_nonblocking(true)
            .map_err(|err| format!("Can't wait for the sign-in reply: {err}"))?;
        let code = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Connecting was cancelled.".to_string());
            }
            if Instant::now() >= deadline {
                return Err("Nobody approved the connection in time. Try again.".to_string());
            }
            let mut stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(err) => return Err(format!("Can't read the sign-in reply: {err}")),
            };
            let _ = stream.set_nonblocking(false);
            let Some(target) = read_request_target(&mut stream) else {
                continue;
            };
            let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
            if path != "/callback" {
                reply_page(&mut stream, "404 Not Found", "Not found", "");
                continue;
            }
            let params = query_pairs(query);
            let param = |name: &str| {
                params
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_str())
            };
            // Anything without our `state` did not come from the page we opened.
            if param("state") != Some(self.state.as_str()) {
                reply_page(
                    &mut stream,
                    "400 Bad Request",
                    "This sign-in reply does not match",
                    "Start connecting again from the app.",
                );
                continue;
            }
            if let Some(error) = param("error") {
                let detail = param("error_description").unwrap_or(error).to_string();
                reply_page(
                    &mut stream,
                    "200 OK",
                    "Not connected",
                    "You can close this tab.",
                );
                return Err(format!("The connection was not approved: {detail}"));
            }
            let Some(code) = param("code") else {
                reply_page(&mut stream, "400 Bad Request", "No code in the reply", "");
                continue;
            };
            reply_page(
                &mut stream,
                "200 OK",
                &format!("{} is connected", self.client_name),
                "You can close this tab and go back to the app.",
            );
            break code.to_string();
        };

        let form = form_encode(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("client_id", self.client_id.as_str()),
            ("code_verifier", self.verifier.as_str()),
            ("resource", self.resource.as_str()),
        ]);
        let resp = http_request(
            &self.token_url,
            "POST",
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Accept", "application/json"),
            ],
            form.as_bytes(),
            Duration::from_secs(30),
            None,
        )?;
        if resp.status != 200 {
            return Err(format!(
                "The agent host did not issue a token: {}",
                oauth_error(&resp)
            ));
        }
        let token = resp
            .json()?
            .str_field("access_token")
            .map(str::to_string)
            .ok_or_else(|| "The agent host's token reply has no access token.".to_string())?;
        Ok(Grant {
            token,
            client_id: self.client_id,
            mcp: self.mcp,
            revocation: self.revocation,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// MCP session: initialize, tools/list, tools/call
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum McpError {
    /// The token is missing, expired or revoked. The user has to connect again.
    Unauthorized,
    Other(String),
}

impl From<String> for McpError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// The JSON-RPC reply to request `id` in a JSON or event-stream body.
fn reply_with_id(body: &[u8], id: u64) -> Option<JsonVal> {
    let text = String::from_utf8_lossy(body);
    let candidates = if text.trim_start().starts_with('{') {
        vec![text.to_string()]
    } else {
        sse_payloads(&text)
    };
    candidates
        .iter()
        .filter_map(|payload| parse_json(payload).ok())
        .find(|val| val.get("id").and_then(JsonVal::as_f64) == Some(id as f64))
}

pub(super) struct McpSession {
    url: HttpUrl,
    token: String,
    client_name: String,
    session_id: Option<String>,
    next_id: u64,
    timeout: Duration,
}

impl McpSession {
    /// Opens a session and lists the tools the token may call.
    pub(super) fn open(
        url: HttpUrl,
        token: String,
        client_name: &str,
        timeout: Duration,
    ) -> Result<(Self, Vec<String>), McpError> {
        let mut session = Self {
            url,
            token,
            client_name: client_name.to_string(),
            session_id: None,
            next_id: 1,
            timeout,
        };
        session.initialize()?;

        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = cursor
                .take()
                .map(|cursor| JsonVal::Object(vec![("cursor".to_string(), JsonVal::Str(cursor))]));
            let page = session.rpc("tools/list", params, true)?;
            for tool in page.get("tools").and_then(JsonVal::as_array).unwrap_or(&[]) {
                if let Some(name) = tool.str_field("name") {
                    tools.push(name.to_string());
                }
            }
            match page.str_field("nextCursor").filter(|c| !c.is_empty()) {
                Some(next) => cursor = Some(next.to_string()),
                None => break,
            }
        }
        Ok((session, tools))
    }

    /// Runs the handshake. A server that tracks sessions hands back its session id here.
    fn initialize(&mut self) -> Result<(), McpError> {
        self.session_id = None;
        let params = JsonVal::Object(vec![
            (
                "protocolVersion".to_string(),
                JsonVal::Str(PROTOCOL_VERSION.to_string()),
            ),
            ("capabilities".to_string(), JsonVal::Object(Vec::new())),
            (
                "clientInfo".to_string(),
                JsonVal::Object(vec![
                    ("name".to_string(), JsonVal::Str(self.client_name.clone())),
                    (
                        "version".to_string(),
                        JsonVal::Str(env!("CARGO_PKG_VERSION").to_string()),
                    ),
                ]),
            ),
        ]);
        self.rpc("initialize", Some(params), true)?;
        self.rpc("notifications/initialized", None, false)?;
        Ok(())
    }

    /// Origin the session talks to, for resolving relative upload URLs.
    pub(super) fn url(&self) -> &HttpUrl {
        &self.url
    }

    /// Sends one JSON-RPC message. A request (`expects_reply`) returns its `result`.
    fn rpc(
        &mut self,
        method: &str,
        params: Option<JsonVal>,
        expects_reply: bool,
    ) -> Result<JsonVal, McpError> {
        let id = self.next_id;
        let mut message = vec![
            ("jsonrpc".to_string(), JsonVal::Str("2.0".to_string())),
            ("method".to_string(), JsonVal::Str(method.to_string())),
        ];
        if expects_reply {
            self.next_id += 1;
            message.push(("id".to_string(), JsonVal::Number(id as f64)));
        }
        if let Some(params) = params {
            message.push(("params".to_string(), params));
        }
        let body = JsonVal::Object(message).to_json();
        let mut resp = self.post(method, &body, id, expects_reply)?;
        // A restarted server forgets its sessions and answers 404. The token still stands, so
        // shake hands again and repeat the call.
        if resp.status == 404 && self.session_id.is_some() && method.starts_with("tools/") {
            self.initialize()?;
            resp = self.post(method, &body, id, expects_reply)?;
        }
        if resp.status == 401 || resp.status == 403 {
            return Err(McpError::Unauthorized);
        }
        if !(200..300).contains(&resp.status) {
            return Err(McpError::Other(format!(
                "The agent host answered HTTP {} to {method}.",
                resp.status
            )));
        }
        if let Some(session_id) = resp.header("mcp-session-id") {
            self.session_id = Some(session_id.to_string());
        }
        if !expects_reply {
            return Ok(JsonVal::Null);
        }
        let reply = reply_with_id(&resp.body, id)
            .ok_or_else(|| format!("The agent host sent no reply to {method}."))?;
        if let Some(error) = reply.get("error") {
            return Err(McpError::Other(
                error
                    .str_field("message")
                    .unwrap_or("The agent host reported an error.")
                    .to_string(),
            ));
        }
        Ok(reply.get("result").cloned().unwrap_or(JsonVal::Null))
    }

    /// Posts one JSON-RPC body and returns the HTTP reply, read up to the answer to `id`.
    fn post(
        &self,
        method: &str,
        body: &str,
        id: u64,
        expects_reply: bool,
    ) -> Result<HttpResponse, McpError> {
        let bearer = format!("Bearer {}", self.token);
        let mut headers = vec![
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        if method != "initialize" {
            headers.push(("MCP-Protocol-Version", PROTOCOL_VERSION));
        }
        if let Some(session_id) = self.session_id.as_deref() {
            headers.push(("Mcp-Session-Id", session_id));
        }
        let done = |body: &[u8]| reply_with_id(body, id).is_some();
        Ok(http_request(
            &self.url,
            "POST",
            &headers,
            body.as_bytes(),
            self.timeout,
            expects_reply.then_some(&done as &dyn Fn(&[u8]) -> bool),
        )?)
    }

    /// Calls `tool` and returns its result as JSON. A tool-level failure is an error.
    pub(super) fn call(&mut self, tool: &str, arguments: JsonVal) -> Result<JsonVal, McpError> {
        let result = self.rpc(
            "tools/call",
            Some(JsonVal::Object(vec![
                ("name".to_string(), JsonVal::Str(tool.to_string())),
                ("arguments".to_string(), arguments),
            ])),
            true,
        )?;
        let text = result
            .get("content")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(|part| part.str_field("text"))
            .collect::<Vec<_>>()
            .join("\n");
        if result.get("isError").and_then(JsonVal::as_bool) == Some(true) {
            let message = parse_json(&text)
                .ok()
                .and_then(|val| {
                    val.str_field("message")
                        .or_else(|| val.str_field("error"))
                        .map(str::to_string)
                })
                .unwrap_or(text);
            return Err(McpError::Other(if message.trim().is_empty() {
                format!("{tool} failed.")
            } else {
                message
            }));
        }
        if let Some(structured) = result.get("structuredContent") {
            return Ok(structured.clone());
        }
        Ok(parse_json(&text).unwrap_or(JsonVal::Str(text)))
    }

    /// Posts `bytes` to an upload URL the agent host handed out.
    pub(super) fn upload(&self, url: &HttpUrl, mime: &str, bytes: &[u8]) -> Result<(), McpError> {
        let bearer = format!("Bearer {}", self.token);
        let mut headers = vec![("Content-Type", mime)];
        // The token only goes back to the server that issued it.
        if url.same_origin(&self.url) {
            headers.push(("Authorization", bearer.as_str()));
        }
        let resp = http_request(
            url,
            "POST",
            &headers,
            bytes,
            self.timeout.max(Duration::from_secs(120)),
            None,
        )?;
        match resp.status {
            200..=299 => Ok(()),
            401 | 403 => Err(McpError::Unauthorized),
            status => Err(McpError::Other(format!(
                "The upload was refused: {}",
                resp.json()
                    .ok()
                    .and_then(|val| val.str_field("message").map(str::to_string))
                    .unwrap_or_else(|| format!("HTTP {status}"))
            ))),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    type ToolHandler = Box<dyn FnMut(&str, &JsonVal) -> Result<String, String> + Send>;

    #[derive(Default)]
    pub(in crate::fix_here) struct FakeHostState {
        pub tools: Vec<String>,
        /// Every `tools/call`, as `(tool, arguments JSON)`.
        pub calls: Vec<(String, String)>,
        pub uploads: Vec<(String, Vec<u8>)>,
        pub registered_clients: Vec<String>,
        pub token_valid: bool,
        /// Sessions handed out so far. Raising it makes the host forget the open session,
        /// as a restart does.
        pub session: u32,
        /// The authorization page denies instead of approving.
        pub deny: bool,
        challenge: Option<String>,
        handler: Option<ToolHandler>,
    }

    /// A local agent host that speaks the OAuth and MCP subset the client uses. Its authorize
    /// endpoint approves at once and redirects, the way the real page does after a click.
    pub(in crate::fix_here) struct FakeMcpHost {
        pub origin: HttpUrl,
        pub state: Arc<Mutex<FakeHostState>>,
        stop: Arc<AtomicBool>,
    }

    pub(in crate::fix_here) const FAKE_TOKEN: &str = "fake-access-token";

    impl Drop for FakeMcpHost {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn read_request(
        stream: &mut TcpStream,
    ) -> Option<(String, String, Vec<(String, String)>, Vec<u8>)> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        let head_end = loop {
            if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break end;
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return None,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split_whitespace();
        let method = first.next()?.to_string();
        let target = first.next()?.to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let length = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = raw[head_end + 4..].to_vec();
        while body.len() < length {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => body.extend_from_slice(&buf[..n]),
            }
        }
        Some((method, target, headers, body))
    }

    fn respond(stream: &mut TcpStream, status: &str, extra: &[(&str, &str)], body: &str) {
        let mut head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (k, v) in extra {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        let _ = stream.write_all(format!("{head}\r\n{body}").as_bytes());
    }

    /// Replies as a chunked event stream that stays open, as a streaming server may.
    fn respond_event_stream(stream: &mut TcpStream, payload: &str) {
        let event = format!(": keep-alive\n\nevent: message\ndata: {payload}\n\n");
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                event.len()
            )
            .as_bytes(),
        );
        let _ = stream.flush();
        std::thread::sleep(Duration::from_millis(150));
    }

    impl FakeMcpHost {
        pub(in crate::fix_here) fn start(tools: &[&str]) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            listener.set_nonblocking(true).expect("nonblocking");
            let port = listener.local_addr().expect("addr").port();
            let origin = HttpUrl::parse(&format!("http://127.0.0.1:{port}")).expect("origin");
            let state = Arc::new(Mutex::new(FakeHostState {
                tools: tools.iter().map(|t| t.to_string()).collect(),
                token_valid: true,
                ..Default::default()
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let (state_srv, stop_srv, origin_srv) = (state.clone(), stop.clone(), origin.origin());
            std::thread::spawn(move || {
                while !stop_srv.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let state = state_srv.clone();
                            let origin = origin_srv.clone();
                            std::thread::spawn(move || Self::serve(&mut stream, &state, &origin));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            });
            Self {
                origin,
                state,
                stop,
            }
        }

        pub(in crate::fix_here) fn on_call(
            &self,
            handler: impl FnMut(&str, &JsonVal) -> Result<String, String> + Send + 'static,
        ) {
            self.state.lock().unwrap().handler = Some(Box::new(handler));
        }

        pub(in crate::fix_here) fn calls(&self) -> Vec<(String, String)> {
            self.state.lock().unwrap().calls.clone()
        }

        fn serve(stream: &mut TcpStream, state: &Arc<Mutex<FakeHostState>>, origin: &str) {
            let Some((method, target, headers, body)) = read_request(stream) else {
                return;
            };
            let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
            let header = |name: &str| {
                headers
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
            };
            match (method.as_str(), path) {
                ("GET", "/.well-known/oauth-protected-resource") => respond(
                    stream,
                    "200 OK",
                    &[],
                    &format!(
                        r#"{{"resource":"{origin}/mcp","authorization_servers":["{origin}"],"scopes_supported":["orchestration:read","orchestration:operate"]}}"#
                    ),
                ),
                ("GET", "/.well-known/oauth-authorization-server") => respond(
                    stream,
                    "200 OK",
                    &[],
                    &format!(
                        r#"{{"issuer":"{origin}","authorization_endpoint":"{origin}/oauth/authorize","token_endpoint":"{origin}/oauth/token","registration_endpoint":"{origin}/oauth/register","revocation_endpoint":"{origin}/oauth/revoke","code_challenge_methods_supported":["S256"]}}"#
                    ),
                ),
                ("POST", "/oauth/register") => {
                    let request = parse_json(&String::from_utf8_lossy(&body)).expect("json");
                    let name = request.str_field("client_name").unwrap_or("").to_string();
                    assert_eq!(
                        request.str_field("token_endpoint_auth_method"),
                        Some("none")
                    );
                    state.lock().unwrap().registered_clients.push(name);
                    respond(stream, "201 Created", &[], r#"{"client_id":"client-1"}"#);
                }
                ("GET", "/oauth/authorize") => {
                    let params = query_pairs(query);
                    let get = |name: &str| {
                        params
                            .iter()
                            .find(|(k, _)| k == name)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default()
                    };
                    assert_eq!(get("response_type"), "code");
                    assert_eq!(get("client_id"), "client-1");
                    assert_eq!(get("code_challenge_method"), "S256");
                    assert_eq!(get("resource"), format!("{origin}/mcp"));
                    let deny = {
                        let mut state = state.lock().unwrap();
                        state.challenge = Some(get("code_challenge"));
                        state.deny
                    };
                    let outcome = if deny {
                        "error=access_denied&error_description=The+user+said+no".to_string()
                    } else {
                        "code=code-1".to_string()
                    };
                    let location = format!(
                        "{}?{outcome}&state={}",
                        get("redirect_uri"),
                        percent_encode(&get("state"))
                    );
                    respond(stream, "302 Found", &[("Location", &location)], "");
                }
                ("POST", "/oauth/token") => {
                    let params = query_pairs(&String::from_utf8_lossy(&body));
                    let get = |name: &str| {
                        params
                            .iter()
                            .find(|(k, _)| k == name)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default()
                    };
                    let challenge = state.lock().unwrap().challenge.clone().unwrap_or_default();
                    let verified = base64url(&sha256(get("code_verifier").as_bytes())) == challenge;
                    if get("code") == "code-1" && verified && get("client_id") == "client-1" {
                        respond(
                            stream,
                            "200 OK",
                            &[],
                            &format!(r#"{{"access_token":"{FAKE_TOKEN}","token_type":"Bearer"}}"#),
                        );
                    } else {
                        respond(
                            stream,
                            "400 Bad Request",
                            &[],
                            r#"{"error":"invalid_grant","error_description":"The code or verifier is wrong."}"#,
                        );
                    }
                }
                ("POST", "/oauth/revoke") => {
                    let form = String::from_utf8_lossy(&body).into_owned();
                    if form.contains(&format!("token={FAKE_TOKEN}")) {
                        state.lock().unwrap().token_valid = false;
                    }
                    respond(stream, "200 OK", &[], "");
                }
                ("POST", "/mcp") => {
                    let authorized = state.lock().unwrap().token_valid
                        && header("authorization") == Some(&format!("Bearer {FAKE_TOKEN}"));
                    if !authorized {
                        respond(
                            stream,
                            "401 Unauthorized",
                            &[],
                            r#"{"error":"invalid_token"}"#,
                        );
                        return;
                    }
                    let request = parse_json(&String::from_utf8_lossy(&body)).expect("json");
                    let id = request.get("id").map(JsonVal::to_json).unwrap_or_default();
                    let method = request.str_field("method").unwrap_or("");
                    let session = format!("session-{}", state.lock().unwrap().session);
                    if method != "initialize" && header("mcp-session-id") != Some(&session) {
                        respond(
                            stream,
                            "404 Not Found",
                            &[],
                            r#"{"error":"unknown_session"}"#,
                        );
                        return;
                    }
                    match method {
                        "initialize" => respond(
                            stream,
                            "200 OK",
                            &[("Mcp-Session-Id", &session)],
                            &format!(
                                r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"{PROTOCOL_VERSION}","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"fake","version":"0"}}}}}}"#
                            ),
                        ),
                        "notifications/initialized" => respond(stream, "202 Accepted", &[], ""),
                        "tools/list" => {
                            let tools = state
                                .lock()
                                .unwrap()
                                .tools
                                .iter()
                                .map(|name| {
                                    JsonVal::object([("name", JsonVal::string(name.clone()))])
                                })
                                .collect();
                            let result = JsonVal::object([("tools", JsonVal::Array(tools))]);
                            respond(
                                stream,
                                "200 OK",
                                &[],
                                &format!(
                                    r#"{{"jsonrpc":"2.0","id":{id},"result":{}}}"#,
                                    result.to_json()
                                ),
                            );
                        }
                        "tools/call" => {
                            let params = request.get("params").cloned().unwrap_or(JsonVal::Null);
                            let tool = params.str_field("name").unwrap_or("").to_string();
                            let arguments =
                                params.get("arguments").cloned().unwrap_or(JsonVal::Null);
                            let outcome = {
                                let mut state = state.lock().unwrap();
                                state.calls.push((tool.clone(), arguments.to_json()));
                                match state.handler.as_mut() {
                                    Some(handler) => handler(&tool, &arguments),
                                    None => Ok("{}".to_string()),
                                }
                            };
                            let (text, is_error) = match outcome {
                                Ok(text) => (text, false),
                                Err(text) => (text, true),
                            };
                            let result = JsonVal::object([
                                (
                                    "content",
                                    JsonVal::Array(vec![JsonVal::object([
                                        ("type", JsonVal::string("text")),
                                        ("text", JsonVal::string(text)),
                                    ])]),
                                ),
                                ("isError", JsonVal::Bool(is_error)),
                            ]);
                            respond_event_stream(
                                stream,
                                &format!(
                                    r#"{{"jsonrpc":"2.0","id":{id},"result":{}}}"#,
                                    result.to_json()
                                ),
                            );
                        }
                        other => respond(
                            stream,
                            "200 OK",
                            &[],
                            &format!(
                                r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"No method {other}"}}}}"#
                            ),
                        ),
                    }
                }
                ("POST", upload) if upload.starts_with("/upload/") => {
                    state
                        .lock()
                        .unwrap()
                        .uploads
                        .push((upload.trim_start_matches("/upload/").to_string(), body));
                    respond(stream, "200 OK", &[], "{}");
                }
                _ => respond(stream, "404 Not Found", &[], r#"{"error":"not_found"}"#),
            }
        }
    }

    /// Plays the browser: opens the authorization page and follows its redirect.
    pub(in crate::fix_here) fn approve_in_browser(authorization_url: &str) {
        let url = HttpUrl::parse(authorization_url).expect("authorization url");
        let page = http_request(&url, "GET", &[], &[], Duration::from_secs(5), None).expect("page");
        assert_eq!(page.status, 302);
        let back = HttpUrl::parse(page.header("location").expect("location")).expect("redirect");
        let _ = http_request(&back, "GET", &[], &[], Duration::from_secs(5), None);
    }

    #[test]
    fn authorization_code_flow_with_pkce_yields_a_working_session() {
        let host = FakeMcpHost::start(&["t3_thread_interrupt", "t3_thread_update"]);
        host.on_call(|tool, args| match tool {
            "t3_thread_interrupt" => Ok(format!(
                r#"{{"threadId":"{}","status":"interrupt_requested"}}"#,
                args.str_field("threadId").unwrap_or("")
            )),
            _ => Err(r#"{"message":"That thread is gone."}"#.to_string()),
        });

        let pending = begin_authorization(&host.origin, "Demo App", Duration::from_secs(5))
            .expect("authorization starts");
        assert!(
            pending
                .url
                .starts_with(&format!("{}/oauth/authorize?", host.origin.origin()))
        );
        assert_eq!(pending.mcp.path, "/mcp");
        assert_eq!(
            host.state.lock().unwrap().registered_clients,
            vec!["Demo App".to_string()]
        );
        let url = pending.url.clone();
        let browser = std::thread::spawn(move || approve_in_browser(&url));
        let grant = pending
            .wait(Duration::from_secs(10), &AtomicBool::new(false))
            .expect("token");
        browser.join().unwrap();
        assert_eq!(grant.token, FAKE_TOKEN);
        assert_eq!(grant.client_id, "client-1");
        assert_eq!(
            grant.revocation,
            Some(host.origin.with_path("/oauth/revoke"))
        );

        let (mut session, tools) = McpSession::open(
            grant.mcp.clone(),
            grant.token.clone(),
            "Demo App",
            Duration::from_secs(5),
        )
        .expect("session");
        assert_eq!(tools, vec!["t3_thread_interrupt", "t3_thread_update"]);
        let result = session
            .call(
                "t3_thread_interrupt",
                JsonVal::object([("threadId", JsonVal::string("t-1"))]),
            )
            .expect("call");
        assert_eq!(result.str_field("status"), Some("interrupt_requested"));
        assert_eq!(
            host.calls(),
            vec![(
                "t3_thread_interrupt".to_string(),
                r#"{"threadId":"t-1"}"#.to_string()
            )]
        );
        assert_eq!(
            session.call("t3_thread_update", JsonVal::Object(Vec::new())),
            Err(McpError::Other("That thread is gone.".to_string()))
        );

        let upload = host.origin.with_path("/upload/a-1");
        session
            .upload(&upload, "image/png", b"\x89PNG")
            .expect("upload");
        assert_eq!(
            host.state.lock().unwrap().uploads,
            vec![("a-1".to_string(), b"\x89PNG".to_vec())]
        );

        grant.revoke(Duration::from_secs(5));
        assert!(
            !host.state.lock().unwrap().token_valid,
            "revoked at the host"
        );
        assert_eq!(
            session.call("t3_thread_interrupt", JsonVal::Object(Vec::new())),
            Err(McpError::Unauthorized)
        );
    }

    #[test]
    fn a_denied_or_forged_authorization_yields_no_token() {
        let host = FakeMcpHost::start(&[]);
        host.state.lock().unwrap().deny = true;
        let pending = begin_authorization(&host.origin, "Demo App", Duration::from_secs(5))
            .expect("authorization starts");
        let url = pending.url.clone();
        let redirect = pending.redirect_uri.clone();
        let browser = std::thread::spawn(move || {
            // A reply with the wrong state is ignored, then the real denial arrives.
            let forged = HttpUrl::parse(&format!("{redirect}?code=stolen&state=wrong")).unwrap();
            let reply =
                http_request(&forged, "GET", &[], &[], Duration::from_secs(5), None).unwrap();
            assert_eq!(reply.status, 400);
            approve_in_browser(&url);
        });
        let err = pending
            .wait(Duration::from_secs(10), &AtomicBool::new(false))
            .expect_err("denied");
        browser.join().unwrap();
        assert_eq!(err, "The connection was not approved: The user said no");

        let pending = begin_authorization(&host.origin, "Demo App", Duration::from_secs(5))
            .expect("authorization starts");
        let cancel = AtomicBool::new(true);
        assert_eq!(
            pending
                .wait(Duration::from_secs(10), &cancel)
                .expect_err("cancelled"),
            "Connecting was cancelled."
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_and_base64url_match_published_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // RFC 7636 appendix B.
        assert_eq!(
            base64url(&sha256(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn random_bytes_differ_between_calls() {
        let a = random_bytes(32);
        let b = random_bytes(32);
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn urls_parse_and_only_loopback_is_accepted() {
        let url = HttpUrl::parse("http://127.0.0.1:3773/mcp?x=1").unwrap();
        assert_eq!(
            (url.host.as_str(), url.port, url.path.as_str()),
            ("127.0.0.1", 3773, "/mcp?x=1")
        );
        assert_eq!(url.origin(), "http://127.0.0.1:3773");
        assert_eq!(HttpUrl::parse("http://localhost:80").unwrap().path, "/");
        assert_eq!(
            HttpUrl::parse("http://[::1]:9/a").unwrap().origin(),
            "http://[::1]:9"
        );
        assert!(HttpUrl::parse("https://127.0.0.1/mcp").is_err());
        assert!(HttpUrl::parse("http://example.test/mcp").is_err());
        assert!(HttpUrl::parse("http://192.168.1.4:3773/mcp").is_err());
    }

    #[test]
    fn percent_coding_round_trips() {
        let text = "a b&c=d/é?~";
        assert_eq!(percent_encode(text), "a%20b%26c%3Dd%2F%C3%A9%3F~");
        assert_eq!(percent_decode(&percent_encode(text)), text);
        assert_eq!(percent_decode("a+b%zz%4"), "a b%zz%4");
        assert_eq!(
            query_pairs("code=a%2Fb&state=s+1&flag"),
            vec![
                ("code".to_string(), "a/b".to_string()),
                ("state".to_string(), "s 1".to_string()),
                ("flag".to_string(), String::new()),
            ]
        );
    }

    #[test]
    fn chunked_bodies_and_event_streams_decode() {
        let (body, complete) = decode_chunked(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n");
        assert_eq!(
            (body.as_slice(), complete),
            (b"hello world".as_slice(), true)
        );
        let (body, complete) = decode_chunked(b"5\r\nhello\r\n6\r\n wor");
        assert_eq!(
            (body.as_slice(), complete),
            (b"hello wor".as_slice(), false)
        );

        let stream =
            "event: message\r\ndata: {\"id\":1}\r\n\r\n: ping\n\ndata: a\ndata: b\n\ndata: partial";
        assert_eq!(
            sse_payloads(stream),
            vec!["{\"id\":1}".to_string(), "a\nb".to_string()]
        );
    }
}

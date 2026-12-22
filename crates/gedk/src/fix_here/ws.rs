//! A WebSocket client for one loopback connection, written against `std` alone (RFC 6455).
//!
//! An agent host may take some commands only on the socket its own app uses. This is the part
//! of the protocol that carries a request and its reply: the opening handshake, masked text
//! frames out, text frames in (whole or fragmented), and ping, pong and close. No extensions
//! and no TLS: [`HttpUrl`] names this machine only.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::mcp::{HttpUrl, random_bytes};

/// Appended to the client's key before hashing, as RFC 6455 §1.3 fixes it.
const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// The largest message taken, so a broken peer cannot use up memory.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// SHA-1 (FIPS 180-4), which the opening handshake uses to prove the peer read the key.
pub(super) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (slot, word) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *chunk = word.to_be_bytes();
    }
    out
}

/// Base64 with the standard alphabet and padding (RFC 4648 §4).
pub(super) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The `Sec-WebSocket-Accept` value a server owes for `key`.
pub(super) fn accept_for(key: &str) -> String {
    base64(&sha1(format!("{key}{ACCEPT_GUID}").as_bytes()))
}

/// Why a socket did not open.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WsError {
    /// The host answered the upgrade with an HTTP status instead: 401 for a credential it no
    /// longer takes, 426 for a protocol version it does not speak.
    Refused {
        status: u16,
        body: String,
    },
    Failed(String),
}

impl WsError {
    pub(super) fn message(&self, origin: &str) -> String {
        match self {
            Self::Refused { status, .. } => {
                format!("{origin} refused the connection (HTTP {status}).")
            }
            Self::Failed(message) => message.clone(),
        }
    }
}

/// An open socket. Dropping it closes the connection.
pub(super) struct WebSocket {
    stream: TcpStream,
    /// Bytes read past the last whole frame.
    pending: Vec<u8>,
    origin: String,
}

impl WebSocket {
    /// Opens `url` with `headers` added to the upgrade request.
    pub(super) fn connect(
        url: &HttpUrl,
        headers: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Self, WsError> {
        let origin = url.origin();
        let unreachable =
            |err: std::io::Error| WsError::Failed(format!("Can't reach {origin}: {err}"));
        let addr = (url.host.as_str(), url.port)
            .to_socket_addrs()
            .map_err(unreachable)?
            .next()
            .ok_or_else(|| WsError::Failed(format!("Can't resolve {origin}")))?;
        let mut stream = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5)))
            .map_err(unreachable)?;
        let _ = stream.set_write_timeout(Some(timeout));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = stream.set_nodelay(true);

        let key = base64(&random_bytes(16));
        let host = if url.host.contains(':') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let mut request = format!(
            "GET {} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
            url.path
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).map_err(unreachable)?;

        let deadline = Instant::now() + timeout;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let head_end = loop {
            if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break end;
            }
            if Instant::now() >= deadline {
                return Err(WsError::Failed(format!(
                    "{origin} did not answer within {}s.",
                    timeout.as_secs()
                )));
            }
            match stream.read(&mut buf) {
                Ok(0) => {
                    return Err(WsError::Failed(format!(
                        "{origin} closed the connection early."
                    )));
                }
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(err) => return Err(unreachable(err)),
            }
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| WsError::Failed(format!("{origin} sent a malformed reply.")))?;
        if status != 101 {
            // Whatever of the body came with the head says why.
            let body = String::from_utf8_lossy(&raw[head_end + 4..]).into_owned();
            return Err(WsError::Refused { status, body });
        }
        let accepted = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("sec-websocket-accept"))
            .map(|(_, value)| value.trim().to_string());
        if accepted.as_deref() != Some(accept_for(&key).as_str()) {
            return Err(WsError::Failed(format!(
                "{origin} did not complete the WebSocket handshake."
            )));
        }
        Ok(Self {
            stream,
            pending: raw[head_end + 4..].to_vec(),
            origin,
        })
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        // The mask bit: a client masks every frame it sends.
        match payload.len() {
            len @ 0..=125 => frame.push(0x80 | len as u8),
            len @ 126..=0xFFFF => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        let mask = random_bytes(4);
        frame.extend_from_slice(&mask);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(i, byte)| byte ^ mask[i % 4]),
        );
        self.stream
            .write_all(&frame)
            .map_err(|err| format!("Lost the connection to {}: {err}", self.origin))
    }

    pub(super) fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.write_frame(OP_TEXT, text.as_bytes())
    }

    /// One whole frame from `pending`: `(fin, opcode, payload, bytes used)`.
    fn parse_frame(&self) -> Result<Option<(bool, u8, Vec<u8>, usize)>, String> {
        let data = &self.pending;
        if data.len() < 2 {
            return Ok(None);
        }
        let fin = data[0] & 0x80 != 0;
        let opcode = data[0] & 0x0F;
        let masked = data[1] & 0x80 != 0;
        let (len, mut at) = match data[1] & 0x7F {
            126 => {
                if data.len() < 4 {
                    return Ok(None);
                }
                (u64::from(u16::from_be_bytes([data[2], data[3]])), 4)
            }
            127 => {
                if data.len() < 10 {
                    return Ok(None);
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&data[2..10]);
                (u64::from_be_bytes(bytes), 10)
            }
            short => (u64::from(short), 2),
        };
        if len > MAX_MESSAGE as u64 {
            return Err(format!("{} sent an oversized message.", self.origin));
        }
        let len = len as usize;
        let mask = if masked {
            if data.len() < at + 4 {
                return Ok(None);
            }
            let mask = [data[at], data[at + 1], data[at + 2], data[at + 3]];
            at += 4;
            Some(mask)
        } else {
            None
        };
        if data.len() < at + len {
            return Ok(None);
        }
        let mut payload = data[at..at + len].to_vec();
        if let Some(mask) = mask {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        Ok(Some((fin, opcode, payload, at + len)))
    }

    /// The next text message, answering pings on the way. Fails at `deadline` and when the
    /// peer closes.
    pub(super) fn read_text(&mut self, deadline: Instant) -> Result<String, String> {
        let mut message: Vec<u8> = Vec::new();
        let mut in_message = false;
        let mut buf = [0u8; 16 * 1024];
        loop {
            while let Some((fin, opcode, payload, used)) = self.parse_frame()? {
                self.pending.drain(..used);
                match opcode {
                    OP_PING => self.write_frame(OP_PONG, &payload)?,
                    OP_PONG => {}
                    OP_CLOSE => {
                        let _ = self.write_frame(OP_CLOSE, &payload[..payload.len().min(2)]);
                        return Err(format!("{} closed the connection.", self.origin));
                    }
                    OP_TEXT | OP_BINARY | OP_CONTINUATION => {
                        if opcode != OP_CONTINUATION {
                            message.clear();
                            in_message = true;
                        }
                        if !in_message {
                            continue;
                        }
                        if message.len() + payload.len() > MAX_MESSAGE {
                            return Err(format!("{} sent an oversized message.", self.origin));
                        }
                        message.extend_from_slice(&payload);
                        if fin {
                            return String::from_utf8(message).map_err(|_| {
                                format!("{} sent a message that is not text.", self.origin)
                            });
                        }
                    }
                    _ => {}
                }
            }
            if Instant::now() >= deadline {
                return Err(format!("{} did not answer in time.", self.origin));
            }
            match self.stream.read(&mut buf) {
                Ok(0) => return Err(format!("{} closed the connection.", self.origin)),
                Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(err) => {
                    return Err(format!("Lost the connection to {}: {err}", self.origin));
                }
            }
        }
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        // Status 1000: a normal close.
        let _ = self.write_frame(OP_CLOSE, &1000u16.to_be_bytes());
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::net::TcpListener;

    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha1_base64_and_the_accept_value_match_published_vectors() {
        // FIPS 180-4 examples.
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 4648 §10.
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
        // RFC 6455 §1.3.
        assert_eq!(
            accept_for("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    /// Reads the upgrade request and returns its head. Test servers answer it with
    /// [`accept_upgrade`].
    pub(in crate::fix_here) fn read_upgrade(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    pub(in crate::fix_here) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.split("\r\n")
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    pub(in crate::fix_here) fn accept_upgrade(stream: &mut TcpStream, head: &str) {
        let key = header(head, "sec-websocket-key").unwrap_or_default();
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_for(key)
            )
            .as_bytes(),
        );
    }

    /// An unmasked frame, as a server sends it.
    pub(in crate::fix_here) fn server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![if fin { 0x80 } else { 0 } | opcode];
        match payload.len() {
            len @ 0..=125 => frame.push(len as u8),
            len @ 126..=0xFFFF => {
                frame.push(126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(payload);
        frame
    }

    /// The next frame a client sent: `(opcode, unmasked payload)`. Fails the test when the
    /// client did not mask it.
    pub(in crate::fix_here) fn read_client_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).ok()?;
        assert!(head[1] & 0x80 != 0, "a client frame must be masked");
        let len = match head[1] & 0x7F {
            126 => {
                let mut bytes = [0u8; 2];
                stream.read_exact(&mut bytes).ok()?;
                u64::from(u16::from_be_bytes(bytes))
            }
            127 => {
                let mut bytes = [0u8; 8];
                stream.read_exact(&mut bytes).ok()?;
                u64::from_be_bytes(bytes)
            }
            short => u64::from(short),
        } as usize;
        let mut mask = [0u8; 4];
        stream.read_exact(&mut mask).ok()?;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).ok()?;
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
        Some((head[0] & 0x0F, payload))
    }

    fn serve(
        script: impl FnOnce(&mut TcpStream, String) + Send + 'static,
    ) -> (HttpUrl, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let head = read_upgrade(&mut stream);
            script(&mut stream, head);
        });
        let url = HttpUrl::parse(&format!("http://127.0.0.1:{port}/ws?v=2")).unwrap();
        (url, handle)
    }

    #[test]
    fn a_message_goes_out_masked_and_the_reply_comes_back_whole() {
        let long = "x".repeat(70_000);
        let long_reply = long.clone();
        let (url, server) = serve(move |stream, head| {
            assert!(head.starts_with("GET /ws?v=2 HTTP/1.1\r\n"), "{head}");
            assert_eq!(header(&head, "authorization"), Some("Bearer secret"));
            assert_eq!(header(&head, "sec-websocket-version"), Some("13"));
            accept_upgrade(stream, &head);
            let (opcode, payload) = read_client_frame(stream).unwrap();
            assert_eq!((opcode, payload.as_slice()), (OP_TEXT, &b"hello"[..]));
            // A ping and an unasked pong arrive first; the reply itself comes in two parts.
            let mut out = server_frame(true, OP_PING, b"p");
            out.extend(server_frame(true, OP_PONG, b""));
            out.extend(server_frame(false, OP_TEXT, b"wor"));
            out.extend(server_frame(true, OP_CONTINUATION, b"ld"));
            stream.write_all(&out).unwrap();
            let (opcode, payload) = read_client_frame(stream).unwrap();
            assert_eq!((opcode, payload.as_slice()), (OP_PONG, &b"p"[..]));
            // A long message uses the 64-bit length both ways.
            let (_, payload) = read_client_frame(stream).unwrap();
            assert_eq!(payload.len(), 70_000);
            stream
                .write_all(&server_frame(true, OP_TEXT, long_reply.as_bytes()))
                .unwrap();
            let (opcode, payload) = read_client_frame(stream).unwrap();
            assert_eq!((opcode, payload.as_slice()), (OP_CLOSE, &[0x03, 0xE8][..]));
        });
        let timeout = Duration::from_secs(5);
        let mut socket =
            WebSocket::connect(&url, &[("Authorization", "Bearer secret")], timeout).unwrap();
        socket.send_text("hello").unwrap();
        assert_eq!(socket.read_text(Instant::now() + timeout).unwrap(), "world");
        socket.send_text(&long).unwrap();
        assert_eq!(socket.read_text(Instant::now() + timeout).unwrap(), long);
        drop(socket);
        server.join().unwrap();
    }

    #[test]
    fn a_refused_upgrade_reports_its_status_and_a_forged_accept_is_not_taken() {
        let (url, server) = serve(|stream, _| {
            let body = r#"{"code":"auth_invalid"}"#;
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        });
        let timeout = Duration::from_secs(5);
        match WebSocket::connect(&url, &[], timeout) {
            Err(WsError::Refused { status, body }) => {
                assert_eq!(status, 401);
                assert!(body.contains("auth_invalid"), "{body}");
            }
            other => panic!("expected a refusal, got {:?}", other.err()),
        }
        server.join().unwrap();

        let (url, server) = serve(|stream, _| {
            let _ = stream.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: bm90IHRoZSBrZXk=\r\n\r\n",
            );
        });
        let err = WebSocket::connect(&url, &[], timeout).err().unwrap();
        assert_eq!(
            err.message(&url.origin()),
            format!("{} did not complete the WebSocket handshake.", url.origin())
        );
        server.join().unwrap();
    }

    #[test]
    fn a_close_or_a_silent_peer_ends_the_read() {
        let (url, server) = serve(|stream, head| {
            accept_upgrade(stream, &head);
            stream
                .write_all(&server_frame(true, OP_CLOSE, &1001u16.to_be_bytes()))
                .unwrap();
            // The client answers the close before it gives up.
            let (opcode, _) = read_client_frame(stream).unwrap();
            assert_eq!(opcode, OP_CLOSE);
        });
        let timeout = Duration::from_secs(5);
        let mut socket = WebSocket::connect(&url, &[], timeout).unwrap();
        let err = socket.read_text(Instant::now() + timeout).unwrap_err();
        assert!(err.ends_with("closed the connection."), "{err}");
        server.join().unwrap();

        let (url, server) = serve(|stream, head| {
            accept_upgrade(stream, &head);
            let _ = read_client_frame(stream);
        });
        let mut socket = WebSocket::connect(&url, &[], timeout).unwrap();
        let err = socket
            .read_text(Instant::now() + Duration::from_millis(300))
            .unwrap_err();
        assert!(err.ends_with("did not answer in time."), "{err}");
        drop(socket);
        server.join().unwrap();
    }
}

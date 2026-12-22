//! Zero-dependency GEDK Workbench / BEAM Nerves `{:packet, 4}` Node Bus client.
//!
//! Connects automatically to `BTV_NODE_BUS_SOCK` when hosted on the GEDK Workbench canvas
//! or bridged to a live BEAM/Nerves node, using `BTV_NODE_NAME` as the node identity.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};

const PROTO_VERSION: u8 = 1;
const MAX_PACKET_BYTES: usize = 64 * 1024;
const TAG_HELLO: u8 = 0x20;
const TAG_JOIN: u8 = 0x21;
const TAG_LEAVE: u8 = 0x22;
const TAG_PUBLISH: u8 = 0x23;
const TAG_RPC_CALL: u8 = 0x24;
const TAG_RPC_REPLY: u8 = 0x25;
const TAG_LIST_PEERS: u8 = 0x26;
const TAG_PEERS: u8 = 0xA0;
const TAG_DELIVER: u8 = 0xA1;
const TAG_ERROR: u8 = 0x8E;

/// Incoming event delivered from the Workbench Node Bus or a peered BEAM/Nerves node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusEvent {
    Peers(Vec<(String, u8)>),
    Deliver {
        from: String,
        topic: String,
        retained: bool,
        payload: Vec<u8>,
    },
    RpcCall {
        req_id: u32,
        from: String,
        to: String,
        method: String,
        payload: Vec<u8>,
    },
    RpcReply {
        req_id: u32,
        from: String,
        to: String,
        ok: bool,
        payload: Vec<u8>,
    },
    Error {
        code: u8,
        message: String,
    },
    Disconnected,
}

#[cfg(unix)]
pub struct NodeBusClient {
    node: String,
    writer: Mutex<std::os::unix::net::UnixStream>,
    events: mpsc::Receiver<BusEvent>,
    next_req_id: AtomicU32,
}

#[cfg(unix)]
impl NodeBusClient {
    /// Connects using `BTV_NODE_BUS_SOCK` (and `BTV_NODE_NAME`, falling back to `<pkg>@workbench`).
    pub fn connect_from_env(fallback_pkg: &str) -> Option<Self> {
        let sock = std::env::var_os("BTV_NODE_BUS_SOCK")?;
        if sock.is_empty() {
            return None;
        }
        let name = std::env::var("BTV_NODE_NAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{fallback_pkg}@workbench"));
        Self::connect(Path::new(&sock), name).ok()
    }

    /// Connects directly to a `{:packet, 4}` Node Bus Unix socket and registers `node_name`.
    pub fn connect(sock_path: &Path, node_name: impl Into<String>) -> io::Result<Self> {
        let node = node_name.into();
        let stream = std::os::unix::net::UnixStream::connect(sock_path)?;
        let mut reader = stream.try_clone()?;
        let (tx, rx) = mpsc::channel();

        let client = Self {
            node: node.clone(),
            writer: Mutex::new(stream),
            events: rx,
            next_req_id: AtomicU32::new(1),
        };

        let mut hello = vec![TAG_HELLO];
        push_str(&mut hello, &node);
        hello.push(PROTO_VERSION);
        client.send_raw(&hello)?;

        let _ = std::thread::Builder::new()
            .name("ok-node-bus-rx".into())
            .spawn(move || {
                while let Ok(Some(body)) = read_packet(&mut reader) {
                    if let Some(ev) = decode_event(&body) {
                        if tx.send(ev).is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.send(BusEvent::Disconnected);
            });

        Ok(client)
    }

    pub fn node_name(&self) -> &str {
        &self.node
    }

    pub fn join(&self, topic: &str) -> io::Result<()> {
        let mut body = vec![TAG_JOIN];
        push_str(&mut body, &self.node);
        push_str(&mut body, topic);
        self.send_raw(&body)
    }

    pub fn leave(&self, topic: &str) -> io::Result<()> {
        let mut body = vec![TAG_LEAVE];
        push_str(&mut body, &self.node);
        push_str(&mut body, topic);
        self.send_raw(&body)
    }

    pub fn publish(&self, topic: &str, payload: &[u8], retain: bool) -> io::Result<()> {
        let mut body = vec![TAG_PUBLISH];
        push_str(&mut body, &self.node);
        push_str(&mut body, topic);
        body.push(u8::from(retain));
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        self.send_raw(&body)
    }

    pub fn rpc_call(&self, to: &str, method: &str, payload: &[u8]) -> io::Result<u32> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let mut body = vec![TAG_RPC_CALL];
        body.extend_from_slice(&req_id.to_be_bytes());
        push_str(&mut body, &self.node);
        push_str(&mut body, to);
        push_str(&mut body, method);
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        self.send_raw(&body)?;
        Ok(req_id)
    }

    pub fn rpc_reply(&self, req_id: u32, to: &str, ok: bool, payload: &[u8]) -> io::Result<()> {
        let mut body = vec![TAG_RPC_REPLY];
        body.extend_from_slice(&req_id.to_be_bytes());
        push_str(&mut body, &self.node);
        push_str(&mut body, to);
        body.push(u8::from(ok));
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        self.send_raw(&body)
    }

    pub fn list_peers(&self) -> io::Result<()> {
        self.send_raw(&[TAG_LIST_PEERS])
    }

    pub fn drain_events(&self) -> Vec<BusEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Waits up to `timeout` for incoming retained deliveries / peer replies on startup,
    /// then drains any immediately queued packets.
    pub fn drain_wait(&self, timeout: std::time::Duration) -> Vec<BusEvent> {
        let mut out = self.drain_events();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            match self.events.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(ev) => {
                    out.push(ev);
                    while let Ok(more) = self.events.try_recv() {
                        out.push(more);
                    }
                    // Give sibling retained packets a short 5ms burst window, then return promptly.
                    let short = std::time::Instant::now() + std::time::Duration::from_millis(5);
                    if short < deadline {
                        while let Ok(more) = self
                            .events
                            .recv_timeout(short.saturating_duration_since(std::time::Instant::now()))
                        {
                            out.push(more);
                        }
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        out
    }

    fn send_raw(&self, body: &[u8]) -> io::Result<()> {
        if body.is_empty() || body.len() > MAX_PACKET_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "node bus packet size out of range",
            ));
        }
        let mut stream = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("node bus writer lock poisoned"))?;
        stream.write_all(&(body.len() as u32).to_be_bytes())?;
        stream.write_all(body)?;
        stream.flush()
    }
}

#[cfg(not(unix))]
pub struct NodeBusClient {
    node: String,
}

#[cfg(not(unix))]
impl NodeBusClient {
    pub fn connect_from_env(_fallback_pkg: &str) -> Option<Self> {
        None
    }
    pub fn node_name(&self) -> &str {
        &self.node
    }
    pub fn join(&self, _topic: &str) -> io::Result<()> {
        Ok(())
    }
    pub fn publish(&self, _topic: &str, _payload: &[u8], _retain: bool) -> io::Result<()> {
        Ok(())
    }
    pub fn list_peers(&self) -> io::Result<()> {
        Ok(())
    }
    pub fn drain_events(&self) -> Vec<BusEvent> {
        Vec::new()
    }
    pub fn drain_wait(&self, _timeout: std::time::Duration) -> Vec<BusEvent> {
        Vec::new()
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let len = b.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&b[..len]);
}

fn read_str<'a>(buf: &'a [u8], off: &mut usize) -> Option<&'a str> {
    let end_len = off.checked_add(2)?;
    let len = u16::from_be_bytes([*buf.get(*off)?, *buf.get(*off + 1)?]) as usize;
    let end = end_len.checked_add(len)?;
    let text = std::str::from_utf8(buf.get(end_len..end)?).ok()?;
    *off = end;
    Some(text)
}

fn read_bytes<'a>(buf: &'a [u8], off: &mut usize) -> Option<&'a [u8]> {
    let end_len = off.checked_add(4)?;
    let slice = buf.get(*off..end_len)?;
    let len = u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
    let end = end_len.checked_add(len)?;
    let data = buf.get(end_len..end)?;
    *off = end;
    Some(data)
}

fn read_packet(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut hdr = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        match reader.read(&mut hdr[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated packet header",
                ));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_be_bytes(hdr) as usize;
    if len == 0 || len > MAX_PACKET_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid packet length",
        ));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

fn decode_event(body: &[u8]) -> Option<BusEvent> {
    let tag = *body.first()?;
    let mut off = 1usize;
    match tag {
        TAG_PEERS => {
            let count = u16::from_be_bytes([*body.get(off)?, *body.get(off + 1)?]) as usize;
            off += 2;
            let mut peers = Vec::with_capacity(count.min(256));
            for _ in 0..count {
                let name = read_str(body, &mut off)?.to_owned();
                let status = *body.get(off)?;
                off += 1;
                peers.push((name, status));
            }
            Some(BusEvent::Peers(peers))
        }
        TAG_DELIVER => {
            let from = read_str(body, &mut off)?.to_owned();
            let topic = read_str(body, &mut off)?.to_owned();
            let retained = *body.get(off)? != 0;
            off += 1;
            let payload = read_bytes(body, &mut off)?.to_vec();
            Some(BusEvent::Deliver {
                from,
                topic,
                retained,
                payload,
            })
        }
        TAG_RPC_CALL => {
            let b = body.get(off..off + 4)?;
            let req_id = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
            off += 4;
            let from = read_str(body, &mut off)?.to_owned();
            let to = read_str(body, &mut off)?.to_owned();
            let method = read_str(body, &mut off)?.to_owned();
            let payload = read_bytes(body, &mut off)?.to_vec();
            Some(BusEvent::RpcCall {
                req_id,
                from,
                to,
                method,
                payload,
            })
        }
        TAG_RPC_REPLY => {
            let b = body.get(off..off + 4)?;
            let req_id = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
            off += 4;
            let from = read_str(body, &mut off)?.to_owned();
            let to = read_str(body, &mut off)?.to_owned();
            let ok = *body.get(off)? != 0;
            off += 1;
            let payload = read_bytes(body, &mut off)?.to_vec();
            Some(BusEvent::RpcReply {
                req_id,
                from,
                to,
                ok,
                payload,
            })
        }
        TAG_ERROR => {
            let code = *body.get(off)?;
            off += 1;
            let message = read_str(body, &mut off).unwrap_or("").to_owned();
            Some(BusEvent::Error { code, message })
        }
        _ => None,
    }
}

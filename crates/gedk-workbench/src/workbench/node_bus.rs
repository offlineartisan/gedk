//! Workbench Node Bus: BEAM/Nerves-compatible `{:packet, 4}` mesh for canvas apps.
//!
//! Every open frame on the GEDK Workbench canvas is a named node (`<pkg>@workbench`) supervised
//! outside the disposable UI worker processes. Nodes communicate using the same big-endian
//! `{:packet, 4}` binary framing (`[len: u32 BE][tag: u8][payload...]`) as `gedk`'s
//! `examples/nerves_port.rs`, supporting:
//! - `:pg`-style topic pub/sub (`join_topic`, `leave_topic`, `publish`)
//! - Directed node-to-node RPC (`rpc_call`, `rpc_reply`)
//! - Peer discovery (`register_node`, `peers`, `TAG_LIST_PEERS` / `TAG_PEERS`)
//! - Retained topic state that survives UI worker crashes and hot-reloads
//! - An optional local Unix socket bridge speaking `{:packet, 4}` so external BEAM/Nerves
//!   nodes can join the same mesh when Elixir/OTP is available.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Protocol version spoken by the Workbench Node Bus.
pub const NODE_BUS_PROTO_VERSION: u8 = 1;
/// Maximum `{:packet, 4}` frame body length (matches `nerves_port.rs`).
pub const MAX_PACKET_BYTES: usize = 64 * 1024;
/// Maximum recent message records kept in the bus ring buffer for the Inspect rail.
pub const MAX_RECENT_MESSAGES: usize = 64;
/// Maximum queued packets per node inbox before evicting the oldest entry.
pub const MAX_INBOX_LEN: usize = 256;

// Node Bus `{:packet, 4}` command/request tags (0x20..=0x2F, non-overlapping with nerves_port 0x01..=0x0F).
pub const TAG_HELLO: u8 = 0x20;
pub const TAG_JOIN: u8 = 0x21;
pub const TAG_LEAVE: u8 = 0x22;
pub const TAG_PUBLISH: u8 = 0x23;
pub const TAG_RPC_CALL: u8 = 0x24;
pub const TAG_RPC_REPLY: u8 = 0x25;
pub const TAG_LIST_PEERS: u8 = 0x26;

// Node Bus `{:packet, 4}` event/response tags (0xA0..=0xAF, plus nerves_port EVT_ERROR 0x8E).
pub const TAG_PEERS: u8 = 0xA0;
pub const TAG_DELIVER: u8 = 0xA1;
pub const TAG_NODE_EVENT: u8 = 0xA2;
pub const TAG_ERROR: u8 = 0x8E;

/// Well-known BEAM Node Bus topic for multi-surface Workbench navigation: publishing a target
/// package name (UTF-8) asks the Workbench canvas to select and bring that surface into view.
pub const TOPIC_NAVIGATE: &str = "workbench/navigate";

/// Verified Node Bus contract injected into `AGENTS.md` and `FixHereTarget.app_context`
/// when the BEAM/Nerves Node Bus rail is enabled.
pub const NODE_BUS_RAIL_CONTRACT: &str = r#"Every canvas app runs as a supervised node `<pkg>@workbench` on the GEDK Workbench Node Bus.
Env: Workbench passes `BTV_NODE_BUS_SOCK` (Unix `{:packet, 4}` socket path) and `BTV_NODE_NAME` (`<pkg>@workbench`) to every worker process.
Client SDK: scaffolded sandboxes include `src/node_bus.rs` (`crate::node_bus::NodeBusClient::connect_from_env(pkg)`: `join`, `publish`, `rpc_call`, `rpc_reply`, `list_peers`, `drain_events`, `drain_wait`); plain modules can connect directly over `BTV_NODE_BUS_SOCK` or omit it when not needed.
Navigation: publish a target surface's package name (e.g. `"maya-projects"`) onto `workbench/navigate` (with `retain = false`) to switch focus on the Workbench canvas between self-contained surfaces strictly via BEAM.
Framing: big-endian `{:packet, 4}` (`[len: u32 BE][tag: u8][payload...]`, max 64 KiB, compatible with `gedk/examples/nerves_port.rs`).
Tags: `0x20` Hello, `0x21` Join (`:pg` topic), `0x22` Leave, `0x23` Publish (with `retain` flag), `0x24` RpcCall (`req_id`, `from`, `to`, `method`, `payload`), `0x25` RpcReply, `0x26` ListPeers, `0xA0` Peers, `0xA1` Deliver, `0xA2` NodeEvent, `0x8E` Error.
Supervision: keep UI rendering decoupled from network/process supervision; retain shared state on `:pg` topics so UI worker crashes or hot-reloads recover cleanly without losing peer state.
Nerves export: compile native Rust ports under `_build/.../priv/` (never create a source `priv/` directory) and supervise the UI as an OS-process Port."#;

/// Formats the canonical Workbench node name `<pkg>@workbench`.
pub fn node_name(package: &str) -> String {
    let clean: String = package
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = if clean.is_empty() {
        "app".to_owned()
    } else {
        clean
    };
    format!("{stem}@workbench")
}

/// Supervision status of a node on the Workbench bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NodeStatus {
    Online = 1,
    Reloading = 2,
    Crashed = 3,
    Offline = 0,
}

impl NodeStatus {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Online,
            2 => Self::Reloading,
            3 => Self::Crashed,
            _ => Self::Offline,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Reloading => "reloading",
            Self::Crashed => "crashed",
            Self::Offline => "offline",
        }
    }
}

/// One `{:packet, 4}` Node Bus frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusPacket {
    Hello {
        node: String,
        capabilities: u8,
    },
    Join {
        node: String,
        topic: String,
    },
    Leave {
        node: String,
        topic: String,
    },
    Publish {
        from: String,
        topic: String,
        retain: bool,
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
    ListPeers,
    Peers {
        peers: Vec<(String, NodeStatus)>,
    },
    Deliver {
        from: String,
        topic: String,
        retained: bool,
        payload: Vec<u8>,
    },
    NodeEvent {
        node: String,
        status: NodeStatus,
        reason: String,
    },
    Error {
        code: u8,
        message: String,
    },
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&bytes[..len]);
}

fn push_bytes(out: &mut Vec<u8>, b: &[u8]) {
    let len = b.len().min(u32::MAX as usize);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.extend_from_slice(&b[..len]);
}

fn read_u8(buf: &[u8], off: &mut usize) -> Result<u8, String> {
    let v = *buf.get(*off).ok_or_else(|| "truncated u8".to_owned())?;
    *off += 1;
    Ok(v)
}

fn read_u16(buf: &[u8], off: &mut usize) -> Result<u16, String> {
    let slice = buf
        .get(*off..*off + 2)
        .ok_or_else(|| "truncated u16".to_owned())?;
    *off += 2;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], off: &mut usize) -> Result<u32, String> {
    let slice = buf
        .get(*off..*off + 4)
        .ok_or_else(|| "truncated u32".to_owned())?;
    *off += 4;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_str(buf: &[u8], off: &mut usize) -> Result<String, String> {
    let len = read_u16(buf, off)? as usize;
    let end = off
        .checked_add(len)
        .ok_or_else(|| "string length overflow".to_owned())?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| "truncated string".to_owned())?;
    *off = end;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| "invalid utf-8 string".to_owned())
}

fn read_non_empty_str(buf: &[u8], off: &mut usize, field: &str) -> Result<String, String> {
    let s = read_str(buf, off)?;
    if s.trim().is_empty() {
        return Err(format!("empty {field}"));
    }
    Ok(s)
}

fn read_bytes(buf: &[u8], off: &mut usize) -> Result<Vec<u8>, String> {
    let len = read_u32(buf, off)? as usize;
    let end = off
        .checked_add(len)
        .ok_or_else(|| "bytes length overflow".to_owned())?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| "truncated bytes".to_owned())?;
    *off = end;
    Ok(slice.to_vec())
}

impl BusPacket {
    /// Encodes this packet body (`[tag: u8][payload...]`, without the 4-byte length prefix).
    pub fn encode_body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Hello { node, capabilities } => {
                out.push(TAG_HELLO);
                push_str(&mut out, node);
                out.push(*capabilities);
            }
            Self::Join { node, topic } => {
                out.push(TAG_JOIN);
                push_str(&mut out, node);
                push_str(&mut out, topic);
            }
            Self::Leave { node, topic } => {
                out.push(TAG_LEAVE);
                push_str(&mut out, node);
                push_str(&mut out, topic);
            }
            Self::Publish {
                from,
                topic,
                retain,
                payload,
            } => {
                out.push(TAG_PUBLISH);
                push_str(&mut out, from);
                push_str(&mut out, topic);
                out.push(u8::from(*retain));
                push_bytes(&mut out, payload);
            }
            Self::RpcCall {
                req_id,
                from,
                to,
                method,
                payload,
            } => {
                out.push(TAG_RPC_CALL);
                out.extend_from_slice(&req_id.to_be_bytes());
                push_str(&mut out, from);
                push_str(&mut out, to);
                push_str(&mut out, method);
                push_bytes(&mut out, payload);
            }
            Self::RpcReply {
                req_id,
                from,
                to,
                ok,
                payload,
            } => {
                out.push(TAG_RPC_REPLY);
                out.extend_from_slice(&req_id.to_be_bytes());
                push_str(&mut out, from);
                push_str(&mut out, to);
                out.push(u8::from(*ok));
                push_bytes(&mut out, payload);
            }
            Self::ListPeers => {
                out.push(TAG_LIST_PEERS);
            }
            Self::Peers { peers } => {
                out.push(TAG_PEERS);
                let count = peers.len().min(u16::MAX as usize) as u16;
                out.extend_from_slice(&count.to_be_bytes());
                for (name, status) in peers.iter().take(count as usize) {
                    push_str(&mut out, name);
                    out.push(*status as u8);
                }
            }
            Self::Deliver {
                from,
                topic,
                retained,
                payload,
            } => {
                out.push(TAG_DELIVER);
                push_str(&mut out, from);
                push_str(&mut out, topic);
                out.push(u8::from(*retained));
                push_bytes(&mut out, payload);
            }
            Self::NodeEvent {
                node,
                status,
                reason,
            } => {
                out.push(TAG_NODE_EVENT);
                push_str(&mut out, node);
                out.push(*status as u8);
                push_str(&mut out, reason);
            }
            Self::Error { code, message } => {
                out.push(TAG_ERROR);
                out.push(*code);
                push_str(&mut out, message);
            }
        }
        out
    }

    /// Encodes a complete `{:packet, 4}` frame (`[len: u32 BE][tag: u8][payload...]`).
    pub fn encode_framed(&self) -> Result<Vec<u8>, String> {
        let body = self.encode_body();
        if body.is_empty() || body.len() > MAX_PACKET_BYTES {
            return Err(format!(
                "packet size {} outside 1..={MAX_PACKET_BYTES}",
                body.len()
            ));
        }
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(&body);
        Ok(frame)
    }

    /// Decodes a packet body (`[tag: u8][payload...]`).
    pub fn decode_body(raw: &[u8]) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("empty packet".to_owned());
        }
        let tag = raw[0];
        let mut off = 1;
        let pkt = match tag {
            TAG_HELLO => Self::Hello {
                node: read_non_empty_str(raw, &mut off, "node")?,
                capabilities: read_u8(raw, &mut off)?,
            },
            TAG_JOIN => Self::Join {
                node: read_non_empty_str(raw, &mut off, "node")?,
                topic: read_non_empty_str(raw, &mut off, "topic")?,
            },
            TAG_LEAVE => Self::Leave {
                node: read_non_empty_str(raw, &mut off, "node")?,
                topic: read_non_empty_str(raw, &mut off, "topic")?,
            },
            TAG_PUBLISH => Self::Publish {
                from: read_non_empty_str(raw, &mut off, "from")?,
                topic: read_non_empty_str(raw, &mut off, "topic")?,
                retain: read_u8(raw, &mut off)? != 0,
                payload: read_bytes(raw, &mut off)?,
            },
            TAG_RPC_CALL => Self::RpcCall {
                req_id: read_u32(raw, &mut off)?,
                from: read_non_empty_str(raw, &mut off, "from")?,
                to: read_non_empty_str(raw, &mut off, "to")?,
                method: read_non_empty_str(raw, &mut off, "method")?,
                payload: read_bytes(raw, &mut off)?,
            },
            TAG_RPC_REPLY => Self::RpcReply {
                req_id: read_u32(raw, &mut off)?,
                from: read_non_empty_str(raw, &mut off, "from")?,
                to: read_non_empty_str(raw, &mut off, "to")?,
                ok: read_u8(raw, &mut off)? != 0,
                payload: read_bytes(raw, &mut off)?,
            },
            TAG_LIST_PEERS => Self::ListPeers,
            TAG_PEERS => {
                let count = read_u16(raw, &mut off)? as usize;
                let mut peers = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    let name = read_non_empty_str(raw, &mut off, "peer")?;
                    let status = NodeStatus::from_u8(read_u8(raw, &mut off)?);
                    peers.push((name, status));
                }
                Self::Peers { peers }
            }
            TAG_DELIVER => Self::Deliver {
                from: read_non_empty_str(raw, &mut off, "from")?,
                topic: read_non_empty_str(raw, &mut off, "topic")?,
                retained: read_u8(raw, &mut off)? != 0,
                payload: read_bytes(raw, &mut off)?,
            },
            TAG_NODE_EVENT => Self::NodeEvent {
                node: read_non_empty_str(raw, &mut off, "node")?,
                status: NodeStatus::from_u8(read_u8(raw, &mut off)?),
                reason: read_str(raw, &mut off)?,
            },
            TAG_ERROR => Self::Error {
                code: read_u8(raw, &mut off)?,
                message: read_str(raw, &mut off)?,
            },
            other => return Err(format!("unknown Node Bus tag 0x{other:02x}")),
        };
        if off != raw.len() {
            return Err(format!(
                "trailing {} byte(s) in packet tag 0x{tag:02x}",
                raw.len() - off
            ));
        }
        Ok(pkt)
    }
}

/// Writes one `{:packet, 4}` framed packet to `w` and flushes.
pub fn write_packet(w: &mut impl Write, packet: &BusPacket) -> io::Result<()> {
    let frame = packet
        .encode_framed()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    w.write_all(&frame)?;
    w.flush()
}

/// Reads one `{:packet, 4}` framed packet from `r`. Returns `Ok(None)` only on a clean
/// frame-boundary EOF (0 header bytes read); a partial 1–3 byte header returns an error.
pub fn read_packet(r: &mut impl Read) -> io::Result<Option<BusPacket>> {
    let mut len_buf = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        match r.read(&mut len_buf[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated {{:packet, 4}} length header ({got}/4 bytes)"),
                ));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PACKET_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("packet length {len} outside 1..={MAX_PACKET_BYTES}"),
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    BusPacket::decode_body(&body)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Retained value stored on a `:pg` topic across worker crashes and reloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedMessage {
    pub from: String,
    pub topic: String,
    pub payload: Vec<u8>,
    pub updated_ms: u64,
}

/// One peer registered on the Workbench Node Bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub name: String,
    pub package: String,
    pub status: NodeStatus,
    pub topics: Vec<String>,
    pub last_seen_ms: u64,
}

/// One recent bus activity entry surfaced in the Workbench Inspect rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusMessageRecord {
    pub seq: u64,
    pub kind: String,
    pub summary: String,
}

/// Lightweight UI snapshot of the Node Bus for the canvas frame badge and Inspect rail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeBusSnapshot {
    pub active_node: Option<String>,
    pub peers: Vec<PeerInfo>,
    pub topics: Vec<String>,
    pub retained_count: usize,
    pub recent: Vec<BusMessageRecord>,
    pub socket_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct NodeEntry {
    package: String,
    status: NodeStatus,
    topics: BTreeSet<String>,
    inbox: VecDeque<BusPacket>,
    last_seen_ms: u64,
    // A replacement may connect before its first successful frame. The newest
    // socket owns delivery, but the previous one stays live until promotion.
    connections: Vec<u64>,
}

impl NodeEntry {
    fn push_inbox(&mut self, pkt: BusPacket) {
        if self.inbox.len() >= MAX_INBOX_LEN {
            self.inbox.pop_front();
        }
        self.inbox.push_back(pkt);
    }
}

/// In-process BEAM/Nerves-compatible Workbench Node Bus.
#[derive(Debug, Default)]
pub struct NodeBus {
    nodes: BTreeMap<String, NodeEntry>,
    /// `:pg`-style process groups: topic -> set of subscribed node names.
    groups: BTreeMap<String, BTreeSet<String>>,
    /// Retained topic values kept across worker crashes and reloads.
    retained: BTreeMap<String, RetainedMessage>,
    /// Recent activity ring for UI inspection.
    recent: VecDeque<BusMessageRecord>,
    /// Queued `(from_node, target_package)` navigation requests published on `workbench/navigate`.
    pending_nav: VecDeque<(String, String)>,
    next_req_id: u32,
    next_seq: u64,
    next_conn_id: u64,
    socket_path: Option<PathBuf>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn payload_preview(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.len() <= 48 {
                trimmed.to_owned()
            } else {
                let mut end = 48;
                while !trimmed.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}…", &trimmed[..end])
            }
        }
        Err(_) => format!("{}B binary", bytes.len()),
    }
}

impl NodeBus {
    /// Creates an empty Node Bus.
    pub fn new() -> Self {
        Self {
            next_req_id: 1,
            ..Self::default()
        }
    }

    /// Records the optional local `{:packet, 4}` socket bridge path for UI display.
    pub fn set_socket_path(&mut self, path: Option<PathBuf>) {
        self.socket_path = path;
    }

    /// Returns the local `{:packet, 4}` socket bridge path if active.
    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    /// Registers (or re-registers after reload/crash) a canvas package as `<pkg>@workbench`.
    /// Idempotent when already `Online`. Existing topic subscriptions and retained topic values
    /// are preserved; if the node was previously crashed, reloading, or offline, retained values
    /// for its topics are re-enqueued.
    pub fn register_node(&mut self, package: &str) -> String {
        let name = node_name(package);
        let ts = now_ms();
        let existed = self.nodes.contains_key(&name);
        let entry = self.nodes.entry(name.clone()).or_insert_with(|| NodeEntry {
            package: package.to_owned(),
            status: NodeStatus::Online,
            topics: BTreeSet::new(),
            inbox: VecDeque::new(),
            last_seen_ms: ts,
            connections: Vec::new(),
        });
        if existed && entry.status == NodeStatus::Online {
            entry.package = package.to_owned();
            entry.last_seen_ms = ts;
            return name;
        }
        let was_down = existed && entry.status != NodeStatus::Online;
        entry.package = package.to_owned();
        entry.status = NodeStatus::Online;
        entry.last_seen_ms = ts;
        let topics: Vec<String> = entry.topics.iter().cloned().collect();
        if was_down {
            // Replay retained topic state after a worker crash or reload.
            for topic in &topics {
                if let Some(ret) = self.retained.get(topic) {
                    if let Some(node) = self.nodes.get_mut(&name) {
                        node.push_inbox(BusPacket::Deliver {
                            from: ret.from.clone(),
                            topic: ret.topic.clone(),
                            retained: true,
                            payload: ret.payload.clone(),
                        });
                    }
                }
            }
            self.record("node", format!("{name} online (rejoined)"));
        } else {
            self.record("node", format!("{name} online"));
        }
        name
    }

    /// Registers an already-formatted external or BEAM node name (e.g. `device@nerves.local`).
    /// Idempotent when already `Online`; replays retained topics when reconnecting after drop.
    pub fn register_named(&mut self, full_name: &str) -> String {
        let pkg = full_name
            .split_once('@')
            .map_or(full_name, |(left, _)| left)
            .to_owned();
        let ts = now_ms();
        let existed = self.nodes.contains_key(full_name);
        let entry = self
            .nodes
            .entry(full_name.to_owned())
            .or_insert_with(|| NodeEntry {
                package: pkg.clone(),
                status: NodeStatus::Online,
                topics: BTreeSet::new(),
                inbox: VecDeque::new(),
                last_seen_ms: ts,
                connections: Vec::new(),
            });
        if existed && entry.status == NodeStatus::Online {
            entry.last_seen_ms = ts;
            return full_name.to_owned();
        }
        let was_down = existed && entry.status != NodeStatus::Online;
        entry.package = pkg;
        entry.status = NodeStatus::Online;
        entry.last_seen_ms = ts;
        let topics: Vec<String> = entry.topics.iter().cloned().collect();
        if was_down {
            for topic in &topics {
                if let Some(ret) = self.retained.get(topic) {
                    if let Some(node) = self.nodes.get_mut(full_name) {
                        node.push_inbox(BusPacket::Deliver {
                            from: ret.from.clone(),
                            topic: ret.topic.clone(),
                            retained: true,
                            payload: ret.payload.clone(),
                        });
                    }
                }
            }
            self.record("peer", format!("{full_name} reconnected"));
        } else {
            self.record("peer", format!("{full_name} connected"));
        }
        full_name.to_owned()
    }

    /// Updates a node's supervision status (e.g. `Reloading`, `Crashed`, `Offline`) without
    /// discarding retained topic state or its `:pg` subscriptions.
    pub fn set_node_status(&mut self, node: &str, status: NodeStatus, reason: &str) {
        let ts = now_ms();
        if let Some(entry) = self.nodes.get_mut(node) {
            if entry.status == status {
                entry.last_seen_ms = ts;
                return;
            }
            entry.status = status;
            entry.last_seen_ms = ts;
        }
        let evt = BusPacket::NodeEvent {
            node: node.to_owned(),
            status,
            reason: reason.to_owned(),
        };
        for (peer_name, entry) in &mut self.nodes {
            if peer_name != node && entry.status == NodeStatus::Online {
                entry.push_inbox(evt.clone());
            }
        }
        let suffix = if reason.is_empty() {
            String::new()
        } else {
            format!(" ({reason})")
        };
        self.record("node", format!("{node} {}{suffix}", status.label()));
    }

    /// Marks every currently online node as `Offline` (used on clean Workbench shutdown).
    pub fn mark_all_offline(&mut self, reason: &str) {
        let online: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, e)| e.status != NodeStatus::Offline)
            .map(|(n, _)| n.clone())
            .collect();
        for name in online {
            self.set_node_status(&name, NodeStatus::Offline, reason);
        }
    }

    /// Joins `node` to `:pg` topic group `topic`. Idempotent if already joined. If `topic`
    /// has retained state, it is immediately queued into `node`'s inbox on first join.
    pub fn join_topic(&mut self, node: &str, topic: &str) {
        if !self.nodes.contains_key(node) {
            self.register_named(node);
        }
        let inserted = self
            .groups
            .entry(topic.to_owned())
            .or_default()
            .insert(node.to_owned());
        if !inserted {
            return;
        }
        if let Some(entry) = self.nodes.get_mut(node) {
            entry.topics.insert(topic.to_owned());
            entry.last_seen_ms = now_ms();
            if let Some(ret) = self.retained.get(topic) {
                entry.push_inbox(BusPacket::Deliver {
                    from: ret.from.clone(),
                    topic: ret.topic.clone(),
                    retained: true,
                    payload: ret.payload.clone(),
                });
            }
        }
        self.record("pg", format!("{node} joined :{topic}"));
    }

    /// Removes `node` from `:pg` topic group `topic`.
    pub fn leave_topic(&mut self, node: &str, topic: &str) {
        if let Some(members) = self.groups.get_mut(topic) {
            members.remove(node);
            if members.is_empty() {
                self.groups.remove(topic);
            }
        }
        if let Some(entry) = self.nodes.get_mut(node) {
            entry.topics.remove(topic);
        }
        self.record("pg", format!("{node} left :{topic}"));
    }

    /// Publishes `payload` from `from` onto `:pg` topic `topic`, optionally retaining the
    /// latest state across worker crashes and reloads. Returns the number of online peers
    /// that received the delivery.
    pub fn publish(&mut self, from: &str, topic: &str, payload: Vec<u8>, retain: bool) -> usize {
        let preview = payload_preview(&payload);
        if topic == TOPIC_NAVIGATE {
            if let Ok(text) = std::str::from_utf8(&payload) {
                let target = text.trim();
                if !target.is_empty()
                    && target.len() <= 128
                    && target
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    if self.pending_nav.len() >= 16 {
                        self.pending_nav.pop_front();
                    }
                    self.pending_nav
                        .push_back((from.to_owned(), target.to_owned()));
                }
            }
        }
        if retain {
            self.retained.insert(
                topic.to_owned(),
                RetainedMessage {
                    from: from.to_owned(),
                    topic: topic.to_owned(),
                    payload: payload.clone(),
                    updated_ms: now_ms(),
                },
            );
        }
        let mut delivered = 0usize;
        if let Some(members) = self.groups.get(topic) {
            let targets: Vec<String> = members.iter().cloned().collect();
            for member in targets {
                if member == from {
                    continue;
                }
                if let Some(entry) = self.nodes.get_mut(&member) {
                    if entry.status == NodeStatus::Online {
                        entry.push_inbox(BusPacket::Deliver {
                            from: from.to_owned(),
                            topic: topic.to_owned(),
                            retained: false,
                            payload: payload.clone(),
                        });
                        delivered += 1;
                    }
                }
            }
        }
        let tag = if retain { "pub*" } else { "pub" };
        self.record(
            tag,
            format!("{from} -> :{topic} ({delivered} peers): {preview}"),
        );
        delivered
    }

    /// Sends a directed node-to-node RPC call from `from` to `to`. Returns the assigned
    /// `req_id` on success, or an error when `to` is unknown or offline.
    pub fn rpc_call(
        &mut self,
        from: &str,
        to: &str,
        method: &str,
        payload: Vec<u8>,
    ) -> Result<u32, String> {
        let req_id = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let preview = payload_preview(&payload);
        let Some(target) = self.nodes.get_mut(to) else {
            return Err(format!("peer {to} is not registered"));
        };
        if target.status != NodeStatus::Online {
            return Err(format!("peer {to} is {}", target.status.label()));
        }
        target.push_inbox(BusPacket::RpcCall {
            req_id,
            from: from.to_owned(),
            to: to.to_owned(),
            method: method.to_owned(),
            payload,
        });
        self.record(
            "rpc",
            format!("#{req_id} {from} -> {to}.{method}({preview})"),
        );
        Ok(req_id)
    }

    /// Sends a directed RPC reply for `req_id` from `from` back to `to`.
    pub fn rpc_reply(
        &mut self,
        req_id: u32,
        from: &str,
        to: &str,
        ok: bool,
        payload: Vec<u8>,
    ) -> Result<(), String> {
        let preview = payload_preview(&payload);
        let Some(target) = self.nodes.get_mut(to) else {
            return Err(format!("peer {to} is not registered"));
        };
        target.push_inbox(BusPacket::RpcReply {
            req_id,
            from: from.to_owned(),
            to: to.to_owned(),
            ok,
            payload,
        });
        let status = if ok { "ok" } else { "err" };
        self.record("reply", format!("#{req_id} {from} -> {to} [{status}]: {preview}"));
        Ok(())
    }

    /// Handles one decoded `{:packet, 4}` frame and returns any immediate response packets
    /// to write back to the caller.
    pub fn handle_packet(&mut self, packet: BusPacket) -> Vec<BusPacket> {
        match packet {
            BusPacket::Hello { node, .. } => {
                self.register_named(&node);
                vec![self.peers_packet()]
            }
            BusPacket::Join { node, topic } => {
                let already_member = self
                    .groups
                    .get(&topic)
                    .is_some_and(|members| members.contains(&node));
                self.join_topic(&node, &topic);
                let mut out = self.drain_inbox(&node);
                // Always replay retained topic state when a freshly started or re-opened
                // surface explicitly joins `topic`, even if Workbench pre-registered it.
                if already_member {
                    if let Some(ret) = self.retained.get(&topic) {
                        out.push(BusPacket::Deliver {
                            from: ret.from.clone(),
                            topic: ret.topic.clone(),
                            retained: true,
                            payload: ret.payload.clone(),
                        });
                    }
                }
                out
            }
            BusPacket::Leave { node, topic } => {
                self.leave_topic(&node, &topic);
                Vec::new()
            }
            BusPacket::Publish {
                from,
                topic,
                retain,
                payload,
            } => {
                self.publish(&from, &topic, payload, retain);
                Vec::new()
            }
            BusPacket::RpcCall {
                req_id,
                from,
                to,
                method,
                payload,
            } => {
                if let Some(target) = self.nodes.get_mut(&to) {
                    if target.status == NodeStatus::Online {
                        let preview = payload_preview(&payload);
                        target.push_inbox(BusPacket::RpcCall {
                            req_id,
                            from: from.clone(),
                            to: to.clone(),
                            method: method.clone(),
                            payload,
                        });
                        self.record(
                            "rpc",
                            format!("#{req_id} {from} -> {to}.{method}({preview})"),
                        );
                        return Vec::new();
                    }
                }
                vec![BusPacket::RpcReply {
                    req_id,
                    from: to,
                    to: from,
                    ok: false,
                    payload: b"peer unavailable".to_vec(),
                }]
            }
            BusPacket::RpcReply {
                req_id,
                from,
                to,
                ok,
                payload,
            } => {
                let _ = self.rpc_reply(req_id, &from, &to, ok, payload);
                Vec::new()
            }
            BusPacket::ListPeers => vec![self.peers_packet()],
            _ => Vec::new(),
        }
    }

    /// Associates a live socket connection with `node` and returns its unique generation id.
    pub fn attach_connection(&mut self, node: &str) -> u64 {
        let name = self.register_named(node);
        self.next_conn_id = self.next_conn_id.wrapping_add(1).max(1);
        let conn_id = self.next_conn_id;
        if let Some(entry) = self.nodes.get_mut(&name) {
            entry.connections.push(conn_id);
        }
        conn_id
    }

    /// A failed candidate must leave the previous worker subscribed. Only the
    /// last socket closing takes the node offline. Returns whether delivery changed.
    pub fn detach_connection(&mut self, node: &str, conn_id: u64, reason: &str) -> bool {
        let Some(entry) = self.nodes.get_mut(node) else {
            return false;
        };
        let current = entry.connections.last() == Some(&conn_id);
        entry.connections.retain(|id| *id != conn_id);
        if !current {
            return false;
        }
        if entry.connections.is_empty() {
            self.set_node_status(node, NodeStatus::Offline, reason);
        } else {
            // The candidate may already have consumed updates during warm-up.
            for topic in entry.topics.clone() {
                if let Some(ret) = self.retained.get(&topic) {
                    entry.push_inbox(BusPacket::Deliver {
                        from: ret.from.clone(),
                        topic,
                        retained: true,
                        payload: ret.payload.clone(),
                    });
                }
            }
        }
        true
    }

    fn drain_connection(&mut self, node: &str, conn_id: u64) -> Vec<BusPacket> {
        if self.nodes.get(node).and_then(|e| e.connections.last()) == Some(&conn_id) {
            self.drain_inbox(node)
        } else {
            Vec::new()
        }
    }

    /// Pops the next queued `(from_node, target_package)` navigation request published on
    /// [`TOPIC_NAVIGATE`], if any.
    pub fn take_navigation(&mut self) -> Option<(String, String)> {
        self.pending_nav.pop_front()
    }

    /// Drains all queued packets waiting in `node`'s inbox.
    pub fn drain_inbox(&mut self, node: &str) -> Vec<BusPacket> {
        self.nodes
            .get_mut(node)
            .map(|entry| entry.inbox.drain(..).collect())
            .unwrap_or_default()
    }

    /// Returns the current retained message for `topic`, if any.
    pub fn retained(&self, topic: &str) -> Option<&RetainedMessage> {
        self.retained.get(topic)
    }

    /// Returns all known peers on the bus, sorted by name.
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.nodes
            .iter()
            .map(|(name, entry)| PeerInfo {
                name: name.clone(),
                package: entry.package.clone(),
                status: entry.status,
                topics: entry.topics.iter().cloned().collect(),
                last_seen_ms: entry.last_seen_ms,
            })
            .collect()
    }

    /// Returns all active `:pg` topics and retained topic keys, sorted and deduplicated.
    pub fn topics(&self) -> Vec<String> {
        let mut all: BTreeSet<String> = self.groups.keys().cloned().collect();
        all.extend(self.retained.keys().cloned());
        all.into_iter().collect()
    }

    /// Returns the monotonic event/state revision number (increments on every bus mutation).
    pub fn revision(&self) -> u64 {
        self.next_seq
    }

    /// Returns recent bus messages (newest last).
    pub fn recent_messages(&self) -> Vec<BusMessageRecord> {
        self.recent.iter().cloned().collect()
    }

    /// Builds a lightweight snapshot for the Workbench UI (frame badge + Inspect rail).
    pub fn snapshot(&self, active_node: Option<&str>) -> NodeBusSnapshot {
        NodeBusSnapshot {
            active_node: active_node.map(str::to_owned),
            peers: self.peers(),
            topics: self.topics(),
            retained_count: self.retained.len(),
            recent: self.recent_messages(),
            socket_path: self.socket_path.clone(),
        }
    }

    fn peers_packet(&self) -> BusPacket {
        BusPacket::Peers {
            peers: self
                .nodes
                .iter()
                .map(|(name, e)| (name.clone(), e.status))
                .collect(),
        }
    }

    fn record(&mut self, kind: &str, summary: String) {
        self.next_seq = self.next_seq.saturating_add(1);
        if self.recent.len() >= MAX_RECENT_MESSAGES {
            self.recent.pop_front();
        }
        self.recent.push_back(BusMessageRecord {
            seq: self.next_seq,
            kind: kind.to_owned(),
            summary,
        });
    }
}

/// Optional local `{:packet, 4}` Unix socket bridge so external BEAM/Nerves nodes can join
/// the same Workbench Node Bus mesh when Elixir/OTP is available.
#[cfg(unix)]
pub struct LocalSocketBridge {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl LocalSocketBridge {
    /// Starts listening on Unix socket `path`, forwarding `{:packet, 4}` frames into `bus`.
    pub fn start(path: PathBuf, bus: Arc<Mutex<NodeBus>>) -> io::Result<Self> {
        Self::start_waking(path, bus, crate::wake::Wake::default())
    }

    /// Starts listening on Unix socket `path`, signaling `wake` whenever external peers
    /// connect, publish, RPC, or disconnect so the Workbench UI refreshes live.
    pub(crate) fn start_waking(
        path: PathBuf,
        bus: Arc<Mutex<NodeBus>>,
        wake: crate::wake::Wake,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        if let Ok(mut guard) = bus.lock() {
            guard.set_socket_path(Some(path.clone()));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("btv-wb-node-bus".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let bus_conn = Arc::clone(&bus);
                            let stop_conn = Arc::clone(&stop_flag);
                            let wake_conn = wake.clone();
                            let _ = std::thread::Builder::new()
                                .name("btv-wb-node-peer".into())
                                .spawn(move || {
                                    serve_connection(stream, bus_conn, stop_conn, wake_conn)
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            path,
            stop,
            handle: Some(handle),
        })
    }

    /// Returns the local socket path external BEAM/Nerves nodes can connect to.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
fn serve_connection(
    mut stream: std::os::unix::net::UnixStream,
    bus: Arc<Mutex<NodeBus>>,
    stop: Arc<AtomicBool>,
    wake: crate::wake::Wake,
) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(25)));
    let mut registered_node: Option<(String, u64)> = None;
    while !stop.load(Ordering::Relaxed) {
        match read_packet(&mut stream) {
            Ok(Some(packet)) => {
                if let BusPacket::Hello { ref node, .. } = packet {
                    if let Some((name, _)) = &registered_node {
                        if name != node {
                            break;
                        }
                    } else if let Ok(mut guard) = bus.lock() {
                        let conn_id = guard.attach_connection(node);
                        registered_node = Some((node.clone(), conn_id));
                    } else {
                        break;
                    }
                }
                let replies = if let Ok(mut guard) = bus.lock() {
                    guard.handle_packet(packet)
                } else {
                    break;
                };
                wake.signal();
                let mut write_failed = false;
                for reply in replies {
                    if write_packet(&mut stream, &reply).is_err() {
                        write_failed = true;
                        break;
                    }
                }
                if write_failed {
                    break;
                }
            }
            Ok(None) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => {
                let _ = write_packet(
                    &mut stream,
                    &BusPacket::Error {
                        code: 1,
                        message: e.to_string(),
                    },
                );
                break;
            }
        }
        // Flush any async pub/sub or RPC deliveries queued for this external peer.
        if let Some((ref node, conn_id)) = registered_node {
            let pending = if let Ok(mut guard) = bus.lock() {
                guard.drain_connection(node, conn_id)
            } else {
                break;
            };
            let mut write_failed = false;
            for pkt in pending {
                if write_packet(&mut stream, &pkt).is_err() {
                    write_failed = true;
                    break;
                }
            }
            if write_failed {
                break;
            }
        }
    }
    if let Some((node, conn_id)) = registered_node {
        let changed = if let Ok(mut guard) = bus.lock() {
            guard.detach_connection(&node, conn_id, "socket closed")
        } else {
            false
        };
        if changed {
            wake.signal();
        }
    }
}

#[cfg(unix)]
impl Drop for LocalSocketBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn packet4_big_endian_roundtrip_matches_nerves_port_framing() {
        let pkt = BusPacket::Publish {
            from: node_name("sensor_ui"),
            topic: "telemetry/temp".into(),
            retain: true,
            payload: b"24.5C".to_vec(),
        };
        let framed = pkt.encode_framed().expect("encode");
        let len = u32::from_be_bytes([framed[0], framed[1], framed[2], framed[3]]) as usize;
        assert_eq!(len, framed.len() - 4);
        assert_eq!(framed[4], TAG_PUBLISH);

        let mut cursor = Cursor::new(framed);
        let decoded = read_packet(&mut cursor)
            .expect("read")
            .expect("some packet");
        assert_eq!(decoded, pkt);
        assert_eq!(read_packet(&mut cursor).expect("eof"), None);
    }

    #[test]
    fn multi_sandbox_pubsub_rpc_and_crash_isolated_retained_state() {
        let mut bus = NodeBus::new();
        let node_a = bus.register_node("sandbox_alpha");
        let node_b = bus.register_node("sandbox_beta");
        assert_eq!(node_a, "sandbox_alpha@workbench");
        assert_eq!(node_b, "sandbox_beta@workbench");

        bus.join_topic(&node_a, "canvas/state");
        bus.join_topic(&node_b, "canvas/state");

        // Publish with retain=true from alpha -> beta receives live delivery.
        let count = bus.publish(&node_a, "canvas/state", b"count=42".to_vec(), true);
        assert_eq!(count, 1);
        let inbox_b = bus.drain_inbox(&node_b);
        assert_eq!(
            inbox_b,
            vec![BusPacket::Deliver {
                from: node_a.clone(),
                topic: "canvas/state".into(),
                retained: false,
                payload: b"count=42".to_vec(),
            }]
        );

        // Directed node-to-node RPC call and reply.
        let req_id = bus
            .rpc_call(&node_a, &node_b, "set_mode", b"turbo".to_vec())
            .expect("rpc call");
        let calls = bus.drain_inbox(&node_b);
        assert_eq!(
            calls,
            vec![BusPacket::RpcCall {
                req_id,
                from: node_a.clone(),
                to: node_b.clone(),
                method: "set_mode".into(),
                payload: b"turbo".to_vec(),
            }]
        );
        bus.rpc_reply(req_id, &node_b, &node_a, true, b"ok:turbo".to_vec())
            .expect("rpc reply");
        assert_eq!(
            bus.drain_inbox(&node_a),
            vec![BusPacket::RpcReply {
                req_id,
                from: node_b.clone(),
                to: node_a.clone(),
                ok: true,
                payload: b"ok:turbo".to_vec(),
            }]
        );

        // Crash beta's UI worker: retained topic state survives in the bus, and when beta
        // restarts and re-registers, it immediately receives the retained state.
        bus.set_node_status(&node_b, NodeStatus::Crashed, "signal 11");
        assert!(bus
            .rpc_call(&node_a, &node_b, "ping", Vec::new())
            .is_err());
        assert_eq!(
            bus.retained("canvas/state").map(|r| r.payload.as_slice()),
            Some(b"count=42".as_slice())
        );

        bus.register_node("sandbox_beta");
        let replayed = bus.drain_inbox(&node_b);
        assert_eq!(
            replayed,
            vec![BusPacket::Deliver {
                from: node_a.clone(),
                topic: "canvas/state".into(),
                retained: true,
                payload: b"count=42".to_vec(),
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_socket_bridge_speaks_packet4_with_external_peer() {
        let sock = std::env::temp_dir().join(format!(
            "btv-wb-bus-test-{}-{}.sock",
            std::process::id(),
            now_ms()
        ));
        let bus = Arc::new(Mutex::new(NodeBus::new()));
        let local_node = bus.lock().unwrap().register_node("canvas_app");
        bus.lock().unwrap().join_topic(&local_node, "mesh/ping");

        let _bridge = LocalSocketBridge::start(sock.clone(), Arc::clone(&bus)).expect("start");
        let mut client = std::os::unix::net::UnixStream::connect(&sock).expect("connect");
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .expect("timeout");

        // External BEAM/Nerves node announces itself and receives peer list.
        write_packet(
            &mut client,
            &BusPacket::Hello {
                node: "device@nerves.local".into(),
                capabilities: NODE_BUS_PROTO_VERSION,
            },
        )
        .expect("hello");
        let peers_pkt = read_packet(&mut client).expect("read").expect("peers");
        match peers_pkt {
            BusPacket::Peers { peers } => {
                assert!(peers.iter().any(|(n, _)| n == "canvas_app@workbench"));
                assert!(peers.iter().any(|(n, _)| n == "device@nerves.local"));
            }
            other => panic!("expected Peers, got {other:?}"),
        }

        // External node publishes to mesh/ping; local canvas node receives it.
        write_packet(
            &mut client,
            &BusPacket::Publish {
                from: "device@nerves.local".into(),
                topic: "mesh/ping".into(),
                retain: true,
                payload: b"hello-from-nerves".to_vec(),
            },
        )
        .expect("publish");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut received = Vec::new();
        while std::time::Instant::now() < deadline {
            received = bus.lock().unwrap().drain_inbox(&local_node);
            if !received.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            received.iter().any(|p| matches!(
                p,
                BusPacket::Deliver { topic, payload, .. }
                if topic == "mesh/ping" && payload == b"hello-from-nerves"
            )),
            "expected delivery from external peer, got {received:?}"
        );
    }

    #[test]
    fn packet4_decoder_rejects_truncated_headers_trailing_bytes_oversized_and_empty_fields() {
        // Truncated 2-byte header is an error, not clean EOF.
        let mut partial = Cursor::new(vec![0x00, 0x05]);
        assert!(read_packet(&mut partial).is_err());

        // Zero-length and > MAX_PACKET_BYTES frames are rejected.
        let mut zero = Cursor::new(0u32.to_be_bytes().to_vec());
        assert!(read_packet(&mut zero).is_err());
        let mut huge = Cursor::new(((MAX_PACKET_BYTES as u32) + 1).to_be_bytes().to_vec());
        assert!(read_packet(&mut huge).is_err());

        // Trailing garbage bytes after a valid packet body are rejected.
        let mut body = BusPacket::ListPeers.encode_body();
        body.push(0xFF);
        assert!(BusPacket::decode_body(&body).is_err());

        // Empty node/topic/method strings are rejected.
        let empty_hello = BusPacket::Hello {
            node: "   ".into(),
            capabilities: 1,
        }
        .encode_body();
        assert!(BusPacket::decode_body(&empty_hello).is_err());

        let empty_join = BusPacket::Join {
            node: "a@workbench".into(),
            topic: "".into(),
        }
        .encode_body();
        assert!(BusPacket::decode_body(&empty_join).is_err());

        let empty_rpc = BusPacket::RpcCall {
            req_id: 1,
            from: "a@workbench".into(),
            to: "b@workbench".into(),
            method: "".into(),
            payload: vec![],
        }
        .encode_body();
        assert!(BusPacket::decode_body(&empty_rpc).is_err());
    }

    #[test]
    fn inbox_is_bounded_and_registration_and_join_are_idempotent() {
        let mut bus = NodeBus::new();
        let a = bus.register_node("alpha");
        let b = bus.register_node("beta");
        let seq_after_init = bus.recent_messages().len();

        // Repeated registration while online produces no duplicate records.
        assert_eq!(bus.register_node("alpha"), a);
        assert_eq!(bus.recent_messages().len(), seq_after_init);

        bus.join_topic(&b, "stream/data");
        let seq_after_join = bus.recent_messages().len();
        bus.join_topic(&b, "stream/data");
        assert_eq!(bus.recent_messages().len(), seq_after_join);

        // Flooding beta's inbox caps at MAX_INBOX_LEN and keeps the newest deliveries.
        for i in 0..(MAX_INBOX_LEN + 40) {
            bus.publish(&a, "stream/data", format!("msg-{i}").into_bytes(), false);
        }
        let drained = bus.drain_inbox(&b);
        assert_eq!(drained.len(), MAX_INBOX_LEN);
        match drained.first() {
            Some(BusPacket::Deliver { payload, .. }) => assert_eq!(payload, b"msg-40"),
            other => panic!("expected oldest retained msg-40, got {other:?}"),
        }
        match drained.last() {
            Some(BusPacket::Deliver { payload, .. }) => {
                assert_eq!(payload, format!("msg-{}", MAX_INBOX_LEN + 39).as_bytes())
            }
            other => panic!("expected newest message, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_socket_bridge_replays_retained_on_reconnect_and_cleans_socket_on_drop() {
        let sock = std::env::temp_dir().join(format!(
            "btv-wb-bus-reconn-{}-{}.sock",
            std::process::id(),
            now_ms()
        ));
        let bus = Arc::new(Mutex::new(NodeBus::new()));
        let local = bus.lock().unwrap().register_node("host_canvas");
        bus.lock().unwrap().join_topic(&local, "sync/state");

        let bridge = LocalSocketBridge::start(sock.clone(), Arc::clone(&bus)).expect("start");
        assert!(sock.exists());

        // First connection: Hello + Join, then drop connection.
        {
            let mut c1 = std::os::unix::net::UnixStream::connect(&sock).expect("c1");
            c1.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            write_packet(
                &mut c1,
                &BusPacket::Hello {
                    node: "remote@nerves".into(),
                    capabilities: 1,
                },
            )
            .unwrap();
            let _ = read_packet(&mut c1).unwrap();
            write_packet(
                &mut c1,
                &BusPacket::Join {
                    node: "remote@nerves".into(),
                    topic: "sync/state".into(),
                },
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        // Wait for disconnect to mark remote@nerves Offline, then publish retained state.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let offline = bus
                .lock()
                .unwrap()
                .peers()
                .iter()
                .any(|p| p.name == "remote@nerves" && p.status == NodeStatus::Offline);
            if offline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        bus.lock()
            .unwrap()
            .publish(&local, "sync/state", b"v2-retained".to_vec(), true);

        // Reconnect as remote@nerves: receives Peers + replayed retained delivery.
        let mut c2 = std::os::unix::net::UnixStream::connect(&sock).expect("c2");
        c2.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        write_packet(
            &mut c2,
            &BusPacket::Hello {
                node: "remote@nerves".into(),
                capabilities: 1,
            },
        )
        .unwrap();
        let mut got_retained = false;
        for _ in 0..4 {
            if let Ok(Some(pkt)) = read_packet(&mut c2) {
                if matches!(
                    pkt,
                    BusPacket::Deliver {
                        topic,
                        retained: true,
                        payload,
                        ..
                    } if topic == "sync/state" && payload == b"v2-retained"
                ) {
                    got_retained = true;
                    break;
                }
            }
        }
        assert!(got_retained, "reconnecting external peer must receive replayed retained state");
        drop(c2);
        drop(bridge);
        assert!(!sock.exists(), "socket file must be removed when bridge drops");
    }

    #[test]
    fn explicit_join_replays_retained_state_even_when_already_member_and_queues_navigation() {
        let mut bus = NodeBus::new();
        let nav = bus.register_node("maya-nav");
        let projects = bus.register_node("maya-projects");
        bus.join_topic(&projects, "portfolio/maya/project");
        bus.publish(&nav, "portfolio/maya/project", b"atlas-grid".to_vec(), true);
        let _ = bus.drain_inbox(&projects);

        // Even while maya-projects@workbench is already registered Online and joined,
        // an explicit Join packet from a fresh worker socket immediately gets retained state.
        let replies = bus.handle_packet(BusPacket::Join {
            node: projects.clone(),
            topic: "portfolio/maya/project".into(),
        });
        assert!(replies.iter().any(|p| matches!(
            p,
            BusPacket::Deliver {
                topic,
                retained: true,
                payload,
                ..
            } if topic == "portfolio/maya/project" && payload == b"atlas-grid"
        )));

        // Publishing on workbench/navigate queues a canvas navigation request.
        bus.publish(&nav, TOPIC_NAVIGATE, b"maya-projects".to_vec(), false);
        assert_eq!(
            bus.take_navigation(),
            Some((nav.clone(), "maya-projects".to_owned()))
        );
        assert_eq!(bus.take_navigation(), None);
    }

    #[test]
    fn failed_candidate_hands_retained_updates_back_to_live_socket() {
        let mut bus = NodeBus::new();
        let node = node_name("desk");
        let live = bus.attach_connection(&node);
        bus.join_topic(&node, "selection");
        let candidate = bus.attach_connection(&node);
        bus.publish("list", "selection", b"Encore".to_vec(), true);
        assert!(bus.drain_connection(&node, live).is_empty());
        assert_eq!(bus.drain_connection(&node, candidate).len(), 1);

        assert!(bus.detach_connection(&node, candidate, "warm-up failed"));
        assert_eq!(bus.peers()[0].status, NodeStatus::Online);
        assert!(matches!(
            bus.drain_connection(&node, live).as_slice(),
            [BusPacket::Deliver { retained: true, payload, .. }] if payload == b"Encore"
        ));
        assert_eq!(bus.publish("list", "selection", b"Next".to_vec(), true), 1);
        assert!(bus.detach_connection(&node, live, "closed"));
        assert_eq!(bus.peers()[0].status, NodeStatus::Offline);
    }

    #[test]
    fn stale_socket_detach_does_not_clobber_reconnected_peer_status() {
        let mut bus = NodeBus::new();
        let node = node_name("synth-sequencer");
        let old_conn = bus.attach_connection(&node);
        let new_conn = bus.attach_connection(&node);
        assert_ne!(old_conn, new_conn);

        assert!(
            !bus.detach_connection(&node, old_conn, "old socket closed"),
            "closing stale socket must not mark reconnected node offline"
        );
        assert_eq!(
            bus.peers()
                .into_iter()
                .find(|p| p.name == node)
                .map(|p| p.status),
            Some(NodeStatus::Online)
        );
        assert!(bus.detach_connection(&node, new_conn, "socket closed"));
        assert_eq!(
            bus.peers()
                .into_iter()
                .find(|p| p.name == node)
                .map(|p| p.status),
            Some(NodeStatus::Offline)
        );
    }
}

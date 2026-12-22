//! The desk–worker control protocol. A worker is `gedk --workbench-worker <module>`;
//! it speaks this protocol on fd 3 and writes frames into the shared buffer on fd 4.
//!
//! Every message is a little-endian `u32` length of at most [`MAX_MESSAGE`] followed by a
//! serde_json body. The exchange is lockstep: the worker sends one unprompted
//! [`FromWorker::Loaded`] or [`FromWorker::LoadFailed`] at start, and after that answers each
//! [`ToWorker::Cook`] with exactly one [`FromWorker::Cooked`]. The desk shuts a worker down by
//! closing fd 3. Saved state travels as `f64::to_bits`, because serde_json writes NaN as
//! `null` and then cannot read it back as an `f64`.

use std::io::{self, Read, Write};

use gedk::host::{InputEvent, MAX_EDITS, MAX_STATE};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The first argument that turns the desk binary into a module worker.
pub const WORKER_FLAG: &str = "--workbench-worker";
/// The largest message body either side writes or accepts, in bytes.
pub const MAX_MESSAGE: usize = 1 << 20;
/// The size of the shared frame buffer: one 4096×4096 RGBA frame.
pub const FRAME_BYTES: usize = 4096 * 4096 * 4;
/// The worker's control socket.
pub const FD_CONTROL: i32 = 3;
/// The worker's shared frame buffer.
pub const FD_FRAME: i32 = 4;
/// The most key or text bytes one event carries; the ABI field holds 32 with a NUL.
pub const MAX_KEY_BYTES: usize = 31;
/// The most bytes an edit name may hold; the ABI requires names under 64 bytes.
pub const MAX_EDIT_NAME: usize = 63;

/// The `kind` values of [`WireEvent`], as `InputEvent::platform` reads them.
pub mod kind {
    /// Pointer moved to `x`, `y`.
    pub const MOVE: u32 = 0;
    /// Pointer button `code` (1 left, 2 right) changed to `pressed`.
    pub const BUTTON: u32 = 1;
    /// Key named `key` changed to `pressed`.
    pub const KEY: u32 = 2;
    /// Window focus changed to `pressed`.
    pub const FOCUS: u32 = 3;
    /// Scroll by `code as i32` whole lines.
    pub const SCROLL: u32 = 4;
    /// Text `key` was typed.
    pub const TEXT: u32 = 5;
    /// Pointer left the module.
    pub const EXIT: u32 = 6;
    /// Pointer entered the module.
    pub const ENTER: u32 = 7;
    pub const APPEARANCE: u32 = gedk::host::WORKBENCH_APPEARANCE;
}

/// The `modifiers` bits of [`WireEvent`], as gedk's `Modifiers` defines them.
pub mod mods {
    /// Shift.
    pub const SHIFT: u32 = 1;
    /// Control.
    pub const CTRL: u32 = 2;
    /// Alt.
    pub const ALT: u32 = 4;
    /// Super or Meta.
    pub const META: u32 = 8;
}

/// One input event in module-logical, top-left coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct WireEvent {
    /// One of the [`kind`] constants.
    pub kind: u32,
    /// Logical x in the module's frame.
    pub x: f32,
    /// Logical y in the module's frame.
    pub y: f32,
    /// Button number, or scroll lines as an `i32` stored in a `u32`.
    pub code: u32,
    /// Whether a button or key went down, or focus was gained.
    pub pressed: bool,
    /// A union of [`mods`] bits.
    pub modifiers: u32,
    /// An gedk key name for kind 2, or text for kind 5; at most 31 bytes.
    pub key: String,
}

impl WireEvent {
    /// Returns a kind-3 focus event.
    pub fn focus(focused: bool) -> Self {
        Self {
            kind: kind::FOCUS,
            pressed: focused,
            ..Self::default()
        }
    }

    /// Returns true when the event is one the ABI accepts: a known kind, finite coordinates,
    /// and a key of at most 31 bytes with no NUL.
    pub fn is_valid(&self) -> bool {
        self.kind <= kind::APPEARANCE
            && self.x.is_finite()
            && self.y.is_finite()
            && self.key.len() <= MAX_KEY_BYTES
            && !self.key.contains('\0')
    }

    /// Converts the event to the ABI struct. The key is cut to 31 bytes on a char boundary
    /// and NUL-terminated, so an over-long key never produces invalid UTF-8.
    pub fn to_abi(&self) -> InputEvent {
        let mut key = [0u8; 32];
        let text = truncate_to_boundary(&self.key, MAX_KEY_BYTES);
        key[..text.len()].copy_from_slice(text.as_bytes());
        InputEvent {
            kind: self.kind,
            x: self.x,
            y: self.y,
            code: self.code,
            pressed: self.pressed as u32,
            modifiers: self.modifiers,
            key,
        }
    }
}

/// Returns the longest prefix of `s` that is at most `max` bytes and ends on a char boundary.
pub fn truncate_to_boundary(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A module's saved state, tagged with the module name and state schema that produced it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct StateCarry {
    /// The module name from `gedk_module`.
    pub name: String,
    /// The module's `state_schema`; 0 means the module keeps no state.
    pub schema: u64,
    /// The saved values as `f64::to_bits`, so NaN and infinities survive JSON.
    pub bits: Vec<u64>,
}

impl StateCarry {
    /// Builds a carry from saved values, keeping every bit pattern.
    pub fn from_values(name: &str, schema: u64, v: &[f64]) -> Self {
        Self {
            name: name.to_owned(),
            schema,
            bits: v.iter().map(|x| x.to_bits()).collect(),
        }
    }

    /// Returns the saved values, bit for bit.
    pub fn values(&self) -> Vec<f64> {
        self.bits.iter().map(|b| f64::from_bits(*b)).collect()
    }

    /// Returns the number of saved values.
    pub fn len(&self) -> usize {
        self.bits.len()
    }

    /// Returns true when no values were saved.
    pub fn is_empty(&self) -> bool {
        self.bits.is_empty()
    }
}

/// Why saved state was not offered to a new build.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrySkip {
    /// The new build reports a different module name.
    NameChanged,
    /// The new build has `state_schema == 0`, so it keeps no state.
    NoSchema,
    /// The saved state came from a different schema.
    SchemaChanged { from: u64, to: u64 },
}

/// The one restore rule: same name, a non-zero schema, and equal schemas. `name` and `schema`
/// describe the build that would receive `c`.
pub fn carry_allowed(c: &StateCarry, name: &str, schema: u64) -> Result<(), CarrySkip> {
    if c.name != name {
        Err(CarrySkip::NameChanged)
    } else if schema == 0 {
        Err(CarrySkip::NoSchema)
    } else if c.schema != schema {
        Err(CarrySkip::SchemaChanged {
            from: c.schema,
            to: schema,
        })
    } else {
        Ok(())
    }
}

/// One cook: the desk's whole request for the next frame.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CookJob {
    /// A per-worker sequence number the reply must echo.
    pub seq: u64,
    /// Frame width in physical pixels, 1..=4096.
    pub width: u32,
    /// Frame height in physical pixels, 1..=4096.
    pub height: u32,
    /// Physical pixels per logical pixel, 0.25..=16.
    pub scale: f32,
    /// Inspect one logical point on the previously displayed frame, before dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspect: Option<(u64, f32, f32)>,
    /// The session's virtual clock in seconds.
    pub seconds: f64,
    /// Host channel values, in a stable order.
    pub channels: Vec<(String, f32)>,
    /// The `driven` string: names, `'\x1f'`, payload. Empty in v1.
    pub driven: String,
    /// Events delivered before the cook, in order.
    pub events: Vec<WireEvent>,
    /// The highest edit serial the desk has applied for this instance.
    pub edit_ack: u64,
    /// When set, the worker prepends a kind-3 focus event with this value.
    pub focus: Option<bool>,
    /// When set, the worker restores this state before cooking, if [`carry_allowed`].
    pub restore: Option<StateCarry>,
    /// The desk mirrors the module's accessibility tree: reply with it when it changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub a11y: bool,
}

/// A message from the desk to a worker. Shutdown is closing fd 3, not a message.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum ToWorker {
    /// Cook one frame.
    Cook(CookJob),
}

/// What a loaded module says about itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct ModuleInfo {
    /// Optional logical size from the sandbox's window options.
    #[serde(default)]
    pub app_size: Option<(u32, u32)>,
    /// The module name from `gedk_module`.
    pub name: String,
    /// The module version string.
    pub version: String,
    /// The panel's `state_schema`.
    pub schema: u64,
}

/// Timings and flags from one cook. The worker writes 0 for any non-finite timing.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct WireStats {
    /// `CookStats::preparation_ms`.
    pub preparation_ms: f64,
    /// `CookStats::render_readback_ms`.
    pub render_readback_ms: f64,
    /// Time the worker spent converting pixels into the shared buffer.
    pub convert_ms: f64,
    /// `CookStats::edit_serial`.
    pub edit_serial: u64,
    /// Whether the module rendered a new frame.
    pub redrawn: bool,
    /// Whether the module asks to be cooked again soon.
    pub wants_cook: bool,
}

/// One edit the module pushed and the desk has not acknowledged yet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WireEdit {
    /// The edit's serial; serials rise within one instance.
    pub serial: u64,
    /// The channel name, under 64 bytes.
    pub name: String,
    /// The new value, always finite.
    pub value: f64,
}

/// What happened to the state a cook asked the worker to restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub enum RestoreOutcome {
    /// The job carried no state.
    #[default]
    NotAsked,
    /// The module accepted the state.
    Applied,
    /// The worker did not offer the state, for this reason.
    Skipped(CarrySkip),
    /// The module's `restore` returned 0; the instance continues with fresh state.
    Rejected,
}

/// Bounded semantic information about one rendered control in module coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PanelHit {
    pub role: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub bounds: [f32; 4],
    pub ancestors: Vec<String>,
}

/// One node of a module's accessibility tree, in module coordinates. Keys are the
/// module's own and stay stable while its controls do.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct A11yNode {
    pub key: String,
    pub parent: Option<String>,
    pub role: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub value: Option<String>,
    pub bounds: [f32; 4],
    #[serde(default)]
    pub disabled: bool,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub clickable: bool,
}

/// The worker's answer to one [`CookJob`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CookReply {
    /// The job's `seq`, echoed.
    pub seq: u64,
    /// Whether the cook succeeded.
    pub ok: bool,
    /// The module's error text when `ok` is false.
    pub error: Option<String>,
    /// Whether the error was "panel panicked"; the instance is poisoned from then on.
    pub panicked: bool,
    /// Cook timings and flags.
    pub stats: WireStats,
    /// Present when a new frame of these dimensions is in the shared buffer as straight RGBA, top-down.
    pub frame: Option<(u32, u32)>,
    /// Request id and optional result. Missing extension or empty space yields no hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspected: Option<(u64, Option<PanelHit>)>,
    /// The module's accessibility tree as a JSON array of [`A11yNode`], when the job asked
    /// for it and the tree changed since this worker last sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y: Option<String>,
    /// Unacknowledged edits, in serial order.
    pub edits: Vec<WireEdit>,
    /// The state saved after this cook; `None` when the save failed or overflowed.
    pub state: Option<StateCarry>,
    /// What happened to `CookJob::restore`.
    pub restore: RestoreOutcome,
}

/// A message from a worker to the desk.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum FromWorker {
    /// The module loaded and passed every ABI check.
    Loaded(ModuleInfo),
    /// The module could not be loaded; the text is user-facing copy. The worker exits next.
    LoadFailed(String),
    /// The answer to the last cook.
    Cooked(CookReply),
}

/// Writes one length-prefixed message. A body over [`MAX_MESSAGE`] is refused with
/// `InvalidInput` and nothing is written.
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, m: &T) -> io::Result<()> {
    let body = serde_json::to_vec(m).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if body.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "message of {} bytes exceeds the {MAX_MESSAGE}-byte cap",
                body.len()
            ),
        ));
    }
    // One write, so a reader never sees a length without its body from a short write here.
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    w.write_all(&frame)?;
    w.flush()
}

/// Reads one length-prefixed message. End of stream before a length is `UnexpectedEof`; a
/// length over [`MAX_MESSAGE`] or a body that does not parse is `InvalidData`. It never panics.
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_MESSAGE {
        // Checked before allocating, so a hostile length cannot make the desk allocate 4 GiB.
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message length {n} exceeds the {MAX_MESSAGE}-byte cap"),
        ));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Checks a reply against the job it answers, the way the supervisor must: the `seq` echo,
/// a frame only on success and only at the job's dimensions within [`FRAME_BYTES`], at most
/// `MAX_EDITS` edits with names under 64 bytes and finite values, and at most `MAX_STATE`
/// state values. The error text names the first violation, in lowercase.
pub fn validate_reply(reply: &CookReply, job: &CookJob) -> Result<(), String> {
    if reply.seq != job.seq {
        return Err(format!(
            "reply seq {} does not match job seq {}",
            reply.seq, job.seq
        ));
    }
    if let Some((id, hit)) = &reply.inspected {
        let Some((expected, x, y)) = job.inspect else {
            return Err("unsolicited panel inspection".into());
        };
        if *id != expected {
            return Err("wrong panel inspection id".into());
        }
        if let Some(hit) = hit {
            let [l, t, w, h] = hit.bounds;
            if !hit.bounds.iter().all(|v| v.is_finite())
                || !(w > 0. && h > 0. && l <= x && x <= l + w && t <= y && y <= t + h)
                || hit.ancestors.len() > 8
                || hit.role.len() > 64
                || hit
                    .name
                    .iter()
                    .chain(&hit.description)
                    .chain(&hit.ancestors)
                    .any(|s| s.len() > 1024)
            {
                return Err("invalid panel hit".into());
            }
        }
    }
    if let Some((w, h)) = reply.frame {
        if !reply.ok {
            return Err("frame reported on a failed cook".into());
        }
        if (w, h) != (job.width, job.height) {
            return Err(format!(
                "frame {w}x{h} does not match job {}x{}",
                job.width, job.height
            ));
        }
        if (w as usize) * (h as usize) * 4 > FRAME_BYTES {
            return Err(format!("frame {w}x{h} exceeds the frame buffer"));
        }
    }
    if reply.edits.len() > MAX_EDITS {
        return Err(format!(
            "{} edits exceed the cap of {MAX_EDITS}",
            reply.edits.len()
        ));
    }
    for e in &reply.edits {
        if e.name.len() > MAX_EDIT_NAME {
            return Err(format!("edit name of {} bytes is too long", e.name.len()));
        }
        if !e.value.is_finite() {
            return Err(format!("edit {} has a non-finite value", e.serial));
        }
    }
    if let Some(state) = &reply.state {
        if state.len() > MAX_STATE {
            return Err(format!(
                "{} state values exceed the cap of {MAX_STATE}",
                state.len()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn round_trip<T: Serialize + DeserializeOwned>(m: &T) -> T {
        let mut buf = Vec::new();
        write_msg(&mut buf, m).unwrap();
        read_msg(&mut Cursor::new(buf)).unwrap()
    }

    fn sample_job() -> CookJob {
        CookJob {
            seq: 7,
            width: 640,
            height: 360,
            scale: 2.0,
            seconds: 1.5,
            inspect: Some((42, 10.5, 4.0)),
            channels: vec![("count".into(), 3.0)],
            driven: String::new(),
            events: vec![WireEvent {
                kind: kind::BUTTON,
                x: 10.5,
                y: 4.0,
                code: 1,
                pressed: true,
                ..Default::default()
            }],
            edit_ack: 2,
            focus: Some(true),
            restore: Some(StateCarry::from_values("counter", 1, &[1.0, 2.0])),
            a11y: true,
        }
    }

    #[test]
    fn to_worker_round_trips() {
        let m = ToWorker::Cook(sample_job());
        assert_eq!(round_trip(&m), m);
    }

    #[test]
    fn from_worker_round_trips() {
        let reply = CookReply {
            seq: 7,
            ok: true,
            frame: Some((640, 360)),
            inspected: Some((42, None)),
            edits: vec![WireEdit {
                serial: 3,
                name: "count".into(),
                value: 4.0,
            }],
            state: Some(StateCarry::from_values("counter", 1, &[4.0])),
            restore: RestoreOutcome::Skipped(CarrySkip::SchemaChanged { from: 1, to: 2 }),
            stats: WireStats {
                preparation_ms: 1.25,
                wants_cook: true,
                ..Default::default()
            },
            ..Default::default()
        };
        for m in [
            FromWorker::Loaded(ModuleInfo {
                app_size: None,
                name: "counter".into(),
                version: "0.1.0".into(),
                schema: 1,
            }),
            FromWorker::LoadFailed("This library has no gedk_module export.".into()),
            FromWorker::Cooked(reply),
        ] {
            assert_eq!(round_trip(&m), m);
        }
    }

    #[test]
    fn nan_state_survives_the_wire() {
        let values = [f64::NAN, f64::INFINITY, -0.0, f64::NEG_INFINITY, 1.0];
        let carry = StateCarry::from_values("m", 1, &values);
        let back = round_trip(&carry).values();
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&back), bits(&values));
    }

    #[test]
    fn carry_rule() {
        let c = StateCarry::from_values("counter", 1, &[1.0]);
        assert_eq!(carry_allowed(&c, "counter", 1), Ok(()));
        assert_eq!(carry_allowed(&c, "meter", 1), Err(CarrySkip::NameChanged));
        assert_eq!(carry_allowed(&c, "counter", 0), Err(CarrySkip::NoSchema));
        assert_eq!(
            carry_allowed(&c, "counter", 2),
            Err(CarrySkip::SchemaChanged { from: 1, to: 2 })
        );
        let zero = StateCarry::from_values("counter", 0, &[]);
        assert_eq!(carry_allowed(&zero, "counter", 0), Err(CarrySkip::NoSchema));
    }

    #[test]
    fn oversized_write_is_refused_and_writes_nothing() {
        let big = "x".repeat(MAX_MESSAGE);
        let mut buf = Vec::new();
        let err = write_msg(&mut buf, &FromWorker::LoadFailed(big)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(buf.is_empty());
    }

    #[test]
    fn oversized_length_is_refused() {
        let mut buf = ((MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        let err = read_msg::<_, ToWorker>(&mut Cursor::new(buf)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn eof_and_truncation_are_errors() {
        let err = read_msg::<_, ToWorker>(&mut Cursor::new(Vec::new())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let mut buf = Vec::new();
        write_msg(&mut buf, &ToWorker::Cook(sample_job())).unwrap();
        buf.truncate(buf.len() - 1);
        assert!(read_msg::<_, ToWorker>(&mut Cursor::new(buf)).is_err());
    }

    #[test]
    fn random_bytes_fail_without_panicking() {
        // xorshift64, so the test needs no new dependency and is reproducible.
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for _ in 0..2000 {
            let len = (next() % 64) as usize;
            let mut buf: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            // Half the cases get a plausible length prefix so the JSON parser sees garbage too.
            if next() % 2 == 0 && len >= 4 {
                buf[..4].copy_from_slice(&((len - 4) as u32).to_le_bytes());
            }
            let _ = read_msg::<_, FromWorker>(&mut Cursor::new(&buf));
            let _ = read_msg::<_, ToWorker>(&mut Cursor::new(&buf));
        }
    }

    #[test]
    fn to_abi_copies_fields_and_cuts_keys_on_char_boundaries() {
        let e = WireEvent {
            kind: kind::KEY,
            x: 1.0,
            y: 2.0,
            code: 0,
            pressed: true,
            modifiers: mods::CTRL | mods::SHIFT,
            key: "a".into(),
        };
        let abi = e.to_abi();
        assert_eq!((abi.kind, abi.pressed, abi.modifiers), (2, 1, 3));
        assert_eq!(&abi.key[..2], b"a\0");

        // 15 two-byte chars is 30 bytes; a 16th would straddle the 31-byte limit.
        let long = "é".repeat(16);
        let abi = WireEvent {
            kind: kind::TEXT,
            key: long,
            ..Default::default()
        }
        .to_abi();
        let end = abi.key.iter().position(|b| *b == 0).unwrap();
        assert_eq!(end, 30);
        assert!(std::str::from_utf8(&abi.key[..end]).is_ok());
        assert_eq!(abi.key[31], 0);
    }

    #[test]
    fn event_validity() {
        assert!(WireEvent::focus(true).is_valid());
        assert!(!WireEvent {
            kind: kind::APPEARANCE + 1,
            ..Default::default()
        }
        .is_valid());
        assert!(!WireEvent {
            x: f32::NAN,
            ..Default::default()
        }
        .is_valid());
        assert!(!WireEvent {
            key: "x".repeat(32),
            ..Default::default()
        }
        .is_valid());
    }

    #[test]
    fn reply_validation() {
        let job = sample_job();
        let ok = CookReply {
            seq: 7,
            ok: true,
            frame: Some((640, 360)),
            ..Default::default()
        };
        assert!(validate_reply(&ok, &job).is_ok());
        assert!(validate_reply(
            &CookReply {
                seq: 8,
                ..ok.clone()
            },
            &job
        )
        .is_err());
        assert!(validate_reply(
            &CookReply {
                frame: Some((640, 361)),
                ..ok.clone()
            },
            &job
        )
        .is_err());
        assert!(validate_reply(
            &CookReply {
                ok: false,
                ..ok.clone()
            },
            &job
        )
        .is_err());
        let bad_edit = WireEdit {
            serial: 1,
            name: "n".repeat(64),
            value: 1.0,
        };
        assert!(validate_reply(
            &CookReply {
                edits: vec![bad_edit],
                ..ok.clone()
            },
            &job
        )
        .is_err());
        let nan_edit = WireEdit {
            serial: 1,
            name: "n".into(),
            value: f64::NAN,
        };
        assert!(validate_reply(
            &CookReply {
                edits: vec![nan_edit],
                ..ok.clone()
            },
            &job
        )
        .is_err());
        let big = StateCarry::from_values("m", 1, &vec![0.0; MAX_STATE + 1]);
        assert!(validate_reply(
            &CookReply {
                state: Some(big),
                ..ok.clone()
            },
            &job
        )
        .is_err());
        let nan_state = StateCarry::from_values("m", 1, &[f64::NAN]);
        assert!(validate_reply(
            &CookReply {
                state: Some(nan_state),
                ..ok
            },
            &job
        )
        .is_ok());
    }
}

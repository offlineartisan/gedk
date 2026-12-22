//! Migration-only oracle support. Parents never initialize PlatformApp.
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gedk_platform::testing::{
    Implementation, SeamImplementations, default_seam_implementations,
};
use gedk_platform::{Backend, FontId, GlyphFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const SCHEMA: u32 = 2;
/// SHA-256 of the final `EXTRACTION_MANIFEST.toml` captured before C++ teardown,
/// preserved so frozen C++ oracle bundles validate cleanly after removal.
const FROZEN_EXTRACTION_MANIFEST_SHA256: &str =
    "72892724ece03449c0c96f286dd886aa7835dc828477d5e1fa28fedefc9ddb76";
static NEXT: AtomicUsize = AtomicUsize::new(0);
pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    text: ImplementationName,
    display: ImplementationName,
    backend: String,
    accessibility: Option<ImplementationName>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ImplementationName {
    Cpp,
    Rust,
}

impl From<Implementation> for ImplementationName {
    fn from(value: Implementation) -> Self {
        match value {
            Implementation::Cpp => Self::Cpp,
            Implementation::Rust => Self::Rust,
        }
    }
}

impl From<SeamImplementations> for Identity {
    fn from(value: SeamImplementations) -> Self {
        Self {
            text: value.text.into(),
            display: value.display.1.into(),
            backend: format!("{:?}", value.display.0),
            accessibility: value.accessibility.map(Into::into),
        }
    }
}

/// The expected live configuration, independent of process-global PlatformApp state.
/// Unsupported implementation requests fail while planning, never silently fall back.
#[derive(Debug, Clone)]
pub struct Plan {
    expected: Identity,
    selection: String,
}
impl Plan {
    pub fn new(expected: SeamImplementations) -> Result<Self> {
        let identity = Identity::from(expected);
        if expected.display.0 == Backend::Auto {
            return Err("NOT_COMPARABLE: plan must name the expected resolved backend".into());
        }
        if expected.accessibility.is_some() && !cfg!(feature = "accessibility") {
            return Err("NOT_COMPARABLE: accessibility is disabled at compile time".into());
        }
        if expected.text == Implementation::Cpp
            || expected.display.1 == Implementation::Cpp
            || expected.accessibility == Some(Implementation::Cpp)
        {
            return Err("NOT_COMPARABLE: C++ implementation has been retired".into());
        }
        fn name(implementation: Implementation) -> &'static str {
            match implementation {
                Implementation::Cpp => "cpp",
                Implementation::Rust => "rust",
            }
        }
        let mut entries = vec![
            format!("text={}", name(expected.text)),
            format!(
                "a11y={}",
                name(expected.accessibility.unwrap_or(Implementation::Rust))
            ),
        ];
        for (key, backend) in [
            ("headless", Backend::Headless),
            ("wayland", Backend::Wayland),
            ("x11", Backend::X11),
            ("windows", Backend::Windows),
            ("macos", Backend::MacOS),
        ] {
            let implementation = if backend == expected.display.0 {
                expected.display.1
            } else {
                default_seam_implementations(backend, false).display.1
            };
            entries.push(format!("{key}={}", name(implementation)));
        }
        Ok(Self {
            expected: identity,
            selection: entries.join(","),
        })
    }

    pub fn identity(&self) -> Identity {
        self.expected.clone()
    }
}

pub fn headless_identity() -> Identity {
    default_seam_implementations(Backend::Headless, false).into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum Channel {
    Exact,
    Geometry,
    Bounds,
    EventPosition,
    TextRaster,
    Frame,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub id: String,
    pub channel: Channel,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub id: String,
    file: String,
    sha256: String,
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bitmap {
    pub channel: Channel,
    pub width: u32,
    pub height: u32,
    pub components: u8,
    asset: Asset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    schema: u32,
    extraction_manifest_sha256: String,
    target: String,
    scenario: String,
    pub implementation: Identity,
    pub boundary: String,
    pub records: Vec<Record>,
    pub fonts: Vec<Asset>,
    pub bitmaps: Vec<Bitmap>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Asset {
    fn new(id: String, file: String, bytes: Vec<u8>) -> Self {
        Self {
            id,
            file,
            sha256: digest(&bytes),
            bytes,
        }
    }

    fn path(&self, dir: &Path) -> Result<PathBuf> {
        // Bundles are portable, and imports cannot read outside their directory.
        if self.file.is_empty()
            || !self
                .file
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
            || self.file == "."
            || self.file == ".."
        {
            return Err("invalid sidecar filename".into());
        }
        Ok(dir.join(&self.file))
    }
}

impl Capture {
    pub fn new(scenario: &str, implementation: Identity, boundary: &str) -> Self {
        Self {
            schema: SCHEMA,
            extraction_manifest_sha256: FROZEN_EXTRACTION_MANIFEST_SHA256.into(),
            target: format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
            scenario: scenario.into(),
            implementation,
            boundary: boundary.into(),
            records: vec![],
            fonts: vec![],
            bitmaps: vec![],
        }
    }

    pub fn record(&mut self, id: impl Into<String>, channel: Channel, value: Value) {
        self.records.push(Record {
            id: id.into(),
            channel,
            value,
        });
    }

    pub fn bitmap(&mut self, id: String, bitmap: gedk_platform::GlyphBitmap) {
        let components = match bitmap.format {
            GlyphFormat::A8 => 1,
            GlyphFormat::Rgba8 => 4,
        };
        self.record(
            format!("{id}/offset"),
            Channel::Geometry,
            serde_json::json!([bitmap.offset_x, bitmap.offset_y]),
        );
        let file = format!("bitmap-{}.bin", self.bitmaps.len());
        self.bitmaps.push(Bitmap {
            channel: Channel::TextRaster,
            width: bitmap.width,
            height: bitmap.height,
            components,
            asset: Asset::new(id, file, bitmap.pixels),
        });
    }

    fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA
            || self.scenario.trim().is_empty()
            || self.boundary.trim().is_empty()
            || self.target.trim().is_empty()
            || self.implementation.backend.trim().is_empty()
            || self.extraction_manifest_sha256.len() != 64
            || !self
                .extraction_manifest_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
            || self.records.is_empty()
        {
            return Err("invalid schema, metadata, boundary or empty capture".into());
        }
        fn numeric(value: &Value) -> bool {
            match value {
                Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
                Value::Array(values) => !values.is_empty() && values.iter().all(numeric),
                Value::Object(values) => !values.is_empty() && values.values().all(numeric),
                _ => false,
            }
        }
        let mut ids = HashSet::new();
        for record in &self.records {
            if matches!(record.channel, Channel::TextRaster | Channel::Frame) {
                return Err("raster channels require bitmap observations".into());
            }
            if matches!(
                record.channel,
                Channel::Geometry | Channel::Bounds | Channel::EventPosition
            ) && !numeric(&record.value)
            {
                return Err(format!(
                    "numeric observation {} must contain finite coordinates: {}",
                    record.id, record.value
                ));
            }
            if record.id.is_empty() || !ids.insert(&record.id) || record.value.is_null() {
                return Err("duplicate/empty record id or null observation".into());
            }
        }
        let mut files = HashSet::new();
        let mut assets = HashSet::new();
        for asset in self
            .fonts
            .iter()
            .chain(self.bitmaps.iter().map(|b| &b.asset))
        {
            asset.path(Path::new("."))?;
            if asset.id.trim().is_empty()
                || !files.insert(&asset.file)
                || !assets.insert(&asset.id)
                || digest(&asset.bytes) != asset.sha256
            {
                return Err("duplicate sidecar or corrupt asset digest".into());
            }
        }
        for font in &self.fonts {
            if font
                .id
                .strip_prefix(&format!("sha256:{}:face:", font.sha256))
                .and_then(|face| face.parse::<u32>().ok())
                .is_none()
            {
                return Err("font identity does not name its bytes".into());
            }
        }
        for bitmap in &self.bitmaps {
            let size = u64::from(bitmap.width)
                .checked_mul(u64::from(bitmap.height))
                .and_then(|size| size.checked_mul(u64::from(bitmap.components)));
            if !matches!(bitmap.components, 1 | 4)
                || bitmap.width == 0
                || bitmap.height == 0
                || size != Some(bitmap.asset.bytes.len() as u64)
                || !matches!(bitmap.channel, Channel::TextRaster | Channel::Frame)
            {
                return Err("invalid bitmap layout/channel".into());
            }
        }
        Ok(())
    }

    pub fn write(&self, dir: &Path) -> Result<()> {
        self.validate()?;
        fs::create_dir_all(dir).map_err(err)?;
        if dir.join("capture.json").exists() {
            return Err("capture already published".into());
        }
        for asset in self
            .fonts
            .iter()
            .chain(self.bitmaps.iter().map(|b| &b.asset))
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(asset.path(dir)?)
                .map_err(err)?;
            file.write_all(&asset.bytes).map_err(err)?;
        }
        // Publication is the final operation: a partial child can never look successful.
        let tmp = dir.join("capture.json.tmp");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(err)?;
        let mut file = file;
        file.write_all(&serde_json::to_vec_pretty(self).map_err(err)?)
            .map_err(err)?;
        drop(file);
        fs::rename(tmp, dir.join("capture.json")).map_err(err)
    }

    pub fn read(dir: &Path) -> Result<Self> {
        let bytes = fs::read(dir.join("capture.json"))
            .map_err(|e| format!("MISSING_OR_INVALID_CAPTURE: {e}"))?;
        let mut capture: Self = serde_json::from_slice(&bytes).map_err(err)?;
        for asset in capture
            .fonts
            .iter_mut()
            .chain(capture.bitmaps.iter_mut().map(|b| &mut b.asset))
        {
            asset.bytes = fs::read(asset.path(dir)?).map_err(err)?;
        }
        capture.validate()?;
        Ok(capture)
    }
}

/// Assign opaque handles their creation-order identity, never their first event order.
pub struct StructuralIds<K> {
    namespace: &'static str,
    ids: HashMap<K, String>,
}
impl<K: Eq + std::hash::Hash> StructuralIds<K> {
    pub fn new(namespace: &'static str) -> Self {
        Self {
            namespace,
            ids: HashMap::new(),
        }
    }
    pub fn register(&mut self, handle: K) -> Result<String> {
        if self.ids.contains_key(&handle) {
            return Err("handle registered twice".into());
        }
        let id = format!("{}/{}", self.namespace, self.ids.len());
        self.ids.insert(handle, id.clone());
        Ok(id)
    }
    pub fn identity(&self, handle: &K) -> Result<&str> {
        self.ids
            .get(handle)
            .map(String::as_str)
            .ok_or_else(|| "unregistered structural handle".into())
    }
}

/// Caller traverses actual child relationships, counting only siblings with this role.
/// TreeUpdate node-array order is deliberately absent from this identity.
pub fn node_path(parent: &str, role: &str, same_role_index: usize) -> String {
    let role = role.replace('~', "~0").replace('/', "~1");
    format!("{parent}/{role}#{same_role_index}")
}

pub struct Fonts(HashMap<FontId, String>);
impl Fonts {
    pub fn new() -> Self {
        Self(HashMap::new())
    }
    pub fn register(
        &mut self,
        capture: &mut Capture,
        id: FontId,
        bytes: Vec<u8>,
        face: u32,
    ) -> String {
        let identity = format!("sha256:{}:face:{face}", digest(&bytes));
        if !capture.fonts.iter().any(|a| a.id == identity) {
            capture.fonts.push(Asset::new(
                identity.clone(),
                format!("font-{}.bin", capture.fonts.len()),
                bytes,
            ));
        }
        self.0.insert(id, identity.clone());
        identity
    }
    pub fn identity(&self, id: FontId) -> Result<&str> {
        self.0
            .get(&id)
            .map(String::as_str)
            .ok_or_else(|| "unknown FontId in capture".into())
    }
}

#[derive(Debug, Clone)]
pub struct Tolerances {
    pub geometry: f64,
    pub bounds: f64,
    pub event_position: f64,
    pub text_soft: u8,
    pub text_budget: f64,
    pub text_hard: u8,
    pub frame_delta: u8,
    pub reason: Option<String>,
}
impl Default for Tolerances {
    fn default() -> Self {
        Self {
            geometry: 1.0 / 64.0,
            bounds: 0.5,
            event_position: 0.0,
            text_soft: 8,
            text_budget: 0.02,
            text_hard: 64,
            frame_delta: 1,
            reason: None,
        }
    }
}
impl Tolerances {
    pub fn validate(&self) -> Result<()> {
        let base = Self::default();
        if !self.geometry.is_finite()
            || !self.bounds.is_finite()
            || !self.event_position.is_finite()
            || !self.text_budget.is_finite()
            || self.geometry < base.geometry
            || self.bounds < base.bounds
            || self.event_position < base.event_position
            || self.text_soft < base.text_soft
            || self.text_budget < base.text_budget
            || self.text_budget > 1.0
            || self.text_hard < base.text_hard
            || self.text_hard < self.text_soft
            || self.frame_delta < base.frame_delta
        {
            return Err("invalid or tightened tolerances".into());
        }
        let changed = self.geometry != base.geometry
            || self.bounds != base.bounds
            || self.event_position != base.event_position
            || self.text_soft != base.text_soft
            || self.text_budget != base.text_budget
            || self.text_hard != base.text_hard
            || self.frame_delta != base.frame_delta;
        if changed && self.reason.as_ref().is_none_or(|s| s.trim().is_empty()) {
            return Err("tolerance override requires a reason".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diff {
    pub channel: Channel,
    pub id: String,
    pub oracle: Value,
    pub candidate: Value,
}

fn close(a: &Value, b: &Value, epsilon: f64) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) if epsilon > 0.0 => {
            (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() <= epsilon
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| close(a, b, epsilon))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, a)| b.get(k).is_some_and(|b| close(a, b, epsilon)))
        }
        _ => a == b,
    }
}

pub fn compare(a: &Capture, b: &Capture, tolerance: &Tolerances) -> Result<Vec<Diff>> {
    tolerance.validate()?;
    a.validate()?;
    b.validate()?;
    let mut diffs = vec![];
    let mut add = |channel, id: String, oracle, candidate| {
        diffs.push(Diff {
            channel,
            id,
            oracle,
            candidate,
        })
    };
    if a.scenario != b.scenario || a.boundary != b.boundary {
        add(
            Channel::Exact,
            "capture-contract".into(),
            serde_json::json!([a.scenario, a.boundary]),
            serde_json::json!([b.scenario, b.boundary]),
        );
    }
    let fonts = |c: &Capture| c.fonts.iter().map(|f| f.id.clone()).collect::<Vec<_>>();
    if !a.fonts.is_empty() && !b.fonts.is_empty() && fonts(a) != fonts(b) {
        add(
            Channel::Exact,
            "font-manifest".into(),
            serde_json::json!(fonts(a)),
            serde_json::json!(fonts(b)),
        );
    }
    if a.records.len() != b.records.len() {
        add(
            Channel::Exact,
            "record-count".into(),
            a.records.len().into(),
            b.records.len().into(),
        );
    }
    // Ordered records flatten events across pump batches; duplicates and swaps remain visible.
    for (index, (a, b)) in a.records.iter().zip(&b.records).enumerate() {
        if a.id != b.id || a.channel != b.channel {
            add(
                Channel::Exact,
                format!("record-order/{index}"),
                serde_json::json!([a.id, a.channel]),
                serde_json::json!([b.id, b.channel]),
            );
            continue;
        }
        let epsilon = match a.channel {
            Channel::Geometry => tolerance.geometry,
            Channel::Bounds => tolerance.bounds,
            Channel::EventPosition => tolerance.event_position,
            _ => 0.0,
        };
        if !close(&a.value, &b.value, epsilon) {
            add(a.channel, a.id.clone(), a.value.clone(), b.value.clone());
        }
    }
    if a.bitmaps.len() != b.bitmaps.len() {
        add(
            Channel::Exact,
            "bitmap-count".into(),
            a.bitmaps.len().into(),
            b.bitmaps.len().into(),
        );
    }
    for (a, b) in a.bitmaps.iter().zip(&b.bitmaps) {
        if (
            a.asset.id.as_str(),
            a.channel,
            a.width,
            a.height,
            a.components,
        ) != (
            b.asset.id.as_str(),
            b.channel,
            b.width,
            b.height,
            b.components,
        ) {
            add(
                Channel::Exact,
                format!("bitmap-layout/{}", a.asset.id),
                serde_json::json!([a.asset.id, a.channel, a.width, a.height, a.components]),
                serde_json::json!([b.asset.id, b.channel, b.width, b.height, b.components]),
            );
            continue;
        }
        let mut inked = 0usize;
        let mut maximum = 0u8;
        for (a, b) in a
            .asset
            .bytes
            .chunks(a.components as usize)
            .zip(b.asset.bytes.chunks(b.components as usize))
        {
            // Alpha defines ink coverage for RGBA; transparent RGB cannot inflate the budget.
            inked += usize::from(a[a.len() - 1] != 0);
            let delta = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            maximum = maximum.max(delta);
        }
        // Count pixels over the channel's soft limit, rather than individual components.
        let soft = if a.channel == Channel::Frame {
            tolerance.frame_delta
        } else {
            tolerance.text_soft
        };
        let above = a
            .asset
            .bytes
            .chunks(a.components as usize)
            .zip(b.asset.bytes.chunks(b.components as usize))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > soft))
            .count();
        let bad = if a.channel == Channel::Frame {
            above > 0
        } else {
            maximum > tolerance.text_hard || above as f64 > inked as f64 * tolerance.text_budget
        };
        if bad {
            add(
                a.channel,
                a.asset.id.clone(),
                serde_json::json!(a.asset.sha256),
                serde_json::json!(b.asset.sha256),
            );
        }
    }
    Ok(diffs)
}

#[derive(Clone)]
pub struct ExpectedDivergence {
    pub id: &'static str,
    pub channel: Channel,
    pub record_id: &'static str,
    pub reason: &'static str,
    pub ticket: &'static str,
}

pub fn verdict(diffs: &[Diff], expected: &[ExpectedDivergence]) -> Result<&'static str> {
    let mut ids = HashSet::new();
    let mut matchers = HashSet::new();
    for entry in expected {
        if entry.id.trim().is_empty()
            || entry.record_id.trim().is_empty()
            || entry.reason.trim().is_empty()
            || entry.ticket.trim().is_empty()
            || !ids.insert(entry.id)
            || !matchers.insert((entry.channel, entry.record_id))
        {
            return Err("invalid or duplicate expected divergence matcher".into());
        }
    }
    let matches = |entry: &ExpectedDivergence, diff: &Diff| {
        entry.channel == diff.channel && entry.record_id == diff.id
    };
    for entry in expected {
        if !diffs.iter().any(|diff| matches(entry, diff)) {
            return Err(format!("XPASS: {} ({})", entry.id, entry.ticket));
        }
    }
    if diffs
        .iter()
        .any(|diff| !expected.iter().any(|entry| matches(entry, diff)))
    {
        return Err(format!("DIVERGED: {diffs:#?}"));
    }
    Ok(if diffs.is_empty() { "PASS" } else { "XFAIL" })
}

pub fn evaluate(
    oracle: &Capture,
    candidate: &Capture,
    tolerance: &Tolerances,
    expected: &[ExpectedDivergence],
    force_selfcheck: bool,
    rerun: impl FnOnce() -> Result<Capture>,
) -> Result<&'static str> {
    eprintln!("effective tolerances: {tolerance:?}");
    let diffs = compare(oracle, candidate, tolerance)?;
    if force_selfcheck || !diffs.is_empty() {
        let repeated = rerun()?;
        let unstable = compare(oracle, &repeated, tolerance)?;
        if !unstable.is_empty() {
            return Err(format!("ORACLE_UNSTABLE: {unstable:#?}"));
        }
    }
    verdict(&diffs, expected)
}

pub fn is_child(test: &str) -> bool {
    std::env::var("OKIT_PARITY_ROLE").as_deref() == Ok(test)
}
pub fn child_dir() -> PathBuf {
    std::env::var_os("OKIT_PARITY_DIR")
        .expect("child capture directory")
        .into()
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub struct Session {
    pub dir: PathBuf,
    next: usize,
    passed: bool,
}
impl Session {
    pub fn new(name: &str) -> Self {
        assert!(name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("parity")
            .join(name);
        fs::create_dir_all(&root).expect("create parity root");
        let dir = loop {
            let dir = root.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create session: {e}"),
            }
        };
        Self {
            dir,
            next: 0,
            passed: false,
        }
    }

    pub fn run(&mut self, test: &str, plan: &Plan, timeout: Duration) -> Result<Capture> {
        self.run_process(test, &plan.selection, &plan.expected, None, timeout)
    }

    /// Only adversarial tests inject faults; normal children remove inherited fault state.
    pub fn probe_fault(
        &mut self,
        test: &str,
        plan: &Plan,
        fault: &str,
        timeout: Duration,
    ) -> Result<Capture> {
        self.run_process(test, &plan.selection, &plan.expected, Some(fault), timeout)
    }

    /// Exercise production rejection in a fresh child, bypassing only parent plan validation.
    pub fn probe_rejected_selection(
        &mut self,
        test: &str,
        plan: &Plan,
        selection: &str,
        fault: &str,
    ) -> String {
        assert_ne!(selection, plan.selection);
        let dir = self.dir.join(format!("run-{}", self.next));
        let error = self
            .run_process(
                test,
                selection,
                &plan.expected,
                Some(fault),
                Duration::from_secs(60),
            )
            .expect_err("invalid implementation selection must never capture successfully");
        // A panic alone is not proof of the expected typed pre-bootstrap rejection.
        let evidence: Value = serde_json::from_slice(
            &fs::read(dir.join("rejection.json"))
                .expect("child must prove typed rejection before failing"),
        )
        .expect("rejection evidence");
        assert_eq!(
            evidence,
            serde_json::json!({"selection":selection,"error":"InvalidArgument"})
        );
        error
    }

    fn run_process(
        &mut self,
        test: &str,
        selection: &str,
        expected: &Identity,
        fault: Option<&str>,
        timeout: Duration,
    ) -> Result<Capture> {
        let dir = self.dir.join(format!("run-{}", self.next));
        self.next += 1;
        fs::create_dir(&dir).map_err(err)?;
        let run = || -> Result<Capture> {
            let stdout = File::create(dir.join("stdout.log")).map_err(err)?;
            let stderr = File::create(dir.join("stderr.log")).map_err(err)?;
            let mut command = Command::new(std::env::current_exe().map_err(err)?);
            command
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env("OKIT_PARITY_ROLE", test)
                .env("OKIT_PARITY_DIR", &dir)
                .env("GEDK_IMPL", selection)
                .env_remove("OKIT_PARITY_FAULT")
                .env_remove("OKIT_PARITY_EXPORT")
                .env_remove("OKIT_PARITY_REPLAY")
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr));
            let fontconfig = self.dir.join("fonts.conf");
            if fontconfig.is_file() {
                command.env("FONTCONFIG_FILE", fontconfig);
            }
            if let Some(fault) = fault {
                command.env("OKIT_PARITY_FAULT", fault);
            }
            let mut child = command.spawn().map_err(err)?;
            let start = Instant::now();
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if start.elapsed() < timeout => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Ok(None) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("CHILD_TIMEOUT (killed and reaped)".into());
                    }
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(err(e));
                    }
                }
            };
            if !status.success() {
                return Err(format!("CHILD_CRASHED: {status}"));
            }
            let capture = Capture::read(&dir)?;
            if capture.scenario != test || capture.implementation != *expected {
                return Err("WRONG_IMPLEMENTATION_OR_SCENARIO".into());
            }
            Ok(capture)
        };
        run().map_err(|error| format!("{error}; diagnostics: {}", dir.display()))
    }

    pub fn finish(mut self) {
        fs::remove_dir_all(&self.dir).expect("remove successful parity session");
        self.passed = true;
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if !self.passed {
            eprintln!("parity diagnostics retained: {}", self.dir.display());
        }
    }
}

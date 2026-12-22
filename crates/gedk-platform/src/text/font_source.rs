//! Font discovery and matching without native font parsing or Fontconfig linkage.
use std::cell::RefCell;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "android"))]
use std::collections::HashSet;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[path = "font_cache.rs"]
mod cache;
use skrifa::{FontRef, MetadataProvider, attribute::Style, raw::types::NameId};

type Aliases = Vec<(String, Vec<String>)>;

pub(super) struct Face {
    pub path: PathBuf,
    pub index: u32,
    pub families: Vec<String>,
    weight: i32,
    stretch: i32,
    italic: bool,
    // Sorted inclusive codepoint ranges keep cached coverage compact.
    coverage: Vec<(u32, u32)>,
}
impl Face {
    pub fn covers(&self, c: char) -> bool {
        let cp = c as u32;
        let i = self.coverage.partition_point(|&(_, end)| end < cp);
        self.coverage.get(i).is_some_and(|&(start, _)| start <= cp)
    }

    fn covers_basic_latin(&self) -> bool {
        self.covers('A') && self.covers('a') && self.covers('0')
    }

    fn is_non_text_fallback(&self) -> bool {
        self.families.iter().any(|fam| {
            let lower = fam.to_lowercase();
            lower.contains("braille")
                || lower.contains("emoji")
                || lower.contains("symbol")
                || lower.contains("ornament")
                || lower.contains("dingbat")
                || lower.contains("wingding")
                || lower.contains("webding")
                || lower.contains("lastresort")
        })
    }
}

fn push_unique_lower(prefs: &mut Vec<String>, names: &[&str]) {
    for name in names {
        if !prefs.iter().any(|p| p == name) {
            prefs.push((*name).to_owned());
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "android"
))]
fn looks_monospace(family_lower: &str) -> bool {
    family_lower.contains("mono")
        || family_lower.contains("code")
        || family_lower.contains("consol")
        || family_lower.contains("courier")
        || family_lower.contains("fixed")
        || family_lower.contains("terminal")
}

fn expand_generic_preferences(prefs: &mut Vec<String>, family_lower: &str) {
    let has = |prefs: &[String], name: &str| prefs.iter().any(|p| p == name);

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        if matches!(
            family_lower,
            "system-ui"
                | "-apple-system"
                | "blinkmacsystemfont"
                | "ui-sans-serif"
                | "sf pro"
                | "sf pro text"
                | "sf pro display"
        ) {
            push_unique_lower(
                prefs,
                &[
                    ".sf ui",
                    ".sf ui text",
                    ".sf ns",
                    "helvetica neue",
                    "helvetica",
                    "arial",
                    "lucida grande",
                ],
            );
        }
        if has(prefs, "sans-serif") {
            push_unique_lower(
                prefs,
                &[
                    "helvetica neue",
                    "helvetica",
                    ".sf ui",
                    "arial",
                    "lucida grande",
                    ".sf ns",
                    "liberation sans",
                    "noto sans",
                    "dejavu sans",
                ],
            );
        }
        if has(prefs, "serif") || matches!(family_lower, "ui-serif" | "new york") {
            push_unique_lower(
                prefs,
                &[
                    "times new roman",
                    "georgia",
                    "times",
                    "palatino",
                    ".new york",
                    "noto serif",
                    "dejavu serif",
                ],
            );
        }
        if matches!(family_lower, "sf mono" | ".sf ns mono" | ".sf ui mono") {
            push_unique_lower(
                prefs,
                &[
                    ".sf ui mono",
                    ".sf ns mono",
                    "menlo",
                    "courier new",
                    "monaco",
                    "andale mono",
                ],
            );
        }
        if has(prefs, "monospace")
            || family_lower == "ui-monospace"
            || looks_monospace(family_lower)
        {
            push_unique_lower(
                prefs,
                &[
                    "menlo",
                    "courier new",
                    "monaco",
                    "andale mono",
                    ".sf ui mono",
                    ".sf ns mono",
                    "noto sans mono",
                    "dejavu sans mono",
                    "consolas",
                ],
            );
        }
        push_unique_lower(
            prefs,
            &[
                ".sf ui",
                "helvetica neue",
                "helvetica",
                "arial",
                "lucida grande",
                "noto sans",
            ],
        );
    }

    #[cfg(target_os = "windows")]
    {
        if has(prefs, "sans-serif") || matches!(family_lower, "system-ui" | "ui-sans-serif") {
            push_unique_lower(
                prefs,
                &[
                    "segoe ui",
                    "arial",
                    "liberation sans",
                    "noto sans",
                    "dejavu sans",
                ],
            );
        }
        if has(prefs, "serif") || family_lower == "ui-serif" {
            push_unique_lower(
                prefs,
                &[
                    "georgia",
                    "times new roman",
                    "cambria",
                    "noto serif",
                    "dejavu serif",
                ],
            );
        }
        if has(prefs, "monospace")
            || family_lower == "ui-monospace"
            || looks_monospace(family_lower)
        {
            push_unique_lower(
                prefs,
                &[
                    "consolas",
                    "cascadia mono",
                    "courier new",
                    "noto sans mono",
                    "dejavu sans mono",
                ],
            );
        }
        push_unique_lower(prefs, &["segoe ui", "arial", "noto sans"]);
    }

    #[cfg(target_os = "android")]
    {
        if has(prefs, "sans-serif") || matches!(family_lower, "system-ui" | "ui-sans-serif") {
            push_unique_lower(prefs, &["roboto", "noto sans", "droid sans"]);
        }
        if has(prefs, "serif") || family_lower == "ui-serif" {
            push_unique_lower(prefs, &["noto serif", "droid serif"]);
        }
        if has(prefs, "monospace")
            || family_lower == "ui-monospace"
            || looks_monospace(family_lower)
        {
            push_unique_lower(
                prefs,
                &[
                    "droid sans mono",
                    "roboto mono",
                    "cutive mono",
                    "noto sans mono",
                ],
            );
        }
        push_unique_lower(prefs, &["roboto", "noto sans"]);
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android"
    )))]
    {
        if has(prefs, "sans-serif") || matches!(family_lower, "system-ui" | "ui-sans-serif") {
            push_unique_lower(
                prefs,
                &["arial", "liberation sans", "noto sans", "dejavu sans"],
            );
        }
        if has(prefs, "serif") || family_lower == "ui-serif" {
            push_unique_lower(prefs, &["noto serif", "dejavu serif", "times new roman"]);
        }
        if has(prefs, "monospace") || family_lower == "ui-monospace" {
            push_unique_lower(prefs, &["noto sans mono", "dejavu sans mono", "consolas"]);
        }
        push_unique_lower(prefs, &["noto sans"]);
    }
}

struct CachedFile {
    len: u64,
    modified: u128,
    faces: Vec<Face>,
}

pub(super) struct FontSource {
    faces: Vec<Face>,
    preferences_cache: RefCell<HashMap<String, Rc<[String]>>>,
    aliases: Aliases,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    rules: Vec<fontconfig_parser::Match>,
}
impl FontSource {
    pub fn new() -> Self {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let (paths, aliases, rules) = discover();
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let (paths, aliases) = discover();
        let cache_dir = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".cache")))
            .map(|p| p.join("gedk"));
        let faces = load_faces(paths, cache_dir);
        Self {
            faces,
            preferences_cache: RefCell::new(HashMap::new()),
            aliases,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            rules,
        }
    }
    pub fn families(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .faces
            .iter()
            .flat_map(|f| f.families.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        names
    }
    fn preferences(&self, family: &str) -> Rc<[String]> {
        if let Some(hit) = self.preferences_cache.borrow().get(family) {
            return hit.clone();
        }
        let family_lower = family.to_lowercase();
        let mut prefs = vec![family_lower.clone()];
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            // Fontconfig supplies a generic family when a named family has no generic.
            if !prefs.iter().any(|p| {
                matches!(
                    p.as_str(),
                    "sans-serif" | "serif" | "monospace" | "emoji" | "math"
                )
            }) {
                prefs.push("sans-serif".into());
            }
            apply_family_rules(&mut prefs, &self.rules);
        }
        // Expand aliases with cycle protection and a deterministic preference order.
        let mut i = 0;
        while i < prefs.len() && i < 256 {
            for (alias, names) in &self.aliases {
                if alias.eq_ignore_ascii_case(&prefs[i]) {
                    for name in names {
                        let name = name.to_lowercase();
                        if !prefs.contains(&name) {
                            prefs.push(name);
                        }
                    }
                }
            }
            i += 1;
        }
        expand_generic_preferences(&mut prefs, &family_lower);
        let prefs: Rc<[String]> = prefs.into();
        self.preferences_cache
            .borrow_mut()
            .insert(family.to_owned(), prefs.clone());
        prefs
    }
    pub fn best_match(
        &self,
        family: &str,
        text: &str,
        locale: Option<&str>,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Option<&Face> {
        let prefs = self.preferences(family);
        self.best_with_preferences(&prefs, text, locale, weight, stretch, italic)
    }
    fn best_with_preferences(
        &self,
        prefs: &[String],
        text: &str,
        locale: Option<&str>,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Option<&Face> {
        let wants_special_family = prefs.first().is_some_and(|p| {
            p.contains("emoji")
                || p.contains("symbol")
                || p.contains("braille")
                || p.contains("dingbat")
                || p.contains("ornament")
        });
        let text_is_empty = text.is_empty();
        let text_has_ascii = text.chars().any(|c| !c.is_control() && c.is_ascii());
        self.faces
            .iter()
            .filter(|f| text.chars().all(|c| c.is_control() || f.covers(c)))
            .min_by_key(|f| {
                let rank = prefs
                    .iter()
                    .position(|p| f.families.iter().any(|n| n.eq_ignore_ascii_case(p)))
                    .unwrap_or(1024);
                // When falling back outside the preference list, keep empty/ASCII lookups off
                // Braille, Emoji, and Symbol-only faces.
                let fallback_penalty = if rank == 1024 && !wants_special_family {
                    let missing_latin = u8::from(text_is_empty && !f.covers_basic_latin());
                    let non_text =
                        u8::from((text_is_empty || text_has_ascii) && f.is_non_text_fallback());
                    missing_latin + non_text
                } else {
                    0
                };
                let lang = locale.unwrap_or("");
                let regional = if lang.starts_with("ja") {
                    "JP"
                } else if lang.starts_with("ko") {
                    "KR"
                } else if lang.starts_with("zh-TW") {
                    "TC"
                } else {
                    "SC"
                };
                let cjk = f.families.iter().any(|s| s.contains("CJK"));
                (
                    rank,
                    fallback_penalty,
                    if cjk && !f.families.iter().any(|s| s.ends_with(regional)) {
                        1
                    } else {
                        0
                    },
                    i32::from(f.italic != italic),
                    (f.stretch - stretch).abs(),
                    (f.weight - weight).abs(),
                    f.path.as_path(),
                    f.index,
                )
            })
    }
    pub fn fallback(
        &self,
        family: &str,
        text: &str,
        locale: Option<&str>,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Vec<&Face> {
        let prefs = self.preferences(family);
        let mut chosen = Vec::<&Face>::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            if chosen.iter().any(|f| f.covers(c)) {
                continue;
            }
            let mut utf8 = [0; 4];
            if let Some(face) = self.best_with_preferences(
                &prefs,
                c.encode_utf8(&mut utf8),
                locale,
                weight,
                stretch,
                italic,
            ) {
                chosen.push(face);
            }
        }
        chosen
    }
}
// The inventory owns cached face records once; unchanged inventories perform no writes.
fn load_faces(paths: Vec<PathBuf>, cache_dir: Option<PathBuf>) -> Vec<Face> {
    let old: Option<BTreeMap<PathBuf, CachedFile>> = cache_dir
        .as_ref()
        .and_then(|p| std::fs::read(p.join("fonts-v2.bin")).ok())
        .and_then(|b| cache::decode(&b));
    let mut dirty = old.is_none();
    let mut old = old.unwrap_or_default();
    let mut cache = BTreeMap::new();
    for path in paths {
        let Ok(meta) = path.metadata() else { continue };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let file_faces = if let Some(hit) = old
            .remove(&path)
            .filter(|c| c.len == meta.len() && c.modified == modified)
        {
            hit.faces
        } else {
            dirty = true;
            std::fs::read(&path)
                .ok()
                .map(|bytes| parse_faces(&path, &bytes))
                .unwrap_or_default()
        };
        cache.insert(
            path,
            CachedFile {
                len: meta.len(),
                modified,
                faces: file_faces,
            },
        );
    }
    dirty |= !old.is_empty();
    if dirty && let Some(dir) = cache_dir {
        // Cache failures never make installed fonts unavailable. Publish with an atomic rename.
        if std::fs::create_dir_all(&dir).is_ok() {
            let temp = dir.join(format!("fonts-v2-{}.tmp", std::process::id()));
            if std::fs::write(&temp, cache::encode(&cache)).is_ok() {
                let _ = std::fs::rename(&temp, dir.join("fonts-v2.bin"));
            }
            let _ = std::fs::remove_file(temp);
        }
    }
    cache.into_values().flat_map(|file| file.faces).collect()
}

fn parse_faces(path: &Path, bytes: &[u8]) -> Vec<Face> {
    let mut faces = Vec::new();
    let count = match skrifa::raw::FileRef::new(bytes) {
        Ok(skrifa::raw::FileRef::Collection(c)) => c.len(),
        Ok(_) => 1,
        Err(_) => return faces,
    };
    for index in 0..count {
        let Ok(font) = FontRef::from_index(bytes, index) else {
            continue;
        };
        let mut families: Vec<_> = [NameId::TYPOGRAPHIC_FAMILY_NAME, NameId::FAMILY_NAME]
            .into_iter()
            .flat_map(|id| font.localized_strings(id).map(|s| s.to_string()))
            .collect();
        families.sort();
        families.dedup();
        let attrs = font.attributes();
        let mut coverage: Vec<(u32, u32)> = Vec::new();
        for (cp, glyph) in font.charmap().mappings() {
            if glyph.to_u32() == 0 {
                continue;
            }
            if let Some(last) = coverage.last_mut().filter(|last| last.1 + 1 == cp) {
                last.1 = cp;
            } else {
                coverage.push((cp, cp));
            }
        }
        faces.push(Face {
            path: path.to_owned(),
            index,
            families,
            weight: attrs.weight.value() as i32,
            stretch: attrs.stretch.percentage() as i32,
            italic: attrs.style != Style::Normal,
            coverage,
        });
    }
    faces
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn discover() -> (Vec<PathBuf>, Aliases, Vec<fontconfig_parser::Match>) {
    let mut config = fontconfig_parser::FontConfig::default();
    if let Some(main) = std::env::var_os("FONTCONFIG_FILE").filter(|v| !v.is_empty()) {
        load_config(&PathBuf::from(main), &mut config);
    } else {
        #[cfg(target_os = "freebsd")]
        let candidates = ["/usr/local/etc/fonts/fonts.conf", "/etc/fonts/fonts.conf"];
        #[cfg(not(target_os = "freebsd"))]
        let candidates = ["/etc/fonts/fonts.conf", "/usr/local/etc/fonts/fonts.conf"];
        for candidate in candidates {
            let path = Path::new(candidate);
            if path.exists() {
                load_config(path, &mut config);
                break;
            }
        }
    }
    let mut dirs: Vec<_> = config.dirs.into_iter().map(|d| d.path).collect();
    dirs.extend(
        [
            "/usr/share/fonts",
            "/usr/local/share/fonts",
            "/run/host/fonts",
        ]
        .map(PathBuf::from),
    );
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(&home).join(".fonts"));
        dirs.push(PathBuf::from(&home).join(".local/share/fonts"));
    }
    let mut paths = Vec::new();
    let mut visited = HashSet::new();
    for dir in dirs {
        scan(&dir, &mut paths, &mut visited);
    }
    paths.sort();
    paths.dedup();
    let aliases = config
        .aliases
        .into_iter()
        .map(|a| {
            (
                a.alias,
                a.prefer
                    .into_iter()
                    .chain(a.accept)
                    .chain(a.default)
                    .collect(),
            )
        })
        .collect();
    (paths, aliases, config.matches)
}
// Parse each top-level XML element independently: an unsupported fontconfig
// expression must not discard subsequent family rules, aliases or includes.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn load_config(path: &Path, config: &mut fontconfig_parser::FontConfig) {
    use fontconfig_parser::{ConfigPart, DirData};
    let Ok(real) = path.canonicalize() else {
        return;
    };
    if !config.config_files.insert(real) {
        return;
    }
    if path.is_dir() {
        let Ok(entries) = path.read_dir() else { return };
        let mut paths: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                    n.starts_with(|c: char| c.is_ascii_digit()) && n.ends_with(".conf")
                })
            })
            .collect();
        paths.sort();
        for path in paths {
            load_config(&path, config);
        }
        return;
    }
    let Ok(xml) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(doc) = roxmltree::Document::parse_with_options(
        &xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return;
    };
    for node in doc.root_element().children().filter(|n| n.is_element()) {
        let fragment = format!("<fontconfig>{}</fontconfig>", &xml[node.range()]);
        let Ok(parts) = fontconfig_parser::parse_config_parts(&fragment) else {
            continue;
        };
        for part in parts {
            match part {
                ConfigPart::Dir(d) => config.dirs.push(DirData {
                    path: d.calculate_path(path),
                    salt: d.salt,
                }),
                ConfigPart::ResetDirs => config.dirs.clear(),
                ConfigPart::Alias(a) => config.aliases.push(a),
                ConfigPart::Match(m) => config.matches.push(m),
                ConfigPart::Include(d) => load_config(&d.calculate_path(path), config),
                _ => {}
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn apply_family_rules(families: &mut Vec<String>, rules: &[fontconfig_parser::Match]) {
    use fontconfig_parser::{
        EditMode, Expression, MatchTarget, Property, TestCompare, TestQual, Value,
    };
    for rule in rules.iter().filter(|m| m.target == MatchTarget::Pattern) {
        let mut matched = None;
        let applies = rule.tests.iter().all(|test| {
            let Property::Family(Expression::Simple(Value::String(value))) = &test.value else {
                return false;
            };
            let value = value.to_lowercase();
            let compare = |s: &String| match test.compare {
                TestCompare::Eq => s == &value,
                TestCompare::NotEq => s != &value,
                TestCompare::Contains => s.contains(&value),
                TestCompare::NotContains => !s.contains(&value),
                _ => false,
            };
            if test.qual == TestQual::All {
                families.iter().all(compare)
            } else {
                let index = families.iter().position(compare);
                if index.is_some() {
                    matched = index;
                }
                index.is_some()
            }
        });
        if !applies {
            continue;
        }
        for edit in &rule.edits {
            let Property::Family(Expression::Simple(Value::String(value))) = &edit.value else {
                continue;
            };
            let value = value.to_lowercase();
            match edit.mode {
                EditMode::Assign => {
                    if let Some(index) = matched.filter(|&i| i < families.len()) {
                        families[index] = value;
                    } else if let Some(first) = families.first_mut() {
                        *first = value;
                    } else {
                        families.push(value);
                    }
                }
                EditMode::AssignReplace => {
                    families.clear();
                    families.push(value);
                }
                EditMode::Prepend => {
                    let index = matched.unwrap_or(0).min(families.len());
                    families.insert(index, value);
                }
                EditMode::PrependFirst => families.insert(0, value),
                EditMode::Append => {
                    if let Some(index) = matched {
                        families.insert((index + 1).min(families.len()), value);
                    } else {
                        // In fontconfig, an untargeted `mode="append"` edit appends
                        // to the end of the family list rather than after index 0.
                        families.push(value);
                    }
                }
                EditMode::AppendLast => families.push(value),
                EditMode::Delete => families.retain(|s| s != &value),
                EditMode::DeleteAll => families.clear(),
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "android"))]
fn scan(dir: &Path, paths: &mut Vec<PathBuf>, visited: &mut HashSet<PathBuf>) {
    let Ok(real) = dir.canonicalize() else { return };
    if !visited.insert(real) {
        return;
    }
    let Ok(entries) = dir.read_dir() else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan(&path, paths, visited);
        } else if path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
            ["ttf", "otf", "ttc", "otc"]
                .iter()
                .any(|ext| s.eq_ignore_ascii_case(ext))
        }) {
            paths.push(path);
        }
    }
}

#[cfg(target_os = "windows")]
fn discover() -> (Vec<PathBuf>, Aliases) {
    use windows::{Win32::Graphics::DirectWrite::*, core::Interface};
    let result = || -> windows::core::Result<Vec<PathBuf>> {
        // DirectWrite's shared factory is independent of COM apartment initialization.
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            factory.GetSystemFontCollection(&mut collection, false)?;
            let Some(collection) = collection else {
                return Ok(Vec::new());
            };
            let mut paths = Vec::new();
            for i in 0..collection.GetFontFamilyCount() {
                let family = collection.GetFontFamily(i)?;
                for j in 0..family.GetFontCount() {
                    let face = family.GetFont(j)?.CreateFontFace()?;
                    let mut count = 0;
                    face.GetFiles(&mut count, None)?;
                    let mut files = vec![None; count as usize];
                    face.GetFiles(&mut count, Some(files.as_mut_ptr()))?;
                    for file in files.into_iter().flatten() {
                        let loader: IDWriteLocalFontFileLoader = file.GetLoader()?.cast()?;
                        let mut key = std::ptr::null_mut();
                        let mut len = 0;
                        file.GetReferenceKey(&mut key, &mut len)?;
                        let n = loader.GetFilePathLengthFromKey(key, len)?;
                        let mut path = vec![0; n as usize + 1];
                        loader.GetFilePathFromKey(key, len, &mut path)?;
                        paths.push(PathBuf::from(String::from_utf16_lossy(&path[..n as usize])));
                    }
                }
            }
            paths.sort();
            paths.dedup();
            Ok(paths)
        }
    };
    (result().unwrap_or_default(), Vec::new())
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "android"))]
#[cfg_attr(
    all(any(target_os = "linux", target_os = "freebsd"), not(test)),
    allow(dead_code)
)]
fn normalize_android_font_stem(stem: &str) -> String {
    let base = stem.split('-').next().unwrap_or(stem);
    let chars: Vec<char> = base.chars().collect();
    let mut out = String::with_capacity(base.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let split_before = ch.is_ascii_uppercase()
            && match prev {
                Some(p) if p.is_ascii_lowercase() => true,
                Some(p) if p.is_ascii_uppercase() => next.is_some_and(|n| n.is_ascii_lowercase()),
                _ => false,
            };
        if split_before && !out.ends_with(' ') && !out.is_empty() {
            out.push(' ');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out.trim().to_string()
}

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "android"))]
#[cfg_attr(
    all(any(target_os = "linux", target_os = "freebsd"), not(test)),
    allow(dead_code)
)]
pub(crate) fn parse_android_fonts_xml(xml: &str, font_dirs: &[&Path]) -> (Vec<PathBuf>, Aliases) {
    let mut paths = Vec::new();
    let mut aliases: Aliases = Vec::new();
    let Ok(doc) = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return (paths, aliases);
    };

    let resolve_font = |filename: &str| -> Option<PathBuf> {
        let trimmed = filename.trim();
        if trimmed.is_empty() {
            return None;
        }
        let direct = PathBuf::from(trimmed);
        if direct.is_absolute() && direct.is_file() {
            return Some(direct);
        }
        for dir in font_dirs {
            let candidate = dir.join(trimmed);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        font_dirs.first().map(|d| d.join(trimmed))
    };

    for node in doc.root_element().children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "family" => {
                let family_name = node
                    .attribute("name")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut first_face_stem: Option<String> = None;
                for child in node.children().filter(|c| c.is_element()) {
                    if child.tag_name().name() != "font" {
                        continue;
                    }
                    let Some(text) = child.text() else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if let Some(path) = resolve_font(trimmed) {
                        if first_face_stem.is_none()
                            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                        {
                            first_face_stem = Some(stem.to_string());
                        }
                        paths.push(path);
                    }
                }
                if let Some(name) = family_name {
                    let stem_target = first_face_stem.as_deref().map(normalize_android_font_stem);
                    let fallback_target = match name {
                        "sans-serif" | "sans-serif-condensed" => Some("roboto"),
                        "serif" => Some("noto serif"),
                        "monospace" => Some("droid sans mono"),
                        _ => None,
                    };
                    if let Some(target_family) =
                        stem_target.filter(|s| !s.is_empty() && s != &name.to_ascii_lowercase())
                    {
                        aliases.push((name.to_string(), vec![target_family]));
                    } else if let Some(target_family) = fallback_target {
                        aliases.push((name.to_string(), vec![target_family.to_string()]));
                    }
                }
            }
            "alias" => {
                if let (Some(name), Some(to)) = (
                    node.attribute("name")
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    node.attribute("to")
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                ) {
                    aliases.push((name.to_string(), vec![to.to_string()]));
                }
            }
            _ => {}
        }
    }
    paths.sort();
    paths.dedup();
    (paths, aliases)
}

#[cfg(target_os = "android")]
fn discover() -> (Vec<PathBuf>, Aliases) {
    let font_dirs = [
        Path::new("/system/fonts"),
        Path::new("/product/fonts"),
        Path::new("/system_ext/fonts"),
        Path::new("/vendor/fonts"),
        Path::new("/data/fonts/files"),
    ];
    let mut paths = Vec::new();
    let mut aliases = Vec::new();
    for xml_path in ["/system/fonts/fonts.xml", "/system/etc/fonts.xml"] {
        if let Ok(xml) = std::fs::read_to_string(xml_path) {
            let (xml_paths, xml_aliases) = parse_android_fonts_xml(&xml, &font_dirs);
            paths.extend(xml_paths.into_iter().filter(|p| p.is_file()));
            aliases.extend(xml_aliases);
            break;
        }
    }
    let mut visited = HashSet::new();
    for dir in font_dirs {
        scan(dir, &mut paths, &mut visited);
    }
    paths.sort();
    paths.dedup();
    (paths, aliases)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn discover() -> (Vec<PathBuf>, Aliases) {
    use std::ffi::c_void;
    type CF = *const c_void;
    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        fn CTFontCollectionCreateFromAvailableFonts(options: CF) -> CF;
        fn CTFontCollectionCreateMatchingFontDescriptors(collection: CF) -> CF;
        fn CTFontDescriptorCopyAttribute(descriptor: CF, attribute: CF) -> CF;
        static kCTFontURLAttribute: CF;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: CF);
        fn CFArrayGetCount(array: CF) -> isize;
        fn CFArrayGetValueAtIndex(array: CF, index: isize) -> CF;
        fn CFURLGetFileSystemRepresentation(
            url: CF,
            resolve: bool,
            buffer: *mut u8,
            size: isize,
        ) -> bool;
    }
    let mut paths = Vec::new();
    // Each Create/Copy result has exactly one release; array entries are borrowed.
    unsafe {
        let collection = CTFontCollectionCreateFromAvailableFonts(std::ptr::null());
        if !collection.is_null() {
            let descriptors = CTFontCollectionCreateMatchingFontDescriptors(collection);
            if !descriptors.is_null() {
                for i in 0..CFArrayGetCount(descriptors) {
                    let url = CTFontDescriptorCopyAttribute(
                        CFArrayGetValueAtIndex(descriptors, i),
                        kCTFontURLAttribute,
                    );
                    if !url.is_null() {
                        let mut bytes = vec![0; 4096];
                        if CFURLGetFileSystemRepresentation(
                            url,
                            true,
                            bytes.as_mut_ptr(),
                            bytes.len() as isize,
                        ) {
                            use std::os::unix::ffi::OsStrExt;
                            let n = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                            paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..n])));
                        }
                        CFRelease(url);
                    }
                }
                CFRelease(descriptors);
            }
            CFRelease(collection);
        }
    }
    // CoreText hides dot-prefixed Apple system UI fonts (`.SF NS`, `.SF NS Mono`, `.New York`)
    // from CTFontCollectionCreateFromAvailableFonts; include them so explicit system-ui / SF
    // lookups resolve cleanly.
    for system_font in [
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/SFNSItalic.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/SFNSMonoItalic.ttf",
        "/System/Library/Fonts/NewYork.ttf",
        "/System/Library/Fonts/NewYorkItalic.ttf",
        "/System/Library/Fonts/CoreUI/SFUI.ttf",
        "/System/Library/Fonts/Core/SFUI.ttf",
        "/System/Library/Fonts/Core/SFUIMono.ttf",
    ] {
        let path = PathBuf::from(system_font);
        if path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    paths.dedup();
    (paths, Vec::new())
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    fn synthetic_source(faces: Vec<Face>) -> FontSource {
        FontSource {
            faces,
            preferences_cache: RefCell::new(HashMap::new()),
            aliases: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            rules: Vec::new(),
        }
    }

    #[test]
    fn rank_1024_fallback_avoids_braille_emoji_and_symbols_for_empty_and_ascii_text() {
        let source = synthetic_source(vec![
            Face {
                path: PathBuf::from("/System/Library/Fonts/Apple Braille Outline 6 Dot.ttf"),
                index: 0,
                families: vec!["Apple Braille".into()],
                weight: 400,
                stretch: 100,
                italic: false,
                coverage: vec![(0x2800, 0x28FF)],
            },
            Face {
                path: PathBuf::from("/System/Library/Fonts/Apple Color Emoji.ttc"),
                index: 0,
                families: vec!["Apple Color Emoji".into()],
                weight: 400,
                stretch: 100,
                italic: false,
                coverage: vec![(b'0' as u32, b'9' as u32), (0x1F600, 0x1F64F)],
            },
            Face {
                path: PathBuf::from("/System/Library/Fonts/Apple Symbols.ttf"),
                index: 0,
                families: vec!["Apple Symbols".into()],
                weight: 400,
                stretch: 100,
                italic: false,
                coverage: vec![(0x20, 0x7E)],
            },
            Face {
                path: PathBuf::from("/System/Library/Fonts/ZedRegular.ttf"),
                index: 0,
                families: vec!["Zed Regular".into()],
                weight: 400,
                stretch: 100,
                italic: false,
                coverage: vec![(0x20, 0x7E)],
            },
        ]);

        let empty_hit = source
            .best_match("Nonexistent Family", "", None, 400, 100, false)
            .expect("empty fallback face");
        assert_eq!(empty_hit.families, ["Zed Regular"]);

        let digit_hit = source
            .best_match("Nonexistent Family", "3", None, 400, 100, false)
            .expect("digit fallback face");
        assert_eq!(digit_hit.families, ["Zed Regular"]);

        let letter_hit = source
            .best_match("Nonexistent Family", "a", None, 400, 100, false)
            .expect("letter fallback face");
        assert_eq!(letter_hit.families, ["Zed Regular"]);

        // Actual emoji codepoints still resolve to the emoji face.
        let emoji_hit = source
            .best_match("Nonexistent Family", "😀", None, 400, 100, false)
            .expect("emoji fallback face");
        assert_eq!(emoji_hit.families, ["Apple Color Emoji"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_generic_and_unknown_families_resolve_to_text_fonts() {
        let source = FontSource::new();
        for (family, weight) in [
            ("sans-serif", 400),
            ("sans-serif", 700),
            ("serif", 400),
            ("monospace", 400),
            ("monospace", 700),
            ("system-ui", 400),
            ("-apple-system", 400),
            ("SF Mono", 400),
            ("Uninstalled Sans Family", 400),
            ("Uninstalled Mono Family", 400),
            ("Uninstalled Mono Family", 700),
        ] {
            let face = source
                .best_match(family, "", None, weight, 100, false)
                .unwrap_or_else(|| panic!("expected match for {family} weight {weight}"));
            assert!(
                face.covers_basic_latin(),
                "{family} (w={weight}) resolved to non-Latin face {:?} ({:?})",
                face.families,
                face.path
            );
            assert!(
                !face.is_non_text_fallback(),
                "{family} (w={weight}) resolved to symbol/braille/emoji face {:?} ({:?})",
                face.families,
                face.path
            );
        }

        let mono_400 = source
            .best_match("monospace", "", None, 400, 100, false)
            .unwrap();
        let mono_700 = source
            .best_match("monospace", "", None, 700, 100, false)
            .unwrap();
        assert_eq!(mono_400.weight, 400);
        assert!(
            mono_700.weight >= 600,
            "expected bold monospace, got {}",
            mono_700.weight
        );

        let fallback_faces =
            source.fallback("Uninstalled Mono Family", "37m ago", None, 400, 100, false);
        assert_eq!(
            fallback_faces.len(),
            1,
            "ASCII text should not split across multiple fallback fonts"
        );
        assert!(!fallback_faces[0].is_non_text_fallback());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn unchanged_font_inventory_preserves_cache_and_removed_files_invalidate_it() {
        let dir = std::env::temp_dir().join(format!("okit-font-cache-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let font = dir.join("invalid.ttf");
        std::fs::write(&font, b"not a font").unwrap();
        let cache = dir.join("cache");
        load_faces(vec![font.clone()], Some(cache.clone()));
        let cache_file = cache.join("fonts-v2.bin");
        let bytes = std::fs::read(&cache_file).unwrap();
        let epoch = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&cache_file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(epoch))
            .unwrap();
        load_faces(vec![font.clone()], Some(cache.clone()));
        assert_eq!(
            cache_file.metadata().unwrap().modified().unwrap(),
            epoch,
            "warm lookup must not rewrite the cache"
        );
        assert_eq!(std::fs::read(&cache_file).unwrap(), bytes);
        // A changed file fingerprint reparses the font and replaces the inventory record.
        std::fs::write(&font, b"different invalid font").unwrap();
        load_faces(vec![font.clone()], Some(cache.clone()));
        let updated = std::fs::read(&cache_file).unwrap();
        assert_ne!(updated, bytes);
        assert_eq!(
            cache::decode(&updated).unwrap()[&font].len,
            font.metadata().unwrap().len()
        );
        // Corrupt and old-version caches are misses and are rebuilt from disk.
        std::fs::write(&cache_file, b"old or corrupt cache").unwrap();
        load_faces(vec![font.clone()], Some(cache.clone()));
        assert_eq!(std::fs::read(&cache_file).unwrap(), updated);
        load_faces(Vec::new(), Some(cache));
        assert!(
            cache::decode(&std::fs::read(&cache_file).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unsupported_xml_does_not_discard_later_family_assignments_or_includes() {
        let dir = std::env::temp_dir().join(format!("okit-fontconfig-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        std::fs::write(dir.join("fonts.conf"), r#"<fontconfig>
            <match><test name="private-property" qual="first"><string>unknown</string></test></match>
            <include prefix="relative">included.conf</include>
            <dir prefix="relative">fonts</dir>
        </fontconfig>"#).unwrap();
        std::fs::write(dir.join("included.conf"), r#"<fontconfig>
            <match target="pattern">
                <test name="family"><string>sans-serif</string></test>
                <edit name="family" mode="assign" binding="strong"><string>Fixture Latin</string></edit>
            </match>
            <alias><family>Fixture Latin</family><accept><family>Fixture CJK</family></accept></alias>
        </fontconfig>"#).unwrap();
        let mut config = fontconfig_parser::FontConfig::default();
        load_config(&dir.join("fonts.conf"), &mut config);
        assert_eq!(config.dirs[0].path, dir.join("fonts"));
        assert_eq!(config.aliases[0].alias, "Fixture Latin");
        let mut families = vec!["fixture hebrew".into(), "sans-serif".into()];
        apply_family_rules(&mut families, &config.matches);
        assert_eq!(families, ["fixture hebrew", "fixture latin"]);
        // Includes are cycle protected and idempotent.
        load_config(&dir.join("fonts.conf"), &mut config);
        assert_eq!(config.matches.len(), 1);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn android_fonts_xml_parses_families_and_aliases() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<familyset version="23">
    <family name="sans-serif">
        <font weight="400" style="normal">Roboto-Regular.ttf</font>
        <font weight="700" style="normal">Roboto-Bold.ttf</font>
    </family>
    <family name="serif">
        <font weight="400" style="normal">NotoSerif-Regular.ttf</font>
    </family>
    <family name="monospace">
        <font weight="400" style="normal">DroidSansMono.ttf</font>
    </family>
    <alias name="arial" to="sans-serif" />
    <alias name="helvetica" to="sans-serif" />
    <alias name="times" to="serif" />
</familyset>"#;
        let (paths, aliases) = parse_android_fonts_xml(xml, &[Path::new("/system/fonts")]);
        assert!(
            paths
                .iter()
                .any(|p| p == Path::new("/system/fonts/Roboto-Regular.ttf"))
        );
        assert!(
            paths
                .iter()
                .any(|p| p == Path::new("/system/fonts/Roboto-Bold.ttf"))
        );
        assert!(
            paths
                .iter()
                .any(|p| p == Path::new("/system/fonts/NotoSerif-Regular.ttf"))
        );
        assert!(
            paths
                .iter()
                .any(|p| p == Path::new("/system/fonts/DroidSansMono.ttf"))
        );
        assert!(
            aliases
                .iter()
                .any(|(k, v)| k == "arial" && v == &vec!["sans-serif".to_string()])
        );
        assert!(
            aliases
                .iter()
                .any(|(k, v)| k == "sans-serif" && v == &vec!["roboto".to_string()])
        );
        assert!(
            aliases
                .iter()
                .any(|(k, v)| k == "monospace" && v == &vec!["droid sans mono".to_string()])
        );

        // OEM fonts.xml where primary sans-serif font is not Roboto.
        let oem_xml = r#"<familyset>
    <family name="sans-serif">
        <font weight="400" style="normal">OneUISans-Regular.ttf</font>
    </family>
</familyset>"#;
        let (_, oem_aliases) = parse_android_fonts_xml(oem_xml, &[Path::new("/system/fonts")]);
        assert!(
            oem_aliases
                .iter()
                .any(|(k, v)| k == "sans-serif" && v == &vec!["one ui sans".to_string()])
        );
    }
}

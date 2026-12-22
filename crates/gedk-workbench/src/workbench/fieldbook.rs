//! Fieldbook ships compact family templates and a searchable index. Only selected
//! examples become editable packages. The checkout remains read-only throughout.
use super::canvas;
use super::host::RgbaFrame;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Example {
    pub family: Arc<str>,
    pub workflow: Arc<str>,
    keywords: Arc<str>,
    pub package: String,
    pub title: String,
    index: usize,
}

/// Pre-indexed Fieldbook catalog shared across browser re-opens without re-reading disk.
#[derive(Debug)]
pub struct CatalogIndex {
    pub items: Vec<Example>,
    pub family_starts: Vec<usize>,
    pub family_ranges: HashMap<Arc<str>, Range<usize>>,
}

impl CatalogIndex {
    pub fn load(root: &Path) -> io::Result<Self> {
        let items = catalog(root)?;
        let mut family_starts = Vec::with_capacity(64);
        let mut family_ranges: HashMap<Arc<str>, Range<usize>> = HashMap::with_capacity(64);
        let mut i = 0usize;
        while i < items.len() {
            let start = i;
            let fam = Arc::clone(&items[i].family);
            i += 1;
            while i < items.len() && items[i].family == fam {
                i += 1;
            }
            family_starts.push(start);
            family_ranges.insert(fam, start..i);
        }
        Ok(Self {
            items,
            family_starts,
            family_ranges,
        })
    }
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn catalog(root: &Path) -> io::Result<Vec<Example>> {
    let mut entries = Vec::with_capacity(10_000);
    let families = fs::read_to_string(root.join("families.tsv"))?;
    for line in families.lines() {
        let mut fields = line.split('\t');
        let family = fields.next().unwrap_or_default();
        let workflow = fields.next().unwrap_or_default();
        if !slug(family) || workflow.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid Fieldbook family",
            ));
        }
        let family_arc: Arc<str> = family.into();
        let prefix = format!("field-{family}-");
        let keywords: Arc<str> = format!(
            "{} {}",
            workflow.to_ascii_lowercase(),
            fields.next().unwrap_or_default()
        )
        .into();
        let workflow: Arc<str> = workflow.into();
        let index = root.join(family).join("catalog.tsv");
        let text = fs::read_to_string(&index)?;
        for (i, line) in text.lines().enumerate() {
            let bad = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid Fieldbook entry in {} on line {}",
                        index.display(),
                        i + 1
                    ),
                )
            };
            let (package, title) = line.split_once('\t').ok_or_else(bad)?;
            if !slug(package) || !package.starts_with(&prefix) || title.is_empty() {
                return Err(bad());
            }
            entries.push(Example {
                family: Arc::clone(&family_arc),
                workflow: Arc::clone(&workflow),
                keywords: Arc::clone(&keywords),
                package: package.into(),
                title: title.into(),
                index: i,
            });
        }
    }
    Ok(entries)
}

/// Decodes a 10-case `1600×120` PNG preview strip once so callers can slice up to 10
/// thumbnails without re-reading or re-inflating the strip per row.
pub fn decode_strip(root: &Path, family: &str, strip_idx: usize) -> Option<Arc<RgbaFrame>> {
    let strip = canvas::read_png_frame(
        &root
            .join(family)
            .join("previews")
            .join(format!("{strip_idx:02}.png")),
    )?;
    if (strip.width, strip.height) != (1600, 120) {
        return None;
    }
    Some(Arc::new(strip))
}

/// Slices a single `160×120` RGBA8 thumbnail out of an already-decoded 10-case strip.
pub fn slice_from_strip(strip: &RgbaFrame, index: usize) -> Option<Vec<u8>> {
    if (strip.width, strip.height) != (1600, 120) {
        return None;
    }
    let x = (index % 10) * 160 * 4;
    let mut pixels = Vec::with_capacity(160 * 120 * 4);
    for row in strip.pixels.chunks_exact(1600 * 4) {
        pixels.extend_from_slice(&row[x..x + 160 * 4]);
    }
    Some(pixels)
}

impl Example {
    #[inline]
    pub fn matches_word(&self, term: &str) -> bool {
        self.package.contains(term) || self.keywords.contains(term)
    }

    #[inline]
    pub fn strip_index(&self) -> usize {
        self.index / 10
    }

    #[inline]
    pub fn slice_preview(&self, strip: &RgbaFrame) -> Option<Vec<u8>> {
        slice_from_strip(strip, self.index)
    }

    /// Each small PNG strip stores ten cases, ordered like the family index.
    pub fn preview(&self, root: &Path) -> Option<Vec<u8>> {
        let strip = decode_strip(root, &self.family, self.strip_index())?;
        slice_from_strip(&strip, self.index)
    }

    /// Copy through symlinks so ZIP exports and edits have no dependency on
    /// shared example modules. Reopening never regenerates a user's sources.
    pub fn open(&self, root: &Path, destination: &Path, gedk: &Path) -> io::Result<PathBuf> {
        if !slug(&self.family) || !slug(&self.package) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Fieldbook name",
            ));
        }
        let target = destination.join(&self.package);
        let manifest = target.join("Cargo.toml");
        if manifest.is_file() {
            return Ok(manifest);
        }
        fs::create_dir_all(destination)?;
        if target.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists without a manifest", target.display()),
            ));
        }
        let temp = destination.join(format!(".{}.{}", self.package, std::process::id()));
        fs::create_dir(&temp)?;
        let result = (|| {
            self.write_files(root, &temp, gedk)?;
            fs::rename(&temp, &target)?;
            Ok(manifest)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(temp);
        }
        result
    }

    fn write_files(&self, root: &Path, dir: &Path, gedk: &Path) -> io::Result<()> {
        let family = root.join(&*self.family);
        let src = dir.join("src");
        fs::create_dir(&src)?;
        for name in [
            "lib.rs",
            "launch.rs",
            "node_bus.rs",
            "ui.rs",
            "verify.rs",
            "app.rs",
            "shell.rs",
            "state.rs",
        ] {
            fs::copy(family.join("src").join(name), src.join(name))?;
        }
        fs::copy(family.join("catalog.tsv"), dir.join("catalog.tsv"))?;
        fs::write(
            src.join("selection.rs"),
            format!(
                "pub const FAMILY: &str = {:?};\npub const INITIAL: usize = {};\n",
                self.family, self.index
            ),
        )?;
        let base_name = format!("field-{}", self.family);
        let main = fs::read_to_string(family.join("src/main.rs"))?;
        fs::write(
            src.join("main.rs"),
            main.replace(
                &base_name.replace('-', "_"),
                &self.package.replace('-', "_"),
            ),
        )?;
        let template = fs::read_to_string(family.join("Cargo.toml"))?;
        let path = gedk.canonicalize()?;
        let path = path.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "GEDK path must be UTF-8")
        })?;
        let manifest = template
            .replace(
                &format!("\"{base_name}\""),
                &format!("\"{}\"", self.package),
            )
            .replace("\"../../../crates/gedk\"", &serde_json::to_string(path)?);
        fs::write(dir.join("Cargo.toml"), format!("{manifest}\n[workspace]\n"))?;
        if let Some(pixels) = self.preview(root) {
            fs::write(
                dir.join("preview.png"),
                super::png::encode_rgba(160, 120, &pixels),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn searchable_and_editable() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = checkout.join("examples/fieldbook");
        if !root.is_dir() {
            return;
        }
        let examples = catalog(&root).unwrap();
        assert_eq!(examples.len(), 10000);
        let mut keys = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for e in &examples {
            assert!(keys.insert(&e.package), "{}", e.package);
            assert!(names.insert(&e.title), "{}", e.title);
            if e.index == 249 {
                assert!(e.preview(&root).is_some(), "{}", e.family);
            }
        }
        let destination =
            std::env::temp_dir().join(format!("fieldbook-check-{}", std::process::id()));
        let case = &examples[249];
        let gedk = checkout.join("crates/gedk");
        let manifest = case.open(&root, &destination, &gedk).unwrap();
        let src = manifest.parent().unwrap().join("src");
        assert!(fs::read_to_string(src.join("selection.rs"))
            .unwrap()
            .contains("249;"));
        assert!(!src.join("app.rs").is_symlink());
        fs::write(src.join("app.rs"), "edited").unwrap();
        assert_eq!(case.open(&root, &destination, &gedk).unwrap(), manifest);
        assert_eq!(fs::read_to_string(src.join("app.rs")).unwrap(), "edited");
        fs::remove_dir_all(destination).unwrap();
    }
}

//! Declarative `gedk.toml` project configuration for `gedk` apps.

use std::fs;
use std::path::{Path, PathBuf};

/// Default project configuration filename.
pub const GEDK_CONFIG_FILENAME: &str = "gedk.toml";
/// Secondary dotfile location checked when loading an existing project config.
pub const GEDK_DOT_CONFIG_FILENAME: &str = ".gedk.toml";

/// Project-level configuration stored in `gedk.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedkProjectConfig {
    pub app_name: String,
    pub vendored_gedk: Option<PathBuf>,
    pub fonts_bundled: bool,
    pub fonts_assets_dir: PathBuf,
    pub t3_binary: Option<PathBuf>,
    pub t3_home: Option<PathBuf>,
    pub t3_origin: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub credential_file: Option<PathBuf>,
    pub poll_interval_ms: u64,
    pub idle_poll_interval_ms: u64,
    pub generate_title: bool,
    pub max_rendered_messages: usize,
    pub auto_reload: bool,
}

impl Default for GedkProjectConfig {
    fn default() -> Self {
        Self {
            app_name: "My App".to_string(),
            vendored_gedk: Some(PathBuf::from("vendor/gedk")),
            fonts_bundled: true,
            fonts_assets_dir: PathBuf::from("assets/fonts"),
            t3_binary: None,
            t3_home: None,
            t3_origin: None,
            provider: None,
            model: None,
            credential_file: None,
            poll_interval_ms: 2000,
            idle_poll_interval_ms: 10000,
            generate_title: true,
            max_rendered_messages: 60,
            auto_reload: true,
        }
    }
}

impl GedkProjectConfig {
    /// Creates a starter configuration for `app_name` rooted at `project_root`.
    pub fn for_project(app_name: impl Into<String>, project_root: &Path) -> Self {
        let mut cfg = Self {
            app_name: app_name.into(),
            ..Self::default()
        };
        let vendor_candidate = project_root.join("vendor/gedk");
        if vendor_candidate.exists() {
            cfg.vendored_gedk = Some(PathBuf::from("vendor/gedk"));
        } else if project_root.join("crates/gedk/Cargo.toml").exists() {
            cfg.vendored_gedk = Some(PathBuf::from("."));
        }
        cfg
    }

    /// Finds `gedk.toml` or `.gedk.toml` inside `dir`, returning `None` if neither exists.
    pub fn find_in_dir(dir: &Path) -> Option<PathBuf> {
        let primary = dir.join(GEDK_CONFIG_FILENAME);
        if primary.is_file() {
            return Some(primary);
        }
        let dot = dir.join(GEDK_DOT_CONFIG_FILENAME);
        if dot.is_file() {
            return Some(dot);
        }
        None
    }

    /// Loads `gedk.toml` (or `.gedk.toml`) from `dir` when present.
    pub fn load_from_dir(dir: &Path) -> Result<Option<(PathBuf, Self)>, String> {
        let Some(path) = Self::find_in_dir(dir) else {
            return Ok(None);
        };
        let cfg = Self::load_from_file(&path)?;
        Ok(Some((path, cfg)))
    }

    /// Loads and parses an `gedk.toml` file from disk.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        Self::parse(&text).map_err(|err| format!("invalid {}: {err}", path.display()))
    }

    /// Writes this configuration as TOML to `path`.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        fs::write(path, self.to_toml())
            .map_err(|err| format!("failed to write {}: {err}", path.display()))
    }

    /// Parses the flat `[app]`, `[fonts]`, and `[fix_here]` TOML sections.
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut cfg = Self::default();
        let mut section = String::new();
        for (idx, raw_line) in input.lines().enumerate() {
            let lineno = idx + 1;
            let line = strip_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_string();
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                return Err(format!("line {lineno}: expected `key = value`"));
            };
            let key = raw_key.trim();
            let val = raw_val.trim();
            let qualified = if section.is_empty() {
                key.to_string()
            } else {
                format!("{section}.{key}")
            };
            cfg.set_field(&qualified, val)
                .map_err(|e| format!("line {lineno}: {e}"))?;
        }
        Ok(cfg)
    }

    /// Updates a single dotted field (such as `fix_here.auto_reload` or `fonts.bundled`) from
    /// a TOML literal or plain string value.
    pub fn set_field(&mut self, dotted_key: &str, raw_value: &str) -> Result<(), String> {
        let s = parse_toml_string(raw_value);
        match dotted_key {
            "app.name" => self.app_name = s?,
            "app.vendored_gedk" => {
                let v = s?;
                self.vendored_gedk = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            "fonts.bundled" => self.fonts_bundled = parse_toml_bool(raw_value)?,
            "fonts.assets_dir" => self.fonts_assets_dir = PathBuf::from(s?),
            "fix_here.t3_binary" => {
                let v = s?;
                self.t3_binary = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            "fix_here.t3_home" => {
                let v = s?;
                self.t3_home = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            "fix_here.t3_origin" => {
                let v = s?;
                self.t3_origin = (!v.is_empty()).then_some(v);
            }
            "fix_here.provider" => {
                let v = s?;
                self.provider = (!v.is_empty()).then_some(v);
            }
            "fix_here.model" => {
                let v = s?;
                self.model = (!v.is_empty()).then_some(v);
            }
            "fix_here.credential_file" => {
                let v = s?;
                self.credential_file = (!v.is_empty()).then(|| PathBuf::from(v));
            }
            "fix_here.poll_interval_ms" => {
                self.poll_interval_ms = raw_value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for {dotted_key}: {raw_value}"))?;
            }
            "fix_here.idle_poll_interval_ms" => {
                self.idle_poll_interval_ms = raw_value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for {dotted_key}: {raw_value}"))?;
            }
            "fix_here.generate_title" => self.generate_title = parse_toml_bool(raw_value)?,
            "fix_here.auto_reload" => self.auto_reload = parse_toml_bool(raw_value)?,
            "fix_here.max_rendered_messages" => {
                self.max_rendered_messages = raw_value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid integer for {dotted_key}: {raw_value}"))?
                    .max(1);
            }
            other => return Err(format!("unknown config key `{other}`")),
        }
        Ok(())
    }

    /// Reads a dotted field as a human-readable string.
    pub fn get_field(&self, dotted_key: &str) -> Option<String> {
        let opt_path = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|v| v.display().to_string())
                .unwrap_or_default()
        };
        Some(match dotted_key {
            "app.name" => self.app_name.clone(),
            "app.vendored_gedk" => opt_path(&self.vendored_gedk),
            "fonts.bundled" => self.fonts_bundled.to_string(),
            "fonts.assets_dir" => self.fonts_assets_dir.display().to_string(),
            "fix_here.t3_binary" => opt_path(&self.t3_binary),
            "fix_here.t3_home" => opt_path(&self.t3_home),
            "fix_here.t3_origin" => self.t3_origin.clone().unwrap_or_default(),
            "fix_here.provider" => self.provider.clone().unwrap_or_default(),
            "fix_here.model" => self.model.clone().unwrap_or_default(),
            "fix_here.credential_file" => opt_path(&self.credential_file),
            "fix_here.poll_interval_ms" => self.poll_interval_ms.to_string(),
            "fix_here.idle_poll_interval_ms" => self.idle_poll_interval_ms.to_string(),
            "fix_here.generate_title" => self.generate_title.to_string(),
            "fix_here.auto_reload" => self.auto_reload.to_string(),
            "fix_here.max_rendered_messages" => self.max_rendered_messages.to_string(),
            _ => return None,
        })
    }

    /// Resolves a relative path field against `project_root`.
    pub fn resolve_path(project_root: &Path, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            project_root.join(path)
        }
    }

    /// Serializes this configuration into a clean, commented `gedk.toml` document.
    pub fn to_toml(&self) -> String {
        let opt_path = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let mut out = String::new();
        out.push_str("# gedk project configuration\n\n");
        out.push_str("[app]\n");
        out.push_str(&format!("name = {}\n", quote_toml(&self.app_name)));
        out.push_str(&format!(
            "vendored_gedk = {}\n\n",
            quote_toml(&opt_path(&self.vendored_gedk))
        ));

        out.push_str("[fonts]\n");
        out.push_str(&format!("bundled = {}\n", self.fonts_bundled));
        out.push_str(&format!(
            "assets_dir = {}\n\n",
            quote_toml(&self.fonts_assets_dir.to_string_lossy())
        ));

        out.push_str("[fix_here]\n");
        out.push_str(&format!(
            "t3_binary = {}\n",
            quote_toml(&opt_path(&self.t3_binary))
        ));
        out.push_str(&format!(
            "t3_home = {}\n",
            quote_toml(&opt_path(&self.t3_home))
        ));
        out.push_str(&format!(
            "t3_origin = {}\n",
            quote_toml(self.t3_origin.as_deref().unwrap_or(""))
        ));
        out.push_str(&format!(
            "provider = {}\n",
            quote_toml(self.provider.as_deref().unwrap_or(""))
        ));
        out.push_str(&format!(
            "model = {}\n",
            quote_toml(self.model.as_deref().unwrap_or(""))
        ));
        out.push_str(&format!(
            "credential_file = {}\n",
            quote_toml(&opt_path(&self.credential_file))
        ));
        out.push_str(&format!("poll_interval_ms = {}\n", self.poll_interval_ms));
        out.push_str(&format!(
            "idle_poll_interval_ms = {}\n",
            self.idle_poll_interval_ms
        ));
        out.push_str(&format!("generate_title = {}\n", self.generate_title));
        out.push_str(&format!("auto_reload = {}\n", self.auto_reload));
        out.push_str(&format!(
            "max_rendered_messages = {}\n",
            self.max_rendered_messages
        ));
        out
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn quote_toml(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_toml_string(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        if !trimmed.ends_with('"') || trimmed.len() < 2 {
            return Err(format!("unterminated string `{trimmed}`"));
        }
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => return Err("dangling escape in string".to_string()),
                }
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    } else if trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2 {
        Ok(trimmed[1..trimmed.len() - 1].to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn parse_toml_bool(raw: &str) -> Result<bool, String> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!("expected `true` or `false`, got `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gedk_project_config_round_trips_toml() {
        let cfg = GedkProjectConfig {
            app_name: "Studio \"One\"".to_string(),
            fonts_bundled: false,
            t3_origin: Some("http://127.0.0.1:3773".to_string()),
            provider: Some("codex".to_string()),
            model: Some("o3".to_string()),
            poll_interval_ms: 1500,
            max_rendered_messages: 120,
            ..Default::default()
        };

        let serialized = cfg.to_toml();
        let parsed = GedkProjectConfig::parse(&serialized).expect("parse serialized gedk.toml");
        assert_eq!(parsed, cfg);
        assert_eq!(
            parsed.get_field("fix_here.provider").as_deref(),
            Some("codex")
        );
    }
}

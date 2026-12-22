//! Asset loading through the `AssetSource` trait.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::style::SharedString;

/// Source of static application assets (SVGs, icons, fonts, themes).
pub trait AssetSource: Send + Sync + 'static {
    /// Loads raw bytes for the asset at `path`, returning `Ok(None)` if absent.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>, String>;

    /// Lists available asset paths starting with `path`.
    fn list(&self, path: &str) -> Result<Vec<SharedString>, String>;
}

/// Default empty [`AssetSource`] returning `None` for all lookups.
#[derive(Debug, Default)]
pub struct EmptyAssetSource;

impl AssetSource for EmptyAssetSource {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>, String> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>, String> {
        Ok(Vec::new())
    }
}

/// Simple in-memory [`AssetSource`] useful for icons, bundled SVGs, and tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryAssetSource {
    assets: Arc<HashMap<String, Cow<'static, [u8]>>>,
}

impl MemoryAssetSource {
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Cow<'static, [u8]>)>) -> Self {
        Self {
            assets: Arc::new(entries.into_iter().collect()),
        }
    }
}

impl AssetSource for MemoryAssetSource {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>, String> {
        Ok(self.assets.get(path).cloned())
    }

    fn list(&self, prefix: &str) -> Result<Vec<SharedString>, String> {
        Ok(self
            .assets
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .map(SharedString::from)
            .collect())
    }
}

//! Intrinsic and global table catalog from `catalog/intrinsics.json`.

use std::sync::OnceLock;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdExportKind {
    Function,
    Component,
    Const,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntrinsicSpec {
    pub name: String,
    pub params: Vec<String>,
    pub returns: String,
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GlobalTableSpec {
    pub name: String,
    pub signature: String,
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ObjectKeySpec {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub detail: String,
    #[serde(default)]
    pub values: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct IntrinsicsCatalog {
    intrinsics: Vec<IntrinsicSpec>,
    #[serde(rename = "globalTables")]
    global_tables: Vec<GlobalTableSpec>,
}

fn catalog() -> &'static IntrinsicsCatalog {
    static CATALOG: OnceLock<IntrinsicsCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../catalog/intrinsics.json"))
            .expect("valid catalog/intrinsics.json")
    })
}

pub fn intrinsics() -> &'static [IntrinsicSpec] {
    &catalog().intrinsics
}

pub fn global_tables() -> &'static [GlobalTableSpec] {
    &catalog().global_tables
}

pub fn intrinsic(name: &str) -> Option<&'static IntrinsicSpec> {
    intrinsics().iter().find(|i| i.name == name)
}

pub fn intrinsic_doc(name: &str) -> Option<(String, &'static str)> {
    if let Some(i) = intrinsic(name) {
        let sig = format!(
            "function {}({}): {}",
            i.name,
            i.params.join(", "),
            i.returns
        );
        return Some((sig, i.detail.as_str()));
    }
    if let Some(t) = global_tables().iter().find(|t| t.name == name) {
        return Some((t.signature.clone(), t.detail.as_str()));
    }
    None
}

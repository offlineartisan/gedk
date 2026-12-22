//! `Math.*` catalog from `catalog/math.json`.

use std::sync::OnceLock;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct MathMemberSpec {
    pub name: String,
    #[serde(rename = "isConst")]
    pub is_const: bool,
    #[serde(rename = "minArgs")]
    pub min_args: usize,
    #[serde(rename = "maxArgs")]
    pub max_args: usize,
    pub params: Vec<String>,
    pub returns: String,
    #[serde(rename = "allowedInDsp")]
    pub allowed_in_dsp: bool,
    pub detail: String,
}

#[derive(Debug, Deserialize)]
struct MathCatalog {
    members: Vec<MathMemberSpec>,
}

fn catalog() -> &'static MathCatalog {
    static CATALOG: OnceLock<MathCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../catalog/math.json"))
            .expect("valid catalog/math.json")
    })
}

pub fn members() -> &'static [MathMemberSpec] {
    &catalog().members
}

pub fn lookup(name: &str) -> Option<&'static MathMemberSpec> {
    members().iter().find(|m| m.name == name)
}

pub fn const_value(name: &str) -> Option<f64> {
    Some(match name {
        "PI" => std::f64::consts::PI,
        "E" => std::f64::consts::E,
        "LN2" => std::f64::consts::LN_2,
        "LN10" => std::f64::consts::LN_10,
        "LOG2E" => std::f64::consts::LOG2_E,
        "LOG10E" => std::f64::consts::LOG10_E,
        "SQRT2" => std::f64::consts::SQRT_2,
        "SQRT1_2" => std::f64::consts::FRAC_1_SQRT_2,
        _ => return None,
    })
}

pub fn doc(name: &str) -> Option<(String, &'static str)> {
    let m = lookup(name)?;
    let sig = if m.is_const {
        format!("const Math.{}: {}", m.name, m.returns)
    } else {
        format!(
            "function Math.{}({}): {}",
            m.name,
            m.params.join(", "),
            m.returns
        )
    };
    Some((sig, m.detail.as_str()))
}

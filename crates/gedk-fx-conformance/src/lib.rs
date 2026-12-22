//! Black-box conformance suite runner for `gedk` following `spec/conformance.md`.

use std::path::PathBuf;

pub mod runner;
pub mod schema;

pub use runner::{
    ConformanceReport, Counts, Failure, RunOptions, SUPPORTED_CAPABILITIES, SuiteReport,
    is_supported_capability, run_all,
};
pub use schema::{LoadedSuites, load_suites};

/// Default location of the pinned conformance manifests shipped inside the `gedk` repository.
pub fn default_suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance")
}

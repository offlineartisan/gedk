//! Pure-Rust implementation validation. All seams are pure Rust; `GEDK_IMPL` is retained
//! only to reject malformed or retired `*=cpp` overrides explicitly.
use crate::{PlatformError, Result};

pub(crate) fn validate_environment() -> Result<()> {
    match std::env::var("GEDK_IMPL") {
        Ok(value) => validate(&value),
        Err(std::env::VarError::NotPresent) => Ok(()),
        Err(error) => Err(PlatformError::InvalidArgument(format!(
            "GEDK_IMPL: {error}"
        ))),
    }
}

fn validate(value: &str) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for entry in value.split(',') {
        let Some((key, implementation)) = entry.split_once('=') else {
            return Err(invalid(entry, "expected seam=implementation"));
        };
        if !matches!(
            key,
            "text"
                | "a11y"
                | "headless"
                | "wayland"
                | "x11"
                | "freebsd"
                | "windows"
                | "macos"
                | "android"
                | "ios"
        ) {
            return Err(invalid(entry, "unknown seam"));
        }
        if !seen.insert(key) {
            return Err(invalid(entry, "duplicate seam"));
        }
        match implementation {
            "rust" => {}
            "cpp" => {
                return Err(invalid(
                    entry,
                    "C++ implementation has been retired; all seams are pure Rust",
                ));
            }
            _ => return Err(invalid(entry, "unknown implementation")),
        }
    }
    Ok(())
}

fn invalid(entry: &str, reason: &str) -> PlatformError {
    PlatformError::InvalidArgument(format!("GEDK_IMPL {entry:?}: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_accepts_rust_and_rejects_retired_cpp_or_malformed() {
        assert!(
            validate(
                "text=rust,a11y=rust,headless=rust,wayland=rust,x11=rust,windows=rust,macos=rust"
            )
            .is_ok()
        );
        assert!(validate("text=rust").is_ok());
        for value in [
            "",
            "text",
            "text=cpp",
            "headless=cpp",
            "headless=nope",
            "typo=rust",
            "text=rust,text=rust",
        ] {
            assert!(
                matches!(validate(value), Err(PlatformError::InvalidArgument(_))),
                "{value}"
            );
        }
    }
}

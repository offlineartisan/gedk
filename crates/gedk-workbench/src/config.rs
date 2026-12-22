use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::t3::{DEFAULT_MUTATION_TIMEOUT, DEFAULT_READ_TIMEOUT};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppConfig {
    pub t3_path: PathBuf,
    pub t3_home: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub metrics_enabled: bool,
    pub read_timeout: Duration,
    pub mutation_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Run(AppConfig),
    Help(String),
    Version(String),
}

impl AppConfig {
    pub fn from_env_and_args<I, S>(args: I) -> Result<CliAction, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut iter = args.into_iter().map(Into::into);
        let _bin = iter.next();

        let mut t3_override: Option<PathBuf> = None;

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    return Ok(CliAction::Help(usage_text()));
                }
                "-v" | "--version" => {
                    return Ok(CliAction::Version(format!(
                        "gedk {}",
                        env!("CARGO_PKG_VERSION")
                    )));
                }
                "--t3" => {
                    let val = iter
                        .next()
                        .ok_or_else(|| "--t3 requires a <path> argument".to_string())?;
                    if val.trim().is_empty() {
                        return Err("--t3 requires a non-empty <path>".to_string());
                    }
                    t3_override = Some(PathBuf::from(val));
                }
                other if other.starts_with("--t3=") => {
                    let val = &other["--t3=".len()..];
                    if val.trim().is_empty() {
                        return Err("--t3 requires a non-empty <path>".to_string());
                    }
                    t3_override = Some(PathBuf::from(val));
                }
                other => {
                    return Err(format!("unknown argument: {other}\n\n{}", usage_text()));
                }
            }
        }

        let t3_path = t3_override.unwrap_or_else(default_t3_path);
        let t3_home = env::var_os("T3CODE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let data_dir = default_data_dir();
        let metrics_enabled = env::var("GEDK_METRICS")
            .or_else(|_| env::var("BTV_APP_METRICS"))
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false);

        Ok(CliAction::Run(AppConfig {
            t3_path,
            t3_home,
            data_dir,
            metrics_enabled,
            read_timeout: DEFAULT_READ_TIMEOUT,
            mutation_timeout: DEFAULT_MUTATION_TIMEOUT,
        }))
    }

    /// Resolve the T3 runtime home directory (`$T3CODE_HOME` or `~/.t3`).
    pub fn t3_home_dir(&self) -> PathBuf {
        resolve_t3_home(self.t3_home.as_deref())
    }
}

/// Resolve the T3 runtime home directory from an explicit override, `$T3CODE_HOME`, or `~/.t3`.
pub fn resolve_t3_home(t3_home: Option<&Path>) -> PathBuf {
    if let Some(p) = t3_home {
        return p.to_path_buf();
    }
    if let Some(p) = env::var_os("T3CODE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir().join(".t3")
}

pub fn default_t3_path() -> PathBuf {
    if let Some(p) = env::var_os("T3CODE_CLI_PATH").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir().join(".t3/bin/t3")
}

pub fn default_data_dir() -> PathBuf {
    if let Some(p) = env::var_os("GEDK_DATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = env::var_os("BTV_DATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    home_dir().join(".local/share/btv")
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn usage_text() -> String {
    "\
Usage: gedk [OPTIONS]

Garden of Eden Development Kit (GEDK) — standalone gedk Workbench.

Options:
  --t3 <path>     Path to the t3 CLI binary (default: $T3CODE_CLI_PATH or ~/.t3/bin/t3)
  -h, --help      Show this help text
  -v, --version   Show version information

Environment:
  T3CODE_CLI_PATH   Default path to the t3 CLI binary
  T3CODE_HOME       Passed through to t3 (runtime data directory)
  GEDK_DATA         Override data directory (falls back to $BTV_DATA or ~/.local/share/btv)
  GEDK_METRICS      Set to 1 to print first frame time, peak memory, waits and frame counts"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_t3_flag() {
        let action = AppConfig::from_env_and_args(["gedk", "--t3", "/usr/local/bin/fake-t3"])
            .expect("parse args");
        match action {
            CliAction::Run(cfg) => {
                assert_eq!(cfg.t3_path, PathBuf::from("/usr/local/bin/fake-t3"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn parses_equals_syntax() {
        let action = AppConfig::from_env_and_args(["gedk", "--t3=/tmp/t3"]).expect("parse args");
        match action {
            CliAction::Run(cfg) => {
                assert_eq!(cfg.t3_path, PathBuf::from("/tmp/t3"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn parses_help_and_version() {
        assert!(matches!(
            AppConfig::from_env_and_args(["gedk", "--help"]).unwrap(),
            CliAction::Help(_)
        ));
        assert!(matches!(
            AppConfig::from_env_and_args(["gedk", "--version"]).unwrap(),
            CliAction::Version(ref v) if v.starts_with("gedk ")
        ));
    }

    #[test]
    fn rejects_unknown_flag() {
        let err = AppConfig::from_env_and_args(["gedk", "--bogus"]).unwrap_err();
        assert!(err.contains("unknown argument"));
    }
}

//! Records the source commit so `gedk-fx --version` (short) and `gedk-fx --commit` (full) can
//! report it. Pins compare against it.

use std::process::Command;

fn main() {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let commit = std::env::var("GEDK_FX_GIT_COMMIT")
        .ok()
        .or_else(|| git(&["rev-parse", "HEAD"]));
    let rev = std::env::var("GEDK_FX_GIT_REV")
        .ok()
        .or_else(|| commit.as_ref().map(|c| c.chars().take(7).collect()));
    println!(
        "cargo:rustc-env=GEDK_FX_GIT_REV={}",
        rev.unwrap_or_else(|| "unknown".into())
    );
    println!(
        "cargo:rustc-env=GEDK_FX_GIT_COMMIT={}",
        commit.unwrap_or_else(|| "unknown".into())
    );
    println!("cargo:rerun-if-env-changed=GEDK_FX_GIT_REV");
    println!("cargo:rerun-if-env-changed=GEDK_FX_GIT_COMMIT");
    let head = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.git/HEAD");
    if head.exists() {
        println!("cargo:rerun-if-changed={}", head.display());
        // On a branch, HEAD names the branch, and the branch file moves with each commit.
        if let Some(branch) = std::fs::read_to_string(&head)
            .ok()
            .and_then(|text| text.strip_prefix("ref: ").map(|r| r.trim().to_string()))
        {
            let file = head.with_file_name(branch);
            if file.exists() {
                println!("cargo:rerun-if-changed={}", file.display());
            }
        }
    }
}

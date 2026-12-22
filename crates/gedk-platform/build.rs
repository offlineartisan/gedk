use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FNV1A_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV1A_PRIME: u64 = 0x100000001b3;

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

fn collect_rs_files(
    dir: &Path,
    rel_dir: &str,
    dirs: &mut Vec<String>,
    files: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    dirs.push(rel_dir.to_string());
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let rel_path = format!("{rel_dir}/{name}");
        if path.is_dir() {
            collect_rs_files(&path, &rel_path, dirs, files)?;
        } else if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("rs") {
            files.push((rel_path, path));
        }
    }
    Ok(())
}

fn main() {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by Cargo"),
    );

    let mut dirs = Vec::new();
    let mut files = vec![("Cargo.toml".to_string(), manifest_dir.join("Cargo.toml"))];
    collect_rs_files(&manifest_dir.join("src"), "src", &mut dirs, &mut files)
        .expect("failed to walk gedk-platform/src");

    files.sort_by(|a, b| a.0.cmp(&b.0));
    dirs.sort();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    for dir in &dirs {
        println!("cargo:rerun-if-changed={dir}");
    }
    for (rel_path, _) in &files {
        if rel_path != "Cargo.toml" {
            println!("cargo:rerun-if-changed={rel_path}");
        }
    }

    let mut source_hash_state = FNV1A_OFFSET_BASIS;
    for (rel_path, full_path) in &files {
        let bytes = fs::read(full_path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", full_path.display()));
        source_hash_state = fnv1a_update(source_hash_state, rel_path.as_bytes());
        source_hash_state = fnv1a_update(source_hash_state, &[0]);
        source_hash_state = fnv1a_update(source_hash_state, &(bytes.len() as u64).to_le_bytes());
        source_hash_state = fnv1a_update(source_hash_state, &bytes);
        source_hash_state = fnv1a_update(source_hash_state, &[0xff]);
    }
    let source_hash = format!("{source_hash_state:016x}");

    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let rustc_output = Command::new(&rustc)
        .arg("--version")
        .output()
        .expect("failed to run rustc --version");
    assert!(
        rustc_output.status.success(),
        "rustc --version exited with status {}",
        rustc_output.status
    );
    let rustc_version = String::from_utf8(rustc_output.stdout)
        .expect("rustc --version output was not valid UTF-8")
        .trim()
        .to_string();

    let target = env::var("TARGET").unwrap_or_default();
    let mut features: Vec<(String, String)> = env::vars()
        .filter(|(k, _)| k.starts_with("CARGO_FEATURE_"))
        .collect();
    features.sort_by(|a, b| a.0.cmp(&b.0));

    let mut env_hash_state = FNV1A_OFFSET_BASIS;
    env_hash_state = fnv1a_update(env_hash_state, source_hash.as_bytes());
    env_hash_state = fnv1a_update(env_hash_state, &[0]);
    env_hash_state = fnv1a_update(env_hash_state, target.as_bytes());
    env_hash_state = fnv1a_update(env_hash_state, &[0]);
    env_hash_state = fnv1a_update(env_hash_state, rustc_version.as_bytes());
    env_hash_state = fnv1a_update(env_hash_state, &[0]);
    for (k, v) in &features {
        env_hash_state = fnv1a_update(env_hash_state, k.as_bytes());
        env_hash_state = fnv1a_update(env_hash_state, b"=");
        env_hash_state = fnv1a_update(env_hash_state, v.as_bytes());
        env_hash_state = fnv1a_update(env_hash_state, &[0]);
    }
    let build_id = format!("{source_hash}-{env_hash_state:016x}");

    println!("cargo:rustc-env=GEDK_PLATFORM_SOURCE_HASH={source_hash}");
    println!("cargo:rustc-env=GEDK_PLATFORM_BUILD_ID={build_id}");
    println!("cargo:rustc-env=GEDK_RUSTC_VERSION={rustc_version}");
}

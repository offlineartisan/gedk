//! Persistent shared CMake `FetchContent` cache for `clap-wrapper` and SDKs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{PluginBuildError, run_checked, write_if_changed};

pub const CLAP_SDK_REPO: &str = "https://github.com/free-audio/clap.git";
pub const CLAP_SDK_TAG: &str = "1.2.10";
pub const CLAP_WRAPPER_REPO: &str = "https://github.com/free-audio/clap-wrapper.git";
pub const CLAP_WRAPPER_TAG: &str = "v0.18.0";
pub const AUDIOUNIT_SDK_REPO: &str = "https://github.com/apple/AudioUnitSDK.git";
pub const AUDIOUNIT_SDK_TAG: &str = "AudioUnitSDK-1.1.0";

/// Paths to cached SDK source trees under `<cache_dir>/deps`.
#[derive(Debug, Clone)]
pub struct CachedWrapperDeps {
    pub deps_dir: PathBuf,
    pub clap_sdk_src: PathBuf,
    pub clap_wrapper_src: PathBuf,
    pub audiounit_sdk_src: Option<PathBuf>,
}

/// Ensures `clap-wrapper` and required SDK sources exist under `deps_dir`,
/// downloading each once via CMake `FetchContent` (`FETCHCONTENT_BASE_DIR`)
/// under a cross-process directory lock so parallel builds and tests never race.
pub fn ensure_clap_wrapper_deps(
    deps_dir: &Path,
    need_au: bool,
) -> Result<CachedWrapperDeps, PluginBuildError> {
    fs::create_dir_all(deps_dir).map_err(|e| {
        PluginBuildError::Io(format!("failed to create {}: {e}", deps_dir.display()))
    })?;

    let clap_sdk_src = deps_dir.join("clap_sdk-src");
    let clap_wrapper_src = deps_dir.join("clap_wrapper-src");
    let audiounit_sdk_src = deps_dir.join("audiounitsdk-src");

    let have_all = |au: bool| -> bool {
        let base_ok = clap_sdk_src.join("include/clap/clap.h").is_file()
            && clap_wrapper_src.join("CMakeLists.txt").is_file();
        let au_ok = !au
            || audiounit_sdk_src
                .join("src/AudioUnitSDK/AUBase.cpp")
                .is_file();
        base_ok && au_ok
    };

    if !have_all(need_au) {
        let _lock = acquire_dir_lock(&deps_dir.join(".gedk-fetch.lock"), Duration::from_secs(600))?;
        if !have_all(need_au) {
            populate_deps_via_fetchcontent(deps_dir, need_au)?;
        }
    }

    Ok(CachedWrapperDeps {
        deps_dir: deps_dir.to_path_buf(),
        clap_sdk_src,
        clap_wrapper_src,
        audiounit_sdk_src: need_au.then_some(audiounit_sdk_src),
    })
}

fn populate_deps_via_fetchcontent(deps_dir: &Path, need_au: bool) -> Result<(), PluginBuildError> {
    let fetch_src = deps_dir.join(".fetch-project");
    let fetch_build = deps_dir.join(".fetch-build");
    fs::create_dir_all(&fetch_src).map_err(|e| {
        PluginBuildError::Io(format!("failed to create {}: {e}", fetch_src.display()))
    })?;

    let cmake_script = format!(
        r#"cmake_minimum_required(VERSION 3.20)
project(gedk_fx_fetch_wrapper_deps LANGUAGES NONE)
if(POLICY CMP0169)
  cmake_policy(SET CMP0169 OLD)
endif()
include(FetchContent)
set(FETCHCONTENT_QUIET OFF)
set(FETCHCONTENT_UPDATES_DISCONNECTED ON)

FetchContent_Declare(clap_sdk
  GIT_REPOSITORY "{CLAP_SDK_REPO}"
  GIT_TAG "{CLAP_SDK_TAG}"
  GIT_SHALLOW TRUE
)
FetchContent_Declare(clap_wrapper
  GIT_REPOSITORY "{CLAP_WRAPPER_REPO}"
  GIT_TAG "{CLAP_WRAPPER_TAG}"
  GIT_SHALLOW TRUE
)
FetchContent_GetProperties(clap_sdk)
if(NOT clap_sdk_POPULATED)
  FetchContent_Populate(clap_sdk)
endif()
FetchContent_GetProperties(clap_wrapper)
if(NOT clap_wrapper_POPULATED)
  FetchContent_Populate(clap_wrapper)
endif()

option(GEDK_FX_FETCH_AU "Fetch AudioUnitSDK" OFF)

if(GEDK_FX_FETCH_AU)
  FetchContent_Declare(audiounitsdk
    GIT_REPOSITORY "{AUDIOUNIT_SDK_REPO}"
    GIT_TAG "{AUDIOUNIT_SDK_TAG}"
    GIT_SHALLOW TRUE
  )
  FetchContent_GetProperties(audiounitsdk)
  if(NOT audiounitsdk_POPULATED)
    FetchContent_Populate(audiounitsdk)
  endif()
endif()
"#
    );

    write_if_changed(&fetch_src.join("CMakeLists.txt"), &cmake_script)?;

    let mut cmd = Command::new("cmake");
    cmd.arg("-S")
        .arg(&fetch_src)
        .arg("-B")
        .arg(&fetch_build)
        .arg(format!("-DFETCHCONTENT_BASE_DIR={}", deps_dir.display()))
        .arg(format!(
            "-DGEDK_FX_FETCH_AU={}",
            if need_au { "ON" } else { "OFF" }
        ));
    run_checked(&mut cmd, "cmake fetch clap-wrapper dependencies")
}

const LOCK_OWNER_FILE: &str = "owner.txt";
const DEFAULT_STALE_LOCK_AGE: Duration = Duration::from_secs(900);

pub(crate) struct DirLock(PathBuf);

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join(LOCK_OWNER_FILE));
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) fn acquire_dir_lock(
    lock_path: &Path,
    timeout: Duration,
) -> Result<DirLock, PluginBuildError> {
    acquire_dir_lock_with_stale_age(lock_path, timeout, DEFAULT_STALE_LOCK_AGE)
}

pub(crate) fn acquire_dir_lock_with_stale_age(
    lock_path: &Path,
    timeout: Duration,
    stale_after: Duration,
) -> Result<DirLock, PluginBuildError> {
    let deadline = Instant::now() + timeout;
    loop {
        match fs::create_dir(lock_path) {
            Ok(()) => {
                let now = unix_now_secs();
                let meta = format!("pid={}\ntimestamp={now}\n", std::process::id());
                let _ = fs::write(lock_path.join(LOCK_OWNER_FILE), meta);
                return Ok(DirLock(lock_path.to_path_buf()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_lock_stale(lock_path, stale_after) {
                    let _ = fs::remove_dir_all(lock_path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(PluginBuildError::Io(format!(
                        "timed out waiting for dependency cache lock {}",
                        lock_path.display()
                    )));
                }
                thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                return Err(PluginBuildError::Io(format!(
                    "failed to acquire cache lock {}: {e}",
                    lock_path.display()
                )));
            }
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn is_lock_stale(lock_path: &Path, stale_after: Duration) -> bool {
    let now = unix_now_secs();
    if let Ok(text) = fs::read_to_string(lock_path.join(LOCK_OWNER_FILE)) {
        let mut pid: Option<u32> = None;
        let mut ts: Option<u64> = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("pid=") {
                pid = rest.trim().parse::<u32>().ok();
            } else if let Some(rest) = line.strip_prefix("timestamp=") {
                ts = rest.trim().parse::<u64>().ok();
            }
        }
        if let Some(owner_pid) = pid
            && !is_process_alive(owner_pid)
        {
            return true;
        }
        if let Some(lock_ts) = ts
            && now.saturating_sub(lock_ts) >= stale_after.as_secs()
        {
            return true;
        }
        return false;
    }

    // No owner metadata file yet: recover only if the lock directory itself is older than stale_after.
    if let Ok(meta) = fs::metadata(lock_path)
        && let Ok(modified) = meta.modified()
        && let Ok(age) = SystemTime::now().duration_since(modified)
    {
        return age >= stale_after;
    }
    false
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    // EPERM (1) means the process exists under another user.
    std::io::Error::last_os_error().raw_os_error() == Some(1)
}

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn GetExitCodeProcess(handle: *mut std::ffi::c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
    unsafe { CloseHandle(handle) };
    ok && code == STILL_ACTIVE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_lock_with_dead_pid_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join(".test.lock");
        fs::create_dir(&lock_path).expect("create stale lock dir");
        let now = unix_now_secs();
        fs::write(
            lock_path.join(LOCK_OWNER_FILE),
            format!("pid=999999\ntimestamp={now}\n"),
        )
        .expect("write owner");

        let guard = acquire_dir_lock_with_stale_age(
            &lock_path,
            Duration::from_secs(2),
            Duration::from_secs(600),
        )
        .expect("stale lock with dead PID must be recovered");
        let owner = fs::read_to_string(lock_path.join(LOCK_OWNER_FILE)).expect("read owner");
        assert!(
            owner.contains(&format!("pid={}", std::process::id())),
            "{owner}"
        );
        drop(guard);
        assert!(!lock_path.exists());
    }

    #[test]
    fn stale_lock_past_age_threshold_is_recovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join(".old.lock");
        fs::create_dir(&lock_path).expect("create old lock dir");
        let old_ts = unix_now_secs().saturating_sub(3600);
        fs::write(
            lock_path.join(LOCK_OWNER_FILE),
            format!("pid={}\ntimestamp={old_ts}\n", std::process::id()),
        )
        .expect("write owner");

        let guard = acquire_dir_lock_with_stale_age(
            &lock_path,
            Duration::from_secs(2),
            Duration::from_secs(60),
        )
        .expect("expired lock must be recovered");
        drop(guard);
        assert!(!lock_path.exists());
    }

    #[test]
    fn live_lock_is_not_stolen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join(".live.lock");
        let _live = acquire_dir_lock_with_stale_age(
            &lock_path,
            Duration::from_secs(2),
            Duration::from_secs(600),
        )
        .expect("acquire live lock");

        let second = acquire_dir_lock_with_stale_age(
            &lock_path,
            Duration::from_millis(150),
            Duration::from_secs(600),
        );
        assert!(second.is_err(), "live lock must not be stolen");
    }
}

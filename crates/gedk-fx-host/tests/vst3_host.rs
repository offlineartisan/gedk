use std::fs;

use gedk_fx_host::{HostError, LoadedPlugin};

#[test]
fn invalid_vst3_paths_return_structured_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let missing = tmp.path().join("missing.vst3");
    assert!(matches!(
        LoadedPlugin::load(&missing),
        Err(HostError::BundleNotFound(_))
    ));

    let corrupt = tmp.path().join("corrupt.vst3");
    fs::write(&corrupt, b"not a vst3 library").unwrap();
    assert!(matches!(
        LoadedPlugin::load(&corrupt),
        Err(HostError::LibraryLoad { .. })
    ));

    let empty_bundle = tmp.path().join("empty.vst3");
    fs::create_dir_all(empty_bundle.join("Contents/MacOS")).unwrap();
    assert!(matches!(
        LoadedPlugin::load(&empty_bundle),
        Err(HostError::BundleNotFound(_))
    ));
}

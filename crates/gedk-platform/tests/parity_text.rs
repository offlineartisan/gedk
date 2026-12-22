mod parity;

use std::fs;
use std::time::Duration;

use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformError, TextDirection,
};
use parity::{Capture, Channel, ExpectedDivergence, Fonts, Plan, Session, Tolerances};
use serde_json::json;

const SCENARIO: &str = "cpp_text_capture_and_replay";
const TIMEOUT: Duration = Duration::from_secs(60);

fn headless_plan() -> Plan {
    Plan::new(gedk_platform::testing::default_seam_implementations(
        Backend::Headless,
        false,
    ))
    .unwrap()
}

fn config() -> PlatformConfig {
    PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        ..Default::default()
    }
}

fn capture_text() -> Capture {
    let mut app = PlatformApp::new(config()).expect("headless bootstrap");
    let identity = app.testing().seam_implementations().into();

    let mut capture = Capture::new(
        SCENARIO,
        identity,
        "shape;word-breaks;grapheme-breaks;glyphs;metrics;raster;editing;wrap;corpus-v3;analytic-masks",
    );
    let mut windows = parity::StructuralIds::new("window");
    windows
        .register(gedk_platform::WindowId::PRIMARY)
        .unwrap();
    capture.record(
        "context/window",
        Channel::Exact,
        json!(
            windows
                .identity(&gedk_platform::WindowId::PRIMARY)
                .unwrap()
        ),
    );
    let mut fonts = Fonts::new();
    let mut text = app.text_engine();
    for (name, font, input, direction, language) in [
        (
            "latin",
            NotoFont::Latin,
            "fi fl office Cafe\u{301}",
            TextDirection::Ltr,
            "en",
        ),
        (
            "arabic",
            NotoFont::Arabic,
            "مرحبا",
            TextDirection::Rtl,
            "ar",
        ),
        ("hebrew", NotoFont::Hebrew, "שלום", TextDirection::Rtl, "he"),
    ] {
        let bytes =
            load_noto_font_bytes(font).expect("font fixture must exist; never skip a child");
        let id = text.load_font_bytes(&bytes).unwrap();
        assert!(
            fonts.identity(id).is_err(),
            "unregistered FontId must fail capture"
        );
        let font_identity = fonts.register(&mut capture, id, bytes, 0);
        let shaped = text
            .shape_text(input, id, 24, direction, Some(language), Some("liga=1"))
            .unwrap();
        capture.record(
            format!("{name}/input"),
            Channel::Exact,
            json!([
                input,
                font_identity,
                24,
                language,
                "liga=1",
                format!("{direction:?}")
            ]),
        );
        capture.record(
            format!("{name}/words"),
            Channel::Exact,
            json!(shaped.word_breaks().unwrap()),
        );
        capture.record(
            format!("{name}/graphemes"),
            Channel::Exact,
            json!(shaped.grapheme_breaks().unwrap()),
        );
        let glyphs = shaped.glyphs().unwrap();
        assert!(!glyphs.is_empty() && glyphs.iter().all(|g| g.glyph_index != 0));
        for (index, glyph) in glyphs.iter().enumerate() {
            let font = fonts
                .identity(glyph.font_id)
                .expect("unknown font is a capture error");
            capture.record(
                format!("{name}/glyph/{index}/identity"),
                Channel::Exact,
                json!([
                    font,
                    glyph.glyph_index,
                    glyph.font_size,
                    glyph.start,
                    glyph.end,
                    glyph.count,
                    glyph.repeat,
                    glyph.flags
                ]),
            );
            capture.record(
                format!("{name}/glyph/{index}/position"),
                Channel::Geometry,
                json!([glyph.x_off, glyph.y_off, glyph.advance]),
            );
        }
        capture.record(
            format!("{name}/metrics"),
            Channel::Geometry,
            json!(shaped.metrics().unwrap()),
        );
        let glyph = &glyphs[0];
        let bitmap = text
            .rasterize_glyph(glyph.font_id, glyph.font_size as u32, glyph.glyph_index)
            .unwrap()
            .expect("visible first glyph");
        assert!(bitmap.width > 0 && bitmap.height > 0 && bitmap.pixels.iter().any(|b| *b != 0));
        capture.record(
            format!("{name}/raster/key"),
            Channel::Exact,
            json!([font_identity, glyph.glyph_index, glyph.font_size]),
        );
        capture.bitmap(format!("{name}/raster/first-visible"), bitmap);
    }
    capture_extended(&mut capture, &mut fonts, &mut text, app.testing());
    // No pump or wall-clock window: all observations follow a fixed synchronous operation list.
    capture
}

#[test]
fn cpp_text_capture_and_replay() {
    if parity::is_child(SCENARIO) {
        capture_text().write(&parity::child_dir()).unwrap();
        return;
    }
    let mut session = Session::new(SCENARIO);
    #[cfg(target_os = "linux")]
    fs::write(
        session.dir.join("fonts.conf"),
        format!(
            r#"<?xml version="1.0"?><!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd"><fontconfig><dir>/usr/share/fonts/noto</dir><dir>/usr/share/fonts/noto-cjk</dir><cachedir>{}</cachedir><alias><family>sans-serif</family><prefer><family>Noto Sans</family></prefer></alias></fontconfig>"#,
            session.dir.join("font-cache").display()
        ),
    )
    .unwrap();
    let candidate = session.run(SCENARIO, &headless_plan(), TIMEOUT).unwrap();
    let tolerance = Tolerances::default();
    let expected = text_divergences();

    // Pure-Rust bundle round-trip and self-replay.
    let bundle = session.dir.join("replay");
    candidate.write(&bundle).unwrap();
    let replay = Capture::read(&bundle).unwrap();
    assert_eq!(replay.implementation, parity::headless_identity());
    parity::verdict(
        &parity::compare(&replay, &candidate, &tolerance).unwrap(),
        &[],
    )
    .unwrap();

    // If an external oracle bundle is supplied via OKIT_PARITY_REPLAY, replay against it.
    if let Some(replay_path) = std::env::var_os("OKIT_PARITY_REPLAY") {
        let frozen = Capture::read(std::path::Path::new(&replay_path)).unwrap();
        let verdict = parity::verdict(
            &parity::compare(&frozen, &candidate, &tolerance).unwrap(),
            &expected,
        )
        .unwrap();
        assert_eq!(verdict, if expected.is_empty() { "PASS" } else { "XFAIL" });

        let masks: Vec<_> = frozen
            .records
            .iter()
            .filter(|r| r.id.ends_with("/exact-mask"))
            .collect();
        assert_eq!(masks.len(), 384, "complete ASCII and COLR mask corpus");
        let different = masks
            .iter()
            .filter(|r| {
                candidate
                    .records
                    .iter()
                    .find(|c| c.id == r.id)
                    .is_none_or(|c| c.value != r.value)
            })
            .count();
        assert_eq!(different, 0);
        println!("METRIC analytic_exact_masks {}", masks.len());
        println!("METRIC analytic_different_masks {different}");
    } else {
        let _ = &expected;
        let masks = candidate
            .records
            .iter()
            .filter(|r| r.id.ends_with("/exact-mask"))
            .count();
        assert_eq!(masks, 384, "complete ASCII and COLR mask corpus");
    }

    if let Some(path) = std::env::var_os("OKIT_PARITY_EXPORT") {
        fs::create_dir(&path).expect("export destination must not already exist");
        candidate.write(std::path::Path::new(&path)).unwrap();
    }
    println!("Pure-Rust text capture and bundle integrity passed");
    session.finish();
}

fn fixture() -> Capture {
    let mut capture = Capture::new(
        "harness_child",
        parity::headless_identity(),
        "fixed-script-v1",
    );
    capture.record(
        "window/0/event/0",
        Channel::Exact,
        json!({"kind":"KeyDown", "key":65}),
    );
    capture.record("font/cluster/0/advance", Channel::Geometry, json!(10.0));
    capture
}

// An exact child entry point, also safe to run normally: parents construct no PlatformApp.
#[test]
fn harness_child() {
    if !parity::is_child("harness_child") {
        return;
    }
    let mode = std::env::var("OKIT_PARITY_FAULT").unwrap_or_default();
    if mode.is_empty() {
        assert!(
            std::env::var_os("OKIT_PARITY_FAULT").is_none(),
            "normal runner must clear inherited fault state"
        );
    }
    match mode.as_str() {
        "missing" => return,
        "crash" => panic!("deliberate child panic"),
        "hang" => loop {
            std::thread::park();
        },
        "bootstrap" => {
            assert!(matches!(
                PlatformApp::new(config()),
                Err(PlatformError::InvalidArgument(_))
            ));
            fs::write(
                parity::child_dir().join("rejection.json"),
                serde_json::to_vec(&json!({
                    "selection":std::env::var("GEDK_IMPL").unwrap(),"error":"InvalidArgument"
                }))
                .unwrap(),
            )
            .unwrap();
            panic!("unlanded or malformed selection rejected before bootstrap");
        }
        "partial" => {
            fs::write(parity::child_dir().join("capture.json.tmp"), "{}").unwrap();
            return;
        }
        "malformed" => {
            fs::write(parity::child_dir().join("capture.json"), "{}").unwrap();
            return;
        }
        _ => {}
    }
    let mut capture = fixture();
    if mode == "wrong-identity" {
        let mut encoded = serde_json::to_value(&capture).unwrap();
        encoded["implementation"]["text"] = json!("cpp");
        capture = serde_json::from_value(encoded).unwrap();
    }
    capture.write(&parity::child_dir()).unwrap();
    if mode == "capture-then-crash" {
        panic!("exit must be checked even with capture");
    }
}

#[test]
fn subprocess_failures_cannot_pass_vacuously() {
    let mut session = Session::new("failure_paths");
    let capture = session
        .run("harness_child", &headless_plan(), TIMEOUT)
        .unwrap();
    assert!(
        parity::compare(&capture, &fixture(), &Tolerances::default())
            .unwrap()
            .is_empty()
    );
    for (test, fault, expected) in [
        ("no_such_exact_test", "", "MISSING_OR_INVALID_CAPTURE"),
        ("harness_child", "missing", "MISSING_OR_INVALID_CAPTURE"),
        ("harness_child", "partial", "MISSING_OR_INVALID_CAPTURE"),
        ("harness_child", "malformed", "missing field"),
        ("harness_child", "crash", "CHILD_CRASHED"),
        ("harness_child", "capture-then-crash", "CHILD_CRASHED"),
        ("harness_child", "wrong-identity", "WRONG_IMPLEMENTATION"),
        ("harness_child", "hang", "CHILD_TIMEOUT"),
    ] {
        let timeout = if fault == "hang" {
            Duration::from_millis(100)
        } else {
            TIMEOUT
        };
        let error = session
            .probe_fault(test, &headless_plan(), fault, timeout)
            .unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("diagnostics:"));
        let dir = session.dir.join(format!(
            "run-{}",
            fs::read_dir(&session.dir).unwrap().count() - 1
        ));
        assert!(dir.join("stdout.log").exists() && dir.join("stderr.log").exists());
        if fault == "crash" {
            assert!(
                fs::read_to_string(dir.join("stderr.log"))
                    .unwrap()
                    .contains("deliberate child panic")
            );
        }
    }
    for selection in [
        "x11=cpp",
        "macos=cpp",
        "typo=rust",
        "text=nope",
        "text=rust,text=rust",
    ] {
        let error = session.probe_rejected_selection(
            "harness_child",
            &headless_plan(),
            selection,
            "bootstrap",
        );
        assert!(error.contains("CHILD_CRASHED"), "{error}");
    }
    // Deliberate fault artifacts were inspected above; unexpected failures keep the session.
    session.finish();
}

#[test]
fn comparison_failures_tolerances_and_xpass() {
    let mut windows = parity::StructuralIds::new("window");
    assert_eq!(windows.register(900).unwrap(), "window/0");
    assert_eq!(windows.register(2).unwrap(), "window/1");
    assert_eq!(windows.identity(&2).unwrap(), "window/1");
    assert!(windows.identity(&42).is_err());
    assert!(windows.register(900).is_err());
    let root = parity::node_path("", "Window", 0);
    assert_eq!(parity::node_path(&root, "Button", 1), "/Window#0/Button#1");
    assert_ne!(
        parity::node_path(&root, "Button", 0),
        parity::node_path(&root, "Button", 1)
    );
    assert_ne!(
        parity::node_path(&root, "Group/Button", 0),
        parity::node_path(&parity::node_path(&root, "Group", 0), "Button", 0)
    );
    let oracle = fixture();
    let tolerance = Tolerances::default();
    let mut candidate = oracle.clone();
    candidate.records[1].value = json!(10.0 + 1.0 / 64.0);
    assert!(
        parity::compare(&oracle, &candidate, &tolerance)
            .unwrap()
            .is_empty()
    );
    candidate.records[1].value = json!(10.1);
    let diffs = parity::compare(&oracle, &candidate, &tolerance).unwrap();
    let expected = [ExpectedDivergence {
        id: "test-only-advance",
        channel: Channel::Geometry,
        record_id: "font/cluster/0/advance",
        reason: "exercise the narrow matcher",
        ticket: "harness failure-path check",
    }];
    assert_eq!(parity::verdict(&diffs, &expected).unwrap(), "XFAIL");
    assert!(
        parity::verdict(&[], &expected)
            .unwrap_err()
            .contains("XPASS")
    );
    let mut varied = diffs.clone();
    varied[0].oracle = json!(10.2);
    varied[0].candidate = json!(10.5);
    assert_eq!(parity::verdict(&varied, &expected).unwrap(), "XFAIL");
    let mut duplicate = expected[0].clone();
    duplicate.id = "different-entry-same-observation";
    assert!(
        parity::verdict(&diffs, &[expected[0].clone(), duplicate])
            .unwrap_err()
            .contains("duplicate")
    );
    let mut empty = expected[0].clone();
    empty.record_id = " ";
    assert!(parity::verdict(&diffs, &[empty]).is_err());
    let mut extra = diffs.clone();
    let mut unexpected = diffs[0].clone();
    unexpected.id = "unrelated/cluster".into();
    extra.push(unexpected);
    assert!(
        parity::verdict(&extra, &expected)
            .unwrap_err()
            .contains("DIVERGED")
    );
    let mut wrong_channel = diffs.clone();
    wrong_channel[0].channel = Channel::Bounds;
    assert!(parity::verdict(&wrong_channel, &expected).is_err());
    let mut unrelated = diffs.clone();
    unrelated[0].id = "another-cluster".into();
    assert!(parity::verdict(&unrelated, &expected).is_err());
    let calls = std::cell::Cell::new(0);
    assert_eq!(
        parity::evaluate(&oracle, &oracle, &tolerance, &[], false, || {
            calls.set(calls.get() + 1);
            Ok(oracle.clone())
        })
        .unwrap(),
        "PASS"
    );
    assert_eq!(calls.get(), 0, "green is lazy");
    assert!(
        parity::evaluate(&oracle, &candidate, &tolerance, &[], false, || {
            calls.set(calls.get() + 1);
            Ok(oracle.clone())
        })
        .unwrap_err()
        .contains("DIVERGED")
    );
    assert_eq!(calls.get(), 1);
    assert!(
        parity::evaluate(&oracle, &candidate, &tolerance, &[], false, || Ok(
            candidate.clone()
        ))
        .unwrap_err()
        .contains("ORACLE_UNSTABLE")
    );
    parity::evaluate(&oracle, &oracle, &tolerance, &[], true, || {
        calls.set(calls.get() + 1);
        Ok(oracle.clone())
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    candidate = oracle.clone();
    candidate.records.push(candidate.records[0].clone());
    assert!(
        parity::compare(&oracle, &candidate, &tolerance).is_err(),
        "duplicate structural id rejected"
    );
    candidate.records.last_mut().unwrap().id = "window/0/event/1".into();
    assert!(
        parity::verdict(
            &parity::compare(&oracle, &candidate, &tolerance).unwrap(),
            &[]
        )
        .is_err(),
        "duplicate event fails even with new sequence index"
    );
    candidate = oracle.clone();
    candidate.records[1].value = json!([null]);
    assert!(parity::compare(&oracle, &candidate, &tolerance).is_err());
    candidate = oracle.clone();
    candidate.records.swap(0, 1);
    assert!(
        !parity::compare(&oracle, &candidate, &tolerance)
            .unwrap()
            .is_empty()
    );
    let override_ = Tolerances {
        geometry: 1.0,
        ..tolerance.clone()
    };
    assert!(override_.validate().is_err());
    assert!(
        Tolerances {
            reason: Some("explicit test override".into()),
            ..override_
        }
        .validate()
        .is_ok()
    );
    assert!(
        Tolerances {
            geometry: 0.0,
            ..tolerance
        }
        .validate()
        .is_err()
    );
}

#[test]
fn bundle_integrity_and_raster_limits() {
    let mut oracle = fixture();
    let bitmap = gedk_platform::GlyphBitmap {
        format: gedk_platform::GlyphFormat::A8,
        width: 100,
        height: 1,
        offset_x: 0.0,
        offset_y: 0.0,
        pixels: vec![100; 100],
    };
    oracle.bitmap("font/glyph/1/size/24".into(), bitmap);
    let mut session = Session::new("bundle_integrity");
    let original = session.dir.join("original");
    oracle.write(&original).unwrap();
    assert!(
        oracle
            .write(&original)
            .unwrap_err()
            .contains("already published")
    );
    // Modify through the wire format and regenerate the bundle's digest honestly.
    let changed = |value: u8, count: usize| {
        let mut c = fixture();
        let mut pixels = vec![100; 100];
        pixels[..count].fill(value);
        c.bitmap(
            "font/glyph/1/size/24".into(),
            gedk_platform::GlyphBitmap {
                format: gedk_platform::GlyphFormat::A8,
                width: 100,
                height: 1,
                offset_x: 0.0,
                offset_y: 0.0,
                pixels,
            },
        );
        c
    };
    let tolerance = Tolerances::default();
    assert!(
        parity::compare(&oracle, &changed(109, 2), &tolerance)
            .unwrap()
            .is_empty()
    );
    assert!(
        !parity::compare(&oracle, &changed(109, 3), &tolerance)
            .unwrap()
            .is_empty()
    );
    assert!(
        !parity::compare(&oracle, &changed(165, 1), &tolerance)
            .unwrap()
            .is_empty()
    );
    let raster_expected = [ExpectedDivergence {
        id: "test-only-raster",
        channel: Channel::TextRaster,
        record_id: "font/glyph/1/size/24",
        reason: "exercise structural raster matching",
        ticket: "harness failure-path check",
    }];
    assert_eq!(
        parity::verdict(
            &parity::compare(&oracle, &changed(109, 3), &tolerance).unwrap(),
            &raster_expected
        )
        .unwrap(),
        "XFAIL"
    );
    assert_eq!(
        parity::verdict(
            &parity::compare(&oracle, &changed(165, 1), &tolerance).unwrap(),
            &raster_expected
        )
        .unwrap(),
        "XFAIL"
    );
    let mut frame = oracle.clone();
    frame.bitmaps[0].channel = Channel::Frame;
    let mut frame_candidate = changed(102, 1);
    frame_candidate.bitmaps[0].channel = Channel::Frame;
    assert!(
        !parity::compare(&frame, &frame_candidate, &tolerance)
            .unwrap()
            .is_empty()
    );
    fs::write(original.join("bitmap-0.bin"), b"truncated").unwrap();
    assert!(Capture::read(&original).is_err());
    let mut wire = serde_json::to_value(&oracle).unwrap();
    wire["bitmaps"][0]["asset"]["file"] = json!("../escape");
    fs::write(
        original.join("capture.json"),
        serde_json::to_vec(&wire).unwrap(),
    )
    .unwrap();
    assert!(Capture::read(&original).unwrap_err().contains("filename"));
    // Run a fresh child after all faults: parent state remains free of PlatformApp lifecycle.
    session
        .run("harness_child", &headless_plan(), TIMEOUT)
        .unwrap();
    session.finish();
}

#[test]
fn typed_plans_and_accessibility_metadata() {
    use gedk_platform::testing::{Implementation, default_seam_implementations};
    const TEST: &str = "typed_plans_and_accessibility_metadata";
    let expected = default_seam_implementations(Backend::Headless, true);
    let plan = Plan::new(expected).unwrap();
    if parity::is_child(TEST) {
        let mut app = PlatformApp::new(PlatformConfig {
            accessibility_mode: AccessibilityMode::Auto,
            ..config()
        })
        .unwrap();
        let actual = app.testing().seam_implementations().into();
        assert_eq!(plan.identity(), actual);
        let mut capture = Capture::new(TEST, actual, "bootstrap-complete-v1");
        capture.record("bootstrap", Channel::Exact, json!(true));
        capture.write(&parity::child_dir()).unwrap();
        return;
    }
    for backend in [
        Backend::Headless,
        Backend::Wayland,
        Backend::X11,
        Backend::Windows,
        Backend::MacOS,
    ] {
        let expected = default_seam_implementations(backend, false);
        assert_eq!(Plan::new(expected).unwrap().identity(), expected.into());
    }
    assert!(Plan::new(default_seam_implementations(Backend::Auto, false)).is_err());
    let mut rust_text = expected;
    rust_text.text = Implementation::Rust;
    assert!(Plan::new(rust_text).is_ok());
    let mut rust_headless = expected;
    rust_headless.display.1 = Implementation::Rust;
    assert!(Plan::new(rust_headless).is_ok());
    if cfg!(feature = "accessibility") {
        let mut rust_a11y = expected;
        rust_a11y.accessibility = Some(Implementation::Rust);
        assert!(Plan::new(rust_a11y).is_ok());
    }
    let mut retired = default_seam_implementations(Backend::Wayland, false);
    retired.display.1 = Implementation::Cpp;
    assert!(Plan::new(retired).unwrap_err().contains("NOT_COMPARABLE"));
    if !cfg!(feature = "accessibility") {
        let mut invalid = expected;
        invalid.accessibility = Some(Implementation::Rust);
        assert!(Plan::new(invalid).is_err());
    }
    let mut session = Session::new(TEST);
    session.run(TEST, &plan, TIMEOUT).unwrap();
    // A headless fixture must also fail against another explicitly expected protocol.
    let x11 = Plan::new(default_seam_implementations(Backend::X11, false)).unwrap();
    assert!(
        session
            .run("harness_child", &x11, TIMEOUT)
            .unwrap_err()
            .contains("WRONG_IMPLEMENTATION")
    );
    session.finish();
}

#[test]
fn invalid_capture_schema_is_rejected() {
    let mut session = Session::new("invalid_schema");
    let mut original = fixture();
    original.bitmap(
        "glyph/0".into(),
        gedk_platform::GlyphBitmap {
            format: gedk_platform::GlyphFormat::A8,
            width: 1,
            height: 1,
            offset_x: 0.0,
            offset_y: 0.0,
            pixels: vec![10],
        },
    );
    let dir = session.dir.join("bundle");
    original.write(&dir).unwrap();
    let valid = serde_json::to_value(&original).unwrap();
    let mut invalid = Vec::new();
    for field in ["text", "display", "accessibility"] {
        let mut wire = valid.clone();
        wire["implementation"][field] = json!("pretend");
        invalid.push(wire);
    }
    let mut wire = valid.clone();
    wire["implementation"]["backend"] = json!(" ");
    invalid.push(wire);
    for field in ["target", "extraction_manifest_sha256"] {
        let mut wire = valid.clone();
        wire[field] = json!("");
        invalid.push(wire);
    }
    let mut wire = valid.clone();
    wire["extraction_manifest_sha256"] = json!("z".repeat(64));
    invalid.push(wire);
    for channel in ["TextRaster", "Frame"] {
        let mut wire = valid.clone();
        wire["records"][0]["channel"] = json!(channel);
        invalid.push(wire);
    }
    let mut wire = valid.clone();
    wire["bitmaps"][0]["asset"]["id"] = json!(" ");
    invalid.push(wire);
    let mut wire = valid.clone();
    wire["bitmaps"][0]["id"] = json!("second-identity");
    invalid.push(wire);
    let mut wire = valid.clone();
    let mut duplicate = wire["bitmaps"][0].clone();
    duplicate["asset"]["file"] = json!("bitmap-duplicate.bin");
    fs::copy(dir.join("bitmap-0.bin"), dir.join("bitmap-duplicate.bin")).unwrap();
    wire["bitmaps"].as_array_mut().unwrap().push(duplicate);
    invalid.push(wire);
    for wire in invalid {
        fs::write(dir.join("capture.json"), serde_json::to_vec(&wire).unwrap()).unwrap();
        assert!(
            Capture::read(&dir).is_err(),
            "invalid schema accepted: {wire}"
        );
    }
    fs::write(
        dir.join("capture.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    Capture::read(&dir).unwrap();
    session
        .run("harness_child", &headless_plan(), TIMEOUT)
        .unwrap();
    session.finish();
}

#[cfg(target_os = "linux")]
fn corpus_font(filename: &str) -> Vec<u8> {
    gedk_platform::testing::DEFAULT_NOTO_FONT_DIRS
        .iter()
        .copied()
        .chain(["/usr/share/fonts/noto-cjk"])
        .find_map(|dir| fs::read(std::path::Path::new(dir).join(filename)).ok())
        .unwrap_or_else(|| panic!("required differential corpus font {filename}"))
}

fn capture_extended(
    capture: &mut Capture,
    fonts: &mut Fonts,
    engine: &mut gedk_platform::TextEngine,
    mut testing: gedk_platform::testing::Testing<'_>,
) {
    let mut cases = vec![
        (
            "latin-edit",
            load_noto_font_bytes(NotoFont::Latin).unwrap(),
            "office e\u{301}, words\nwrap this longword",
            "en",
            TextDirection::Ltr,
        ),
        (
            "latin-golden",
            load_noto_font_bytes(NotoFont::Latin).unwrap(),
            "Hamburgefonstiv 0123 AV.",
            "en",
            TextDirection::Ltr,
        ),
        (
            "bidi-edit",
            load_noto_font_bytes(NotoFont::Hebrew).unwrap(),
            "אב שלום 123 אב",
            "he",
            TextDirection::Auto,
        ),
        (
            "arabic-marks",
            load_noto_font_bytes(NotoFont::Arabic).unwrap(),
            "مَرْحَبًا بالعالم",
            "ar",
            TextDirection::Rtl,
        ),
        (
            "hebrew-marks",
            load_noto_font_bytes(NotoFont::Hebrew).unwrap(),
            "שָׁלוֹם עולם",
            "he",
            TextDirection::Rtl,
        ),
    ];
    cases.push((
        "colr",
        layered_font(load_noto_font_bytes(NotoFont::Latin).unwrap(), false),
        "AA AV",
        "en",
        TextDirection::Ltr,
    ));
    cases.push((
        "colr-mask",
        layered_font(load_noto_font_bytes(NotoFont::Latin).unwrap(), true),
        "AV",
        "en",
        TextDirection::Ltr,
    ));
    #[cfg(target_os = "linux")]
    cases.extend([
        (
            "devanagari",
            corpus_font("NotoSansDevanagari-Regular.ttf"),
            "नमस्ते क्षिति",
            "hi",
            TextDirection::Ltr,
        ),
        (
            "cjk",
            corpus_font("NotoSansCJK-Regular.ttc"),
            "日本語漢字かなカナ",
            "ja",
            TextDirection::Ltr,
        ),
        (
            "emoji",
            corpus_font("NotoColorEmoji.ttf"),
            "😀🙂🚀❤️👩‍💻",
            "und",
            TextDirection::Ltr,
        ),
    ]);
    let mut total = 0;
    for (name, bytes, input, language, direction) in cases {
        let font = engine.load_font_bytes(&bytes).unwrap();
        if name == "colr-mask" {
            testing.font_hinting_none(font).unwrap();
        }
        fonts.register(capture, font, bytes, 0);
        let sizes: &[u32] = if name == "latin-golden" {
            &[26]
        } else {
            &[13, 18, 24, 48]
        };
        for &size in sizes {
            let label = format!("corpus/{name}/{size}");
            let shaped = engine
                .shape_text(input, font, size, direction, Some(language), Some("liga=1"))
                .unwrap();
            let before = shaped.glyphs().unwrap();
            register_fallbacks(capture, fonts, engine, input, language, &before);
            capture_glyphs(capture, fonts, &format!("{label}/before"), &before);
            capture.record(
                format!("{label}/graphemes"),
                Channel::Exact,
                json!(shaped.grapheme_breaks().unwrap()),
            );
            capture.record(
                format!("{label}/words"),
                Channel::Exact,
                json!(shaped.word_breaks().unwrap()),
            );
            let glyphs = shaped.glyphs().unwrap();
            capture_glyphs(capture, fonts, &format!("{label}/after"), &glyphs);
            capture.record(
                format!("{label}/metrics"),
                Channel::Geometry,
                json!(shaped.metrics().unwrap()),
            );
            for width in [0., 40., 100.] {
                let breaks = shaped.line_breaks(width).unwrap();
                capture.record(
                    format!("{label}/wrap/{width}/ranges"),
                    Channel::Exact,
                    json!(breaks),
                );
                for (i, line) in shaped.wrap_lines(width).unwrap().iter().enumerate() {
                    capture.record(
                        format!("{label}/wrap/{width}/{i}/metrics"),
                        Channel::Geometry,
                        json!(line.metrics().unwrap()),
                    );
                    capture_glyphs(
                        capture,
                        fonts,
                        &format!("{label}/wrap/{width}/{i}"),
                        &line.glyphs().unwrap(),
                    );
                }
            }
            let len = input.chars().count() as i32;
            for pos in 0..=len {
                let c = shaped.carets(pos).unwrap();
                capture.record(
                    format!("{label}/caret/{pos}/directions"),
                    Channel::Exact,
                    json!([
                        format!("{:?}", c.leading_direction),
                        format!("{:?}", c.trailing_direction)
                    ]),
                );
                let rect = |r: gedk_platform::Rect| [r.x, r.y, r.width, r.height];
                capture.record(
                    format!("{label}/caret/{pos}/rects"),
                    Channel::Geometry,
                    json!([rect(c.leading_caret), rect(c.trailing_caret)]),
                );
                capture.record(
                    format!("{label}/step/{pos}"),
                    Channel::Exact,
                    json!([
                        shaped.prev_grapheme_pos(pos).unwrap(),
                        shaped.next_grapheme_pos(pos).unwrap()
                    ]),
                );
            }
            for (a, z) in [(0, len), (1, (len - 1).max(1)), (len / 3, len * 2 / 3)] {
                let spans = shaped.selection(a, z).unwrap();
                capture.record(
                    format!("{label}/selection/{a}-{z}/count"),
                    Channel::Exact,
                    json!(spans.len()),
                );
                capture.record(
                    format!("{label}/selection/{a}-{z}"),
                    Channel::Geometry,
                    json!(
                        std::iter::once(0.)
                            .chain(spans.iter().flat_map(|s| [s.start, s.end]))
                            .collect::<Vec<_>>()
                    ),
                );
                capture.record(
                    format!("{label}/dominant/{a}-{z}"),
                    Channel::Exact,
                    json!(format!("{:?}", shaped.dominant_direction(a, z).unwrap())),
                );
            }
            for x in [-1., 0., 7., 19., 40., 10000.] {
                capture.record(
                    format!("{label}/hit/{x}"),
                    Channel::Exact,
                    json!(shaped.hit_test_position(x).unwrap()),
                );
            }
            let mut seen = std::collections::BTreeSet::new();
            for g in &glyphs {
                if !seen.insert(g.glyph_index) {
                    continue;
                }
                let label = format!("{label}/raster/{}", g.glyph_index);
                let bitmap = engine
                    .rasterize_glyph(g.font_id, size, g.glyph_index)
                    .unwrap();
                capture.record(
                    format!("{label}/present"),
                    Channel::Exact,
                    json!(bitmap.is_some()),
                );
                if let Some(bitmap) = bitmap {
                    if name == "colr-mask" {
                        capture_exact_mask(capture, &label, &bitmap);
                    }
                    capture.bitmap(label, bitmap);
                }
                total += 1;
            }
        }
    }
    println!("METRIC differential_raster_cases {total}");
    // The COLR palette activates HarfBuzz's analytic rasterizer for plain layer glyphs.
    // Disable oracle hinting to compare identical FT-style 26.6 outlines and coverage.
    let bytes = layered_font(load_noto_font_bytes(NotoFont::Latin).unwrap(), true);
    let font = engine.load_font_bytes(&bytes).unwrap();
    fonts.register(capture, font, bytes, 0);
    testing.font_hinting_none(font).unwrap();
    let mut masks = 0;
    for size in [13, 18, 24, 48] {
        for codepoint in 33..=126 {
            let input = char::from_u32(codepoint).unwrap().to_string();
            let shaped = engine
                .shape_text(&input, font, size, TextDirection::Ltr, Some("en"), None)
                .unwrap();
            let glyphs = shaped.glyphs().unwrap();
            assert_eq!(glyphs.len(), 1);
            let bitmap = engine
                .rasterize_glyph(font, size, glyphs[0].glyph_index)
                .unwrap()
                .unwrap();
            capture_exact_mask(
                capture,
                &format!("analytic/ascii/{size}/{codepoint}"),
                &bitmap,
            );
            masks += 1;
        }
    }
    println!("METRIC analytic_ascii_exact_masks {masks}");
    println!("METRIC analytic_colr_layer_exact_masks {}", 2 * 4);
}

fn capture_exact_mask(
    capture: &mut Capture,
    label: &str,
    bitmap: &gedk_platform::GlyphBitmap,
) {
    use sha2::{Digest, Sha256};
    capture.record(
        format!("{label}/exact-mask"),
        Channel::Exact,
        json!([
            format!("{:?}", bitmap.format),
            bitmap.width,
            bitmap.height,
            bitmap.offset_x,
            bitmap.offset_y,
            format!("{:x}", Sha256::digest(&bitmap.pixels))
        ]),
    );
}

fn capture_glyphs(
    capture: &mut Capture,
    fonts: &Fonts,
    label: &str,
    glyphs: &[gedk_platform::ShapedGlyph],
) {
    capture.record(
        format!("{label}/glyphs"),
        Channel::Exact,
        json!(
            glyphs
                .iter()
                .map(|g| json!([
                    fonts
                        .identity(g.font_id)
                        .unwrap_or_else(|e| panic!("{label}: {g:?}: {e}")),
                    g.glyph_index,
                    g.font_size,
                    g.start,
                    g.end,
                    g.count,
                    g.repeat,
                    g.flags
                ]))
                .collect::<Vec<_>>()
        ),
    );
    capture.record(
        format!("{label}/positions"),
        Channel::Geometry,
        json!(
            std::iter::once(glyphs.len() as f32)
                .chain(glyphs.iter().flat_map(|g| [g.x_off, g.y_off, g.advance]))
                .collect::<Vec<_>>()
        ),
    );
}

fn register_fallbacks(
    capture: &mut Capture,
    fonts: &mut Fonts,
    engine: &gedk_platform::TextEngine,
    input: &str,
    language: &str,
    glyphs: &[gedk_platform::ShapedGlyph],
) {
    use skrifa::MetadataProvider;
    let mut ids = Vec::new();
    for g in glyphs {
        if fonts.identity(g.font_id).is_err() && !ids.contains(&g.font_id) {
            ids.push(g.font_id);
        }
    }
    for id in ids {
        let resolved: Vec<_> = glyphs
            .iter()
            .filter(|g| g.font_id == id && g.count > 0 && g.repeat > 0)
            .collect();
        let text: String = resolved
            .iter()
            .flat_map(|g| {
                input
                    .chars()
                    .skip(g.start as usize)
                    .take((g.end - g.start) as usize)
            })
            .collect();
        let paths = engine
            .system_font_paths_for_text("sans-serif", &text, Some(language), 400, 100, false)
            .unwrap();
        let mut found = None;
        for path in paths {
            let bytes = fs::read(&path).unwrap();
            let count = match skrifa::raw::FileRef::new(&bytes).unwrap() {
                skrifa::raw::FileRef::Collection(c) => c.len(),
                _ => 1,
            };
            for index in 0..count {
                let face = skrifa::FontRef::from_index(&bytes, index).unwrap();
                if resolved.iter().all(|g| {
                    g.end - g.start == 1
                        && input
                            .chars()
                            .nth(g.start as usize)
                            .and_then(|c| face.charmap().map(c))
                            .is_some_and(|id| id.to_u32() == g.glyph_index as u32)
                }) {
                    found = Some((bytes.clone(), index));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let (bytes, index) =
            found.unwrap_or_else(|| panic!("resolved fallback asset missing for {text:?}"));
        fonts.register(capture, id, bytes, index);
    }
}

fn text_divergences() -> Vec<ExpectedDivergence> {
    #[cfg(target_os = "linux")]
    return vec![
        ExpectedDivergence {
            id: "noto-sans-accent-clearance-layout",
            channel: Channel::Exact,
            record_id: "bitmap-layout/corpus/latin-edit/13/raster/171",
            reason: "Skrifa's light auto-hinter leaves the detached acute accent one pixel below FreeType's clearance position in Noto Sans é at 13px.",
            ticket: "docs/adopted-crates.md#hinting-divergences",
        },
        ExpectedDivergence {
            id: "noto-sans-accent-clearance-bearing",
            channel: Channel::Geometry,
            record_id: "corpus/latin-edit/13/raster/171/offset",
            reason: "The same detached accent clearance changes the glyph's top bearing by one pixel.",
            ticket: "docs/adopted-crates.md#hinting-divergences",
        },
    ];
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

// Add a deterministic COLRv0 palette to the same font bytes used by the Latin corpus.
// This exercises color outline composition independently of optional system color fonts.
fn layered_font(bytes: Vec<u8>, masks: bool) -> Vec<u8> {
    use skrifa::MetadataProvider;
    let font = skrifa::FontRef::new(&bytes).unwrap();
    let a = font.charmap().map('A').unwrap().to_u32() as u16;
    let v = font.charmap().map('V').unwrap().to_u32() as u16;
    let count = u16::from_be_bytes(bytes[4..6].try_into().unwrap()) as usize;
    let mut tables = std::collections::BTreeMap::<[u8; 4], Vec<u8>>::new();
    for record in bytes[12..12 + count * 16].as_chunks::<16>().0 {
        let offset = u32::from_be_bytes(record[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(record[12..16].try_into().unwrap()) as usize;
        tables.insert(
            record[..4].try_into().unwrap(),
            bytes[offset..offset + len].to_vec(),
        );
    }
    let mut colr = Vec::new();
    colr.extend(0u16.to_be_bytes());
    colr.extend(1u16.to_be_bytes());
    colr.extend(14u32.to_be_bytes());
    colr.extend(20u32.to_be_bytes());
    colr.extend(2u16.to_be_bytes());
    for n in [if masks { 3 } else { a }, 0, 2, a, 0, v, 1] {
        colr.extend(n.to_be_bytes());
    }
    let mut cpal = Vec::new();
    for n in [0u16, 2, 1, 2] {
        cpal.extend(n.to_be_bytes());
    }
    cpal.extend(14u32.to_be_bytes());
    cpal.extend(0u16.to_be_bytes());
    cpal.extend([0, 0, 255, 255, 255, 0, 0, 255]);
    tables.insert(*b"COLR", colr);
    tables.insert(*b"CPAL", cpal);
    let count = tables.len();
    let mut out = vec![0; 12 + count * 16];
    out[..4].copy_from_slice(&bytes[..4]);
    out[4..6].copy_from_slice(&(count as u16).to_be_bytes());
    let selector = count.ilog2() as u16;
    let search = 16u16 << selector;
    out[6..8].copy_from_slice(&search.to_be_bytes());
    out[8..10].copy_from_slice(&selector.to_be_bytes());
    out[10..12].copy_from_slice(&((count as u16 * 16) - search).to_be_bytes());
    let mut head = 0;
    for (i, (tag, mut data)) in tables.into_iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let offset = out.len();
        let len = data.len();
        if tag == *b"head" {
            data[8..12].fill(0);
            head = offset;
        }
        let mut padded = data.clone();
        while padded.len() % 4 != 0 {
            padded.push(0);
        }
        let checksum = padded
            .as_chunks::<4>()
            .0
            .iter()
            .fold(0u32, |sum, n| sum.wrapping_add(u32::from_be_bytes(*n)));
        let r = &mut out[12 + i * 16..12 + (i + 1) * 16];
        r[..4].copy_from_slice(&tag);
        r[4..8].copy_from_slice(&checksum.to_be_bytes());
        r[8..12].copy_from_slice(&(offset as u32).to_be_bytes());
        r[12..16].copy_from_slice(&(len as u32).to_be_bytes());
        out.extend(data);
    }
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    let sum = out
        .as_chunks::<4>()
        .0
        .iter()
        .fold(0u32, |sum, n| sum.wrapping_add(u32::from_be_bytes(*n)));
    out[head + 8..head + 12].copy_from_slice(&0xb1b0afbau32.wrapping_sub(sum).to_be_bytes());
    out
}

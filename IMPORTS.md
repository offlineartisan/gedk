# Imported & Vendored Code Origins

This file records the exact origin repository, commit SHA, scope, and license of every external import in `gedk`.

## 1. Functional DSP/MIDI Compiler Pipeline and `gedk-ysfx-host`

- **Origin**: first-party code by the `gedk` author, carried over from an unpublished private predecessor project. That project is retired and will not be published; `gedk` is its only maintained successor.
- **Predecessor commit**: `f638392ef9e6baadeece9b6e864d3b7f0cc4995a` (recorded for the author's internal traceability)
- **License**: `MIT` (vendored `vendor/ysfx` remains `Apache-2.0`; see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md))
- **Imported paths**:
  - `crates/gedk-fx-compiler/src/functional/` (`mod.rs`, `eval.rs`, `opt.rs`, `midi.rs`, `midi_codegen.rs`, `emit_jsfx.rs`, `emit_rust.rs`)
  - Pipeline support under `crates/gedk-fx-compiler/src/` (`modules.rs`, `packages.rs`, `source.rs`, `builtins.rs`, `memory.rs`, `audio_asset.rs`, `files.rs`, `ir.rs`, `native_dsp.rs`, `build_map.rs`, `rust_target/{mod.rs,config.rs}`)
  - `crates/gedk-ysfx-host/`

### Vendored `ysfx` C/C++ Runtime (`vendor/ysfx`)

- **Origin**: `https://github.com/jpcima/ysfx` (vendored at `vendor/ysfx`, tag `v0.0.47`, core library only — unused AGPLv3 JUCE plugin wrapper and `clap-juce-extensions` omitted)
- **Commit**: `5c3452fee62583aa3d1b7e877d0c758c4024af89`
- **License**: Apache License 2.0 (see [vendor/ysfx/LICENSE](vendor/ysfx/LICENSE))
- **Bundled third-party components**:
  - `vendor/ysfx/thirdparty/dr_libs` — commit `f13cbcfd06afe7287f99b1bb5982cefdf3d6a974` (Public Domain / MIT-0)
  - `vendor/ysfx/thirdparty/WDL` — Zlib License
  - `vendor/ysfx/thirdparty/stb` — Public Domain / MIT
  - `vendor/ysfx/thirdparty/json` — MIT (`nlohmann/json`)

## 2. `gedk/std` Standard Library, Specification, Catalogs, and Declarations

- **Origin**: first-party code by the `gedk` author, carried over from the same unpublished private predecessor project as section 1.
- **Predecessor commit**: `0fcea8b03673436244ad93b24766475ef67b2fe7` (recorded for the author's internal traceability)
- **License**: `MIT` (with Mutable Instruments MIT notices preserved in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md))
- **Imported paths**:
  - `spec/` (`language.md`, `conformance.md`)
  - `stdlib/` (all canonical `.gedk` modules and `manifest.json`)
  - `catalog/` (`diagnostics.json`, `intrinsics.json`, `limits.json`, `math.json`, `ui.json`)
  - `declarations/gedk.d.ts`
  - `conformance/` (`index.json`, `diagnostics.json`, `descriptors.json`, `behavioral.json`, and `behavioral/*.json`)
  - `THIRD_PARTY_NOTICES.md`

## 3. UI Toolkit (`crates/gedk`, `crates/gedk-platform`, `crates/gedk-platform-dylib`)

- **Origin**: first-party code by the `gedk` author, originally developed in `https://github.com/offlineartisan/offline-kit` and integrated directly into `gedk`.
- **Commit**: `707261c592621c2b26d30927e1d9ae157022a6a8` (plus audit follow-up fixes: `App::update_global` reentrant effect-flush guard, doc-comment cleanup, and workspace integration)
- **License**: `MIT` (third-party algorithm, font, and historical lineage attributions merged into [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md))
- **Imported paths**:
  - `crates/gedk-platform/`
  - `crates/gedk-platform-dylib/`
  - `crates/gedk/`

## 4. Plugin & Host Stack (`crates/gedk-fx-audio`, `gedk-fx-plugin-runtime`, `gedk-fx-plugin`, `gedk-fx-host`, `gedk-fx-cli`, `examples/`)

- **Origin**: first-party code by the `gedk` author, carried over from the same unpublished private predecessor project as section 1 and unified under `gedk`.
- **Predecessor commit**: `5c9f1098d32a58896d023d2a9930f0c377193bf9` (recorded for the author's internal traceability)
- **License**: `MIT`
- **Changes on import**: crates and identifiers unified under `gedk`; the compiler (`gedk-fx-compiler`) reads `.gedk` sources, `gedk/std`, and `gedk.map`; device panels are pure-Rust `gedk` views (`<entry>.panel.rs`) built via `gedk-fx-ui`; `gedk-ysfx-host` is the `gedk` copy from section 1; the `plugin build` command lives in `crates/gedk-fx-cli` (binary `gedk-fx`). `gedk-fx-host` came without its web server and browser bridge; the `host measure`, `host render`, `host describe`, and `host process` commands of `gedk-fx-cli` are new.

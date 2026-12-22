# Migration parity oracle

`parity_text.rs` captures Rust text output in a child process, round-trips the bundle, and verifies the 384 ASCII/COLR exact masks (replaying against an external historical recording when `OKIT_PARITY_REPLAY` is set).
It captures shaping before and after mutable break analysis, editing geometry,
wrapping, fallback assets, glyph bitmaps, complex scripts, CJK and color emoji.
A deterministic COLRv0 fixture exercises translucent palette composition. Exact
mask digests cover printable ASCII and COLR layers at every corpus size, including
low-coverage edges that previously exceeded the hard RGBA limit. The analytic
edge sweep matches native coverage without loosening raster tolerances.
`parity_headless.rs` compares two independent Rust captures of display state and events.
`parity_a11y.rs` compares two Rust accessibility captures covering
activation, incremental updates, clean reads, reactivation, text layout, and actions.

The expected-divergence registry names only the documented Noto Sans accent
hinting difference, with separate layout and bearing entries and XPASS checks.

Run both configurations:

```sh
cargo test -p gedk-platform --test parity_text -- --nocapture
cargo test -p gedk-platform --no-default-features --test parity_text -- --nocapture
```

## Process and capture contract

Each parent stays free of `PlatformApp`. `Session::run` re-execs the same test
binary with an exact name and a typed `Plan` built from expected
`SeamImplementations`. It derives a fully pinned map, overriding inherited
`GEDK_IMPL`. `Plan::new` rejects unsupported implementations before spawning.
Normal runs remove inherited fault injection; `probe_fault` and
`probe_rejected_selection` are dedicated adversarial interfaces. The parent
checks the supplied plan, including concrete backend and accessibility state. Its child
records `Testing::seam_implementations()` before observations; the parent checks
the serialized metadata independently. That metadata names the successfully constructed subsystem owners,
the resolved display protocol, and optional accessibility support. It never echoes the requested environment variable.

The test selector accepts `seam=rust` for text, accessibility (`a11y`), headless,
Wayland, X11, Windows and macOS using lowercase keys. Rust is the default for
every seam. Unknown, duplicate or retired `cpp` selections fail validation.

Each child gets a fresh directory under the compile-time `CARGO_TARGET_TMPDIR`,
then `parity/<scenario>/<pid>-<counter>/run-<counter>`. Output goes directly to
`stdout.log`/`stderr.log`, avoiding pipe backpressure. The parent enforces a
60-second deadline, kills/reaps a timed-out child, requires successful exit **and**
a valid final `capture.json`. Zero matching libtest tests, skips, partial writes,
crashes after writing and wrong implementation metadata all fail. Success removes
the session; failure prints its retained directory, including both captures and
logs. Deliberate fault tests inspect their artifacts before removing them.

A capture has a versioned schema, extraction-manifest SHA-256, target platform,
scenario, implementation metadata and an operation-order boundary. Font and
bitmap sidecars are written before `capture.json.tmp` is fully written, closed and renamed to
`capture.json`. Reads validate sidecar names, hashes, image layouts and unique
record identities. JSON uses whole-buffer reads/writes; transient captures do not
flush to disk. Publication establishes process-crash atomicity, not power-loss
durability. Implementation names are strict enums; empty provenance and backend
metadata, duplicate bitmap identities and misplaced raster channels are rejected.
An incomplete recording cannot establish success.

The text scenario uses a fixed synchronous operation list, including break
analysis **before** glyph observation. New event scenarios must use a fixed pump
count or explicit sentinel, flatten batches into ordered records and omit
wall-clock timestamps. Event indices preserve duplicates and swaps. Do not add a
capture time window. This initial harness does not implement relaxed live-event
ordering or live child serialization; add those with the first live scenario.

Font identities are SHA-256 of loaded bytes plus face index, registered against
`FontId` before observation. Unknown font handles fail capture. Raw RIDs and
host filenames never appear as identities. Glyphs use structural run/index IDs;
bitmap observations use stable scenario IDs with exact font identity/glyph/size
keys in companion records. The `StructuralIds` registry assigns
window creation-order IDs before events; `node_path` constructs escaped
root/role/same-role-sibling paths for accessibility captures. Neither uses
raw node IDs or TreeUpdate array order.
Accessibility captures use seam-neutral Testing hooks and rooted structural node paths.

## Comparisons

`Record` channels separate exact identity from numeric geometry. Put only
coordinates in a numeric channel; keep kinds, glyph IDs, cluster ranges, counts,
flags and font identities in `Exact`. Defaults are:

| Channel | Tolerance |
| --- | --- |
| Exact | Exact value and ordered sequence |
| Geometry | 1/64 pixel |
| Bounds | 0.5 pixel |
| EventPosition | Exact |
| Frame | Maximum component delta 1, no pixel budget |
| TextRaster | Soft delta 8, 2% of oracle-inked pixels, hard delta cap 64 |

Text rasterization compares individual glyph bitmaps. RGBA alpha defines ink
coverage; transparent RGB does not enlarge the budget. Whole-frame text scenarios
must capture and compare glyphs before frames. Numeric overrides may only loosen
these defaults and require a reason. Reports print the effective tolerances.

Expected divergences live beside the scenario with ID, a structural matcher
(channel plus exact observation ID), reason and ticket. Runtime floats, font
hashes and pixel digests remain diagnostic values rather than match criteria.
Duplicate matchers are rejected.
Every entry must match, or fails as `XPASS`; unrelated differences still fail.
The registry must not contain whole-scenario exceptions.

## Freeze and replay

The checked-in frozen C++ oracle bundle has been removed. Set `OKIT_PARITY_REPLAY` to the path of an external historical recording to replay against it.
To export the **current Rust capture** for inspection, choose a new directory:

```sh
OKIT_PARITY_EXPORT=/absolute/new/rust-capture \
  cargo test -p gedk-platform --test parity_text -- cpp_text_capture_and_replay --exact --nocapture
```

The test also round-trips the Rust capture through its own bundle reader. Preserve the
JSON, font bytes and bitmap sidecars together. A Rust export is not the historical
C++ baseline. Native macOS and Windows runtime validation needs those hosts.

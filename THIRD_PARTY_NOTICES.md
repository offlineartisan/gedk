# Third-Party Notices

This repository (`gedk` — Garden of Eden Development Kit) is licensed under the [MIT License](LICENSE), except where a vendored component or bundled font states its own license (see [IMPORTS.md](IMPORTS.md)).

The instrument studies bundle [Fontsource font families and their SIL Open Font Licenses](musicians/panels/project/fonts/README.md).

Cargo resolves third-party Rust crate dependencies under their own permissive licenses (MIT, Apache-2.0, BSD, Zlib, ISC, Unicode-3.0, CC0-1.0). The following in-tree algorithms, vendored runtimes, bundled fonts, and historical design lineages carry explicit third-party attributions:

---

## Mutable Instruments (`stmlib` and `eurorack`)

Portions of the standard library (`stdlib/`) incorporate algorithms ported from the following permissive MIT-licensed upstream projects:

- **Upstream repositories**:
  - `pichenettes/stmlib` (`stmlib/dsp/dsp.h`, `stmlib/dsp/delay_line.h`, `stmlib/dsp/filter.h`, `stmlib/dsp/hysteresis_quantizer.h`, `stmlib/dsp/polyblep.h`)
  - `pichenettes/eurorack` (`tides2/ramp_generator.h`, `stages/segment_generator.cc`, `frames/keyframer.cc`, `streams/lorenz_generator.cc`, `streams/svf.cc`, `streams/vactrol.cc`, `streams/resources/waveforms.py`, `streams/follower.cc`, `plaits/dsp/oscillator/variable_shape_oscillator.h`, `plaits/dsp/oscillator/harmonic_oscillator.h`, `plaits/dsp/oscillator/wavetable_oscillator.h`, `plaits/dsp/oscillator/formant_oscillator.h`, `plaits/dsp/oscillator/vosim_oscillator.h`, `plaits/dsp/oscillator/grainlet_oscillator.h`, `plaits/dsp/engine/additive_engine.cc`, `plaits/dsp/engine/wavetable_engine.cc`, `plaits/dsp/engine2/wave_terrain_engine.cc`, `plaits/dsp/engine2/phase_distortion_engine.cc`, `plaits/dsp/noise/clocked_noise.h`, `plaits/dsp/fx/low_pass_gate.h`, `plaits/dsp/fx/ensemble.h`, `plaits/dsp/fx/sample_rate_reducer.h`, `plaits/resources/lookup_tables.py`, `warps/dsp/oscillator.cc`, `warps/dsp/modulator.cc`, `warps/resources/lookup_tables.py`, `warps/dsp/filter_bank.cc`, `warps/dsp/vocoder.cc`, `marbles/random/t_generator.cc`, `marbles/random/distributions.h`, `marbles/random/random_sequence.h`, `marbles/random/quantizer.cc`, `clouds/dsp/mu_law.cc`, `clouds/dsp/fx/diffuser.h`, `clouds/dsp/fx/reverb.h`, `clouds/dsp/fx/pitch_shifter.h`, `clouds/dsp/audio_buffer.h`, `clouds/dsp/granular_sample_player.h`, `clouds/dsp/grain.h`, `clouds/dsp/looping_sample_player.h`, `rings/dsp/fx/ensemble.h`, `rings/dsp/resonator.cc`, `rings/dsp/string.cc`, `rings/dsp/plucker.h`, `rings/resources/lookup_tables.py`, `elements/dsp/exciter.cc`, `elements/dsp/tube.cc`, `beads/dsp/fx/wow_and_flutter.h`, `beads/dsp/delay_line.h`, `beads/dsp/granular_player.h`, `beads/dsp/grain_envelope.h`, `beads/dsp/delay_granular_player.h`, `beads/dsp/multitap_delay.h`)
- **Affected `gedk/std` modules**:
  - `stdlib/math.gedk` (`hermite`, `smoothStep`)
  - `stdlib/osc.gedk` (`thisBlepSample`, `nextBlepSample`, `thisIntegratedBlepSample`, `nextIntegratedBlepSample`, `shapeOsc`, `hardSyncOsc`, `impulseOsc`, `steppedNoise`)
  - `stdlib/synthesis.gedk` (`additiveOsc`, `wavetableOsc`, `waveTerrainOsc`, `formantOsc`, `vosimOsc`, `grainletOsc`, `phaseDistortionOsc`)
  - `stdlib/modulation.gedk` (`ease`, `keyframes`, `functionGenerator`, `segmentGenerator`, `lorenz`, `clock`, `bernoulliGate`, `randomValue`, `randomRegister`, `quantizePitch`, `hysteresisQuantize`)
  - `stdlib/filters.gedk` (`svfOutputs`, `svfMorph`, `crossover`, `saturatingSvf`, `filterBank`, `vocoder`)
  - `stdlib/dynamics.gedk` (`vactrol`, `lowPassGate`, `bandFollower`)
  - `stdlib/distortion.gedk` (`ringMod`, `diodeRingMod`, `crossFold`, `digitalXor`, `comparatorMod`, `crossModulate`, `circuitFolder`, `muLawCrusher`, `rateReducer`)
  - `stdlib/time.gedk` (`delayLinear`, `delayHermite`, `diffuser`, `plateReverb`, `ensemble`, `wowFlutter`)
  - `stdlib/texture.gedk` (`freezeBuffer`, `granular`, `pitchShifter`, `loopingDelay`, `multitapDelay`)
  - `stdlib/physical.gedk` (`modalBank`, `waveguideString`, `bowExciter`, `blowExciter`, `strikeExciter`, `pluckExciter`)
- **License**: MIT License

```text
Copyright 2012-2021 Emilie Gillet.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

---

## HarfBuzz Analytic Rasterizer Algorithm

- **Source**: https://github.com/harfbuzz/harfbuzz/blob/main/src/hb-raster-draw.cc
- **License**: HPND (permissive, MIT-compatible); complete notice retained in the module.
- **Copyright**: Copyright © 2026 Behdad Esfahbod.
- **Adapted Scope**: `crates/gedk-platform/src/text/analytic.rs`, pure-Rust analytic edge sweep.

---

## AccessKit

- **Source**: https://github.com/AccessKit/accesskit
- **License**: Dual-licensed under Apache License, Version 2.0 or MIT License
- **Copyright**: Copyright 2023 The AccessKit Authors.
- **Usage**: Pure-Rust crate dependencies (`accesskit`, `accesskit_consumer`, `accesskit_unix`, `accesskit_windows`, `accesskit_macos`).

---

## Zed `gpui::BoundsTree` Spatial R-Tree

- **Source**: https://github.com/zed-industries/zed (`crates/gpui`)
- **License**: Apache License, Version 2.0
- **Copyright**: Copyright © Zed Industries, Inc.
- **Adapted Scope**: `crates/gedk-platform/src/bounds_tree.rs`, paged spatial R-tree adapted for `gedk_platform::Rect` and `PrimitiveKind` with runtime-dispatched SIMD.

---

## Vendored `ysfx` C/C++ Runtime (`vendor/ysfx`)

- **Origin**: https://github.com/jpcima/ysfx (tag `v0.0.47`, commit `5c3452fee62583aa3d1b7e877d0c758c4024af89`; core library only — the unused AGPLv3 JUCE plugin wrapper and `clap-juce-extensions` are omitted)
- **License**: Apache License, Version 2.0 (see [vendor/ysfx/LICENSE](vendor/ysfx/LICENSE))
- **Bundled third-party components**:
  - `vendor/ysfx/thirdparty/dr_libs` — commit `f13cbcfd06afe7287f99b1bb5982cefdf3d6a974` (Public Domain / MIT-0)
  - `vendor/ysfx/thirdparty/WDL` — Zlib License (generated `y.tab.c`/`y.tab.h` carry the GNU Bison 2.2 special exception permitting redistribution under the project's license)
  - `vendor/ysfx/thirdparty/stb` — Public Domain / MIT
  - `vendor/ysfx/thirdparty/json` — MIT (`nlohmann/json`)

---

## Inter and JetBrains Mono (Bundled Default UI Fonts in `gedk`)

- **Inter v4.1**: https://github.com/rsms/inter — SIL Open Font License, Version 1.1; full text in [crates/gedk/assets/fonts/Inter-LICENSE.txt](crates/gedk/assets/fonts/Inter-LICENSE.txt).
  Copyright (c) 2016 The Inter Project Authors.
- **JetBrains Mono v2.304**: https://github.com/JetBrains/JetBrainsMono — SIL Open Font License, Version 1.1; full text in [crates/gedk/assets/fonts/JetBrainsMono-LICENSE.txt](crates/gedk/assets/fonts/JetBrainsMono-LICENSE.txt).
  Copyright (c) 2020 The JetBrains Mono Project Authors.
- **Usage**: Unmodified upstream variable TrueType fonts stored zlib-compressed as `crates/gedk/assets/fonts/InterVariable.ttf.z` and `crates/gedk/assets/fonts/JetBrainsMono-Variable.ttf.z`, embedded behind the `gedk` `bundled-fonts` feature (enabled by default).

---

## JetBrains Mono (`crates/gedk-fx-ui/assets/JetBrainsMono-Regular.ttf`)

- **Upstream repository**: `JetBrains/JetBrainsMono`
- **License**: SIL Open Font License, Version 1.1 (full license text preserved in [crates/gedk-fx-ui/assets/OFL.txt](crates/gedk-fx-ui/assets/OFL.txt))

```text
Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono)

This Font Software is licensed under the SIL Open Font License, Version 1.1.
This license is available with a FAQ at: https://openfontlicense.org
```

---

## Godot Engine (Historical Design Lineage)

The UI toolkit (`crates/gedk` and `crates/gedk-platform`) originally extracted Godot Engine server sources (`40be60ed`, MIT License, Copyright (c) 2014-present Godot Engine contributors; Copyright (c) 2007-2014 Juan Linietsky, Ariel Manzur) and retained key-code numbering and platform API conventions during the pure-Rust rewrite. Zero Godot C/C++/Objective-C source files remain in the workspace.

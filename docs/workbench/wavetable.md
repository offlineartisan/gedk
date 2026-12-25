# Wavetable and impulse response pickers

`wavetable` lets the user pick a wavetable and shows its frames as a landscape in orthographic 3D. The frame that sounds is lit and moves. [`impulse_response`](#impulse-responses) does the same for reverbs. Both ship in `gedk::prelude::*`, and the source is in [`elements/wavetable`](../../crates/gedk/src/elements/wavetable/view.rs).

```rust
use gedk::prelude::*;
use std::rc::Rc;

struct Osc {
    tables: Rc<[Wavetable]>, // Wavetable::factory().into()
    table: usize,
    position: f32,
}

impl Render for Osc {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        wavetable("osc-a", &self.tables, self.table)
            .label("Oscillator A wavetable")
            .position(self.position)
            .look(WavetableStyle::for_design("west-coast-modular-v1").unwrap())
            .on_select(cx.value_listener(|osc: &mut Self, table, _, cx| {
                osc.table = table;
                cx.notify();
            }))
            .on_position(cx.value_listener(|osc: &mut Self, position, _, cx| {
                osc.position = position;
                cx.notify();
            }))
            .w(px(320.))
            .h(px(200.))
    }
}
```

The caller owns the table index and the position. The view fills its parent unless it is given a size. Keep it at least 150 by 96 pixels.

## Controls

| Where | Input | Result |
| --- | --- | --- |
| Header | Arrows, or the wheel | Previous or next table. The arrows wrap around. |
| Header | Click the name, Enter or Space | Opens the list |
| Name or list | Up, Down, Page Up, Page Down, Home, End | Selects a table at once, so it can be heard |
| Name or list | Letters | Jumps to a table by name |
| List | Click, or double-click | Selects a table, or selects it and closes the list |
| List | Enter, or Escape | Keeps the table, or goes back to the one before |
| Display | Drag up or down, Shift for fine | Moves through the frames |
| Display | Wheel, arrow keys | Steps by one frame |
| Display | Double-click | Goes to `.reset_position(p)`, the first frame unless set |

The readout shows the frame, and the name of the original file in tables made from single cycles.

## Impulse responses

```rust
impulse_response("space", &self.spaces, self.space) // Rc<[ImpulseResponse]>
    .length(self.length)
    .on_select(cx.value_listener(|v: &mut Self, space, _, cx| { v.space = space; cx.notify() }))
    .on_length(cx.value_listener(|v: &mut Self, length, _, cx| { v.length = length; cx.notify() }))
```

The landscape is the decay of the sound: 30 Hz to 20 kHz from left to right, level upwards over 72 dB, and time from the back to the front. The light runs through it as fast as it sounds, up to 12 seconds. The header, list, looks and `.live(..)` work as for wavetables. For `.live(..)`, pass how far into the response the sound is, from 0 to 1.

The display sets `length`, how much of the response is used. Pull the marked row down for longer, up for shorter. The wheel and the arrow keys change it by 1%. The view only dims the rest. The app cuts the samples, with a short fade so that the end does not click.

`ImpulseResponse::decode` reads `.wav` and `.aiff`. `channel(i)`, `sample_rate()` and `duration()` give the original samples to a convolver. The first two channels are measured, the first time a response is shown.

## Free sounds to install

```sh
scripts/install-sound-packs AirwindowsImpulses.zip
```

This puts the sounds in the user's data folder, `~/.local/share/gedk` on Linux. `Wavetable::installed()` and `ImpulseResponse::installed()` return them after the computed ones.

- [Adventure Kid waveforms](https://www.adventurekid.se/akrt/waveforms/adventure-kid-waveforms/): 4363 files, CC0. The script downloads them. Each folder of the pack is a table with one wave per frame, so the wheel goes from wave to wave. The 197 stereo files use their left channel.
- Airwindows impulse responses: 19 spaces, "totally free and unencumbered" by their author. Give the script the path of the zip, or leave it out to install the waveforms alone.

An app that ships to others has to bring its own files. Load those with `Wavetable::load_folder(path)` and `ImpulseResponse::load_folder(path)`.

## Motion

With no input the lit frame sweeps through the table from the set position and back. A thin line marks the set position. After an edit it rests there for 1.5 seconds.

While a note plays, pass the position after modulation with `.live(Some(p))` and redraw as it changes. Pass `None` when the note ends. `.still()` turns the sweep off. A new table morphs out of the old one. With reduced motion nothing moves on its own.

## Tables

- `Wavetable::factory()` returns eight tables that are computed, so there is nothing to ship or license.
- `Wavetable::decode(name, &bytes)` reads `.wav`, `.aiff` and Surge `.wt` files. It takes the frame length from the file, and 2048 if the file does not state one.
- `Wavetable::new(name, samples, frame_len)` takes samples, and `Wavetable::generate(name, frames, f)` a function of phase and position.
- `Wavetable::load_folder(path)` reads a folder and those in it. Folders are groups, and single cycles in one folder become one table. `Wavetable::from_cycles(name, &cycles)` does that by hand, and brings all cycles to the same level.
- `.group("Analog")` sets the heading in the list. Keep tables of one group together.
- `frame(i)` returns the original samples for the oscillator. Clones share them. The factory tables hold up to 48 harmonics, so an oscillator still has to band-limit them for high notes.

Decode files on a background thread, not in `render`.

## Design systems

`WavetableStyle::for_design(id)` has the display of all 30 Workbench design systems. For example, Studio Heritage prints ink on a cream card and Field Radio lights a lamp matrix. Without `.look(..)` the view takes its colours from the window's theme, high contrast included. A `WavetableStyle` is plain data, so a panel can change one field:

```rust
let mut look = WavetableStyle::for_design("playroom-v1").unwrap();
look.hot = rgb(0xe34b33);
```

Add new systems to `for_design` and `DESIGNS` in [`style.rs`](../../crates/gedk/src/elements/wavetable/style.rs). A Workbench test fails when a system has no look, and a `gedk` test when its text is hard to read.

## Plugins

Use `.on_gesture(|active, window, app| ..)` to begin and end a host's automation gesture around each change of position.

## Review

```sh
cargo run --release --offline -p gedk-workbench --example wavetable_lab                     # a window with both pickers
cargo run --release --offline -p gedk-workbench --example wavetable_lab -- target/wavetable # PNG sheets
```

Add paths of `.wav` or `.wt` files to load them as well.

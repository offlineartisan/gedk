# Audio Instruments

The Workbench section **Audio Instruments** holds 15 sets of Spool, Voicing and Calltime. Select a frame to run it. To find a particular combination, open **Chat → Audio plugin → Choose design**, select a design and an instrument, then use **Open Spool**, **Open Voicing** or **Open Calltime** above the gallery. **Show preview** returns to the comparison.

Click **Play** to start the four-bar loop. Drag dials and vertical faders up or down. Horizontal sliders move left and right. Press **H** or choose **Live height** / **Plugin** to switch between the shrunk-to-fit floating plugin window (Voicing `460×260`, Spool `400×230`, Calltime `440×240`) and the 169-pixel Live height body (Voicing `460×169`, Spool `380×169`, Calltime `420×169`) while the music keeps playing. Both layouts use the same settings and transport.

| Instrument | Try this | Keyboard |
| --- | --- | --- |
| Spool | Switch between the guitar and keys phrases. Tap two beats, change the delay division and adjust the amount of echo. | **T** taps tempo, **1–3** select divisions, **↑ ↓** adjust repeats, **← →** adjust mix, **B** bypasses echo and **G** changes source. |
| Voicing | Choose a starting chord. Change its inversion or tune a voice by semitones. Play single notes over the progression. | **1–4** select chords, **R** restores root position, **← →** invert, **↑ ↓** transpose, **O** changes spacing and **A** toggles arpeggiation. **C F V G B N J M K , L . /** play C4 through C5. |
| Calltime | Click a part to mute or restore it. Select a section to practice it on repeat. Turn on a count-in before starting. | **1–4** loop sections, **0** restores the arrangement, **D B K G** toggle drums, bass, keys and guitar, **M** toggles the click and **C** toggles the count-in. |

Click inside a running device for keyboard input. **Space** starts and stops, **− / =** adjust tempo, **Z** undoes an edit and **W** exports the edited loop. A focused slider also accepts the arrow keys. The **WAV** button shows the saved path. Set `SPOOL_OUT`, `VOICING_OUT` or `CALLTIME_OUT` to an existing directory to override the system temporary folder.

Playback uses Linux `aplay` and the default ALSA output. Each app synthesizes its own material at 24 kHz mono. WAV export also works offline without audio hardware. These Workbench apps provide native instrument editors and a 169-pixel layout. External audio inputs, MIDI and DAW plug-in binaries are outside this suite.

## Rebuild the workspace

The generator reads the same weighted layouts and theme definitions as the comparison gallery. It emits 45 independent Rust packages in one Cargo workspace. Each package includes its own engine, controls, layout tables, audio transport and Node Bus client. The executable and Workbench share `create_app`.

To build a separate copy for development, run these commands from the repository root with Python 3.12 and the Rust toolchain installed.

```sh
out=$(mktemp -d)
python3 musicians/panels/playable/generate.py "$out"
cargo test --offline --manifest-path "$out/Cargo.toml" --workspace
cargo run --offline --manifest-path "$out/Cargo.toml" -p broadcast-desk-spool
```

Use **Import folder** on the generated workspace to run a fresh copy in Workbench. The gallery shortcut requires the corresponding frame to carry the matching versioned design ID and audio release target. The installed Audio Instruments section already has those settings. The generator's `--replace` option rewrites generated source files, including any hand edits inside those packages. Make durable changes in this directory and the [layout sources](../gen/).

# Instrument panel studies

Open [the gallery](index.html) in a browser from a local checkout. It works offline. Choose Voicing, Spool or Calltime and switch hardware styles under the panel. The gallery keeps the instrument and format in place. Copy the address fragment to return to a particular study, such as `#buchla/voicing/live`.

[![Voicing in the Buchla-inspired window, with four colour-coded voices wired to touch plates](previews/buchla-voicing-window.png)](project/buchla-voicing-window.dc.html)

The plugin window and Live galleries each have **20 systems**. The original five take inspiration from Roland, Moog, Yamaha, Teenage Engineering and Buchla. The other 15 explore different ways to lay out an instrument, from [Broadcast Desk](index.html#broadcast-desk/spool/window) channel strips to the [Flight Deck](index.html#flight-deck/calltime/live) annunciator. Try following the bass note in Voicing. In the Buchla study a coloured lead connects the voice to its plate. In the [Yamaha study](previews/yamaha-voicing-window.png) the note name sits in the LCD above the keyboard. Both show the same inversion.

The browser gallery shows independent static studies. The manufacturers and companies have no affiliation with the project. The 15 new systems each have three [playable Workbench instruments](playable/README.md) with native controls, synthesized audio and WAV export.

## Three layouts per instrument

The [canvas](project/canvas.json) has 15 full studies, 60 floating editors and 60 Live bodies, plus 90 desktop windows on three platform pages. The table links to the Buchla previews at their original size. Other directions have their own sizes.

| Instrument | Full study | Floating editor | Live device body |
| --- | --- | --- | --- |
| Voicing | [1280 × 720](previews/buchla-voicing.png) | [560 × 260](previews/buchla-voicing-window.png) | [371 × 169](previews/buchla-voicing-live.png) |
| Spool | [1280 × 720](previews/buchla-spool.png) | [560 × 260](previews/buchla-spool-window.png) | [340 × 169](previews/buchla-spool-live.png) |
| Calltime | [1280 × 720](previews/buchla-calltime.png) | [560 × 260](previews/buchla-calltime-window.png) | [426 × 169](previews/buchla-calltime-live.png) |

Sixteen systems are flat software instruments in the manner of Vital, Surge XT and Live devices: solid panels, arc knobs, flat buttons that fill with one accent, told apart by palette, type, display and layout. Four (Studio Heritage, West Coast Modular, Broadcast Desk and Mastering Rack) stay restrained hardware: one top-left light, a few materials, shallow caps. Every board is at plugin scale. A software editor has a preset bar, the display across the top and one row of sections, and is as wide as that row; a hardware editor is at least 560 × 260; a Live body is 169 pixels high and as wide as its controls. Knobs come in three sizes at most (`36`, `28` and `22 px` in the editor) with the name and value printed under each, and controls never grow to fill space. The device layouts use the [169-pixel Max for Live device area](https://docs.cycling74.com/userguide/m4l/live_userinterfaces/). Live supplies the title bar. The controls flow left to right in signal order so transport and performance controls stay reachable. Use **100%** in the gallery to judge actual pixel spacing. Higher zoom enlarges the PNG for inspection.

## Desktop systems

Desktop apps choose from 10 flat systems instead. Each one varies a well-known company's visual language without its logos, wordmarks or product names. Each has one signature detail. Pick **Linux window**, **macOS window** or **Windows window** under **Panel format** to see Spool, Voicing and Calltime as desktop apps in that platform's chrome. Linux puts the actions in a header bar. macOS puts traffic lights over a full-height sidebar. Windows adds caption buttons and a command bar.

| System | After | Signature |
| --- | --- | --- |
| [Plex Mainframe](index.html#plex-mainframe/spool/linux) | IBM | Square panels, a dark shell header, 2 px blue rules on the selected row and panel |
| [Graphite Pro](index.html#graphite-pro/voicing/macos) | Apple pro apps | Graphite window, tinted sidebar, pill segmented controls |
| [Metro Tile](index.html#metro-tile/spool/windows) | Microsoft Metro | Edge-to-edge colour tiles, light lowercase type |
| [Tonal Garden](index.html#tonal-garden/calltime/linux) | Google Material You | Tonal containers from one seed, pill chips, a floating play action |
| [Aubergine Shell](index.html#aubergine-shell/voicing/linux) | Canonical Ubuntu | Aubergine header and launcher strip with orange running pips |
| [Terminal Amber](index.html#terminal-amber/calltime/windows) | The Bloomberg Terminal | Amber monospace, inverse header rows, colour-coded function keys |
| [Flat Pack](index.html#flat-pack/spool/macos) | IKEA | Blue header, yellow value tags, numbered step circles |
| [Ledger Indigo](index.html#ledger-indigo/voicing/windows) | Stripe | Navy on near-white, a skewed band of OKLCH stripes |
| [Night Shuffle](index.html#night-shuffle/spool/linux) | Spotify | Near-black layers, a cover-tinted header, a round green play button |
| [Paper Block](index.html#paper-block/calltime/macos) | Notion | Warm paper, serif headings, drag handles, pastel callouts |

Every colour is set in OKLCH and converted by [oklab.py](gen/oklab.py), which reduces chroma until a colour fits sRGB. Neutrals step evenly in lightness at one hue. The four voice colours share a lightness and chroma, so no voice stands out by accident. Tints, faded echo taps and the played part of the Calltime waveform mix in OKLab. Night Shuffle's header gradient also interpolates in OKLab. Workbench passes the same rule to the agent: derive colours in OKLCH and give gradients `ColorSpace::Oklab`.

## Edit and rebuild

**Open artboard** opens the selected HTML and SVG composition with its local fonts. For a one-off edit, save a copy alongside the artboard outside the generated set, with an ordinary `.html` extension. For changes that survive regeneration, edit the Python sources in [gen](gen/).

- All 20 systems draw their editor and Live layouts from one kit. [systems.py](gen/systems.py) holds each direction: materials, print, accent and layout archetype. [studio.py](gen/studio.py) holds the controls, materials and natural-size layout, and [screens.py](gen/screens.py) the readouts. [layouts.py](gen/layouts.py) arranges each instrument per archetype, and [boards.py](gen/boards.py) writes the artboards. A layout that would squeeze a control fails the build instead. The build also writes the offline [system index](systems.js).
- Each of the five hardware makers also has a large study file, such as [buchla.py](gen/buchla.py). Teenage Engineering uses the prefix `te`.
- [desktop.py](gen/desktop.py) holds the 10 desktop systems and draws each app in Linux, macOS and Windows chrome at 520 × 320 (Spool), 560 × 340 (Voicing) and 540 × 330 (Calltime). Its catalog swatches are copied into the Workbench design list.
- [helpers.py](gen/helpers.py) defines shared chords, song sections and markup. [build.py](gen/build.py) sets the page positions and checks the canvas inventory. The original Roland Voicing study keeps the name [Main.dc.html](project/Main.dc.html).
- [Typefaces and licenses](project/fonts/README.md) travel with the boards. Keep the fonts directory beside the HTML files.

Rebuilding requires Python 3.12 or later, Node.js 18 or later, npm and Chromium. Set `CHROMIUM` if the executable is outside `/usr/bin/chromium`. From the repository root, run

```sh
cd musicians/panels
npm ci --ignore-scripts
npm run build
npm test
```

The build replaces the generated artboards, canvas and PNGs. The test reads them without rewriting them. It checks dimensions, font loading, label bounds, overlapping text and button geometry in offline Chromium. It also exercises every gallery selection at desktop and phone widths. These checks cover visual mockups. They do not exercise a DAW or audio plug-in.

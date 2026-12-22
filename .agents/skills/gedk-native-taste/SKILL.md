---
name: gedk-native-taste
description: Art-direct, restyle or critique a native gedk music tool from the design philosophies of music hardware (Roland, Moog, Yamaha, Teenage Engineering, Buchla, Korg, Elektron, pad samplers, stompboxes, amplifiers). Use when designing musician tools, choosing a visual lineage, comparing layouts, checking control reach or demonstrating visual improvements.
---

# Design for the hands and eyes

Start with the task that survives an interruption. Write down what the user must see from a distance, what they change repeatedly, what can wait, and what happens if they miss. For a live rehearsal the next section and time to the change can matter more than the project title. In a studio the player may be comparing the decay of two echoes, one hand still on an instrument.

## Instruments, not websites

Music software is read like hardware. Players expect every control to be on the panel and labelled, a scale around anything that turns, a lamp on anything that latches and a signal path they can follow. Web taste rules about hiding chrome, soft cards and generous empty pages do not transfer. Draw from the instrument makers instead.

Choose one [hardware lineage](references/lineages.md) per product and answer its six questions before drawing: material, legend, control, feedback, layout and signal colour. Commit to it across every surface. A panel that borrows a Moog knob, a Roland LED and a web card reads as a costume.

Translate the philosophy and never imitate the maker. The product's own name is the only brand on the panel. Do not use a manufacturer's name, logo, wordmark, model name, or a recreated layout of a specific product.

## Panel, not page

Web habits leak into instrument panels and make them read as a landing page with knobs. Cover the text: if what remains looks like blocks of content rather than controls, displays and material, start again.

- **No mastheads or corner banners.** Never put big title/brand labels or banners in corners or across the top/bottom, and never add a subtitle/tagline strip. The host window or frame title bar already names the plugin; keep panel text minimal (terse 9–11 px printed silkscreen legends, tabular numeric readouts, and compact symbols only) and let controls and displays carry the surface.
- **No hero type.** Large characters exist only inside a display, drawn in that display's technology (segments, dot matrix, vacuum fluorescent, OLED pixels), in a window sized like the real part. A section name readable across a room is a bright LED or LCD readout, not a big word set on the panel. Panel legends use one size, two at most, and sit printed beside the control, not inside a card.
- **No copy.** No taglines, no explanatory sentences, no "how it works" diagrams in prose. Legends are nouns, values and units: REPEATS, 1/4, 500 ms. Keyboard shortcuts print as small secondary legends under the control they trigger, like a shift function.
- **No call to action.** Export, undo and save are utility buttons, the same cap as their neighbours, grouped where a unit keeps its system keys. Emphasis belongs to the transport and the main performance control, and comes from size, position and a lamp rather than a filled colour block.
- **No free-floating charts.** A waveform, voice-leading graph or position bar is display content at display resolution, or a row of lamps. It is never a chart laid on the panel.
- **A drilled grid.** Controls sit on a regular pitch in rows and columns, as if the holes were drilled. Sections are bounded by printed lines, colour fields or a change of material, never by rounded cards with headings. Controls take most of the area; displays take a minority.

## Studio hardware craft (no plugin slop)

A panel reads as a professional tool when it looks like the software musicians already trust: Vital, Surge XT and Live devices. Imitation hardware (wood cheeks, screws, glossy caps, a lamp on every button) reads as a toy at plugin scale. Playful directions such as Playroom or Scandinavian Portable keep the same discipline; their colours mean groups.

- **Software by default.** Solid panels, arc knobs on a flat well, flat buttons with a hairline edge that fill with the accent when engaged, slim faders with a value fill, and flat meters. No texture, gloss, bevels or glow outside emissive displays.
- **Hardware only when the brief names it.** Then name the reference object first (a console strip, a rack unit, a modular case) and draw it with restraint: one top-left light, a few materials, shallow caps and little gloss. Four gallery systems do this: Studio Heritage, West Coast Modular, Broadcast Desk and Mastering Rack.
- **One accent.** Use it for value, selection and active state. Red is reserved for stop and clipping.
- **Signal left to right, in sections.** A section is a flat panel with its title inside, or a ruled title on hardware. Never put cards inside cards.
- **Importance is size.** Use three knob sizes at most: hero `36 px`, main `28 px`, trim `22 px`. Never build an equal grid of knobs. A row of identical keys is fine only when spacing and colour group it by function, as on a drum machine.
- **Plugin scale, natural size.** Work at the density of Surge XT, Vital and Live devices. An editor has a preset bar, the display across the top and its sections in one row under it, so it is as wide as that row (the gallery's software editors run from `440×220` to `610×265`). Controls never grow or spread out; spare width goes to sections in proportion to their content. If controls do not fit, restructure the section rather than shrinking them.
- **Print each name once,** on the panel or inside the button, with no icons. Under a knob print its name, then its value in small tabular mono, as a Live device does. Show every switched state with a filled button (a lamp on hardware), and never put `−`/`+` buttons beside a knob or fader.
- **Meters have fixed zones.** Green, amber and red sit on the channel, dim when unlit, and the level only lights them. Draw a peak hold, and never a stretched gradient.
- **Draw every state:** dragging, active, clipping, disabled and keyboard focus. Keep hit targets at least `24 px`, even when the drawing is smaller.

## Release formats

Audio plugins do not have a fixed window size. Fit the panel cleanly to its controls at **plugin scale**—neither cramped postage stamps nor padded web boxes—with zero empty canvas waiting for headers or filler chrome.

- **Unconstrained plugin window (default):** No fixed dimensions. A preset bar (`20 px`: preset name, browse arrows, A/B and scale), the display across the top, then one row of sections; the editor is as wide as that row (the gallery's software editors run from `440×220` to `610×265`, and its Live bodies from `285` to `530 px` wide):
  - Legends: `8.5 px`, upper-case and tracked (or one mono), with tabular numerals for values
  - Knobs: hero `36 px`, main `28 px`, trim `22 px`, an arc around a flat well with its name and value under it. Note values (`1/4`, `1st`) print as the value, not as detents around the knob.
  - Buttons: flat `28×18 px` with the legend inside, filled with the accent when engaged; division and source choices sit in a row `2 px` apart; pads `40×26 px`; faders with a hairline slot, a value fill and a thin cap
  - `6 px` between sections, `6 px` between controls, `10 px` inside the panel edge
  - No web mastheads, padded rounded cards, `−`/`+` buttons beside knobs, or filler chrome
  - Offer discrete scale steps (`100`, `125`, `150`, `200%`) rather than free resizing so the drilled grid and displays stay crisp.
- **Optional Live device strip (`169 px` height):** Only when the user checks **Live height**. Constrain the device body height to exactly `169` logical pixels (excluding the host title bar, which Ableton Live draws — never draw a fake one), with no other size constraint. Put the display at full height on the left, then stack controls two or three deep so the sections fill the height, using hero `32 px`, main `26 px` and trim `21 px` knobs, `24×16 px` buttons, `34×22 px` pads, `8 px` legends, `4 px` section gaps and `6 px` insets.

Use the [panel studies](../../../musicians/panels/README.md) as visual references. Check the rendered panel with realistic worst-case content, including the longest chord name and a muted part, before calling it done.

## Art direction

Preserve the app's established identity on a redesign unless the request is to move it to another lineage. Use one distinctive working object large enough to operate. A chord diagram can tell a musician which note moves. A reel can show the transport running. A still must show the task even with animation disabled.

1. Begin with a useful live state and draw it in grayscale. Check what reads first at a quarter of the desktop size. Raise one value or object in the hierarchy, then reduce the visual weight of its neighbours. Keep the main action and the current result visible together.
2. Name the lineage's roles: panel, inset, legend ink, dim legend, signal colour and lamp. The signal colour means "live" and appears nowhere else. If a colour identifies a voice or an encoder, carry it into the keyboard, the screen and the legend. Pair state with a lamp, position or shape as well as colour. Check critical text pairs, including silkscreen on dark panels and digits in an LED or LCD window, using `gedk_native::ergonomics::contrast`. A working target is 4.5 for ordinary labels. Check the pixels on variable backgrounds.
3. Print legends like a panel: every control labelled, scales around rotary controls, units beside readouts, section headers that bound groups. Establish common outside edges and a baseline shared by controls of the same kind. Reserve the width of the widest value so controls stay still. Test long titles, a two-digit counter, a sharp or flat chord and a live error. Load custom faces through the native app and keep their licences with the source.
4. Make physical affordances honest. A key depresses within its slot. A button press keeps the hit box stationary. A knob's pointer, scale and value share one start angle. The transport stays in place as a section changes. Material exists to explain how the object works: wood frames, knurling, screws and shadows must leave text and controls legible. Use the [native controls guide](../gedk-native/SKILL.md) and [motion guide](../gedk-native-motion/SKILL.md) for implementation.

## Draw the hardware natively

In a native `canvas`, calculate each centre from the allocated bounds and convert angles to points once per part. Couple reels, lamps and meters to transport phase. A bypassed effect may leave a motor turning, but it must visibly change the signal path. Give a fine adjustment a slider role, a numeric value, keyboard steps and a drag policy that still works when the pointer leaves the track.

Drive keys, chord text, screen graphics and lamps from the same model values. Keep the lowest and highest note visible through an inversion. Give each section the same horizontal interval in the score, waveform and hit test. Segment, dot-matrix and OLED readouts should use a face whose digits hold a fixed width.

## Prototype the interaction

Hold content, tempo, window and action order fixed for a comparison. A lineage study keeps every control, value and shortcut of the shipped app and changes only the art direction, so the same checks apply to each variant. Give the variants a reason such as short reach with a right hand, clear sightlines to a score or large keyboard labels. Avoid choosing by a single aggregate score.

- Test frequent actions with a pointer and keys. Begin around 44 logical pixels on the short side for performance controls. Consider 32 for compact secondary controls. Treat these as design aims. Verify actual hits when controls share an edge. Keep destructive and routine actions separate.
- Change the model once per intent. Share that model across the drawing, playback and WAV path. Recheck the next press before the first animation ends. Keep a fast way back from a wrong choice.
- Check count-in, mute, bypass and a disabled action with the sound muted. Listen to the same changes with the screen hidden. Leave beat information available when reducing decorative motion.

## Prove the change

Follow the [native review procedure](references/rehearsal.md). Compare the same cases before and after, then exercise fresh content. Look at full frames, especially during feedback. Report control geometry separately from users' experience. Record generated input, any device substitutes and the exact scope of visual review.

For a requested film use [native stageshow](../gedk-native-stageshow/SKILL.md). Show a sequence with a musical consequence. Give each edit enough time to hear the consequence. Render the actual view with the same fonts and colours as the desktop application.

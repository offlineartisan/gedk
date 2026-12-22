---
name: gedk-native-stageshow
description: Plan, capture and rehearse a gedk-native product walkthrough, app still, animation or demo film using native rendered frames and real view interactions. Use for timed cursor paths, contact sheets, audio edits, frame analysis and MP4 export.
---

# Record the working view

Decide whether the request calls for a real-time desktop recording or a deterministic performance. The [film driver](../../../musicians/rehearsal/examples/film.rs) renders a scripted native view at exact timestamps. Disclose this when presenting it. A wall-clock performance or Workbench speed claim needs a separate uninterrupted capture of the actual desktop and a visible time reference.

## Write the shot list

1. Identify the musician's immediate question. For instance, “can I hear the bass alone, then return to the band without losing my mix?”
2. Read the native theme, typography, track order, action names and default state. Use the actual app root and original or authorized audio. Keep a working surface large enough to read. Stage a credible session before the first frame.
3. Pick three to five visible decisions. For Foldback, hear the band, solo Bass, recall Rhythm, compare Lead, restore Stage. Let the listener hear at least one phrase around the main edit. At 120 BPM a four-beat bar lasts two seconds.
4. Decide what should change and what should stay put. A zoom changes pixels and keeps the audio identical. A new accent shifts the audible attack. A silent bar keeps its place in the count. Write assertions for both sides.

## Wire the performance

Register the native root, seek function, state reader, current audio renderer and timed action list in the film example. The bundled example uses integer seconds, 30 fps and a locked tempo. For tempo changes, preserve fractional bar phase when crossing a segment and recompute the sample mapping.

Resolve the target by actionable role and current accessible name. Move the cursor to its measured center, inject pointer down and up, then render again. Give motion a short settling interval before the click. Verify the domain state changed. Fail the capture if a target is ambiguous. Keep the result visible before moving away. Avoid overlays on the task itself.

Build the soundtrack from the edited model at each release. Keep phase across edits and soften sample discontinuities at splices. The supplied mono track uses 5 ms transitions and a short fade at the end. Check a stereo export separately when panning matters.

## Rehearse and deliver

From the repository root run `musicians/lab film`. The driver needs FFmpeg with libx264 and AAC. Review sheets use Python and Pillow. The default output is `target/musicians/films`.

For [Voicing, Spool and Calltime](../../../musicians/ENCORE.md), use `musicians/lab performances`. Their five releases land on bar lines. Set `GEDK_LAB_OUT` to a fresh folder before changing a layout. Match the same musical decisions in both recordings and compare the coordinates in each performance's `frames.csv`.

- Open each numbered contact sheet and zoom into frames near a label change, click or discontinuity. Read `frames.csv`. Changed pixel counts exclude the composited cursor. Review sudden spikes and frozen intervals in context.
- Check the frame before and after release for hover changes, truncation and stale readouts. Check the first and last frames together if a loop is requested. These example clips are finite performances with an audio fade.
- Check duration, dimensions, frame count, audio stream and decodability. Make sure the action can still be understood with sound off. Identify which actions actually changed the audio.
- Re-record from the native app after fixing a problem. Keep scripts, timing and evidence alongside the deliverable. Report synthetic content and clock assumptions. Avoid presenting the performance as a latency measurement.

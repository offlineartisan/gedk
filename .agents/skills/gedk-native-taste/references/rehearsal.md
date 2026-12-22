# Native review procedure

Run the commands at the root of the gedk checkout. Use a fresh `GEDK_LAB_OUT` for each candidate. Capture builds in comparable conditions.

```sh
GEDK_LAB_OUT="$PWD/target/design-a" musicians/lab desks
python3 musicians/rehearsal/reach.py target/design-a/desks/runs.jsonl
```

The first command covers the three musician desks. For a single desk use the [driver](../../../../musicians/rehearsal/src/main.rs) after building it. Substitute the product name and output folder. Keep the same first ID and count when measuring the next revision.

```sh
target/release/rehearsal target/design-a/matched spool 0 40 1
python3 musicians/rehearsal/sheets.py target/design-a/matched --side end
python3 musicians/rehearsal/verify.py target/design-a/matched/runs.jsonl
```

Repeat the matched run in a second folder after the edit. Compare the two logs with `python3 musicians/rehearsal/reach.py --compare target/design-a/matched/runs.jsonl target/design-b/matched/runs.jsonl`. The comparison pairs IDs and checks the sequence and window parameters. It recomputes the four segments from the recorded coordinates. Verify that the music and the meaning of each action remained the same.

To wire another project, point the driver to the actual view factory and register the app in the desktop trial list. Use a state reader that includes musical decisions and excludes elapsed time, hover and transition progress. Choose five consequential actions available in every trial. Use separate targeted tests for gestures and keys. Changing the action sequence between designs invalidates travel comparisons.

## Read the evidence

- **Layout coverage.** Every 40 consecutive desktop IDs cover eight sizes crossed with five variants. View both the starting state and the longest label in context. The contact sheets preserve aspect ratio. Open a full frame when pixels are in doubt.
- **Hit testing.** [Reach](../../../../musicians/rehearsal/src/desk.rs) replays the sequence in a second native window. It clicks near one of the four edges, rotating by ID and step. A mismatch means a target moved, consumed the wrong click or yielded a different model. Inspect the first mismatch before later ones.
- **Distance.** Sum the four straight segments between five target centers. Compare identical tasks at the same size. The report also divides each path by that window's width. A shorter path is useful if spacing, distinct actions and keyboard access survive.
- **Stability.** Max shift compares the centers of named buttons still present after each step. Check relabeled controls separately. A zero gap can be reasonable on a keyboard. Test the boundary directly.
- **Feedback.** The log records changed pixels on release and 350 ms later. Confirm the correct value and the actual sound. Transport alone changes pixels. Check paused, playing and reduced-motion states.
- **Limits.** A text origin can be in bounds while the last letter clips. A slightly off-center click can still miss a one-pixel defect. These are reasons to inspect real frames and try the instrument directly.

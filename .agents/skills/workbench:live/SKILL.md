---
name: workbench:live
description: Run a visible GEDK Workbench session on this Hyprland desktop, operate the UI while building, and record a real-time video with its own audio. Use when the user requests a live Workbench build, walkthrough or screen takeover.
---

# Workbench live

Follow [workbench](../workbench/SKILL.md) for the app, release choices, pixel checks and exports. Use the visible session below in place of its offscreen tour. Keep the window open throughout. Retain the normal offscreen workflow for ordinary /workbench requests.

## Start before building the app

From the GEDK repo run the following, substituting the chosen project paths. The source pane displays Rust files directly under the supplied src directory. Use only the intended app's sources and safe build output. The session records its own Xwayland screen, pointer and Pulse sink, and routes its audio to the current speakers. It leaves the other monitor, host windows, and microphone out of the recording.

```bash
L="$HOME/.codex/skills/workbench:live/scripts/live"
cargo build --offline -p gedk-workbench --bin gedk
"$L" start "$HOME/Videos/Workbench/$slug-$(date +%Y%m%d-%H%M%S).mp4" "$member/src"
"$L" shot "$scratch/start.png"
```

This helper uses the local Hyprland Lua dispatchers, systemd user services, Xwayland, xauth, Python Xlib and Pillow, fontconfig, pactl and FFmpeg. The window needs 1600 × 960 logical pixels. One session runs at a time. If the previous recording is complete, save any work before closing its Xwayland window to start a new session. On startup failure inspect `journalctl --user -u workbench-live -n 30`. Leave any unrelated active session alone.

## Work in view

- Read each screenshot. Locate the next control from current pixels. Use `"$L" click X Y`, `move X Y`, `drag X1 Y1 X2 Y2` `key Escape` or `type "printable ASCII"` in the nested desktop. Recheck the result with `shot` after layout changes. Use the visible setup choices and exercise real controls. Leave time to see and hear edits. Never send keystrokes to the outer desktop.
- Use `"$L" note "short public status"` to explain the current task. Run builds and tests via `"$L" run cargo test --offline --workspace` from the app workspace. Edits appear automatically. Keep private information out of commands and notes.
- For a dry run use the isolated canvas. To load a new project via the stores, stage the workspace with the [registration procedure](../workbench/COMPUTER-USE.md) in `$(cat "$XDG_RUNTIME_DIR/workbench-live/data-path")/workbench` before any project is loaded, then `"$L" reload`. This restarts just the Workbench inside the recording. The dedicated live cache is `~/.cache/gedk-live/btv/workbench`. Use its frames directory when seeding live QOI previews. Prefer normal app hot reload for subsequent edits. Do not submit a second agent task from the chat setup.
- Launch additional native tools via `"$L" run COMMAND ...`. The helper routes their display, audio, Workbench data and cache into this session. Keep their controls in the left 1208 pixels. Close only the extra windows you launched.

## Finish

Release any sounding notes. Run `"$L" stop` to finalize and probe the MP4. The interactive window stays open. Stop even if the build fails. Closing the window also ends capture. A resize or two-hour limit stops recording. Use `"$L" close` to retire the session when requested. Verify the video decodes, inspect frames from key changes and check the audio if relevant. Link the MP4, project and test results. Describe what was recorded, any gaps, and any separate accelerated or edited excerpts.

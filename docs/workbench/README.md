# New product setup

[Open the setup wireframe](new-product.html) locally to try the flow without creating an app. The wireframe keeps your choices in the page until reload. In Workbench, start in **Chat** on the left.

## First launch

On an empty profile, Workbench offers a short tutorial. Choose **Connect T3 Code** with T3 Code running, then approve **GEDK Workbench** in the browser. Use **Reopen approval** if you lose the tab. Workbench remembers the connection on this device. To disconnect, open **Details → Settings** in a chat.

You can **Take the tour** without connecting. Switch between two example designs and try **2** to fit the selected frame and **0** to see both frames. The examples stay local and leave your projects and drafts alone. Finish, skip or press **Escape** to dismiss the tutorial. Use **Actions → Welcome & T3 Code** to connect later or replay it.

## 1. Choose the panel layout

Select **Desktop app** or **Audio plugin** from **Panel layout**. A desktop app also takes a **Window style**: **Linux**, **macOS** or **Windows**. Each style follows that platform's window chrome. A Linux header bar carries the actions and round window controls. macOS puts traffic lights over a full-height sidebar. Windows has caption buttons and a command bar. Linux is the default. Audio plugins have no fixed size constraint — shrink the window tightly around its controls at dense hardware/plugin scale (like Surge XT). Check the optional **Live height** checkbox (unchecked by default) to constrain only the height to **169** logical pixels for an Ableton Live device body, excluding the host title bar.

| Option | Size constraint |
| --- | --- |
| Unchecked (default) | None — shrink tightly around the controls at dense plugin scale |
| **Live height** (optional) | 169 logical pixels high, excluding the host title bar; width shrunk tightly to controls |

The target guides the design of the app. Choosing it does not package a plugin.

## 2. Choose a design system

Select **Choose design** to see the [panel studies](../../musicians/panels/README.md). Audio plugins offer 20 design systems, shown either unconstrained or at 169 px Live height depending on the checkbox. Desktop apps offer 10 flat [desktop systems](../../musicians/panels/README.md#desktop-systems), each a variation on a well-known company's visual language with OKLCH palettes. The gallery draws them in the chosen window style; switch **Linux**, **macOS** or **Windows** under the guide to compare. Each column groups Spool, Voicing and Calltime in one style. The gallery wraps to a new row of columns to fit the canvas.

On the Workbench canvas, click any preview to center it. Choose another design in Chat to compare the same instrument, or use **Preview on** to switch between Spool, Voicing and Calltime. Drag or scroll to pan, use **Ctrl + scroll** to zoom and select **Show all designs** to see the whole gallery again. Use ↑ and ↓ in the design list to cycle styles. If you already have apps open, **Show apps** or **Esc** returns to your canvas. **Show preview** brings the comparison back.

With the [Audio Instruments suite](../../musicians/panels/playable/README.md) installed, choose one of the 15 new systems and a device. Use **Open Spool**, **Open Voicing** or **Open Calltime** above the gallery to run that device on the canvas. Click **Play** and try an edit. **Show preview** returns to the gallery with your draft intact.

## 3. Write and review the brief

Select **Write brief**. Describe who will use the app and what they need to do. The brief starts empty. The text never changes your design system or target. Use **Change design** and then **Change layout** to revisit either choice without losing the draft.

Select **Review** or press **Ctrl+Enter** to check the brief and both choices. In Workbench, only **Build app** sends them to T3 Code. The new app saves its design system and panel layout for later edits.

## 4. Follow the build

**Build app** opens an empty canvas for the new app and centers a pending frame on it. The frame shows when the brief is sending, when the agent needs a reply and when Workbench is checking for the new app. Once the app appears, compilation and startup happen in its place. Use the chat for follow-ups. **New app** becomes available at the top of the chat when the agent and workspace check finish.

If the brief fails to send, Chat keeps it in the composer. Select **T3 Code setup** in the pending frame to check the connection, then return to Chat and select **Send** to retry.

When you reopen a saved canvas, Workbench fits the apps into view. Nothing runs until you select a frame. Named views are still available under **Canvas**.

## 5. Work on the app one view at a time

The agent splits the app by moment of use, such as before, during and after a rehearsal, and writes that plan first. A small tool stays one view.

Each planned view shows as a dashed frame that says when it is used, what it shows and what it leaves out. Arrows show how people get from one view to another. You can ask for a different plan while the views are being built, if your agent takes messages during a run. Otherwise, the chat says to wait until the run ends. A view takes the place of its dashed frame when it is ready.

What you send depends on what is selected:

| Selected | Above the message box | What the agent may change |
| --- | --- | --- |
| Nothing | **Editing the whole app** | Every view |
| A view | **Editing** and the name of the view, on a filled bar | That view |
| Several views | **Editing** and their names | Those views |

Select a view by clicking it on the canvas or in the list in **Chat**. Drag across the canvas or hold **Shift** to select several. To go back to the whole app, select **×** on the bar or click the empty canvas. Each message you sent keeps a mark of what it was about.

If a change to one view would also alter another, the agent asks first and marks the other view **would change too**. If a run changes files outside the view you selected, the chat says so when it ends.

One view runs at a time. The others show a picture, which is taken again after the agent changes their code. Select a view to use it, pause it or change its preview size.

The app menu at the top switches between app canvases and starts a new app. Apps you import, and apps made before this change, stay on **Shared canvas**.

### Declare views yourself

Add the views to the app's `Cargo.toml`. A view without `panel` shows as planned.

```toml
[package.metadata.workbench]
title = "Rehearsal player"

[[package.metadata.workbench.views]]
id = "setlist"
title = "Setlist"
purpose = "Pick tonight's songs"
when = "Before the band starts"
shows = "Songs in order, their length and what is ready"
leaves_out = "Transport and mixing"
opens = [{ view = "rehearse", label = "Play" }]
panel = "crate::views::setlist::Setlist"
```

`panel` names a type that implements `gedk::host::HostView`. The Workbench generates the module that hosts it, so the app does not export `gedk_module` for its views.

To replay the whole flow with a scripted agent and save pictures of it, run `cargo run -p gedk-workbench --example workbench_shot -- <app-dir> <out-dir> --views`.

## Loading and agent feedback

See [Activity feedback in GEDK](activity.md) for state choices, the Workbench guardrail and the offscreen pattern lab.

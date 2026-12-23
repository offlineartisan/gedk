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

Select **Review** or press **Ctrl+Enter** to check the brief and both choices. In Workbench, only **Build app** sends them to T3 Code. The new frame saves its design system and panel layout for later edits.

## 4. Follow the build

After **Build app**, the canvas centers the pending frame. It shows when the brief is sending, when the agent needs a reply and when Workbench is checking for the new app. Once the app appears, compilation and startup happen in the same frame. Use **App chat** for follow-ups. **New app** becomes available below the conversation when the agent and workspace check finish.

If the brief fails to send, Chat keeps it in the composer. Select **T3 Code setup** in the pending frame to check the connection, then return to Chat and select **Send** to retry.

When you reopen a saved canvas, Workbench fits the apps into view. Select a frame to run it. Named views are still available under **Canvas**.

## Loading and agent feedback

See [Activity feedback in GEDK](activity.md) for state choices, the Workbench guardrail and the offscreen pattern lab.

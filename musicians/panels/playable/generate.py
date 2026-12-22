"""Compile panel layout trees into independent native Workbench crates."""
import argparse
import json
import math
from pathlib import Path
import shutil
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE.parent / "gen"))
import boards
import screens
from systems import SYSTEMS

THEMES = SYSTEMS[5:]
DEVICES = ["spool", "voicing", "calltime"]
HEADER = 12  # the native window draws its 18 px header; the board's top inset is 10 px


def size(d, dev, fmt):
    """Each board has its own natural size, so read it from the artboard."""
    b, _ = boards.board(d, dev, fmt)
    return b.w, b.h


def layout(d, dev, compact):
    """Lower the artboard's own cells to logical pixels for the native panel."""
    parts = boards.cells(d, dev, "live" if compact else "window")
    if not compact:
        parts = [(k, a, x, y + HEADER, w, h) for k, a, x, y, w, h in parts]
    assert any(p[1] == "play" for p in parts), (d["slug"], dev)
    out = []
    for kind, action, x, y, w, h in parts:
        assert min(w, h) >= 12, (d["slug"], dev, kind, action, w, h)
        out.append(f'    Cell("{kind}", "{action}", {x:.2f}, {y:.2f}, {w:.2f}, {h:.2f}),')
    return '&[\n' + '\n'.join(out) + '\n]'


def palette(d):
    st = screens.style(type("B", (), {"d": d})())
    voices = d["knob"].get("caps") or [d["accent"], d["lamp"], d["dim"], d["ink"]]
    key = d["key"]
    face = key["face"] if key["face"].startswith("#") else d["panel"]
    glass = st["bg"][1] if st.get("bg") else d["panel"]
    return [*d["colors"], glass, st["fg"], face, key["ink"], d["knob"].get("cap", d["knob"].get("body", "#1a1a1a")), *voices[:4]]


def generate(dest, replace):
    if (dest / "Cargo.toml").exists() and not replace:
        raise SystemExit("Destination already exists. Use --replace to regenerate this suite.")
    dest.mkdir(parents=True, exist_ok=True)
    members = []
    for t in THEMES:
        for dev in DEVICES:
            width, _ = size(t, dev, "live")
            style = t["slug"]
            package = f"{style}-{dev}"
            members.append(package)
            src = dest / package / "src"
            src.mkdir(exist_ok=True, parents=True)
            (src.parent / "Cargo.toml").write_text(f'''[package]
name = "{package}"
version = "0.1.0"
edition = "2024"
publish = false

[package.metadata.workbench]
root = "crate::create_app"

[dependencies]
gedk.workspace = true

[[bin]]
name = "{package}"
path = "src/main.rs"
test = false
''')
            ident = package.replace("-", "_")
            (src / "main.rs").write_text(f'''fn main() -> gedk::platform::Result<()> {{
    gedk::run({ident}::window_options(), |cx| {ident}::create_app(cx.app))
}}
''')
            colors = palette(t)
            assert len(colors) == 12 and all(c.startswith("#") and len(c) == 7 for c in colors), (style, colors)
            palette_ = ", ".join(c.replace("#", "0x") for c in colors)
            win_w, win_h = size(t, dev, "window")
            win_h += HEADER
            (src / "design.rs").write_text(f'''use crate::panel::Cell;
pub const STYLE: &str = "{style}";
pub const NAME: &str = "{t["name"]}";
pub const DEVICE: &str = "{dev}";
pub const LIVE_WIDTH: u32 = {width};
pub const WINDOW_WIDTH: u32 = {win_w};
pub const WINDOW_HEIGHT: u32 = {win_h};
pub const COLORS: [u32; 12] = [{palette_}];
pub const STANDARD: &[Cell] = {layout(t, dev, False)};
pub const LIVE: &[Cell] = {layout(t, dev, True)};
''')
            for file in ["lib", "app", "audio", "panel", "engine"]:
                shutil.copyfile(HERE / f"{dev if file == 'engine' else file}.rs", src / f"{file}.rs")
            shutil.copyfile(REPO / "crates/gedk-workbench/src/workbench/node_bus_client.rs", src / "node_bus.rs")
    (dest / "Cargo.toml").write_text('[workspace]\nresolver = "2"\nmembers = ' +
        json.dumps(members, indent=2) + '\n[workspace.dependencies]\ngedk = { path = ' +
        json.dumps(str(REPO / "crates/gedk")) + ' }\n')
    if not (dest / "Cargo.lock").exists():
        shutil.copyfile(REPO / "Cargo.lock", dest / "Cargo.lock")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--replace", action="store_true")
    args = parser.parse_args()
    generate(args.destination.resolve(), args.replace)

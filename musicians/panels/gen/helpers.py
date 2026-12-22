"""Shared markup helpers for the music-hardware taste studies canvas.

Each artboard is a static .dc.html composition. Generators write the
finished markup; nothing in an artboard builds UI at runtime.
"""
import math, os, random

ROOT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "project")

# The four chords Voicing plays, with spread voicings low to high.
PROGRESSION = [
    ("Dbmaj7/F", "I", ["F4", "C5", "Db5", "Ab5"]),
    ("Bbm7/Db", "vi", ["Db4", "Ab4", "Bb4", "F5"]),
    ("Ebm7/Gb", "ii", ["Gb4", "Db5", "Eb5", "Bb5"]),
    ("Ab7/C", "V", ["C4", "Gb4", "Ab4", "Eb5"]),
]
HELD = ["F4", "C5", "Db5", "Ab5"]  # Dbmaj7/F, first inversion, spread

SECTIONS = ["Verse", "Chorus", "Bridge", "Outro"]
PARTS = ["Drums", "Bass", "Keys", "Guitar"]  # Keys is muted in every study

WHITE = ["C", "D", "E", "F", "G", "A", "B"]
BLACK_AFTER = {"C": "Db", "D": "Eb", "F": "Gb", "G": "Ab", "A": "Bb"}
SHARP = {"C#": "Db", "D#": "Eb", "F#": "Gb", "G#": "Ab", "A#": "Bb"}


def page(title, body, helmet_css="", w=1280, h=720, lang="en"):
    """Wrap body markup in the artboard skeleton."""
    return f"""<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<title>{title}</title>
<link rel="stylesheet" href="./fonts/faces.css">
</head>
<body>
<x-dc>
<helmet>
<style>
x-dc{{display:block}}
body{{margin:0}}
button{{font:inherit;color:inherit;cursor:pointer}}
{helmet_css}
</style>
</helmet>
{body}
</x-dc>
<script type="text/x-dc" data-dc-script data-props='{{"$preview":{{"width":{w},"height":{h}}}}}'>
class Component extends DCLogic {{
  renderVals() {{
    return {{}};
  }}
}}
</script>
</body>
</html>
"""


def write(name, html):
    path = os.path.join(ROOT, name)
    with open(path, "w") as f:
        f.write("\n".join(line.rstrip() for line in html.splitlines()) + "\n")
    print(name, len(html), "chars")
    return path


def keyboard(width, height, first_octave=3, whites=22, *, held=None,
             white_css="", black_css="", held_white_css="", held_black_css="",
             black_ratio=0.62, black_w_ratio=0.58, gap=2, label_c=None,
             marker=None, aria="Keyboard"):
    """Absolute-positioned keyboard. held: set of note names like 'Db5'.

    marker(note, is_black) may return extra markup placed inside a held key.
    label_c(note) may return a label for C keys.
    """
    held = set(held or [])
    kw = (width - gap * (whites - 1)) / whites
    out = [f'<div role="img" aria-label="{aria}" style="position: relative; width: {width}px; height: {height}px">']
    blacks = []
    for i in range(whites):
        name = WHITE[i % 7]
        octave = first_octave + i // 7
        note = f"{name}{octave}"
        x = i * (kw + gap)
        is_held = note in held
        css = held_white_css if is_held else white_css
        inner = ""
        if is_held and marker:
            inner += marker(note, False)
        if name == "C" and label_c and not is_held:
            inner += label_c(note)
        out.append(f'<div aria-hidden="true" style="position: absolute; left: {x:.1f}px; top: 0; width: {kw:.1f}px; height: {height}px; box-sizing: border-box; display: flex; flex-direction: column; justify-content: flex-end; align-items: center; {css}">{inner}</div>')
        if name in BLACK_AFTER and i < whites - 1:
            bnote = f"{BLACK_AFTER[name]}{octave}"
            bw = kw * black_w_ratio
            bx = x + kw + gap / 2 - bw / 2
            b_held = bnote in held
            bcss = held_black_css if b_held else black_css
            binner = marker(bnote, True) if (b_held and marker) else ""
            blacks.append(f'<div aria-hidden="true" style="position: absolute; left: {bx:.1f}px; top: 0; width: {bw:.1f}px; height: {height * black_ratio:.1f}px; box-sizing: border-box; display: flex; flex-direction: column; justify-content: flex-end; align-items: center; z-index: 1; {bcss}">{binner}</div>')
    out += blacks
    out.append("</div>")
    return "\n".join(out)


def wave(n, seed=7, section_len=None):
    """Deterministic backing-track envelope: list of 0..1 heights, n bars.

    Decays from a hit every 16 samples, like the Calltime waveform.
    """
    rnd = random.Random(seed)
    vals = []
    for i in range(n):
        phase = i % 16
        hit = 1.0 if phase == 0 else (0.72 if phase == 8 else 0)
        base = 0.85 * math.exp(-phase % 8 / 3.2) if phase % 8 == 0 or True else 0
        v = 0.32 + 0.55 * math.exp(-(phase % 8) / 2.6) + rnd.uniform(-0.06, 0.06)
        if hit:
            v = max(v, 0.9 * hit + rnd.uniform(0, 0.1))
        vals.append(max(0.12, min(1.0, v)))
    return vals


def knob_ticks(cx, cy, r, n=11, start=-135, end=135, length=6, color="#fff", width=1.5, labels=None,
               label_r=None, label_css=""):
    """SVG tick marks (and optional numeric labels) for a rotary scale."""
    parts = []
    for i in range(n):
        a = math.radians(start + (end - start) * i / (n - 1) - 90)
        x1, y1 = cx + r * math.cos(a), cy + r * math.sin(a)
        x2, y2 = cx + (r + length) * math.cos(a), cy + (r + length) * math.sin(a)
        parts.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{color}" stroke-width="{width}"/>')
        if labels:
            lr = label_r or r + length + 9
            lx, ly = cx + lr * math.cos(a), cy + lr * math.sin(a)
            parts.append(f'<text x="{lx:.1f}" y="{ly + 3.5:.1f}" text-anchor="middle" style="{label_css}">{labels[i]}</text>')
    return "".join(parts)


def pointer(cx, cy, r0, r1, frac, start=-135, end=135, color="#fff", width=3):
    a = math.radians(start + (end - start) * frac - 90)
    return (f'<line x1="{cx + r0 * math.cos(a):.1f}" y1="{cy + r0 * math.sin(a):.1f}" '
            f'x2="{cx + r1 * math.cos(a):.1f}" y2="{cy + r1 * math.sin(a):.1f}" '
            f'stroke="{color}" stroke-width="{width}" stroke-linecap="round"/>')


def arc_path(cx, cy, r, a0, a1):
    """SVG arc path from angle a0 to a1 (degrees, 0 = up, clockwise)."""
    p0 = (cx + r * math.sin(math.radians(a0)), cy - r * math.cos(math.radians(a0)))
    p1 = (cx + r * math.sin(math.radians(a1)), cy - r * math.cos(math.radians(a1)))
    large = 1 if (a1 - a0) % 360 > 180 else 0
    return f"M{p0[0]:.1f} {p0[1]:.1f} A{r} {r} 0 {large} 1 {p1[0]:.1f} {p1[1]:.1f}"

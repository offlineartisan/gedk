"""After Moog's design language: walnut cheeks, black panel, knurled knobs,
rocker switches, jewel lamps, cream analog meters. Signal flows left to right."""
import math, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, wave, knob_ticks, arc_path, PROGRESSION, HELD, SECTIONS, PARTS

INK = "#efe9dc"      # silkscreen
DIM = "#b3a993"      # secondary silkscreen, 7:1 on panel
AMBER = "#e8a33a"
PANEL = "#111111"
CSS = """
.wood{background-color:#4b2a18;background-image:repeating-linear-gradient(92deg,rgba(0,0,0,.18) 0 2px,transparent 2px 7px,rgba(255,210,160,.06) 7px 9px,transparent 9px 15px),linear-gradient(180deg,#6a3d22,#3f2213)}
.knurl{background:repeating-conic-gradient(#2b2b2b 0 3deg,#0b0b0b 3deg 6deg);box-shadow:0 4px 8px rgba(0,0,0,.8),inset 0 0 0 1px #3a3a3a}
.cap{background:radial-gradient(circle at 38% 32%,#3a3a3a,#141414 62%,#080808)}
.screw{width:10px;height:10px;border-radius:50%;background:radial-gradient(circle at 35% 35%,#d8d4cc,#7d7870 70%);box-shadow:inset 0 0 0 1px #5a564f}
"""
BASE = "font-family: 'Archivo', sans-serif; color: #efe9dc"


def lamp(on=True, color=AMBER, size=14):
    glow = {AMBER: ("#fff1c9", "#e8a33a", "#7a420c"), "red": ("#ffd0c4", "#e0412b", "#6e1208")}
    if on:
        a, b, c = glow.get(color, glow[AMBER])
        bg = f"radial-gradient(circle at 35% 35%, {a}, {b} 45%, {c}); box-shadow: 0 0 10px {b}88"
    else:
        bg = "radial-gradient(circle at 35% 35%, #5c4a38, #231a12 62%)"
    return (f'<span aria-hidden="true" style="display: inline-block; flex: none; width: {size}px; height: {size}px; '
            f'border-radius: 50%; border: 2px solid #8f8a80; background: {bg}"></span>')


def header(label, w="100%"):
    """Section header: label over a bracket rule, like a silkscreened panel group."""
    return (f'<div style="width: {w}; display: flex; flex-direction: column; align-items: center; gap: 5px">'
            f'<div style="font: 700 12px/1 \'Archivo\', sans-serif; letter-spacing: .18em; color: {INK}">{label}</div>'
            f'<div aria-hidden="true" style="align-self: stretch; height: 7px; border: 1.5px solid {INK}; border-bottom: 0"></div></div>')


def knob(d, frac, label=None, scale=None, cap=0.6, sub=None, n=None, ticks=True):
    """Big knurled knob with a numbered silkscreen scale (0-10 by default)."""
    scale = scale if scale is not None else [str(i) for i in range(11)]
    n = n or (len(scale) if scale else 11)
    c = d / 2
    r = d * cap / 2 + 7
    svg = (f'<svg aria-hidden="true" width="{d}" height="{d}" style="position: absolute; inset: 0; overflow: visible">'
           + (knob_ticks(c, c, r, n=n, length=6, color=INK, width=1.6, labels=scale or None, label_r=r + 17,
                        label_css=f"font: 600 12px 'Archivo Narrow', sans-serif; fill: {INK}") if ticks else "")
           + "</svg>")
    cd = d * cap
    ang = -135 + 270 * frac
    body = (f'<div style="position: relative; width: {d}px; height: {d}px; flex: none">{svg}'
            f'<div class="knurl" style="position: absolute; left: {c - cd / 2:.1f}px; top: {c - cd / 2:.1f}px; width: {cd:.1f}px; height: {cd:.1f}px; border-radius: 50%">'
            f'<div class="cap" style="position: absolute; inset: 15%; border-radius: 50%; box-shadow: 0 1px 0 #444 inset"></div>'
            f'<div style="position: absolute; inset: 0; transform: rotate({ang:.0f}deg)"><div style="position: absolute; left: calc(50% - 1.5px); top: 6%; width: 3px; height: 36%; background: {INK}; border-radius: 2px"></div></div>'
            f'</div></div>')
    out = f'<div style="display: flex; flex-direction: column; align-items: center; gap: 4px">{body}'
    if label:
        out += f'<div style="font: 700 12px/1.2 \'Archivo\', sans-serif; letter-spacing: .14em; color: {INK}">{label}</div>'
    if sub:
        out += f'<div style="font: 500 12px/1.2 \'Archivo Narrow\', sans-serif; letter-spacing: .06em; color: {DIM}">{sub}</div>'
    return out + "</div>"


def rocker(label, on, cap="#efe7d6", aria=None, state=None):
    """Rocker switch as a real toggle button; the lit half shows the position."""
    top = f"linear-gradient(180deg, {cap}, {cap} 48%, rgba(0,0,0,.45) 50%, rgba(0,0,0,.25))" if on else \
          f"linear-gradient(180deg, rgba(0,0,0,.25), rgba(0,0,0,.45) 50%, {cap} 52%, {cap})"
    state = state or ("ON" if on else "OFF")
    return (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 6px">'
            f'<div style="font: 600 11px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .12em; color: {INK if on else DIM}">{state}</div>'
            f'<button aria-pressed="{"true" if on else "false"}" aria-label="{aria or label}" style="width: 34px; height: 54px; padding: 3px; border: 0; border-radius: 4px; background: #050505; box-shadow: inset 0 0 0 1px #3c3c3c">'
            f'<span style="display: block; width: 100%; height: 100%; border-radius: 2px; background: {top}; background-color: {cap}"></span></button>'
            f'<div style="font: 700 12px/1.15 \'Archivo\', sans-serif; letter-spacing: .12em; color: {INK}; text-align: center">{label}</div></div>')


def btn(text, primary=False, w=None, aria=None, h=44, size=13):
    if primary:
        sty = "background: #efe7d6; color: #141210; border: 0"
    else:
        sty = f"background: #1c1c1c; color: {INK}; border: 1px solid #4a463f; box-shadow: inset 0 1px 0 #2c2c2c"
    width = f"width: {w}px; " if w else "padding: 0 16px; "
    al = f' aria-label="{aria}"' if aria else ""
    return (f'<button{al} style="{width}height: {h}px; {sty}; border-radius: 4px; font: 700 {size}px/1 \'Archivo\', sans-serif; '
            f'letter-spacing: .1em; text-transform: uppercase; display: inline-flex; align-items: center; justify-content: center; gap: 8px">{text}</button>')


def classify(html, pairs):
    for css, cls in pairs:
        html = html.replace(f"align-items: center; {css}\"", f"align-items: center;\" class=\"{cls}\"")
    return html


def frame(inner, panel_style=""):
    """Walnut cheeks around a black panel."""
    return (f'<div class="wood" style="width: 1280px; height: 720px; position: relative; overflow: hidden; {BASE}">'
            f'<div style="position: absolute; left: 44px; right: 44px; top: 0; bottom: 0; background: {PANEL}; '
            f'box-shadow: inset 6px 0 10px rgba(0,0,0,.6), inset -6px 0 10px rgba(0,0,0,.6); {panel_style}">{inner}</div></div>')


def screws(top=14, bottom=14):
    s = '<div aria-hidden="true" class="screw" style="position: absolute; {}"></div>'
    return "".join(s.format(p) for p in (f"left: 14px; top: {top}px", f"right: 14px; top: {top}px",
                                           f"left: 14px; bottom: {bottom}px", f"right: 14px; bottom: {bottom}px"))


def nameplate(name, sub):
    return (f'<div style="display: flex; align-items: baseline; gap: 14px">'
            f'<div style="font: 800 34px/1 \'Archivo\', sans-serif; letter-spacing: -.01em; color: {INK}">{name}</div>'
            f'<div style="font: 600 12px/1 \'Archivo\', sans-serif; letter-spacing: .22em; color: {DIM}">{sub}</div></div>')


def bar_lamps(active, n=4, label="BAR"):
    lamps = "".join(lamp(i < active if label == "BAR" else i == active - 1) for i in range(n))
    return (f'<div style="display: flex; align-items: center; gap: 10px">'
            f'<div style="font: 700 12px/1 \'Archivo\', sans-serif; letter-spacing: .16em; color: {INK}">{label}</div>'
            f'<div style="display: flex; gap: 7px">{lamps}</div>'
            f'<div style="font: 600 15px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .08em; color: {INK}">{active:02d} / {n:02d}</div></div>')


def vdiv():
    return '<div aria-hidden="true" style="width: 1px; align-self: stretch; background: #2e2c28"></div>'


def reel(d, rot):
    """Tape reel: metal flange with three windows, tape pack and hub."""
    c = d / 2
    spokes = ""
    for k in range(3):
        a = rot + k * 120
        spokes += f'<path d="{arc_path(c, c, d * 0.38, a - 34, a + 34)} L{c} {c} Z" fill="#0d0d0d"/>'
    return (f'<svg aria-hidden="true" width="{d}" height="{d}" viewBox="0 0 {d} {d}">'
            f'<circle cx="{c}" cy="{c}" r="{c - 2}" fill="#c9c3b7" stroke="#6f6a62" stroke-width="2"/>'
            f'<circle cx="{c}" cy="{c}" r="{d * 0.40}" fill="#5a3a22"/>'
            + "".join(f'<circle cx="{c}" cy="{c}" r="{d * (0.22 + 0.018 * j):.1f}" fill="none" stroke="#3f2715" stroke-width="1"/>' for j in range(10))
            + spokes +
            f'<circle cx="{c}" cy="{c}" r="{d * 0.13}" fill="#e6e1d6" stroke="#6f6a62" stroke-width="2"/>'
            f'<circle cx="{c}" cy="{c}" r="{d * 0.045}" fill="#111"/>'
            + "".join(f'<circle cx="{c + d * 0.47 * math.cos(math.radians(a))}" cy="{c + d * 0.47 * math.sin(math.radians(a))}" r="1.6" fill="#6f6a62"/>' for a in range(0, 360, 30))
            + "</svg>")


def vu(w, h, frac):
    """Cream-faced analog VU meter, -25..+5 with a red zone past 0."""
    cx, cy, r = (w - 16) / 2, h * 0.94, min(h * 0.66, 150)
    marks = ["-25", "-20", "-15", "-10", "-5", "0", "+5"]
    span = 100  # degrees
    svg = ""
    for i, m in enumerate(marks):
        a = -span / 2 + span * i / (len(marks) - 1)
        rad = math.radians(a - 90)
        x1, y1 = cx + r * math.cos(rad), cy + r * math.sin(rad)
        x2, y2 = cx + (r + 9) * math.cos(rad), cy + (r + 9) * math.sin(rad)
        lx, ly = cx + (r + 22) * math.cos(rad), cy + (r + 22) * math.sin(rad)
        col = "#b02a17" if i >= 5 else "#1d1812"
        svg += f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{col}" stroke-width="2"/>'
        svg += f'<text x="{lx:.1f}" y="{ly + 4:.1f}" text-anchor="middle" style="font: 600 12px \'Archivo Narrow\', sans-serif; fill: {col}">{m}</text>'
    svg += f'<path d="{arc_path(cx, cy, r, -span / 2, span / 2)}" fill="none" stroke="#1d1812" stroke-width="1.5"/>'
    svg += f'<path d="{arc_path(cx, cy, r + 3, span * (5 / 6) - span / 2, span / 2)}" fill="none" stroke="#b02a17" stroke-width="6"/>'
    a = math.radians(-span / 2 + span * frac - 90)
    svg += f'<line x1="{cx:.1f}" y1="{cy:.1f}" x2="{cx + (r + 6) * math.cos(a):.1f}" y2="{cy + (r + 6) * math.sin(a):.1f}" stroke="#111" stroke-width="2"/>'
    svg += f'<text x="{cx}" y="{cy - r * 0.42:.1f}" text-anchor="middle" style="font: 800 22px \'Archivo\', sans-serif; fill: #1d1812">VU</text>'
    return (f'<div style="width: {w}px; height: {h}px; border-radius: 6px; padding: 8px; box-sizing: border-box; background: #1b1b1b; box-shadow: inset 0 0 0 1px #3e3a33">'
            f'<div style="position: relative; width: 100%; height: 100%; border-radius: 3px; overflow: hidden; background: radial-gradient(ellipse at 50% 100%, #f7efd9, #e6d8b6 80%); box-shadow: inset 0 3px 8px rgba(0,0,0,.35)">'
            f'<svg role="img" aria-label="Output level at minus 4 VU" width="{w - 16}" height="{h - 16}" viewBox="0 0 {w - 16} {h - 16}" style="display: block">{svg}</svg></div></div>')

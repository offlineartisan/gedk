"""Voicing, Spool and Calltime after Buchla's West Coast design language.

A two-tier case of modules on a 40 px HP grid. Every element is placed
absolutely, so jacks and patch cables share one set of coordinates.
Panel rules: no masthead, no hero type, no prose; large characters only
inside nixie tubes or a VFD window; legends are nouns, values and keys.
"""
import math, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, wave, PROGRESSION, HELD

CASE, RAIL = "#121212", "#3d3d3b"
CREAM, INK, DIM = "#ece4d2", "#191816", "#4f493f"
AQUA, ORANGE, MUSTARD, RED, BLUE = "#3fb3ad", "#e8742c", "#d9a62e", "#c8372d", "#2f63b5"
VOICE = [AQUA, ORANGE, MUSTARD, BLUE]
NIX, NIXBG = "#ffad4a", "#1d120a"
VFD, VFDBG = "#7cf0dc", "#0b1615"
COND = "font-family: 'IBM Plex Sans Condensed', sans-serif"
MONO = "font-family: 'IBM Plex Mono', monospace"
SYNE = "font-family: Syne, sans-serif"
CSS = ("button:focus-visible{outline:3px solid #2f63b5;outline-offset:2px}\n"
       ".a{position:absolute}\n"
       ".lg{position:absolute;font-family:'IBM Plex Sans Condensed',sans-serif;font-size:12px;font-weight:700;"
       "letter-spacing:.09em;text-transform:uppercase;color:#191816;text-align:center;white-space:nowrap}\n"
       ".cap{position:absolute;width:44px;height:44px;box-sizing:border-box;border:0;border-radius:4px;padding:0;"
       "background:#2b2926;box-shadow:inset 0 2px 0 #4a4640,inset 0 -3px 0 #121110,0 0 0 2px #191816;color:#ece4d2;"
       "font-size:15px;font-weight:700;display:flex;align-items:center;justify-content:center}\n"
       ".key{position:absolute;box-sizing:border-box;height:17px;min-width:20px;padding:0 4px;border:1.5px solid #4f493f;"
       "border-radius:3px;font-family:'IBM Plex Mono',monospace;font-size:11px;font-weight:600;line-height:14px;"
       "color:#4f493f;text-align:center}")
HP = 40


def X(hp):
    return 2 + hp * HP


def W(hp):
    return hp * HP - 4


class Mod:
    """A module panel; children are placed in local coordinates."""

    def __init__(self, hp0, hp, y, h, band, legend, aria=None):
        self.x, self.y, self.w, self.h = X(hp0), y, W(hp), h
        self.band, self.legend, self.parts = band, legend, []
        self.aria = aria or legend.title()

    def add(self, html):
        self.parts.append(html)

    def g(self, lx, ly):
        return self.x + lx, self.y + ly

    def html(self):
        screws = "".join(
            f'<span class="a" aria-hidden="true" style="left: {sx}px; top: {sy}px; width: 8px; height: 8px; border-radius: 50%; background: #b9b0a0; box-shadow: inset 0 0 0 1.5px #8a8274"></span>'
            for sx in (8, self.w - 16) for sy in (14, self.h - 14))
        return (f'<section aria-label="{self.aria}" class="a" style="left: {self.x}px; top: {self.y}px; width: {self.w}px; height: {self.h}px; '
                f'background: {CREAM}; border-radius: 2px; overflow: hidden">'
                f'<div class="a" aria-hidden="true" style="left: 0; top: 0; width: 100%; height: 7px; background: {self.band}"></div>'
                f'<div class="lg" style="left: 24px; top: 20px; font-size: 13px; letter-spacing: .14em">{self.legend}</div>'
                + screws + "".join(self.parts) + "</section>")


def lg(x, y, text, w=80, size=12, color=INK, align="center", weight=700):
    left = x - w / 2 if align == "center" else x
    return (f'<div class="lg" style="left: {left:.0f}px; top: {y}px; width: {w}px; font-size: {size}px; color: {color}; '
            f'font-weight: {weight}; text-align: {align}">{text}</div>')


def keyleg(cx, y, k):
    return f'<div class="key" style="left: {cx}px; transform: translateX(-50%); top: {y}px; min-width: 28px">{k}</div>'


def lamp(cx, cy, state="off", color=RED, r=6):
    if state == "on":
        st = f"background: {color}; box-shadow: 0 0 0 2px {INK}, 0 0 10px {color}"
    elif state == "ring":
        st = f"background: #3a3631; box-shadow: 0 0 0 2px {INK}, inset 0 0 0 2.5px {color}"
    else:
        st = f"background: #6b6457; box-shadow: 0 0 0 2px {INK}"
    return (f'<span class="a" aria-hidden="true" style="left: {cx - r}px; top: {cy - r}px; width: {2 * r}px; height: {2 * r}px; '
            f'border-radius: 50%; {st}"></span>')


def jack(cx, cy, color, size=24):
    return (f'<span class="a" aria-hidden="true" style="left: {cx - size / 2:.0f}px; top: {cy - size / 2:.0f}px; width: {size}px; height: {size}px; '
            f'box-sizing: border-box; border-radius: 50%; border: 5px solid {color}; background: #0b0b0b; box-shadow: 0 0 0 2px {INK}"></span>')


def switch(cx, y, legend, aria, key=None, lampst=None, lampc=RED, glyph="", pressed=None, legw=90):
    """Push switch: lamp above, cap, printed legend and key legend below."""
    out = []
    if lampst:
        out.append(lamp(cx, y - 13, lampst, lampc, 5))
    p = f' aria-pressed="{pressed}"' if pressed else ""
    out.append(f'<button type="button" class="cap" aria-label="{aria}"{p} style="left: {cx - 22}px; top: {y}px">{glyph}</button>')
    if legend:
        out.append(lg(cx, y + 52, legend, legw))
    if key:
        out.append(keyleg(cx, y + 70, key))
    return "".join(out)


def nixie(x, y, chars, tw=28, th=44, fs=28):
    """A row of nixie tubes; '.' and '/' print as narrow separators."""
    out, cx = [], x
    for c in chars:
        if c in "./":
            out.append(f'<span class="a" aria-hidden="true" style="left: {cx}px; top: {y + th - fs - 4}px; width: 12px; {MONO}; font-size: {fs}px; '
                       f'line-height: {fs}px; color: {INK}; text-align: center">{c}</span>')
            cx += 14
            continue
        out.append(f'<span class="a" style="left: {cx}px; top: {y}px; width: {tw}px; height: {th}px; box-sizing: border-box; '
                   f'border-radius: {tw // 2}px {tw // 2}px 3px 3px; background: {NIXBG}; box-shadow: 0 0 0 2px {INK}, inset 0 0 8px #000; '
                   f'{MONO}; font-weight: 500; font-size: {fs}px; line-height: {th}px; text-align: center; color: {NIX}; '
                   f'text-shadow: 0 0 6px rgba(255,140,40,.8)">{c}</span>')
        cx += tw + 4
    return "".join(out), cx


def vfd(x, y, w, h, lines):
    """A vacuum fluorescent window; lines are (text, size) pairs."""
    rows = "".join(f'<div style="font-size: {s}px; line-height: {s + 6}px; white-space: pre">{t}</div>' for t, s in lines)
    return (f'<div class="a" style="left: {x}px; top: {y}px; width: {w}px; height: {h}px; box-sizing: border-box; padding: 8px 12px; '
            f'background: {VFDBG}; border-radius: 3px; box-shadow: 0 0 0 2px {INK}, inset 0 0 10px #000; {MONO}; font-weight: 500; '
            f'color: {VFD}; text-shadow: 0 0 5px rgba(124,240,220,.55); display: flex; flex-direction: column; justify-content: center">{rows}</div>')


def slider(cx, y, h, color, frac):
    ticks = "".join(
        f'<span class="a" aria-hidden="true" style="left: {cx - (26 if i % 5 == 0 else 20)}px; top: {y + h * i / 10:.0f}px; '
        f'width: {12 if i % 5 == 0 else 7}px; height: 2px; background: {INK}"></span>' for i in range(11))
    capy = y + h * (1 - frac) - 10
    return (ticks + f'<span class="a" aria-hidden="true" style="left: {cx - 3}px; top: {y}px; width: 6px; height: {h}px; border-radius: 3px; background: {INK}"></span>'
            f'<span class="a" aria-hidden="true" style="left: {cx - 17}px; top: {capy:.0f}px; width: 34px; height: 20px; box-sizing: border-box; '
            f'border-radius: 3px; background: {color}; box-shadow: 0 0 0 2px {INK}, 0 3px 0 rgba(0,0,0,.35)">'
            f'<span style="position: absolute; left: 4px; right: 4px; top: 8px; height: 2px; background: {INK}"></span></span>')


def cable_svg(paths):
    out = []
    for (x1, y1), (x2, y2), color, sag in paths:
        d = f"M{x1} {y1} C{x1} {y1 + sag} {x2} {y2 + sag} {x2} {y2}"
        out.append(f'<path d="{d}" fill="none" stroke="#000" stroke-opacity=".45" stroke-width="8" stroke-linecap="round" transform="translate(2 3)"/>'
                   f'<path d="{d}" fill="none" stroke="{color}" stroke-width="5" stroke-linecap="round"/>'
                   f'<circle cx="{x1}" cy="{y1}" r="7" fill="{color}" stroke="{INK}" stroke-width="2"/>'
                   f'<circle cx="{x2}" cy="{y2}" r="7" fill="{color}" stroke="{INK}" stroke-width="2"/>')
    return ('<svg aria-hidden="true" width="1280" height="720" viewBox="0 0 1280 720" '
            'style="position: absolute; left: 0; top: 0; pointer-events: none">' + "".join(out) + "</svg>")


def nameplate(m, lx, ly, name, sub):
    m.add(f'<div class="a" style="left: {lx}px; top: {ly}px; {SYNE}; font-weight: 800; font-size: 22px; line-height: 24px; color: {INK}">{name}</div>')
    m.add(lg(lx, ly + 28, sub, 160, 11, DIM, "left", 600))


def case(mods, cables, tiers):
    rails = "".join(
        f'<div class="a" aria-hidden="true" style="left: 0; top: {y}px; width: 1280px; height: {h}px; background: {RAIL}; '
        f'background-image: repeating-linear-gradient(90deg, transparent 0 34px, #262624 34px 40px)"></div>' for y, h in tiers)
    body = "".join(m.html() for m in mods)
    return (f'<div style="position: relative; width: 1280px; height: 720px; overflow: hidden; background: {CASE}; {COND}; color: {INK}">'
            f'{rails}{body}{cable_svg(cables)}</div>')


def printed_arrow(x1, y, x2, color=INK):
    return (f'<svg class="a" aria-hidden="true" style="left: {min(x1, x2)}px; top: {y - 6}px" width="{abs(x2 - x1)}" height="12">'
            f'<path d="M0 6 H{abs(x2 - x1) - 2} M{abs(x2 - x1) - 8} 1 L{abs(x2 - x1) - 2} 6 L{abs(x2 - x1) - 8} 11" stroke="{color}" stroke-width="2" fill="none"/></svg>')


# ---------------------------------------------------------------- Voicing
def voicing():
    T1, H1 = 12, 322
    T2 = T1 + H1 + 12
    H2 = 720 - 12 - T2
    src = Mod(0, 8, T1, H1, AQUA, "Chord", "Chord source")
    nameplate(src, 24, 44, "Voicing", "Four voice chord source")
    src.add(vfd(24, 104, 260, 64, [("Dbmaj7/F", 22), ("I   INV 1   KEY Db", 13)]))
    src.add(lg(24, 184, "Inversion", 140, 12, INK, "left"))
    src.add(f'<span class="a" aria-hidden="true" style="left: 112px; top: 192px; width: 172px; height: 2px; background: {INK}"></span>')
    for cx, legend, aria, k, gl in [(56, "Root", "Root position", "R", ""), (154, "Down", "Previous inversion", "&larr;", "&#9666;"),
                                    (252, "Up", "Next inversion", "&rarr;", "&#9656;")]:
        src.add(switch(cx, 212, legend, aria, k, glyph=gl))

    voices = Mod(8, 9, T1, H1, ORANGE, "Voices", "Four voices")
    fr = [0.28, 0.52, 0.58, 0.8]
    vjack = []
    for i, n in enumerate(HELD):
        cx = 62 + i * 78
        voices.add(lg(cx, 46, f"V{i + 1}", 40))
        voices.add(slider(cx, 72, 132, VOICE[i], fr[i]))
        voices.add(f'<div class="a" style="left: {cx - 26}px; top: 220px; width: 52px; height: 28px; border-radius: 3px; background: {VFDBG}; '
                   f'box-shadow: 0 0 0 2px {INK}; {MONO}; font-size: 15px; line-height: 28px; text-align: center; color: {VFD}; '
                   f'text-shadow: 0 0 5px rgba(124,240,220,.55)">{n}</div>')
        voices.add(jack(cx, 278, VOICE[i]))
        vjack.append(voices.g(cx, 278))
    voices.add(lg(20, 300, "Pitch in", 80, 11, DIM, "left", 600))

    st = Mod(17, 10, T1, H1, MUSTARD, "Stages", "Progression stages")
    for i, (name, deg, _) in enumerate(PROGRESSION):
        x0 = 16 + i * 94
        cx = x0 + 42
        state = "on" if i == 0 else ("ring" if i == 1 else "off")
        st.add(lamp(cx, 58, state, RED, 7))
        st.add(lg(cx, 72, f"{i + 1} &middot; {deg}", 80))
        st.add(f'<div class="a" style="left: {x0}px; top: 98px; width: 84px; height: 34px; border-radius: 3px; background: {VFDBG}; '
               f'box-shadow: 0 0 0 2px {INK}; {MONO}; font-size: 13px; line-height: 34px; text-align: center; color: {VFD}; '
               f'text-shadow: 0 0 5px rgba(124,240,220,.55)">{name}</div>')
        if i < 3:
            st.add(printed_arrow(x0 + 85, 115, x0 + 93))
        st.add(switch(cx, 156, "", f"Play {name}", str(i + 1), pressed="true" if i == 0 else "false"))
    st.add(f'<svg class="a" aria-hidden="true" style="left: 58px; top: 252px" width="286" height="24">'
           f'<path d="M282 0 V14 H2 V2 M-4 8 L2 1 L8 8" stroke="{INK}" stroke-width="2" fill="none"/></svg>')
    st.add(lg(200, 280, "1 bar / stage", 160, 11, DIM, "center", 600))

    shape = Mod(27, 5, T1, H1, BLUE, "Shape", "Shape and key")
    shape.add(switch(52, 64, "Spread", "Spread", "O", "on", AQUA, pressed="true", legw=70))
    shape.add(switch(144, 64, "Arpeggiate", "Arpeggiate", "A", "on", AQUA, pressed="true", legw=84))
    shape.add(lg(98, 166, "Key", 60))
    shape.add(f'<div class="a" style="left: 28px; top: 186px; width: 140px; height: 30px; border-radius: 3px; background: {VFDBG}; '
              f'box-shadow: 0 0 0 2px {INK}; {MONO}; font-size: 15px; line-height: 30px; text-align: center; color: {VFD}">Db major</div>')
    shape.add(switch(52, 232, "", "Transpose down", "&darr;", glyph="&minus;"))
    shape.add(switch(144, 232, "", "Transpose up", "&uarr;", glyph="+"))

    clk = Mod(0, 6, T2, H2, RED, "Clock", "Clock and transport")
    clk.add(lg(24, 46, "Bar", 60, 12, INK, "left"))
    h, _ = nixie(24, 66, "01/04", 26, 40, 24)
    clk.add(h)
    clk.add(lg(24, 122, "Tempo", 60, 12, INK, "left"))
    h, end = nixie(24, 142, "120", 24, 40, 22)
    clk.add(h)
    clk.add(lg(24, 188, "BPM", 40, 11, DIM, "left", 600))
    clk.add(switch(146, 140, "", "Tempo down", glyph="&minus;"))
    clk.add(switch(196, 140, "", "Tempo up", glyph="+"))
    for cx, legend, aria, k, ls, gl in [(46, "Stop", "Stop", "Space", "on", "&#9632;"), (118, "Undo", "Undo", "Z", None, ""),
                                        (190, "Export WAV", "Export WAV", None, None, "")]:
        clk.add(switch(cx, 236, legend, aria, k, ls, RED, gl, legw=72))

    pl = Mod(6, 26, T2, H2, AQUA, "Touch plates", "Touch plates C3 to C6")
    x0, pw, gap = 24, 41.4, 4.4
    sharp_after = {"C": "Db", "D": "Eb", "F": "Gb", "G": "Ab", "A": "Bb"}
    whites = ["C", "D", "E", "F", "G", "A", "B"]
    pjack = {}
    for i in range(22):
        nm, octv = whites[i % 7], 3 + i // 7
        note = f"{nm}{octv}"
        x = x0 + i * (pw + gap)
        held = note in HELD
        col = VOICE[HELD.index(note)] if held else None
        border = f"box-shadow: 0 0 0 3px {col}" if held else f"box-shadow: 0 0 0 2px {INK}"
        pl.add(f'<span class="a" aria-hidden="true" style="left: {x:.1f}px; top: 192px; width: {pw:.1f}px; height: 122px; border-radius: 3px; '
               f'background: #c9c6be; {border}; background-image: linear-gradient(180deg, #d8d6cf, #b9b6ad)"></span>')
        if held:
            pl.add(lamp(x + pw / 2, 206, "on", col, 5))
            pjack[note] = x + pw / 2
        if nm == "C":
            pl.add(lg(x + pw / 2, 322, note, 40, 11, DIM, "center", 600))
        if nm in sharp_after and i < 21:
            sn = f"{sharp_after[nm]}{octv}"
            sx = x + pw + gap / 2 - pw / 2
            sheld = sn in HELD
            scol = VOICE[HELD.index(sn)] if sheld else None
            sb = f"box-shadow: 0 0 0 3px {scol}" if sheld else f"box-shadow: 0 0 0 2px {INK}"
            pl.add(f'<span class="a" aria-hidden="true" style="left: {sx:.1f}px; top: 84px; width: {pw:.1f}px; height: 92px; border-radius: 3px; '
                   f'background: #8f8c85; {sb}; background-image: linear-gradient(180deg, #a19e96, #7f7c75)"></span>')
            if sheld:
                pl.add(lamp(sx + pw / 2, 98, "on", scol, 5))
                pjack[sn] = sx + pw / 2
    pl.add(f'<div class="a" role="img" aria-label="Touch plates C3 to C6, holding F4, C5, Db5 and Ab5" style="left: 0; top: 80px; width: 100%; height: 240px"></div>')
    for n, cx in pjack.items():
        pl.add(jack(cx, 52, VOICE[HELD.index(n)], 22))
    cabs = []
    for i, n in enumerate(HELD):
        gx, gy = pl.g(round(pjack[n]), 52)
        cabs.append((vjack[i], (gx, gy), VOICE[i], 40 + i * 6))
    return page("Voicing — after Buchla", case([src, voices, st, shape, clk, pl], cabs,
                [(0, T1), (T1 + H1, 12), (708, 12)]), CSS)


# ---------------------------------------------------------------- Spool
def reel(cx, cy, r, fill):
    spokes = "".join(
        f'<path d="M{cx} {cy} L{cx + r * .8 * math.cos(math.radians(a)):.1f} {cy + r * .8 * math.sin(math.radians(a)):.1f}" stroke="{INK}" stroke-width="10"/>'
        for a in (-90, 30, 150))
    return (f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="#d9d2c2" stroke="{INK}" stroke-width="3"/>'
            f'<circle cx="{cx}" cy="{cy}" r="{r * fill:.0f}" fill="#6b4a2f" stroke="#4a3220" stroke-width="2"/>'
            f'<circle cx="{cx}" cy="{cy}" r="{r * fill - 10:.0f}" fill="none" stroke="#83603f" stroke-width="1.5"/>'
            + spokes + f'<circle cx="{cx}" cy="{cy}" r="16" fill="{CREAM}" stroke="{INK}" stroke-width="3"/>'
            f'<circle cx="{cx}" cy="{cy}" r="5" fill="{INK}"/>')


def spool():
    T1, H1 = 12, 392
    T2 = T1 + H1 + 12
    H2 = 720 - 12 - T2
    import helpers as H
    srcm = Mod(0, 4, T1, H1, BLUE, "Source", "Input source")
    for cy, nm, on, col in [(78, "Keys", True, BLUE), (228, "Guitar", False, "#f4efe4")]:
        srcm.add(switch(48, cy, nm, f"Input {nm.lower()}", "G", "on" if on else "off", BLUE, pressed="true" if on else "false", legw=70))
        srcm.add(jack(118, cy + 22, col))
        srcm.add(lg(118, cy - 14, "Out", 40, 11))

    tape = Mod(4, 14, T1, H1, ORANGE, "Tape", "Tape transport and delay")
    tape.add(jack(40, 76, BLUE))
    tape.add(lg(58, 70, "In", 30, 11, INK, "left"))
    tape.add(f'<svg class="a" aria-hidden="true" style="left: 0; top: 0" width="556" height="260">'
             + reel(160, 136, 74, .82) + reel(396, 136, 74, .55)
             + f'<path d="M90 160 L136 222 H420 L466 160" stroke="{INK}" stroke-width="2.5" fill="none"/>'
             f'<circle cx="136" cy="222" r="7" fill="{CREAM}" stroke="{INK}" stroke-width="2.5"/>'
             f'<circle cx="420" cy="222" r="7" fill="{CREAM}" stroke="{INK}" stroke-width="2.5"/></svg>')
    for i, (hd, on) in enumerate([("Erase", False), ("Rec", False), ("Play", True)]):
        hx = 205 + i * 52
        tape.add(f'<span class="a" aria-hidden="true" style="left: {hx}px; top: 210px; width: 38px; height: 22px; border-radius: 2px; '
                 f'background: {ORANGE if on else "#3a3631"}; box-shadow: 0 0 0 2px {INK}"></span>')
        tape.add(lg(hx + 19, 238, hd, 50, 11))
    tape.add(jack(526, 64, ORANGE))
    tape.add(f'<div class="lg" style="left: 436px; top: 58px; width: 70px; font-size: 11px; text-align: right">Return</div>')
    tape.add(lg(24, 264, "Delay", 60, 12, INK, "left"))
    tape.add(f'<span class="a" aria-hidden="true" style="left: 80px; top: 272px; width: 164px; height: 2px; background: {INK}"></span>')
    for i, (v, k, on) in enumerate([("1/8", "1", False), ("1/8 Dot", "2", False), ("1/4", "3", True)]):
        tape.add(switch(50 + i * 82, 300, v, ["Eighth note", "Dotted eighth", "Quarter note"][i], k, "on" if on else "off", ORANGE,
                        pressed="true" if on else "false", legw=76))
    tape.add(lg(290, 264, "Time", 60, 12, INK, "left"))
    h, end = nixie(290, 290, "500", 28, 44, 26)
    tape.add(h)
    tape.add(lg(end + 4, 316, "ms", 30, 12, INK, "left"))
    tape.add(jack(526, 360, ORANGE))
    tape.add(lg(526, 330, "Out", 40, 11))

    mem = Mod(18, 7, T1, H1, MUSTARD, "Memory", "Repeats and mix")
    mem.add(jack(36, 76, ORANGE))
    mem.add(lg(56, 70, "Feedback", 80, 11, INK, "left"))
    for cx, name, frac, val, col in [(84, "Repeats", .44, "44%", MUSTARD), (194, "Mix", .64, "64%", AQUA)]:
        mem.add(lg(cx, 104, name, 90))
        mem.add(slider(cx, 130, 96, col, frac))
        mem.add(f'<div class="a" style="left: {cx - 30}px; top: 240px; width: 60px; height: 28px; border-radius: 3px; background: {VFDBG}; '
                f'box-shadow: 0 0 0 2px {INK}; {MONO}; font-size: 16px; line-height: 28px; text-align: center; color: {VFD}">{val}</div>')
        mem.add(f'<button type="button" class="cap" aria-label="Fewer {name.lower()}" style="left: {cx - 48}px; top: 280px">&minus;</button>')
        mem.add(f'<button type="button" class="cap" aria-label="More {name.lower()}" style="left: {cx + 4}px; top: 280px">+</button>')
    mem.add(jack(36, 360, ORANGE))
    mem.add(lg(36, 336, "In", 40, 11))
    mem.add(jack(240, 360, AQUA))
    mem.add(lg(240, 336, "Out", 40, 11))

    out = Mod(25, 7, T1, H1, AQUA, "Output", "Output meter")
    ticks = H.knob_ticks(120, 156, 92, 7, -55, 55, 9, INK, 2, ["-25", "-20", "-15", "-10", "-5", "0", "+5"], 114,
                         f"{COND}; font-size: 13px; font-weight: 700; fill: {INK}")
    out.add(f'<div class="a" style="left: 18px; top: 52px; width: 240px; height: 184px; box-sizing: border-box; border-radius: 4px; '
            f'background: #f6efdc; box-shadow: 0 0 0 3px {INK}, inset 0 0 0 6px #d8ccb0">'
            f'<svg aria-hidden="true" width="240" height="184">{ticks}'
            f'<path d="{H.arc_path(120, 156, 92, 36, 55)}" stroke="{RED}" stroke-width="6" fill="none"/>'
            + H.pointer(120, 156, 0, 106, .63, -55, 55, RED, 2.5)
            + f'<circle cx="120" cy="156" r="9" fill="{INK}"/></svg>'
            f'<div class="lg" style="left: 0; top: 104px; width: 240px; font-size: 18px; letter-spacing: .2em">VU</div></div>')
    out.add(lamp(138, 270, "off", RED, 7))
    out.add(lg(138, 284, "Peak", 50, 11))
    out.add(jack(36, 360, AQUA))
    out.add(lg(36, 336, "In", 40, 11))
    out.add(jack(240, 360, INK))
    out.add(lg(240, 336, "Out", 40, 11))

    clock = Mod(0, 12, T2, H2, RED, "Clock", "Tap tempo and bar")
    clock.add(switch(60, 156, "Tap", "Tap tempo", "T", "on", RED))
    clock.add(lg(130, 90, "Tempo", 60, 12, INK, "left"))
    h, end = nixie(130, 114, "120", 28, 44, 26)
    clock.add(h)
    clock.add(lg(end + 4, 140, "BPM", 40, 11, DIM, "left", 600))
    clock.add(lg(300, 90, "Bar", 60, 12, INK, "left"))
    h, _ = nixie(300, 114, "04/04", 24, 44, 24)
    clock.add(h)
    for i in range(4):
        clock.add(lamp(312 + i * 30, 188, "on" if i == 3 else "off", RED, 6))
        clock.add(lg(312 + i * 30, 202, str(i + 1), 20, 11, DIM))
    echo = Mod(12, 10, T2, H2, ORANGE, "Echo", "Echo and transport")
    echo.add(lamp(110, 98, "on", RED, 9))
    echo.add(f'<button type="button" aria-label="Bypass echo" aria-pressed="true" class="a" style="left: 78px; top: 122px; width: 64px; height: 64px; '
             f'border: 0; border-radius: 50%; background: #c8c4ba; box-shadow: 0 0 0 3px {INK}, inset 0 -4px 0 #8f8b82, inset 0 3px 0 #f2efe8"></button>')
    echo.add(lg(110, 196, "Echo on", 90))
    echo.add(keyleg(110, 214, "B"))
    echo.add(switch(270, 142, "Stop", "Stop", "Space", "on", RED, "&#9632;"))
    sysm = Mod(22, 10, T2, H2, INK, "System", "File")
    nameplate(sysm, 24, 48, "Spool", "Tape echo")
    sysm.add(switch(300, 142, "Export WAV", "Export WAV", legw=100))
    cabs = [(srcm.g(118, 100), tape.g(40, 76), BLUE, 30),
            (tape.g(526, 360), mem.g(36, 360), ORANGE, 34),
            (mem.g(36, 76), tape.g(526, 64), ORANGE, 40),
            (mem.g(240, 360), out.g(36, 360), AQUA, 34)]
    return page("Spool — after Buchla", case([srcm, tape, mem, out, clock, echo, sysm], cabs,
                [(0, T1), (T1 + H1, 12), (708, 12)]), CSS)


# ---------------------------------------------------------------- Calltime
def calltime():
    T1, H1 = 12, 440
    T2 = T1 + H1 + 12
    H2 = 720 - 12 - T2
    clk = Mod(0, 8, T1, H1, BLUE, "Clock", "Clock")
    clk.add(vfd(24, 50, 268, 98, [("LOW TIDE   4/4  Dm", 14), ("NOW   CHORUS", 17), ("NEXT  BRIDGE  IN 3", 17)]))
    clk.add(lg(24, 168, "Bar . Beat", 100, 12, INK, "left"))
    h, _ = nixie(24, 192, "02.2", 34, 54, 32)
    clk.add(h)
    for i in range(4):
        clk.add(lamp(196 + i * 28, 216, "on" if i < 2 else "off", BLUE, 6))
        clk.add(lg(196 + i * 28, 230, str(i + 1), 20, 11, DIM))
    clk.add(lg(24, 274, "Tempo", 60, 12, INK, "left"))
    h, end = nixie(24, 298, "120", 30, 46, 28)
    clk.add(h)
    clk.add(lg(end + 4, 326, "BPM", 40, 11, DIM, "left", 600))
    clk.add(jack(266, 400, BLUE))
    clk.add(lg(266, 370, "Out", 40, 11))

    sec = Mod(8, 24, T1, H1, MUSTARD, "Sections", "Song sections")
    for i, name in enumerate(["Verse", "Chorus", "Bridge", "Outro"]):
        x0 = 24 + i * 228
        state = "on" if i == 1 else ("ring" if i == 2 else "off")
        sec.add(lamp(x0 + 8, 64, state, RED, 8))
        sec.add(lg(x0 + 26, 56, f"0{i + 1}&nbsp; {name}", 150, 14, INK, "left"))
        for b in range(16):
            lit = i == 1 and b < 6
            sec.add(lamp(x0 + 6 + b * 12.4 + (b // 4) * 4, 98, "on" if lit else "off", RED if lit else RED, 4))
        vals = wave(48, seed=11 + i)
        top = " ".join(f"{x0 + 4 + k * 4.1:.1f},{186 - v * 52:.1f}" for k, v in enumerate(vals))
        bot = " ".join(f"{x0 + 4 + k * 4.1:.1f},{186 + v * 52:.1f}" for k, v in reversed(list(enumerate(vals))))
        sec.add(f'<svg class="a" aria-hidden="true" style="left: 0; top: 0" width="956" height="260">'
                f'<polygon points="{top} {bot}" fill="none" stroke="{DIM}" stroke-width="1.5"/>'
                f'<line x1="{x0 + 4}" y1="186" x2="{x0 + 200}" y2="186" stroke="{DIM}" stroke-width="1"/></svg>')
        if i < 3:
            sec.add(printed_arrow(x0 + 206, 186, x0 + 222))
        sec.add(lg(x0 + 102, 248, "Bars 1&ndash;4", 100, 11, DIM, "center", 600))
        sec.add(switch(x0 + 102, 290, "Loop", f"Loop {name.lower()}", str(i + 1), pressed="true" if i == 1 else "false"))
    sec.add(jack(48, 400, BLUE))
    sec.add(lg(48, 370, "Clock in", 70, 11))
    sec.add(lg(480, 370, "Beats to next", 120, 11))
    for i in range(4):
        sec.add(lamp(450 + i * 20, 400, "on" if i < 3 else "off", MUSTARD, 6))
    sec.add(lg(700, 364, "Loop length", 110, 11))
    h, end = nixie(690, 386, "1", 24, 36, 20)
    sec.add(h)
    sec.add(lg(end + 4, 404, "Bar", 40, 11, DIM, "left", 600))

    parts = Mod(0, 12, T2, H2, ORANGE, "Parts", "Parts")
    for i, (nm, k) in enumerate([("Drums", "D"), ("Bass", "B"), ("Keys", "K"), ("Guitar", None)]):
        cx = 66 + i * 112
        on = nm != "Keys"
        parts.add(jack(cx, 64, [RED, BLUE, MUSTARD, AQUA][i]))
        parts.add(switch(cx, 122, nm if on else "Keys off", f"Mute {nm.lower()}", k, "on" if on else "off", ORANGE,
                         pressed="false" if on else "true"))
    arr = Mod(12, 10, T2, H2, AQUA, "Arrangement", "Arrangement")
    for i, (nm, aria, k, on) in enumerate([("Full arrangement", "Play arrangement", "0", True), ("Click off", "Click track", "M", False),
                                           ("Count-in off", "Count in", "C", False)]):
        arr.add(switch(76 + i * 122, 122, nm, aria, k, "on" if on else "off", AQUA, pressed="true" if on else "false", legw=118))
    tr = Mod(22, 10, T2, H2, RED, "Transport", "Transport")
    nameplate(tr, 210, 46, "Calltime", "Backing track")
    for i, (nm, aria, k, ls, gl) in enumerate([("Stop", "Play or stop", "Space", "on", "&#9632;"), ("Undo", "Undo", "Z", None, ""),
                                               ("Export WAV", "Export WAV", None, None, "")]):
        tr.add(switch(60 + i * 110, 122, nm, aria, k, ls, RED, gl, legw=100))
    cabs = [(clk.g(266, 400), sec.g(48, 400), BLUE, 34)]
    return page("Calltime — after Buchla", case([clk, sec, parts, arr, tr], cabs,
                [(0, T1), (T1 + H1, 12), (708, 12)]), CSS)


if __name__ == "__main__":
    write("buchla-voicing.dc.html", voicing())
    write("buchla-spool.dc.html", spool())
    write("buchla-calltime.dc.html", calltime())

"""Voicing, Spool and Calltime after Teenage Engineering's design language.

Panel, not page: each board is one aluminium object. The name is a small
printed legend in a corner, the only large characters live inside a small
OLED at pixel scale, every function is a numbered key with its shortcut
printed on the cap, and export/undo are ordinary keys.
"""
import math, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, wave, PROGRESSION, HELD, SECTIONS, PARTS
from te_common import (icon, screw, encoder, grille, midi, TABLE, BODY, INK, INK2, KEY, EDGE, OLED,
                       BLUE, GREEN, WHITE, ORANGE, LBLUE, LGREEN, ENC, ENC_ON_OLED, FONT)

PX = "font-family: 'VT323', monospace"
SCR = "#f4f4f1"   # OLED white
DIMS = "#9a9a94"  # OLED secondary, 6.9:1 on black


def body(inner, label, name):
    screws = (screw("left: 14px", "top: 14px", 20) + screw("right: 14px", "top: 14px", -35) +
              screw("left: 14px", "bottom: 14px", 70) + screw("right: 14px", "bottom: 14px", 5))
    plate = (f'<span style="position: absolute; right: 44px; bottom: 16px; font-size: 16px; font-weight: 700; '
             f'letter-spacing: -0.02em; color: {INK}">{name}</span>')
    return (f'<div style="width: 1280px; height: 720px; box-sizing: border-box; padding: 24px; background: {TABLE}; {FONT}; color: {INK}">'
            f'<main aria-label="{label}" style="position: relative; width: 1232px; height: 672px; box-sizing: border-box; padding: 40px 32px 56px; '
            f'background: {BODY}; border-radius: 22px; box-shadow: inset 0 1px 0 #efefec, inset 0 -2px 0 #c2c2bd, 0 22px 44px rgba(40,40,36,0.16), 0 2px 4px rgba(40,40,36,0.12); '
            f'display: flex; flex-direction: column; justify-content: space-between; gap: 36px">{screws}{plate}{inner}</main></div>')


def oled(inner, w=404, h=212):
    """A small OLED module: dark bezel, 384x192 glass (a 128x64 part at 3x)."""
    return (f'<div style="width: {w}px; height: {h}px; flex: none; box-sizing: border-box; padding: 10px; border-radius: 12px; background: #1d1d1b; '
            f'box-shadow: inset 0 0 0 1px #000, 0 1px 0 #f0f0ed">'
            f'<div style="position: relative; width: 100%; height: 100%; box-sizing: border-box; padding: 12px 14px; border-radius: 4px; '
            f'background: {OLED}; color: {SCR}; overflow: hidden; {PX}; font-size: 19px; line-height: 1">{inner}</div></div>')


def key(num, *, label="", icon_name=None, text=None, sc="", size=72, lit=False, orange=False, aria=None):
    """Square key: number top-left, LED top-right, icon or text centre, shortcut bottom-right; function printed under."""
    bg, fg, nfg, bd, sh = (ORANGE, INK, INK, "#c9481a", "#b8441a") if orange else (KEY, INK, INK2, EDGE, EDGE)
    led = (f'<span aria-hidden="true" style="position: absolute; top: 7px; right: 7px; width: 8px; height: 8px; border-radius: 4px; '
           f'background: {ORANGE if not orange else "#fff2e8"}; box-shadow: 0 0 0 2px rgba(240,87,31,0.22)"></span>') if lit else ""
    centre = icon(icon_name, 22) if icon_name else (
        f'<span style="font-size: 12px; font-weight: 600; line-height: 1.2; text-align: center; white-space: pre">{text}</span>')
    shortcut = (f'<span aria-hidden="true" style="position: absolute; right: 7px; bottom: 5px; font-size: 11px; color: {nfg}">{sc}</span>') if sc else ""
    a = f' aria-label="{aria}"' if aria else ""
    pressed = ' aria-pressed="true"' if lit else ""
    btn = (f'<button{a}{pressed} style="position: relative; width: {size}px; height: {size}px; padding: 0; border-radius: 8px; '
           f'border: 1px solid {bd}; background: {bg}; color: {fg}; box-shadow: 0 3px 0 {sh}; '
           f'display: flex; align-items: center; justify-content: center">'
           f'<span aria-hidden="true" style="position: absolute; top: 3px; left: 5px; font-size: 11px; line-height: 1; color: {nfg}">{num:02d}</span>'
           f'{led}{centre}{shortcut}</button>')
    lab = f'<span style="font-size: 11px; color: {INK2}; white-space: nowrap">{label}</span>' if label else ""
    return f'<div style="display: flex; flex-direction: column; align-items: center; gap: 9px; width: {size}px">{btn}{lab}</div>'


def row(items, gap=None):
    return f'<div style="display: flex; justify-content: space-between; align-items: flex-start">{"".join(items)}</div>'


def jacks():
    """Printed I/O on the lower edge: two 3.5 mm sockets and a USB-C slot."""
    sock = lambda lab: (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 7px">'
                        f'<span aria-hidden="true" style="width: 22px; height: 22px; border-radius: 11px; background: #1b1b1a; '
                        f'box-shadow: 0 0 0 4px #c4c4bf, 0 0 0 5px #a9a9a3"></span>'
                        f'<span style="font-size: 11px; color: {INK2}">{lab}</span></div>')
    usb = (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 7px">'
           f'<span aria-hidden="true" style="width: 34px; height: 11px; border-radius: 6px; background: #1b1b1a; margin: 6px 0 5px; '
           f'box-shadow: 0 0 0 3px #c4c4bf"></span><span style="font-size: 11px; color: {INK2}">usb</span></div>')
    return f'<div style="display: flex; gap: 30px; align-items: flex-end">{sock("in")}{sock("out")}{usb}</div>'


def blocks(n, on, w=14, h=8, on_col=SCR, cur=None):
    return ('<span aria-hidden="true" style="display: inline-flex; gap: 4px">' + "".join(
        f'<span style="width: {w}px; height: {h}px; background: {ORANGE if i == cur else (on_col if i < on else "#3a3a37")}"></span>'
        for i in range(n)) + '</span>')


# ---------------------------------------------------------------- Voicing
def voicing():
    # voice-leading graph at pixel scale: 4 voices over the 4 chords
    W, H = 168, 104
    xs = [12 + i * (W - 24) / 3 for i in range(4)]
    lo, hi = 59, 83
    y = lambda m: 6 + (hi - m) / (hi - lo) * (H - 30)
    g = ""
    for v in range(4):
        pts = [(round(xs[i] / 3) * 3, round(y(midi(PROGRESSION[i][2][v])) / 3) * 3) for i in range(4)]
        d = "M" + " L".join(f"{px} {py}" for px, py in pts)
        g += f'<path d="{d}" stroke="{ENC_ON_OLED[v]}" stroke-width="3" fill="none"/>'
        for i, (px, py) in enumerate(pts):
            s = 9 if i == 0 else 6
            g += f'<rect x="{px - s // 2}" y="{py - s // 2}" width="{s}" height="{s}" fill="{ENC_ON_OLED[v] if i == 0 else OLED}" stroke="{ENC_ON_OLED[v]}" stroke-width="{0 if i == 0 else 2}"/>'
    for i, (_, roman, _) in enumerate(PROGRESSION):
        g += (f'<text x="{xs[i]:.0f}" y="{H - 4}" text-anchor="middle" style="{PX}; font-size: 19px; fill: {SCR if i == 0 else DIMS}">{roman}</text>')
    graph = f'<svg role="img" aria-label="Voice leading across I, vi, ii and V" width="{W}" height="{H}" viewBox="0 0 {W} {H}" shape-rendering="crispEdges">{g}</svg>'

    notes = "".join(f'<span style="display: inline-flex; align-items: center; gap: 6px; color: {SCR}">'
                    f'<span aria-hidden="true" style="width: 9px; height: 9px; background: {ENC_ON_OLED[i]}"></span>{n}</span>'
                    for i, n in enumerate(HELD))
    screen = (
        f'<div style="display: flex; justify-content: space-between; color: {DIMS}"><span>I  inv 1</span><span>Db major</span></div>'
        f'<div style="display: flex; justify-content: space-between; margin-top: 8px; height: 110px">'
        f'<div style="display: flex; flex-direction: column; justify-content: space-between">'
        f'<div><div style="font-size: 40px">Dbmaj7</div><div style="margin-top: 2px; color: {DIMS}">/F  spread arp</div></div>'
        f'<div style="display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 3px 16px">{notes}</div></div>'
        f'{graph}</div>'
        f'<div style="display: flex; justify-content: space-between; align-items: center; margin-top: 14px">'
        f'<span>bar 01/04</span>{blocks(4, 1, cur=0)}<span>120 bpm</span></div>')

    encs = "".join(encoder(ENC[i], f, f"voice {i + 1}", HELD[i], size=74)
                   for i, f in enumerate([0.28, 0.52, 0.56, 0.8]))

    kb = keyboard(1168, 176, held=HELD, gap=3,
                  white_css=f"background: {KEY}; border: 1px solid {EDGE}; border-top: 0; border-radius: 0 0 6px 6px; padding-bottom: 9px",
                  black_css="background: #1b1b1a; border-radius: 0 0 5px 5px",
                  held_white_css="border-radius: 0 0 6px 6px; padding-bottom: 9px",
                  held_black_css="border-radius: 0 0 5px 5px; padding-bottom: 7px",
                  black_ratio=0.6,
                  label_c=lambda n: f'<span style="font-size: 11px; color: {INK2}">{n.lower()}</span>',
                  marker=lambda n, b: f'<span style="font-size: 11px; font-weight: 700">{n}</span>',
                  aria="Keyboard C3 to C6, F4 C5 Db5 Ab5 held")
    for i, n in enumerate(HELD):  # held keys take their voice's encoder colour
        fg = INK if ENC[i] in (WHITE, ORANGE) else "#ffffff"
        bd = "border: 1px solid #8f8f89; " if ENC[i] == WHITE else ""
        kb = kb.replace(f'<span style="font-size: 11px; font-weight: 700">{n}</span>',
                        f'<span style="font-size: 11px; font-weight: 700; color: {fg}">{n}</span>', 1)
        idx = kb.find(f'color: {fg}">{n}</span>')
        start = kb.rfind('<div aria-hidden="true" style="position: absolute;', 0, idx)
        kb = kb[:start] + kb[start:].replace("box-sizing: border-box;", f"box-sizing: border-box; {bd}background: {ENC[i]};", 1)

    S = 64
    keys = [
        key(1, text="Dbmaj7\n/F", label="I", sc="1", size=S, lit=True, aria="Chord 1 Dbmaj7 over F"),
        key(2, text="Bbm7\n/Db", label="vi", sc="2", size=S, aria="Chord 2 Bbm7 over Db"),
        key(3, text="Ebm7\n/Gb", label="ii", sc="3", size=S, aria="Chord 3 Ebm7 over Gb"),
        key(4, text="Ab7\n/C", label="V", sc="4", size=S, aria="Chord 4 Ab7 over C"),
        key(5, icon_name="root", label="root", sc="r", size=S, aria="Root position"),
        key(6, icon_name="left", label="invert", sc="←", size=S, aria="Previous inversion"),
        key(7, icon_name="right", label="invert", sc="→", size=S, aria="Next inversion"),
        key(8, icon_name="spread", label="spread", sc="o", size=S, lit=True, aria="Spread"),
        key(9, icon_name="arp", label="arp", sc="a", size=S, lit=True, aria="Arpeggiate"),
        key(10, icon_name="minus", label="key", sc="↓", size=S, aria="Transpose down"),
        key(11, icon_name="plus", label="key", sc="↑", size=S, aria="Transpose up"),
        key(12, icon_name="minus", label="bpm", size=S, aria="Tempo down"),
        key(13, icon_name="plus", label="bpm", size=S, aria="Tempo up"),
        key(14, icon_name="stop", label="stop", sc="spc", size=S, orange=True, lit=True, aria="Stop"),
        key(15, icon_name="undo", label="undo", sc="z", size=S, aria="Undo"),
        key(16, icon_name="export", label="wav", size=S, aria="Export WAV"),
    ]
    inner = (
        f'<div style="display: flex; gap: 48px; align-items: center">{oled(screen)}'
        f'<div style="flex: 1; display: flex; justify-content: space-between">{encs}</div></div>'
        f'{kb}{row(keys)}')
    return page("Voicing, after Teenage Engineering", body(inner, "Voicing", "voicing"))


# ---------------------------------------------------------------- Spool
def px_reel(cx, cy, r, pack, angle, col):
    spokes = "".join(
        f'<rect x="{cx - 3}" y="{cy - r + 5}" width="6" height="{int(r * 0.5)}" fill="{OLED}" transform="rotate({angle + k * 120} {cx} {cy})"/>'
        for k in range(3))
    return (f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="none" stroke="{SCR}" stroke-width="3"/>'
            f'<circle cx="{cx}" cy="{cy}" r="{pack}" fill="{col}"/>{spokes}'
            f'<circle cx="{cx}" cy="{cy}" r="{int(r * 0.24)}" fill="{OLED}" stroke="{SCR}" stroke-width="3"/>')


def spool():
    W, H = 200, 100
    s = px_reel(48, 44, 40, 33, 14, SCR) + px_reel(152, 44, 40, 21, 52, LBLUE)
    s += (f'<path d="M15 44 V93 H185 V44" fill="none" stroke="{SCR}" stroke-width="3"/>'
          f'<rect x="85" y="84" width="30" height="15" fill="{OLED}" stroke="{ORANGE}" stroke-width="3"/>')
    for k, a in enumerate([1, .7, .45]):
        s += f'<rect x="{124 + k * 12}" y="72" width="6" height="6" fill="{LGREEN}" fill-opacity="{a}"/>'
    reels = f'<svg role="img" aria-label="Tape running between two reels past the head, repeats leaving it" width="{W}" height="{H}" viewBox="0 0 {W} {H}" shape-rendering="crispEdges">{s}</svg>'

    vals = [("delay", "500ms", "1/4", LBLUE), ("rep", "44%", "", LGREEN), ("mix", "64%", "", SCR)]
    readouts = "".join(
        f'<div style="display: flex; align-items: baseline; justify-content: space-between; gap: 8px">'
        f'<span style="color: {DIMS}; font-size: 16px">{k}</span><span style="color: {c}; font-size: 26px; white-space: nowrap">{v}'
        + (f'<span style="font-size: 19px"> {extra}</span>' if extra else "") + '</span></div>'
        for k, v, extra, c in vals)
    vu = ('<span aria-hidden="true" style="display: inline-flex; gap: 3px">' + "".join(
        f'<span style="width: 13px; height: 9px; background: {(ORANGE if i >= 10 else SCR) if i < 9 else ("#5a2a18" if i >= 10 else "#3a3a37")}"></span>'
        for i in range(12)) + '</span>')
    screen = (
        f'<div style="display: flex; justify-content: space-between; align-items: center"><span>bar 04/04</span>{blocks(4, 3, cur=3)}'
        f'<span style="color: {DIMS}">tap <span style="color: {SCR}">120</span></span></div>'
        f'<div style="display: flex; justify-content: space-between; align-items: center; margin-top: 8px">{reels}'
        f'<div style="width: 144px; display: flex; flex-direction: column; gap: 2px">{readouts}</div></div>'
        f'<div style="display: flex; justify-content: space-between; align-items: center; margin-top: 6px">'
        f'<span style="color: {DIMS}">-25</span>{vu}<span style="color: {DIMS}">+5</span></div>')

    encs = (encoder(BLUE, 1.0, "delay", "1/4", size=74) + encoder(GREEN, 0.44, "repeats", "44%", size=74) +
            encoder(WHITE, 0.64, "mix", "64%", size=74) + encoder(ORANGE, 0.5, "tempo", "120 bpm", size=74))

    S = 84
    keys = [
        key(1, icon_name="tap", label="tap", sc="t", size=S, aria="Tap tempo"),
        key(2, text="1/8", label="eighth", sc="1", size=S, aria="Eighth note"),
        key(3, text="1/8·", label="dotted", sc="2", size=S, aria="Dotted eighth"),
        key(4, text="1/4", label="quarter", sc="3", size=S, lit=True, aria="Quarter note"),
        key(5, icon_name="minus", label="repeats", size=S, aria="Fewer repeats"),
        key(6, icon_name="plus", label="repeats", size=S, aria="More repeats"),
        key(7, icon_name="minus", label="mix", size=S, aria="Less mix"),
        key(8, icon_name="plus", label="mix", size=S, aria="More mix"),
        key(9, icon_name="echo", label="echo", sc="b", size=S, lit=True, aria="Bypass echo"),
        key(10, icon_name="keys", label="keys", sc="g", size=S, lit=True, aria="Input keys"),
        key(11, icon_name="guitar", label="guitar", sc="g", size=S, aria="Input guitar"),
        key(12, icon_name="stop", label="stop", sc="spc", size=S, orange=True, lit=True, aria="Stop"),
    ]
    inner = (
        f'<div style="display: flex; gap: 48px; align-items: center">{oled(screen)}'
        f'<div style="flex: 1; display: flex; justify-content: space-between">{encs}</div></div>'
        f'{row(keys)}'
        f'<div style="display: flex; justify-content: space-between; align-items: flex-end; padding-right: 120px">{grille(640, 184)}'
        f'{jacks()}{key(13, icon_name="export", label="wav", size=56, aria="Export WAV")}</div>')
    return page("Spool, after Teenage Engineering", body(inner, "Spool", "spool"))


# ---------------------------------------------------------------- Calltime
def calltime():
    W, H = 356, 34
    n = 89
    vals = wave(n * 2, seed=11)[::2]
    bw = 4
    sec = W / 4
    play = sec * 1.44
    g = ""
    for i, v in enumerate(vals):
        x = i * bw
        h = max(3, round(v * (H - 4) / 3) * 3)
        col = SCR if x < play else ("#6f6f6a" if x < 2 * sec else "#4a4a46")
        g += f'<rect x="{x}" y="{(H - h) // 2}" width="3" height="{h}" fill="{col}"/>'
    g += (f'<rect x="{sec:.0f}" y="0" width="{sec:.0f}" height="{H}" fill="none" stroke="{ORANGE}" stroke-width="2"/>'
          f'<rect x="{play:.0f}" y="0" width="3" height="{H}" fill="{ORANGE}"/>')
    for k in (2, 3):
        g += f'<rect x="{k * sec:.0f}" y="0" width="1" height="{H}" fill="#6f6f6a"/>'
    wave_svg = f'<svg role="img" aria-label="Song waveform, playhead in the chorus" width="{W}" height="{H}" viewBox="0 0 {W} {H}" shape-rendering="crispEdges">{g}</svg>'
    secs = "".join(f'<span style="width: {sec:.0f}px; font-size: 21px; color: {SCR if i == 1 else DIMS}">{i + 1:02d}</span>' for i in range(4))
    count = "".join(f'<span style="width: 9px; height: 9px; border: 2px solid {SCR}; box-sizing: border-box"></span>' for _ in range(3))
    screen = (
        f'<div style="display: flex; justify-content: space-between"><span>low tide</span><span style="color: {DIMS}">120  4/4  Dm</span></div>'
        f'<div style="display: flex; justify-content: space-between; align-items: flex-end; margin-top: 8px">'
        f'<div><div style="font-size: 40px">02.2</div><div style="margin-top: 7px">{blocks(4, 1, w=12, cur=1)}</div></div>'
        f'<div style="text-align: right"><div style="color: {DIMS}">now</div><div style="font-size: 40px; margin-top: 4px">chorus</div></div></div>'
        f'<div style="display: flex; justify-content: space-between; align-items: center; margin-top: 10px">'
        f'<span style="color: {DIMS}">next <span style="color: {SCR}">bridge</span></span>'
        f'<span style="display: inline-flex; align-items: center; gap: 8px"><span aria-hidden="true" style="display: inline-flex; gap: 4px">{count}</span>in 3</span></div>'
        f'<div style="margin-top: 10px">{wave_svg}</div>')

    parts = "".join(
        encoder(ENC[i], [0.78, 0.66, 0.0, 0.6][i], ("off" if p == "Keys" else "on") + (f"  ·  {sc}" if sc else ""), p.lower(), size=74,
                muted=(p == "Keys"), aria=f"Mute {p}" if p != "Keys" else "Keys off, unmute")
        for i, (p, sc) in enumerate(zip(PARTS, ["d", "b", "k", ""])))

    S = 96
    keys = [key(i + 1, text=s.lower(), label=f"loop {i + 1}", sc=str(i + 1), size=S, lit=(i == 1), aria=f"Loop {s}")
            for i, s in enumerate(SECTIONS)]
    keys += [
        key(5, icon_name="full", label="full song", sc="0", size=S, lit=True, aria="Full arrangement"),
        key(6, icon_name="click", label="click off", sc="m", size=S, aria="Click on"),
        key(7, icon_name="count", label="count-in off", sc="c", size=S, aria="Count-in on"),
        key(8, icon_name="undo", label="undo", sc="z", size=S, aria="Undo"),
        key(9, icon_name="export", label="wav", size=S, aria="Export WAV"),
        key(10, icon_name="stop", label="stop", sc="spc", size=S, orange=True, lit=True, aria="Stop"),
    ]
    inner = (
        f'<div style="display: flex; gap: 48px; align-items: center">{oled(screen)}'
        f'<div style="flex: 1; display: flex; justify-content: space-between">{parts}</div></div>'
        f'{row(keys)}'
        f'<div style="display: flex; justify-content: space-between; align-items: flex-end; padding-right: 160px">{grille(640, 176)}{jacks()}</div>')
    return page("Calltime, after Teenage Engineering", body(inner, "Calltime", "calltime"))


if __name__ == "__main__":
    write("te-voicing.dc.html", voicing())
    write("te-spool.dc.html", spool())
    write("te-calltime.dc.html", calltime())

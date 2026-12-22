"""Voicing, Spool and Calltime after Roland's design language: a panel, not a page.

Dark engineered panels, sections bounded by printed rules, blank rubber caps
with legends printed above and shortcut legends below, one signal orange in
the lamps, and every large character inside a segment LED window."""
import math, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, knob_ticks, pointer, arc_path, SECTIONS, PARTS, PROGRESSION, HELD

PANEL = "#18191b"
SUB = "#232427"
EDGE = "#3a3b3f"
INK = "#ecebe6"
DIM = "#b3b2ac"
ORANGE = "#ff5a1f"
LED = "#ff3b24"
LEDBG = "#140605"
CAP = "#3c3e42"
MONO = "'Share Tech Mono', monospace"
COND = "'Barlow Condensed', sans-serif"
CSS = (".r-cap{box-sizing:border-box;border:0;border-radius:3px;box-shadow:inset 0 -3px 0 rgba(0,0,0,.35),0 1px 0 #55575c;"
       "font-family:'Barlow Condensed',sans-serif;font-weight:700;letter-spacing:.12em;text-transform:uppercase;white-space:nowrap;"
       "display:flex;align-items:center;justify-content:center;gap:10px;padding:0 14px;transition:background .12s}"
       ".r-cap:hover{filter:brightness(1.12)}.r-on{width:8px;height:8px;border-radius:50%;background:#ff5a1f;box-shadow:0 0 6px 1px rgba(255,90,31,.75)}"
       ".r-off{width:8px;height:8px;border-radius:50%;background:#4a2a20}")


def box(label, inner, style="", right=""):
    return f'''<section style="background: {SUB}; border: 1px solid {EDGE}; padding: 12px 16px 14px; box-sizing: border-box; display: flex; flex-direction: column; gap: 10px; {style}">
<div style="display: flex; align-items: center; gap: 10px; height: 18px"><h2 style="margin: 0; font-size: 15px; font-weight: 700; letter-spacing: 0.16em; color: {INK}">{label}</h2><div style="flex: 1; height: 1px; background: #6a6b70"></div>{right}</div>
{inner}
</section>'''


def dot(on, size=8):
    return f'<span aria-hidden="true" class="{"r-on" if on else "r-off"}"></span>'


def cap(label, lit=False, w="auto", h=56, aria=None, pressed=None, size=16, solid=False, extra=""):
    bg = ORANGE if solid else CAP
    col = PANEL if solid else INK
    a = f' aria-label="{aria}"' if aria else ""
    p = f' aria-pressed="{"true" if pressed else "false"}"' if pressed is not None else ""
    led = "" if solid else dot(lit)
    return (f'<button class="r-cap" type="button"{a}{p} style="width: {w}; height: {h}px; '
            f'background: {bg}; color: {col}; font-size: {size}px; {extra}">{led}{label}</button>')


def ledwin(text, size=26, w="auto", pad="6px 12px", align="center", label=None):
    inner = f'<div style="font-family: {MONO}; font-size: {size}px; line-height: 1; color: {LED}; text-shadow: 0 0 8px rgba(255,59,36,.55); white-space: pre">{text}</div>'
    win = f'<div style="background: {LEDBG}; border: 1px solid #000; box-shadow: inset 0 2px 6px rgba(0,0,0,.8); padding: {pad}; width: {w}; box-sizing: border-box; display: flex; justify-content: {align}; align-items: center">{inner}</div>'
    if label:
        return f'<div style="display: flex; flex-direction: column; gap: 4px"><div style="font-size: 12px; font-weight: 600; letter-spacing: 0.16em; color: {DIM}">{label}</div>{win}</div>'
    return win


def knob(frac, size=150, scale=True):
    c = size / 2
    r = size * 0.27
    ticks = knob_ticks(c, c + 4, r + 12, n=11, length=5, color=INK, width=1.4,
                       labels=[str(i) for i in range(11)] if scale else None, label_r=r + 26,
                       label_css=f"font-family: {COND}; font-size: 12px; font-weight: 600; fill: {INK}")
    arc = arc_path(c, c + 4, r + 7, -135, -135 + 270 * frac)
    return f'''<svg aria-hidden="true" width="{size}" height="{size}" viewBox="0 0 {size} {size}">
<defs><radialGradient id="kc{int(frac*100)}{size}" cx="40%" cy="35%" r="70%"><stop offset="0" stop-color="#4a4c51"/><stop offset="1" stop-color="#121314"/></radialGradient></defs>
{ticks}
<path d="{arc}" fill="none" stroke="{ORANGE}" stroke-width="3"/>
<circle cx="{c}" cy="{c+4}" r="{r+2}" fill="#0d0e0f"/>
<circle cx="{c}" cy="{c+4}" r="{r-2}" fill="url(#kc{int(frac*100)}{size})" stroke="#55575c"/>
{pointer(c, c + 4, r * 0.25, r - 4, frac, color=INK, width=3)}
</svg>'''


def topbar(name, sub, right):
    return f'''<header style="height: 56px; display: flex; align-items: center; gap: 18px">
<div style="display: flex; align-items: baseline; gap: 14px">
<h1 style="margin: 0; font-size: 44px; line-height: 1; font-weight: 700; letter-spacing: 0.08em">{name}</h1>
{sub}
</div>
<div style="flex: 1; height: 4px; background: {ORANGE}; margin: 0 6px"></div>
{right}
</header>'''


def root(body):
    return (f'<div style="width: 1280px; height: 720px; box-sizing: border-box; padding: 22px 28px; background: {PANEL}; '
            f'color: {INK}; font-family: {COND}; display: flex; flex-direction: column; gap: 14px; position: relative">'
            f'{screws()}{body}</div>')


def screws():
    s = []
    for x, y in [(8, 8), (1258, 8), (8, 698), (1258, 698)]:
        s.append(f'<svg aria-hidden="true" width="14" height="14" style="position: absolute; left: {x}px; top: {y}px"><circle cx="7" cy="7" r="6" fill="#2c2d31" stroke="#4a4c51"/><line x1="3" y1="7" x2="11" y2="7" stroke="#0d0e0f" stroke-width="1.6"/></svg>')
    return "".join(s)


# ---------------------------------------------------------------- Spool

def reel(cx, cy, r, pack, rot):
    spokes = []
    for k in range(3):
        a = math.radians(rot + k * 120)
        x, y = cx + r * 0.5 * math.cos(a), cy + r * 0.5 * math.sin(a)
        spokes.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="{r*0.2:.1f}" fill="#111214" stroke="#5a5c61"/>')
    rings = "".join(f'<circle cx="{cx}" cy="{cy}" r="{rr:.1f}" fill="none" stroke="#2a1d17" stroke-width="0.8"/>'
                    for rr in [pack - 6, pack - 14, pack - 22] if rr > r * 0.32)
    a = math.radians(rot - 40)
    mark = f'<line x1="{cx + r*0.82*math.cos(a):.1f}" y1="{cy + r*0.82*math.sin(a):.1f}" x2="{cx + r*0.96*math.cos(a):.1f}" y2="{cy + r*0.96*math.sin(a):.1f}" stroke="{ORANGE}" stroke-width="5"/>'
    return (f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="#2c2d31" stroke="#8b8d92" stroke-width="2"/>'
            f'<circle cx="{cx}" cy="{cy}" r="{pack}" fill="#4a3226"/>{rings}'
            f'<circle cx="{cx}" cy="{cy}" r="{r*0.74:.1f}" fill="none" stroke="#8b8d92" stroke-width="1" stroke-dasharray="2 6" opacity=".7"/>'
            f'{"".join(spokes)}<circle cx="{cx}" cy="{cy}" r="{r*0.2:.1f}" fill="#d7d5cf"/><circle cx="{cx}" cy="{cy}" r="{r*0.08:.1f}" fill="#18191b"/>{mark}')


def tape_svg():
    w, h = 526, 210
    L, R, cy, r = 136, 390, 90, 84
    tape = (f'<path d="M{L - r + 6} {cy + 22} L{L - 86} {h - 26} L{w/2 - 70} {h - 26} M{w/2 + 70} {h - 26} L{R + 86} {h - 26} L{R + r - 6} {cy + 22}" '
            f'fill="none" stroke="#6b4a38" stroke-width="2"/>')
    guides = "".join(f'<circle cx="{x}" cy="{h-26}" r="9" fill="#2c2d31" stroke="#8b8d92" stroke-width="1.5"/><circle cx="{x}" cy="{h-26}" r="2.5" fill="#8b8d92"/>' for x in [L - 86, R + 86])
    heads = []
    for i, (lab, lit) in enumerate([("ERASE", False), ("REC", False), ("PB", True)]):
        x = w / 2 - 66 + i * 46
        heads.append(f'<rect x="{x}" y="{h-44}" width="40" height="20" rx="2" fill="{ORANGE if lit else "#4a4c51"}"/>'
                     f'<text x="{x+20}" y="{h-6}" text-anchor="middle" style="font-family: {COND}; font-size: 12px; font-weight: 600; letter-spacing: .1em; fill: {INK}">{lab}</text>')
    heads.append(f'<line x1="{w/2-70}" y1="{h-26}" x2="{w/2+70}" y2="{h-26}" stroke="#6b4a38" stroke-width="2"/>')
    return (f'<svg aria-hidden="true" width="{w}" height="{h}" viewBox="0 0 {w} {h}" style="display: block">{tape}{guides}'
            f'{reel(L, cy, r, 72, 20)}{reel(R, cy, r, 52, 75)}{"".join(heads)}</svg>')


def vu_svg(label_offset=0):
    w, h = 300, 116
    cx, cy, R = w / 2, 134, 102
    scale = [(-25, -50), (-20, -38), (-15, -25), (-10, -10), (-5, 8), (0, 28), (5, 50)]
    parts = [f'<path d="{arc_path(cx, cy, R, -50, 28)}" fill="none" stroke="{INK}" stroke-width="1.5"/>',
             f'<path d="{arc_path(cx, cy, R, 28, 50)}" fill="none" stroke="{ORANGE}" stroke-width="5"/>']
    for v, a in scale:
        ra = math.radians(a)
        x1, y1 = cx + R * math.sin(ra), cy - R * math.cos(ra)
        x2, y2 = cx + (R + 9) * math.sin(ra), cy - (R + 9) * math.cos(ra)
        tx, ty = cx + (R + 21) * math.sin(ra), cy - (R + 21) * math.cos(ra)
        col = ORANGE if v >= 0 else INK
        parts.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{col}" stroke-width="2"/>'
                     f'<text x="{tx:.1f}" y="{ty+4+label_offset:.1f}" text-anchor="middle" style="font-family: {COND}; font-size: 13px; font-weight: 600; fill: {col}">{("+" if v > 0 else "") + str(v)}</text>')
    for k in range(-50, 51, 4):
        ra = math.radians(k)
        parts.append(f'<line x1="{cx + R*math.sin(ra):.1f}" y1="{cy - R*math.cos(ra):.1f}" x2="{cx + (R+4)*math.sin(ra):.1f}" y2="{cy - (R+4)*math.cos(ra):.1f}" stroke="#8b8d92" stroke-width="1"/>')
    na = math.radians(20)
    parts.append(f'<line x1="{cx}" y1="{cy}" x2="{cx + (R+6)*math.sin(na):.1f}" y2="{cy - (R+6)*math.cos(na):.1f}" stroke="{ORANGE}" stroke-width="2.5"/>')
    parts.append(f'<text x="14" y="{h-8}" style="font-family: {COND}; font-size: 20px; font-weight: 700; letter-spacing: .2em; fill: {INK}">VU</text>')
    return f'<svg aria-hidden="true" width="{w}" height="{h}" viewBox="0 0 {w} {h}" style="display: block">{"".join(parts)}</svg>'


def selector_svg():
    size = 200
    c, cy = 100, 104
    pos = [("1/8", -60), ("1/8 DOT", 0), ("1/4", 60)]
    parts = []
    for lab, a in pos:
        ra = math.radians(a)
        x1, y1 = c + 54 * math.sin(ra), cy - 54 * math.cos(ra)
        x2, y2 = c + 66 * math.sin(ra), cy - 66 * math.cos(ra)
        tx, ty = c + 84 * math.sin(ra), cy - 84 * math.cos(ra)
        sel = lab == "1/4"
        parts.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{ORANGE if sel else INK}" stroke-width="2.5"/>'
                     f'<text x="{tx:.1f}" y="{ty+5:.1f}" text-anchor="middle" style="font-family: {COND}; font-size: 15px; font-weight: 700; letter-spacing: .06em; fill: {ORANGE if sel else INK}">{lab}</text>')
    knurl = "".join(f'<line x1="{c + 44*math.sin(math.radians(k)):.1f}" y1="{cy - 44*math.cos(math.radians(k)):.1f}" x2="{c + 48*math.sin(math.radians(k)):.1f}" y2="{cy - 48*math.cos(math.radians(k)):.1f}" stroke="#55575c" stroke-width="2"/>' for k in range(0, 360, 10))
    return f'''<svg aria-hidden="true" width="{size}" height="{size-14}" viewBox="0 0 {size} {size-14}">
<defs><radialGradient id="sel" cx="40%" cy="35%" r="75%"><stop offset="0" stop-color="#4a4c51"/><stop offset="1" stop-color="#121314"/></radialGradient></defs>
{"".join(parts)}
<circle cx="{c}" cy="{cy}" r="48" fill="#0d0e0f"/>{knurl}
<circle cx="{c}" cy="{cy}" r="40" fill="url(#sel)" stroke="#55575c"/>
<rect x="{c-6}" y="{cy-40}" width="12" height="80" rx="3" fill="#2c2d31" stroke="#55575c" transform="rotate(60 {c} {cy})"/>
{pointer(c, cy, 18, 38, 0.5 + 60/270, color=ORANGE, width=4)}
</svg>'''




# ================================================================ panel kit
GHOST = "#261009"


def seg(text, n=None, size=30, align="left", pad="8px 12px", w=None):
    """Segment LED window: lit characters over the unlit '8' cells."""
    n = n or len(text)
    t = text.rjust(n) if align == "right" else text.ljust(n)
    ghost = "".join(c if c in ".:/ " and c != " " else "8" for c in t)
    width = f"width: {w}px; " if w else ""
    font = f"font-family: {MONO}; font-size: {size}px; line-height: 1; white-space: pre; letter-spacing: .06em"
    return (f'<div style="{width}box-sizing: border-box; background: {LEDBG}; border: 1px solid #000; '
            f'box-shadow: inset 0 2px 6px rgba(0,0,0,.85); padding: {pad}; display: flex">'
            f'<div style="position: relative; {font}"><span data-segment-mask aria-hidden="true" style="color: {GHOST}">{ghost}</span>'
            f'<span style="position: absolute; left: 0; top: 0; color: {LED}; text-shadow: 0 0 8px rgba(255,59,36,.6)">{t}</span></div></div>')


def field(label, win):
    """A window with its legend printed on the panel above it."""
    return (f'<div style="display: flex; flex-direction: column; align-items: flex-start; gap: 6px">'
            f'<span style="font-size: 12px; font-weight: 700; letter-spacing: .16em; color: {DIM}">{label}</span>{win}</div>')


def lamp(state):
    """state: True lit, 'half' for the cued/next lamp, False dark."""
    if state == "half":
        return f'<span aria-hidden="true" style="width: 8px; height: 8px; border-radius: 50%; background: #a8401a; box-shadow: 0 0 4px rgba(255,90,31,.5)"></span>'
    return dot(bool(state))


def key(legend, lit=None, sc=None, w=64, h=40, glyph="", aria=None, colw=None, big=False):
    """Blank rubber cap with lamp + legend printed above and the shortcut below."""
    cw = colw or max(w, 64)
    top = f'{lamp(lit) if lit is not None else ""}<span>{legend}</span>'
    pressed = f' aria-pressed="{"true" if lit is True else "false"}"' if lit is not None else ""
    label = aria or legend.replace("&nbsp;", " ")
    gsize = 22 if big else 17
    capcss = (f"width: {w}px; height: {h}px; padding: 0; background: {CAP}; color: {INK}; font-size: {gsize}px")
    if big:
        capcss += "; box-shadow: inset 0 -5px 0 rgba(0,0,0,.4), 0 1px 0 #66686d, 0 0 0 3px #0d0e0f, 0 0 0 4px #4a4c51"
    sub = f'<span style="font-size: 11px; font-weight: 600; letter-spacing: .14em; color: {DIM}">{sc}</span>' if sc else '<span style="height: 13px"></span>'
    return (f'<div style="width: {cw}px; display: flex; flex-direction: column; align-items: center; gap: 7px">'
            f'<div style="height: 14px; display: flex; align-items: center; gap: 6px; font-size: 13px; font-weight: 700; letter-spacing: .12em; white-space: nowrap">{top}</div>'
            f'<button class="r-cap" type="button" aria-label="{label}"{pressed} style="{capcss}">{glyph}</button>{sub}</div>')


def group(title, inner, gap=16, style=""):
    return (f'<div style="display: flex; flex-direction: column; gap: 12px; {style}">'
            f'<div style="display: flex; align-items: center; gap: 10px; font-size: 12px; font-weight: 700; letter-spacing: .18em; color: {INK}">'
            f'<span>{title}</span><span style="flex: 1; min-width: 24px; height: 1px; background: #6a6b70"></span></div>'
            f'<div style="display: flex; gap: {gap}px; align-items: flex-start">{inner}</div></div>')


def nameplate(name, fn=None):
    sub = f'<span style="font-size: 12px; font-weight: 700; letter-spacing: .22em; color: {DIM}">{fn}</span>' if fn else ""
    return (f'<div style="display: flex; align-items: baseline; gap: 12px">'
            f'<span style="font-size: 24px; font-weight: 700; letter-spacing: .24em; color: {INK}">{name}</span>{sub}</div>')


def smoked(inner, style=""):
    """The smoked window that holds a cluster of displays."""
    return (f'<div style="background: #0b0b0c; border: 1px solid #000; box-shadow: 0 0 0 1px {EDGE}, inset 0 1px 0 #1e1f22; '
            f'padding: 14px 16px; box-sizing: border-box; {style}">{inner}</div>')


def panel(body, gap=18):
    return (f'<div style="width: 1280px; height: 720px; box-sizing: border-box; padding: 26px 32px; background: {PANEL}; '
            f'color: {INK}; font-family: {COND}; display: flex; flex-direction: column; justify-content: space-between; gap: {gap}px; position: relative; overflow: hidden">'
            f'{screws()}{body}</div>')


MINUS, PLUS, LEFT, RIGHT = "&minus;", "+", "&#9664;", "&#9654;"


# ================================================================ Voicing

def voicing():
    disp = smoked(f'''<div style="display: flex; flex-direction: column; gap: 14px">
<div style="display: flex; gap: 16px; align-items: flex-end">
{field("CHORD", seg("Dbmaj7/F", 10, 34))}
{field("INV", seg("1", 1, 34))}
</div>
<div style="display: flex; gap: 12px">
{field("V1", seg("F4", 3, 20, pad="6px 8px"))}{field("V2", seg("C5", 3, 20, pad="6px 8px"))}{field("V3", seg("Db5", 3, 20, pad="6px 8px"))}{field("V4", seg("Ab5", 3, 20, pad="6px 8px"))}
<span style="width: 6px"></span>
{field("KEY", seg("Db", 2, 20, pad="6px 8px"))}{field("BAR", seg("01.04", 5, 20, pad="6px 8px"))}{field("BPM", seg("120", 3, 20, pad="6px 8px"))}
</div></div>''', "width: 560px")

    mems = []
    for i, (name, deg, _) in enumerate(PROGRESSION):
        mems.append(f'''<div style="display: flex; flex-direction: column; gap: 10px; align-items: center">
{seg(name, 8, 18, pad="6px 8px")}
{key(f"{i + 1} &nbsp;{deg}", True if i == 0 else False, str(i + 1), w=112, h=44, aria=f"Chord {i + 1}, {name}", colw=136)}
</div>''')
    prog = group("CHORD MEMORY", "".join(mems), gap=12)

    row_a = f'<div style="display: flex; justify-content: space-between; align-items: flex-start">{disp}{prog}</div>'

    controls = f'''<div style="display: flex; justify-content: space-between; align-items: flex-start">
{group("INVERSION", key("ROOT", None, "R", aria="Root position") + key("INV", None, "&larr;", glyph=LEFT, aria="Previous inversion") + key("INV", None, "&rarr;", glyph=RIGHT, aria="Next inversion"))}
{group("VOICE", key("SPREAD", True, "O") + key("ARP", True, "A", aria="Arpeggiate"))}
{group("KEY", key("DOWN", None, "&darr;", glyph=MINUS, aria="Transpose down") + key("UP", None, "&uarr;", glyph=PLUS, aria="Transpose up"))}
{group("TEMPO", key("SLOW", None, None, glyph=MINUS, aria="Tempo down") + key("FAST", None, None, glyph=PLUS, aria="Tempo up"))}
{group("UTILITY", key("UNDO", None, "Z") + key("EXPORT WAV", None, None, colw=84, aria="Export WAV"))}
</div>'''

    kb = keyboard(
        992, 236, held=HELD,
        white_css="background: #efede6; border-radius: 0 0 3px 3px; box-shadow: inset 0 -6px 0 #d3d0c6",
        black_css="background: #1c1c1e; border-radius: 0 0 2px 2px; box-shadow: inset 0 -5px 0 #333",
        held_white_css="background: #efede6; border-radius: 0 0 3px 3px; box-shadow: inset 0 -6px 0 #d3d0c6, inset 0 4px 0 #ff5a1f",
        held_black_css="background: #1c1c1e; border-radius: 0 0 2px 2px; box-shadow: inset 0 -5px 0 #333, inset 0 4px 0 #ff5a1f",
        label_c=lambda n: f'<span style="font-family: {COND}; font-weight: 700; font-size: 12px; letter-spacing: .1em; color: #55534c; margin-bottom: 12px">{n}</span>',
        marker=lambda n, b: f'<span style="font-family: {COND}; font-weight: 700; font-size: 12px; color: {"#ecebe6" if b else "#3a1a0c"}; margin-bottom: {10 if b else 12}px">{n}</span>',
        aria="Keyboard C3 to C6 holding F4, C5, Db5 and Ab5",
    )
    # lamp strip above the keys: one LED per white/black key position that is held
    from helpers import WHITE, BLACK_AFTER
    kw = (992 - 2 * 21) / 22
    leds = []
    for i in range(22):
        nm, octv = WHITE[i % 7], 3 + i // 7
        x = i * (kw + 2) + kw / 2 - 4
        leds.append(f'<span aria-hidden="true" class="{"r-on" if f"{nm}{octv}" in HELD else "r-off"}" style="position: absolute; left: {x:.1f}px; top: 4px"></span>')
        if nm in BLACK_AFTER and i < 21:
            bx = x + kw / 2 + 1
            leds.append(f'<span aria-hidden="true" class="{"r-on" if f"{BLACK_AFTER[nm]}{octv}" in HELD else "r-off"}" style="position: absolute; left: {bx:.1f}px; top: 4px; opacity: {1 if f"{BLACK_AFTER[nm]}{octv}" in HELD else .55}"></span>')
    strip = f'<div style="position: relative; height: 16px; width: 992px">{"".join(leds)}</div>'

    left = f'''<div style="width: 196px; display: flex; flex-direction: column; justify-content: space-between; align-self: stretch; padding: 2px 0 0">
{nameplate("VOICING")}
<div style="display: flex; flex-direction: column; gap: 12px">
{key("PLAY/STOP", True, "SPACE", w=150, h=64, big=True, glyph="&#9632;", colw=150, aria="Stop")}
</div></div>'''
    row_c = f'''<div style="display: flex; gap: 32px; align-items: flex-end">
{left}
<div style="display: flex; flex-direction: column; gap: 6px; background: #0e0e0f; padding: 8px 0 0; border: 1px solid {EDGE}">{strip}{kb}</div>
</div>'''
    return page("Voicing, after Roland", panel(row_a + controls + row_c), CSS)


# ================================================================ Spool

def knob_group(title, frac, value, sc_minus, sc_plus, what):
    return group(title, f'''{knob(frac, 150)}
<div style="display: flex; flex-direction: column; gap: 10px; align-items: center; padding-top: 8px">
{seg(value, 3, 30, align="right")}
<div style="display: flex; gap: 8px">{key("LESS", None, sc_minus, w=52, colw=60, glyph=MINUS, aria=f"Less {what}")}{key("MORE", None, sc_plus, w=52, colw=60, glyph=PLUS, aria=f"More {what}")}</div>
</div>''', gap=10)


def spool():
    tape = group("TRANSPORT", f'''<div style="background: #0e0f10; border: 1px solid #000; box-shadow: 0 0 0 1px {EDGE}; padding: 12px 10px 6px">{tape_svg()}</div>''')
    meter = smoked(vu_svg(), "width: 332px; padding: 12px 16px")
    readouts = f'''<div style="display: flex; flex-direction: column; gap: 14px">
{field("DELAY MS", seg("500", 4, 34, align="right"))}
<div style="display: flex; gap: 12px">{field("BPM", seg("120", 3, 22, pad="6px 8px"))}{field("BAR", seg("04.04", 5, 22, pad="6px 8px"))}</div>
</div>'''
    bar_lamps = "".join(lamp(i == 3) for i in range(4))
    top_right = f'''<div style="display: flex; flex-direction: column; gap: 16px; align-items: flex-end">
{nameplate("SPOOL", "TAPE ECHO")}
<div style="display: flex; gap: 18px; align-items: flex-start">{group("OUTPUT", meter)}{readouts}</div>
<div style="display: flex; align-items: center; gap: 10px; font-size: 12px; font-weight: 700; letter-spacing: .16em; color: {DIM}">BEAT<span style="display: flex; gap: 8px">{bar_lamps}</span><span style="color: {INK}">4 / 4</span></div>
</div>'''
    row_a = f'<div style="display: flex; justify-content: space-between; align-items: flex-start">{tape}{top_right}</div>'

    note_caps = "".join(key(lab, lab == "1/4", f"{ms} MS", w=60, colw=72, aria=aria)
                        for lab, ms, aria in [("1/8", 250, "Eighth note"), ("1/8 DOT", 375, "Dotted eighth"), ("1/4", 500, "Quarter note")])
    delay = group("DELAY TIME", f'<div style="margin-top: -6px">{selector_svg()}</div><div style="display: flex; gap: 6px; padding-top: 34px">{note_caps}</div>', gap=8)
    row_b = f'''<div style="display: flex; justify-content: space-between; align-items: flex-start">
{delay}
{knob_group("REPEATS", .44, "44", "&darr;", "&uarr;", "repeats")}
{knob_group("MIX", .64, "64", "&larr;", "&rarr;", "mix")}
</div>'''

    row_c = f'''<div style="display: flex; justify-content: space-between; align-items: flex-end">
{group("INPUT", key("KEYS", True, "G") + key("GUITAR", False, "G"))}
{group("TEMPO", key("TAP", True, "T", w=72, colw=80, aria="Tap tempo"))}
{group("TRANSPORT", key("PLAY/STOP", True, "SPACE", w=104, h=56, glyph="&#9632;", colw=110, aria="Stop"))}
{group("ECHO", key("ECHO ON", True, "B", w=150, h=72, big=True, colw=160, aria="Bypass echo"), style="width: 190px")}
{group("UTILITY", key("EXPORT WAV", None, None, colw=84, aria="Export WAV"))}
</div>'''
    return page("Spool, after Roland", panel(row_a + row_b + row_c, gap=14), CSS)


# ================================================================ Calltime

def steps(sec):
    """16 LEDs per section, grouped by bar. Chorus is at bar 2 beat 2."""
    out = []
    for b in range(4):
        cells = []
        for s in range(4):
            idx = b * 4 + s
            if sec == 1 and idx == 5:
                st = f"background: {ORANGE}; box-shadow: 0 0 8px 1px rgba(255,90,31,.8)"
            elif sec == 1 and idx < 5:
                st = "background: #8a3415"
            else:
                st = "background: #3a1d14"
            cells.append(f'<span aria-hidden="true" style="width: 12px; height: 16px; {st}"></span>')
        out.append(f'<span style="display: flex; gap: 4px">{"".join(cells)}</span>')
    nums = "".join(f'<span style="width: 60px; font-size: 11px; font-weight: 600; letter-spacing: .14em; color: {DIM}">{b + 1}</span>' for b in range(4))
    return (f'<div style="display: flex; flex-direction: column; gap: 6px"><div style="display: flex; gap: 8px">{"".join(out)}</div>'
            f'<div style="display: flex; gap: 8px; margin-left: 0">{nums}</div></div>')


def calltime():
    disp = smoked(f'''<div style="display: flex; gap: 22px; align-items: flex-end">
{field("BAR . BEAT", seg("02.2", 4, 72, align="right", pad="14px 18px"))}
{field("NOW", seg("CHORUS", 8, 72, pad="14px 18px"))}
<div style="display: flex; flex-direction: column; gap: 12px">{field("NEXT", seg("BRIDGE", 8, 32, pad="9px 12px"))}{field("IN BEATS", seg("3", 1, 32, pad="9px 12px"))}</div>
</div>''')
    info = f'''<div style="display: flex; flex-direction: column; gap: 14px; align-items: flex-end">
{nameplate("CALLTIME")}
{field("TRACK", seg("LOW TIDE", 8, 20, pad="6px 8px"))}
<div style="display: flex; gap: 10px">{field("BPM", seg("120", 3, 20, pad="6px 8px"))}{field("METER", seg("4/4", 3, 20, pad="6px 8px"))}{field("KEY", seg("Dm", 2, 20, pad="6px 8px"))}</div>
</div>'''
    row_a = f'<div style="display: flex; justify-content: space-between; align-items: flex-start">{disp}{info}</div>'

    states = [False, True, "half", False]
    cols = []
    for i, name in enumerate(SECTIONS):
        aria = f"Loop section {i + 1}, {name}"
        cols.append(f'''<div style="display: flex; flex-direction: column; gap: 12px; align-items: flex-start">
{key(f"0{i + 1} {name.upper()}", states[i], str(i + 1), w=264, h=76, colw=264, aria=aria)}
{steps(i)}
</div>''')
    cue = f'<span style="display: flex; gap: 14px; font-size: 11px; font-weight: 600; letter-spacing: .14em; color: {DIM}; white-space: nowrap"><span style="display: flex; gap: 6px; align-items: center">{lamp(True)} PLAYING</span><span style="display: flex; gap: 6px; align-items: center">{lamp("half")} NEXT</span></span>'
    arr = group("ARRANGEMENT &nbsp;&middot;&nbsp; LOOP 1 BAR", "".join(cols), gap=48)
    arr = arr.replace('<span style="flex: 1; min-width: 24px; height: 1px; background: #6a6b70"></span></div>',
                      f'<span style="flex: 1; min-width: 24px; height: 1px; background: #6a6b70"></span>{cue}</div>', 1)

    parts = "".join(key(p.upper(), p != "Keys", None, aria=("Keys off" if p == "Keys" else f"Mute {p}"), colw=72) for p in PARTS)
    row_c = f'''<div style="display: flex; justify-content: space-between; align-items: flex-end">
{group("PART MUTE", parts)}
{group("PLAY MODE", key("FULL ARR", True, "0", colw=80, aria="Full arrangement") + key("CLICK", False, "M", aria="Click off") + key("COUNT IN", False, "C", colw=80, aria="Count-in off"))}
{group("TRANSPORT", key("PLAY/STOP", True, "SPACE", w=150, h=64, big=True, glyph="&#9632;", colw=160, aria="Stop"))}
{group("UTILITY", key("UNDO", None, "Z") + key("EXPORT WAV", None, None, colw=84, aria="Export WAV"))}
</div>'''
    return page("Calltime, after Roland", panel(row_a + arr + row_c), CSS)


if __name__ == "__main__":
    write("Main.dc.html", voicing())
    write("roland-spool.dc.html", spool())
    write("roland-calltime.dc.html", calltime())

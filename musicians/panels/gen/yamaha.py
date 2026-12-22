"""Voicing, Spool and Calltime after Yamaha's design language.

Panel, not page: a warm dark-grey panel drilled on a regular pitch, flat
membrane caps in printed colour fields, legends printed above each cap,
shortcuts printed below like shift functions, and dot-matrix LCD modules
sized like real parts. The name is a small silkscreen nameplate.
"""
import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, wave, PROGRESSION, HELD

SANS = "font-family: 'Barlow Semi Condensed', 'Barlow', sans-serif"
DOT = "font-family: 'DotGothic16', monospace"
SEG = "font-family: 'Share Tech Mono', monospace"

PANEL = "#2a2826"
PRINT = "#8a847a"       # printed rules and diagram strokes
TXT = "#ebe5d6"         # printed legends
DIM = "#b0a99c"         # shortcut legends, about 6:1 on PANEL
LCD_BG = "background: linear-gradient(180deg, #c4d379 0%, #b5c566 100%)"
LCD_INK = "#1f2a12"
LCD_DIM = "#4d5a26"

FIELDS = {  # printed membrane colour fields: (cap, ink)
    "teal": ("#46a497", "#0d1d1b"),
    "maroon": ("#7c2a31", "#f3ebd8"),
    "cream": ("#e7dfca", "#2a2826"),
    "dark": ("#3d3a37", "#ebe5d6"),
}

HELMET = """
.mb{border:1px solid rgba(0,0,0,.5);border-radius:2px;box-shadow:inset 0 1px 0 rgba(255,255,255,.2),0 1px 0 rgba(0,0,0,.45);position:relative;padding:0}
.mb:hover{filter:brightness(1.06)}
"""

CAP_W, CAP_H, PITCH = 76, 40, 14


def led(on=False, color="#ff4a2e"):
    if on:
        return f'<span aria-hidden="true" style="position: absolute; right: 6px; top: 6px; width: 12px; height: 5px; border-radius: 1px; background: {color}; box-shadow: 0 0 6px {color}"></span>'
    return '<span aria-hidden="true" style="position: absolute; right: 6px; top: 6px; width: 12px; height: 5px; border-radius: 1px; background: rgba(0,0,0,.35); box-shadow: inset 0 1px 1px rgba(0,0,0,.5)"></span>'


def cap(legend, num, field="dark", key="", w=CAP_W, h=CAP_H, lamp=None, aria=None, pressed=None,
        glyph="", lamp_color="#ff4a2e"):
    """Legend printed above, membrane cap with its number and lamp, shortcut below."""
    bg, fg = FIELDS[field]
    a = f' aria-label="{aria or legend.title()}"'
    p = f' aria-pressed="{"true" if pressed else "false"}"' if pressed is not None else ""
    lmp = led(lamp, lamp_color) if lamp is not None else ""
    g = (f'<span aria-hidden="true" style="position: absolute; left: 0; right: 0; bottom: 6px; text-align: center; font-size: 13px; color: {fg}">{glyph}</span>'
         if glyph else "")
    k = key or "&nbsp;"
    return (f'<div style="width: {w}px; display: flex; flex-direction: column; align-items: center; gap: 5px">'
            f'<span style="height: 15px; white-space: nowrap; font-size: 12px; font-weight: 600; letter-spacing: .07em; color: {TXT}">{legend}</span>'
            f'<button class="mb"{a}{p} style="width: {w}px; height: {h}px; background: {bg}; {SANS}">'
            f'<span aria-hidden="true" style="position: absolute; left: 6px; top: 4px; font-size: 11px; font-weight: 600; color: {fg}">{num}</span>{lmp}{g}</button>'
            f'<span style="height: 14px; white-space: nowrap; font-size: 11px; font-weight: 500; letter-spacing: .08em; color: {DIM}">{k}</span></div>')


def group(title, inner, gap=PITCH, align="flex-end"):
    return (f'<div style="display: flex; flex-direction: column; gap: 10px">'
            f'<div style="display: flex; align-items: center; gap: 8px"><span style="font-size: 12px; font-weight: 600; letter-spacing: .14em; color: {TXT}">{title}</span>'
            f'<span aria-hidden="true" style="flex: 1; min-width: 12px; border-top: 1px solid {PRINT}"></span></div>'
            f'<div style="display: flex; gap: {gap}px; align-items: {align}">{inner}</div></div>')


def lcd_frame(inner, aria, w, h, bezel=9):
    """A bezelled LCD module, sized like the part it imitates."""
    return (f'<div style="background: #121110; padding: {bezel}px; border-radius: 3px; box-shadow: inset 0 2px 4px rgba(0,0,0,.8), 0 1px 0 rgba(255,255,255,.08)">'
            f'<div role="img" aria-label="{aria}" style="position: relative; width: {w}px; height: {h}px; box-sizing: border-box; {LCD_BG}; color: {LCD_INK}; {DOT}; border-radius: 1px; '
            f'box-shadow: inset 0 0 0 1px rgba(0,0,0,.25), inset 0 0 16px rgba(80,100,20,.35); overflow: hidden">{inner}</div></div>')


def char_lcd(lines, size, w, h, pad="8px 12px"):
    rows = "".join(f'<div style="white-space: pre; line-height: 1.2">{ln}</div>' for ln in lines)
    return lcd_frame(f'<div style="padding: {pad}; font-size: {size}px">{rows}</div>',
                     " / ".join(" ".join(l.split()) for l in lines), w, h)


def seg(text, w, size=24):
    """Small red seven-segment window."""
    return (f'<div role="img" aria-label="{text}" style="width: {w}px; height: 40px; box-sizing: border-box; background: #120807; border-radius: 2px; '
            f'box-shadow: inset 0 2px 3px rgba(0,0,0,.8); display: flex; align-items: center; justify-content: center; {SEG}; font-size: {size}px; '
            f'color: #ff4433; text-shadow: 0 0 6px rgba(255,68,51,.55)">{text}</div>')


def nameplate(name, size=24, spacing=".04em"):
    return (f'<div style="display: inline-flex; flex-direction: column; gap: 5px">'
            f'<span style="font-size: {size}px; font-weight: 600; letter-spacing: {spacing}; color: {TXT}; line-height: 1">{name}</span>'
            f'<span aria-hidden="true" style="border-top: 2px solid {TXT}"></span></div>')


def wrap(body, w=1280, h=720, bg=PANEL, pad="26px 32px"):
    return (f'<div style="position: relative; width: {w}px; height: {h}px; box-sizing: border-box; background: {bg}; padding: {pad}; '
            f'{SANS}; color: {TXT}; overflow: hidden">{body}</div>')


# ---------------------------------------------------------------- Voicing

def voicing():
    main = char_lcd(["Dbmaj7/F  I INV1 Db MAJ", "F4 C5 Db5 Ab5  BAR 01/04"], 22, 308, 76)

    # Printed operator diagram: four voices summed to one output.
    boxes = "".join(
        f'<div style="display: flex; flex-direction: column; align-items: center; gap: 4px">'
        f'<div style="width: 26px; height: 22px; box-sizing: border-box; border: 1.5px solid {TXT}; border-radius: 2px; display: flex; align-items: center; justify-content: center; font-size: 12px; font-weight: 600; background: {PANEL}; position: relative; z-index: 1">{i + 1}</div>'
        f'<span style="font-size: 11px; color: {DIM}">{n}</span></div>' for i, n in enumerate(HELD))
    algo = (f'<div style="position: relative; display: flex; gap: 12px; padding-bottom: 14px">'
            f'<div aria-hidden="true" style="position: absolute; left: 13px; right: 13px; top: 11px; border-top: 1.5px solid {PRINT}"></div>'
            f'{boxes}</div>')

    tempo = (f'<div style="display: flex; gap: {PITCH}px; align-items: flex-end">'
             f'<div style="display: flex; flex-direction: column; align-items: center; gap: 5px"><span style="height: 15px; font-size: 12px; font-weight: 600; letter-spacing: .07em">BPM</span>{seg("120", 76)}<span style="height: 14px"></span></div>'
             + cap("&minus;1", "31", "dark", "", aria="Tempo down")
             + cap("+1", "32", "dark", "", aria="Tempo up")
             + f'<div style="display: flex; flex-direction: column; gap: 5px; width: 150px"><span style="height: 15px; font-size: 12px; font-weight: 600; letter-spacing: .07em">DATA ENTRY</span>'
               f'<div role="slider" aria-label="Tempo" aria-valuemin="60" aria-valuemax="190" aria-valuenow="120" tabindex="0" style="position: relative; height: 40px">'
               f'<div aria-hidden="true" style="position: absolute; left: 0; right: 0; top: 18px; height: 4px; background: #121110; border-radius: 2px"></div>'
               f'<div aria-hidden="true" style="position: absolute; left: 56px; top: 6px; width: 24px; height: 28px; background: linear-gradient(180deg, #ddd7c9, #a8a194); border-radius: 2px; box-shadow: inset 0 -2px 0 #7d776c, 0 2px 3px rgba(0,0,0,.5)"></div></div>'
               f'<span style="height: 14px"></span></div>'
             + '</div>')

    row_a = (f'<div style="display: flex; align-items: flex-end; justify-content: space-between">'
             f'<div style="display: flex; flex-direction: column; gap: 10px"><div style="display: flex; align-items: center; gap: 8px"><span style="font-size: 12px; font-weight: 600; letter-spacing: .14em">VOICE</span><span aria-hidden="true" style="width: 220px; border-top: 1px solid {PRINT}"></span></div>{main}</div>'
             f'{group("ALGORITHM", algo)}'
             f'{group("TEMPO", tempo)}'
             f'<div style="display: flex; flex-direction: column; align-items: flex-end; gap: 22px">{nameplate("Voicing")}'
             f'{cap("STOP", "41", "maroon", "SPACE", lamp=True, aria="Stop", glyph="&#9632;")}</div>'
             f'</div>')

    # Chord memories: soft-label LCD strip over four caps.
    cols = "".join(
        f'<div style="flex: 1; min-width: 0; text-align: center; line-height: 1.25"><div style="font-size: 14px">{n}</div>'
        f'<div style="font-size: 12px; color: {LCD_DIM}">{d} {notes[0]}-{notes[-1]}</div></div>'
        for n, d, notes in PROGRESSION)
    soft = lcd_frame(f'<div style="display: flex; padding: 7px 2px 0">{cols}</div>',
                     "Dbmaj7/F, Bbm7/Db, Ebm7/Gb, Ab7/C", 4 * 76 + 3 * PITCH - 18, 48)
    mem_caps = "".join(cap(f"MEMORY {i + 1}", f"{i + 11}", "cream", str(i + 1), lamp=(i == 0),
                           aria=f"Chord {i + 1}, {n}", pressed=(i == 0)) for i, (n, _, _) in enumerate(PROGRESSION))
    memory = (f'<div style="display: flex; flex-direction: column; gap: 10px">'
              f'<div style="display: flex; align-items: center; gap: 8px"><span style="font-size: 12px; font-weight: 600; letter-spacing: .14em">PROGRESSION</span><span aria-hidden="true" style="flex: 1; border-top: 1px solid {PRINT}"></span></div>'
              f'{soft}<div style="display: flex; gap: {PITCH}px">{mem_caps}</div></div>')

    row_b = (f'<div style="display: flex; align-items: flex-end; justify-content: space-between">'
             + group("INVERSION", cap("ROOT", "21", "teal", "R", aria="Root position")
                     + cap("&#9666; INV", "22", "teal", "&larr;", aria="Previous inversion")
                     + cap("INV &#9656;", "23", "teal", "&rarr;", aria="Next inversion"))
             + group("VOICE MODE", cap("SPREAD", "24", "teal", "O", lamp=True, pressed=True)
                     + cap("ARPEGGIATE", "25", "teal", "A", lamp=True, pressed=True))
             + memory
             + group("KEY", cap("&minus;1", "26", "dark", "&darr;", aria="Transpose down")
                     + cap("+1", "27", "dark", "&uarr;", aria="Transpose up"))
             + group("UTILITY", cap("UNDO", "28", "dark", "Z") + cap("EXPORT WAV", "29", "dark", ""))
             + '</div>')

    def marker(note, black):
        fg = "#0d1d1b" if not black else "#f3ebd8"
        return f'<span style="font-size: 12px; font-weight: 700; color: {fg}; margin-bottom: 10px">{note}</span>'

    keys = keyboard(
        1216, 262, held=set(HELD),
        white_css="background: linear-gradient(180deg, #ebe7dd 0%, #f7f4ec 70%, #ddd7ca 100%); border-radius: 0 0 4px 4px; box-shadow: inset 0 -5px 0 #cfc8b8",
        held_white_css="background: linear-gradient(180deg, #a9d6cd 0%, #c5e5de 70%, #9cc9bf 100%); border-radius: 0 0 4px 4px; box-shadow: inset 0 -5px 0 #8cbcb2",
        black_css="background: linear-gradient(180deg, #050505 0%, #1d1c1b 80%, #2c2a28 100%); border-radius: 0 0 3px 3px; box-shadow: inset 2px 0 0 #3a3836, inset -2px 0 0 #000, 0 3px 4px rgba(0,0,0,.5)",
        held_black_css="background: linear-gradient(180deg, #2e7a70 0%, #46a497 85%, #3a8c81 100%); border-radius: 0 0 3px 3px; box-shadow: 0 3px 4px rgba(0,0,0,.5)",
        marker=marker,
        label_c=lambda n: f'<span style="font-size: 11px; color: #5b554c; margin-bottom: 12px">{n}</span>',
        aria="Keyboard C3 to C6 holding F4, C5, Db5 and Ab5",
    )
    keybed = (f'<div style="position: absolute; left: 0; right: 0; bottom: 0; height: 282px; background: #161514; padding: 0 32px; box-sizing: border-box">'
              f'<div aria-hidden="true" style="height: 10px; background: #6e2229; margin: 0 -32px 6px"></div>{keys}</div>')

    body = (f'<div style="height: 398px; display: flex; flex-direction: column; justify-content: space-between">{row_a}'
            f'<div aria-hidden="true" style="border-top: 1px solid {PRINT}"></div>{row_b}</div>{keybed}')
    write("yamaha-voicing.dc.html", page("Voicing, after Yamaha", wrap(body), HELMET))


# ---------------------------------------------------------------- Spool

def lcd_reels():
    """Two reels drawn as LCD custom characters: 5x8 cells, 2 cells tall."""
    import math
    px = 3  # one LCD pixel; each reel is 3x2 character cells (15x16 pixels)
    def reel(ox, turn):
        on = []
        for y in range(16):
            for x in range(15):
                dx, dy = x - 7, y - 7.5
                r = math.hypot(dx, dy)
                ang = (math.degrees(math.atan2(dy, dx)) - turn) % 120
                rim = 6.0 <= r <= 7.4
                hub = r <= 1.5
                spoke = 2.2 <= r <= 6.0 and (ang < 14 or ang > 106)
                if rim or hub or spoke:
                    on.append(f'<rect x="{ox + x * px}" y="{y * px}" width="{px - .6}" height="{px - .6}"/>')
        return "".join(on)
    return (f'<svg aria-hidden="true" width="102" height="48" viewBox="0 0 102 48" fill="{LCD_INK}" shape-rendering="crispEdges">'
            f'{reel(0, 0)}{reel(57, 40)}</svg>')


def vu_ladder():
    marks = ["-25", "-20", "-15", "-10", "-7", "-5", "-3", "-1", "0", "+1", "+3", "+5"]
    segs = []
    for i, m in enumerate(marks):
        lit = i <= 6
        col = "#59c25a" if i < 6 else ("#f2b230" if i == 6 else "#ff4a2e")
        bg = f"background: {col}; box-shadow: 0 0 6px {col}" if lit else "background: #3a3532"
        segs.append(f'<div style="display: flex; flex-direction: column; align-items: center; gap: 6px; width: 30px">'
                    f'<span aria-hidden="true" style="width: 26px; height: 10px; border-radius: 1px; {bg}"></span>'
                    f'<span style="font-size: 11px; color: {DIM}">{m}</span></div>')
    return f'<div role="img" aria-label="Output level about minus 3 VU" style="display: flex; gap: 4px">{"".join(segs)}</div>'


def vfader(label, pct, num, minus_aria, plus_aria):
    track_h = 150
    y = int(track_h * (1 - pct / 100)) - 14
    ticks = "".join(f'<div aria-hidden="true" style="position: absolute; left: {0 if i % 5 == 0 else 6}px; width: {16 if i % 5 == 0 else 10}px; top: {int(track_h * i / 10)}px; border-top: 1px solid {PRINT}"></div>' for i in range(11))
    nums = "".join(f'<span style="position: absolute; left: 0; top: {int(track_h * i / 10) - 7}px; font-size: 11px; color: {DIM}">{10 - i}</span>' for i in (0, 5, 10))
    return (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 10px; width: 176px">'
            f'<div style="display: flex; align-items: center; gap: 8px; align-self: stretch"><span style="font-size: 12px; font-weight: 600; letter-spacing: .14em">{num} {label}</span><span aria-hidden="true" style="flex: 1; border-top: 1px solid {PRINT}"></span></div>'
            f'<div style="display: flex; gap: 18px; align-items: center">'
            f'<div style="position: relative; width: 40px; height: {track_h}px">{nums}<div style="position: absolute; left: 18px; top: 0; width: 22px; height: {track_h}px">{ticks}</div></div>'
            f'<div role="slider" aria-label="{label.title()}" aria-valuenow="{pct}" aria-valuemin="0" aria-valuemax="100" tabindex="0" style="position: relative; width: 28px; height: {track_h}px">'
            f'<div aria-hidden="true" style="position: absolute; left: 12px; top: 0; bottom: 0; width: 4px; background: #121110; border-radius: 2px"></div>'
            f'<div aria-hidden="true" style="position: absolute; left: 0; top: {y}px; width: 28px; height: 28px; background: linear-gradient(180deg, #ddd7c9, #a8a194); border-radius: 2px; box-shadow: inset 0 -2px 0 #7d776c, inset 0 13px 0 -12px #6f6a60, 0 2px 4px rgba(0,0,0,.55)"></div></div>'
            f'{seg(f"{pct}%", 64, 20)}</div>'
            f'<div style="display: flex; gap: 12px">{cap("&minus;1", "", "dark", "", w=58, h=34, aria=minus_aria)}{cap("+1", "", "dark", "", w=58, h=34, aria=plus_aria)}</div></div>')


def rack_ear():
    holes = "".join('<span style="width: 12px; height: 22px; border-radius: 6px; background: #121110; box-shadow: inset 0 1px 2px #000"></span>' for _ in range(2))
    return (f'<div aria-hidden="true" style="width: 40px; align-self: stretch; background: linear-gradient(90deg, #4a4642, #3a3734); display: flex; '
            f'flex-direction: column; justify-content: space-between; align-items: center; padding: 30px 0; box-sizing: border-box">{holes}</div>')


def blank_unit(h):
    screws = '<span style="width: 10px; height: 10px; border-radius: 50%; background: #55504b; box-shadow: inset 0 -1px 1px #222"></span>'
    return (f'<div aria-hidden="true" style="height: {h}px; display: flex; background: #232120; border-top: 1px solid #383431; border-bottom: 1px solid #0d0c0c">'
            f'<div style="width: 40px; background: #34312e; display: flex; align-items: center; justify-content: center">{screws}</div><div style="flex: 1; display: flex; align-items: center; padding: 0 40px; gap: 18px">'
            + "".join(f'<span style="width: 60px; height: 8px; border-radius: 1px; background: #2f2c2a"></span>' for _ in range(3))
            + f'</div><div style="width: 40px; background: #34312e; display: flex; align-items: center; justify-content: center">{screws}</div></div>')


def spool():
    screen = lcd_frame(
        f'<div style="display: flex; align-items: center; justify-content: space-between; padding: 8px 12px; font-size: 22px">'
        f'<div style="white-space: pre; line-height: 1.2"><div>DELAY 500ms  1/4</div><div>TAP 120BPM  04/04</div></div>{lcd_reels()}</div>',
        "Delay 500 ms, quarter note / Tap 120 BPM, bar 04 of 04", 332, 76)

    top = (f'<div style="display: flex; align-items: flex-end; gap: 40px">'
           f'<div style="display: flex; flex-direction: column; gap: 14px; width: 150px">{nameplate("SPOOL", 24, ".16em")}'
           f'<span style="font-size: 12px; font-weight: 600; letter-spacing: .14em; color: {DIM}">TAPE ECHO</span></div>'
           f'{screen}'
           f'{group("OUTPUT &nbsp;VU", vu_ladder())}</div>')

    bars = "".join(f'<span aria-hidden="true" style="width: 14px; height: 5px; border-radius: 1px; background: {"#f2b230" if i == 3 else "#47403c"}; {"box-shadow: 0 0 6px #f2b230" if i == 3 else ""}"></span>' for i in range(4))
    bar_lamps = (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 5px; width: 76px"><span style="height: 15px; font-size: 12px; font-weight: 600; letter-spacing: .07em">BAR 4/4</span>'
                 f'<div role="img" aria-label="Bar 4 of 4" style="height: 40px; display: flex; gap: 5px; align-items: center">{bars}</div><span style="height: 14px"></span></div>')

    left = (f'<div style="display: flex; flex-direction: column; gap: 24px">'
            f'<div style="display: flex; gap: 40px; align-items: flex-end">'
            + group("TEMPO", cap("TAP", "01", "cream", "T", lamp=True, lamp_color="#f2b230", aria="Tap tempo"))
            + group("DELAY &nbsp;NOTE VALUE", cap("1/8", "02", "teal", "1", lamp=False, aria="Eighth note", pressed=False)
                    + cap("1/8 DOT", "03", "teal", "2", lamp=False, aria="Dotted eighth", pressed=False)
                    + cap("1/4", "04", "teal", "3", lamp=True, aria="Quarter note", pressed=True))
            + group("INPUT", cap("KEYS", "05", "cream", "G", lamp=True, aria="Keys input", pressed=True)
                    + cap("GUITAR", "06", "cream", "G", lamp=False, aria="Guitar input", pressed=False))
            + '</div><div style="display: flex; gap: 40px; align-items: flex-end">'
            + group("TRANSPORT", cap("STOP", "07", "maroon", "SPACE", lamp=True, glyph="&#9632;", aria="Stop")
                    + cap("ECHO ON", "08", "maroon", "B", lamp=True, aria="Bypass echo", pressed=True) + bar_lamps)
            + group("UTILITY", cap("EXPORT WAV", "09", "dark", "", aria="Export WAV"))
            + '</div></div>')

    controls = (f'<div style="display: flex; justify-content: space-between; align-items: flex-end">{left}'
                f'<div style="display: flex; gap: 32px">{vfader("REPEATS", 44, "10", "Fewer repeats", "More repeats")}{vfader("MIX", 64, "11", "Less mix", "More mix")}</div></div>')

    face = (f'<div style="flex: 1; padding: 24px 32px; display: flex; flex-direction: column; gap: 22px; background: {PANEL}; '
            f'box-shadow: inset 0 1px 0 rgba(255,255,255,.07), inset 0 -1px 0 rgba(0,0,0,.4)">{top}<div aria-hidden="true" style="border-top: 1px solid {PRINT}"></div>{controls}</div>')

    unit = (f'<div style="display: flex; height: 470px">{rack_ear()}{face}{rack_ear()}</div>')
    body = (f'<div style="display: flex; flex-direction: column; gap: 6px; margin-top: 0">{blank_unit(119)}{unit}{blank_unit(119)}</div>')
    write("yamaha-spool.dc.html", page("Spool, after Yamaha", wrap(body, bg="#121110", pad="0"), HELMET))


# ---------------------------------------------------------------- Calltime

def calltime():
    s = 2.25  # screen pixels per LCD pixel: a 240x64 graphic module
    W, H = int(240 * s), int(64 * s)
    vals = wave(96, seed=11)
    bars = []
    for i, v in enumerate(vals):
        sec = i // 24
        h = max(2, int(v * 22))
        x = 10 + i * 5.3
        inv = sec == 1
        bars.append(f'<rect x="{x:.1f}" y="{13 - h / 2:.1f}" width="3" height="{h}" fill="{"#c4d379" if inv else LCD_INK}"/>')
    playhead = 10 + 24 * 5.3 + 10 * 5.3
    wavesvg = (f'<svg aria-hidden="true" width="{W - 20}" height="26" viewBox="0 0 {W - 20} 26" shape-rendering="crispEdges">'
               f'<rect x="{10 + 24 * 5.3 - 2:.1f}" y="0" width="{24 * 5.3:.1f}" height="26" fill="{LCD_INK}"/>'
               + "".join(bars)
               + "".join(f'<rect x="{10 + k * 24 * 5.3 - 2:.1f}" y="0" width="1.5" height="26" fill="{LCD_INK}"/>' for k in (2, 3))
               + f'<rect x="{playhead:.1f}" y="0" width="2" height="26" fill="#c4d379"/></svg>')
    names = "".join(f'<span style="width: {24 * 5.3:.0f}px; {"background: " + LCD_INK + "; color: #c4d379;" if k == 1 else ""} padding-left: 4px; box-sizing: border-box">{n}</span>'
                    for k, n in enumerate(["01 VERSE", "02 CHORUS", "03 BRIDGE", "04 OUTRO"]))
    screen_inner = (
        f'<div style="position: absolute; inset: 0; padding: 7px 10px; display: flex; flex-direction: column; justify-content: space-between">'
        f'<div style="display: flex; justify-content: space-between; font-size: 14px; border-bottom: 2px solid {LCD_INK}; padding-bottom: 2px"><span>SONG:LOW TIDE</span><span>&#9833;=120 4/4 Dm</span></div>'
        f'<div style="display: flex; align-items: flex-end; justify-content: space-between">'
        f'<div style="display: flex; flex-direction: column; gap: 2px"><span style="font-size: 12px">NOW PLAYING</span><span style="font-size: 34px; line-height: 1">CHORUS</span></div>'
        f'<div style="font-size: 13px; text-align: right; line-height: 1.25"><div>NEXT BRIDGE</div><div style="background: {LCD_INK}; color: #c4d379; padding: 0 3px">IN 3 BEATS</div></div></div>'
        f'<div style="display: flex; font-size: 11px; margin-left: 8px">{names}</div>'
        f'<div style="margin-top: -2px">{wavesvg}</div></div>')
    screen = lcd_frame(screen_inner, "Song Low Tide, 120 BPM, 4/4, D minor. Bar 2 beat 2, Chorus. Next Bridge in 3 beats.", W, H)

    left_col = (f'<div style="display: flex; flex-direction: column; gap: 18px">'
                + group("UTILITY", cap("UNDO", "41", "dark", "Z") + cap("EXPORT WAV", "42", "dark", ""))
                + group("GUIDE", cap("CLICK", "33", "dark", "M", lamp=False, aria="Click track", pressed=False)
                        + cap("COUNT-IN", "34", "dark", "C", lamp=False, aria="Count in", pressed=False))
                + '</div>')
    right_col = (f'<div style="display: flex; flex-direction: column; gap: 18px">'
                 + group("TRANSPORT", cap("STOP", "31", "maroon", "SPACE", lamp=True, glyph="&#9632;", aria="Stop")
                         + cap("FULL SONG", "32", "maroon", "0", lamp=True, aria="Play arrangement", pressed=True))
                 + group("BAR . BEAT", f'<div style="width: 166px; display: flex; justify-content: flex-end">{seg("02.2", 166, 30)}</div>')
                 + '</div>')
    top = f'<div style="display: flex; justify-content: space-between; align-items: flex-start">{left_col}{screen}{right_col}</div>'

    # Arranger-style section keys: wide caps, green lamp = playing, amber = next.
    sec_caps = ""
    for i, n in enumerate(["VERSE", "CHORUS", "BRIDGE", "OUTRO"]):
        lamp = True if i in (1, 2) else False
        colr = "#59c25a" if i == 1 else "#f2b230"
        sec_caps += cap(n, f"0{i + 1}", "cream", f"{i + 1}", w=128, h=64, lamp=lamp, lamp_color=colr,
                        aria=f"Loop {n.title()}", pressed=(i == 1))
    sections = group("SECTION &nbsp;LOOP 1 BAR", sec_caps, gap=16)

    parts = ""
    for i, (n, k) in enumerate([("DRUMS", "D"), ("BASS", "B"), ("KEYS OFF", "K"), ("GUITAR", "")]):
        parts += cap(n, f"2{i + 1}", "teal" if i != 2 else "maroon", k, w=96, h=64, lamp=(i != 2),
                     lamp_color="#59c25a", aria=f"Mute {n.split()[0].title()}", pressed=(i == 2))
    partgrp = group("PARTS", parts, gap=16)

    lamp_key = (f'<div style="display: flex; gap: 18px; font-size: 11px; color: {DIM}; letter-spacing: .08em">'
                f'<span style="display: inline-flex; align-items: center; gap: 6px"><span aria-hidden="true" style="width: 12px; height: 5px; background: #59c25a"></span>PLAY</span>'
                f'<span style="display: inline-flex; align-items: center; gap: 6px"><span aria-hidden="true" style="width: 12px; height: 5px; background: #f2b230"></span>NEXT</span></div>')

    mid = (f'<div style="display: flex; justify-content: space-between; align-items: flex-end">'
           f'<div style="display: flex; flex-direction: column; gap: 10px">{sections}{lamp_key}</div>'
           f'<div style="display: flex; flex-direction: column; gap: 10px">{partgrp}<div style="height: 14px"></div></div></div>')

    speaker = ('<div aria-hidden="true" style="width: 380px; align-self: stretch; border-radius: 3px; background-color: #24221f; '
               'background-image: radial-gradient(circle, #121110 2.6px, transparent 3.2px); background-size: 13px 13px; background-position: 6px 6px; '
               'box-shadow: inset 0 1px 3px rgba(0,0,0,.6)"></div>')
    plate = (f'<div style="display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px">{nameplate("Calltime", 26)}'
             f'<span style="font-size: 12px; font-weight: 600; letter-spacing: .14em; color: {DIM}">BACKING TRACK</span></div>')
    bottom = f'<div style="flex: 1; display: flex; justify-content: space-between">{speaker}{plate}{speaker}</div>'

    body = f'<div style="height: 100%; display: flex; flex-direction: column; gap: 26px">{top}<div aria-hidden="true" style="border-top: 1px solid {PRINT}"></div>{mid}{bottom}</div>'
    write("yamaha-calltime.dc.html", page("Calltime, after Yamaha", wrap(body, pad="30px 32px 28px"), HELMET))


if __name__ == "__main__":
    voicing()
    spool()
    calltime()

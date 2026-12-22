"""After Moog's design language, drawn as a panel rather than a page.

Walnut cheeks, black panel, knurled knobs on a drilled pitch, rocker switches,
jewel lamps, cream meters. Readouts are positional: pointers, lamps, needles,
roller counters. The name is a small nameplate on a brushed strip. Legends are
printed beside controls; shortcuts print as small secondary legends below.
"""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, wave, PROGRESSION, HELD, SECTIONS, PARTS
from moog_parts import (INK, DIM, AMBER, CSS, lamp, header, knob, rocker, classify,
                        frame, reel, vu)

CSS = CSS + """
.alu{background-color:#bdb8ae;background-image:repeating-linear-gradient(0deg,rgba(255,255,255,.18) 0 1px,transparent 1px 3px),linear-gradient(180deg,#d4cfc5,#a9a397)}
.push{width:44px;height:44px;border:0;border-radius:5px;background:linear-gradient(180deg,#2a2a2a,#0e0e0e);box-shadow:0 0 0 2px #050505,0 0 0 3px #4a463f,inset 0 1px 0 #444;color:#efe9dc;font:700 18px/1 'Archivo',sans-serif;display:flex;align-items:center;justify-content:center;padding:0}
.lbl{font:700 12px/1.15 'Archivo',sans-serif;letter-spacing:.14em;color:#efe9dc;text-align:center;white-space:nowrap}
.sc{font:600 11px/1 'Archivo Narrow',sans-serif;letter-spacing:.08em;color:#b3a993;border:1px solid #5a554b;border-radius:2px;padding:2px 4px;white-space:nowrap}
.win{background:#e9e0cb;box-shadow:inset 0 2px 4px rgba(0,0,0,.45),0 0 0 2px #050505,0 0 0 3px #4a463f;border-radius:3px;color:#141210;display:flex;align-items:center;justify-content:center}
"""


def sc(k):
    """Secondary legend: the keyboard shortcut printed under a control."""
    return f'<span class="sc">{k}</span>'


def push(glyph, label=None, key=None, aria=None, lamp_on=None, lamp_color=AMBER, size=44):
    """Square black push button with its legend printed above and shortcut below."""
    al = f' aria-label="{aria}"' if aria else ""
    pr = f' aria-pressed="{"true" if lamp_on else "false"}"' if lamp_on is not None else ""
    out = '<div style="display: flex; flex-direction: column; align-items: center; gap: 7px">'
    if label is not None:
        out += f'<div class="lbl">{label}</div>'
    if lamp_on is not None:
        out += lamp(lamp_on, lamp_color, 12)
    style = f' style="width: {size}px; height: {size}px"' if size != 44 else ""
    out += f'<button class="push"{al}{pr}{style}>{glyph}</button>'
    if key:
        out += sc(key)
    return out + "</div>"


def window(text, w, h=34, size=16):
    return f'<div class="win" style="width: {w}px; height: {h}px; font: 700 {size}px/1 \'Archivo\', sans-serif; letter-spacing: .04em">{text}</div>'


def col(inner, w, gap=14, align="center"):
    return f'<div style="width: {w}px; display: flex; flex-direction: column; align-items: {align}; gap: {gap}px">{inner}</div>'


def row(inner, gap=16, align="flex-start", justify="center"):
    return f'<div style="display: flex; gap: {gap}px; align-items: {align}; justify-content: {justify}">{inner}</div>'


def vline():
    return '<div aria-hidden="true" style="width: 1px; align-self: stretch; background: #3a372f"></div>'


def strip(name, func, right=""):
    """Brushed nameplate strip along the panel edge. Name at about twice legend size."""
    return (f'<div class="alu" style="height: 40px; padding: 0 28px; display: flex; align-items: center; gap: 14px; box-shadow: inset 0 1px 0 #eee, inset 0 -1px 0 #6d685f">'
            f'<span style="font: 800 22px/1 \'Archivo\', sans-serif; letter-spacing: .01em; color: #17140f">{name}</span>'
            f'<span style="font: 700 11px/1 \'Archivo\', sans-serif; letter-spacing: .22em; color: #2c2720">{func}</span>'
            f'<span style="flex: 1"></span>{right}</div>')


SQUARE = '<svg aria-hidden="true" width="12" height="12"><rect width="12" height="12" fill="#efe9dc"/></svg>'


def bar_lamps(lit, total=4, which="upto"):
    return "".join(lamp(i < lit if which == "upto" else i == lit - 1, AMBER, 12) for i in range(total))


# ---------------------------------------------------------------- Voicing
def voicing():
    # CLOCK: tempo knob, bar lamps, transport
    clock = col(
        header("CLOCK")
        + knob(124, 0.5, "TEMPO", ["60", "", "", "", "", "120", "", "", "", "", "190"], cap=0.58)
        + row(push("−", None, None, "Tempo down", size=40) + push("+", None, None, "Tempo up", size=40), 10)
        + f'<div class="lbl" style="margin-top: 6px">BAR</div>'
        + row(bar_lamps(1), 8, "center")
        + f'<div style="font: 600 12px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .1em; color: {DIM}">01 / 04</div>',
        130, 14)

    # PROGRESSION: four chord memories, cream scribble strips, lamp on the sounding one
    mem = ""
    for i, (name, roman, _) in enumerate(PROGRESSION):
        on = i == 0
        mem += (f'<div style="display: flex; align-items: center; gap: 10px; height: 70px">'
                f'{sc(str(i + 1))}'
                f'<button class="push" aria-pressed="{"true" if on else "false"}" aria-label="Chord {i + 1}, {name}"><span style="font: 700 12px/1 \'Archivo Narrow\', sans-serif; color: {DIM}">{roman}</span></button>'
                f'{lamp(on, AMBER, 12)}'
                f'<div class="win" style="width: 100px; height: 30px; justify-content: flex-start; padding-left: 10px; font: 700 14px/1 \'Archivo\', sans-serif">{name}</div></div>')
    prog = col(header("PROGRESSION") + f'<div style="display: flex; flex-direction: column; gap: 6px">{mem}</div>', 230, 14)

    # VOICES: one tuning knob per voice, pitch in a small window, lamp when sounding
    fr = [0.30, 0.52, 0.56, 0.74]
    voices = ""
    for i, (note, f) in enumerate(zip(HELD, fr)):
        voices += col(f'<div class="lbl">VOICE {i + 1}</div>' + lamp(True, AMBER, 12)
                      + knob(66, f, None, scale=[], cap=0.82, n=11)
                      + window(note, 56, 30, 15), 66, 14)
    chordwin = (f'<div style="display: flex; align-items: center; gap: 10px">'
                f'<div class="lbl" style="color: {DIM}">CHORD</div>'
                f'<div style="width: 196px; height: 28px; border-radius: 3px; background: #1d1206; box-shadow: inset 0 2px 4px rgba(0,0,0,.6),0 0 0 2px #050505,0 0 0 3px #4a463f; '
                f'display: flex; align-items: center; justify-content: space-between; padding: 0 10px; box-sizing: border-box; font: 700 14px/1 \'Archivo\', sans-serif; color: #f2b250; letter-spacing: .04em">'
                f'<span>Dbmaj7/F</span><span style="font-weight: 600; font-size: 12px">I · 1ST</span></div></div>')
    bank = col(header("VOICES") + chordwin + f'<div style="height: 8px"></div>' + row(voices, 14), 310, 16)

    # SHAPE: the main performance knob plus inversion steps and voice rockers
    shape = col(
        header("INVERSION")
        + knob(168, 1 / 3, None, ["ROOT", "1ST", "2ND", "3RD"], cap=0.6)
        + row(push("‹", None, "←", "Previous inversion") + push("R", None, "R", "Root position") + push("›", None, "→", "Next inversion"), 12),
        180, 18)
    voicing_sw = col(header("VOICING")
                     + rocker("SPREAD", True, AMBER) + sc("O")
                     + f'<div style="height: 10px"></div>' + rocker("ARPEGGIATE", True, "#efe7d6") + sc("A"), 100, 8)

    # KEY + SYSTEM utility corner
    key = col(
        header("KEY")
        + window("D♭ MAJ", 84, 34, 16)
        + row(push("−", None, "↓", "Transpose down", size=40) + push("+", None, "↑", "Transpose up", size=40), 10)
        + f'<div style="height: 10px"></div>' + header("SYSTEM")
        + row(push("↶", "UNDO", "Z", "Undo", size=36) + push("↗", "WAV", None, "Export WAV", size=36), 12),
        110, 12)

    transport = col(header("PLAY")
                    + push(SQUARE, None, "SPACE", "Stop", lamp_on=True, lamp_color="red", size=56), 76, 12)

    panel = (f'<div style="height: 422px; box-sizing: border-box; padding: 18px 20px 0; display: flex; justify-content: space-between">'
             f'{clock}{vline()}{prog}{vline()}{bank}{vline()}{shape}{voicing_sw}{vline()}{key}{transport}</div>')

    def marker(note, black):
        return (f'<span style="margin-bottom: 10px; font: 700 12px/1 \'Archivo\', sans-serif; color: #1a120a; '
                f'background: {"#f6d79c" if black else "transparent"}; padding: 2px 3px; border-radius: 2px">{note[:-1]}</span>')

    kcss = [("background: linear-gradient(180deg,#d9d2c3,#f4efe4 12%,#ebe4d4); border-radius: 0 0 4px 4px; box-shadow: inset 0 -5px 0 #cfc6b2", "kw"),
            ("background: linear-gradient(180deg,#b97a24,#f0b65a 14%,#e9a743); border-radius: 0 0 4px 4px; box-shadow: inset 0 -5px 0 #b5781f", "kwh"),
            ("background: linear-gradient(180deg,#0a0a0a,#262626 85%,#111); border-radius: 0 0 3px 3px; box-shadow: 0 3px 4px rgba(0,0,0,.6)", "kb"),
            ("background: linear-gradient(180deg,#4a2c08,#a8691c 85%,#6d420f); border-radius: 0 0 3px 3px", "kbh")]
    kb = keyboard(1160, 238, held=HELD, gap=2,
                  white_css=kcss[0][0], held_white_css=kcss[1][0], black_css=kcss[2][0], held_black_css=kcss[3][0],
                  marker=marker, label_c=lambda n: f'<span style="margin-bottom: 12px; font: 600 11px/1 \'Archivo Narrow\', sans-serif; color: #4a4232">{n}</span>',
                  aria="Keyboard C3 to C6, holding F4 C5 Db5 Ab5")
    kb = classify(kb, kcss)
    keys = f'<div style="height: 258px; box-sizing: border-box; padding: 4px 16px 0; background: #050505">{kb}</div>'
    kclasses = "".join(f".{c}{{{css}}}\n" for css, c in kcss)
    return page("Voicing — after Moog", frame(panel + strip("Voicing", "CHORD VOICES") + keys), CSS + kclasses)


# ---------------------------------------------------------------- Spool
def spool():
    tape = (f'<div style="width: 640px; height: 300px; box-sizing: border-box; border-radius: 6px; padding: 10px; background: #050505; box-shadow: inset 0 0 0 1px #3a372f">'
            f'<div style="position: relative; height: 100%; border-radius: 3px; background: linear-gradient(180deg,#1c1b19,#121110); display: flex; align-items: center; justify-content: space-around">'
            f'{reel(236, 18)}{reel(236, 64)}'
            f'<div aria-hidden="true" style="position: absolute; left: 50%; bottom: 14px; transform: translateX(-50%); display: flex; gap: 6px">'
            + "".join(f'<div style="width: 34px; height: 16px; border-radius: 2px; background: {c}"></div>' for c in ("#57524a", "#57524a", "#d8d1c2"))
            + '</div></div></div>')
    meter = col(vu(300, 300, 0.72) , 300, 10)
    upper = (f'<div style="display: flex; justify-content: space-between; align-items: flex-start">'
             f'{col(header("TAPE TRANSPORT") + tape, 640, 12)}{col(header("OUTPUT") + meter, 300, 12)}'
             f'{col(header("SYSTEM") + push("↗", "WAV", None, "Export WAV", size=40), 90, 12)}</div>')

    def arrow():
        return f'<div aria-hidden="true" style="align-self: center; margin-top: 30px; color: {DIM}; font: 600 18px/1 \'Archivo\', sans-serif">→</div>'

    inp = col(header("INPUT")
              + push("", "KEYS", None, "Keys input", lamp_on=True, size=40)
              + push("", "GUITAR", "G", "Guitar input", lamp_on=False, size=40), 110, 10)
    time = col(header("TIME")
               + row(knob(172, 1.0, None, ["1/8", "1/8·", "1/4"], cap=0.6)
                     + col(window("500 ms", 86, 30, 14)
                           + push("", "TAP", "T", "Tap tempo", lamp_on=True, size=40)
                           + f'<div style="font: 600 12px/1 \'Archivo Narrow\', sans-serif; color: {DIM}; letter-spacing: .08em">120 BPM</div>', 90, 8), 14),
               290, 12)
    rep = col(header("REPEATS")
              + knob(140, 0.44, None, cap=0.58)
              + row(push("−", None, "↓", "Fewer repeats", size=36) + push("+", None, "↑", "More repeats", size=36), 12), 150, 10)
    mix = col(header("MIX")
              + knob(140, 0.64, None, cap=0.58)
              + row(push("−", None, "←", "Less mix", size=36) + push("+", None, "→", "More mix", size=36), 12), 150, 10)
    foot = (f'<button aria-pressed="true" aria-label="Echo on" style="width: 78px; height: 78px; border: 0; border-radius: 50%; padding: 0; '
            f'background: radial-gradient(circle at 40% 35%, #f4f2ee, #a7a29a 55%, #5f5b54); box-shadow: 0 0 0 6px #1b1b1b, 0 0 0 7px #4a463f, 0 6px 10px rgba(0,0,0,.7)">'
            f'<span style="display: block; margin: auto; width: 44px; height: 44px; border-radius: 50%; background: radial-gradient(circle at 40% 35%, #ffffff, #b8b3aa 70%)"></span></button>')
    echo = col(header("ECHO")
               + row(lamp(True, "red", 16) + '<div class="lbl">ON</div>', 8, "center")
               + foot + sc("B"), 130, 12)
    trans = col(header("TRANSPORT")
                + push(SQUARE, "STOP", "SPACE", "Stop", size=48)
                + '<div class="lbl" style="margin-top: 4px">BAR</div>' + row(bar_lamps(4), 7, "center")
                + f'<div style="font: 600 12px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .1em; color: {DIM}">04 / 04</div>', 120, 9)
    lower = (f'<div style="display: flex; justify-content: space-between; align-items: flex-start">'
             f'{inp}{arrow()}{time}{arrow()}{rep}{arrow()}{mix}{arrow()}{echo}{vline()}{trans}</div>')
    panel = (f'<div style="height: 680px; box-sizing: border-box; padding: 20px 28px 30px; display: flex; flex-direction: column; justify-content: space-between">'
             f'{upper}{lower}</div>')
    return page("Spool — after Moog", frame(panel + strip("Spool", "TAPE ECHO")), CSS)


# ---------------------------------------------------------------- Calltime
def calltime():
    # Roller counter for bar.beat
    def drum(ch):
        return (f'<div style="width: 52px; height: 76px; border-radius: 3px; background: linear-gradient(180deg,#bfb6a1,#f2ead7 22%,#f2ead7 78%,#bfb6a1); '
                f'box-shadow: inset 0 0 0 1px #6b6352; display: flex; align-items: center; justify-content: center; font: 800 54px/1 \'Archivo\', sans-serif; color: #141210">{ch}</div>')
    counter = (f'<div role="img" aria-label="Bar 2, beat 2" style="display: flex; gap: 4px; align-items: center; padding: 8px; border-radius: 4px; background: #050505; box-shadow: inset 0 0 0 1px #3a372f">'
               f'{drum("0")}{drum("2")}<div style="width: 12px; display: flex; justify-content: center"><span style="width: 7px; height: 7px; border-radius: 50%; background: {INK}; margin-top: 50px"></span></div>{drum("2")}</div>')
    beats = row(f'<div class="lbl" style="color: {DIM}">BEAT</div>' + "".join(lamp(i == 1, AMBER, 12) for i in range(4)), 8, "center")
    count = col(header("BAR · BEAT") + counter + beats, 220, 14)

    # Section plates: illuminated push switches. Lit = now, amber ring = next.
    plates = ""
    for i, s in enumerate(SECTIONS):
        now, nxt = i == 1, i == 2
        bg = "linear-gradient(180deg,#ffd58a,#f0a43a)" if now else "linear-gradient(180deg,#2a2824,#171614)"
        ink = "#2a1704" if now else INK
        ring = "0 0 0 3px #e8a33a, 0 0 12px #e8a33a88" if nxt else "0 0 0 2px #050505, 0 0 0 3px #4a463f"
        glow = ", 0 0 18px #f0a43a77" if now else ""
        state = "NOW" if now else ("NEXT" if nxt else "")
        plates += (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 8px">'
                   f'<div style="height: 12px; font: 700 11px/1 \'Archivo\', sans-serif; letter-spacing: .18em; color: {AMBER}">{state}</div>'
                   f'<button aria-pressed="{"true" if now else "false"}" aria-label="Loop {s}" style="width: 124px; height: 84px; border: 0; border-radius: 4px; padding: 0; background: {bg}; box-shadow: {ring}{glow}; '
                   f'display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 4px; color: {ink}">'
                   f'<span style="font: 600 11px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .1em">0{i + 1}</span>'
                   f'<span style="font: 700 15px/1 \'Archivo\', sans-serif; letter-spacing: .14em">{s.upper()}</span></button>'
                   f'{sc(str(i + 1))}</div>')
    change = row(f'<div class="lbl" style="color: {DIM}">CHANGE IN</div>' + "".join(lamp(i < 3, AMBER, 12) for i in range(4))
                 + f'<div style="font: 600 12px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .1em; color: {DIM}">3 BEATS</div>', 8, "center")
    sections = col(header("SECTION") + row(plates, 14) + change, 560, 14)

    song = col(header("SONG")
               + f'<div style="display: flex; flex-direction: column; align-items: center; gap: 6px"><div class="lbl" style="color: {DIM}">BACKING TRACK</div>'
               + f'<div style="width: 200px; height: 30px; background: #efe6cf; border-radius: 2px; transform: rotate(-1deg); box-shadow: 0 1px 2px rgba(0,0,0,.6); display: flex; align-items: center; justify-content: center; font: 700 15px/1 \'Archivo\', sans-serif; letter-spacing: .12em; color: #1d1a14">LOW TIDE</div></div>'
               + row("".join(col(f'<div class="lbl" style="color: {DIM}">{l}</div>' + window(v, 58, 30, 15), 60, 6)
                             for l, v in (("TEMPO", "120"), ("METER", "4/4"), ("KEY", "Dm"))), 10),
               240, 14)
    upper = (f'<div style="display: flex; justify-content: space-between; align-items: flex-start">'
             f'{count}{vline()}{sections}{vline()}{song}</div>')

    # Position: a lamp chain across the song, 16 per section; passed dim, current bright.
    chain = ""
    pos = 16 + 6  # chorus, beat 2 of bar 2
    for si, s in enumerate(SECTIONS):
        lamps = ""
        for j in range(16):
            k = si * 16 + j
            if k < pos:
                c = "background: #8a5a1c"
            elif k == pos:
                c = "background: radial-gradient(circle at 35% 35%, #fff1c9, #e8a33a 50%, #7a420c); box-shadow: 0 0 8px #e8a33a"
            else:
                c = "background: #2b241c"
            lamps += f'<span style="width: 11px; height: 11px; border-radius: 50%; border: 1.5px solid #6d675c; {c}"></span>'
        loop = si == 1
        chain += (f'<div style="flex: 1; display: flex; flex-direction: column; gap: 8px; padding: 10px 12px; '
                  f'border-top: 2px solid {AMBER if loop else "#3a372f"}">'
                  f'<div aria-hidden="true" style="display: flex; justify-content: space-between">{lamps}</div>'
                  f'<div aria-hidden="true" style="display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); border-left: 1px solid #5a554b">'
                  + "".join(f'<span style="border-right: 1px solid #5a554b; padding: 3px 0 0 5px; font: 600 11px/1 \'Archivo Narrow\', sans-serif; color: {DIM}">{b + 1}</span>' for b in range(4))
                  + '</div>'
                  f'<div style="display: flex; justify-content: space-between; font: 600 11px/1 \'Archivo Narrow\', sans-serif; letter-spacing: .1em; color: {DIM}">'
                  f'<span>0{si + 1} {s.upper()}</span><span>{"LOOP · REPEATING" if loop else "4 BARS"}</span></div></div>')
    position = col(header("POSITION")
                   + f'<div role="img" aria-label="Song position: chorus, bar 2 beat 2, looping" style="align-self: stretch; display: flex; gap: 14px">{chain}</div>',
                   1136, 10)

    parts = "".join(rocker(p.upper(), p != "Keys", "#efe7d6") for p in PARTS)
    partsec = col(header("PARTS") + f'<div style="height: 6px"></div><div style="zoom: 1.3">' + row(parts, 22) + '</div>', 320, 14)
    perf = col(header("PERFORMANCE")
               + '<div style="zoom: 1.15">' + row(col(push(SQUARE, "STOP", "SPACE", "Play or stop", lamp_on=True, lamp_color="red", size=60), 80, 0)
                     + col(rocker("FULL ARR.", True, AMBER) + sc("0"), 70, 8)
                     + col(rocker("CLICK", False, "#7ea6cf") + sc("M"), 70, 8)
                     + col(rocker("COUNT-IN", False, "#7ea6cf") + sc("C"), 80, 8), 26) + '</div>',
               460, 14)
    system = col(header("SYSTEM") + row(push("↶", "UNDO", "Z", "Undo", size=40) + push("↗", "WAV", None, "Export WAV", size=40), 16), 140, 14)
    lower = (f'<div style="display: flex; justify-content: space-between; align-items: flex-start">'
             f'{partsec}{vline()}{perf}{vline()}{system}</div>')

    panel = (f'<div style="height: 680px; box-sizing: border-box; padding: 18px 28px 30px; display: flex; flex-direction: column; justify-content: space-between">'
             f'{upper}{position}{lower}</div>')
    return page("Calltime — after Moog", frame(panel + strip("Calltime", "BACKING TRACK PLAYER")), CSS)


if __name__ == "__main__":
    write("moog-voicing.dc.html", voicing())
    write("moog-spool.dc.html", spool())
    write("moog-calltime.dc.html", calltime())

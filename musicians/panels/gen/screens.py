"""Displays: the one place a value is read. Emissive kinds glow; printed kinds never do."""
import math

from studio import N, _ang, _arc, _pt, esc, lift, mix, noise, rgba

SPEC = {
    "spool": dict(head=("delay", "tap 120"), big="500", unit="ms", meta="1/4 · rep 44 · mix 64", graphic="taps"),
    "voicing": dict(head=("I · inv 1", "Db major"), big="Dbmaj7/F", unit="", meta="F4  C5  Db5  Ab5", graphic="prog"),
    "calltime": dict(head=("low tide", "120 bpm"), big="CHORUS", unit="", meta="bar 02.2 · bridge in 3", graphic="song", num="02.2"),
}

KINDS = {
    "lcd": dict(bg=("#c3cf73", "#a5b553"), fg="#1d2510", dim="rgba(29,37,16,.42)", font="'DotGothic16', monospace", glow=False, light=True),
    "oled": dict(bg=("#0b0b0b", "#030303"), fg="#f2f2ee", dim="#6b6b68", font="'IBM Plex Mono', monospace", glow=False),
    "vfd": dict(bg=("#071612", "#020807"), fg="#74f3d6", dim="#24594d", font="'Share Tech Mono', monospace", glow=True),
    "crt": dict(bg=("#0b2416", "#030c07"), fg="#86ffab", dim="#2f7a4c", font="'VT323', monospace", glow=True, scale=1.3),
    "led": dict(bg=("#1c0604", "#0b0202"), fg="#ff4326", dim="#5a160d", font="'Share Tech Mono', monospace", glow=True),
    "nixie": dict(bg=("#171311", "#070605"), fg="#ff8f3c", dim="#4d2a16", font="'Share Tech Mono', monospace", glow=True),
    "paper": dict(bg=("#f4ebd3", "#e6d8b6"), fg="#2a2018", dim="#8a7659", font="'IBM Plex Mono', monospace", glow=False, light=True),
    "ink": dict(bg=None, fg="#eef4fb", dim="rgba(238,244,251,.55)", font="'IBM Plex Mono', monospace", glow=False),
    "flap": dict(bg=("#121314", "#0b0c0d"), fg="#f4f3ef", dim="#7d7d7a", font="'Oswald', sans-serif", glow=False),
}


def style(b, kind=None):
    d = b.d
    sc = d.get("screen", {})
    k = kind or sc.get("kind", "oled")
    st = dict(KINDS[k])
    st.update(sc)
    st["kind"] = k
    st.setdefault("hot", st["fg"])
    if d.get("flat"):
        st["glow"] = False
    return st


def glow(st, k=1.0):
    if not st.get("glow"):
        return ""
    return f"text-shadow:0 0 {3 * k:.1f}px {rgba(st['fg'], .55)}, 0 0 1px {rgba(st['fg'], .8)};"


def bezel(b, x, y, w, h, st):
    """A recessed window. The glass catches one small reflection."""
    d = b.d
    r = st.get("radius", b.z(3, 2))
    if st["kind"] == "ink":
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; box-sizing:border-box; '
              f'border:1px solid {st["fg"]}; outline:1px solid {rgba(st["fg"], .35)}; outline-offset:2px"></div>')
        return
    top, bottom = st["bg"]
    if d.get("flat"):
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; box-sizing:border-box; '
              f'border-radius:3px; background:{bottom}; border:1px solid {d["line"]}"></div>')
        return
    tex = ""
    if st["kind"] in ("lcd", "paper"):
        tex = f"{noise('0.9', 0.05)}, "
    if st["kind"] == "crt":
        tex = "repeating-linear-gradient(0deg, rgba(0,0,0,.22) 0 1px, transparent 1px 3px), "
    back = f"radial-gradient(ellipse at 50% 45%, {lift(top, .06 if st.get('light') else .04)}, {top} 55%, {bottom})"
    frame = st.get("frame", d.get("bezel", "#0d0d0d"))
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{x - 2:.1f}px; top:{y - 2:.1f}px; width:{w + 4:.1f}px; height:{h + 4:.1f}px; '
          f'border-radius:{r + 1.5}px; background:{frame}; box-shadow:0 1px 0 {rgba("#ffffff", d.get("bezel_hi", .14))}, inset 0 1px 2px rgba(0,0,0,.7)"></div>'
          f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; border-radius:{r}px; '
          f'background:{tex}{back}; box-shadow:inset 0 2px 5px rgba(0,0,0,{.35 if st.get("light") else .8})"></div>')


def sheen(b, x, y, w, h, st):
    if st["kind"] in ("ink", "paper") or b.d.get("flat"):
        return
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h * .42:.1f}px; '
          f'border-radius:{st.get("radius", 3)}px {st.get("radius", 3)}px 0 0; background:linear-gradient(180deg, rgba(255,255,255,.07), rgba(255,255,255,0)); pointer-events:none"></div>')


def t(b, st, x, y, s, size, color=None, anchor="start", weight=500, case="none", font=None, ls="0.02em"):
    b.text(x, y, s, size, color or st["fg"], weight, anchor, font=font or st["font"], ls=ls, case=case, extra=glow(st, size / 9))


def tw(s, size, k=0.6):
    return len(s) * size * k


# ------------------------------------------------------------------ digits

SEG = {"0": "abcdef", "1": "bc", "2": "abged", "3": "abgcd", "4": "fgbc", "5": "afgcd", "6": "afgedc",
       "7": "abc", "8": "abcdefg", "9": "abcfgd", "-": "g", " ": ""}


def seg7(b, x, y, text, hgt, st):
    """Seven-segment digits with unlit segments visible behind the glass."""
    dw = hgt * .52
    sw = max(2, hgt * .13)
    on, off = st["fg"], st["dim"]
    out = [f'<svg aria-hidden="true" width="{len(text) * (dw + hgt * .2) + 4:.1f}" height="{hgt + 2:.1f}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; overflow:visible">']
    cx = 0
    for ch in text:
        if ch == ".":
            out.append(f'<circle cx="{cx - hgt * .02:.1f}" cy="{hgt - sw / 2:.1f}" r="{sw * .72:.1f}" fill="{on}" style="filter: drop-shadow(0 0 2px {rgba(on, .6)})"/>')
            cx += hgt * .2
            continue
        lit = SEG.get(ch, "")
        segs = {
            "a": (cx + sw * .6, 0, dw - sw * 1.2, sw, 0), "d": (cx + sw * .6, hgt - sw, dw - sw * 1.2, sw, 0),
            "g": (cx + sw * .6, hgt / 2 - sw / 2, dw - sw * 1.2, sw, 0),
            "f": (cx, sw * .6, sw, hgt / 2 - sw * .9, 1), "b": (cx + dw - sw, sw * .6, sw, hgt / 2 - sw * .9, 1),
            "e": (cx, hgt / 2 + sw * .3, sw, hgt / 2 - sw * .9, 1), "c": (cx + dw - sw, hgt / 2 + sw * .3, sw, hgt / 2 - sw * .9, 1),
        }
        for name, (sx, sy, sw_, sh_, _) in segs.items():
            col = on if name in lit else off
            filt = f' style="filter: drop-shadow(0 0 2px {rgba(on, .6)})"' if name in lit and st.get("glow") else ""
            out.append(f'<rect x="{sx:.1f}" y="{sy:.1f}" width="{sw_:.1f}" height="{sh_:.1f}" rx="{sw / 2:.1f}" fill="{col}" transform="skewX(-6)"{filt}/>')
        cx += dw + hgt * .2
    out.append("</svg>")
    b.add("".join(out))
    return cx


def seg_w(text, hgt):
    return sum(hgt * .2 if c == "." else hgt * .72 for c in text)


def nixies(b, x, y, digits, hgt, st):
    """One tube per digit: mesh, a dim stack of numerals, the lit one in front."""
    tw_ = hgt * .62
    dots = [i - 1 - digits[:i].count(".") for i, c in enumerate(digits) if c == "."]
    digits = digits.replace(".", "")
    out = []
    for i in dots:
        dx = x + i * (tw_ + 3) + tw_ - 3
        out.append(f'<span aria-hidden="true" style="position:absolute; left:{dx:.1f}px; top:{y + hgt + 1:.1f}px; width:3px; height:3px; border-radius:50%; '
                   f'background:#ffc68e; box-shadow:0 0 3px {st["fg"]}, 0 0 6px {rgba(st["fg"], .7)}; z-index:1"></span>')
    for i, ch in enumerate(digits):
        tx = x + i * (tw_ + 3)
        out.append(f'<div aria-hidden="true" style="position:absolute; left:{tx:.1f}px; top:{y:.1f}px; width:{tw_:.1f}px; height:{hgt + 6:.1f}px; border-radius:{tw_ / 2:.1f}px {tw_ / 2:.1f}px 3px 3px; '
                   f'background:repeating-linear-gradient(60deg, rgba(255,160,90,.05) 0 1px, transparent 1px 3px), repeating-linear-gradient(-60deg, rgba(255,160,90,.05) 0 1px, transparent 1px 3px), '
                   f'radial-gradient(ellipse at 50% 55%, #2a1a12, #0d0806); box-shadow:inset 0 0 0 1px rgba(255,200,150,.12), inset 0 2px 4px rgba(0,0,0,.8)"></div>')
    b.add("".join(out))
    for i, ch in enumerate(digits):
        tx = x + i * (tw_ + 3) + tw_ / 2
        b.text(tx, y + 3, "8", hgt, rgba(st["fg"], .10), 500, font="'Oswald', sans-serif", ls="0", case="none", attrs='aria-hidden="true" data-segment-mask')
        b.text(tx, y + 3, ch, hgt, "#ffc68e", 500, font="'Oswald', sans-serif", ls="0", case="none",
               extra=f"text-shadow:0 0 3px {st['fg']}, 0 0 8px {rgba(st['fg'], .8)}, 0 0 14px {rgba(st['fg'], .45)}; line-height:1")
    return len(digits) * (tw_ + 3)


def flaps(b, x, y, text, size, st, n=None):
    n = n or len(text)
    cw, ch = size * .66, size * 1.32
    for i in range(n):
        c = text[i] if i < len(text) else " "
        cx = x + i * (cw + 1.5)
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{cx:.1f}px; top:{y:.1f}px; width:{cw:.1f}px; height:{ch:.1f}px; border-radius:1.5px; '
              f'background:linear-gradient(180deg, #2b2c2f, #232427 49%, #0a0a0b 49%, #0a0a0b 52%, #1e1f22 52%, #18191b); box-shadow:0 1px 0 rgba(255,255,255,.06), 0 1px 2px rgba(0,0,0,.6)"></div>')
        if c.strip():
            b.text(cx + cw / 2, y + (ch - size) / 2 + .5, c, size, st["fg"], 500, font="'Oswald', sans-serif", ls="0", case="none")
    return n * (cw + 1.5)


# ------------------------------------------------------------------ graphics

def g_taps(b, x, y, w, h, st, labels=True):
    hot = st["hot"]
    base = y + h - (11 if labels and h > 34 else 1)
    gh = base - y - 2
    step = w / 5.4
    out = [f'<svg aria-hidden="true" width="{w:.1f}" height="{h:.1f}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; overflow:visible">']
    rel = base - y
    out.append(f'<line x1="0" y1="{rel:.1f}" x2="{w:.1f}" y2="{rel:.1f}" stroke="{st["dim"]}" stroke-width="1"/>')
    pts = []
    for i in range(6):
        lv = .44 ** i if i else 1
        bx = 3 + i * step
        bh = gh * lv
        col = st["fg"] if i == 0 else hot
        flt = f' style="filter: drop-shadow(0 0 2px {rgba(hot, .55)})"' if st.get("glow") else ""
        out.append(f'<rect x="{bx - 1.5:.1f}" y="{rel - bh:.1f}" width="3" height="{bh:.1f}" fill="{col}"{flt}/>')
        pts.append(f"{bx:.1f},{rel - bh:.1f}")
    out.append(f'<polyline points="{" ".join(pts)}" fill="none" stroke="{st["dim"]}" stroke-width="1" stroke-dasharray="2 2"/>')
    out.append("</svg>")
    b.add("".join(out))
    if labels and h > 34:
        for i, s in ((0, "0"), (2, "1000"), (4, "2000")):
            t(b, st, x + 3 + i * step, base + 2, s, 8, st["dim"], "middle" if i else "start")


PROG = [("I", "Dbmaj7"), ("vi", "Bbm7"), ("ii", "Ebm7"), ("V", "Ab7")]


def g_prog(b, x, y, w, h, st, current=0):
    n = len(PROG)
    gap = 3
    cw = (w - gap * (n - 1)) / n
    two = h >= 24 and cw >= 38
    for i, (deg, name) in enumerate(PROG):
        cx = x + i * (cw + gap)
        on = i == current
        fill = st["fg"] if on else "transparent"
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{cx:.1f}px; top:{y:.1f}px; width:{cw:.1f}px; height:{h:.1f}px; box-sizing:border-box; '
              f'border:1px solid {st["fg"] if on else st["dim"]}; background:{fill}; border-radius:1px"></div>')
        ink = st.get("inv", st["bg"][1] if st.get("bg") else "#000") if on else st["fg"]
        if two:
            sz = min(11, h * .36)
            b.text(cx + cw / 2, y + h * .14, deg, sz, ink, 600, font=st["font"], ls="0", case="none")
            b.text(cx + cw / 2, y + h - 8 - h * .12, name, 8, ink if on else st["dim"], 500, font=st["font"], ls="0", case="none")
        else:
            sz = min(10, h - 4)
            b.text(cx + cw / 2, y + (h - sz) / 2, deg, sz, ink, 600, font=st["font"], ls="0", case="none")


SONG = [("verse", 8), ("chorus", 8), ("bridge", 4), ("outro", 4)]


def g_song(b, x, y, w, h, st):
    total = sum(n for _, n in SONG)
    gap = 2
    unit = (w - gap * (len(SONG) - 1)) / total
    ruler = h > 30
    bh = h - (10 if ruler else 0)
    cx = x
    play = None
    for name, n in SONG:
        sw = n * unit
        on = name == "chorus"
        queued = name == "bridge"
        bg = rgba(st["fg"], .22) if on else "transparent"
        border = f"1px {'dashed' if queued else 'solid'} {st['fg'] if (on or queued) else st['dim']}"
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{cx:.1f}px; top:{y:.1f}px; width:{sw:.1f}px; height:{bh:.1f}px; box-sizing:border-box; border:{border}; background:{bg}"></div>')
        lab = name if tw(name, 8) + 6 < sw else None
        if bh >= 13 and lab:
            t(b, st, cx + 4, y + (bh - 8) / 2, lab, 8, st["fg"] if (on or queued) else st["dim"], case="none")
        if on:
            play = cx + sw * (1.25 / n)
        cx += sw + gap
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{play - .75:.1f}px; top:{y - 2:.1f}px; width:1.5px; height:{bh + 4:.1f}px; background:{st["hot"]}; '
          f'{"box-shadow:0 0 4px " + rgba(st["hot"], .7) if st.get("glow") else ""}"></div>')
    if ruler:
        for i in range(total + 1):
            if i % 4 == 0:
                rx = x + i * unit + (gap * sum(1 for _, n in SONG[:4] if i >= 0) * 0)
                b.add(f'<div aria-hidden="true" style="position:absolute; left:{rx:.1f}px; top:{y + bh + 2:.1f}px; width:1px; height:3px; background:{st["dim"]}"></div>')


GRAPHICS = {"taps": g_taps, "prog": g_prog, "song": g_song}


# ------------------------------------------------------------------ text displays

def readout(b, inst, x, y, w, h, st, spec=None):
    """Head, the big value, a meta line and the graphic, sized to the window."""
    spec = dict(SPEC[inst], **(spec or {}))
    case = st.get("case", "upper")
    pad = st.get("pad", b.z(9, 6))
    ix, iy, iw, ih = x + pad, y + pad - 1, w - 2 * pad, h - 2 * pad + 2
    sc = st.get("scale", 1)
    hs = b.z(8.5, 8) * (1.15 if sc > 1 else 1)
    wide = iw > ih * 2.4 and iw >= 220
    tw_ = iw * (.48 if wide else 1)
    head_l, head_r = spec["head"]
    t(b, st, ix, iy, head_l, hs, st["dim"] if st["kind"] != "lcd" else st["fg"], case=case, ls="0.06em")
    if not wide:
        t(b, st, ix + iw, iy, head_r, hs, st["dim"] if st["kind"] != "lcd" else st["fg"], "end", case=case, ls="0.06em")
    cy = iy + hs + b.z(5, 3)
    room = ih - (cy - iy)
    num = spec.get("num") if st["kind"] in ("led", "nixie") else None
    big = num or spec["big"]
    numeric = all(c in "0123456789.- " for c in big)
    meta_h = b.z(9, 8.5) * sc
    gfx_min = b.z(22, 16)
    with_gfx = not wide and room - meta_h - b.z(26, 18) >= gfx_min + 6
    cap = max(b.z(26, 20), min(ih * .30, b.z(40, 26)))
    big_h = min(cap * (1.1 if sc > 1 else 1), room - meta_h - b.z(6, 4) - ((gfx_min + b.z(8, 5)) if with_gfx else 0))
    big_h = max(big_h, 12)
    if st["kind"] == "led" and numeric:
        big_h = min(big_h, (tw_ - 24) / (len(big) * .72))
        seg7(b, ix + 1, cy + 1, big, big_h - 2, st)
        bw = seg_w(big, big_h - 2)
    elif st["kind"] == "nixie" and numeric:
        big_h = min(big_h, (tw_ - 24) / (len(big) * .7))
        bw = nixies(b, ix, cy - 2, big, big_h - 6, st)
    else:
        fs = min(big_h * .95, tw_ / (len(big) * .6 * (0.9 if sc > 1 else 1)))
        t(b, st, ix - 1, cy + (big_h - fs) / 2, big, fs, st["fg"], weight=600 if st["kind"] != "lcd" else 400, case="none", ls="-0.01em")
        bw = len(big) * fs * .6
    if spec.get("unit"):
        us = b.z(10, 9) * sc
        t(b, st, ix + bw + 4, cy + big_h - us - 2, spec["unit"], us, st["dim"] if st["kind"] != "lcd" else st["fg"], case="none")
    my = cy + big_h + b.z(5, 3)
    t(b, st, ix, my, spec["meta"], meta_h, st["fg"] if st["kind"] == "lcd" else st.get("meta", st["dim"]), case=case if st.get("meta_case") is None else st["meta_case"], ls="0.04em")
    g = GRAPHICS[spec["graphic"]]
    limit = {"taps": b.z(150, 90), "prog": b.z(46, 34), "song": b.z(52, 36)}[spec["graphic"]]
    if wide:
        gx = ix + iw * .52
        t(b, st, ix + iw, iy, head_r, hs, st["dim"] if st["kind"] != "lcd" else st["fg"], "end", case=case, ls="0.06em")
        gy0 = iy + hs + b.z(8, 5)
        gh = min(ih - hs - b.z(10, 6), limit)
        g(b, gx, iy + ih - gh - (0 if spec["graphic"] != "taps" else 0), ix + iw - gx, gh, st)
    elif with_gfx:
        gy = my + meta_h + b.z(8, 5)
        gh = min(iy + ih - gy, limit)
        g(b, ix, iy + ih - gh, iw, gh, st)


class Screen(N):
    def __init__(self, inst, w, h, grow=0, stretch=False, kind=None, spec=None, draw=None):
        self.inst, self.w, self.h, self.grow, self.stretch = inst, w, h, grow, stretch
        self.kind, self.spec, self.fn = kind, spec, draw

    def size(self, b):
        return self.w, self.h

    def draw(self, b, x, y, w, h):
        st = style(b, self.kind)
        _, nh = self.size(b)
        if not self.stretch:
            y, h = y + (h - nh) / 2, nh
        bezel(b, x, y, w, h, st)
        if self.fn:
            self.fn(b, self.inst, x, y, w, h, st)
        else:
            readout(b, self.inst, x, y, w, h, st, self.spec)
        sheen(b, x, y, w, h, st)
        b.add(f'<div role="img" aria-label="{esc(self.inst)} display" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px"></div>')
        b.cell("screen", "", x, y, w, h)


# ------------------------------------------------------------------ special faces

def flapboard(b, inst, x, y, w, h, st):
    rows = {
        "spool": [("DELAY", "500MS"), ("DIV", "1/4"), ("TAP", "120")],
        "voicing": [("I", "DBMAJ7/F"), ("VI", "BBM7/DB"), ("II", "EBM7/GB")],
        "calltime": [("02.2", "CHORUS"), ("NEXT", "BRIDGE"), ("IN", "3 BARS")],
    }[inst]
    pad = b.z(8, 5)
    n_rows = len(rows) if h > b.z(80, 100) else 2
    n2 = max(len(r[1]) for r in rows)
    n1 = max(len(r[0]) for r in rows)
    size = min(b.z(26, 16), (h - 2 * pad - (n_rows - 1) * 5) / n_rows / 1.32, (w - 2 * pad - 14) / ((n1 + n2) * .66 + (n1 + n2) * 1.5 / 10))
    cw = size * .66 + 1.5
    while (n1 + n2) * cw + 8 > w - 2 * pad and size > 8:
        size -= .5
        cw = size * .66 + 1.5
    block = n_rows * size * 1.32 + (n_rows - 1) * 5
    top = y + (h - block) / 2
    for i, (a, c) in enumerate(rows[:n_rows]):
        ry = top + i * (size * 1.32 + 5)
        flaps(b, x + pad, ry, a, size, st, n1)
        flaps(b, x + pad + n1 * cw + 8, ry, c, size, st if i else dict(st, fg=st.get("hot", st["fg"])), n2)


def arch_dial(b, inst, x, y, w, h, st):
    """A lit tuning-dial face: printed scale, one needle."""
    ink = st["fg"]
    red = st.get("hot", "#9b331d")
    scales = {
        "spool": (["0", "250", "500", "750", "1000"], .5, "ms"),
        "voicing": (["I", "ii", "iii", "IV", "V", "vi"], 0.0, "chord"),
        "calltime": (["verse", "chorus", "bridge", "outro"], .38, "song"),
    }
    marks, frac, unit = scales[inst]
    flat = b.d.get("flat")
    if flat:
        ink, red = st["dim"], st["hot"]
    cx, cy = x + w / 2, y + h * 1.32
    R = min(h * 1.08, w * .62)
    a0, a1 = -38, 38
    uid = b.uid("d")
    out = [f'<svg aria-hidden="true" width="{w:.1f}" height="{h:.1f}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; overflow:hidden">']
    rx, ry = cx - x, cy - y
    if flat:
        # A value arc to the needle, as on the knobs.
        out.append(f'<path d="{_arc(rx, ry, R - 3, a0, a1)}" fill="none" stroke="{b.d["line2"]}" stroke-width="3"/>')
        if frac > 0:
            out.append(f'<path d="{_arc(rx, ry, R - 3, a0, a0 + (a1 - a0) * frac)}" fill="none" stroke="{red}" stroke-width="3"/>')
    else:
        out.append(f'<path d="{_arc(rx, ry, R, a0, a1)}" fill="none" stroke="{ink}" stroke-width="1"/>')
        out.append(f'<path d="{_arc(rx, ry, R - 5, a0, a1)}" fill="none" stroke="{ink}" stroke-width=".5"/>')
    n = 41
    for i in range(n):
        a = a0 + (a1 - a0) * i / (n - 1)
        L = 8 if i % 10 == 0 else (5 if i % 5 == 0 else 3)
        if flat and i % 5:
            continue
        x1, y1 = _pt(rx, ry, R, a)
        x2, y2 = _pt(rx, ry, R + L, a)
        out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{ink}" stroke-width="{1 if L > 3 else .6}"/>')
    na = a0 + (a1 - a0) * frac
    x1, y1 = _pt(rx, ry, R - h * (.2 if flat else .62), na)
    x2, y2 = _pt(rx, ry, R + 12, na)
    out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{st["fg"] if flat else red}" stroke-width="1.6"/>')
    out.append("</svg>")
    b.add("".join(out))
    for i, m in enumerate(marks):
        a = a0 + (a1 - a0) * (i / (len(marks) - 1))
        px_, py_ = _pt(cx, cy, R + b.z(17, 14), a)
        if py_ > y + 2:
            b.text(px_, py_ - 5, m, b.z(9, 8) if not flat else 8, ink, 600 if not flat else 500, font=st["font"], ls="0.02em", case="none")
    big = {"spool": "500 ms", "voicing": "Dbmaj7/F", "calltime": "chorus 02.2"}[inst]
    fs = b.z(15, 12)
    if y + h - fs - b.z(10, 6) > y + h * .5:
        b.text(cx, y + h - fs - b.z(9, 6), big, fs, st["fg"] if flat else ink, 500, font=st.get("big_font", st["font"]), ls="0.02em", case="none")


def gauge(b, x, y, s, label, value, frac, st):
    """A round avionics gauge: matte black dial, white scale, one needle."""
    c = s / 2
    uid = b.uid("g")
    d = b.d
    if d.get("flat"):
        sw = b.z(4, 3)
        R = c - sw / 2 - .5
        na = _ang(frac)
        out = [f'<svg aria-hidden="true" width="{s:.1f}" height="{s:.1f}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px">',
               f'<path d="{_arc(c, c, R, -135, 135)}" fill="none" stroke="{d["line2"]}" stroke-width="{sw}" stroke-linecap="round"/>',
               f'<path d="{_arc(c, c, R, -135, na)}" fill="none" stroke="{d["accent"]}" stroke-width="{sw}" stroke-linecap="round"/>']
        for i in range(11):
            x1, y1 = _pt(c, c, R - sw / 2 - 2, _ang(i / 10))
            x2, y2 = _pt(c, c, R - sw / 2 - (5 if i % 5 == 0 else 3.5), _ang(i / 10))
            out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{d["dim"]}" stroke-width="1"/>')
        out.append("</svg>")
        b.add("".join(out))
        vs = b.z(14, 11) if s > 60 else 10
        b.text(x + c, y + c - vs / 2 - 1, value, vs, d["ink"], 500, font=d["mono"], ls="0", case="none")
        b.text(x + c, y + c + vs / 2 + 2, label, 8, d["dim"], 600, font=d["font"], ls="0.1em", case="upper")
        return
    out = [f'<svg aria-hidden="true" width="{s:.1f}" height="{s:.1f}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px">',
           f'<circle cx="{c}" cy="{c}" r="{c - .5:.1f}" fill="#0b0c0d" stroke="#3a3d41" stroke-width="1"/>',
           f'<circle cx="{c}" cy="{c}" r="{c - 3:.1f}" fill="#141618"/>']
    R = c - 6
    for i in range(21):
        a = _ang(i / 20)
        L = 5 if i % 5 == 0 else 2.5
        x1, y1 = _pt(c, c, R, a)
        x2, y2 = _pt(c, c, R - L, a)
        out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="#eef0ea" stroke-width="{1.2 if L > 3 else .7}"/>')
    out.append(f'<path d="{_arc(c, c, R + 2, 80, 135)}" fill="none" stroke="#f2b33b" stroke-width="2"/>')
    na = _ang(frac)
    x2, y2 = _pt(c, c, R - 2, na)
    x0, y0 = _pt(c, c, -R * .18, na)
    out.append(f'<line x1="{x0:.1f}" y1="{y0:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="#ffffff" stroke-width="2" stroke-linecap="round"/>'
               f'<circle cx="{c}" cy="{c}" r="{s * .06:.1f}" fill="#2b2e31" stroke="#55595e" stroke-width=".6"/>'
               f'<ellipse cx="{c * .7:.1f}" cy="{c * .55:.1f}" rx="{c * .55:.1f}" ry="{c * .28:.1f}" fill="rgba(255,255,255,.05)"/></svg>')
    b.add("".join(out))
    b.text(x + c, y + c - s * .26, label, 8, "#9fa4a0", 600, font=b.d["font"], ls="0.1em", case="upper")
    b.text(x + c, y + c + s * .13, value, b.z(11, 9.5) if s > 60 else 9, "#ffffff", 600, font=b.d["mono"], ls="0", case="none")


def annunciator(b, x, y, w, h, tiles, cols):
    """Backlit capsule legends: dark until their state is true."""
    rows = math.ceil(len(tiles) / cols)
    gap = 3
    tw_ = (w - gap * (cols - 1)) / cols
    th = (h - gap * (rows - 1)) / rows
    colors = {"g": "#4be08a", "a": "#f2b33b", "w": "#f0f1ec", "o": None}
    d = b.d
    if d.get("flat"):
        colors = {"g": d["accent"], "a": "#f2b33b", "w": d["ink"], "o": None}
        for i, (lab, state) in enumerate(tiles):
            tx = x + (i % cols) * (tw_ + gap)
            ty = y + (i // cols) * (th + gap)
            col = colors[state]
            bg, edge, ink = (rgba(col, .16), rgba(col, .55), col) if col else (d["well"], d["line"], rgba(d["ink"], .38))
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{tx:.1f}px; top:{ty:.1f}px; width:{tw_:.1f}px; height:{th:.1f}px; box-sizing:border-box; '
                  f'border-radius:2px; background:{bg}; border:1px solid {edge}"></div>')
            b.text(tx + tw_ / 2, ty + (th - 8.5) / 2, lab, 8.5, ink, 600, font=d["font"], ls="0.08em", case="upper")
        return
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{x - 3:.1f}px; top:{y - 3:.1f}px; width:{w + 6:.1f}px; height:{h + 6:.1f}px; background:#060708; border-radius:2px; '
          f'box-shadow:inset 0 1px 2px #000, 0 1px 0 rgba(255,255,255,.06)"></div>')
    for i, (lab, state) in enumerate(tiles):
        tx = x + (i % cols) * (tw_ + gap)
        ty = y + (i // cols) * (th + gap)
        col = colors[state]
        if col:
            bg = f"linear-gradient(180deg, {rgba(col, .30)}, {rgba(col, .18)})"
            ink, sh = col, f"text-shadow:0 0 4px {rgba(col, .7)}"
        else:
            bg, ink, sh = "linear-gradient(180deg, #1a1c1e, #131516)", "#4a4e52", ""
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{tx:.1f}px; top:{ty:.1f}px; width:{tw_:.1f}px; height:{th:.1f}px; border-radius:1.5px; background:{bg}; '
              f'box-shadow:inset 0 0 0 1px rgba(255,255,255,.06)"></div>')
        b.text(tx + tw_ / 2, ty + (th - 8.5) / 2, lab, 8.5, ink, 700, font=b.d["font"], ls="0.08em", case="upper", extra=sh)


def crt(b, inst, x, y, w, h, st):
    """A phosphor graticule with the trace and a terse caption."""
    pad = b.z(8, 5)
    fg = st["fg"]
    gx, gy, gw, gh = x + pad, y + pad + b.z(14, 11), w - 2 * pad, h - 2 * pad - b.z(14, 11)
    cap = {"spool": ("ECHO 500MS", "REP 44 MIX 64"), "voicing": ("DBMAJ7/F", "I INV 1"), "calltime": ("CHORUS 02.2", "BRG IN 3")}[inst]
    s = b.z(13, 11.5)
    t(b, st, x + pad, y + pad - 2, cap[0], s, fg, case="none", ls="0.04em")
    if (len(cap[0]) + len(cap[1])) * s * .5 + 16 < w - 2 * pad:
        t(b, st, x + w - pad, y + pad - 2, cap[1], s, st["dim"], "end", case="none", ls="0.04em")
    out = [f'<svg aria-hidden="true" width="{gw:.1f}" height="{gh:.1f}" style="position:absolute; left:{gx:.1f}px; top:{gy:.1f}px">']
    for i in range(1, 8):
        out.append(f'<line x1="{gw * i / 8:.1f}" y1="0" x2="{gw * i / 8:.1f}" y2="{gh:.1f}" stroke="{rgba(fg, .13)}" stroke-width=".6" stroke-dasharray="1 2"/>')
    for i in range(1, 4):
        out.append(f'<line x1="0" y1="{gh * i / 4:.1f}" x2="{gw:.1f}" y2="{gh * i / 4:.1f}" stroke="{rgba(fg, .13 if i != 2 else .25)}" stroke-width=".6" stroke-dasharray="{"" if i == 2 else "1 2"}"/>')
    out.append(f'<rect x=".5" y=".5" width="{gw - 1:.1f}" height="{gh - 1:.1f}" fill="none" stroke="{rgba(fg, .3)}" stroke-width=".8"/>')
    pts = []
    mid = gh / 2
    if inst == "spool":
        for i in range(int(gw)):
            f = i / gw * 5.2
            k = int(f)
            ph = f - k
            amp = (.44 ** k) * math.exp(-ph * 14) * math.sin(ph * 90) * gh * .42
            pts.append(f"{i},{mid - amp:.1f}")
    elif inst == "voicing":
        freqs = [349.2, 523.3, 554.4, 830.6]
        for i in range(int(gw)):
            tt = i / gw * 0.012
            v = sum(math.sin(2 * math.pi * f * tt) for f in freqs) / 4
            pts.append(f"{i},{mid - v * gh * .4:.1f}")
    else:
        for i in range(int(gw)):
            f = i / gw * 8
            ph = f - int(f)
            v = math.exp(-ph * 6) * math.sin(ph * 70) * (1 if int(f) % 2 == 0 else .6)
            pts.append(f"{i},{mid - v * gh * .38:.1f}")
    out.append(f'<polyline points="{" ".join(pts)}" fill="none" stroke="{fg}" stroke-width="1.3" style="filter: drop-shadow(0 0 2px {rgba(fg, .8)})"/></svg>')
    b.add("".join(out))

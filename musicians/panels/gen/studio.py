"""Studio kit: one light, few materials, printed legends and natural-size layout.

Every board is absolutely positioned. Controls keep their drawn size; spare
room goes to displays, meters and gutters, never to stretched controls. The
light comes from the top left for every part, and only lamps and emissive
displays glow.
"""
import html
import math
from urllib.parse import quote

LIGHT = "32% 24%"


def esc(s):
    return html.escape(str(s), quote=True)


# ------------------------------------------------------------------ colour

def rgb(c):
    c = c.lstrip("#")
    return tuple(int(c[i:i + 2], 16) for i in (0, 2, 4))


def hexc(r, g, b):
    return "#%02x%02x%02x" % tuple(max(0, min(255, round(v))) for v in (r, g, b))


def mix(a, b, t):
    ra, rb = rgb(a), rgb(b)
    return hexc(*(x + (y - x) * t for x, y in zip(ra, rb)))


def lift(c, k):
    """Lighten (k > 0) toward white or darken (k < 0) toward black."""
    return mix(c, "#ffffff", k) if k >= 0 else mix(c, "#000000", -k)


def rgba(c, a):
    r, g, b = rgb(c)
    return f"rgba({r},{g},{b},{a})"


def lum(c):
    r, g, b = (v / 255 for v in rgb(c))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def noise(freq="0.85", alpha=0.07, light=False, seed=4, size=180):
    """A fine grain tile from SVG turbulence: enamel, hammertone, paper, stone."""
    v = 1 if light else 0
    svg = (f"<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}'>"
           f"<filter id='n' x='0' y='0'><feTurbulence type='fractalNoise' baseFrequency='{freq}' numOctaves='3' seed='{seed}' stitchTiles='stitch'/>"
           f"<feColorMatrix values='0 0 0 0 {v}  0 0 0 0 {v}  0 0 0 0 {v}  0 0 0 {alpha * 2.2:.3f} -{alpha * 0.35:.3f}'/></filter>"
           f"<rect width='100%' height='100%' filter='url(#n)'/></svg>")
    return f"url('data:image/svg+xml,{quote(svg, safe='')}')"


def surface(base, tex):
    """Panel finish. One light source; texture is felt, not seen."""
    top, bottom = lift(base, 0.045), lift(base, -0.07)
    shade = f"linear-gradient(180deg, {top}, {base} 38%, {bottom})"
    if tex == "brushed":
        return f"{noise('0.004 0.9', 0.10, lum(base) < .5, 9)}, {noise('0.9', 0.05)}, {shade}"
    if tex == "enamel":
        return f"{noise('0.9', 0.055)}, {shade}"
    if tex == "hammer":
        return f"{noise('0.22', 0.05, False, 7)}, {noise('0.9', 0.035, True)}, {shade}"
    if tex == "paper":
        return f"{noise('0.7', 0.06)}, {noise('0.04', 0.035, False, 2)}, {shade}"
    if tex == "stone":
        return f"{noise('0.55', 0.08, False, 12)}, {noise('0.06', 0.05, False, 5)}, {shade}"
    if tex == "flat":
        return base
    if tex == "wood":
        return wood(base)
    if tex == "grid":
        line = rgba("#ffffff", .07)
        return (f"repeating-linear-gradient(0deg, {line} 0 1px, transparent 1px 12px), "
                f"repeating-linear-gradient(90deg, {line} 0 1px, transparent 1px 12px), {noise('0.8', 0.05)}, {shade}")
    return shade


def wood(base="#5a3720"):
    return (f"{noise('0.012 0.4', 0.22, False, 3)}, {noise('0.02 0.9', 0.12, True, 8)}, "
            f"linear-gradient(90deg, {lift(base, -.25)}, {base} 30%, {lift(base, .08)} 55%, {lift(base, -.18)})")


# ------------------------------------------------------------------ board

class Board:
    """One artboard: direction tokens, format scale, markup and native cells."""

    def __init__(self, d, fmt, w, h):
        self.d, self.fmt, self.w, self.h = d, fmt, w, h
        self.live = fmt == "live"
        # Flat directions draw like a software instrument (Vital, Surge, Live):
        # solid panels, arc knobs, flat buttons, one accent. The rest keep a
        # restrained piece of hardware.
        self.flat = bool(d.get("flat"))
        self.out, self.cells, self._n = [], [], 0
        z = self.z
        # Three knob sizes at most, and the hero is the main musical control.
        # Plugin scale (Surge, Vital, Live devices): small print, a tight grid,
        # and a natural-size board.
        self.knob = {"hero": z(36, 32), "main": z(28, 26), "trim": z(22, 21)}
        self.label = z(8.5, 8)
        self.value = z(8, 8)
        self.title = z(8, 8)
        self.gap = z(6, 5)
        self.sgap = z(6, 4)

    def z(self, window, live):
        return live if self.live else window

    def uid(self, prefix="u"):
        self._n += 1
        return f"{prefix}{self._n}"

    def add(self, markup):
        self.out.append(markup)

    def cell(self, kind, action, x, y, w, h):
        self.cells.append((kind, action, round(x, 2), round(y, 2), round(w, 2), round(h, 2)))

    # Printed legend in the direction's ink and type.
    def text(self, x, y, s, size=None, color=None, weight=None, anchor="middle", font=None,
             ls=None, case=None, extra="", attrs=""):
        d = self.d
        size = size or self.label
        case = d["case"] if case is None else case
        tx = {"middle": "translateX(-50%)", "start": "none", "end": "translateX(-100%)"}[anchor]
        tt = {"upper": "uppercase", "lower": "lowercase", "none": "none"}[case]
        self.add(f'<span {attrs} style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; transform:{tx}; '
                 f'font:{weight or d["weight"]} {size}px/1 {font or d["font"]}; letter-spacing:{ls or d["track"]}; '
                 f'text-transform:{tt}; color:{color or d["ink"]}; white-space:nowrap; {extra}">{esc(s)}</span>')

    def text_w(self, s, size=None, mono=False):
        size = size or self.label
        per = 0.62 if mono else self.d.get("em", 0.6)
        track = float(self.d["track"].rstrip("em")) if self.d["track"].endswith("em") else 0
        return len(str(s)) * size * (per + track)


# ------------------------------------------------------------------ layout

class N:
    grow = 0
    stretch = False

    def size(self, b):
        raise NotImplementedError

    def draw(self, b, x, y, w, h):
        raise NotImplementedError


class Box(N):
    def __init__(self, axis, kids, gap=None, justify="start", align="center", grow=0, stretch=False):
        self.axis, self.kids = axis, [k for k in kids if k is not None]
        self.gap, self.justify, self.align, self.grow, self.stretch = gap, justify, align, grow, stretch

    def _gap(self, b):
        return b.gap if self.gap is None else self.gap

    def size(self, b):
        sizes = [k.size(b) for k in self.kids]
        gap = self._gap(b) * (len(sizes) - 1)
        if self.axis == "x":
            return sum(s[0] for s in sizes) + gap, max(s[1] for s in sizes)
        return max(s[0] for s in sizes), sum(s[1] for s in sizes) + gap

    def draw(self, b, x, y, w, h):
        horiz = self.axis == "x"
        sizes = [k.size(b) for k in self.kids]
        main = [s[0] if horiz else s[1] for s in sizes]
        gap = self._gap(b)
        n = len(self.kids)
        extra = (w if horiz else h) - sum(main) - gap * (n - 1)
        if extra < -0.5:
            raise ValueError(f"{b.d['slug']} {b.fmt}: {self.axis} box overflows by {-extra:.1f}px "
                             f"({[type(k).__name__ for k in self.kids]})")
        growers = sum(k.grow for k in self.kids)
        start = 0.0
        if growers:
            main = [m + extra * k.grow / growers for m, k in zip(main, self.kids)]
        elif self.justify == "between" and n > 1:
            gap += extra / (n - 1)
        elif self.justify == "evenly":
            g = extra / (n + 1)
            gap, start = gap + g, g
        elif self.justify == "center":
            start = extra / 2
        elif self.justify == "end":
            start = extra
        pos = (x if horiz else y) + start
        for k, (kw, kh), m in zip(self.kids, sizes, main):
            cross_avail = h if horiz else w
            cross = kh if horiz else kw
            if k.stretch:
                off, cross = 0, cross_avail
            elif self.align == "start":
                off = 0
            elif self.align == "end":
                off = cross_avail - cross
            else:
                off = (cross_avail - cross) / 2
            if horiz:
                k.draw(b, pos, y + off, m, cross)
            else:
                k.draw(b, x + off, pos, cross, m)
            pos += m + gap


def Row(*kids, **kw):
    return Box("x", kids, **kw)


def Col(*kids, **kw):
    return Box("y", kids, **kw)


class Gap(N):
    def __init__(self, w=0, h=0, grow=0):
        self.w, self.h, self.grow = w, h, grow

    def size(self, b):
        return self.w, self.h

    def draw(self, b, x, y, w, h):
        pass


class Sect(N):
    """A printed section: the legend style belongs to the direction."""

    def __init__(self, title, child, grow=0, stretch=True, band=None, pad=None):
        self.title, self.child, self.grow, self.stretch, self.band, self.pad = title, child, grow, stretch, band, pad

    def metrics(self, b):
        style = b.d["legend"]
        px_ = self.pad if self.pad is not None else b.z(7, 5)
        if style in ("none",):
            return 0, 0, 0
        if style == "panel":
            return b.z(8, 5), b.z(18, 15), b.z(7, 5)
        if style == "band":
            return px_, b.z(15, 13), b.z(5, 4)
        if style == "rule":
            return 0, b.z(13, 12), 0
        return px_, b.z(14, 12), b.z(6, 4)

    def size(self, b):
        cw, ch = self.child.size(b)
        px_, top, bot = self.metrics(b)
        tw = b.text_w(self.title, b.title) + 2 * px_ + 8 if self.title else 0
        return max(cw + 2 * px_, tw), ch + top + bot

    def draw(self, b, x, y, w, h):
        d = b.d
        style = d["legend"]
        px_, top, bot = self.metrics(b)
        ink = d.get("legend_ink", d["dim"])
        line = d["line"]
        t = b.title
        if self.title and style != "none":
            b.cell("box", self.title, x, y, w, h)
        if style == "panel":
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; '
                  f'box-sizing:border-box; background:{d["sect"]}; border:1px solid {d["line"]}; border-radius:{d.get("sect_r", 3)}px"></div>')
            if self.title:
                b.text(x + px_, y + b.z(6, 4.5), self.title, t, ink, 700, "start", ls=d.get("title_track", "0.1em"))
        if style == "frame" and self.title:
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y + t / 2:.1f}px; width:{w:.1f}px; '
                  f'height:{h - t / 2:.1f}px; box-sizing:border-box; border:1px solid {line}; border-radius:{d.get("sect_r", 3)}px"></div>')
            tw = b.text_w(self.title, t) + 8
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x + 8:.1f}px; top:{y:.1f}px; width:{tw:.1f}px; height:{t + 1}px; '
                  f'background:{d["panel"]}"></div>')
            b.text(x + 12, y, self.title, t, ink, 700, "start", ls=d.get("title_track", "0.16em"))
        elif style == "rule" and self.title:
            tw = b.text_w(self.title, t)
            b.text(x, y, self.title, t, ink, 700, "start", ls=d.get("title_track", "0.16em"))
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x + tw + 6:.1f}px; top:{y + t / 2:.1f}px; '
                  f'width:{max(0, w - tw - 6):.1f}px; border-top:1px solid {line}"></div>')
        elif style == "center" and self.title:
            tw = b.text_w(self.title, t)
            mid = x + w / 2
            for x0, x1 in ((x, mid - tw / 2 - 6), (mid + tw / 2 + 6, x + w)):
                b.add(f'<div aria-hidden="true" style="position:absolute; left:{x0:.1f}px; top:{y + t / 2:.1f}px; width:{max(0, x1 - x0):.1f}px; border-top:1px solid {line}"></div>')
            b.text(mid, y, self.title, t, ink, 700, ls=d.get("title_track", "0.16em"))
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y + t / 2:.1f}px; height:{b.z(6, 4)}px; border-left:1px solid {line}"></div>'
                  f'<div aria-hidden="true" style="position:absolute; left:{x + w - 1:.1f}px; top:{y + t / 2:.1f}px; height:{b.z(6, 4)}px; border-left:1px solid {line}"></div>')
        elif style == "band" and self.title:
            band = self.band or d["accent"]
            bh = top - b.z(5, 3)
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; '
                  f'background:{d.get("module", d["panel"])}; border-radius:2px; box-shadow:inset 0 0 0 1px {line}, 0 1px 2px rgba(0,0,0,.35)"></div>'
                  f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{bh:.1f}px; '
                  f'background:{band}; border-radius:2px 2px 0 0"></div>')
            fg = "#ffffff" if lum(band) < .55 else "#141414"
            b.text(x + w / 2, y + (bh - t) / 2, self.title, t, fg, 700, ls=d.get("title_track", "0.16em"))
        elif style == "plate" and self.title:
            tw = b.text_w(self.title, t) + 12
            plate = d.get("plate", "#c9c9c4")
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y + t / 2:.1f}px; width:{w:.1f}px; '
                  f'height:{h - t / 2:.1f}px; box-sizing:border-box; border:1px solid {line}; border-radius:{d.get("sect_r", 2)}px"></div>'
                  f'<div aria-hidden="true" style="position:absolute; left:{x + w / 2 - tw / 2:.1f}px; top:{y - 2:.1f}px; width:{tw:.1f}px; height:{t + 4:.1f}px; '
                  f'background:linear-gradient(180deg, {lift(plate, .25)}, {plate} 55%, {lift(plate, -.12)}); border-radius:1.5px; '
                  f'box-shadow:0 1px 1px rgba(0,0,0,.45), inset 0 0 0 1px {lift(plate, -.35)}"></div>')
            b.text(x + w / 2, y, self.title, t, d.get("plate_ink", "#1a1a1a"), 700, ls=d.get("title_track", "0.14em"))
        cw, ch = w - 2 * px_, h - top - bot
        if getattr(self.child, "stretch", False) or getattr(self.child, "grow", 0):
            self.child.draw(b, x + px_, y + top, cw, ch)
        else:
            # Controls keep their size. In a closed box they sit in the middle;
            # under a printed rule they hang from the title, as on Live and Surge.
            nw, nh = self.child.size(b)
            off = (ch - nh) / 2 if style in ("frame", "plate", "band", "panel") else min((ch - nh) / 2, b.z(6, 5))
            self.child.draw(b, x + px_ + max(0, (cw - nw) / 2), y + top + max(0, off), min(cw, nw), min(ch, nh))


# ------------------------------------------------------------------ parts

def _ang(frac, a0=-135, a1=135):
    return a0 + (a1 - a0) * frac


def _pt(cx, cy, r, deg):
    a = math.radians(deg - 90)
    return cx + r * math.cos(a), cy + r * math.sin(a)


def _arc(cx, cy, r, a0, a1):
    x0, y0 = _pt(cx, cy, r, a0)
    x1, y1 = _pt(cx, cy, r, a1)
    large = 1 if (a1 - a0) > 180 else 0
    return f"M{x0:.2f} {y0:.2f} A{r:.2f} {r:.2f} 0 {large} 1 {x1:.2f} {y1:.2f}"


class Knob(N):
    """A rotary control. scale: 'dots' | 'ticks' | 'none'; nums prints numerals at the ends."""

    def __init__(self, action, label, frac, size="main", nums=None, detents=None, cap=None, arc=None, value=None):
        self.action, self.label, self.frac, self.sz = action, label, frac, size
        self.nums, self.detents, self.cap, self.arc, self.value = nums, detents, cap, arc, value

    def _geom(self, b):
        k = b.d["knob"]
        dia = b.knob[self.sz]
        if b.flat:
            return dia, 0, 0
        scale = k.get("scale", "dots")
        ring = 0 if scale == "none" and not self._arc(b) else 4
        num = 8.5 if (self.nums or self.detents) else 0
        return dia, ring, num

    def _arc(self, b):
        return self.arc if self.arc is not None else b.d["knob"].get("arc", False)

    def size(self, b):
        dia, ring, num = self._geom(b)
        lw = b.text_w(self.label) if self.label else 0
        w = max(dia + 2 * (ring + num), lw)
        if self.detents and not b.flat:
            w = max(w, dia + 2 * ring + 2 * b.text_w(max(self.detents, key=len), b.z(8.5, 8), True) + 6)
        top = ring + (num if self.detents else 0)
        bottom = max(ring, num * 0.55 if self.nums else 0)
        lab = (3 + b.label) if self.label else 0
        val = (1 + b.value) if self.value else 0
        return max(w, b.text_w(self.value or "", b.value, True)), top + dia + bottom + lab + val

    def draw(self, b, x, y, w, h):
        d, k = b.d, b.d["knob"]
        dia, ring, num = self._geom(b)
        nw, nh = self.size(b)
        top = ring + (num if self.detents else 0)
        cx, cy = x + w / 2, y + (h - nh) / 2 + top + dia / 2
        r = dia / 2
        uid = b.uid("k")
        frac = self.frac
        if b.flat:
            self._flat(b, cx, cy, r, frac)
            return
        if self.detents:
            n = len(self.detents)
            stops = [-60 + 120 * i / (n - 1) for i in range(n)] if n > 1 else [0]
            angle = stops[round(frac * (n - 1))]
        else:
            angle = _ang(frac)
        pad = ring + num + 4
        S = dia + 2 * pad
        o = pad
        c = S / 2
        cap = self.cap or k.get("cap", "#2a2a2a")
        body = k.get("body", "#151515")
        style = k["style"]
        svg = [f'<svg aria-hidden="true" width="{S:.1f}" height="{S:.1f}" viewBox="0 0 {S:.1f} {S:.1f}" '
               f'style="position:absolute; left:{cx - c:.1f}px; top:{cy - c:.1f}px; overflow:visible">']
        g = f"""<defs>
<radialGradient id="{uid}b" cx="{LIGHT.split()[0]}" cy="{LIGHT.split()[1]}" r="85%"><stop offset="0" stop-color="{lift(body, .28)}"/><stop offset=".55" stop-color="{body}"/><stop offset="1" stop-color="{lift(body, -.45)}"/></radialGradient>
<radialGradient id="{uid}c" cx="{LIGHT.split()[0]}" cy="{LIGHT.split()[1]}" r="80%"><stop offset="0" stop-color="{lift(cap, .35)}"/><stop offset=".5" stop-color="{cap}"/><stop offset="1" stop-color="{lift(cap, -.32)}"/></radialGradient>
<linearGradient id="{uid}m" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#f4f5f6"/><stop offset=".45" stop-color="#b9bcc0"/><stop offset=".55" stop-color="#d8dadd"/><stop offset="1" stop-color="#7d8185"/></linearGradient>
</defs>"""
        svg.append(g)
        # Printed scale.
        ink = d.get("scale_ink", d["dim"])
        scale = k.get("scale", "dots")
        if self.detents:
            for i, a in enumerate(stops):
                x1, y1 = _pt(c, c, r + 2.5, a)
                x2, y2 = _pt(c, c, r + ring, a)
                svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{ink}" stroke-width="1.4"/>')
        elif scale != "none":
            for i in range(11):
                a = _ang(i / 10)
                if scale == "dots":
                    px_, py_ = _pt(c, c, r + ring * 0.62, a)
                    rr = 1.25 if i in (0, 5, 10) else 0.85
                    svg.append(f'<circle cx="{px_:.1f}" cy="{py_:.1f}" r="{rr}" fill="{ink}"/>')
                else:
                    long_ = i in (0, 5, 10)
                    x1, y1 = _pt(c, c, r + 2, a)
                    x2, y2 = _pt(c, c, r + (ring if long_ else ring * 0.62), a)
                    svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{ink}" stroke-width="{1.2 if long_ else .8}"/>')
        if self._arc(b):
            ra = r + ring * 0.55
            track = k.get("arc_track", rgba(d["ink"], .14))
            svg.append(f'<path d="{_arc(c, c, ra, -135, 135)}" fill="none" stroke="{track}" stroke-width="2" stroke-linecap="round"/>')
            if angle > -134:
                lamp = k.get("arc_color", d["accent"])
                svg.append(f'<path d="{_arc(c, c, ra, -135, angle)}" fill="none" stroke="{lamp}" stroke-width="2" stroke-linecap="round"/>')
        # Body.
        sh = k.get("shadow", .45)
        svg.append(f'<g style="filter: drop-shadow(0 1px 1.2px rgba(0,0,0,{sh}))">')
        if style == "skirt":
            # Plastic skirt with a knurled cap and a machined insert.
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r:.2f}" fill="url(#{uid}b)"/>')
            cr = r * k.get("cap_r", .70)
            svg.append(f'<circle cx="{c}" cy="{c}" r="{cr:.2f}" fill="url(#{uid}c)" stroke="{lift(cap, -.5)}" stroke-width=".6"/>')
            for i in range(k.get("flutes", 30)):
                a = i * 360 / k.get("flutes", 30)
                x1, y1 = _pt(c, c, cr * .80, a)
                x2, y2 = _pt(c, c, cr - .4, a)
                svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="rgba(0,0,0,.45)" stroke-width=".7"/>')
            if k.get("insert"):
                ir = cr * .72
                svg.append(f'<circle cx="{c}" cy="{c}" r="{ir:.2f}" fill="url(#{uid}m)"/>')
                for f in (.3, .55, .8):
                    svg.append(f'<circle cx="{c}" cy="{c}" r="{ir * f:.2f}" fill="none" stroke="rgba(255,255,255,.18)" stroke-width=".5"/>')
            pc = k.get("pointer_color", "#f2efe6")
            x1, y1 = _pt(c, c, cr * (0.30 if not k.get("insert") else .74), angle)
            x2, y2 = _pt(c, c, r - 1, angle)
            svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{pc}" stroke-width="{1.7}" stroke-linecap="round"/>')
        elif style == "metal":
            # Machined aluminium over a dark collar: spun rings and a hard highlight.
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r:.2f}" fill="{lift(body, -.2)}"/>')
            mr = r * k.get("cap_r", .86)
            svg.append(f'<circle cx="{c}" cy="{c}" r="{mr:.2f}" fill="url(#{uid}m)"/>')
            for f in range(1, 9):
                svg.append(f'<circle cx="{c}" cy="{c}" r="{mr * f / 9:.2f}" fill="none" stroke="rgba(255,255,255,{.10 if f % 2 else .0})" stroke-width=".6"/>')
            for i in range(48):
                a = i * 7.5
                x1, y1 = _pt(c, c, r - 1.6, a)
                x2, y2 = _pt(c, c, r - .2, a)
                svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="rgba(255,255,255,.16)" stroke-width=".6"/>')
            x1, y1 = _pt(c, c, mr * .35, angle)
            x2, y2 = _pt(c, c, mr * .94, angle)
            svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{k.get("pointer_color", "#16181b")}" stroke-width="{1.6}" stroke-linecap="round"/>')
        elif style == "chicken":
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r * .74:.2f}" fill="url(#{uid}b)"/>')
            # Tapered pointer body, drawn pointing up then rotated.
            tw, tl = r * .36, r * 1.0
            path = (f"M{c - tw:.2f} {c + r * .45:.2f} Q{c - tw * 1.05:.2f} {c - tl * .35:.2f} {c - tw * .35:.2f} {c - tl:.2f} "
                    f"L{c + tw * .35:.2f} {c - tl:.2f} Q{c + tw * 1.05:.2f} {c - tl * .35:.2f} {c + tw:.2f} {c + r * .45:.2f} "
                    f"Q{c:.2f} {c + r * .78:.2f} {c - tw:.2f} {c + r * .45:.2f}Z")
            svg.append(f'<g transform="rotate({angle:.1f} {c} {c})"><path d="{path}" fill="url(#{uid}c)" stroke="{lift(cap, -.5)}" stroke-width=".6"/>'
                       f'<line x1="{c}" y1="{c - tl + 2.5:.1f}" x2="{c}" y2="{c - r * .2:.1f}" stroke="{k.get("pointer_color", "#f2efe6")}" stroke-width="{b.z(1.8, 1.5)}" stroke-linecap="round"/></g>')
        elif style == "flat":
            # A shallow turned cylinder: flat face, a darker side ring, a printed line.
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r:.2f}" fill="{lift(cap, -.16)}"/>')
            svg.append(f'<circle cx="{c - .4}" cy="{c - .8}" r="{r - 1.7:.2f}" fill="url(#{uid}c)"/>')
            pc = k.get("pointer_color", d["accent"])
            if k.get("pointer", "line") == "dot":
                px_, py_ = _pt(c, c - .8, r * .68, angle)
                svg.append(f'<circle cx="{px_:.1f}" cy="{py_:.1f}" r="{2}" fill="{pc}"/>')
            else:
                x1, y1 = _pt(c, c - .8, r * .34, angle)
                x2, y2 = _pt(c, c - .8, r * .86, angle)
                svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{pc}" stroke-width="{1.7}" stroke-linecap="round"/>')
        elif style == "fluted":
            # Bakelite or rubber with deep flutes and a coloured or brass centre.
            n = k.get("flutes", 18)
            pts = []
            for i in range(n * 2):
                a = i * 180 / n
                rr = r if i % 2 == 0 else r * .9
                pts.append("%.2f,%.2f" % _pt(c, c, rr, a))
            svg.append(f'<polygon points="{" ".join(pts)}" fill="url(#{uid}b)" stroke="{lift(body, -.5)}" stroke-width=".5" stroke-linejoin="round"/>')
            cr = r * k.get("cap_r", .55)
            svg.append(f'<circle cx="{c}" cy="{c}" r="{cr:.2f}" fill="url(#{uid}c)" stroke="{lift(cap, -.45)}" stroke-width=".6"/>')
            x1, y1 = _pt(c, c, cr * .15, angle)
            x2, y2 = _pt(c, c, r - 1.5, angle)
            svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{k.get("pointer_color", "#f2e4c4")}" stroke-width="{1.6}" stroke-linecap="round"/>')
        elif style == "encoder":
            # Rubberised encoder: fine knurl, a printed dot, value on the lamp ring.
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r:.2f}" fill="url(#{uid}b)"/>')
            for i in range(40):
                a = i * 9
                x1, y1 = _pt(c, c, r - 2, a)
                x2, y2 = _pt(c, c, r - .3, a)
                svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="rgba(0,0,0,.4)" stroke-width=".7"/>')
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r * .78:.2f}" fill="url(#{uid}c)"/>')
            px_, py_ = _pt(c, c, r * .58, angle)
            svg.append(f'<circle cx="{px_:.1f}" cy="{py_:.1f}" r="{1.7}" fill="{k.get("pointer_color", "#ffffff")}"/>')
        elif style == "ring":
            # Outline knob for drawn directions: a stroked circle and a line.
            pc = k.get("pointer_color", d["ink"])
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r - .75:.2f}" fill="{cap}" stroke="{pc}" stroke-width="1.5"/>')
            svg.append(f'<circle cx="{c}" cy="{c}" r="{r * .62:.2f}" fill="none" stroke="{rgba(pc, .45)}" stroke-width=".8" stroke-dasharray="2 2"/>')
            x1, y1 = _pt(c, c, 0, angle)
            x2, y2 = _pt(c, c, r - 2.5, angle)
            svg.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{pc}" stroke-width="1.6" stroke-linecap="round"/>'
                       f'<circle cx="{c}" cy="{c}" r="2" fill="{pc}"/>')
        svg.append("</g>")
        # Specular highlight on the cap.
        if style in ("skirt", "metal", "encoder", "fluted"):
            svg.append(f'<ellipse cx="{c - r * .28:.1f}" cy="{c - r * .34:.1f}" rx="{r * .32:.1f}" ry="{r * .18:.1f}" '
                       f'fill="rgba(255,255,255,{k.get("gloss", .14)})" transform="rotate(-35 {c - r * .28:.1f} {c - r * .34:.1f})"/>')
        svg.append("</svg>")
        b.add("".join(svg))
        nsize = b.z(8.5, 8)
        if self.nums:
            lo, hi = self.nums
            for s, a in ((lo, -135), (hi, 135)):
                px_, py_ = _pt(cx, cy, r + ring + num * .45, a)
                b.text(px_, py_ - nsize / 2 + 1, s, nsize, ink, 500, font=d["mono"], ls="0", case="none")
        if self.detents:
            for s, a in zip(self.detents, stops):
                px_, py_ = _pt(cx, cy, r + ring + num * .55, a)
                anchor = "middle" if abs(a) < 20 else ("start" if a > 0 else "end")
                hot = s == self.detents[round(frac * (len(self.detents) - 1))]
                b.text(px_ + (2 if anchor == "start" else -2 if anchor == "end" else 0), py_ - nsize / 2, s, nsize,
                       d["ink"] if hot else ink, 600 if hot else 500, anchor, font=d["mono"], ls="0", case="none")
        if self.label:
            ly = cy + r + max(ring, num * .55 if self.nums else 0) + 3
            b.text(cx, ly, self.label)
            if self.value:
                b.text(cx, ly + b.label + 1, self.value, b.value, d.get("value_ink", d["ink"]), 500,
                       font=d["mono"], ls="0", case="none")
        b.add(f'<div role="slider" aria-label="{esc(self.label or self.action)}" aria-valuemin="0" aria-valuemax="100" '
              f'aria-valuenow="{round(frac * 100)}" tabindex="0" style="position:absolute; left:{cx - r:.1f}px; top:{cy - r:.1f}px; '
              f'width:{dia}px; height:{dia}px; border-radius:50%"></div>')
        b.cell("knob", self.action, cx - r, cy - r, dia, dia)


def _flat_knob(self, b, cx, cy, r, frac):
    """A software knob: a value arc around a flat well, its name and value under it."""
    d = b.d
    dia = 2 * r
    sw = 2.5 if dia < 26 else 3
    ra = r - sw / 2 - .25
    angle = _ang(frac)
    col = self.cap or d["knob"].get("arc_color", d["accent"])
    ri = ra - sw / 2 - b.z(2.5, 2)
    svg = [f'<svg aria-hidden="true" width="{dia:.1f}" height="{dia:.1f}" style="position:absolute; left:{cx - r:.1f}px; top:{cy - r:.1f}px; overflow:visible">',
           f'<path d="{_arc(r, r, ra, -135, 135)}" fill="none" stroke="{d["line2"]}" stroke-width="{sw}" stroke-linecap="round"/>']
    if angle > -134:
        svg.append(f'<path d="{_arc(r, r, ra, -135, angle)}" fill="none" stroke="{col}" stroke-width="{sw}" stroke-linecap="round"/>')
    x2, y2 = _pt(r, r, ri - .5, angle)
    svg.append(f'<circle cx="{r}" cy="{r}" r="{ri:.2f}" fill="{d["knob"].get("well", d["well"])}" stroke="{d["line2"]}" stroke-width="1"/>'
               f'<line x1="{r}" y1="{r}" x2="{x2:.2f}" y2="{y2:.2f}" stroke="{d["knob"].get("pointer_color", d["ink"])}" stroke-width="1.6" stroke-linecap="round"/></svg>')
    b.add("".join(svg))
    if self.label:
        ly = cy + r + 3
        b.text(cx, ly, self.label)
        if self.value:
            b.text(cx, ly + b.label + 1, self.value, b.value, d.get("value_ink", d["ink"]), 500, font=d["mono"], ls="0", case="none")
    dia_ = round(dia, 2)
    b.add(f'<div role="slider" aria-label="{esc(self.label or self.action)}" aria-valuemin="0" aria-valuemax="100" '
          f'aria-valuenow="{round(frac * 100)}" tabindex="0" style="position:absolute; left:{cx - r:.1f}px; top:{cy - r:.1f}px; '
          f'width:{dia_}px; height:{dia_}px; border-radius:50%"></div>')
    b.cell("knob", self.action, cx - r, cy - r, dia, dia)


Knob._flat = _flat_knob


def lamp_html(b, x, y, on, color=None, size=None):
    d = b.d
    s = size or 5
    col = color or d["lamp"]
    if d.get("flat"):
        bg = col if on else rgba(d["ink"], .16)
        return (f'<span aria-hidden="true" style="position:absolute; left:{x - s / 2:.1f}px; top:{y - s / 2:.1f}px; width:{s}px; height:{s}px; '
                f'border-radius:50%; background:{bg}"></span>')
    if on:
        bg = f"radial-gradient(circle at 40% 35%, #ffffff 0 12%, {lift(col, .3)} 30%, {col} 62%, {lift(col, -.25)})"
        glow = f"0 0 {s * .8:.1f}px {rgba(col, .7)}, 0 0 1px {col}"
    else:
        off = d.get("lamp_off", mix(col, "#000000", .72))
        bg = f"radial-gradient(circle at 40% 35%, {lift(off, .22)}, {off} 60%, {lift(off, -.35)})"
        glow = "inset 0 0 0 .5px rgba(0,0,0,.6)"
    ring = d.get("lamp_ring", "rgba(0,0,0,.55)")
    return (f'<span aria-hidden="true" style="position:absolute; left:{x - s / 2:.1f}px; top:{y - s / 2:.1f}px; width:{s}px; height:{s}px; '
            f'border-radius:50%; background:{bg}; box-shadow:{glow}, 0 0 0 1px {ring}"></span>')


class Lamp(N):
    def __init__(self, on, label=None, color=None):
        self.on, self.label, self.color = on, label, color

    def size(self, b):
        s = b.z(8, 7)
        return max(s, b.text_w(self.label) if self.label else 0), s + ((b.z(5, 3) + b.label) if self.label else 0)

    def draw(self, b, x, y, w, h):
        s = b.z(8, 7)
        _, nh = self.size(b)
        y0 = y + (h - nh) / 2
        b.add(lamp_html(b, x + w / 2, y0 + s / 2, self.on, self.color))
        if self.label:
            b.text(x + w / 2, y0 + s + b.z(5, 3), self.label)


class Key(N):
    """A switch cap. cap: the legend on the cap; label: the legend printed on the panel.

    lamp: None for momentary keys without a lamp, else its state.
    tone: None, 'stop' (signal red), 'accent', or a colour.
    kind: 'std' | 'wide' | 'pad' | 'small'.
    """

    def __init__(self, action, label=None, cap=None, lamp=None, tone=None, kind="std", sub=None):
        self.action, self.label, self.cap, self.lamp = action, label, cap, lamp
        self.tone, self.kind, self.sub = tone, kind, sub

    def _text(self):
        return self.cap or self.label

    def _dims(self, b):
        ks = b.d["key"]
        if b.flat:
            base = {"std": b.z((28, 18), (24, 16)), "wide": b.z((34, 18), (30, 16)),
                    "pad": b.z((40, 26), (34, 22)), "small": b.z((22, 18), (20, 16))}
            kw, kh = base[self.kind]
            fs = b.z(8.5, 8) if self.kind != "pad" else b.z(9, 8.5)
            need = b.text_w(self._text() or "", fs) + b.z(12, 8)
            if self.sub and self.kind == "pad":
                need = max(need, len(self.sub) * 8 * .62 + b.z(10, 6))
            return max(kw, round(need)), kh
        dims = ks.get("dims", {})
        base = {"std": b.z((28, 16), (24, 16)), "wide": b.z((34, 16), (30, 16)),
                "pad": b.z((38, 24), (34, 24)), "small": b.z((22, 16), (22, 16))}
        kw, kh = dims.get(self.kind, {}).get(b.fmt, base[self.kind])
        if ks.get("legend_in") and self.cap:
            fs = ks.get("cap_size", {}).get(self.kind, 8 if self.kind != "pad" else b.z(9, 8.5))
            need = b.text_w(self.cap, fs) * (1.0 if ks.get("cap_font") is None else 1.08) + b.z(10, 8)
            if ks.get("lit") == "dot" and self.lamp is not None:
                need += b.z(8, 6)
            if self.sub and self.kind == "pad":
                need = max(need, len(self.sub) * b.z(8.5, 8) * .62 + b.z(10, 6))
            kw = max(kw, round(need))
        return kw, kh

    def _led(self, b):
        return self.lamp is not None and not b.flat and b.d["key"].get("lit", "led") == "led"

    def _below(self, b):
        ks = b.d["key"]
        if b.flat:
            return self.label if (self.label and self.cap) else None
        if ks.get("legend_in"):
            return self.label if (self.label and self.cap) else None
        return self.label or self.cap

    def size(self, b):
        kw, kh = self._dims(b)
        below = self._below(b)
        w = max(kw, b.text_w(below) if below else 0)
        h = kh + (5 if self._led(b) else 0) + ((3 + b.label) if below else 0)
        return w, h

    def draw(self, b, x, y, w, h):
        d, ks = b.d, b.d["key"]
        kw, kh = self._dims(b)
        nw, nh = self.size(b)
        y0 = y + (h - nh) / 2
        if self._led(b):
            b.add(lamp_html(b, x + w / 2, y0 + 1.5, self.lamp, self._lampc(b), 3.5))
            y0 += 5
        kx = x + (w - kw) / 2
        if b.flat:
            self._flat(b, kx, y0, kw, kh)
            return
        face, ink = ks["face"], ks["ink"]
        if self.kind == "pad" and ks.get("pad_face"):
            face, ink = ks["pad_face"], ks.get("pad_ink", ink)
        tone = self.tone
        if tone == "stop":
            face, ink = d.get("stop", "#c8322a"), d.get("stop_ink", "#ffffff")
        elif tone == "accent":
            face, ink = d["accent"], ks.get("accent_ink", "#ffffff")
        elif tone:
            face, ink = tone, ("#ffffff" if lum(tone) < .55 else "#161616")
        style = ks["style"]
        lit = ks.get("lit", "led")
        on = bool(self.lamp)
        # Precision parts: shallow travel and tight radii read as studio gear, not toys.
        rad = min(ks.get("radius", 2.5), 2.5)
        depth = min(ks.get("depth", 2), 1.5)
        if style == "membrane":
            bg = face
            sh = f"inset 0 0 0 1px {lift(face, -.3)}"
        elif style == "outline":
            bg = face if not (on and lit == "fill") else d["accent"]
            sh = f"inset 0 0 0 1.2px {ks.get('edge', d['ink'])}"
        elif style == "glass":
            bg = (f"linear-gradient(180deg, {rgba('#ffffff', .10)}, transparent 45%), "
                  f"radial-gradient(ellipse at 50% 60%, {lift(face, .08)}, {face})")
            sh = f"inset 0 0 0 1px rgba(0,0,0,.6), 0 0 0 {b.z(2, 1.5)}px {ks.get('bezel', '#0c0c0c')}, 0 1px 0 {b.z(2, 1.5)}px rgba(255,255,255,.08)"
        elif style == "chrome":
            bg = "linear-gradient(180deg, #fafafa, #c9cbce 40%, #a7aaae 60%, #d9dbdd)"
            if tone:
                bg = f"linear-gradient(180deg, {lift(face, .3)}, {face} 50%, {lift(face, -.2)})"
            sh = f"0 {depth}px 0 #5d6064, 0 {depth + 1}px {depth + 2}px rgba(0,0,0,.4), inset 0 1px 0 #fff"
        else:  # 'cap' moulded plastic or 'rubber'
            gloss = .22 if style == "cap" else .1
            top = lift(face, .12 if style == "cap" else .06)
            bg = f"linear-gradient(180deg, {top}, {face} 46%, {lift(face, -.07)})"
            side = ks.get("side", lift(face, -.42))
            sh = (f"0 {depth}px 0 {side}, 0 {depth + .5}px {depth + 1}px rgba(0,0,0,.32), "
                  f"inset 0 1px 0 rgba(255,255,255,{gloss}), inset 0 -1px 0 rgba(0,0,0,.12)")
        if on and lit == "fill" and style != "outline":
            glow = ks.get("glow", d["lamp"])
            bg = (f"linear-gradient(180deg, {rgba('#ffffff', .22)}, transparent 50%), "
                  f"radial-gradient(ellipse at 50% 55%, {lift(glow, .35)}, {glow} 70%, {lift(glow, -.15)})")
            sh += f", 0 0 {b.z(6, 4)}px {rgba(glow, .55)}"
            ink = ks.get("glow_ink", "#1b1206")
        b.add(f'<button aria-label="{esc(self.label or self.cap or self.action)}" aria-pressed="{"true" if on else "false"}" '
              f'style="position:absolute; left:{kx:.1f}px; top:{y0:.1f}px; width:{kw}px; height:{kh}px; box-sizing:border-box; '
              f'border:0; border-radius:{rad}px; background:{bg}; box-shadow:{sh}; padding:0"></button>')
        if lit == "bar" and self.lamp is not None:
            col = self._lampc(b)
            bw = kw * .5
            if on:
                css = f"background:{col}; box-shadow:0 0 4px {rgba(col, .8)}"
            else:
                css = f"background:{d.get('lamp_off', mix(col, '#000000', .7))}"
            b.add(f'<span aria-hidden="true" style="position:absolute; left:{kx + (kw - bw) / 2:.1f}px; top:{y0 + 3:.1f}px; width:{bw:.1f}px; height:2px; border-radius:1px; {css}"></span>')
        if lit == "dot" and self.lamp is not None:
            b.add(lamp_html(b, kx + kw - 5, y0 + 5, self.lamp, self._lampc(b), 3.5))
        if ks.get("legend_in") and self.cap:
            fs = ks.get("cap_size", {}).get(self.kind, 8 if self.kind != "pad" else b.z(9, 8.5))
            ty = y0 + (kh - fs) / 2 + (1 if lit == "bar" and self.lamp is not None else 0)
            if self.sub and self.kind == "pad":
                ty = y0 + kh * .14
            shift = -3 if (lit == "dot" and self.lamp is not None) else 0
            b.text(kx + kw / 2 + shift, ty, self.cap, fs, ink, ks.get("cap_weight", 700), font=ks.get("cap_font", d["font"]),
                   case=ks.get("cap_case", d["case"]), ls=ks.get("cap_track", "0.04em"))
            if self.sub and self.kind == "pad":
                ss = 8
                b.text(kx + kw / 2, y0 + kh - ss - 2.5, self.sub, ss, rgba(ink, .72) if ink.startswith("#") else ink, 500,
                       font=d["mono"], case="none", ls="0")
        below = self._below(b)
        if below:
            b.text(kx + kw / 2, y0 + kh + 3, below)
        b.cell("button", self.action, kx, y0, kw, kh)

    def _lampc(self, b):
        if self.tone == "stop":
            return b.d.get("stop_lamp", "#ff3b2f")
        return b.d["lamp"]


def _flat_key(self, b, kx, y0, kw, kh):
    """A software button: flat, a hairline edge, the accent when it is on."""
    d = b.d
    on = bool(self.lamp)
    face, ink, edge = d["well"], d["ink"], d["line2"]
    stripe = None
    if self.tone == "stop":
        face, ink, edge = d.get("stop", "#c8322a"), d.get("stop_ink", "#ffffff"), d.get("stop", "#c8322a")
    elif self.tone == "accent" or on:
        face = edge = d.get("on", d["accent"])
        ink = d.get("on_ink", "#ffffff" if lum(face) < .55 else "#141414")
    elif self.tone:
        stripe = self.tone
    if self.lamp is False:
        ink = d["dim"]
    b.add(f'<button aria-label="{esc(self.label or self.cap or self.action)}" aria-pressed="{"true" if on else "false"}" '
          f'style="position:absolute; left:{kx:.1f}px; top:{y0:.1f}px; width:{kw}px; height:{kh}px; box-sizing:border-box; '
          f'border:1px solid {edge}; border-radius:{d.get("key_r", 2)}px; background:{face}; padding:0"></button>')
    if stripe:
        b.add(f'<span aria-hidden="true" style="position:absolute; left:{kx + 1:.1f}px; top:{y0 + 1:.1f}px; width:{kw - 2}px; height:2px; background:{stripe}"></span>')
    text = self._text()
    if text:
        fs = b.z(8.5, 8) if self.kind != "pad" else b.z(9, 8.5)
        ty = y0 + (kh - fs) / 2 if not (self.sub and self.kind == "pad") else y0 + kh * .16
        b.text(kx + kw / 2, ty, text, fs, ink, 600, case=d["key"].get("cap_case", d["case"]), ls="0.04em")
        if self.sub and self.kind == "pad":
            b.text(kx + kw / 2, y0 + kh - 8 - 3, self.sub, 8, rgba(ink, .7) if ink.startswith("#") else ink, 500,
                   font=d["mono"], case="none", ls="0")
    below = self._below(b)
    if below:
        b.text(kx + kw / 2, y0 + kh + 3, below)
    b.cell("button", self.action, kx, y0, kw, kh)


Key._flat = _flat_key


def _as_key(self):
    stop = getattr(self, "color", "") == "#cf3028" or self.label == "stop"
    return Key(self.action, None, self.label, self.on if (self.on or not stop) else None, "stop" if stop else None)


class Toggle(N):
    """A bat-handle toggle in a hex nut. on: lever up."""

    def __init__(self, action, label, on=True):
        self.action, self.label, self.on = action, label, on

    def size(self, b):
        if b.flat:
            return _as_key(self).size(b)
        s = 18
        return max(s, b.text_w(self.label)), s + 3 + b.label

    def draw(self, b, x, y, w, h):
        if b.flat:
            return _as_key(self).draw(b, x, y, w, h)
        s = 18
        _, nh = self.size(b)
        y0 = y + (h - nh) / 2
        cx = x + w / 2
        c = s / 2
        uid = b.uid("t")
        up = -1 if self.on else 1
        hexp = " ".join("%.2f,%.2f" % _pt(c, c, s * .34, a) for a in range(0, 360, 60))
        b.add(f'<svg aria-hidden="true" width="{s}" height="{s}" style="position:absolute; left:{cx - c:.1f}px; top:{y0:.1f}px; overflow:visible">'
              f'<defs><linearGradient id="{uid}" x1="0" x2="1"><stop offset="0" stop-color="#8a8d91"/><stop offset=".45" stop-color="#f6f7f8"/><stop offset="1" stop-color="#7a7d81"/></linearGradient>'
              f'<radialGradient id="{uid}n" cx="35%" cy="30%"><stop offset="0" stop-color="#e9eaec"/><stop offset="1" stop-color="#6f7276"/></radialGradient></defs>'
              f'<polygon points="{hexp}" fill="url(#{uid}n)" stroke="rgba(0,0,0,.5)" stroke-width=".6"/>'
              f'<circle cx="{c}" cy="{c}" r="{s * .17:.2f}" fill="#2a2b2d"/>'
              f'<g style="filter: drop-shadow(1px 2px 1.2px rgba(0,0,0,.5))">'
              f'<path d="M{c - s * .07:.2f} {c:.2f} L{c - s * .11:.2f} {c + up * s * .48:.2f} L{c + s * .11:.2f} {c + up * s * .48:.2f} L{c + s * .07:.2f} {c:.2f}Z" fill="url(#{uid})"/>'
              f'<ellipse cx="{c}" cy="{c + up * s * .48:.2f}" rx="{s * .13:.2f}" ry="{s * .07:.2f}" fill="#e8e9eb"/></g></svg>')
        b.add(f'<button role="switch" aria-label="{esc(self.label)}" aria-checked="{"true" if self.on else "false"}" '
              f'style="position:absolute; left:{cx - c:.1f}px; top:{y0:.1f}px; width:{s}px; height:{s}px; border:0; background:none; padding:0"></button>')
        b.text(cx, y0 + s + b.z(4, 3), self.label)
        b.cell("button", self.action, cx - c, y0, s, s)


class Pilot(N):
    """A 22 mm industrial push button: chrome bezel, coloured lens."""

    def __init__(self, action, label, color, on=False, mushroom=False):
        self.action, self.label, self.color, self.on, self.mush = action, label, color, on, mushroom

    def size(self, b):
        if b.flat:
            return _as_key(self).size(b)
        s = b.z(22, 22) if not self.mush else b.z(26, 26)
        return max(s, b.text_w(self.label)), s + b.z(4, 3) + b.label

    def draw(self, b, x, y, w, h):
        if b.flat:
            return _as_key(self).draw(b, x, y, w, h)
        s = b.z(22, 22) if not self.mush else b.z(26, 26)
        _, nh = self.size(b)
        y0 = y + (h - nh) / 2
        cx = x + w / 2
        col = self.color
        lens = (f"radial-gradient(circle at 40% 35%, #ffffff 0 8%, {lift(col, .35)} 30%, {col} 70%, {lift(col, -.2)})" if self.on else
                f"radial-gradient(circle at 38% 32%, {lift(col, .25)}, {col} 55%, {lift(col, -.38)})")
        glow = f", 0 0 {b.z(8, 6)}px {rgba(col, .55)}" if self.on else ""
        inner = s * (.76 if not self.mush else .84)
        b.add(f'<span aria-hidden="true" style="position:absolute; left:{cx - s / 2:.1f}px; top:{y0:.1f}px; width:{s}px; height:{s}px; border-radius:50%; '
              f'background:conic-gradient(from 200deg, #f2f3f4, #8e9196, #e6e7e9, #6d7075, #f2f3f4); box-shadow:0 2px 3px rgba(0,0,0,.45), inset 0 0 0 1px rgba(0,0,0,.35)"></span>')
        b.add(f'<button aria-label="{esc(self.label)}" aria-pressed="{"true" if self.on else "false"}" style="position:absolute; left:{cx - inner / 2:.1f}px; '
              f'top:{y0 + (s - inner) / 2:.1f}px; width:{inner:.1f}px; height:{inner:.1f}px; border:0; padding:0; border-radius:50%; background:{lens}; '
              f'box-shadow:inset 0 -2px 3px rgba(0,0,0,.35), inset 0 1px 1px rgba(255,255,255,.4){glow}"></button>')
        b.text(cx, y0 + s + b.z(4, 3), self.label)
        b.cell("button", self.action, cx - inner / 2, y0 + (s - inner) / 2, inner, inner)


class Fader(N):
    """A long-throw fader. horizontal for slide."""

    def __init__(self, action, label, frac, length=None, scale=None, horizontal=False, cap=None):
        self.action, self.label, self.frac, self.length = action, label, frac, length
        self.scale, self.horiz, self.cap = scale, horizontal, cap

    def _len(self, b):
        return self.length or b.z(64, 60)

    def _cap(self, b):
        if b.flat:
            return b.z(18, 16), 8
        cw, ch = b.d.get("fader", {}).get("cap", b.z((16, 24), (14, 20)))
        return min(cw, 13), min(ch, 18)

    def size(self, b):
        L = self._len(b)
        cw, ch = self._cap(b)
        sw = 8 if self.scale else 0
        if self.horiz:
            return L + ch, cw + (b.z(4, 3) + b.label if self.label else 0)
        lw = b.text_w(self.label) if self.label else 0
        return max(cw + 2 * sw, lw), L + ch + (b.z(4, 3) + b.label if self.label else 0)

    def draw(self, b, x, y, w, h):
        d = b.d
        fs = d.get("fader", {})
        L = self._len(b)
        cw, ch = self._cap(b)
        nw, nh = self.size(b)
        ink = d.get("scale_ink", d["dim"])
        slot = fs.get("slot", "#0a0a0a")
        capc = self.cap or fs.get("face", "#1d1d1d")
        line = fs.get("line", "#f4f1e8")
        style = fs.get("style", "block")
        if b.flat:
            return self._flat(b, x, y, w, h)
        if style == "chrome":
            capbg = "linear-gradient(180deg, #8d9095, #f1f2f3 22%, #b8bbbf 50%, #e9eaec 78%, #7b7e83)"
        else:
            capbg = (f"linear-gradient(180deg, {lift(capc, .2)}, {capc} 18%, {lift(capc, -.1)} 48%, "
                     f"{lift(capc, .12)} 52%, {capc} 82%, {lift(capc, -.25)})")
        if self.horiz:
            x0 = x + (w - nw) / 2 + ch / 2
            yc = y + (h - nh) / 2 + cw / 2
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{x0:.1f}px; top:{yc - 2:.1f}px; width:{L}px; height:4px; border-radius:2px; '
                  f'background:{slot}; box-shadow:inset 0 1px 2px rgba(0,0,0,.8), 0 1px 0 rgba(255,255,255,.12)"></div>')
            for i in range(11):
                tx = x0 + L * i / 10
                b.add(f'<div aria-hidden="true" style="position:absolute; left:{tx - .5:.1f}px; top:{yc - cw / 2 - 1:.1f}px; width:1px; height:{3 if i % 5 else 5}px; background:{ink}"></div>')
            px_ = x0 + L * self.frac
            b.add(f'<div aria-hidden="true" style="position:absolute; left:{px_ - ch / 2:.1f}px; top:{yc - cw / 2:.1f}px; width:{ch}px; height:{cw}px; border-radius:2px; '
                  f'background:{capbg.replace("180deg", "90deg")}; box-shadow:0 2px 3px rgba(0,0,0,.45)"></div>'
                  f'<div aria-hidden="true" style="position:absolute; left:{px_ - 1:.1f}px; top:{yc - cw / 2 + 2:.1f}px; width:2px; height:{cw - 4}px; background:{line}"></div>')
            if self.label:
                b.text(x0 + L / 2, yc + cw / 2 + b.z(5, 3), self.label)
            b.add(f'<div role="slider" aria-label="{esc(self.label or self.action)}" aria-valuenow="{round(self.frac * 100)}" tabindex="0" '
                  f'style="position:absolute; left:{x0 - ch / 2:.1f}px; top:{yc - cw / 2:.1f}px; width:{L + ch}px; height:{cw}px"></div>')
            b.cell("slide", self.action, x0 - ch / 2, yc - cw / 2, L + ch, cw)
            return
        cx = x + w / 2
        y0 = y + (h - nh) / 2 + ch / 2
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{cx - 2:.1f}px; top:{y0 - 2:.1f}px; width:4px; height:{L + 4}px; border-radius:2px; '
              f'background:{slot}; box-shadow:inset 0 1px 2px rgba(0,0,0,.85), 1px 0 0 rgba(255,255,255,.10)"></div>')
        if self.scale:
            for i in range(11):
                ty = y0 + L * i / 10
                long_ = i % 5 == 0
                tl = 4 if long_ else 2.5
                for side in (-1, 1):
                    xx = cx + side * (cw / 2 + 2) - (tl if side < 0 else 0)
                    b.add(f'<div aria-hidden="true" style="position:absolute; left:{xx:.1f}px; top:{ty - .5:.1f}px; width:{tl}px; height:1px; background:{ink}"></div>')
        py = y0 + L * (1 - self.frac)
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{cx - cw / 2:.1f}px; top:{py - ch / 2:.1f}px; width:{cw}px; height:{ch}px; border-radius:{fs.get("radius", 2)}px; '
              f'background:{capbg}; box-shadow:0 {b.z(3, 2)}px {b.z(4, 3)}px rgba(0,0,0,.5), inset 0 0 0 .5px rgba(0,0,0,.6)"></div>'
              f'<div aria-hidden="true" style="position:absolute; left:{cx - cw / 2 + 2:.1f}px; top:{py - 1:.1f}px; width:{cw - 4}px; height:2px; background:{line}"></div>')
        if self.label:
            b.text(cx, y0 + L + ch / 2 + b.z(4, 3), self.label)
        b.add(f'<div role="slider" aria-orientation="vertical" aria-label="{esc(self.label or self.action)}" aria-valuenow="{round(self.frac * 100)}" tabindex="0" '
              f'style="position:absolute; left:{cx - cw / 2:.1f}px; top:{y0 - ch / 2:.1f}px; width:{cw}px; height:{L + ch}px"></div>')
        b.cell("fader", self.action, cx - cw / 2, y0 - ch / 2, cw, L + ch)


def _flat_fader(self, b, x, y, w, h):
    d = b.d
    L = self._len(b)
    cw, ch = self._cap(b)
    nw, nh = self.size(b)
    acc = d.get("fader_color", d["accent"])
    if self.horiz:
        x0 = x + (w - nw) / 2 + ch / 2
        yc = y + (h - nh) / 2 + cw / 2
        px_ = x0 + L * self.frac
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{x0:.1f}px; top:{yc - 1.5:.1f}px; width:{L}px; height:3px; background:{d["line2"]}"></div>'
              f'<div aria-hidden="true" style="position:absolute; left:{x0:.1f}px; top:{yc - 1.5:.1f}px; width:{L * self.frac:.1f}px; height:3px; background:{acc}"></div>'
              f'<div aria-hidden="true" style="position:absolute; left:{px_ - ch / 2:.1f}px; top:{yc - cw / 2:.1f}px; width:{ch}px; height:{cw}px; box-sizing:border-box; '
              f'border-radius:1.5px; background:{d["fader_cap"]}; border:1px solid {d["line2"]}"></div>')
        if self.label:
            b.text(x0 + L / 2, yc + cw / 2 + b.z(5, 3), self.label)
        b.add(f'<div role="slider" aria-label="{esc(self.label or self.action)}" aria-valuenow="{round(self.frac * 100)}" tabindex="0" '
              f'style="position:absolute; left:{x0 - ch / 2:.1f}px; top:{yc - cw / 2:.1f}px; width:{L + ch}px; height:{cw}px"></div>')
        b.cell("slide", self.action, x0 - ch / 2, yc - cw / 2, L + ch, cw)
        return
    cx = x + w / 2
    y0 = y + (h - nh) / 2 + ch / 2
    py = y0 + L * (1 - self.frac)
    out = [f'<div aria-hidden="true" style="position:absolute; left:{cx - 1.5:.1f}px; top:{y0:.1f}px; width:3px; height:{L}px; background:{d["line2"]}"></div>',
           f'<div aria-hidden="true" style="position:absolute; left:{cx - 1.5:.1f}px; top:{py:.1f}px; width:3px; height:{y0 + L - py:.1f}px; background:{acc}"></div>']
    if self.scale:
        for i in range(0, 11, 2):
            ty = y0 + L * i / 10
            tl = 4 if i % 10 == 0 else 2.5
            out.append(f'<div aria-hidden="true" style="position:absolute; left:{cx + cw / 2 + 2:.1f}px; top:{ty - .5:.1f}px; width:{tl}px; height:1px; background:{d["line2"]}"></div>')
    out.append(f'<div aria-hidden="true" style="position:absolute; left:{cx - cw / 2:.1f}px; top:{py - ch / 2:.1f}px; width:{cw}px; height:{ch}px; box-sizing:border-box; '
               f'border-radius:1.5px; background:{d["fader_cap"]}; border:1px solid {d["line2"]}"></div>'
               f'<div aria-hidden="true" style="position:absolute; left:{cx - cw / 2 + 3:.1f}px; top:{py - .5:.1f}px; width:{cw - 6}px; height:1px; background:{d["ink"]}"></div>')
    b.add("".join(out))
    if self.label:
        b.text(cx, y0 + L + ch / 2 + b.z(4, 3), self.label)
    b.add(f'<div role="slider" aria-orientation="vertical" aria-label="{esc(self.label or self.action)}" aria-valuenow="{round(self.frac * 100)}" tabindex="0" '
          f'style="position:absolute; left:{cx - cw / 2:.1f}px; top:{y0 - ch / 2:.1f}px; width:{cw}px; height:{L + ch}px"></div>')
    b.cell("fader", self.action, cx - cw / 2, y0 - ch / 2, cw, L + ch)


Fader._flat = _flat_fader


class Jacks(N):
    """Patch points: the panel is a plan of the signal."""

    def __init__(self, labels, colors=None):
        self.labels, self.colors = labels, colors

    def size(self, b):
        s = b.z(14, 12)
        each = max(s, max(b.text_w(l) for l in self.labels))
        return each * len(self.labels) + b.z(10, 6) * (len(self.labels) - 1), s + b.z(4, 3) + b.label

    def draw(self, b, x, y, w, h):
        s = b.z(14, 12)
        nw, nh = self.size(b)
        n = len(self.labels)
        each = (nw - b.z(10, 6) * (n - 1)) / n
        x0 = x + (w - nw) / 2
        y0 = y + (h - nh) / 2
        for i, lab in enumerate(self.labels):
            cx = x0 + i * (each + b.z(10, 6)) + each / 2
            ring = (self.colors or [None] * n)[i] or "#b9bcc0"
            b.add(f'<span aria-hidden="true" style="position:absolute; left:{cx - s / 2:.1f}px; top:{y0:.1f}px; width:{s}px; height:{s}px; border-radius:50%; '
                  f'background:radial-gradient(circle, #050505 0 30%, {lift(ring, -.3)} 34%, {ring} 52%, {lift(ring, .3)} 70%, {lift(ring, -.35)}); '
                  f'box-shadow:0 1px 2px rgba(0,0,0,.5)"></span>')
            b.text(cx, y0 + s + b.z(4, 3), lab)


class Custom(N):
    """A fixed-size drawing: fn(b, x, y, w, h) draws into its rect."""

    def __init__(self, w, h, fn, grow=0, stretch=False, kind=None, action=""):
        self.w, self.h, self.fn, self.grow, self.stretch, self.kind, self.action = w, h, fn, grow, stretch, kind, action

    def size(self, b):
        return self.w, self.h

    def draw(self, b, x, y, w, h):
        self.fn(b, x, y, w, h)
        if self.kind:
            b.cell(self.kind, self.action, x, y, w, h)


# ------------------------------------------------------------------ meters

def vu(b, x, y, w, h, frac, label="VU", face=None, ink=None, red=None):
    d = b.d
    face = face or (d["well"] if b.flat else d.get("vu_face", "#f1e6c6"))
    ink = ink or (d["dim"] if b.flat else "#1d1b16")
    red = red or (d.get("stop", "#c23a22") if b.flat else "#c23a22")
    uid = b.uid("v")
    bez = d["line"] if b.flat else d.get("vu_bezel", "#0f0f0f")
    if b.flat:
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; box-sizing:border-box; '
              f'border-radius:3px; border:1px solid {d["line"]}; background:{face}"></div>')
    else:
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; box-sizing:border-box; '
          f'border-radius:{b.z(3, 2)}px; background:{bez}; box-shadow:inset 0 1px 0 rgba(255,255,255,.12), 0 1px 0 rgba(255,255,255,.08), 0 2px 4px rgba(0,0,0,.4)"></div>')
    i = b.z(4, 3) if not b.flat else 1
    fw, fh = w - 2 * i, h - 2 * i
    cx, cy = fw / 2, fh * 1.18
    R = min(fw * .56, fh * 0.98)
    ticks = [(-20, 0), (-10, .22), (-7, .34), (-5, .45), (-3, .58), (-1, .70), (0, .76), (1, .82), (2, .89), (3, 1.0)]
    a0, a1 = -46, 46
    out = [f'<svg width="{fw:.1f}" height="{fh:.1f}" style="position:absolute; left:{x + i:.1f}px; top:{y + i:.1f}px; border-radius:{b.z(2, 1.5)}px; overflow:hidden" aria-hidden="true">'
           f'<defs><radialGradient id="{uid}" cx="50%" cy="85%" r="90%"><stop offset="0" stop-color="{lift(face, .12)}"/><stop offset="1" stop-color="{lift(face, -.08)}"/></radialGradient></defs>'
           f'<rect width="{fw:.1f}" height="{fh:.1f}" fill="{face if b.flat else f"url(#{uid})"}"/>'
           f'<path d="{_arc(cx, cy, R, a0, a0 + (a1 - a0) * .76)}" fill="none" stroke="{ink}" stroke-width="1"/>'
           f'<path d="{_arc(cx, cy, R, a0 + (a1 - a0) * .76, a1)}" fill="none" stroke="{red}" stroke-width="{b.z(3, 2.2)}"/>']
    for v, t in ticks:
        a = a0 + (a1 - a0) * t
        x1, y1 = _pt(cx, cy, R, a)
        x2, y2 = _pt(cx, cy, R + (b.z(6, 4) if v in (-20, -10, -5, 0, 3) else b.z(3.5, 2.5)), a)
        out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{red if v > 0 else ink}" stroke-width="1"/>')
    na = a0 + (a1 - a0) * frac
    x1, y1 = _pt(cx, cy, R * .25, na)
    x2, y2 = _pt(cx, cy, R + b.z(5, 3), na)
    out.append(f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{d["ink"] if b.flat else "#141414"}" stroke-width="1.1"/>'
               + ("" if b.flat else f'<rect width="{fw:.1f}" height="{fh * .45:.1f}" fill="rgba(255,255,255,.08)"/>') + '</svg>')
    b.add("".join(out))
    ns = 8
    if w >= b.z(96, 78):
        for v, t in ((-20, 0), (-10, .22), (-5, .45), (0, .76), (3, 1.0)):
            a = a0 + (a1 - a0) * t
            px_, py_ = _pt(cx, cy, R + b.z(13, 10), a)
            if py_ - ns / 2 > 1 and 9 < px_ < fw - 9:
                b.text(x + i + px_, y + i + py_ - ns / 2, f"+{v}" if v > 0 else str(v), ns, red if v > 0 else ink, 500,
                       font=d["mono"], ls="0", case="none")
    if label and fh > 34:
        b.text(x + i + fw / 2, y + i + fh - ns - b.z(6, 4), label, ns, ink, 700, font=d["font"], ls="0.12em", case="upper")


def ladder(b, x, y, w, h, levels, labels=None, vertical=True, peak=True):
    """Fixed-zone LED ladder: zones sit on the channel, the level only lights them."""
    d = b.d
    lm = d.get("ladder", {})
    on = lm.get("on", ["#38d46a", "#f2c230", "#ff4433"])
    off_k = lm.get("off", .78)
    bg = d["well"] if b.flat else lm.get("bg", "#070707")
    flat = b.flat
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; border-radius:2px; box-sizing:border-box; '
          f'background:{bg}; {"border:1px solid " + d["line"] if flat else "box-shadow:inset 0 1px 3px rgba(0,0,0,.9), 0 1px 0 rgba(255,255,255,.08)"}"></div>')
    n_ch = len(levels)
    pad = 3
    lab_w = 0
    if labels and not vertical:
        lab_w = max(b.text_w(l, 8, True) for l in labels) + 6
    out = []
    if vertical:
        cw = (w - 2 * pad - (n_ch - 1) * 2) / n_ch
        n = max(8, int((h - 2 * pad) / 4.2))
        sh = (h - 2 * pad - (n - 1) * 1.2) / n
        for c, lv in enumerate(levels):
            for i in range(n):
                f = (i + .5) / n
                zone = 0 if f < .7 else (1 if f < .88 else 2)
                lit = f <= lv or (peak and abs(f - min(1, lv + .1)) < .5 / n)
                col = on[zone] if lit else (rgba(d["ink"], .10) if flat else mix(on[zone], "#000000", off_k))
                gy = y + h - pad - (i + 1) * sh - i * 1.2
                out.append(f'<span style="position:absolute; left:{x + pad + c * (cw + 2):.1f}px; top:{gy:.1f}px; width:{cw:.1f}px; height:{sh:.1f}px; '
                           f'background:{col}; border-radius:.5px{"; box-shadow:0 0 3px " + rgba(on[zone], .6) if lit and not flat else ""}"></span>')
    else:
        rh = (h - 2 * pad - (n_ch - 1) * 3) / n_ch
        n = max(10, int((w - 2 * pad - lab_w) / 5.2))
        sw = (w - 2 * pad - lab_w - (n - 1) * 1.5) / n
        for c, lv in enumerate(levels):
            ry = y + pad + c * (rh + 3)
            if labels:
                b.text(x + pad + 1, ry + (rh - 8) / 2, labels[c], 8, lm.get("label", "#8d8d8d"), 600, "start", font=d["mono"], ls="0", case="upper")
            for i in range(n):
                f = (i + .5) / n
                zone = 0 if f < .7 else (1 if f < .88 else 2)
                lit = f <= lv or (peak and abs(f - min(1, lv + .12)) < .5 / n)
                col = on[zone] if lit else (rgba(d["ink"], .10) if flat else mix(on[zone], "#000000", off_k))
                out.append(f'<span style="position:absolute; left:{x + pad + lab_w + i * (sw + 1.5):.1f}px; top:{ry:.1f}px; width:{sw:.1f}px; height:{rh:.1f}px; '
                           f'background:{col}; border-radius:.5px{"; box-shadow:0 0 3px " + rgba(on[zone], .55) if lit and not flat else ""}"></span>')
    b.add('<div aria-hidden="true">' + "".join(out) + "</div>")


# ------------------------------------------------------------------ keyboard

WHITE = ["C", "D", "E", "F", "G", "A", "B"]
BLACK_AFTER = {"C": "Db", "D": "Eb", "F": "Gb", "G": "Ab", "A": "Bb"}


def piano(b, x, y, w, h, held, first=3, whites=None, colors=None):
    d = b.d
    kb = d.get("piano", {})
    whites = whites or (22 if not b.live else 15)
    gap = 1.2
    kw = (w - gap * (whites - 1)) / whites
    hot = colors or [d["accent"]] * 4
    out = [f'<div role="img" aria-label="Keyboard holding {esc(" ".join(held))}" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{w:.1f}px; height:{h:.1f}px; '
           f'background:{d["line2"] if b.flat else kb.get("bed", "#0b0b0b")}; {"" if b.flat else "box-shadow:inset 0 2px 3px rgba(0,0,0,.7)"}">']
    blacks = []
    ivory = kb.get("white", "#efece4")
    ebony = kb.get("black", "#161616")
    for i in range(whites):
        name = WHITE[i % 7]
        octave = first + i // 7
        note = f"{name}{octave}"
        kx = i * (kw + gap)
        if note in held:
            col = hot[held.index(note) % len(hot)]
            bg = col if b.flat else f"linear-gradient(180deg, {lift(col, -.08)}, {col} 70%, {lift(col, -.12)})"
        else:
            bg = ivory if b.flat else f"linear-gradient(180deg, {lift(ivory, -.10)}, {ivory} 12%, {ivory} 88%, {lift(ivory, -.14)})"
        out.append(f'<span style="position:absolute; left:{kx:.1f}px; top:0; width:{kw:.1f}px; height:{h:.1f}px; background:{bg}; border-radius:0 0 1.5px 1.5px"></span>')
        if name in BLACK_AFTER and i < whites - 1:
            bn = f"{BLACK_AFTER[name]}{octave}"
            bw = kw * .58
            bx = kx + kw + gap / 2 - bw / 2
            if bn in held:
                col = hot[held.index(bn) % len(hot)]
                bbg = col if b.flat else f"linear-gradient(180deg, {lift(col, -.25)}, {col} 80%, {lift(col, .15)})"
            else:
                bbg = ebony if b.flat else f"linear-gradient(180deg, #000, {ebony} 15%, {lift(ebony, .12)} 86%, {lift(ebony, -.4)})"
            blacks.append(f'<span style="position:absolute; left:{bx:.1f}px; top:0; width:{bw:.1f}px; height:{h * .62:.1f}px; background:{bbg}; '
                          f'border-radius:0 0 1.5px 1.5px{"" if b.flat else "; box-shadow:0 1px 2px rgba(0,0,0,.6)"}"></span>')
    out += blacks
    out.append("</div>")
    b.add("".join(out))
    # Name only the C keys, below the bed, so the keys stay clean.
    for i in range(0, whites, 7):
        if y + h + b.z(3, 2) + 8 <= b.h - 2:
            b.text(x + i * (kw + gap) + kw / 2, y + h + b.z(3, 2), f"C{first + i // 7}", 8, d["dim"], 500, font=d["mono"], ls="0", case="none")


# ------------------------------------------------------------------ frame

def frame(b):
    """Panel finish and its few ornaments. Returns the inner rect."""
    d = b.d
    w, h = b.w, b.h
    orn = [] if b.flat else d.get("ornaments", [])
    inset_x = inset_y = b.z(10, 6)
    parts = []
    if "cheeks" in orn:
        cw = b.z(14, 9)
        for side, x in (("left", 0), ("right", w - cw)):
            parts.append(f'<div aria-hidden="true" style="position:absolute; left:{x}px; top:0; width:{cw}px; height:{h}px; background:{wood(d.get("wood", "#5a3720"))}; '
                         f'box-shadow:inset {"-" if side == "left" else ""}1px 0 0 rgba(0,0,0,.55), inset {"" if side == "left" else "-"}1px 0 0 rgba(255,220,180,.12)"></div>')
        inset_x = cw + b.z(10, 6)
    if "ears" in orn:
        ew = b.z(18, 12)
        for x in (0, w - ew):
            holes = "".join(
                f'<span style="position:absolute; left:{ew / 2 - b.z(5, 3.5):.1f}px; top:{yy:.1f}px; width:{b.z(10, 7)}px; height:{b.z(6, 5)}px; border-radius:3px; '
                f'background:#050505; box-shadow:inset 0 1px 2px #000, 0 1px 0 rgba(255,255,255,.12)"></span>'
                for yy in (b.z(14, 10), h - b.z(20, 15)))
            parts.append(f'<div aria-hidden="true" style="position:absolute; left:{x}px; top:0; width:{ew}px; height:{h}px; background:{surface(d.get("ear", lift(d["panel"], .04)), "brushed")}; '
                         f'box-shadow:inset {"-1px" if x == 0 else "1px"} 0 0 rgba(0,0,0,.6)">{holes}</div>')
        inset_x = ew + b.z(8, 5)
    if "screws" in orn:
        s = b.z(9, 7)
        o = b.z(6, 4) if "cheeks" not in orn and "ears" not in orn else 0
        if o:
            for i, (sx, sy) in enumerate(((o, o), (w - o - s, o), (o, h - o - s), (w - o - s, h - o - s))):
                a = (17, -38, 64, 8)[i]
                parts.append(f'<span aria-hidden="true" style="position:absolute; left:{sx}px; top:{sy}px; width:{s}px; height:{s}px; border-radius:50%; '
                             f'background:radial-gradient(circle at 35% 30%, #f3f3f1, {d.get("screw", "#9d9f9f")} 55%, #4d4e4f); box-shadow:0 1px 1px rgba(0,0,0,.45)">'
                             f'<span style="position:absolute; left:1.5px; right:1.5px; top:{s / 2 - .6:.1f}px; height:1.2px; background:rgba(0,0,0,.55); transform:rotate({a}deg)"></span></span>')
            inset_x = max(inset_x, b.z(16, 12))
    if "trim" in orn:
        i = b.z(6, 4)
        parts.append(f'<div aria-hidden="true" style="position:absolute; left:{i}px; top:{i}px; right:{i}px; bottom:{i}px; border:1px solid {d.get("trim", "#c59c56")}; '
                     f'border-radius:{b.z(4, 3)}px; box-shadow:inset 0 0 0 1px rgba(0,0,0,.35), 0 0 0 1px rgba(0,0,0,.25)"></div>')
        inset_x, inset_y = max(inset_x, b.z(14, 10)), max(inset_y, b.z(12, 9))
    if "stripe" in orn:
        parts.append(f'<div aria-hidden="true" style="position:absolute; left:0; top:0; width:{w}px; height:{b.z(4, 3)}px; background:{d.get("stripe", d["accent"])}"></div>')
    inset_x = d.get("inset_x", {}).get(b.fmt, inset_x)
    inset_y = d.get("inset_y", {}).get(b.fmt, inset_y)
    return "".join(parts), (inset_x, inset_y, w - 2 * inset_x, h - 2 * inset_y)

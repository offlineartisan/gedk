"""Layouts by archetype, at plugin scale.

A flat editor is as wide as its row of sections, under a full-width display; a
hardware editor is at least 560x260 and stacks controls two or three deep. A
Live body is 169 px high. Controls never stretch. Signal flows left to right. Importance is size, at most
three knob sizes. Each knob prints its name and its value, as in a Live device.
"""
from studio import Col, Custom, Fader, Gap, Jacks, Key, Knob, Pilot, Row, Sect, Toggle, ladder, piano, vu
import screens as S

HELD = ["F4", "C5", "Db5", "Ab5"]
PARTS = [("drums", "drums", .82, True, "−1.8"), ("bass", "bass", .70, True, "−3.1"),
         ("keys", "keys", 0.0, False, "−inf"), ("guitar", "gtr", .64, True, "−4.0")]


class Kit:
    """Controls for one board. Sizes come from the board, so one call serves both formats."""

    def __init__(self, b):
        self.b, self.d, self.live = b, b.d, b.live
        self.switch = b.d.get("switch", "key")
        self.g = b.z(6, 4)      # between controls in a section
        self.sg = b.sgap        # between sections
        # Hardware sections hold two or three tiers of controls. A flat editor
        # reads left to right in one or two tiers under a full-width display.
        self.stack = not (b.flat and not b.live)

    # ---------------------------------------------------------- primitives
    def group(self, i):
        g = self.d["key"].get("groups")
        return g[i] if g else None

    def key(self, action, cap, on=None, kind="std", tone=None, label=None, sub=None):
        return Key(action, label, cap, on, tone, kind, sub)

    def sw(self, action, cap, on=None, kind="std", tone=None, label=None):
        """A latching function: the direction's switch, or a key with a lamp."""
        if self.switch == "toggle" and on is not None:
            return Toggle(action, label or cap, on)
        if self.switch == "pilot":
            col = "#2fa84f" if on is not None else "#d8d6cf"
            return Pilot(action, label or cap, col, bool(on))
        return Key(action, label, cap, on, tone, kind)

    def knob(self, action, label, frac, size="main", i=None, value=None, **kw):
        caps = self.d["knob"].get("caps")
        cap = caps[i % len(caps)] if (caps and i is not None) else None
        return Knob(action, label, frac, size, cap=cap, value=value, **kw)

    def row(self, *kids, **kw):
        kw.setdefault("gap", self.g)
        return Row(*kids, **kw)

    def col(self, *kids, **kw):
        kw.setdefault("gap", self.g)
        return Col(*kids, **kw)

    def sects(self, *kids, **kw):
        """Sections side by side at one gap, all the same height."""
        kw.setdefault("gap", self.sg)
        kw.setdefault("stretch", True)
        kids = [k for k in kids if k is not None]
        if not self.live:
            # A natural-size editor: sections share the spare width in proportion.
            for sec in kids:
                if isinstance(sec, Sect) and not sec.grow:
                    sec.grow = sec.size(self.b)[0] if self.b.flat else 1
        if (self.live and self.d["legend"] in ("rule", "center", "none") and kids
                and not isinstance(kids[0], Sect) and all(isinstance(k, Sect) for k in kids[1:])):
            # Printed rules have no box to fill: the display keeps the full height and
            # the sections sit together in the middle of the device, titles aligned.
            body = Row(*kids[1:], gap=kw["gap"], stretch=False, grow=1)
            for sec in kids[1:]:
                sec.stretch = True
            return Row(kids[0], body, gap=kw["gap"], stretch=kw["stretch"], grow=kw.get("grow", 0))
        return Row(*kids, **kw)

    def grid(self, items, cols, **kw):
        rows = [self.row(*items[i:i + cols], align=kw.get("align", "center")) for i in range(0, len(items), cols)]
        return rows[0] if len(rows) == 1 else self.col(*rows, align=kw.get("align", "start"))

    # ---------------------------------------------------------- shared parts
    def stop(self, kind="std"):
        if self.switch == "pilot":
            return Pilot("play", "stop", "#cf3028", False, mushroom=True)
        return Key("play", None, "stop", None, "stop", kind)

    def tap(self, kind="std", tone=None):
        if self.switch == "pilot":
            return Pilot("tap", "tap", "#f2b33b", True)
        return self.key("tap", "tap", True, kind, tone)

    def plain(self, action, cap, kind="std", tone=None):
        if self.switch == "pilot":
            return Pilot(action, cap, "#d8d6cf", False)
        return self.key(action, cap, None, kind, tone)

    def wav(self, kind="std", tone=None):
        return self.plain("wav", "wav", kind, tone)

    def undo(self, kind="std", tone=None):
        return self.plain("undo", "undo", kind, tone)

    def out(self, undo=False, kind="std", tone=None, across=False):
        parts = [self.stop(kind)] + ([self.undo(kind, tone)] if undo else []) + [self.wav(kind, tone)]
        if self.switch == "pilot" and not self.live:
            across = True  # 22 mm buttons sit in a row, as on a control station
        return (self.row if across else self.col)(*parts)

    # ---------------------------------------------------------- spool
    def div_knob(self, size="hero"):
        if self.b.flat:
            return Knob("delay", "delay", 1.0, size, value="1/4")
        return Knob("delay", "delay", 1.0, size, detents=["1/8", "1/8·", "1/4"])

    def div_keys(self, kind="std", tone=None):
        return [self.key("1", "1/8", False, kind, tone), self.key("2", "1/8·", False, kind, tone),
                self.key("3", "1/4", True, kind, tone)]

    def sources(self, kind="std", tone=None):
        if self.switch in ("toggle", "pilot"):
            return [self.sw("source", "guitar", False), self.sw("echo", "echo", True)]
        return [self.key("keys", "keys", True, kind, tone), self.key("guitar", "gtr", False, kind, tone),
                self.key("echo", "echo", True, kind, tone)]

    def repeats(self, size="main", i=0):
        return self.knob("repeats", "repeats", .44, size, i, "44%")

    def mix(self, size="main", i=1):
        return self.knob("mix", "mix", .64, size, i, "64%")

    def tempo(self, size="trim", i=2, frac=.46):
        return self.knob("tempo", "tempo", frac, size, i, "120")

    def source_block(self, stack=None):
        s = self.sources()
        stack = self.stack if stack is None else stack
        if self.b.flat and not stack:
            return self.row(*s, gap=2)
        if len(s) == 2:
            return (self.col if stack else self.row)(*s)
        if stack:
            return self.col(*s)
        return self.col(self.row(s[0], s[1]), s[2], align="start")

    def time_block(self, hero=True):
        if self.b.flat:
            # Software delays sync by note value: the division is a switch row,
            # the time knob reads the note, tap and tempo sit beside it.
            if self.live:
                return self.col(self.row(*self.div_keys(), gap=2),
                                self.row(self.div_knob("main"), self.tempo(), gap=10), self.tap("wide"))
            return self.col(self.row(self.row(*self.div_keys(), gap=2), self.tap()),
                            self.row(self.div_knob("hero" if hero else "main"), self.tempo("main"), gap=self.b.z(14, 8), align="end"))
        if self.stack:
            return self.col(self.div_knob("hero" if hero else "main"), self.row(self.tap(), self.tempo()))
        return self.row(self.div_knob("hero" if hero else "main"), self.col(self.tap(), self.tempo()))

    def echo_block(self):
        return (self.col if self.stack else self.row)(self.repeats(), self.mix())

    # ---------------------------------------------------------- voicing
    def chords(self, kind="pad", tone=None):
        names = [("I", "Dbmaj7"), ("vi", "Bbm7"), ("ii", "Ebm7"), ("V", "Ab7")]
        return [Key(str(i + 1), None, deg, i == 0, tone, kind, sub if kind == "pad" else None)
                for i, (deg, sub) in enumerate(names)]

    def inv_keys(self, kind="std", tone=None):
        return [self.key("root", "root", None, kind, tone), self.key("invert-", "inv −", None, kind, tone),
                self.key("invert+", "inv +", None, kind, tone)]

    def shape(self, kind="std", tone=None):
        return [self.sw("spread", "spread", True, kind, tone), self.sw("arp", "arp", True, kind, tone)]

    def inv_knob(self, size="hero"):
        if self.b.flat:
            return Knob("invert", "inversion", 1 / 3, size, value="1st")
        return Knob("invert", "inversion", 1 / 3, size, detents=["root", "1st", "2nd", "3rd"])

    def keyk(self, size="trim", i=0):
        return self.knob("key", "key", .08, size, i, "Db")

    def chord_block(self, cols=None, kind="pad"):
        cols = cols or (2 if self.stack else 4)
        return self.grid(self.chords(kind), cols)

    def voice_block(self, hero="main"):
        shape = self.shape()
        if self.stack or self.switch == "pilot":
            return self.col(self.inv_knob(hero), self.row(*shape))
        return self.row(self.inv_knob(hero), self.col(*shape))

    def pitch_block(self):
        return (self.col if self.stack else self.row)(self.keyk(), self.tempo(frac=.4, i=1))

    # ---------------------------------------------------------- calltime
    def sections(self, kind="pad", tone=None, full=True):
        out = [Key("1", None, "verse", False, tone, kind), Key("2", None, "chorus", True, tone, kind),
               Key("3", None, "bridge", False, tone, kind), Key("4", None, "outro", False, tone, kind)]
        if full:
            out.append(Key("0", None, "full", False, tone, kind))
        return out

    def section_block(self, kind=None, cols=3):
        kind = kind or ("std" if self.live else "pad")
        return self.grid(self.sections(kind), cols)

    def part_knobs(self, size="main"):
        return [self.knob(p, lab, v, size, i, val) for i, (p, lab, v, _, val) in enumerate(PARTS)]

    def mutes(self, kind="std", tone=None):
        return [self.sw(p, lab, on, kind, tone) for p, lab, _, on, _ in PARTS]

    def part_faders(self, length=None, label=True):
        return [Fader(p, lab if label else None, v, length, scale=True) for p, lab, v, _, _ in PARTS]

    def arrange(self, kind="std", tone=None):
        return [self.sw("click", "click", False, kind, tone), self.sw("count", "count", True, kind, tone)]

    def parts_block(self, size=None):
        size = size or ("trim" if self.live else "main")
        return self.row(*self.part_knobs(size))

    # ---------------------------------------------------------- readouts
    def screen(self, inst, w, h, grow=0, stretch=False):
        fn = None
        if self.d.get("flap"):
            fn = S.flapboard
        elif self.d.get("dial"):
            fn = S.arch_dial
        elif self.d.get("crt"):
            fn = S.crt
        return S.Screen(inst, w, h, grow, stretch, draw=fn)

    def meter(self, h, levels=(.62, .48), labels=("in", "echo"), vu_w=None):
        kind = self.d.get("meter", "ladder")
        if kind == "none":
            return None
        if kind == "vu":
            w = vu_w or self.b.z(112, 84)
            return Custom(w, min(h, self.b.z(78, h)), lambda b, x, y, ww, hh: vu(b, x, y, ww, hh, .58, "VU"), 0, kind="vu", action="out", stretch=self.live)
        n = len(levels)
        width = n * self.b.z(7, 6) + (n - 1) * 2 + 6
        return Custom(width, h, lambda b, x, y, ww, hh: ladder(b, x, y, ww, hh, list(levels), None, True), 0, stretch=True)

    def piano(self, h):
        lab = self.b.z(11, 10)  # octave names under the keys
        return Custom(10, h + lab, lambda b, x, y, w, hh: piano(b, x, y, w, hh - lab, HELD, colors=self.d.get("voice_colors")), 0, stretch=True)


def lead(k, inst, w):
    """Live: the display over the held notes, at the full height of the device."""
    return k.col(k.screen(inst, w, 40, grow=1, stretch=True), k.piano(22), stretch=True)


def DH(b):
    """Display height on a window: tall enough for a head, the value and a meta line."""
    return 76


def LW(b, inst):
    """Display width on a Live device."""
    return {"spool": 136, "voicing": 150, "calltime": 144}[inst]


def top_row(k, inst, h, *extra):
    """The display takes the room the controls leave, across and down."""
    return k.row(k.screen(inst, 150, h, grow=1, stretch=True), *extra, gap=k.sg, stretch=True, grow=1, align="start")


def window(k, top, *rows):
    top.grow, top.stretch = 1, True
    for r in rows:
        r.stretch = True
    return k.col(top, *rows, gap=k.sg)


def meter_levels(inst):
    return {"spool": (.62, .48), "voicing": (.55, .52, .5, .46), "calltime": (.82, .70, 0, .64)}[inst]


def control_sections(k, inst, names=None):
    """The instrument's sections in signal order, each two or three controls deep."""
    n = names or {}
    if inst == "spool":
        return [Sect(n.get("time", "time"), k.time_block()), Sect("echo", k.echo_block()),
                Sect(n.get("source", "source"), k.source_block()), Sect("out", k.out())]
    if inst == "voicing":
        return [Sect("chord", k.col(k.chord_block(), k.row(*k.inv_keys()[1:]))), Sect("voice", k.voice_block()),
                Sect("pitch", k.pitch_block()), Sect("out", k.out(undo=True))]
    sec = k.col(k.row(*k.sections("pad")[:3]), k.row(*k.sections("pad")[3:]), k.row(*k.arrange()), align="start")
    return [Sect("section", sec), Sect("parts", k.col(k.parts_block("main"), k.row(*k.mutes()))), Sect("out", k.out(undo=True))]


def live_device(k, inst, lead_node, names=None):
    """A Live device: the display, then sections stacked three controls deep to fill 169 px."""
    return k.sects(lead_node, *control_sections(k, inst, names))


def editor(k, inst, top, names=None, extra=()):
    """A plugin editor: the display across the top, the control sections under it."""
    return window(k, top, *extra, k.sects(*control_sections(k, inst, names)))


# ------------------------------------------------------------------ archetypes

def strip(b, inst):
    """A synth strip: display and meter above, sections in signal order below."""
    k = Kit(b)
    if b.live:
        return live_device(k, inst, lead(k, inst, LW(b, inst)) if inst == "voicing" else k.screen(inst, LW(b, inst), 0, stretch=True))
    m = k.meter(DH(b), meter_levels(inst))
    return editor(k, inst, top_row(k, inst, DH(b), m), extra=(k.piano(22),) if inst == "voicing" else ())


def keys(b, inst):
    """Drum-machine plan: display and knobs above, one row of colour-grouped keys."""
    k = Kit(b)
    if inst == "spool":
        knobs = [k.repeats("hero" if not b.live else "main"), k.mix(), k.tempo()]
        groups = [("tap", [k.tap(tone=k.group(0))]), ("division", k.div_keys(tone=k.group(1))),
                  ("source", k.sources(tone=k.group(2))), ("out", [k.stop(), k.wav(tone=k.group(3))])]
    elif inst == "voicing":
        knobs = [k.keyk("main", 0), k.tempo("main", 1, .4)]
        groups = [("chord", k.chords("std", k.group(0))), ("inversion", k.inv_keys(tone=k.group(1))),
                  ("shape", k.shape(tone=k.group(2))), ("out", [k.stop(), k.undo(tone=k.group(3)), k.wav(tone=k.group(3))])]
    else:
        knobs = k.part_knobs("main" if not b.live else "trim")
        groups = [("section", k.sections("std", k.group(0))), ("count", k.arrange(tone=k.group(1))),
                  ("out", [k.stop(), k.undo(tone=k.group(2)), k.wav(tone=k.group(2))])]
    keyrow = k.sects(*[Sect(t, k.row(*ks)) for t, ks in groups], stretch=True)
    knob_sect = Sect({"spool": "echo", "voicing": "pitch", "calltime": "level"}[inst], k.row(*knobs, gap=b.z(10, 6), align="end"))
    if b.live:
        if inst == "voicing":
            return k.sects(lead(k, inst, LW(b, inst)), Sect("chord", k.grid(groups[0][1], 2)),
                           Sect("inversion", k.col(*groups[1][1])), Sect("shape", k.col(*groups[2][1])),
                           Sect("pitch", k.col(*knobs)), Sect("out", k.col(*groups[3][1])))
        top = k.sects(k.screen(inst, LW(b, inst), 10, grow=1, stretch=True), knob_sect, grow=1)
        return k.col(top, keyrow, gap=k.sg)
    rows = [top_row(k, inst, DH(b), knob_sect)]
    if inst == "voicing":
        rows.append(k.piano(24))
    rows.append(keyrow)
    return window(k, *rows)


def deck(b, inst):
    """A display across the top, one row of sections under it."""
    k = Kit(b)
    m = k.meter(DH(b), meter_levels(inst))
    if inst == "spool":
        if b.live:
            return live_device(k, inst, k.screen(inst, LW(b, inst) + 20, 0, stretch=True))
        return editor(k, inst, top_row(k, inst, DH(b), m), {"time": "division"})
    if inst == "voicing":
        if b.live:
            return live_device(k, inst, lead(k, inst, LW(b, inst) + 20))
        return editor(k, inst, top_row(k, inst, DH(b), m), extra=(k.piano(22),))
    if b.live:
        return live_device(k, inst, k.screen(inst, LW(b, inst) + 20, 0, stretch=True))
    return editor(k, inst, top_row(k, inst, DH(b), m))


def flight_face(inst):
    """Gauges and annunciators replace the text readout on the flight deck."""
    def draw(b, _inst, x, y, w, h, st):
        pad = b.z(7, 5)
        gs = min(h - 2 * pad, b.z(76, 58))
        g = {"spool": [("delay", "500", .5), ("rep", "44%", .44)],
             "voicing": [("inv", "1", 1 / 3), ("bpm", "120", .4)],
             "calltime": [("bar", "02.2", .31), ("bpm", "120", .4)]}[inst]
        n = 2 if w > 2 * gs + 3 * pad + b.z(60, 40) else 1
        for i in range(n):
            S.gauge(b, x + pad + i * (gs + pad), y + (h - gs) / 2, gs, *g[i], st)
        ax = x + pad + n * (gs + pad)
        tiles = {"spool": [("1/4", "g"), ("tap", "w"), ("echo", "g"), ("keys", "g"), ("gtr", "o"), ("wav", "o")],
                 "voicing": [("I", "g"), ("vi", "o"), ("ii", "o"), ("V", "o"), ("spread", "g"), ("arp", "g")],
                 "calltime": [("chorus", "g"), ("next", "a"), ("mute", "a"), ("count", "g"), ("click", "o"), ("full", "o")]}[inst]
        aw = x + w - pad - ax
        if aw > 50:
            S.annunciator(b, ax + 3, y + pad + 3, aw - 6, h - 2 * pad - 6, tiles, 2)
    return draw


def instrument(b, inst):
    """Bench layout: the display on the left at full height, function blocks on the right."""
    k = Kit(b)
    face = flight_face(inst) if b.d.get("gauges") else (S.crt if b.d.get("crt") else None)
    sw = 210 if not b.live else LW(b, inst)
    if b.d.get("gauges"):
        sw += b.z(90, 30)
    scr = S.Screen(inst, sw, 0, stretch=True, draw=face)
    if b.live:
        return live_device(k, inst, scr, {"source": "route"})
    if inst == "spool":
        right = k.col(k.sects(Sect("time", k.time_block()), Sect("echo", k.echo_block()), grow=1),
                      k.sects(Sect("route", k.row(*k.sources())), Sect("out", k.out(across=True)), grow=1),
                      gap=k.sg, stretch=True)
        return k.sects(scr, right)
    if inst == "voicing":
        right = k.col(k.sects(Sect("chord", k.chord_block()), Sect("pitch", k.pitch_block()), grow=1),
                      k.sects(Sect("voice", k.row(k.inv_knob("main"), k.row(*k.shape()))), Sect("out", k.out(undo=True, across=True)), grow=1),
                      gap=k.sg, stretch=True)
        return k.col(k.sects(scr, right, grow=1), k.piano(24), gap=k.sg)
    right = k.col(k.sects(Sect("section", k.section_block("pad", 5)), grow=1),
                  k.sects(Sect("parts", k.parts_block()), Sect("arrange", k.col(*k.arrange())), Sect("out", k.out(undo=True)), grow=1),
                  gap=k.sg, stretch=True)
    return k.sects(scr, right)


def grid(b, inst):
    """Alignment is the structure: display and a row of knobs above, function keys below."""
    k = Kit(b)
    te = b.d["knob"].get("caps") is not None and b.d["legend"] == "none" and b.d["key"].get("lit") == "dot"
    if inst == "spool":
        knobs = [k.repeats("hero" if not te else "main", 0), k.mix("main", 1), k.knob("delay", "delay", 1.0, "main", 2, "1/4"), k.tempo("trim" if not te else "main", 3)]
        groups = [[k.tap()], k.div_keys(), k.sources(), [k.stop(), k.wav()]]
    elif inst == "voicing":
        knobs = [k.knob("invert", "inversion", 1 / 3, "hero" if not te else "main", 0, "1st"), k.knob("chord", "chord", 0, "main", 1, "I"),
                 k.tempo("main", 2, .4), k.keyk("trim" if not te else "main", 3)]
        groups = [k.chords("std"), k.inv_keys(), k.shape(), [k.stop(), k.undo(), k.wav()]]
    else:
        knobs = k.part_knobs("main")
        groups = [k.sections("std"), k.arrange(), [k.stop(), k.undo(), k.wav()]]
    if b.live:
        knobs = [Knob(n.action, n.label, n.frac, "main" if n.sz == "hero" else n.sz if n.sz == "trim" else "trim", cap=n.cap, value=n.value) for n in knobs]
    keyrow = k.row(*[k.row(*g, gap=b.z(4, 3)) for g in groups], gap=b.z(12, 8))
    if b.d["legend"] != "none":
        keyrow = Sect("function" if inst != "calltime" else "song", keyrow)
    knobrow = k.row(*knobs, gap=b.z(12, 6), align="end") if b.live else k.grid(knobs, 2, align="end")
    if b.live:
        top = k.row(k.screen(inst, 120, 10, grow=1, stretch=True), knobrow, gap=k.sg + 4, stretch=True, grow=1)
        return k.col(top, keyrow, gap=k.sg, stretch=True)
    rows = [k.row(k.screen(inst, 150, DH(b), grow=1, stretch=True), knobrow, gap=b.z(14, 8), stretch=True, grow=1)]
    if inst == "voicing":
        rows.append(k.piano(24))
    keyrow.stretch = True
    rows.append(keyrow)
    return k.col(*rows, gap=b.z(10, 6))


def console(b, inst):
    """Meter bridge on top; channel strips below, master last."""
    k = Kit(b)
    fl = b.z(100, 62)
    vu_w, vu_h = b.z(96, 0), b.z(62, 0)
    if b.live:
        scr = k.screen(inst, LW(b, inst), 0, stretch=True)
        if inst == "calltime":
            sec = k.col(k.row(*k.sections("pad")[:3]), k.row(*k.sections("pad")[3:]), k.row(*k.arrange()), align="start")
            return k.sects(scr, *[Sect(lab, Fader(p, None, v, fl + 18, scale=True)) for p, lab, v, _, _ in PARTS],
                           Sect("section", sec), Sect("out", k.out(undo=True)))
        if inst == "spool":
            return k.sects(scr, Sect("time", k.col(k.row(*k.div_keys()), k.row(k.tap(), k.tempo(), align="end"))),
                           Sect("rep", Fader("repeats", None, .44, fl + 18, scale=True)), Sect("mix", Fader("mix", None, .64, fl + 18, scale=True)),
                           Sect("out", k.out()))
        return k.sects(lead(k, inst, LW(b, inst)), Sect("chord", k.col(k.chord_block(), k.row(*k.inv_keys()[1:]))),
                       Sect("voice", k.voice_block()), Sect("key", Fader("key", None, .08, fl + 18, scale=True)),
                       Sect("tempo", Fader("tempo", None, .4, fl + 18, scale=True)), Sect("out", k.out(undo=True)))
    if inst == "calltime":
        bridge = k.row(k.screen(inst, 150, vu_h, grow=1, stretch=True),
                       *[Custom(vu_w, vu_h, (lambda f: lambda b_, x, y, w, h: vu(b_, x, y, w, h, f, "VU"))(f), kind="vu", action=p)
                         for p, f in (("drums", .62), ("guitar", .5))], gap=k.sg, stretch=True)
        strips = [Sect(lab, k.col(k.sw(p, "mute", on), Fader(p, None, v, fl, scale=True))) for p, lab, v, on, _ in PARTS]
        master = Sect("master", k.col(k.grid(k.sections("std"), 2), k.row(*k.arrange())), grow=1)
        return window(k, bridge, k.sects(*strips, master, Sect("out", k.out(undo=True))))
    if inst == "spool":
        bridge = k.row(Custom(vu_w, vu_h, lambda b_, x, y, w, h: vu(b_, x, y, w, h, .62, "input"), kind="vu", action="in"),
                       Custom(vu_w, vu_h, lambda b_, x, y, w, h: vu(b_, x, y, w, h, .5, "echo"), kind="vu", action="out"),
                       k.screen(inst, 150, vu_h, grow=1, stretch=True), gap=k.sg, stretch=True)
        strips = [Sect("time", k.col(k.row(*k.div_keys()), k.row(k.tap(), k.tempo()))),
                  Sect("repeats", Fader("repeats", None, .44, fl, scale=True)),
                  Sect("mix", Fader("mix", None, .64, fl, scale=True)),
                  Sect("source", k.col(*k.sources()), grow=1),
                  Sect("master", k.out())]
        return window(k, bridge, k.sects(*strips))
    bridge = k.row(k.screen(inst, 150, vu_h, grow=1, stretch=True),
                   Custom(vu_w, vu_h, lambda b_, x, y, w, h: vu(b_, x, y, w, h, .55, "out"), kind="vu", action="out"), gap=k.sg, stretch=True)
    strips = [Sect("chord", k.grid(k.chords("std"), 2)),
              Sect("inversion", k.col(k.inv_knob("main"), k.row(*k.inv_keys()[1:]))),
              Sect("shape", k.col(*k.shape(), k.inv_keys()[0]), grow=1),
              Sect("key", Fader("key", None, .08, fl, scale=True)),
              Sect("tempo", Fader("tempo", None, .4, fl, scale=True)),
              Sect("master", k.out(undo=True))]
    return window(k, bridge, k.piano(22), k.sects(*strips))


def modular(b, inst):
    """Modules side by side, each headed by the colour band of its job."""
    k = Kit(b)
    bands = b.d["bands"]
    fl = b.z(110, 64)

    def mod(i, title, child, grow=0):
        return Sect(title, child, grow=grow, band=bands[i % len(bands)])

    if inst == "spool":
        if b.live:
            return k.sects(mod(0, "in", k.col(Jacks(["in"], [bands[0]]), *k.sources()[:2])),
                           mod(1, "time", k.col(k.div_knob("main"), k.row(k.tap(), Jacks(["clk"], [bands[1]])))),
                           mod(2, "feedback", k.row(Fader("repeats", "rep", .44, fl), Fader("mix", "mix", .64, fl))),
                           mod(3, "out", k.col(k.screen(inst, 112, 70), k.row(k.stop(), k.wav())), grow=1), gap=3)
        return k.sects(mod(0, "input", k.col(Jacks(["in"], [bands[0]]), *k.sources())),
                       mod(1, "clock", k.col(k.div_knob("hero"), k.row(k.tap(), k.tempo()))),
                       mod(2, "feedback", k.row(Fader("repeats", "repeats", .44, fl, scale=True), Fader("mix", "mix", .64, fl, scale=True))),
                       mod(3, "output", k.col(k.screen(inst, 168, 86, grow=1, stretch=True), k.row(Jacks(["out"], [bands[3]]), k.stop(), k.wav()), stretch=True, grow=1), grow=1), gap=4)
    if inst == "voicing":
        if b.live:
            return k.sects(mod(0, "chord", k.grid(k.chords("pad"), 2)),
                           mod(1, "voice", k.col(k.screen(inst, 132, 70), k.piano(22)), grow=1),
                           mod(2, "shape", k.col(k.row(*k.inv_keys()[1:]), k.row(*k.shape()))),
                           mod(3, "out", k.out(undo=True)), gap=3)
        return k.sects(mod(0, "chord", k.grid(k.chords("pad"), 2)),
                       mod(1, "voicing", k.col(k.screen(inst, 190, 74, grow=1, stretch=True), k.piano(20), k.row(*k.inv_keys()), stretch=True, grow=1), grow=1),
                       mod(2, "shape", k.col(k.inv_knob("main"), k.row(*k.shape()))),
                       mod(3, "clock", k.row(Fader("key", "key", .08, fl), Fader("tempo", "tempo", .4, fl))),
                       mod(4, "out", k.col(Jacks(["out"], [bands[4]]), k.stop(), k.undo(), k.wav())), gap=4)
    if b.live:
        return k.sects(mod(0, "section", k.section_block()),
                       mod(1, "song", k.screen(inst, 132, 0, stretch=True), grow=1),
                       mod(2, "mix", k.row(*[Fader(p, lab[:3], v, fl) for p, lab, v, _, _ in PARTS], gap=4)),
                       mod(3, "out", k.out()), gap=3)
    return k.sects(mod(0, "section", k.grid(k.sections("pad"), 2)),
                   mod(1, "song", k.col(k.screen(inst, 180, 96, grow=1, stretch=True), k.row(*k.arrange(), Jacks(["clk"], [bands[1]])), stretch=True, grow=1), grow=1),
                   mod(2, "mix", k.row(*[Fader(p, lab, v, fl, scale=True) for p, lab, v, _, _ in PARTS], gap=4)),
                   mod(3, "out", k.col(Jacks(["out"], [bands[3]]), k.stop(), k.undo(), k.wav())), gap=4)


def rack(b, inst):
    """A rack unit: display and ladders, then dense sections, numerals on the main knob."""
    k = Kit(b)
    lv = meter_levels(inst)
    if b.live:
        scr = k.row(k.screen(inst, LW(b, inst), 0, stretch=True), k.meter(10, lv), gap=4, stretch=True)
        return live_device(k, inst, lead(k, inst, LW(b, inst)) if inst == "voicing" else scr, {"source": "route"})
    top = top_row(k, inst, DH(b) - 10, k.meter(DH(b) - 10, lv))
    return editor(k, inst, top, {"time": "time", "source": "route"}, extra=(k.piano(22),) if inst == "voicing" else ())


ARCHETYPES = dict(strip=strip, keys=keys, deck=deck, instrument=instrument, grid=grid, console=console, modular=modular, rack=rack)

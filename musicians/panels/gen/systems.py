"""Twenty directions. Each starts from one reference object: its palette, print,
display and a layout archetype that follows how that kind of instrument is
organised. Sixteen are drawn as flat software instruments; four stay hardware.
"""


def rgba_hex(c, a):
    c = c.lstrip("#")
    return f"rgba({int(c[0:2], 16)},{int(c[2:4], 16)},{int(c[4:6], 16)},{a})"


def system(slug, id, name, guide, colors, **tokens):
    d = dict(slug=slug, id=id, name=name, guide=guide, colors=colors,
             mono="'IBM Plex Mono', monospace", case="upper", track="0.10em", weight=600, em=0.6,
             legend="rule", ornaments=[], stop="#c8322a", stop_ink="#ffffff")
    d.update(tokens)
    d.setdefault("line", rgba_hex(d["ink"], .26))
    d.setdefault("dim", d["ink"])
    return d


SYSTEMS = [
    system(
        "moog", "studio-heritage-v1", "Studio Heritage",
        "Black anodised panel in walnut cheeks: skirted knobs with machined inserts, white rocker caps, amber jewel lamps, a cream VU.",
        ["#161513", "#efe9dc", "#e6a13c"],
        arch="strip", panel="#171614", tex="brushed", ink="#efe9dc", dim="#a7a194", accent="#e6a13c", lamp="#ffae2e",
        font="'Barlow Semi Condensed', sans-serif", track="0.12em", em=.56, legend="center",
        ornaments=["cheeks"], wood="#6b4226",
        knob=dict(style="skirt", body="#101010", cap="#202020", insert=True, flutes=32, scale="ticks"),
        key=dict(style="cap", face="#e8e3d6", ink="#1b1a17", side="#8c877b", lit="led", radius=2, depth=3),
        screen=dict(kind="paper", bg=("#f3e8c9", "#e2d3ad"), fg="#201b14", dim="#7d6c52", hot="#b8341f", frame="#0b0b0a"),
        meter="vu", vu_face="#f3e8c9",
    ),
    system(
        "roland", "japanese-industrial-v1", "Japanese Industrial",
        "Flat graphite software panel: a red seven-segment readout, arc knobs, one row of buttons grouped by colour stripes.",
        ["#1d1f23", "#eeeadd", "#ff5a22"],
        arch="keys", panel="#25272b", tex="enamel", ink="#eeeadd", dim="#a2a29b", accent="#ff5a22", lamp="#ff3b1f",
        font="'Archivo Narrow', sans-serif", track="0.08em", em=.52, legend="rule",
        knob=dict(style="skirt", body="#141516", cap="#2a2b2e", flutes=24, scale="ticks"),
        key=dict(style="rubber", face="#d9d4c6", ink="#1d1d1b", side="#77736a", lit="led", radius=2, depth=2,
                 groups=["#ff5a22", "#f1a33a", "#efe9da", "#efe9da"]),
        screen=dict(kind="led"), meter="ladder",
    ),
    system(
        "yamaha", "studio-digital-v1", "Studio Digital",
        "Flat dark steel software panel: a yellow-green LCD readout, teal arc knobs, flat buttons that fill teal when engaged.",
        ["#202021", "#c3cf6b", "#389b8d"],
        arch="deck", panel="#262627", tex="brushed", ink="#e6e4dc", dim="#93918a", accent="#389b8d", lamp="#ff4326",
        font="'Archivo', sans-serif", track="0.06em", em=.6, legend="rule",
        knob=dict(style="skirt", body="#151516", cap="#2c2c2e", flutes=20, scale="ticks"),
        key=dict(style="membrane", face="#cfc8b3", ink="#1f1e1a", lit="dot", legend_in=True, radius=1,
                 groups=["#389b8d", "#8d3b3e", "#cfc8b3", "#cfc8b3"]),
        fader=dict(style="block", face="#d9d4c4", line="#1b1b1b", cap=(22, 26)),
        screen=dict(kind="lcd"), meter="ladder",
    ),
    system(
        "te", "scandinavian-portable-v1", "Scandinavian Portable",
        "Flat light-grey software panel on a strict grid: a black OLED, four colour-coded arc knobs, flat keys, lowercase mono print.",
        ["#d8d8d2", "#2f6fd6", "#f05626"],
        arch="grid", panel="#d6d6d0", tex="stone", ink="#1e1e1d", dim="#6c6c67", accent="#f05626", lamp="#f05626",
        font="'IBM Plex Mono', monospace", case="lower", track="0em", weight=500, em=.62, legend="none",
        ornaments=["screws"], screw="#b9b9b3",
        knob=dict(style="flat", cap="#f2f1ec", pointer="dot", pointer_color="#1e1e1d", scale="none",
                  caps=["#2f6fd6", "#2aa36b", "#efeeea", "#f05626"]),
        key=dict(style="cap", face="#efeee9", ink="#1e1e1d", side="#a4a49e", lit="dot", legend_in=True, radius=3.5, depth=2.5,
                 cap_font="'IBM Plex Mono', monospace", cap_case="lower", cap_weight=500, cap_track="0em"),
        screen=dict(kind="oled", hot="#f05626", case="lower", meta_case="lower"), meter="ladder", stop="#f05626",
    ),
    system(
        "buchla", "west-coast-modular-v1", "West Coast Modular",
        "Cream modules in a dark case, each headed by a colour band for its job: slide pots, black knobs, banana jacks, a teal VFD.",
        ["#eae1cc", "#2c9c97", "#e6822a"],
        arch="modular", panel="#1a1918", tex="enamel", ink="#1d1c19", dim="#615b4f", accent="#2c9c97", lamp="#ff5b2e",
        font="'Archivo', sans-serif", track="0.08em", em=.6, legend="band", module="#ebe2cd", line="rgba(29,28,25,.22)",
        knob=dict(style="skirt", body="#151515", cap="#1f1f1f", flutes=18, scale="ticks"),
        key=dict(style="membrane", face="#cdbf9f", ink="#1d1c19", lit="led", radius=2, legend_in=True),
        fader=dict(style="block", face="#1b1b1b", line="#f2ead8", cap=(16, 24)),
        bands=["#2c9c97", "#e6822a", "#d9a92b", "#c2412f", "#3c6fb2"],
        screen=dict(kind="vfd"), meter="ladder",
    ),
    system(
        "broadcast-desk", "broadcast-desk-v1", "Broadcast Desk",
        "Olive-slate console: cream VUs over channel strips with long faders, square caps with a lit slit, grey dot-scaled knobs.",
        ["#4e5949", "#f0ece0", "#e69d38"],
        arch="console", panel="#4d5848", tex="enamel", ink="#f0ece0", dim="#c9c6b8", accent="#e69d38", lamp="#ffb038",
        font="'Barlow Condensed', sans-serif", track="0.10em", em=.5, legend="frame",
        knob=dict(style="fluted", body="#1b1d1b", cap="#cdc8b8", cap_r=.5, flutes=14, pointer_color="#1b1d1b", scale="dots"),
        key=dict(style="cap", face="#dcd6c4", ink="#21221e", side="#7d7a6c", lit="bar", radius=1.5, depth=2, legend_in=True),
        fader=dict(style="block", face="#1c1d1b", line="#f0ece0", cap=(20, 30)),
        screen=dict(kind="led", fg="#ffad33", dim="#4a2c0c"), meter="vu", vu_face="#f2ead0",
    ),
    system(
        "rational-hifi", "rational-hifi-v1", "Rational Hi-Fi",
        "Flat warm-white software panel: a black slot display, mint arc knobs, one row of flat function buttons.",
        ["#eceae3", "#262626", "#2a9b74"],
        arch="grid", panel="#ebe9e2", tex="enamel", ink="#222324", dim="#77756f", accent="#2a9b74", lamp="#2fbf8a",
        font="'Inter Tight', sans-serif", case="lower", track="0.01em", weight=500, em=.55, legend="none",
        knob=dict(style="flat", cap="#f7f6f2", pointer="dot", pointer_color="#222324", scale="ticks", shadow=.28),
        key=dict(style="cap", face="#f6f5f0", ink="#222324", side="#bdbab1", lit="led", radius=1.5, depth=1.5),
        screen=dict(kind="oled", fg="#eceae3", hot="#5fd4a7", case="lower", meta_case="lower"), meter="ladder",
        stop="#262626", stop_lamp="#2fbf8a",
    ),
    system(
        "split-flap", "split-flap-v1", "Split-Flap",
        "Flat station-white software panel led by a split-flap board, red arc knobs, black fills for engaged buttons.",
        ["#f1f0eb", "#18191a", "#d4271e"],
        arch="deck", panel="#f0efea", tex="enamel", ink="#18191a", dim="#5f5e59", accent="#d4271e", lamp="#e03026",
        font="'Archivo', sans-serif", track="0.06em", em=.6, legend="rule",
        knob=dict(style="flat", cap="#fcfbf8", pointer="line", pointer_color="#18191a", scale="ticks", shadow=.35),
        key=dict(style="cap", face="#1f2022", ink="#f3f2ee", side="#050505", lit="led", radius=2, depth=2.5, legend_in=True),
        screen=dict(kind="flap", hot="#f0be20"), meter="ladder", flap=True,
    ),
    system(
        "mastering-rack", "mastering-rack-v1", "Mastering Rack",
        "Black-anodised 19-inch rack unit with ears: machined silver knobs with numerals, blue glass keys, LED ladders in fixed zones.",
        ["#181a1e", "#d8dce2", "#3b88f5"],
        arch="rack", panel="#18191d", tex="brushed", ink="#dce0e6", dim="#8b93a0", accent="#3b88f5", lamp="#4c96ff",
        font="'Rajdhani', sans-serif", track="0.14em", em=.5, legend="rule",
        ornaments=["ears"], ear="#202227",
        knob=dict(style="metal", body="#2a2d33", pointer_color="#15171a", scale="ticks"),
        key=dict(style="glass", face="#101216", ink="#9fb6d8", lit="fill", glow="#4c96ff", glow_ink="#04101f", legend_in=True, radius=1.5),
        screen=dict(kind="oled", fg="#d2e2ff", hot="#4c96ff", dim="#56657d"), meter="ladder",
        stop="#2a1416", stop_ink="#ff6b5a",
    ),
    system(
        "deco-cabinet", "deco-cabinet-v1", "Deco Cabinet",
        "Flat walnut-brown software panel: a dark tuning dial with a brass value arc, brass arc knobs, brass fills when engaged.",
        ["#342014", "#f2e4c4", "#c59c56"],
        arch="deck", panel="#2f1d12", tex="wood", ink="#f2e4c4", dim="#cdb68a", accent="#c59c56", lamp="#ffc454",
        font="'Barlow Condensed', sans-serif", track="0.12em", em=.5, legend="center", line="rgba(197,156,86,.5)",
        ornaments=["trim"], trim="#c59c56",
        knob=dict(style="fluted", body="#1c110a", cap="#c59c56", cap_r=.36, flutes=16, scale="dots", pointer_color="#f2e4c4"),
        key=dict(style="cap", face="#efe2c4", ink="#2c1a0f", side="#8a6b3e", lit="led", radius=1.5, depth=3, legend_in=True),
        screen=dict(kind="paper", bg=("#f6e7c0", "#e3cd98"), fg="#2e1b10", dim="#8a6a44", hot="#a2321b", font="'Bodoni Moda', serif",
                    frame="#120a05"),
        meter="none", dial=True,
    ),
    system(
        "arcade-phosphor", "arcade-phosphor-v1", "Arcade Phosphor",
        "Flat obsidian software panel: a green phosphor scope, green arc knobs, flat buttons that fill green when engaged.",
        ["#131518", "#dce4de", "#4ee88d"],
        arch="strip", panel="#141619", tex="brushed", ink="#dce4de", dim="#8d9a92", accent="#4ee88d", lamp="#4ee88d",
        font="'Chakra Petch', sans-serif", track="0.08em", em=.58, legend="rule",
        knob=dict(style="encoder", body="#1d2023", cap="#26292d", arc=True, scale="none", pointer_color="#dce4de"),
        key=dict(style="cap", face="#2b2e32", ink="#dce4de", side="#0d0e10", lit="bar", radius=2, depth=3, legend_in=True),
        screen=dict(kind="crt"), meter="ladder", crt=True,
    ),
    system(
        "bench-instrument", "bench-instrument-v1", "Bench Instrument",
        "Flat putty software panel: a green-trace scope at left, sections in light panels, green arc knobs.",
        ["#d7d0be", "#252622", "#2ca657"],
        arch="instrument", panel="#d6cfbd", tex="enamel", ink="#252622", dim="#5e5b51", accent="#2ca657", lamp="#36c25f",
        font="'IBM Plex Sans Condensed', sans-serif", track="0.08em", em=.55, legend="frame", line="rgba(37,38,34,.38)",
        ornaments=["screws"], screw="#a9a493",
        knob=dict(style="skirt", body="#272828", cap="#353636", insert=True, flutes=28, scale="ticks"),
        key=dict(style="cap", face="#d9dad5", ink="#1d1e1c", side="#7e7f79", lit="led", radius=1.5, depth=2.5, legend_in=True),
        screen=dict(kind="crt", fg="#7dffa0"), meter="ladder", crt=True,
    ),
    system(
        "playroom", "playroom-v1", "Playroom",
        "Flat cream software panel: a navy screen, warm arc knobs in four colours, one row of flat buttons grouped by job.",
        ["#f3eee2", "#1c263d", "#e34b33"],
        arch="keys", panel="#ece5d4", tex="enamel", ink="#2b2926", dim="#6d685d", accent="#e8742c", lamp="#ff4b2b",
        font="'Space Grotesk', sans-serif", track="0.05em", em=.6, legend="rule",
        knob=dict(style="flat", cap="#f2ede2", pointer="line", pointer_color="#ffffff", scale="dots", shadow=.35,
                  caps=["#e8742c", "#f0c23a", "#d6392b", "#2b2926"]),
        key=dict(style="cap", face="#f4efe4", ink="#2b2926", side="#a59d8d", lit="led", radius=4, depth=3,
                 groups=["#e8742c", "#f0c23a", "#f4efe4", "#f4efe4"]),
        screen=dict(kind="oled", bg=("#1f2a44", "#151d31"), fg="#f3eee2", dim="#7f8aa6", hot="#f0c23a"), meter="ladder",
        stop="#d6392b",
    ),
    system(
        "darkroom", "darkroom-v1", "Darkroom",
        "Flat charcoal software panel under a safelight: a ruby seven-segment readout, red arc knobs, amber fills.",
        ["#151010", "#f08578", "#e83b30"],
        arch="strip", panel="#161111", tex="enamel", ink="#e5796b", dim="#99493f", accent="#e83b30", lamp="#ff3b2e",
        font="'IBM Plex Sans Condensed', sans-serif", track="0.10em", em=.55, legend="rule",
        knob=dict(style="skirt", body="#141010", cap="#211919", flutes=26, scale="ticks", pointer_color="#ff5a48"),
        key=dict(style="cap", face="#221a1a", ink="#e5796b", side="#070505", lit="bar", radius=2, depth=2.5, legend_in=True),
        screen=dict(kind="led", fg="#ff3b2e"), meter="ladder", ladder=dict(on=["#c8291f", "#e83b30", "#ff5a48"]),
        stop="#5a1612", stop_ink="#ff8a7a",
    ),
    system(
        "kiln-ceramic", "kiln-ceramic-v1", "Kiln Ceramic",
        "Flat limestone software panel: a vellum readout, terracotta arc knobs and fills, lowercase print.",
        ["#d8d1c5", "#352d25", "#b3542e"],
        arch="deck", panel="#d7cfc2", tex="stone", ink="#352d25", dim="#7a6e5f", accent="#b3542e", lamp="#e0703f",
        font="'Barlow Semi Condensed', sans-serif", case="lower", track="0.04em", weight=600, em=.52, legend="rule",
        knob=dict(style="flat", cap="#6a432a", pointer="line", pointer_color="#efe3cf", scale="dots", shadow=.4),
        key=dict(style="cap", face="#ece6db", ink="#352d25", side="#a99d8a", lit="led", radius=5, depth=2.5, legend_in=True,
                 cap_case="lower"),
        screen=dict(kind="paper", bg=("#efe8da", "#ded3bf"), fg="#352d25", dim="#8f8270", hot="#b3542e", case="lower", meta_case="lower",
                    frame="#9a8c78"),
        meter="ladder", ladder=dict(on=["#7f9f86", "#d8a04a", "#b3542e"], bg="#2f2822"),
    ),
    system(
        "nixie-lab", "nixie-lab-v1", "Nixie Lab",
        "Flat slate-blue software panel: numbers in Nixie tubes, orange arc knobs, flat buttons that fill orange.",
        ["#3b4854", "#e8ecef", "#ff7a2e"],
        arch="instrument", panel="#3a4753", tex="hammer", ink="#e8ecef", dim="#aab5be", accent="#ff7a2e", lamp="#ff7a2e",
        font="'IBM Plex Sans Condensed', sans-serif", track="0.08em", em=.55, legend="plate", plate="#d9dcdf",
        ornaments=["screws"], screw="#b8bec4", switch="toggle",
        knob=dict(style="skirt", body="#1b1e22", cap="#262a2f", insert=True, flutes=30, scale="ticks"),
        key=dict(style="cap", face="#222830", ink="#e8ecef", side="#0b0d10", lit="led", radius=2, depth=2.5, legend_in=True),
        screen=dict(kind="nixie"), meter="ladder",
    ),
    system(
        "field-radio", "field-radio-v1", "Field Radio",
        "Flat olive software panel: an amber counter, red arc knobs, amber fills, red only for stop.",
        ["#484b32", "#e8deb9", "#cc3828"],
        arch="instrument", panel="#474a31", tex="hammer", ink="#e8deb9", dim="#bdb38f", accent="#cc3828", lamp="#ff3d2a",
        font="'Oswald', sans-serif", track="0.10em", weight=500, em=.5, legend="plate", plate="#cdc7ad",
        ornaments=["screws"], screw="#8f9070", switch="toggle",
        knob=dict(style="chicken", body="#151612", cap="#1d1e19", pointer_color="#e8deb9", scale="ticks"),
        key=dict(style="rubber", face="#2d2f24", ink="#e8deb9", side="#11120d", lit="led", radius=2, depth=2, legend_in=True),
        screen=dict(kind="led", fg="#ffad2e", dim="#4b2f0c"), meter="vu", vu_face="#efe6c8",
    ),
    system(
        "cyanotype", "cyanotype-v1", "Cyanotype",
        "Flat Prussian-blue software panel: a white-on-blue readout, amber arc knobs, flat buttons that fill amber.",
        ["#153d6b", "#f0f5fb", "#f5c85c"],
        arch="grid", panel="#163e6b", tex="grid", ink="#f0f5fb", dim="#a9c0da", accent="#f5c85c", lamp="#f5c85c",
        font="'IBM Plex Mono', monospace", track="0.04em", weight=500, em=.62, legend="frame", sect_r=0, line="rgba(240,245,251,.55)",
        knob=dict(style="ring", cap="#163e6b", pointer_color="#f0f5fb", scale="ticks", shadow=0),
        key=dict(style="outline", face="#163e6b", ink="#f0f5fb", edge="#f0f5fb", lit="fill", legend_in=True, radius=0,
                 cap_font="'IBM Plex Mono', monospace", cap_weight=500),
        fader=dict(style="block", face="#163e6b", line="#f5c85c", slot="#0d2b4d", cap=(18, 26)),
        screen=dict(kind="ink"), meter="ladder", ladder=dict(on=["#f0f5fb", "#f5c85c", "#ff8a6a"], bg="#0f2f55", off=.7),
        stop="#f5c85c", stop_ink="#163e6b",
    ),
    system(
        "factory-control", "factory-control-v1", "Factory Control",
        "Flat ochre software panel: a green VFD, red arc knobs, flat buttons that fill green when engaged.",
        ["#dfb430", "#191a1c", "#cf3028"],
        arch="strip", panel="#d9ae2e", tex="hammer", ink="#191a1c", dim="#4a3d14", accent="#cf3028", lamp="#3fbf5a",
        font="'Archivo Narrow', sans-serif", track="0.06em", weight=700, em=.52, legend="plate", plate="#cfd1d3",
        line="rgba(25,26,28,.45)", switch="pilot",
        knob=dict(style="chicken", body="#141414", cap="#1b1b1b", pointer_color="#f4f1e8", scale="ticks"),
        key=dict(style="cap", face="#2a2b2d", ink="#f1efe8", side="#070707", lit="led", radius=2, depth=2.5, legend_in=True),
        screen=dict(kind="vfd"), meter="ladder", stop="#cf3028",
    ),
    system(
        "flight-deck", "flight-deck-v1", "Flight Deck",
        "Flat cockpit-charcoal software panel: arc gauges, flat annunciators tinted only when true, green arc knobs and fills.",
        ["#1b1e22", "#f0f1ec", "#4be08a"],
        arch="instrument", panel="#1f2226", tex="enamel", ink="#f0f1ec", dim="#9aa0a3", accent="#4be08a", lamp="#4be08a",
        font="'Barlow Semi Condensed', sans-serif", track="0.10em", em=.55, legend="rule",
        ornaments=["screws"], screw="#5d6267", switch="toggle",
        knob=dict(style="skirt", body="#151719", cap="#1e2124", flutes=34, scale="ticks"),
        key=dict(style="glass", face="#16181b", ink="#f0f1ec", lit="fill", glow="#4be08a", glow_ink="#06140b", legend_in=True, radius=1.5),
        screen=dict(kind="oled", fg="#f0f1ec", hot="#4be08a"), meter="ladder", gauges=True,
    ),
]

# Four directions stay a piece of hardware, drawn with restraint: shallow caps,
# little gloss, no glow beyond lamps and displays. The other sixteen are
# software instruments in the manner of Vital, Surge XT and Live: solid
# panels, arc knobs, flat buttons and one accent, told apart by palette, type,
# display and layout.
HARDWARE = {"moog", "buchla", "broadcast-desk", "mastering-rack"}

# Where the accent is red, an engaged button takes another colour so that red
# still means stop.
ON = {"field-radio": "#e8a83a", "factory-control": "#2f9e4a", "split-flap": "#1f1f1f", "darkroom": "#d9862f"}


def _rgb(c):
    c = c.lstrip("#")
    return tuple(int(c[i:i + 2], 16) for i in (0, 2, 4))


def _mix(a, b, t):
    ra, rb = _rgb(a), _rgb(b)
    return "#%02x%02x%02x" % tuple(round(x + (y - x) * t) for x, y in zip(ra, rb))


def _lum(c):
    r, g, b = (v / 255 for v in _rgb(c))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def flatten(d):
    """Turn a direction into a flat software instrument with the same palette and print."""
    panel, ink = d["panel"], d["ink"]
    dark = _lum(panel) < .45
    d.update(
        flat=True, legend="panel", tex="flat", ornaments=[], title_track="0.1em",
        sect=_mix(panel, "#ffffff", .05) if dark else _mix(panel, "#ffffff", .32),
        well=_mix(panel, "#000000", .38) if dark else _mix(panel, "#ffffff", .72),
        line=rgba_hex(ink, .12), line2=rgba_hex(ink, .24),
        stop="#e0473c", stop_ink="#ffffff",
    )
    d["fader_cap"] = _mix(d["sect"], ink, .22)
    if d["slug"] in ON:
        d["on"] = ON[d["slug"]]
    d["knob"] = dict(d["knob"], style="arc")
    d["key"] = dict(d["key"], style="flat", lit="fill")
    d["screen"] = dict(d["screen"])
    if d.get("dial"):
        # The tuning dial keeps its scale and needle, on a dark flat face in the
        # direction's own colours rather than lit parchment.
        d["screen"] = dict(kind="oled", bg=(d["well"], d["well"]), fg=ink, dim=d["dim"], hot=d["accent"],
                           font="'IBM Plex Mono', monospace")
    if d["screen"].get("kind") == "ink":
        d["screen"]["kind"] = "oled"
        d["screen"].update(bg=("#0f2f55", "#0f2f55"), fg="#f0f5fb", dim="#8aa6c6")
    d.pop("vu_face", None)


def restrain(d):
    """Keep the hardware, but shallow: less gloss and shadow, quieter texture."""
    d["knob"] = dict(d["knob"], gloss=.06, shadow=.28)
    d["key"] = dict(d["key"], depth=1)
    d.setdefault("well", "#0c0c0c" if _lum(d["panel"]) < .45 else "#f4f2ec")
    d.setdefault("sect", d["panel"])
    d.setdefault("line2", rgba_hex(d["ink"], .3))


for _d in SYSTEMS:
    (restrain if _d["slug"] in HARDWARE else flatten)(_d)

BY_SLUG = {d["slug"]: d for d in SYSTEMS}

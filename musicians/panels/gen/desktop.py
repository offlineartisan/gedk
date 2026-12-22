"""Ten flat desktop design systems, each drawn as Spool, Voicing and Calltime
desktop apps in Linux, macOS and Windows window chrome.

Every system takes its cue from a well-known company's visual language and
varies it; none uses a logo, wordmark or product name. Colours are written in
OKLCH (see oklab.py), so neutrals step evenly in lightness, the four voice
colours share one lightness and chroma, and tints mix in OKLab.
"""
from helpers import PROGRESSION, HELD, keyboard, page, wave
from oklab import hues, lightness, mix, oklch

PRODUCTS = ["voicing", "spool", "calltime"]
PLATFORMS = ["linux", "macos", "windows"]
PLATFORM_NAMES = {"linux": "Linux", "macos": "macOS", "windows": "Windows"}
SIZES = {"spool": (520, 320), "voicing": (560, 340), "calltime": (540, 330)}
CSS = ("button{padding:0;margin:0;border:0;background:none;font:inherit;color:inherit;cursor:pointer;"
       "display:flex;align-items:center;justify-content:center;flex:none;box-sizing:border-box}"
       "button:focus-visible{outline:2px solid currentColor;outline-offset:2px}"
       "*{box-sizing:border-box}")


def system(slug, name, after, guide, **t):
    """A theme: OKLCH-derived tokens plus one signature flare."""
    t.update(slug=slug, id=f"{slug}-v1", name=name, after=after, guide=guide)
    t.setdefault("mono", "'IBM Plex Mono', monospace")
    t.setdefault("num", t["font"])
    t.setdefault("weight", 500)
    t.setdefault("case", "none")
    t.setdefault("side_ink", t["ink"])
    t.setdefault("bar_ink", t["ink"])
    t.setdefault("on_accent", "#ffffff")
    t.setdefault("dim", mix(t["ink"], t["bg"], .42))
    t.setdefault("line", mix(t["ink"], t["bg"], .86))
    t.setdefault("field", mix(t["ink"], t["bg"], .94))
    t.setdefault("side_sel", mix(t["accent"], t["side"], .82))
    t.setdefault("side_sel_ink", t["side_ink"])
    t.setdefault("r", 6)
    t.setdefault("rc", 5)
    t.setdefault("traffic", [oklch(.68, .20, 27), oklch(.83, .16, 85), oklch(.74, .19, 145)])
    # Catalog swatches: the signature surface (a distinct header, else the window), the
    # colour that reads on it, and the accent (or the second voice where ink is the accent).
    distinct = t["bar"] != t["accent"] and abs(lightness(t["bar"]) - lightness(t["bg"])) > .15
    surface = t["bar"] if distinct else t["bg"]
    second = t["bg"] if surface != t["bg"] else t["ink"]
    t["colors"] = [surface, second, t["accent"] if t["accent"] != second else t["voices"][1]]
    return t


SYSTEMS = [
    system(
        "plex-mainframe", "Plex Mainframe", "IBM",
        "Square white and cool-grey panels under a near-black shell header, IBM Plex type, 2 px blue rules on the selected row and panel, mono readouts, zero radius.",
        font="'IBM Plex Sans', sans-serif", mono="'IBM Plex Mono', monospace",
        bg=oklch(1, 0, 0), side=oklch(.965, .003, 250), bar=oklch(.21, .004, 250), bar_ink=oklch(.97, 0, 0),
        ink=oklch(.22, .005, 250), accent=oklch(.53, .23, 263), line=oklch(.89, .004, 250),
        field=oklch(.965, .003, 250), side_sel=oklch(.90, .006, 250),
        voices=hues(.58, .17, 263, step=72), r=0, rc=0, flare="rule",
    ),
    system(
        "graphite-pro", "Graphite Pro", "Apple pro apps",
        "Graphite dark window with a blue-tinted sidebar, pill segmented controls and inset wells, 8 px radii, round white thumbs and one system-blue accent.",
        font="'Inter', sans-serif", mono="'DM Mono', monospace",
        bg=oklch(.235, .005, 265), side=mix(oklch(.27, .006, 265), oklch(.55, .17, 256), .08), bar=oklch(.235, .005, 265),
        ink=oklch(.94, .003, 265), accent=oklch(.64, .19, 256), field=oklch(.30, .006, 265),
        voices=hues(.72, .14, 256, step=90), r=8, rc=6, flare="segmented",
    ),
    system(
        "metro-tile", "Metro Tile", "Microsoft Metro",
        "Black canvas with edge-to-edge flat colour tiles, light lowercase type, square corners, large light numerals and white focus frames.",
        font="'Open Sans', sans-serif", num="'Open Sans', sans-serif", mono="'Open Sans', sans-serif", weight=400, case="lower",
        bg=oklch(.15, 0, 0), side=oklch(.15, 0, 0), bar=oklch(.15, 0, 0), bar_ink=oklch(.96, 0, 0),
        ink=oklch(.96, 0, 0), accent=oklch(.55, .21, 262), field=oklch(.24, 0, 0),
        voices=[oklch(.55, .21, 262), oklch(.58, .23, 350), oklch(.72, .19, 128), oklch(.69, .19, 45)],
        r=0, rc=0, flare="tiles",
    ),
    system(
        "tonal-garden", "Tonal Garden", "Google Material You",
        "Tonal surfaces from one green seed: tinted containers, pill buttons and a selected pill in the nav, 16 px cards, a round floating play action.",
        font="'Roboto', sans-serif", mono="'Roboto', sans-serif",
        bg=oklch(.985, .008, 150), side=oklch(.955, .016, 150), bar=oklch(.955, .016, 150),
        ink=oklch(.25, .02, 150), accent=oklch(.50, .12, 150), field=oklch(.925, .025, 150),
        side_sel=oklch(.88, .06, 150), container=oklch(.88, .06, 150),
        voices=hues(.62, .12, 150, step=90), r=16, rc=999, flare="fab",
    ),
    system(
        "aubergine-shell", "Aubergine Shell", "Canonical Ubuntu",
        "Warm-white content beside an aubergine header and launcher strip with orange running pips, Figtree type, 6 px radii and one orange accent.",
        font="'Figtree', sans-serif", mono="'Figtree', sans-serif",
        bg=oklch(.975, .003, 60), side=oklch(.94, .006, 60), bar=oklch(.24, .08, 342), bar_ink=oklch(.96, .01, 342),
        ink=oklch(.27, .02, 342), accent=oklch(.64, .19, 38), field=oklch(.93, .006, 60),
        launcher=oklch(.30, .07, 342), voices=hues(.62, .15, 38, step=90), r=6, rc=5, flare="launcher",
    ),
    system(
        "terminal-amber", "Terminal Amber", "the Bloomberg Terminal",
        "Black terminal grid in amber monospace, inverse amber header rows and a strip of colour-coded function keys, zero radius and dense tabular values.",
        font="'IBM Plex Mono', monospace", mono="'IBM Plex Mono', monospace", num="'IBM Plex Mono', monospace",
        weight=600, case="upper",
        bg=oklch(.13, 0, 0), side=oklch(.13, 0, 0), bar=oklch(.82, .15, 72), bar_ink=oklch(.13, 0, 0),
        ink=oklch(.82, .15, 72), accent=oklch(.82, .15, 72), on_accent=oklch(.13, 0, 0),
        line=oklch(.32, .05, 72), field=oklch(.19, .02, 72), side_sel=oklch(.32, .07, 72),
        fkeys=[oklch(.88, .17, 100), oklch(.60, .21, 27), oklch(.70, .18, 145), oklch(.58, .15, 250)],
        voices=[oklch(.82, .15, 72), oklch(.70, .18, 145), oklch(.72, .13, 220), oklch(.66, .20, 27)],
        r=0, rc=0, flare="fkeys",
    ),
    system(
        "flat-pack", "Flat Pack", "IKEA",
        "Bold blue header over white, heavy Noto Sans numerals in yellow tags, numbered step circles, pill buttons and thick rounded sliders.",
        font="'Noto Sans', sans-serif", num="'Noto Sans', sans-serif", mono="'Noto Sans', sans-serif", weight=600,
        bg=oklch(1, 0, 0), side=oklch(.965, .006, 252), bar=oklch(.47, .14, 252), bar_ink=oklch(1, 0, 0),
        ink=oklch(.22, .02, 252), accent=oklch(.47, .14, 252), yellow=oklch(.90, .18, 98),
        side_sel=oklch(.90, .04, 252), voices=[oklch(.47, .14, 252), oklch(.82, .17, 90), oklch(.62, .16, 160), oklch(.60, .20, 25)],
        r=4, rc=999, flare="tags",
    ),
    system(
        "ledger-indigo", "Ledger Indigo", "Stripe",
        "Near-white canvas in deep navy type with one indigo accent, a skewed band of OKLCH stripes from indigo to amber, Manrope numerals and 8 px radii.",
        font="'Manrope', sans-serif", num="'Manrope', sans-serif", mono="'Manrope', sans-serif", weight=500,
        bg=oklch(.99, .003, 265), side=oklch(.97, .007, 265), bar=oklch(.99, .003, 265),
        ink=oklch(.28, .06, 255), accent=oklch(.56, .22, 281), field=oklch(.955, .01, 265),
        stripes=[oklch(.60, .21, 281), oklch(.66, .19, 320), oklch(.72, .17, 10), oklch(.80, .15, 60), oklch(.82, .12, 200)],
        voices=[oklch(.56, .22, 281), oklch(.66, .19, 330), oklch(.76, .15, 55), oklch(.72, .12, 205)],
        r=8, rc=6, flare="stripes",
    ),
    system(
        "night-shuffle", "Night Shuffle", "Spotify",
        "Near-black layers with a cover-tinted header block, Figtree in heavy weights, pill chips, a large round green play button and thin white progress bars.",
        font="'Figtree', sans-serif", num="'Figtree', sans-serif", mono="'Figtree', sans-serif", weight=600,
        bg=oklch(.18, 0, 0), side=oklch(.13, 0, 0), bar=oklch(.13, 0, 0), bar_ink=oklch(.96, 0, 0),
        ink=oklch(.97, 0, 0), accent=oklch(.78, .20, 150), on_accent=oklch(.13, 0, 0), field=oklch(.26, 0, 0),
        side_sel=oklch(.26, 0, 0), voices=[oklch(.78, .20, 150), oklch(.70, .15, 300), oklch(.75, .14, 60), oklch(.70, .12, 220)],
        r=8, rc=999, flare="cover",
    ),
    system(
        "paper-block", "Paper Block", "Notion",
        "Warm paper with soft ink, serif headings, drag handles on every row, pastel callout blocks at one OKLCH lightness and hairline 4 px radii.",
        font="'Inter', sans-serif", serif="'Source Serif 4', serif", num="'Inter', sans-serif", mono="'Inter', sans-serif", weight=500,
        bg=oklch(.995, .002, 90), side=oklch(.975, .004, 90), bar=oklch(.975, .004, 90),
        ink=oklch(.30, .008, 80), accent=oklch(.60, .15, 250), field=oklch(.955, .004, 90),
        side_sel=oklch(.93, .005, 90), pastels=hues(.95, .03, 250, step=90),
        voices=hues(.64, .13, 250, step=90), r=4, rc=4, flare="blocks",
    ),
]

# ----------------------------------------------------------------- primitives


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def div(style, inner="", **attrs):
    extra = "".join(f' {k.replace("_", "-")}="{v}"' for k, v in attrs.items())
    return f'<div style="{style}"{extra}>{inner}</div>'


def text(t, s, size=11, color=None, weight=None, font=None, case=None, extra=""):
    case = t["case"] if case is None else case
    transform = {"upper": "uppercase", "lower": "lowercase"}.get(case, "none")
    ls = "0.04em" if case == "upper" else "0"
    return (f'<span style="font-family:{font or t["font"]}; font-size:{size}px; line-height:1.25; font-weight:{weight or t["weight"]}; '
            f'color:{color or t["ink"]}; text-transform:{transform}; letter-spacing:{ls}; white-space:nowrap; {extra}">{esc(s)}</span>')


def num(t, s, size=11, color=None, weight=500, font=None):
    return (f'<span style="font-family:{font or t["mono"]}; font-size:{size}px; line-height:1.25; font-weight:{weight}; '
            f'color:{color or t["ink"]}; font-variant-numeric:tabular-nums; white-space:nowrap">{esc(s)}</span>')


ICONS = {
    "play": '<path d="M4 2.5v9l7.5-4.5z" fill="currentColor"/>',
    "loop": '<path d="M2.5 7a4 4 0 0 1 4-4h4.5M11.5 7a4 4 0 0 1-4 4H3" fill="none" stroke="currentColor" stroke-width="1.5"/>'
            '<path d="M9.5 1l2 2-2 2M4.5 9l-2 2 2 2" fill="none" stroke="currentColor" stroke-width="1.5"/>',
    "tap": '<circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.5"/><circle cx="7" cy="7" r="1.6" fill="currentColor"/>',
    "menu": '<path d="M2 3.5h10M2 7h10M2 10.5h10" stroke="currentColor" stroke-width="1.5"/>',
    "side": '<rect x="1.5" y="2.5" width="11" height="9" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M5.5 2.5v9" stroke="currentColor" stroke-width="1.3"/>',
    "hold": '<path d="M3 11V5.5M7 11V3M11 11V7" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>',
    "min": '<path d="M3 7h8" stroke="currentColor" stroke-width="1.2"/>',
    "max": '<rect x="3" y="3" width="8" height="8" fill="none" stroke="currentColor" stroke-width="1.2"/>',
    "close": '<path d="M3 3l8 8M11 3l-8 8" stroke="currentColor" stroke-width="1.2"/>',
    "handle": '<g fill="currentColor"><circle cx="5" cy="3.5" r="1.1"/><circle cx="9" cy="3.5" r="1.1"/><circle cx="5" cy="7" r="1.1"/>'
              '<circle cx="9" cy="7" r="1.1"/><circle cx="5" cy="10.5" r="1.1"/><circle cx="9" cy="10.5" r="1.1"/></g>',
}


def icon(name, size=14):
    return f'<svg width="{size}" height="{size}" viewBox="0 0 14 14" aria-hidden="true">{ICONS[name]}</svg>'


def button(t, label, inner, w, h=24, kind="plain", radius=None, fg=None, bg=None, border=None):
    r = t["rc"] if radius is None else radius
    r = f"{min(r, h / 2)}px" if r != 999 else f"{h / 2}px"
    if kind == "primary":
        bg, fg, border = bg or t["accent"], fg or t["on_accent"], border or "none"
    elif kind == "ghost":
        bg, fg, border = bg or "transparent", fg or t["ink"], border or "none"
    else:
        bg, fg = bg or t["field"], fg or t["ink"]
        border = border or f"1px solid {t['line']}"
    return (f'<button aria-label="{esc(label)}" style="width:{w}px; height:{h}px; border-radius:{r}; background:{bg}; '
            f'color:{fg}; border:{border}; gap:5px">{inner}</button>')


def switch(t, label, on, w=30, h=18):
    if t["flare"] == "fkeys":
        return button(t, label, text(t, "ON" if on else "OFF", 9, t["on_accent"] if on else t["dim"], 600),
                      34, 16, "primary" if on else "plain", bg=None if on else t["bg"])
    track = t["accent"] if on else mix(t["ink"], t["bg"], .72)
    knob = t["on_accent"] if on else t["bg"]
    if t["flare"] == "tiles":
        track = t["accent"] if on else "transparent"
    r = h / 2 if t["rc"] else 0
    thumb = h - 6
    x = w - thumb - 3 if on else 3
    border = f"border:2px solid {t['ink']};" if t["flare"] == "tiles" else ""
    knob_c = t["ink"] if t["flare"] == "tiles" else knob
    return (f'<button role="switch" aria-checked="{"true" if on else "false"}" aria-label="{esc(label)}" '
            f'style="position:relative; width:{w}px; height:{h}px; border-radius:{r}px; background:{track}; {border}">'
            f'<span style="position:absolute; left:{x - (2 if border else 0)}px; top:{3 - (2 if border else 0)}px; width:{thumb}px; height:{thumb}px; '
            f'border-radius:{r and thumb / 2}px; background:{knob_c}"></span></button>')


def slider(t, frac, w, color=None):
    """A horizontal value slider drawn in the system's manner."""
    c = color or t["accent"]
    f = t["flare"]
    x = frac * w
    rest = mix(t["ink"], t["bg"], .80)
    if f == "fkeys":
        cells = int(w // 7)
        on = round(frac * cells)
        return div(f"display:flex; gap:1px; width:{w}px; height:12px",
                   "".join(div(f"flex:1; background:{c if i < on else t['field']}") for i in range(cells)))
    styles = {
        "rule": (2, 0, f"width:10px; height:14px; background:{c}", 0),
        "segmented": (4, 2, f"width:14px; height:14px; border-radius:7px; background:#fff; box-shadow:0 0 0 .5px rgba(0,0,0,.4)", 0),
        "tiles": (6, 0, f"width:8px; height:18px; background:{t['ink']}", 0),
        "fab": (4, 2, f"width:4px; height:18px; border-radius:2px; background:{c}", 3),
        "launcher": (4, 2, f"width:14px; height:14px; border-radius:7px; background:#fff; border:2px solid {c}", 0),
        "tags": (6, 3, f"width:16px; height:16px; border-radius:8px; background:#fff; border:2px solid {c}", 0),
        "stripes": (4, 2, f"width:14px; height:14px; border-radius:7px; background:#fff; border:1px solid {t['line']}; box-shadow:0 1px 2px rgba(20,30,60,.18)", 0),
        "cover": (4, 2, f"width:12px; height:12px; border-radius:6px; background:#fff", 0),
        "blocks": (4, 2, f"width:12px; height:12px; border-radius:6px; background:#fff; border:1px solid {mix(t['ink'], t['bg'], .6)}", 0),
    }
    track_h, track_r, thumb, gap = styles[f]
    fill = t["ink"] if f in ("cover", "blocks") else c
    if f == "fab":
        rest = t["container"]
    return div(f"position:relative; width:{w}px; height:18px; flex:none",
               div(f"position:absolute; left:0; right:0; top:{9 - track_h / 2}px; height:{track_h}px; border-radius:{track_r}px; background:{rest}")
               + div(f"position:absolute; left:0; width:{max(0, x - gap):.1f}px; top:{9 - track_h / 2}px; height:{track_h}px; border-radius:{track_r}px; background:{fill}")
               + div(f"position:absolute; left:{x:.1f}px; top:9px; transform:translate(-50%,-50%); {thumb}"),
               role="slider", aria_valuenow=f"{round(frac * 100)}", aria_label="value")


def segmented(t, label, options, selected, w):
    f = t["flare"]
    seg_w = (w - 4) / len(options)
    if f in ("fab", "tags", "cover"):
        # Chips: separate pills, the chosen one filled.
        chip_w = (w - 6 * (len(options) - 1)) / len(options)
        bg = t.get("container", t["accent"])
        fg = t["ink"] if f == "fab" else t["on_accent"]
        chips = "".join(button(t, o, text(t, o, 11, fg if i == selected else t["ink"], 600), round(chip_w), 26,
                               "primary" if i == selected else "plain", bg=bg if i == selected else None, fg=fg if i == selected else None)
                        for i, o in enumerate(options))
        return div(f"display:flex; gap:6px; width:{w}px", chips, role="radiogroup", aria_label=label)
    if f in ("rule", "tiles", "fkeys"):
        cells = []
        for i, o in enumerate(options):
            on = i == selected
            bg = t["accent"] if on else "transparent"
            fg = t["on_accent"] if on else t["ink"]
            if f == "rule":
                bg, fg = (t["bg"], t["ink"]) if on else (t["field"], t["dim"])
            border = f"border-top:2px solid {t['accent']};" if f == "rule" and on else ""
            cells.append(f'<button role="radio" aria-checked="{"true" if on else "false"}" aria-label="{o}" '
                         f'style="flex:1; height:26px; background:{bg}; color:{fg}; {border}">{text(t, o, 11, fg, 600)}</button>')
        frame = f"border:1px solid {t['line']}" if f != "tiles" else f"border:2px solid {t['ink']}"
        return div(f"display:flex; width:{w}px; {frame}", "".join(cells), role="radiogroup", aria_label=label)
    # Pill track with a raised selected segment.
    track = t["field"]
    sel_bg = {"segmented": mix(t["ink"], t["bg"], .62), "launcher": t["accent"], "stripes": t["bg"], "blocks": t["bg"]}[f]
    sel_fg = {"segmented": t["ink"], "launcher": t["on_accent"], "stripes": t["accent"], "blocks": t["ink"]}[f]
    shadow = "box-shadow:0 1px 2px rgba(20,30,60,.16);" if f in ("stripes", "blocks") else ""
    cells = "".join(
        f'<button role="radio" aria-checked="{"true" if i == selected else "false"}" aria-label="{o}" '
        f'style="width:{seg_w:.1f}px; height:22px; border-radius:{max(0, t["rc"] - 2)}px; '
        f'background:{sel_bg if i == selected else "transparent"}; {shadow if i == selected else ""}">'
        f'{text(t, o, 11, sel_fg if i == selected else t["ink"], 600 if i == selected else t["weight"])}</button>'
        for i, o in enumerate(options))
    return div(f"display:flex; padding:2px; width:{w}px; border-radius:{t['rc']}px; background:{track}", cells,
               role="radiogroup", aria_label=label)


# ------------------------------------------------------------------- chrome


def window_controls(t, platform, fg, bg):
    if platform == "windows":
        return "".join(button(t, n, icon(i, 12), 40, 32, "ghost", 0, fg) for n, i in
                       (("Minimize", "min"), ("Maximize", "max"), ("Close", "close")))
    ring = mix(fg, bg, .86)
    return div("display:flex; gap:8px; align-items:center",
               "".join(button(t, n, icon(i, 10), 20, 20, "ghost", 10, fg, ring) for n, i in
                       (("Minimize", "min"), ("Maximize", "max"), ("Close", "close"))))


def traffic(t):
    return div("display:flex; gap:4px; align-items:center",
               "".join(f'<button aria-label="{n}" style="width:16px; height:16px">'
                       f'<span style="width:12px; height:12px; border-radius:6px; background:{c}; box-shadow:inset 0 0 0 .5px rgba(0,0,0,.25)"></span></button>'
                       for n, c in zip(("Close", "Minimize", "Zoom"), t["traffic"])))


def toolbar_items(t, product):
    """Each app's actions. Linux puts them in the header bar, macOS in the
    unified title bar and Windows in a command bar under the title bar."""
    f = t["flare"]
    play_kind = "primary"
    round_play = f in ("cover", "fab", "tags")
    play = button(t, "Play", icon("play", 12), 26 if round_play else 30, 26 if round_play else 24, play_kind,
                  13 if round_play else None)
    readout = {"spool": "92 bpm", "voicing": "Dbmaj7/F", "calltime": "1:42 / 3:12"}[product]
    if t["case"] == "upper" and product != "voicing":
        readout = readout.upper()
    if f == "tags":
        ro = div(f"height:22px; padding:0 8px; display:flex; align-items:center; background:{t['yellow']}; border-radius:2px",
                 num(t, readout, 12, t["ink"], 800, t["num"]))
    else:
        ro = num(t, readout, 12, t["bar_ink"] if f in ("fkeys",) else None)
    second = {
        "spool": button(t, "Tap tempo", icon("tap", 12) + text(t, "Tap", 11, t["ink"], 600), 52, 24),
        "voicing": button(t, "Hold", icon("hold", 12) + text(t, "Hold", 11, t["on_accent"], 600), 58, 24, "primary"),
        "calltime": button(t, "Loop section", icon("loop", 12), 30, 24, "primary" if f != "rule" else "plain",
                           fg=t["accent"] if f == "rule" else None),
    }[product]
    return [play, second], ro


def header_bar(t, platform, product, w, h, sidebar_toggle=True):
    """Linux header bar: actions at the left, menu and round window controls at the right."""
    items, ro = toolbar_items(t, product)
    fg, bg = t["bar_ink"], t["bar"]
    inner_items = "".join(items)
    if lightness(bg) < .5 and t["flare"] not in ("cover", "segmented", "tiles"):
        # On a dark shell header the actions sit on lifted fields.
        inner_items = "".join(i.replace(f"background:{t['field']}", f"background:{mix(fg, bg, .84)}")
                              .replace(f"color:{t['ink']}", f"color:{fg}")
                              .replace(f"1px solid {t['line']}", f"1px solid {mix(fg, bg, .74)}") for i in items)
        inner_items = inner_items.replace(f"color:{t['ink']}", f"color:{fg}")
        ro = ro.replace(f"color:{t['ink']}", f"color:{fg}")
    if t["bar"] == t["accent"]:
        # The accent is the header itself, so primary actions invert onto it.
        inner_items = (inner_items.replace(f"background:{t['accent']}; color:{t['on_accent']}", f"background:{fg}; color:{bg}")
                       .replace(f"color:{t['on_accent']}", f"color:{bg}"))
    left = div("display:flex; gap:6px; align-items:center",
               (button(t, "Toggle sidebar", icon("side"), 28, 24, "ghost", None, fg) if sidebar_toggle else "") + inner_items)
    right = div("display:flex; gap:10px; align-items:center",
                ro + button(t, "Main menu", icon("menu"), 28, 24, "ghost", None, fg) + window_controls(t, platform, fg, bg))
    return div(f"height:{h}px; flex:none; display:flex; align-items:center; justify-content:space-between; padding:0 8px; "
               f"background:{bg}; border-bottom:1px solid {mix(fg, bg, .88) if lightness(bg) < .5 else t['line']}", left + right)


def windows_title(t, w):
    fg, bg = t["bar_ink"], t["bar"]
    glyph = div(f"width:14px; height:14px; margin-left:10px; border-radius:{min(3, t['rc'])}px; background:{t['accent']}")
    return div(f"height:32px; flex:none; display:flex; align-items:center; justify-content:space-between; background:{bg}",
               glyph + div("display:flex", window_controls(t, "windows", fg, bg)))


def command_bar(t, product):
    items, ro = toolbar_items(t, product)
    return div(f"height:36px; flex:none; display:flex; align-items:center; justify-content:space-between; gap:6px; padding:0 10px; "
               f"border-bottom:1px solid {t['line']}",
               div("display:flex; gap:6px; align-items:center", "".join(items)) + ro)


def mac_toolbar(t, product):
    items, ro = toolbar_items(t, product)
    return div(f"height:38px; flex:none; display:flex; align-items:center; justify-content:space-between; gap:6px; padding:0 10px; "
               f"background:{t['bg']}; border-bottom:1px solid {t['line']}",
               div("display:flex; gap:6px; align-items:center", "".join(items)) + ro)


# ------------------------------------------------------------------ sidebar

SIDEBAR = {
    "spool": [("Slap", "1/16"), ("Room", "3/8"), ("Dub", "1/4."), ("Wide", "1/2")],
    "voicing": [(sym, numeral) for sym, numeral, _ in PROGRESSION],
    "calltime": [("Verse", "0:00"), ("Chorus", "0:48"), ("Bridge", "1:36"), ("Outro", "2:24")],
}
SELECTED = {"spool": 1, "voicing": 0, "calltime": 2}


def sidebar(t, product, w, h, top=""):
    f = t["flare"]
    items = SIDEBAR[product]
    sel = SELECTED[product]
    rows = []
    case = "none" if product == "voicing" else None
    if f == "tiles":
        tile = (w - 8 * 2 - 6) / 2
        for i, (name, sub) in enumerate(items):
            frame = f"box-shadow:inset 0 0 0 2px {t['ink']};" if i == sel else ""
            rows.append(f'<button aria-label="{esc(name)}" aria-pressed="{"true" if i == sel else "false"}" '
                        f'style="width:{tile:.0f}px; height:{tile:.0f}px; background:{t["voices"][i]}; {frame} '
                        f'flex-direction:column; align-items:flex-start; justify-content:space-between; padding:6px">'
                        f'{num(t, sub, 18, "#fff", 300, t["num"])}{text(t, name, 10, "#fff", 400, case=case)}</button>')
        body = div(f"display:flex; flex-wrap:wrap; gap:6px; padding:8px", "".join(rows))
        return div(f"width:{w}px; height:{h}px; flex:none; background:{t['side']}; display:flex; flex-direction:column", top + body)
    for i, (name, sub) in enumerate(items):
        on = i == sel
        dot_c = t["voices"][i]
        bg = t["side_sel"] if on else "transparent"
        ink = t["side_sel_ink"] if on else t["side_ink"]
        lead = ""
        if product == "calltime":
            lead = div(f"width:8px; height:8px; flex:none; border-radius:{0 if t['rc'] == 0 else 4}px; background:{dot_c}")
        if f == "tags":
            lead = div(f"width:18px; height:18px; flex:none; border-radius:9px; display:flex; align-items:center; justify-content:center; "
                       f"background:{t['accent'] if on else t['bg']}; border:1.5px solid {t['accent']}",
                       num(t, str(i + 1), 10, t["on_accent"] if on else t["accent"], 800, t["num"]))
        if f == "cover":
            lead = div(f"width:22px; height:22px; flex:none; border-radius:3px; background:{mix(dot_c, t['side'], .35)}")
        if f == "blocks":
            lead = f'<span style="color:{mix(t["ink"], t["bg"], .6)}; display:flex">{icon("handle", 12)}</span>'
        name_font = t.get("serif") if f == "blocks" and product == "voicing" else None
        label = text(t, name, 12 if f != "fkeys" else 11, ink, 600 if on else t["weight"], name_font, case)
        trail = num(t, sub, 10, t["dim"] if not on else ink)
        radius = {"fab": 999, "segmented": 6, "rule": 0}.get(f, t["rc"] if t["rc"] != 999 else 6)
        rule = f"box-shadow:inset 3px 0 0 {t['accent']};" if f == "rule" and on else ""
        if f == "fkeys" and on:
            bg, ink = t["accent"], t["on_accent"]
            label = text(t, name, 11, ink, 700, case=case)
            trail = num(t, sub, 10, ink)
        height = 30 if f in ("fab", "cover", "tags") else 26
        rows.append(f'<button aria-label="{esc(name)}" aria-pressed="{"true" if on else "false"}" '
                    f'style="width:100%; height:{height}px; padding:0 {10 if f == "fab" else 8}px; gap:7px; justify-content:flex-start; '
                    f'border-radius:{radius if radius != 999 else height / 2}px; background:{bg}; {rule}">'
                    f'{lead}{label}<span style="flex:1"></span>{trail}</button>')
    pad = 10 if f == "fab" else 6
    body = div(f"display:flex; flex-direction:column; gap:2px; padding:{pad}px {pad}px", "".join(rows))
    edge = "" if f in ("cover",) else f"border-right:1px solid {t['line']};"
    return div(f"width:{w}px; height:{h}px; flex:none; background:{t['side']}; {edge} display:flex; flex-direction:column", top + body)


def launcher(t, h):
    apps = [t["accent"], oklch(.62, .12, 250), oklch(.66, .14, 150), oklch(.70, .14, 85)]
    tiles = "".join(
        div("position:relative; width:22px; height:22px; flex:none",
            div(f"width:22px; height:22px; border-radius:6px; background:{c}")
            + (div(f"position:absolute; left:-6px; top:8px; width:3px; height:6px; border-radius:2px; background:{t['accent']}") if i == 0 else ""))
        for i, c in enumerate(apps))
    return div(f"width:34px; height:{h}px; flex:none; background:{t['launcher']}; display:flex; flex-direction:column; "
               f"align-items:center; gap:8px; padding-top:10px", tiles)


def fkeys(t, w, product):
    labels = {"spool": ["Play", "Tap", "Save", "Exit"], "voicing": ["Play", "Hold", "Save", "Exit"],
              "calltime": ["Play", "Loop", "Mark", "Exit"]}[product]
    keys = "".join(
        f'<button aria-label="{esc(lab)}" style="height:16px; padding:0 6px; gap:4px; background:{c}">'
        f'{num(t, f"F{i + 1}", 9, t["bg"], 700)}{text(t, lab, 9, t["bg"], 700)}</button>'
        for i, (lab, c) in enumerate(zip(labels, t["fkeys"])))
    return div(f"height:22px; flex:none; display:flex; align-items:center; gap:4px; padding:0 6px; border-top:1px solid {t['line']}; background:{t['bg']}",
               keys)


# -------------------------------------------------------------------- content


def caption(t, s, color=None):
    if t["flare"] == "fkeys":
        return div(f"height:14px; display:flex; align-items:center; padding:0 4px; background:{t['accent']}; align-self:stretch",
                   text(t, s, 9, t["on_accent"], 700))
    font = t.get("serif") if t["flare"] == "blocks" else None
    size = 12 if t["flare"] == "blocks" else 10
    return text(t, s, size, color or t["dim"], 600, font)


def panel(t, w, h, inner, pad=8, extra=""):
    f = t["flare"]
    bg = {"fab": t["field"], "cover": t["field"], "segmented": t["field"], "blocks": t.get("pastels", [""])[0]}.get(f, t["bg"])
    border = "none" if f in ("fab", "cover", "tiles", "segmented", "blocks") else f"1px solid {t['line']}"
    top = f"border-top:2px solid {t['accent']};" if f == "rule" else ""
    radius = {"fab": 16, "cover": 8}.get(f, t["r"])
    return div(f"position:relative; width:{w}px; height:{h}px; flex:none; padding:{pad}px; background:{bg}; border:{border}; {top} "
               f"border-radius:{radius}px; display:flex; flex-direction:column; gap:6px; {extra}", inner)


def value_row(t, label, value, frac, w, color=None):
    lw, vw = 58, 46
    v = num(t, value, 11, None, 600 if t["flare"] in ("tags", "cover") else 500, t["num"] if t["flare"] in ("tags", "cover", "tiles") else None)
    if t["flare"] == "tags":
        v = div(f"padding:1px 5px; background:{t['yellow']}; border-radius:2px", num(t, value, 11, t["ink"], 800, t["num"]))
    return div(f"display:flex; align-items:center; gap:8px; height:24px; width:{w}px",
               div(f"width:{lw}px; flex:none", text(t, label, 11, t["dim"] if t["flare"] != "fkeys" else t["ink"], t["weight"]))
               + slider(t, frac, w - lw - vw - 16, color)
               + div(f"width:{vw}px; flex:none; display:flex; justify-content:flex-end", v))


def stripes(t, w, h=46):
    bands = t["stripes"]
    bw = w / len(bands) + 30
    inner = "".join(div(f"position:absolute; top:0; bottom:0; left:{i * (bw - 30) - 15:.0f}px; width:{bw:.0f}px; background:{c}; transform:skewX(-24deg)")
                    for i, c in enumerate(bands))
    return div(f"position:absolute; left:0; right:0; top:0; height:{h}px; overflow:hidden; clip-path:polygon(0 0,100% 0,100% 55%,0 100%)", inner,
               aria_hidden="true")


def spool_main(t, w, h):
    f = t["flare"]
    pad = 12
    iw = w - 2 * pad
    rows_h = 3 * 24 + 2 * 4
    viz_h = h - 2 * pad - rows_h - 10 - lead(t)
    taps = 6
    vw = iw - 18
    gap = vw / taps
    bars = []
    for i in range(taps):
        level = .9 * .7 ** i
        c = mix(t["accent"], t["field"] if f not in ("rule", "stripes", "blocks", "tags", "launcher") else t["bg"], i / (taps + 1))
        bh = (viz_h - 34) * level
        bw = 10 if f != "fkeys" else 8
        radius = 0 if t["rc"] == 0 else (bw / 2 if t["rc"] == 999 else 2)
        bars.append(div(f"position:absolute; bottom:0; left:{i * gap + 4:.1f}px; width:{bw}px; height:{bh:.1f}px; border-radius:{radius}px {radius}px 0 0; background:{c}"))
    grid = "".join(div(f"position:absolute; left:{k * vw / 4:.1f}px; top:0; bottom:0; width:1px; background:{t['line']}") for k in range(1, 4))
    viz_inner = (div("display:flex; justify-content:space-between; align-items:center; align-self:stretch",
                     caption(t, "Echo") + num(t, "3/8 · 487 ms", 10, t["dim"]))
                 + div(f"position:relative; flex:1; margin:0 2px", grid + "".join(bars)))
    viz = panel(t, iw, viz_h, viz_inner)
    if f == "stripes":
        viz = panel(t, iw, viz_h, viz_inner, extra="overflow:hidden")
    rw = iw - reserve(t)
    rows = div(f"display:flex; flex-direction:column; gap:4px; width:{rw}px",
               value_row(t, "Time", "3/8", .55, rw)
               + value_row(t, "Repeats", "5", .42, rw)
               + value_row(t, "Mix", "34%", .34, rw))
    return content(t, w, h, pad, viz + rows)


def voicing_main(t, w, h):
    f = t["flare"]
    pad = 12
    iw = w - 2 * pad
    seg = segmented(t, "Inversion", ["Root", "1st", "2nd", "3rd"], 1, min(iw - reserve(t), 240))
    chips = []
    for note, c in zip(HELD, t["voices"]):
        r = 0 if t["rc"] == 0 else (9 if t["rc"] == 999 else 3)
        fg = "#fff" if lightness(c) < .72 else "#141414"
        chips.append(div(f"height:20px; padding:0 8px; display:flex; align-items:center; border-radius:{r}px; background:{c}",
                         num(t, note, 11, fg, 600)))
    chip_row = div("display:flex; gap:6px; align-items:center", "".join(chips))
    rest = h - 2 * pad - 26 - 20 - 3 * 10 - lead(t)
    kb_h = min(112, rest - 64)
    lanes = voice_lanes(t, iw, rest - kb_h)
    voice_of = dict(zip(HELD, t["voices"]))
    white = mix(t["bg"], "#ffffff", .5) if lightness(t["bg"]) > .5 else oklch(.93, 0, 0)
    black = t["ink"] if lightness(t["bg"]) > .5 else oklch(.16, 0, 0)
    if f == "fkeys":
        white, black = oklch(.24, .03, 72), oklch(.08, 0, 0)
    rk = "0" if t["rc"] == 0 else "0 0 3px 3px"
    kb = keyboard(iw, kb_h, 4, 14, held=HELD,
                  white_css=f"background:{white}; border-radius:{rk}; box-shadow:inset 0 0 0 1px {t['line']}",
                  black_css=f"background:{black}; border-radius:{rk}",
                  held_white_css=f"background:VOICE; border-radius:{rk}", held_black_css=f"background:VOICE; border-radius:{rk}",
                  gap=2, aria="Keyboard with the held voicing")
    # helpers.keyboard paints VOICE as a literal; give each held key its voice colour.
    for note in HELD:
        kb = kb.replace("background:VOICE", f"background:{voice_of[note]}", 1)
    return content(t, w, h, pad, seg + chip_row + lanes + kb, fab_top=True)


def calltime_main(t, w, h):
    f = t["flare"]
    pad = 12
    iw = w - 2 * pad
    parts = [("Drums", .82, True), ("Bass", .70, True), ("Keys", 0, False), ("Guitar", .64, True)]
    parts_h = 4 * 22 + 3 * 2
    lane_h = h - 2 * pad - parts_h - 10 - lead(t)
    widths = [.27, .27, .23, .23]
    bands = []
    x = 0
    for i, wd in enumerate(widths):
        bw = (iw - 16) * wd
        bands.append((x, bw, t["voices"][i]))
        x += bw
    n = 64
    env = wave(n, seed=11)
    lw = iw - 16
    bar_w = lw / n
    wave_h = lane_h - 16 - 10 - 8
    head = .53
    bars = []
    for k, v in enumerate(env):
        xx = k * bar_w
        sec = next(i for i, (bx, bw, _) in enumerate(bands) if xx < bx + bw or i == 3)
        c = bands[sec][2]
        if xx / lw > head:
            c = mix(c, t["field"] if f in ("fab", "cover", "segmented") else t["bg"], .6)
        bh = wave_h * v
        bars.append(div(f"position:absolute; left:{xx:.1f}px; top:{(wave_h - bh) / 2:.1f}px; width:{max(1, bar_w - 1.2):.1f}px; height:{bh:.1f}px; "
                        f"border-radius:{0 if t['rc'] == 0 else 1}px; background:{c}"))
    strip = "".join(div(f"position:absolute; left:{bx:.1f}px; width:{bw - 2:.1f}px; top:0; height:8px; border-radius:{0 if t['rc'] == 0 else 2}px; background:{c}")
                    for bx, bw, c in bands)
    playhead = div(f"position:absolute; left:{lw * head:.1f}px; top:-2px; bottom:0; width:2px; background:{t['ink']}")
    lane_inner = (div("display:flex; justify-content:space-between; align-self:stretch", caption(t, "Song") + num(t, "92 bpm · 4/4", 10, t["dim"]))
                  + div(f"position:relative; width:{lw:.0f}px; height:{8 + 8 + wave_h:.0f}px",
                        strip + div(f"position:absolute; left:0; top:16px; width:{lw:.0f}px; height:{wave_h:.0f}px", "".join(bars)) + playhead))
    lane = panel(t, iw, lane_h, lane_inner)
    rows = []
    for name, level, on in parts:
        meter_w = iw - reserve(t) - 70 - 40 - 16
        mfill = t["accent"] if f not in ("tiles",) else t["voices"][0]
        meter = (slider(t, level, meter_w) if f == "fkeys" else
                 div(f"position:relative; width:{meter_w}px; height:6px; border-radius:{0 if t['rc'] == 0 else 3}px; background:{t['field'] if f not in ('fab', 'cover', 'segmented') else mix(t['ink'], t['bg'], .82)}",
                     div(f"position:absolute; left:0; top:0; bottom:0; width:{meter_w * level:.0f}px; border-radius:inherit; background:{mfill}")))
        name_c = t["ink"] if on else t["dim"]
        rows.append(div(f"display:flex; align-items:center; gap:8px; height:22px",
                        div("width:70px; flex:none", text(t, name, 11, name_c, t["weight"]))
                        + meter + div("width:40px; flex:none; display:flex; justify-content:flex-end", switch(t, f"{name} audible", on))))
    rows_html = div(f"display:flex; flex-direction:column; gap:2px; width:{iw - reserve(t)}px", "".join(rows))
    return content(t, w, h, pad, lane + rows_html)


def lead(t):
    """Room above the content: the stripe band sits there."""
    return 18 if t["flare"] == "stripes" else 0


def reserve(t):
    """Room at the right of the lower rows for the floating action."""
    return 56 if t["flare"] == "fab" else 0


MIDI = {"C": 0, "D": 2, "E": 4, "F": 5, "G": 7, "A": 9, "B": 11}


def midi(note):
    pc = MIDI[note[0]] + (-1 if note[1] == "b" else 1 if note[1] == "#" else 0)
    return pc + 12 * (int(note[-1]) + 1)


def voice_lanes(t, w, h):
    """Each voice's path through the progression, drawn as four coloured lines."""
    chords = [[midi(n) for n in notes] for _, _, notes in PROGRESSION]
    lo, hi = min(map(min, chords)) - 1, max(map(max, chords)) + 1
    pad = 8 if t["flare"] != "fkeys" else 4
    head = 16
    pw, ph = w - 2 * pad, h - 2 * pad - head
    col = pw / len(chords)
    y = lambda m: ph - (m - lo) / (hi - lo) * ph
    marks = []
    sel = div(f"position:absolute; left:0; top:0; width:{col:.1f}px; height:{ph:.0f}px; border-radius:{min(4, t['r'])}px; "
              f"background:{mix(t['accent'], t['bg'], .9)}")
    svg = [f'<svg width="{pw:.0f}" height="{ph:.0f}" style="position:absolute; left:0; top:0; overflow:visible" aria-hidden="true">']
    dot = 3.5 if t["rc"] else 3
    for v, c in enumerate(t["voices"]):
        pts = [(col * (i + .5), y(ch[v])) for i, ch in enumerate(chords)]
        svg.append(f'<polyline points="{" ".join(f"{x:.1f},{yy:.1f}" for x, yy in pts)}" fill="none" stroke="{c}" stroke-width="2" '
                   f'stroke-linejoin="{"miter" if t["rc"] == 0 else "round"}"/>')
        for x, yy in pts:
            shape = (f'<rect x="{x - dot:.1f}" y="{yy - dot:.1f}" width="{2 * dot}" height="{2 * dot}" fill="{c}"/>' if t["rc"] == 0
                     else f'<circle cx="{x:.1f}" cy="{yy:.1f}" r="{dot}" fill="{c}"/>')
            marks.append(shape)
    svg.append("".join(marks) + "</svg>")
    plot = div(f"position:relative; width:{pw:.0f}px; height:{ph:.0f}px", sel + "".join(svg))
    inner = div("display:flex; justify-content:space-between; align-self:stretch",
                caption(t, "Voices") + num(t, "4 voices · 1 inversion", 10, t["dim"])) + plot
    return panel(t, w, h, inner, pad)


def content(t, w, h, pad, inner, fab_top=False):
    f = t["flare"]
    band = stripes(t, w) if f == "stripes" else ""
    fab = ""
    if f == "fab":
        where = "top:10px" if fab_top else "bottom:14px"
        size = 32 if fab_top else 44
        fab = div(f"position:absolute; right:14px; {where}",
                  button(t, "Play from cursor", icon("play", 14 if fab_top else 16), size, size, "primary", 12 if fab_top else 14,
                         bg=t["container"], fg=t["ink"]))
    if f == "cover":
        band = div(f"position:absolute; left:0; right:0; top:0; height:{min(110, h * .45):.0f}px; "
                   f"background:linear-gradient(in oklab 180deg, {mix(t['voices'][1], t['bg'], .35)}, {t['bg']})", aria_hidden="true")
    return div(f"position:relative; width:{w}px; height:{h}px; flex:none; overflow:hidden; background:{t['bg']}",
               band + div(f"position:relative; display:flex; flex-direction:column; gap:10px; padding:{pad + lead(t)}px {pad}px {pad}px; height:{h}px", inner) + fab)


MAIN = {"spool": spool_main, "voicing": voicing_main, "calltime": calltime_main}

# ------------------------------------------------------------------- window


def window(t, product, platform):
    w, h = SIZES[product]
    f = t["flare"]
    side_w = 140 if product == "voicing" else 132
    foot = 22 if f == "fkeys" else 0
    launch_w = 34 if f == "launcher" else 0
    parts = []
    if platform == "macos":
        # A full-height sidebar holds the traffic lights; the toolbar unifies with the title bar.
        side_top = div("height:38px; flex:none; display:flex; align-items:center; padding:0 10px", traffic(t))
        body_h = h - foot
        sb = sidebar(t, product, side_w, body_h, side_top)
        right_w = w - side_w - launch_w
        right = div(f"display:flex; flex-direction:column; width:{right_w}px; height:{body_h}px",
                    mac_toolbar(t, product) + MAIN[product](t, right_w, body_h - 38))
        row = (launcher(t, body_h) if launch_w else "") + sb + right
        parts.append(div(f"display:flex; height:{body_h}px", row))
    else:
        if platform == "linux":
            parts.append(header_bar(t, platform, product, w, 38))
            chrome = 38
        else:
            parts.append(windows_title(t, w))
            chrome = 32
        body_h = h - chrome - foot
        main_w = w - side_w - launch_w
        main_col = ""
        if platform == "windows":
            main_col = div(f"display:flex; flex-direction:column; width:{main_w}px; height:{body_h}px; background:{t['bg']}",
                           command_bar(t, product) + MAIN[product](t, main_w, body_h - 36))
        else:
            main_col = MAIN[product](t, main_w, body_h)
        row = (launcher(t, body_h) if launch_w else "") + sidebar(t, product, side_w, body_h) + main_col
        parts.append(div(f"display:flex; height:{body_h}px", row))
    if foot:
        parts.append(fkeys(t, w, product))
    edge = mix(t["ink"], t["bg"], .7) if lightness(t["bg"]) > .5 else mix(t["ink"], t["bg"], .8)
    return div(f"position:relative; width:{w}px; height:{h}px; overflow:hidden; display:flex; flex-direction:column; "
               f"background:{t['bg']}; color:{t['ink']}; font-family:{t['font']}; box-shadow:inset 0 0 0 1px {edge}", "".join(parts))


def artboard(t, product, platform):
    w, h = SIZES[product]
    title = f"{product.title()} · {t['name']} · {PLATFORM_NAMES[platform]}"
    # The frame line sits above the content.
    body = window(t, product, platform).replace("box-shadow:inset 0 0 0 1px", "outline-offset:-1px; outline:1px solid", 1)
    return page(title, body, CSS, w, h)

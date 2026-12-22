"""Write one plugin window or Live device body for a direction and an instrument."""
from helpers import page
from layouts import ARCHETYPES
from studio import Board, frame, lift, lum, rgba, surface

LIVE_H = 169
CSS = "button{padding:0;margin:0;font:inherit;cursor:pointer} [role=slider]{cursor:ns-resize} button:focus-visible,[role=slider]:focus-visible{outline:2px solid currentColor;outline-offset:2px}"


# A plugin editor opens at least at a natural size, as real plugins do: compact
# controls, and the room they leave goes to the display.
WINDOW = (560, 260)
# A flat editor is as wide as its row of sections, like a software instrument.
FLAT_WINDOW = (440, 220)
BAR = 20  # the editor's preset bar, as every plugin has one
PRESETS = {"spool": ("Tape Slapback", "Factory"), "voicing": ("Drop-2 Pad", "Factory"), "calltime": ("Low Tide Set", "Song")}


def preset_bar(b, inst, x, y, w):
    """Preset name with browse arrows, A/B compare and the editor scale."""
    d = b.d
    dark = lum(d["panel"]) < .45
    well = d.get("well") if d.get("flat") else ("rgba(0,0,0,.35)" if dark else "rgba(255,255,255,.55)")
    line = d.get("line2", d["line"])
    ink, dim = d["ink"], d["dim"]
    if not d.get("flat") and dark and lum(ink) < .45:
        ink, dim = "#ece9e1", "#9d9a92"
    name, bank = PRESETS[inst]
    buttons = [("A", 20), ("B", 20), ("100%", 36)]
    bx = x + w
    for lab, bw in reversed(buttons):
        bx -= bw
        on = lab == "A"
        b.add(f'<div aria-hidden="true" style="position:absolute; left:{bx:.1f}px; top:{y:.1f}px; width:{bw}px; height:{BAR}px; box-sizing:border-box; '
              f'border:1px solid {line}; border-radius:2px; background:{well}"></div>')
        b.text(bx + bw / 2, y + (BAR - 8.5) / 2, lab, 8.5, ink if on else dim, 600, font=d["mono"], ls="0", case="none")
        bx -= 4
    fw = bx - x
    b.add(f'<div aria-hidden="true" style="position:absolute; left:{x:.1f}px; top:{y:.1f}px; width:{fw:.1f}px; height:{BAR}px; box-sizing:border-box; '
          f'border:1px solid {line}; border-radius:2px; background:{well}"></div>')
    b.text(x + 8, y + (BAR - 10) / 2, name, 10, ink, 600, "start", ls="0.01em", case="none")
    b.text(x + 14 + b.text_w(name, 10), y + (BAR - 8.5) / 2 + .5, bank, 8.5, dim, 500, "start", ls="0.02em", case="none")
    b.text(x + fw - 8, y + (BAR - 9) / 2, "◂  ▸", 9, dim, 500, "end", font=d["mono"], ls="0", case="none")


def board(d, inst, fmt):
    """Editors open at 560×260 or more; a Live device is 169 px high and as wide as its controls."""
    b = Board(d, fmt, 0, 0)
    root = ARCHETYPES[d["arch"]](b, inst)
    _, (ix, iy, _, _) = frame(b)
    nw, nh = root.size(b)
    bar = 0 if b.live else BAR + b.sgap
    if b.live:
        b.w, b.h = int(round(nw + 2 * ix + .49)), LIVE_H
    else:
        mw, mh = FLAT_WINDOW if b.flat else WINDOW
        b.w = max(mw, int(round(nw + 2 * ix + .49)))
        b.h = max(mh, int(round(nh + bar + 2 * iy + .49)))
    if nh + bar > b.h - 2 * iy + .5 or nw > b.w - 2 * ix + .5:
        raise ValueError(f"{d['slug']} {inst} {fmt}: content {nw:.0f}×{nh:.0f} overflows {b.w}×{b.h}")
    ornaments, (x, y, iw, ih) = frame(b)
    if bar:
        preset_bar(b, inst, x, y, iw)
    root.draw(b, x, y + bar, iw, ih - bar)
    return b, ornaments


def artboard(d, inst, fmt):
    b, ornaments = board(d, inst, fmt)
    rim = (f"inset 0 0 0 1px {rgba('#000000', .55)}" if d.get("flat") else f"inset 0 1px 0 {'rgba(255,255,255,.22)' if d['panel'] > '#7' else 'rgba(255,255,255,.10)'}, "
           f"inset 0 -1px 0 rgba(0,0,0,.35), inset 0 0 0 1px {lift(d['panel'], -.35)}")
    body = (f'<div style="position:relative; width:{b.w}px; height:{b.h}px; overflow:hidden; box-sizing:border-box; '
            f'background:{surface(d["panel"], d.get("tex", "enamel"))}; box-shadow:{rim}; border-radius:{d.get("radius", 3)}px; '
            f'color:{d["ink"]}; font-family:{d["font"]}">{ornaments}{"".join(b.out)}</div>')
    title = f'{inst.title()} · {d["name"]}' + (" · Live" if fmt == "live" else "")
    return page(title, body, CSS, b.w, b.h)


def cells(d, inst, fmt):
    return board(d, inst, fmt)[0].cells

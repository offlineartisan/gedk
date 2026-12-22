"""Voicing, Spool and Calltime after Teenage Engineering's design language.

One aluminium object per board: tiny mono labels, a strict grid of
identical numbered keys, four colour-coded encoders whose colours map
1:1 to what the black OLED draws, screws, and one orange accent.
"""
import math, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from helpers import page, write, keyboard, wave, knob_ticks, pointer, PROGRESSION, HELD, SECTIONS, PARTS

TABLE = "#ececea"
BODY = "#d6d6d2"
INK = "#161616"
INK2 = "#45453f"  # secondary labels, 6:1 on BODY
KEY = "#f1f1ee"
EDGE = "#b1b1ab"
OLED = "#0a0a0a"
DIM = "#a2a29c"   # secondary text on the OLED
BLUE, GREEN, WHITE, ORANGE = "#2a62d4", "#1c9a55", "#f4f4f1", "#f0571f"
LBLUE, LGREEN = "#6f97f0", "#46c27f"  # brighter variants for lines and text on black
ENC = [BLUE, GREEN, WHITE, ORANGE]
ENC_ON_OLED = [LBLUE, LGREEN, WHITE, ORANGE]
FONT = "font-family: 'IBM Plex Mono', ui-monospace, monospace"

ICONS = {
    "stop": '<rect x="7" y="7" width="10" height="10" fill="currentColor" stroke="none"/>',
    "export": '<path d="M7 17 17 7M9 7h8v8"/>',
    "undo": '<path d="M9 14 4 9l5-5M4 9h10a5 5 0 0 1 0 10h-3"/>',
    "minus": '<path d="M6 12h12"/>',
    "plus": '<path d="M6 12h12M12 6v12"/>',
    "left": '<path d="M14 6 8 12l6 6"/>',
    "right": '<path d="M10 6l6 6-6 6"/>',
    "root": '<path d="M6 7h12M6 12h12M6 17h12"/><circle cx="6" cy="17" r="1.6" fill="currentColor"/>',
    "spread": '<path d="M12 4v16M8 8l4-4 4 4M8 16l4 4 4-4"/>',
    "arp": '<path d="M4 18h4v-4h4v-4h4V6h4"/>',
    "tap": '<circle cx="12" cy="12" r="3" fill="currentColor"/><circle cx="12" cy="12" r="8"/>',
    "keys": '<rect x="3.5" y="6" width="17" height="12" rx="1"/><path d="M8 6v12M12 6v12M16 6v12"/><path d="M6.5 6h3v7h-3zM14.5 6h3v7h-3z" fill="currentColor"/>',
    "guitar": '<circle cx="9" cy="15" r="5"/><circle cx="9" cy="15" r="1.4" fill="currentColor"/><path d="M12.5 11.5 20 4M18 3l3 3"/>',
    "echo": '<circle cx="5" cy="12" r="1.8" fill="currentColor"/><path d="M9 8a5 5 0 0 1 0 8M13 5a9 9 0 0 1 0 14M17 3a12 12 0 0 1 0 18"/>',
    "click": '<path d="M8 20 11 4h2l3 16z"/><path d="M12 15l6-7"/>',
    "count": '<path d="M4 16V8M9 16v-5M14 16v-2.5M19 16v-1"/>',
    "full": '<path d="M3 9h4v6H3zM8.5 9h4v6h-4zM14 9h3v6h-3zM18.5 9H21v6h-2.5z"/>',
    "loop": '<path d="M5 12a6 6 0 0 1 10-4.5L18 10M18 5v5h-5M19 12a6 6 0 0 1-10 4.5L6 14M6 19v-5h5"/>',
}


def icon(name, size=22, color="currentColor"):
    return (f'<svg aria-hidden="true" width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" '
            f'stroke="{color}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{ICONS[name]}</svg>')


def screw(x, y, angle):
    return (f'<svg aria-hidden="true" width="14" height="14" viewBox="0 0 14 14" style="position: absolute; {x}; {y}">'
            f'<circle cx="7" cy="7" r="6.5" fill="#c4c4bf" stroke="#a9a9a3"/>'
            f'<path d="M3 7h8" stroke="#7d7d77" stroke-width="1.6" transform="rotate({angle} 7 7)"/></svg>')


def body(inner, label):
    screws = (screw("left: 14px", "top: 14px", 20) + screw("right: 14px", "top: 14px", -35) +
              screw("left: 14px", "bottom: 14px", 70) + screw("right: 14px", "bottom: 14px", 5))
    return (f'<div style="width: 1280px; height: 720px; box-sizing: border-box; padding: 24px; background: {TABLE}; {FONT}; color: {INK}">'
            f'<main aria-label="{label}" style="position: relative; width: 1232px; height: 672px; box-sizing: border-box; padding: 30px 32px; '
            f'background: {BODY}; border-radius: 22px; box-shadow: inset 0 1px 0 #efefec, inset 0 -2px 0 #c2c2bd, 0 22px 44px rgba(40,40,36,0.16), 0 2px 4px rgba(40,40,36,0.12); '
            f'display: flex; flex-direction: column">{screws}{inner}</main></div>')


def header(name, sub, right=""):
    return (f'<header style="display: flex; align-items: baseline; justify-content: space-between; height: 30px; padding: 0 12px">'
            f'<div style="display: flex; align-items: baseline; gap: 14px">'
            f'<h1 style="margin: 0; font-size: 22px; font-weight: 700; letter-spacing: -0.02em">{name}</h1>'
            f'<span style="font-size: 12px; color: {INK2}">{sub}</span></div>'
            f'<div style="display: flex; align-items: center; gap: 18px; font-size: 12px; color: {INK2}">{right}</div></header>')


def pill(label, icon_name=None, dark=False):
    bg, fg, bd = (INK, "#f4f4f1", INK) if dark else (KEY, INK, EDGE)
    ic = icon(icon_name, 14) if icon_name else ""
    return (f'<button style="display: inline-flex; align-items: center; gap: 8px; height: 30px; padding: 0 14px; border-radius: 15px; '
            f'border: 1px solid {bd}; background: {bg}; color: {fg}; font-size: 12px; font-weight: 500; box-shadow: 0 2px 0 {EDGE}">{label}{ic}</button>')


def pad(num, *, label="", icon_name=None, text=None, size=72, lit=False, selected=False, aria=None, under=True):
    """A square key: number top-left, icon or printed text centre, optional LED, label printed under."""
    bg, fg, nfg = (INK, "#f4f4f1", "#b8b8b2") if selected else (KEY, INK, INK2)
    led = (f'<span aria-hidden="true" style="position: absolute; top: 8px; right: 8px; width: 8px; height: 8px; border-radius: 4px; '
           f'background: {ORANGE}; box-shadow: 0 0 0 2px rgba(240,87,31,0.25)"></span>') if lit else ""
    centre = icon(icon_name, 22) if icon_name else (
        f'<span style="font-size: 12px; font-weight: 600; line-height: 1.25; text-align: center; white-space: pre; margin-top: 12px">{text}</span>')
    a = f' aria-label="{aria}"' if aria else ""
    pressed = ' aria-pressed="true"' if (lit or selected) else ""
    btn = (f'<button{a}{pressed} style="position: relative; width: {size}px; height: {size}px; padding: 0; border-radius: 8px; '
           f'border: 1px solid {INK if selected else EDGE}; background: {bg}; color: {fg}; box-shadow: 0 3px 0 {"#000" if selected else EDGE}; '
           f'display: flex; align-items: center; justify-content: center">'
           f'<span aria-hidden="true" style="position: absolute; top: 6px; left: 8px; font-size: 11px; color: {nfg}">{num:02d}</span>'
           f'{led}{centre}</button>')
    lab = (f'<span style="font-size: 11px; color: {INK2}; white-space: nowrap">{label}</span>') if (label and under) else ""
    return (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 9px; width: {size}px">{btn}{lab}</div>')


def encoder(color, frac, label, value, size=78, muted=False, aria=None):
    """Colour-capped encoder with a printed tick ring."""
    s = size + 34
    c = s / 2
    r_cap = size / 2 - 7
    cap_stroke = "#a9a9a3" if color == WHITE else color
    svg = (f'<svg aria-hidden="true" width="{s}" height="{s}" viewBox="0 0 {s} {s}">'
           f'{knob_ticks(c, c, size / 2 + 4, n=13, length=5, color=INK2, width=1.3)}'
           f'<circle cx="{c}" cy="{c}" r="{size / 2}" fill="#c8c8c3" stroke="#aeaea8"/>'
           f'<circle cx="{c}" cy="{c + 2}" r="{r_cap}" fill="rgba(0,0,0,0.12)"/>'
           f'<circle cx="{c}" cy="{c}" r="{r_cap}" fill="{color}" stroke="{cap_stroke}"/>'
           f'{pointer(c, c, r_cap * 0.35, r_cap - 4, frac, color=INK if color == WHITE else "#ffffff", width=3)}')
    if muted:
        svg += f'<path d="M{c - r_cap - 6} {c + r_cap + 6} {c + r_cap + 6} {c - r_cap - 6}" stroke="{INK}" stroke-width="2.5"/>'
    svg += '</svg>'
    a = aria or f"{label} {value}"
    return (f'<div style="display: flex; flex-direction: column; align-items: center; gap: 2px">'
            f'<button aria-label="{a}" style="padding: 0; border: 0; background: none; border-radius: 50%; line-height: 0">{svg}</button>'
            f'<span style="display: flex; align-items: center; gap: 6px; font-size: 12px; font-weight: 600">'
            f'<span aria-hidden="true" style="width: 8px; height: 8px; border-radius: 2px; background: {color}; border: 1px solid {"#8f8f89" if color == WHITE else color}"></span>{value}</span>'
            f'<span style="font-size: 11px; color: {INK2}">{label}</span></div>')


def grille(w, h):
    return (f'<div aria-hidden="true" style="width: {w}px; height: {h}px; border-radius: 10px; '
            f'background-image: radial-gradient(circle, #8d8d87 1.7px, transparent 2.2px); background-size: 11px 11px; background-position: 2px 2px"></div>')


def oled(w, h, inner, pad_css="18px 22px"):
    return (f'<div style="width: {w}px; height: {h}px; box-sizing: border-box; padding: 10px; border-radius: 14px; background: #1d1d1b; '
            f'box-shadow: inset 0 0 0 1px #000, 0 1px 0 #f0f0ed">'
            f'<div style="position: relative; width: 100%; height: 100%; box-sizing: border-box; padding: {pad_css}; border-radius: 6px; '
            f'background: {OLED}; color: #f4f4f1; overflow: hidden">{inner}</div></div>')


MIDI = {"C": 0, "Db": 1, "D": 2, "Eb": 3, "E": 4, "F": 5, "Gb": 6, "G": 7, "Ab": 8, "A": 9, "Bb": 10, "B": 11}


def midi(n):
    return MIDI[n[:-1]] + 12 * (int(n[-1]) + 1)

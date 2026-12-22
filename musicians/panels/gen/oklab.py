"""OKLab and OKLCH helpers for the desktop design systems.

Themes are written as OKLCH coordinates so that ramps hold even perceived
lightness. Each colour is gamut-mapped to sRGB by reducing chroma at fixed
lightness and hue, then written as hex for the artboards and the Rust catalog.
"""
import math


def _lin_to_srgb(c):
    return 12.92 * c if c <= 0.0031308 else 1.055 * c ** (1 / 2.4) - 0.055


def _srgb_to_lin(c):
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def oklab_to_rgb(L, a, b):
    l_ = L + 0.3963377774 * a + 0.2158037573 * b
    m_ = L - 0.1055613458 * a - 0.0638541728 * b
    s_ = L - 0.0894841775 * a - 1.2914855480 * b
    l, m, s = l_ ** 3, m_ ** 3, s_ ** 3
    return (
        _lin_to_srgb(+4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        _lin_to_srgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        _lin_to_srgb(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s),
    )


def rgb_to_oklab(r, g, b):
    r, g, b = _srgb_to_lin(r), _srgb_to_lin(g), _srgb_to_lin(b)
    l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b
    m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b
    s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b
    l_, m_, s_ = (math.copysign(abs(v) ** (1 / 3), v) for v in (l, m, s))
    return (
        0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
        1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
        0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
    )


def _in_gamut(rgb, eps=1e-4):
    return all(-eps <= c <= 1 + eps for c in rgb)


def _hex(rgb):
    return "#" + "".join(f"{round(min(1, max(0, c)) * 255):02x}" for c in rgb)


def oklch(L, C, h):
    """OKLCH to sRGB hex, keeping lightness and hue and reducing chroma to fit."""
    def rgb(c):
        rad = math.radians(h)
        return oklab_to_rgb(L, c * math.cos(rad), c * math.sin(rad))

    if _in_gamut(rgb(C)):
        return _hex(rgb(C))
    lo, hi = 0.0, C
    for _ in range(24):
        mid = (lo + hi) / 2
        lo, hi = (mid, hi) if _in_gamut(rgb(mid)) else (lo, mid)
    return _hex(rgb(lo))


def _parse(hex_):
    hex_ = hex_.lstrip("#")
    return tuple(int(hex_[i:i + 2], 16) / 255 for i in (0, 2, 4))


def mix(a, b, t):
    """Interpolate two hex colours in OKLab, as gedk's ColorSpace::Oklab gradients do."""
    la, lb = rgb_to_oklab(*_parse(a)), rgb_to_oklab(*_parse(b))
    return _hex(oklab_to_rgb(*(x + (y - x) * t for x, y in zip(la, lb))))


def lightness(hex_):
    return rgb_to_oklab(*_parse(hex_))[0]


def hues(L, C, start, n=4, step=None):
    """n perceptually even colours around the hue wheel at one lightness."""
    step = 360 / n if step is None else step
    return [oklch(L, C, (start + i * step) % 360) for i in range(n)]

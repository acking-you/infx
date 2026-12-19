"""The INFX mark: an X woven from two strokes. The light stroke is an
"i" (dot and stem, the host); the accent stroke passes between them
(the engine, inserted inside). Returns SVG fragments in a 256 box."""

ACCENT_STOPS = [(0, "#FFB547"), (0.55, "#FF6A3D"), (1, "#FF3D81")]
INK = "#EEF1F8"
TILE_A, TILE_B = "#121937", "#0A0F1E"

def defs(prefix="m"):
    stops = "".join(f'<stop offset="{o}" stop-color="{c}"/>' for o, c in ACCENT_STOPS)
    return (
        f'<linearGradient id="{prefix}-accent" x1="64" y1="196" x2="196" y2="64" gradientUnits="userSpaceOnUse">{stops}</linearGradient>'
        f'<linearGradient id="{prefix}-tile" x1="0" y1="0" x2="0" y2="256" gradientUnits="userSpaceOnUse">'
        f'<stop offset="0" stop-color="{TILE_A}"/><stop offset="1" stop-color="{TILE_B}"/></linearGradient>'
        f'<radialGradient id="{prefix}-glow" cx="128" cy="128" r="120" gradientUnits="userSpaceOnUse">'
        f'<stop offset="0" stop-color="#FF6A3D" stop-opacity="0.30"/><stop offset="1" stop-color="#FF6A3D" stop-opacity="0"/></radialGradient>'
    )

def glyph(prefix="m", ink=INK, sw=36):
    # Light "i" (dot and stem) on the falling diagonal; the accent stroke
    # crosses between them. The stem's upper end is cut square, parallel to
    # the accent stroke and 7 units clear of it, so the two read as one
    # woven X. Plain geometry, so every SVG renderer shows the gap.
    r = sw / 2
    dot = f'<circle cx="72" cy="72" r="19" fill="{ink}"/>'
    stem = (f'<line x1="145.7" y1="145.7" x2="188" y2="188" stroke="{ink}" stroke-width="{sw}"/>'
            f'<circle cx="188" cy="188" r="{r:g}" fill="{ink}"/>')
    acc = f'<line x1="70" y1="186" x2="186" y2="70" stroke="url(#{prefix}-accent)" stroke-width="{sw}" stroke-linecap="round"/>'
    return dot + stem + acc

def tile(prefix="m", radius=60):
    return (f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-tile)"/>'
            f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-glow)"/>'
            f'<rect x="1" y="1" width="254" height="254" rx="{radius-1}" fill="none" stroke="#FFFFFF" stroke-opacity="0.08" stroke-width="2"/>')

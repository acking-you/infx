"""The INFX mark: an X drawn from two strokes. The light stroke is an
"i" (dot and stem, the host); the accent stroke passes between them
(the engine, inserted inside). Returns SVG fragments in a 256 box."""


def defs(pal, prefix="m"):
    stops = "".join(f'<stop offset="{o}" stop-color="{c}"/>' for o, c in pal["accent_on_dark"])
    top, bottom = pal["tile"]
    glow, glow_opacity = pal["tile_glow"]
    return (
        f'<linearGradient id="{prefix}-accent" x1="64" y1="196" x2="196" y2="64" gradientUnits="userSpaceOnUse">{stops}</linearGradient>'
        f'<linearGradient id="{prefix}-tile" x1="0" y1="0" x2="0" y2="256" gradientUnits="userSpaceOnUse">'
        f'<stop offset="0" stop-color="{top}"/><stop offset="1" stop-color="{bottom}"/></linearGradient>'
        f'<radialGradient id="{prefix}-glow" cx="128" cy="128" r="120" gradientUnits="userSpaceOnUse">'
        f'<stop offset="0" stop-color="{glow}" stop-opacity="{glow_opacity}"/><stop offset="1" stop-color="{glow}" stop-opacity="0"/></radialGradient>'
    )


def glyph(pal, prefix="m", sw=36):
    # Light "i" (dot and stem) on the falling diagonal; the accent stroke
    # crosses between them. The stem's upper end is cut square, parallel to
    # the accent stroke and 7 units clear of it. Plain geometry, so every SVG
    # renderer shows the gap.
    ink, r = pal["glyph_ink"], sw / 2
    dot = f'<circle cx="72" cy="72" r="19" fill="{ink}"/>'
    stem = (f'<line x1="145.7" y1="145.7" x2="188" y2="188" stroke="{ink}" stroke-width="{sw}"/>'
            f'<circle cx="188" cy="188" r="{r:g}" fill="{ink}"/>')
    acc = f'<line x1="70" y1="186" x2="186" y2="70" stroke="url(#{prefix}-accent)" stroke-width="{sw}" stroke-linecap="round"/>'
    return dot + stem + acc


def tile(pal, prefix="m", radius=60):
    edge, edge_opacity = pal["tile_edge"]
    return (f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-tile)"/>'
            f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-glow)"/>'
            f'<rect x="1" y="1" width="254" height="254" rx="{radius-1}" fill="none" stroke="{edge}" stroke-opacity="{edge_opacity}" stroke-width="2"/>')

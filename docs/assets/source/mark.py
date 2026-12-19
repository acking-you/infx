"""The INFX mark: an X woven from two strokes. The light stroke is an
"i" (dot + stem, the host); the accent stroke is threaded through it
(the engine inserted inside). Returns SVG fragments in a 256 box."""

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
    # passes through a gap cut in the stem, so the two read as one woven X.
    gap = (f'<mask id="{prefix}-gap" maskUnits="userSpaceOnUse" x="0" y="0" width="256" height="256">'
           f'<rect width="256" height="256" fill="#fff"/>'
           f'<line x1="40" y1="216" x2="216" y2="40" stroke="#000" stroke-width="{sw+22}"/></mask>')
    light = (f'<g mask="url(#{prefix}-gap)"><circle cx="72" cy="72" r="19" fill="{ink}"/>'
             f'<line x1="108" y1="108" x2="186" y2="186" stroke="{ink}" stroke-width="{sw}" stroke-linecap="round"/></g>')
    acc = f'<line x1="70" y1="186" x2="186" y2="70" stroke="url(#{prefix}-accent)" stroke-width="{sw}" stroke-linecap="round"/>'
    return gap + light + acc

def tile(prefix="m", radius=60):
    return (f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-tile)"/>'
            f'<rect width="256" height="256" rx="{radius}" fill="url(#{prefix}-glow)"/>'
            f'<rect x="1" y="1" width="254" height="254" rx="{radius-1}" fill="none" stroke="#FFFFFF" stroke-opacity="0.08" stroke-width="2"/>')

def mark_svg(size=256):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 256 256" role="img" aria-label="INFX">'
            f'<title>INFX</title><defs>{defs()}</defs>{tile()}{glyph()}</svg>\n')

if __name__ == "__main__":
    import sys, cairosvg
    svg = mark_svg()
    open(sys.argv[1] + ".svg", "w").write(svg)
    cairosvg.svg2png(bytestring=svg.encode(), write_to=sys.argv[1] + ".png", output_width=512, output_height=512)

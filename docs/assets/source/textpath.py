"""Shape text with HarfBuzz and emit SVG path data (text outlined)."""
import functools
import uharfbuzz as hb
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

FONTS = {
    "display-bold": "/usr/share/fonts/opentype/inter/InterDisplay-Bold.otf",
    "display-xbold": "/usr/share/fonts/opentype/inter/InterDisplay-ExtraBold.otf",
    "display-semi": "/usr/share/fonts/opentype/inter/InterDisplay-SemiBold.otf",
    "bold": "/usr/share/fonts/opentype/inter/Inter-Bold.otf",
    "semi": "/usr/share/fonts/opentype/inter/Inter-SemiBold.otf",
    "medium": "/usr/share/fonts/opentype/inter/Inter-Medium.otf",
    "regular": "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "mono": "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "mono-bold": "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
}

@functools.lru_cache(None)
def _load(name):
    path = FONTS[name]
    blob = hb.Blob.from_file_path(path)
    face = hb.Face(blob)
    font = hb.Font(face)
    tt = TTFont(path)
    return font, tt, tt.getGlyphSet(), tt["head"].unitsPerEm

def shape(text, name, size, tracking=0.0):
    font, tt, gs, upem = _load(name)
    buf = hb.Buffer(); buf.add_str(text); buf.guess_segment_properties()
    hb.shape(font, buf, {"kern": True, "liga": False, "calt": False})
    order = tt.getGlyphOrder()
    scale = size / upem
    out, x = [], 0.0
    for info, pos in zip(buf.glyph_infos, buf.glyph_positions):
        out.append((order[info.codepoint], x + pos.x_offset * scale, pos.y_offset * scale))
        x += pos.x_advance * scale + tracking
    return out, x - tracking, scale

def width(text, name, size, tracking=0.0):
    return shape(text, name, size, tracking)[1]

def path(text, name, size, x, y, tracking=0.0, anchor="start"):
    glyphs, w, scale = shape(text, name, size, tracking)
    _, _, gs, _ = _load(name)
    if anchor == "middle": x -= w / 2
    elif anchor == "end": x -= w
    pen = SVGPathPen(gs)
    for g, gx, gy in glyphs:
        tp = TransformPen(pen, (scale, 0, 0, -scale, x + gx, y - gy))
        gs[g].draw(tp)
    d = pen.getCommands()
    # round numbers to keep files small
    import re
    return re.sub(r"-?\d+\.\d+", lambda m: f"{float(m.group()):.1f}".rstrip("0").rstrip("."), d), w

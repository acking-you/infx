"""Build the INFX brand assets: mark, lockups, banner and poster.
All text is converted to outlines so the SVGs render identically everywhere."""
import os, sys
from xml.sax.saxutils import escape
import cairosvg
import mark
from palettes import PALETTES
from textpath import path

DEFAULT_PALETTE = "paper"
if len(sys.argv) not in (2, 3) or (len(sys.argv) == 3 and sys.argv[2] not in PALETTES):
    sys.exit(f"usage: build.py OUTPUT_DIR [{'|'.join(PALETTES)}] (default {DEFAULT_PALETTE})")
OUT = sys.argv[1]
PAL = PALETTES[sys.argv[2] if len(sys.argv) == 3 else DEFAULT_PALETTE]
os.makedirs(OUT, exist_ok=True)
TEXT, HEAD, MUTED, DIM = PAL["text"], PAL["head"], PAL["muted"], PAL["dim"]
CARD = PAL["card"]

def accent_grad(id_, x1="0", y1="0", x2="1", y2="0", units=None, key="accent"):
    u = f' gradientUnits="{units}"' if units else ""
    stops = "".join(f'<stop offset="{o}" stop-color="{c}"/>' for o, c in PAL[key])
    return f'<linearGradient id="{id_}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}"{u}>{stops}</linearGradient>'

def P(text, font, size, x, y, fill, anchor="start", tracking=0.0):
    d, w = path(text, font, size, x, y, tracking, anchor)
    return f'<path d="{d}" fill="{fill}"/>', w

def placed_mark(prefix, x, y, size):
    s = size / 256
    return (f'<g transform="translate({x} {y}) scale({s:.4f})">'
            f'{mark.tile(PAL, prefix)}{mark.glyph(PAL, prefix)}</g>')

def svg_doc(w, h, title, desc, defs, body):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" role="img" aria-labelledby="t d">'
            f'<title id="t">{escape(title)}</title><desc id="d">{escape(desc)}</desc><defs>{defs}</defs>{body}</svg>\n')

def write(name, svg, png_width, png_svg=None):
    """Write NAME.svg and a PNG rendered from png_svg (default: the same SVG)."""
    with open(f"{OUT}/{name}.svg", "w", encoding="utf-8") as f:
        f.write(svg)
    cairosvg.svg2png(bytestring=(png_svg or svg).encode(), write_to=f"{OUT}/{name}.png", output_width=png_width)

# ---- mark ---------------------------------------------------------------
write("infx-mark", svg_doc(256, 256, "INFX", "The INFX mark: an i whose dot and stem an accent stroke cuts between.",
                          mark.defs(PAL, "m"), mark.tile(PAL, "m") + mark.glyph(PAL, "m")), 512)

# ---- lockups ------------------------------------------------------------
def wordmark(x, baseline, size, in_fill, grad_id):
    a, wa = P("in", "display-bold", size, x, baseline, in_fill, tracking=-size * 0.02)
    b, wb = P("fx", "display-bold", size, x + wa - size * 0.005, baseline, f"url(#{grad_id})", tracking=-size * 0.02)
    return a + b, wa + wb, wa

def lockup(in_fill, accent_key, name, desc):
    size, x0 = 200, 296
    words, w, w_in = wordmark(x0, 200, size, in_fill, "w-accent")
    W = int(x0 + w + 8)
    # The accent gradient spans "fx" alone, as on the banner and poster.
    defs = mark.defs(PAL, "m") + accent_grad("w-accent", x1=str(x0 + w_in), y1="0", x2=str(x0 + w), y2="0", units="userSpaceOnUse", key=accent_key)
    write(name, svg_doc(W, 256, "INFX", desc, defs, placed_mark("m", 0, 0, 256) + words), W * 2)

lockup(PAL["glyph_ink"], "accent_on_dark", "infx-logo-dark", "INFX logo for dark backgrounds.")
lockup(PAL["logo_light_ink"], "accent", "infx-logo-light", "INFX logo for light backgrounds.")

# ---- shared backdrop ----------------------------------------------------
def glow(id_, cx, cy, r, color_opacity):
    color, opacity = color_opacity
    return (f'<radialGradient id="{id_}" cx="{cx}" cy="{cy}" r="{r}"><stop offset="0" stop-color="{color}" stop-opacity="{opacity}"/>'
            f'<stop offset="1" stop-color="{color}" stop-opacity="0"/></radialGradient>')

def backdrop(w, h, glow_a=(0.30, 0.40), glow_b=(0.78, 0.62)):
    bg0, bg1 = PAL["bg"]
    dot, dot_opacity = PAL["dots"]
    defs = (f'<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{bg0}"/><stop offset="1" stop-color="{bg1}"/></linearGradient>'
            + glow("ga", *glow_a, 0.5, PAL["glow_a"]) + glow("gb", *glow_b, 0.42, PAL["glow_b"])
            + f'<pattern id="dots" width="32" height="32" patternUnits="userSpaceOnUse"><circle cx="2" cy="2" r="1.2" fill="{dot}" fill-opacity="{dot_opacity}"/></pattern>')
    body = (f'<rect width="{w}" height="{h}" fill="url(#bg)"/><rect width="{w}" height="{h}" fill="url(#dots)"/>'
            f'<rect width="{w}" height="{h}" fill="url(#ga)"/><rect width="{w}" height="{h}" fill="url(#gb)"/>')
    return defs, body

def chip(x, y, text, size=17, pad=16, h=40):
    t, tw = P(text, "semi", size, x + pad + 16, y + h / 2 + size * 0.36, PAL["chip_text"])
    w = tw + 2 * pad + 16
    d = f'<circle cx="{x + pad + 4}" cy="{y + h/2}" r="4" fill="url(#acc-h)"/>'
    return surface(x, y, w, h, h / 2) + d + t, w

def surface(x, y, w, h, rx, kind="surface"):
    """A translucent panel that reads on the palette's background."""
    color, fill, stroke = PAL[kind]
    return (f'<rect x="{x}" y="{y}" width="{w:.1f}" height="{h}" rx="{rx}" fill="{color}" fill-opacity="{fill}" '
            f'stroke="{color}" stroke-opacity="{stroke}"/>')

def chips(x, y, labels, gap=10, **kw):
    out = ""
    for l in labels:
        c, w = chip(x, y, l, **kw); out += c; x += w + gap
    return out

# Code colours
KW, FN, STR, TXT, PUNCT, CMT = (PAL["code"][k] for k in ("kw", "fn", "str", "txt", "punct", "cmt"))

def code_line(x, y, parts, size=17):
    out = ""
    for text, color in parts:
        p, w = P(text, "mono", size, x, y, color); out += p; x += w
    return out

def code_card(x, y, w, h, title, lines, size=17, lh=30):
    body = (f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="20" fill="{CARD["fill"]}" fill-opacity="{CARD["opacity"]}" stroke="{CARD["line"]}" stroke-width="2"/>'
            f'<line x1="{x}" y1="{y+44}" x2="{x+w}" y2="{y+44}" stroke="{CARD["line"]}" stroke-width="2"/>')
    for i in range(3):
        body += f'<circle cx="{x+26+i*20}" cy="{y+22}" r="6" fill="{CARD["dots"]}"/>'
    t, _ = P(title, "mono", 15, x + w / 2, y + 28, CARD["title"], anchor="middle")
    body += t
    cy = y + 44 + 40
    for parts in lines:
        if parts:
            body += code_line(x + 28, cy, parts, size)
        cy += lh
    return body

RUST = [
    [("let ", KW), ("harness ", TXT), ("= ", PUNCT), ("Harness", FN), ("::", PUNCT), ("builder", FN), ("(dir)", TXT)],
    [("    .", PUNCT), ("model", FN), ("(", PUNCT), ('"openai/gpt-5"', STR), (")", PUNCT)],
    [("    .", PUNCT), ("tool", FN), ("(Inventory)", TXT)],
    [("    .", PUNCT), ("build", FN), ("().", PUNCT), ("await", KW), ("?;", PUNCT)],
    [],
    [("let ", KW), ("session ", TXT), ("= ", PUNCT), ("harness.", TXT), ("session", FN), ("().", PUNCT), ("await", KW), ("?;", PUNCT)],
    [("let ", KW), ("answer ", TXT), ("= ", PUNCT), ("session.", TXT), ("ask", FN), ("(", PUNCT), ('"Explain this"', STR), (")", PUNCT)],
    [("    .", PUNCT), ("await", KW), ("?;", PUNCT)],
    [("println!", FN), ("(", PUNCT), ('"{}"', STR), (", answer.text);", TXT)],
]
SHELL = [
    [("# code mode: call tools from bash", CMT)],
    [("$ ", PUNCT), ("fxtool ", FN), ("lookup_inventory ", TXT), ("\\", PUNCT)],
    [("    ", TXT), ("'{\"sku\":\"keyboard\"}' ", STR), ("| ", PUNCT), ("jq ", FN), (".quantity", TXT)],
]

# ---- banner (README header, GitHub social preview) -----------------------
def banner():
    W, H = 1280, 640
    defs, body = backdrop(W, H)
    defs += f'<clipPath id="frame"><rect width="{W}" height="{H}" rx="28"/></clipPath>'
    defs += mark.defs(PAL, "m") + accent_grad("acc-h") + accent_grad("w-accent")
    x = 96
    body += placed_mark("m", x, 92, 112)
    words, _, _ = wordmark(x + 136, 186, 116, TEXT, "w-accent")
    body += words
    p, _ = P("/ˈɪn.fɪks/  ·  in + fx  ·  infix", "mono", 19, x + 2, 252, DIM, tracking=0.5)
    body += p
    for i, line in enumerate(["Embed an agent", "like a database."]):
        p, _ = P(line, "display-bold", 56, x - 2, 336 + i * 64, HEAD, tracking=-0.6)
        body += p
    for i, line in enumerate(["A native agent engine, powered by fx,", "linked into your Rust application."]):
        p, _ = P(line, "regular", 22, x, 446 + i * 32, MUTED)
        body += p
    c = chips(x, 520, ["Rust SDK", "ACP", "Code mode", "BYOK", "Prebuilt"], size=16, h=38)
    body += c
    body += code_card(744, 84, 440, 472, "main.rs", RUST, size=16, lh=28)
    # shell strip inside the card
    sy = 84 + 472 - 136
    body += f'<line x1="744" y1="{sy}" x2="1184" y2="{sy}" stroke="{CARD["line"]}" stroke-width="2"/>'
    body += code_line(772, sy + 36, SHELL[0], 15)
    body += code_line(772, sy + 68, SHELL[1], 16) + code_line(772, sy + 96, SHELL[2], 16)
    desc = "INFX: embed an agent like a database. A native agent engine, powered by fx, linked into your Rust application."
    # A hairline keeps the rounded banner's edge visible on a page of the same tone.
    edge = (f'<rect x="1" y="1" width="{W-2}" height="{H-2}" rx="27" fill="none" '
            f'stroke="{PAL["divider"][0]}" stroke-opacity="{PAL["divider"][1]}" stroke-width="2"/>')
    rounded = svg_doc(W, H, "INFX", desc, defs, f'<g clip-path="url(#frame)">{body}</g>{edge}')
    # The PNG keeps square corners: social previews are shown on any background.
    write("infx-poster", rounded, W, png_svg=svg_doc(W, H, "INFX", desc, defs, body))

# ---- poster (portrait) ---------------------------------------------------
FEATURES = [
    ("In-process engine", ["fx's agent loop, tools and saved", "sessions run inside your app."]),
    ("One live runtime", ["Rust SDK and ACP clients drive", "the same session."]),
    ("Code mode", ["Commands call every tool through", "fxtool, application tools too."]),
    ("Bring your own key", ["OpenAI Responses endpoints, or", "Codex and Grok sign-in."]),
]

def feature_card(x, y, w, h, title, lines):
    body = surface(x, y, w, h, 22, kind="panel")
    body += f'<rect x="{x+28}" y="{y+30}" width="34" height="6" rx="3" fill="url(#acc-h)"/>'
    t, _ = P(title, "display-bold", 30, x + 28, y + 76, HEAD, tracking=-0.3)
    body += t
    for i, l in enumerate(lines):
        p, _ = P(l, "regular", 20, x + 28, y + 114 + i * 30, MUTED)
        body += p
    return body

def poster():
    W, H = 1080, 1350
    defs, body = backdrop(W, H, glow_a=(0.5, 0.15), glow_b=(0.5, 0.80))
    defs += mark.defs(PAL, "m") + accent_grad("acc-h") + accent_grad("w-accent")
    cx = W / 2
    defs += glow("halo", 0.5, 0.5, 0.5, PAL["halo"])
    body += f'<circle cx="{cx}" cy="172" r="210" fill="url(#halo)"/>'
    body += placed_mark("m", cx - 100, 72, 200)
    _, ww, _ = wordmark(0, 0, 124, TEXT, "w-accent")
    words, _, _ = wordmark(cx - ww / 2, 410, 124, TEXT, "w-accent")
    body += words
    p, _ = P("/ˈɪn.fɪks/  ·  in + fx  ·  infix", "mono", 21, cx, 458, DIM, anchor="middle", tracking=0.5)
    body += p
    for i, line in enumerate(["Embed an agent", "like a database."]):
        p, _ = P(line, "display-bold", 72, cx, 558 + i * 80, HEAD, anchor="middle", tracking=-1)
        body += p
    p, _ = P("A native agent engine, powered by fx, linked into your Rust app.", "regular", 25, cx, 706, MUTED, anchor="middle")
    body += p
    gx, gy, gh, gap = 72, 758, 172, 20
    gw = (W - 144 - gap) / 2
    for i, (t, ls) in enumerate(FEATURES):
        body += feature_card(gx + (i % 2) * (gw + gap), gy + (i // 2) * (gh + gap), gw, gh, t, ls)
    sy = gy + 2 * gh + gap + 28
    body += f'<rect x="72" y="{sy}" width="{W-144}" height="76" rx="18" fill="{CARD["fill"]}" stroke="{CARD["line"]}" stroke-width="2"/>'
    body += code_line(104, sy + 48, [("$ ", PUNCT), ("cargo ", FN), ("add ", TXT), ("infx", STR)], 26)
    p, _ = P("Linux · macOS · Windows · no Zig, no service", "medium", 20, W - 104, sy + 45, CARD["title"], anchor="end")
    body += p
    body += f'<line x1="72" y1="{H-92}" x2="{W-72}" y2="{H-92}" stroke="{PAL["divider"][0]}" stroke-opacity="{PAL["divider"][1]}" stroke-width="2"/>'
    p, _ = P("github.com/acking-you/infx", "semi", 22, 72, H - 48, TEXT)
    body += p
    p, _ = P("Rust · Apache-2.0 · powered by fx", "regular", 20, W - 72, H - 48, DIM, anchor="end")
    body += p
    write("infx-poster-portrait", svg_doc(W, H, "INFX poster", "INFX: embed an agent like a database. In-process engine, one live runtime, code mode, bring your own key.", defs, body), W)

banner()
poster()

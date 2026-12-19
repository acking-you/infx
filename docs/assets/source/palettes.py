"""Colour palettes for the INFX artwork. build.py uses "paper" unless given
another name; the others are kept as alternatives. "accent" colours text and
marks on the palette's background; "accent_on_dark" colours the mark's stroke
on its dark tile and "fx" in the logo for dark backgrounds. Only "paper" is
tuned for the logo on light backgrounds; the dark palettes' accents are too
pale on white."""

# Translucent white panels and lines for the dark palettes. "surface" is for
# chips, "panel" for the poster's feature cards.
_DARK_SURFACE = {"surface": ("#FFFFFF", 0.05, 0.12), "panel": ("#FFFFFF", 0.045, 0.10),
                 "divider": ("#FFFFFF", 0.08), "dots": ("#FFFFFF", 0.06), "tile_edge": ("#FFFFFF", 0.08)}

PALETTES = {
    # Orange to pink on night blue: the first design, replaced by "paper".
    "ember": dict(
        accent=[(0, "#FFB547"), (0.55, "#FF6A3D"), (1, "#FF3D81")],
        accent_on_dark=[(0, "#FFB547"), (0.55, "#FF6A3D"), (1, "#FF3D81")],
        tile=("#121937", "#0A0F1E"), tile_glow=("#FF6A3D", 0.30), glyph_ink="#EEF1F8",
        bg=("#0A0F1E", "#121937"), glow_a=("#FF6A3D", 0.18), glow_b=("#7C5CFF", 0.22),
        head="#F6F7FB", text="#EEF1F8", muted="#A9B3CC", dim="#7F8AA8", chip_text="#DCE2F0",
        logo_light_ink="#0B1020",
        card=dict(fill="#0E1429", opacity=0.92, line="#2A3556", dots="#3A4466", title="#7F8AA8"),
        code=dict(kw="#FF8A65", fn="#8EC5FF", str="#FFD27A", txt="#E6EAF4", punct="#8A96B4", cmt="#6F7B9A"),
        halo=("#FF6A3D", 0.35), **_DARK_SURFACE),
    # Teal to blue on deep sea blue.
    "ocean": dict(
        accent=[(0, "#7DF9E1"), (0.5, "#22D3EE"), (1, "#3B82F6")],
        accent_on_dark=[(0, "#7DF9E1"), (0.5, "#22D3EE"), (1, "#3B82F6")],
        tile=("#0F2A3A", "#071620"), tile_glow=("#22D3EE", 0.26), glyph_ink="#EAF6F8",
        bg=("#061118", "#0B2130"), glow_a=("#14B8A6", 0.18), glow_b=("#3B82F6", 0.22),
        head="#F2FBFC", text="#EAF6F8", muted="#9FB8C2", dim="#6F8C99", chip_text="#D6E9EE",
        logo_light_ink="#071620",
        card=dict(fill="#0A1C27", opacity=0.92, line="#1E3A48", dots="#2C4A58", title="#6F8C99"),
        code=dict(kw="#5EEAD4", fn="#7DD3FC", str="#FDE68A", txt="#E2F1F4", punct="#7F9AA6", cmt="#5F7C88"),
        halo=("#22D3EE", 0.30), **_DARK_SURFACE),
    # Lime to green on near-black, like a terminal.
    "terminal": dict(
        accent=[(0, "#E7FF8A"), (0.5, "#A3E635"), (1, "#22C55E")],
        accent_on_dark=[(0, "#E7FF8A"), (0.5, "#A3E635"), (1, "#22C55E")],
        tile=("#16221B", "#090D0B"), tile_glow=("#84CC16", 0.24), glyph_ink="#EEF3EE",
        bg=("#070A08", "#0F1712"), glow_a=("#65A30D", 0.16), glow_b=("#0EA5E9", 0.10),
        head="#F3F7F2", text="#EEF3EE", muted="#A3B3A6", dim="#748478", chip_text="#DCE6DE",
        logo_light_ink="#0B120E",
        card=dict(fill="#0B120E", opacity=0.92, line="#223228", dots="#2F4236", title="#748478"),
        code=dict(kw="#A3E635", fn="#67E8F9", str="#FDE047", txt="#E5EEE7", punct="#7E9183", cmt="#5E7064"),
        halo=("#84CC16", 0.26), **_DARK_SURFACE),
    # Cobalt blue on paper white; the mark keeps a dark tile. The default.
    "paper": dict(
        # Darker blues on paper, lighter ones on the dark tile, for contrast.
        accent=[(0, "#3B82F6"), (0.5, "#2563EB"), (1, "#1D4ED8")],
        accent_on_dark=[(0, "#93C5FD"), (0.5, "#60A5FA"), (1, "#3B82F6")],
        tile=("#1E293B", "#0F172A"), tile_glow=("#3B82F6", 0.25), glyph_ink="#F8FAFC",
        bg=("#FAFAF7", "#EEF1F6"), glow_a=("#3B82F6", 0.08), glow_b=("#94A3B8", 0.12),
        head="#0F172A", text="#0F172A", muted="#475569", dim="#5B6B80", chip_text="#1E293B",
        logo_light_ink="#0F172A",
        card=dict(fill="#0F172A", opacity=1, line="#26334A", dots="#334155", title="#94A3B8"),
        code=dict(kw="#C4B5FD", fn="#7DD3FC", str="#FCD34D", txt="#E2E8F0", punct="#94A3B8", cmt="#94A3B8"),
        halo=("#3B82F6", 0.14),
        surface=("#0F172A", 0.035, 0.12), panel=("#0F172A", 0.035, 0.12), divider=("#0F172A", 0.10),
        dots=("#0F172A", 0.06), tile_edge=("#FFFFFF", 0.08)),
}

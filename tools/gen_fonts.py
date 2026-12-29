#!/usr/bin/env python3
"""Generate anti-aliased 8-bit alpha bitmap font atlases for OrbytOS."""

from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
OUT_FILE = ROOT / "crates" / "orbyt-gfx" / "src" / "font_data.rs"

EXTRA_CHARS = "áéíóúñüàèòçïÁÉÍÓÚÑÜÀÈÒÇÏ·¿¡°×÷—•←→−…★☆"
# Text fonts: all of Latin-1 and Latin Extended-A, Cyrillic, typography, arrows, maths and boxes.
WIDE_CHARS = (
    [chr(c) for c in range(0xA0, 0x180) if c != 0xAD]
    + [chr(c) for c in range(0x400, 0x460)]
    + list("ƒπαβγδεθλμσφωΔΣΩΦ–‘’‚“”„†‡‰‹›€₧™№↑↓↔↕↵⇧⌘⌥⌫⌐√∞≈≠≡≤≥∂∑∏∫∩")
    + [chr(c) for c in range(0x2550, 0x256D)]
    + list("─│┌┐└┘├┤┬┴┼▀▄█▌▐░▒▓■□▪▫▲△▶▸▼▾◀◂●○◆◇✓✗✕")
)
# Titles only (32 and 56 px): the same letters, without Cyrillic, boxes or shapes.
TITLE_CHARS = [chr(c) for c in range(0xA0, 0x180) if c != 0xAD] + list("–‘’“”„‹›€™↑↓√≤≥≈")
SYMBOL_CHARS = set("★☆")
SYMBOL_FONT_CANDIDATES = ["C:/Windows/Fonts/seguisym.ttf", "C:/Windows/Fonts/segoeui.ttf"]
BASE_CHARS = [chr(c) for c in range(0x20, 0x7F)] + list(EXTRA_CHARS)


def chars_for(size: int) -> list[str]:
    return sorted(set(BASE_CHARS + (TITLE_CHARS if size > 20 else WIDE_CHARS)), key=ord)


def lacks(font: ImageFont.FreeTypeFont, ch: str) -> bool:
    """Whether `font` draws its "missing character" box for `ch`."""
    return not ch.isspace() and bytes(font.getmask(ch)) == bytes(font.getmask("\U0010FFFE"))

FONT_SPECS = [
    ("FONT_UI_12", ["C:/Windows/Fonts/segoeui.ttf", "C:/Windows/Fonts/arial.ttf"], 12),
    ("FONT_UI_14", ["C:/Windows/Fonts/segoeui.ttf", "C:/Windows/Fonts/arial.ttf"], 14),
    ("FONT_UI_14_BOLD", ["C:/Windows/Fonts/segoeuib.ttf", "C:/Windows/Fonts/arialbd.ttf"], 14),
    ("FONT_DISPLAY_32", ["C:/Windows/Fonts/segoeuisl.ttf", "C:/Windows/Fonts/segoeui.ttf", "C:/Windows/Fonts/arial.ttf"], 32),
    ("FONT_HERO_56", ["C:/Windows/Fonts/segoeuil.ttf", "C:/Windows/Fonts/segoeuisl.ttf", "C:/Windows/Fonts/segoeui.ttf", "C:/Windows/Fonts/arial.ttf"], 56),
    ("FONT_MONO_14", ["C:/Windows/Fonts/CascadiaMono.ttf", "C:/Windows/Fonts/consola.ttf"], 14),
]


def find_font(candidates: list[str], size: int) -> ImageFont.FreeTypeFont:
    for path in candidates:
        p = Path(path)
        if p.exists():
            return ImageFont.truetype(str(p), size=size)
    raise FileNotFoundError(f"None of the font candidates exist: {candidates}")


def rust_char_literal(ch: str) -> str:
    if ch == "\\":
        return "'\\\\'"
    if ch == "'":
        return "'\\''"
    code = ord(ch)
    if 0x20 <= code <= 0x7E:
        return f"'{ch}'"
    return f"'\\u{{{code:04X}}}'"


def rasterize_font(name: str, font: ImageFont.FreeTypeFont, size: int) -> tuple[str, int]:
    ascent, descent = font.getmetrics()
    line_height = max(ascent + descent, size + 2)
    sym_font = find_font(SYMBOL_FONT_CANDIDATES, size)
    sym_ascent, _ = sym_font.getmetrics()
    pad = 16
    tmp_w = size * 3 + pad * 2
    tmp_h = line_height + pad * 2

    bitmap = bytearray()
    glyph_entries: list[str] = []

    mono = "MONO" in name
    for ch in chars_for(size):
        fallback = ch not in SYMBOL_CHARS and lacks(font, ch)
        if fallback and lacks(sym_font, ch):
            print(f"  {name}: no font has {ch!r} (U+{ord(ch):04X})")
            continue
        if ch in SYMBOL_CHARS or fallback:
            active_font = sym_font
            draw_y = pad + (ascent - sym_ascent)
        else:
            active_font = font
            draw_y = pad
        advance = max(1, min(255, int(round(active_font.getlength(ch)))))
        if mono and fallback:
            advance = int(round(font.getlength("M")))  # keep the terminal's columns
        img = Image.new("L", (tmp_w, tmp_h), 0)
        draw = ImageDraw.Draw(img)
        draw.text((pad, draw_y), ch, font=active_font, fill=255)
        bbox = img.getbbox()
        if bbox is None:
            glyph_entries.append(
                f"    GlyphMetric {{ ch: {rust_char_literal(ch)}, width: 0, height: 0, x_off: 0, y_off: 0, advance: {advance}, data_offset: 0 }},"
            )
            continue

        x0, y0, x1, y1 = bbox
        w = x1 - x0
        h = y1 - y0
        x_off = max(-128, min(127, x0 - pad))
        y_off = max(-128, min(127, y0 - pad))
        if w > 255 or h > 255:
            raise ValueError(f"Glyph {ch!r} in {name} exceeds u8 dimensions: {w}x{h}")

        offset = len(bitmap)
        crop = img.crop(bbox)
        bitmap.extend(crop.tobytes())

        glyph_entries.append(
            f"    GlyphMetric {{ ch: {rust_char_literal(ch)}, width: {w}, height: {h}, x_off: {x_off}, y_off: {y_off}, advance: {advance}, data_offset: {offset} }},"
        )

    lines = [
        f"static {name}_GLYPHS: &[GlyphMetric] = &[",
        *glyph_entries,
        "];",
        "",
        f"static {name}_BITMAP: &[u8] = &[",
    ]
    for i in range(0, len(bitmap), 24):
        chunk = ", ".join(f"0x{b:02X}" for b in bitmap[i : i + 24])
        lines.append(f"    {chunk},")
    lines.extend([
        "];",
        "",
        f"pub static {name}: BitmapFont = BitmapFont {{",
        f"    line_height: {line_height},",
        f"    ascent: {ascent},",
        f"    glyphs: {name}_GLYPHS,",
        f"    bitmap: {name}_BITMAP,",
        "};",
        "",
    ])
    return "\n".join(lines), len(bitmap)


def main() -> None:
    OUT_FILE.parent.mkdir(parents=True, exist_ok=True)
    parts = [
        "// Auto-generated by tools/gen_fonts.py. Do not edit manually.",
        "",
        "#[derive(Clone, Copy)]",
        "pub struct GlyphMetric {",
        "    pub ch: char,",
        "    pub width: u8,",
        "    pub height: u8,",
        "    pub x_off: i8,",
        "    pub y_off: i8,",
        "    pub advance: u8,",
        "    pub data_offset: u32,",
        "}",
        "",
        "pub struct BitmapFont {",
        "    pub line_height: u16,",
        "    pub ascent: u16,",
        "    pub glyphs: &'static [GlyphMetric],",
        "    pub bitmap: &'static [u8],",
        "}",
        "",
    ]

    total_bytes = 0
    for name, candidates, size in FONT_SPECS:
        font = find_font(candidates, size)
        section, nbytes = rasterize_font(name, font, size)
        parts.append(section)
        total_bytes += nbytes
        print(f"Rasterized {name}: {len(chars_for(size))} glyphs, {nbytes} bitmap bytes")

    OUT_FILE.write_text("\n".join(parts), encoding="utf-8")
    print(f"Wrote {OUT_FILE} ({OUT_FILE.stat().st_size} bytes total, {total_bytes} raw bitmap bytes)")


if __name__ == "__main__":
    main()

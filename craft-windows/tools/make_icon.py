"""Genera assets/craft.ico (icono de Craft para Windows) en varios tamaños.

Uso: python tools/make_icon.py   (necesita Pillow). El .ico resultante se incrusta en Craft.exe y en el
instalador al compilar (ver build.rs), así que solo hace falta volver a ejecutarlo para cambiar el icono.
"""
import os

from PIL import Image, ImageDraw, ImageFilter, ImageFont

S = 1024
HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "assets", "craft.ico")


def rounded_mask(size, margin, radius):
    m = Image.new("L", (size, size), 0)
    ImageDraw.Draw(m).rounded_rectangle([margin, margin, size - margin, size - margin], radius=radius, fill=255)
    return m


def main():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    # Diagonal gradient #2563eb -> #0ea5e9 (the Craft logo colours).
    big = Image.linear_gradient("L").resize((S * 2, S * 2)).rotate(-20, resample=Image.BICUBIC)
    grad = big.crop((S // 2, S // 2, S // 2 + S, S // 2 + S))
    c1 = Image.new("RGBA", (S, S), (37, 99, 235, 255))
    c2 = Image.new("RGBA", (S, S), (14, 165, 233, 255))
    body_col = Image.composite(c2, c1, grad)
    mask = rounded_mask(S, 40, 230)

    shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    shadow.putalpha(mask.filter(ImageFilter.GaussianBlur(18)).point(lambda a: int(a * 0.35)))
    img.alpha_composite(shadow, (0, 14))
    body = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    body.paste(body_col, (0, 0), mask)
    img.alpha_composite(body)

    # Soft highlight on the top half.
    hl_alpha = Image.linear_gradient("L").resize((S, S)).point(lambda v: max(0, int(46 * (1 - v / 127.5))) if v < 128 else 0)
    hl = Image.new("RGBA", (S, S), (255, 255, 255, 0))
    hl.putalpha(Image.composite(hl_alpha, Image.new("L", (S, S), 0), mask))
    img.alpha_composite(hl)

    # "</>" glyph.
    font = None
    fonts = os.path.join(os.environ.get("WINDIR", r"C:\Windows"), "Fonts")
    for name in ("consolab.ttf", "CascadiaCode.ttf", "segoeuib.ttf"):
        try:
            font = ImageFont.truetype(os.path.join(fonts, name), 380)
            break
        except OSError:
            pass
    if font is None:
        font = ImageFont.load_default()
    d = ImageDraw.Draw(img)
    text = "</>"
    bb = d.textbbox((0, 0), text, font=font)
    tx = (S - (bb[2] - bb[0])) / 2 - bb[0]
    ty = (S - (bb[3] - bb[1])) / 2 - bb[1]
    sh = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(sh).text((tx, ty + 16), text, font=font, fill=(0, 0, 0, 90))
    img.alpha_composite(sh.filter(ImageFilter.GaussianBlur(10)))
    d.text((tx, ty), text, font=font, fill=(255, 255, 255, 255))

    sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
    img.save(OUT, format="ICO", sizes=[(s, s) for s in sizes])
    img.resize((256, 256), Image.LANCZOS).save(os.path.join(HERE, "..", "assets", "craft-256.png"))
    print("craft.ico:", os.path.getsize(OUT), "bytes")


if __name__ == "__main__":
    main()

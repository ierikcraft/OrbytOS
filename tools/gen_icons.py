#!/usr/bin/env python3
"""Generate 4x Lanczos-supersampled macOS-style RGBA icons for OrbytOS."""

import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent.parent
TOOLS_ASSETS_DIR = Path(__file__).resolve().parent / "assets"
ASSETS_DIR = ROOT / "crates" / "orbyt-gfx" / "assets"
PREVIEW_PATH = ROOT / "build" / "icons_preview.png"

HI = 192  # 4x supersampled master resolution


def lerp_color(c1: tuple[int, ...], c2: tuple[int, ...], t: float) -> tuple[int, ...]:
    t = max(0.0, min(1.0, t))
    return tuple(int(round(a + (b - a) * t)) for a, b in zip(c1, c2))


def make_squircle_mask(size: int, margin: int, power: float = 4.6) -> Image.Image:
    """Create a smooth macOS continuous superellipse alpha mask at 4x resolution."""
    mask = Image.new("L", (size, size), 0)
    px = mask.load()
    cx = (size - 1) / 2.0
    cy = (size - 1) / 2.0
    rx = size / 2.0 - margin
    ry = size / 2.0 - margin
    for y in range(size):
        dy = abs(y - cy) / ry
        for x in range(size):
            dx = abs(x - cx) / rx
            d = (dx ** power + dy ** power) ** (1.0 / power)
            if d <= 0.985:
                px[x, y] = 255
            elif d < 1.015:
                cov = int(round((1.015 - d) / 0.030 * 255))
                px[x, y] = max(0, min(255, cov))
    return mask


def vgradient(size: int, top: tuple[int, int, int], bot: tuple[int, int, int]) -> Image.Image:
    img = Image.new("RGBA", (size, size))
    px = img.load()
    for y in range(size):
        r, g, b = lerp_color(top, bot, y / max(1, size - 1))
        for x in range(size):
            px[x, y] = (r, g, b, 255)
    return img


def finish_squircle(content: Image.Image, mask: Image.Image, rim_alpha: int = 70) -> Image.Image:
    """Apply continuous squircle mask, soft ambient shadow, and subtle top specular rim."""
    size = content.width
    clipped = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    clipped.paste(content, (0, 0), mask)

    # Subtle top specular inner rim
    rim = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    rpx = rim.load()
    mpx = mask.load()
    for y in range(2, size - 2):
        for x in range(2, size - 2):
            if mpx[x, y] > 180 and (mpx[x, y - 3] < 120):
                rpx[x, y] = (255, 255, 255, rim_alpha)
            elif mpx[x, y] > 180 and (
                mpx[x - 2, y] < 100 or mpx[x + 2, y] < 100 or mpx[x, y + 2] < 100
            ):
                rpx[x, y] = (0, 0, 0, 48)
    clipped = Image.alpha_composite(clipped, rim)

    # Soft grounded drop shadow
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    shadow_alpha = mask.point(lambda v: int(v * 0.34))
    shadow.paste((0, 0, 0, 255), (0, 5), shadow_alpha)
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=4.5))
    return Image.alpha_composite(shadow, clipped)


def load_font(size: int, bold: bool = False) -> ImageFont.FreeTypeFont:
    cands = (
        ["C:/Windows/Fonts/segoeuib.ttf", "C:/Windows/Fonts/arialbd.ttf"]
        if bold
        else ["C:/Windows/Fonts/segoeui.ttf", "C:/Windows/Fonts/arial.ttf"]
    )
    for c in cands:
        if Path(c).exists():
            return ImageFont.truetype(c, size=size)
    return ImageFont.load_default()


def gen_explorer(mask: Image.Image) -> Image.Image:
    """Executive midnight-sapphire squircle with 3D frosted cyan Explorer folder & diamond clasp."""
    base = vgradient(HI, (30, 64, 175), (15, 30, 74))

    # Subtle ambient top-center cyan glow
    glow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse([24, 12, HI - 24, 130], fill=(56, 189, 248, 52))
    glow = glow.filter(ImageFilter.GaussianBlur(radius=14))
    base = Image.alpha_composite(base, glow)

    # Folder back plate + top-left rounded tab
    back_grad = vgradient(HI, (64, 188, 255), (26, 122, 232))
    back_mask = Image.new("L", (HI, HI), 0)
    bm = ImageDraw.Draw(back_mask)
    bm.rounded_rectangle([32, 42, 94, 80], radius=12, fill=255)
    bm.polygon([(82, 43), (104, 60), (82, 60)], fill=255)
    bm.rounded_rectangle([32, 56, HI - 32, HI - 40], radius=16, fill=255)

    # Soft shadow under folder
    fsh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    fsh.paste((4, 10, 32, 135), (0, 5), back_mask)
    fsh = fsh.filter(ImageFilter.GaussianBlur(radius=5))
    base = Image.alpha_composite(base, fsh)
    base.paste(back_grad, (0, 0), back_mask)

    # Crisp white paper sheet peeking inside the folder
    paper = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(paper).rounded_rectangle([42, 62, HI - 42, 92], radius=8, fill=(244, 249, 255, 240))
    base = Image.alpha_composite(base, paper)

    # Crease shadow before front frosted flap
    crease = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(crease).rectangle([34, 66, HI - 34, 82], fill=(6, 32, 92, 95))
    crease = crease.filter(ImageFilter.GaussianBlur(radius=3))
    base = Image.alpha_composite(base, crease)

    # Frosted electric-sky front flap
    front_grad = vgradient(HI, (130, 222, 255), (36, 138, 246))
    front_mask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(front_mask).rounded_rectangle([32, 72, HI - 32, HI - 36], radius=16, fill=255)
    base.paste(front_grad, (0, 0), front_mask)

    # Diagonal glass sheen across front flap
    sheen = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(sheen).polygon([(32, 72), (124, 72), (62, HI - 36), (32, HI - 36)], fill=(255, 255, 255, 38))
    sheen_clip = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    sheen_clip.paste(sheen, (0, 0), front_mask)
    base = Image.alpha_composite(base, sheen_clip)

    draw = ImageDraw.Draw(base)
    draw.rounded_rectangle([32, 72, HI - 32, HI - 36], radius=16, outline=(255, 255, 255, 135), width=3)

    # Crisp luminous diamond index clasp in center of flap
    cx, cy = HI // 2, 114
    d_outer = [(cx, cy - 17), (cx + 17, cy), (cx, cy + 17), (cx - 17, cy)]
    d_inner = [(cx, cy - 8), (cx + 8, cy), (cx, cy + 8), (cx - 8, cy)]
    draw.polygon(d_outer, fill=(248, 252, 255, 235))
    draw.polygon(d_inner, fill=(38, 138, 244, 255))

    return finish_squircle(base, mask, rim_alpha=95)


def gen_browser(mask: Image.Image) -> Image.Image:
    """Orbit Browser icon: deep cobalt squircle, frosted compass dial, glowing cyan orbit & two-tone needle."""
    base = vgradient(HI, (42, 106, 248), (15, 24, 52))
    cx, cy = HI // 2, HI // 2

    # Soft cyan aura behind compass
    aura = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(aura).ellipse([cx - 64, cy - 64, cx + 64, cy + 64], fill=(56, 206, 255, 65))
    aura = aura.filter(ImageFilter.GaussianBlur(radius=12))
    base = Image.alpha_composite(base, aura)

    # Frosted glass compass dial
    dial = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    dd = ImageDraw.Draw(dial)
    dd.ellipse([cx - 62, cy - 62, cx + 62, cy + 62], fill=(22, 48, 108, 190), outline=(186, 230, 255, 165), width=4)
    dd.ellipse([cx - 52, cy - 52, cx + 52, cy + 52], outline=(255, 255, 255, 38), width=2)

    # 12 subtle cardinal/hour tick marks
    for i in range(12):
        ang = (i / 12.0) * math.pi * 2.0
        r_out = 55.0
        r_in = 45.0 if i % 3 == 0 else 49.0
        w_tick = 4 if i % 3 == 0 else 2
        col = (240, 248, 255, 220) if i % 3 == 0 else (180, 215, 255, 125)
        dd.line(
            [
                (cx + math.cos(ang) * r_in, cy + math.sin(ang) * r_in),
                (cx + math.cos(ang) * r_out, cy + math.sin(ang) * r_out),
            ],
            fill=col,
            width=w_tick,
        )
    base = Image.alpha_composite(base, dial)

    # Glowing tilted cyan orbital ring across the compass
    orb = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    od = ImageDraw.Draw(orb)
    od.arc([cx - 68, cy - 22, cx + 68, cy + 22], start=35, end=325, fill=(92, 236, 255, 215), width=6)
    orb = orb.rotate(-28, center=(cx, cy), resample=Image.Resampling.BICUBIC)
    orb_glow = orb.filter(ImageFilter.GaussianBlur(radius=4))
    base = Image.alpha_composite(base, orb_glow)
    base = Image.alpha_composite(base, orb)

    # Two-tone compass needle tilted at -40 degrees (NE coral red, SW pearl white)
    needle = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    nd = ImageDraw.Draw(needle)
    ang = math.radians(-42.0)
    ca, sa = math.cos(ang), math.sin(ang)
    px, py = -sa, ca  # perpendicular unit vector

    tip_n = (cx + ca * 44.0, cy + sa * 44.0)
    tip_s = (cx - ca * 44.0, cy - sa * 44.0)
    side_l = (cx + px * 11.5, cy + py * 11.5)
    side_r = (cx - px * 11.5, cy - py * 11.5)

    nd.polygon([tip_n, side_r, side_l], fill=(255, 92, 82, 255))
    nd.polygon([tip_s, side_l, side_r], fill=(246, 250, 255, 255))
    nd.ellipse([cx - 8, cy - 8, cx + 8, cy + 8], fill=(226, 232, 242, 255), outline=(36, 48, 76, 180), width=2)

    n_sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    n_sh.paste((0, 0, 0, 120), (0, 4), needle.split()[3])
    n_sh = n_sh.filter(ImageFilter.GaussianBlur(radius=3.5))
    base = Image.alpha_composite(base, n_sh)
    base = Image.alpha_composite(base, needle)

    return finish_squircle(base, mask, rim_alpha=105)


def gen_terminal(mask: Image.Image) -> Image.Image:
    # Brushed aluminum frame
    base = vgradient(HI, (226, 230, 238), (144, 152, 166))
    draw = ImageDraw.Draw(base)

    # Recessed dark obsidian screen
    draw.rounded_rectangle([20, 20, HI - 20, HI - 20], radius=22, fill=(18, 21, 27, 255))
    screen = vgradient(HI, (28, 32, 40), (12, 14, 18))
    scr_mask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(scr_mask).rounded_rectangle([24, 24, HI - 24, HI - 24], radius=18, fill=255)
    base.paste(screen, (0, 0), scr_mask)

    # Subtle diagonal glass sheen
    sheen = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(sheen).polygon([(24, 24), (HI - 44, 24), (24, HI - 64)], fill=(255, 255, 255, 16))
    sheen_clipped = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    sheen_clipped.paste(sheen, (0, 0), scr_mask)
    base = Image.alpha_composite(base, sheen_clipped)

    # Glow behind `>_`
    glow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.rounded_rectangle([94, 114, 134, 128], radius=5, fill=(68, 238, 158, 160))
    glow = glow.filter(ImageFilter.GaussianBlur(radius=6))
    base = Image.alpha_composite(base, glow)

    # Crisp `>` chevron and `_` cursor
    draw = ImageDraw.Draw(base)
    chev = [(46, 58), (78, 84), (46, 110)]
    draw.line(chev, fill=(242, 246, 252, 255), width=11, joint="curve")
    for px, py in chev:
        draw.ellipse([px - 5.5, py - 5.5, px + 5.5, py + 5.5], fill=(242, 246, 252, 255))
    draw.rounded_rectangle([92, 114, 136, 126], radius=6, fill=(76, 238, 162, 255))

    return finish_squircle(base, mask, rim_alpha=90)


def gen_notes(mask: Image.Image) -> Image.Image:
    base = vgradient(HI, (255, 255, 255), (235, 237, 242))
    cap = vgradient(HI, (255, 212, 70), (244, 160, 22))
    cap_mask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(cap_mask).rectangle([0, 0, HI, 58], fill=255)
    base.paste(cap, (0, 0), cap_mask)

    draw = ImageDraw.Draw(base)
    # Soft perforated / ruled separator under amber header
    draw.rectangle([0, 58, HI, 62], fill=(214, 150, 38, 90))
    draw.rectangle([0, 62, HI, 66], fill=(0, 0, 0, 18))

    # Crisp notepad ruled lines
    for y in (92, 118, 144):
        draw.rectangle([24, y, HI - 24, y + 3], fill=(210, 214, 222, 255))
    draw.rounded_rectangle([32, 76, 108, 82], radius=3, fill=(192, 198, 210, 255))

    return finish_squircle(base, mask, rim_alpha=110)


def gen_calculator(mask: Image.Image) -> Image.Image:
    base = vgradient(HI, (62, 67, 78), (28, 31, 38))
    draw = ImageDraw.Draw(base)

    # Recessed dark LCD
    draw.rounded_rectangle([24, 24, HI - 24, 68], radius=12, fill=(18, 20, 25, 255))
    draw.rounded_rectangle([24, 24, HI - 24, 68], radius=12, outline=(255, 255, 255, 22), width=2)
    f_lcd = load_font(30, bold=False)
    draw.text((HI - 34, 46), "128", font=f_lcd, fill=(242, 246, 252, 255), anchor="rm")

    # 3x2 tactile key grid
    cols = [24, 76, 128]
    rows = [80, 126]
    bw, bh = 40, 36
    for r_i, ry in enumerate(rows):
        for c_i, cx in enumerate(cols):
            if c_i == 2:
                top_c, bot_c = (255, 168, 26), (235, 128, 4)
            else:
                top_c, bot_c = (94, 100, 112), (70, 74, 84)
            key_img = vgradient(HI, top_c, bot_c)
            km = Image.new("L", (HI, HI), 0)
            ImageDraw.Draw(km).rounded_rectangle([cx, ry, cx + bw, ry + bh], radius=10, fill=255)
            base.paste(key_img, (0, 0), km)
            draw.rounded_rectangle([cx, ry, cx + bw, ry + bh], radius=10, outline=(255, 255, 255, 28), width=2)

    # Minimalist glyphs on orange column (`+` and `=`) and subtle dots on number keys
    draw = ImageDraw.Draw(base)
    ox = cols[2] + bw // 2
    oy1 = rows[0] + bh // 2
    draw.line([(ox - 9, oy1), (ox + 9, oy1)], fill=(255, 255, 255, 255), width=5)
    draw.line([(ox, oy1 - 9), (ox, oy1 + 9)], fill=(255, 255, 255, 255), width=5)

    oy2 = rows[1] + bh // 2
    draw.line([(ox - 9, oy2 - 5), (ox + 9, oy2 - 5)], fill=(255, 255, 255, 255), width=5)
    draw.line([(ox - 9, oy2 + 5), (ox + 9, oy2 + 5)], fill=(255, 255, 255, 255), width=5)

    return finish_squircle(base, mask, rim_alpha=75)


def gen_monitor(mask: Image.Image) -> Image.Image:
    base = vgradient(HI, (24, 48, 42), (10, 22, 19))
    draw = ImageDraw.Draw(base)

    # Subtle grid
    for gx in range(36, HI - 20, 28):
        draw.line([(gx, 20), (gx, HI - 20)], fill=(52, 245, 164, 24), width=2)
    for gy in range(36, HI - 20, 28):
        draw.line([(20, gy), (HI - 20, gy)], fill=(52, 245, 164, 24), width=2)

    mid = HI // 2 + 4
    wave = [
        (16, mid),
        (54, mid),
        (68, mid - 18),
        (82, mid + 24),
        (98, mid - 54),
        (114, mid + 46),
        (128, mid - 14),
        (140, mid),
        (176, mid),
    ]

    # Translucent area fill under pulse
    area = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(area).polygon(wave + [(176, HI), (16, HI)], fill=(52, 245, 164, 34))
    base = Image.alpha_composite(base, area)

    # Glowing bloom pass
    glow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(glow).line(wave, fill=(52, 245, 164, 190), width=12, joint="curve")
    glow = glow.filter(ImageFilter.GaussianBlur(radius=5.5))
    base = Image.alpha_composite(base, glow)

    # Sharp crisp core waveform
    draw = ImageDraw.Draw(base)
    draw.line(wave, fill=(116, 255, 196, 255), width=6, joint="curve")
    for wx, wy in wave[2:-1]:
        draw.ellipse([wx - 3, wy - 3, wx + 3, wy + 3], fill=(160, 255, 215, 255))

    return finish_squircle(base, mask, rim_alpha=75)


def gen_settings(mask: Image.Image) -> Image.Image:
    base = vgradient(HI, (224, 228, 236), (132, 140, 152))
    cx, cy = HI // 2, HI // 2

    # Subtle outer metallic recessed circle
    draw = ImageDraw.Draw(base)
    draw.ellipse([26, 26, HI - 26, HI - 26], fill=(108, 114, 126, 255), outline=(255, 255, 255, 110), width=3)

    # 12 precision gear teeth
    gear = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    gd = ImageDraw.Draw(gear)
    teeth = 12
    pts = []
    for i in range(teeth * 4):
        ang = (i / (teeth * 4)) * math.pi * 2.0
        phase = i % 4
        r = 62.0 if phase in (1, 2) else 49.0
        pts.append((cx + math.cos(ang) * r, cy + math.sin(ang) * r))
    gd.polygon(pts, fill=(58, 63, 74, 255))
    gd.ellipse([cx - 46, cy - 46, cx + 46, cy + 46], fill=(74, 80, 92, 255), outline=(218, 224, 234, 140), width=3)
    gd.ellipse([cx - 32, cy - 32, cx + 32, cy + 32], fill=(42, 46, 54, 255))

    # 4 clean inner spokes
    for k in range(4):
        ang = k * math.pi / 2.0 + math.pi / 4.0
        x2 = cx + math.cos(ang) * 31.0
        y2 = cy + math.sin(ang) * 31.0
        gd.line([(cx, cy), (x2, y2)], fill=(154, 162, 174, 255), width=7)

    gd.ellipse([cx - 17, cy - 17, cx + 17, cy + 17], fill=(214, 220, 230, 255), outline=(42, 46, 54, 255), width=3)
    gd.ellipse([cx - 7, cy - 7, cx + 7, cy + 7], fill=(64, 70, 80, 255))

    # Soft gear shadow
    g_shadow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    g_shadow.paste((0, 0, 0, 120), (0, 3), gear.split()[3])
    g_shadow = g_shadow.filter(ImageFilter.GaussianBlur(radius=3))
    base = Image.alpha_composite(base, g_shadow)
    base = Image.alpha_composite(base, gear)

    return finish_squircle(base, mask, rim_alpha=105)


def gen_drive() -> Image.Image:
    """Brushed-aluminum macOS SSD drive icon (Orbyt HD)."""
    img = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))

    # Soft shadow under drive enclosure
    sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(sh).rounded_rectangle([24, 42, HI - 24, HI - 24], radius=24, fill=(0, 0, 0, 110))
    sh = sh.filter(ImageFilter.GaussianBlur(radius=6))
    img = Image.alpha_composite(img, sh)

    # Dark anodized front lip / bottom thickness
    body = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    bd = ImageDraw.Draw(body)
    bd.rounded_rectangle([24, 34, HI - 24, HI - 28], radius=22, fill=(44, 48, 56, 255))

    # Brushed aluminum top surface
    top_grad = vgradient(HI, (242, 245, 250), (182, 190, 202))
    top_mask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(top_mask).rounded_rectangle([24, 30, HI - 24, HI - 52], radius=22, fill=255)
    body.paste(top_grad, (0, 0), top_mask)
    bd.rounded_rectangle([24, 30, HI - 24, HI - 52], radius=22, outline=(255, 255, 255, 160), width=2)

    # Etched official Orbyt logo on brushed-aluminum shell
    logo_mask = load_orbyt_logo_square_alpha(pad_ratio=0.06).resize((60, 60), Image.Resampling.LANCZOS)
    etch = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    etch_tint = Image.new("RGBA", (60, 60), (96, 104, 118, 190))
    etch.paste(etch_tint, (HI // 2 - 30, 52), logo_mask)
    body = Image.alpha_composite(body, etch)
    bd = ImageDraw.Draw(body)

    # Front bezel slot + glowing cyan/mint status LED
    bd.rounded_rectangle([38, HI - 44, 114, HI - 37], radius=3, fill=(24, 27, 33, 255))
    bd.rounded_rectangle([132, HI - 44, 152, HI - 37], radius=3, fill=(64, 232, 178, 255))

    return Image.alpha_composite(img, body)


def gen_folder() -> Image.Image:
    """Authentic macOS Sequoia sky-blue folder icon."""
    img = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))

    # Ground shadow
    sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(sh).rounded_rectangle([16, 54, HI - 16, HI - 22], radius=20, fill=(0, 0, 0, 105))
    sh = sh.filter(ImageFilter.GaussianBlur(radius=6))
    img = Image.alpha_composite(img, sh)

    # Back folder plate + rounded top-left tab
    back_grad = vgradient(HI, (68, 166, 252), (38, 128, 232))
    back_mask = Image.new("L", (HI, HI), 0)
    bm = ImageDraw.Draw(back_mask)
    bm.rounded_rectangle([16, 26, 86, 68], radius=14, fill=255)
    bm.polygon([(74, 27), (98, 46), (74, 46)], fill=255)
    bm.rounded_rectangle([16, 42, HI - 16, HI - 28], radius=18, fill=255)
    img.paste(back_grad, (0, 0), back_mask)

    # Subtle paper sheet peeking inside fold
    paper = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(paper).rounded_rectangle([24, 48, HI - 24, 72], radius=8, fill=(240, 247, 255, 225))
    img = Image.alpha_composite(img, paper)

    # Soft crease shadow before front flap
    crease = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(crease).rectangle([18, 52, HI - 18, 66], fill=(10, 48, 110, 75))
    crease = crease.filter(ImageFilter.GaussianBlur(radius=3))
    img = Image.alpha_composite(img, crease)

    # Front folder flap with top specular highlight
    front_grad = vgradient(HI, (128, 210, 255), (42, 136, 245))
    front_mask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(front_mask).rounded_rectangle([16, 56, HI - 16, HI - 24], radius=18, fill=255)
    img.paste(front_grad, (0, 0), front_mask)

    lip = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(lip).rounded_rectangle(
        [16, 56, HI - 16, HI - 24], radius=18, outline=(255, 255, 255, 95), width=3
    )
    img = Image.alpha_composite(img, lip)
    return img


def gen_doc(is_code: bool) -> Image.Image:
    """Crisp macOS folded-corner document icon (plain text or `</>` code)."""
    img = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))

    # Page polygon with dog-ear cut top-right
    left, top, right, bot = 34, 16, HI - 34, HI - 16
    fold = 36
    poly = [
        (left + 12, top),
        (right - fold, top),
        (right, top + fold),
        (right, bot - 12),
        (right - 12, bot),
        (left + 12, bot),
        (left, bot - 12),
        (left, top + 12),
    ]

    page_mask = Image.new("L", (HI, HI), 0)
    pd = ImageDraw.Draw(page_mask)
    pd.polygon(poly, fill=255)
    pd.pieslice([left, top, left + 24, top + 24], 180, 270, fill=255)
    pd.pieslice([left, bot - 24, left + 24, bot], 90, 180, fill=255)
    pd.pieslice([right - 24, bot - 24, right, bot], 0, 90, fill=255)

    # Drop shadow
    sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    sh.paste((0, 0, 0, 96), (0, 4), page_mask)
    sh = sh.filter(ImageFilter.GaussianBlur(radius=5))
    img = Image.alpha_composite(img, sh)

    page = vgradient(HI, (255, 255, 255), (228, 233, 242))
    img.paste(page, (0, 0), page_mask)

    draw = ImageDraw.Draw(img)
    # Subtle outer outline
    draw.line(poly + [poly[0]], fill=(182, 190, 206, 255), width=3)

    # Folded corner shadow & triangle
    f_shadow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(f_shadow).polygon(
        [(right - fold, top), (right, top + fold), (right - fold, top + fold + 6)],
        fill=(0, 0, 0, 55),
    )
    f_shadow = f_shadow.filter(ImageFilter.GaussianBlur(radius=3))
    img = Image.alpha_composite(img, f_shadow)

    draw = ImageDraw.Draw(img)
    draw.polygon(
        [(right - fold, top), (right, top + fold), (right - fold, top + fold)],
        fill=(216, 222, 232, 255),
        outline=(182, 190, 206, 255),
        width=2,
    )

    if is_code:
        # Accent tag & crisp `</>` glyph
        draw.rounded_rectangle([left + 16, top + 24, left + 64, top + 32], radius=4, fill=(68, 134, 248, 230))
        f_code = load_font(44, bold=True)
        draw.text((HI // 2, HI // 2 + 12), "</>", font=f_code, fill=(52, 114, 235, 255), anchor="mm")
    else:
        # Clean title rule + text lines
        draw.rounded_rectangle([left + 16, top + 28, left + 74, top + 36], radius=4, fill=(78, 148, 248, 220))
        for i, y in enumerate((76, 98, 120, 142)):
            end_x = right - 18 if i < 3 else right - 44
            draw.rounded_rectangle([left + 16, y, end_x, y + 7], radius=3, fill=(184, 192, 206, 255))

    return img


def gen_launchpad(sq_mask: Image.Image) -> Image.Image:
    """Frosted metallic silver squircle with a 3x3 vibrant miniature app-grid."""
    img = vgradient(HI, (242, 245, 250), (194, 202, 218))
    draw = ImageDraw.Draw(img)
    palette = [
        (255, 86, 82, 255), (255, 149, 46, 255), (250, 204, 42, 255),
        (52, 206, 118, 255), (36, 194, 214, 255), (46, 134, 255, 255),
        (98, 92, 246, 255), (176, 84, 244, 255), (242, 84, 168, 255),
    ]
    cell = 28
    gap = 10
    total = cell * 3 + gap * 2
    x0 = (HI - total) // 2
    y0 = (HI - total) // 2
    for row in range(3):
        for col in range(3):
            cx = x0 + col * (cell + gap)
            cy = y0 + row * (cell + gap)
            c = palette[row * 3 + col]
            draw.rounded_rectangle([cx, cy + 2, cx + cell, cy + cell + 2], radius=8, fill=(0, 0, 0, 32))
            draw.rounded_rectangle([cx, cy, cx + cell, cy + cell], radius=8, fill=c)
    return finish_squircle(img, sq_mask, rim_alpha=85)


def gen_calendar(sq_mask: Image.Image) -> Image.Image:
    """macOS Calendar icon: white squircle with crimson header band. The system draws today's
    month and day over it (see save_calendar_text)."""
    img = vgradient(HI, (254, 255, 255), (234, 238, 246))
    draw = ImageDraw.Draw(img)
    header_h = 64
    for y in range(header_h):
        c = lerp_color((248, 82, 74), (212, 42, 38), y / max(1, header_h - 1))
        draw.line([(0, y), (HI, y)], fill=(*c, 255))
    draw.rectangle([0, header_h, HI, header_h + 2], fill=(0, 0, 0, 24))
    return finish_squircle(img, sq_mask, rim_alpha=75)


CALENDAR_MONTHS = [
    "ENE FEB MAR ABR MAY JUN JUL AGO SEP OCT NOV DIC".split(),
    "JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split(),
    "GEN FEB MAR ABR MAI JUN JUL AGO SET OCT NOV DES".split(),
]


def save_calendar_text() -> None:
    """Alpha masks for the Calendar icon: 31 days, then 12 months in Spanish, English and
    Catalan. Each is a full-width strip: rows 3/8..15/16 of the icon (day), 1/16..3/8 (month)."""
    f_mon = load_font(26, bold=True)
    f_day = load_font(82, bold=True)
    for sz in (64, 48, 24):
        out = bytearray()
        for text, y, font, top, bottom in [
            (str(d), 124, f_day, sz * 3 // 8, sz * 15 // 16) for d in range(1, 32)
        ] + [(m, 36, f_mon, sz // 16, sz * 3 // 8) for lang in CALENDAR_MONTHS for m in lang]:
            hi = Image.new("L", (HI, HI), 0)
            ImageDraw.Draw(hi).text((HI // 2, y), text, font=font, fill=255, anchor="mm")
            out += hi.resize((sz, sz), Image.Resampling.LANCZOS).crop((0, top, sz, bottom)).tobytes()
        (ASSETS_DIR / f"calendar_text_{sz}.alpha").write_bytes(bytes(out))


def gen_clock(sq_mask: Image.Image) -> Image.Image:
    """macOS Clock icon: obsidian squircle with white circular dial and orange second hand."""
    img = vgradient(HI, (48, 52, 64), (22, 24, 32))
    draw = ImageDraw.Draw(img)
    cx = cy = HI // 2
    r = 68
    draw.ellipse([cx - r, cy - r, cx + r, cy + r], fill=(250, 252, 255, 255))
    for i in range(12):
        ang = math.radians(i * 30 - 90)
        r_in = 54 if i % 3 == 0 else 58
        x1 = cx + math.cos(ang) * r_in
        y1 = cy + math.sin(ang) * r_in
        x2 = cx + math.cos(ang) * 63
        y2 = cy + math.sin(ang) * 63
        draw.line([(x1, y1), (x2, y2)], fill=(90, 96, 112, 255), width=4 if i % 3 == 0 else 2)
    # 10:10 hour and minute hands + second hand
    ang_h = math.radians(-145)
    ang_m = math.radians(-30)
    ang_s = math.radians(90)
    draw.line([(cx, cy), (cx + math.cos(ang_h) * 38, cy + math.sin(ang_h) * 38)], fill=(28, 30, 38, 255), width=7)
    draw.line([(cx, cy), (cx + math.cos(ang_m) * 52, cy + math.sin(ang_m) * 52)], fill=(28, 30, 38, 255), width=5)
    draw.line([(cx - math.cos(ang_s) * 14, cy - math.sin(ang_s) * 14), (cx + math.cos(ang_s) * 58, cy + math.sin(ang_s) * 58)], fill=(255, 138, 28, 255), width=3)
    draw.ellipse([cx - 5, cy - 5, cx + 5, cy + 5], fill=(255, 138, 28, 255))
    return finish_squircle(img, sq_mask, rim_alpha=70)


def gen_tasks(sq_mask: Image.Image) -> Image.Image:
    """macOS Reminders-style checklist icon with colorful bullets and rounded task bars."""
    img = vgradient(HI, (254, 255, 255), (235, 239, 248))
    draw = ImageDraw.Draw(img)
    dots = [(46, 134, 255, 255), (242, 74, 68, 255), (245, 162, 34, 255)]
    ys = [52, 96, 140]
    for idx, y in enumerate(ys):
        c = dots[idx]
        draw.ellipse([36 - 12, y - 12, 36 + 12, y + 12], outline=c, width=4)
        draw.ellipse([36 - 6, y - 6, 36 + 6, y + 6], fill=c)
        bar_end = HI - 28 if idx != 1 else HI - 44
        draw.rounded_rectangle([62, y - 6, bar_end, y + 6], radius=6, fill=(142, 150, 166, 255))
        if idx < 2:
            draw.line([(62, y + 22), (HI - 26, y + 22)], fill=(212, 218, 230, 255), width=2)
    return finish_squircle(img, sq_mask, rim_alpha=75)


def gen_converter(sq_mask: Image.Image) -> Image.Image:
    """Emerald-teal unit conversion icon with crisp opposing arrows."""
    img = vgradient(HI, (34, 202, 154), (14, 142, 122))
    draw = ImageDraw.Draw(img)
    # Top right-pointing arrow
    draw.rounded_rectangle([40, 62, 126, 78], radius=7, fill=(255, 255, 255, 245))
    draw.polygon([(120, 44), (158, 70), (120, 96)], fill=(255, 255, 255, 245))
    # Bottom left-pointing arrow
    draw.rounded_rectangle([66, 114, 152, 130], radius=7, fill=(224, 255, 246, 235))
    draw.polygon([(72, 96), (34, 122), (72, 148)], fill=(224, 255, 246, 235))
    return finish_squircle(img, sq_mask, rim_alpha=75)


def _sample_qbezier(p0: tuple[float, float], p1: tuple[float, float], p2: tuple[float, float], n: int = 16) -> list[tuple[float, float]]:
    pts = []
    for i in range(n + 1):
        t = i / n
        u = 1.0 - t
        x = u * u * p0[0] + 2 * u * t * p1[0] + t * t * p2[0]
        y = u * u * p0[1] + 2 * u * t * p1[1] + t * t * p2[1]
        pts.append((x, y))
    return pts


def gen_dolphin(sq_mask: Image.Image) -> Image.Image:
    """Ocean-cyan to cobalt squircle with leaping dolphin silhouette and download wave badge."""
    img = vgradient(HI, (22, 206, 246), (14, 96, 220))

    # Subtle radial cyan glow and bottom wave using proper alpha compositing
    overlay = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    od = ImageDraw.Draw(overlay)
    od.ellipse([26, 24, HI - 26, HI - 34], fill=(165, 246, 255, 42))
    od.chord([-24, 132, HI + 40, 228], start=180, end=360, fill=(255, 255, 255, 42))
    img = Image.alpha_composite(img, overlay)
    draw = ImageDraw.Draw(img, "RGBA")

    # Smooth leaping dolphin silhouette (tail left-bottom -> arched back -> snout right)
    dolphin_pts: list[tuple[float, float]] = []
    # Back arch from tail stem to dorsal fin base
    dolphin_pts.extend(_sample_qbezier((48, 118), (58, 72), (82, 54), 14))
    # Dorsal fin
    dolphin_pts.extend(_sample_qbezier((82, 54), (72, 34), (66, 28), 8))
    dolphin_pts.extend(_sample_qbezier((66, 28), (88, 36), (102, 48), 8))
    # Forehead to snout tip
    dolphin_pts.extend(_sample_qbezier((102, 48), (130, 50), (146, 72), 10))
    dolphin_pts.extend([(158, 82), (142, 86)])
    # Belly curve back toward pectoral fin
    dolphin_pts.extend(_sample_qbezier((142, 86), (124, 78), (106, 86), 8))
    # Pectoral fin
    dolphin_pts.extend([(110, 108), (94, 94)])
    # Inner arch back to tail stem
    dolphin_pts.extend(_sample_qbezier((94, 94), (72, 98), (58, 126), 12))
    # Tail flukes
    dolphin_pts.extend([(50, 146), (42, 128), (24, 120), (48, 118)])
    draw.polygon(dolphin_pts, fill=(255, 255, 255, 250))

    # Eye glint
    draw.ellipse([131, 68, 137, 74], fill=(16, 120, 224, 255))

    # Clean download arrow tray at bottom-right
    bx, by, br = 140, 142, 26
    draw.ellipse([bx - br, by - br, bx + br, by + br], fill=(10, 68, 168, 230), outline=(255, 255, 255, 210), width=3)
    draw.rounded_rectangle([bx - 4, by - 14, bx + 4, by + 2], radius=3, fill=(255, 255, 255, 255))
    draw.polygon([(bx - 13, by - 1), (bx + 13, by - 1), (bx, by + 13)], fill=(255, 255, 255, 255))

    return finish_squircle(img, sq_mask, rim_alpha=75)


def gen_dolphin_store(sq_mask: Image.Image) -> Image.Image:
    """Vibrant ocean squircle with a sculpted leaping dolphin and shopping bag store badge."""
    # 3-stop ocean vertical gradient: turquoise-cyan -> royal ocean blue -> deep sapphire-indigo
    img = Image.new("RGBA", (HI, HI))
    px = img.load()
    top = (18, 212, 255)
    mid = (20, 108, 242)
    bot = (18, 46, 178)
    for y in range(HI):
        t = y / max(1, HI - 1)
        if t < 0.5:
            r, g, b = lerp_color(top, mid, t * 2.0)
        else:
            r, g, b = lerp_color(mid, bot, (t - 0.5) * 2.0)
        for x in range(HI):
            px[x, y] = (r, g, b, 255)

    # Soft blurred upper-left aqua aurora glow
    aurora = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ad = ImageDraw.Draw(aurora)
    ad.ellipse([-12, -16, 132, 124], fill=(165, 252, 255, 110))
    aurora = aurora.filter(ImageFilter.GaussianBlur(radius=14))
    img = Image.alpha_composite(img, aurora)

    # Delicate translucent glass circle ring + layered ocean waves along the bottom
    bg_fx = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    bd = ImageDraw.Draw(bg_fx)
    bd.ellipse([32, 28, 158, 154], outline=(255, 255, 255, 58), width=3)
    bd.chord([-34, 124, HI + 32, 232], start=180, end=360, fill=(255, 255, 255, 36))
    bd.chord([-18, 138, HI + 44, 242], start=180, end=360, fill=(130, 232, 255, 48))
    bd.arc([-34, 124, HI + 32, 232], start=192, end=348, fill=(255, 255, 255, 125), width=3)
    img = Image.alpha_composite(img, bg_fx)

    # Sculpted leaping dolphin polygon (tail flukes -> arched back -> dorsal fin -> snout -> belly)
    dolphin_pts: list[tuple[float, float]] = []
    # Back arch from tail base up to dorsal fin base
    dolphin_pts.extend(_sample_qbezier((44, 114), (54, 68), (82, 50), 16))
    # Swept-back dorsal fin
    dolphin_pts.extend(_sample_qbezier((82, 50), (74, 34), (66, 26), 10))
    dolphin_pts.extend(_sample_qbezier((66, 26), (90, 32), (104, 46), 10))
    # Rounded forehead/melon tapering to sleek right-upward rostrum/snout
    dolphin_pts.extend(_sample_qbezier((104, 46), (128, 44), (144, 58), 10))
    dolphin_pts.extend(_sample_qbezier((144, 58), (156, 62), (156, 68), 6))
    dolphin_pts.extend(_sample_qbezier((156, 68), (148, 74), (134, 74), 8))
    # Curved throat & belly down to pectoral fin
    dolphin_pts.extend(_sample_qbezier((134, 74), (118, 74), (104, 84), 10))
    # Swept pectoral fin
    dolphin_pts.extend(_sample_qbezier((104, 84), (112, 98), (106, 110), 8))
    dolphin_pts.extend(_sample_qbezier((106, 110), (96, 102), (90, 92), 8))
    # Inner arch back toward tail stem
    dolphin_pts.extend(_sample_qbezier((90, 92), (70, 96), (56, 122), 14))
    # Forked crescent tail flukes rising out of the bottom-left wave
    dolphin_pts.extend(_sample_qbezier((56, 122), (56, 136), (44, 146), 8))
    dolphin_pts.extend(_sample_qbezier((44, 146), (43, 132), (38, 126), 6))
    dolphin_pts.extend(_sample_qbezier((38, 126), (26, 126), (22, 114), 8))
    dolphin_pts.extend(_sample_qbezier((22, 114), (34, 114), (44, 114), 6))

    # Build crisp alpha mask of dolphin silhouette for soft drop shadow & vertical gradient fill
    d_mask = Image.new("L", (HI, HI), 0)
    md = ImageDraw.Draw(d_mask)
    md.polygon(dolphin_pts, fill=255)

    d_shadow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    d_shadow_alpha = d_mask.point(lambda v: int(v * 0.42))
    d_shadow.paste((0, 22, 84, 255), (3, 5), d_shadow_alpha)
    d_shadow = d_shadow.filter(ImageFilter.GaussianBlur(radius=4.0))
    img = Image.alpha_composite(img, d_shadow)

    # Dolphin gradient fill: pure white top -> ice-cyan bottom
    d_fill = vgradient(HI, (255, 255, 255), (214, 244, 255))
    d_fill.putalpha(d_mask)
    img = Image.alpha_composite(img, d_fill)

    draw = ImageDraw.Draw(img, "RGBA")
    # Dark-sapphire eye + tiny white specular dot
    draw.ellipse([126, 59, 134, 67], fill=(14, 46, 146, 255))
    draw.ellipse([128, 61, 130, 63], fill=(255, 255, 255, 235))

    # 3 small water-splash droplets arcing behind/above the leap
    for sx, sy, sr in [(48, 56, 4.5), (56, 40, 3.2), (118, 32, 3.5)]:
        draw.ellipse([sx - sr, sy - sr, sx + sr, sy + sr], fill=(216, 250, 255, 225))

    # Sleek frosted deep-sapphire circular Store badge with shopping bag at bottom-right
    bx, by, br = 140, 142, 26
    draw.ellipse(
        [bx - br, by - br + 2, bx + br, by + br + 2],
        fill=(0, 12, 54, 95),
    )
    draw.ellipse(
        [bx - br, by - br, bx + br, by + br],
        fill=(12, 48, 148, 240),
        outline=(255, 255, 255, 225),
        width=3,
    )
    # Shopping bag handle (curved arch) + rounded bag body
    draw.arc(
        [bx - 6, by - 14, bx + 6, by - 1],
        start=180,
        end=360,
        fill=(255, 255, 255, 255),
        width=3,
    )
    draw.rounded_rectangle(
        [bx - 12, by - 6, bx + 12, by + 13],
        radius=4,
        fill=(255, 255, 255, 255),
    )
    draw.ellipse([bx - 7, by - 3, bx - 4, by], fill=(12, 48, 148, 220))
    draw.ellipse([bx + 4, by - 3, bx + 7, by], fill=(12, 48, 148, 220))

    return finish_squircle(img, sq_mask, rim_alpha=85)


def load_orbyt_logo_square_alpha(pad_ratio: float = 0.04) -> Image.Image:
    """Load official Orbyt logo alpha mask, tightly cropped and centered into a square."""
    logo_path = TOOLS_ASSETS_DIR / "orbyt-blanco.png"
    src = Image.open(logo_path).convert("RGBA")
    alpha = src.getchannel("A")
    bbox = alpha.getbbox()
    if bbox:
        alpha = alpha.crop(bbox)
    w, h = alpha.size
    side = int(round(max(w, h) * (1.0 + pad_ratio * 2.0)))
    sq = Image.new("L", (side, side), 0)
    sq.paste(alpha, ((side - w) // 2, (side - h) // 2))
    return sq


def save_orbyt_logo_masks() -> list[tuple[int, Image.Image]]:
    """Export official Orbyt logo alpha masks (144, 72, 22) cleanly via Lanczos."""
    sq_alpha = load_orbyt_logo_square_alpha(pad_ratio=0.04)
    out = []
    for sz in (144, 72, 22):
        mask = sq_alpha.resize((sz, sz), Image.Resampling.LANCZOS)
        (ASSETS_DIR / f"orbyt_logo_{sz}.alpha").write_bytes(mask.tobytes())
        out.append((sz, mask))
    return out


def gen_audiox(sq_mask: Image.Image) -> Image.Image:
    """Audiox: coral-to-magenta squircle, soft sound rings and a crisp white beamed note."""
    img = vgradient(HI, (255, 92, 108), (196, 24, 110))
    # Diagonal light sweep for depth
    sweep = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    spx = sweep.load()
    for y in range(HI):
        for x in range(HI):
            t = max(0.0, 1.0 - (x + y) / (HI * 1.1))
            spx[x, y] = (255, 255, 255, int(46 * t))
    img = Image.alpha_composite(img, sweep)

    # Concentric sound rings behind the note
    rings = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    rd = ImageDraw.Draw(rings)
    cx, cy = HI // 2 + 2, HI // 2 + 6
    for r, a in ((78, 34), (60, 46), (42, 60)):
        rd.ellipse([cx - r, cy - r, cx + r, cy + r], outline=(255, 255, 255, a), width=4)
    img = Image.alpha_composite(img, rings)

    # Beamed eighth notes (white), with a soft shadow
    note = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    nd = ImageDraw.Draw(note)
    white = (255, 255, 255, 255)
    lx, ly = 70, 128   # left note head centre
    rx, ry = 130, 116  # right note head centre
    hr = 17
    stem_w = 9
    top_l, top_r = 52, 40
    # heads (slightly tilted ellipses)
    for (hx, hy) in ((lx, ly), (rx, ry)):
        head = Image.new("RGBA", (80, 60), (0, 0, 0, 0))
        ImageDraw.Draw(head).ellipse([10, 12, 10 + hr * 2 + 6, 12 + hr * 2 - 4], fill=white)
        head = head.rotate(22, resample=Image.Resampling.BICUBIC, expand=False)
        note.alpha_composite(head, (hx - 30, hy - 30))
    # stems on the right side of each head
    nd.rectangle([lx + hr - 2, top_l + 6, lx + hr - 2 + stem_w, ly - 2], fill=white)
    nd.rectangle([rx + hr - 2, top_r + 6, rx + hr - 2 + stem_w, ry - 2], fill=white)
    # thick slanted beam
    nd.polygon([
        (lx + hr - 2, top_l), (rx + hr - 2 + stem_w, top_r - 2),
        (rx + hr - 2 + stem_w, top_r + 20), (lx + hr - 2, top_l + 22),
    ], fill=white)
    shadow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    shadow.paste((90, 0, 40, 255), (0, 4), note.split()[3].point(lambda v: int(v * 0.45)))
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=5))
    img = Image.alpha_composite(img, shadow)
    img = Image.alpha_composite(img, note)
    return finish_squircle(img, sq_mask, rim_alpha=90)


DEFAULT_ANDROID_RES = Path(r"C:\Users\erikr\AndroidStudioProjects\OrbytLauncher\app\src\main\res")


def gen_phone_mirror(sq_mask: Image.Image) -> Image.Image:
    """Phone Mirroring: matte obsidian-slate squircle with titanium phone & Orbyt screen."""
    img = vgradient(HI, (38, 44, 62), (18, 21, 30))

    # Subtle ambient top-right sapphire glow
    glow = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse([40, -10, HI + 10, 140], fill=(46, 134, 255, 42))
    glow = glow.filter(ImageFilter.GaussianBlur(radius=14))
    img = Image.alpha_composite(img, glow)

    pw, ph = 80, 136
    px = (HI - pw) // 2
    py = (HI - ph) // 2

    # Soft grounded shadow under chassis
    sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(sh).rounded_rectangle([px, py + 5, px + pw, py + ph + 5], radius=18, fill=(0, 0, 0, 150))
    sh = sh.filter(ImageFilter.GaussianBlur(radius=6))
    img = Image.alpha_composite(img, sh)

    # Dark titanium phone chassis
    draw = ImageDraw.Draw(img, "RGBA")
    draw.rounded_rectangle(
        [px, py, px + pw, py + ph],
        radius=18,
        fill=(20, 22, 29, 255),
        outline=(210, 220, 238, 170),
        width=3,
    )

    # Inner screen with miniature Obsidian Orbit wallpaper
    bz = 6
    sx0, sy0, sx1, sy1 = px + bz, py + bz, px + pw - bz, py + ph - bz
    sw, sh_in = sx1 - sx0, sy1 - sy0
    scr = Image.new("RGBA", (sw, sh_in), (0, 0, 0, 0))
    spx = scr.load()
    for y in range(sh_in):
        c = lerp_color((14, 24, 52), (38, 92, 198), y / max(1, sh_in - 1))
        for x in range(sw):
            spx[x, y] = (*c, 255)
    sd = ImageDraw.Draw(scr, "RGBA")
    sd.ellipse([-14, 24, sw + 18, sh_in - 10], outline=(130, 195, 255, 70), width=2)
    # Speaker / camera pill
    sd.rounded_rectangle([sw // 2 - 12, 6, sw // 2 + 12, 11], radius=3, fill=(10, 12, 18, 235))
    # Clean 2x3 mini app squircles
    tile = 13
    gap = 9
    gx0 = (sw - (tile * 2 + gap)) // 2
    gy0 = 32
    tile_cols = [
        (96, 175, 255, 235), (255, 214, 80, 235),
        (72, 212, 152, 235), (255, 112, 118, 235),
        (242, 246, 252, 235), (168, 146, 255, 235),
    ]
    for idx, col in enumerate(tile_cols):
        r, c_i = divmod(idx, 2)
        tx = gx0 + c_i * (tile + gap)
        ty = gy0 + r * (tile + gap)
        sd.rounded_rectangle([tx, ty, tx + tile, ty + tile], radius=4, fill=col)
    # Home bar
    sd.rounded_rectangle([sw // 2 - 14, sh_in - 9, sw // 2 + 14, sh_in - 6], radius=2, fill=(240, 245, 255, 215))

    scr_mask = Image.new("L", (sw, sh_in), 0)
    ImageDraw.Draw(scr_mask).rounded_rectangle([0, 0, sw - 1, sh_in - 1], radius=12, fill=255)
    img.paste(scr, (sx0, sy0), scr_mask)

    # Subtle live emerald link indicator on top-right edge of chassis
    bx, by, br = px + pw - 2, py + 12, 11
    draw.ellipse([bx - br - 3, by - br - 3, bx + br + 3, by + br + 3], fill=(26, 30, 42, 255))
    draw.ellipse([bx - br, by - br, bx + br, by + br], fill=(42, 194, 130, 255))

    return finish_squircle(img, sq_mask, rim_alpha=88)


def gen_photos(sq_mask: Image.Image) -> Image.Image:
    """Photos: bright pearl squircle with 8 translucent macOS-style rainbow petals."""
    img = vgradient(HI, (252, 253, 255), (232, 237, 245))
    overlay = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    od = ImageDraw.Draw(overlay, "RGBA")
    cx, cy = HI // 2, HI // 2
    dist = 40
    pr = 24
    petals = [
        (0, -dist, (255, 69, 58, 210)),
        (int(dist * 0.71), -int(dist * 0.71), (255, 149, 0, 210)),
        (dist, 0, (255, 204, 0, 210)),
        (int(dist * 0.71), int(dist * 0.71), (52, 199, 89, 210)),
        (0, dist, (48, 176, 199, 210)),
        (-int(dist * 0.71), int(dist * 0.71), (0, 122, 255, 210)),
        (-dist, 0, (88, 86, 214, 210)),
        (-int(dist * 0.71), -int(dist * 0.71), (175, 82, 222, 210)),
    ]
    for dx, dy, col in petals:
        od.ellipse([cx + dx - pr, cy + dy - pr, cx + dx + pr, cy + dy + pr], fill=col)
    img = Image.alpha_composite(img, overlay)
    draw = ImageDraw.Draw(img, "RGBA")
    draw.ellipse([cx - 13, cy - 13, cx + 13, cy + 13], fill=(255, 255, 255, 255))
    return finish_squircle(img, sq_mask, rim_alpha=60)


def gen_lookin(sq_mask: Image.Image) -> Image.Image:
    """LookIn: deep indigo squircle with layered glass lens."""
    img = vgradient(HI, (34, 32, 82), (82, 34, 168))
    draw = ImageDraw.Draw(img, "RGBA")
    cx, cy = HI // 2, HI // 2 + 4
    draw.ellipse([cx - 54, cy - 54, cx + 54, cy + 54], fill=(56, 189, 248, 255))
    draw.ellipse([cx - 46, cy - 46, cx + 46, cy + 46], fill=(17, 24, 39, 255))
    draw.ellipse([cx - 34, cy - 34, cx + 34, cy + 34], fill=(139, 92, 246, 255))
    draw.ellipse([cx - 19, cy - 19, cx + 19, cy + 19], fill=(15, 23, 42, 255))
    draw.ellipse([cx - 14, cy - 14, cx - 2, cy - 2], fill=(224, 242, 254, 235))
    draw.ellipse([128, 34, 152, 58], fill=(52, 211, 153, 255))
    return finish_squircle(img, sq_mask, rim_alpha=80)


def export_android_icons(res_dir: Path, icons: dict[str, Image.Image], logo_alpha_sq: Image.Image) -> None:
    """Export 192x192 PNGs of all OrbytOS icons and logos into OrbytLauncher res/drawable-nodpi."""
    out_dir = res_dir / "drawable-nodpi"
    out_dir.mkdir(parents=True, exist_ok=True)
    for stem, img in icons.items():
        img.resize((192, 192), Image.Resampling.LANCZOS).save(out_dir / f"ic_orbyt_{stem}.png", format="PNG")
    logo_144 = logo_alpha_sq.resize((144, 144), Image.Resampling.LANCZOS)
    w_logo = Image.new("RGBA", (144, 144), (242, 244, 248, 255))
    w_logo.putalpha(logo_144)
    w_logo.save(out_dir / "ic_orbyt_logo_white.png", format="PNG")
    b_logo = Image.new("RGBA", (144, 144), (22, 24, 30, 255))
    b_logo.putalpha(logo_144)
    b_logo.save(out_dir / "ic_orbyt_logo_black.png", format="PNG")
    print(f"Exported {len(icons) + 2} Android PNG icons -> {out_dir}")



def _shadow_of(layer: Image.Image, offset: int = 5, blur: float = 5.0, alpha: float = 0.45) -> Image.Image:
    sh = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    a = layer.split()[3].point(lambda v: int(v * alpha))
    sh.paste((0, 0, 0, 255), (0, offset), a)
    return sh.filter(ImageFilter.GaussianBlur(radius=blur))


def _glow(box, color, blur):
    g = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(g).ellipse(box, fill=color)
    return g.filter(ImageFilter.GaussianBlur(radius=blur))


def gen_messages(mask: Image.Image) -> Image.Image:
    """Messages: fresh green squircle with a glossy white speech bubble."""
    base = vgradient(HI, (104, 238, 122), (22, 172, 62))
    base = Image.alpha_composite(base, _glow([20, -30, HI - 20, 100], (255, 255, 255, 60), 18))

    bubble = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    bd = ImageDraw.Draw(bubble)
    bd.ellipse([30, 40, HI - 30, 142], fill=(255, 255, 255, 255))
    bd.polygon([(52, 118), (82, 132), (40, 158)], fill=(255, 255, 255, 255))
    base = Image.alpha_composite(base, _shadow_of(bubble, 6, 6, 0.35))
    shade = vgradient(HI, (255, 255, 255), (226, 240, 230))
    base.paste(shade, (0, 0), bubble.split()[3])
    return finish_squircle(base, mask, rim_alpha=95)


def gen_weather(mask: Image.Image) -> Image.Image:
    """Weather: bright sky squircle, glowing sun behind a soft white cloud."""
    base = vgradient(HI, (66, 160, 250), (24, 92, 210))
    base = Image.alpha_composite(base, _glow([30, 20, 120, 110], (255, 214, 90, 150), 16))

    sun = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    sd = ImageDraw.Draw(sun)
    cx, cy, r = 76, 66, 30
    for i in range(10):
        ang = i / 10 * math.pi * 2
        sd.line([(cx + math.cos(ang) * (r + 8), cy + math.sin(ang) * (r + 8)),
                 (cx + math.cos(ang) * (r + 18), cy + math.sin(ang) * (r + 18))], fill=(255, 220, 92, 235), width=6)
    sun_grad = vgradient(HI, (255, 236, 120), (255, 170, 40))
    smask = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(smask).ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
    sun.paste(sun_grad, (0, 0), smask)
    base = Image.alpha_composite(base, sun)

    cloud = Image.new("L", (HI, HI), 0)
    cd = ImageDraw.Draw(cloud)
    cd.ellipse([58, 86, 112, 140], fill=255)
    cd.ellipse([88, 66, 154, 132], fill=255)
    cd.ellipse([132, 96, 168, 132], fill=255)
    cd.rounded_rectangle([44, 108, 168, 148], radius=20, fill=255)
    cl = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    cl.paste((255, 255, 255, 255), (0, 0), cloud)
    base = Image.alpha_composite(base, _shadow_of(cl, 6, 6, 0.30))
    base.paste(vgradient(HI, (255, 255, 255), (214, 228, 246)), (0, 0), cloud)
    return finish_squircle(base, mask, rim_alpha=100)


def gen_camera(mask: Image.Image) -> Image.Image:
    """Camera: graphite squircle with a silver camera body and a deep glass lens."""
    base = vgradient(HI, (78, 84, 96), (26, 28, 34))
    base = Image.alpha_composite(base, _glow([10, -40, HI - 10, 80], (255, 255, 255, 40), 16))

    body = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    bm = Image.new("L", (HI, HI), 0)
    bmd = ImageDraw.Draw(bm)
    bmd.rounded_rectangle([30, 62, HI - 30, 150], radius=18, fill=255)
    bmd.rounded_rectangle([66, 48, 112, 70], radius=8, fill=255)
    body.paste(vgradient(HI, (244, 246, 250), (176, 182, 194)), (0, 0), bm)
    base = Image.alpha_composite(base, _shadow_of(body, 6, 6, 0.5))
    base = Image.alpha_composite(base, body)

    d = ImageDraw.Draw(base)
    d.rectangle([30, 84, HI - 30, 90], fill=(40, 44, 54, 255))
    cx, cy = HI // 2, 106
    d.ellipse([cx - 38, cy - 38, cx + 38, cy + 38], fill=(36, 40, 50, 255))
    d.ellipse([cx - 32, cy - 32, cx + 32, cy + 32], fill=(150, 158, 172, 255))
    lens = vgradient(HI, (58, 92, 190), (12, 16, 40))
    lm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(lm).ellipse([cx - 26, cy - 26, cx + 26, cy + 26], fill=255)
    base.paste(lens, (0, 0), lm)
    d = ImageDraw.Draw(base)
    d.ellipse([cx - 12, cy - 12, cx + 12, cy + 12], fill=(8, 10, 22, 255))
    d.ellipse([cx - 18, cy - 20, cx - 4, cy - 8], fill=(200, 220, 255, 170))
    d.ellipse([cx + 6, cy + 8, cx + 12, cy + 14], fill=(150, 120, 255, 140))
    d.ellipse([HI - 54, 70, HI - 42, 80], fill=(255, 214, 110, 255))
    return finish_squircle(base, mask, rim_alpha=90)


def gen_backup(mask: Image.Image) -> Image.Image:
    """Backup: teal squircle with a clock wrapped by a counter-clockwise arrow."""
    base = vgradient(HI, (56, 214, 192), (12, 104, 136))
    base = Image.alpha_composite(base, _glow([30, 30, HI - 30, HI - 30], (180, 255, 240, 70), 16))
    cx, cy = HI // 2, HI // 2 + 2

    ring = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    rd = ImageDraw.Draw(ring)
    R = 56
    rd.arc([cx - R, cy - R, cx + R, cy + R], start=-210, end=110, fill=(255, 255, 255, 255), width=13)
    # Arrow head at the arc's start (about 150 degrees), pointing counter-clockwise.
    ang = math.radians(150)
    ax, ay = cx + math.cos(ang) * R, cy + math.sin(ang) * R
    rd.polygon([(ax - 22, ay - 6), (ax + 14, ay - 10), (ax - 2, ay + 22)], fill=(255, 255, 255, 255))
    face = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(face).ellipse([cx - 36, cy - 36, cx + 36, cy + 36], fill=255)
    ring.paste(vgradient(HI, (255, 255, 255), (222, 244, 242)), (0, 0), face)
    rd = ImageDraw.Draw(ring)
    hand = (14, 104, 132, 255)
    rd.line([(cx, cy), (cx, cy - 26)], fill=hand, width=8)
    rd.line([(cx, cy), (cx + 18, cy + 10)], fill=hand, width=8)
    rd.ellipse([cx - 7, cy - 7, cx + 7, cy + 7], fill=hand)
    base = Image.alpha_composite(base, _shadow_of(ring, 5, 5, 0.35))
    base = Image.alpha_composite(base, ring)
    return finish_squircle(base, mask, rim_alpha=95)


def gen_orbytdrop(mask: Image.Image) -> Image.Image:
    """OrbytDrop: deep blue squircle with luminous concentric waves around a bright core."""
    base = vgradient(HI, (70, 186, 255), (14, 70, 200))
    cx, cy = HI // 2, HI // 2 + 4
    base = Image.alpha_composite(base, _glow([cx - 50, cy - 50, cx + 50, cy + 50], (150, 220, 255, 120), 18))
    waves = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    wd = ImageDraw.Draw(waves)
    for r, a in ((26, 255), (46, 205), (66, 140)):
        wd.ellipse([cx - r, cy - r, cx + r, cy + r], outline=(255, 255, 255, a), width=9)
    wd.ellipse([cx - 13, cy - 13, cx + 13, cy + 13], fill=(255, 255, 255, 255))
    base = Image.alpha_composite(base, _shadow_of(waves, 4, 5, 0.35))
    base = Image.alpha_composite(base, waves)
    return finish_squircle(base, mask, rim_alpha=100)


def gen_pdfer(mask: Image.Image) -> Image.Image:
    """PDFer: crimson squircle with a white page, folded corner and a PDF band."""
    base = vgradient(HI, (246, 92, 76), (170, 20, 34))
    base = Image.alpha_composite(base, _glow([20, -30, HI - 20, 90], (255, 220, 200, 60), 16))

    page = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    pm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(pm).polygon([(52, 30), (118, 30), (144, 56), (144, 162), (52, 162)], fill=255)
    pm = pm.filter(ImageFilter.GaussianBlur(0.6))
    page.paste(vgradient(HI, (255, 255, 255), (232, 234, 240)), (0, 0), pm)
    base = Image.alpha_composite(base, _shadow_of(page, 6, 6, 0.45))
    base = Image.alpha_composite(base, page)
    d = ImageDraw.Draw(base)
    d.polygon([(118, 30), (118, 56), (144, 56)], fill=(204, 208, 218, 255))
    for i in range(3):
        d.rounded_rectangle([66, 68 + i * 16, 130 - (i == 2) * 22, 74 + i * 16], radius=3, fill=(196, 200, 210, 255))
    band = Image.new("RGBA", (HI, HI), (0, 0, 0, 0))
    ImageDraw.Draw(band).rounded_rectangle([38, 114, 154, 148], radius=9, fill=(226, 36, 40, 255))
    base = Image.alpha_composite(base, _shadow_of(band, 3, 3, 0.4))
    base = Image.alpha_composite(base, band)
    d = ImageDraw.Draw(base)
    d.text((HI // 2 - 2, 131), "PDF", font=load_font(30, bold=True), fill=(255, 255, 255, 255), anchor="mm")
    return finish_squircle(base, mask, rim_alpha=95)



def _layer():
    return Image.new("RGBA", (HI, HI), (0, 0, 0, 0))


def _paste_grad(dst: Image.Image, mask_l: Image.Image, top, bot) -> Image.Image:
    dst.paste(vgradient(HI, top, bot), (0, 0), mask_l)
    return dst


def gen_craft(mask: Image.Image) -> Image.Image:
    """Craft Studio: blueprint-blue squircle with grid and a glowing </> emblem."""
    base = vgradient(HI, (46, 116, 246), (12, 60, 170))
    grid = _layer()
    gd = ImageDraw.Draw(grid)
    for g in range(16, HI, 22):
        gd.line([(g, 0), (g, HI)], fill=(255, 255, 255, 26), width=2)
        gd.line([(0, g), (HI, g)], fill=(255, 255, 255, 26), width=2)
    base = Image.alpha_composite(base, grid)
    base = Image.alpha_composite(base, _glow([40, 40, HI - 40, HI - 40], (120, 210, 255, 110), 18))
    em = _layer()
    ed = ImageDraw.Draw(em)
    cx, cy = HI // 2, HI // 2
    w = 14
    for pts in ([(cx - 30, cy - 30), (cx - 60, cy), (cx - 30, cy + 30)], [(cx + 30, cy - 30), (cx + 60, cy), (cx + 30, cy + 30)]):
        ed.line(pts, fill=(255, 255, 255, 255), width=w, joint="curve")
        for p in (pts[0], pts[2]):
            ed.ellipse([p[0] - w / 2, p[1] - w / 2, p[0] + w / 2, p[1] + w / 2], fill=(255, 255, 255, 255))
    ed.line([(cx + 12, cy - 40), (cx - 12, cy + 40)], fill=(170, 228, 255, 255), width=w)
    base = Image.alpha_composite(base, _shadow_of(em, 5, 5, 0.4))
    base = Image.alpha_composite(base, em)
    return finish_squircle(base, mask, rim_alpha=100)


def gen_postits(mask: Image.Image) -> Image.Image:
    """Post-its: slate squircle with three stacked sticky notes (blue, pink, yellow)."""
    base = vgradient(HI, (62, 70, 90), (26, 30, 42))

    def note(box, top, bot, band, tilt):
        n = _layer()
        m = Image.new("L", (HI, HI), 0)
        ImageDraw.Draw(m).rounded_rectangle(box, radius=10, fill=255)
        n.paste(vgradient(HI, top, bot), (0, 0), m)
        ImageDraw.Draw(n).rounded_rectangle([box[0], box[1], box[2], box[1] + 18], radius=10, fill=band)
        ImageDraw.Draw(n).rectangle([box[0], box[1] + 10, box[2], box[1] + 18], fill=band)
        return n.rotate(tilt, center=((box[0] + box[2]) / 2, (box[1] + box[3]) / 2), resample=Image.Resampling.BICUBIC)

    for box, top, bot, band, tilt in (
        ([28, 30, 120, 118], (160, 222, 255), (110, 196, 248), (60, 176, 240, 255), 8),
        ([66, 40, 158, 128], (252, 190, 224), (244, 150, 200), (236, 100, 170, 255), -6),
    ):
        n = note(box, top, bot, band, tilt)
        base = Image.alpha_composite(base, _shadow_of(n, 5, 5, 0.45))
        base = Image.alpha_composite(base, n)
    front = _layer()
    fm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(fm).polygon([(40, 70), (150, 70), (150, 140), (130, 162), (40, 162)], fill=255)
    front.paste(vgradient(HI, (255, 246, 160), (252, 222, 90)), (0, 0), fm)
    fd = ImageDraw.Draw(front)
    fd.rectangle([40, 70, 150, 88], fill=(250, 200, 30, 255))
    fd.polygon([(150, 140), (130, 140), (130, 162)], fill=(226, 172, 10, 255))
    fd.rounded_rectangle([56, 108, 132, 113], radius=2, fill=(140, 90, 20, 150))
    fd.rounded_rectangle([56, 126, 110, 131], radius=2, fill=(140, 90, 20, 120))
    base = Image.alpha_composite(base, _shadow_of(front, 6, 6, 0.5))
    base = Image.alpha_composite(base, front)
    return finish_squircle(base, mask, rim_alpha=85)


def gen_oreo(mask: Image.Image) -> Image.Image:
    """Oreo (virtual machines): violet squircle with screens nested inside a monitor."""
    base = vgradient(HI, (104, 92, 246), (140, 44, 222))
    base = Image.alpha_composite(base, _glow([30, 20, HI - 30, 120], (255, 255, 255, 50), 16))
    mon = _layer()
    md = ImageDraw.Draw(mon)
    md.rounded_rectangle([86, 128, 106, 150], radius=3, fill=(230, 232, 245, 255))
    md.rounded_rectangle([66, 146, 126, 156], radius=5, fill=(230, 232, 245, 255))
    md.rounded_rectangle([30, 40, HI - 30, 134], radius=14, fill=(238, 240, 250, 255))
    md.rounded_rectangle([38, 48, HI - 38, 126], radius=10, fill=(28, 20, 70, 255))
    md.rounded_rectangle([54, 60, HI - 54, 114], radius=8, fill=(78, 62, 190, 255), outline=(220, 214, 255, 255), width=3)
    md.rounded_rectangle([72, 72, HI - 72, 102], radius=6, fill=(255, 255, 255, 255))
    base = Image.alpha_composite(base, _shadow_of(mon, 6, 6, 0.45))
    base = Image.alpha_composite(base, mon)
    return finish_squircle(base, mask, rim_alpha=95)


def gen_paint(mask: Image.Image) -> Image.Image:
    """Paint Studio: midnight-violet squircle, colour orbs and a diagonal brush."""
    base = vgradient(HI, (52, 40, 116), (18, 16, 46))
    orbs = _layer()
    od = ImageDraw.Draw(orbs)
    cx, cy, r = 78, 98, 30
    for dx, dy, col in ((-18, -18, (244, 63, 94, 215)), (16, -20, (245, 158, 11, 210)), (-20, 16, (6, 182, 212, 215)), (16, 16, (16, 185, 129, 210))):
        od.ellipse([cx + dx - r, cy + dy - r, cx + dx + r, cy + dy + r], fill=col)
    od.ellipse([cx - 14, cy - 14, cx + 14, cy + 14], fill=(255, 255, 255, 230))
    base = Image.alpha_composite(base, _glow([30, 50, 130, 150], (255, 140, 200, 70), 16))
    base = Image.alpha_composite(base, orbs)
    br = _layer()
    bd = ImageDraw.Draw(br)
    bd.line([(160, 30), (110, 82)], fill=(150, 66, 18, 255), width=18)
    bd.line([(160, 30), (110, 82)], fill=(222, 128, 22, 255), width=11)
    bd.line([(110, 82), (96, 96)], fill=(214, 222, 234, 255), width=20)
    bd.polygon([(88, 92), (102, 106), (70, 140), (60, 130)], fill=(70, 196, 250, 255))
    bd.polygon([(70, 140), (60, 130), (52, 146)], fill=(244, 70, 140, 255))
    base = Image.alpha_composite(base, _shadow_of(br, 5, 4, 0.5))
    base = Image.alpha_composite(base, br)
    return finish_squircle(base, mask, rim_alpha=90)


def gen_vault(mask: Image.Image) -> Image.Image:
    """PassVault: navy squircle with a steel safe dial and a golden keyhole."""
    base = vgradient(HI, (40, 76, 168), (12, 20, 44))
    base = Image.alpha_composite(base, _glow([40, 40, HI - 40, HI - 40], (120, 170, 255, 80), 18))
    cx, cy = HI // 2, HI // 2 + 2
    dial = _layer()
    dm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(dm).ellipse([cx - 60, cy - 60, cx + 60, cy + 60], fill=255)
    dial.paste(vgradient(HI, (236, 242, 250), (140, 152, 172)), (0, 0), dm)
    dd = ImageDraw.Draw(dial)
    for i in range(24):
        a = i / 24 * math.pi * 2
        r0 = 50 if i % 2 else 46
        dd.line([(cx + math.cos(a) * r0, cy + math.sin(a) * r0), (cx + math.cos(a) * 56, cy + math.sin(a) * 56)], fill=(90, 100, 120, 255), width=3)
    dd.ellipse([cx - 42, cy - 42, cx + 42, cy + 42], fill=(28, 38, 60, 255))
    gold = Image.new("L", (HI, HI), 0)
    gdr = ImageDraw.Draw(gold)
    gdr.ellipse([cx - 13, cy - 22, cx + 13, cy + 4], fill=255)
    gdr.polygon([(cx - 8, cy - 4), (cx + 8, cy - 4), (cx + 12, cy + 26), (cx - 12, cy + 26)], fill=255)
    dial.paste(vgradient(HI, (255, 228, 110), (232, 160, 20)), (0, 0), gold)
    base = Image.alpha_composite(base, _shadow_of(dial, 6, 6, 0.5))
    base = Image.alpha_composite(base, dial)
    return finish_squircle(base, mask, rim_alpha=95)


def gen_diskutil(mask: Image.Image) -> Image.Image:
    """Disk Utility: slate squircle with an aluminium drive, usage bar and activity LED."""
    base = vgradient(HI, (86, 102, 126), (30, 40, 58))
    drive = _layer()
    dm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(dm).rounded_rectangle([34, 46, HI - 34, HI - 50], radius=16, fill=255)
    drive.paste(vgradient(HI, (246, 248, 252), (150, 162, 180)), (0, 0), dm)
    dd = ImageDraw.Draw(drive)
    dd.rounded_rectangle([34, 46, HI - 34, HI - 50], radius=16, outline=(255, 255, 255, 160), width=2)
    for sx in (48, HI - 48):
        dd.ellipse([sx - 5, 58, sx + 5, 68], fill=(120, 130, 150, 255))
    bx0, bx1, by = 50, HI - 50, HI - 78
    dd.rounded_rectangle([bx0, by, bx1, by + 14], radius=7, fill=(48, 60, 82, 255))
    w = bx1 - bx0
    segs = [(0.0, 0.38, (59, 130, 246)), (0.38, 0.62, (168, 85, 247)), (0.62, 0.78, (245, 158, 11))]
    for a, b, c in segs:
        dd.rectangle([bx0 + int(w * a) + (7 if a == 0 else 0), by + 2, bx0 + int(w * b), by + 12], fill=c + (255,))
    dd.ellipse([bx0 + 1, by + 2, bx0 + 13, by + 12], fill=(59, 130, 246, 255))
    dd.ellipse([HI - 60, 76, HI - 48, 88], fill=(52, 211, 153, 255))
    base = Image.alpha_composite(base, _glow([HI - 70, 66, HI - 38, 98], (52, 211, 153, 160), 5))
    base = Image.alpha_composite(base, _shadow_of(drive, 6, 6, 0.5))
    base = Image.alpha_composite(base, drive)
    return finish_squircle(base, mask, rim_alpha=90)


def gen_translatekit(mask: Image.Image) -> Image.Image:
    """TranslateKit: teal-to-indigo squircle, a Linux terminal and two-way arrows."""
    base = vgradient(HI, (24, 196, 176), (82, 72, 232))
    win = _layer()
    wd = ImageDraw.Draw(win)
    wd.rounded_rectangle([28, 32, HI - 28, 116], radius=14, fill=(14, 22, 42, 255))
    for i, c in enumerate(((248, 113, 113), (251, 191, 36), (52, 211, 153))):
        wd.ellipse([42 + i * 16, 44, 52 + i * 16, 54], fill=c + (255,))
    wd.line([(48, 72), (66, 86), (48, 100)], fill=(94, 234, 212, 255), width=9, joint="curve")
    wd.rounded_rectangle([76, 94, 110, 101], radius=3, fill=(226, 232, 240, 255))
    base = Image.alpha_composite(base, _shadow_of(win, 5, 5, 0.45))
    base = Image.alpha_composite(base, win)
    ar = _layer()
    ad = ImageDraw.Draw(ar)
    ad.line([(40, 134), (148, 134)], fill=(255, 255, 255, 245), width=8)
    ad.polygon([(156, 134), (138, 122), (138, 146)], fill=(255, 255, 255, 245))
    ad.line([(44, 158), (152, 158)], fill=(255, 255, 255, 180), width=8)
    ad.polygon([(36, 158), (54, 146), (54, 170)], fill=(255, 255, 255, 180))
    base = Image.alpha_composite(base, _shadow_of(ar, 3, 3, 0.35))
    base = Image.alpha_composite(base, ar)
    return finish_squircle(base, mask, rim_alpha=100)


def gen_chromium(mask: Image.Image) -> Image.Image:
    """Chromium (via TranslateKit): light tile, three-part blue wheel, TranslateKit badge."""
    base = vgradient(HI, (252, 253, 255), (220, 228, 240))
    cx, cy, R = HI * 0.47, HI * 0.55, HI * 0.33
    wheel = _layer()
    wp = wheel.load()
    dirs = [(0.26, -0.966), (-0.966, 0.26), (0.707, 0.707)]
    seg = [(86, 145, 232), (44, 104, 200), (118, 170, 240)]
    rw, ri = R * 0.52, R * 0.40
    for y in range(HI):
        for x in range(HI):
            fx, fy = x + 0.5 - cx, y + 0.5 - cy
            d2 = fx * fx + fy * fy
            if d2 > R * R:
                continue
            if d2 <= ri * ri:
                t = (fy / ri + 1) * 0.5
                c = (int(40 + 20 * (1 - t)), int(110 + 30 * (1 - t)), int(215 + 25 * (1 - t)))
            elif d2 <= rw * rw:
                c = (255, 255, 255)
            else:
                c = seg[max(range(3), key=lambda i: fx * dirs[i][0] + fy * dirs[i][1])]
            wp[x, y] = c + (255,)
    base = Image.alpha_composite(base, _shadow_of(wheel, 5, 6, 0.35))
    base = Image.alpha_composite(base, wheel)
    # TranslateKit badge (top right) with a white ring.
    b = 78
    badge = gen_translatekit(make_squircle_mask(HI, margin=10, power=4.6)).resize((b, b), Image.Resampling.LANCZOS)
    bx, by = HI - b - 14, 10
    ring = _layer()
    ImageDraw.Draw(ring).rounded_rectangle([bx + 2, by + 2, bx + b - 2, by + b - 4], radius=22, fill=(255, 255, 255, 255))
    base = Image.alpha_composite(base, ring)
    base.alpha_composite(badge, (bx, by))
    return finish_squircle(base, mask, rim_alpha=70)


def gen_zipper(mask: Image.Image) -> Image.Image:
    """Compresor: amber squircle with a white package closed by a metal zip."""
    base = vgradient(HI, (255, 206, 92), (238, 122, 22))
    base = Image.alpha_composite(base, _glow([20, -30, HI - 20, 100], (255, 246, 214, 80), 18))
    cx = HI // 2

    box = _layer()
    bm = Image.new("L", (HI, HI), 0)
    ImageDraw.Draw(bm).rounded_rectangle([38, 40, HI - 38, HI - 36], radius=16, fill=255)
    _paste_grad(box, bm, (255, 255, 255), (236, 230, 220))
    base = Image.alpha_composite(base, _shadow_of(box, 6, 6, 0.42))
    base = Image.alpha_composite(base, box)

    # Dark tape with alternating teeth, then the pull tab.
    d = ImageDraw.Draw(base)
    d.rectangle([cx - 13, 40, cx + 13, 104], fill=(92, 70, 48, 255))
    for i in range(6):
        y = 44 + i * 10
        x = cx - 11 if i % 2 == 0 else cx + 1
        d.rounded_rectangle([x, y, x + 10, y + 6], radius=2, fill=(255, 214, 120, 255))
    tab = _layer()
    tm = Image.new("L", (HI, HI), 0)
    td = ImageDraw.Draw(tm)
    td.rounded_rectangle([cx - 17, 92, cx + 17, 142], radius=11, fill=255)
    td.rounded_rectangle([cx - 7, 116, cx + 7, 133], radius=6, fill=0)
    _paste_grad(tab, tm, (255, 176, 58), (222, 98, 12))
    base = Image.alpha_composite(base, _shadow_of(tab, 4, 4, 0.45))
    base = Image.alpha_composite(base, tab)
    return finish_squircle(base, mask, rim_alpha=95)


def gen_rionai(mask: Image.Image) -> Image.Image:
    """RionAI: near-black squircle with its four-pointed star in blue, violet and pink."""
    base = vgradient(HI, (44, 44, 54), (10, 10, 14))
    base = Image.alpha_composite(base, _glow([36, 36, HI - 36, HI - 36], (120, 92, 255, 90), 24))

    def star(cx, cy, r):
        n = 4
        m = Image.new("L", (HI, HI), 0)
        px = m.load()

        def f(u):
            u = abs(u) / r
            return 0.82 * math.sqrt(u) + 0.18 * u

        for y in range(max(0, cy - r), min(HI, cy + r)):
            for x in range(max(0, cx - r), min(HI, cx + r)):
                hit = sum(
                    f(x + (i + 0.5) / n - cx) + f(y + (j + 0.5) / n - cy) <= 1 for i in range(n) for j in range(n)
                )
                px[x, y] = hit * 255 // (n * n)
        layer = _layer()
        lp = layer.load()
        for y in range(HI):
            for x in range(HI):
                if px[x, y]:
                    t = max(0.0, min(1.0, (x + y - cx - cy + 1.1 * r) / (2.2 * r)))
                    a, b, c = (76, 166, 255), (150, 112, 255), (255, 112, 184)
                    col = lerp_color(a, b, t * 2) if t < 0.5 else lerp_color(b, c, t * 2 - 1)
                    lp[x, y] = col + (px[x, y],)
        return layer

    for layer in (star(HI // 2 - 6, HI // 2 + 6, 66), star(HI - 52, 52, 22)):
        base = Image.alpha_composite(base, _shadow_of(layer, 3, 6, 0.5))
        base = Image.alpha_composite(base, layer)
    return finish_squircle(base, mask, rim_alpha=80)


def save_icon(img: Image.Image, stem: str, sizes: list[int]) -> list[tuple[str, int, Image.Image]]:
    saved = []
    for sz in sizes:
        down = img.resize((sz, sz), Image.Resampling.LANCZOS)
        out_path = ASSETS_DIR / f"{stem}_{sz}.rgba"
        out_path.write_bytes(down.tobytes())
        saved.append((f"{stem}_{sz}", sz, down))
    return saved


def main() -> None:
    ASSETS_DIR.mkdir(parents=True, exist_ok=True)
    PREVIEW_PATH.parent.mkdir(parents=True, exist_ok=True)

    sq_mask = make_squircle_mask(HI, margin=10, power=4.6)

    app_icons = {
        "explorer": gen_explorer(sq_mask),
        "browser": gen_browser(sq_mask),
        "dolphin": gen_dolphin(sq_mask),
        "dolphin_store": gen_dolphin_store(sq_mask),
        "terminal": gen_terminal(sq_mask),
        "notes": gen_notes(sq_mask),
        "calendar": gen_calendar(sq_mask),
        "clock": gen_clock(sq_mask),
        "tasks": gen_tasks(sq_mask),
        "converter": gen_converter(sq_mask),
        "calculator": gen_calculator(sq_mask),
        "monitor": gen_monitor(sq_mask),
        "settings": gen_settings(sq_mask),
        "audiox": gen_audiox(sq_mask),
        "phone_mirror": gen_phone_mirror(sq_mask),
    }
    # Apps added later: also a 128 px copy for large views (Dolphin Store, About…).
    big_icons = {
        "messages": gen_messages(sq_mask),
        "weather": gen_weather(sq_mask),
        "camera": gen_camera(sq_mask),
        "backup": gen_backup(sq_mask),
        "orbytdrop": gen_orbytdrop(sq_mask),
        "pdfer": gen_pdfer(sq_mask),
        "craft": gen_craft(sq_mask),
        "postits": gen_postits(sq_mask),
        "photos": gen_photos(sq_mask),
        "lookin": gen_lookin(sq_mask),
        "oreo": gen_oreo(sq_mask),
        "paint": gen_paint(sq_mask),
        "vault": gen_vault(sq_mask),
        "diskutil": gen_diskutil(sq_mask),
        "translatekit": gen_translatekit(sq_mask),
        "chromium": gen_chromium(sq_mask),
        "zipper": gen_zipper(sq_mask),
        "rionai": gen_rionai(sq_mask),
    }

    desktop_icons = {
        "launchpad": (gen_launchpad(sq_mask), [48, 24]),
        "drive": (gen_drive(), [48]),
        "folder": (gen_folder(), [48, 18]),
        "file": (gen_doc(is_code=False), [48, 18]),
        "code": (gen_doc(is_code=True), [48, 18]),
    }

    rendered = []
    for name, img in app_icons.items():
        rendered.extend(save_icon(img, name, [64, 48, 24]))
    for name, img in big_icons.items():
        rendered.extend(save_icon(img, name, [128, 64, 48, 24]))
    for name, (img, sizes) in desktop_icons.items():
        rendered.extend(save_icon(img, name, sizes))
    save_calendar_text()
    logo_masks = save_orbyt_logo_masks()

    if DEFAULT_ANDROID_RES.exists():
        android_set = dict(app_icons)
        android_set["launchpad"] = desktop_icons["launchpad"][0]
        android_set["folder"] = desktop_icons["folder"][0]
        android_set["photos"] = gen_photos(sq_mask)
        android_set["lookin"] = gen_lookin(sq_mask)
        export_android_icons(
            DEFAULT_ANDROID_RES,
            android_set,
            load_orbyt_logo_square_alpha(pad_ratio=0.04),
        )

    # Build a dark/light split preview sheet for visual inspection
    items_48 = [r for r in rendered if r[1] == 48]
    sheet_w = max(840, 36 + (len(items_48) + 1) * 68)
    sheet = Image.new("RGBA", (sheet_w, 260), (22, 26, 36, 255))
    sd = ImageDraw.Draw(sheet)
    sd.rectangle([0, 130, sheet_w, 260], fill=(228, 234, 244, 255))
    f_lbl = load_font(12, bold=False)

    for i, (label, _, icon_img) in enumerate(items_48):
        x = 18 + i * 68
        sheet.alpha_composite(icon_img, (x, 28))
        sd.text((x + 24, 88), label.replace("_48", ""), font=f_lbl, fill=(235, 240, 248, 255), anchor="mm")
        sheet.alpha_composite(icon_img, (x, 154))
        sd.text((x + 24, 214), label.replace("_48", ""), font=f_lbl, fill=(28, 32, 42, 255), anchor="mm")

    # Append official white (dark row) and black (light row) Orbyt 48px logo preview
    logo_48_m = load_orbyt_logo_square_alpha(pad_ratio=0.04).resize((48, 48), Image.Resampling.LANCZOS)
    lx = 18 + len(items_48) * 68
    w_logo = Image.new("RGBA", (48, 48), (255, 255, 255, 255))
    w_logo.putalpha(logo_48_m)
    b_logo = Image.new("RGBA", (48, 48), (22, 24, 30, 255))
    b_logo.putalpha(logo_48_m)
    sheet.alpha_composite(w_logo, (lx, 28))
    sd.text((lx + 24, 88), "orbyt", font=f_lbl, fill=(235, 240, 248, 255), anchor="mm")
    sheet.alpha_composite(b_logo, (lx, 154))
    sd.text((lx + 24, 214), "orbyt", font=f_lbl, fill=(28, 32, 42, 255), anchor="mm")

    sheet.save(PREVIEW_PATH)
    total_bytes = sum((ASSETS_DIR / f"{label}.rgba").stat().st_size for label, _, _ in rendered)
    total_bytes += sum((ASSETS_DIR / f"orbyt_logo_{sz}.alpha").stat().st_size for sz, _ in logo_masks)
    print(f"Generated {len(rendered)} RGBA + {len(logo_masks)} logo masks ({total_bytes} bytes total) -> {PREVIEW_PATH}")


if __name__ == "__main__":
    main()

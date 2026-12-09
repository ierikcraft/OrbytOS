//! Web text rendering for Orbit's layout engine: Chrome's default Windows faces (Arial,
//! Times New Roman, Segoe UI, Consolas) at many sizes, with 1/16 px advances so text widths
//! match Chrome. Sizes that are not in the atlas are drawn scaled from the nearest face.

use crate::webfont_data::{BLOB, FACES};
use crate::{Canvas, Color};

pub const FAMILY_SANS: u8 = 0;
pub const FAMILY_SERIF: u8 = 1;
pub const FAMILY_SYSTEM: u8 = 2;
pub const FAMILY_MONO: u8 = 3;

#[derive(Clone, Copy)]
pub struct WGlyph {
    pub ch: u32,
    pub w: u8,
    pub h: u8,
    pub xo: i8,
    pub yo: i8,
    pub adv16: u16,
    pub off: u32,
}

pub struct WebFace {
    pub family: u8,
    pub bold: bool,
    pub italic: bool,
    pub size: u16,
    pub ascent: u16,
    pub descent: u16,
    pub glyphs: &'static [WGlyph],
}

/// A face picked for a CSS font (family, size, weight, style), plus the scale to draw it at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontSel {
    pub face: u16,
    /// Requested size / face size.
    pub scale: f32,
    /// Synthesized bold (draw twice, 1 px apart) when no bold face exists.
    pub fake_bold: bool,
    pub size: f32,
}

impl FontSel {
    #[inline]
    fn face(&self) -> &'static WebFace {
        &FACES[self.face as usize]
    }

    pub fn ascent(&self) -> f32 {
        self.face().ascent as f32 * self.scale
    }

    pub fn descent(&self) -> f32 {
        self.face().descent as f32 * self.scale
    }

    /// CSS `line-height: normal`.
    pub fn normal_line_height(&self) -> f32 {
        let f = self.face();
        let base = (f.ascent + f.descent) as f32;
        // Chrome on Windows uses the OS/2 win metrics: about 1.15em for Arial / Times.
        let lh = match f.family {
            FAMILY_SYSTEM => base.max(f.size as f32 * 1.33),
            _ => base.max(f.size as f32 * 1.149),
        };
        lh * self.scale
    }

    fn glyph(&self, ch: char) -> Option<&'static WGlyph> {
        find(self.face(), ch).or_else(|| find(self.face(), fallback_char(ch)))
    }

    /// Advance of `ch` in px (fractional).
    pub fn advance(&self, ch: char) -> f32 {
        match self.glyph(ch) {
            Some(g) => g.adv16 as f32 / 16.0 * self.scale + if self.fake_bold { 0.5 } else { 0.0 },
            None => self.size * 0.5,
        }
    }

    pub fn measure(&self, text: &str) -> f32 {
        let mut w = 0.0;
        for ch in text.chars() {
            w += self.advance(ch);
        }
        w
    }

    pub fn measure_spaced(&self, text: &str, letter_spacing: f32) -> f32 {
        if letter_spacing == 0.0 {
            return self.measure(text);
        }
        let mut w = 0.0;
        for ch in text.chars() {
            w += self.advance(ch) + letter_spacing;
        }
        w
    }
}

fn find(face: &'static WebFace, ch: char) -> Option<&'static WGlyph> {
    let key = ch as u32;
    face.glyphs.binary_search_by_key(&key, |g| g.ch).ok().map(|i| &face.glyphs[i])
}

/// Close look-alikes for characters the atlas does not have.
fn fallback_char(ch: char) -> char {
    match ch {
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2043}' => '-',
        '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        '\u{2028}' | '\u{2029}' => ' ',
        '\u{201B}' | '\u{2035}' => '\'',
        '\u{201F}' | '\u{2036}' => '"',
        '\u{00AB}' => '«',
        '\u{2027}' | '\u{2219}' | '\u{22C5}' => '·',
        '\u{25CF}' | '\u{26AB}' | '\u{2B24}' => '•',
        '\u{2716}' | '\u{2717}' | '\u{2718}' | '\u{00D7}' => '×',
        '\u{2190}'..='\u{21FF}' => '→',
        '\u{2794}' | '\u{279C}' | '\u{27A1}' | '\u{276F}' | '\u{203A}' => '›',
        '\u{276E}' | '\u{2039}' => '‹',
        '\u{2500}'..='\u{257F}' => '-',
        _ => '?',
    }
}

/// Picks the atlas face for a CSS font.
pub fn select(family: u8, size_px: f32, weight: u16, italic: bool) -> FontSel {
    let size = if size_px.is_finite() { size_px.clamp(4.0, 400.0) } else { 16.0 };
    let want_bold = weight >= 600;
    let mut best: Option<(usize, f32)> = None;
    // Preference: exact family+bold+italic, then without italic, then the sans family.
    let passes: [(u8, bool, bool); 4] = [
        (family, want_bold, italic),
        (family, want_bold, false),
        (FAMILY_SANS, want_bold, false),
        (FAMILY_SANS, false, false),
    ];
    let mut fake_bold = false;
    for (pi, &(fam, b, it)) in passes.iter().enumerate() {
        for (i, f) in FACES.iter().enumerate() {
            if f.family != fam || f.bold != b || f.italic != it {
                continue;
            }
            // Prefer the smallest face >= size (downscaling looks better than upscaling).
            let fs = f.size as f32;
            let score = if fs >= size - 0.25 { fs - size } else { (size - fs) * 3.0 + 1000.0 };
            if best.map(|(_, s)| score < s).unwrap_or(true) {
                best = Some((i, score));
            }
        }
        if best.is_some() {
            fake_bold = want_bold && !b;
            let _ = pi;
            break;
        }
    }
    let idx = best.map(|(i, _)| i).unwrap_or(0);
    let fs = FACES[idx].size as f32;
    let mut scale = size / fs;
    if (scale - 1.0).abs() < 0.02 {
        scale = 1.0;
    }
    FontSel { face: idx as u16, scale, fake_bold, size }
}

/// Draws `text` with its baseline at `baseline`, starting at `x` (fractional, for exact advances).
/// Returns the x after the last glyph.
pub fn draw(canvas: &mut Canvas, x: f32, baseline: i32, text: &str, sel: FontSel, color: Color, letter_spacing: f32) -> f32 {
    if color.a == 0 {
        return x + sel.measure_spaced(text, letter_spacing);
    }
    let clip = canvas.clip();
    let asc = sel.ascent() as i32 + 2;
    let desc = sel.descent() as i32 + 2;
    let mut cx = x;
    if baseline + desc < clip.y || baseline - asc > clip.bottom() {
        return x + sel.measure_spaced(text, letter_spacing);
    }
    for ch in text.chars() {
        let Some(g) = sel.glyph(ch) else {
            cx += sel.size * 0.5 + letter_spacing;
            continue;
        };
        let adv = g.adv16 as f32 / 16.0 * sel.scale + if sel.fake_bold { 0.5 } else { 0.0 };
        if cx > clip.right() as f32 + 2.0 {
            break;
        }
        if g.w > 0 && g.h > 0 && cx + adv >= clip.x as f32 - 4.0 {
            draw_glyph(canvas, cx, baseline, g, sel.scale, color);
            if sel.fake_bold {
                draw_glyph(canvas, cx + 0.8, baseline, g, sel.scale, color);
            }
        }
        cx += adv + letter_spacing;
    }
    cx
}

fn draw_glyph(canvas: &mut Canvas, x: f32, baseline: i32, g: &WGlyph, scale: f32, color: Color) {
    let gw = g.w as i32;
    let gh = g.h as i32;
    let off = g.off as usize;
    let data = &BLOB[off..off + (gw * gh) as usize];
    if scale == 1.0 {
        let gx = (x + 0.5) as i32 + g.xo as i32;
        let gy = baseline + g.yo as i32;
        let clip = canvas.clip();
        for row in 0..gh {
            let py = gy + row;
            if py < clip.y || py >= clip.bottom() {
                continue;
            }
            let ro = (row * gw) as usize;
            for col in 0..gw {
                let px = gx + col;
                if px < clip.x || px >= clip.right() {
                    continue;
                }
                let a = data[ro + col as usize];
                if a > 0 {
                    canvas.blend_pixel(px, py, color, a);
                }
            }
        }
        return;
    }
    // Scaled: bilinear sampling of the alpha bitmap.
    let fx0 = x + g.xo as f32 * scale;
    let fy0 = baseline as f32 + g.yo as f32 * scale;
    let dw = ceilf(gw as f32 * scale) as i32 + 1;
    let dh = ceilf(gh as f32 * scale) as i32 + 1;
    let ix0 = floorf(fx0) as i32;
    let iy0 = floorf(fy0) as i32;
    let clip = canvas.clip();
    let inv = 1.0 / scale;
    let sample = |sx: i32, sy: i32| -> f32 {
        if sx < 0 || sy < 0 || sx >= gw || sy >= gh {
            0.0
        } else {
            data[(sy * gw + sx) as usize] as f32
        }
    };
    for dy in 0..dh {
        let py = iy0 + dy;
        if py < clip.y || py >= clip.bottom() {
            continue;
        }
        let sy = (py as f32 + 0.5 - fy0) * inv - 0.5;
        let sy0 = floorf(sy);
        let ty = sy - sy0;
        let sy0 = sy0 as i32;
        for dx in 0..dw {
            let px = ix0 + dx;
            if px < clip.x || px >= clip.right() {
                continue;
            }
            let sx = (px as f32 + 0.5 - fx0) * inv - 0.5;
            let sx0f = floorf(sx);
            let tx = sx - sx0f;
            let sx0 = sx0f as i32;
            let a = sample(sx0, sy0) * (1.0 - tx) * (1.0 - ty)
                + sample(sx0 + 1, sy0) * tx * (1.0 - ty)
                + sample(sx0, sy0 + 1) * (1.0 - tx) * ty
                + sample(sx0 + 1, sy0 + 1) * tx * ty;
            if a >= 1.0 {
                canvas.blend_pixel(px, py, color, if a > 255.0 { 255 } else { a as u8 });
            }
        }
    }
}

/// `no_std` float helpers.
#[inline]
pub fn floorf(x: f32) -> f32 {
    let i = x as i64 as f32;
    if i > x { i - 1.0 } else { i }
}

#[inline]
pub fn ceilf(x: f32) -> f32 {
    let i = x as i64 as f32;
    if i < x { i + 1.0 } else { i }
}

#[inline]
pub fn roundf(x: f32) -> f32 {
    floorf(x + 0.5)
}

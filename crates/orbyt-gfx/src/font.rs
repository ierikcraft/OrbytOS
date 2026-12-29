use alloc::string::String;

use crate::font_data::{
    BitmapFont, GlyphMetric, FONT_DISPLAY_32, FONT_HERO_56, FONT_MONO_14, FONT_UI_12,
    FONT_UI_14, FONT_UI_14_BOLD,
};
use crate::{Canvas, Color};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontStyle {
    Ui12,
    Ui14,
    Ui14Bold,
    Display32,
    Hero56,
    Mono14,
    /// Digits only (lock-screen clock).
    Clock120,
}

impl FontStyle {
    #[inline]
    pub fn font(self) -> &'static BitmapFont {
        match self {
            FontStyle::Ui12 => &FONT_UI_12,
            FontStyle::Ui14 => &FONT_UI_14,
            FontStyle::Ui14Bold => &FONT_UI_14_BOLD,
            FontStyle::Display32 => &FONT_DISPLAY_32,
            FontStyle::Hero56 => &FONT_HERO_56,
            FontStyle::Mono14 => &FONT_MONO_14,
            FontStyle::Clock120 => &crate::clock_font::FONT_CLOCK_120,
        }
    }

    #[inline]
    pub fn line_height(self) -> i32 {
        self.font().line_height as i32
    }
}

fn find_glyph(font: &'static BitmapFont, ch: char) -> Option<&'static GlyphMetric> {
    let key = ch as u32;
    if let Ok(idx) = font.glyphs.binary_search_by_key(&key, |g| g.ch as u32) {
        return Some(&font.glyphs[idx]);
    }
    // Fallback to '?'
    if let Ok(idx) = font.glyphs.binary_search_by_key(&(b'?' as u32), |g| g.ch as u32) {
        return Some(&font.glyphs[idx]);
    }
    None
}

/// Measures width and height of single-line text in pixels.
pub fn measure_text(text: &str, style: FontStyle) -> (i32, i32) {
    let font = style.font();
    let mut w = 0i32;
    for ch in text.chars() {
        w += char_advance(font, ch);
    }
    (w, font.line_height as i32)
}

/// Horizontal advance of `ch` in `font` (emoji take a square the height of the line).
#[inline]
fn char_advance(font: &'static BitmapFont, ch: char) -> i32 {
    if (ch as u32) >= 0xA9 {
        if crate::emoji::is_invisible(ch) {
            return 0;
        }
        if crate::emoji::is_emoji(ch) {
            return crate::emoji::inline_advance(font.line_height as i32);
        }
    }
    find_glyph(font, ch).map(|g| g.advance as i32).unwrap_or(0)
}

/// Draws text at `(x, y)` (top-left of line box) using 8-bit anti-aliased alpha coverage.
pub fn draw_text(canvas: &mut Canvas, x: i32, y: i32, text: &str, style: FontStyle, color: Color) {
    if color.a == 0 || text.is_empty() {
        return;
    }
    let font = style.font();
    let clip = canvas.clip();
    if y + font.line_height as i32 <= clip.y || y >= clip.bottom() {
        return;
    }

    let mut cx = x;
    for ch in text.chars() {
        if (ch as u32) >= 0xA9 {
            if crate::emoji::is_invisible(ch) {
                continue;
            }
            if let Some(idx) = crate::emoji::index_of(ch) {
                let lh = font.line_height as i32;
                let sz = crate::emoji::inline_size(lh);
                crate::emoji::draw_index(canvas, cx + 1, y + (lh - sz) / 2, sz, idx, color.a);
                cx += crate::emoji::inline_advance(lh);
                if cx >= clip.right() {
                    break;
                }
                continue;
            }
        }
        let Some(g) = find_glyph(font, ch) else {
            continue;
        };
        if g.width > 0 && g.height > 0 {
            let gx = cx + g.x_off as i32;
            let gy = y + g.y_off as i32;
            let gw = g.width as i32;
            let gh = g.height as i32;
            if gx + gw > clip.x && gx < clip.right() && gy + gh > clip.y && gy < clip.bottom() {
                let off = g.data_offset as usize;
                for row in 0..gh {
                    let py = gy + row;
                    if py < clip.y || py >= clip.bottom() {
                        continue;
                    }
                    let row_off = off + (row as usize) * (g.width as usize);
                    for col in 0..gw {
                        let px = gx + col;
                        if px < clip.x || px >= clip.right() {
                            continue;
                        }
                        let alpha = font.bitmap[row_off + col as usize];
                        if alpha > 0 {
                            canvas.blend_pixel(px, py, color, alpha);
                        }
                    }
                }
            }
        }
        cx += g.advance as i32;
        if cx >= clip.right() {
            break;
        }
    }
}

/// Draws text truncated with ellipsis ("...") if wider than `max_width`.
pub fn draw_text_clipped(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    max_width: i32,
    text: &str,
    style: FontStyle,
    color: Color,
) {
    if max_width <= 0 {
        return;
    }
    let (tw, _) = measure_text(text, style);
    if tw <= max_width {
        draw_text(canvas, x, y, text, style, color);
        return;
    }
    let font = style.font();
    let (ell_w, _) = measure_text("…", style);
    let limit = (max_width - ell_w).max(0);
    let mut out = String::new();
    let mut acc = 0i32;
    for ch in text.chars() {
        let adv = char_advance(font, ch);
        if acc + adv > limit {
            break;
        }
        acc += adv;
        out.push(ch);
    }
    out.push('…');
    draw_text(canvas, x, y, &out, style, color);
}

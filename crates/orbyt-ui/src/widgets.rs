//! Native macOS-inspired design-system widgets for OrbytOS.
//!
//! Provides frosted-glass surfaces, vibrant sidebars, beveled gradient buttons,
//! recessed inputs, tactile capsule switches, thick sliders, and segmented pills.

use alloc::string::String;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_inner_specular_rim, draw_soft_shadow, fill_circle_aa, fill_rounded_rect,
    fill_rounded_rect_vgradient, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};

use crate::prefs::{self, PowerMode};
use crate::theme::{Theme, ThemeMode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

#[inline]
pub fn blur_allowed() -> bool {
    prefs::power_mode() != PowerMode::PowerSaver && !prefs::a11y().reduce_transparency
}

/// Renders a frosted-glass surface with optional 2-pass blur, subtle vertical sheen,
/// inner specular rim, and crisp outer hairline border.
pub fn draw_glass_surface(
    canvas: &mut Canvas,
    r: Rect,
    radius: i32,
    tint: Color,
    theme: &Theme,
    blur: bool,
) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    if blur && blur_allowed() {
        canvas.blur_rect_glass(r.x, r.y, r.w, r.h);
    }
    let top_sheen = tint.lerp(Color::WHITE, if theme.mode == ThemeMode::Dark { 14 } else { 32 });
    let bot_sheen = tint.lerp(Color::BLACK, if theme.mode == ThemeMode::Dark { 10 } else { 6 });
    fill_rounded_rect_vgradient(canvas, r.x, r.y, r.w, r.h, radius, top_sheen, bot_sheen);
    draw_inner_specular_rim(
        canvas,
        r.x,
        r.y,
        r.w,
        r.h,
        radius,
        theme.window_highlight,
        theme.glass_top,
    );
    stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.window_border);
}

/// Draws a Tahoe-style sidebar: a floating, rounded glass panel inset from the window edge.
pub fn draw_vibrant_sidebar(canvas: &mut Canvas, r: Rect, theme: &Theme) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    // The window body behind the floating panel.
    canvas.fill_rect(r.x, r.y, r.w, r.h, theme.window_bg);
    let inset = Rect::new(r.x + 7, r.y + 7, r.w - 10, r.h - 14);
    if inset.w < 20 || inset.h < 20 {
        canvas.fill_rect(r.x, r.y, r.w, r.h, theme.sidebar_bg);
        return;
    }
    let dark = theme.mode == ThemeMode::Dark;
    orbyt_gfx::glass::soft_shadow(canvas, inset, 14, 2, 10, if dark { 70 } else { 34 });
    let tint = if dark { Color::rgba(44, 47, 58, 210) } else { Color::rgba(236, 239, 245, 205) };
    orbyt_gfx::glass::set_enabled(blur_allowed());
    orbyt_gfx::glass::liquid_glass(canvas, inset, &orbyt_gfx::glass::Glass::menu(dark, 14).with_tint(tint));
}

/// Draws a tactile macOS-style beveled button with vertical sheen and specular top glint.
pub fn draw_button(
    canvas: &mut Canvas,
    r: Rect,
    label: &str,
    style: ButtonStyle,
    hovered: bool,
    theme: &Theme,
) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let radius = (r.h / 4).clamp(6, 9);
    let hover_boost: u8 = if hovered { 18 } else { 0 };

    if style == ButtonStyle::Ghost {
        if hovered {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.surface_hover);
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.divider);
        }
        let (tw, lh) = measure_text(label, FontStyle::Ui12);
        draw_text_clipped(
            canvas,
            r.x + ((r.w - tw) / 2).max(6),
            r.y + (r.h - lh) / 2,
            (r.w - 12).max(8),
            label,
            FontStyle::Ui12,
            theme.text_primary,
        );
        return;
    }

    // Subtle elevation shadow beneath tactile buttons
    draw_soft_shadow(canvas, r.x, r.y + 1, r.w, r.h, radius, 4, 34);

    let (top, bot, border, glint, fg) = match style {
        ButtonStyle::Primary => {
            let t = theme.accent.lerp(Color::WHITE, 28 + hover_boost);
            let b = theme.accent.lerp(Color::BLACK, 20);
            (
                t,
                b,
                theme.accent.lerp(Color::BLACK, 45),
                Color::rgba(255, 255, 255, 72),
                Color::WHITE,
            )
        }
        ButtonStyle::Danger => {
            let t = theme.danger.lerp(Color::WHITE, 24 + hover_boost);
            let b = theme.danger.lerp(Color::BLACK, 24);
            (
                t,
                b,
                theme.danger.lerp(Color::BLACK, 55),
                Color::rgba(255, 255, 255, 64),
                Color::WHITE,
            )
        }
        ButtonStyle::Secondary => {
            let t = if hovered {
                theme.btn_top.lerp(Color::WHITE, 14)
            } else {
                theme.btn_top
            };
            let b = if hovered {
                theme.btn_bot.lerp(Color::WHITE, 8)
            } else {
                theme.btn_bot
            };
            (t, b, theme.btn_border, theme.window_highlight, theme.text_primary)
        }
        ButtonStyle::Ghost => unreachable!(),
    };

    fill_rounded_rect_vgradient(canvas, r.x, r.y, r.w, r.h, radius, top, bot);
    if r.w > radius * 2 + 2 {
        canvas.fill_rect(r.x + radius, r.y + 1, r.w - radius * 2, 1, glint);
    }
    stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, border);

    let style_font = if r.h >= 30 { FontStyle::Ui14 } else { FontStyle::Ui12 };
    let (tw, lh) = measure_text(label, style_font);
    draw_text_clipped(
        canvas,
        r.x + ((r.w - tw) / 2).max(6),
        r.y + (r.h - lh) / 2,
        (r.w - 12).max(8),
        label,
        style_font,
        fg,
    );
}

/// Draws a refined rounded card panel with top inner glint and hairline border.
pub fn draw_card(canvas: &mut Canvas, r: Rect, radius: i32, theme: &Theme) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.card_bg);
    let top_glint = if theme.mode == ThemeMode::Dark {
        Color::rgba(255, 255, 255, 14)
    } else {
        Color::rgba(255, 255, 255, 180)
    };
    let span = (r.w - radius * 2).max(0);
    if span > 0 {
        canvas.fill_rect(r.x + radius, r.y + 1, span, 1, top_glint);
    }
    stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.card_border);
}

/// Draws a recessed macOS text input with inner top shadow, focus halo, and blinking caret.
pub fn draw_input(
    canvas: &mut Canvas,
    r: Rect,
    text: &str,
    placeholder: &str,
    focused: bool,
    blink: bool,
    masked: bool,
    theme: &Theme,
) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let radius = 7;
    if focused {
        stroke_rounded_rect(
            canvas,
            r.x - 1,
            r.y - 1,
            r.w + 2,
            r.h + 2,
            radius + 1,
            theme.accent.with_alpha(95),
        );
    }
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, theme.input_bg);
    // Subtle recessed top inner shadow
    if r.w > radius * 2 {
        let shadow_c = if theme.mode == ThemeMode::Dark {
            Color::rgba(0, 0, 0, 52)
        } else {
            Color::rgba(0, 0, 0, 18)
        };
        canvas.fill_rect(r.x + radius, r.y + 1, r.w - radius * 2, 1, shadow_c);
    }
    stroke_rounded_rect(
        canvas,
        r.x,
        r.y,
        r.w,
        r.h,
        radius,
        if focused { theme.accent } else { theme.input_border },
    );

    let pad_x = 10;
    let inner_w = (r.w - pad_x * 2).max(16);
    let font = if r.h >= 30 { FontStyle::Ui14 } else { FontStyle::Ui12 };
    let (_, lh) = measure_text("Ag", font);
    let ty = r.y + (r.h - lh) / 2;

    if text.is_empty() {
        draw_text_clipped(canvas, r.x + pad_x, ty, inner_w, placeholder, font, theme.text_muted);
        if focused && blink {
            canvas.fill_rect(r.x + pad_x, r.y + 6, caret_w(), (r.h - 12).max(10), theme.accent);
        }
    } else {
        let shown: String = if masked {
            "•".repeat(text.chars().count())
        } else {
            String::from(text)
        };
        let (tw, _) = measure_text(&shown, font);
        draw_text_clipped(canvas, r.x + pad_x, ty, inner_w, &shown, font, theme.text_primary);
        if focused && blink {
            let cx = (r.x + pad_x + tw + 1).min(r.right() - 8);
            canvas.fill_rect(cx, r.y + 6, caret_w(), (r.h - 12).max(10), theme.accent);
        }
    }
}

/// Sliding state of one segmented control (found again each frame by its key).
#[derive(Clone, Copy)]
struct SegAnim {
    key: u64,
    thread: u32,
    /// Index shown at rest.
    active: usize,
    /// Pill position (x) when the slide started, and when.
    from_x: i32,
    start_ms: u64,
    /// Last drawn pill x (where a new slide starts from if one is interrupted).
    last_x: i32,
}

static SEG_ANIMS: orbyt_kernel::memory::SpinLock<alloc::vec::Vec<SegAnim>> =
    orbyt_kernel::memory::SpinLock::new(alloc::vec::Vec::new());
const SEG_SLIDE_MS: u64 = 560;

/// Whether a segmented control drawn by this thread is still sliding (its app keeps
/// redrawing until it settles).
pub fn seg_animating_here() -> bool {
    let tid = orbyt_kernel::thread::current_id();
    let now = orbyt_kernel::timer::uptime_ms();
    SEG_ANIMS.lock().iter().any(|a| a.thread == tid && now.saturating_sub(a.start_ms) < SEG_SLIDE_MS + 20)
}

fn seg_key(r: Rect, labels: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    for l in labels {
        for b in l.bytes() {
            mix(b as u64);
        }
        mix(0xFF);
    }
    mix(r.x as u64);
    mix(r.y as u64);
    mix(r.w as u64);
    h
}

/// Overshooting ease (back-out): 0..1 → 0..1, passing a little beyond 1 before settling.
fn ease_back_out(p: f32) -> f32 {
    let c1 = 0.95f32;
    let c3 = c1 + 1.0;
    let q = p - 1.0;
    1.0 + c3 * q * q * q + c1 * q * q
}

/// Draws a Tahoe segmented control: a sunken track and a Liquid Glass pill that slides,
/// stretching like a drop of liquid, to the selected segment.
pub fn draw_segmented(
    canvas: &mut Canvas,
    r: Rect,
    labels: &[&str],
    active: usize,
    theme: &Theme,
) {
    if r.w <= 0 || r.h <= 0 || labels.is_empty() {
        return;
    }
    let dark = theme.mode == ThemeMode::Dark;
    let radius = r.h / 2;
    let track_bg = if dark { Color::rgba(0, 0, 0, 60) } else { Color::rgba(0, 0, 0, 18) };
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, radius, track_bg);

    let count = labels.len() as i32;
    let active = active.min(labels.len() - 1);
    let seg_w = (r.w - 4) / count;
    let seg_x = |i: usize| r.x + 2 + i as i32 * seg_w;
    let seg_wd = |i: usize| if i + 1 == labels.len() { (r.right() - 2) - seg_x(i) } else { seg_w };
    let target_x = seg_x(active);

    // Where the pill is now: slide from wherever it was towards the new segment.
    let now = orbyt_kernel::timer::uptime_ms();
    let reduce = prefs::a11y().reduce_motion || prefs::power_mode() == PowerMode::PowerSaver;
    let key = seg_key(r, labels);
    let tid = orbyt_kernel::thread::current_id();
    let (pill_x, p) = {
        let mut anims = SEG_ANIMS.lock();
        let idx = match anims.iter().position(|a| a.key == key && a.thread == tid) {
            Some(i) => i,
            None => {
                if anims.len() >= 64 {
                    anims.remove(0);
                }
                anims.push(SegAnim { key, thread: tid, active, from_x: target_x, start_ms: 0, last_x: target_x });
                anims.len() - 1
            }
        };
        let a = &mut anims[idx];
        if a.active != active {
            a.from_x = a.last_x;
            a.active = active;
            a.start_ms = if reduce { 0 } else { now };
        }
        let t = now.saturating_sub(a.start_ms);
        let p = if a.start_ms == 0 || t >= SEG_SLIDE_MS { 1.0 } else { t as f32 / SEG_SLIDE_MS as f32 };
        let e = ease_back_out(p);
        let x = a.from_x as f32 + (target_x - a.from_x) as f32 * e;
        a.last_x = x as i32;
        (x as i32, p)
    };
    let moving = p < 1.0;

    // Liquid stretch: wider and a touch flatter mid-slide, like a drop being dragged.
    let travel = (target_x - pill_x).abs().min(seg_w * 2);
    let wobble = if moving { (core::f32::consts::PI * p).sin_approx() } else { 0.0 };
    let stretch = (travel as f32 * 0.22 + seg_w as f32 * 0.10) * wobble;
    let pw = seg_wd(active) + stretch as i32;
    let squash = (wobble * 2.0) as i32;
    let px = pill_x - (stretch as i32) / 2;
    // Always inside the track, even while overshooting.
    let px = px.clamp(r.x + 2, (r.right() - 2 - pw.min(r.w - 4)).max(r.x + 2));
    let pill = Rect::new(px, r.y + 2 + squash, pw.min(r.w - 4), (r.h - 4 - squash * 2).max(6));
    let pill_r = pill.h / 2;

    orbyt_gfx::glass::soft_shadow(canvas, pill, pill_r, 1, 5, if dark { 70 } else { 40 });
    orbyt_gfx::glass::set_enabled(blur_allowed());
    // At rest the pill is nearly solid; while it moves it turns into a clear lens.
    let rest_tint = if dark { Color::rgba(74, 78, 92, 235) } else { Color::rgba(255, 255, 255, 240) };
    let move_tint = if dark { Color::rgba(90, 96, 112, 120) } else { Color::rgba(255, 255, 255, 110) };
    let glass_mix = if moving { (wobble * 255.0) as u8 } else { 0 };
    let tint = rest_tint.lerp(move_tint, glass_mix);
    let g = orbyt_gfx::glass::Glass::clear(pill_r).with_tint(tint);
    orbyt_gfx::glass::liquid_glass(canvas, pill, &g);

    let pill_cx = pill.x + pill.w / 2;
    for (i, &label) in labels.iter().enumerate() {
        let sx = seg_x(i);
        let sw = seg_wd(i);
        // Separators fade out next to the pill.
        if i + 1 < labels.len() {
            let sep_x = sx + sw;
            if sep_x < pill.x - 2 || sep_x > pill.right() + 2 {
                canvas.fill_rect(sep_x, r.y + 7, 1, (r.h - 14).max(4), theme.divider);
            }
        }
        let (lw, lh) = measure_text(label, FontStyle::Ui12);
        // Label colour follows the pill: primary under it, secondary elsewhere.
        let dist = ((sx + sw / 2) - pill_cx).abs();
        let k = (255 - (dist * 255 / seg_w.max(1)).min(255)) as u8;
        let fg = theme.text_secondary.lerp(theme.text_primary, k);
        draw_text_clipped(
            canvas,
            sx + ((sw - lw) / 2).max(4),
            r.y + (r.h - lh) / 2,
            (sw - 8).max(8),
            label,
            FontStyle::Ui12,
            fg,
        );
    }
}

trait SinApprox {
    fn sin_approx(self) -> f32;
}
impl SinApprox for f32 {
    /// sin(x) for x in 0..π (parabolic approximation, good enough for motion).
    fn sin_approx(self) -> f32 {
        let x = self.clamp(0.0, core::f32::consts::PI);
        let pi = core::f32::consts::PI;
        16.0 * x * (pi - x) / (5.0 * pi * pi - 4.0 * x * (pi - x))
    }
}

/// Draws a macOS-style tactile 38x21 capsule toggle switch.
pub fn draw_toggle(canvas: &mut Canvas, x: i32, y: i32, on: bool, theme: &Theme) {
    let w = 38;
    let h = 21;
    let track = if on {
        theme.success
    } else if theme.mode == ThemeMode::Dark {
        Color::rgba(255, 255, 255, 34)
    } else {
        Color::rgba(0, 0, 0, 34)
    };
    fill_rounded_rect(canvas, x, y, w, h, 10, track);
    canvas.fill_rect(x + 10, y + 1, w - 20, 1, Color::rgba(0, 0, 0, 28));
    stroke_rounded_rect(canvas, x, y, w, h, 10, theme.divider);

    let kx = if on { x + w - 11 } else { x + 11 };
    let ky = y + h / 2;
    fill_circle_aa(canvas, kx, ky + 1, 9, Color::rgba(0, 0, 0, 52));
    fill_circle_aa(canvas, kx, ky, 8, Color::WHITE);
}

/// Draws a thick macOS Sonoma pill slider inside `r`.
pub fn draw_thick_slider(
    canvas: &mut Canvas,
    r: Rect,
    val: u8,
    min_val: u8,
    max_val: u8,
    theme: &Theme,
) {
    if r.w <= 12 || r.h <= 6 {
        return;
    }
    let rad = r.h / 2;
    let track_bg = if theme.mode == ThemeMode::Dark {
        Color::rgba(0, 0, 0, 72)
    } else {
        Color::rgba(0, 0, 0, 22)
    };
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, rad, track_bg);
    stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, rad, theme.divider);

    let span = (max_val - min_val).max(1) as i32;
    let clamped = val.clamp(min_val, (max_val).max(min_val)) as i32;
    let fill_w = (((clamped - min_val as i32) * r.w) / span).clamp(r.h, (r.w).max(r.h));

    let fill_top = if theme.mode == ThemeMode::Dark {
        Color::rgb(245, 247, 252)
    } else {
        Color::rgb(255, 255, 255)
    };
    let fill_bot = if theme.mode == ThemeMode::Dark {
        Color::rgb(218, 224, 236)
    } else {
        Color::rgb(240, 243, 248)
    };
    fill_rounded_rect_vgradient(canvas, r.x, r.y, fill_w, r.h, rad, fill_top, fill_bot);
    stroke_rounded_rect(canvas, r.x, r.y, fill_w, r.h, rad, theme.card_border);

    let knob_r = (r.h / 2 - 2).max(4);
    let kx = (r.x + fill_w - r.h / 2).clamp(r.x + r.h / 2, (r.right() - r.h / 2).max(r.x + r.h / 2));
    let ky = r.y + r.h / 2;
    fill_circle_aa(canvas, kx, ky + 1, knob_r + 1, Color::rgba(0, 0, 0, 44));
    fill_circle_aa(canvas, kx, ky, knob_r, Color::WHITE);
    fill_circle_aa(canvas, kx, ky, (knob_r - 3).max(2), theme.accent.with_alpha(210));
}

/// Draws a sidebar navigation row with optional leading dot and trailing count badge.
pub fn draw_sidebar_item(
    canvas: &mut Canvas,
    r: Rect,
    label: &str,
    count_badge: Option<&str>,
    dot_color: Option<Color>,
    active: bool,
    theme: &Theme,
) {
    if active {
        // LiquidKit: the highlight slides between rows as a drop of glass.
        crate::liquidkit::select_accent(canvas, "sidebar", crate::liquidkit::id_of(label), r, 7, theme);
    }

    let mut tx = r.x + 10;
    if let Some(dc) = dot_color {
        fill_circle_aa(
            canvas,
            r.x + 14,
            r.y + r.h / 2,
            4,
            if active { Color::WHITE } else { dc },
        );
        tx = r.x + 26;
    }

    let badge_w = if let Some(b) = count_badge {
        measure_text(b, FontStyle::Ui12).0 + 12
    } else {
        0
    };
    let text_w = (r.right() - tx - badge_w - 6).max(24);
    let (_, lh) = measure_text(label, FontStyle::Ui14);
    draw_text_clipped(
        canvas,
        tx,
        r.y + (r.h - lh) / 2,
        text_w,
        label,
        FontStyle::Ui14,
        if active { Color::WHITE } else { theme.text_primary },
    );

    if let Some(b) = count_badge {
        let bw = measure_text(b, FontStyle::Ui12).0;
        draw_text(
            canvas,
            r.right() - bw - 10,
            r.y + (r.h - 13) / 2,
            b,
            FontStyle::Ui12,
            if active {
                Color::rgba(255, 255, 255, 215)
            } else {
                theme.text_muted
            },
        );
    }
}

/// Draws a tinted glass status badge and returns its rendered width.
pub fn draw_pill_badge(canvas: &mut Canvas, x: i32, y: i32, text: &str, color: Color) -> i32 {
    let (tw, _) = measure_text(text, FontStyle::Ui12);
    let w = tw + 14;
    let h = 18;
    fill_rounded_rect(canvas, x, y, w, h, 9, color.with_alpha(38));
    stroke_rounded_rect(canvas, x, y, w, h, 9, color.with_alpha(110));
    draw_text(canvas, x + 7, y + 2, text, FontStyle::Ui12, color.lerp(Color::WHITE, 90));
    w
}

/// Ancho del cursor de texto (Accesibilidad → "Cursor de texto más grueso").
pub fn caret_w() -> i32 {
    if crate::prefs::a11y().bold_text_cursor {
        4
    } else {
        2
    }
}

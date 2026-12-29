//! Transient macOS-style System OSD HUD (volume, brightness, toggles, confirmations).

use alloc::format;
use alloc::string::String;
use orbyt_gfx::font::{draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_search_icon, draw_theme_icon, draw_volume_icon};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::timer;

use crate::dock::DOCK_H;
use crate::theme::{Theme, ThemeMode};

const OSD_DURATION_MS: u64 = 1650;
const OSD_FADE_MS: u64 = 320;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OsdKind {
    None,
    Volume,
    Mute,
    Brightness,
    Toggle,
    Screenshot,
    Clipboard,
    Info,
}

struct OsdState {
    kind: OsdKind,
    label: String,
    level: Option<u8>,
    expires_ms: u64,
}

impl OsdState {
    const fn empty() -> Self {
        Self {
            kind: OsdKind::None,
            label: String::new(),
            level: None,
            expires_ms: 0,
        }
    }
}

static OSD: SpinLock<OsdState> = SpinLock::new(OsdState::empty());

fn push(kind: OsdKind, label: &str, level: Option<u8>) {
    let mut s = OSD.lock();
    s.kind = kind;
    s.label = String::from(label);
    s.level = level;
    s.expires_ms = timer::uptime_ms() + OSD_DURATION_MS;
}

pub fn show_volume(vol: u8, muted: bool) {
    if muted || vol == 0 {
        push(OsdKind::Mute, "Silencio", Some(0));
    } else {
        push(OsdKind::Volume, &format!("Volumen  {}%", vol), Some(vol));
    }
}

pub fn show_brightness(b: u8) {
    push(OsdKind::Brightness, &format!("Brillo  {}%", b), Some(b));
}

pub fn show_toggle(label: &str, on: bool) {
    let text = format!("{}  {}", label, if on { "Activado" } else { "Desactivado" });
    push(OsdKind::Toggle, &text, None);
}

pub fn show_screenshot(label: &str) {
    push(OsdKind::Screenshot, label, None);
}

pub fn show_clipboard(label: &str) {
    push(OsdKind::Clipboard, label, None);
}

pub fn show_info(label: &str) {
    push(OsdKind::Info, label, None);
}

pub fn is_active() -> bool {
    let s = OSD.lock();
    s.kind != OsdKind::None && timer::uptime_ms() < s.expires_ms
}

pub fn tick() -> bool {
    let mut s = OSD.lock();
    if s.kind == OsdKind::None {
        return false;
    }
    if timer::uptime_ms() >= s.expires_ms {
        s.kind = OsdKind::None;
        s.label.clear();
        s.level = None;
        return true;
    }
    true
}

pub fn render(canvas: &mut Canvas, theme: &Theme) {
    let (kind, label, level, rem_ms) = {
        let s = OSD.lock();
        let now = timer::uptime_ms();
        if s.kind == OsdKind::None || now >= s.expires_ms {
            return;
        }
        (s.kind, s.label.clone(), s.level, s.expires_ms - now)
    };

    let fade = if rem_ms < OSD_FADE_MS {
        ((rem_ms * 255) / OSD_FADE_MS).clamp(0, 255) as u8
    } else {
        255
    };
    if fade < 12 {
        return;
    }

    let w = 224i32;
    let h = if level.is_some() { 58 } else { 42 };
    let x = (canvas.width as i32 - w) / 2;
    let y = canvas.height as i32 - DOCK_H - h - 22;
    let r = Rect::new(x, y, w, h);

    // The capsule shrinks a little as it fades out.
    let shrink = (255 - fade as i32) * 16 / 255;
    let gr = Rect::new(r.x + shrink, r.y + shrink / 2, r.w - 2 * shrink, r.h - shrink);
    crate::glassui::panel(canvas, gr, r.h / 2, theme);

    let fg = theme.text_primary.mul_alpha(fade);
    let icon_cx = r.x + 22;
    let icon_cy = r.y + if level.is_some() { 20 } else { r.h / 2 };

    match kind {
        OsdKind::Volume => draw_volume_icon(canvas, icon_cx, icon_cy, level.unwrap_or(50), false, fg),
        OsdKind::Mute => draw_volume_icon(canvas, icon_cx, icon_cy, 0, true, fg),
        OsdKind::Brightness => draw_theme_icon(canvas, icon_cx, icon_cy, false, fg),
        OsdKind::Toggle => {
            fill_circle_aa(canvas, icon_cx, icon_cy, 6, theme.accent.mul_alpha(fade));
            fill_circle_aa(canvas, icon_cx, icon_cy, 3, Color::WHITE.mul_alpha(fade));
        }
        OsdKind::Screenshot => {
            fill_rounded_rect(canvas, icon_cx - 7, icon_cy - 5, 14, 10, 3, fg);
            fill_circle_aa(canvas, icon_cx, icon_cy, 2, theme.menu_bg);
        }
        OsdKind::Clipboard => {
            draw_search_icon(canvas, icon_cx, icon_cy, fg);
        }
        OsdKind::Info | OsdKind::None => {
            fill_circle_aa(canvas, icon_cx, icon_cy, 5, theme.accent.mul_alpha(fade));
        }
    }

    let (tw, _) = measure_text(&label, FontStyle::Ui12);
    let text_x = (r.x + 38).max(r.x + (r.w - tw) / 2);
    draw_text_clipped(canvas, text_x, icon_cy - 7, r.w - 48, &label, FontStyle::Ui12, fg);

    if let Some(lvl) = level {
        let segs = 12i32;
        let seg_gap = 3i32;
        let bar_x = r.x + 16;
        let bar_y = r.y + 38;
        let bar_w = r.w - 32;
        let seg_w = (bar_w - seg_gap * (segs - 1)) / segs;
        let active_segs = ((lvl as i32 * segs + 50) / 100).clamp(0, (segs).max(0));
        let off_col = if theme.mode == ThemeMode::Dark {
            Color::rgba(255, 255, 255, 36).mul_alpha(fade)
        } else {
            Color::rgba(0, 0, 0, 28).mul_alpha(fade)
        };
        let on_col = theme.accent.lerp(Color::WHITE, 60).mul_alpha(fade);
        for i in 0..segs {
            let sx = bar_x + i * (seg_w + seg_gap);
            fill_rounded_rect(
                canvas,
                sx,
                bar_y,
                seg_w,
                7,
                3,
                if i < active_segs { on_col } else { off_col },
            );
        }
    }
}

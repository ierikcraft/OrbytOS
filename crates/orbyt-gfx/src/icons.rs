use crate::icon_data::*;
#[allow(unused_imports)]
use crate::icon_data::{
    ICON_BROWSER_24, ICON_BROWSER_48, ICON_BROWSER_64, ICON_CALCULATOR_24, ICON_CALCULATOR_48,
    ICON_CALCULATOR_64, ICON_CALENDAR_24, ICON_CALENDAR_48, ICON_CALENDAR_64, ICON_CLOCK_24,
    ICON_CLOCK_48, ICON_CLOCK_64, ICON_CODE_18, ICON_CODE_48, ICON_CONVERTER_24,
    ICON_CONVERTER_48, ICON_CONVERTER_64, ICON_DOLPHIN_24, ICON_DOLPHIN_48, ICON_DOLPHIN_64,
    ICON_DOLPHIN_STORE_24, ICON_DOLPHIN_STORE_48, ICON_DOLPHIN_STORE_64, ICON_DRIVE_48,
    ICON_EXPLORER_24, ICON_EXPLORER_48, ICON_EXPLORER_64, ICON_FILE_18,
    ICON_FILE_48, ICON_FOLDER_18, ICON_FOLDER_48, ICON_LAUNCHPAD_24, ICON_LAUNCHPAD_48,
    ICON_MONITOR_24, ICON_MONITOR_48, ICON_MONITOR_64, ICON_NOTES_24, ICON_NOTES_48,
    ICON_NOTES_64, ICON_SETTINGS_24, ICON_SETTINGS_48, ICON_SETTINGS_64, ICON_TASKS_24,
    ICON_TASKS_48, ICON_TASKS_64, ICON_TERMINAL_24, ICON_TERMINAL_48, ICON_TERMINAL_64,
    ORBYT_LOGO_144, ORBYT_LOGO_22, ORBYT_LOGO_72,
};
use crate::shapes::{
    draw_line_aa, fill_circle_aa, fill_circle_subpixel, fill_rounded_rect,
    fill_rounded_rect_vgradient, isqrt_u64, stroke_circle_subpixel, stroke_rounded_rect,
};
use crate::{Canvas, Color, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppIconKind {
    Explorer,
    Browser,
    Dolphin,
    Craft,
    Terminal,
    Notes,
    Calendar,
    Clock,
    Tasks,
    Converter,
    Calculator,
    ActivityMonitor,
    Settings,
    PostIts,
    Photos,
    LookIn,
    Audiox,
    Oreo,
    PhoneMirror,
    Paint,
    Vault,
    DiskUtil,
    TranslateKit,
    DolphinStore,
    Messages,
    OrbytDrop,
    Backup,
    Weather,
    PdFer,
    Chromium,
    Zipper,
    RionAi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopIconKind {
    Drive,
    Folder,
    File,
    Code,
    App(AppIconKind),
}

/// Draws the official Orbyt logo centered at `(cx, cy)` scaled to its sharpest preset mask (22, 72, or 144px).
pub fn draw_orbyt_logo(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let (dim, mask) = if size >= 96 {
        (144, ORBYT_LOGO_144)
    } else if size >= 36 {
        (72, ORBYT_LOGO_72)
    } else {
        (22, ORBYT_LOGO_22)
    };
    canvas.blit_alpha_mask(cx - dim / 2, cy - dim / 2, dim, dim, mask, color);
}

/// What the Calendar icon shows: language (0 es, 1 en, 2 ca) << 9 | month << 5 | day. 0 = no date yet.
static CALENDAR_DATE: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);

/// Sets the date of the Calendar icon (`month` 1..=12, `day` 1..=31, `lang` 0 es, 1 en, 2 ca).
pub fn set_calendar_date(month: u8, day: u8, lang: u8) {
    if (1..=12).contains(&month) && (1..=31).contains(&day) && lang < 3 {
        let v = (lang as u16) << 9 | (month as u16) << 5 | day as u16;
        CALENDAR_DATE.store(v, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Changes whenever the Calendar icon does: for caches of drawn icons.
pub fn calendar_stamp() -> u16 {
    CALENDAR_DATE.load(core::sync::atomic::Ordering::Relaxed)
}

fn draw_calendar_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let (base, text) = match size {
        64 => (ICON_CALENDAR_64, CALENDAR_TEXT_64),
        48 => (ICON_CALENDAR_48, CALENDAR_TEXT_48),
        _ => (ICON_CALENDAR_24, CALENDAR_TEXT_24),
    };
    canvas.blit_rgba(x, y, size, size, base);
    let v = calendar_stamp() as usize;
    if v == 0 {
        return;
    }
    let (lang, month, day) = (v >> 9, (v >> 5) & 15, v & 31);
    // The strips of save_calendar_text: 31 days, then 12 months per language.
    let s = size as usize;
    let (day_y, day_h) = (s * 3 / 8, s * 15 / 16 - s * 3 / 8);
    let (mon_y, mon_h) = (s / 16, s * 3 / 8 - s / 16);
    let day_at = (day - 1) * s * day_h;
    let mon_at = 31 * s * day_h + (lang * 12 + month - 1) * s * mon_h;
    canvas.blit_alpha_mask(x, y + mon_y as i32, size, mon_h as i32, &text[mon_at..], Color::rgba(255, 255, 255, 248));
    canvas.blit_alpha_mask(x, y + day_y as i32, size, day_h as i32, &text[day_at..], Color::rgb(36, 40, 50));
}

fn draw_procedural_app_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32, kind: AppIconKind) -> bool {
    match kind {
        AppIconKind::Calendar => {
            draw_calendar_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Craft => {
            draw_craft_icon(canvas, x, y, size);
            true
        }
        AppIconKind::PostIts => {
            draw_postits_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Photos => {
            draw_photos_icon(canvas, x, y, size);
            true
        }
        AppIconKind::LookIn => {
            draw_lookin_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Audiox => {
            draw_audiox_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Oreo => {
            draw_oreo_icon(canvas, x, y, size);
            true
        }
        AppIconKind::PhoneMirror => {
            draw_phone_mirror_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Paint => {
            draw_paint_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Vault => {
            draw_vault_icon(canvas, x, y, size);
            true
        }
        AppIconKind::DiskUtil => {
            draw_diskutil_icon(canvas, x, y, size);
            true
        }
        AppIconKind::TranslateKit => {
            draw_translatekit_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Messages => {
            draw_messages_icon(canvas, x, y, size);
            true
        }
        AppIconKind::OrbytDrop => {
            draw_orbytdrop_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Backup => {
            draw_backup_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Weather => {
            draw_weather_icon(canvas, x, y, size);
            true
        }
        AppIconKind::PdFer => {
            draw_pdfer_icon(canvas, x, y, size);
            true
        }
        AppIconKind::Zipper => {
            draw_bitmap_app_icon(canvas, x, y, size, &[ICON_ZIPPER_128, ICON_ZIPPER_64, ICON_ZIPPER_48, ICON_ZIPPER_24]);
            true
        }
        AppIconKind::RionAi => {
            draw_bitmap_app_icon(canvas, x, y, size, &[ICON_RIONAI_128, ICON_RIONAI_64, ICON_RIONAI_48, ICON_RIONAI_24]);
            true
        }
        AppIconKind::Chromium => {
            draw_chromium_icon(canvas, x, y, size);
            true
        }
        _ => false,
    }
}

/// Draws a 64x64 supersampled macOS-style Launchpad application icon.
pub fn draw_app_icon_64(canvas: &mut Canvas, x: i32, y: i32, kind: AppIconKind) {
    if draw_procedural_app_icon(canvas, x, y, 64, kind) {
        return;
    }
    let data = match kind {
        AppIconKind::Explorer => ICON_EXPLORER_64,
        AppIconKind::Browser => ICON_BROWSER_64,
        AppIconKind::Dolphin => ICON_DOLPHIN_64,
        AppIconKind::DolphinStore => ICON_DOLPHIN_STORE_64,
        AppIconKind::Terminal => ICON_TERMINAL_64,
        AppIconKind::Notes => ICON_NOTES_64,
        AppIconKind::Clock => ICON_CLOCK_64,
        AppIconKind::Tasks => ICON_TASKS_64,
        AppIconKind::Converter => ICON_CONVERTER_64,
        AppIconKind::Calculator => ICON_CALCULATOR_64,
        AppIconKind::ActivityMonitor => ICON_MONITOR_64,
        AppIconKind::Settings => ICON_SETTINGS_64,
        AppIconKind::Calendar
        | AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror
        | AppIconKind::Paint
        | AppIconKind::Vault
        | AppIconKind::DiskUtil
        | AppIconKind::TranslateKit
        | AppIconKind::Messages
        | AppIconKind::OrbytDrop
        | AppIconKind::Backup
        | AppIconKind::Weather
        | AppIconKind::PdFer
        | AppIconKind::Chromium
        | AppIconKind::Zipper
        | AppIconKind::RionAi => unreachable!(),
    };
    canvas.blit_rgba(x, y, 64, 64, data);
}

/// Draws a 48x48 supersampled macOS-style Dock application icon.
pub fn draw_app_icon(canvas: &mut Canvas, x: i32, y: i32, kind: AppIconKind) {
    if draw_procedural_app_icon(canvas, x, y, 48, kind) {
        return;
    }
    let data = match kind {
        AppIconKind::Explorer => ICON_EXPLORER_48,
        AppIconKind::Browser => ICON_BROWSER_48,
        AppIconKind::Dolphin => ICON_DOLPHIN_48,
        AppIconKind::DolphinStore => ICON_DOLPHIN_STORE_48,
        AppIconKind::Terminal => ICON_TERMINAL_48,
        AppIconKind::Notes => ICON_NOTES_48,
        AppIconKind::Clock => ICON_CLOCK_48,
        AppIconKind::Tasks => ICON_TASKS_48,
        AppIconKind::Converter => ICON_CONVERTER_48,
        AppIconKind::Calculator => ICON_CALCULATOR_48,
        AppIconKind::ActivityMonitor => ICON_MONITOR_48,
        AppIconKind::Settings => ICON_SETTINGS_48,
        AppIconKind::Calendar
        | AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror
        | AppIconKind::Paint
        | AppIconKind::Vault
        | AppIconKind::DiskUtil
        | AppIconKind::TranslateKit
        | AppIconKind::Messages
        | AppIconKind::OrbytDrop
        | AppIconKind::Backup
        | AppIconKind::Weather
        | AppIconKind::PdFer
        | AppIconKind::Chromium
        | AppIconKind::Zipper
        | AppIconKind::RionAi => unreachable!(),
    };
    canvas.blit_rgba(x, y, 48, 48, data);
}

/// Draws a 24x24 supersampled application icon (ideal for Spotlight rows).
pub fn draw_app_icon_24(canvas: &mut Canvas, x: i32, y: i32, kind: AppIconKind) {
    if draw_procedural_app_icon(canvas, x, y, 24, kind) {
        return;
    }
    let data = match kind {
        AppIconKind::Explorer => ICON_EXPLORER_24,
        AppIconKind::Browser => ICON_BROWSER_24,
        AppIconKind::Dolphin => ICON_DOLPHIN_24,
        AppIconKind::DolphinStore => ICON_DOLPHIN_STORE_24,
        AppIconKind::Terminal => ICON_TERMINAL_24,
        AppIconKind::Notes => ICON_NOTES_24,
        AppIconKind::Clock => ICON_CLOCK_24,
        AppIconKind::Tasks => ICON_TASKS_24,
        AppIconKind::Converter => ICON_CONVERTER_24,
        AppIconKind::Calculator => ICON_CALCULATOR_24,
        AppIconKind::ActivityMonitor => ICON_MONITOR_24,
        AppIconKind::Settings => ICON_SETTINGS_24,
        AppIconKind::Calendar
        | AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror
        | AppIconKind::Paint
        | AppIconKind::Vault
        | AppIconKind::DiskUtil
        | AppIconKind::TranslateKit
        | AppIconKind::Messages
        | AppIconKind::OrbytDrop
        | AppIconKind::Backup
        | AppIconKind::Weather
        | AppIconKind::PdFer
        | AppIconKind::Chromium
        | AppIconKind::Zipper
        | AppIconKind::RionAi => unreachable!(),
    };
    canvas.blit_rgba(x, y, 24, 24, data);
}

fn draw_postits_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_POSTITS_128, ICON_POSTITS_64, ICON_POSTITS_48, ICON_POSTITS_24]);
}

fn draw_photos_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_PHOTOS_128, ICON_PHOTOS_64, ICON_PHOTOS_48, ICON_PHOTOS_24]);
}

fn draw_lookin_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_LOOKIN_128, ICON_LOOKIN_64, ICON_LOOKIN_48, ICON_LOOKIN_24]);
}

/// Draws the Phone Mirroring app icon (pre-rendered 4x supersampled squircle).
pub fn draw_phone_mirror_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    use crate::icon_data::{ICON_PHONE_MIRROR_24, ICON_PHONE_MIRROR_48, ICON_PHONE_MIRROR_64};
    match size {
        64 => canvas.blit_rgba(x, y, 64, 64, ICON_PHONE_MIRROR_64),
        48 => canvas.blit_rgba(x, y, 48, 48, ICON_PHONE_MIRROR_48),
        24 => canvas.blit_rgba(x, y, 24, 24, ICON_PHONE_MIRROR_24),
        s if s < 36 => canvas.blit_rgba_scaled(x, y, s, s, 24, 24, ICON_PHONE_MIRROR_24, (0, 0, 24, 24), 255),
        s => canvas.blit_rgba_scaled(x, y, s, s, 64, 64, ICON_PHONE_MIRROR_64, (0, 0, 64, 64), 255),
    }
}

/// Draws the Audiox app icon (pre-rendered squircle, same pipeline as the other system apps).
pub fn draw_audiox_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    use crate::icon_data::{ICON_AUDIOX_24, ICON_AUDIOX_48, ICON_AUDIOX_64};
    match size {
        64 => canvas.blit_rgba(x, y, 64, 64, ICON_AUDIOX_64),
        48 => canvas.blit_rgba(x, y, 48, 48, ICON_AUDIOX_48),
        24 => canvas.blit_rgba(x, y, 24, 24, ICON_AUDIOX_24),
        s if s < 36 => canvas.blit_rgba_scaled(x, y, s, s, 24, 24, ICON_AUDIOX_24, (0, 0, 24, 24), 255),
        s => canvas.blit_rgba_scaled(x, y, s, s, 64, 64, ICON_AUDIOX_64, (0, 0, 64, 64), 255),
    }
}

#[allow(dead_code)]
fn draw_audiox_icon_old(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas,
        x,
        y,
        size,
        size,
        rad,
        Color::rgb(255, 55, 95),
        Color::rgb(124, 58, 237),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 85));

    let note_r = (size * 11 / 100).max(2);
    let stem_w = (size * 7 / 100).max(2);
    let lx = x + (size * 34) / 100;
    let ly = y + (size * 68) / 100;
    let rx = x + (size * 65) / 100;
    let ry = y + (size * 60) / 100;
    let top_l = y + (size * 26) / 100;
    let top_r = y + (size * 20) / 100;

    // Subtle soft drop shadow behind notes
    fill_circle_aa(canvas, lx, ly + 1, note_r, Color::rgba(0, 0, 0, 65));
    fill_circle_aa(canvas, rx, ry + 1, note_r, Color::rgba(0, 0, 0, 65));

    // Stems + slanted top beam + note heads
    let thick = (size * 8 / 100).clamp(2, 6);
    draw_line_aa(canvas, lx + note_r - stem_w / 2, top_l, rx + note_r - stem_w / 2, top_r, thick * 10, Color::WHITE);
    canvas.fill_rect(lx + note_r - stem_w, top_l, stem_w, (ly - top_l).max(4), Color::WHITE);
    canvas.fill_rect(rx + note_r - stem_w, top_r, stem_w, (ry - top_r).max(4), Color::WHITE);
    fill_circle_aa(canvas, lx, ly, note_r, Color::WHITE);
    fill_circle_aa(canvas, rx, ry, note_r, Color::WHITE);
}

fn draw_craft_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_CRAFT_128, ICON_CRAFT_64, ICON_CRAFT_48, ICON_CRAFT_24]);
}

/// Oreo (máquinas virtuales): pantallas anidadas, una dentro de otra.
fn draw_oreo_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_OREO_128, ICON_OREO_64, ICON_OREO_48, ICON_OREO_24]);
}

/// Draws the 48x48 supersampled Launchpad Dock icon.
pub fn draw_launchpad_icon(canvas: &mut Canvas, x: i32, y: i32) {
    canvas.blit_rgba(x, y, 48, 48, ICON_LAUNCHPAD_48);
}

/// Draws the 24x24 supersampled Launchpad icon (ideal for Spotlight rows).
pub fn draw_launchpad_icon_24(canvas: &mut Canvas, x: i32, y: i32) {
    canvas.blit_rgba(x, y, 24, 24, ICON_LAUNCHPAD_24);
}

/// Draws a 48x48 frosted brushed-aluminum & glass Trash icon (empty or full).
pub fn draw_trash_icon(canvas: &mut Canvas, x: i32, y: i32, full: bool) {
    // 1. Multi-layer ambient drop shadow beneath the base
    fill_rounded_rect(canvas, x + 8, y + 42, 32, 5, 2, Color::rgba(0, 0, 0, 55));
    fill_rounded_rect(canvas, x + 11, y + 43, 26, 4, 2, Color::rgba(0, 0, 0, 90));

    let cx = x + 24;
    let rim_cy = y + 11;

    // 2. Back rim + deep smoked cylindrical interior opening
    for dy in -5..=3i32 {
        for dx in -18..=18i32 {
            // Outer rim ellipse: rx=17.5, ry=4.5 -> scaled by 100
            let outer = dx * dx * 100 / 306 + dy * dy * 100 / 20;
            if outer > 100 {
                continue;
            }
            let inner = dx * dx * 100 / 225 + dy * dy * 100 / 9;
            if inner <= 100 {
                // Dark hollow inside the bin (brighter on right due to ambient bounce)
                let grad = (((dx + 15).max(0) * 28) / 30) as u8;
                let inside = Color::rgb(42 + grad / 2, 48 + grad / 2, 60 + grad);
                canvas.put_pixel(cx + dx, rim_cy + dy, inside);
            } else if dy <= 0 {
                // Back metallic lip
                let t = (((dx + 18).max(0) * 255) / 36).min(255) as u8;
                let back_rim = Color::rgb(218, 224, 236).lerp(Color::rgb(138, 148, 166), t);
                canvas.put_pixel(cx + dx, rim_cy + dy, back_rim);
            }
        }
    }

    // 3. Crumpled papers & folded sheet peeking above the rim when Trash is full
    if full {
        let paper = Color::rgb(248, 250, 254);
        let warm_mid = Color::rgb(220, 226, 236);
        let shadow = Color::rgb(168, 178, 196);

        // Pale-blue folded document corner on the right
        for r in 0..10i32 {
            let py = y + 4 + r;
            let x0 = x + 26 + r / 3;
            let x1 = x + 36 - r / 5;
            if x1 > x0 {
                canvas.fill_rect(x0, py, x1 - x0, 1, if r < 2 { Color::WHITE } else { Color::rgb(206, 228, 252) });
            }
        }
        draw_line_aa(canvas, x + 28, y + 7, x + 33, y + 8, 11, Color::rgb(120, 168, 224));
        draw_line_aa(canvas, x + 28, y + 10, x + 33, y + 10, 11, Color::rgb(138, 180, 230));

        // Layered crumpled paper balls inside the bin mouth
        fill_circle_aa(canvas, x + 17, y + 11, 6, shadow);
        fill_circle_aa(canvas, x + 17, y + 10, 5, paper);
        fill_circle_aa(canvas, x + 28, y + 12, 6, shadow);
        fill_circle_aa(canvas, x + 28, y + 11, 5, warm_mid);
        fill_circle_aa(canvas, x + 22, y + 9, 6, shadow);
        fill_circle_aa(canvas, x + 22, y + 8, 5, paper);
        fill_circle_aa(canvas, x + 20, y + 13, 5, warm_mid);
        fill_circle_aa(canvas, x + 24, y + 13, 4, Color::WHITE);
        // Subtle fold creases for paper texture
        draw_line_aa(canvas, x + 14, y + 10, x + 19, y + 12, 11, shadow);
        draw_line_aa(canvas, x + 20, y + 7, x + 25, y + 10, 11, shadow);
        draw_line_aa(canvas, x + 26, y + 10, x + 30, y + 13, 11, shadow);
    }

    // 4. Tapered cylindrical frosted brushed-metal front body (y + 12 .. y + 43)
    let body_top = y + 12;
    let body_h = 31;
    for row in 0..body_h {
        let half_w = 17 - (row * 9) / (body_h * 2); // 17px at top -> 13px at bottom
        let span = (half_w * 2).max(1);
        let y_shade = ((row * 90) / body_h) as u8;
        let alpha = if full {
            // Frosted upper band lets crumpled paper hint through, solidifies downward
            (182 + (row * 68) / body_h).min(248) as u8
        } else {
            (218 + (row * 34) / body_h).min(252) as u8
        };

        for dx in -half_w..=half_w {
            let u = (((dx + half_w) * 255) / span) as u8;
            // Cylindrical brushed titanium / aluminum lighting profile
            let base = if u < 58 {
                let t = (u as u16 * 255 / 58) as u8;
                Color::rgb(194, 203, 218).lerp(Color::rgb(244, 248, 255), t)
            } else if u < 145 {
                let t = ((u - 58) as u16 * 255 / 87) as u8;
                Color::rgb(244, 248, 255).lerp(Color::rgb(154, 165, 184), t)
            } else if u < 228 {
                let t = ((u - 145) as u16 * 255 / 83) as u8;
                Color::rgb(154, 165, 184).lerp(Color::rgb(96, 106, 126), t)
            } else {
                let t = ((u - 228) as u16 * 255 / 27) as u8;
                Color::rgb(96, 106, 126).lerp(Color::rgb(158, 168, 188), t)
            };
            let shaded = base.lerp(Color::rgb(82, 90, 108), y_shade / 2);
            canvas.blend_pixel(cx + dx, body_top + row, shaded, alpha);
        }
    }

    // 5. Rounded brushed-metal bottom base lip (curves downward at center)
    for dx in -12..=12i32 {
        let arc = if dx.abs() < 6 { 2 } else if dx.abs() < 11 { 1 } else { 0 };
        for a in 0..=arc {
            let col = if a == arc { Color::rgb(94, 102, 120) } else { Color::rgb(176, 186, 204) };
            canvas.blend_pixel(cx + dx, body_top + body_h - 1 + a, col, 235);
        }
    }

    // 6. Five tactile 3D fluted grooves + specular ridge edges along taper
    let rib_offsets = [-10i32, -5, 0, 5, 10];
    for &ro in &rib_offsets {
        let top_x = cx + ro;
        let bot_x = cx + (ro * 76) / 100;
        draw_line_aa(canvas, top_x, body_top + 4, bot_x, body_top + body_h - 3, 12, Color::rgba(66, 74, 92, 150));
        draw_line_aa(canvas, top_x + 1, body_top + 4, bot_x + 1, body_top + body_h - 3, 10, Color::rgba(248, 251, 255, 130));
    }

    // Side metallic edge outlines
    draw_line_aa(canvas, cx - 17, body_top, cx - 13, body_top + body_h - 1, 16, Color::rgba(198, 208, 224, 210));
    draw_line_aa(canvas, cx + 17, body_top, cx + 13, body_top + body_h - 1, 16, Color::rgba(82, 92, 110, 220));

    // 7. Glossy 3D front rim lip (drawn last so it overlaps bottom of full papers cleanly)
    for dy in 0..=5i32 {
        for dx in -18..=18i32 {
            let outer = dx * dx * 100 / 324 + (dy - 1) * (dy - 1) * 100 / 20;
            let inner = dx * dx * 100 / 225 + (dy - 1) * (dy - 1) * 100 / 9;
            if outer <= 100 && (inner > 100 || dy >= 3) && dy >= 1 {
                let t = (((dx + 18) * 255) / 36).clamp(0, 255) as u8;
                let rim_c = if dy <= 2 {
                    Color::rgb(246, 249, 255).lerp(Color::rgb(176, 186, 204), t)
                } else if dy == 3 {
                    Color::rgb(212, 220, 234).lerp(Color::rgb(128, 138, 158), t)
                } else {
                    Color::rgb(112, 122, 142)
                };
                canvas.blend_pixel(cx + dx, rim_cy + dy, rim_c, 245);
            }
        }
    }
}

/// Draws an 18x18 sleek Trash glyph for sidebars and list rows.
pub fn draw_trash_icon_18(canvas: &mut Canvas, x: i32, y: i32, color: Color) {
    // Handle + lid
    fill_rounded_rect(canvas, x + 7, y + 1, 4, 2, 1, color);
    fill_rounded_rect(canvas, x + 2, y + 3, 14, 2, 1, color);
    // Soft translucent bin fill
    for row in 0..10i32 {
        let inset = if row >= 6 { 1 } else { 0 };
        canvas.fill_rect_alpha(x + 4 + inset, y + 6 + row, 10 - inset * 2, 1, color.with_alpha(38));
    }
    // Tapered outer bin contour + bottom lip
    draw_line_aa(canvas, x + 4, y + 6, x + 5, y + 15, 16, color);
    draw_line_aa(canvas, x + 14, y + 6, x + 13, y + 15, 16, color);
    fill_rounded_rect(canvas, x + 5, y + 15, 8, 2, 1, color);
    // Two interior flute ribs
    draw_line_aa(canvas, x + 7, y + 8, x + 7, y + 14, 15, color.with_alpha(200));
    draw_line_aa(canvas, x + 11, y + 8, x + 11, y + 14, 15, color.with_alpha(200));
}

/// Draws an 18x18 PNG image thumbnail icon for Explorer.
pub fn draw_image_icon_18(canvas: &mut Canvas, x: i32, y: i32) {
    fill_rounded_rect(canvas, x + 1, y + 2, 16, 14, 3, Color::rgb(240, 245, 255));
    fill_rounded_rect_vgradient(
        canvas,
        x + 2,
        y + 3,
        14,
        12,
        2,
        Color::rgb(56, 189, 248),
        Color::rgb(37, 99, 235),
    );
    fill_circle_aa(canvas, x + 12, y + 6, 2, Color::rgb(253, 224, 71));
    fill_rounded_rect(canvas, x + 3, y + 10, 12, 5, 1, Color::rgb(22, 163, 74));
    stroke_rounded_rect(canvas, x + 1, y + 2, 16, 14, 3, Color::rgba(15, 23, 42, 120));
}

/// Draws an 18x18 `.orp` / `.orbytpackage` app bundle icon for Explorer.
pub fn draw_orp_icon_18(canvas: &mut Canvas, x: i32, y: i32) {
    fill_rounded_rect_vgradient(
        canvas,
        x + 2,
        y + 1,
        14,
        16,
        3,
        Color::rgb(139, 92, 246),
        Color::rgb(59, 130, 246),
    );
    fill_rounded_rect(canvas, x + 5, y + 6, 8, 6, 2, Color::rgba(255, 255, 255, 220));
    canvas.fill_rect(x + 8, y + 3, 2, 12, Color::rgba(99, 102, 241, 200));
    stroke_rounded_rect(canvas, x + 2, y + 1, 14, 16, 3, Color::rgba(255, 255, 255, 110));
}

/// Draws a generic `.orp` app icon fallback at any square size (24, 48, 64).
pub fn draw_orp_default_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas,
        x,
        y,
        size,
        size,
        rad,
        Color::rgb(99, 102, 241),
        Color::rgb(168, 85, 247),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 80));
    let bw = (size * 50) / 100;
    let bx = x + (size - bw) / 2;
    let by = y + (size - bw) / 2;
    fill_rounded_rect(canvas, bx, by, bw, bw, (bw / 5).max(2), Color::rgba(255, 255, 255, 230));
    canvas.fill_rect(bx + bw / 2 - 1, by + 2, 2, bw - 4, Color::rgb(109, 40, 217));
    canvas.fill_rect(bx + 2, by + bw / 2 - 1, bw - 4, 2, Color::rgb(109, 40, 217));
}

/// Draws a 48x48 supersampled macOS desktop icon (Drive, Folder, File, Code).
pub fn draw_desktop_icon(canvas: &mut Canvas, x: i32, y: i32, kind: DesktopIconKind) {
    let data = match kind {
        DesktopIconKind::Drive => ICON_DRIVE_48,
        DesktopIconKind::Folder => ICON_FOLDER_48,
        DesktopIconKind::File => ICON_FILE_48,
        DesktopIconKind::Code => ICON_CODE_48,
        DesktopIconKind::App(k) => {
            draw_app_icon(canvas, x, y, k);
            return;
        }
    };
    canvas.blit_rgba(x, y, 48, 48, data);
}

/// Draws an 18x18 supersampled Finder / Spotlight item icon.
pub fn draw_finder_icon_18(canvas: &mut Canvas, x: i32, y: i32, is_dir: bool, is_code: bool) {
    let data = if is_dir {
        ICON_FOLDER_18
    } else if is_code {
        ICON_CODE_18
    } else {
        ICON_FILE_18
    };
    canvas.blit_rgba(x, y, 18, 18, data);
}

/// Draws a minimalist 14x14 magnifying glass icon (Spotlight).
pub fn draw_search_icon(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    let r = 4 * 16 + 4;
    crate::shapes::stroke_circle_subpixel(canvas, (cx - 1) * 16 + 8, (cy - 1) * 16 + 8, r, 11, color);
    draw_line_aa(canvas, cx + 2, cy + 2, cx + 6, cy + 6, 22, color);
}

/// Draws a minimalist sun/moon theme icon at `(cx, cy)`.
pub fn draw_theme_icon(canvas: &mut Canvas, cx: i32, cy: i32, is_dark: bool, color: Color) {
    if is_dark {
        fill_circle_aa(canvas, cx, cy, 5, color);
        fill_circle_aa(canvas, cx + 3, cy - 2, 4, Color::rgb(28, 32, 44));
    } else {
        fill_circle_aa(canvas, cx, cy, 3, color);
        for &(dx, dy) in &[(0, -6), (0, 6), (-6, 0), (6, 0), (-4, -4), (4, -4), (-4, 4), (4, 4)] {
            canvas.put_pixel(cx + dx, cy + dy, color);
        }
    }
}

/// Draws a clean 14x12 folder icon (fallback).
pub fn draw_folder_icon(canvas: &mut Canvas, x: i32, y: i32, color: Color) {
    fill_rounded_rect(canvas, x, y, 7, 4, 1, color);
    fill_rounded_rect(canvas, x, y + 2, 15, 10, 2, color);
    canvas.fill_rect(x + 1, y + 4, 13, 1, Color::rgba(255, 255, 255, 65));
}

/// Draws a clean 12x14 document icon (fallback).
pub fn draw_file_icon(canvas: &mut Canvas, x: i32, y: i32, fill: Color, border: Color) {
    fill_rounded_rect(canvas, x + 2, y, 11, 13, 2, fill);
    stroke_rounded_rect(canvas, x + 2, y, 11, 13, 2, border);
    canvas.fill_rect(x + 4, y + 4, 7, 1, border);
    canvas.fill_rect(x + 4, y + 7, 6, 1, border);
    canvas.fill_rect(x + 4, y + 10, 4, 1, border);
}

/// Draws a minimalist 14x14 Wi-Fi signal icon centered at `(cx, cy)`.
pub fn draw_wifi_icon(canvas: &mut Canvas, cx: i32, cy: i32, connected: bool, color: Color) {
    let col = if connected { color } else { color.mul_alpha(120) };
    let oy = cy + 4;
    fill_circle_subpixel(canvas, cx * 16 + 8, oy * 16 + 8, 22, col);

    for py in (cy - 6)..=(oy - 1) {
        let dy = (oy - py) as i64;
        for px in (cx - 7)..=(cx + 7) {
            let dx = (px - cx) as i64;
            if dx.abs() * 8 > dy * 11 {
                continue;
            }
            let d16 = isqrt_u64(((dx * dx + dy * dy) * 256) as u64) as i64;
            for &r16 in &[56i64, 98, 140] {
                let diff = (d16 - r16).abs();
                if diff < 12 {
                    let cov = (((12 - diff) * 255) / 12).min(255) as u8;
                    canvas.blend_pixel(px, py, col, cov);
                }
            }
        }
    }

    if !connected {
        draw_line_aa(canvas, cx - 5, cy - 5, cx + 5, cy + 5, 18, color);
    }
}

/// Draws a minimalist geometric Bluetooth rune centered at `(cx, cy)`.
pub fn draw_bluetooth_icon(canvas: &mut Canvas, cx: i32, cy: i32, enabled: bool, color: Color) {
    let col = if enabled { color } else { color.mul_alpha(115) };
    draw_line_aa(canvas, cx, cy - 5, cx, cy + 5, 18, col);
    draw_line_aa(canvas, cx, cy - 5, cx + 4, cy - 2, 16, col);
    draw_line_aa(canvas, cx + 4, cy - 2, cx - 3, cy + 3, 16, col);
    draw_line_aa(canvas, cx - 3, cy - 3, cx + 4, cy + 2, 16, col);
    draw_line_aa(canvas, cx + 4, cy + 2, cx, cy + 5, 16, col);
}

/// Draws a minimalist speaker + sound waves icon centered at `(cx, cy)`.
pub fn draw_volume_icon(canvas: &mut Canvas, cx: i32, cy: i32, volume: u8, muted: bool, color: Color) {
    let col = if muted || volume == 0 {
        color.mul_alpha(145)
    } else {
        color
    };
    canvas.fill_rect(cx - 6, cy - 2, 3, 5, col);
    for dx in 0..=3i32 {
        let half_h = 2 + dx;
        canvas.fill_rect(cx - 3 + dx, cy - half_h, 1, half_h * 2 + 1, col);
    }

    if muted || volume == 0 {
        draw_line_aa(canvas, cx + 2, cy - 2, cx + 6, cy + 2, 18, col);
        draw_line_aa(canvas, cx + 2, cy + 2, cx + 6, cy - 2, 18, col);
    } else {
        canvas.push_clip(Rect::new(cx + 1, cy - 6, 7, 13));
        stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 56, 9, color);
        if volume > 50 {
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 92, 9, color);
        }
        canvas.pop_clip();
    }
}

/// Draws an anti-aliased macOS-style vector Camera app icon at `(x, y)` with side length `size`.
pub fn draw_camera_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_CAMERA_128, ICON_CAMERA_64, ICON_CAMERA_48, ICON_CAMERA_24]);
}

/// Draws a crisp anti-aliased PassKit security badge icon featuring a silver padlock
/// and a golden key over a royal-blue (or amber warning) rounded squircle medallion.
pub fn draw_passkit_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32, warning: bool) {
    let s = size.max(20);
    let px = |num: i32| (num * s + 24) / 48;
    let r = (s * 12 / 48).max(4);

    let (c_top, c_bot, hole_col) = if warning {
        (
            Color::rgb(245, 158, 11),
            Color::rgb(194, 65, 12),
            Color::rgb(208, 92, 12),
        )
    } else {
        (
            Color::rgb(59, 130, 246),
            Color::rgb(55, 48, 163),
            Color::rgb(56, 78, 185),
        )
    };

    // 1. Medallion backdrop with gloss & crisp border
    fill_rounded_rect_vgradient(canvas, x, y, s, s, r, c_top, c_bot);
    fill_rounded_rect(
        canvas,
        x + 2,
        y + 2,
        (s - 4).max(4),
        (s / 3).max(4),
        (r - 2).max(2),
        Color::rgba(255, 255, 255, 52),
    );
    stroke_rounded_rect(canvas, x, y, s, s, r, Color::rgba(255, 255, 255, 125));

    // 2. Silver/white padlock positioned top-left inside medallion
    let lw = px(18).max(8);
    let lh = px(14).max(7);
    let lx = x + px(10);
    let ly = y + px(16);
    let sh_cx = lx + lw / 2;
    let sh_cy = ly;
    let sh_r = px(6).max(3);

    // Padlock shackle arch (upper semicircle clipped smoothly above body)
    canvas.push_clip(Rect::new(lx, y + px(4), lw, (ly - (y + px(4)) + 2).max(4)));
    stroke_circle_subpixel(
        canvas,
        sh_cx * 16 + 8,
        sh_cy * 16 + 8,
        sh_r * 16,
        px(16).max(10),
        Color::rgb(236, 244, 255),
    );
    canvas.pop_clip();
    let leg_w = px(2).max(1);
    canvas.fill_rect(sh_cx - sh_r - leg_w / 2, sh_cy - 1, leg_w, 3, Color::rgb(236, 244, 255));
    canvas.fill_rect(sh_cx + sh_r - leg_w / 2, sh_cy - 1, leg_w, 3, Color::rgb(236, 244, 255));

    // Padlock body shadow + silver body + keyhole
    let lr = px(3).max(2);
    fill_rounded_rect(canvas, lx, ly + 2, lw, lh, lr, Color::rgba(0, 0, 0, 72));
    fill_rounded_rect_vgradient(
        canvas,
        lx,
        ly,
        lw,
        lh,
        lr,
        Color::rgb(252, 254, 255),
        Color::rgb(202, 214, 232),
    );
    stroke_rounded_rect(canvas, lx, ly, lw, lh, lr, Color::rgba(255, 255, 255, 150));
    fill_circle_aa(canvas, sh_cx, ly + lh / 2 - 1, px(2).max(1), Color::rgb(30, 41, 59));
    canvas.fill_rect(sh_cx - 1, ly + lh / 2, 2, px(4).max(2), Color::rgb(30, 41, 59));

    // 3. Golden key overlapping bottom-right for clear PassKit keychain look
    let kbx = x + px(24);
    let kby = y + px(33);
    let kbr = px(6).max(3);
    let blade_x = kbx + kbr - 2;
    let blade_w = (x + s - px(7) - blade_x).max(6);
    let blade_h = px(4).max(2);

    // Subtle key drop shadow
    fill_circle_aa(canvas, kbx, kby + 2, kbr + 1, Color::rgba(0, 0, 0, 90));
    fill_rounded_rect(canvas, blade_x, kby - blade_h / 2 + 2, blade_w + 1, blade_h, 2, Color::rgba(0, 0, 0, 85));
    canvas.fill_rect(blade_x + blade_w - px(5), kby + 2, 2, px(4).max(2), Color::rgba(0, 0, 0, 80));
    canvas.fill_rect(blade_x + blade_w - 2, kby + 2, 2, px(5).max(3), Color::rgba(0, 0, 0, 80));

    // Golden bow, shaft, teeth, highlight & bow hole cutout
    fill_circle_aa(canvas, kbx, kby, kbr, Color::rgb(250, 204, 21));
    stroke_circle_subpixel(
        canvas,
        kbx * 16 + 8,
        kby * 16 + 8,
        kbr * 16,
        9,
        Color::rgb(254, 249, 195),
    );
    fill_rounded_rect_vgradient(
        canvas,
        blade_x,
        kby - blade_h / 2,
        blade_w,
        blade_h,
        2,
        Color::rgb(254, 240, 138),
        Color::rgb(202, 138, 4),
    );
    canvas.fill_rect(blade_x + blade_w - px(5), kby + blade_h / 2 - 1, 2, px(4).max(2), Color::rgb(234, 179, 8));
    canvas.fill_rect(blade_x + blade_w - 2, kby + blade_h / 2 - 1, 2, px(5).max(3), Color::rgb(250, 204, 21));
    fill_circle_aa(canvas, kbx, kby, px(2).max(1), hole_col);
}

fn draw_paint_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_PAINT_128, ICON_PAINT_64, ICON_PAINT_48, ICON_PAINT_24]);
}

fn draw_vault_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_VAULT_128, ICON_VAULT_64, ICON_VAULT_48, ICON_VAULT_24]);
}

fn draw_diskutil_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_DISKUTIL_128, ICON_DISKUTIL_64, ICON_DISKUTIL_48, ICON_DISKUTIL_24]);
}

fn draw_translatekit_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_TRANSLATEKIT_128, ICON_TRANSLATEKIT_64, ICON_TRANSLATEKIT_48, ICON_TRANSLATEKIT_24]);
}

/// Chromium (runs through TranslateKit/Soli): the three-part blue Chromium wheel on a light
/// tile, with a small TranslateKit tile in the top-right corner like a notification badge.
fn draw_chromium_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_CHROMIUM_128, ICON_CHROMIUM_64, ICON_CHROMIUM_48, ICON_CHROMIUM_24]);
}

fn draw_messages_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_MESSAGES_128, ICON_MESSAGES_64, ICON_MESSAGES_48, ICON_MESSAGES_24]);
}

/// OrbytDrop: ondas concéntricas sobre azul.
fn draw_orbytdrop_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_ORBYTDROP_128, ICON_ORBYTDROP_64, ICON_ORBYTDROP_48, ICON_ORBYTDROP_24]);
}

/// Copias de seguridad: reloj dentro de una flecha circular.
fn draw_backup_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_BACKUP_128, ICON_BACKUP_64, ICON_BACKUP_48, ICON_BACKUP_24]);
}

/// Tiempo: sol tras una nube sobre cielo azul.
/// PDFer: hoja blanca con esquina doblada y banda roja sobre fondo rojo.
pub fn draw_pdfer_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_PDFER_128, ICON_PDFER_64, ICON_PDFER_48, ICON_PDFER_24]);
}

fn draw_weather_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    draw_bitmap_app_icon(canvas, x, y, size, &[ICON_WEATHER_128, ICON_WEATHER_64, ICON_WEATHER_48, ICON_WEATHER_24]);
}

/// Draws a crisp macOS-style black pointer cursor with a 1px white outline.
pub fn draw_cursor(canvas: &mut Canvas, x: i32, y: i32) {
    #[rustfmt::skip]
    const CURSOR: [&[u8]; 17] = [
        b"W...........",
        b"WW..........",
        b"WBW.........",
        b"WBBW........",
        b"WBBBW.......",
        b"WBBBBW......",
        b"WBBBBBW.....",
        b"WBBBBBBW....",
        b"WBBBBBBBW...",
        b"WBBBBBBBBW..",
        b"WBBBBWWWWW..",
        b"WBBWBW......",
        b"WBW.WBW.....",
        b"WW..WBW.....",
        b"W....WBW....",
        b".....WBW....",
        b"......WW....",
    ];

    for (dy, row) in CURSOR.iter().enumerate() {
        for (dx, &ch) in row.iter().enumerate() {
            let px = x + dx as i32;
            let py = y + dy as i32;
            match ch {
                b'W' => {
                    canvas.blend_pixel(px + 1, py + 1, Color::BLACK, 75);
                    canvas.put_pixel(px, py, Color::WHITE);
                }
                b'B' => {
                    canvas.put_pixel(px, py, Color::rgb(18, 20, 24));
                }
                _ => {}
            }
        }
    }
}

/// Draws a pre-rendered (supersampled) app icon. `set` holds the 128, 64, 48 and 24 px
/// RGBA versions; other sizes are area-averaged from the next larger one.
fn draw_bitmap_app_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32, set: &[&[u8]; 4]) {
    const SIZES: [i32; 4] = [128, 64, 48, 24];
    if size <= 0 {
        return;
    }
    if let Some(i) = SIZES.iter().position(|&s| s == size) {
        canvas.blit_rgba(x, y, size, size, set[i]);
        return;
    }
    // Smallest version that is still at least as big as the target (or the largest one).
    let i = SIZES.iter().rposition(|&s| s >= size).unwrap_or(0);
    let src = set[i];
    let sw = SIZES[i] as usize;
    let d = size as usize;
    let mut out = alloc::vec![0u8; d * d * 4];
    for dy in 0..d {
        let y0 = dy * sw / d;
        let y1 = ((dy + 1) * sw / d).max(y0 + 1).min(sw);
        for dx in 0..d {
            let x0 = dx * sw / d;
            let x1 = ((dx + 1) * sw / d).max(x0 + 1).min(sw);
            let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let o = (sy * sw + sx) * 4;
                    let pa = src[o + 3] as u32;
                    r += src[o] as u32 * pa;
                    g += src[o + 1] as u32 * pa;
                    b += src[o + 2] as u32 * pa;
                    a += pa;
                    n += 1;
                }
            }
            let o = (dy * d + dx) * 4;
            if a > 0 {
                out[o] = (r / a) as u8;
                out[o + 1] = (g / a) as u8;
                out[o + 2] = (b / a) as u8;
                out[o + 3] = (a / n.max(1)) as u8;
            }
        }
    }
    canvas.blit_rgba(x, y, size, size, &out);
}

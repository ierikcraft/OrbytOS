use crate::icon_data::{
    ICON_BROWSER_24, ICON_BROWSER_48, ICON_BROWSER_64, ICON_CALCULATOR_24, ICON_CALCULATOR_48,
    ICON_CALCULATOR_64, ICON_CALENDAR_24, ICON_CALENDAR_48, ICON_CALENDAR_64, ICON_CLOCK_24,
    ICON_CLOCK_48, ICON_CLOCK_64, ICON_CODE_18, ICON_CODE_48, ICON_CONVERTER_24,
    ICON_CONVERTER_48, ICON_CONVERTER_64, ICON_DOLPHIN_24, ICON_DOLPHIN_48, ICON_DOLPHIN_64,
    ICON_DRIVE_48, ICON_EXPLORER_24, ICON_EXPLORER_48, ICON_EXPLORER_64, ICON_FILE_18,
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

fn draw_procedural_app_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32, kind: AppIconKind) -> bool {
    match kind {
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
        AppIconKind::Terminal => ICON_TERMINAL_64,
        AppIconKind::Notes => ICON_NOTES_64,
        AppIconKind::Calendar => ICON_CALENDAR_64,
        AppIconKind::Clock => ICON_CLOCK_64,
        AppIconKind::Tasks => ICON_TASKS_64,
        AppIconKind::Converter => ICON_CONVERTER_64,
        AppIconKind::Calculator => ICON_CALCULATOR_64,
        AppIconKind::ActivityMonitor => ICON_MONITOR_64,
        AppIconKind::Settings => ICON_SETTINGS_64,
        AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror => unreachable!(),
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
        AppIconKind::Terminal => ICON_TERMINAL_48,
        AppIconKind::Notes => ICON_NOTES_48,
        AppIconKind::Calendar => ICON_CALENDAR_48,
        AppIconKind::Clock => ICON_CLOCK_48,
        AppIconKind::Tasks => ICON_TASKS_48,
        AppIconKind::Converter => ICON_CONVERTER_48,
        AppIconKind::Calculator => ICON_CALCULATOR_48,
        AppIconKind::ActivityMonitor => ICON_MONITOR_48,
        AppIconKind::Settings => ICON_SETTINGS_48,
        AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror => unreachable!(),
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
        AppIconKind::Terminal => ICON_TERMINAL_24,
        AppIconKind::Notes => ICON_NOTES_24,
        AppIconKind::Calendar => ICON_CALENDAR_24,
        AppIconKind::Clock => ICON_CLOCK_24,
        AppIconKind::Tasks => ICON_TASKS_24,
        AppIconKind::Converter => ICON_CONVERTER_24,
        AppIconKind::Calculator => ICON_CALCULATOR_24,
        AppIconKind::ActivityMonitor => ICON_MONITOR_24,
        AppIconKind::Settings => ICON_SETTINGS_24,
        AppIconKind::Craft
        | AppIconKind::PostIts
        | AppIconKind::Photos
        | AppIconKind::LookIn
        | AppIconKind::Audiox
        | AppIconKind::Oreo
        | AppIconKind::PhoneMirror => unreachable!(),
    };
    canvas.blit_rgba(x, y, 24, 24, data);
}

fn draw_postits_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas, x, y, size, size, rad,
        Color::rgb(46, 52, 68), Color::rgb(28, 32, 44),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 55));

    let note_w = (size * 52) / 100;
    let note_h = (size * 50) / 100;
    let nr = (size * 8) / 100;

    // Pale sky-blue background sticky note
    let bx = x + (size * 11) / 100;
    let by = y + (size * 12) / 100;
    fill_rounded_rect(canvas, bx, by, note_w, note_h, nr, Color::rgb(125, 211, 252));
    fill_rounded_rect(canvas, bx, by, note_w, (note_h / 4).max(3), nr, Color::rgb(56, 189, 248));

    // Coral pink middle sticky note
    let px = x + (size * 34) / 100;
    let py = y + (size * 18) / 100;
    fill_rounded_rect(canvas, px - 1, py + 1, note_w, note_h, nr, Color::rgba(0, 0, 0, 55));
    fill_rounded_rect(canvas, px, py, note_w, note_h, nr, Color::rgb(249, 168, 212));
    fill_rounded_rect(canvas, px, py, note_w, (note_h / 4).max(3), nr, Color::rgb(244, 114, 182));

    // Front sunny yellow Post-it with dog-ear corner & ruled ink lines
    let fx = x + (size * 20) / 100;
    let fy = y + (size * 34) / 100;
    let fw = (size * 56) / 100;
    let fh = (size * 52) / 100;
    fill_rounded_rect(canvas, fx - 1, fy + 2, fw, fh, nr, Color::rgba(0, 0, 0, 70));
    fill_rounded_rect(canvas, fx, fy, fw, fh, nr, Color::rgb(254, 240, 138));
    fill_rounded_rect(canvas, fx, fy, fw, (fh / 4).max(3), nr, Color::rgb(250, 204, 21));

    let fold = (size * 13) / 100;
    let fex = fx + fw - fold;
    let fey = fy + fh - fold;
    for dy in 0..fold {
        canvas.fill_rect(fex + dy, fey + dy, fold - dy, 1, Color::rgb(234, 179, 8));
        if dy > 0 {
            canvas.fill_rect(fex, fey + dy, dy, 1, Color::rgb(254, 249, 195));
        }
    }

    if size >= 24 {
        let lw = (fw * 64) / 100;
        let lx = fx + (fw * 14) / 100;
        let ly1 = fy + (fh * 44) / 100;
        let ly2 = fy + (fh * 66) / 100;
        canvas.fill_rect_alpha(lx, ly1, lw, (size / 24).max(1), Color::rgba(133, 77, 14, 135));
        canvas.fill_rect_alpha(lx, ly2, (lw * 7) / 10, (size / 24).max(1), Color::rgba(133, 77, 14, 110));
    }
}

fn draw_photos_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas, x, y, size, size, rad,
        Color::rgb(252, 253, 255), Color::rgb(236, 240, 246),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(0, 0, 0, 38));

    let cx = x + size / 2;
    let cy = y + size / 2;
    let pr = ((size * 13) / 100).max(3);
    let dist = (size * 22) / 100;
    let diag = (dist * 71) / 100;

    let petals: [(i32, i32, Color); 8] = [
        (0, -dist, Color::rgba(255, 69, 58, 215)),
        (diag, -diag, Color::rgba(255, 149, 0, 215)),
        (dist, 0, Color::rgba(255, 204, 0, 215)),
        (diag, diag, Color::rgba(52, 199, 89, 215)),
        (0, dist, Color::rgba(48, 176, 199, 215)),
        (-diag, diag, Color::rgba(0, 122, 255, 215)),
        (-dist, 0, Color::rgba(88, 86, 214, 215)),
        (-diag, -diag, Color::rgba(175, 82, 222, 215)),
    ];
    for &(dx, dy, col) in &petals {
        fill_circle_aa(canvas, cx + dx, cy + dy, pr, col);
    }
    fill_circle_aa(canvas, cx, cy, (pr / 2).max(2), Color::WHITE);
}

fn draw_lookin_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas, x, y, size, size, rad,
        Color::rgb(30, 27, 75), Color::rgb(91, 33, 182),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 72));

    let cx = x + size / 2;
    let cy = y + size / 2 + (size / 24);
    let outer_r = (size * 30) / 100;
    let mid_r = (size * 20) / 100;
    let core_r = (size * 11) / 100;

    fill_circle_aa(canvas, cx, cy, outer_r, Color::rgb(56, 189, 248));
    fill_circle_aa(canvas, cx, cy, (outer_r * 86) / 100, Color::rgb(17, 24, 39));
    fill_circle_aa(canvas, cx, cy, mid_r, Color::rgb(139, 92, 246));
    fill_circle_aa(canvas, cx, cy, core_r, Color::rgb(15, 23, 42));

    fill_circle_aa(
        canvas,
        cx - (core_r / 2).max(1),
        cy - (core_r / 2).max(1),
        (size / 14).max(1),
        Color::rgba(224, 242, 254, 235),
    );

    let wx = x + (size * 72) / 100;
    let wy = y + (size * 24) / 100;
    fill_circle_aa(canvas, wx, wy, (size / 16).max(2), Color::rgb(52, 211, 153));
    if size >= 24 {
        let a1 = (size * 14) / 100;
        let thick = (size * 3).clamp(14, 28);
        draw_line_aa(canvas, wx - a1, wy - 2, wx + 2, wy + a1, thick, Color::rgba(52, 211, 153, 175));
    }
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
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas,
        x,
        y,
        size,
        size,
        rad,
        Color::rgb(37, 99, 235),
        Color::rgb(14, 165, 233),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 75));
    // Blueprint grid lines
    let step = (size / 4).max(4);
    for g in (step..size).step_by(step as usize) {
        canvas.fill_rect_alpha(x + g, y + 3, 1, size - 6, Color::rgba(255, 255, 255, 28));
        canvas.fill_rect_alpha(x + 3, y + g, size - 6, 1, Color::rgba(255, 255, 255, 28));
    }
    // Crisp white < / > code emblem + accent dot
    let cy = y + size / 2;
    let cx = x + size / 2;
    let d = (size * 22) / 100;
    let arm = (size * 14) / 100;
    let thick = (size * 4).clamp(16, 42);
    // Left '<'
    draw_line_aa(canvas, cx - d, cy, cx - d + arm, cy - arm, thick, Color::WHITE);
    draw_line_aa(canvas, cx - d, cy, cx - d + arm, cy + arm, thick, Color::WHITE);
    // Right '>'
    draw_line_aa(canvas, cx + d, cy, cx + d - arm, cy - arm, thick, Color::WHITE);
    draw_line_aa(canvas, cx + d, cy, cx + d - arm, cy + arm, thick, Color::WHITE);
    // Slash '/'
    draw_line_aa(canvas, cx - 2, cy + arm, cx + 2, cy - arm, thick, Color::rgb(186, 230, 253));
}

/// Oreo (máquinas virtuales): pantallas anidadas, una dentro de otra.
fn draw_oreo_icon(canvas: &mut Canvas, x: i32, y: i32, size: i32) {
    let rad = (size * 22) / 100;
    fill_rounded_rect_vgradient(
        canvas,
        x,
        y,
        size,
        size,
        rad,
        Color::rgb(79, 70, 229),
        Color::rgb(147, 51, 234),
    );
    stroke_rounded_rect(canvas, x, y, size, size, rad, Color::rgba(255, 255, 255, 75));
    // Three nested screens = an OS running inside an OS.
    let mut fx = x + (size * 16) / 100;
    let mut fy = y + (size * 20) / 100;
    let mut fw = (size * 68) / 100;
    let mut fh = (size * 50) / 100;
    let inset = (size * 9) / 100;
    let fills = [
        Color::rgba(15, 10, 45, 150),
        Color::rgba(255, 255, 255, 60),
        Color::rgb(255, 255, 255),
    ];
    for (i, fill) in fills.iter().enumerate() {
        let r = ((size * (7 - i as i32 * 2)) / 100).max(1);
        fill_rounded_rect(canvas, fx, fy, fw, fh, r, *fill);
        if i < 2 {
            stroke_rounded_rect(canvas, fx, fy, fw, fh, r, Color::rgba(255, 255, 255, 210));
        }
        fx += inset;
        fy += (inset * 3) / 4;
        fw -= inset * 2;
        fh -= (inset * 3) / 2;
    }
    // Monitor stand
    let sw = (size * 22) / 100;
    let sy = y + (size * 20) / 100 + (size * 50) / 100;
    fill_rounded_rect(canvas, x + size / 2 - 1 - size / 50, sy, (size / 25).max(2), (size * 8) / 100, 1, Color::rgba(255, 255, 255, 210));
    fill_rounded_rect(canvas, x + (size - sw) / 2, sy + (size * 8) / 100, sw, (size / 20).max(2), 1, Color::rgba(255, 255, 255, 210));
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
    let s = size.max(16);
    let px = |num: i32| (num * s + 32) / 64;
    let r = (s * 14 / 64).max(4);

    // 1. Brushed silver-titanium squircle tile + top gloss + rim
    fill_rounded_rect_vgradient(
        canvas,
        x,
        y,
        s,
        s,
        r,
        Color::rgb(238, 242, 249),
        Color::rgb(174, 184, 200),
    );
    fill_rounded_rect(
        canvas,
        x + 2,
        y + 2,
        (s - 4).max(4),
        (s / 3).max(4),
        (r - 2).max(2),
        Color::rgba(255, 255, 255, 58),
    );
    stroke_rounded_rect(canvas, x, y, s, s, r, Color::rgba(255, 255, 255, 135));

    // 2. Graphite camera chassis with top viewfinder prism & shutter button
    let bx = x + px(9);
    let bw = (s - px(18)).max(8);
    let by = y + px(21);
    let bh = px(28).max(8);
    let br = px(6).max(2);

    let hx = x + px(21);
    let hw = px(22).max(6);
    let hy = y + px(15);
    let hh = px(10).max(4);
    fill_rounded_rect_vgradient(
        canvas,
        hx,
        hy,
        hw,
        hh,
        px(4).max(2),
        Color::rgb(72, 80, 96),
        Color::rgb(34, 40, 52),
    );
    fill_rounded_rect(
        canvas,
        bx + px(5),
        by - px(3).max(1),
        px(7).max(2),
        px(4).max(2),
        2,
        Color::rgb(200, 208, 222),
    );

    fill_rounded_rect(canvas, bx, by + px(2).max(1), bw, bh, br, Color::rgba(0, 0, 0, 55));
    fill_rounded_rect_vgradient(
        canvas,
        bx,
        by,
        bw,
        bh,
        br,
        Color::rgb(62, 68, 82),
        Color::rgb(24, 28, 38),
    );
    stroke_rounded_rect(canvas, bx, by, bw, bh, br, Color::rgba(255, 255, 255, 45));

    // Flash / indicator pill on top-right of body
    fill_circle_aa(
        canvas,
        bx + bw - px(6).max(2),
        by + px(6).max(2),
        px(2).max(1),
        Color::rgb(253, 224, 71),
    );

    // 3. Multi-layered 3D optical lens
    let cx = x + s / 2;
    let cy = by + bh / 2 + px(1);
    let r_bezel = px(13).max(5);
    let r_barrel = px(11).max(4);
    let r_ring = px(9).max(3);
    let r_glass = px(8).max(3);
    let r_pupil = px(4).max(2);

    fill_circle_aa(canvas, cx, cy, r_bezel, Color::rgb(208, 216, 228));
    stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, r_bezel * 16, 10, Color::rgba(255, 255, 255, 145));
    fill_circle_aa(canvas, cx, cy, r_barrel, Color::rgb(20, 24, 34));
    fill_circle_aa(canvas, cx, cy, r_ring, Color::rgb(48, 60, 84));
    fill_circle_aa(canvas, cx, cy, r_glass, Color::rgb(16, 52, 128));
    fill_circle_aa(
        canvas,
        cx + px(2),
        cy + px(2),
        px(5).max(2),
        Color::rgba(56, 189, 248, 115),
    );
    fill_circle_aa(
        canvas,
        cx - px(1),
        cy - px(1),
        px(5).max(2),
        Color::rgba(139, 92, 246, 85),
    );
    fill_circle_aa(canvas, cx, cy, r_pupil, Color::rgb(8, 14, 28));
    fill_circle_aa(
        canvas,
        cx - px(3).max(1),
        cy - px(3).max(1),
        px(2).max(1),
        Color::rgba(255, 255, 255, 215),
    );
    if s >= 36 {
        fill_circle_aa(
            canvas,
            cx + px(2),
            cy + px(2),
            1,
            Color::rgba(125, 211, 252, 190),
        );
    }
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

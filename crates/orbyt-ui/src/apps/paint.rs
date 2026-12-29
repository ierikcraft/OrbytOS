//! Dibujo / Paint Studio — studio de dibujo e imagen con 16 herramientas, simetría, opacidad y filtros.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa, fill_rounded_rect, isqrt_u64, stroke_circle_subpixel,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, rtc, timer};

use crate::apps::shell::{fcos, fsin};
use crate::apps::{AppAction, AppId};
use crate::i18n;
use crate::notifications;
use crate::osd;
use crate::prefs;
use crate::theme::{Theme, ThemeMode};
use crate::widgets::{self, ButtonStyle};

const IMG_W: i32 = 600;
const IMG_H: i32 = 400;
const MAX_UNDO: usize = 12;
const SIDEBAR_W: i32 = 186;
const TOOLBAR_H: i32 = 44;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintTool {
    Brush,
    Spray,
    Calligraphy,
    Rainbow,
    Mirror,
    Blur,
    Eraser,
    Fill,
    Line,
    Arrow,
    Rect,
    FilledRect,
    Circle,
    FilledCircle,
    Star,
    Eyedropper,
}

impl PaintTool {
    const ALL: [PaintTool; 16] = [
        PaintTool::Brush,
        PaintTool::Spray,
        PaintTool::Calligraphy,
        PaintTool::Rainbow,
        PaintTool::Mirror,
        PaintTool::Blur,
        PaintTool::Eraser,
        PaintTool::Fill,
        PaintTool::Line,
        PaintTool::Arrow,
        PaintTool::Rect,
        PaintTool::FilledRect,
        PaintTool::Circle,
        PaintTool::FilledCircle,
        PaintTool::Star,
        PaintTool::Eyedropper,
    ];

    fn label(self) -> &'static str {
        match self {
            PaintTool::Brush => "Pincel",
            PaintTool::Spray => "Aerosol",
            PaintTool::Calligraphy => "Pluma",
            PaintTool::Rainbow => "Arcoíris",
            PaintTool::Mirror => "Espejo",
            PaintTool::Blur => "Suavizar",
            PaintTool::Eraser => "Borrador",
            PaintTool::Fill => "Cubo",
            PaintTool::Line => "Línea",
            PaintTool::Arrow => "Flecha",
            PaintTool::Rect => "Rect.",
            PaintTool::FilledRect => "Caja",
            PaintTool::Circle => "Círculo",
            PaintTool::FilledCircle => "Óvalo",
            PaintTool::Star => "Estrella",
            PaintTool::Eyedropper => "Gotero",
        }
    }
}

const PALETTE: [Color; 20] = [
    Color::rgb(255, 255, 255),
    Color::rgb(203, 213, 225),
    Color::rgb(100, 116, 139),
    Color::rgb(30, 41, 59),
    Color::rgb(10, 12, 18),
    Color::rgb(244, 63, 94),
    Color::rgb(239, 68, 68),
    Color::rgb(249, 115, 22),
    Color::rgb(245, 158, 11),
    Color::rgb(234, 179, 8),
    Color::rgb(132, 204, 22),
    Color::rgb(34, 197, 94),
    Color::rgb(20, 184, 166),
    Color::rgb(6, 182, 212),
    Color::rgb(56, 189, 248),
    Color::rgb(37, 99, 235),
    Color::rgb(99, 102, 241),
    Color::rgb(168, 85, 247),
    Color::rgb(236, 72, 153),
    Color::rgb(146, 64, 14),
];

const SIZES: [i32; 6] = [2, 4, 8, 14, 22, 32];
const OPACITIES: [u8; 3] = [255, 153, 77];

#[inline]
fn pack_rgba(c: Color) -> u32 {
    ((c.r as u32) << 24) | ((c.g as u32) << 16) | ((c.b as u32) << 8) | (c.a as u32)
}

#[inline]
fn unpack_rgba(v: u32) -> Color {
    Color::rgba((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn hsv_to_color(hue_deg: u16) -> Color {
    let h = (hue_deg % 360) as i32;
    let sector = h / 60;
    let f = ((h % 60) * 255) / 60;
    let q = (255 - f) as u8;
    let t = f as u8;
    match sector {
        0 => Color::rgb(255, t, 24),
        1 => Color::rgb(q, 255, 24),
        2 => Color::rgb(24, 255, t),
        3 => Color::rgb(24, q, 255),
        4 => Color::rgb(t, 24, 255),
        _ => Color::rgb(255, 24, q),
    }
}

pub struct PaintApp {
    pixels: Vec<u32>,
    undo: Vec<Vec<u32>>,
    redo: Vec<Vec<u32>>,
    tool: PaintTool,
    color: Color,
    bg_color: Color,
    brush_size: i32,
    opacity: u8,
    rainbow_hue: u16,
    rng_state: u64,
    show_grid: bool,
    drawing: bool,
    start_pt: (i32, i32),
    cur_pt: (i32, i32),
    status: String,
    last_mx: i32,
    last_my: i32,
}

impl PaintApp {
    pub fn new() -> Self {
        let white = pack_rgba(Color::WHITE);
        Self {
            pixels: vec![white; (IMG_W * IMG_H) as usize],
            undo: Vec::new(),
            redo: Vec::new(),
            tool: PaintTool::Brush,
            color: Color::rgb(37, 99, 235),
            bg_color: Color::WHITE,
            brush_size: 8,
            opacity: 255,
            rainbow_hue: 0,
            rng_state: timer::ticks() ^ 0xA5A5_5A5A_1234_5678,
            show_grid: false,
            drawing: false,
            start_pt: (0, 0),
            cur_pt: (0, 0),
            status: String::from("Listo • 600×400"),
            last_mx: -1,
            last_my: -1,
        }
    }

    fn next_rand(&mut self) -> u32 {
        let mut x = self.rng_state ^ timer::ticks();
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.rng_state = x;
        (x >> 32) as u32
    }

    fn canvas_rect(rect: Rect) -> Rect {
        let sx = rect.x + SIDEBAR_W;
        let sy = rect.y + TOOLBAR_H;
        let avail_w = (rect.right() - sx - 24).max(120);
        let avail_h = (rect.bottom() - sy - 44).max(100);
        let cw = IMG_W.min(avail_w);
        let ch = IMG_H.min(avail_h);
        Rect::new(sx + (avail_w - cw) / 2 + 12, sy + (avail_h - ch) / 2 + 8, cw, ch)
    }

    fn screen_to_img(rect: Rect, mx: i32, my: i32) -> Option<(i32, i32)> {
        let cr = Self::canvas_rect(rect);
        if !cr.contains(mx, my) {
            return None;
        }
        let ix = (((mx - cr.x) * IMG_W) / cr.w.max(1)).clamp(0, (IMG_W - 1).max(0));
        let iy = (((my - cr.y) * IMG_H) / cr.h.max(1)).clamp(0, (IMG_H - 1).max(0));
        Some((ix, iy))
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.pixels.clone());
        self.redo.clear();
    }

    fn do_undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            if self.redo.len() >= MAX_UNDO {
                self.redo.remove(0);
            }
            self.redo.push(core::mem::replace(&mut self.pixels, prev));
            self.status = String::from("Deshacer");
        }
    }

    fn do_redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            if self.undo.len() >= MAX_UNDO {
                self.undo.remove(0);
            }
            self.undo.push(core::mem::replace(&mut self.pixels, next));
            self.status = String::from("Rehacer");
        }
    }

    fn clear_canvas(&mut self) {
        self.push_undo();
        self.pixels.fill(pack_rgba(self.bg_color));
        self.status = String::from("Lienzo limpiado");
    }

    fn cycle_bg(&mut self) {
        self.bg_color = if self.bg_color == Color::WHITE {
            Color::rgb(18, 22, 32)
        } else if self.bg_color == Color::rgb(18, 22, 32) {
            Color::rgb(252, 246, 232)
        } else {
            Color::WHITE
        };
        self.clear_canvas();
        self.status = String::from("Fondo cambiado");
    }

    fn flip_horizontal(&mut self) {
        self.push_undo();
        let w = IMG_W as usize;
        for y in 0..(IMG_H as usize) {
            let row = y * w;
            for x in 0..(w / 2) {
                self.pixels.swap(row + x, row + (w - 1 - x));
            }
        }
        self.status = String::from("Lienzo volteado horizontalmente");
    }

    fn invert_colors(&mut self) {
        self.push_undo();
        for px in &mut self.pixels {
            let c = unpack_rgba(*px);
            *px = pack_rgba(Color::rgba(255 - c.r, 255 - c.g, 255 - c.b, c.a));
        }
        self.status = String::from("Colores invertidos");
    }

    fn to_grayscale(&mut self) {
        self.push_undo();
        for px in &mut self.pixels {
            let c = unpack_rgba(*px);
            let l = ((c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8) as u8;
            *px = pack_rgba(Color::rgba(l, l, l, c.a));
        }
        self.status = String::from("Filtro Blanco y Negro aplicado");
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, col: Color, alpha: u8) {
        if x < 0 || x >= IMG_W || y < 0 || y >= IMG_H || alpha == 0 {
            return;
        }
        let idx = (y * IMG_W + x) as usize;
        if alpha == 255 {
            self.pixels[idx] = pack_rgba(col);
        } else {
            let dst = unpack_rgba(self.pixels[idx]);
            self.pixels[idx] = pack_rgba(dst.lerp(col, alpha));
        }
    }

    fn stamp_disc(&mut self, cx: i32, cy: i32, radius: i32, col: Color, alpha: u8) {
        let r = radius.max(1);
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    self.blend_px(cx + dx, cy + dy, col, alpha);
                }
            }
        }
    }

    fn stamp_calligraphy(&mut self, cx: i32, cy: i32, size: i32, col: Color, alpha: u8) {
        let half = (size / 2).max(1);
        for d in -half..=half {
            self.blend_px(cx + d, cy - d, col, alpha);
            if size >= 4 {
                self.blend_px(cx + d + 1, cy - d, col, alpha);
            }
        }
    }

    fn spray_at(&mut self, cx: i32, cy: i32, size: i32, col: Color) {
        let r = (size + 4).max(6);
        let count = (size * 3).clamp(12, 64);
        let alpha = ((self.opacity as u16 * 170) / 255) as u8;
        for _ in 0..count {
            let rx = (self.next_rand() as i32).rem_euclid(r * 2 + 1) - r;
            let ry = (self.next_rand() as i32).rem_euclid(r * 2 + 1) - r;
            if rx * rx + ry * ry <= r * r {
                self.blend_px(cx + rx, cy + ry, col, alpha);
            }
        }
    }

    fn blur_at(&mut self, cx: i32, cy: i32, size: i32) {
        let r = (size / 2 + 2).clamp(3, 16);
        let x0 = (cx - r).max(1);
        let x1 = (cx + r).min(IMG_W - 2);
        let y0 = (cy - r).max(1);
        let y1 = (cy + r).min(IMG_H - 2);
        let mut updates: Vec<(usize, u32)> = Vec::new();
        for y in y0..=y1 {
            for x in x0..=x1 {
                if (x - cx) * (x - cx) + (y - cy) * (y - cy) > r * r {
                    continue;
                }
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let c = unpack_rgba(self.pixels[((y + dy) * IMG_W + (x + dx)) as usize]);
                        sr += c.r as u32;
                        sg += c.g as u32;
                        sb += c.b as u32;
                    }
                }
                let blended = Color::rgb((sr / 9) as u8, (sg / 9) as u8, (sb / 9) as u8);
                updates.push(((y * IMG_W + x) as usize, pack_rgba(blended)));
            }
        }
        for (idx, val) in updates {
            self.pixels[idx] = val;
        }
    }

    fn draw_segment(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, size: i32, col: Color, alpha: u8) {
        let r = (size / 2).max(1);
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut cx = x0;
        let mut cy = y0;
        loop {
            match self.tool {
                PaintTool::Calligraphy => self.stamp_calligraphy(cx, cy, size, col, alpha),
                PaintTool::Mirror => {
                    self.stamp_disc(cx, cy, r, col, alpha);
                    self.stamp_disc(IMG_W - 1 - cx, cy, r, col, alpha);
                }
                PaintTool::Blur => self.blur_at(cx, cy, size),
                PaintTool::Rainbow => {
                    self.rainbow_hue = (self.rainbow_hue + 4) % 360;
                    let rc = hsv_to_color(self.rainbow_hue);
                    self.stamp_disc(cx, cy, r, rc, alpha);
                }
                _ => self.stamp_disc(cx, cy, r, col, alpha),
            }
            if cx == x1 && cy == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                cx += sx;
            }
            if e2 <= dx {
                err += dx;
                cy += sy;
            }
        }
    }

    fn arrow_wing_points(p0: (i32, i32), p1: (i32, i32), head_len: i32) -> ((i32, i32), (i32, i32)) {
        let dx = (p1.0 - p0.0) as f64;
        let dy = (p1.1 - p0.1) as f64;
        let len = crate::apps::shell::fsqrt(dx * dx + dy * dy).max(1.0);
        let ux = dx / len;
        let uy = dy / len;
        let px = -uy;
        let py = ux;
        let hl = head_len as f64;
        let hw = hl * 0.55;
        let w1 = (
            (p1.0 as f64 - ux * hl + px * hw) as i32,
            (p1.1 as f64 - uy * hl + py * hw) as i32,
        );
        let w2 = (
            (p1.0 as f64 - ux * hl - px * hw) as i32,
            (p1.1 as f64 - uy * hl - py * hw) as i32,
        );
        (w1, w2)
    }

    fn star_vertices(center: (i32, i32), edge: (i32, i32)) -> [(i32, i32); 10] {
        let dx = edge.0 - center.0;
        let dy = edge.1 - center.1;
        let r_outer = (isqrt_u64((dx * dx + dy * dy) as u64) as f64).max(4.0);
        let r_inner = r_outer * 0.42;
        let mut pts = [(0i32, 0i32); 10];
        for i in 0..10 {
            let ang = -core::f64::consts::FRAC_PI_2 + (i as f64) * core::f64::consts::PI / 5.0;
            let r = if i % 2 == 0 { r_outer } else { r_inner };
            pts[i] = (
                center.0 + (r * fcos(ang)) as i32,
                center.1 + (r * fsin(ang)) as i32,
            );
        }
        pts
    }

    fn draw_rect_shape(&mut self, p0: (i32, i32), p1: (i32, i32), filled: bool, thick: i32, col: Color) {
        let x0 = p0.0.min(p1.0).clamp(0, (IMG_W - 1).max(0));
        let x1 = p0.0.max(p1.0).clamp(0, (IMG_W - 1).max(0));
        let y0 = p0.1.min(p1.1).clamp(0, (IMG_H - 1).max(0));
        let y1 = p0.1.max(p1.1).clamp(0, (IMG_H - 1).max(0));
        let op = self.opacity;
        if filled {
            for py in y0..=y1 {
                for px in x0..=x1 {
                    self.blend_px(px, py, col, op);
                }
            }
        } else {
            self.draw_segment(x0, y0, x1, y0, thick, col, op);
            self.draw_segment(x1, y0, x1, y1, thick, col, op);
            self.draw_segment(x1, y1, x0, y1, thick, col, op);
            self.draw_segment(x0, y1, x0, y0, thick, col, op);
        }
    }

    fn draw_circle_shape(&mut self, p0: (i32, i32), p1: (i32, i32), filled: bool, thick: i32, col: Color) {
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let rad = isqrt_u64((dx * dx + dy * dy) as u64) as i32;
        let op = self.opacity;
        if rad <= 0 {
            self.stamp_disc(p0.0, p0.1, (thick / 2).max(1), col, op);
            return;
        }
        if filled {
            let r2 = rad * rad;
            for py in (p0.1 - rad).max(0)..=(p0.1 + rad).min(IMG_H - 1) {
                let ddy = py - p0.1;
                for px in (p0.0 - rad).max(0)..=(p0.0 + rad).min(IMG_W - 1) {
                    let ddx = px - p0.0;
                    if ddx * ddx + ddy * ddy <= r2 {
                        self.blend_px(px, py, col, op);
                    }
                }
            }
        } else {
            let steps = (rad * 6).clamp(24, 360);
            let r = (thick / 2).max(1);
            for i in 0..=steps {
                let ang = (i as f64) * core::f64::consts::TAU / (steps as f64);
                let px = p0.0 + ((rad as f64) * fcos(ang)) as i32;
                let py = p0.1 + ((rad as f64) * fsin(ang)) as i32;
                self.stamp_disc(px, py, r, col, op);
            }
        }
    }

    fn flood_fill(&mut self, sx: i32, sy: i32, fill_col: Color) {
        if sx < 0 || sx >= IMG_W || sy < 0 || sy >= IMG_H {
            return;
        }
        let target = self.pixels[(sy * IMG_W + sx) as usize];
        let repl = pack_rgba(fill_col);
        if target == repl {
            return;
        }
        let mut queue = Vec::with_capacity(1024);
        queue.push((sx, sy));
        self.pixels[(sy * IMG_W + sx) as usize] = repl;
        let mut head = 0usize;
        while head < queue.len() {
            let (x, y) = queue[head];
            head += 1;
            for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                if nx >= 0 && nx < IMG_W && ny >= 0 && ny < IMG_H {
                    let idx = (ny * IMG_W + nx) as usize;
                    if self.pixels[idx] == target {
                        self.pixels[idx] = repl;
                        queue.push((nx, ny));
                    }
                }
            }
        }
    }

    fn save_png(&mut self) {
        let mut rgba = Vec::with_capacity((IMG_W * IMG_H * 4) as usize);
        for &px in &self.pixels {
            let c = unpack_rgba(px);
            rgba.push(c.r);
            rgba.push(c.g);
            rgba.push(c.b);
            rgba.push(c.a);
        }
        let png = orbyt_gfx::png::encode_png_rgba(IMG_W as u32, IMG_H as u32, &rgba);
        let _ = fs::mkdir("/Users/orbyt/Pictures");
        let p = prefs::snapshot();
        let dt = i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
        let base = format!(
            "/Users/orbyt/Pictures/Dibujo_{:04}{:02}{:02}_{:02}{:02}{:02}",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
        );
        let mut path = format!("{}.png", base);
        let mut n = 2u32;
        while fs::exists(&path) {
            path = format!("{}_{}.png", base, n);
            n += 1;
        }
        if fs::write_file(&path, &png).is_ok() {
            persist::mark_dirty();
            prefs::play_alert_sound(prefs::AlertTone::Shutter);
            osd::show_screenshot("Dibujo guardado");
            self.status = format!("Guardado: {}", path);
            notifications::push_with_action(
                "orbyt_paint",
                "Dibujo",
                "Imagen exportada",
                &format!("{} ({} KB)", path, png.len() / 1024),
                notifications::NotifKind::Success,
                Some(AppId::Photos),
                Some(path),
            );
        } else {
            self.status = String::from("Error al guardar PNG");
        }
    }

    fn toolbar_rects(tb: Rect) -> [Rect; 9] {
        [
            Rect::new(tb.x + 8, tb.y + 8, 64, 28),          // 0: Deshacer
            Rect::new(tb.x + 76, tb.y + 8, 58, 28),         // 1: Rehacer
            Rect::new(tb.x + 142, tb.y + 8, 54, 28),        // 2: Voltear
            Rect::new(tb.x + 200, tb.y + 8, 52, 28),        // 3: Invertir
            Rect::new(tb.x + 256, tb.y + 8, 36, 28),        // 4: B/N
            Rect::new(tb.x + 300, tb.y + 8, 48, 28),        // 5: Fondo
            Rect::new(tb.x + 352, tb.y + 8, 42, 28),        // 6: Grid
            Rect::new(tb.x + 398, tb.y + 8, 54, 28),        // 7: Limpiar
            Rect::new(tb.right() - 104, tb.y + 8, 94, 28),  // 8: Guardar PNG
        ]
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, SIDEBAR_W, rect.h), theme);
        let work_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(26, 28, 36)
        } else {
            Color::rgb(234, 237, 244)
        };
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, rect.w - SIDEBAR_W, rect.h, work_bg);

        // Top Toolbar
        let tb = Rect::new(rect.x + SIDEBAR_W, rect.y, rect.w - SIDEBAR_W, TOOLBAR_H);
        canvas.fill_rect(tb.x, tb.y, tb.w, tb.h, theme.titlebar_bot);
        canvas.fill_rect(tb.x, tb.bottom() - 1, tb.w, 1, theme.divider);

        let tb_rects = Self::toolbar_rects(tb);
        let tb_items: [(&str, ButtonStyle); 9] = [
            ("Deshacer", ButtonStyle::Secondary),
            ("Rehacer", ButtonStyle::Secondary),
            ("Voltear", ButtonStyle::Secondary),
            ("Invertir", ButtonStyle::Secondary),
            ("B/N", ButtonStyle::Secondary),
            ("Fondo", ButtonStyle::Secondary),
            (if self.show_grid { "Grid ✓" } else { "Grid" }, ButtonStyle::Secondary),
            ("Limpiar", ButtonStyle::Secondary),
            ("Guardar PNG", ButtonStyle::Primary),
        ];
        for (i, (lbl, st)) in tb_items.iter().enumerate() {
            widgets::draw_button(
                canvas,
                tb_rects[i],
                lbl,
                *st,
                tb_rects[i].contains(self.last_mx, self.last_my),
                theme,
            );
        }

        // Sidebar: 16 Tools (8 rows x 2 cols)
        draw_text(canvas, rect.x + 12, rect.y + 8, "Herramientas", FontStyle::Ui12, theme.text_muted);
        for (i, &tool) in PaintTool::ALL.iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let tr = Rect::new(rect.x + 10 + col * 86, rect.y + 24 + row * 25, 80, 22);
            let active = self.tool == tool;
            if active {
                crate::liquidkit::select(canvas, "paint.tools", i as u64, orbyt_gfx::Rect::new(tr.x, tr.y, tr.w, tr.h), 6, theme.accent);
            } else if tr.contains(self.last_mx, self.last_my) {
                fill_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, theme.surface_hover);
            } else {
                fill_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, theme.card_bg);
            }
            draw_text_clipped(
                canvas,
                tr.x + 8,
                tr.y + 4,
                tr.w - 12,
                tool.label(),
                FontStyle::Ui12,
                if active { Color::WHITE } else { theme.text_primary },
            );
        }

        // Opacity pills
        draw_text(canvas, rect.x + 12, rect.y + 228, "Opacidad", FontStyle::Ui12, theme.text_muted);
        let op_labels = ["100%", "60%", "30%"];
        for (i, &op_val) in OPACITIES.iter().enumerate() {
            let or = Rect::new(rect.x + 10 + i as i32 * 57, rect.y + 243, 52, 21);
            let active = self.opacity == op_val;
            widgets::draw_button(
                canvas,
                or,
                op_labels[i],
                if active { ButtonStyle::Primary } else { ButtonStyle::Secondary },
                or.contains(self.last_mx, self.last_my),
                theme,
            );
        }

        // 6 Brush Sizes
        draw_text(canvas, rect.x + 12, rect.y + 269, "Grosor", FontStyle::Ui12, theme.text_muted);
        for (i, &sz) in SIZES.iter().enumerate() {
            let sr = Rect::new(rect.x + 10 + i as i32 * 28, rect.y + 284, 25, 22);
            let active = self.brush_size == sz;
            fill_rounded_rect(
                canvas,
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                6,
                if active { theme.accent } else { theme.surface_elevated },
            );
            fill_circle_aa(
                canvas,
                sr.x + sr.w / 2,
                sr.y + sr.h / 2,
                (sz / 3).clamp(1, 8),
                if active { Color::WHITE } else { theme.text_primary },
            );
        }

        // Active / Background Swap Swatches + Hex Code
        draw_text(canvas, rect.x + 12, rect.y + 311, "Color activo (clic invierte)", FontStyle::Ui12, theme.text_muted);
        let bg_sw = Rect::new(rect.x + 28, rect.y + 330, 20, 18);
        let fg_sw = Rect::new(rect.x + 10, rect.y + 325, 22, 19);
        fill_rounded_rect(canvas, bg_sw.x, bg_sw.y, bg_sw.w, bg_sw.h, 5, self.bg_color);
        stroke_rounded_rect(canvas, bg_sw.x, bg_sw.y, bg_sw.w, bg_sw.h, 5, theme.window_border);
        fill_rounded_rect(canvas, fg_sw.x, fg_sw.y, fg_sw.w, fg_sw.h, 5, self.color);
        stroke_rounded_rect(canvas, fg_sw.x, fg_sw.y, fg_sw.w, fg_sw.h, 5, Color::WHITE);
        let hex_s = format!("#{:02X}{:02X}{:02X}", self.color.r, self.color.g, self.color.b);
        draw_text(canvas, rect.x + 58, rect.y + 330, &hex_s, FontStyle::Mono14, theme.text_primary);

        // 20-Color Pro Palette (5x4)
        for (i, &col) in PALETTE.iter().enumerate() {
            let col_idx = (i % 5) as i32;
            let row_idx = (i / 5) as i32;
            let sw = Rect::new(rect.x + 10 + col_idx * 34, rect.y + 356 + row_idx * 21, 30, 18);
            fill_rounded_rect(canvas, sw.x, sw.y, sw.w, sw.h, 5, col);
            let sel = self.color == col;
            stroke_rounded_rect(
                canvas,
                sw.x,
                sw.y,
                sw.w,
                sw.h,
                5,
                if sel { theme.accent } else { theme.window_border },
            );
            if sel {
                stroke_rounded_rect(canvas, sw.x - 1, sw.y - 1, sw.w + 2, sw.h + 2, 6, Color::WHITE);
            }
        }

        // Canvas Sheet
        let cr = Self::canvas_rect(rect);
        orbyt_gfx::shapes::draw_soft_shadow(canvas, cr.x, cr.y, cr.w, cr.h, 8, 12, 65);
        for py in 0..cr.h {
            let sy = ((py * IMG_H) / cr.h.max(1)).clamp(0, (IMG_H - 1).max(0));
            let src_row = (sy * IMG_W) as usize;
            for px in 0..cr.w {
                let sx = ((px * IMG_W) / cr.w.max(1)).clamp(0, (IMG_W - 1).max(0));
                let col = unpack_rgba(self.pixels[src_row + sx as usize]);
                canvas.put_pixel(cr.x + px, cr.y + py, col);
            }
        }
        if self.show_grid {
            let grid_c = Color::rgba(128, 128, 128, 34);
            let mut gx = 20;
            while gx < cr.w {
                canvas.fill_rect(cr.x + gx, cr.y, 1, cr.h, grid_c);
                gx += 20;
            }
            let mut gy = 20;
            while gy < cr.h {
                canvas.fill_rect(cr.x, cr.y + gy, cr.w, 1, grid_c);
                gy += 20;
            }
        }
        if self.tool == PaintTool::Mirror {
            let mid_x = cr.x + cr.w / 2;
            let mut dy = 0;
            while dy < cr.h {
                canvas.fill_rect(mid_x, cr.y + dy, 1, 6.min(cr.h - dy), theme.accent.with_alpha(150));
                dy += 12;
            }
        }

        // Live preview for vector shapes
        if self.drawing {
            let p0 = (
                cr.x + (self.start_pt.0 * cr.w) / IMG_W,
                cr.y + (self.start_pt.1 * cr.h) / IMG_H,
            );
            let p1 = (
                cr.x + (self.cur_pt.0 * cr.w) / IMG_W,
                cr.y + (self.cur_pt.1 * cr.h) / IMG_H,
            );
            let prev_col = self.color.with_alpha(self.opacity);
            canvas.push_clip(cr);
            match self.tool {
                PaintTool::Line => {
                    draw_line_aa(canvas, p0.0, p0.1, p1.0, p1.1, self.brush_size * 16, prev_col);
                }
                PaintTool::Arrow => {
                    draw_line_aa(canvas, p0.0, p0.1, p1.0, p1.1, self.brush_size * 16, prev_col);
                    let (w1, w2) = Self::arrow_wing_points(p0, p1, (self.brush_size * 2 + 12).clamp(12, 34));
                    draw_line_aa(canvas, p1.0, p1.1, w1.0, w1.1, self.brush_size * 16, prev_col);
                    draw_line_aa(canvas, p1.0, p1.1, w2.0, w2.1, self.brush_size * 16, prev_col);
                }
                PaintTool::Rect | PaintTool::FilledRect => {
                    let rx = p0.0.min(p1.0);
                    let ry = p0.1.min(p1.1);
                    let rw = (p1.0 - p0.0).abs().max(1);
                    let rh = (p1.1 - p0.1).abs().max(1);
                    if self.tool == PaintTool::FilledRect {
                        canvas.fill_rect_alpha(rx, ry, rw, rh, prev_col);
                    } else {
                        canvas.stroke_rect(rx, ry, rw, rh, prev_col);
                    }
                }
                PaintTool::Circle | PaintTool::FilledCircle => {
                    let dx = p1.0 - p0.0;
                    let dy = p1.1 - p0.1;
                    let rad = isqrt_u64((dx * dx + dy * dy) as u64) as i32;
                    if rad > 0 {
                        if self.tool == PaintTool::FilledCircle {
                            fill_circle_aa(canvas, p0.0, p0.1, rad, prev_col);
                        } else {
                            stroke_circle_subpixel(canvas, p0.0 * 16 + 8, p0.1 * 16 + 8, rad * 16, (self.brush_size * 8).max(8), prev_col);
                        }
                    }
                }
                PaintTool::Star => {
                    let pts = Self::star_vertices(p0, p1);
                    for i in 0..10 {
                        let a = pts[i];
                        let b = pts[(i + 1) % 10];
                        draw_line_aa(canvas, a.0, a.1, b.0, b.1, self.brush_size * 16, prev_col);
                    }
                }
                _ => {}
            }
            canvas.pop_clip();
        }
        stroke_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 2, theme.window_border);

        // Status strip
        let foot_y = rect.bottom() - 28;
        canvas.fill_rect(rect.x + SIDEBAR_W, foot_y, rect.w - SIDEBAR_W, 28, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, foot_y, rect.w - SIDEBAR_W, 1, theme.divider);
        draw_text_clipped(canvas, rect.x + SIDEBAR_W + 14, foot_y + 7, rect.w - SIDEBAR_W - 28, &self.status, FontStyle::Ui12, theme.text_secondary);
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        self.last_mx = mx;
        self.last_my = my;
        let tb = Rect::new(rect.x + SIDEBAR_W, rect.y, rect.w - SIDEBAR_W, TOOLBAR_H);
        let tb_rects = Self::toolbar_rects(tb);
        for (i, r) in tb_rects.iter().enumerate() {
            if r.contains(mx, my) {
                match i {
                    0 => self.do_undo(),
                    1 => self.do_redo(),
                    2 => self.flip_horizontal(),
                    3 => self.invert_colors(),
                    4 => self.to_grayscale(),
                    5 => self.cycle_bg(),
                    6 => self.show_grid = !self.show_grid,
                    7 => self.clear_canvas(),
                    8 => self.save_png(),
                    _ => {}
                }
                return AppAction::None;
            }
        }

        // 16 Tools (8x2)
        for (i, &tool) in PaintTool::ALL.iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            if Rect::new(rect.x + 10 + col * 86, rect.y + 24 + row * 25, 80, 22).contains(mx, my) {
                self.tool = tool;
                self.status = format!("Herramienta: {}", tool.label());
                return AppAction::None;
            }
        }

        // Opacity
        for (i, &op_val) in OPACITIES.iter().enumerate() {
            if Rect::new(rect.x + 10 + i as i32 * 57, rect.y + 243, 52, 21).contains(mx, my) {
                self.opacity = op_val;
                self.status = format!("Opacidad: {}%", (op_val as u16 * 100) / 255);
                return AppAction::None;
            }
        }

        // Sizes
        for (i, &sz) in SIZES.iter().enumerate() {
            if Rect::new(rect.x + 10 + i as i32 * 28, rect.y + 284, 25, 22).contains(mx, my) {
                self.brush_size = sz;
                self.status = format!("Grosor: {} px", sz);
                return AppAction::None;
            }
        }

        // Swap primary & background color
        if Rect::new(rect.x + 10, rect.y + 324, 42, 26).contains(mx, my) {
            core::mem::swap(&mut self.color, &mut self.bg_color);
            self.status = String::from("Colores intercambiados");
            return AppAction::None;
        }

        // 20-Color Palette
        for (i, &col) in PALETTE.iter().enumerate() {
            let col_idx = (i % 5) as i32;
            let row_idx = (i / 5) as i32;
            if Rect::new(rect.x + 10 + col_idx * 34, rect.y + 356 + row_idx * 21, 30, 18).contains(mx, my) {
                self.color = col;
                return AppAction::None;
            }
        }

        // Canvas interaction
        if let Some((ix, iy)) = Self::screen_to_img(rect, mx, my) {
            match self.tool {
                PaintTool::Eyedropper => {
                    self.color = unpack_rgba(self.pixels[(iy * IMG_W + ix) as usize]);
                    self.tool = PaintTool::Brush;
                    self.status = format!("Color #{:02X}{:02X}{:02X} capturado", self.color.r, self.color.g, self.color.b);
                }
                PaintTool::Fill => {
                    self.push_undo();
                    self.flood_fill(ix, iy, self.color);
                    self.status = String::from("Relleno aplicado");
                }
                PaintTool::Spray => {
                    self.push_undo();
                    self.drawing = true;
                    self.start_pt = (ix, iy);
                    self.cur_pt = (ix, iy);
                    self.spray_at(ix, iy, self.brush_size, self.color);
                }
                PaintTool::Brush | PaintTool::Eraser | PaintTool::Calligraphy | PaintTool::Rainbow | PaintTool::Mirror | PaintTool::Blur => {
                    self.push_undo();
                    self.drawing = true;
                    self.start_pt = (ix, iy);
                    self.cur_pt = (ix, iy);
                    let col = if self.tool == PaintTool::Eraser { self.bg_color } else { self.color };
                    self.draw_segment(ix, iy, ix, iy, self.brush_size, col, self.opacity);
                }
                PaintTool::Line | PaintTool::Arrow | PaintTool::Rect | PaintTool::FilledRect | PaintTool::Circle | PaintTool::FilledCircle | PaintTool::Star => {
                    self.push_undo();
                    self.drawing = true;
                    self.start_pt = (ix, iy);
                    self.cur_pt = (ix, iy);
                }
            }
        }
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, rect: Rect, mx: i32, my: i32) -> bool {
        self.last_mx = mx;
        self.last_my = my;
        if !self.drawing {
            return false;
        }
        let Some((ix, iy)) = Self::screen_to_img(rect, mx, my) else {
            return true;
        };
        match self.tool {
            PaintTool::Spray => {
                self.spray_at(ix, iy, self.brush_size, self.color);
                self.cur_pt = (ix, iy);
            }
            PaintTool::Brush | PaintTool::Eraser | PaintTool::Calligraphy | PaintTool::Rainbow | PaintTool::Mirror | PaintTool::Blur => {
                let col = if self.tool == PaintTool::Eraser { self.bg_color } else { self.color };
                self.draw_segment(self.cur_pt.0, self.cur_pt.1, ix, iy, self.brush_size, col, self.opacity);
                self.cur_pt = (ix, iy);
            }
            PaintTool::Line | PaintTool::Arrow | PaintTool::Rect | PaintTool::FilledRect | PaintTool::Circle | PaintTool::FilledCircle | PaintTool::Star => {
                self.cur_pt = (ix, iy);
            }
            _ => {}
        }
        true
    }

    pub fn on_mouse_up(&mut self) {
        if !self.drawing {
            return;
        }
        self.drawing = false;
        let op = self.opacity;
        match self.tool {
            PaintTool::Line => {
                self.draw_segment(self.start_pt.0, self.start_pt.1, self.cur_pt.0, self.cur_pt.1, self.brush_size, self.color, op);
            }
            PaintTool::Arrow => {
                self.draw_segment(self.start_pt.0, self.start_pt.1, self.cur_pt.0, self.cur_pt.1, self.brush_size, self.color, op);
                let (w1, w2) = Self::arrow_wing_points(self.start_pt, self.cur_pt, (self.brush_size * 2 + 12).clamp(12, 34));
                self.draw_segment(self.cur_pt.0, self.cur_pt.1, w1.0, w1.1, self.brush_size, self.color, op);
                self.draw_segment(self.cur_pt.0, self.cur_pt.1, w2.0, w2.1, self.brush_size, self.color, op);
            }
            PaintTool::Rect => self.draw_rect_shape(self.start_pt, self.cur_pt, false, self.brush_size, self.color),
            PaintTool::FilledRect => self.draw_rect_shape(self.start_pt, self.cur_pt, true, self.brush_size, self.color),
            PaintTool::Circle => self.draw_circle_shape(self.start_pt, self.cur_pt, false, self.brush_size, self.color),
            PaintTool::FilledCircle => self.draw_circle_shape(self.start_pt, self.cur_pt, true, self.brush_size, self.color),
            PaintTool::Star => {
                let pts = Self::star_vertices(self.start_pt, self.cur_pt);
                for i in 0..10 {
                    let a = pts[i];
                    let b = pts[(i + 1) % 10];
                    self.draw_segment(a.0, a.1, b.0, b.1, self.brush_size, self.color, op);
                }
            }
            _ => {}
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if key.ctrl {
            match key.code {
                KeyCode::Char('z') | KeyCode::Char('Z') => self.do_undo(),
                KeyCode::Char('y') | KeyCode::Char('Y') => self.do_redo(),
                KeyCode::Char('s') | KeyCode::Char('S') => self.save_png(),
                _ => {}
            }
        }
        AppAction::None
    }
}

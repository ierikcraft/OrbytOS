//! Cámara: app nativa de OrbytOS para la webcam USB (driver UVC del kernel).
//!
//! Visor a pantalla completa, disparador circular, modos Foto/Vídeo, temporizador,
//! cuadrícula, espejo, miniatura de la última captura y flash de pantalla.
//! Las fotos van a `~/Pictures` (aparecen en Fotos → Cámara) y los vídeos MJPEG
//! (AVI) a `~/Movies`.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;

use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::image::{decode_image, resize_rgba_area};
use orbyt_gfx::png::encode_png_rgba;
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa, fill_rounded_rect, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::usb::camera::{self as cam, Status};
use orbyt_kernel::{fs, persist, rtc, timer};

use crate::apps::AppAction;
use crate::orbytscript;
use crate::theme::Theme;

const PICTURES: &str = "/Users/orbyt/Pictures";
const MOVIES: &str = "/Users/orbyt/Movies";
const MAX_VIDEO_MS: u64 = 15_000;
const FLASH_MS: u64 = 320;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Photo,
    Video,
}

struct Thumb {
    path: String,
    is_video: bool,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

struct Recording {
    start_ms: u64,
    frames: Vec<Vec<u8>>,
    last_seq: u64,
    bytes: usize,
    w: u32,
    h: u32,
}

struct Layout {
    shutter_cx: i32,
    shutter_cy: i32,
    shutter_r: i32,
    thumb: Rect,
    timer_btn: Rect,
    mode_photo: Rect,
    mode_video: Rect,
    grid_btn: Rect,
    mirror_btn: Rect,
    retry: Rect,
}

pub struct CameraApp {
    mode: Mode,
    timer_secs: u8,
    grid: bool,
    mirror: bool,
    holding: bool,
    error: Option<String>,
    frame: Option<(u32, u32, Vec<u8>)>,
    seq: u64,
    countdown_until: Option<u64>,
    flash_start: u64,
    last: Option<Thumb>,
    toast: Option<(String, u64)>,
    rec: Option<Recording>,
    last_retry_ms: u64,
    cam_name: String,
    pending: Option<AppAction>,
    last_rect: Cell<Rect>,
}

impl Drop for CameraApp {
    fn drop(&mut self) {
        if self.holding {
            self.holding = false;
            orbytscript::camera_release();
        }
    }
}

impl CameraApp {
    pub fn new() -> Self {
        let mut app = Self {
            mode: Mode::Photo,
            timer_secs: 0,
            grid: false,
            mirror: true,
            holding: false,
            error: None,
            frame: None,
            seq: 0,
            countdown_until: None,
            flash_start: 0,
            last: None,
            toast: None,
            rec: None,
            last_retry_ms: 0,
            cam_name: String::new(),
            pending: None,
            last_rect: Cell::new(Rect::new(0, 0, 0, 0)),
        };
        app.last = load_last_photo();
        app.try_start();
        app
    }

    fn try_start(&mut self) {
        self.last_retry_ms = timer::uptime_ms();
        if self.holding {
            return;
        }
        match orbytscript::camera_acquire() {
            Ok(()) => {
                self.holding = true;
                self.error = None;
                self.seq = 0;
                self.cam_name = cam::name().unwrap_or_else(|| String::from("Webcam USB"));
            }
            Err(e) => {
                self.error = Some(e);
                self.frame = None;
            }
        }
    }

    fn release(&mut self) {
        if self.holding {
            self.holding = false;
            orbytscript::camera_release();
        }
        self.frame = None;
    }

    /// Llamado con frecuencia desde el bucle principal. `true` si hay que redibujar.
    pub fn tick(&mut self) -> bool {
        let now = timer::uptime_ms();
        let mut dirty = false;

        if !self.holding {
            // Conexión en caliente: reintenta cada 1,5 s.
            if now.saturating_sub(self.last_retry_ms) >= 1500 {
                let had_err = self.error.clone();
                self.try_start();
                if self.holding || self.error != had_err {
                    dirty = true;
                }
            }
        } else {
            match cam::status() {
                Status::NoCamera | Status::NoController => {
                    self.release();
                    self.rec = None;
                    self.countdown_until = None;
                    self.error = Some(String::from(orbytscript::NO_CAMERA_MSG));
                    return true;
                }
                Status::Idle => {
                    // Otra app apagó la cámara: vuelve a pedirla.
                    let _ = cam::start(orbytscript::CAMERA_PREVIEW_W, orbytscript::CAMERA_PREVIEW_H);
                }
                _ => {}
            }
            let mut seq = self.seq;
            if let orbytscript::CamPoll::Frame(w, h, mut rgba) = orbytscript::poll_camera_frame(&mut seq) {
                self.seq = seq;
                if self.mirror {
                    flip_h(&mut rgba, w, h);
                }
                self.frame = Some((w, h, rgba));
                dirty = true;
            }
        }

        if let Some(rec) = self.rec.as_mut() {
            if let Some((s, jpg)) = cam::jpeg_after(rec.last_seq) {
                rec.last_seq = s;
                rec.bytes += jpg.len();
                rec.frames.push(jpg);
                if let Some((w, h, _)) = self.frame.as_ref() {
                    rec.w = *w;
                    rec.h = *h;
                }
            }
            if now.saturating_sub(rec.start_ms) >= MAX_VIDEO_MS || rec.bytes > 40 * 1024 * 1024 {
                self.finish_recording();
            }
            dirty = true;
        }

        if let Some(t) = self.countdown_until {
            if now >= t {
                self.countdown_until = None;
                self.fire();
            }
            dirty = true;
        }
        if self.flash_start != 0 {
            if now.saturating_sub(self.flash_start) > FLASH_MS {
                self.flash_start = 0;
            }
            dirty = true;
        }
        if let Some((_, until)) = self.toast.as_ref() {
            if now >= *until {
                self.toast = None;
                dirty = true;
            }
        }
        dirty
    }

    pub fn is_live(&self) -> bool {
        self.holding || self.countdown_until.is_some() || self.flash_start != 0 || self.toast.is_some()
    }

    pub fn take_action(&mut self) -> AppAction {
        self.pending.take().unwrap_or(AppAction::None)
    }

    // ───────────────────────── Acciones ─────────────────────────

    fn shutter(&mut self) {
        if !self.holding {
            self.try_start();
            return;
        }
        if self.rec.is_some() {
            self.finish_recording();
            return;
        }
        if self.countdown_until.is_some() {
            self.countdown_until = None;
            return;
        }
        if self.timer_secs > 0 {
            self.countdown_until = Some(timer::uptime_ms() + self.timer_secs as u64 * 1000);
        } else {
            self.fire();
        }
    }

    fn fire(&mut self) {
        match self.mode {
            Mode::Photo => self.take_photo(),
            Mode::Video => self.start_recording(),
        }
    }

    fn take_photo(&mut self) {
        let Some((w, h, rgba)) = self.frame.as_ref() else {
            self.show_toast("La cámara aún no ha enviado imagen");
            return;
        };
        self.flash_start = timer::uptime_ms();
        let _ = fs::mkdir(PICTURES);
        let path = unique_path(PICTURES, "foto", "png");
        let png = encode_png_rgba(*w, *h, rgba);
        match fs::write_file(&path, &png) {
            Ok(()) => {
                persist::mark_dirty();
                self.last = Some(make_thumb(&path, false, *w, *h, rgba));
                self.show_toast("Foto guardada en Fotos");
            }
            Err(e) => self.show_toast(&format!("No se pudo guardar la foto: {}", e)),
        }
    }

    fn start_recording(&mut self) {
        if cam::is_mjpeg() != Some(true) {
            self.show_toast("Esta cámara no envía MJPEG: el vídeo no está disponible");
            return;
        }
        let (w, h) = self.frame.as_ref().map(|f| (f.0, f.1)).unwrap_or((640, 480));
        self.rec = Some(Recording {
            start_ms: timer::uptime_ms(),
            frames: Vec::new(),
            last_seq: cam::frame_seq(),
            bytes: 0,
            w,
            h,
        });
    }

    fn finish_recording(&mut self) {
        let Some(rec) = self.rec.take() else {
            return;
        };
        let dur = timer::uptime_ms().saturating_sub(rec.start_ms).max(1);
        if rec.frames.len() < 2 {
            self.show_toast("Vídeo demasiado corto");
            return;
        }
        let avi = build_mjpeg_avi(&rec.frames, rec.w, rec.h, dur);
        let _ = fs::mkdir(MOVIES);
        let path = unique_path(MOVIES, "video", "avi");
        match fs::write_file(&path, &avi) {
            Ok(()) => {
                persist::mark_dirty();
                if let Some((w, h, rgba)) = self.frame.as_ref() {
                    self.last = Some(make_thumb(&path, true, *w, *h, rgba));
                }
                self.show_toast(&format!("Vídeo de {} s guardado en Películas", (dur + 500) / 1000));
            }
            Err(e) => self.show_toast(&format!("No se pudo guardar el vídeo: {}", e)),
        }
    }

    fn show_toast(&mut self, msg: &str) {
        self.toast = Some((String::from(msg), timer::uptime_ms() + 2200));
    }

    fn cycle_timer(&mut self) {
        self.timer_secs = match self.timer_secs {
            0 => 3,
            3 => 10,
            _ => 0,
        };
    }

    fn set_mode(&mut self, m: Mode) {
        if self.rec.is_some() || self.countdown_until.is_some() {
            return;
        }
        self.mode = m;
    }

    fn open_last(&mut self) {
        if let Some(t) = self.last.as_ref() {
            self.pending = Some(if t.is_video {
                AppAction::OpenExplorerDir(String::from(MOVIES))
            } else {
                AppAction::OpenImageFile(t.path.clone())
            });
        }
    }

    // ───────────────────────── Entrada ─────────────────────────

    fn layout(rect: Rect) -> Layout {
        let cx = rect.x + rect.w / 2;
        let shutter_cy = rect.bottom() - 58;
        let side = (rect.w / 4).clamp(96, 190);
        let mode_y = shutter_cy - 66;
        let pw = 58;
        Layout {
            shutter_cx: cx,
            shutter_cy,
            shutter_r: 33,
            thumb: Rect::new(cx - side - 26, shutter_cy - 26, 52, 52),
            timer_btn: Rect::new(cx + side - 24, shutter_cy - 24, 48, 48),
            mode_photo: Rect::new(cx - pw - 4, mode_y, pw, 24),
            mode_video: Rect::new(cx + 4, mode_y, pw, 24),
            grid_btn: Rect::new(rect.x + 14, rect.y + 12, 34, 30),
            mirror_btn: Rect::new(rect.x + 54, rect.y + 12, 34, 30),
            retry: Rect::new(cx - 70, rect.y + rect.h / 2 + 58, 140, 34),
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let l = Self::layout(rect);
        let dx = mx - l.shutter_cx;
        let dy = my - l.shutter_cy;
        if dx * dx + dy * dy <= (l.shutter_r + 6) * (l.shutter_r + 6) {
            self.shutter();
        } else if l.thumb.contains(mx, my) {
            self.open_last();
        } else if l.timer_btn.contains(mx, my) {
            self.cycle_timer();
        } else if l.mode_photo.contains(mx, my) {
            self.set_mode(Mode::Photo);
        } else if l.mode_video.contains(mx, my) {
            self.set_mode(Mode::Video);
        } else if l.grid_btn.contains(mx, my) {
            self.grid = !self.grid;
        } else if l.mirror_btn.contains(mx, my) {
            self.mirror = !self.mirror;
            if let Some((w, h, rgba)) = self.frame.as_mut() {
                let (w, h) = (*w, *h);
                flip_h(rgba, w, h);
            }
        } else if !self.holding && l.retry.contains(mx, my) {
            self.try_start();
        }
        self.take_action()
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => self.shutter(),
            KeyCode::Left => self.set_mode(Mode::Photo),
            KeyCode::Right => self.set_mode(Mode::Video),
            KeyCode::Escape => {
                if self.rec.is_some() {
                    self.finish_recording();
                }
                self.countdown_until = None;
            }
            KeyCode::Char('t') | KeyCode::Char('T') => self.cycle_timer(),
            KeyCode::Char('g') | KeyCode::Char('G') => self.grid = !self.grid,
            KeyCode::Char('m') | KeyCode::Char('M') => {
                self.mirror = !self.mirror;
                if let Some((w, h, rgba)) = self.frame.as_mut() {
                    let (w, h) = (*w, *h);
                    flip_h(rgba, w, h);
                }
            }
            _ => {}
        }
        self.take_action()
    }

    // ───────────────────────── Dibujo ─────────────────────────

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.last_rect.set(rect);
        let now = timer::uptime_ms();
        let l = Self::layout(rect);
        canvas.push_clip(rect);
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, Color::rgb(6, 7, 9));

        let live = self.frame.is_some() && self.holding;
        if let (true, Some((fw, fh, rgba))) = (self.holding, self.frame.as_ref()) {
            draw_cover(canvas, rect, *fw, *fh, rgba);
            if self.grid {
                for i in 1..3 {
                    let gx = rect.x + rect.w * i / 3;
                    let gy = rect.y + rect.h * i / 3;
                    canvas.fill_rect(gx, rect.y, 1, rect.h, Color::rgba(255, 255, 255, 70));
                    canvas.fill_rect(rect.x, gy, rect.w, 1, Color::rgba(255, 255, 255, 70));
                }
            }
        } else if self.holding {
            self.render_starting(canvas, rect, now);
        } else {
            self.render_no_camera(canvas, rect, theme, &l);
        }

        // Degradados para que los controles se lean sobre cualquier imagen.
        canvas.fill_rect_vgradient(rect.x, rect.y, rect.w, 64, Color::rgba(0, 0, 0, 150), Color::rgba(0, 0, 0, 0));
        canvas.fill_rect_vgradient(
            rect.x,
            rect.bottom() - 168,
            rect.w,
            168,
            Color::rgba(0, 0, 0, 0),
            Color::rgba(0, 0, 0, 200),
        );

        self.render_top_bar(canvas, rect, theme, &l, now, live);
        self.render_bottom(canvas, rect, theme, &l, now);

        // Cuenta atrás
        if let Some(t) = self.countdown_until {
            let left = ((t.saturating_sub(now) + 999) / 1000).max(1);
            let cx = rect.x + rect.w / 2;
            let cy = rect.y + rect.h / 2 - 30;
            fill_circle_aa(canvas, cx, cy, 64, Color::rgba(0, 0, 0, 120));
            let frac = ((t.saturating_sub(now)) % 1000) as i32;
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 60 * 16, 20, Color::rgba(255, 255, 255, 60));
            let r = 60 + (1000 - frac) / 120;
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, r * 16, 22, theme.accent.mul_alpha((frac * 255 / 1000) as u8));
            let s = format!("{}", left);
            let (tw, th) = measure_text(&s, FontStyle::Hero56);
            draw_text(canvas, cx - tw / 2, cy - th / 2, &s, FontStyle::Hero56, Color::WHITE);
        }

        // Aviso flotante
        if let Some((msg, _)) = self.toast.as_ref() {
            let (tw, _) = measure_text(msg, FontStyle::Ui12);
            let w = tw + 32;
            let x = rect.x + (rect.w - w) / 2;
            let y = l.mode_photo.y - 44;
            fill_rounded_rect(canvas, x, y, w, 28, 14, Color::rgba(20, 22, 28, 215));
            stroke_rounded_rect(canvas, x, y, w, 28, 14, Color::rgba(255, 255, 255, 40));
            draw_text(canvas, x + 16, y + 7, msg, FontStyle::Ui12, Color::WHITE);
        }

        // Flash de pantalla
        if self.flash_start != 0 {
            let t = now.saturating_sub(self.flash_start).min(FLASH_MS);
            let a = (235 * (FLASH_MS - t) / FLASH_MS) as u8;
            if a > 0 {
                canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, Color::rgba(255, 255, 255, a));
            }
        }
        canvas.pop_clip();
    }

    fn render_starting(&self, canvas: &mut Canvas, rect: Rect, now: u64) {
        let cx = rect.x + rect.w / 2;
        let cy = rect.y + rect.h / 2 - 40;
        // Indicador giratorio de 8 puntos.
        let step = ((now / 90) % 8) as i32;
        const DIRS: [(i32, i32); 8] = [(0, -18), (13, -13), (18, 0), (13, 13), (0, 18), (-13, 13), (-18, 0), (-13, -13)];
        for (i, (dx, dy)) in DIRS.iter().enumerate() {
            let age = (step - i as i32).rem_euclid(8);
            let a = (230 - age * 26).max(40) as u8;
            fill_circle_aa(canvas, cx + dx, cy + dy, 3, Color::rgba(255, 255, 255, a));
        }
        let msg = "Encendiendo la cámara…";
        let (tw, _) = measure_text(msg, FontStyle::Ui14);
        draw_text(canvas, cx - tw / 2, cy + 36, msg, FontStyle::Ui14, Color::rgba(255, 255, 255, 210));
        if !self.cam_name.is_empty() {
            let (tw, _) = measure_text(&self.cam_name, FontStyle::Ui12);
            draw_text(canvas, cx - tw / 2, cy + 58, &self.cam_name, FontStyle::Ui12, Color::rgba(255, 255, 255, 120));
        }
    }

    fn render_no_camera(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, l: &Layout) {
        let cx = rect.x + rect.w / 2;
        let cy = rect.y + rect.h / 2 - 50;
        // Halo suave
        fill_circle_aa(canvas, cx, cy, 58, Color::rgba(255, 255, 255, 10));
        fill_circle_aa(canvas, cx, cy, 44, Color::rgba(255, 255, 255, 14));
        draw_camera_glyph(canvas, cx, cy, Color::rgba(255, 255, 255, 200));
        // Tachado
        draw_line_aa(canvas, cx - 30, cy - 26, cx + 30, cy + 26, 52, Color::rgb(6, 7, 9));
        draw_line_aa(canvas, cx - 30, cy - 26, cx + 30, cy + 26, 26, Color::rgb(248, 113, 113));

        let title = orbytscript::NO_CAMERA_MSG;
        let (tw, _) = measure_text(title, FontStyle::Ui14Bold);
        draw_text(canvas, cx - tw / 2, cy + 74, title, FontStyle::Ui14Bold, Color::WHITE);
        let detail = match cam::status() {
            Status::NoController => "Este equipo no tiene un controlador USB 3 (xHCI) compatible.",
            _ => "Conecta una webcam USB: OrbytOS la detectará automáticamente.",
        };
        let (dw, _) = measure_text(detail, FontStyle::Ui12);
        draw_text(canvas, cx - dw / 2, cy + 96, detail, FontStyle::Ui12, Color::rgba(255, 255, 255, 150));
        if let Some(e) = self.error.as_deref().filter(|e| *e != orbytscript::NO_CAMERA_MSG) {
            let (ew, _) = measure_text(e, FontStyle::Ui12);
            draw_text(canvas, cx - ew / 2, cy + 114, e, FontStyle::Ui12, Color::rgb(253, 186, 116));
        }
        let r = l.retry;
        fill_rounded_rect(canvas, r.x, r.y + 20, r.w, r.h, r.h / 2, Color::rgba(255, 255, 255, 30));
        stroke_rounded_rect(canvas, r.x, r.y + 20, r.w, r.h, r.h / 2, theme.accent.mul_alpha(200));
        let lbl = "Buscar de nuevo";
        let (lw, lh) = measure_text(lbl, FontStyle::Ui12);
        draw_text(canvas, r.x + (r.w - lw) / 2, r.y + 20 + (r.h - lh) / 2, lbl, FontStyle::Ui12, Color::WHITE);
    }

    fn render_top_bar(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, l: &Layout, now: u64, live: bool) {
        // Botones: cuadrícula y espejo
        for (r, on, kind) in [(l.grid_btn, self.grid, 0), (l.mirror_btn, self.mirror, 1)] {
            let bg = if on { Color::rgba(255, 255, 255, 52) } else { Color::rgba(0, 0, 0, 90) };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 10, bg);
            let fg = if on { theme.accent.lerp(Color::WHITE, 90) } else { Color::rgba(255, 255, 255, 200) };
            let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
            if kind == 0 {
                stroke_rounded_rect(canvas, cx - 9, cy - 8, 18, 16, 3, fg);
                canvas.fill_rect(cx - 3, cy - 8, 1, 16, fg);
                canvas.fill_rect(cx + 3, cy - 8, 1, 16, fg);
                canvas.fill_rect(cx - 9, cy - 3, 18, 1, fg);
                canvas.fill_rect(cx - 9, cy + 3, 18, 1, fg);
            } else {
                // Dos triángulos enfrentados (espejo)
                for k in 0..7 {
                    let hgt = 14 - k * 2;
                    canvas.fill_rect(cx - 3 - k - 1, cy - hgt / 2, 1, hgt, fg);
                    canvas.fill_rect(cx + 3 + k, cy - hgt / 2, 1, hgt, fg.mul_alpha(140));
                }
                canvas.fill_rect(cx, cy - 9, 1, 18, Color::rgba(255, 255, 255, 120));
            }
        }

        // Centro: grabación
        if let Some(rec) = self.rec.as_ref() {
            let secs = now.saturating_sub(rec.start_ms) / 1000;
            let s = format!("{:02}:{:02}", secs / 60, secs % 60);
            let (tw, _) = measure_text(&s, FontStyle::Ui14Bold);
            let w = tw + 40;
            let x = rect.x + (rect.w - w) / 2;
            fill_rounded_rect(canvas, x, rect.y + 13, w, 28, 14, Color::rgb(220, 38, 38));
            if (now / 500) % 2 == 0 {
                fill_circle_aa(canvas, x + 15, rect.y + 27, 4, Color::WHITE);
            }
            draw_text(canvas, x + 26, rect.y + 18, &s, FontStyle::Ui14Bold, Color::WHITE);
        }

        // Derecha: estado de la cámara
        let (label, dot) = if live {
            (self.cam_name.as_str(), Color::rgb(52, 211, 153))
        } else if self.holding {
            ("Conectando…", Color::rgb(251, 191, 36))
        } else {
            ("Sin cámara", Color::rgb(248, 113, 113))
        };
        let label = if label.is_empty() { "Webcam USB" } else { label };
        let (tw, _) = measure_text(label, FontStyle::Ui12);
        let tw = tw.min(rect.w / 3);
        let w = tw + 30;
        let x = rect.right() - w - 14;
        fill_rounded_rect(canvas, x, rect.y + 14, w, 26, 13, Color::rgba(0, 0, 0, 110));
        fill_circle_aa(canvas, x + 13, rect.y + 27, 4, dot);
        canvas.push_clip(Rect::new(x + 22, rect.y + 14, tw + 2, 26));
        draw_text(canvas, x + 22, rect.y + 20, label, FontStyle::Ui12, Color::rgba(255, 255, 255, 220));
        canvas.pop_clip();
    }

    fn render_bottom(&self, canvas: &mut Canvas, _rect: Rect, theme: &Theme, l: &Layout, now: u64) {
        let enabled = self.holding && self.frame.is_some();
        let busy = self.rec.is_some() || self.countdown_until.is_some();

        // Selector de modo
        for (r, m, lbl) in [(l.mode_photo, Mode::Photo, "FOTO"), (l.mode_video, Mode::Video, "VÍDEO")] {
            let sel = self.mode == m;
            let c = if sel {
                theme.accent.lerp(Color::rgb(255, 214, 10), 150)
            } else if busy {
                Color::rgba(255, 255, 255, 70)
            } else {
                Color::rgba(255, 255, 255, 170)
            };
            let (tw, _) = measure_text(lbl, FontStyle::Ui12);
            draw_text(canvas, r.x + (r.w - tw) / 2, r.y + 4, lbl, FontStyle::Ui12, c);
            if sel {
                fill_circle_aa(canvas, r.x + r.w / 2, r.y + 23, 2, c);
            }
        }

        // Disparador
        let (cx, cy, r) = (l.shutter_cx, l.shutter_cy, l.shutter_r);
        let ring = if enabled { Color::WHITE } else { Color::rgba(255, 255, 255, 90) };
        stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, r * 16, 30, ring);
        if self.rec.is_some() {
            fill_rounded_rect(canvas, cx - 13, cy - 13, 26, 26, 6, Color::rgb(239, 68, 68));
        } else if self.mode == Mode::Video {
            let c = if enabled { Color::rgb(239, 68, 68) } else { Color::rgba(239, 68, 68, 90) };
            fill_circle_aa(canvas, cx, cy, r - 6, c);
        } else {
            let pulse = if self.countdown_until.is_some() { ((now / 4) % 40) as u8 } else { 0 };
            let c = if enabled { Color::rgb(255 - pulse, 255 - pulse, 255 - pulse) } else { Color::rgba(255, 255, 255, 70) };
            fill_circle_aa(canvas, cx, cy, r - 6, c);
        }

        // Miniatura de la última captura
        let t = l.thumb;
        match self.last.as_ref() {
            Some(th) => {
                fill_rounded_rect(canvas, t.x - 2, t.y - 2, t.w + 4, t.h + 4, 12, Color::rgba(255, 255, 255, 230));
                canvas.push_clip(Rect::new(t.x, t.y, t.w, t.h));
                draw_cover(canvas, t, th.w, th.h, &th.rgba);
                canvas.pop_clip();
                // Esquinas redondeadas: "recorta" con el fondo del anillo.
                stroke_rounded_rect(canvas, t.x - 1, t.y - 1, t.w + 2, t.h + 2, 11, Color::rgba(255, 255, 255, 230));
                if th.is_video {
                    fill_rounded_rect(canvas, t.x + 4, t.bottom() - 16, 20, 12, 4, Color::rgba(0, 0, 0, 160));
                    for k in 0..6 {
                        canvas.fill_rect(t.x + 11 + k, t.bottom() - 13 + k / 2, 1, 6 - k, Color::WHITE);
                    }
                }
            }
            None => {
                stroke_rounded_rect(canvas, t.x, t.y, t.w, t.h, 10, Color::rgba(255, 255, 255, 90));
            }
        }

        // Temporizador
        let b = l.timer_btn;
        let (bx, by) = (b.x + b.w / 2, b.y + b.h / 2);
        let on = self.timer_secs > 0;
        fill_circle_aa(canvas, bx, by, 22, if on { Color::rgba(255, 255, 255, 46) } else { Color::rgba(0, 0, 0, 100) });
        let fg = if on { theme.accent.lerp(Color::rgb(255, 214, 10), 150) } else { Color::rgba(255, 255, 255, 210) };
        stroke_circle_subpixel(canvas, bx * 16 + 8, (by - 4) * 16 + 8, 8 * 16, 12, fg);
        canvas.fill_rect(bx - 3, by - 16, 7, 2, fg);
        draw_line_aa(canvas, bx, by - 4, bx, by - 9, 20, fg);
        draw_line_aa(canvas, bx, by - 4, bx + 4, by - 2, 20, fg);
        let lbl = match self.timer_secs {
            0 => "No",
            3 => "3 s",
            _ => "10 s",
        };
        let (tw, _) = measure_text(lbl, FontStyle::Ui12);
        draw_text(canvas, bx - tw / 2, by + 6, lbl, FontStyle::Ui12, fg);
    }
}

// ───────────────────────── Utilidades ─────────────────────────

/// Dibuja la imagen cubriendo el rectángulo entero (recorta lo que sobra, sin deformar).
fn draw_cover(canvas: &mut Canvas, r: Rect, fw: u32, fh: u32, rgba: &[u8]) {
    if fw == 0 || fh == 0 || r.w <= 0 || r.h <= 0 {
        return;
    }
    let (fw_i, fh_i) = (fw as i64, fh as i64);
    // Recorte de la fuente con la proporción del destino.
    let (sw, sh) = if fw_i * r.h as i64 > fh_i * r.w as i64 {
        ((fh_i * r.w as i64 / r.h as i64).max(1), fh_i)
    } else {
        (fw_i, (fw_i * r.h as i64 / r.w as i64).max(1))
    };
    let sx = (fw_i - sw) / 2;
    let sy = (fh_i - sh) / 2;
    canvas.blit_rgba_scaled(r.x, r.y, r.w, r.h, fw as i32, fh as i32, rgba, (sx as i32, sy as i32, sw as i32, sh as i32), 255);
}

fn flip_h(rgba: &mut [u8], w: u32, h: u32) {
    let (w, h) = (w as usize, h as usize);
    if rgba.len() < w * h * 4 {
        return;
    }
    for y in 0..h {
        let row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        let mut a = 0;
        let mut b = w - 1;
        while a < b {
            for k in 0..4 {
                row.swap(a * 4 + k, b * 4 + k);
            }
            a += 1;
            b -= 1;
        }
    }
}

fn draw_camera_glyph(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    stroke_rounded_rect(canvas, cx - 26, cy - 15, 52, 36, 8, c);
    stroke_rounded_rect(canvas, cx - 25, cy - 14, 50, 34, 7, c);
    fill_rounded_rect(canvas, cx - 9, cy - 21, 18, 7, 3, c);
    stroke_circle_subpixel(canvas, cx * 16 + 8, (cy + 3) * 16 + 8, 10 * 16, 18, c);
    fill_circle_aa(canvas, cx + 17, cy - 8, 2, c);
}

fn unique_path(dir: &str, prefix: &str, ext: &str) -> String {
    let dt = rtc::read_datetime();
    let base = format!(
        "{}/{}_{:04}{:02}{:02}_{:02}{:02}{:02}",
        dir, prefix, dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    );
    let mut p = format!("{}.{}", base, ext);
    let mut n = 2;
    while fs::exists(&p) {
        p = format!("{}_{}.{}", base, n, ext);
        n += 1;
    }
    p
}

fn make_thumb(path: &str, is_video: bool, w: u32, h: u32, rgba: &[u8]) -> Thumb {
    let tw = 104u32;
    let th = (h * tw / w.max(1)).max(1);
    Thumb { path: String::from(path), is_video, w: tw, h: th, rgba: resize_rgba_area(rgba, w, h, tw, th) }
}

/// Última foto hecha con la Cámara (`~/Pictures/foto_*`), para la miniatura.
fn load_last_photo() -> Option<Thumb> {
    let entries = fs::list_dir(PICTURES).ok()?;
    let name = entries
        .iter()
        .filter(|e| !e.is_dir && e.name.starts_with("foto_") && e.name.ends_with(".png"))
        .map(|e| e.name.clone())
        .max()?;
    let path = format!("{}/{}", PICTURES, name);
    let bytes = fs::read_file(&path).ok()?;
    let img = decode_image(&bytes).ok()?;
    Some(make_thumb(&path, false, img.width, img.height, &img.rgba))
}

/// Empaqueta frames JPEG en un AVI MJPEG estándar (se abre en cualquier reproductor).
fn build_mjpeg_avi(frames: &[Vec<u8>], w: u32, h: u32, dur_ms: u64) -> Vec<u8> {
    fn u32le(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn tag(v: &mut Vec<u8>, t: &[u8; 4]) {
        v.extend_from_slice(t);
    }
    let n = frames.len() as u32;
    let us_per_frame = ((dur_ms * 1000) / n.max(1) as u64) as u32;
    let max_frame = frames.iter().map(|f| f.len()).max().unwrap_or(0) as u32;

    // movi
    let mut movi = Vec::new();
    tag(&mut movi, b"movi");
    let mut idx = Vec::with_capacity(frames.len() * 16);
    for f in frames {
        let off = movi.len() as u32; // relativo al FOURCC 'movi'
        tag(&mut movi, b"00dc");
        u32le(&mut movi, f.len() as u32);
        movi.extend_from_slice(f);
        if f.len() % 2 == 1 {
            movi.push(0);
        }
        tag(&mut idx, b"00dc");
        u32le(&mut idx, 0x10);
        u32le(&mut idx, off);
        u32le(&mut idx, f.len() as u32);
    }

    // hdrl
    let mut strl = Vec::new();
    tag(&mut strl, b"strl");
    tag(&mut strl, b"strh");
    u32le(&mut strl, 56);
    tag(&mut strl, b"vids");
    tag(&mut strl, b"MJPG");
    u32le(&mut strl, 0); // flags
    u32le(&mut strl, 0); // priority + language
    u32le(&mut strl, 0); // initial frames
    u32le(&mut strl, us_per_frame.max(1)); // scale
    u32le(&mut strl, 1_000_000); // rate → fps = rate/scale
    u32le(&mut strl, 0); // start
    u32le(&mut strl, n);
    u32le(&mut strl, max_frame);
    u32le(&mut strl, 0xFFFF_FFFF);
    u32le(&mut strl, 0);
    strl.extend_from_slice(&0u16.to_le_bytes());
    strl.extend_from_slice(&0u16.to_le_bytes());
    strl.extend_from_slice(&(w as u16).to_le_bytes());
    strl.extend_from_slice(&(h as u16).to_le_bytes());
    tag(&mut strl, b"strf");
    u32le(&mut strl, 40);
    u32le(&mut strl, 40);
    u32le(&mut strl, w);
    u32le(&mut strl, h);
    strl.extend_from_slice(&1u16.to_le_bytes());
    strl.extend_from_slice(&24u16.to_le_bytes());
    tag(&mut strl, b"MJPG");
    u32le(&mut strl, w * h * 3);
    for _ in 0..4 {
        u32le(&mut strl, 0);
    }

    let mut hdrl = Vec::new();
    tag(&mut hdrl, b"hdrl");
    tag(&mut hdrl, b"avih");
    u32le(&mut hdrl, 56);
    u32le(&mut hdrl, us_per_frame);
    u32le(&mut hdrl, (max_frame as u64 * 1_000_000 / us_per_frame.max(1) as u64) as u32);
    u32le(&mut hdrl, 0);
    u32le(&mut hdrl, 0x10); // AVIF_HASINDEX
    u32le(&mut hdrl, n);
    u32le(&mut hdrl, 0);
    u32le(&mut hdrl, 1);
    u32le(&mut hdrl, max_frame);
    u32le(&mut hdrl, w);
    u32le(&mut hdrl, h);
    for _ in 0..4 {
        u32le(&mut hdrl, 0);
    }
    tag(&mut hdrl, b"LIST");
    u32le(&mut hdrl, strl.len() as u32);
    hdrl.extend_from_slice(&strl);

    let mut body = Vec::with_capacity(hdrl.len() + movi.len() + idx.len() + 64);
    tag(&mut body, b"AVI ");
    tag(&mut body, b"LIST");
    u32le(&mut body, hdrl.len() as u32);
    body.extend_from_slice(&hdrl);
    tag(&mut body, b"LIST");
    u32le(&mut body, movi.len() as u32);
    body.extend_from_slice(&movi);
    tag(&mut body, b"idx1");
    u32le(&mut body, idx.len() as u32);
    body.extend_from_slice(&idx);

    let mut out = vec![];
    tag(&mut out, b"RIFF");
    u32le(&mut out, body.len() as u32);
    out.extend_from_slice(&body);
    out
}

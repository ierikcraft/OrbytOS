use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::image::{decode_image, is_image_filename, resize_rgba_bilinear as resize_rgba_nearest};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist};

use crate::apps::AppAction;
use crate::theme::{Theme, ThemeMode};

const SIDEBAR_W: i32 = 154;
const FAVS_PATH: &str = "/Users/orbyt/.photos_favs.txt";
const PIC_DIR: &str = "/Users/orbyt/Pictures";
const SCAN_DIRS: [&str; 4] = [
    "/Users/orbyt/Pictures",
    "/Users/orbyt/Downloads",
    "/Users/orbyt/Desktop",
    "/Users/orbyt/Documents",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Album {
    All,
    Favorites,
    Camera,
}

struct PhotoEntry {
    path: String,
    name: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    thumb_w: u32,
    thumb_h: u32,
    thumb_rgba: Vec<u8>,
}

pub struct PhotosApp {
    album: Album,
    photos: Vec<PhotoEntry>,
    favs: BTreeSet<String>,
    selected: Option<usize>,
    zoom: i32, // 0=fit, 1=+35%, 2=+75%
    scroll_y: i32,
}

impl PhotosApp {
    pub fn new() -> Self {
        let favs = Self::load_favs();
        let mut app = Self {
            album: Album::All,
            photos: Vec::new(),
            favs,
            selected: None,
            zoom: 0,
            scroll_y: 0,
        };
        app.remove_old_samples();
        app.refresh();
        app
    }

    fn load_favs() -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        if let Ok(raw) = fs::read_to_string(FAVS_PATH) {
            for line in raw.lines() {
                let p = line.trim();
                if !p.is_empty() {
                    set.insert(String::from(p));
                }
            }
        }
        set
    }

    fn save_favs(&self) {
        let mut s = String::new();
        for f in &self.favs {
            s.push_str(f);
            s.push('\n');
        }
        let _ = fs::write_file(FAVS_PATH, s.as_bytes());
        persist::mark_dirty();
    }

    /// Earlier versions seeded three generated "photos"; they were never real pictures.
    fn remove_old_samples(&self) {
        let _ = fs::mkdir(PIC_DIR);
        let mut removed = false;
        for name in ["Atardecer_Orbyt.png", "Nebulosa_Azul.png", "Aurora_Boreal.png"] {
            let path = format!("{}/{}", PIC_DIR, name);
            if fs::exists(&path) && fs::remove(&path).is_ok() {
                removed = true;
            }
        }
        if removed {
            persist::mark_dirty();
        }
    }

    pub fn refresh(&mut self) {
        let prev_path = self.selected.and_then(|i| self.photos.get(i).map(|p| p.path.clone()));
        self.photos.clear();
        for dir in &SCAN_DIRS {
            let Ok(entries) = fs::list_dir(dir) else {
                continue;
            };
            for ent in entries {
                if ent.is_dir || !is_image_filename(&ent.name) {
                    continue;
                }
                let full = format!("{}/{}", dir, ent.name);
                if self.photos.iter().any(|p| p.path == full) {
                    continue;
                }
                let Ok(bytes) = fs::read_file(&full) else {
                    continue;
                };
                if let Ok(dec) = decode_image(&bytes) {
                    let tw = 148u32;
                    let th = 104u32;
                    let thumb = resize_rgba_nearest(&dec.rgba, dec.width, dec.height, tw, th);
                    self.photos.push(PhotoEntry {
                        path: full,
                        name: ent.name,
                        width: dec.width,
                        height: dec.height,
                        rgba: dec.rgba,
                        thumb_w: tw,
                        thumb_h: th,
                        thumb_rgba: thumb,
                    });
                }
            }
        }
        self.selected = prev_path.and_then(|p| self.photos.iter().position(|e| e.path == p));
    }

    pub fn open_file(&mut self, path: &str) {
        let norm = fs::normalize_path("/Users/orbyt", path);
        if let Some(idx) = self.photos.iter().position(|p| p.path == norm) {
            self.selected = Some(idx);
            self.zoom = 0;
            return;
        }
        if let Ok(bytes) = fs::read_file(&norm) {
            if let Ok(dec) = decode_image(&bytes) {
                let name = String::from(norm.rsplit('/').next().unwrap_or("imagen.png"));
                let tw = 148u32;
                let th = 104u32;
                let thumb = resize_rgba_nearest(&dec.rgba, dec.width, dec.height, tw, th);
                self.photos.push(PhotoEntry {
                    path: norm,
                    name,
                    width: dec.width,
                    height: dec.height,
                    rgba: dec.rgba,
                    thumb_w: tw,
                    thumb_h: th,
                    thumb_rgba: thumb,
                });
                self.selected = Some(self.photos.len() - 1);
                self.zoom = 0;
            }
        }
    }

    fn visible_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for (i, p) in self.photos.iter().enumerate() {
            let keep = match self.album {
                Album::All => true,
                Album::Favorites => self.favs.contains(&p.path),
                Album::Camera => {
                    p.name.starts_with("foto_") || p.path.starts_with("/Users/orbyt/Downloads")
                }
            };
            if keep {
                out.push(i);
            }
        }
        out
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.selected.is_none() {
            self.scroll_y = (self.scroll_y - delta * 36).max(0);
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        if let Some(idx) = self.selected.filter(|&i| i < self.photos.len()) {
            self.render_lightbox(canvas, rect, idx, theme);
            return;
        }

        // Left sidebar
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, 1, rect.h, theme.divider);
        draw_text(canvas, rect.x + 14, rect.y + 14, "Fotos", FontStyle::Ui14Bold, theme.text_primary);

        let albums = [
            (Album::All, "Todas las fotos", self.photos.len()),
            (Album::Favorites, "Favoritos", self.favs.len()),
            (
                Album::Camera,
                "Cámara",
                self.photos
                    .iter()
                    .filter(|p| p.name.starts_with("foto_") || p.path.starts_with("/Users/orbyt/Downloads"))
                    .count(),
            ),
        ];
        for (i, &(alb, lbl, cnt)) in albums.iter().enumerate() {
            let row = Rect::new(rect.x + 10, rect.y + 48 + i as i32 * 34, SIDEBAR_W - 20, 28);
            let active = self.album == alb;
            if active {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 7, theme.accent);
            }
            draw_text_clipped(
                canvas,
                row.x + 10,
                row.y + 6,
                row.w - 36,
                lbl,
                FontStyle::Ui12,
                if active { Color::WHITE } else { theme.text_primary },
            );
            let cs = format!("{}", cnt);
            draw_text(
                canvas,
                row.right() - 22,
                row.y + 6,
                &cs,
                FontStyle::Ui12,
                if active { Color::rgba(255, 255, 255, 210) } else { theme.text_muted },
            );
        }

        let main_r = Rect::new(rect.x + SIDEBAR_W + 1, rect.y, (rect.w - SIDEBAR_W - 1).max(120), rect.h);
        canvas.fill_rect(main_r.x, main_r.y, main_r.w, main_r.h, theme.window_bg);

        // Top toolbar
        let ref_btn = Rect::new(main_r.right() - 96, main_r.y + 10, 82, 24);
        fill_rounded_rect(canvas, ref_btn.x, ref_btn.y, ref_btn.w, ref_btn.h, 6, theme.surface_elevated);
        stroke_rounded_rect(canvas, ref_btn.x, ref_btn.y, ref_btn.w, ref_btn.h, 6, theme.divider);
        draw_text(canvas, ref_btn.x + 12, ref_btn.y + 5, "Actualizar", FontStyle::Ui12, theme.text_primary);

        let visible = self.visible_indices();
        let hdr = format!("{} elementos", visible.len());
        draw_text(canvas, main_r.x + 18, main_r.y + 14, &hdr, FontStyle::Ui12, theme.text_secondary);

        let vp = Rect::new(main_r.x, main_r.y + 42, main_r.w, (main_r.h - 42).max(20));
        canvas.push_clip(vp);
        if visible.is_empty() {
            let msg = "No hay fotos en este álbum";
            let mw = measure_text(msg, FontStyle::Ui14).0;
            draw_text(canvas, vp.x + (vp.w - mw) / 2, vp.y + vp.h / 2 - 10, msg, FontStyle::Ui14, theme.text_muted);
        } else {
            let cols = ((vp.w - 32) / 164).clamp(2, 4);
            let card_w = ((vp.w - 32 - (cols - 1) * 14) / cols).max(110);
            let card_h = 128;
            for (vi, &idx) in visible.iter().enumerate() {
                let col = (vi as i32) % cols;
                let row = (vi as i32) / cols;
                let cx = vp.x + 16 + col * (card_w + 14);
                let cy = vp.y + 8 + row * (card_h + 14) - self.scroll_y;
                if cy + card_h < vp.y || cy > vp.bottom() {
                    continue;
                }
                let p = &self.photos[idx];
                fill_rounded_rect(canvas, cx, cy, card_w, card_h, 9, theme.surface_elevated);
                stroke_rounded_rect(canvas, cx, cy, card_w, card_h, 9, theme.divider);

                let img_r = Rect::new(cx + 6, cy + 6, card_w - 12, card_h - 32);
                canvas.blit_rgba_scaled(
                    img_r.x,
                    img_r.y,
                    img_r.w,
                    img_r.h,
                    p.thumb_w as i32,
                    p.thumb_h as i32,
                    &p.thumb_rgba,
                    (0, 0, p.thumb_w as i32, p.thumb_h as i32),
                    255,
                );
                if self.favs.contains(&p.path) {
                    fill_rounded_rect(canvas, cx + card_w - 26, cy + 10, 18, 16, 4, Color::rgba(239, 68, 68, 210));
                    draw_text(canvas, cx + card_w - 20, cy + 11, "*", FontStyle::Ui12, Color::WHITE);
                }
                draw_text_clipped(canvas, cx + 8, cy + card_h - 21, card_w - 16, &p.name, FontStyle::Ui12, theme.text_primary);
            }
        }
        canvas.pop_clip();
    }

    fn render_lightbox(&self, canvas: &mut Canvas, rect: Rect, idx: usize, theme: &Theme) {
        let p = &self.photos[idx];
        let bg = if theme.mode == ThemeMode::Dark { Color::rgb(12, 14, 20) } else { Color::rgb(26, 28, 36) };
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, bg);

        let top_bar = Rect::new(rect.x, rect.y, rect.w, 40);
        canvas.fill_rect(top_bar.x, top_bar.y, top_bar.w, top_bar.h, Color::rgba(24, 28, 38, 220));
        canvas.fill_rect(top_bar.x, top_bar.bottom() - 1, top_bar.w, 1, Color::rgba(255, 255, 255, 28));

        fill_rounded_rect(canvas, rect.x + 12, rect.y + 8, 74, 24, 6, Color::rgba(255, 255, 255, 24));
        orbyt_gfx::glyphs::draw_chevron(canvas, rect.x + 24, rect.y + 20, 12, false, Color::WHITE);
        draw_text(canvas, rect.x + 34, rect.y + 13, "Volver", FontStyle::Ui12, Color::WHITE);
        draw_text_clipped(canvas, rect.x + 98, rect.y + 12, (rect.w - 480).max(80), &format!("{} ({}x{})", p.name, p.width, p.height), FontStyle::Ui12, Color::rgb(220, 226, 238));

        let fav = self.favs.contains(&p.path);
        let btns = [
            (rect.right() - 368, 108, "Usar como fondo", false),
            (rect.right() - 252, 70, if fav { "Fav: ON" } else { "Fav" }, fav),
            (rect.right() - 174, 34, "-", false),
            (rect.right() - 134, 34, "+", false),
            (rect.right() - 92, 80, "Eliminar", false),
        ];
        for (bx, bw, lbl, act) in btns {
            let col = if act { Color::rgb(239, 68, 68) } else { Color::rgba(255, 255, 255, 26) };
            fill_rounded_rect(canvas, bx, rect.y + 8, bw, 24, 6, col);
            draw_text(canvas, bx + 10, rect.y + 13, lbl, FontStyle::Ui12, Color::WHITE);
        }

        let stage = Rect::new(rect.x + 16, rect.y + 52, (rect.w - 32).max(40), (rect.h - 68).max(40));
        let scale_num = match self.zoom {
            1 => 135,
            2 => 175,
            _ => 100,
        };
        let iw = p.width.max(1) as i32;
        let ih = p.height.max(1) as i32;
        let fit_w;
        let fit_h;
        if iw * stage.h > ih * stage.w {
            fit_w = (stage.w * scale_num / 100).min(stage.w);
            fit_h = ((fit_w * ih) / iw).min(stage.h);
        } else {
            fit_h = (stage.h * scale_num / 100).min(stage.h);
            fit_w = ((fit_h * iw) / ih).min(stage.w);
        }
        let dx = stage.x + (stage.w - fit_w) / 2;
        let dy = stage.y + (stage.h - fit_h) / 2;
        canvas.blit_rgba_scaled(dx, dy, fit_w, fit_h, iw, ih, &p.rgba, (0, 0, iw, ih), 255);
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some(idx) = self.selected.filter(|&i| i < self.photos.len()) {
            if my < rect.y + 40 {
                if Rect::new(rect.x + 12, rect.y + 8, 74, 24).contains(mx, my) {
                    self.selected = None;
                    return AppAction::None;
                }
                if Rect::new(rect.right() - 368, rect.y + 8, 108, 24).contains(mx, my) {
                    return AppAction::SetWallpaperImage(self.photos[idx].path.clone());
                }
                if Rect::new(rect.right() - 252, rect.y + 8, 70, 24).contains(mx, my) {
                    let path = self.photos[idx].path.clone();
                    if self.favs.contains(&path) {
                        self.favs.remove(&path);
                    } else {
                        self.favs.insert(path);
                    }
                    self.save_favs();
                    return AppAction::None;
                }
                if Rect::new(rect.right() - 174, rect.y + 8, 34, 24).contains(mx, my) {
                    self.zoom = (self.zoom - 1).max(0);
                    return AppAction::None;
                }
                if Rect::new(rect.right() - 134, rect.y + 8, 34, 24).contains(mx, my) {
                    self.zoom = (self.zoom + 1).min(2);
                    return AppAction::None;
                }
                if Rect::new(rect.right() - 92, rect.y + 8, 80, 24).contains(mx, my) {
                    let path = self.photos[idx].path.clone();
                    if !fs::is_system_path(&path) {
                        let _ = fs::move_to_trash(&path);
                        self.favs.remove(&path);
                        self.save_favs();
                        self.selected = None;
                        self.refresh();
                    }
                    return AppAction::None;
                }
            }
            return AppAction::None;
        }

        if mx < rect.x + SIDEBAR_W {
            for (i, alb) in [Album::All, Album::Favorites, Album::Camera].iter().enumerate() {
                if Rect::new(rect.x + 10, rect.y + 48 + i as i32 * 34, SIDEBAR_W - 20, 28).contains(mx, my) {
                    self.album = *alb;
                    self.scroll_y = 0;
                    return AppAction::None;
                }
            }
            return AppAction::None;
        }

        let main_r = Rect::new(rect.x + SIDEBAR_W + 1, rect.y, (rect.w - SIDEBAR_W - 1).max(120), rect.h);
        if Rect::new(main_r.right() - 96, main_r.y + 10, 82, 24).contains(mx, my) {
            self.refresh();
            return AppAction::None;
        }

        let vp = Rect::new(main_r.x, main_r.y + 42, main_r.w, (main_r.h - 42).max(20));
        if vp.contains(mx, my) {
            let cols = ((vp.w - 32) / 164).clamp(2, 4);
            let card_w = ((vp.w - 32 - (cols - 1) * 14) / cols).max(110);
            let card_h = 128;
            let visible = self.visible_indices();
            for (vi, &idx) in visible.iter().enumerate() {
                let col = (vi as i32) % cols;
                let row = (vi as i32) / cols;
                let cx = vp.x + 16 + col * (card_w + 14);
                let cy = vp.y + 8 + row * (card_h + 14) - self.scroll_y;
                if Rect::new(cx, cy, card_w, card_h).contains(mx, my) {
                    self.selected = Some(idx);
                    self.zoom = 0;
                    return AppAction::None;
                }
            }
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if self.selected.is_some() {
            match key.code {
                KeyCode::Escape => self.selected = None,
                KeyCode::Left => {
                    if let Some(i) = self.selected {
                        self.selected = Some(if i == 0 { self.photos.len().saturating_sub(1) } else { i - 1 });
                    }
                }
                KeyCode::Right => {
                    if let Some(i) = self.selected {
                        if !self.photos.is_empty() {
                            self.selected = Some((i + 1) % self.photos.len());
                        }
                    }
                }
                KeyCode::Char('+') | KeyCode::Char('=') => self.zoom = (self.zoom + 1).min(2),
                KeyCode::Char('-') => self.zoom = (self.zoom - 1).max(0),
                _ => {}
            }
        }
        AppAction::None
    }
}

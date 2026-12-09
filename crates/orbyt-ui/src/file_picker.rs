//! Modal unificado de selección de archivos estilo Finder (`ExplorerApp`).
//! Compartido por `FileKit` (OrbytScript) y el importador PNG de `Craft`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_finder_icon_18, draw_image_icon_18, draw_orp_icon_18};
use orbyt_gfx::png::decode_png;
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs::{self, DirEntry};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::timer;

use crate::theme::Theme;

const PICKER_FAVORITES: [(&str, &str); 7] = [
    ("Inicio", "/Users/orbyt"),
    ("Desktop", "/Users/orbyt/Desktop"),
    ("Documents", "/Users/orbyt/Documents"),
    ("Descargas", "/Users/orbyt/Downloads"),
    ("Projects", "/Users/orbyt/Projects"),
    ("Applications", "/Applications"),
    ("Raíz /", "/"),
];

pub enum PickerResult {
    Open,
    Cancelled,
    Selected(String),
}

struct PickerLayout {
    modal: Rect,
    title_bar: Rect,
    close_btn: Rect,
    sidebar: Rect,
    sb_rows_y: i32,
    sb_row_h: i32,
    main_x: i32,
    main_w: i32,
    back_btn: Rect,
    up_btn: Rect,
    path_x: i32,
    path_w: i32,
    hdr_y: i32,
    hdr_h: i32,
    list_rect: Rect,
    row_h: i32,
    kind_col_x: Option<i32>,
    size_col_x: i32,
    foot_rect: Rect,
    cancel_btn: Rect,
    ok_btn: Rect,
}

pub struct FilePickerModal {
    title: String,
    cwd: String,
    history: Vec<String>,
    filter: String,
    entries: Vec<DirEntry>,
    selected: Option<usize>,
    scroll_row: usize,
    last_click_idx: Option<usize>,
    last_click_ms: u64,
    preview_png: Option<(String, u32, u32, Vec<u8>)>,
}

impl FilePickerModal {
    pub fn new(title: &str, start_dir: &str, filter: &str) -> Self {
        let initial = if fs::is_dir(start_dir) {
            String::from(start_dir)
        } else if fs::is_dir("/Users/orbyt") {
            String::from("/Users/orbyt")
        } else {
            String::from("/")
        };
        let mut picker = Self {
            title: String::from(title),
            cwd: initial,
            history: Vec::new(),
            filter: String::from(filter),
            entries: Vec::new(),
            selected: None,
            scroll_row: 0,
            last_click_idx: None,
            last_click_ms: 0,
            preview_png: None,
        };
        picker.refresh();
        picker
    }

    fn layout(bounds: Rect) -> PickerLayout {
        let mw = if bounds.w <= 344 {
            (bounds.w - 12).max(210)
        } else {
            (bounds.w - 24).clamp(320, 580)
        };
        let mh = if bounds.h <= 264 {
            (bounds.h - 12).max(180)
        } else {
            (bounds.h - 24).clamp(240, 390)
        };
        let mx = bounds.x + (bounds.w - mw) / 2;
        let my = bounds.y + (bounds.h - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);

        let title_h = 32;
        let foot_h = 44;
        let content_y = my + title_h + 1;
        let content_h = (mh - title_h - 1 - foot_h - 1).max(100);

        let sidebar_w = if mw >= 440 {
            136
        } else if mw >= 320 {
            108
        } else {
            82
        };
        let sidebar = Rect::new(mx, content_y, sidebar_w, content_h);
        let main_x = mx + sidebar_w + 1;
        let main_w = (mw - sidebar_w - 1).max(110);

        let tb_h = 34;
        let back_btn = Rect::new(main_x + 8, content_y + 6, 26, 22);
        let up_btn = Rect::new(main_x + 38, content_y + 6, 26, 22);
        let path_x = main_x + 70;
        let path_w = (main_x + main_w - 8 - path_x).max(30);

        let hdr_y = content_y + tb_h + 1;
        let hdr_h = 22;
        let list_y = hdr_y + hdr_h + 2;
        let list_h = (content_y + content_h - list_y - 2).max(40);
        let list_rect = Rect::new(main_x, list_y, main_w, list_h);

        let size_w = 58;
        let size_col_x = main_x + main_w - size_w;
        let kind_col_x = if main_w >= 260 {
            Some(size_col_x - 94)
        } else {
            None
        };

        let foot_y = my + mh - foot_h;
        let foot_rect = Rect::new(mx, foot_y, mw, foot_h);
        let (ok_w, cancel_w) = if mw < 340 { (88, 72) } else { (104, 84) };
        let btn_y = foot_y + (foot_h - 26) / 2;
        let ok_btn = Rect::new(mx + mw - 12 - ok_w, btn_y, ok_w, 26);
        let cancel_btn = Rect::new(ok_btn.x - 8 - cancel_w, btn_y, cancel_w, 26);

        PickerLayout {
            modal,
            title_bar: Rect::new(mx, my, mw, title_h),
            close_btn: Rect::new(mx + mw - 30, my + 5, 22, 22),
            sidebar,
            sb_rows_y: content_y + 28,
            sb_row_h: 24,
            main_x,
            main_w,
            back_btn,
            up_btn,
            path_x,
            path_w,
            hdr_y,
            hdr_h,
            list_rect,
            row_h: 24,
            kind_col_x,
            size_col_x,
            foot_rect,
            cancel_btn,
            ok_btn,
        }
    }

    fn refresh(&mut self) {
        let mut raw = fs::list_dir(&self.cwd).unwrap_or_default();
        let flt = self.filter.to_ascii_lowercase();
        raw.retain(|e| {
            let name_l = e.name.to_ascii_lowercase();
            let matches_filter = flt.is_empty()
                || flt
                    .split(',')
                    .any(|f| !f.trim().is_empty() && name_l.contains(f.trim()));
            !e.name.starts_with('.') && (e.is_dir || matches_filter)
        });
        raw.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
        self.entries = raw;
        self.selected = None;
        self.scroll_row = 0;
        self.last_click_idx = None;
        self.preview_png = None;
    }

    fn entry_full_path(&self, name: &str) -> String {
        if self.cwd == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", self.cwd, name)
        }
    }

    fn navigate_to(&mut self, path: &str, record_history: bool) {
        let norm = fs::normalize_path(&self.cwd, path);
        if fs::is_dir(&norm) {
            if record_history && norm != self.cwd {
                self.history.push(self.cwd.clone());
                if self.history.len() > 24 {
                    self.history.remove(0);
                }
            }
            self.cwd = norm;
            self.refresh();
        }
    }

    fn go_up(&mut self) {
        if self.cwd == "/" {
            return;
        }
        let parent = fs::normalize_path(&self.cwd, "..");
        self.navigate_to(&parent, true);
    }

    fn go_back(&mut self) {
        while let Some(prev) = self.history.pop() {
            if fs::is_dir(&prev) && prev != self.cwd {
                self.cwd = prev;
                self.refresh();
                return;
            }
        }
    }

    fn update_preview_for_selection(&mut self) {
        self.preview_png = None;
        let Some(idx) = self.selected else { return };
        let Some(ent) = self.entries.get(idx) else { return };
        if ent.is_dir || !ent.name.to_ascii_lowercase().ends_with(".png") {
            return;
        }
        let full = self.entry_full_path(&ent.name);
        if let Ok(bytes) = fs::read_file(&full) {
            if let Ok(dec) = decode_png(&bytes) {
                self.preview_png = Some((full, dec.width, dec.height, dec.rgba));
            }
        }
    }

    fn select_index(&mut self, idx: usize, max_visible: usize) {
        if idx >= self.entries.len() {
            return;
        }
        self.selected = Some(idx);
        if idx < self.scroll_row {
            self.scroll_row = idx;
        } else if max_visible > 0 && idx >= self.scroll_row + max_visible {
            self.scroll_row = idx + 1 - max_visible;
        }
        self.update_preview_for_selection();
    }

    fn selected_file_path(&self) -> Option<String> {
        let ent = self.selected.and_then(|i| self.entries.get(i))?;
        if ent.is_dir {
            None
        } else {
            Some(self.entry_full_path(&ent.name))
        }
    }

    fn format_size(bytes: usize) -> String {
        if bytes >= 1024 {
            format!("{} KB", (bytes + 512) / 1024)
        } else {
            format!("{} B", bytes)
        }
    }

    pub fn render(&self, canvas: &mut Canvas, bounds: Rect, theme: &Theme) {
        canvas.fill_rect_alpha(bounds.x, bounds.y, bounds.w, bounds.h, Color::rgba(4, 6, 12, 165));
        let lo = Self::layout(bounds);
        let m = lo.modal;

        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 12, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 12, theme.accent);

        // Top title bar
        canvas.fill_rect(m.x + 1, m.y + 1, m.w - 2, lo.title_bar.h - 1, theme.surface_elevated.with_alpha(155));
        canvas.fill_rect(m.x + 1, lo.title_bar.bottom(), m.w - 2, 1, theme.divider);

        let filter_pill_w = if !self.filter.is_empty() && m.w >= 360 {
            measure_text(&self.filter, FontStyle::Ui12).0 + 56
        } else {
            0
        };
        let title_max_w = (lo.close_btn.x - (m.x + 14) - filter_pill_w - 8).max(60);
        draw_text_clipped(
            canvas,
            m.x + 14,
            m.y + 8,
            title_max_w,
            &self.title,
            FontStyle::Ui14Bold,
            theme.text_primary,
        );

        if filter_pill_w > 0 {
            let pill_txt = format!("Filtro: {}", self.filter);
            let pw = measure_text(&pill_txt, FontStyle::Ui12).0 + 12;
            let px = lo.close_btn.x - pw - 8;
            fill_rounded_rect(canvas, px, m.y + 6, pw, 20, 6, theme.accent.with_alpha(40));
            draw_text(canvas, px + 6, m.y + 9, &pill_txt, FontStyle::Ui12, theme.accent);
        }

        // Close button
        fill_rounded_rect(canvas, lo.close_btn.x, lo.close_btn.y, lo.close_btn.w, lo.close_btn.h, 5, theme.surface_elevated);
        draw_text(canvas, lo.close_btn.x + 7, lo.close_btn.y + 4, "×", FontStyle::Ui14, theme.text_secondary);

        // Left Sidebar ("Favoritos") matching ExplorerApp
        canvas.fill_rect(lo.sidebar.x + 1, lo.sidebar.y, lo.sidebar.w - 1, lo.sidebar.h, theme.sidebar_bg);
        canvas.fill_rect(lo.sidebar.right(), lo.sidebar.y, 1, lo.sidebar.h, theme.divider);
        draw_text_clipped(
            canvas,
            lo.sidebar.x + 12,
            lo.sidebar.y + 8,
            lo.sidebar.w - 18,
            "Favoritos",
            FontStyle::Ui12,
            theme.text_muted,
        );

        let show_sb_icons = lo.sidebar.w >= 116;
        for (i, &(label, path)) in PICKER_FAVORITES.iter().enumerate() {
            let iy = lo.sb_rows_y + i as i32 * lo.sb_row_h;
            if iy + lo.sb_row_h > lo.sidebar.bottom() - 4 {
                break;
            }
            let active = self.cwd == path;
            if active {
                fill_rounded_rect(
                    canvas,
                    lo.sidebar.x + 6,
                    iy,
                    lo.sidebar.w - 12,
                    lo.sb_row_h - 2,
                    6,
                    theme.accent.with_alpha(45),
                );
            }
            if show_sb_icons {
                draw_finder_icon_18(canvas, lo.sidebar.x + 11, iy + 2, true, false);
            }
            let tx = if show_sb_icons { lo.sidebar.x + 33 } else { lo.sidebar.x + 12 };
            let tw = (lo.sidebar.right() - tx - 8).max(20);
            draw_text_clipped(
                canvas,
                tx,
                iy + 4,
                tw,
                label,
                FontStyle::Ui12,
                if active { theme.accent } else { theme.text_primary },
            );
        }

        // Right Pane Toolbar
        let tb_y = lo.sidebar.y;
        canvas.fill_rect(lo.main_x, lo.hdr_y - 1, lo.main_w, 1, theme.divider);
        let back_enabled = !self.history.is_empty();
        fill_rounded_rect(canvas, lo.back_btn.x, lo.back_btn.y, lo.back_btn.w, lo.back_btn.h, 5, theme.surface_elevated);
        draw_text(
            canvas,
            lo.back_btn.x + 9,
            lo.back_btn.y + 3,
            "<",
            FontStyle::Ui14Bold,
            if back_enabled { theme.text_primary } else { theme.text_muted },
        );
        let up_enabled = self.cwd != "/";
        fill_rounded_rect(canvas, lo.up_btn.x, lo.up_btn.y, lo.up_btn.w, lo.up_btn.h, 5, theme.surface_elevated);
        draw_text(
            canvas,
            lo.up_btn.x + 9,
            lo.up_btn.y + 3,
            "^",
            FontStyle::Ui14Bold,
            if up_enabled { theme.text_primary } else { theme.text_muted },
        );
        draw_text_clipped(canvas, lo.path_x, tb_y + 9, lo.path_w, &self.cwd, FontStyle::Ui12, theme.text_secondary);

        // Column header bar
        canvas.fill_rect(lo.main_x, lo.hdr_y, lo.main_w, lo.hdr_h, theme.surface_elevated.with_alpha(120));
        draw_text(canvas, lo.main_x + 12, lo.hdr_y + 4, "Nombre", FontStyle::Ui12, theme.text_secondary);
        if let Some(kx) = lo.kind_col_x {
            draw_text(canvas, kx, lo.hdr_y + 4, "Tipo", FontStyle::Ui12, theme.text_secondary);
        }
        draw_text(canvas, lo.size_col_x, lo.hdr_y + 4, "Tamaño", FontStyle::Ui12, theme.text_secondary);

        // Entries list
        let max_rows = (lo.list_rect.h / lo.row_h).max(1) as usize;
        if self.entries.is_empty() {
            let msg = if self.filter.is_empty() {
                "Carpeta vacía"
            } else {
                "Sin coincidencias en esta carpeta"
            };
            let mw = measure_text(msg, FontStyle::Ui12).0;
            draw_text_clipped(
                canvas,
                lo.main_x + ((lo.main_w - mw) / 2).max(8),
                lo.list_rect.y + lo.list_rect.h / 2 - 7,
                lo.main_w - 16,
                msg,
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            let start = self.scroll_row.min(self.entries.len().saturating_sub(1));
            for (vis, (idx, ent)) in self.entries.iter().enumerate().skip(start).take(max_rows).enumerate() {
                let ry = lo.list_rect.y + vis as i32 * lo.row_h;
                let sel = self.selected == Some(idx);
                if sel {
                    fill_rounded_rect(canvas, lo.main_x + 6, ry, lo.main_w - 12, lo.row_h - 2, 6, theme.accent);
                } else if idx % 2 == 1 {
                    fill_rounded_rect(
                        canvas,
                        lo.main_x + 6,
                        ry,
                        lo.main_w - 12,
                        lo.row_h - 2,
                        4,
                        theme.surface_elevated.with_alpha(70),
                    );
                }

                let lower = ent.name.to_ascii_lowercase();
                let is_png = !ent.is_dir && lower.ends_with(".png");
                let is_orp = !ent.is_dir && (lower.ends_with(".orp") || lower.ends_with(".orbytpackage"));
                let is_code = !ent.is_dir
                    && (lower.ends_with(".rs")
                        || lower.ends_with(".orb")
                        || lower.ends_with(".conf")
                        || lower.ends_with(".md")
                        || lower.ends_with(".html")
                        || lower.ends_with(".htm"));

                if is_png {
                    draw_image_icon_18(canvas, lo.main_x + 12, ry + 2);
                } else if is_orp {
                    draw_orp_icon_18(canvas, lo.main_x + 12, ry + 2);
                } else {
                    draw_finder_icon_18(canvas, lo.main_x + 12, ry + 2, ent.is_dir, is_code);
                }

                let fg = if sel { Color::WHITE } else { theme.text_primary };
                let fg_sec = if sel { Color::rgba(255, 255, 255, 215) } else { theme.text_secondary };

                let name_right = lo.kind_col_x.unwrap_or(lo.size_col_x);
                let name_w = (name_right - (lo.main_x + 36) - 6).max(30);
                draw_text_clipped(canvas, lo.main_x + 36, ry + 4, name_w, &ent.name, FontStyle::Ui12, fg);

                if let Some(kx) = lo.kind_col_x {
                    let kind = if ent.is_dir {
                        "Carpeta"
                    } else if is_orp {
                        "Paquete .orp"
                    } else if is_png {
                        "Imagen PNG"
                    } else if lower.ends_with(".orb") {
                        "OrbytScript"
                    } else if lower.ends_with(".wav") {
                        "Audio WAV"
                    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
                        "Página Web"
                    } else {
                        "Archivo"
                    };
                    draw_text_clipped(canvas, kx, ry + 4, lo.size_col_x - kx - 6, kind, FontStyle::Ui12, fg_sec);
                }

                let size_s = if ent.is_dir {
                    String::from("--")
                } else {
                    Self::format_size(ent.size)
                };
                draw_text(canvas, lo.size_col_x, ry + 4, &size_s, FontStyle::Ui12, fg_sec);
            }
        }

        // Bottom Footer Bar with optional PNG thumbnail preview + Cancel/Select
        canvas.fill_rect(lo.foot_rect.x + 1, lo.foot_rect.y, lo.foot_rect.w - 2, 1, theme.divider);
        canvas.fill_rect(
            lo.foot_rect.x + 1,
            lo.foot_rect.y + 1,
            lo.foot_rect.w - 2,
            lo.foot_rect.h - 2,
            theme.surface_elevated.with_alpha(120),
        );

        let info_max_w = (lo.cancel_btn.x - (lo.foot_rect.x + 14) - 8).max(0);
        if info_max_w >= 85 {
            if let Some((ref full, pw, ph, ref rgba)) = self.preview_png {
                let py = lo.foot_rect.y + (lo.foot_rect.h - 28) / 2;
                let px = lo.foot_rect.x + 12;
                for r in 0..4i32 {
                    for c in 0..4i32 {
                        let chk = if (r + c) % 2 == 0 {
                            Color::rgb(62, 68, 82)
                        } else {
                            Color::rgb(82, 90, 108)
                        };
                        canvas.fill_rect(px + c * 7, py + r * 7, 7, 7, chk);
                    }
                }
                let thumb = orbyt_gfx::image::resize_rgba_smart(rgba, pw, ph, 28, 28);
                canvas.blit_rgba(px, py, 28, 28, &thumb);
                stroke_rounded_rect(canvas, px - 1, py - 1, 30, 30, 4, theme.divider);
                let leaf = full.rsplit('/').next().unwrap_or(full);
                let txt_w = (lo.cancel_btn.x - (px + 36) - 8).max(20);
                draw_text_clipped(canvas, px + 36, py + 1, txt_w, leaf, FontStyle::Ui12, theme.text_primary);
                draw_text_clipped(
                    canvas,
                    px + 36,
                    py + 15,
                    txt_w,
                    &format!("{}x{} px", pw, ph),
                    FontStyle::Ui12,
                    theme.text_muted,
                );
            } else {
                let summary = if let Some(ent) = self.selected.and_then(|i| self.entries.get(i)) {
                    format!("Seleccionado: {}", ent.name)
                } else {
                    format!("{} elementos", self.entries.len())
                };
                draw_text_clipped(
                    canvas,
                    lo.foot_rect.x + 14,
                    lo.foot_rect.y + 15,
                    info_max_w,
                    &summary,
                    FontStyle::Ui12,
                    theme.text_secondary,
                );
            }
        }

        // Cancel & Select buttons
        fill_rounded_rect(canvas, lo.cancel_btn.x, lo.cancel_btn.y, lo.cancel_btn.w, lo.cancel_btn.h, 6, theme.surface_elevated);
        stroke_rounded_rect(canvas, lo.cancel_btn.x, lo.cancel_btn.y, lo.cancel_btn.w, lo.cancel_btn.h, 6, theme.divider);
        let cw = measure_text("Cancelar", FontStyle::Ui12).0;
        draw_text(
            canvas,
            lo.cancel_btn.x + (lo.cancel_btn.w - cw) / 2,
            lo.cancel_btn.y + 6,
            "Cancelar",
            FontStyle::Ui12,
            theme.text_primary,
        );

        let can_pick = self.selected_file_path().is_some();
        fill_rounded_rect(
            canvas,
            lo.ok_btn.x,
            lo.ok_btn.y,
            lo.ok_btn.w,
            lo.ok_btn.h,
            6,
            if can_pick { theme.accent } else { theme.divider },
        );
        let sw = measure_text("Seleccionar", FontStyle::Ui12).0;
        draw_text(
            canvas,
            lo.ok_btn.x + (lo.ok_btn.w - sw) / 2,
            lo.ok_btn.y + 6,
            "Seleccionar",
            FontStyle::Ui12,
            if can_pick { Color::WHITE } else { theme.text_muted },
        );
    }

    pub fn on_mouse_down(&mut self, bounds: Rect, mx: i32, my: i32) -> PickerResult {
        let lo = Self::layout(bounds);
        if !lo.modal.contains(mx, my) || lo.close_btn.contains(mx, my) || lo.cancel_btn.contains(mx, my) {
            return PickerResult::Cancelled;
        }

        if lo.ok_btn.contains(mx, my) {
            if let Some(full) = self.selected_file_path() {
                return PickerResult::Selected(full);
            }
            return PickerResult::Open;
        }

        if lo.back_btn.contains(mx, my) {
            self.go_back();
            return PickerResult::Open;
        }
        if lo.up_btn.contains(mx, my) {
            self.go_up();
            return PickerResult::Open;
        }

        // Sidebar clicks
        if lo.sidebar.contains(mx, my) {
            for (i, &(_, path)) in PICKER_FAVORITES.iter().enumerate() {
                let iy = lo.sb_rows_y + i as i32 * lo.sb_row_h;
                if iy + lo.sb_row_h > lo.sidebar.bottom() - 4 {
                    break;
                }
                if Rect::new(lo.sidebar.x + 4, iy, lo.sidebar.w - 8, lo.sb_row_h).contains(mx, my) {
                    self.navigate_to(path, true);
                    return PickerResult::Open;
                }
            }
            return PickerResult::Open;
        }

        // File list rows
        if lo.list_rect.contains(mx, my) && !self.entries.is_empty() {
            let vis = ((my - lo.list_rect.y) / lo.row_h).max(0) as usize;
            let idx = self.scroll_row + vis;
            if let Some(ent) = self.entries.get(idx).cloned() {
                let full = self.entry_full_path(&ent.name);
                if ent.is_dir {
                    self.navigate_to(&full, true);
                    return PickerResult::Open;
                }
                let now = timer::uptime_ms();
                let is_dbl = self.last_click_idx == Some(idx) && now.saturating_sub(self.last_click_ms) <= 450;
                self.last_click_idx = Some(idx);
                self.last_click_ms = now;
                let max_vis = (lo.list_rect.h / lo.row_h).max(1) as usize;
                self.select_index(idx, max_vis);
                if is_dbl {
                    return PickerResult::Selected(full);
                }
            }
        }

        PickerResult::Open
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.entries.len().saturating_sub(1);
        if delta > 0 {
            self.scroll_row = (self.scroll_row + delta as usize).min(max_s);
        } else if delta < 0 {
            self.scroll_row = self.scroll_row.saturating_sub((-delta) as usize);
        }
    }

    pub fn on_key(&mut self, bounds: Rect, key: KeyEvent) -> PickerResult {
        if !key.pressed {
            return PickerResult::Open;
        }
        let lo = Self::layout(bounds);
        let max_vis = (lo.list_rect.h / lo.row_h).max(1) as usize;
        match key.code {
            KeyCode::Escape => return PickerResult::Cancelled,
            KeyCode::Backspace => self.go_up(),
            KeyCode::Up if !self.entries.is_empty() => {
                let next = match self.selected {
                    Some(i) => i.saturating_sub(1),
                    None => 0,
                };
                self.select_index(next, max_vis);
            }
            KeyCode::Down if !self.entries.is_empty() => {
                let next = match self.selected {
                    Some(i) => (i + 1).min(self.entries.len() - 1),
                    None => 0,
                };
                self.select_index(next, max_vis);
            }
            KeyCode::Enter => {
                if let Some(idx) = self.selected {
                    if let Some(ent) = self.entries.get(idx).cloned() {
                        let full = self.entry_full_path(&ent.name);
                        if ent.is_dir {
                            self.navigate_to(&full, true);
                        } else {
                            return PickerResult::Selected(full);
                        }
                    }
                }
            }
            _ => {}
        }
        PickerResult::Open
    }
}

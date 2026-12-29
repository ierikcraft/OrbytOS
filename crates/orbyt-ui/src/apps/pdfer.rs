//! `PDFer`: visor nativo de PDF para OrbytOS.
//! Abre PDFs del disco (Explorer, selector de archivos) y los que Dolphin guarda en Descargas.
//! El motor (análisis, fuentes, rasterizado) vive en `crate::pdf`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::glyphs::draw_chevron;
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::AppAction;
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::i18n::tr;
use crate::pdf::{render, Doc};
use crate::prefs;
use crate::theme::Theme;

const DOWNLOADS_DIR: &str = "/Users/orbyt/Downloads";
const DOCUMENTS_DIR: &str = "/Users/orbyt/Documents";
const DESKTOP_DIR: &str = "/Users/orbyt/Desktop";
const RECENT_PATH: &str = "/Users/orbyt/.pdfer_recent.txt";
const MAX_RECENT: usize = 8;

const TOOLBAR_H: i32 = 46;
const SIDEBAR_W: i32 = 220;
const ROW_H: i32 = 40;
const PAGE_GAP: i32 = 18;
const MARGIN: i32 = 24;
/// Rendered pages kept in memory (pixels in total, ~4 bytes each).
const CACHE_PIXELS: usize = 12_000_000;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.0;

pub fn is_pdf_filename(name: &str) -> bool {
    name.trim().to_ascii_lowercase().ends_with(".pdf")
}

#[derive(Clone)]
struct FileItem {
    name: String,
    path: String,
    size: usize,
}

struct CachedPage {
    idx: usize,
    /// Scale in thousandths, so cached pages match exactly.
    scale_k: u32,
    canvas: Canvas,
    last_used: u64,
}

pub struct PdferApp {
    doc: Option<Doc>,
    path: String,
    error: Option<String>,
    /// `None` = ajustar al ancho; `Some(z)` = zoom fijo (1.0 = 1 px por punto).
    zoom: Option<f32>,
    scroll_y: i32,
    scroll_x: i32,
    sidebar_open: bool,
    sidebar_scroll: i32,
    downloads: Vec<FileItem>,
    others: Vec<FileItem>,
    recent: Vec<String>,
    picker: Option<FilePickerModal>,
    drag: Option<(i32, i32, i32, i32)>,
    cache: RefCell<Vec<CachedPage>>,
    use_tick: Cell<u64>,
    pending: Cell<bool>,
    last_rect: Cell<Rect>,
    /// Scale used by the last frame (layout for key/mouse handling).
    last_scale: Cell<f32>,
}

fn fmt_size(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{}.{} MB", n / (1024 * 1024), (n % (1024 * 1024)) * 10 / (1024 * 1024))
    } else if n >= 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{} B", n)
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn list_pdfs(dir: &str) -> Vec<FileItem> {
    let mut v: Vec<FileItem> = match fs::list_dir(dir) {
        Ok(entries) => entries
            .into_iter()
            .filter(|e| !e.is_dir && is_pdf_filename(&e.name))
            .map(|e| FileItem { path: format!("{}/{}", dir, e.name), name: e.name, size: e.size })
            .collect(),
        Err(_) => Vec::new(),
    };
    v.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    v
}

impl PdferApp {
    pub fn new() -> Self {
        let mut app = PdferApp {
            doc: None,
            path: String::new(),
            error: None,
            zoom: None,
            scroll_y: 0,
            scroll_x: 0,
            sidebar_open: true,
            sidebar_scroll: 0,
            downloads: Vec::new(),
            others: Vec::new(),
            recent: Vec::new(),
            picker: None,
            drag: None,
            cache: RefCell::new(Vec::new()),
            use_tick: Cell::new(0),
            pending: Cell::new(false),
            last_rect: Cell::new(Rect::new(0, 0, 800, 600)),
            last_scale: Cell::new(1.0),
        };
        app.load_recent();
        app.refresh();
        app
    }

    fn load_recent(&mut self) {
        if let Ok(d) = fs::read_file(RECENT_PATH) {
            let s = String::from_utf8_lossy(&d);
            self.recent = s
                .lines()
                .map(|l| String::from(l.trim()))
                .filter(|l| !l.is_empty())
                .take(MAX_RECENT)
                .collect();
        }
    }

    fn save_recent(&self) {
        let mut s = String::new();
        for p in &self.recent {
            s.push_str(p);
            s.push('\n');
        }
        let _ = fs::write_file(RECENT_PATH, s.as_bytes());
    }

    /// Re-reads the folders shown in the sidebar.
    pub fn refresh(&mut self) {
        self.downloads = list_pdfs(DOWNLOADS_DIR);
        let mut others = list_pdfs(DOCUMENTS_DIR);
        others.extend(list_pdfs(DESKTOP_DIR));
        for r in &self.recent {
            let listed = self.downloads.iter().chain(others.iter()).any(|f| &f.path == r);
            if !listed && fs::exists(r) {
                others.push(FileItem { name: String::from(file_name(r)), path: r.clone(), size: fs::file_size(r).unwrap_or(0) });
            }
        }
        self.others = others;
    }

    pub fn open_file(&mut self, path: &str) {
        self.cache.borrow_mut().clear();
        self.scroll_y = 0;
        self.scroll_x = 0;
        self.path = String::from(path);
        self.doc = None;
        self.error = None;
        let lang = prefs::language();
        match fs::read_file(path) {
            Err(_) => {
                self.error = Some(String::from(tr(lang, "No se pudo leer el archivo", "Could not read the file", "No s'ha pogut llegir el fitxer")));
            }
            Ok(data) => match Doc::open(data) {
                Ok(doc) => {
                    if doc.pages.is_empty() {
                        self.error = Some(String::from(tr(lang, "El PDF no tiene páginas", "The PDF has no pages", "El PDF no té pàgines")));
                    } else {
                        self.doc = Some(doc);
                    }
                }
                Err(e) => self.error = Some(String::from(e)),
            },
        }
        self.recent.retain(|p| p != path);
        self.recent.insert(0, String::from(path));
        self.recent.truncate(MAX_RECENT);
        self.save_recent();
        self.refresh();
    }

    /// True while visible pages are still waiting to be rasterized.
    pub fn has_pending(&self) -> bool {
        self.pending.get()
    }

    // ───────────── layout ─────────────

    fn view_rect(&self, rect: Rect) -> Rect {
        let sx = if self.sidebar_open { SIDEBAR_W } else { 0 };
        Rect::new(rect.x + sx, rect.y + TOOLBAR_H, (rect.w - sx).max(1), (rect.h - TOOLBAR_H).max(1))
    }

    fn scale_for(&self, view: Rect) -> f32 {
        let Some(doc) = &self.doc else { return 1.0 };
        match self.zoom {
            Some(z) => z,
            None => {
                let maxw = doc.pages.iter().map(|p| p.display_size().0).fold(1.0f32, f32::max);
                ((view.w - 2 * MARGIN) as f32 / maxw).clamp(MIN_ZOOM, MAX_ZOOM)
            }
        }
    }

    fn page_px(&self, idx: usize, scale: f32) -> (i32, i32) {
        let Some(doc) = &self.doc else { return (0, 0) };
        let (w, h) = doc.pages[idx].display_size();
        (((w * scale) as i32).max(1), ((h * scale) as i32).max(1))
    }

    /// Top of each page in content coordinates, plus total height.
    fn page_tops(&self, scale: f32) -> (Vec<i32>, i32, i32) {
        let n = self.doc.as_ref().map(|d| d.pages.len()).unwrap_or(0);
        let mut tops = Vec::with_capacity(n);
        let mut y = MARGIN;
        let mut maxw = 0;
        for i in 0..n {
            tops.push(y);
            let (w, h) = self.page_px(i, scale);
            maxw = maxw.max(w);
            y += h + PAGE_GAP;
        }
        (tops, y - PAGE_GAP + MARGIN, maxw + 2 * MARGIN)
    }

    fn clamp_scroll(&mut self) {
        let view = self.view_rect(self.last_rect.get());
        let scale = self.scale_for(view);
        let (_, total_h, total_w) = self.page_tops(scale);
        self.scroll_y = self.scroll_y.clamp(0, (total_h - view.h).max(0));
        self.scroll_x = self.scroll_x.clamp(0, (total_w - view.w).max(0));
    }

    fn current_page(&self) -> usize {
        let view = self.view_rect(self.last_rect.get());
        let scale = self.scale_for(view);
        let (tops, _, _) = self.page_tops(scale);
        let mid = self.scroll_y + view.h / 3;
        let mut cur = 0;
        for (i, &t) in tops.iter().enumerate() {
            if t <= mid {
                cur = i;
            }
        }
        cur
    }

    fn go_to_page(&mut self, idx: usize) {
        let view = self.view_rect(self.last_rect.get());
        let scale = self.scale_for(view);
        let (tops, _, _) = self.page_tops(scale);
        if let Some(&t) = tops.get(idx) {
            self.scroll_y = t - MARGIN / 2;
            self.clamp_scroll();
        }
    }

    /// Changes zoom keeping the current page in view.
    fn set_zoom(&mut self, z: Option<f32>) {
        let view = self.view_rect(self.last_rect.get());
        let old = self.scale_for(view);
        let cur = self.current_page();
        let (tops, _, _) = self.page_tops(old);
        let offset_in_page = tops.get(cur).map(|t| self.scroll_y - t).unwrap_or(0);
        self.zoom = z.map(|v| v.clamp(MIN_ZOOM, MAX_ZOOM));
        let new = self.scale_for(view);
        let (tops, _, _) = self.page_tops(new);
        if let Some(&t) = tops.get(cur) {
            self.scroll_y = t + (offset_in_page as f32 * new / old) as i32;
        }
        self.clamp_scroll();
    }

    fn zoom_step(&mut self, up: bool) {
        let view = self.view_rect(self.last_rect.get());
        let cur = self.scale_for(view);
        let steps = [0.25f32, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0];
        let next = if up {
            steps.iter().copied().find(|&s| s > cur + 0.01).unwrap_or(MAX_ZOOM)
        } else {
            steps.iter().rev().copied().find(|&s| s < cur - 0.01).unwrap_or(MIN_ZOOM)
        };
        self.set_zoom(Some(next));
    }

    fn toolbar_rects(rect: Rect) -> [Rect; 8] {
        let y = rect.y + 8;
        let h = 30;
        let x0 = rect.x + 10;
        let side = Rect::new(x0, y, 34, h);
        let open = Rect::new(x0 + 42, y, 86, h);
        let r = rect.right() - 10;
        let fit = Rect::new(r - 70, y, 70, h);
        let plus = Rect::new(r - 70 - 8 - 30, y, 30, h);
        let zlabel = Rect::new(r - 70 - 8 - 30 - 58, y, 58, h);
        let minus = Rect::new(r - 70 - 8 - 30 - 58 - 30, y, 30, h);
        let next = Rect::new(minus.x - 18 - 30, y, 30, h);
        let prev = Rect::new(next.x - 4 - 84 - 4 - 30, y, 30, h);
        [side, open, prev, next, minus, zlabel, plus, fit]
    }

    // ───────────── rendering ─────────────

    fn button(canvas: &mut Canvas, r: Rect, theme: &Theme, active: bool) {
        let bg = if active { theme.accent } else { theme.btn_top };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, theme.btn_border);
    }

    fn centered(canvas: &mut Canvas, r: Rect, text: &str, style: FontStyle, color: Color) {
        let (tw, th) = measure_text(text, style);
        draw_text(canvas, r.x + (r.w - tw) / 2, r.y + (r.h - th) / 2, text, style, color);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.last_rect.set(rect);
        let lang = prefs::language();
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        let view = self.view_rect(rect);
        self.render_pages(canvas, view, theme);

        if self.sidebar_open {
            self.render_sidebar(canvas, Rect::new(rect.x, rect.y + TOOLBAR_H, SIDEBAR_W, rect.h - TOOLBAR_H), theme);
        }

        // Toolbar.
        canvas.fill_rect(rect.x, rect.y, rect.w, TOOLBAR_H, theme.sidebar_bg);
        canvas.fill_rect(rect.x, rect.y + TOOLBAR_H - 1, rect.w, 1, theme.divider);
        let [side, open, prev, next, minus, zlabel, plus, fit] = Self::toolbar_rects(rect);
        Self::button(canvas, side, theme, self.sidebar_open);
        let ic = if self.sidebar_open { Color::rgb(255, 255, 255) } else { theme.text_primary };
        stroke_rounded_rect(canvas, side.x + 9, side.y + 8, 16, 14, 3, ic);
        canvas.fill_rect(side.x + 14, side.y + 8, 1, 14, ic);
        Self::button(canvas, open, theme, false);
        Self::centered(canvas, open, tr(lang, "Abrir…", "Open…", "Obrir…"), FontStyle::Ui14, theme.text_primary);

        if let Some(doc) = &self.doc {
            let n = doc.pages.len();
            let cur = self.current_page();
            Self::button(canvas, prev, theme, false);
            draw_chevron(canvas, prev.x + prev.w / 2, prev.y + prev.h / 2, 10, false, theme.text_primary);
            Self::button(canvas, next, theme, false);
            draw_chevron(canvas, next.x + next.w / 2, next.y + next.h / 2, 10, true, theme.text_primary);
            let label = format!("{} / {}", cur + 1, n);
            Self::centered(canvas, Rect::new(prev.right() + 4, prev.y, next.x - prev.right() - 8, prev.h), &label, FontStyle::Ui14, theme.text_primary);

            Self::button(canvas, minus, theme, false);
            canvas.fill_rect(minus.x + 9, minus.y + 14, 12, 2, theme.text_primary);
            Self::button(canvas, plus, theme, false);
            canvas.fill_rect(plus.x + 9, plus.y + 14, 12, 2, theme.text_primary);
            canvas.fill_rect(plus.x + 14, plus.y + 9, 2, 12, theme.text_primary);
            let pct = format!("{}%", (self.last_scale.get() * 100.0 + 0.5) as i32);
            Self::centered(canvas, zlabel, &pct, FontStyle::Ui14, theme.text_secondary);
            let fit_on = self.zoom.is_none();
            Self::button(canvas, fit, theme, fit_on);
            Self::centered(
                canvas,
                fit,
                tr(lang, "Ajustar", "Fit", "Ajustar"),
                FontStyle::Ui12,
                if fit_on { Color::rgb(255, 255, 255) } else { theme.text_primary },
            );

            // Title between "Abrir" and the page controls.
            let tx = open.right() + 14;
            let tw = prev.x - 14 - tx;
            if tw > 40 {
                let title = match &doc.title {
                    Some(t) if !t.trim().is_empty() => t.clone(),
                    _ => String::from(file_name(&self.path)),
                };
                draw_text_clipped(canvas, tx, rect.y + 15, tw, &title, FontStyle::Ui14Bold, theme.text_primary);
            }
        }

        if let Some(ref fp) = self.picker {
            fp.render(canvas, rect, theme);
        }
    }

    fn render_sidebar(&self, canvas: &mut Canvas, r: Rect, theme: &Theme) {
        let lang = prefs::language();
        canvas.fill_rect(r.x, r.y, r.w, r.h, theme.sidebar_bg);
        canvas.fill_rect(r.right() - 1, r.y, 1, r.h, theme.divider);
        canvas.push_clip(r);
        let mut y = r.y + 10 - self.sidebar_scroll;
        let sections: [(&str, &Vec<FileItem>); 2] = [
            (tr(lang, "Descargas de Dolphin", "Dolphin downloads", "Baixades de Dolphin"), &self.downloads),
            (tr(lang, "Documentos y recientes", "Documents & recent", "Documents i recents"), &self.others),
        ];
        for (title, items) in sections {
            draw_text(canvas, r.x + 14, y, title, FontStyle::Ui12, theme.text_muted);
            y += 22;
            if items.is_empty() {
                draw_text_clipped(canvas, r.x + 14, y + 2, r.w - 28, tr(lang, "Ningún PDF", "No PDFs", "Cap PDF"), FontStyle::Ui12, theme.text_muted);
                y += 26;
            }
            for f in items.iter() {
                let row = Rect::new(r.x + 6, y, r.w - 12, ROW_H - 4);
                if f.path == self.path {
                    crate::liquidkit::select(canvas, "pdfer.files", crate::liquidkit::id_of(&f.path), orbyt_gfx::Rect::new(row.x, row.y, row.w, row.h), 7, theme.accent.mul_alpha(60));
                }
                draw_pdf_badge(canvas, row.x + 8, row.y + 5);
                draw_text_clipped(canvas, row.x + 34, row.y + 3, row.w - 40, &f.name, FontStyle::Ui14, theme.text_primary);
                draw_text(canvas, row.x + 34, row.y + 20, &fmt_size(f.size), FontStyle::Ui12, theme.text_muted);
                y += ROW_H;
            }
            y += 10;
        }
        canvas.pop_clip();
    }

    fn sidebar_hit(&self, r: Rect, mx: i32, my: i32) -> Option<String> {
        let mut y = r.y + 10 - self.sidebar_scroll;
        for items in [&self.downloads, &self.others] {
            y += 22;
            if items.is_empty() {
                y += 26;
            }
            for f in items.iter() {
                if Rect::new(r.x + 6, y, r.w - 12, ROW_H - 4).contains(mx, my) {
                    return Some(f.path.clone());
                }
                y += ROW_H;
            }
            y += 10;
        }
        None
    }

    fn sidebar_content_h(&self) -> i32 {
        let mut h = 10;
        for items in [&self.downloads, &self.others] {
            h += 22 + if items.is_empty() { 26 } else { items.len() as i32 * ROW_H } + 10;
        }
        h
    }

    fn render_pages(&self, canvas: &mut Canvas, view: Rect, theme: &Theme) {
        let lang = prefs::language();
        let bg = Color::rgb(
            theme.window_bg.r.saturating_sub(18),
            theme.window_bg.g.saturating_sub(18),
            theme.window_bg.b.saturating_sub(14),
        );
        canvas.fill_rect(view.x, view.y, view.w, view.h, bg);
        self.pending.set(false);

        let Some(doc) = &self.doc else {
            let (msg, sub) = match &self.error {
                Some(e) => (e.as_str(), tr(lang, "Prueba con otro archivo.", "Try another file.", "Prova amb un altre fitxer.")),
                None => (
                    tr(lang, "Abre un PDF o descárgalo con Dolphin", "Open a PDF or download one with Dolphin", "Obre un PDF o baixa'l amb Dolphin"),
                    tr(lang, "Los PDFs descargados aparecen en la barra lateral.", "Downloaded PDFs show up in the sidebar.", "Els PDFs baixats apareixen a la barra lateral."),
                ),
            };
            let cx = view.x + view.w / 2;
            let cy = view.y + view.h / 2;
            draw_pdf_doc_icon(canvas, cx - 28, cy - 92, 56);
            let (tw, _) = measure_text(msg, FontStyle::Ui14Bold);
            draw_text(canvas, cx - tw / 2, cy - 14, msg, FontStyle::Ui14Bold, if self.error.is_some() { theme.danger } else { theme.text_primary });
            let (sw, _) = measure_text(sub, FontStyle::Ui12);
            draw_text(canvas, cx - sw / 2, cy + 10, sub, FontStyle::Ui12, theme.text_secondary);
            return;
        };

        let scale = self.scale_for(view);
        self.last_scale.set(scale);
        let scale_k = (scale * 1000.0) as u32;
        let (tops, _, total_w) = self.page_tops(scale);
        canvas.push_clip(view);
        let mut rendered_this_frame = false;
        for (i, &top) in tops.iter().enumerate() {
            let (pw, ph) = self.page_px(i, scale);
            let y = view.y + top - self.scroll_y;
            if y > view.bottom() {
                break;
            }
            if y + ph < view.y {
                continue;
            }
            let x = if total_w <= view.w { view.x + (view.w - pw) / 2 } else { view.x + MARGIN - self.scroll_x };
            // Shadow + paper.
            fill_rounded_rect(canvas, x - 1, y + 2, pw + 2, ph + 2, 3, Color::rgba(0, 0, 0, 40));
            canvas.fill_rect(x, y, pw, ph, Color::rgb(255, 255, 255));

            let tick = self.use_tick.get() + 1;
            self.use_tick.set(tick);
            let mut cache = self.cache.borrow_mut();
            let hit = cache.iter().position(|c| c.idx == i && c.scale_k == scale_k);
            let pos = match hit {
                Some(p) => Some(p),
                None if !rendered_this_frame => {
                    rendered_this_frame = true;
                    let page = render::render_page(doc, i, scale, canvas.format);
                    cache.push(CachedPage { idx: i, scale_k, canvas: page, last_used: tick });
                    Some(cache.len() - 1)
                }
                None => {
                    self.pending.set(true);
                    None
                }
            };
            match pos {
                Some(p) => {
                    cache[p].last_used = tick;
                    blit(canvas, x, y, &cache[p].canvas);
                }
                None => {
                    let t = tr(lang, "Cargando…", "Loading…", "Carregant…");
                    let (tw, _) = measure_text(t, FontStyle::Ui12);
                    draw_text(canvas, x + (pw - tw) / 2, y + ph / 2 - 6, t, FontStyle::Ui12, Color::rgb(150, 150, 150));
                }
            }
            drop(cache);
        }
        canvas.pop_clip();
        self.trim_cache(scale_k);
    }

    /// Drops least-recently used pages (and ones at stale zoom levels) above the budget.
    fn trim_cache(&self, scale_k: u32) {
        let mut cache = self.cache.borrow_mut();
        let total = |c: &Vec<CachedPage>| c.iter().map(|p| p.canvas.pixels.len()).sum::<usize>();
        while cache.len() > 1 && total(&cache) > CACHE_PIXELS {
            let victim = cache
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| (p.scale_k == scale_k, p.last_used))
                .map(|(i, _)| i)
                .unwrap_or(0);
            cache.swap_remove(victim);
        }
    }

    // ───────────── input ─────────────

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        self.last_rect.set(rect);
        if let Some(mut fp) = self.picker.take() {
            match fp.on_mouse_down(rect, mx, my) {
                PickerResult::Open => self.picker = Some(fp),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.open_file(&path),
            }
            return AppAction::None;
        }
        let [side, open, prev, next, minus, _zl, plus, fit] = Self::toolbar_rects(rect);
        if my < rect.y + TOOLBAR_H {
            if side.contains(mx, my) {
                self.sidebar_open = !self.sidebar_open;
                if !self.sidebar_open {
                    self.refresh();
                }
                self.clamp_scroll();
            } else if open.contains(mx, my) {
                self.open_picker();
            } else if self.doc.is_some() {
                if prev.contains(mx, my) {
                    let c = self.current_page();
                    self.go_to_page(c.saturating_sub(1));
                } else if next.contains(mx, my) {
                    let c = self.current_page();
                    self.go_to_page(c + 1);
                } else if minus.contains(mx, my) {
                    self.zoom_step(false);
                } else if plus.contains(mx, my) {
                    self.zoom_step(true);
                } else if fit.contains(mx, my) {
                    self.set_zoom(None);
                }
            }
            return AppAction::None;
        }
        if self.sidebar_open && mx < rect.x + SIDEBAR_W {
            let sr = Rect::new(rect.x, rect.y + TOOLBAR_H, SIDEBAR_W, rect.h - TOOLBAR_H);
            if let Some(p) = self.sidebar_hit(sr, mx, my) {
                if p != self.path || self.doc.is_none() {
                    self.open_file(&p);
                }
            }
            return AppAction::None;
        }
        if self.doc.is_some() {
            self.drag = Some((mx, my, self.scroll_x, self.scroll_y));
        }
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, _rect: Rect, mx: i32, my: i32) -> bool {
        if let Some((sx, sy, ox, oy)) = self.drag {
            self.scroll_x = ox - (mx - sx);
            self.scroll_y = oy - (my - sy);
            self.clamp_scroll();
            return true;
        }
        false
    }

    pub fn on_mouse_up(&mut self) {
        self.drag = None;
    }

    fn open_picker(&mut self) {
        let lang = prefs::language();
        self.picker = Some(FilePickerModal::new(tr(lang, "PDFer — Abrir PDF", "PDFer — Open PDF", "PDFer — Obrir PDF"), DOWNLOADS_DIR, ".pdf"));
    }

    pub fn on_scroll(&mut self, rect: Rect, mx: i32, delta: i32) {
        if let Some(ref mut fp) = self.picker {
            fp.on_scroll(delta);
            return;
        }
        if (self.sidebar_open && mx < rect.x + SIDEBAR_W) || self.doc.is_none() {
            let max_s = (self.sidebar_content_h() - (rect.h - TOOLBAR_H)).max(0);
            self.sidebar_scroll = (self.sidebar_scroll + delta * 30).clamp(0, (max_s).max(0));
            return;
        }
        self.scroll_y += delta * 48;
        self.clamp_scroll();
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(mut fp) = self.picker.take() {
            match fp.on_key(self.last_rect.get(), key) {
                PickerResult::Open => self.picker = Some(fp),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.open_file(&path),
            }
            return AppAction::None;
        }
        if key.ctrl {
            match key.code {
                KeyCode::Char('o') | KeyCode::Char('O') => self.open_picker(),
                KeyCode::Char('+') | KeyCode::Char('=') => self.zoom_step(true),
                KeyCode::Char('-') => self.zoom_step(false),
                KeyCode::Char('0') => self.set_zoom(None),
                _ => {}
            }
            return AppAction::None;
        }
        if self.doc.is_none() {
            return AppAction::None;
        }
        let view_h = self.view_rect(self.last_rect.get()).h;
        match key.code {
            KeyCode::Down => self.scroll_y += 48,
            KeyCode::Up => self.scroll_y -= 48,
            KeyCode::Right => self.scroll_x += 48,
            KeyCode::Left => self.scroll_x -= 48,
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_y += view_h - 40,
            KeyCode::PageUp => self.scroll_y -= view_h - 40,
            KeyCode::Home => self.scroll_y = 0,
            KeyCode::End => self.scroll_y = i32::MAX / 2,
            KeyCode::Char('+') => self.zoom_step(true),
            KeyCode::Char('-') => self.zoom_step(false),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                let c = self.current_page();
                self.go_to_page(c + 1);
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                let c = self.current_page();
                self.go_to_page(c.saturating_sub(1));
            }
            _ => {}
        }
        self.clamp_scroll();
        AppAction::None
    }
}

/// Copies `src` onto `dst` at (x, y), honouring the clip.
fn blit(dst: &mut Canvas, x: i32, y: i32, src: &Canvas) {
    let r = dst.clip().intersect(Rect::new(x, y, src.width as i32, src.height as i32));
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let len = r.w as usize;
    for row in r.y..r.bottom() {
        let so = (row - y) as usize * src.width + (r.x - x) as usize;
        let d = row as usize * dst.width + r.x as usize;
        if so + len <= src.pixels.len() && d + len <= dst.pixels.len() {
            dst.pixels[d..d + len].copy_from_slice(&src.pixels[so..so + len]);
        }
    }
}

/// Small red "PDF" file badge for the sidebar rows.
fn draw_pdf_badge(canvas: &mut Canvas, x: i32, y: i32) {
    fill_rounded_rect(canvas, x, y, 20, 26, 3, Color::rgb(245, 245, 247));
    stroke_rounded_rect(canvas, x, y, 20, 26, 3, Color::rgb(200, 200, 205));
    fill_rounded_rect(canvas, x - 2, y + 13, 24, 9, 2, Color::rgb(226, 48, 44));
    for i in 0..3 {
        canvas.fill_rect(x + 4, y + 4 + i * 3, 12, 1, Color::rgb(190, 190, 195));
    }
}

/// Large document illustration for the empty state.
fn draw_pdf_doc_icon(canvas: &mut Canvas, x: i32, y: i32, s: i32) {
    let h = s * 5 / 4;
    fill_rounded_rect(canvas, x, y, s, h, s / 8, Color::rgb(250, 250, 252));
    stroke_rounded_rect(canvas, x, y, s, h, s / 8, Color::rgb(200, 200, 208));
    for i in 0..4 {
        canvas.fill_rect(x + s / 6, y + s / 6 + i * s / 9, s * 2 / 3, 2, Color::rgb(205, 205, 212));
    }
    let by = y + h - s / 2;
    fill_rounded_rect(canvas, x - s / 10, by, s + s / 5, s / 3, s / 14, Color::rgb(226, 48, 44));
    let (tw, th) = measure_text("PDF", FontStyle::Ui14Bold);
    draw_text(canvas, x + (s - tw) / 2, by + (s / 3 - th) / 2, "PDF", FontStyle::Ui14Bold, Color::rgb(255, 255, 255));
}

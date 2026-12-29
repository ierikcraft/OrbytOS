//! Compresor: mira dentro de un `.zip`, extrae todo o lo marcado y crea ZIP nuevos.
//! El trabajo lo hace `crate::zipkit` en segundo plano.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_app_icon_24, draw_finder_icon_18, AppIconKind};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::backup::human_size;
use crate::apps::AppAction;
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::i18n::tr;
use crate::prefs;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};
use crate::zipkit::{self, base_name, is_zip_filename, parent_dir};
use crate::zip::ZipEntry;

const FOLDERS: [&str; 3] = ["/Users/orbyt/Downloads", "/Users/orbyt/Desktop", "/Users/orbyt/Documents"];
const HEADER_H: i32 = 76;
const TOOLBAR_H: i32 = 44;
const PATH_H: i32 = 30;
const FOOTER_H: i32 = 40;
const ROW_H: i32 = 32;

#[derive(Clone)]
enum Hit {
    OpenZip,
    NewZip,
    ExtractAll,
    ExtractMarked,
    Cancel,
    ShowFolder,
    CloseZip,
    /// Go to this folder inside the ZIP.
    Enter(String),
    /// Mark or unmark a row.
    Mark(String),
    MarkAll,
    Recent(String),
}

/// A row of the current folder inside the ZIP.
struct Row {
    path: String,
    is_dir: bool,
    size: u64,
    packed: u64,
    /// Files inside (folders only).
    files: usize,
    encrypted: bool,
}

struct Opened {
    path: String,
    entries: Vec<ZipEntry>,
    cwd: String,
    rows: Vec<Row>,
    marked: Vec<String>,
    notice: String,
}

enum Picking {
    Open,
    Compress,
}

pub struct ZipperApp {
    zip: Option<Opened>,
    error: String,
    recent: Vec<(String, usize)>,
    seen_gen: u64,
    picker: Option<(Picking, FilePickerModal)>,
    scroll: i32,
    max_scroll: Cell<i32>,
    was_busy: bool,
    last_rect: Cell<Rect>,
    hits: RefCell<Vec<(Rect, Hit)>>,
}

/// Rows of folder `cwd`, folders first. Folders may exist only as part of longer paths.
fn rows_of(entries: &[ZipEntry], cwd: &str) -> Vec<Row> {
    let strip = if cwd.is_empty() { 0 } else { cwd.len() + 1 };
    let mut map: alloc::collections::BTreeMap<&str, Row> = alloc::collections::BTreeMap::new();
    for e in entries {
        if e.name.len() <= strip || !e.name.starts_with(cwd) || (strip > 0 && e.name.as_bytes()[strip - 1] != b'/') {
            continue;
        }
        let rest = &e.name[strip..];
        let (first, nested) = match rest.split_once('/') {
            Some((f, _)) => (f, true),
            None => (rest, false),
        };
        let row = map.entry(first).or_insert_with(|| Row {
            path: String::from(&e.name[..strip + first.len()]),
            is_dir: false,
            size: 0,
            packed: 0,
            files: 0,
            encrypted: false,
        });
        row.is_dir |= nested || e.is_dir;
        row.size = row.size.saturating_add(e.size);
        row.packed = row.packed.saturating_add(e.packed);
        row.files += !e.is_dir as usize;
        row.encrypted |= e.encrypted;
    }
    let mut v: Vec<Row> = map.into_values().collect();
    v.sort_by_key(|r| (!r.is_dir, r.path.to_lowercase()));
    v
}

fn saved_percent(size: u64, packed: u64) -> u64 {
    if size == 0 { 0 } else { 100 - packed.min(size).saturating_mul(100) / size }
}

impl ZipperApp {
    pub fn new() -> Self {
        let mut app = ZipperApp {
            zip: None,
            error: String::new(),
            recent: Vec::new(),
            seen_gen: 0,
            picker: None,
            scroll: 0,
            max_scroll: Cell::new(0),
            was_busy: false,
            last_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            hits: RefCell::new(Vec::new()),
        };
        app.refresh_recent();
        app
    }

    fn refresh_recent(&mut self) {
        self.seen_gen = fs::generation();
        self.recent.clear();
        for dir in FOLDERS {
            for e in fs::list_dir(dir).unwrap_or_default() {
                if !e.is_dir && is_zip_filename(&e.name) {
                    self.recent.push((format!("{}/{}", dir, e.name), e.size));
                }
            }
        }
    }

    pub fn open_file(&mut self, path: &str) {
        self.error.clear();
        self.scroll = 0;
        self.zip = None;
        zipkit::clear_last_result();
        match zipkit::open(path) {
            Ok(mut ix) => {
                ix.entries.retain(|e| !zipkit::is_junk(&e.name));
                let lang = prefs::language();
                let mut notice = String::new();
                if ix.unsafe_names > 0 {
                    notice = format!(
                        "{} {}",
                        ix.unsafe_names,
                        tr(
                            lang,
                            "elementos ocultos: intentaban escribir fuera de su carpeta",
                            "items hidden: they tried to write outside their folder",
                            "elements ocults: intentaven escriure fora de la seva carpeta"
                        )
                    );
                } else if ix.entries.iter().any(|e| e.encrypted) {
                    notice = String::from(tr(
                        lang,
                        "Tiene archivos con contraseña, que OrbytOS todavía no puede abrir",
                        "It has password-protected files, which OrbytOS cannot open yet",
                        "Té fitxers amb contrasenya, que OrbytOS encara no pot obrir",
                    ));
                }
                self.zip = Some(Opened {
                    path: String::from(path),
                    rows: rows_of(&ix.entries, ""),
                    entries: ix.entries,
                    cwd: String::new(),
                    marked: Vec::new(),
                    notice,
                });
            }
            Err(e) => self.error = format!("{}: {}", base_name(path), e),
        }
    }

    fn enter(&mut self, dir: String) {
        if let Some(z) = self.zip.as_mut() {
            z.rows = rows_of(&z.entries, &dir);
            z.cwd = dir;
            z.marked.clear();
            self.scroll = 0;
        }
    }

    pub fn is_busy(&self) -> bool {
        zipkit::job().is_some()
    }

    pub fn tick(&mut self) -> bool {
        let busy = self.is_busy();
        let changed = busy || self.was_busy;
        self.was_busy = busy;
        if self.zip.is_none() && self.seen_gen != fs::generation() {
            self.refresh_recent();
            return true;
        }
        changed
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let lang = prefs::language();
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        self.last_rect.set(rect);
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Header
        draw_app_icon(canvas, rect.x + 18, rect.y + 14, AppIconKind::Zipper);
        let tx = rect.x + 80;
        let tw = rect.w - 98;
        let (title, sub) = match &self.zip {
            Some(z) => {
                let files = z.entries.iter().filter(|e| !e.is_dir).count();
                let size = z.entries.iter().fold(0u64, |a, e| a.saturating_add(e.size));
                let packed = z.entries.iter().fold(0u64, |a, e| a.saturating_add(e.packed));
                (
                    String::from(base_name(&z.path)),
                    format!(
                        "{} · {} · {} {} %",
                        zipkit::i18n_files(files),
                        human_size(size),
                        tr(lang, "ahorra un", "saves", "estalvia un"),
                        saved_percent(size, packed)
                    ),
                )
            }
            None => (
                String::from(tr(lang, "Compresor", "Archiver", "Compressor")),
                String::from(tr(
                    lang,
                    "Abre archivos ZIP y crea los tuyos",
                    "Open ZIP files and create your own",
                    "Obre fitxers ZIP i crea els teus",
                )),
            ),
        };
        draw_text_clipped(canvas, tx, rect.y + 19, tw, &title, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, tx, rect.y + 41, tw, &sub, FontStyle::Ui12, theme.text_secondary);

        // Toolbar
        let by = rect.y + HEADER_H;
        let mut bx = rect.x + 18;
        let mut button = |canvas: &mut Canvas, label: &str, style: ButtonStyle, hit: Hit| {
            let r = Rect::new(bx, by, measure_text(label, FontStyle::Ui14).0 + 28, 30);
            widgets::draw_button(canvas, r, label, style, false, theme);
            hits.push((r, hit));
            bx = r.right() + 8;
        };
        let new_zip = tr(lang, "Comprimir…", "Compress…", "Comprimeix…");
        let open_zip = tr(lang, "Abrir ZIP…", "Open ZIP…", "Obre un ZIP…");
        match &self.zip {
            Some(z) => {
                let all = tr(lang, "Extraer todo", "Extract All", "Extreu-ho tot");
                if z.marked.is_empty() {
                    button(canvas, all, ButtonStyle::Primary, Hit::ExtractAll);
                } else {
                    let label = format!("{} ({})", tr(lang, "Extraer marcados", "Extract Marked", "Extreu els marcats"), z.marked.len());
                    button(canvas, &label, ButtonStyle::Primary, Hit::ExtractMarked);
                    button(canvas, all, ButtonStyle::Secondary, Hit::ExtractAll);
                }
                button(canvas, tr(lang, "Ver carpeta", "Show Folder", "Mostra la carpeta"), ButtonStyle::Secondary, Hit::ShowFolder);
                button(canvas, tr(lang, "Cerrar", "Close", "Tanca"), ButtonStyle::Secondary, Hit::CloseZip);
            }
            None => {
                button(canvas, open_zip, ButtonStyle::Primary, Hit::OpenZip);
                button(canvas, new_zip, ButtonStyle::Secondary, Hit::NewZip);
            }
        }

        let body = Rect::new(
            rect.x,
            by + TOOLBAR_H,
            rect.w,
            rect.h - HEADER_H - TOOLBAR_H - FOOTER_H,
        );
        match &self.zip {
            Some(z) => self.render_rows(canvas, body, theme, z, &mut hits),
            None => self.render_start(canvas, body, theme, &mut hits),
        }
        self.render_footer(canvas, Rect::new(rect.x, rect.bottom() - FOOTER_H, rect.w, FOOTER_H), theme, &mut hits);

        if let Some((_, p)) = &self.picker {
            p.render(canvas, rect, theme);
        }
    }

    fn render_rows(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, z: &Opened, hits: &mut Vec<(Rect, Hit)>) {
        let lang = prefs::language();
        // Path: ZIP name › folder › folder
        let mut x = body.x + 18;
        let mut crumb = |canvas: &mut Canvas, label: &str, target: String, last: bool| {
            let w = measure_text(label, FontStyle::Ui12).0.min((body.right() - 18 - x).max(0));
            let col = if last { theme.text_primary } else { theme.accent };
            draw_text_clipped(canvas, x, body.y + 7, w, label, FontStyle::Ui12, col);
            hits.push((Rect::new(x - 4, body.y, w + 8, PATH_H - 4), Hit::Enter(target)));
            x += w + 8;
            if !last {
                draw_text(canvas, x, body.y + 7, "›", FontStyle::Ui12, theme.text_muted);
                x += 14;
            }
        };
        crumb(canvas, base_name(&z.path), String::new(), z.cwd.is_empty());
        let mut at = 0;
        for part in z.cwd.split('/').filter(|p| !p.is_empty()) {
            at += part.len();
            crumb(canvas, part, String::from(&z.cwd[..at]), at == z.cwd.len());
            at += 1;
        }

        // Columns
        let right = body.right() - 18;
        let (size_x, saved_x) = (right - 170, right - 60);
        let hy = body.y + PATH_H;
        let all = !z.rows.is_empty() && z.marked.len() == z.rows.len();
        self.draw_check(canvas, body.x + 18, hy + 4, all, theme);
        hits.push((Rect::new(body.x + 10, hy, 30, 24), Hit::MarkAll));
        draw_text(canvas, body.x + 48, hy + 5, tr(lang, "Nombre", "Name", "Nom"), FontStyle::Ui12, theme.text_muted);
        draw_text(canvas, size_x, hy + 5, tr(lang, "Tamaño", "Size", "Mida"), FontStyle::Ui12, theme.text_muted);
        draw_text(canvas, saved_x, hy + 5, tr(lang, "Ahorro", "Saved", "Estalvi"), FontStyle::Ui12, theme.text_muted);
        canvas.fill_rect(body.x + 18, hy + 26, body.w - 36, 1, theme.divider);

        let list = Rect::new(body.x, hy + 28, body.w, body.bottom() - hy - 28);
        self.max_scroll.set((z.rows.len() as i32 * ROW_H - list.h).max(0));
        let scroll = self.scroll.min(self.max_scroll.get());
        if z.rows.is_empty() {
            let msg = tr(lang, "Está vacío", "It is empty", "És buit");
            draw_text(canvas, list.x + 48, list.y + 10, msg, FontStyle::Ui14, theme.text_muted);
        }
        canvas.push_clip(list);
        for (i, row) in z.rows.iter().enumerate() {
            let r = Rect::new(list.x + 10, list.y + i as i32 * ROW_H - scroll, list.w - 20, ROW_H);
            if r.bottom() <= list.y || r.y >= list.bottom() {
                continue;
            }
            let marked = z.marked.contains(&row.path);
            if marked {
                fill_rounded_rect(canvas, r.x, r.y + 1, r.w, r.h - 2, 7, theme.accent.with_alpha(46));
            }
            self.draw_check(canvas, r.x + 8, r.y + 8, marked, theme);
            let name = base_name(&row.path);
            draw_finder_icon_18(canvas, r.x + 36, r.y + 7, row.is_dir, false);
            draw_text_clipped(canvas, r.x + 62, r.y + 8, size_x - r.x - 74, name, FontStyle::Ui14, theme.text_primary);
            draw_text_clipped(canvas, size_x, r.y + 9, 104, &human_size(row.size), FontStyle::Ui12, theme.text_secondary);
            let last = if row.encrypted { String::from("🔒") } else { format!("{} %", saved_percent(row.size, row.packed)) };
            draw_text(canvas, saved_x, r.y + 9, &last, FontStyle::Ui12, theme.text_secondary);

            // Only the visible part can be clicked (rows scroll under the header).
            let top = r.y.max(list.y);
            let vis = Rect::new(r.x, top, r.w, r.bottom().min(list.bottom()) - top);
            hits.push((vis, Hit::Mark(row.path.clone())));
            if row.is_dir {
                hits.push((Rect::new(r.x + 32, vis.y, r.w - 32, vis.h), Hit::Enter(row.path.clone())));
            }
        }
        canvas.pop_clip();
    }

    fn draw_check(&self, canvas: &mut Canvas, x: i32, y: i32, on: bool, theme: &Theme) {
        if on {
            fill_rounded_rect(canvas, x, y, 16, 16, 5, theme.accent);
            orbyt_gfx::shapes::draw_line_aa(canvas, x + 4, y + 8, x + 7, y + 11, 24, Color::WHITE);
            orbyt_gfx::shapes::draw_line_aa(canvas, x + 7, y + 11, x + 12, y + 5, 24, Color::WHITE);
        } else {
            stroke_rounded_rect(canvas, x, y, 16, 16, 5, theme.text_muted);
        }
    }

    fn render_start(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, hits: &mut Vec<(Rect, Hit)>) {
        let lang = prefs::language();
        let x = body.x + 18;
        let w = body.w - 36;
        let hint = tr(
            lang,
            "Para comprimir una carpeta, haz clic derecho sobre ella en Explorer.",
            "To compress a folder, right-click it in Explorer.",
            "Per comprimir una carpeta, fes-hi clic dret a Explorer.",
        );
        draw_text_clipped(canvas, x, body.y + 4, w, hint, FontStyle::Ui12, theme.text_secondary);
        let title = tr(lang, "Tus archivos ZIP", "Your ZIP files", "Els teus fitxers ZIP");
        draw_text(canvas, x, body.y + 34, title, FontStyle::Ui14Bold, theme.text_primary);
        let list = Rect::new(body.x, body.y + 60, body.w, body.h - 60);
        self.max_scroll.set((self.recent.len() as i32 * 52 - list.h).max(0));
        if self.recent.is_empty() {
            let msg = tr(
                lang,
                "No hay ninguno en Descargas, Escritorio ni Documentos.",
                "None in Downloads, Desktop or Documents.",
                "No n'hi ha cap a Baixades, Escriptori ni Documents.",
            );
            draw_text_clipped(canvas, x, list.y + 4, w, msg, FontStyle::Ui12, theme.text_muted);
            return;
        }
        let scroll = self.scroll.min(self.max_scroll.get());
        canvas.push_clip(list);
        for (i, (path, size)) in self.recent.iter().enumerate() {
            let r = Rect::new(x, list.y + i as i32 * 52 - scroll, w, 46);
            if r.bottom() <= list.y || r.y >= list.bottom() {
                continue;
            }
            widgets::draw_card(canvas, r, 10, theme);
            draw_app_icon_24(canvas, r.x + 12, r.y + 11, AppIconKind::Zipper);
            draw_text_clipped(canvas, r.x + 48, r.y + 7, r.w - 60, base_name(path), FontStyle::Ui14, theme.text_primary);
            let sub = format!("{} · {}", human_size(*size as u64), base_name(parent_dir(path)));
            draw_text_clipped(canvas, r.x + 48, r.y + 26, r.w - 60, &sub, FontStyle::Ui12, theme.text_secondary);
            let top = r.y.max(list.y);
            hits.push((Rect::new(r.x, top, r.w, r.bottom().min(list.bottom()) - top), Hit::Recent(path.clone())));
        }
        canvas.pop_clip();
    }

    fn render_footer(&self, canvas: &mut Canvas, r: Rect, theme: &Theme, hits: &mut Vec<(Rect, Hit)>) {
        let lang = prefs::language();
        canvas.fill_rect(r.x, r.y, r.w, 1, theme.divider);
        let (x, y, w) = (r.x + 18, r.y + 13, r.w - 36);
        if let Some((label, permille)) = zipkit::job() {
            let c = Rect::new(r.right() - 108, r.y + 7, 90, 26);
            widgets::draw_button(canvas, c, tr(lang, "Cancelar", "Cancel", "Cancel·la"), ButtonStyle::Secondary, false, theme);
            hits.push((c, Hit::Cancel));
            let bar = Rect::new(c.x - 172, r.y + 17, 160, 6);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 3, theme.divider);
            let fw = (bar.w * permille as i32 / 1000).clamp(6, bar.w);
            fill_rounded_rect(canvas, bar.x, bar.y, fw, bar.h, 3, theme.accent);
            draw_text_clipped(canvas, x, y, bar.x - x - 12, &label, FontStyle::Ui12, theme.text_primary);
        } else if !self.error.is_empty() {
            draw_text_clipped(canvas, x, y, w, &self.error, FontStyle::Ui12, theme.danger);
        } else if let Some((ok, msg)) = zipkit::last_result() {
            draw_text_clipped(canvas, x, y, w, &msg, FontStyle::Ui12, if ok { theme.success } else { theme.danger });
        } else if let Some(z) = &self.zip {
            let msg = if z.notice.is_empty() {
                tr(
                    lang,
                    "Se extrae junto al ZIP, sin reemplazar nada.",
                    "Extracted next to the ZIP, replacing nothing.",
                    "S'extreu al costat del ZIP, sense reemplaçar res.",
                )
            } else {
                &z.notice
            };
            draw_text_clipped(canvas, x, y, w, msg, FontStyle::Ui12, theme.text_secondary);
        }
    }

    fn picker_done(&mut self, result: PickerResult) {
        match result {
            PickerResult::Open => {}
            PickerResult::Cancelled => self.picker = None,
            PickerResult::Selected(path) => match self.picker.take() {
                Some((Picking::Open, _)) => self.open_file(&path),
                Some((Picking::Compress, _)) => {
                    self.error.clear();
                    zipkit::start_compress(alloc::vec![path]);
                }
                None => {}
            },
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some((_, p)) = self.picker.as_mut() {
            let result = p.on_mouse_down(rect, mx, my);
            self.picker_done(result);
            return AppAction::None;
        }
        let hit = self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|(_, h)| h.clone());
        let Some(hit) = hit else { return AppAction::None };
        let lang = prefs::language();
        match hit {
            Hit::OpenZip => {
                let title = tr(lang, "Abrir ZIP", "Open ZIP", "Obre un ZIP");
                self.picker = Some((Picking::Open, FilePickerModal::new(title, FOLDERS[0], ".zip")));
            }
            Hit::NewZip => {
                let title = tr(lang, "Elige un archivo", "Choose a file", "Tria un fitxer");
                self.picker = Some((Picking::Compress, FilePickerModal::new(title, FOLDERS[2], "")));
            }
            Hit::ExtractAll => {
                if let Some(z) = &self.zip {
                    zipkit::start_extract(z.path.clone(), String::new(), Vec::new());
                }
            }
            Hit::ExtractMarked => {
                if let Some(z) = &self.zip {
                    zipkit::start_extract(z.path.clone(), z.cwd.clone(), z.marked.clone());
                }
            }
            Hit::Cancel => zipkit::cancel_job(),
            Hit::ShowFolder => {
                if let Some(z) = &self.zip {
                    return AppAction::OpenExplorerDir(String::from(parent_dir(&z.path)));
                }
            }
            Hit::CloseZip => {
                self.zip = None;
                self.scroll = 0;
                zipkit::clear_last_result();
                self.refresh_recent();
            }
            Hit::Enter(dir) => self.enter(dir),
            Hit::Mark(path) => {
                if let Some(z) = self.zip.as_mut() {
                    match z.marked.iter().position(|m| *m == path) {
                        Some(i) => {
                            z.marked.remove(i);
                        }
                        None => z.marked.push(path),
                    }
                }
            }
            Hit::MarkAll => self.mark_all(),
            Hit::Recent(path) => self.open_file(&path),
        }
        AppAction::None
    }

    fn mark_all(&mut self) {
        if let Some(z) = self.zip.as_mut() {
            if z.marked.len() == z.rows.len() {
                z.marked.clear();
            } else {
                z.marked = z.rows.iter().map(|r| r.path.clone()).collect();
            }
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if let Some((_, p)) = self.picker.as_mut() {
            let result = p.on_key(self.last_rect.get(), key);
            self.picker_done(result);
            return AppAction::None;
        }
        match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') if key.ctrl => self.mark_all(),
            KeyCode::Backspace => {
                let up = self.zip.as_ref().filter(|z| !z.cwd.is_empty()).map(|z| {
                    String::from(z.cwd.rsplit_once('/').map_or("", |(d, _)| d))
                });
                if let Some(up) = up {
                    self.enter(up);
                }
            }
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if let Some((_, p)) = self.picker.as_mut() {
            p.on_scroll(delta);
            return;
        }
        self.scroll = (self.scroll + delta * 40).clamp(0, self.max_scroll.get());
    }
}

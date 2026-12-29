//! Explorer — the OrbytOS file manager, Finder-style.
//!
//! Unified toolbar (the window has no separate title bar), a sidebar with favourites and
//! locations, list and icon views with thumbnails, sorting, instant search and a path bar.
//! The window manager passes the mouse position so rows and buttons react on hover.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_desktop_icon, draw_finder_icon_18, draw_image_icon_18, draw_orp_default_icon, draw_orp_icon_18,
    draw_passkit_icon, draw_search_icon, draw_trash_icon, draw_trash_icon_18, DesktopIconKind,
};
use orbyt_gfx::image::{decode_image, resize_rgba_area, resize_rgba_smart};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs::{self, DirEntry, TRASH_DIR};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fat32, persist, timer};

use crate::apps::{AppAction, AppId};
use crate::i18n::{self, Language};
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

const SIDEBAR_W: i32 = 184;
const TOOLBAR_H: i32 = 52;
const PATHBAR_H: i32 = 28;
const HEADER_H: i32 = 26;
const ROW_H: i32 = 28;
const CELL_W: i32 = 104;
const CELL_H: i32 = 98;
const ICON: i32 = 48;
const HOME: &str = "/Users/orbyt";
const USB_MOUNT: &str = "/Volumes/USB";

fn is_usb_path(p: &str) -> bool {
    p == USB_MOUNT || p.starts_with("/Volumes/USB/")
}

fn usb_rel(p: &str) -> &str {
    p.strip_prefix(USB_MOUNT).unwrap_or("").trim_start_matches('/')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Home,
    Desktop,
    Docs,
    Download,
    Pictures,
    Music,
    Folder,
    Notes,
    Drive,
    Apps,
    System,
    Trash,
}

struct Place {
    es: &'static str,
    en: &'static str,
    ca: &'static str,
    path: &'static str,
    glyph: Glyph,
}

const fn place(es: &'static str, en: &'static str, ca: &'static str, path: &'static str, glyph: Glyph) -> Place {
    Place { es, en, ca, path, glyph }
}

const FAVORITES: [Place; 8] = [
    place("Inicio", "Home", "Inici", HOME, Glyph::Home),
    place("Escritorio", "Desktop", "Escriptori", "/Users/orbyt/Desktop", Glyph::Desktop),
    place("Documentos", "Documents", "Documents", "/Users/orbyt/Documents", Glyph::Docs),
    place("Descargas", "Downloads", "Baixades", "/Users/orbyt/Downloads", Glyph::Download),
    place("Imágenes", "Pictures", "Imatges", "/Users/orbyt/Pictures", Glyph::Pictures),
    place("Música", "Music", "Música", "/Users/orbyt/Music", Glyph::Music),
    place("Proyectos", "Projects", "Projectes", "/Users/orbyt/Projects", Glyph::Folder),
    place("Notas", "Notes", "Notes", "/Users/orbyt/Notes", Glyph::Notes),
];

const LOCATIONS: [Place; 4] = [
    place("Orbyt HD", "Orbyt HD", "Orbyt HD", "/", Glyph::Drive),
    place("Aplicaciones", "Applications", "Aplicacions", "/Applications", Glyph::Apps),
    place("Sistema", "System", "Sistema", "/System", Glyph::System),
    place("Papelera", "Trash", "Paperera", TRASH_DIR, Glyph::Trash),
];

fn place_label(p: &Place, lang: Language) -> &'static str {
    i18n::tr(lang, p.es, p.en, p.ca)
}

struct SystemAuthModal {
    target_path: String,
    record_history: bool,
    input: String,
    error: Option<&'static str>,
    no_password: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolBtn {
    NewFolder,
    NewFile,
    MoveToTrash,
    Restore,
    DeleteForever,
    EmptyTrash,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    List,
    Grid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Kind,
    Size,
}

#[derive(Clone, PartialEq)]
enum Hit {
    Back,
    Forward,
    View(View),
    Tool(ToolBtn),
    Search,
    SearchClear,
    Place(&'static str),
    Path(String),
    Sort(SortKey),
    Item(usize),
}

struct Thumb {
    key: String,
    rgba: Vec<u8>,
    w: i32,
    h: i32,
}

struct FileInfoModal {
    name: String,
    path: String,
    kind: String,
    size_bytes: usize,
    is_dir: bool,
    read_only: bool,
}

struct RenameModal {
    old_name: String,
    input: String,
    select_all: bool,
    error: Option<&'static str>,
}

pub struct ExplorerApp {
    cwd: String,
    history: Vec<String>,
    forward: Vec<String>,
    entries: Vec<DirEntry>,
    selected: Option<usize>,
    scroll_row: usize,
    last_click_idx: Option<usize>,
    last_click_ms: u64,
    counter: u32,
    confirm_empty: bool,
    status_msg: Option<String>,
    system_unlocked: bool,
    auth_modal: Option<SystemAuthModal>,
    info_modal: Option<FileInfoModal>,
    rename_modal: Option<RenameModal>,
    show_hidden: bool,
    view: View,
    sort: SortKey,
    sort_asc: bool,
    query: String,
    search_focus: bool,
    /// Click targets from the last frame, relative to the window origin.
    hits: RefCell<Vec<(Rect, Hit)>>,
    max_scroll: Cell<usize>,
    visible_lines: Cell<usize>,
    grid_cols: Cell<usize>,
    thumbs: RefCell<Vec<Thumb>>,
    drag_candidate: Option<(String, i32, i32)>,
    dragging_path: Option<String>,
    last_usb_poll_ms: u64,
}

// ───────────────────────────── helpers ─────────────────────────────

fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn is_code_ext(e: &str) -> bool {
    matches!(e, "rs" | "orb" | "ks" | "conf" | "md" | "html" | "htm" | "css" | "js" | "json" | "py" | "sh" | "toml")
}

fn is_orp_ext(e: &str) -> bool {
    e == "orp" || e == "orbytpackage"
}

fn kind_label(ent: &DirEntry, lang: Language) -> String {
    if ent.is_dir {
        return String::from(i18n::tr(lang, "Carpeta", "Folder", "Carpeta"));
    }
    let e = ext_of(&ent.name);
    let s = match e.as_str() {
        "orp" | "orbytpackage" => i18n::tr(lang, "Paquete Orbyt", "Orbyt Package", "Paquet Orbyt"),
        "ks" => "KeySign (.ks)",
        "orb" => "OrbytScript",
        "html" | "htm" => i18n::tr(lang, "Página web", "Web Page", "Pàgina web"),
        "txt" => i18n::tr(lang, "Documento de texto", "Plain Text", "Document de text"),
        "md" => "Markdown",
        "rs" => i18n::tr(lang, "Código Rust", "Rust Source", "Codi Rust"),
        "json" => "JSON",
        "zip" => i18n::tr(lang, "Archivo ZIP", "ZIP Archive", "Arxiu ZIP"),
        "conf" | "toml" => i18n::tr(lang, "Configuración", "Configuration", "Configuració"),
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" => {
            return format!("{} {}", i18n::tr(lang, "Imagen", "Image", "Imatge"), e.to_ascii_uppercase());
        }
        "mp3" | "wav" | "ogg" | "flac" | "m4a" => {
            return format!("Audio {}", e.to_ascii_uppercase());
        }
        "" => i18n::tr(lang, "Documento", "Document", "Document"),
        _ => {
            return format!("{} {}", i18n::tr(lang, "Archivo", "File", "Arxiu"), e.to_ascii_uppercase());
        }
    };
    String::from(s)
}

fn fmt_size(n: usize) -> String {
    if n < 1024 {
        format!("{} B", n)
    } else if n < 1024 * 1024 {
        format!("{},{} KB", n / 1024, (n % 1024) * 10 / 1024)
    } else {
        let mb = 1024 * 1024;
        format!("{},{} MB", n / mb, (n % mb) * 10 / mb)
    }
}

/// Subtle fill for selected / hovered sidebar rows, like Finder.
fn soft_fill(theme: &Theme, strong: bool) -> Color {
    let a = if strong { 24 } else { 12 };
    if theme.mode == ThemeMode::Dark {
        Color::rgba(255, 255, 255, a + 6)
    } else {
        Color::rgba(0, 0, 0, a)
    }
}

fn draw_glyph(canvas: &mut Canvas, g: Glyph, cx: i32, cy: i32, c: Color) {
    match g {
        Glyph::Home => {
            draw_line_aa(canvas, cx - 8, cy - 1, cx, cy - 8, 20, c);
            draw_line_aa(canvas, cx, cy - 8, cx + 8, cy - 1, 20, c);
            stroke_rounded_rect(canvas, cx - 6, cy - 3, 12, 10, 1, c);
            canvas.fill_rect(cx - 1, cy + 2, 3, 5, c);
        }
        Glyph::Desktop => {
            stroke_rounded_rect(canvas, cx - 8, cy - 7, 17, 12, 2, c);
            canvas.fill_rect(cx - 1, cy + 5, 3, 2, c);
            canvas.fill_rect(cx - 4, cy + 7, 9, 1, c);
        }
        Glyph::Docs => {
            stroke_rounded_rect(canvas, cx - 6, cy - 8, 13, 16, 2, c);
            canvas.fill_rect(cx - 3, cy - 3, 7, 1, c);
            canvas.fill_rect(cx - 3, cy, 7, 1, c);
            canvas.fill_rect(cx - 3, cy + 3, 4, 1, c);
        }
        Glyph::Download => {
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 7 * 16 + 4, 9, c);
            draw_line_aa(canvas, cx, cy - 4, cx, cy + 3, 20, c);
            draw_line_aa(canvas, cx - 3, cy, cx, cy + 3, 20, c);
            draw_line_aa(canvas, cx + 3, cy, cx, cy + 3, 20, c);
        }
        Glyph::Pictures => {
            stroke_rounded_rect(canvas, cx - 8, cy - 6, 17, 13, 2, c);
            draw_line_aa(canvas, cx - 6, cy + 4, cx - 2, cy - 1, 18, c);
            draw_line_aa(canvas, cx - 2, cy - 1, cx + 1, cy + 2, 18, c);
            draw_line_aa(canvas, cx + 1, cy + 2, cx + 3, cy, 18, c);
            draw_line_aa(canvas, cx + 3, cy, cx + 6, cy + 4, 18, c);
            fill_circle_aa(canvas, cx + 3, cy - 3, 1, c);
        }
        Glyph::Music => {
            canvas.fill_rect(cx + 2, cy - 7, 2, 11, c);
            draw_line_aa(canvas, cx + 3, cy - 7, cx + 7, cy - 4, 22, c);
            fill_circle_aa(canvas, cx, cy + 4, 3, c);
        }
        Glyph::Folder => {
            stroke_rounded_rect(canvas, cx - 8, cy - 7, 8, 5, 2, c);
            stroke_rounded_rect(canvas, cx - 8, cy - 4, 17, 11, 2, c);
        }
        Glyph::Notes => {
            stroke_rounded_rect(canvas, cx - 7, cy - 7, 15, 15, 3, c);
            canvas.fill_rect(cx - 4, cy - 3, 8, 1, c);
            canvas.fill_rect(cx - 4, cy, 8, 1, c);
            canvas.fill_rect(cx - 4, cy + 3, 5, 1, c);
        }
        Glyph::Drive => {
            stroke_rounded_rect(canvas, cx - 8, cy - 5, 17, 11, 3, c);
            canvas.fill_rect(cx - 6, cy + 1, 9, 1, c);
            fill_circle_aa(canvas, cx + 5, cy + 1, 1, c);
        }
        Glyph::Apps => {
            for (dx, dy) in [(-8, -8), (1, -8), (-8, 1), (1, 1)] {
                stroke_rounded_rect(canvas, cx + dx, cy + dy, 7, 7, 2, c);
            }
        }
        Glyph::System => {
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 5 * 16, 10, c);
            fill_circle_aa(canvas, cx, cy, 1, c);
            canvas.fill_rect(cx, cy - 8, 1, 3, c);
            canvas.fill_rect(cx, cy + 6, 1, 3, c);
            canvas.fill_rect(cx - 8, cy, 3, 1, c);
            canvas.fill_rect(cx + 6, cy, 3, 1, c);
        }
        Glyph::Trash => draw_trash_icon_18(canvas, cx - 9, cy - 9, c),
    }
}

fn draw_chevron(canvas: &mut Canvas, cx: i32, cy: i32, left: bool, c: Color) {
    let d = if left { 1 } else { -1 };
    draw_line_aa(canvas, cx + 3 * d, cy - 6, cx - 3 * d, cy, 26, c);
    draw_line_aa(canvas, cx - 3 * d, cy, cx + 3 * d, cy + 6, 26, c);
}

fn draw_plus_badge(canvas: &mut Canvas, cx: i32, cy: i32, bg: Color, c: Color) {
    fill_circle_aa(canvas, cx, cy, 5, bg);
    canvas.fill_rect(cx - 3, cy, 7, 1, c);
    canvas.fill_rect(cx, cy - 3, 1, 7, c);
}

fn center_text(canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, s: &str, style: FontStyle, c: Color) {
    let w = measure_text(s, style).0.min(max_w);
    draw_text_clipped(canvas, cx - w / 2, y, max_w, s, style, c);
}

impl ExplorerApp {
    pub fn new() -> Self {
        let mut app = Self {
            cwd: fs::home_dir(),
            history: Vec::new(),
            forward: Vec::new(),
            entries: Vec::new(),
            selected: None,
            scroll_row: 0,
            last_click_idx: None,
            last_click_ms: 0,
            counter: 1,
            confirm_empty: false,
            status_msg: None,
            system_unlocked: false,
            auth_modal: None,
            info_modal: None,
            rename_modal: None,
            show_hidden: false,
            view: View::List,
            sort: SortKey::Name,
            sort_asc: true,
            query: String::new(),
            search_focus: false,
            hits: RefCell::new(Vec::new()),
            max_scroll: Cell::new(0),
            visible_lines: Cell::new(1),
            grid_cols: Cell::new(1),
            thumbs: RefCell::new(Vec::new()),
            last_usb_poll_ms: 0,
            drag_candidate: None,
            dragging_path: None,
        };
        app.refresh();
        app
    }

    fn in_trash(&self) -> bool {
        self.cwd == fs::normalize_path("/", TRASH_DIR)
    }

    /// Periodic re-list for what does not report changes: OrbytFS folders are
    /// refreshed by the desktop on every write (`AppCmd::Refresh`), so only a
    /// USB volume is polled, and at most every 2 s. Returns whether the listing
    /// changed.
    pub fn poll_external(&mut self) -> bool {
        if !is_usb_path(&self.cwd) {
            return false;
        }
        let now = orbyt_kernel::timer::uptime_ms();
        if now.saturating_sub(self.last_usb_poll_ms) < 2000 {
            return false;
        }
        self.last_usb_poll_ms = now;
        let before: Vec<(String, usize)> = self.entries.iter().map(|e| (e.name.clone(), e.size)).collect();
        self.refresh();
        before.len() != self.entries.len() || before.iter().zip(self.entries.iter()).any(|(a, b)| a.0 != b.name || a.1 != b.size)
    }

    pub fn refresh(&mut self) {
        let keep = self.selected.and_then(|i| self.entries.get(i)).map(|e| e.name.clone());
        let mut entries = if is_usb_path(&self.cwd) {
            fat32::list_dir(usb_rel(&self.cwd)).unwrap_or_default()
        } else {
            fs::list_dir(&self.cwd).unwrap_or_default()
        };
        if !self.show_hidden {
            // Hide dot-entries (e.g. .Trash) like Finder does unless Ctrl+H toggled them visible
            entries.retain(|e| !e.name.starts_with('.'));
        }
        if !self.query.is_empty() {
            let q = self.query.to_lowercase();
            entries.retain(|e| e.name.to_lowercase().contains(&q));
        }
        let lang = prefs::language();
        let (key, asc) = (self.sort, self.sort_asc);
        entries.sort_by(|a, b| {
            // Folders always first, like Finder's "Keep folders on top".
            let dirs = b.is_dir.cmp(&a.is_dir);
            if dirs != core::cmp::Ordering::Equal {
                return dirs;
            }
            let ord = match key {
                SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortKey::Kind => kind_label(a, lang)
                    .cmp(&kind_label(b, lang))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                SortKey::Size => a.size.cmp(&b.size).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
        self.entries = entries;
        self.selected = keep.and_then(|n| self.entries.iter().position(|e| e.name == n));
    }

    pub fn navigate_to(&mut self, path: &str, record_history: bool) {
        let norm = fs::normalize_path(&self.cwd, path);
        if norm == fs::normalize_path("/", TRASH_DIR) {
            let _ = fs::mkdir(TRASH_DIR);
        }
        if fs::is_system_path(&norm) && (!self.system_unlocked || !prefs::has_password()) {
            self.system_unlocked = false;
            self.auth_modal = Some(SystemAuthModal {
                target_path: norm,
                record_history,
                input: String::new(),
                error: None,
                no_password: !prefs::has_password(),
            });
            return;
        }
        if fs::is_dir(&norm) || (is_usb_path(&norm) && fat32::is_mounted() && fat32::is_dir(usb_rel(&norm))) {
            if record_history && norm != self.cwd {
                self.history.push(self.cwd.clone());
                self.forward.clear();
            }
            self.cwd = norm;
            self.selected = None;
            self.scroll_row = 0;
            self.confirm_empty = false;
            self.status_msg = None;
            self.query.clear();
            self.search_focus = false;
            self.refresh();
        }
    }

    fn go_back(&mut self) {
        if let Some(prev) = self.history.pop() {
            let cur = self.cwd.clone();
            self.navigate_to(&prev, false);
            if self.cwd != cur {
                self.forward.push(cur);
            }
        }
    }

    fn go_forward(&mut self) {
        if let Some(next) = self.forward.pop() {
            let cur = self.cwd.clone();
            self.navigate_to(&next, false);
            if self.cwd != cur {
                self.history.push(cur);
            }
        }
    }

    fn auth_modal_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let mw = (rect.w - 40).clamp(260, 396);
        let mh = 204;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let input_r = Rect::new(mx + 16, my + 102, mw - 32, 30);
        let btn_w = (mw - 42) / 2;
        let by = my + mh - 42;
        let cancel_r = Rect::new(mx + 16, by, btn_w, 28);
        let ok_r = Rect::new(cancel_r.right() + 10, by, btn_w, 28);
        (modal, input_r, cancel_r, ok_r)
    }

    fn try_unlock_system(&mut self) {
        let Some(ref mut modal) = self.auth_modal else { return };
        if !prefs::has_password() {
            modal.no_password = true;
            return;
        }
        if prefs::verify_password(&modal.input) {
            let target = modal.target_path.clone();
            let rec = modal.record_history;
            self.auth_modal = None;
            self.system_unlocked = true;
            self.navigate_to(&target, rec);
        } else {
            modal.error = Some("Contraseña incorrecta");
            modal.input.clear();
        }
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.auth_modal.is_some() || self.info_modal.is_some() {
            return;
        }
        let step = if self.view == View::Grid { 1 } else { 3 };
        let max = self.max_scroll.get();
        if delta > 0 {
            self.scroll_row = (self.scroll_row + delta as usize * step).min(max);
        } else if delta < 0 {
            self.scroll_row = self.scroll_row.saturating_sub((-delta) as usize * step);
        }
    }

    fn go_up(&mut self) {
        if self.cwd == "/" {
            return;
        }
        let parent = if self.in_trash() || self.cwd == USB_MOUNT {
            String::from(HOME)
        } else {
            fs::normalize_path(&self.cwd, "..")
        };
        self.navigate_to(&parent, true);
    }

    fn entry_full_path(&self, name: &str) -> String {
        if self.cwd == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", self.cwd, name)
        }
    }

    fn btn_label(&self, b: ToolBtn, lang: Language) -> &'static str {
        match b {
            ToolBtn::NewFolder => i18n::tr(lang, "Nueva carpeta", "New Folder", "Carpeta nova"),
            ToolBtn::NewFile => i18n::tr(lang, "Nuevo documento", "New Document", "Document nou"),
            ToolBtn::MoveToTrash => i18n::tr(lang, "Trasladar a la Papelera", "Move to Trash", "Mou a la Paperera"),
            ToolBtn::Restore => i18n::tr(lang, "Restaurar", "Put Back", "Restaurar"),
            ToolBtn::DeleteForever => i18n::tr(lang, "Eliminar", "Delete", "Eliminar"),
            ToolBtn::EmptyTrash => {
                if self.confirm_empty {
                    i18n::tr(lang, "¿Vaciar? Confirmar", "Empty? Confirm", "Buidar? Confirmar")
                } else {
                    i18n::tr(lang, "Vaciar", "Empty", "Buidar")
                }
            }
        }
    }

    fn btn_enabled(&self, b: ToolBtn) -> bool {
        if fs::is_system_path(&self.cwd) || is_usb_path(&self.cwd) {
            return false;
        }
        match b {
            ToolBtn::NewFolder | ToolBtn::NewFile => true,
            ToolBtn::MoveToTrash | ToolBtn::Restore | ToolBtn::DeleteForever => self.selected.is_some(),
            ToolBtn::EmptyTrash => !self.entries.is_empty(),
        }
    }

    pub fn copy_selected(&mut self, cut: bool) {
        let Some(ent) = self.selected_entry() else {
            return;
        };
        let full = self.entry_full_path(&ent.name);
        if cut && (fs::is_system_path(&full) || is_usb_path(&full)) {
            self.status_msg = Some(String::from("Solo lectura: no se puede mover"));
            return;
        }
        crate::clipboard::set_file(&full, cut);
        crate::clipboard::set_text(&ent.name);
        self.status_msg = Some(format!("{} \"{}\"", if cut { "Cortado:" } else { "Copiado:" }, ent.name));
    }

    pub fn paste_from_clipboard(&mut self) {
        if fs::is_system_path(&self.cwd) || is_usb_path(&self.cwd) || self.in_trash() {
            self.status_msg = Some(String::from("No se puede pegar en esta carpeta"));
            return;
        }
        let Some((src, cut)) = crate::clipboard::get_file() else {
            return;
        };
        let fname = src.rsplit('/').next().unwrap_or("archivo");
        let mut dst = self.entry_full_path(fname);
        if dst == src && !cut {
            let (stem, ext) = match fname.rsplit_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (fname, None),
            };
            for idx in 1..99u32 {
                let cand_name = match ext {
                    Some(e) => format!("{}_copia_{}.{}", stem, idx, e),
                    None => format!("{}_copia_{}", stem, idx),
                };
                let cand = self.entry_full_path(&cand_name);
                if !fs::exists(&cand) {
                    dst = cand;
                    break;
                }
            }
        }
        let res = if cut {
            fs::rename(&src, &dst)
        } else if is_usb_path(&src) {
            if fat32::is_dir(usb_rel(&src)) {
                fs::mkdir(&dst)
            } else {
                fat32::read_file(usb_rel(&src), 16 * 1024 * 1024).and_then(|bytes| {
                    let r = fs::write_file(&dst, &bytes);
                    if r.is_ok() {
                        persist::mark_dirty();
                    }
                    r
                })
            }
        } else if fs::is_dir(&src) {
            fs::mkdir(&dst)
        } else {
            fs::read_file(&src).and_then(|bytes| fs::write_file(&dst, &bytes))
        };
        match res {
            Ok(()) => {
                if cut {
                    crate::clipboard::clear_file();
                }
                self.status_msg = Some(format!("Pegado en {}", self.cwd));
                self.refresh();
            }
            Err(e) => {
                self.status_msg = Some(String::from(e));
            }
        }
    }

    fn hit_at(&self, rect: Rect, mx: i32, my: i32) -> Option<Hit> {
        let (lx, ly) = (mx - rect.x, my - rect.y);
        self.hits.borrow().iter().rev().find(|(r, _)| r.contains(lx, ly)).map(|(_, h)| h.clone())
    }

    /// Right-click support: selects the item under the pointer (or clears the selection).
    pub fn select_at(&mut self, rect: Rect, mx: i32, my: i32) {
        match self.hit_at(rect, mx, my) {
            Some(Hit::Item(i)) if i < self.entries.len() => self.selected = Some(i),
            None if mx >= rect.x + self.sidebar_w(rect) => self.selected = None,
            _ => {}
        }
    }

    /// Empty parts of the toolbar move the window (it has no separate title bar).
    pub fn is_drag_region(&self, rect: Rect, mx: i32, my: i32) -> bool {
        if self.auth_modal.is_some() || self.info_modal.is_some() || self.rename_modal.is_some() || my < rect.y || my >= rect.y + TOOLBAR_H {
            return false;
        }
        self.hit_at(rect, mx, my).is_none()
    }

    pub fn toolbar_hit_rects(&self) -> (bool, Vec<Rect>) {
        let modal = self.auth_modal.is_some() || self.info_modal.is_some() || self.rename_modal.is_some();
        let rects = self
            .hits
            .borrow()
            .iter()
            .filter(|(r, _)| r.y < TOOLBAR_H)
            .map(|(r, _)| *r)
            .collect();
        (modal, rects)
    }

    pub fn has_selection(&self) -> bool {
        self.selected.is_some()
    }

    pub fn can_rename_selected(&self) -> bool {
        self.selected_entry().is_some()
            && !fs::is_system_path(&self.cwd)
            && !is_usb_path(&self.cwd)
            && !self.in_trash()
    }

    fn open_rename_modal(&mut self) {
        if !self.can_rename_selected() {
            return;
        }
        if let Some(ent) = self.selected_entry() {
            self.rename_modal = Some(RenameModal {
                old_name: ent.name.clone(),
                input: ent.name,
                select_all: true,
                error: None,
            });
        }
    }

    fn commit_rename(&mut self) {
        let Some(modal) = self.rename_modal.as_ref() else { return };
        let old_name = modal.old_name.clone();
        let new_name = String::from(modal.input.trim());
        if new_name.is_empty() || new_name == "." || new_name == ".." {
            if let Some(m) = self.rename_modal.as_mut() { m.error = Some("Escribe un nombre válido"); }
            return;
        }
        if new_name.len() > 120 || new_name.chars().any(|c| c == '/' || c == '\\' || c.is_control()) {
            if let Some(m) = self.rename_modal.as_mut() { m.error = Some("El nombre contiene caracteres no válidos"); }
            return;
        }
        if new_name == old_name {
            self.rename_modal = None;
            return;
        }
        let src = self.entry_full_path(&old_name);
        let dst = self.entry_full_path(&new_name);
        match fs::rename(&src, &dst) {
            Ok(()) => {
                self.rename_modal = None;
                self.refresh();
                self.selected = self.entries.iter().position(|e| e.name == new_name);
                self.status_msg = Some(format!("Nombre cambiado a «{}»", new_name));
            }
            Err(e) => if let Some(m) = self.rename_modal.as_mut() { m.error = Some(e); },
        }
    }

    fn rename_modal_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let mw = (rect.w - 40).clamp(280, 400);
        let mh = 176;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let input = Rect::new(mx + 18, my + 58, mw - 36, 30);
        let cancel = Rect::new(mx + mw - 190, my + mh - 38, 78, 26);
        let ok = Rect::new(mx + mw - 102, my + mh - 38, 84, 26);
        (modal, input, cancel, ok)
    }

    pub fn ctx_rename_selected(&mut self) {
        self.open_rename_modal();
    }

    pub fn in_system(&self) -> bool {
        fs::is_system_path(&self.cwd)
    }

    /// Full path of the selected entry when it is a picture.
    pub fn selected_image_path(&self) -> Option<String> {
        let ent = self.entries.get(self.selected?)?;
        if ent.is_dir || !orbyt_gfx::image::is_image_filename(&ent.name) {
            return None;
        }
        Some(self.entry_full_path(&ent.name))
    }

    /// Path of the selected file (not folders), e.g. to send it with OrbytDrop.
    pub fn selected_file_path(&self) -> Option<String> {
        let ent = self.entries.get(self.selected?)?;
        if ent.is_dir {
            return None;
        }
        Some(self.entry_full_path(&ent.name))
    }

    /// Path of the selected file or folder when it can go into a ZIP.
    pub fn selected_compressible(&self) -> Option<String> {
        let full = self.entry_full_path(&self.selected_entry()?.name);
        (!self.in_trash() && !is_usb_path(&full)).then_some(full)
    }

    /// Path of the selected ZIP.
    pub fn selected_zip(&self) -> Option<String> {
        self.selected_file_path().filter(|p| crate::zipkit::is_zip_filename(p) && !self.in_trash() && !is_usb_path(p))
    }

    pub fn ctx_open_selected(&mut self) -> AppAction {
        self.activate_selected()
    }

    pub fn ctx_new_folder(&mut self) {
        if self.btn_enabled(ToolBtn::NewFolder) {
            self.run_tool(ToolBtn::NewFolder);
        }
    }

    pub fn ctx_trash_selected(&mut self) {
        if self.btn_enabled(ToolBtn::MoveToTrash) {
            self.run_tool(ToolBtn::MoveToTrash);
        } else if self.btn_enabled(ToolBtn::DeleteForever) {
            self.run_tool(ToolBtn::DeleteForever);
        }
    }

    fn selected_entry(&self) -> Option<DirEntry> {
        self.selected.and_then(|i| self.entries.get(i).cloned())
    }

    fn trash_selected(&mut self) {
        let Some(ent) = self.selected_entry() else { return };
        let full = self.entry_full_path(&ent.name);
        let lang = prefs::language();
        self.status_msg = Some(match fs::move_to_trash(&full) {
            Ok(_) => format!(
                "{} \"{}\"",
                i18n::tr(lang, "Movido a la Papelera:", "Moved to Trash:", "Mogut a la Paperera:"),
                ent.name
            ),
            Err(e) => String::from(e),
        });
        self.selected = None;
        self.refresh();
    }

    fn unique_name(&self, base: &str, ext: &str) -> String {
        let make = |n: u32| {
            let stem = if n <= 1 { String::from(base) } else { format!("{} {}", base, n) };
            if ext.is_empty() {
                stem
            } else {
                format!("{}.{}", stem, ext)
            }
        };
        for n in 1..500 {
            let cand = make(n);
            if !fs::exists(&self.entry_full_path(&cand)) {
                return cand;
            }
        }
        make(self.counter + 500)
    }

    fn run_tool(&mut self, b: ToolBtn) {
        if b != ToolBtn::EmptyTrash {
            self.confirm_empty = false;
        }
        let lang = prefs::language();
        match b {
            ToolBtn::NewFolder => {
                let name = self.unique_name(i18n::tr(lang, "Carpeta sin título", "untitled folder", "Carpeta sense títol"), "");
                self.counter += 1;
                if fs::mkdir(&self.entry_full_path(&name)).is_ok() {
                    self.query.clear();
                    self.refresh();
                    self.selected = self.entries.iter().position(|e| e.name == name);
                    if let Some(i) = self.selected {
                        self.ensure_visible(i);
                    }
                }
                return;
            }
            ToolBtn::NewFile => {
                let name = self.unique_name(i18n::tr(lang, "Documento sin título", "untitled", "Document sense títol"), "txt");
                self.counter += 1;
                if fs::write_file(&self.entry_full_path(&name), b"").is_ok() {
                    self.query.clear();
                    self.refresh();
                    self.selected = self.entries.iter().position(|e| e.name == name);
                    if let Some(i) = self.selected {
                        self.ensure_visible(i);
                    }
                }
                return;
            }
            ToolBtn::MoveToTrash => self.trash_selected(),
            ToolBtn::Restore => {
                if let Some(ent) = self.selected_entry() {
                    self.status_msg = Some(match fs::restore_from_trash(&ent.name) {
                        Ok(p) => format!("{} {}", i18n::tr(lang, "Restaurado en", "Put back to", "Restaurat a"), p),
                        Err(e) => String::from(e),
                    });
                    self.selected = None;
                }
            }
            ToolBtn::DeleteForever => {
                if let Some(ent) = self.selected_entry() {
                    self.status_msg = Some(match fs::delete_from_trash(&ent.name) {
                        Ok(()) => format!(
                            "\"{}\" {}",
                            ent.name,
                            i18n::tr(lang, "eliminado definitivamente", "deleted permanently", "eliminat definitivament")
                        ),
                        Err(e) => String::from(e),
                    });
                    self.selected = None;
                }
            }
            ToolBtn::EmptyTrash => {
                if self.entries.is_empty() {
                    return;
                }
                if !self.confirm_empty {
                    self.confirm_empty = true;
                    return;
                }
                let n = fs::empty_trash();
                prefs::play_alert_sound(prefs::AlertTone::Trash);
                self.confirm_empty = false;
                self.selected = None;
                self.status_msg = Some(format!(
                    "{} ({} {})",
                    i18n::tr(lang, "Papelera vaciada", "Trash emptied", "Paperera buidada"),
                    n,
                    i18n::tr(lang, "elementos", "items", "elements")
                ));
            }
        }
        self.refresh();
    }

    fn activate_selected(&mut self) -> AppAction {
        if self.in_trash() {
            return AppAction::None;
        }
        let Some(idx) = self.selected else {
            return AppAction::None;
        };
        let Some(ent) = self.entries.get(idx).cloned() else {
            return AppAction::None;
        };
        let full = self.entry_full_path(&ent.name);
        let lower = ent.name.to_ascii_lowercase();
        if ent.is_dir {
            self.navigate_to(&full, true);
            return AppAction::None;
        }
        let open_path = if is_usb_path(&full) {
            match fat32::read_file(usb_rel(&full), 16 * 1024 * 1024) {
                Ok(bytes) => {
                    let _ = fs::mkdir("/Users/orbyt/Downloads");
                    let local = format!("/Users/orbyt/Downloads/{}", ent.name);
                    if fs::write_file(&local, &bytes).is_ok() {
                        persist::mark_dirty();
                        local
                    } else {
                        self.status_msg = Some(String::from("No se pudo copiar desde USB a Descargas"));
                        return AppAction::None;
                    }
                }
                Err(e) => {
                    self.status_msg = Some(String::from(e));
                    return AppAction::None;
                }
            }
        } else {
            full
        };
        let _ = lower;
        action_for_file(open_path)
    }

    fn ensure_visible(&mut self, idx: usize) {
        let line = if self.view == View::Grid { idx / self.grid_cols.get().max(1) } else { idx };
        let vis = self.visible_lines.get().max(1);
        if line < self.scroll_row {
            self.scroll_row = line;
        } else if line >= self.scroll_row + vis {
            self.scroll_row = line + 1 - vis;
        }
    }

    fn folder_title(&self, lang: Language) -> String {
        if self.cwd == USB_MOUNT {
            return String::from("USB (FAT32)");
        }
        if let Some(p) = FAVORITES.iter().chain(LOCATIONS.iter()).find(|p| p.path == self.cwd) {
            return String::from(place_label(p, lang));
        }
        String::from(self.cwd.rsplit('/').next().unwrap_or(&self.cwd))
    }

    fn sidebar_w(&self, rect: Rect) -> i32 {
        if rect.w < 520 {
            150
        } else {
            SIDEBAR_W
        }
    }

    // ───────────────────────────── rendering ─────────────────────────────

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.render_ui(canvas, rect, theme, -10_000, -10_000);
    }

    /// Full render with the pointer position, for hover feedback.
    pub fn render_ui(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, mx: i32, my: i32) {
        let lang = prefs::language();
        let mut hits: Vec<(Rect, Hit)> = Vec::new();
        let mut tooltip: Option<(i32, i32, &'static str)> = None;
        // Hover is ignored while any modal sheet is up.
        let (mx, my) = if self.auth_modal.is_some() || self.info_modal.is_some() || self.rename_modal.is_some() {
            (-10_000, -10_000)
        } else {
            (mx, my)
        };

        let sb = self.sidebar_w(rect);
        canvas.fill_rect(rect.x, rect.y, sb, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + sb, rect.y, 1, rect.h, theme.divider);
        let main = Rect::new(rect.x + sb + 1, rect.y, rect.w - sb - 1, rect.h);
        canvas.fill_rect(main.x, main.y, main.w, main.h, theme.window_bg);

        self.render_sidebar(canvas, rect, sb, theme, lang, mx, my, &mut hits);
        self.render_toolbar(canvas, rect, main, theme, lang, mx, my, &mut hits, &mut tooltip);

        let content = Rect::new(main.x, main.y + TOOLBAR_H, main.w, main.h - TOOLBAR_H - PATHBAR_H);
        canvas.push_clip(content);
        if self.entries.is_empty() {
            self.max_scroll.set(0);
            self.render_empty(canvas, content, theme, lang);
            if self.view == View::List && !self.in_trash() {
                self.render_list_header(canvas, content, theme, lang, &mut hits);
            }
        } else if self.view == View::List {
            self.render_list(canvas, content, theme, lang, mx, my, &mut hits);
        } else {
            self.render_grid(canvas, content, theme, mx, my, &mut hits);
        }
        canvas.pop_clip();

        self.render_pathbar(canvas, rect, main, theme, lang, mx, my, &mut hits);

        if let Some((tx, ty, label)) = tooltip {
            let tw = measure_text(label, FontStyle::Ui12).0 + 14;
            let x = tx.min(rect.right() - tw - 6).max(rect.x + 4);
            draw_soft_shadow(canvas, x, ty, tw, 22, 6, 6, 40);
            fill_rounded_rect(canvas, x, ty, tw, 22, 6, theme.menu_bg);
            stroke_rounded_rect(canvas, x, ty, tw, 22, 6, theme.divider);
            draw_text(canvas, x + 7, ty + 4, label, FontStyle::Ui12, theme.text_primary);
        }

        if self.auth_modal.is_some() {
            self.render_auth_modal(canvas, rect, theme);
        }
        if self.info_modal.is_some() {
            self.render_info_modal(canvas, rect, theme);
        }
        if self.rename_modal.is_some() {
            self.render_rename_modal(canvas, rect, theme);
        }

        // Store hit areas relative to the window, so the open animation's off-screen
        // render (at 0,0) produces the same layout.
        for (r, _) in hits.iter_mut() {
            r.x -= rect.x;
            r.y -= rect.y;
        }
        *self.hits.borrow_mut() = hits;
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        sb: i32,
        theme: &Theme,
        lang: Language,
        mx: i32,
        my: i32,
        hits: &mut Vec<(Rect, Hit)>,
    ) {
        let mut y = rect.y + 48;
        let sections: [(&str, &[Place]); 2] = [
            (i18n::tr(lang, "Favoritos", "Favorites", "Preferits"), &FAVORITES),
            (i18n::tr(lang, "Ubicaciones", "Locations", "Ubicacions"), &LOCATIONS),
        ];
        for (title, places) in sections.iter() {
            if y + 40 > rect.bottom() {
                break;
            }
            draw_text(canvas, rect.x + 16, y, title, FontStyle::Ui12, theme.text_muted);
            y += 20;
            for p in places.iter() {
                if p.path != TRASH_DIR && p.path != "/" && !fs::is_dir(p.path) {
                    continue;
                }
                if y + 26 > rect.bottom() - 4 {
                    break;
                }
                let r = Rect::new(rect.x + 8, y, sb - 16, 26);
                let active = self.cwd == p.path;
                if active {
                    crate::liquidkit::select(canvas, "explorer.places", crate::liquidkit::id_of(p.path), orbyt_gfx::Rect::new(r.x, r.y, r.w, r.h), 7, soft_fill(theme, true));
                } else if r.contains(mx, my) {
                    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, soft_fill(theme, false));
                }
                let gc = if p.glyph == Glyph::Trash && !active { theme.text_secondary } else { theme.accent };
                draw_glyph(canvas, p.glyph, r.x + 15, r.y + 13, gc);
                draw_text_clipped(canvas, r.x + 32, r.y + 5, r.w - 38, place_label(p, lang), FontStyle::Ui14, theme.text_primary);
                hits.push((r, Hit::Place(p.path)));
                y += 28;
            }
            if *title == i18n::tr(lang, "Ubicaciones", "Locations", "Ubicacions")
                && fat32::is_mounted()
                && y + 26 <= rect.bottom() - 4
            {
                let r = Rect::new(rect.x + 8, y, sb - 16, 26);
                let active = is_usb_path(&self.cwd);
                if active {
                    crate::liquidkit::select(canvas, "explorer.places", crate::liquidkit::id_of("__usb"), orbyt_gfx::Rect::new(r.x, r.y, r.w, r.h), 7, soft_fill(theme, true));
                } else if r.contains(mx, my) {
                    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, soft_fill(theme, false));
                }
                draw_glyph(canvas, Glyph::Drive, r.x + 15, r.y + 13, Color::rgb(56, 189, 248));
                let usb_lbl = fat32::volume_label()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| String::from("USB (FAT32)"));
                draw_text_clipped(canvas, r.x + 32, r.y + 5, r.w - 38, &usb_lbl, FontStyle::Ui14, theme.text_primary);
                hits.push((r, Hit::Place(USB_MOUNT)));
                y += 28;
            }
            y += 12;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_toolbar(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        main: Rect,
        theme: &Theme,
        lang: Language,
        mx: i32,
        my: i32,
        hits: &mut Vec<(Rect, Hit)>,
        tooltip: &mut Option<(i32, i32, &'static str)>,
    ) {
        let cy = rect.y + 26;
        canvas.fill_rect(main.x, rect.y + TOOLBAR_H - 1, main.w, 1, theme.divider);

        // Back / forward
        let nav = [(Hit::Back, !self.history.is_empty(), true), (Hit::Forward, !self.forward.is_empty(), false)];
        let mut x = main.x + 10;
        for (hit, enabled, left) in nav {
            let r = Rect::new(x, cy - 14, 28, 28);
            if enabled && r.contains(mx, my) {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, soft_fill(theme, false));
            }
            let c = if enabled { theme.text_secondary } else { theme.text_muted.with_alpha(110) };
            draw_chevron(canvas, r.x + 14, cy, left, c);
            hits.push((r, hit));
            x += 30;
        }

        // Right side, from the right edge: search, view switch, actions.
        let mut right = main.right() - 12;
        let show_search = main.w >= 430;
        if show_search {
            let sw = (main.w / 4).clamp(120, 190);
            let r = Rect::new(right - sw, cy - 14, sw, 28);
            let bg = if theme.mode == ThemeMode::Dark { Color::rgba(255, 255, 255, 18) } else { Color::rgba(0, 0, 0, 13) };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
            if self.search_focus {
                stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.accent);
            }
            draw_search_icon(canvas, r.x + 14, cy, theme.text_muted);
            let tx = r.x + 28;
            let tw = r.w - 28 - if self.query.is_empty() { 8 } else { 26 };
            if self.query.is_empty() {
                draw_text_clipped(canvas, tx, cy - 8, tw, i18n::tr(lang, "Buscar", "Search", "Cerca"), FontStyle::Ui12, theme.text_muted);
                if self.search_focus {
                    canvas.fill_rect(tx, cy - 7, 1, 14, theme.accent);
                }
            } else {
                let mut shown = self.query.clone();
                while measure_text(&shown, FontStyle::Ui12).0 > tw - 2 && shown.chars().count() > 1 {
                    shown.remove(0);
                }
                draw_text(canvas, tx, cy - 8, &shown, FontStyle::Ui12, theme.text_primary);
                if self.search_focus {
                    canvas.fill_rect(tx + measure_text(&shown, FontStyle::Ui12).0 + 1, cy - 7, 1, 14, theme.accent);
                }
                let cr = Rect::new(r.right() - 22, cy - 8, 16, 16);
                fill_circle_aa(canvas, cr.x + 8, cy, 7, theme.text_muted.with_alpha(150));
                draw_line_aa(canvas, cr.x + 5, cy - 3, cr.x + 11, cy + 3, 18, theme.window_bg);
                draw_line_aa(canvas, cr.x + 5, cy + 3, cr.x + 11, cy - 3, 18, theme.window_bg);
                hits.push((cr, Hit::SearchClear));
            }
            hits.push((r, Hit::Search));
            right = r.x - 12;
        }

        // View switch (list / icons)
        {
            let seg_w = 30;
            let r = Rect::new(right - seg_w * 2, cy - 13, seg_w * 2, 26);
            let bg = if theme.mode == ThemeMode::Dark { Color::rgba(255, 255, 255, 14) } else { Color::rgba(0, 0, 0, 10) };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
            for (i, v) in [View::List, View::Grid].iter().enumerate() {
                let sr = Rect::new(r.x + i as i32 * seg_w, r.y, seg_w, r.h);
                let on = self.view == *v;
                if on {
                    fill_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, theme.surface_elevated);
                    stroke_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, theme.divider);
                }
                let c = if on { theme.text_primary } else { theme.text_secondary };
                let (gx, gy) = (sr.x + sr.w / 2, sr.y + sr.h / 2);
                match v {
                    View::List => {
                        for k in -1..=1 {
                            canvas.fill_rect(gx - 6, gy + k * 4, 2, 2, c);
                            canvas.fill_rect(gx - 2, gy + k * 4, 9, 2, c);
                        }
                    }
                    View::Grid => {
                        for (dx, dy) in [(-6, -6), (1, -6), (-6, 1), (1, 1)] {
                            fill_rounded_rect(canvas, gx + dx, gy + dy, 5, 5, 1, c);
                        }
                    }
                }
                if sr.contains(mx, my) {
                    *tooltip = Some((sr.x - 10, sr.bottom() + 6, match v {
                        View::List => i18n::tr(lang, "Ver como lista", "View as List", "Veure com a llista"),
                        View::Grid => i18n::tr(lang, "Ver como iconos", "View as Icons", "Veure com a icones"),
                    }));
                }
                hits.push((sr, Hit::View(*v)));
            }
            right = r.x - 10;
        }

        // Actions
        let tools: &[ToolBtn] = if self.in_trash() {
            &[ToolBtn::Restore, ToolBtn::DeleteForever, ToolBtn::EmptyTrash]
        } else {
            &[ToolBtn::NewFolder, ToolBtn::NewFile, ToolBtn::MoveToTrash]
        };
        for &b in tools.iter().rev() {
            let enabled = self.btn_enabled(b);
            if self.in_trash() {
                // Text buttons: these are rare, destructive actions — spell them out.
                let label = self.btn_label(b, lang);
                let w = measure_text(label, FontStyle::Ui12).0 + 20;
                let r = Rect::new(right - w, cy - 13, w, 26);
                let confirm = b == ToolBtn::EmptyTrash && self.confirm_empty;
                let bg = if confirm {
                    Color::rgb(220, 38, 38)
                } else if enabled && r.contains(mx, my) {
                    soft_fill(theme, true)
                } else {
                    soft_fill(theme, false)
                };
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
                let fg = if !enabled {
                    theme.text_muted
                } else if confirm {
                    Color::WHITE
                } else if b == ToolBtn::Restore {
                    theme.accent
                } else {
                    Color::rgb(235, 87, 87)
                };
                draw_text(canvas, r.x + 10, cy - 8, label, FontStyle::Ui12, fg);
                hits.push((r, Hit::Tool(b)));
                right = r.x - 6;
            } else {
                let r = Rect::new(right - 30, cy - 14, 30, 28);
                if enabled && r.contains(mx, my) {
                    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, soft_fill(theme, false));
                }
                let c = if enabled { theme.text_secondary } else { theme.text_muted.with_alpha(110) };
                let (gx, gy) = (r.x + 15, cy);
                match b {
                    ToolBtn::NewFolder => {
                        draw_glyph(canvas, Glyph::Folder, gx - 1, gy, c);
                        draw_plus_badge(canvas, gx + 7, gy + 5, theme.window_bg, c);
                    }
                    ToolBtn::NewFile => {
                        draw_glyph(canvas, Glyph::Docs, gx - 1, gy, c);
                        draw_plus_badge(canvas, gx + 6, gy + 5, theme.window_bg, c);
                    }
                    _ => draw_trash_icon_18(canvas, gx - 9, gy - 9, c),
                }
                if r.contains(mx, my) {
                    *tooltip = Some((r.x - 20, r.bottom() + 6, self.btn_label(b, lang)));
                }
                hits.push((r, Hit::Tool(b)));
                right = r.x - 2;
            }
        }

        // Title: the folder's name, like Finder.
        let tx = main.x + 76;
        let title = self.folder_title(lang);
        draw_text_clipped(canvas, tx, cy - 9, (right - tx - 10).max(20), &title, FontStyle::Ui14Bold, theme.text_primary);
    }

    fn list_columns(&self, content: Rect) -> (i32, i32, i32) {
        // (kind x, size right edge, name width)
        let size_right = content.right() - 18;
        let kind_w = if self.in_trash() { 190 } else { 150 };
        let kind_x = if content.w > 470 { size_right - 80 - kind_w } else { content.right() + 100 };
        (kind_x, size_right, (kind_x.min(size_right - 80) - content.x - 56).max(60))
    }

    fn render_list_header(&self, canvas: &mut Canvas, content: Rect, theme: &Theme, lang: Language, hits: &mut Vec<(Rect, Hit)>) {
        let (kind_x, size_right, _) = self.list_columns(content);
        let hy = content.y;
        canvas.fill_rect(content.x, hy + HEADER_H - 1, content.w, 1, theme.divider);
        let cols: [(SortKey, &str, i32, bool); 3] = [
            (SortKey::Name, i18n::tr(lang, "Nombre", "Name", "Nom"), content.x + 16, false),
            (
                SortKey::Kind,
                if self.in_trash() {
                    i18n::tr(lang, "Ubicación original", "Original Location", "Ubicació original")
                } else {
                    i18n::tr(lang, "Tipo", "Kind", "Tipus")
                },
                kind_x,
                false,
            ),
            (SortKey::Size, i18n::tr(lang, "Tamaño", "Size", "Mida"), size_right, true),
        ];
        for (key, label, x, right_align) in cols {
            if x > content.right() {
                continue;
            }
            let w = measure_text(label, FontStyle::Ui12).0;
            let lx = if right_align { x - w } else { x };
            let active = self.sort == key;
            let c = if active { theme.text_primary } else { theme.text_secondary };
            draw_text(canvas, lx, hy + 6, label, FontStyle::Ui12, c);
            if active {
                // Small sort chevron after (or before, when right-aligned) the label.
                let ax = if right_align { lx - 9 } else { lx + w + 8 };
                let ay = hy + 13;
                let d = if self.sort_asc { -1 } else { 1 };
                draw_line_aa(canvas, ax - 3, ay - d * 2, ax, ay + d * 1, 16, c);
                draw_line_aa(canvas, ax, ay + d * 1, ax + 3, ay - d * 2, 16, c);
            }
            let hx = if right_align { x - w - 16 } else { x - 6 };
            hits.push((Rect::new(hx, hy, w + 22, HEADER_H), Hit::Sort(key)));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list(
        &self,
        canvas: &mut Canvas,
        content: Rect,
        theme: &Theme,
        lang: Language,
        mx: i32,
        my: i32,
        hits: &mut Vec<(Rect, Hit)>,
    ) {
        self.render_list_header(canvas, content, theme, lang, hits);
        let (kind_x, size_right, name_w) = self.list_columns(content);
        let list_y = content.y + HEADER_H + 4;
        let vis = ((content.bottom() - list_y) / ROW_H).max(1) as usize;
        self.visible_lines.set(vis);
        let max = self.entries.len().saturating_sub(vis);
        self.max_scroll.set(max);
        let start = self.scroll_row.min(max);
        let stripe = if theme.mode == ThemeMode::Dark { Color::rgba(255, 255, 255, 7) } else { Color::rgba(0, 0, 0, 8) };

        for (vis_i, (i, ent)) in self.entries.iter().enumerate().skip(start).take(vis + 1).enumerate() {
            let ry = list_y + vis_i as i32 * ROW_H;
            let row = Rect::new(content.x + 8, ry, content.w - 16, ROW_H - 2);
            let sel = self.selected == Some(i);
            if sel {
                crate::liquidkit::select(canvas, "explorer.list", i as u64, orbyt_gfx::Rect::new(row.x, row.y, row.w, row.h), 6, theme.accent);
            } else if row.contains(mx, my) {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 6, soft_fill(theme, false));
            } else if i % 2 == 1 {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 6, stripe);
            }

            let e = ext_of(&ent.name);
            let (ix, iy) = (row.x + 8, ry + 4);
            if ent.is_dir {
                draw_finder_icon_18(canvas, ix, iy, true, false);
            } else if orbyt_gfx::image::is_image_filename(&ent.name) {
                draw_image_icon_18(canvas, ix, iy);
            } else if is_orp_ext(&e) {
                draw_orp_icon_18(canvas, ix, iy);
            } else {
                draw_finder_icon_18(canvas, ix, iy, false, is_code_ext(&e));
            }

            let fg = if sel { Color::WHITE } else { theme.text_primary };
            let fg2 = if sel { Color::rgba(255, 255, 255, 215) } else { theme.text_secondary };
            draw_text_clipped(canvas, row.x + 34, ry + 6, name_w, &ent.name, FontStyle::Ui14, fg);

            if kind_x < content.right() {
                let kind = if self.in_trash() {
                    fs::trash_origin(&ent.name)
                        .map(|p| fs::normalize_path(&p, "..").replacen(HOME, "~", 1))
                        .unwrap_or_else(|| String::from("—"))
                } else {
                    kind_label(ent, lang)
                };
                draw_text_clipped(canvas, kind_x, ry + 7, size_right - 86 - kind_x, &kind, FontStyle::Ui12, fg2);
            }
            let size_s = if ent.is_dir { String::from("—") } else { fmt_size(ent.size) };
            let sw = measure_text(&size_s, FontStyle::Ui12).0;
            draw_text(canvas, size_right - sw, ry + 7, &size_s, FontStyle::Ui12, fg2);
            hits.push((row, Hit::Item(i)));
        }
        self.render_scrollbar(canvas, Rect::new(content.x, list_y, content.w, content.bottom() - list_y), start, vis, self.entries.len(), theme);
    }

    fn render_grid(&self, canvas: &mut Canvas, content: Rect, theme: &Theme, mx: i32, my: i32, hits: &mut Vec<(Rect, Hit)>) {
        let inner_w = content.w - 24;
        let cols = (inner_w / CELL_W).max(1);
        let cell_w = inner_w / cols;
        self.grid_cols.set(cols as usize);
        let top = content.y + 10;
        let vis = ((content.bottom() - top) / CELL_H).max(1) as usize;
        self.visible_lines.set(vis);
        let rows = self.entries.len().div_ceil(cols as usize);
        let max = rows.saturating_sub(vis);
        self.max_scroll.set(max);
        let start_row = self.scroll_row.min(max);

        for (i, ent) in self.entries.iter().enumerate().skip(start_row * cols as usize) {
            let row = (i / cols as usize - start_row) as i32;
            if row as usize > vis {
                break;
            }
            let col = (i % cols as usize) as i32;
            let cell = Rect::new(content.x + 12 + col * cell_w, top + row * CELL_H, cell_w, CELL_H - 4);
            let sel = self.selected == Some(i);
            let icon_box = Rect::new(cell.x + (cell.w - ICON - 12) / 2, cell.y + 2, ICON + 12, ICON + 10);
            if sel {
                fill_rounded_rect(canvas, icon_box.x, icon_box.y, icon_box.w, icon_box.h, 8, soft_fill(theme, true));
            } else if cell.contains(mx, my) {
                fill_rounded_rect(canvas, icon_box.x, icon_box.y, icon_box.w, icon_box.h, 8, soft_fill(theme, false));
            }

            let (ix, iy) = (icon_box.x + 6, icon_box.y + 5);
            let e = ext_of(&ent.name);
            if ent.is_dir {
                draw_desktop_icon(canvas, ix, iy, DesktopIconKind::Folder);
            } else if orbyt_gfx::image::is_image_filename(&ent.name) {
                let path = self.entry_full_path(&ent.name);
                if !self.draw_thumb(canvas, &path, ent.size, ix, iy, ICON) {
                    draw_desktop_icon(canvas, ix, iy, DesktopIconKind::File);
                }
            } else if is_orp_ext(&e) {
                draw_orp_default_icon(canvas, ix + 4, iy + 4, ICON - 8);
            } else if is_code_ext(&e) {
                draw_desktop_icon(canvas, ix, iy, DesktopIconKind::Code);
            } else {
                draw_desktop_icon(canvas, ix, iy, DesktopIconKind::File);
            }

            // Name: accent pill when selected (Finder style).
            let max_w = cell.w - 10;
            let mut name = ent.name.clone();
            if measure_text(&name, FontStyle::Ui12).0 > max_w {
                while name.chars().count() > 3 && measure_text(&format!("{}…", name), FontStyle::Ui12).0 > max_w {
                    name.pop();
                }
                name.push('…');
            }
            let nw = measure_text(&name, FontStyle::Ui12).0;
            let ny = icon_box.bottom() + 5;
            let ncx = cell.x + cell.w / 2;
            if sel {
                crate::liquidkit::select(canvas, "explorer.grid", i as u64, orbyt_gfx::Rect::new(ncx - nw / 2 - 6, ny - 2, nw + 12, 19), 5, theme.accent);
            }
            center_text(canvas, ncx, ny, max_w, &name, FontStyle::Ui12, if sel { Color::WHITE } else { theme.text_primary });
            hits.push((cell, Hit::Item(i)));
        }
        self.render_scrollbar(canvas, Rect::new(content.x, top, content.w, content.bottom() - top), start_row, vis, rows, theme);
    }

    fn render_scrollbar(&self, canvas: &mut Canvas, area: Rect, start: usize, vis: usize, total: usize, theme: &Theme) {
        if total <= vis || area.h < 30 {
            return;
        }
        let track_h = area.h - 8;
        let thumb_h = ((track_h as usize * vis) / total).max(24) as i32;
        let max = total - vis;
        let ty = area.y + 4 + ((track_h - thumb_h) as usize * start.min(max) / max.max(1)) as i32;
        fill_rounded_rect(canvas, area.right() - 8, ty, 5, thumb_h, 3, theme.text_muted.with_alpha(120));
    }

    fn draw_thumb(&self, canvas: &mut Canvas, path: &str, size: usize, x: i32, y: i32, box_sz: i32) -> bool {
        let key = format!("{}#{}", path, size);
        let mut thumbs = self.thumbs.borrow_mut();
        if !thumbs.iter().any(|t| t.key == key) {
            let mut t = Thumb { key: key.clone(), rgba: Vec::new(), w: 0, h: 0 };
            if size <= 8 * 1024 * 1024 {
                if let Some(img) = fs::read_file(path).ok().and_then(|b| decode_image(&b).ok()) {
                    let (w, h) = (img.width as i32, img.height as i32);
                    if w > 0 && h > 0 {
                        let fit = box_sz - 4;
                        let (dw, dh) = if w >= h { (fit, (h * fit / w).max(1)) } else { ((w * fit / h).max(1), fit) };
                        t.rgba = if dw < w {
                            resize_rgba_area(&img.rgba, img.width, img.height, dw as u32, dh as u32)
                        } else {
                            resize_rgba_smart(&img.rgba, img.width, img.height, dw as u32, dh as u32)
                        };
                        t.w = dw;
                        t.h = dh;
                    }
                }
            }
            if thumbs.len() >= 64 {
                thumbs.remove(0);
            }
            thumbs.push(t);
        }
        let Some(t) = thumbs.iter().find(|t| t.key == key) else { return false };
        if t.rgba.is_empty() {
            return false;
        }
        let ox = x + (box_sz - t.w) / 2;
        let oy = y + (box_sz - t.h); // sit on the baseline, like photo icons
        draw_soft_shadow(canvas, ox, oy, t.w, t.h, 2, 4, 40);
        canvas.fill_rect(ox - 2, oy - 2, t.w + 4, t.h + 4, Color::WHITE);
        canvas.blit_rgba(ox, oy, t.w, t.h, &t.rgba);
        true
    }

    fn render_empty(&self, canvas: &mut Canvas, content: Rect, theme: &Theme, lang: Language) {
        let cx = content.x + content.w / 2;
        let cy = content.y + content.h / 2;
        if self.in_trash() {
            draw_trash_icon(canvas, cx - 24, cy - 60, false);
            center_text(canvas, cx, cy + 2, content.w - 40, i18n::tr(lang, "La Papelera está vacía", "Trash is empty", "La Paperera és buida"), FontStyle::Ui14Bold, theme.text_secondary);
            center_text(
                canvas,
                cx,
                cy + 24,
                content.w - 40,
                i18n::tr(lang, "Los elementos que borres aparecerán aquí", "Items you delete will appear here", "Els elements que esborris apareixeran aquí"),
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else if !self.query.is_empty() {
            draw_search_icon(canvas, cx, cy - 30, theme.text_muted);
            center_text(canvas, cx, cy - 6, content.w - 40, i18n::tr(lang, "Sin resultados", "No Results", "Sense resultats"), FontStyle::Ui14Bold, theme.text_secondary);
            let sub = format!("{} “{}”", i18n::tr(lang, "Nada en esta carpeta coincide con", "Nothing in this folder matches", "Res en aquesta carpeta coincideix amb"), self.query);
            center_text(canvas, cx, cy + 16, content.w - 40, &sub, FontStyle::Ui12, theme.text_muted);
        } else {
            draw_desktop_icon(canvas, cx - ICON / 2, cy - 66, DesktopIconKind::Folder);
            center_text(canvas, cx, cy - 6, content.w - 40, i18n::tr(lang, "Carpeta vacía", "Empty Folder", "Carpeta buida"), FontStyle::Ui14Bold, theme.text_secondary);
            if !self.btn_enabled(ToolBtn::NewFolder) {
                return;
            }
            center_text(
                canvas,
                cx,
                cy + 16,
                content.w - 40,
                i18n::tr(lang, "Crea una carpeta o un documento con los botones de arriba", "Use the buttons above to add a folder or document", "Crea una carpeta o un document amb els botons de dalt"),
                FontStyle::Ui12,
                theme.text_muted,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pathbar(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        main: Rect,
        theme: &Theme,
        lang: Language,
        mx: i32,
        my: i32,
        hits: &mut Vec<(Rect, Hit)>,
    ) {
        let py = rect.bottom() - PATHBAR_H;
        canvas.fill_rect(main.x, py, main.w, 1, theme.divider);
        let ty = py + 7;

        // Right: status / item count.
        let n = self.entries.len();
        let status = if let Some(msg) = &self.status_msg {
            msg.clone()
        } else if fs::is_system_path(&self.cwd) || is_usb_path(&self.cwd) {
            format!("{} {} · {}", n, i18n::tr(lang, "elementos", "items", "elements"), i18n::tr(lang, "Solo lectura", "Read only", "Només lectura"))
        } else if self.selected.is_some() {
            format!("1 {} {} {}", i18n::tr(lang, "de", "of", "de"), n, i18n::tr(lang, "seleccionado", "selected", "seleccionat"))
        } else {
            format!("{} {}", n, if n == 1 { i18n::tr(lang, "elemento", "item", "element") } else { i18n::tr(lang, "elementos", "items", "elements") })
        };
        let max_status = (main.w / 2).max(80);
        let sw = measure_text(&status, FontStyle::Ui12).0.min(max_status);
        draw_text_clipped(canvas, main.right() - 14 - sw, ty, max_status, &status, FontStyle::Ui12, theme.text_muted);

        // Left: clickable breadcrumb "Orbyt HD › Users › orbyt".
        let mut segs: Vec<(String, String)> = Vec::new();
        if self.in_trash() {
            segs.push((String::from(i18n::tr(lang, "Papelera", "Trash", "Paperera")), String::from(TRASH_DIR)));
        } else if is_usb_path(&self.cwd) {
            segs.push((String::from("USB (FAT32)"), String::from(USB_MOUNT)));
            let mut acc = String::from(USB_MOUNT);
            for part in usb_rel(&self.cwd).split('/').filter(|p| !p.is_empty()) {
                acc.push('/');
                acc.push_str(part);
                segs.push((String::from(part), acc.clone()));
            }
        } else {
            segs.push((String::from("Orbyt HD"), String::from("/")));
            let mut acc = String::new();
            for part in self.cwd.split('/').filter(|p| !p.is_empty()) {
                acc.push('/');
                acc.push_str(part);
                segs.push((String::from(part), acc.clone()));
            }
        }
        let avail = main.right() - 14 - sw - 20 - (main.x + 12);
        let seg_w = |s: &str| measure_text(s, FontStyle::Ui12).0 + 38;
        let mut first = 0;
        while first + 1 < segs.len() && segs[first..].iter().map(|(s, _)| seg_w(s)).sum::<i32>() > avail {
            first += 1;
        }
        let mut x = main.x + 12;
        for (k, (label, path)) in segs.iter().enumerate().skip(first) {
            let w = measure_text(label, FontStyle::Ui12).0;
            let r = Rect::new(x - 4, py + 3, w + 26, PATHBAR_H - 6);
            let last = k == segs.len() - 1;
            if r.contains(mx, my) && !last {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 5, soft_fill(theme, false));
            }
            if k == 0 && !self.in_trash() {
                draw_glyph(canvas, Glyph::Drive, x + 7, ty + 7, theme.text_secondary);
            } else if self.in_trash() {
                draw_trash_icon_18(canvas, x - 2, ty - 2, theme.text_secondary);
            } else {
                draw_finder_icon_18(canvas, x - 2, ty - 2, true, false);
            }
            draw_text(canvas, x + 18, ty, label, FontStyle::Ui12, if last { theme.text_primary } else { theme.text_secondary });
            hits.push((r, Hit::Path(path.clone())));
            x += w + 28;
            if !last {
                // Small "›" separator.
                let (sx, sy) = (x - 3, ty + 7);
                draw_line_aa(canvas, sx - 2, sy - 3, sx + 1, sy, 16, theme.text_muted);
                draw_line_aa(canvas, sx + 1, sy, sx - 2, sy + 3, 16, theme.text_muted);
                x += 10;
            }
            if x > main.right() - sw - 30 {
                break;
            }
        }
    }

    fn render_auth_modal(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let Some(ref modal) = self.auth_modal else { return };
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 150));
        let (m, input_r, cancel_r, ok_r) = Self::auth_modal_rects(rect);
        let border_col = if modal.no_password { Color::rgb(245, 158, 11) } else { theme.accent };

        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 125);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        fill_rounded_rect(canvas, m.x + 1, m.y + 1, m.w - 2, 82, 12, border_col.with_alpha(26));
        canvas.fill_rect(m.x + 1, m.y + 83, m.w - 2, 1, theme.divider);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, border_col.with_alpha(190));

        draw_passkit_icon(canvas, m.x + 16, m.y + 18, 48, modal.no_password);

        let tx = m.x + 76;
        let tw = (m.right() - tx - 14).max(70);
        let badge_txt = if modal.no_password { "PassKit • Bloqueado" } else { "PassKit • Sistema" };
        let bw = measure_text(badge_txt, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, tx, m.y + 15, bw, 18, 5, border_col.with_alpha(45));
        draw_text(canvas, tx + 7, m.y + 17, badge_txt, FontStyle::Ui12, border_col);

        let button = |canvas: &mut Canvas, r: Rect, label: &str, primary: bool| {
            if primary {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, theme.accent);
            } else {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, theme.surface_elevated);
                stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, theme.divider);
            }
            let w = measure_text(label, FontStyle::Ui12).0;
            draw_text(canvas, r.x + (r.w - w) / 2, r.y + 7, label, FontStyle::Ui12, if primary { Color::WHITE } else { theme.text_primary });
        };

        if modal.no_password {
            draw_text_clipped(canvas, tx, m.y + 38, tw, "Carpeta /System bloqueada", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, tx, m.y + 59, tw, "No tienes contraseña configurada", FontStyle::Ui12, theme.text_secondary);
            let info_r = Rect::new(m.x + 16, m.y + 96, m.w - 32, 46);
            fill_rounded_rect(canvas, info_r.x, info_r.y, info_r.w, info_r.h, 8, Color::rgba(245, 158, 11, 22));
            stroke_rounded_rect(canvas, info_r.x, info_r.y, info_r.w, info_r.h, 8, Color::rgba(245, 158, 11, 80));
            draw_text_clipped(canvas, info_r.x + 10, info_r.y + 8, info_r.w - 20, "Configura una contraseña en Ajustes → Seguridad", FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, info_r.x + 10, info_r.y + 25, info_r.w - 20, "para poder acceder al contenido de /System.", FontStyle::Ui12, theme.text_muted);
            button(canvas, cancel_r, "Cerrar", false);
            button(canvas, ok_r, "Abrir Ajustes", true);
        } else {
            draw_text_clipped(canvas, tx, m.y + 38, tw, "Introduce tu contraseña", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, tx, m.y + 59, tw, &format!("Necesaria para abrir {}", modal.target_path), FontStyle::Ui12, theme.text_secondary);
            fill_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 7, theme.accent);
            if modal.input.is_empty() {
                draw_text_clipped(canvas, input_r.x + 10, input_r.y + 8, input_r.w - 20, "Contraseña de usuario...", FontStyle::Ui12, theme.text_muted);
            } else {
                let dots = "•".repeat(modal.input.chars().count());
                draw_text_clipped(canvas, input_r.x + 10, input_r.y + 8, input_r.w - 20, &dots, FontStyle::Ui12, theme.text_primary);
            }
            if let Some(err) = modal.error {
                draw_text_clipped(canvas, m.x + 16, input_r.bottom() + 6, m.w - 32, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }
            button(canvas, cancel_r, "Cancelar", false);
            button(canvas, ok_r, "Desbloquear", true);
        }
    }

    fn info_modal_rects(rect: Rect) -> (Rect, Rect) {
        let mw = (rect.w - 40).clamp(270, 410);
        let mh = 228;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        let close_r = Rect::new(mx + mw - 102, my + mh - 38, 86, 26);
        (Rect::new(mx, my, mw, mh), close_r)
    }

    fn open_info_modal(&mut self) {
        let lang = prefs::language();
        let modal = if let Some(ent) = self.selected_entry() {
            let path = self.entry_full_path(&ent.name);
            let ro = fs::is_system_path(&path) || is_usb_path(&path);
            FileInfoModal {
                name: ent.name.clone(),
                path,
                kind: kind_label(&ent, lang),
                size_bytes: ent.size,
                is_dir: ent.is_dir,
                read_only: ro,
            }
        } else {
            let path = self.cwd.clone();
            let ro = fs::is_system_path(&path) || is_usb_path(&path);
            let name = self.folder_title(lang);
            FileInfoModal {
                name,
                path,
                kind: String::from(i18n::tr(lang, "Carpeta", "Folder", "Carpeta")),
                size_bytes: self.entries.len(),
                is_dir: true,
                read_only: ro,
            }
        };
        self.info_modal = Some(modal);
    }

    fn render_info_modal(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let Some(ref info) = self.info_modal else { return };
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 130));
        let (m, close_r) = Self::info_modal_rects(rect);
        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 120);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_border);

        draw_text_clipped(canvas, m.x + 18, m.y + 14, m.w - 36, &format!("Propiedades: {}", info.name), FontStyle::Ui14Bold, theme.text_primary);
        canvas.fill_rect(m.x + 1, m.y + 42, m.w - 2, 1, theme.divider);

        let size_s = if info.is_dir {
            format!("{} elemento(s)", info.size_bytes)
        } else {
            format!("{} ({} bytes)", fmt_size(info.size_bytes), info.size_bytes)
        };
        let access_s = if info.read_only { "Solo lectura" } else { "Lectura y escritura" };
        let rows = [
            ("Nombre", info.name.as_str()),
            ("Ruta", info.path.as_str()),
            ("Tipo", info.kind.as_str()),
            ("Tamaño", size_s.as_str()),
            ("Acceso", access_s),
        ];
        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = m.y + 54 + i as i32 * 26;
            draw_text(canvas, m.x + 18, ry, k, FontStyle::Ui12, theme.text_secondary);
            draw_text_clipped(canvas, m.x + 98, ry, m.w - 114, v, FontStyle::Ui12, theme.text_primary);
        }

        fill_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 7, theme.accent);
        let cw = measure_text("Cerrar", FontStyle::Ui12).0;
        draw_text(canvas, close_r.x + (close_r.w - cw) / 2, close_r.y + 6, "Cerrar", FontStyle::Ui12, Color::WHITE);
    }

    fn render_rename_modal(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let Some(modal) = self.rename_modal.as_ref() else { return };
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 145));
        let (m, input_r, cancel_r, ok_r) = Self::rename_modal_rects(rect);
        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 120);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_border);
        draw_text(canvas, m.x + 18, m.y + 16, "Renombrar", FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, m.x + 18, m.y + 38, m.w - 36, &modal.old_name, FontStyle::Ui12, theme.text_secondary);
        fill_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 6, theme.surface_elevated);
        stroke_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 6, theme.accent);
        if modal.select_all && !modal.input.is_empty() {
            let sw = measure_text(&modal.input, FontStyle::Ui12).0.min(input_r.w - 12);
            fill_rounded_rect(canvas, input_r.x + 5, input_r.y + 5, sw, 19, 3, theme.accent.with_alpha(80));
        }
        draw_text_clipped(canvas, input_r.x + 7, input_r.y + 7, input_r.w - 14, &modal.input, FontStyle::Ui12, theme.text_primary);
        if let Some(err) = modal.error {
            draw_text_clipped(canvas, m.x + 18, m.y + 94, m.w - 36, err, FontStyle::Ui12, Color::rgb(220, 65, 65));
        } else {
            draw_text(canvas, m.x + 18, m.y + 94, "Intro para guardar · Esc para cancelar", FontStyle::Ui12, theme.text_muted);
        }
        fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.divider);
        draw_text(canvas, cancel_r.x + 15, cancel_r.y + 6, "Cancelar", FontStyle::Ui12, theme.text_primary);
        fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 7, theme.accent);
        draw_text(canvas, ok_r.x + 23, ok_r.y + 6, "Guardar", FontStyle::Ui12, Color::WHITE);
    }

    // ───────────────────────────── input ─────────────────────────────

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if self.rename_modal.is_some() {
            let (m, input_r, cancel_r, ok_r) = Self::rename_modal_rects(rect);
            if !m.contains(mx, my) || cancel_r.contains(mx, my) {
                self.rename_modal = None;
            } else if ok_r.contains(mx, my) {
                self.commit_rename();
            } else if input_r.contains(mx, my) {
                if let Some(modal) = self.rename_modal.as_mut() { modal.select_all = false; }
            }
            return AppAction::None;
        }
        if self.info_modal.is_some() {
            let (m, close_r) = Self::info_modal_rects(rect);
            if !m.contains(mx, my) || close_r.contains(mx, my) {
                self.info_modal = None;
            }
            return AppAction::None;
        }
        if self.auth_modal.is_some() {
            let (m, _input_r, cancel_r, ok_r) = Self::auth_modal_rects(rect);
            let no_pass = self.auth_modal.as_ref().is_some_and(|md| md.no_password);
            if !m.contains(mx, my) || cancel_r.contains(mx, my) {
                self.auth_modal = None;
                return AppAction::None;
            }
            if ok_r.contains(mx, my) {
                if no_pass {
                    self.auth_modal = None;
                    return AppAction::OpenApp(AppId::Settings);
                }
                self.try_unlock_system();
            }
            return AppAction::None;
        }

        self.drag_candidate = None;
        self.dragging_path = None;

        let hit = self.hit_at(rect, mx, my);
        if !matches!(hit, Some(Hit::Search) | Some(Hit::SearchClear)) {
            self.search_focus = false;
        }
        if !matches!(hit, Some(Hit::Tool(ToolBtn::EmptyTrash))) {
            self.confirm_empty = false;
        }
        match hit {
            Some(Hit::Back) => self.go_back(),
            Some(Hit::Forward) => self.go_forward(),
            Some(Hit::View(v)) => {
                if self.view != v {
                    self.view = v;
                    self.scroll_row = 0;
                    if let Some(i) = self.selected {
                        self.ensure_visible(i);
                    }
                }
            }
            Some(Hit::Tool(b)) => {
                if self.btn_enabled(b) {
                    self.run_tool(b);
                }
            }
            Some(Hit::Search) => self.search_focus = true,
            Some(Hit::SearchClear) => {
                self.query.clear();
                self.search_focus = true;
                self.refresh();
            }
            Some(Hit::Place(p)) => self.navigate_to(p, true),
            Some(Hit::Path(p)) => self.navigate_to(&p, true),
            Some(Hit::Sort(k)) => {
                if self.sort == k {
                    self.sort_asc = !self.sort_asc;
                } else {
                    self.sort = k;
                    self.sort_asc = true;
                }
                self.refresh();
            }
            Some(Hit::Item(idx)) if idx < self.entries.len() => {
                let now = timer::uptime_ms();
                let is_double = self.last_click_idx == Some(idx) && now.saturating_sub(self.last_click_ms) < 550;
                self.selected = Some(idx);
                let full = self.entry_full_path(&self.entries[idx].name);
                if !fs::is_system_path(&full) && !is_usb_path(&full) && !self.in_trash() {
                    self.drag_candidate = Some((full, mx, my));
                }
                self.last_click_idx = Some(idx);
                self.last_click_ms = now;
                self.status_msg = None;
                if is_double && !self.in_trash() {
                    self.last_click_idx = None;
                    self.drag_candidate = None;
                    return self.activate_selected();
                }
            }
            _ => {
                // Click on empty space in the file area clears the selection.
                let ly = my - rect.y;
                if mx >= rect.x + self.sidebar_w(rect) && ly >= TOOLBAR_H && ly < rect.h - PATHBAR_H {
                    self.selected = None;
                }
            }
        }
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, mx: i32, my: i32) -> bool {
        if self.dragging_path.is_some() {
            return true;
        }
        if let Some((path, sx, sy)) = self.drag_candidate.as_ref() {
            let dx = mx - *sx;
            let dy = my - *sy;
            if dx * dx + dy * dy > 64 {
                self.dragging_path = Some(path.clone());
                return true;
            }
        }
        false
    }

    pub fn drop_drag_on_trash(&mut self) -> bool {
        let Some(path) = self.dragging_path.take() else { return false };
        self.drag_candidate = None;
        if fs::is_system_path(&path) || is_usb_path(&path) {
            self.status_msg = Some(String::from("No se puede eliminar este elemento"));
            return true;
        }
        match fs::move_to_trash(&path) {
            Ok(_) => {
                self.status_msg = Some(format!("Movido a la Papelera: {}", path.rsplit('/').next().unwrap_or("archivo")));
                self.selected = None;
                self.refresh();
            }
            Err(e) => self.status_msg = Some(String::from(e)),
        }
        true
    }

    pub fn on_mouse_up(&mut self) {
        self.drag_candidate = None;
        self.dragging_path = None;
    }

    fn move_selection(&mut self, delta: isize) {
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            None => 0,
            Some(s) => (s as isize + delta).clamp(0, (n as isize - 1).max(0)) as usize,
        };
        self.selected = Some(next);
        self.ensure_visible(next);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if self.rename_modal.is_some() {
            match key.code {
                KeyCode::Escape => self.rename_modal = None,
                KeyCode::Enter => self.commit_rename(),
                KeyCode::Char('a') | KeyCode::Char('A') if key.ctrl => {
                    if let Some(modal) = self.rename_modal.as_mut() { modal.select_all = true; }
                }
                KeyCode::Backspace => {
                    if let Some(modal) = self.rename_modal.as_mut() {
                        if modal.select_all { modal.input.clear(); modal.select_all = false; }
                        else { modal.input.pop(); }
                        modal.error = None;
                    }
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                    if let Some(modal) = self.rename_modal.as_mut() {
                        if modal.input.chars().count() < 120 {
                            if modal.select_all { modal.input.clear(); modal.select_all = false; }
                            modal.input.push(c);
                            modal.error = None;
                        }
                    }
                }
                _ => {}
            }
            return AppAction::None;
        }
        if self.info_modal.is_some() {
            if matches!(key.code, KeyCode::Escape | KeyCode::Enter)
                || (key.ctrl && matches!(key.code, KeyCode::Char('i') | KeyCode::Char('I')))
            {
                self.info_modal = None;
            }
            return AppAction::None;
        }
        if let Some(ref mut modal) = self.auth_modal {
            match key.code {
                KeyCode::Escape => {
                    self.auth_modal = None;
                }
                KeyCode::Backspace if !modal.no_password => {
                    modal.input.pop();
                    modal.error = None;
                }
                KeyCode::Enter => {
                    if modal.no_password {
                        self.auth_modal = None;
                        return AppAction::OpenApp(AppId::Settings);
                    }
                    self.try_unlock_system();
                }
                KeyCode::Char(c) if !modal.no_password && !key.ctrl && !key.alt && !c.is_control() && modal.input.len() < 40 => {
                    modal.input.push(c);
                    modal.error = None;
                }
                _ => {}
            }
            return AppAction::None;
        }

        if self.search_focus {
            match key.code {
                KeyCode::Escape => {
                    self.query.clear();
                    self.search_focus = false;
                    self.refresh();
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.scroll_row = 0;
                    self.refresh();
                }
                KeyCode::Enter | KeyCode::Down => {
                    self.search_focus = false;
                    if !self.entries.is_empty() {
                        self.selected = Some(0);
                        self.scroll_row = 0;
                    }
                }
                KeyCode::Tab => self.search_focus = false,
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.query.chars().count() < 60 => {
                    self.query.push(c);
                    self.scroll_row = 0;
                    self.selected = None;
                    self.refresh();
                }
                _ => {}
            }
            return AppAction::None;
        }

        let cols = if self.view == View::Grid { self.grid_cols.get().max(1) as isize } else { 1 };
        match key.code {
            KeyCode::Up => self.move_selection(-cols),
            KeyCode::Down => self.move_selection(cols),
            KeyCode::Left if self.view == View::Grid => self.move_selection(-1),
            KeyCode::Right if self.view == View::Grid => self.move_selection(1),
            KeyCode::Left if key.alt => self.go_back(),
            KeyCode::Right if key.alt => self.go_forward(),
            KeyCode::Enter => {
                if !self.in_trash() {
                    return self.activate_selected();
                }
            }
            KeyCode::Escape => {
                self.selected = None;
                self.confirm_empty = false;
            }
            KeyCode::Delete => {
                if fs::is_system_path(&self.cwd) {
                    self.status_msg = Some(String::from("Solo lectura: /System no se puede modificar"));
                } else if is_usb_path(&self.cwd) {
                    self.status_msg = Some(String::from("Solo lectura: USB FAT32"));
                } else if self.in_trash() {
                    self.run_tool(ToolBtn::DeleteForever);
                } else {
                    self.trash_selected();
                }
            }
            KeyCode::Backspace => self.go_up(),
            KeyCode::Char('c') | KeyCode::Char('C') if key.ctrl => self.copy_selected(false),
            KeyCode::Char('x') | KeyCode::Char('X') if key.ctrl => self.copy_selected(true),
            KeyCode::Char('v') | KeyCode::Char('V') if key.ctrl => self.paste_from_clipboard(),
            KeyCode::Char('f') | KeyCode::Char('F') if key.ctrl => self.search_focus = true,
            KeyCode::Char('h') | KeyCode::Char('H') if key.ctrl => {
                self.show_hidden = !self.show_hidden;
                self.status_msg = Some(String::from(if self.show_hidden {
                    "Archivos ocultos visibles"
                } else {
                    "Archivos ocultos ocultados"
                }));
                self.refresh();
            }
            KeyCode::Char('i') | KeyCode::Char('I') if key.ctrl => self.open_info_modal(),
            KeyCode::F2 => self.open_rename_modal(),
            KeyCode::Char('n') | KeyCode::Char('N') if key.ctrl && key.shift => {
                if self.btn_enabled(ToolBtn::NewFolder) {
                    self.run_tool(ToolBtn::NewFolder);
                }
            }
            KeyCode::Char('1') if key.ctrl => self.view = View::Grid,
            KeyCode::Char('2') if key.ctrl => self.view = View::List,
            // Type-to-select: jump to the first item starting with that letter.
            KeyCode::Char(c) if !key.ctrl && !key.alt && c.is_alphanumeric() => {
                let lc = c.to_lowercase().next().unwrap_or(c);
                let n = self.entries.len();
                let from = self.selected.map(|s| s + 1).unwrap_or(0);
                if let Some(i) = (0..n)
                    .map(|k| (from + k) % n.max(1))
                    .find(|&i| self.entries[i].name.to_lowercase().starts_with(lc))
                {
                    self.selected = Some(i);
                    self.ensure_visible(i);
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

/// The app that opens a file of OrbytFS, by its name.
pub fn action_for_file(open_path: String) -> AppAction {
    let lower = open_path.to_ascii_lowercase();
    if crate::keysign::is_ks_source(&lower) {
        AppAction::OpenKsFile(open_path)
    } else if lower.ends_with(".orp") || lower.ends_with(".orbytpackage") {
        AppAction::OpenOrpFile(open_path)
    } else if orbyt_gfx::image::is_image_filename(&lower) || lower.ends_with(".avi") {
        AppAction::OpenImageFile(open_path)
    } else if crate::apps::pdfer::is_pdf_filename(&lower) {
        AppAction::OpenPdfFile(open_path)
    } else if crate::zipkit::is_zip_filename(&lower) {
        AppAction::OpenZipFile(open_path)
    } else if crate::apps::audiox::is_audio_filename(&lower) {
        AppAction::OpenAudioFile(open_path)
    } else if wsoli::is_windows_filename(&lower) {
        AppAction::OpenExeFile(open_path)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        AppAction::OpenUrl(format!("file://{}", open_path))
    } else {
        AppAction::OpenNoteFile(open_path)
    }
}

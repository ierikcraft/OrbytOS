//! Dolphin Store — tienda oficial y comunitaria de aplicaciones de OrbytOS.
//!
//! Incluye todas las aplicaciones nativas de Dolphin/OrbytOS con sus iconos,
//! además de las aplicaciones publicadas por desarrolladores en PocketBase (`store_apps`)
//! y sus reseñas (`store_reviews`). Las apps subidas por la comunidad llevan la marca
//! `store_only=true`, por lo que solo pueden instalarse desde Dolphin Store.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_app_icon_24, draw_app_icon_64, draw_camera_icon, draw_orp_default_icon, AppIconKind};
use orbyt_gfx::image::{decode_image, resize_rgba_smart};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{net, persist, thread, timer};

use crate::account;
use crate::apps::{craft, dolphin, oreo, AppAction, AppContext, AppId};
use crate::json::Json;
use crate::notifications::{self, NotifKind};
use crate::orp;
use crate::pocketbase::{self, json_escape, json_obj_raw, pb_filter_escape, COL_APPS, COL_REVIEWS};
use crate::prefs;
use crate::theme::{Theme, ThemeMode};
use crate::uninstall;

const SIDEBAR_W: i32 = 196;
const TOPBAR_H: i32 = 52;
const AUTO_UPDATE_INTERVAL_MS: u64 = 300_000;

static LAST_AUTO_UPDATE_MS: AtomicU64 = AtomicU64::new(0);
static AUTO_UPDATE_RUNNING: AtomicBool = AtomicBool::new(false);

pub const CATEGORIES: [&str; 9] = [
    "Todas",
    "Productividad",
    "Desarrollo",
    "Utilidades",
    "Internet",
    "Multimedia",
    "Sistema",
    "Juegos",
    "Social",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreSection {
    Discover,
    Categories,
    Installed,
    Updates,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuiltinKind {
    Mandatory(AppId),
    Uninstallable(&'static str, AppId),
    OfficialOrp(&'static str, AppId),
}

#[derive(Clone)]
struct StoreAppEntry {
    id: String,
    name: String,
    subtitle: String,
    description: String,
    changelog: String,
    version: String,
    category: String,
    author: String,
    size_bytes: usize,
    downloads: u64,
    appcheck_score: u8,
    featured: bool,
    builtin: Option<BuiltinKind>,
    pb_record_id: Option<String>,
    orp_b64: String,
    icon_48: Option<Vec<u8>>,
    icon_64: Option<Vec<u8>>,
}

#[derive(Clone)]
struct StoreReview {
    app_id: String,
    author_name: String,
    rating: u8,
    comment: String,
    created_label: String,
}

/// What the threads that ask the server bring; the window takes it at its next turn.
struct Fetched {
    apps: Result<Vec<Json>, String>,
    reviews: Option<Vec<StoreReview>>,
    notify_user: bool,
}
static FETCHED: SpinLock<Option<Fetched>> = SpinLock::new(None);
static REVIEWS: SpinLock<Option<(String, Vec<StoreReview>)>> = SpinLock::new(None);

#[derive(Clone, Copy)]
enum ClickTarget {
    Sidebar(StoreSection),
    SearchBox,
    RefreshBtn,
    CatChip(usize),
    SelectApp(usize),
    ActionApp(usize),
    BackDetail,
    DetailAction,
    DetailUninstall,
    StarPick(u8),
    ReviewInput,
    SubmitReview,
    ToggleAutoUpdate,
    UpdateAll,
    OpenSettingsAccount,
}

pub struct DolphinStoreApp {
    section: StoreSection,
    selected_cat: usize,
    search_query: String,
    focus_field: u8, // 0=none, 1=search, 2=review
    detail_app_id: Option<String>,
    review_rating: u8,
    review_text: String,
    catalog: Vec<StoreAppEntry>,
    reviews: Vec<StoreReview>,
    scroll: i32,
    status_msg: String,
    status_ok: bool,
    initial_sync_done: bool,
    last_rect: Cell<Rect>,
    hitboxes: Cell<Vec<(Rect, ClickTarget)>>,
}

impl DolphinStoreApp {
    pub fn new() -> Self {
        let mut app = Self {
            section: StoreSection::Discover,
            selected_cat: 0,
            search_query: String::new(),
            focus_field: 0,
            detail_app_id: None,
            review_rating: 5,
            review_text: String::new(),
            catalog: builtin_dolphin_apps(),
            reviews: Vec::new(),
            scroll: 0,
            status_msg: String::from("Catálogo listo · Todas las apps de Dolphin incluidas"),
            status_ok: true,
            initial_sync_done: false,
            last_rect: Cell::new(Rect::new(0, 0, 860, 560)),
            hitboxes: Cell::new(Vec::new()),
        };
        app.sort_catalog();
        app
    }

    pub fn tick(&mut self) -> bool {
        let (got, reviews) = (FETCHED.lock().take(), REVIEWS.lock().take());
        let news = got.is_some() || reviews.is_some();
        if let Some(f) = got {
            self.synced(f);
        }
        if let Some((id, mut list)) = reviews {
            self.reviews.retain(|r| r.app_id != id);
            self.reviews.append(&mut list);
        }
        self.look_for_catalog() || news
    }

    fn look_for_catalog(&mut self) -> bool {
        if !self.initial_sync_done && prefs::is_network_allowed() && net::is_ready() {
            self.initial_sync_done = true;
            pocketbase::reset_backoff();
            self.sync_remote(false);
            return true;
        }
        false
    }

    fn sort_catalog(&mut self) {
        self.catalog.sort_by(|a, b| {
            let a_comm = a.builtin.is_none();
            let b_comm = b.builtin.is_none();
            b_comm
                .cmp(&a_comm)
                .then_with(|| b.featured.cmp(&a.featured))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }

    /// Asks for the catalogue on a thread of its own: the window goes on meanwhile.
    fn sync_remote(&mut self, notify_user: bool) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        self.status_ok = true;
        self.status_msg = String::from("Actualizando el catálogo…");
        let started = thread::spawn("store-sync", move || {
            let apps = pocketbase::list_records(COL_APPS, None, Some("-updated"), 100);
            // Also preload recent reviews for star averages.
            let reviews = match &apps {
                Ok(_) => pocketbase::list_records(COL_REVIEWS, None, Some("-created"), 200)
                    .ok()
                    .map(|v| v.iter().filter_map(parse_review).collect()),
                Err(_) => None,
            };
            *FETCHED.lock() = Some(Fetched { apps, reviews, notify_user });
            BUSY.store(false, Ordering::Release);
        });
        if started.is_err() {
            BUSY.store(false, Ordering::Release);
        }
    }

    fn synced(&mut self, f: Fetched) {
        let Fetched { apps, reviews, notify_user } = f;
        let mut entries = builtin_dolphin_apps();
        match apps {
            Ok(items) => {
                let mut remote_count = 0usize;
                for item in &items {
                    if let Some(app) = parse_remote_app(item) {
                        if let Some(pos) = entries.iter().position(|e| e.id == app.id) {
                            entries[pos] = app;
                        } else {
                            entries.push(app);
                        }
                        remote_count += 1;
                    }
                }
                self.catalog = entries;
                self.sort_catalog();
                if let Some(r) = reviews {
                    self.reviews = r;
                }
                self.status_ok = true;
                self.status_msg = format!(
                    "Catálogo actualizado: {} apps comunitarias + {} de Dolphin",
                    remote_count,
                    self.catalog.len().saturating_sub(remote_count)
                );
                if notify_user {
                    notifications::push(
                        "dolphin_store",
                        "Dolphin Store",
                        "Catálogo actualizado",
                        &self.status_msg,
                        NotifKind::Success,
                    );
                }
            }
            Err(e) => {
                self.catalog = entries;
                self.sort_catalog();
                self.status_ok = false;
                self.status_msg = format!("Modo offline ({})", e);
            }
        }
    }

    fn load_reviews_for(&mut self, app_id: &str) {
        let id = String::from(app_id);
        let _ = thread::spawn("store-notas", move || {
            let filter = format!("app_id='{}'", pb_filter_escape(&id));
            if let Ok(items) = pocketbase::list_records(COL_REVIEWS, Some(&filter), Some("-created"), 50) {
                *REVIEWS.lock() = Some((id, items.iter().filter_map(parse_review).collect()));
            }
        });
    }

    fn is_entry_installed(e: &StoreAppEntry) -> bool {
        match e.builtin {
            Some(BuiltinKind::Mandatory(_)) => true,
            Some(BuiltinKind::Uninstallable(key, _)) => !uninstall::is_uninstalled_id(key),
            Some(BuiltinKind::OfficialOrp("dolphin", _)) => dolphin::is_installed(),
            Some(BuiltinKind::OfficialOrp("craft", _)) => craft::is_installed(),
            Some(BuiltinKind::OfficialOrp("oreo", _)) => oreo::is_installed(),
            Some(BuiltinKind::OfficialOrp(id, _)) => orp::find_by_id(id).is_some(),
            None => orp::find_by_id(&e.id).is_some(),
        }
    }

    fn has_update(e: &StoreAppEntry) -> bool {
        if e.builtin.is_some() {
            return false;
        }
        if let Some(inst) = orp::find_by_id(&e.id) {
            version_gt(&e.version, &inst.version)
        } else {
            false
        }
    }

    fn open_entry_action(e: &StoreAppEntry) -> AppAction {
        match e.builtin {
            Some(BuiltinKind::OfficialOrp("camera", _)) => {
                if let Some(inst) = orp::find_by_id("camera") {
                    AppAction::OpenApp(AppId::Orp(inst.slot))
                } else {
                    AppAction::None
                }
            }
            Some(BuiltinKind::Mandatory(id))
            | Some(BuiltinKind::Uninstallable(_, id))
            | Some(BuiltinKind::OfficialOrp(_, id)) => AppAction::OpenApp(id),
            None => {
                if let Some(inst) = orp::find_by_id(&e.id) {
                    AppAction::OpenApp(AppId::Orp(inst.slot))
                } else {
                    AppAction::None
                }
            }
        }
    }

    fn install_or_open_idx(&mut self, idx: usize) -> AppAction {
        let Some(entry) = self.catalog.get(idx).cloned() else {
            return AppAction::None;
        };
        let installed = Self::is_entry_installed(&entry);
        let updatable = Self::has_update(&entry);
        if installed && !updatable {
            return Self::open_entry_action(&entry);
        }
        self.install_entry(&entry);
        AppAction::None
    }

    fn install_entry(&mut self, entry: &StoreAppEntry) {
        match entry.builtin {
            Some(BuiltinKind::Mandatory(_)) => {
                self.status_ok = true;
                self.status_msg = format!("{} ya está instalada en el sistema.", entry.name);
            }
            Some(BuiltinKind::Uninstallable(key, _)) => match uninstall::reinstall(key) {
                Ok(_) => {
                    self.status_ok = true;
                    self.status_msg = format!("{} instalada correctamente.", entry.name);
                    notifications::push_with_action(
                        "dolphin_store",
                        "Dolphin Store",
                        "App instalada",
                        &format!("{} lista en el Launchpad", entry.name),
                        NotifKind::Success,
                        entry.builtin.map(|b| match b {
                            BuiltinKind::Uninstallable(_, id) => id,
                            _ => AppId::DolphinStore,
                        }),
                        None,
                    );
                }
                Err(e) => {
                    self.status_ok = false;
                    self.status_msg = format!("Error instalando {}: {}", entry.name, e);
                }
            },
            Some(BuiltinKind::OfficialOrp(id, app_id)) => {
                if let Some((_, bytes)) = orp::build_official_orp(id) {
                    match orp::install_orp_bytes(&bytes) {
                        Ok(_) => {
                            persist::mark_dirty();
                            self.status_ok = true;
                            self.status_msg = format!("{} instalada correctamente.", entry.name);
                            notifications::push_with_action(
                                "dolphin_store",
                                "Dolphin Store",
                                "App instalada",
                                &format!("{} ya está disponible", entry.name),
                                NotifKind::Success,
                                if id == "camera" {
                                    orp::find_by_id("camera").map(|a| AppId::Orp(a.slot))
                                } else {
                                    Some(app_id)
                                },
                                None,
                            );
                        }
                        Err(e) => {
                            self.status_ok = false;
                            self.status_msg = format!("Error instalando {}: {}", entry.name, e);
                        }
                    }
                }
            }
            None => {
                let raw = pocketbase::base64_decode(&entry.orp_b64);
                if raw.is_empty() {
                    self.status_ok = false;
                    self.status_msg = String::from("Paquete .orp vacío o corrupto en PocketBase.");
                    return;
                }
                match orp::install_orp_bytes_from_store(&raw) {
                    Ok((_, pkg, _)) => {
                        persist::mark_dirty();
                        if let Some(ref rid) = entry.pb_record_id {
                            let body = json_obj_raw(&[("downloads", format!("{}", entry.downloads + 1))]);
                            let _ = pocketbase::update_record(COL_APPS, rid, &body);
                        }
                        if let Some(item) = self.catalog.iter_mut().find(|a| a.id == entry.id) {
                            item.downloads += 1;
                        }
                        let slot_app = orp::find_by_id(&pkg.id).map(|a| AppId::Orp(a.slot));
                        self.status_ok = true;
                        self.status_msg = format!(
                            "{} v{} instalada desde Dolphin Store.",
                            pkg.name, pkg.version
                        );
                        notifications::push_with_action(
                            "dolphin_store",
                            "Dolphin Store",
                            "Instalación completada",
                            &format!("{} v{} lista para abrir", pkg.name, pkg.version),
                            NotifKind::Success,
                            slot_app,
                            None,
                        );
                    }
                    Err(e) => {
                        self.status_ok = false;
                        self.status_msg = format!("Error al instalar {}: {}", entry.name, e);
                    }
                }
            }
        }
    }

    fn uninstall_detail_app(&mut self) {
        let Some(ref id) = self.detail_app_id.clone() else {
            return;
        };
        let Some(entry) = self.catalog.iter().find(|a| &a.id == id).cloned() else {
            return;
        };
        let target = match entry.builtin {
            Some(BuiltinKind::Mandatory(_)) => {
                self.status_ok = false;
                self.status_msg = String::from("Esta app es obligatoria del sistema.");
                return;
            }
            Some(BuiltinKind::Uninstallable(_, app)) => app,
            Some(BuiltinKind::OfficialOrp(_, app)) => app,
            None => match orp::find_by_id(&entry.id) {
                Some(inst) => AppId::Orp(inst.slot),
                None => return,
            },
        };
        match uninstall::uninstall(target) {
            Ok(name) => {
                self.status_ok = true;
                self.status_msg = format!("{} desinstalada.", name);
            }
            Err(e) => {
                self.status_ok = false;
                self.status_msg = e;
            }
        }
    }

    fn submit_review(&mut self) {
        let Some(ref app_id) = self.detail_app_id.clone() else {
            return;
        };
        if !account::signed_in() {
            self.status_ok = false;
            self.status_msg = String::from("Inicia sesión en OrbytAccount (Ajustes) para escribir reseñas.");
            return;
        }
        let comment = self.review_text.trim();
        if comment.is_empty() {
            self.status_ok = false;
            self.status_msg = String::from("Escribe un comentario antes de publicar la reseña.");
            return;
        }
        let prof = account::profile().unwrap_or_default();
        let author_name = if prof.name.trim().is_empty() {
            prof.first_name()
        } else {
            prof.name.clone()
        };
        let body = json_obj_raw(&[
            ("app_id", json_escape(app_id)),
            ("author_account_id", json_escape(&prof.id)),
            ("author_name", json_escape(&author_name)),
            ("author_email", json_escape(&prof.email)),
            ("rating", format!("{}", self.review_rating.clamp(1, 5))),
            ("comment", json_escape(comment)),
            ("created_label", json_escape(&pocketbase::now_label())),
        ]);
        match pocketbase::create_record(COL_REVIEWS, &body) {
            Ok(rec) => {
                if let Some(rev) = parse_review(&rec) {
                    self.reviews.insert(0, rev);
                }
                self.review_text.clear();
                self.focus_field = 0;
                self.status_ok = true;
                self.status_msg = String::from("Reseña publicada en Dolphin Store.");
            }
            Err(e) => {
                self.status_ok = false;
                self.status_msg = format!("No se pudo publicar la reseña: {}", e);
            }
        }
    }

    fn filtered_indices(&self) -> Vec<usize> {
        let q = self.search_query.trim().to_ascii_lowercase();
        let cat_filter = CATEGORIES.get(self.selected_cat).copied().unwrap_or("Todas");
        let mut out = Vec::new();
        for (i, e) in self.catalog.iter().enumerate() {
            if !q.is_empty() {
                let matches_q = e.name.to_ascii_lowercase().contains(&q)
                    || e.author.to_ascii_lowercase().contains(&q)
                    || e.category.to_ascii_lowercase().contains(&q)
                    || e.description.to_ascii_lowercase().contains(&q);
                if !matches_q {
                    continue;
                }
            }
            match self.section {
                StoreSection::Categories if cat_filter != "Todas" => {
                    if !e.category.eq_ignore_ascii_case(cat_filter) {
                        continue;
                    }
                }
                StoreSection::Installed => {
                    if !Self::is_entry_installed(e) {
                        continue;
                    }
                }
                StoreSection::Updates => {
                    if !Self::has_update(e) {
                        continue;
                    }
                }
                _ => {}
            }
            out.push(i);
        }
        out
    }

    fn rating_for(&self, app_id: &str) -> (f32, usize) {
        let mut sum = 0u32;
        let mut cnt = 0usize;
        for r in &self.reviews {
            if r.app_id == app_id {
                sum += r.rating as u32;
                cnt += 1;
            }
        }
        if cnt == 0 {
            (0.0, 0)
        } else {
            (sum as f32 / cnt as f32, cnt)
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.last_rect.set(rect);
        let mut hits: Vec<(Rect, ClickTarget)> = Vec::new();
        let dark = theme.mode == ThemeMode::Dark;

        // Main surface
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Sidebar
        let sb = Rect::new(rect.x, rect.y, SIDEBAR_W.min(rect.w / 3), rect.h);
        canvas.fill_rect(sb.x, sb.y, sb.w, sb.h, theme.sidebar_bg);
        canvas.fill_rect(sb.right(), sb.y, 1, sb.h, theme.divider);

        // Search input in sidebar
        let search_r = Rect::new(sb.x + 12, sb.y + 14, sb.w - 24, 30);
        let input_bg = if dark { Color::rgb(42, 46, 56) } else { Color::rgb(236, 238, 243) };
        fill_rounded_rect(canvas, search_r.x, search_r.y, search_r.w, search_r.h, 8, input_bg);
        if self.focus_field == 1 {
            stroke_rounded_rect(canvas, search_r.x, search_r.y, search_r.w, search_r.h, 8, theme.accent);
        }
        if self.search_query.is_empty() {
            draw_text_clipped(
                canvas,
                search_r.x + 10,
                search_r.y + 8,
                search_r.w - 20,
                "Buscar apps...",
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            let show = tail_fit(&self.search_query, FontStyle::Ui12, search_r.w - 22);
            draw_text_clipped(canvas, search_r.x + 10, search_r.y + 8, search_r.w - 20, show, FontStyle::Ui12, theme.text_primary);
            if self.focus_field == 1 && ctx.cursor_blink_on {
                let cw = measure_text(show, FontStyle::Ui12).0;
                canvas.fill_rect(search_r.x + 10 + cw + 1, search_r.y + 7, 1, 16, theme.accent);
            }
        }
        hits.push((search_r, ClickTarget::SearchBox));

        // Sidebar nav items
        let update_cnt = self.catalog.iter().filter(|e| Self::has_update(e)).count();
        let nav_items: [(StoreSection, &str); 5] = [
            (StoreSection::Discover, "Descubrir"),
            (StoreSection::Categories, "Categorías"),
            (StoreSection::Installed, "Instaladas"),
            (StoreSection::Updates, "Actualizaciones"),
            (StoreSection::Settings, "Preferencias"),
        ];
        let mut ny = search_r.bottom() + 14;
        for (sec, label) in nav_items {
            let item_r = Rect::new(sb.x + 10, ny, sb.w - 20, 32);
            let active = self.detail_app_id.is_none() && self.section == sec;
            if active {
                crate::liquidkit::select(canvas, "store.sidebar", crate::liquidkit::id_of(label), orbyt_gfx::Rect::new(item_r.x, item_r.y, item_r.w, item_r.h), 8, theme.accent);
            }
            let fg = if active { Color::WHITE } else { theme.text_primary };
            draw_text_clipped(canvas, item_r.x + 12, item_r.y + 9, item_r.w - 40, label, FontStyle::Ui14, fg);
            if sec == StoreSection::Updates && update_cnt > 0 {
                let badge = format!("{}", update_cnt);
                let bw = (measure_text(&badge, FontStyle::Ui12).0 + 10).max(20);
                let br = Rect::new(item_r.right() - bw - 8, item_r.y + 7, bw, 18);
                fill_rounded_rect(
                    canvas,
                    br.x,
                    br.y,
                    br.w,
                    br.h,
                    9,
                    if active { Color::rgba(255, 255, 255, 65) } else { Color::rgb(239, 68, 68) },
                );
                draw_text(canvas, br.x + 5, br.y + 2, &badge, FontStyle::Ui12, Color::WHITE);
            }
            hits.push((item_r, ClickTarget::Sidebar(sec)));
            ny += 36;
        }

        // Sidebar bottom status pill
        let foot_sb = Rect::new(sb.x + 10, sb.bottom() - 62, sb.w - 20, 50);
        fill_rounded_rect(
            canvas,
            foot_sb.x,
            foot_sb.y,
            foot_sb.w,
            foot_sb.h,
            10,
            if dark { Color::rgba(255, 255, 255, 14) } else { Color::rgba(0, 0, 0, 12) },
        );
        let acc_line = if let Some(p) = account::profile() {
            if account::signed_in() {
                format!("OrbytAccount: {}", p.first_name())
            } else {
                String::from("OrbytAccount: caducada")
            }
        } else {
            String::from("Sin OrbytAccount")
        };
        draw_text_clipped(canvas, foot_sb.x + 10, foot_sb.y + 8, foot_sb.w - 20, &acc_line, FontStyle::Ui12, theme.text_primary);
        let auto_lbl = if prefs::store_auto_update() {
            "Auto-update: Activado"
        } else {
            "Auto-update: Manual"
        };
        draw_text_clipped(canvas, foot_sb.x + 10, foot_sb.y + 26, foot_sb.w - 20, auto_lbl, FontStyle::Ui12, theme.text_muted);

        // Main area
        let main = Rect::new(sb.right() + 1, rect.y, (rect.w - sb.w - 1).max(200), rect.h);
        // Header bar
        canvas.fill_rect(main.x, main.y, main.w, TOPBAR_H, theme.surface_elevated);
        canvas.fill_rect(main.x, main.y + TOPBAR_H, main.w, 1, theme.divider);

        let title = if let Some(ref id) = self.detail_app_id {
            self.catalog
                .iter()
                .find(|a| &a.id == id)
                .map(|a| a.name.as_str())
                .unwrap_or("Detalle")
        } else {
            match self.section {
                StoreSection::Discover => "Dolphin Store",
                StoreSection::Categories => "Categorías",
                StoreSection::Installed => "Apps instaladas",
                StoreSection::Updates => "Actualizaciones",
                StoreSection::Settings => "Cuenta y preferencias",
            }
        };
        if self.detail_app_id.is_some() {
            let back_r = Rect::new(main.x + 16, main.y + 12, 82, 28);
            fill_rounded_rect(canvas, back_r.x, back_r.y, back_r.w, back_r.h, 8, input_bg);
            draw_text(canvas, back_r.x + 12, back_r.y + 7, "< Volver", FontStyle::Ui12, theme.text_primary);
            hits.push((back_r, ClickTarget::BackDetail));
            draw_text_clipped(canvas, back_r.right() + 14, main.y + 16, main.w - 230, title, FontStyle::Ui14Bold, theme.text_primary);
        } else {
            draw_app_icon_24(canvas, main.x + 16, main.y + 14, AppIconKind::DolphinStore);
            draw_text_clipped(canvas, main.x + 48, main.y + 16, main.w - 180, title, FontStyle::Ui14Bold, theme.text_primary);
        }
        let ref_r = Rect::new(main.right() - 116, main.y + 12, 100, 28);
        fill_rounded_rect(canvas, ref_r.x, ref_r.y, ref_r.w, ref_r.h, 8, input_bg);
        stroke_rounded_rect(canvas, ref_r.x, ref_r.y, ref_r.w, ref_r.h, 8, theme.divider);
        draw_text(canvas, ref_r.x + 14, ref_r.y + 7, "Actualizar", FontStyle::Ui12, theme.text_primary);
        hits.push((ref_r, ClickTarget::RefreshBtn));

        // Status strip at bottom
        let status_h = 28;
        let status_r = Rect::new(main.x, main.bottom() - status_h, main.w, status_h);
        canvas.fill_rect(status_r.x, status_r.y, status_r.w, 1, theme.divider);
        canvas.fill_rect(status_r.x, status_r.y + 1, status_r.w, status_h - 1, theme.surface_elevated);
        let st_col = if self.status_ok { theme.text_secondary } else { Color::rgb(248, 113, 113) };
        draw_text_clipped(canvas, status_r.x + 14, status_r.y + 7, status_r.w - 28, &self.status_msg, FontStyle::Ui12, st_col);

        // Content viewport
        let body = Rect::new(main.x, main.y + TOPBAR_H + 1, main.w, (main.h - TOPBAR_H - 1 - status_h).max(80));
        canvas.push_clip(body);

        if let Some(ref detail_id) = self.detail_app_id {
            self.render_detail(canvas, body, detail_id, theme, ctx, &mut hits);
        } else {
            match self.section {
                StoreSection::Discover => self.render_discover(canvas, body, theme, &mut hits),
                StoreSection::Categories => self.render_categories(canvas, body, theme, &mut hits),
                StoreSection::Installed => self.render_list_section(canvas, body, theme, &mut hits, false),
                StoreSection::Updates => self.render_updates(canvas, body, theme, &mut hits),
                StoreSection::Settings => self.render_settings(canvas, body, theme, &mut hits),
            }
        }

        canvas.pop_clip();
        self.hitboxes.set(hits);
    }

    fn render_discover(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, hits: &mut Vec<(Rect, ClickTarget)>) {
        let mut y = body.y + 18 - self.scroll;
        let pad = 20;
        let cw = body.w - pad * 2;

        // Hero Banner
        let hero_h = 138;
        let hero = Rect::new(body.x + pad, y, cw, hero_h);
        draw_soft_shadow(canvas, hero.x, hero.y, hero.w, hero.h, 14, 10, 64);
        fill_rounded_rect_vgradient(
            canvas,
            hero.x,
            hero.y,
            hero.w,
            hero.h,
            14,
            Color::rgb(20, 114, 246),
            Color::rgb(79, 70, 229),
        );
        draw_text(canvas, hero.x + 22, hero.y + 16, "DESTACADO EN DOLPHIN STORE", FontStyle::Ui12, Color::rgba(255, 255, 255, 200));
        draw_text_clipped(
            canvas,
            hero.x + 22,
            hero.y + 38,
            hero.w - 170,
            "Apps de OrbytOS y la comunidad",
            FontStyle::Ui14Bold,
            Color::WHITE,
        );
        draw_text_clipped(
            canvas,
            hero.x + 22,
            hero.y + 68,
            hero.w - 170,
            "Todas las apps de Dolphin listas con su icono. Publica y actualiza desde Craft.",
            FontStyle::Ui12,
            Color::rgba(255, 255, 255, 225),
        );
        if let Some(first_idx) = self.catalog.iter().position(|e| e.builtin.is_none()).or(Some(0)) {
            if let Some(feat) = self.catalog.get(first_idx) {
                let cta = Rect::new(hero.x + 22, hero.y + 96, 148, 28);
                fill_rounded_rect(canvas, cta.x, cta.y, cta.w, cta.h, 14, Color::rgba(255, 255, 255, 235));
                let lbl = format!("Ver {}", feat.name);
                draw_text_clipped(canvas, cta.x + 14, cta.y + 7, cta.w - 28, &lbl, FontStyle::Ui12, Color::rgb(15, 23, 42));
                hits.push((cta, ClickTarget::SelectApp(first_idx)));
            }
        }
        draw_app_icon_64(canvas, hero.right() - 92, hero.y + 36, AppIconKind::DolphinStore);
        y += hero_h + 18;

        draw_text(canvas, body.x + pad, y, "Explorar aplicaciones", FontStyle::Ui14Bold, theme.text_primary);
        y += 26;

        let indices = self.filtered_indices();
        self.render_app_grid(canvas, body, y, &indices, theme, hits);
    }

    fn render_categories(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, hits: &mut Vec<(Rect, ClickTarget)>) {
        let mut y = body.y + 16 - self.scroll;
        let pad = 20;
        let mut px = body.x + pad;
        let max_r = body.right() - pad;

        for (i, cat) in CATEGORIES.iter().enumerate() {
            let pw = measure_text(cat, FontStyle::Ui12).0 + 22;
            if px + pw > max_r && px > body.x + pad {
                px = body.x + pad;
                y += 34;
            }
            let r = Rect::new(px, y, pw, 26);
            let active = self.selected_cat == i;
            let bg = if active {
                theme.accent
            } else if theme.mode == ThemeMode::Dark {
                Color::rgb(42, 46, 56)
            } else {
                Color::rgb(232, 235, 242)
            };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 13, bg);
            draw_text(
                canvas,
                r.x + 11,
                r.y + 6,
                cat,
                FontStyle::Ui12,
                if active { Color::WHITE } else { theme.text_primary },
            );
            hits.push((r, ClickTarget::CatChip(i)));
            px += pw + 8;
        }
        y += 42;

        let indices = self.filtered_indices();
        self.render_app_grid(canvas, body, y, &indices, theme, hits);
    }

    fn render_list_section(
        &self,
        canvas: &mut Canvas,
        body: Rect,
        theme: &Theme,
        hits: &mut Vec<(Rect, ClickTarget)>,
        _updates_only: bool,
    ) {
        let y = body.y + 18 - self.scroll;
        let indices = self.filtered_indices();
        self.render_app_grid(canvas, body, y, &indices, theme, hits);
    }

    fn render_updates(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, hits: &mut Vec<(Rect, ClickTarget)>) {
        let mut y = body.y + 16 - self.scroll;
        let pad = 20;
        let cw = body.w - pad * 2;
        let card_bg = theme.surface_elevated;

        // Auto-update control card (explicitly off by default)
        let box_r = Rect::new(body.x + pad, y, cw, 62);
        fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, card_bg);
        stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, theme.divider);
        draw_text(canvas, box_r.x + 16, box_r.y + 12, "Actualizaciones automáticas", FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(
            canvas,
            box_r.x + 16,
            box_r.y + 34,
            box_r.w - 170,
            "Las apps NO se actualizan solas a menos que actives esta opción.",
            FontStyle::Ui12,
            theme.text_secondary,
        );
        let auto_on = prefs::store_auto_update();
        let tog_r = Rect::new(box_r.right() - 124, box_r.y + 16, 108, 30);
        fill_rounded_rect(
            canvas,
            tog_r.x,
            tog_r.y,
            tog_r.w,
            tog_r.h,
            15,
            if auto_on { Color::rgb(34, 197, 94) } else { Color::rgb(100, 116, 139) },
        );
        let t_lbl = if auto_on { "Activadas" } else { "Desactivadas" };
        let lw = measure_text(t_lbl, FontStyle::Ui12).0;
        draw_text(canvas, tog_r.x + (tog_r.w - lw) / 2, tog_r.y + 8, t_lbl, FontStyle::Ui12, Color::WHITE);
        hits.push((tog_r, ClickTarget::ToggleAutoUpdate));
        y += 78;

        let indices = self.filtered_indices();
        if indices.is_empty() {
            draw_text(canvas, body.x + pad, y, "Todas tus apps están al día.", FontStyle::Ui14, theme.text_secondary);
            return;
        }

        let upd_all_r = Rect::new(body.x + pad, y, 150, 30);
        fill_rounded_rect(canvas, upd_all_r.x, upd_all_r.y, upd_all_r.w, upd_all_r.h, 8, theme.accent);
        draw_text(canvas, upd_all_r.x + 18, upd_all_r.y + 7, "Actualizar todo", FontStyle::Ui12, Color::WHITE);
        hits.push((upd_all_r, ClickTarget::UpdateAll));
        y += 42;

        self.render_app_grid(canvas, body, y, &indices, theme, hits);
    }

    fn render_settings(&self, canvas: &mut Canvas, body: Rect, theme: &Theme, hits: &mut Vec<(Rect, ClickTarget)>) {
        let pad = 20;
        let cw = body.w - pad * 2;
        let mut y = body.y + 18 - self.scroll;

        let card1 = Rect::new(body.x + pad, y, cw, 64);
        fill_rounded_rect(canvas, card1.x, card1.y, card1.w, card1.h, 12, theme.surface_elevated);
        stroke_rounded_rect(canvas, card1.x, card1.y, card1.w, card1.h, 12, theme.divider);
        draw_text(canvas, card1.x + 16, card1.y + 12, "Actualizaciones automáticas", FontStyle::Ui14Bold, theme.text_primary);
        draw_text(
            canvas,
            card1.x + 16,
            card1.y + 34,
            "Las apps comunitarias no se actualizan solas salvo que actives esta opción.",
            FontStyle::Ui12,
            theme.text_secondary,
        );
        let auto_on = prefs::store_auto_update();
        let tog_r = Rect::new(card1.right() - 124, card1.y + 17, 108, 30);
        fill_rounded_rect(
            canvas,
            tog_r.x,
            tog_r.y,
            tog_r.w,
            tog_r.h,
            15,
            if auto_on { Color::rgb(34, 197, 94) } else { Color::rgb(100, 116, 139) },
        );
        let t_lbl = if auto_on { "Activadas" } else { "Desactivadas" };
        let lw = measure_text(t_lbl, FontStyle::Ui12).0;
        draw_text(canvas, tog_r.x + (tog_r.w - lw) / 2, tog_r.y + 8, t_lbl, FontStyle::Ui12, Color::WHITE);
        hits.push((tog_r, ClickTarget::ToggleAutoUpdate));
        y += 80;

        // OrbytAccount link card
        let card2 = Rect::new(body.x + pad, y, cw, 92);
        fill_rounded_rect(canvas, card2.x, card2.y, card2.w, card2.h, 12, theme.surface_elevated);
        stroke_rounded_rect(canvas, card2.x, card2.y, card2.w, card2.h, 12, theme.divider);
        draw_text(canvas, card2.x + 16, card2.y + 14, "OrbytAccount y Cuenta de Desarrollador", FontStyle::Ui14Bold, theme.text_primary);
        let sub = if let Some(p) = account::profile() {
            format!("Conectado como {} ({}) · Publica tus apps desde Craft Studio.", p.name, p.email)
        } else {
            String::from("Inicia sesión con tu OrbytAccount para escribir reseñas y publicar desde Craft.")
        };
        draw_text_clipped(canvas, card2.x + 16, card2.y + 42, cw - 150, &sub, FontStyle::Ui12, theme.text_secondary);
        let acc_btn = Rect::new(card2.right() - 124, card2.y + 28, 108, 32);
        fill_rounded_rect(canvas, acc_btn.x, acc_btn.y, acc_btn.w, acc_btn.h, 8, theme.accent);
        draw_text(canvas, acc_btn.x + 12, acc_btn.y + 9, "Abrir Ajustes", FontStyle::Ui12, Color::WHITE);
        hits.push((acc_btn, ClickTarget::OpenSettingsAccount));
    }

    fn render_app_grid(
        &self,
        canvas: &mut Canvas,
        body: Rect,
        start_y: i32,
        indices: &[usize],
        theme: &Theme,
        hits: &mut Vec<(Rect, ClickTarget)>,
    ) {
        let pad = 20;
        let gap = 14;
        let cols = if body.w >= 640 { 2 } else { 1 };
        let card_w = (body.w - pad * 2 - gap * (cols - 1)) / cols;
        let card_h = 92;

        if indices.is_empty() {
            draw_text(canvas, body.x + pad, start_y + 8, "No hay aplicaciones que coincidan.", FontStyle::Ui14, theme.text_secondary);
            return;
        }

        for (pos, &idx) in indices.iter().enumerate() {
            let col = (pos as i32) % cols;
            let row = (pos as i32) / cols;
            let cx = body.x + pad + col * (card_w + gap);
            let cy = start_y + row * (card_h + gap);
            if cy + card_h < body.y || cy > body.bottom() {
                continue;
            }
            let e = &self.catalog[idx];
            let card = Rect::new(cx, cy, card_w, card_h);
            fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, theme.surface_elevated);
            stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, theme.divider);

            Self::draw_entry_icon(canvas, e, card.x + 14, card.y + 22, false);

            let tx = card.x + 74;
            let btn_w = 82;
            let text_w = (card.w - 74 - btn_w - 22).max(60);
            draw_text_clipped(canvas, tx, card.y + 14, text_w, &e.name, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, tx, card.y + 34, text_w, &e.subtitle, FontStyle::Ui12, theme.text_secondary);

            let (avg, cnt) = self.rating_for(&e.id);
            let meta = if e.builtin.is_none() {
                let st = if cnt > 0 {
                    format!("{} · {:.1}★ ({})", e.category, avg, cnt)
                } else {
                    format!("{} · Comunidad", e.category)
                };
                st
            } else if cnt > 0 {
                format!("{} · {:.1}★ ({})", e.category, avg, cnt)
            } else {
                format!("{} · Dolphin", e.category)
            };
            draw_text_clipped(canvas, tx, card.y + 54, text_w, &meta, FontStyle::Ui12, theme.text_muted);

            // Action pill
            let installed = Self::is_entry_installed(e);
            let updatable = Self::has_update(e);
            let (btn_lbl, btn_bg, btn_fg) = if updatable {
                ("Actualizar", Color::rgb(245, 158, 11), Color::WHITE)
            } else if installed {
                ("Abrir", Color::rgba(59, 130, 246, 36), theme.accent)
            } else {
                ("Obtener", theme.accent, Color::WHITE)
            };
            let btn = Rect::new(card.right() - btn_w - 14, card.y + 31, btn_w, 30);
            fill_rounded_rect(canvas, btn.x, btn.y, btn.w, btn.h, 15, btn_bg);
            let lw = measure_text(btn_lbl, FontStyle::Ui12).0;
            draw_text(canvas, btn.x + (btn.w - lw) / 2, btn.y + 8, btn_lbl, FontStyle::Ui12, btn_fg);

            hits.push((btn, ClickTarget::ActionApp(idx)));
            hits.push((card, ClickTarget::SelectApp(idx)));
        }
    }

    fn render_detail(
        &self,
        canvas: &mut Canvas,
        body: Rect,
        app_id: &str,
        theme: &Theme,
        ctx: &AppContext,
        hits: &mut Vec<(Rect, ClickTarget)>,
    ) {
        let Some(idx) = self.catalog.iter().position(|e| e.id == app_id) else {
            return;
        };
        let e = &self.catalog[idx];
        let pad = 22;
        let cw = body.w - pad * 2;
        let mut y = body.y + 18 - self.scroll;
        let dark = theme.mode == ThemeMode::Dark;
        let field_bg = if dark { Color::rgb(38, 42, 52) } else { Color::rgb(236, 239, 245) };

        // Header block
        Self::draw_entry_icon(canvas, e, body.x + pad, y, true);
        let hx = body.x + pad + 80;
        let hw = (cw - 220).max(100);
        draw_text_clipped(canvas, hx, y + 2, hw, &e.name, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, hx, y + 28, hw, &format!("{} · v{}", e.author, e.version), FontStyle::Ui12, theme.text_secondary);

        let (avg, cnt) = self.rating_for(&e.id);
        let info_line = if e.builtin.is_none() {
            let kb = if e.size_bytes > 0 {
                format!(" · {} KB", (e.size_bytes / 1024).max(1))
            } else {
                String::new()
            };
            format!(
                "{}{} · {} descargas · AppCheck {}% · {:.1}★ ({})",
                e.category,
                kb,
                e.downloads,
                e.appcheck_score,
                avg,
                cnt
            )
        } else {
            format!("{} · Oficial OrbytOS · {:.1}★ ({})", e.category, avg, cnt)
        };
        draw_text_clipped(canvas, hx, y + 48, hw, &info_line, FontStyle::Ui12, theme.text_muted);

        let installed = Self::is_entry_installed(e);
        let updatable = Self::has_update(e);
        let cta_lbl = if updatable {
            "Actualizar"
        } else if installed {
            "Abrir"
        } else {
            "Obtener"
        };
        let cta = Rect::new(body.right() - pad - 110, y + 8, 110, 32);
        fill_rounded_rect(canvas, cta.x, cta.y, cta.w, cta.h, 16, theme.accent);
        let lw = measure_text(cta_lbl, FontStyle::Ui14).0;
        draw_text(canvas, cta.x + (cta.w - lw) / 2, cta.y + 8, cta_lbl, FontStyle::Ui14, Color::WHITE);
        hits.push((cta, ClickTarget::DetailAction));

        if installed && !matches!(e.builtin, Some(BuiltinKind::Mandatory(_))) {
            let uninst = Rect::new(body.right() - pad - 110, y + 46, 110, 24);
            fill_rounded_rect(canvas, uninst.x, uninst.y, uninst.w, uninst.h, 8, Color::rgba(239, 68, 68, 35));
            let ulw = measure_text("Desinstalar", FontStyle::Ui12).0;
            draw_text(canvas, uninst.x + (uninst.w - ulw) / 2, uninst.y + 5, "Desinstalar", FontStyle::Ui12, Color::rgb(248, 113, 113));
            hits.push((uninst, ClickTarget::DetailUninstall));
        }

        y += 84;
        canvas.fill_rect(body.x + pad, y, cw, 1, theme.divider);
        y += 14;

        // Description
        draw_text(canvas, body.x + pad, y, "Descripción", FontStyle::Ui14Bold, theme.text_primary);
        y += 22;
        draw_text_clipped(canvas, body.x + pad, y, cw, &e.description, FontStyle::Ui12, theme.text_secondary);
        y += 26;

        if !e.changelog.is_empty() {
            let ch_card = Rect::new(body.x + pad, y, cw, 54);
            fill_rounded_rect(canvas, ch_card.x, ch_card.y, ch_card.w, ch_card.h, 10, theme.surface_elevated);
            draw_text(canvas, ch_card.x + 12, ch_card.y + 8, "Novedades de esta versión", FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, ch_card.x + 12, ch_card.y + 28, cw - 24, &e.changelog, FontStyle::Ui12, theme.text_secondary);
            y += 66;
        }

        // Write review form
        draw_text(canvas, body.x + pad, y, "Reseñas", FontStyle::Ui14Bold, theme.text_primary);
        y += 24;

        let form_r = Rect::new(body.x + pad, y, cw, 82);
        fill_rounded_rect(canvas, form_r.x, form_r.y, form_r.w, form_r.h, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, form_r.x, form_r.y, form_r.w, form_r.h, 10, theme.divider);
        draw_text(canvas, form_r.x + 12, form_r.y + 11, "Tu valoración:", FontStyle::Ui12, theme.text_secondary);

        let mut sx = form_r.x + 108;
        for star in 1u8..=5 {
            let sr = Rect::new(sx, form_r.y + 7, 22, 22);
            let filled = star <= self.review_rating;
            draw_text(
                canvas,
                sr.x + 4,
                sr.y + 3,
                "★",
                FontStyle::Ui14Bold,
                if filled { Color::rgb(250, 204, 21) } else { theme.text_muted },
            );
            hits.push((sr, ClickTarget::StarPick(star)));
            sx += 24;
        }

        let r_in = Rect::new(form_r.x + 12, form_r.y + 38, cw - 134, 30);
        fill_rounded_rect(canvas, r_in.x, r_in.y, r_in.w, r_in.h, 8, field_bg);
        if self.focus_field == 2 {
            stroke_rounded_rect(canvas, r_in.x, r_in.y, r_in.w, r_in.h, 8, theme.accent);
        }
        if self.review_text.is_empty() {
            draw_text_clipped(canvas, r_in.x + 10, r_in.y + 8, r_in.w - 20, "Escribe tu opinión...", FontStyle::Ui12, theme.text_muted);
        } else {
            let sh = tail_fit(&self.review_text, FontStyle::Ui12, r_in.w - 20);
            draw_text_clipped(canvas, r_in.x + 10, r_in.y + 8, r_in.w - 20, sh, FontStyle::Ui12, theme.text_primary);
            if self.focus_field == 2 && ctx.cursor_blink_on {
                let cw_r = measure_text(sh, FontStyle::Ui12).0;
                canvas.fill_rect(r_in.x + 10 + cw_r + 1, r_in.y + 7, 1, 16, theme.accent);
            }
        }
        hits.push((r_in, ClickTarget::ReviewInput));

        let send_r = Rect::new(r_in.right() + 10, form_r.y + 38, 98, 30);
        fill_rounded_rect(canvas, send_r.x, send_r.y, send_r.w, send_r.h, 8, theme.accent);
        draw_text(canvas, send_r.x + 22, send_r.y + 8, "Publicar", FontStyle::Ui12, Color::WHITE);
        hits.push((send_r, ClickTarget::SubmitReview));
        y += 94;

        let revs: Vec<&StoreReview> = self.reviews.iter().filter(|r| r.app_id == e.id).collect();
        if revs.is_empty() {
            draw_text(canvas, body.x + pad, y, "Aún no hay reseñas. ¡Sé el primero en opinar!", FontStyle::Ui12, theme.text_muted);
        } else {
            for r in revs {
                if y > body.bottom() {
                    break;
                }
                let rr = Rect::new(body.x + pad, y, cw, 62);
                fill_rounded_rect(canvas, rr.x, rr.y, rr.w, rr.h, 10, theme.surface_elevated);
                let stars_s = format!("{}★  ·  {}", r.rating, r.author_name);
                draw_text_clipped(canvas, rr.x + 12, rr.y + 10, cw - 140, &stars_s, FontStyle::Ui12, Color::rgb(250, 204, 21));
                draw_text_clipped(canvas, rr.right() - 125, rr.y + 10, 115, &r.created_label, FontStyle::Ui12, theme.text_muted);
                draw_text_clipped(canvas, rr.x + 12, rr.y + 32, cw - 24, &r.comment, FontStyle::Ui12, theme.text_primary);
                y += 70;
            }
        }
    }

    fn draw_entry_icon(canvas: &mut Canvas, e: &StoreAppEntry, x: i32, y: i32, big: bool) {
        if big {
            if let Some(ref rgba) = e.icon_64 {
                canvas.blit_rgba(x, y, 64, 64, rgba);
                return;
            }
            match e.builtin {
                Some(BuiltinKind::OfficialOrp("camera", _)) => draw_camera_icon(canvas, x, y, 64),
                Some(BuiltinKind::Mandatory(id))
                | Some(BuiltinKind::Uninstallable(_, id))
                | Some(BuiltinKind::OfficialOrp(_, id)) => draw_app_icon_64(canvas, x, y, id.icon()),
                None => draw_orp_default_icon(canvas, x, y, 64),
            }
        } else {
            if let Some(ref rgba) = e.icon_48 {
                canvas.blit_rgba(x, y, 48, 48, rgba);
                return;
            }
            match e.builtin {
                Some(BuiltinKind::OfficialOrp("camera", _)) => draw_camera_icon(canvas, x, y, 48),
                Some(BuiltinKind::Mandatory(id))
                | Some(BuiltinKind::Uninstallable(_, id))
                | Some(BuiltinKind::OfficialOrp(_, id)) => draw_app_icon(canvas, x, y, id.icon()),
                None => draw_orp_default_icon(canvas, x, y, 48),
            }
        }
        let _ = draw_line_aa;
        let _ = fill_circle_aa;
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        let hits = self.hitboxes.take();
        let mut clicked = None;
        for (r, t) in &hits {
            if r.contains(mx, my) {
                clicked = Some(*t);
                break;
            }
        }
        self.hitboxes.set(hits);

        let Some(target) = clicked else {
            self.focus_field = 0;
            return AppAction::None;
        };

        match target {
            ClickTarget::Sidebar(sec) => {
                self.section = sec;
                self.detail_app_id = None;
                self.scroll = 0;
                self.focus_field = 0;
            }
            ClickTarget::SearchBox => self.focus_field = 1,
            ClickTarget::RefreshBtn => {
                pocketbase::reset_backoff();
                self.sync_remote(true);
            }
            ClickTarget::CatChip(idx) => {
                self.selected_cat = idx;
                self.scroll = 0;
            }
            ClickTarget::SelectApp(idx) => {
                if let Some(e) = self.catalog.get(idx).cloned() {
                    self.detail_app_id = Some(e.id.clone());
                    self.scroll = 0;
                    self.focus_field = 0;
                    self.load_reviews_for(&e.id);
                }
            }
            ClickTarget::ActionApp(idx) => return self.install_or_open_idx(idx),
            ClickTarget::BackDetail => {
                self.detail_app_id = None;
                self.scroll = 0;
                self.focus_field = 0;
            }
            ClickTarget::DetailAction => {
                if let Some(ref id) = self.detail_app_id.clone() {
                    if let Some(idx) = self.catalog.iter().position(|e| &e.id == id) {
                        return self.install_or_open_idx(idx);
                    }
                }
            }
            ClickTarget::DetailUninstall => self.uninstall_detail_app(),
            ClickTarget::StarPick(s) => self.review_rating = s,
            ClickTarget::ReviewInput => self.focus_field = 2,
            ClickTarget::SubmitReview => self.submit_review(),
            ClickTarget::ToggleAutoUpdate => {
                let next = !prefs::store_auto_update();
                prefs::set_store_auto_update(next);
                self.status_ok = true;
                self.status_msg = if next {
                    String::from("Actualizaciones automáticas activadas.")
                } else {
                    String::from("Actualizaciones automáticas desactivadas (manual).")
                };
            }
            ClickTarget::UpdateAll => {
                let to_upd: Vec<StoreAppEntry> = self
                    .catalog
                    .iter()
                    .filter(|e| Self::has_update(e))
                    .cloned()
                    .collect();
                for e in &to_upd {
                    self.install_entry(e);
                }
            }
            ClickTarget::OpenSettingsAccount => {
                return AppAction::OpenSettingsTab(crate::apps::settings::SettingsTab::Account);
            }
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        self.scroll = (self.scroll + delta * 36).max(0);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if key.code == KeyCode::Escape {
            if self.detail_app_id.is_some() {
                self.detail_app_id = None;
                self.scroll = 0;
            }
            self.focus_field = 0;
            return AppAction::None;
        }
        if self.focus_field == 0 {
            return AppAction::None;
        }
        let target = match self.focus_field {
            1 => &mut self.search_query,
            2 => &mut self.review_text,
            _ => return AppAction::None,
        };
        match key.code {
            KeyCode::Backspace => {
                target.pop();
            }
            KeyCode::Enter => {
                if self.focus_field == 2 {
                    self.submit_review();
                }
            }
            KeyCode::Char(ch) if !key.ctrl && !key.alt && !ch.is_control() && target.len() < 240 => {
                target.push(ch);
            }
            _ => {}
        }
        AppAction::None
    }
}

/// Comprueba actualizaciones en segundo plano **solo** si el usuario activó `store_auto_update` (no bloqueante).
pub fn background_auto_update_tick() {
    if !prefs::store_auto_update()
        || !prefs::is_network_allowed()
        || !net::is_ready()
        || pocketbase::in_backoff()
    {
        return;
    }
    let now = timer::uptime_ms();
    let last = LAST_AUTO_UPDATE_MS.load(Ordering::Acquire);
    if last != 0 && now.saturating_sub(last) < AUTO_UPDATE_INTERVAL_MS {
        return;
    }
    if AUTO_UPDATE_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    if thread::spawn("store-upd", move || {
        match pocketbase::list_records_timeout(
            COL_APPS,
            None,
            Some("-updated"),
            100,
            pocketbase::BG_TIMEOUT_MS,
        ) {
            Ok(items) => {
                let installed = orp::installed_apps();
                for item in &items {
                    let Some(remote) = parse_remote_app(item) else { continue };
                    let Some(inst) = installed.iter().find(|a| a.id == remote.id) else { continue };
                    if inst.store_only && version_gt(&remote.version, &inst.version) {
                        let raw = pocketbase::base64_decode(&remote.orp_b64);
                        if !raw.is_empty() && orp::install_orp_bytes_from_store(&raw).is_ok() {
                            persist::mark_dirty();
                            notifications::push_with_action(
                                "dolphin_store",
                                "Dolphin Store",
                                "App actualizada automáticamente",
                                &format!("{} actualizada a v{}", remote.name, remote.version),
                                NotifKind::Success,
                                Some(AppId::DolphinStore),
                                None,
                            );
                        }
                    }
                }
            }
            Err(_) => {
                pocketbase::note_network_failure(120_000);
            }
        }
        LAST_AUTO_UPDATE_MS.store(timer::uptime_ms().max(1), Ordering::Release);
        AUTO_UPDATE_RUNNING.store(false, Ordering::Release);
    })
    .is_err()
    {
        AUTO_UPDATE_RUNNING.store(false, Ordering::Release);
    }
}

fn parse_remote_app(j: &Json) -> Option<StoreAppEntry> {
    let id = orp::sanitize_id(&j.text_of("app_id"));
    let name = j.text_of("name");
    let orp_b64 = j.text_of("orp_b64");
    if id.is_empty() || name.trim().is_empty() || orp_b64.trim().is_empty() {
        return None;
    }
    let icon_b64 = j.text_of("icon_b64");
    let (icon_48, icon_64) = if !icon_b64.is_empty() {
        let raw = pocketbase::base64_decode(&icon_b64);
        if let Ok(dec) = decode_image(&raw) {
            (
                Some(resize_rgba_smart(&dec.rgba, dec.width, dec.height, 48, 48)),
                Some(resize_rgba_smart(&dec.rgba, dec.width, dec.height, 64, 64)),
            )
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    let dev_name = j.text_of("developer_name");
    let cat = j.text_of("category");
    Some(StoreAppEntry {
        id,
        name,
        subtitle: if dev_name.is_empty() {
            String::from("Desarrollador OrbytOS")
        } else {
            dev_name.clone()
        },
        description: j.text_of("description"),
        changelog: j.text_of("changelog"),
        version: {
            let v = j.text_of("version");
            if v.is_empty() { String::from("1.0.0") } else { v }
        },
        category: if cat.is_empty() { String::from("Utilidades") } else { cat },
        author: if dev_name.is_empty() { String::from("Comunidad") } else { dev_name },
        size_bytes: j.text_of("size_bytes").parse::<usize>().unwrap_or(0),
        downloads: j.text_of("downloads").parse::<u64>().unwrap_or(0),
        appcheck_score: j.text_of("appcheck_score").parse::<u8>().unwrap_or(0),
        featured: true,
        builtin: None,
        pb_record_id: Some(j.text_of("id")),
        orp_b64,
        icon_48,
        icon_64,
    })
}

fn parse_review(j: &Json) -> Option<StoreReview> {
    let app_id = orp::sanitize_id(&j.text_of("app_id"));
    let comment = j.text_of("comment");
    if app_id.is_empty() || comment.trim().is_empty() {
        return None;
    }
    let rating = j.text_of("rating").parse::<u8>().unwrap_or(5).clamp(1, 5);
    Some(StoreReview {
        app_id,
        author_name: {
            let n = j.text_of("author_name");
            if n.is_empty() { String::from("Usuario OrbytOS") } else { n }
        },
        rating,
        comment,
        created_label: j.text_of("created_label"),
    })
}

fn version_gt(remote: &str, local: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let mut p = s.trim().trim_start_matches('v').split('.');
        let a = p.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
        let b = p.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
        let c = p.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
        (a, b, c)
    };
    parse(remote) > parse(local)
}

fn tail_fit<'a>(text: &'a str, style: FontStyle, max_w: i32) -> &'a str {
    if measure_text(text, style).0 <= max_w {
        return text;
    }
    for (idx, _) in text.char_indices() {
        let sub = &text[idx..];
        if measure_text(sub, style).0 <= max_w {
            return sub;
        }
    }
    ""
}

/// Catálogo completo de todas las aplicaciones nativas de Dolphin/OrbytOS con sus iconos.
fn builtin_dolphin_apps() -> Vec<StoreAppEntry> {
    let item = |id: &str,
                name: &str,
                sub: &str,
                desc: &str,
                cat: &str,
                ver: &str,
                featured: bool,
                builtin: BuiltinKind| StoreAppEntry {
        id: String::from(id),
        name: String::from(name),
        subtitle: String::from(sub),
        description: String::from(desc),
        changelog: String::from("Versión oficial integrada en OrbytOS 1.0."),
        version: String::from(ver),
        category: String::from(cat),
        author: String::from("OrbytOS"),
        size_bytes: 0,
        downloads: 0,
        appcheck_score: 0,
        featured,
        builtin: Some(builtin),
        pb_record_id: None,
        orp_b64: String::new(),
        icon_48: None,
        icon_64: None,
    };

    vec![
        item("craft", "Craft Studio", "IDE OrbytScript y Publicador", "Crea, prueba y publica apps .orp en Dolphin Store con chequeo AppCheck.", "Desarrollo", "1.0.0", true, BuiltinKind::OfficialOrp("craft", AppId::Craft)),
        item("messages", "Messages", "Mensajería entre OrbytAccounts", "Envía mensajes, fotos, archivos y reacciones a otros usuarios de OrbytAccount.", "Social", "1.0.0", true, BuiltinKind::Mandatory(AppId::Messages)),
        item("orbytdrop", "OrbytDrop", "Comparte archivos al instante", "Envía archivos a dispositivos cercanos y a contactos con OrbytAccount, cifrado en tránsito.", "Social", "1.0.0", true, BuiltinKind::Uninstallable("orbytdrop", AppId::OrbytDrop)),
        item("weather", "Tiempo", "Previsión meteorológica", "Tiempo actual, próximas 24 horas y 7 días para tus ciudades, con Open-Meteo.", "Utilidades", "1.0.0", true, BuiltinKind::Uninstallable("weather", AppId::Weather)),
        item("pdfer", "PDFer", "Visor de PDF", "Lee PDFs de tus archivos o los que descargas con Dolphin: zoom, páginas y desplazamiento continuo.", "Utilidades", "1.0.0", true, BuiltinKind::Uninstallable("pdfer", AppId::PdFer)),
        item("zipper", "Compresor", "Archivos ZIP", "Mira dentro de los ZIP, extrae todo o solo lo que marques y comprime archivos y carpetas desde Explorer.", "Utilidades", "1.0.0", true, BuiltinKind::Uninstallable("zipper", AppId::Zipper)),
        item("rionai", "RionAI", "Chat con modelos locales y online", "Habla con Aero o Kryon Mini dentro de tu equipo, sin conexión, o con los modelos RionBolt en línea.", "Productividad", "1.0.0", true, BuiltinKind::Mandatory(AppId::RionAi)),
        item("backup", "Copias de Seguridad", "Copias cifradas con tu contraseña", "Guarda tus archivos y ajustes cifrados con AES-256 en una partición separada del sistema.", "Sistema", "1.0.0", false, BuiltinKind::Mandatory(AppId::Backup)),
        item("camera", "Cámara", "Foto y vídeo con CameraKit", "Captura fotos PNG y vídeos MJPEG desde tu webcam UVC.", "Multimedia", orp::CAMERA_APP_VERSION, true, BuiltinKind::OfficialOrp("camera", AppId::Orp(0))),
        item("oreo", "Oreo", "Máquinas virtuales OrbytOS", "Ejecuta sistemas OrbytOS virtualizados con memoria y vCPU dedicadas.", "Sistema", "1.0.0", true, BuiltinKind::OfficialOrp("oreo", AppId::Oreo)),
        item("dolphin", "Dolphin", "Descargador HTTP/HTTPS e instalador", "Descarga archivos y listas .dl externas desde la web.", "Internet", "1.0.0", false, BuiltinKind::OfficialOrp("dolphin", AppId::Dolphin)),
        item("browser", "Orbit", "Navegador web nativo", "Navegador multi-pestaña con motor OrbitEngine, QuickJS y marcadores.", "Internet", "1.0.0", false, BuiltinKind::Mandatory(AppId::Browser)),
        item("explorer", "Explorer", "Gestor de archivos OrbytFS", "Explora carpetas, volúmenes USB FAT32 y propiedades del disco.", "Sistema", "1.0.0", false, BuiltinKind::Mandatory(AppId::Explorer)),
        item("terminal", "Terminal", "OrbytShell UNIX/OrbytOS", "Consola del sistema con comandos de red, archivos y paquetes.", "Desarrollo", "1.0.0", false, BuiltinKind::Mandatory(AppId::Terminal)),
        item("notes", "Notas", "Editor de notas rápido", "Escribe y organiza notas persistentes con búsqueda y deshacer.", "Productividad", "1.0.0", false, BuiltinKind::Mandatory(AppId::Notes)),
        item("calendar", "Calendario", "Agenda y eventos", "Organiza tus días y recordatorios en OrbytOS.", "Productividad", "1.0.0", false, BuiltinKind::Uninstallable("calendar", AppId::Calendar)),
        item("tasks", "Tareas", "Listas de pendientes", "Gestiona tus tareas y objetivos diarios.", "Productividad", "1.0.0", false, BuiltinKind::Uninstallable("tasks", AppId::Tasks)),
        item("clock", "Reloj", "Reloj mundial y alarmas", "Alarmas persistentes, cronómetro y temporizador.", "Utilidades", "1.0.0", false, BuiltinKind::Mandatory(AppId::Clock)),
        item("calculator", "Calculadora", "Modo básico y científico", "Cálculos rápidos y funciones científicas con historial.", "Utilidades", "1.0.0", false, BuiltinKind::Uninstallable("calculator", AppId::Calculator)),
        item("converter", "Conversor", "Unidades y divisas", "Convierte longitudes, pesos, temperaturas y datos.", "Utilidades", "1.0.0", false, BuiltinKind::Uninstallable("converter", AppId::Converter)),
        item("postits", "Post-its", "Notas adhesivas en pantalla", "Notas rápidas flotantes de colores.", "Productividad", "1.0.0", false, BuiltinKind::Uninstallable("postits", AppId::PostIts)),
        item("photos", "Fotos", "Visor de imágenes y vídeo", "Visualiza PNG, JPEG, GIF, WebP y vídeos MJPEG.", "Multimedia", "1.0.0", false, BuiltinKind::Mandatory(AppId::Photos)),
        item("audiox", "Audiox", "Reproductor de audio", "Escucha pistas WAV y sonidos del sistema.", "Multimedia", "1.0.0", false, BuiltinKind::Mandatory(AppId::Audiox)),
        item("lookin", "LookIn", "Videollamadas y sala rápida", "Conéctate por vídeo y chat con otros equipos OrbytOS.", "Social", "1.0.0", false, BuiltinKind::Uninstallable("lookin", AppId::LookIn)),
        item("paint", "Dibujo", "Paint Studio creativo", "Dibuja y exporta ilustraciones en PNG.", "Multimedia", "1.0.0", false, BuiltinKind::Uninstallable("paint", AppId::Paint)),
        item("vault", "Llavero", "PassVault seguro", "Guarda contraseñas y claves protegidas.", "Utilidades", "1.0.0", false, BuiltinKind::Mandatory(AppId::Vault)),
        item("monitor", "Monitor de Actividad", "Procesos, RAM y SMP", "Supervisa hilos, memoria y dispositivos PCI.", "Sistema", "1.0.0", false, BuiltinKind::Mandatory(AppId::ActivityMonitor)),
        item("diskutil", "Utilidad de Discos", "Gestión de volúmenes", "Inspecciona particiones SATA, NVMe y USB.", "Sistema", "1.0.0", false, BuiltinKind::Uninstallable("diskutil", AppId::DiskUtil)),
        item("translatekit", "TranslateKit", "Entorno Linux Soli", "Instala y ejecuta utilidades Alpine Linux con apt.", "Desarrollo", "1.0.0", false, BuiltinKind::Uninstallable("translatekit", AppId::TranslateKit)),
        item("phonemirror", "Phone Mirroring", "Espejo móvil continuo", "Conecta y controla tu teléfono desde OrbytOS.", "Utilidades", "1.0.0", false, BuiltinKind::Mandatory(AppId::PhoneMirror)),
        item("settings", "Ajustes del Sistema", "OrbytAccount y sistema", "Configura red, apariencia, seguridad y tu cuenta.", "Sistema", "1.0.0", false, BuiltinKind::Mandatory(AppId::Settings)),
    ]
}

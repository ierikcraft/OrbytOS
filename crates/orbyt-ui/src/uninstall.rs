//! Desinstalación de apps: arrastrar un icono (Dock o Launchpad) a la Papelera del Dock.
//!
//! Estado persistente (solo `/Users/orbyt` y `/Applications` sobreviven a un reinicio):
//! - `/Users/orbyt/.uninstalled_apps`: una línea `id<TAB>nombre` por app desinstalada.
//! - `/Users/orbyt/.app_cache/<id>.orp`: copia del paquete `.orp` desinstalado, para poder
//!   reinstalarlo después desde Dolphin aunque no sea del catálogo oficial.
//!
//! Las apps integradas (Calendario, Tareas…) no tienen paquete: desinstalarlas solo las oculta.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::draw_app_icon;
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist};

use crate::apps::AppId;
use crate::i18n::tr;
use crate::orp;
use crate::prefs;
use crate::theme::Theme;

const STATE_PATH: &str = "/Users/orbyt/.uninstalled_apps";
const CACHE_DIR: &str = "/Users/orbyt/.app_cache";

/// `None` = aún no leído del disco.
static UNINSTALLED: SpinLock<Option<Vec<(String, String)>>> = SpinLock::new(None);

// ───────────────────────────── Reglas ─────────────────────────────

/// Apps obligatorias: no se pueden desinstalar.
pub fn is_mandatory(app: AppId) -> bool {
    matches!(
        app,
        AppId::Settings
            | AppId::PhoneMirror
            | AppId::Browser
            | AppId::Explorer
            | AppId::Terminal
            | AppId::Photos
            | AppId::Audiox
            | AppId::Notes
            | AppId::Clock
            | AppId::ActivityMonitor
            | AppId::Vault
            | AppId::DolphinStore
            | AppId::Messages
            | AppId::Backup
            | AppId::RionAi
    )
}

/// Clave persistente de las apps integradas que se pueden desinstalar (sin paquete `.orp`).
fn builtin_key(app: AppId) -> Option<&'static str> {
    match app {
        AppId::Calendar => Some("calendar"),
        AppId::Tasks => Some("tasks"),
        AppId::Converter => Some("converter"),
        AppId::Calculator => Some("calculator"),
        AppId::PostIts => Some("postits"),
        AppId::LookIn => Some("lookin"),
        AppId::Paint => Some("paint"),
        AppId::DiskUtil => Some("diskutil"),
        AppId::TranslateKit => Some("translatekit"),
        AppId::OrbytDrop => Some("orbytdrop"),
        AppId::Weather => Some("weather"),
        AppId::PdFer => Some("pdfer"),
        AppId::Zipper => Some("zipper"),
        _ => None,
    }
}

fn builtin_from_key(key: &str) -> Option<AppId> {
    AppId::ALL.iter().copied().find(|&a| builtin_key(a) == Some(key))
}

/// Id del paquete `.orp` para las apps nativas que se instalan como paquete.
fn native_pkg_id(app: AppId) -> Option<&'static str> {
    match app {
        AppId::Dolphin => Some("dolphin"),
        AppId::Craft => Some("craft"),
        AppId::Oreo => Some("oreo"),
        _ => None,
    }
}

// ───────────────────────────── Estado persistente ─────────────────────────────

fn load_from_disk() -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(txt) = fs::read_to_string(STATE_PATH) {
        for line in txt.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (id, name) = line.split_once('\t').unwrap_or((line, line));
            let id = orp::sanitize_id(id);
            if !id.is_empty() && !out.iter().any(|(i, _): &(String, String)| *i == id) {
                out.push((id, String::from(name.trim())));
            }
        }
    }
    out
}

fn with_state<R>(f: impl FnOnce(&mut Vec<(String, String)>) -> R) -> R {
    let mut g = UNINSTALLED.lock();
    if g.is_none() {
        *g = Some(load_from_disk());
    }
    f(g.as_mut().unwrap())
}

fn save(list: &[(String, String)]) {
    let mut out = String::new();
    for (id, name) in list {
        out.push_str(id);
        out.push('\t');
        out.push_str(name);
        out.push('\n');
    }
    let _ = fs::mkdir("/Users/orbyt");
    if list.is_empty() {
        let _ = fs::remove(STATE_PATH);
    } else {
        let _ = fs::write_file(STATE_PATH, out.as_bytes());
    }
    persist::mark_dirty();
}

/// Vuelve a leer el estado del disco (llamar tras restaurar `/Users/orbyt` en el arranque).
pub fn reload() {
    *UNINSTALLED.lock() = Some(load_from_disk());
}

/// True si el usuario desinstaló la app con este id (integrada o `.orp`).
pub fn is_uninstalled_id(id: &str) -> bool {
    let id = orp::sanitize_id(id);
    with_state(|l| l.iter().any(|(i, _)| *i == id))
}

/// True si una app integrada (sin paquete) está desinstalada y debe ocultarse.
pub fn is_builtin_hidden(app: AppId) -> bool {
    builtin_key(app).map(is_uninstalled_id).unwrap_or(false)
}

/// Olvida una app desinstalada (al volver a instalarla). Llamado desde `orp::install_orp_bytes`.
pub fn forget(id: &str) {
    let id = orp::sanitize_id(id);
    let changed = with_state(|l| {
        let before = l.len();
        l.retain(|(i, _)| *i != id);
        if l.len() != before {
            save(l);
            true
        } else {
            false
        }
    });
    let cache = format!("{}/{}.orp", CACHE_DIR, id);
    if fs::exists(&cache) {
        let _ = fs::remove(&cache);
        persist::mark_dirty();
    }
    let _ = changed;
}

fn remember(id: &str, name: &str) {
    let id = orp::sanitize_id(id);
    with_state(|l| {
        if !l.iter().any(|(i, _)| *i == id) {
            l.push((id, String::from(name)));
        }
        save(l);
    });
}

/// Apps desinstaladas que se pueden reinstalar: `(id, nombre)`.
pub fn reinstallable() -> Vec<(String, String)> {
    with_state(|l| l.clone())
}

/// Todas las apps que se pueden desinstalar (menos Dolphin), con su estado:
/// `(id, nombre, instalada)`. Dolphin las muestra todas para poder instalarlas o recuperarlas.
pub fn catalog() -> Vec<(String, String, bool)> {
    let lang = prefs::language();
    let mut out: Vec<(String, String, bool)> = Vec::new();
    // Apps integradas sin paquete.
    for app in AppId::ALL {
        if let Some(key) = builtin_key(app) {
            out.push((String::from(key), app.title_string(lang), !is_uninstalled_id(key)));
        }
    }
    // Apps oficiales en paquete .orp.
    out.push((String::from("camera"), String::from("Cámara"), orp::camera_installed()));
    out.push((String::from("craft"), String::from("Craft"), crate::apps::craft::is_installed()));
    out.push((String::from("oreo"), String::from("Oreo"), crate::apps::oreo::is_installed()));
    // Paquetes .orp de terceros desinstalados (su copia está en la caché).
    for (id, name) in reinstallable() {
        if id != "dolphin" && !out.iter().any(|(i, _, _)| *i == id) {
            out.push((id, name, false));
        }
    }
    out
}

// ───────────────────────────── Desinstalar / reinstalar ─────────────────────────────

/// Borra de `/Applications` todos los paquetes con este id; devuelve los bytes del primero.
fn remove_packages(id: &str) -> Option<Vec<u8>> {
    let mut first = None;
    for e in fs::list_dir(orp::APPS_DIR).unwrap_or_default() {
        if e.is_dir || !orp::is_orp_filename(&e.name) {
            continue;
        }
        let full = format!("{}/{}", orp::APPS_DIR, e.name);
        let Ok(bytes) = fs::read_file(&full) else { continue };
        let Ok(pkg) = orp::decode_orp(&bytes) else { continue };
        if pkg.id.eq_ignore_ascii_case(id) {
            let _ = fs::remove(&full);
            if first.is_none() {
                first = Some(bytes);
            }
        }
    }
    first
}

/// Nombre visible de una app (para avisos).
pub fn app_name(app: AppId) -> String {
    app.title_string(prefs::language())
}

/// Desinstala la app (sin comprobar confirmaciones). Devuelve su nombre.
pub fn uninstall(app: AppId) -> Result<String, String> {
    let lang = prefs::language();
    if is_mandatory(app) {
        return Err(String::from(tr(lang, "Es una app obligatoria del sistema", "It is a required system app", "És una app obligatòria del sistema")));
    }
    let name = app_name(app);
    let pkg_id: String = match app {
        AppId::Orp(slot) => match orp::find_by_slot(slot) {
            Some(inst) => inst.id,
            None => return Err(String::from(tr(lang, "La app no está instalada", "The app is not installed", "L'app no està instal·lada"))),
        },
        other => {
            if let Some(id) = native_pkg_id(other) {
                String::from(id)
            } else if let Some(key) = builtin_key(other) {
                remember(key, &name);
                return Ok(name);
            } else {
                return Err(String::from(tr(lang, "Esta app no se puede desinstalar", "This app cannot be uninstalled", "Aquesta app no es pot desinstal·lar")));
            }
        }
    };

    let Some(bytes) = remove_packages(&pkg_id) else {
        return Err(String::from(tr(lang, "No se encontró el paquete en /Applications", "Package not found in /Applications", "No s'ha trobat el paquet a /Applications")));
    };
    let _ = fs::mkdir(CACHE_DIR);
    let _ = fs::write_file(&format!("{}/{}.orp", CACHE_DIR, pkg_id), &bytes);
    remember(&pkg_id, &name);
    // AppVault: una app desinstalada pierde los accesos que le diste.
    crate::appvault::revoke_all(&pkg_id);
    orp::rescan_applications();
    persist::mark_dirty();
    Ok(name)
}

/// Vuelve a instalar una app desinstalada. Devuelve su nombre.
pub fn reinstall(id: &str) -> Result<String, String> {
    let id = orp::sanitize_id(id);
    let name = with_state(|l| l.iter().find(|(i, _)| *i == id).map(|(_, n)| n.clone()))
        .unwrap_or_else(|| id.clone());
    if builtin_from_key(&id).is_some() {
        forget(&id);
        return Ok(name);
    }
    let cache = format!("{}/{}.orp", CACHE_DIR, id);
    let bytes = match fs::read_file(&cache) {
        Ok(b) => b,
        Err(_) => match orp::build_official_orp(&id) {
            Some((_, b)) => b,
            None => return Err(format!("No hay paquete guardado para '{}'", id)),
        },
    };
    // `install_orp_bytes` llama a `forget`, que borra la copia en caché.
    orp::install_orp_bytes(&bytes).map_err(String::from)?;
    forget(&id);
    persist::mark_dirty();
    Ok(name)
}

// ───────────────────────────── Icono arrastrado ─────────────────────────────

/// Qué pasará al soltar el icono arrastrado.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DragHint {
    None,
    /// Sobre la Papelera: desinstalar.
    Trash,
    /// Sobre el Dock: fijar / mover.
    AddToDock,
    /// Fuera del Dock (arrastrada desde él): quitar del Dock sin desinstalar.
    RemoveFromDock,
}

/// Dibuja el icono que se está arrastrando bajo el cursor.
pub fn render_drag_ghost(canvas: &mut Canvas, theme: &Theme, app: AppId, mx: i32, my: i32, hint: DragHint) {
    let x = mx - 24;
    let y = my - 24;
    draw_soft_shadow(canvas, x, y, 48, 48, 12, 10, 90);
    if let AppId::Orp(slot) = app {
        orp::draw_installed_icon(canvas, slot, x, y, 48);
    } else {
        draw_app_icon(canvas, x, y, app.icon());
    }
    let lang = prefs::language();
    let hint_label = match hint {
        DragHint::None => None,
        DragHint::Trash => Some((
            format!("{} {}", tr(lang, "Desinstalar", "Uninstall", "Desinstal·la"), app_name(app)),
            if is_mandatory(app) { Color::rgb(120, 84, 20) } else { Color::rgb(185, 38, 38) },
        )),
        DragHint::AddToDock => Some((
            String::from(tr(lang, "Mantener en el Dock", "Keep in Dock", "Mantén al Dock")),
            theme.accent,
        )),
        DragHint::RemoveFromDock => Some((
            String::from(tr(lang, "Quitar del Dock", "Remove from Dock", "Treu del Dock")),
            Color::rgb(82, 88, 104),
        )),
    };
    if let Some((label, bg)) = hint_label {
        let (tw, th) = measure_text(&label, FontStyle::Ui12);
        let bx = mx - (tw + 16) / 2;
        let by = y - th - 14;
        fill_rounded_rect(canvas, bx, by, tw + 16, th + 8, 7, bg);
        stroke_rounded_rect(canvas, bx, by, tw + 16, th + 8, 7, theme.window_border);
        draw_text(canvas, bx + 8, by + 4, &label, FontStyle::Ui12, Color::WHITE);
    }
}

// ───────────────────────────── Diálogo de aviso ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// App obligatoria: solo informa.
    Mandatory,
    /// Cámara: confirmar antes de desinstalar (CameraKit dejará de funcionar).
    ConfirmCamera,
    /// Resultado de la desinstalación (éxito o error).
    Info,
}

pub enum PromptResult {
    None,
    Close,
    Confirm,
}

pub struct UninstallPrompt {
    pub kind: PromptKind,
    pub app: AppId,
    title: String,
    body: String,
}

impl UninstallPrompt {
    pub fn mandatory(app: AppId) -> Self {
        let lang = prefs::language();
        let name = app_name(app);
        Self {
            kind: PromptKind::Mandatory,
            app,
            title: format!("{} «{}»", tr(lang, "No se puede desinstalar", "Cannot uninstall", "No es pot desinstal·lar"), name),
            body: String::from(tr(
                lang,
                "Es una app obligatoria de OrbytOS. Ajustes del sistema, Phone Mirroring, Orbit, Explorer, Terminal, Fotos, AudioX, Notas, Reloj y Monitor de actividad no se pueden desinstalar.",
                "It is a required OrbytOS app. System Settings, Phone Mirroring, Orbit, Explorer, Terminal, Photos, AudioX, Notes, Clock and Activity Monitor cannot be uninstalled.",
                "És una app obligatòria d'OrbytOS. Configuració del sistema, Phone Mirroring, Orbit, Explorer, Terminal, Fotos, AudioX, Notes, Rellotge i Monitor d'activitat no es poden desinstal·lar.",
            )),
        }
    }

    pub fn confirm_camera(app: AppId) -> Self {
        let lang = prefs::language();
        Self {
            kind: PromptKind::ConfirmCamera,
            app,
            title: String::from(tr(lang, "¿Desinstalar Cámara?", "Uninstall Camera?", "Desinstal·lar Càmera?")),
            body: String::from(tr(
                lang,
                "Si desinstalas Cámara, CameraKit (la API de cámara para apps) dejará de poder usarse: las apps que usen la cámara darán error hasta que reinstales Cámara desde Dolphin.",
                "If you uninstall Camera, CameraKit (the camera API for apps) will stop working: apps that use the camera will fail until you reinstall Camera from Dolphin.",
                "Si desinstal·les Càmera, CameraKit (l'API de càmera per a apps) deixarà de funcionar: les apps que facin servir la càmera donaran error fins que reinstal·lis Càmera des de Dolphin.",
            )),
        }
    }

    pub fn info(app: AppId, title: String, body: String) -> Self {
        Self { kind: PromptKind::Info, app, title, body }
    }

    fn rect(w: usize, h: usize) -> Rect {
        let pw = 440;
        let ph = 196;
        Rect::new((w as i32 - pw) / 2, (h as i32 - ph) / 2 - 30, pw, ph)
    }

    /// (botón principal, botón cancelar opcional)
    fn buttons(&self, r: Rect) -> (Rect, Option<Rect>) {
        let ok = Rect::new(r.right() - 20 - 118, r.bottom() - 46, 118, 30);
        let cancel = if self.kind == PromptKind::ConfirmCamera {
            Some(Rect::new(ok.x - 10 - 100, ok.y, 100, 30))
        } else {
            None
        };
        (ok, cancel)
    }

    fn wrap(text: &str, max_w: i32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in text.split(' ') {
            let cand = if cur.is_empty() { String::from(word) } else { format!("{} {}", cur, word) };
            if measure_text(&cand, FontStyle::Ui12).0 > max_w && !cur.is_empty() {
                lines.push(core::mem::take(&mut cur));
                cur = String::from(word);
            } else {
                cur = cand;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme) {
        let (w, h) = (canvas.width, canvas.height);
        canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, 90));
        let r = Self::rect(w, h);
        draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 16, 18, 90);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, theme.menu_bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, theme.window_border);

        let ix = r.x + 20;
        let iy = r.y + 20;
        if let AppId::Orp(slot) = self.app {
            orp::draw_installed_icon(canvas, slot, ix, iy, 48);
        } else {
            draw_app_icon(canvas, ix, iy, self.app.icon());
        }
        if self.kind != PromptKind::Info {
            // Triángulo de aviso sobre el icono.
            let ax = ix + 34;
            let ay = iy + 30;
            fill_rounded_rect(canvas, ax, ay, 20, 20, 10, Color::rgb(245, 158, 11));
            draw_text(canvas, ax + 8, ay + 3, "!", FontStyle::Ui14Bold, Color::rgb(30, 20, 0));
        }

        let tx = r.x + 84;
        let tw = r.right() - 20 - tx;
        let mut ty = r.y + 20;
        for line in Self::wrap(&self.title, tw) {
            draw_text(canvas, tx, ty, &line, FontStyle::Ui14Bold, theme.text_primary);
            ty += 20;
        }
        ty += 4;
        for line in Self::wrap(&self.body, tw).into_iter().take(6) {
            draw_text(canvas, tx, ty, &line, FontStyle::Ui12, theme.text_secondary);
            ty += 17;
        }

        let lang = prefs::language();
        let (ok, cancel) = self.buttons(r);
        if let Some(c) = cancel {
            fill_rounded_rect(canvas, c.x, c.y, c.w, c.h, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, c.x, c.y, c.w, c.h, 8, theme.divider);
            let lbl = tr(lang, "Cancelar", "Cancel", "Cancel·la");
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, c.x + (c.w - lw) / 2, c.y + 8, lbl, FontStyle::Ui12, theme.text_primary);
        }
        let (ok_lbl, ok_bg) = if self.kind == PromptKind::ConfirmCamera {
            (tr(lang, "Desinstalar", "Uninstall", "Desinstal·la"), Color::rgb(220, 38, 38))
        } else {
            (tr(lang, "Aceptar", "OK", "D'acord"), theme.accent)
        };
        fill_rounded_rect(canvas, ok.x, ok.y, ok.w, ok.h, 8, ok_bg);
        let lw = measure_text(ok_lbl, FontStyle::Ui12).0;
        draw_text(canvas, ok.x + (ok.w - lw) / 2, ok.y + 8, ok_lbl, FontStyle::Ui12, Color::WHITE);
    }

    pub fn on_mouse_down(&self, w: usize, h: usize, mx: i32, my: i32) -> PromptResult {
        let r = Self::rect(w, h);
        let (ok, cancel) = self.buttons(r);
        if ok.contains(mx, my) {
            return if self.kind == PromptKind::ConfirmCamera { PromptResult::Confirm } else { PromptResult::Close };
        }
        if cancel.map(|c| c.contains(mx, my)).unwrap_or(false) {
            return PromptResult::Close;
        }
        if !r.contains(mx, my) && self.kind != PromptKind::ConfirmCamera {
            return PromptResult::Close;
        }
        PromptResult::None
    }

    pub fn on_key(&self, key: KeyEvent) -> PromptResult {
        if !key.pressed {
            return PromptResult::None;
        }
        match key.code {
            KeyCode::Escape => PromptResult::Close,
            KeyCode::Enter => {
                if self.kind == PromptKind::ConfirmCamera {
                    PromptResult::Confirm
                } else {
                    PromptResult::Close
                }
            }
            _ => PromptResult::None,
        }
    }
}

/// True si la app es la Cámara oficial (paquete `camera`).
pub fn is_camera(app: AppId) -> bool {
    match app {
        AppId::Orp(slot) => orp::find_by_slot(slot).map(|a| a.id == "camera").unwrap_or(false),
        _ => false,
    }
}

/// Primer paso al soltar un icono en la Papelera: aviso si es obligatoria, confirmación si es
/// Cámara; `None` si se puede desinstalar ya.
pub fn precheck(app: AppId) -> Option<UninstallPrompt> {
    if is_mandatory(app) {
        Some(UninstallPrompt::mandatory(app))
    } else if is_camera(app) {
        Some(UninstallPrompt::confirm_camera(app))
    } else {
        None
    }
}

/// Diálogo con el resultado de `uninstall`.
pub fn result_prompt(app: AppId, res: Result<String, String>) -> UninstallPrompt {
    let lang = prefs::language();
    match res {
        Ok(name) => {
            let body = if app == AppId::Dolphin {
                String::from(tr(
                    lang,
                    "Ya no aparece en el Dock ni en el Launchpad. Puedes volver a instalar Dolphin desde Orbit o con 'install dolphin' en la Terminal.",
                    "It no longer appears in the Dock or Launchpad. You can reinstall Dolphin from Orbit or with 'install dolphin' in Terminal.",
                    "Ja no apareix al Dock ni al Launchpad. Pots tornar a instal·lar Dolphin des d'Orbit o amb 'install dolphin' a la Terminal.",
                ))
            } else {
                String::from(tr(
                    lang,
                    "Ya no aparece en el Dock ni en el Launchpad. Puedes volver a instalarla desde Dolphin.",
                    "It no longer appears in the Dock or Launchpad. You can reinstall it from Dolphin.",
                    "Ja no apareix al Dock ni al Launchpad. Pots tornar a instal·lar-la des de Dolphin.",
                ))
            };
            UninstallPrompt::info(app, format!("«{}» {}", name, tr(lang, "desinstalada", "uninstalled", "desinstal·lada")), body)
        }
        Err(e) => UninstallPrompt::info(
            app,
            format!("{} «{}»", tr(lang, "No se pudo desinstalar", "Could not uninstall", "No s'ha pogut desinstal·lar"), app_name(app)),
            e,
        ),
    }
}

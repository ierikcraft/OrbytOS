//! KeySafe — Gestor de contraseñas y llavero cifrado de OrbytOS.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_passkit_icon, AppIconKind};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::settings::SettingsTab;
use crate::apps::{AppAction, AppContext};
use crate::keysafe::{self, EntryKind, KeyEntry};
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

const SIDEBAR_W: i32 = 242;

const F_UNLOCK: u8 = 1;
const F_SEARCH: u8 = 2;
const F_SERVICE: u8 = 3;
const F_URL: u8 = 4;
const F_USER: u8 = 5;
const F_PASS: u8 = 6;
const F_NOTES: u8 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum KsHit {
    OpenSecurity,
    Field(u8),
    Unlock,
    LockVault,
    NewEntry,
    SelectEntry(u64),
    OpenUrl,
    CopyUser,
    TogglePass,
    CopyPass,
    EditEntry,
    DeleteArm,
    DeleteConfirm,
    DeleteCancel,
    Kind(EntryKind),
    GeneratePass,
    SaveEntry,
    CancelEdit,
}

pub struct KeySafeApp {
    search_query: String,
    selected_id: Option<u64>,
    show_password: bool,
    editing: bool,
    edit_id: Option<u64>,
    f_kind: EntryKind,
    f_service: String,
    f_url: String,
    f_user: String,
    f_pass: String,
    f_notes: String,
    unlock_input: String,
    unlock_err: String,
    confirm_delete: bool,
    feedback: String,
    feedback_ok: bool,
    focus: u8,
    scroll_y: i32,
    max_scroll: Cell<i32>,
    hits: RefCell<Vec<(Rect, KsHit)>>,
}

impl KeySafeApp {
    pub fn new() -> Self {
        Self {
            search_query: String::new(),
            selected_id: None,
            show_password: false,
            editing: false,
            edit_id: None,
            f_kind: EntryKind::Web,
            f_service: String::new(),
            f_url: String::new(),
            f_user: String::new(),
            f_pass: String::new(),
            f_notes: String::new(),
            unlock_input: String::new(),
            unlock_err: String::new(),
            confirm_delete: false,
            feedback: String::new(),
            feedback_ok: false,
            focus: F_UNLOCK,
            scroll_y: 0,
            max_scroll: Cell::new(0),
            hits: RefCell::new(Vec::new()),
        }
    }

    fn hit(&self, r: Rect, h: KsHit) {
        self.hits.borrow_mut().push((r, h));
    }

    fn filtered_entries(&self) -> Vec<KeyEntry> {
        let Some(mut all) = keysafe::list_entries() else {
            return Vec::new();
        };
        let q = self.search_query.trim().to_ascii_lowercase();
        if !q.is_empty() {
            all.retain(|e| {
                e.service.to_ascii_lowercase().contains(&q)
                    || e.username.to_ascii_lowercase().contains(&q)
                    || e.url.to_ascii_lowercase().contains(&q)
                    || e.source_app.to_ascii_lowercase().contains(&q)
            });
        }
        all
    }

    fn start_new(&mut self) {
        self.editing = true;
        self.edit_id = None;
        self.f_kind = EntryKind::Web;
        self.f_service.clear();
        self.f_url.clear();
        self.f_user.clear();
        self.f_pass.clear();
        self.f_notes.clear();
        self.confirm_delete = false;
        self.feedback.clear();
        self.focus = F_SERVICE;
    }

    fn start_edit(&mut self, e: &KeyEntry) {
        self.editing = true;
        self.edit_id = Some(e.id);
        self.f_kind = e.kind;
        self.f_service = e.service.clone();
        self.f_url = e.url.clone();
        self.f_user = e.username.clone();
        self.f_pass = e.password.clone();
        self.f_notes = e.notes.clone();
        self.confirm_delete = false;
        self.feedback.clear();
        self.focus = F_SERVICE;
    }

    fn submit_unlock(&mut self) {
        let pass = core::mem::take(&mut self.unlock_input);
        match keysafe::unlock(&pass) {
            Ok(()) => {
                self.unlock_err.clear();
                self.focus = F_SEARCH;
                self.selected_id = keysafe::list_entries().and_then(|v| v.first().map(|e| e.id));
            }
            Err(e) => {
                self.unlock_err = String::from(e);
                self.focus = F_UNLOCK;
            }
        }
    }

    fn submit_save(&mut self) {
        let res = if let Some(id) = self.edit_id {
            keysafe::update_entry(
                id,
                self.f_kind,
                &self.f_service,
                &self.f_url,
                &self.f_user,
                &self.f_pass,
                &self.f_notes,
            )
            .map(|()| id)
        } else {
            keysafe::upsert_entry(
                self.f_kind,
                &self.f_service,
                &self.f_url,
                &self.f_user,
                &self.f_pass,
                &self.f_notes,
                "KeySafe",
            )
        };
        match res {
            Ok(id) => {
                self.editing = false;
                self.edit_id = None;
                self.selected_id = Some(id);
                self.show_password = false;
                self.focus = 0;
                self.feedback = String::from("Contraseña guardada y cifrada en KeySafe");
                self.feedback_ok = true;
                self.f_pass.clear();
            }
            Err(e) => {
                self.feedback = String::from(e);
                self.feedback_ok = false;
            }
        }
    }

    fn draw_input(
        &self,
        canvas: &mut Canvas,
        r: Rect,
        text: &str,
        placeholder: &str,
        masked: bool,
        focused: bool,
        theme: &Theme,
        ctx: &AppContext,
        hit: KsHit,
    ) {
        let bg = if theme.mode == ThemeMode::Dark {
            Color::rgba(255, 255, 255, if focused { 24 } else { 14 })
        } else {
            Color::rgb(255, 255, 255)
        };
        let border = if focused { theme.accent } else { theme.divider };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, border);
        let disp: String = if masked {
            "•".repeat(text.chars().count())
        } else {
            String::from(text)
        };
        let shown = if disp.is_empty() { placeholder } else { disp.as_str() };
        let fg = if disp.is_empty() { theme.text_muted } else { theme.text_primary };
        draw_text_clipped(canvas, r.x + 10, r.y + (r.h - 14) / 2, r.w - 20, shown, FontStyle::Ui12, fg);
        if focused && ctx.cursor_blink_on {
            let tw = if disp.is_empty() { 0 } else { measure_text(&disp, FontStyle::Ui12).0.min(r.w - 20) };
            canvas.fill_rect(r.x + 10 + tw + 1, r.y + 6, 2, r.h - 12, theme.accent);
        }
        self.hit(r, hit);
    }

    fn draw_btn(&self, canvas: &mut Canvas, r: Rect, label: &str, primary: bool, danger: bool, theme: &Theme, hit: KsHit) {
        let (bg, border, fg) = if danger {
            (Color::rgba(239, 68, 68, 36), Color::rgba(239, 68, 68, 130), Color::rgb(248, 113, 113))
        } else if primary {
            (theme.accent, theme.accent, Color::WHITE)
        } else {
            (theme.surface_elevated, theme.divider, theme.text_primary)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
        if !primary {
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, border);
        }
        let lw = measure_text(label, FontStyle::Ui12).0.min(r.w - 10);
        draw_text_clipped(canvas, r.x + (r.w - lw) / 2, r.y + (r.h - 13) / 2, r.w - 10, label, FontStyle::Ui12, fg);
        self.hit(r, hit);
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.max_scroll.get();
        self.scroll_y = (self.scroll_y - delta * 32).clamp(0, max_s);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.hits.borrow_mut().clear();
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        if !prefs::has_password() {
            let cx = rect.x + rect.w / 2;
            let cy = rect.y + rect.h / 2 - 20;
            draw_passkit_icon(canvas, cx - 28, cy - 86, 56, true);
            let t = "Configura una contraseña de usuario";
            let tw = measure_text(t, FontStyle::Ui14Bold).0;
            draw_text(canvas, cx - tw / 2, cy - 16, t, FontStyle::Ui14Bold, theme.text_primary);
            let s = "KeySafe cifra todas tus contraseñas con tu contraseña de OrbytOS.";
            let sw = measure_text(s, FontStyle::Ui12).0;
            draw_text(canvas, cx - sw / 2, cy + 10, s, FontStyle::Ui12, theme.text_secondary);
            self.draw_btn(
                canvas,
                Rect::new(cx - 88, cy + 44, 176, 30),
                "Abrir Seguridad",
                true,
                false,
                theme,
                KsHit::OpenSecurity,
            );
            return;
        }

        if !keysafe::is_unlocked() {
            let cw = (rect.w - 40).clamp(280, 400);
            let ch = 250;
            let card = Rect::new(rect.x + (rect.w - cw) / 2, rect.y + (rect.h - ch) / 2, cw, ch);
            draw_soft_shadow(canvas, card.x, card.y, card.w, card.h, 14, 16, 80);
            fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 14, theme.surface_elevated);
            stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 14, theme.divider);

            let cx = card.x + card.w / 2;
            draw_app_icon(canvas, cx - 24, card.y + 22, AppIconKind::KeySafe);
            let title = "KeySafe está bloqueado";
            let tw = measure_text(title, FontStyle::Ui14Bold).0;
            draw_text(canvas, cx - tw / 2, card.y + 82, title, FontStyle::Ui14Bold, theme.text_primary);
            let sub = "Introduce tu contraseña de OrbytOS para ver tus claves";
            let sw = measure_text(sub, FontStyle::Ui12).0.min(card.w - 32);
            draw_text_clipped(canvas, cx - sw / 2, card.y + 106, card.w - 32, sub, FontStyle::Ui12, theme.text_secondary);

            let ir = Rect::new(card.x + 28, card.y + 136, card.w - 56, 32);
            self.draw_input(
                canvas,
                ir,
                &self.unlock_input,
                "Contraseña de OrbytOS",
                true,
                self.focus == F_UNLOCK,
                theme,
                ctx,
                KsHit::Field(F_UNLOCK),
            );
            self.draw_btn(
                canvas,
                Rect::new(card.x + 28, card.y + 178, card.w - 56, 32),
                "Desbloquear KeySafe",
                true,
                false,
                theme,
                KsHit::Unlock,
            );
            if !self.unlock_err.is_empty() {
                let ew = measure_text(&self.unlock_err, FontStyle::Ui12).0.min(card.w - 32);
                draw_text_clipped(
                    canvas,
                    cx - ew / 2,
                    card.y + 220,
                    card.w - 32,
                    &self.unlock_err,
                    FontStyle::Ui12,
                    Color::rgb(248, 113, 113),
                );
            }
            return;
        }

        // Unlocked split-pane UI
        let side_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(26, 28, 34)
        } else {
            Color::rgb(242, 243, 247)
        };
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, side_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, 1, rect.h, theme.divider);

        // Sidebar top bar: search + Nueva + Bloquear
        self.draw_input(
            canvas,
            Rect::new(rect.x + 12, rect.y + 12, SIDEBAR_W - 24, 28),
            &self.search_query,
            "Buscar contraseñas...",
            false,
            self.focus == F_SEARCH,
            theme,
            ctx,
            KsHit::Field(F_SEARCH),
        );
        self.draw_btn(
            canvas,
            Rect::new(rect.x + 12, rect.y + 48, 112, 26),
            "+ Nueva",
            true,
            false,
            theme,
            KsHit::NewEntry,
        );
        self.draw_btn(
            canvas,
            Rect::new(rect.x + 132, rect.y + 48, SIDEBAR_W - 144, 26),
            "Bloquear",
            false,
            false,
            theme,
            KsHit::LockVault,
        );

        let entries = self.filtered_entries();
        let list_vp = Rect::new(rect.x, rect.y + 82, SIDEBAR_W, rect.h - 86);
        let row_h = 52;
        let total_list_h = entries.len() as i32 * row_h;
        self.max_scroll.set((total_list_h - list_vp.h).max(0));

        canvas.push_clip(list_vp);
        if entries.is_empty() {
            draw_text_clipped(
                canvas,
                rect.x + 16,
                list_vp.y + 18,
                SIDEBAR_W - 32,
                "Sin contraseñas guardadas",
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            let mut ry = list_vp.y + 4 - self.scroll_y;
            for e in &entries {
                if ry + row_h >= list_vp.y && ry <= list_vp.bottom() {
                    let row_r = Rect::new(rect.x + 10, ry, SIDEBAR_W - 20, row_h - 4);
                    let sel = !self.editing && self.selected_id == Some(e.id);
                    if sel {
                        fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 8, theme.accent);
                    }
                    let fg1 = if sel { Color::WHITE } else { theme.text_primary };
                    let fg2 = if sel { Color::rgba(255, 255, 255, 210) } else { theme.text_secondary };
                    draw_text_clipped(canvas, row_r.x + 10, row_r.y + 7, row_r.w - 58, &e.service, FontStyle::Ui14Bold, fg1);
                    let sub = if e.username.is_empty() { "(sin usuario)" } else { e.username.as_str() };
                    draw_text_clipped(canvas, row_r.x + 10, row_r.y + 27, row_r.w - 20, sub, FontStyle::Ui12, fg2);

                    let klbl = e.kind.label();
                    let kw = measure_text(klbl, FontStyle::Ui12).0 + 10;
                    let pill_bg = if sel { Color::rgba(255, 255, 255, 45) } else { theme.divider };
                    fill_rounded_rect(canvas, row_r.right() - kw - 6, row_r.y + 7, kw, 17, 5, pill_bg);
                    draw_text(canvas, row_r.right() - kw - 1, row_r.y + 9, klbl, FontStyle::Ui12, fg1);

                    self.hit(row_r, KsHit::SelectEntry(e.id));
                }
                ry += row_h;
            }
        }
        canvas.pop_clip();

        // Right detail / editor pane
        let px = rect.x + SIDEBAR_W + 24;
        let pw = (rect.w - SIDEBAR_W - 48).max(240);
        let mut y = rect.y + 20;

        if self.editing {
            let hdr = if self.edit_id.is_some() { "Editar contraseña" } else { "Nueva contraseña" };
            draw_text(canvas, px, y, hdr, FontStyle::Ui14Bold, theme.text_primary);
            y += 28;

            // Kind segmented pills
            let kinds = [EntryKind::Web, EntryKind::App, EntryKind::Other];
            let kw = 86;
            for (i, k) in kinds.iter().enumerate() {
                let kr = Rect::new(px + i as i32 * (kw + 8), y, kw, 26);
                self.draw_btn(canvas, kr, k.label(), self.f_kind == *k, false, theme, KsHit::Kind(*k));
            }
            y += 38;

            let label_w = 112;
            let iw = (pw - label_w).max(140);
            let rows = [
                ("Servicio:", &self.f_service, "Ej. github.com o MiApp", false, F_SERVICE),
                ("URL:", &self.f_url, "https://...", false, F_URL),
                ("Usuario:", &self.f_user, "correo o usuario", false, F_USER),
            ];
            for (lbl, val, ph, masked, fid) in rows {
                draw_text(canvas, px, y + 6, lbl, FontStyle::Ui12, theme.text_secondary);
                self.draw_input(
                    canvas,
                    Rect::new(px + label_w, y, iw, 28),
                    val,
                    ph,
                    masked,
                    self.focus == fid,
                    theme,
                    ctx,
                    KsHit::Field(fid),
                );
                y += 36;
            }

            draw_text(canvas, px, y + 6, "Contraseña:", FontStyle::Ui12, theme.text_secondary);
            let pass_w = (iw - 86).max(100);
            self.draw_input(
                canvas,
                Rect::new(px + label_w, y, pass_w, 28),
                &self.f_pass,
                "Contraseña",
                false,
                self.focus == F_PASS,
                theme,
                ctx,
                KsHit::Field(F_PASS),
            );
            self.draw_btn(
                canvas,
                Rect::new(px + label_w + pass_w + 8, y, 78, 28),
                "Generar",
                false,
                false,
                theme,
                KsHit::GeneratePass,
            );
            y += 36;

            draw_text(canvas, px, y + 6, "Notas:", FontStyle::Ui12, theme.text_secondary);
            self.draw_input(
                canvas,
                Rect::new(px + label_w, y, iw, 28),
                &self.f_notes,
                "Opcional",
                false,
                self.focus == F_NOTES,
                theme,
                ctx,
                KsHit::Field(F_NOTES),
            );
            y += 44;

            self.draw_btn(canvas, Rect::new(px, y, 128, 30), "Guardar", true, false, theme, KsHit::SaveEntry);
            self.draw_btn(canvas, Rect::new(px + 138, y, 110, 30), "Cancelar", false, false, theme, KsHit::CancelEdit);
            y += 40;
            if !self.feedback.is_empty() {
                let fcol = if self.feedback_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
                draw_text_clipped(canvas, px, y, pw, &self.feedback, FontStyle::Ui12, fcol);
            }
            return;
        }

        let selected = self
            .selected_id
            .and_then(|id| entries.iter().find(|e| e.id == id))
            .or_else(|| entries.first());

        let Some(entry) = selected else {
            let cx = px + pw / 2;
            let cy = rect.y + rect.h / 2 - 20;
            draw_app_icon(canvas, cx - 24, cy - 56, AppIconKind::KeySafe);
            let msg = "Guarda contraseñas desde Orbit, apps o con + Nueva";
            let mw = measure_text(msg, FontStyle::Ui12).0.min(pw);
            draw_text_clipped(canvas, cx - mw / 2, cy + 4, pw, msg, FontStyle::Ui12, theme.text_secondary);
            self.draw_btn(canvas, Rect::new(cx - 70, cy + 34, 140, 28), "+ Nueva clave", true, false, theme, KsHit::NewEntry);
            return;
        };

        // Entry header
        draw_text_clipped(canvas, px, y, pw - 90, &entry.service, FontStyle::Ui14Bold, theme.text_primary);
        let klbl = entry.kind.label();
        let kw = measure_text(klbl, FontStyle::Ui12).0 + 16;
        fill_rounded_rect(canvas, px + pw - kw, y + 2, kw, 22, 6, theme.accent.with_alpha(38));
        draw_text(canvas, px + pw - kw + 8, y + 5, klbl, FontStyle::Ui12, theme.accent);
        y += 34;

        let card_h = 198;
        fill_rounded_rect(canvas, px, y, pw, card_h, 12, theme.surface_elevated);
        stroke_rounded_rect(canvas, px, y, pw, card_h, 12, theme.divider);

        let mut ry = y + 14;
        // Row 1: Usuario
        draw_text(canvas, px + 16, ry, "Usuario", FontStyle::Ui12, theme.text_secondary);
        let u_disp = if entry.username.is_empty() { "-" } else { entry.username.as_str() };
        draw_text_clipped(canvas, px + 106, ry, pw - 200, u_disp, FontStyle::Ui14, theme.text_primary);
        self.draw_btn(canvas, Rect::new(px + pw - 82, ry - 4, 68, 24), "Copiar", false, false, theme, KsHit::CopyUser);
        ry += 34;
        canvas.fill_rect(px + 14, ry - 8, pw - 28, 1, theme.divider);

        // Row 2: Contraseña
        draw_text(canvas, px + 16, ry, "Contraseña", FontStyle::Ui12, theme.text_secondary);
        let p_disp = if self.show_password {
            entry.password.clone()
        } else {
            "•".repeat(entry.password.chars().count().clamp(6, 20))
        };
        draw_text_clipped(canvas, px + 106, ry, pw - 270, &p_disp, FontStyle::Mono14, theme.text_primary);
        self.draw_btn(
            canvas,
            Rect::new(px + pw - 156, ry - 4, 70, 24),
            if self.show_password { "Ocultar" } else { "Mostrar" },
            false,
            false,
            theme,
            KsHit::TogglePass,
        );
        self.draw_btn(canvas, Rect::new(px + pw - 82, ry - 4, 68, 24), "Copiar", false, false, theme, KsHit::CopyPass);
        ry += 34;
        canvas.fill_rect(px + 14, ry - 8, pw - 28, 1, theme.divider);

        // Row 3: Sitio / URL
        draw_text(canvas, px + 16, ry, "Sitio web", FontStyle::Ui12, theme.text_secondary);
        let url_disp = if entry.url.is_empty() { "-" } else { entry.url.as_str() };
        draw_text_clipped(canvas, px + 106, ry, pw - 220, url_disp, FontStyle::Ui12, theme.text_primary);
        if !entry.url.is_empty() {
            self.draw_btn(canvas, Rect::new(px + pw - 110, ry - 4, 96, 24), "Abrir en Orbit", false, false, theme, KsHit::OpenUrl);
        }
        ry += 34;
        canvas.fill_rect(px + 14, ry - 8, pw - 28, 1, theme.divider);

        // Row 4: Origen & Fecha
        draw_text(canvas, px + 16, ry, "Origen", FontStyle::Ui12, theme.text_secondary);
        let src = if entry.source_app.is_empty() { "KeySafe" } else { entry.source_app.as_str() };
        let meta = format!("{} • Actualizada {}", src, entry.updated_at);
        draw_text_clipped(canvas, px + 106, ry, pw - 122, &meta, FontStyle::Ui12, theme.text_secondary);
        ry += 32;
        canvas.fill_rect(px + 14, ry - 8, pw - 28, 1, theme.divider);

        // Row 5: Notas
        draw_text(canvas, px + 16, ry, "Notas", FontStyle::Ui12, theme.text_secondary);
        let notes_disp = if entry.notes.is_empty() { "-" } else { entry.notes.as_str() };
        draw_text_clipped(canvas, px + 106, ry, pw - 122, notes_disp, FontStyle::Ui12, theme.text_primary);

        y += card_h + 16;
        self.draw_btn(canvas, Rect::new(px, y, 96, 28), "Editar", false, false, theme, KsHit::EditEntry);
        if self.confirm_delete {
            self.draw_btn(canvas, Rect::new(px + 106, y, 146, 28), "Confirmar borrado", false, true, theme, KsHit::DeleteConfirm);
            self.draw_btn(canvas, Rect::new(px + 260, y, 86, 28), "Cancelar", false, false, theme, KsHit::DeleteCancel);
        } else {
            self.draw_btn(canvas, Rect::new(px + 106, y, 96, 28), "Eliminar", false, true, theme, KsHit::DeleteArm);
        }

        if !self.feedback.is_empty() {
            let fcol = if self.feedback_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
            draw_text_clipped(canvas, px, y + 40, pw, &self.feedback, FontStyle::Ui12, fcol);
        }
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32, _ctx: &AppContext) -> AppAction {
        let hits = self.hits.borrow().clone();
        for (r, h) in hits.into_iter().rev() {
            if !r.contains(mx, my) {
                continue;
            }
            match h {
                KsHit::OpenSecurity => return AppAction::OpenSettingsTab(SettingsTab::Security),
                KsHit::Field(f) => {
                    self.focus = f;
                    self.feedback.clear();
                    self.unlock_err.clear();
                }
                KsHit::Unlock => self.submit_unlock(),
                KsHit::LockVault => {
                    keysafe::lock();
                    self.editing = false;
                    self.show_password = false;
                    self.confirm_delete = false;
                    self.unlock_input.clear();
                    self.focus = F_UNLOCK;
                }
                KsHit::NewEntry => self.start_new(),
                KsHit::SelectEntry(id) => {
                    self.editing = false;
                    self.selected_id = Some(id);
                    self.show_password = false;
                    self.confirm_delete = false;
                    self.feedback.clear();
                }
                KsHit::OpenUrl => {
                    if let Some(id) = self.selected_id {
                        if let Some(e) = self.filtered_entries().into_iter().find(|x| x.id == id) {
                            if !e.url.is_empty() {
                                return AppAction::OpenUrl(e.url);
                            }
                        }
                    }
                }
                KsHit::CopyUser => {
                    if let Some(id) = self.selected_id {
                        if let Some(e) = self.filtered_entries().into_iter().find(|x| x.id == id) {
                            crate::clipboard::set_text(&e.username);
                            self.feedback = String::from("Usuario copiado al portapapeles");
                            self.feedback_ok = true;
                        }
                    }
                }
                KsHit::TogglePass => self.show_password = !self.show_password,
                KsHit::CopyPass => {
                    if let Some(id) = self.selected_id {
                        if let Some(e) = self.filtered_entries().into_iter().find(|x| x.id == id) {
                            crate::clipboard::set_text(&e.password);
                            self.feedback = String::from("Contraseña copiada al portapapeles");
                            self.feedback_ok = true;
                        }
                    }
                }
                KsHit::EditEntry => {
                    if let Some(id) = self.selected_id {
                        if let Some(e) = self.filtered_entries().into_iter().find(|x| x.id == id) {
                            self.start_edit(&e);
                        }
                    }
                }
                KsHit::DeleteArm => self.confirm_delete = true,
                KsHit::DeleteCancel => self.confirm_delete = false,
                KsHit::DeleteConfirm => {
                    if let Some(id) = self.selected_id {
                        if keysafe::delete_entry(id).is_ok() {
                            self.confirm_delete = false;
                            self.show_password = false;
                            self.selected_id = self.filtered_entries().first().map(|e| e.id);
                            self.feedback = String::from("Entrada eliminada");
                            self.feedback_ok = true;
                        }
                    }
                }
                KsHit::Kind(k) => self.f_kind = k,
                KsHit::GeneratePass => {
                    self.f_pass = keysafe::generate_password(18);
                }
                KsHit::SaveEntry => self.submit_save(),
                KsHit::CancelEdit => {
                    self.editing = false;
                    self.edit_id = None;
                    self.f_pass.clear();
                    self.feedback.clear();
                }
            }
            return AppAction::None;
        }
        self.focus = 0;
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            let clip = crate::clipboard::get_text();
            let target = match self.focus {
                F_UNLOCK => Some(&mut self.unlock_input),
                F_SEARCH => Some(&mut self.search_query),
                F_SERVICE => Some(&mut self.f_service),
                F_URL => Some(&mut self.f_url),
                F_USER => Some(&mut self.f_user),
                F_PASS => Some(&mut self.f_pass),
                F_NOTES => Some(&mut self.f_notes),
                _ => None,
            };
            if let Some(buf) = target {
                for ch in clip.chars().filter(|c| !c.is_control()) {
                    if buf.len() >= 128 {
                        break;
                    }
                    buf.push(ch);
                }
            }
            return AppAction::None;
        }

        match key.code {
            KeyCode::Tab if self.editing => {
                self.focus = match self.focus {
                    F_SERVICE => F_URL,
                    F_URL => F_USER,
                    F_USER => F_PASS,
                    F_PASS => F_NOTES,
                    _ => F_SERVICE,
                };
            }
            KeyCode::Escape => {
                if self.editing {
                    self.editing = false;
                    self.edit_id = None;
                    self.f_pass.clear();
                } else {
                    self.focus = 0;
                }
            }
            KeyCode::Enter => match self.focus {
                F_UNLOCK => self.submit_unlock(),
                F_SERVICE | F_URL | F_USER | F_PASS | F_NOTES if self.editing => self.submit_save(),
                _ => {}
            },
            KeyCode::Backspace => match self.focus {
                F_UNLOCK => {
                    self.unlock_input.pop();
                    self.unlock_err.clear();
                }
                F_SEARCH => {
                    self.search_query.pop();
                }
                F_SERVICE => {
                    self.f_service.pop();
                }
                F_URL => {
                    self.f_url.pop();
                }
                F_USER => {
                    self.f_user.pop();
                }
                F_PASS => {
                    self.f_pass.pop();
                }
                F_NOTES => {
                    self.f_notes.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                let target = match self.focus {
                    F_UNLOCK => Some(&mut self.unlock_input),
                    F_SEARCH => Some(&mut self.search_query),
                    F_SERVICE => Some(&mut self.f_service),
                    F_URL => Some(&mut self.f_url),
                    F_USER => Some(&mut self.f_user),
                    F_PASS => Some(&mut self.f_pass),
                    F_NOTES => Some(&mut self.f_notes),
                    _ => None,
                };
                if let Some(buf) = target {
                    if buf.len() < 128 {
                        buf.push(c);
                    }
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

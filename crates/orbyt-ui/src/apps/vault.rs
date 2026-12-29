//! Llavero / PassVault — gestor cifrado AES-256-GCM unificado de OrbytOS
//! (Orbit, KeyChainKit, claves de apps, notas y generador criptográfico).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_passkit_icon, AppIconKind};
use orbyt_gfx::shapes::fill_rounded_rect;
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::random;

use crate::apps::settings::SettingsTab;
use crate::apps::{AppAction, AppContext};
use crate::clipboard;
use crate::keysafe::{self, EntryKind, KeyEntry};
use crate::osd;
use crate::prefs;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};

const F_UNLOCK: u8 = 1;
const F_SEARCH: u8 = 2;
const F_TITLE: u8 = 3;
const F_USER: u8 = 4;
const F_SECRET: u8 = 5;
const F_URL: u8 = 6;
const F_NOTES: u8 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VaultCat {
    All,
    Web,
    Keys,
    Notes,
    Generator,
}

impl VaultCat {
    const ALL: [VaultCat; 5] = [
        VaultCat::All,
        VaultCat::Web,
        VaultCat::Keys,
        VaultCat::Notes,
        VaultCat::Generator,
    ];

    fn label(self) -> &'static str {
        match self {
            VaultCat::All => "Todas",
            VaultCat::Web => "Web",
            VaultCat::Keys => "Apps / Claves",
            VaultCat::Notes => "Notas",
            VaultCat::Generator => "Generador",
        }
    }

    fn matches(self, kind: EntryKind) -> bool {
        match self {
            VaultCat::All => true,
            VaultCat::Web => kind == EntryKind::Web,
            VaultCat::Keys => matches!(kind, EntryKind::App | EntryKind::Other),
            VaultCat::Notes => kind == EntryKind::Note,
            VaultCat::Generator => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VaultHit {
    Field(u8),
    Unlock,
    OpenSecurity,
    Cat(VaultCat),
    LockVault,
    GenLen(usize),
    GenToggle(u8),
    GenRegen,
    GenCopy,
    GenSave,
    NewEntry,
    SelectEntry(u64),
    EditKind(EntryKind),
    EditGenPass,
    SaveEdit,
    CancelEdit,
    CopyUser,
    ToggleReveal,
    CopySecret,
    OpenUrl,
    EditEntry,
    DeleteArm,
    DeleteConfirm,
    DeleteCancel,
}

pub struct VaultApp {
    unlock_input: String,
    unlock_err: String,
    cat: VaultCat,
    search: String,
    selected_id: Option<u64>,
    reveal_secret: bool,
    editing: bool,
    edit_id: Option<u64>,
    f_title: String,
    f_user: String,
    f_secret: String,
    f_url: String,
    f_notes: String,
    f_kind: EntryKind,
    confirm_delete: bool,
    focus: u8,
    gen_len: usize,
    gen_upper: bool,
    gen_digits: bool,
    gen_symbols: bool,
    gen_output: String,
    status: String,
    status_err: bool,
    scroll: usize,
    max_scroll: Cell<usize>,
    hits: RefCell<Vec<(Rect, VaultHit)>>,
}

impl VaultApp {
    pub fn new() -> Self {
        let unlocked = keysafe::is_unlocked();
        let selected_id = if unlocked {
            keysafe::list_entries().and_then(|v| v.first().map(|e| e.id))
        } else {
            None
        };
        let mut app = Self {
            unlock_input: String::new(),
            unlock_err: String::new(),
            cat: VaultCat::All,
            search: String::new(),
            selected_id,
            reveal_secret: false,
            editing: false,
            edit_id: None,
            f_title: String::new(),
            f_user: String::new(),
            f_secret: String::new(),
            f_url: String::new(),
            f_notes: String::new(),
            f_kind: EntryKind::Web,
            confirm_delete: false,
            focus: if prefs::has_password() && !unlocked { F_UNLOCK } else { 0 },
            gen_len: 16,
            gen_upper: true,
            gen_digits: true,
            gen_symbols: true,
            gen_output: String::new(),
            status: String::new(),
            status_err: false,
            scroll: 0,
            max_scroll: Cell::new(0),
            hits: RefCell::new(Vec::new()),
        };
        app.regenerate_password();
        app
    }

    fn hit(&self, r: Rect, h: VaultHit) {
        self.hits.borrow_mut().push((r, h));
    }

    fn regenerate_password(&mut self) {
        let mut charset: Vec<u8> = b"abcdefghijkmnopqrstuvwxyz".to_vec();
        if self.gen_upper {
            charset.extend_from_slice(b"ABCDEFGHJKLMNPQRSTUVWXYZ");
        }
        if self.gen_digits {
            charset.extend_from_slice(b"23456789");
        }
        if self.gen_symbols {
            charset.extend_from_slice(b"!@#$%&*-_=+");
        }
        let mut rnd = vec![0u8; self.gen_len];
        random::fill(&mut rnd);
        self.gen_output.clear();
        for b in rnd {
            let ch = charset[(b as usize) % charset.len()] as char;
            self.gen_output.push(ch);
        }
    }

    fn filtered(&self) -> Vec<KeyEntry> {
        let Some(all) = keysafe::list_entries() else {
            return Vec::new();
        };
        let q = self.search.trim().to_ascii_lowercase();
        all.into_iter()
            .filter(|e| {
                let cat_ok = self.cat.matches(e.kind);
                let q_ok = q.is_empty()
                    || e.service.to_ascii_lowercase().contains(&q)
                    || e.username.to_ascii_lowercase().contains(&q)
                    || e.url.to_ascii_lowercase().contains(&q)
                    || e.source_app.to_ascii_lowercase().contains(&q);
                cat_ok && q_ok
            })
            .collect()
    }

    fn start_new(&mut self) {
        self.editing = true;
        self.edit_id = None;
        self.f_title.clear();
        self.f_user.clear();
        self.f_secret.clear();
        self.f_url.clear();
        self.f_notes.clear();
        self.f_kind = match self.cat {
            VaultCat::Keys => EntryKind::App,
            VaultCat::Notes => EntryKind::Note,
            _ => EntryKind::Web,
        };
        self.confirm_delete = false;
        self.status.clear();
        self.focus = F_TITLE;
    }

    fn start_edit(&mut self, e: &KeyEntry) {
        self.editing = true;
        self.edit_id = Some(e.id);
        self.f_title = e.service.clone();
        self.f_user = e.username.clone();
        self.f_secret = e.password.clone();
        self.f_url = e.url.clone();
        self.f_notes = e.notes.clone();
        self.f_kind = e.kind;
        self.confirm_delete = false;
        self.status.clear();
        self.focus = F_TITLE;
    }

    fn save_edit(&mut self) {
        let res = if let Some(eid) = self.edit_id {
            keysafe::update_entry(
                eid,
                self.f_kind,
                &self.f_title,
                &self.f_url,
                &self.f_user,
                &self.f_secret,
                &self.f_notes,
            )
            .map(|()| eid)
        } else {
            keysafe::upsert_entry(
                self.f_kind,
                &self.f_title,
                &self.f_url,
                &self.f_user,
                &self.f_secret,
                &self.f_notes,
                "Llavero",
            )
        };
        match res {
            Ok(id) => {
                self.editing = false;
                self.edit_id = None;
                self.selected_id = Some(id);
                self.reveal_secret = false;
                self.f_secret.clear();
                self.focus = 0;
                self.status = String::from("Credencial guardada y cifrada en Llavero");
                self.status_err = false;
            }
            Err(e) => {
                self.status = String::from(e);
                self.status_err = true;
            }
        }
    }

    fn try_unlock(&mut self) {
        let pass = core::mem::take(&mut self.unlock_input);
        match keysafe::unlock(&pass) {
            Ok(()) => {
                self.unlock_err.clear();
                self.focus = 0;
                self.selected_id = keysafe::list_entries().and_then(|v| v.first().map(|e| e.id));
            }
            Err(e) => {
                self.unlock_err = String::from(e);
                self.focus = F_UNLOCK;
                prefs::play_alert_sound(prefs::AlertTone::Error);
            }
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.hits.borrow_mut().clear();
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        let has_pw = prefs::has_password();
        let unlocked = keysafe::is_unlocked();

        if has_pw && !unlocked {
            let card_r = Rect::new(rect.x + (rect.w - 360) / 2, rect.y + (rect.h - 252) / 2, 360, 252);
            widgets::draw_card(canvas, card_r, 14, theme);
            draw_app_icon(canvas, card_r.x + (card_r.w - 48) / 2, card_r.y + 20, AppIconKind::Vault);
            let title = "Llavero de OrbytOS";
            let tw = measure_text(title, FontStyle::Ui14Bold).0;
            draw_text(canvas, card_r.x + (card_r.w - tw) / 2, card_r.y + 78, title, FontStyle::Ui14Bold, theme.text_primary);
            let sub = "Introduce tu contraseña de OrbytOS para ver tus claves";
            let sw = measure_text(sub, FontStyle::Ui12).0.min(card_r.w - 32);
            draw_text_clipped(canvas, card_r.x + (card_r.w - sw) / 2, card_r.y + 100, card_r.w - 32, sub, FontStyle::Ui12, theme.text_secondary);

            let inp_r = Rect::new(card_r.x + 28, card_r.y + 130, card_r.w - 56, 32);
            widgets::draw_input(
                canvas,
                inp_r,
                &self.unlock_input,
                "Contraseña de OrbytOS...",
                self.focus == F_UNLOCK,
                ctx.cursor_blink_on,
                true,
                theme,
            );
            self.hit(inp_r, VaultHit::Field(F_UNLOCK));

            if !self.unlock_err.is_empty() {
                draw_text_clipped(canvas, inp_r.x, inp_r.bottom() + 6, inp_r.w, &self.unlock_err, FontStyle::Ui12, theme.danger);
            }
            let btn_r = Rect::new(card_r.x + 90, card_r.y + 194, 180, 32);
            widgets::draw_button(canvas, btn_r, "Desbloquear", ButtonStyle::Primary, false, theme);
            self.hit(btn_r, VaultHit::Unlock);
            return;
        }

        let all_entries = if unlocked {
            keysafe::list_entries().unwrap_or_default()
        } else {
            Vec::new()
        };

        let side_w = 166;
        widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, side_w, rect.h), theme);

        draw_text(canvas, rect.x + 14, rect.y + 14, "Llavero", FontStyle::Ui12, theme.text_muted);
        let mut cy = rect.y + 36;
        for &c in &VaultCat::ALL {
            let r = Rect::new(rect.x + 8, cy, side_w - 16, 30);
            let cnt = if !has_pw {
                match c {
                    VaultCat::Generator => None,
                    _ => Some(String::from("0")),
                }
            } else {
                match c {
                    VaultCat::All => Some(format!("{}", all_entries.len())),
                    VaultCat::Generator => None,
                    other => Some(format!("{}", all_entries.iter().filter(|e| other.matches(e.kind)).count())),
                }
            };
            let dot = match c {
                VaultCat::All => Some(theme.accent),
                VaultCat::Web => Some(Color::rgb(56, 189, 248)),
                VaultCat::Keys => Some(theme.warning),
                VaultCat::Notes => Some(theme.success),
                VaultCat::Generator => Some(Color::rgb(168, 85, 247)),
            };
            widgets::draw_sidebar_item(canvas, r, c.label(), cnt.as_deref(), dot, self.cat == c, theme);
            self.hit(r, VaultHit::Cat(c));
            cy += 34;
        }

        if has_pw && unlocked {
            let lock_r = Rect::new(rect.x + 12, rect.bottom() - 42, side_w - 24, 28);
            widgets::draw_button(canvas, lock_r, "Bloquear", ButtonStyle::Secondary, false, theme);
            self.hit(lock_r, VaultHit::LockVault);
        }

        let main_x = rect.x + side_w;
        let main_w = rect.w - side_w;

        if self.cat == VaultCat::Generator {
            let pad_x = main_x + 28;
            let card_w = (main_w - 56).max(260);
            draw_text(canvas, pad_x, rect.y + 20, "Generador de contraseñas", FontStyle::Ui14Bold, theme.text_primary);
            draw_text(canvas, pad_x, rect.y + 42, "Entropía criptográfica del kernel (RDRAND / TSC + SHA-256)", FontStyle::Ui12, theme.text_secondary);

            let out_card = Rect::new(pad_x, rect.y + 72, card_w, 64);
            widgets::draw_card(canvas, out_card, 10, theme);
            draw_text_clipped(canvas, out_card.x + 14, out_card.y + 20, out_card.w - 28, &self.gen_output, FontStyle::Mono14, theme.text_primary);

            let opt_card = Rect::new(pad_x, rect.y + 150, card_w, 150);
            widgets::draw_card(canvas, opt_card, 10, theme);
            draw_text(canvas, opt_card.x + 14, opt_card.y + 14, "Longitud", FontStyle::Ui12, theme.text_secondary);
            for (i, &len) in [12usize, 16, 20, 24].iter().enumerate() {
                let br = Rect::new(opt_card.x + 90 + i as i32 * 56, opt_card.y + 8, 48, 26);
                let s = format!("{}", len);
                widgets::draw_button(canvas, br, &s, if self.gen_len == len { ButtonStyle::Primary } else { ButtonStyle::Secondary }, false, theme);
                self.hit(br, VaultHit::GenLen(len));
            }

            let toggles = [
                ("Mayúsculas (A-Z)", self.gen_upper),
                ("Números (0-9)", self.gen_digits),
                ("Símbolos (!@#$)", self.gen_symbols),
            ];
            for (i, &(lbl, on)) in toggles.iter().enumerate() {
                let ry = opt_card.y + 48 + i as i32 * 32;
                draw_text(canvas, opt_card.x + 14, ry + 3, lbl, FontStyle::Ui14, theme.text_primary);
                widgets::draw_toggle(canvas, opt_card.right() - 54, ry, on, theme);
                self.hit(Rect::new(opt_card.right() - 54, ry - 4, 42, 28), VaultHit::GenToggle(i as u8));
            }

            let by = rect.y + 320;
            let regen_r = Rect::new(pad_x, by, 120, 32);
            let copy_r = Rect::new(pad_x + 132, by, 110, 32);
            let save_r = Rect::new(pad_x + 254, by, 156, 32);
            widgets::draw_button(canvas, regen_r, "Regenerar", ButtonStyle::Secondary, false, theme);
            widgets::draw_button(canvas, copy_r, "Copiar", ButtonStyle::Primary, false, theme);
            widgets::draw_button(canvas, save_r, "Guardar en Llavero", ButtonStyle::Secondary, false, theme);
            self.hit(regen_r, VaultHit::GenRegen);
            self.hit(copy_r, VaultHit::GenCopy);
            self.hit(save_r, VaultHit::GenSave);

            if !self.status.is_empty() {
                let col = if self.status_err { theme.danger } else { theme.success };
                draw_text_clipped(canvas, pad_x, by + 44, card_w, &self.status, FontStyle::Ui12, col);
            }
            return;
        }

        if !has_pw {
            let cw = (main_w - 48).clamp(280, 420);
            let ch = 224;
            let card_r = Rect::new(main_x + (main_w - cw) / 2, rect.y + (rect.h - ch) / 2, cw, ch);
            widgets::draw_card(canvas, card_r, 14, theme);
            let cx = card_r.x + card_r.w / 2;
            draw_passkit_icon(canvas, cx - 28, card_r.y + 20, 56, true);
            let t = "Configura una contraseña de usuario";
            let tw = measure_text(t, FontStyle::Ui14Bold).0.min(card_r.w - 28);
            draw_text_clipped(canvas, cx - tw / 2, card_r.y + 88, card_r.w - 28, t, FontStyle::Ui14Bold, theme.text_primary);
            let s1 = "Llavero cifra tus contraseñas de Orbit, apps y claves";
            let s2 = "con tu contraseña de OrbytOS (AES-256-GCM).";
            let sw1 = measure_text(s1, FontStyle::Ui12).0.min(card_r.w - 28);
            let sw2 = measure_text(s2, FontStyle::Ui12).0.min(card_r.w - 28);
            draw_text_clipped(canvas, cx - sw1 / 2, card_r.y + 114, card_r.w - 28, s1, FontStyle::Ui12, theme.text_secondary);
            draw_text_clipped(canvas, cx - sw2 / 2, card_r.y + 132, card_r.w - 28, s2, FontStyle::Ui12, theme.text_secondary);

            let sec_r = Rect::new(cx - 88, card_r.y + 168, 176, 32);
            widgets::draw_button(canvas, sec_r, "Abrir Seguridad", ButtonStyle::Primary, false, theme);
            self.hit(sec_r, VaultHit::OpenSecurity);
            return;
        }

        // List column + Detail column
        let list_w = 228;
        let list_x = main_x;
        canvas.fill_rect(list_x + list_w, rect.y, 1, rect.h, theme.divider);

        let search_r = Rect::new(list_x + 10, rect.y + 12, list_w - 58, 28);
        widgets::draw_input(canvas, search_r, &self.search, "Buscar...", self.focus == F_SEARCH, ctx.cursor_blink_on, false, theme);
        self.hit(search_r, VaultHit::Field(F_SEARCH));

        let new_r = Rect::new(search_r.right() + 6, rect.y + 12, 32, 28);
        widgets::draw_button(canvas, new_r, "+", ButtonStyle::Primary, false, theme);
        self.hit(new_r, VaultHit::NewEntry);

        let items = self.filtered();
        let max_rows = ((rect.h - 60) / 48).max(1) as usize;
        self.max_scroll.set(items.len().saturating_sub(max_rows));
        let scroll = self.scroll.min(self.max_scroll.get());

        if items.is_empty() {
            draw_text_clipped(
                canvas,
                list_x + 14,
                rect.y + 60,
                list_w - 28,
                "Sin entradas en esta categoría",
                FontStyle::Ui12,
                theme.text_muted,
            );
        }

        for (i, e) in items.iter().skip(scroll).take(max_rows).enumerate() {
            let ry = rect.y + 50 + i as i32 * 48;
            let r = Rect::new(list_x + 8, ry, list_w - 16, 42);
            let sel = self.selected_id == Some(e.id) && !self.editing;
            if sel {
                crate::liquidkit::select(canvas, "vault.items", e.id as u64, orbyt_gfx::Rect::new(r.x, r.y, r.w, r.h), 8, theme.accent);
            } else {
                widgets::draw_card(canvas, r, 8, theme);
            }
            let badge = e.kind.label();
            let bw = measure_text(badge, FontStyle::Ui12).0 + 8;
            draw_text_clipped(
                canvas,
                r.x + 10,
                r.y + 5,
                (r.w - bw - 18).max(40),
                &e.service,
                FontStyle::Ui14Bold,
                if sel { Color::WHITE } else { theme.text_primary },
            );
            let u_sub = if e.username.is_empty() { "(sin usuario)" } else { e.username.as_str() };
            draw_text_clipped(
                canvas,
                r.x + 10,
                r.y + 23,
                r.w - 20,
                u_sub,
                FontStyle::Ui12,
                if sel { Color::rgba(255, 255, 255, 210) } else { theme.text_muted },
            );
            let p_bg = if sel { Color::rgba(255, 255, 255, 45) } else { theme.divider };
            fill_rounded_rect(canvas, r.right() - bw - 6, r.y + 6, bw, 16, 5, p_bg);
            draw_text(
                canvas,
                r.right() - bw - 2,
                r.y + 8,
                badge,
                FontStyle::Ui12,
                if sel { Color::WHITE } else { theme.text_secondary },
            );
            self.hit(r, VaultHit::SelectEntry(e.id));
        }

        // Right detail / editor pane
        let det_x = list_x + list_w + 20;
        let det_w = (rect.right() - det_x - 20).max(200);

        if self.editing {
            draw_text(
                canvas,
                det_x,
                rect.y + 16,
                if self.edit_id.is_some() { "Editar credencial" } else { "Nueva credencial" },
                FontStyle::Ui14Bold,
                theme.text_primary,
            );
            let cats = [
                (EntryKind::Web, "Web"),
                (EntryKind::App, "App / Clave"),
                (EntryKind::Note, "Nota"),
            ];
            for (i, &(c, lbl)) in cats.iter().enumerate() {
                let cr = Rect::new(det_x + i as i32 * 96, rect.y + 42, 90, 24);
                let active = match c {
                    EntryKind::App => matches!(self.f_kind, EntryKind::App | EntryKind::Other),
                    other => self.f_kind == other,
                };
                widgets::draw_button(
                    canvas,
                    cr,
                    lbl,
                    if active { ButtonStyle::Primary } else { ButtonStyle::Secondary },
                    false,
                    theme,
                );
                self.hit(cr, VaultHit::EditKind(c));
            }

            let mut fy = rect.y + 78;
            let text_fields = [
                ("Servicio / Título", &self.f_title, F_TITLE),
                ("Usuario / Correo", &self.f_user, F_USER),
            ];
            for (lbl, val, fid) in text_fields {
                draw_text(canvas, det_x, fy, lbl, FontStyle::Ui12, theme.text_secondary);
                let ir = Rect::new(det_x, fy + 16, det_w, 28);
                widgets::draw_input(canvas, ir, val, lbl, self.focus == fid, ctx.cursor_blink_on, false, theme);
                self.hit(ir, VaultHit::Field(fid));
                fy += 52;
            }

            // Password / secret field + inline "Generar" button
            draw_text(canvas, det_x, fy, "Contraseña / Secreto", FontStyle::Ui12, theme.text_secondary);
            let sec_w = (det_w - 88).max(110);
            let sec_ir = Rect::new(det_x, fy + 16, sec_w, 28);
            widgets::draw_input(canvas, sec_ir, &self.f_secret, "Contraseña", self.focus == F_SECRET, ctx.cursor_blink_on, false, theme);
            self.hit(sec_ir, VaultHit::Field(F_SECRET));
            let gen_r = Rect::new(det_x + sec_w + 8, fy + 16, 80, 28);
            widgets::draw_button(canvas, gen_r, "Generar", ButtonStyle::Secondary, false, theme);
            self.hit(gen_r, VaultHit::EditGenPass);
            fy += 52;

            let extra_fields = [
                ("URL / Sitio web", &self.f_url, F_URL),
                ("Notas", &self.f_notes, F_NOTES),
            ];
            for (lbl, val, fid) in extra_fields {
                draw_text(canvas, det_x, fy, lbl, FontStyle::Ui12, theme.text_secondary);
                let ir = Rect::new(det_x, fy + 16, det_w, 28);
                widgets::draw_input(canvas, ir, val, lbl, self.focus == fid, ctx.cursor_blink_on, false, theme);
                self.hit(ir, VaultHit::Field(fid));
                fy += 52;
            }

            let save_r = Rect::new(det_x, fy + 6, 110, 30);
            let cancel_r = Rect::new(det_x + 120, fy + 6, 100, 30);
            widgets::draw_button(canvas, save_r, "Guardar", ButtonStyle::Primary, false, theme);
            widgets::draw_button(canvas, cancel_r, "Cancelar", ButtonStyle::Secondary, false, theme);
            self.hit(save_r, VaultHit::SaveEdit);
            self.hit(cancel_r, VaultHit::CancelEdit);

            if !self.status.is_empty() {
                let col = if self.status_err { theme.danger } else { theme.success };
                draw_text_clipped(canvas, det_x, fy + 44, det_w, &self.status, FontStyle::Ui12, col);
            }
            return;
        }

        let selected = self
            .selected_id
            .and_then(|id| items.iter().find(|e| e.id == id))
            .or_else(|| items.first());

        if let Some(entry) = selected {
            draw_text_clipped(canvas, det_x, rect.y + 18, det_w - 80, &entry.service, FontStyle::Ui14Bold, theme.text_primary);
            widgets::draw_pill_badge(canvas, det_x, rect.y + 42, entry.kind.label(), theme.accent);

            let card = Rect::new(det_x, rect.y + 72, det_w, 248);
            widgets::draw_card(canvas, card, 10, theme);

            // Row 1: Usuario
            draw_text(canvas, card.x + 14, card.y + 12, "Usuario", FontStyle::Ui12, theme.text_muted);
            let u_disp = if entry.username.is_empty() { "-" } else { entry.username.as_str() };
            draw_text_clipped(canvas, card.x + 14, card.y + 28, card.w - 110, u_disp, FontStyle::Ui14, theme.text_primary);
            let cu_r = Rect::new(card.right() - 86, card.y + 18, 74, 24);
            widgets::draw_button(canvas, cu_r, "Copiar", ButtonStyle::Secondary, false, theme);
            self.hit(cu_r, VaultHit::CopyUser);

            // Row 2: Contraseña
            canvas.fill_rect(card.x + 14, card.y + 58, card.w - 28, 1, theme.divider);
            draw_text(canvas, card.x + 14, card.y + 68, "Contraseña", FontStyle::Ui12, theme.text_muted);
            let shown = if self.reveal_secret {
                entry.password.clone()
            } else {
                "•".repeat(entry.password.chars().count().clamp(6, 20))
            };
            draw_text_clipped(canvas, card.x + 14, card.y + 86, card.w - 178, &shown, FontStyle::Mono14, theme.text_primary);
            let rev_r = Rect::new(card.right() - 158, card.y + 76, 66, 24);
            let cp_r = Rect::new(card.right() - 86, card.y + 76, 74, 24);
            widgets::draw_button(canvas, rev_r, if self.reveal_secret { "Ocultar" } else { "Ver" }, ButtonStyle::Secondary, false, theme);
            widgets::draw_button(canvas, cp_r, "Copiar", ButtonStyle::Primary, false, theme);
            self.hit(rev_r, VaultHit::ToggleReveal);
            self.hit(cp_r, VaultHit::CopySecret);

            // Row 3: Sitio web / URL + Abrir en Orbit
            canvas.fill_rect(card.x + 14, card.y + 116, card.w - 28, 1, theme.divider);
            draw_text(canvas, card.x + 14, card.y + 126, "Sitio web / URL", FontStyle::Ui12, theme.text_muted);
            let url_disp = if entry.url.is_empty() { "-" } else { entry.url.as_str() };
            let url_max_w = if entry.url.is_empty() { card.w - 28 } else { (card.w - 126).max(60) };
            draw_text_clipped(canvas, card.x + 14, card.y + 144, url_max_w, url_disp, FontStyle::Ui12, theme.text_secondary);
            if !entry.url.is_empty() {
                let orbit_r = Rect::new(card.right() - 110, card.y + 134, 98, 24);
                widgets::draw_button(canvas, orbit_r, "Abrir en Orbit", ButtonStyle::Secondary, false, theme);
                self.hit(orbit_r, VaultHit::OpenUrl);
            }

            // Row 4: Origen & Fecha
            canvas.fill_rect(card.x + 14, card.y + 170, card.w - 28, 1, theme.divider);
            draw_text(canvas, card.x + 14, card.y + 178, "Origen", FontStyle::Ui12, theme.text_muted);
            let src = if entry.source_app.is_empty() { "Llavero" } else { entry.source_app.as_str() };
            let meta = if entry.updated_at.is_empty() {
                String::from(src)
            } else {
                format!("{} • {}", src, entry.updated_at)
            };
            draw_text_clipped(canvas, card.x + 14, card.y + 194, card.w - 28, &meta, FontStyle::Ui12, theme.text_secondary);

            // Row 5: Notas
            canvas.fill_rect(card.x + 14, card.y + 214, card.w - 28, 1, theme.divider);
            let notes_disp = if entry.notes.is_empty() { "-" } else { entry.notes.as_str() };
            draw_text_clipped(canvas, card.x + 14, card.y + 223, card.w - 28, &format!("Notas: {}", notes_disp), FontStyle::Ui12, theme.text_secondary);

            let ay = card.bottom() + 14;
            let edit_r = Rect::new(det_x, ay, 92, 30);
            widgets::draw_button(canvas, edit_r, "Editar", ButtonStyle::Secondary, false, theme);
            self.hit(edit_r, VaultHit::EditEntry);

            if self.confirm_delete {
                let conf_r = Rect::new(det_x + 102, ay, 146, 30);
                let canc_r = Rect::new(det_x + 256, ay, 86, 30);
                widgets::draw_button(canvas, conf_r, "Confirmar borrado", ButtonStyle::Danger, false, theme);
                widgets::draw_button(canvas, canc_r, "Cancelar", ButtonStyle::Secondary, false, theme);
                self.hit(conf_r, VaultHit::DeleteConfirm);
                self.hit(canc_r, VaultHit::DeleteCancel);
            } else {
                let del_r = Rect::new(det_x + 102, ay, 96, 30);
                widgets::draw_button(canvas, del_r, "Eliminar", ButtonStyle::Danger, false, theme);
                self.hit(del_r, VaultHit::DeleteArm);
            }
        } else {
            let cx = det_x + det_w / 2;
            let cy = rect.y + rect.h / 2 - 20;
            draw_app_icon(canvas, cx - 24, cy - 56, AppIconKind::Vault);
            let msg = "Guarda contraseñas desde Orbit, apps o con +";
            let mw = measure_text(msg, FontStyle::Ui12).0.min(det_w);
            draw_text_clipped(canvas, cx - mw / 2, cy + 4, det_w, msg, FontStyle::Ui12, theme.text_secondary);
            let add_r = Rect::new(cx - 72, cy + 34, 144, 30);
            widgets::draw_button(canvas, add_r, "+ Nueva clave", ButtonStyle::Primary, false, theme);
            self.hit(add_r, VaultHit::NewEntry);
        }

        if !self.status.is_empty() {
            let col = if self.status_err { theme.danger } else { theme.success };
            draw_text_clipped(canvas, det_x, rect.bottom() - 28, det_w, &self.status, FontStyle::Ui12, col);
        }
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        let hits = self.hits.borrow().clone();
        for (r, h) in hits.into_iter().rev() {
            if !r.contains(mx, my) {
                continue;
            }
            match h {
                VaultHit::Field(fid) => {
                    self.focus = fid;
                    if fid == F_UNLOCK {
                        self.unlock_err.clear();
                    }
                    self.status.clear();
                }
                VaultHit::Unlock => self.try_unlock(),
                VaultHit::OpenSecurity => return AppAction::OpenSettingsTab(SettingsTab::Security),
                VaultHit::Cat(c) => {
                    self.cat = c;
                    self.editing = false;
                    self.confirm_delete = false;
                    self.scroll = 0;
                    self.status.clear();
                }
                VaultHit::LockVault => {
                    keysafe::lock();
                    self.editing = false;
                    self.reveal_secret = false;
                    self.confirm_delete = false;
                    self.unlock_input.clear();
                    self.unlock_err.clear();
                    self.focus = F_UNLOCK;
                }
                VaultHit::GenLen(len) => {
                    self.gen_len = len;
                    self.regenerate_password();
                }
                VaultHit::GenToggle(idx) => {
                    match idx {
                        0 => self.gen_upper = !self.gen_upper,
                        1 => self.gen_digits = !self.gen_digits,
                        _ => self.gen_symbols = !self.gen_symbols,
                    }
                    if !self.gen_upper && !self.gen_digits && !self.gen_symbols {
                        self.gen_digits = true;
                    }
                    self.regenerate_password();
                }
                VaultHit::GenRegen => self.regenerate_password(),
                VaultHit::GenCopy => {
                    clipboard::set_text(&self.gen_output);
                    osd::show_clipboard("Contraseña copiada");
                    self.status = String::from("Contraseña generada copiada");
                    self.status_err = false;
                }
                VaultHit::GenSave => {
                    if !prefs::has_password() {
                        self.status = String::from("Configura una contraseña en Ajustes → Seguridad para guardar");
                        self.status_err = true;
                    } else {
                        self.cat = VaultCat::All;
                        self.start_new();
                        self.f_secret = self.gen_output.clone();
                        self.f_title = String::from("Nueva clave generada");
                    }
                }
                VaultHit::NewEntry => self.start_new(),
                VaultHit::SelectEntry(id) => {
                    self.selected_id = Some(id);
                    self.editing = false;
                    self.reveal_secret = false;
                    self.confirm_delete = false;
                    self.focus = 0;
                    self.status.clear();
                }
                VaultHit::EditKind(k) => self.f_kind = k,
                VaultHit::EditGenPass => {
                    self.f_secret = keysafe::generate_password(18);
                }
                VaultHit::SaveEdit => self.save_edit(),
                VaultHit::CancelEdit => {
                    self.editing = false;
                    self.edit_id = None;
                    self.f_secret.clear();
                    self.focus = 0;
                    self.status.clear();
                }
                VaultHit::CopyUser => {
                    if let Some(e) = self.current_selected() {
                        clipboard::set_text(&e.username);
                        osd::show_clipboard("Usuario copiado");
                        self.status = String::from("Usuario copiado al portapapeles");
                        self.status_err = false;
                    }
                }
                VaultHit::ToggleReveal => self.reveal_secret = !self.reveal_secret,
                VaultHit::CopySecret => {
                    if let Some(e) = self.current_selected() {
                        clipboard::set_text(&e.password);
                        osd::show_clipboard("Contraseña copiada");
                        self.status = String::from("Contraseña copiada al portapapeles");
                        self.status_err = false;
                    }
                }
                VaultHit::OpenUrl => {
                    if let Some(e) = self.current_selected() {
                        if !e.url.is_empty() {
                            return AppAction::OpenUrl(e.url);
                        }
                    }
                }
                VaultHit::EditEntry => {
                    if let Some(e) = self.current_selected() {
                        self.start_edit(&e);
                    }
                }
                VaultHit::DeleteArm => self.confirm_delete = true,
                VaultHit::DeleteCancel => self.confirm_delete = false,
                VaultHit::DeleteConfirm => {
                    if let Some(e) = self.current_selected() {
                        match keysafe::delete_entry(e.id) {
                            Ok(()) => {
                                self.confirm_delete = false;
                                self.reveal_secret = false;
                                self.selected_id = self.filtered().first().map(|x| x.id);
                                self.status = String::from("Entrada eliminada");
                                self.status_err = false;
                            }
                            Err(err) => {
                                self.status = String::from(err);
                                self.status_err = true;
                            }
                        }
                    }
                }
            }
            return AppAction::None;
        }
        self.focus = 0;
        AppAction::None
    }

    fn current_selected(&self) -> Option<KeyEntry> {
        let items = self.filtered();
        self.selected_id
            .and_then(|id| items.iter().find(|e| e.id == id).cloned())
            .or_else(|| items.into_iter().next())
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }

        let locked = prefs::has_password() && !keysafe::is_unlocked();
        if locked {
            self.focus = F_UNLOCK;
        }

        if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            let clip = clipboard::get_text();
            let target = match self.focus {
                F_UNLOCK => Some(&mut self.unlock_input),
                F_SEARCH if !locked => Some(&mut self.search),
                F_TITLE if !locked => Some(&mut self.f_title),
                F_USER if !locked => Some(&mut self.f_user),
                F_SECRET if !locked => Some(&mut self.f_secret),
                F_URL if !locked => Some(&mut self.f_url),
                F_NOTES if !locked => Some(&mut self.f_notes),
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

        if locked {
            match key.code {
                KeyCode::Enter => self.try_unlock(),
                KeyCode::Backspace => {
                    self.unlock_input.pop();
                    self.unlock_err.clear();
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.unlock_input.len() < 128 => {
                    self.unlock_input.push(c);
                    self.unlock_err.clear();
                }
                _ => {}
            }
            return AppAction::None;
        }

        match key.code {
            KeyCode::Enter => {
                if self.editing {
                    self.save_edit();
                }
            }
            KeyCode::Escape => {
                if self.editing {
                    self.editing = false;
                    self.edit_id = None;
                    self.f_secret.clear();
                    self.focus = 0;
                } else {
                    self.focus = 0;
                }
            }
            KeyCode::Tab => {
                if self.editing {
                    self.focus = match self.focus {
                        F_TITLE => F_USER,
                        F_USER => F_SECRET,
                        F_SECRET => F_URL,
                        F_URL => F_NOTES,
                        _ => F_TITLE,
                    };
                }
            }
            KeyCode::Backspace => {
                let target = match self.focus {
                    F_SEARCH => Some(&mut self.search),
                    F_TITLE => Some(&mut self.f_title),
                    F_USER => Some(&mut self.f_user),
                    F_SECRET => Some(&mut self.f_secret),
                    F_URL => Some(&mut self.f_url),
                    F_NOTES => Some(&mut self.f_notes),
                    _ => None,
                };
                if let Some(buf) = target {
                    buf.pop();
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                let target = match self.focus {
                    F_SEARCH => Some(&mut self.search),
                    F_TITLE => Some(&mut self.f_title),
                    F_USER => Some(&mut self.f_user),
                    F_SECRET => Some(&mut self.f_secret),
                    F_URL => Some(&mut self.f_url),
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

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.max_scroll.get();
        if delta < 0 {
            self.scroll = self.scroll.saturating_add(1).min(max_s);
        } else if delta > 0 {
            self.scroll = self.scroll.saturating_sub(1);
        }
    }
}

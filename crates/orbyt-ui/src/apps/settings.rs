use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_bluetooth_icon, draw_orbyt_logo, draw_passkit_icon, draw_volume_icon, draw_wifi_icon,
};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient,
    stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::wallpaper::WallpaperKind;
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{io, memory, pci};

use crate::account;
use crate::apps::{AppAction, AppContext};
use crate::i18n::{self, Language};
use crate::prefs::{self, BtDeviceKind, KeyboardLayout, PowerMode, SystemPrefs};
use crate::theme::{AccentColor, Theme, ThemeMode};

const SIDEBAR_W: i32 = 224;
const ROW_H: i32 = 30;
const ROW_GAP: i32 = 3;
const SEP_GAP: i32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsTab {
    /// OrbytAccount (la tarjeta de perfil de arriba de la barra lateral).
    Account,
    Network,
    Bluetooth,
    Appearance,
    Wallpaper,
    Display,
    Sound,
    Language,
    Security,
    System,
    Accessibility,
    Input,
    Sharing,
    Desktop,
    Storage,
    Update,
    Ai,
}

#[derive(Clone, Copy)]
struct SidebarEntry {
    tab: SettingsTab,
    sep_before: bool,
    keywords: &'static str,
}

const SIDEBAR_ENTRIES: [SidebarEntry; 16] = [
    SidebarEntry { tab: SettingsTab::Network, sep_before: false, keywords: "wifi red ethernet internet ip avion network" },
    SidebarEntry { tab: SettingsTab::Bluetooth, sep_before: false, keywords: "bluetooth usb audio teclado dispositivos" },
    SidebarEntry { tab: SettingsTab::Sharing, sep_before: false, keywords: "compartir orbytdrop airdrop enviar archivos visibilidad contactos sharing" },
    SidebarEntry { tab: SettingsTab::Appearance, sep_before: true, keywords: "apariencia aspecto oscuro claro acento color theme" },
    SidebarEntry { tab: SettingsTab::Wallpaper, sep_before: false, keywords: "fondo pantalla wallpaper escritorio" },
    SidebarEntry { tab: SettingsTab::Display, sep_before: false, keywords: "pantalla brillo resolucion night shift bloqueo display" },
    SidebarEntry { tab: SettingsTab::Sound, sep_before: false, keywords: "sonido audio volumen silenciar alertas sound notificaciones dnd" },
    SidebarEntry { tab: SettingsTab::Desktop, sep_before: false, keywords: "barra de menus reloj segundos fecha notificaciones vista previa energia apagar pantalla reposo" },
    SidebarEntry { tab: SettingsTab::Accessibility, sep_before: true, keywords: "accesibilidad contraste transparencia filtro color daltonismo invertir grises lupa zoom puntero cursor movimiento animaciones destello accessibility" },
    SidebarEntry { tab: SettingsTab::Language, sep_before: true, keywords: "general idioma region pais hora fecha teclado ntp rionai language" },
    SidebarEntry { tab: SettingsTab::Ai, sep_before: false, keywords: "inteligencia artificial ia local aero rionai rionsilicon openrion modelo asistente chat hugging face ai" },
    SidebarEntry { tab: SettingsTab::Input, sep_before: false, keywords: "raton teclado mouse puntero velocidad botones desplazamiento natural scroll" },
    SidebarEntry { tab: SettingsTab::Security, sep_before: false, keywords: "privacidad seguridad contrasena passkit notificationkit pbkdf2 system lock appvault sandbox boveda permisos keysign certificados firma .ks appcheck malware antivirus escaner amenazas" },
    SidebarEntry { tab: SettingsTab::Storage, sep_before: false, keywords: "almacenamiento copias de seguridad backup restaurar cifrado disco particion storage" },
    SidebarEntry { tab: SettingsTab::Update, sep_before: false, keywords: "actualizacion actualizar actualizaciones version nueva novedades descargar instalar software update" },
    SidebarEntry { tab: SettingsTab::System, sep_before: false, keywords: "sistema acerca cpu ram energia formatear reiniciar apagar about" },
];

/// Palabras con las que el buscador encuentra el panel de OrbytAccount.
const ACCOUNT_KEYWORDS: &str = "orbytaccount cuenta account iniciar sesion login accountkit perfil correo orbytid";

/// Operación de red de OrbytAccount pendiente: se ejecuta en `tick()` cuando el
/// fotograma de "Conectando…" ya está en pantalla, porque bloquea.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccOp {
    Login,
    SendCode,
    Verify,
    Refresh { loud: bool },
    Logout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccHit {
    Field(u8),
    Login,
    CreateAccount,
    Forgot,
    OtherAccount,
    Method(usize),
    SendCode,
    Verify,
    Cancel2fa,
    Refresh,
    ManageWeb,
    Logout,
    Revoke(usize),
    Privacy,
}

#[derive(Clone, PartialEq, Eq)]
enum SecHit {
    AppCheckScanAll,
    AppCheckSelfTest,
    AppCheckDeleteQuarantine(String),
}
const F_ACC_EMAIL: u8 = 9;
const F_ACC_PASS: u8 = 10;
const F_ACC_CODE: u8 = 11;
const F_CV_OS_PASS: u8 = 12;
const F_CV_ACC_PASS: u8 = 13;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CvOp {
    Enable,
    Disable,
    RegenKey,
    BackupKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CvHit {
    Field(u8),
    Enable,
    ToggleShow,
    CopyKey,
    RegenArm,
    RegenConfirm,
    RegenCancel,
    BackupKey,
    GoAccount,
    DisableArm,
    DisableConfirm,
    DisableCancel,
}

const COUNTRY_PILLS: [(&str, &str); 6] = [
    ("España", "España"),
    ("México", "México"),
    ("Argentina", "Argentina"),
    ("Colombia", "Colombia"),
    ("Chile", "Chile"),
    ("EE.UU.", "Estados Unidos"),
];

pub struct SettingsApp {
    pub tab: SettingsTab,
    wifi_ssid_input: String,
    wifi_pass_input: String,
    bt_name_input: String,
    kbd_test_input: String,
    pass_cur_input: String,
    pass_new_input: String,
    pass_conf_input: String,
    search_query: String,
    sec_feedback: String,
    sec_feedback_ok: bool,
    bt_kind: BtDeviceKind,
    // 0=none, 1=SSID, 2=WiFiPass, 3=BT, 4=Kbd, 5=PassNew, 6=PassConf, 7=PassCur, 8=Search
    focus_field: u8,
    sound_feedback: &'static str,
    ntp_feedback: String,
    ntp_ok: bool,
    confirm_format: bool,
    format_pass_modal: bool,
    format_pass_input: String,
    format_pass_err: Option<&'static str>,
    scroll_y: i32,
    max_scroll: Cell<i32>,
    side_scroll: Cell<i32>,
    /// Bring the selected row into view on the next frame.
    side_reveal: Cell<bool>,
    acc_email: String,
    acc_pass: String,
    acc_code: String,
    acc_method: usize,
    acc_msg: String,
    acc_msg_ok: bool,
    acc_busy: Option<AccOp>,
    acc_busy_drawn: Cell<bool>,
    acc_refreshed: bool,
    acc_hits: RefCell<Vec<(Rect, AccHit)>>,
    sec_hits: RefCell<Vec<(Rect, SecHit)>>,
    appcheck_last_summary: String,
    cv_os_pass: String,
    cv_acc_pass: String,
    cv_show_key: bool,
    cv_confirm_disable: bool,
    cv_confirm_regen: bool,
    cv_feedback: String,
    cv_feedback_ok: bool,
    cv_busy: Option<CvOp>,
    cv_busy_drawn: Cell<bool>,
    cv_hits: RefCell<Vec<(Rect, CvHit)>>,
    x_hits: RefCell<Vec<(Rect, XHit)>>,
    /// Last `updater::generation()` drawn.
    upd_gen: Cell<u32>,
    ai_gen: Cell<u64>,
    bt_gen: Cell<u32>,
    wifi_gen: Cell<u32>,
    /// Network whose password is being typed; empty: one that is not in the list.
    wifi_sel: Option<String>,
    /// Names in the order they were drawn.
    wifi_names: RefCell<Vec<String>>,
    /// Asking whether to delete the AI model.
    ai_confirm: bool,
}

// Campos de texto del panel de OrbytAccount (comparten `focus_field` con el resto).

impl SettingsApp {
    pub fn new() -> Self {
        Self {
            tab: SettingsTab::Network,
            wifi_ssid_input: String::new(),
            wifi_pass_input: String::new(),
            bt_name_input: String::new(),
            kbd_test_input: String::new(),
            pass_cur_input: String::new(),
            pass_new_input: String::new(),
            pass_conf_input: String::new(),
            search_query: String::new(),
            sec_feedback: String::new(),
            sec_feedback_ok: false,
            bt_kind: BtDeviceKind::Audio,
            focus_field: 0,
            sound_feedback: "",
            ntp_feedback: String::new(),
            ntp_ok: false,
            confirm_format: false,
            format_pass_modal: false,
            format_pass_input: String::new(),
            format_pass_err: None,
            scroll_y: 0,
            max_scroll: Cell::new(0),
            side_scroll: Cell::new(0),
            side_reveal: Cell::new(true),
            acc_email: String::new(),
            acc_pass: String::new(),
            acc_code: String::new(),
            acc_method: 0,
            acc_msg: String::new(),
            acc_msg_ok: false,
            acc_busy: None,
            acc_busy_drawn: Cell::new(false),
            acc_refreshed: false,
            acc_hits: RefCell::new(Vec::new()),
            sec_hits: RefCell::new(Vec::new()),
            appcheck_last_summary: String::new(),
            cv_os_pass: String::new(),
            cv_acc_pass: String::new(),
            cv_show_key: false,
            cv_confirm_disable: false,
            cv_confirm_regen: false,
            cv_feedback: String::new(),
            cv_feedback_ok: false,
            cv_busy: None,
            cv_busy_drawn: Cell::new(false),
            cv_hits: RefCell::new(Vec::new()),
            x_hits: RefCell::new(Vec::new()),
            upd_gen: Cell::new(0),
            ai_gen: Cell::new(0),
            bt_gen: Cell::new(0),
            wifi_gen: Cell::new(0),
            wifi_sel: None,
            wifi_names: RefCell::new(Vec::new()),
            ai_confirm: false,
        }
    }

    pub fn with_tab(tab: SettingsTab) -> Self {
        let mut s = Self::new();
        s.set_tab(tab);
        s
    }

    pub fn open_about() -> Self {
        Self::with_tab(SettingsTab::System)
    }

    pub fn set_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.side_reveal.set(true);
        self.focus_field = 0;
        self.scroll_y = 0;
        self.close_format_pass_modal();
        self.sec_feedback.clear();
        self.cv_feedback.clear();
        if tab == SettingsTab::Account {
            self.enter_account_tab();
        }
        if tab == SettingsTab::Network {
            self.wifi_sel = None;
            self.wifi_pass_input.clear();
            orbyt_kernel::net::wifi::search();
        }
    }

    /// `delta` is positive when scrolling down.
    pub fn on_scroll(&mut self, rect: Rect, mx: i32, delta: i32) {
        if self.format_pass_modal {
            return;
        }
        if mx < rect.x + SIDEBAR_W {
            let max_s = self.side_max_scroll(rect, prefs::language());
            self.side_scroll.set((self.side_scroll.get() + delta * (ROW_H + ROW_GAP)).clamp(0, max_s));
        } else {
            self.scroll_y = (self.scroll_y + delta * 36).clamp(0, self.max_scroll.get().max(0));
        }
    }

    fn format_pass_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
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

    fn close_format_pass_modal(&mut self) {
        self.format_pass_modal = false;
        self.format_pass_input.clear();
        self.format_pass_err = None;
        self.confirm_format = false;
    }

    fn try_confirm_format_pass(&mut self) -> AppAction {
        if prefs::verify_password(&self.format_pass_input) {
            self.close_format_pass_modal();
            AppAction::FactoryReset
        } else {
            self.format_pass_input.clear();
            self.format_pass_err = Some("Contraseña incorrecta");
            AppAction::None
        }
    }

    fn tab_label(tab: SettingsTab, lang: Language) -> &'static str {
        match tab {
            SettingsTab::Account => "OrbytAccount",
            SettingsTab::Network => i18n::tr(lang, "Wi-Fi y Red", "Wi-Fi & Network", "Wi-Fi i Xarxa"),
            SettingsTab::Bluetooth => "Bluetooth",
            SettingsTab::Appearance => i18n::tr(lang, "Apariencia", "Appearance", "Aparença"),
            SettingsTab::Wallpaper => i18n::tr(lang, "Fondo de pantalla", "Wallpaper", "Fons de pantalla"),
            SettingsTab::Display => i18n::tr(lang, "Pantalla", "Display", "Pantalla"),
            SettingsTab::Sound => i18n::tr(lang, "Sonido", "Sound", "So"),
            SettingsTab::Language => i18n::tr(lang, "General e Idioma", "General & Language", "General i Idioma"),
            SettingsTab::Security => i18n::tr(lang, "Seguridad", "Privacy & Security", "Seguretat"),
            SettingsTab::System => i18n::tr(lang, "Acerca de / Sistema", "About / System", "Sistema"),
            SettingsTab::Accessibility => i18n::tr(lang, "Accesibilidad", "Accessibility", "Accessibilitat"),
            SettingsTab::Input => i18n::tr(lang, "Ratón y Teclado", "Mouse & Keyboard", "Ratolí i Teclat"),
            SettingsTab::Sharing => i18n::tr(lang, "Compartir", "Sharing", "Compartir"),
            SettingsTab::Desktop => i18n::tr(lang, "Barra de menús y energía", "Menu Bar & Energy", "Barra de menús i energia"),
            SettingsTab::Storage => i18n::tr(lang, "Almacenamiento y copias", "Storage & Backups", "Emmagatzematge i còpies"),
            SettingsTab::Update => i18n::tr(lang, "Actualización de software", "Software Update", "Actualització de programari"),
            SettingsTab::Ai => i18n::tr(lang, "Inteligencia artificial", "Artificial Intelligence", "Intel·ligència artificial"),
        }
    }

    fn filtered_entries(&self, lang: Language) -> Vec<(SettingsTab, bool)> {
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        // Sin búsqueda, OrbytAccount es la tarjeta de perfil; buscando, sale como una fila más.
        if !q.is_empty() && (ACCOUNT_KEYWORDS.contains(&q) || "orbytaccount".contains(&q)) {
            out.push((SettingsTab::Account, false));
        }
        for e in &SIDEBAR_ENTRIES {
            if !q.is_empty() {
                let lbl = Self::tab_label(e.tab, lang).to_ascii_lowercase();
                if !lbl.contains(&q) && !e.keywords.contains(&q) {
                    continue;
                }
            }
            out.push((e.tab, q.is_empty() && e.sep_before));
        }
        out
    }

    /// Area of the sidebar where the rows scroll, below the search box and the account card.
    fn side_viewport(&self, rect: Rect) -> Rect {
        let top = if self.search_query.trim().is_empty() { rect.y + 108 } else { rect.y + 48 };
        Rect::new(rect.x + 8, top, SIDEBAR_W - 12, (rect.bottom() - 12 - top).max(0))
    }

    /// Rows at full size with the list unscrolled, and the height they take.
    fn side_layout(&self, rect: Rect, lang: Language) -> (Vec<(SettingsTab, Rect, Option<i32>)>, i32) {
        let top = self.side_viewport(rect).y;
        let mut y = top + 4;
        let mut out = Vec::new();
        for (i, (tab, sep)) in self.filtered_entries(lang).into_iter().enumerate() {
            let mut sep_y = None;
            if sep && i > 0 {
                sep_y = Some(y + 3);
                y += SEP_GAP;
            }
            out.push((tab, Rect::new(rect.x + 12, y, SIDEBAR_W - 24, ROW_H), sep_y));
            y += ROW_H + ROW_GAP;
        }
        (out, y - top)
    }

    fn side_max_scroll(&self, rect: Rect, lang: Language) -> i32 {
        (self.side_layout(rect, lang).1 - self.side_viewport(rect).h).max(0)
    }

    fn sidebar_row_rects(&self, rect: Rect, lang: Language) -> Vec<(SettingsTab, Rect, Option<i32>)> {
        let (mut rows, total) = self.side_layout(rect, lang);
        let vp = self.side_viewport(rect);
        let mut scroll = self.side_scroll.get();
        if self.side_reveal.take() {
            if let Some((_, r, _)) = rows.iter().find(|(t, _, _)| *t == self.tab) {
                scroll = scroll.min(r.y - vp.y - 4).max(r.bottom() + ROW_GAP - vp.bottom());
            }
        }
        // The window may have grown or the search may have shortened the list.
        let scroll = scroll.clamp(0, (total - vp.h).max(0));
        self.side_scroll.set(scroll);
        for (_, r, sep_y) in rows.iter_mut() {
            r.y -= scroll;
            *sep_y = sep_y.map(|y| y - scroll);
        }
        rows
    }

    fn submit_security_password(&mut self) {
        if self.pass_new_input != self.pass_conf_input {
            self.sec_feedback = String::from("Las contraseñas no coinciden");
            self.sec_feedback_ok = false;
            return;
        }
        match prefs::change_password(&self.pass_cur_input, &self.pass_new_input) {
            Ok(()) => {
                self.pass_cur_input.clear();
                self.pass_new_input.clear();
                self.pass_conf_input.clear();
                self.focus_field = 0;
                self.sec_feedback = String::from("Contraseña guardada • PassKit y /System activos");
                self.sec_feedback_ok = true;
                if orbyt_kernel::corevault::is_enabled() {
                    orbyt_kernel::persist::request_save_now();
                }
            }
            Err(e) => {
                self.sec_feedback = String::from(e);
                self.sec_feedback_ok = false;
            }
        }
    }

    fn body_bounds(rect: Rect) -> (i32, i32) {
        let body_x = rect.x + SIDEBAR_W + 24;
        let body_w = (rect.w - SIDEBAR_W - 48).max(320);
        (body_x, body_w)
    }

    fn draw_group_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, theme: &Theme) {
        crate::widgets::draw_card(canvas, Rect::new(x, y, w, h), 10, theme);
    }

    fn draw_row_divider(canvas: &mut Canvas, x: i32, y: i32, w: i32, theme: &Theme) {
        canvas.fill_rect(x + 14, y, w - 28, 1, theme.divider);
    }

    fn draw_section_hdr(canvas: &mut Canvas, x: i32, y: i32, title: &str, theme: &Theme) {
        draw_text(canvas, x + 6, y, title, FontStyle::Ui12, theme.text_secondary);
    }

    fn draw_switch(canvas: &mut Canvas, x: i32, y: i32, on: bool, theme: &Theme) {
        crate::widgets::draw_toggle(canvas, x, y, on, theme);
    }

    fn draw_segmented(
        canvas: &mut Canvas,
        r: Rect,
        labels: &[&str],
        active_idx: usize,
        theme: &Theme,
    ) {
        crate::widgets::draw_segmented(canvas, r, labels, active_idx, theme);
    }

    fn draw_pill_btn(canvas: &mut Canvas, r: Rect, label: &str, active: bool, theme: &Theme) {
        crate::widgets::draw_button(
            canvas,
            r,
            label,
            if active {
                crate::widgets::ButtonStyle::Primary
            } else {
                crate::widgets::ButtonStyle::Secondary
            },
            false,
            theme,
        );
    }

    fn draw_input_box(
        &self,
        canvas: &mut Canvas,
        r: Rect,
        text: &str,
        placeholder: &str,
        masked: bool,
        focused: bool,
        theme: &Theme,
        ctx: &AppContext,
    ) {
        let bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(24, 26, 33)
        } else {
            Color::rgb(252, 253, 255)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, if focused { theme.accent } else { theme.divider });

        let tx = r.x + 10;
        let ty = r.y + (r.h - 14) / 2;
        let avail = (r.w - 20).max(20);
        if text.is_empty() {
            draw_text_clipped(canvas, tx, ty, avail, placeholder, FontStyle::Ui12, theme.text_muted);
            if focused && ctx.cursor_blink_on {
                canvas.fill_rect(tx, r.y + 6, crate::widgets::caret_w(), r.h - 12, theme.accent);
            }
        } else {
            let mut shown = if masked {
                "•".repeat(text.chars().count())
            } else {
                String::from(text)
            };
            // While typing, keep the end of a long value visible (like a real text field).
            if focused {
                while measure_text(&shown, FontStyle::Ui12).0 > avail - 4 && shown.chars().count() > 1 {
                    shown.remove(0);
                }
            }
            draw_text_clipped(canvas, tx, ty, avail - 4, &shown, FontStyle::Ui12, theme.text_primary);
            if focused && ctx.cursor_blink_on {
                let tw = measure_text(&shown, FontStyle::Ui12).0.min(avail - 4);
                canvas.fill_rect(tx + tw + 1, r.y + 6, crate::widgets::caret_w(), r.h - 12, theme.accent);
            }
        }
    }

    fn draw_slider(canvas: &mut Canvas, r: Rect, val: u8, min_val: u8, max_val: u8, theme: &Theme) {
        let track_y = r.y + r.h / 2 - 2;
        let track_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(62, 66, 78)
        } else {
            Color::rgb(212, 218, 228)
        };
        fill_rounded_rect(canvas, r.x, track_y, r.w, 4, 2, track_bg);
        let span = (max_val - min_val).max(1) as i32;
        let clamped = val.clamp(min_val, (max_val).max(min_val)) as i32;
        let fill_w = (((clamped - min_val as i32) * r.w) / span).clamp(4, (r.w).max(4));
        fill_rounded_rect(canvas, r.x, track_y, fill_w, 4, 2, theme.accent);
        let knob_x = (r.x + fill_w).clamp(r.x + 8, (r.right() - 8).max(r.x + 8));
        fill_circle_aa(canvas, knob_x + 1, r.y + r.h / 2 + 1, 8, Color::rgba(0, 0, 0, 50));
        fill_circle_aa(canvas, knob_x, r.y + r.h / 2, 7, Color::WHITE);
    }

    fn draw_sidebar_icon(canvas: &mut Canvas, x: i32, y: i32, tab: SettingsTab) {
        let bg = match tab {
            SettingsTab::Account => Color::rgb(0, 113, 227),
            SettingsTab::Network => Color::rgb(10, 132, 255),
            SettingsTab::Bluetooth => Color::rgb(88, 86, 214),
            SettingsTab::Appearance => Color::rgb(168, 85, 247),
            SettingsTab::Wallpaper => Color::rgb(50, 173, 230),
            SettingsTab::Display => Color::rgb(0, 122, 255),
            SettingsTab::Sound => Color::rgb(255, 45, 85),
            SettingsTab::Language => Color::rgb(122, 128, 142),
            SettingsTab::Security => Color::rgb(48, 209, 88),
            SettingsTab::System => Color::rgb(96, 102, 118),
            SettingsTab::Accessibility => Color::rgb(0, 122, 255),
            SettingsTab::Input => Color::rgb(142, 142, 147),
            SettingsTab::Sharing => Color::rgb(30, 140, 255),
            SettingsTab::Desktop => Color::rgb(255, 149, 0),
            SettingsTab::Storage => Color::rgb(52, 170, 160),
            SettingsTab::Update => Color::rgb(94, 92, 230),
            SettingsTab::Ai => Color::rgb(139, 92, 246),
        };
        fill_rounded_rect(canvas, x, y, 20, 20, 5, bg);
        let cx = x + 10;
        let cy = y + 10;
        match tab {
            SettingsTab::Account => {
                fill_circle_aa(canvas, cx, cy - 3, 3, Color::WHITE);
                fill_rounded_rect(canvas, x + 5, y + 11, 10, 5, 3, Color::WHITE);
            }
            SettingsTab::Network => draw_wifi_icon(canvas, cx, cy, true, Color::WHITE),
            SettingsTab::Bluetooth => draw_bluetooth_icon(canvas, cx, cy, true, Color::WHITE),
            SettingsTab::Appearance => {
                fill_circle_aa(canvas, cx, cy, 6, Color::rgba(255, 255, 255, 220));
                fill_circle_aa(canvas, cx + 2, cy, 4, bg);
            }
            SettingsTab::Wallpaper => {
                fill_rounded_rect(canvas, x + 4, y + 5, 12, 10, 2, Color::WHITE);
                fill_circle_aa(canvas, x + 13, y + 8, 2, bg);
            }
            SettingsTab::Display => {
                fill_circle_aa(canvas, cx, cy, 4, Color::WHITE);
                stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 6 * 16, 10, Color::rgba(255, 255, 255, 190));
            }
            SettingsTab::Sound => draw_volume_icon(canvas, cx - 2, cy, 80, false, Color::WHITE),
            SettingsTab::Language => {
                stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 5 * 16 + 8, 12, Color::WHITE);
                canvas.fill_rect(x + 5, cy, 10, 1, Color::WHITE);
                canvas.fill_rect(cx, y + 5, 1, 10, Color::WHITE);
            }
            SettingsTab::Security => {
                fill_rounded_rect(canvas, x + 6, y + 9, 8, 7, 2, Color::WHITE);
                stroke_rounded_rect(canvas, x + 7, y + 4, 6, 7, 3, Color::WHITE);
            }
            SettingsTab::System => {
                fill_circle_aa(canvas, cx, cy, 5, Color::WHITE);
                fill_circle_aa(canvas, cx, cy, 2, bg);
            }
            SettingsTab::Accessibility => {
                // Figura humana con los brazos abiertos.
                fill_circle_aa(canvas, cx, y + 5, 2, Color::WHITE);
                canvas.fill_rect(x + 4, y + 8, 12, 2, Color::WHITE);
                canvas.fill_rect(cx - 1, y + 9, 3, 5, Color::WHITE);
                draw_line_aa(canvas, cx, y + 13, cx - 3, y + 17, 20, Color::WHITE);
                draw_line_aa(canvas, cx, y + 13, cx + 3, y + 17, 20, Color::WHITE);
            }
            SettingsTab::Input => {
                stroke_rounded_rect(canvas, x + 6, y + 3, 8, 14, 4, Color::WHITE);
                canvas.fill_rect(cx, y + 5, 1, 4, Color::WHITE);
            }
            SettingsTab::Sharing => {
                for r in [3, 6] {
                    stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, r * 16, 10, Color::WHITE);
                }
                fill_circle_aa(canvas, cx, cy, 1, Color::WHITE);
            }
            SettingsTab::Desktop => {
                fill_rounded_rect(canvas, x + 4, y + 5, 12, 10, 2, Color::WHITE);
                canvas.fill_rect(x + 4, y + 7, 12, 1, bg);
                canvas.fill_rect(x + 8, y + 15, 4, 2, Color::WHITE);
            }
            SettingsTab::Storage => {
                fill_rounded_rect(canvas, x + 4, y + 5, 12, 4, 2, Color::WHITE);
                fill_rounded_rect(canvas, x + 4, y + 11, 12, 4, 2, Color::WHITE);
                fill_circle_aa(canvas, x + 13, y + 7, 1, bg);
                fill_circle_aa(canvas, x + 13, y + 13, 1, bg);
            }
            SettingsTab::Ai => Self::draw_ai_star(canvas, cx, cy, 6, Color::WHITE),
            SettingsTab::Update => {
                // Flecha que baja a una bandeja.
                canvas.fill_rect(cx - 1, y + 4, 2, 8, Color::WHITE);
                draw_line_aa(canvas, cx - 4, y + 8, cx, y + 12, 26, Color::WHITE);
                draw_line_aa(canvas, cx + 4, y + 8, cx, y + 12, 26, Color::WHITE);
                fill_rounded_rect(canvas, x + 5, y + 14, 10, 2, 1, Color::WHITE);
            }
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let p = prefs::snapshot();
        let lang = ctx.lang;

        // Translucent-styled Apple sidebar
        crate::widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, SIDEBAR_W, rect.h), theme);
        let right_bg = if theme.mode == ThemeMode::Dark {
            theme.window_bg
        } else {
            Color::rgb(244, 245, 248)
        };
        canvas.fill_rect(rect.x + SIDEBAR_W + 1, rect.y, rect.w - SIDEBAR_W - 1, rect.h, right_bg);

        // Search input at top of sidebar
        let search_r = Rect::new(rect.x + 12, rect.y + 12, SIDEBAR_W - 24, 28);
        let s_bg = if theme.mode == ThemeMode::Dark {
            Color::rgba(255, 255, 255, 16)
        } else {
            Color::rgb(228, 232, 238)
        };
        fill_rounded_rect(canvas, search_r.x, search_r.y, search_r.w, search_r.h, 8, s_bg);
        if self.focus_field == 8 {
            stroke_rounded_rect(canvas, search_r.x, search_r.y, search_r.w, search_r.h, 8, theme.accent);
        }
        stroke_circle_subpixel(canvas, (search_r.x + 14) * 16, (search_r.y + 13) * 16, 4 * 16, 12, theme.text_muted);
        draw_line_aa(canvas, search_r.x + 17, search_r.y + 16, search_r.x + 20, search_r.y + 19, 12, theme.text_muted);
        if self.search_query.is_empty() {
            draw_text_clipped(
                canvas,
                search_r.x + 26,
                search_r.y + 7,
                search_r.w - 34,
                i18n::tr(lang, "Buscar", "Search", "Cerca"),
                FontStyle::Ui12,
                theme.text_muted,
            );
            if self.focus_field == 8 && ctx.cursor_blink_on {
                canvas.fill_rect(search_r.x + 26, search_r.y + 6, 2, 16, theme.accent);
            }
        } else {
            draw_text_clipped(
                canvas,
                search_r.x + 26,
                search_r.y + 7,
                search_r.w - 34,
                &self.search_query,
                FontStyle::Ui12,
                theme.text_primary,
            );
            if self.focus_field == 8 && ctx.cursor_blink_on {
                let tw = measure_text(&self.search_query, FontStyle::Ui12).0.min(search_r.w - 36);
                canvas.fill_rect(search_r.x + 26 + tw + 1, search_r.y + 6, 2, 16, theme.accent);
            }
        }

        // Tarjeta de OrbytAccount arriba de la barra lateral (como el ID de Apple en macOS)
        if self.search_query.trim().is_empty() {
            let card = Self::account_card_rect(rect);
            let selected = self.tab == SettingsTab::Account;
            if selected {
                crate::liquidkit::select(canvas, "settings.sidebar", crate::liquidkit::id_of("__account"), orbyt_gfx::Rect::new(card.x, card.y, card.w, card.h), 9, theme.accent);
            }
            let prof = account::profile();
            let av_cx = card.x + 22;
            let av_cy = card.y + card.h / 2;
            let (line1, line2): (String, String) = match &prof {
                Some(pr) => (
                    if pr.name.is_empty() { pr.email.clone() } else { pr.name.clone() },
                    if account::signed_in() {
                        String::from("OrbytAccount")
                    } else {
                        String::from(i18n::tr(lang, "Sesión caducada", "Session expired", "Sessió caducada"))
                    },
                ),
                None => (
                    String::from(i18n::tr(lang, "Iniciar sesión", "Sign In", "Inicia sessió")),
                    String::from(i18n::tr(lang, "Con tu OrbytAccount", "With your OrbytAccount", "Amb el teu OrbytAccount")),
                ),
            };
            match &prof {
                Some(_) if account::draw_photo(canvas, av_cx, av_cy, 18) => {}
                Some(pr) => {
                    fill_circle_aa(canvas, av_cx, av_cy, 18, if selected { Color::rgba(255, 255, 255, 60) } else { theme.accent });
                    let mut ibuf = [0u8; 4];
                    let istr = pr.initial().encode_utf8(&mut ibuf);
                    let iw = measure_text(istr, FontStyle::Ui14Bold).0;
                    draw_text(canvas, av_cx - iw / 2, av_cy - 8, istr, FontStyle::Ui14Bold, Color::WHITE);
                }
                None => {
                    let disc = if selected { Color::rgba(255, 255, 255, 60) } else if theme.mode == ThemeMode::Dark { Color::rgb(72, 76, 90) } else { Color::rgb(196, 202, 212) };
                    fill_circle_aa(canvas, av_cx, av_cy, 18, disc);
                    fill_circle_aa(canvas, av_cx, av_cy - 5, 6, Color::WHITE);
                    fill_rounded_rect(canvas, av_cx - 10, av_cy + 3, 20, 9, 5, Color::WHITE);
                }
            }
            let fg1 = if selected { Color::WHITE } else { theme.text_primary };
            let fg2 = if selected { Color::rgba(255, 255, 255, 210) } else if prof.is_some() && !account::signed_in() { Color::rgb(245, 158, 11) } else { theme.text_secondary };
            draw_text_clipped(canvas, card.x + 48, card.y + 9, card.w - 56, &line1, FontStyle::Ui14Bold, fg1);
            draw_text_clipped(canvas, card.x + 48, card.y + 28, card.w - 56, &line2, FontStyle::Ui12, fg2);
        }

        // Sidebar tabs with 20x20 colorful squircle icons
        let side_vp = self.side_viewport(rect);
        canvas.push_clip(side_vp);
        for (tab, row_r, sep_y) in self.sidebar_row_rects(rect, lang) {
            if let Some(sy) = sep_y {
                canvas.fill_rect(rect.x + 14, sy, SIDEBAR_W - 28, 1, theme.divider);
            }
            if row_r.bottom() <= side_vp.y || row_r.y >= side_vp.bottom() {
                continue;
            }
            let selected = self.tab == tab;
            if selected {
                crate::liquidkit::select(canvas, "settings.sidebar", tab as u64, orbyt_gfx::Rect::new(row_r.x, row_r.y, row_r.w, row_r.h), 7, theme.accent);
            }
            Self::draw_sidebar_icon(canvas, row_r.x + 8, row_r.y + (row_r.h - 20) / 2, tab);
            let fg = if selected { Color::WHITE } else { theme.text_primary };
            draw_text_clipped(
                canvas,
                row_r.x + 36,
                row_r.y + (row_r.h - 16) / 2,
                row_r.w - 42,
                Self::tab_label(tab, lang),
                FontStyle::Ui14,
                fg,
            );
        }

        let side_max = self.side_max_scroll(rect, lang);
        if side_max > 0 {
            let thumb_h = (side_vp.h * side_vp.h / (side_vp.h + side_max)).clamp(24, side_vp.h.max(24));
            let thumb_y = side_vp.y + self.side_scroll.get() * (side_vp.h - thumb_h) / side_max;
            fill_rounded_rect(canvas, side_vp.right() - 4, thumb_y, 4, thumb_h, 2, theme.text_muted.with_alpha(120));
        }
        canvas.pop_clip();

        // Right scrollable pane
        let right_vp = Rect::new(rect.x + SIDEBAR_W + 1, rect.y, rect.w - SIDEBAR_W - 1, rect.h);
        canvas.push_clip(right_vp);
        let (bx, bw) = Self::body_bounds(rect);
        let top = rect.y + 18 - self.scroll_y;
        self.acc_hits.borrow_mut().clear();
        self.sec_hits.borrow_mut().clear();
        self.cv_hits.borrow_mut().clear();
        self.x_hits.borrow_mut().clear();
        let content_end = match self.tab {
            SettingsTab::Account => self.render_account(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Network => self.render_network(canvas, top, bx, bw, theme, &p, ctx, lang),
            SettingsTab::Bluetooth => self.render_bluetooth(canvas, top, bx, bw, theme, &p, lang),
            SettingsTab::Appearance => self.render_appearance(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Wallpaper => self.render_wallpaper(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Display => self.render_display(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Sound => self.render_sound(canvas, top, bx, bw, theme, lang),
            SettingsTab::Language => self.render_language(canvas, top, bx, bw, theme, ctx, &p, lang),
            SettingsTab::Security => self.render_security(canvas, top, bx, bw, theme, ctx, &p, lang),
            SettingsTab::System => self.render_system(canvas, top, bx, bw, theme, ctx, &p, lang),
            SettingsTab::Accessibility => self.render_accessibility(canvas, top, bx, bw, theme, lang),
            SettingsTab::Input => self.render_input(canvas, top, bx, bw, theme, lang),
            SettingsTab::Sharing => self.render_sharing(canvas, top, bx, bw, theme, lang),
            SettingsTab::Desktop => self.render_desktop(canvas, top, bx, bw, theme, lang),
            SettingsTab::Storage => self.render_storage(canvas, top, bx, bw, theme, lang),
            SettingsTab::Update => self.render_update(canvas, top, bx, bw, theme, lang),
            SettingsTab::Ai => self.render_ai(canvas, top, bx, bw, theme, lang),
        };
        let total_h = (content_end - top) + 34;
        let max_s = (total_h - rect.h).max(0);
        self.max_scroll.set(max_s);
        if max_s > 0 && rect.h > 40 {
            let track_h = rect.h - 16;
            let thumb_h = ((rect.h * track_h) / total_h.max(1)).clamp(28, (track_h).max(28));
            let thumb_y = rect.y + 8 + ((self.scroll_y.min(max_s) * (track_h - thumb_h)) / max_s.max(1));
            fill_rounded_rect(canvas, rect.right() - 8, thumb_y, 5, thumb_h, 2, theme.text_muted.with_alpha(120));
        }
        canvas.pop_clip();

        if self.acc_busy.is_some() {
            self.acc_busy_drawn.set(true);
        }
        if self.cv_busy.is_some() {
            self.cv_busy_drawn.set(true);
        }

        // PassKit modal on top
        if self.format_pass_modal {
            canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(0, 0, 0, 150));
            let (m, input_r, cancel_r, ok_r) = Self::format_pass_rects(rect);
            let danger_col = Color::rgb(239, 68, 68);
            draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 120);
            fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
            fill_rounded_rect(canvas, m.x + 1, m.y + 1, m.w - 2, 82, 12, danger_col.with_alpha(26));
            canvas.fill_rect(m.x + 1, m.y + 83, m.w - 2, 1, theme.divider);
            stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, danger_col.with_alpha(190));

            draw_passkit_icon(canvas, m.x + 16, m.y + 18, 48, false);
            let tx = m.x + 76;
            let tw = (m.right() - tx - 14).max(70);
            let badge_txt = "PassKit • Formatear OrbytOS";
            let bw_b = measure_text(badge_txt, FontStyle::Ui12).0 + 14;
            fill_rounded_rect(canvas, tx, m.y + 15, bw_b, 18, 5, danger_col.with_alpha(45));
            draw_text(canvas, tx + 7, m.y + 17, badge_txt, FontStyle::Ui12, danger_col);
            draw_text_clipped(canvas, tx, m.y + 38, tw, "Confirmar formateo", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, tx, m.y + 59, tw, "Introduce tu contraseña para borrar todo", FontStyle::Ui12, theme.text_secondary);

            self.draw_input_box(canvas, input_r, &self.format_pass_input, "Contraseña de usuario...", true, true, theme, ctx);
            if let Some(err) = self.format_pass_err {
                draw_text_clipped(canvas, m.x + 16, input_r.bottom() + 6, m.w - 32, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }
            Self::draw_pill_btn(canvas, cancel_r, "Cancelar", false, theme);
            fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 7, Color::rgb(220, 38, 38));
            let ow = measure_text("Formatear", FontStyle::Ui12).0;
            draw_text(canvas, ok_r.x + (ok_r.w - ow) / 2, ok_r.y + 7, "Formatear", FontStyle::Ui12, Color::WHITE);
        }
    }

    fn draw_pane_header(canvas: &mut Canvas, bx: i32, bw: i32, top: i32, title: &str, sub: &str, theme: &Theme) -> i32 {
        draw_text(canvas, bx, top, title, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, bx, top + 22, bw, sub, FontStyle::Ui12, theme.text_secondary);
        top + 48
    }

    /// The networks in sight, with the box for the password under the one chosen.
    #[allow(clippy::too_many_arguments)]
    fn render_wifi_list(&self, canvas: &mut Canvas, mut y: i32, bx: i32, bw: i32, theme: &Theme, st: &orbyt_kernel::net::wifi::State, ctx: &AppContext, lang: Language) -> i32 {
        use orbyt_kernel::net::wifi::mlme::Security;
        const ROW: i32 = 44;
        const BOX: i32 = 40;
        Self::draw_section_hdr(canvas, bx, y + 4, i18n::tr(lang, "REDES", "NETWORKS", "XARXES"), theme);
        let label = if st.searching { i18n::tr(lang, "Buscando…", "Searching…", "Cercant…") } else { i18n::tr(lang, "Buscar", "Search", "Cerca") };
        let r = Rect::new(bx + bw - 96, y - 4, 96, 24);
        Self::draw_pill_btn(canvas, r, label, !st.searching, theme);
        self.x_hits.borrow_mut().push((r, XHit::WifiSearch));
        y += 26;
        let mut list: Vec<_> = st.networks.iter().collect();
        // The one in use first, then the known ones; the rest stay by signal.
        list.sort_by_key(|n| (st.connected.as_ref() != Some(&n.name), !n.saved));
        list.truncate(24);
        // The last row is for a network that hides its name.
        let chosen = |i: usize| match &self.wifi_sel {
            Some(s) => list.get(i).map_or(s.is_empty(), |n| n.name == *s),
            None => false,
        };
        let h: i32 = (0..=list.len()).map(|i| ROW + if !chosen(i) { 0 } else if i == list.len() { 2 * BOX } else { BOX }).sum();
        Self::draw_group_box(canvas, bx, y, bw, h, theme);
        let mut hits = self.x_hits.borrow_mut();
        let mut names = self.wifi_names.borrow_mut();
        names.clear();
        let mut ry = y;
        for i in 0..=list.len() {
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            let k = i as u8;
            let mut right = bx + bw - 12;
            let mut button = |canvas: &mut Canvas, w: i32, t: &str, main: bool, hit: XHit| {
                let r = Rect::new(right - w, ry + 9, w, 26);
                Self::draw_pill_btn(canvas, r, t, main, theme);
                hits.push((r, hit));
                right -= w + 8;
            };
            if let Some(n) = list.get(i) {
                names.push(n.name.clone());
                let here = st.connected.as_ref() == Some(&n.name);
                let going = st.connecting.as_ref() == Some(&n.name);
                let lit = if here { theme.accent } else { theme.text_primary };
                for b in 0..4 {
                    let bh = 4 + b * 4;
                    canvas.fill_rect(bx + 16 + b * 5, ry + 30 - bh, 3, bh, if (b as u8) < n.bars { lit } else { theme.divider });
                }
                let mut sub = String::from(match n.security {
                    _ if here => i18n::tr(lang, "Conectado", "Connected", "Connectat"),
                    _ if going => i18n::tr(lang, "Conectando…", "Connecting…", "Connectant…"),
                    Security::Open => i18n::tr(lang, "Abierta, sin contraseña", "Open, no password", "Oberta, sense contrasenya"),
                    Security::Wpa2 => i18n::tr(lang, "Con contraseña", "Password needed", "Amb contrasenya"),
                    Security::Wpa3 => i18n::tr(lang, "Solo WPA3: todavía no compatible", "WPA3 only: not supported yet", "Només WPA3: encara no compatible"),
                    Security::Other => i18n::tr(lang, "Seguridad no compatible", "Unsupported security", "Seguretat no compatible"),
                });
                if n.fast {
                    sub.push_str(" · 5 GHz");
                }
                if n.saved {
                    button(canvas, 80, i18n::tr(lang, "Olvidar", "Forget", "Oblida"), false, XHit::WifiForget(k));
                }
                if !here && !going && !chosen(i) && matches!(n.security, Security::Open | Security::Wpa2) {
                    button(canvas, 86, i18n::tr(lang, "Conectar", "Connect", "Connecta"), true, XHit::WifiPick(k));
                }
                draw_text_clipped(canvas, bx + 46, ry + 6, right - bx - 54, &n.name, FontStyle::Ui14, theme.text_primary);
                draw_text_clipped(canvas, bx + 46, ry + 25, right - bx - 54, &sub, FontStyle::Ui12, if here { theme.accent } else { theme.text_secondary });
            } else {
                draw_text(canvas, bx + 46, ry + 14, i18n::tr(lang, "Otra red…", "Other network…", "Una altra xarxa…"), FontStyle::Ui14, theme.text_primary);
                if !chosen(i) {
                    button(canvas, 86, i18n::tr(lang, "Escribir", "Enter", "Escriu"), false, XHit::WifiOther);
                }
            }
            ry += ROW;
            if !chosen(i) {
                continue;
            }
            if i == list.len() {
                let r = Rect::new(bx + 46, ry + 2, bw - 62, 28);
                self.draw_input_box(canvas, r, &self.wifi_ssid_input, i18n::tr(lang, "Nombre de la red", "Network name", "Nom de la xarxa"), false, self.focus_field == 1, theme, ctx);
                hits.push((r, XHit::WifiField(1)));
                ry += BOX;
            }
            let r = Rect::new(bx + 46, ry + 2, bw - 160, 28);
            self.draw_input_box(canvas, r, &self.wifi_pass_input, i18n::tr(lang, "Contraseña", "Password", "Contrasenya"), true, self.focus_field == 2, theme, ctx);
            hits.push((r, XHit::WifiField(2)));
            let r = Rect::new(bx + bw - 102, ry + 3, 90, 26);
            Self::draw_pill_btn(canvas, r, i18n::tr(lang, "Entrar", "Join", "Entra"), true, theme);
            hits.push((r, XHit::WifiJoin));
            ry += BOX;
        }
        y + h + 16
    }

    /// Joins the network chosen with what has been typed.
    fn wifi_join(&mut self) {
        let Some(sel) = self.wifi_sel.clone() else { return };
        let other = sel.is_empty();
        let name = if other { self.wifi_ssid_input.clone() } else { sel };
        // A hidden network may be open; one that asks for a password needs eight letters.
        let n = self.wifi_pass_input.len();
        if name.is_empty() || (n < 8 && !(other && n == 0)) {
            self.focus_field = if name.is_empty() { 1 } else { 2 };
            return;
        }
        prefs::connect_wifi(&name, &self.wifi_pass_input);
        self.wifi_pass_input.clear();
        self.wifi_sel = None;
        self.focus_field = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn render_network(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, p: &SystemPrefs, ctx: &AppContext, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Wi-Fi y Red", "Wi-Fi & Network", "Wi-Fi i Xarxa"),
            i18n::tr(lang, "Adaptadores reales detectados y conectividad de OrbytOS.", "Detected hardware adapters and OrbytOS network state.", "Adaptadors detectats i estat de xarxa d'OrbytOS."),
            theme,
        );

        let wifi_hw = crate::nethw::wireless_adapter();
        let st = orbyt_kernel::net::wifi::state();
        let on = p.wifi_enabled && !p.airplane_mode;
        let wifi_status = match &wifi_hw {
            _ if p.airplane_mode => String::from(i18n::tr(lang, "Modo Avión activo", "Airplane Mode on", "Mode avió actiu")),
            None => String::from(i18n::tr(lang, "Este equipo no tiene tarjeta Wi-Fi, o no se reconoce", "No Wi-Fi card found", "No s'ha trobat cap targeta Wi-Fi")),
            Some(a) if !a.driver => format!("{} · {}", a.name, i18n::tr(lang, "sin controlador todavía", "no driver yet", "sense controlador encara")),
            _ if !on => String::from(i18n::tr(lang, "Desactivado", "Off", "Desactivat")),
            Some(a) => match (&st.connected, &st.connecting) {
                (Some(n), _) => format!("{} {}", i18n::tr(lang, "Conectado a", "Connected to", "Connectat a"), n),
                (_, Some(n)) => format!("{} {}…", i18n::tr(lang, "Conectando a", "Connecting to", "Connectant a"), n),
                _ if st.ready => format!("{} · {}", a.name, i18n::tr(lang, "sin conectar", "not connected", "sense connectar")),
                _ => String::from(i18n::tr(lang, "Iniciando la tarjeta…", "Starting the card…", "Iniciant la targeta…")),
            },
        };

        Self::draw_group_box(canvas, bx, y, bw, 96, theme);
        draw_wifi_icon(canvas, bx + 20, y + 23, st.connected.is_some(), if st.ready { theme.accent } else { theme.text_muted });
        draw_text(canvas, bx + 38, y + 10, "Wi-Fi", FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, bx + 38, y + 28, bw - 110, &wifi_status, FontStyle::Ui12, theme.text_secondary);
        Self::draw_switch(canvas, bx + bw - 54, y + 14, on, theme);
        Self::draw_row_divider(canvas, bx, y + 48, bw, theme);
        draw_text(canvas, bx + 16, y + 58, i18n::tr(lang, "Modo Avión", "Airplane Mode", "Mode avió"), FontStyle::Ui14, theme.text_primary);
        draw_text_clipped(canvas, bx + 16, y + 75, bw - 110, i18n::tr(lang, "Desactiva comunicaciones inalámbricas", "Disable wireless radios", "Desactiva comunicacions sense fils"), FontStyle::Ui12, theme.text_secondary);
        Self::draw_switch(canvas, bx + bw - 54, y + 61, p.airplane_mode, theme);
        {
            let mut hits = self.x_hits.borrow_mut();
            hits.push((Rect::new(bx + bw - 64, y + 8, 60, 34), XHit::WifiSwitch));
            hits.push((Rect::new(bx + bw - 64, y + 54, 60, 34), XHit::Airplane));
        }
        y += 110;
        if let Some(m) = st.message.as_ref().filter(|_| on) {
            draw_text_clipped(canvas, bx + 4, y, bw - 8, m, FontStyle::Ui12, theme.text_primary);
            y += 24;
        }
        if on && st.ready {
            y = self.render_wifi_list(canvas, y, bx, bw, theme, &st, ctx, lang);
        }

        let wired = crate::nethw::wired_adapter();
        let (eth_status, eth_ok) = match &wired {
            Some(a) if a.driver && a.link_up && prefs::is_network_allowed() => (
                format!("{} · IP {}", a.name, crate::nethw::ip_string()),
                true,
            ),
            Some(a) if a.driver => (format!("{} · {}", a.name, i18n::tr(lang, "sin enlace", "no link", "sense enllaç")), false),
            Some(a) => (format!("{} · {}", a.name, i18n::tr(lang, "sin driver", "no driver", "sense driver")), false),
            None => (String::from(i18n::tr(lang, "Sin adaptador Ethernet", "No Ethernet adapter", "Sense adaptador Ethernet")), false),
        };
        Self::draw_section_hdr(canvas, bx, y, "ETHERNET & HARDWARE", theme);
        y += 20;
        let nic_dev = pci::devices()
            .into_iter()
            .find(|d| d.class_code == 0x02)
            .map(|d| format!("{} {:04x}:{:04x}", d.vendor_name(), d.vendor_id, d.device_id))
            .unwrap_or_else(|| String::from(i18n::tr(lang, "No detectado", "Not detected", "No detectat")));
        let cfg = orbyt_kernel::net::net_config();
        let ip_tag = if cfg.via_dhcp { " (DHCP)" } else { " (fallback)" };
        let ip_s = if eth_ok || st.connected.is_some() {
            format!(
                "{}{} · GW {}",
                orbyt_kernel::net::format_ip(cfg.ip),
                ip_tag,
                orbyt_kernel::net::format_ip(cfg.gateway)
            )
        } else {
            String::from("—")
        };
        Self::draw_group_box(canvas, bx, y, bw, 114, theme);
        let rows = [
            (i18n::tr(lang, "Estado", "Status", "Estat"), eth_status),
            (i18n::tr(lang, "Adaptador PCI", "PCI Adapter", "Adaptador PCI"), nic_dev),
            (i18n::tr(lang, "Dirección IPv4", "IPv4 Address", "Adreça IPv4"), ip_s),
        ];
        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = y + i as i32 * 38;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 11, k, FontStyle::Ui12, theme.text_secondary);
            draw_text_clipped(canvas, bx + 136, ry + 11, bw - 152, v, FontStyle::Ui12, if i == 0 && eth_ok { Color::rgb(48, 209, 88) } else { theme.text_primary });
        }
        y + 114
    }

    fn render_bluetooth(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, p: &SystemPrefs, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            "Bluetooth",
            i18n::tr(lang, "Auriculares, teclados y ratones sin cable.", "Wireless headphones, keyboards and mice.", "Auriculars, teclats i ratolins sense cable."),
            theme,
        );
        let st = orbyt_kernel::bt::state();
        let on = p.bt_enabled && !p.airplane_mode;
        let status = if !on {
            i18n::tr(lang, "Desactivado", "Off", "Desactivat")
        } else if st.ready {
            i18n::tr(lang, "Activado", "On", "Activat")
        } else if st.present {
            i18n::tr(lang, "Iniciando el chip…", "Starting the chip…", "Iniciant el xip…")
        } else {
            i18n::tr(lang, "Este equipo no tiene Bluetooth, o no se reconoce", "No Bluetooth found on this computer", "No s'ha trobat Bluetooth")
        };
        Self::draw_group_box(canvas, bx, y, bw, 54, theme);
        draw_bluetooth_icon(canvas, bx + 20, y + 26, st.ready, if st.ready { theme.accent } else { theme.text_muted });
        draw_text(canvas, bx + 38, y + 10, "Bluetooth", FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, bx + 38, y + 29, bw - 110, status, FontStyle::Ui12, theme.text_secondary);
        Self::draw_switch(canvas, bx + bw - 54, y + 17, on, theme);
        self.x_hits.borrow_mut().push((Rect::new(bx + bw - 64, y + 8, 60, 38), XHit::BtSwitch));
        y += 66;
        if let Some(n) = &st.passkey {
            Self::draw_group_box(canvas, bx, y, bw, 64, theme);
            draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Escribe esto en el teclado y pulsa Intro:", "Type this on the keyboard and press Enter:", "Escriu això al teclat i prem Intro:"), FontStyle::Ui12, theme.text_secondary);
            draw_text(canvas, bx + 16, y + 34, n, FontStyle::Ui14Bold, theme.accent);
            y += 76;
        }
        if let Some(m) = &st.message {
            draw_text_clipped(canvas, bx + 4, y, bw - 8, m, FontStyle::Ui12, theme.text_primary);
            y += 24;
        }
        if !st.ready {
            return y;
        }
        let what = |w| {
            use orbyt_kernel::bt::What;
            match w {
                What::Keyboard => i18n::tr(lang, "Teclado", "Keyboard", "Teclat"),
                What::Mouse => i18n::tr(lang, "Ratón", "Mouse", "Ratolí"),
                What::Gamepad => i18n::tr(lang, "Mando", "Gamepad", "Comandament"),
                What::Audio => i18n::tr(lang, "Audio", "Audio", "Àudio"),
                What::Phone => i18n::tr(lang, "Teléfono", "Phone", "Telèfon"),
                What::Computer => i18n::tr(lang, "Ordenador", "Computer", "Ordinador"),
                What::Other => i18n::tr(lang, "Dispositivo", "Device", "Dispositiu"),
            }
        };
        for paired in [true, false] {
            let list: Vec<_> = st.devices.iter().filter(|d| d.paired == paired).take(24).collect();
            if paired && list.is_empty() {
                continue;
            }
            let title = if paired {
                i18n::tr(lang, "MIS DISPOSITIVOS", "MY DEVICES", "ELS MEUS DISPOSITIUS")
            } else {
                i18n::tr(lang, "OTROS DISPOSITIVOS", "OTHER DEVICES", "ALTRES DISPOSITIUS")
            };
            Self::draw_section_hdr(canvas, bx, y + 4, title, theme);
            if !paired {
                let label = if st.searching {
                    i18n::tr(lang, "Buscando…", "Searching…", "Cercant…")
                } else {
                    i18n::tr(lang, "Buscar", "Search", "Cerca")
                };
                let r = Rect::new(bx + bw - 96, y - 4, 96, 24);
                Self::draw_pill_btn(canvas, r, label, !st.searching, theme);
                self.x_hits.borrow_mut().push((r, XHit::BtSearch));
            }
            y += 26;
            let h = (list.len() as i32 * 48).max(44);
            Self::draw_group_box(canvas, bx, y, bw, h, theme);
            if list.is_empty() {
                let t = i18n::tr(lang, "Pon el dispositivo en modo de emparejamiento y pulsa Buscar.", "Put the device in pairing mode and press Search.", "Posa el dispositiu en mode d'emparellament i prem Cerca.");
                draw_text_clipped(canvas, bx + 16, y + 15, bw - 32, t, FontStyle::Ui12, theme.text_secondary);
            }
            for (i, d) in list.iter().enumerate() {
                let ry = y + i as i32 * 48;
                if i > 0 {
                    Self::draw_row_divider(canvas, bx, ry, bw, theme);
                }
                let sub = if d.connecting {
                    String::from(i18n::tr(lang, "Conectando…", "Connecting…", "Connectant…"))
                } else if d.connected {
                    format!("{} · {}", what(d.what), i18n::tr(lang, "conectado", "connected", "connectat"))
                } else if !paired && !d.what.usable() {
                    format!("{} · {}", what(d.what), i18n::tr(lang, "todavía no compatible", "not supported yet", "encara no compatible"))
                } else {
                    String::from(what(d.what))
                };
                draw_text_clipped(canvas, bx + 16, ry + 8, bw - 220, &d.name, FontStyle::Ui14, theme.text_primary);
                draw_text_clipped(canvas, bx + 16, ry + 27, bw - 220, &sub, FontStyle::Ui12, if d.connected { theme.accent } else { theme.text_secondary });
                let mut hits = self.x_hits.borrow_mut();
                let mut right = bx + bw - 12;
                if paired {
                    let r = Rect::new(right - 80, ry + 11, 80, 26);
                    Self::draw_pill_btn(canvas, r, i18n::tr(lang, "Olvidar", "Forget", "Oblida"), false, theme);
                    hits.push((r, XHit::BtForget(d.addr)));
                    right -= 88;
                }
                if !d.connected && !d.connecting && (paired || d.what.usable()) {
                    let r = Rect::new(right - 86, ry + 11, 86, 26);
                    Self::draw_pill_btn(canvas, r, i18n::tr(lang, "Conectar", "Connect", "Connecta"), true, theme);
                    hits.push((r, XHit::BtConnect(d.addr)));
                }
            }
            y += h + 14;
        }
        y
    }

    fn render_appearance(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Apariencia", "Appearance", "Aparença"),
            i18n::tr(lang, "Estilo visual de ventanas, menús y color de énfasis.", "Visual style for windows, menus, and system accent.", "Estil visual per a finestres, menús i èmfasi."),
            theme,
        );

        let card_w = (bw - 18) / 2;
        let card_h = 94;
        Self::draw_group_box(canvas, bx, y, bw, card_h + 46, theme);
        for (i, &(mode, title, c_top, c_bot)) in [
            (ThemeMode::Dark, i18n::tr(lang, "Oscuro", "Dark", "Fosc"), Color::rgb(22, 26, 38), Color::rgb(38, 44, 62)),
            (ThemeMode::Light, i18n::tr(lang, "Claro", "Light", "Clar"), Color::rgb(235, 240, 248), Color::rgb(212, 220, 234)),
        ].iter().enumerate() {
            let cx = bx + 14 + i as i32 * (card_w - 6);
            let cw = card_w - 14;
            let cy = y + 14;
            fill_rounded_rect_vgradient(canvas, cx, cy, cw, card_h, 9, c_top, c_bot);
            let mini_bg = if mode == ThemeMode::Dark { Color::rgb(42, 46, 58) } else { Color::WHITE };
            fill_rounded_rect(canvas, cx + 16, cy + 16, cw - 32, 48, 6, mini_bg);
            fill_circle_aa(canvas, cx + 25, cy + 24, 3, Color::rgb(255, 95, 87));
            fill_circle_aa(canvas, cx + 34, cy + 24, 3, Color::rgb(254, 188, 46));
            fill_circle_aa(canvas, cx + 43, cy + 24, 3, Color::rgb(40, 200, 64));

            let active = ctx.theme_mode == mode;
            stroke_rounded_rect(canvas, cx, cy, cw, card_h, 9, if active { theme.accent } else { theme.divider });
            if active {
                stroke_rounded_rect(canvas, cx - 1, cy - 1, cw + 2, card_h + 2, 10, theme.accent);
            }
            let lw = measure_text(title, FontStyle::Ui14Bold).0;
            draw_text(canvas, cx + (cw - lw) / 2, cy + card_h + 8, title, FontStyle::Ui14Bold, if active { theme.accent } else { theme.text_primary });
        }
        y += card_h + 60;

        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "COLOR DE ÉNFASIS", "ACCENT COLOR", "COLOR D'ÈMFASI"), theme);
        y += 20;
        Self::draw_group_box(canvas, bx, y, bw, 76, theme);
        let step = ((bw - 40) / AccentColor::ALL.len().max(1) as i32).max(48);
        for (i, &acc) in AccentColor::ALL.iter().enumerate() {
            let cx = bx + 28 + i as i32 * step;
            let cy_c = y + 28;
            fill_circle_aa(canvas, cx, cy_c, 13, acc.color());
            if ctx.accent == acc {
                stroke_circle_subpixel(canvas, cx * 16 + 8, cy_c * 16 + 8, 16 * 16, 12, theme.text_primary);
            }
            let nm = acc.name_for(lang);
            let nw = measure_text(nm, FontStyle::Ui12).0;
            draw_text(canvas, cx - nw / 2, cy_c + 19, nm, FontStyle::Ui12, theme.text_secondary);
        }
        y + 76
    }

    fn render_wallpaper(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, lang: Language) -> i32 {
        let y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Fondo de pantalla", "Wallpaper", "Fons de pantalla"),
            i18n::tr(lang, "Fondos dinámicos renderizados en tiempo real por OrbytGFX.", "Procedural wallpapers rendered in real time by OrbytGFX.", "Fons procedurals renderitzats per OrbytGFX."),
            theme,
        );

        let card_w = (bw - 44) / 2;
        let card_h = 104;
        let rows = (WallpaperKind::ALL.len() as i32 + 1) / 2;
        Self::draw_group_box(canvas, bx, y, bw, rows * (card_h + 34) + 16, theme);
        for (i, &wk) in WallpaperKind::ALL.iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let cx = bx + 14 + col * (card_w + 16);
            let cy = y + 14 + row * (card_h + 34);

            let (c1, c2, dot) = match wk {
                WallpaperKind::ObsidianOrbit => (Color::rgb(10, 16, 30), Color::rgb(30, 62, 126), Color::rgb(82, 134, 232)),
                WallpaperKind::SequoiaDawn => (Color::rgb(22, 20, 44), Color::rgb(110, 56, 78), Color::rgb(212, 122, 134)),
                WallpaperKind::SilverMist => (Color::rgb(234, 240, 248), Color::rgb(196, 209, 228), Color::rgb(142, 174, 218)),
                WallpaperKind::DeepSpace => (Color::rgb(10, 12, 17), Color::rgb(24, 30, 42), Color::rgb(78, 102, 144)),
                WallpaperKind::Tide => (Color::rgb(120, 176, 250), Color::rgb(236, 120, 140), Color::rgb(122, 96, 232)),
                WallpaperKind::TideNight => (Color::rgb(12, 18, 46), Color::rgb(110, 40, 80), Color::rgb(60, 40, 130)),
            };
            fill_rounded_rect_vgradient(canvas, cx, cy, card_w, card_h, 9, c1, c2);
            fill_circle_aa(canvas, cx + card_w - 38, cy + 32, 22, dot.with_alpha(95));
            let active = ctx.wallpaper == wk;
            stroke_rounded_rect(canvas, cx, cy, card_w, card_h, 9, if active { theme.accent } else { theme.divider });
            if active {
                stroke_rounded_rect(canvas, cx - 1, cy - 1, card_w + 2, card_h + 2, 10, theme.accent);
            }
            draw_text_clipped(canvas, cx + 4, cy + card_h + 6, card_w - 8, wk.name(), FontStyle::Ui12, if active { theme.accent } else { theme.text_primary });
        }
        y + rows * (card_h + 34) + 16
    }

    fn render_display(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Pantalla y Brillo", "Display & Brightness", "Pantalla i Brillantor"),
            i18n::tr(lang, "Luminosidad, filtro nocturno y bloqueo automático.", "Brightness, Night Shift tint, and auto-lock timeout.", "Brillantor, Night Shift i bloqueig automàtic."),
            theme,
        );
        let p = prefs::snapshot();

        Self::draw_group_box(canvas, bx, y, bw, 118, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Brillo", "Brightness", "Brillantor"), FontStyle::Ui14, theme.text_primary);
        draw_text(canvas, bx + bw - 144, y + 13, &format!("{}%", p.brightness), FontStyle::Ui12, theme.text_secondary);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 92, y + 9, 34, 24), "-", false, theme);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 50, y + 9, 34, 24), "+", false, theme);
        Self::draw_slider(canvas, Rect::new(bx + 16, y + 44, bw - 32, 18), p.brightness, 30, 100, theme);
        Self::draw_row_divider(canvas, bx, y + 72, bw, theme);
        draw_text(canvas, bx + 16, y + 86, "Night Shift", FontStyle::Ui14, theme.text_primary);
        Self::draw_switch(canvas, bx + bw - 54, y + 84, p.night_shift, theme);
        y += 132;

        Self::draw_group_box(canvas, bx, y, bw, 126, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Bloqueo automático", "Auto-lock", "Bloqueig automàtic"), FontStyle::Ui14, theme.text_primary);
        let opts: [(&str, u16); 4] = [
            (i18n::tr(lang, "Nunca", "Never", "Mai"), 0),
            ("2 min", 2),
            ("5 min", 5),
            ("15 min", 15),
        ];
        let seg_idx = opts.iter().position(|&(_, m)| m == p.auto_lock_mins).unwrap_or(0);
        let labels = [opts[0].0, opts[1].0, opts[2].0, opts[3].0];
        Self::draw_segmented(canvas, Rect::new(bx + bw - 266, y + 8, 250, 26), &labels, seg_idx, theme);
        Self::draw_row_divider(canvas, bx, y + 44, bw, theme);
        draw_text(canvas, bx + 16, y + 56, i18n::tr(lang, "Resolución", "Resolution", "Resolució"), FontStyle::Ui12, theme.text_secondary);
        draw_text(canvas, bx + bw - 140, y + 56, &format!("{} × {} px", ctx.fb_width, ctx.fb_height), FontStyle::Ui12, theme.text_primary);
        Self::draw_row_divider(canvas, bx, y + 84, bw, theme);
        draw_text(canvas, bx + 16, y + 96, i18n::tr(lang, "Profundidad de color", "Color Depth", "Color"), FontStyle::Ui12, theme.text_secondary);
        draw_text(canvas, bx + bw - 140, y + 96, "32bpp sRGB GOP", FontStyle::Ui12, theme.text_primary);
        y + 126
    }

    fn render_sound(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Sonido y Audio", "Sound & Audio", "So i Àudio"),
            i18n::tr(lang, "Volumen principal, alertas del sistema y salida de hardware.", "Master volume, alert sounds, and audio hardware.", "Volum principal, alertes i sortida de maquinari."),
            theme,
        );
        let p = prefs::snapshot();

        Self::draw_group_box(canvas, bx, y, bw, 206, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Volumen de salida", "Output Volume", "Volum de sortida"), FontStyle::Ui14, theme.text_primary);
        let vol_lbl = if p.muted { String::from("0%") } else { format!("{}%", p.volume) };
        draw_text(canvas, bx + bw - 144, y + 13, &vol_lbl, FontStyle::Ui12, theme.text_secondary);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 92, y + 9, 34, 24), "-", false, theme);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 50, y + 9, 34, 24), "+", false, theme);
        Self::draw_slider(canvas, Rect::new(bx + 16, y + 44, bw - 32, 18), if p.muted { 0 } else { p.volume }, 0, 100, theme);

        Self::draw_row_divider(canvas, bx, y + 72, bw, theme);
        draw_text(canvas, bx + 16, y + 86, i18n::tr(lang, "Silenciar todo el audio", "Mute all audio", "Silencia tot l'àudio"), FontStyle::Ui14, theme.text_primary);
        Self::draw_switch(canvas, bx + bw - 54, y + 84, p.muted, theme);

        Self::draw_row_divider(canvas, bx, y + 116, bw, theme);
        draw_text(canvas, bx + 16, y + 130, i18n::tr(lang, "Sonidos del sistema", "System alert sounds", "Sons del sistema"), FontStyle::Ui14, theme.text_primary);
        Self::draw_switch(canvas, bx + bw - 54, y + 128, p.alert_sounds, theme);

        Self::draw_row_divider(canvas, bx, y + 160, bw, theme);
        draw_text(canvas, bx + 16, y + 174, i18n::tr(lang, "No molestar (Notificaciones)", "Do Not Disturb (Notifications)", "No molestar (Notificacions)"), FontStyle::Ui14, theme.text_primary);
        Self::draw_switch(canvas, bx + bw - 54, y + 172, crate::notifications::is_dnd(), theme);
        y += 220;

        let audio_pci = pci::devices()
            .into_iter()
            .find(|d| d.class_code == 0x04)
            .map(|d| format!("{} {:04x}:{:04x}", d.vendor_name(), d.vendor_id, d.device_id))
            .unwrap_or_else(|| String::from("PC Speaker Intel 8254 PIT (0x61)"));
        Self::draw_group_box(canvas, bx, y, bw, 86, theme);
        let test_btn = Rect::new(bx + 16, y + 10, 136, 26);
        Self::draw_pill_btn(canvas, test_btn, i18n::tr(lang, "Probar sonido", "Test Sound", "Prova de so"), true, theme);
        if !self.sound_feedback.is_empty() {
            draw_text_clipped(canvas, test_btn.right() + 12, y + 16, bw - 172, self.sound_feedback, FontStyle::Ui12, theme.text_secondary);
        }
        Self::draw_row_divider(canvas, bx, y + 46, bw, theme);
        draw_text(canvas, bx + 16, y + 58, i18n::tr(lang, "Dispositivo", "Output Device", "Dispositiu"), FontStyle::Ui12, theme.text_secondary);
        draw_text_clipped(canvas, bx + 116, y + 58, bw - 132, &audio_pci, FontStyle::Ui12, theme.text_primary);
        y + 86
    }

    #[allow(clippy::too_many_arguments)]
    fn render_language(
        &self,
        canvas: &mut Canvas,
        top: i32,
        bx: i32,
        bw: i32,
        theme: &Theme,
        ctx: &AppContext,
        p: &SystemPrefs,
        lang: Language,
    ) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "General e Idioma", "General & Language", "General i Idioma"),
            i18n::tr(lang, "Idioma, país, reloj, teclado y barra de menú.", "Language, region, clock, keyboard, and menu bar.", "Idioma, país, rellotge, teclat i barra de menú."),
            theme,
        );

        // Card 1: Language + RionAI Menu Bar switch
        Self::draw_group_box(canvas, bx, y, bw, 134, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Idioma principal", "Primary Language", "Idioma principal"), FontStyle::Ui14, theme.text_primary);
        let lw = (bw - 44) / 3;
        for (i, &l) in Language::ALL.iter().enumerate() {
            Self::draw_pill_btn(canvas, Rect::new(bx + 16 + i as i32 * (lw + 6), y + 40, lw, 30), l.native_name(), p.lang == l, theme);
        }
        Self::draw_row_divider(canvas, bx, y + 84, bw, theme);
        draw_text(canvas, bx + 16, y + 98, i18n::tr(lang, "Mostrar chat de RionAI junto a Spotlight", "Show RionAI chat next to Spotlight", "Mostra xat RionAI al costat de Spotlight"), FontStyle::Ui14, theme.text_primary);
        Self::draw_switch(canvas, bx + bw - 54, y + 96, p.rion_toolbar, theme);
        y += 148;

        // Card 2: Country, Clock 24h/12h, Timezone, NTP
        Self::draw_group_box(canvas, bx, y, bw, 206, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "País / Región", "Country / Region", "País / Regió"), FontStyle::Ui14, theme.text_primary);
        let cpw = ((bw - 32 - 5 * 6) / 6).max(52);
        for (i, &(short_l, full)) in COUNTRY_PILLS.iter().enumerate() {
            Self::draw_pill_btn(canvas, Rect::new(bx + 16 + i as i32 * (cpw + 6), y + 38, cpw, 24), short_l, p.country == full, theme);
        }
        Self::draw_row_divider(canvas, bx, y + 72, bw, theme);
        draw_text(canvas, bx + 16, y + 86, i18n::tr(lang, "Formato de hora", "Time Format", "Format d'hora"), FontStyle::Ui14, theme.text_primary);
        Self::draw_segmented(canvas, Rect::new(bx + bw - 196, y + 80, 180, 26), &["24 h", "12 h AM/PM"], if p.clock_24h { 0 } else { 1 }, theme);
        Self::draw_row_divider(canvas, bx, y + 116, bw, theme);
        let tz_s = if p.tz_offset_hours >= 0 { format!("UTC+{}", p.tz_offset_hours) } else { format!("UTC{}", p.tz_offset_hours) };
        draw_text(canvas, bx + 16, y + 130, i18n::tr(lang, "Zona horaria", "Timezone", "Fus horari"), FontStyle::Ui14, theme.text_primary);
        draw_text(canvas, bx + 130, y + 131, &tz_s, FontStyle::Ui14Bold, theme.accent);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 98, y + 126, 38, 24), "-1h", false, theme);
        Self::draw_pill_btn(canvas, Rect::new(bx + bw - 52, y + 126, 38, 24), "+1h", false, theme);

        Self::draw_row_divider(canvas, bx, y + 160, bw, theme);
        draw_text(canvas, bx + 16, y + 174, i18n::tr(lang, "Hora por red (NTP)", "Network Time (NTP)", "Hora per xarxa (NTP)"), FontStyle::Ui14, theme.text_primary);
        if !self.ntp_feedback.is_empty() {
            let fcol = if self.ntp_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
            draw_text_clipped(canvas, bx + 170, y + 175, (bw - 298).max(40), &self.ntp_feedback, FontStyle::Ui12, fcol);
        }
        Self::draw_pill_btn(
            canvas,
            Rect::new(bx + bw - 120, y + 170, 106, 24),
            i18n::tr(lang, "Sincronizar", "Sync NTP", "Sincronitza"),
            false,
            theme,
        );
        y += 220;

        // Card 3: Keyboard layout + Test box
        Self::draw_group_box(canvas, bx, y, bw, 114, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Distribución de teclado", "Keyboard Layout", "Teclat"), FontStyle::Ui14, theme.text_primary);
        let kw = ((bw - 32 - 5 * 6) / 6).max(48);
        for (i, &kl) in KeyboardLayout::ALL.iter().enumerate() {
            Self::draw_pill_btn(canvas, Rect::new(bx + 16 + i as i32 * (kw + 6), y + 38, kw, 24), kl.label(), p.kbd_layout == kl, theme);
        }
        Self::draw_row_divider(canvas, bx, y + 72, bw, theme);
        draw_text(canvas, bx + 16, y + 84, i18n::tr(lang, "Probar teclado", "Test Keyboard", "Prova teclat"), FontStyle::Ui12, theme.text_secondary);
        let clear_r = Rect::new(bx + bw - 74, y + 80, 58, 24);
        let test_r = Rect::new(bx + 124, y + 80, (clear_r.x - (bx + 124) - 8).max(120), 24);
        self.draw_input_box(canvas, test_r, &self.kbd_test_input, "Escribe aquí (ñ, á, @, €...)", false, self.focus_field == 4, theme, ctx);
        Self::draw_pill_btn(canvas, clear_r, i18n::tr(lang, "Limpiar", "Clear", "Neteja"), false, theme);
        y + 114
    }

    #[allow(clippy::too_many_arguments)]
    fn render_security(
        &self,
        canvas: &mut Canvas,
        top: i32,
        bx: i32,
        bw: i32,
        theme: &Theme,
        ctx: &AppContext,
        p: &SystemPrefs,
        lang: Language,
    ) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Privacidad y Seguridad", "Privacy & Security", "Privacitat i Seguretat"),
            i18n::tr(lang, "Contraseña de usuario para PassKit, bloqueo y /System.", "Password for PassKit, lock screen, and /System protection.", "Contrasenya per a PassKit, bloqueig i /System."),
            theme,
        );

        let card1_h = if p.has_password { 212 } else { 176 };
        Self::draw_group_box(canvas, bx, y, bw, card1_h, theme);
        draw_text(canvas, bx + 16, y + 14, i18n::tr(lang, "Contraseña de usuario", "User Password", "Contrasenya d'usuari"), FontStyle::Ui14Bold, theme.text_primary);
        let badge_txt = if p.has_password { "PassKit activo" } else { "Sin contraseña" };
        let badge_col = if p.has_password { Color::rgb(48, 209, 88) } else { Color::rgb(245, 158, 11) };
        let bw_b = measure_text(badge_txt, FontStyle::Ui12).0 + 16;
        fill_rounded_rect(canvas, bx + bw - 16 - bw_b, y + 12, bw_b, 22, 6, badge_col.with_alpha(38));
        draw_text(canvas, bx + bw - 8 - bw_b, y + 15, badge_txt, FontStyle::Ui12, badge_col);

        let mut fy = y + 48;
        let input_x = bx + 164;
        let input_w = (bw - 180).max(140);
        if p.has_password {
            draw_text(canvas, bx + 16, fy + 6, "Actual:", FontStyle::Ui12, theme.text_secondary);
            self.draw_input_box(canvas, Rect::new(input_x, fy, input_w, 26), &self.pass_cur_input, "Contraseña actual", true, self.focus_field == 7, theme, ctx);
            fy += 34;
        }
        draw_text(canvas, bx + 16, fy + 6, "Nueva:", FontStyle::Ui12, theme.text_secondary);
        self.draw_input_box(canvas, Rect::new(input_x, fy, input_w, 26), &self.pass_new_input, "Mínimo 3 caracteres", true, self.focus_field == 5, theme, ctx);
        fy += 34;
        draw_text(canvas, bx + 16, fy + 6, "Confirmar:", FontStyle::Ui12, theme.text_secondary);
        self.draw_input_box(canvas, Rect::new(input_x, fy, input_w, 26), &self.pass_conf_input, "Repite la contraseña", true, self.focus_field == 6, theme, ctx);
        fy += 38;

        let save_lbl = if p.has_password { "Cambiar contraseña" } else { "Guardar contraseña" };
        Self::draw_pill_btn(canvas, Rect::new(bx + 16, fy, 152, 26), save_lbl, true, theme);
        let mut msg_x = bx + 178;
        if p.has_password {
            let clr_r = Rect::new(bx + 176, fy, 128, 26);
            fill_rounded_rect(canvas, clr_r.x, clr_r.y, clr_r.w, clr_r.h, 7, Color::rgba(239, 68, 68, 38));
            stroke_rounded_rect(canvas, clr_r.x, clr_r.y, clr_r.w, clr_r.h, 7, Color::rgba(239, 68, 68, 130));
            let cw = measure_text("Quitar", FontStyle::Ui12).0;
            draw_text(canvas, clr_r.x + (clr_r.w - cw) / 2, clr_r.y + 6, "Quitar", FontStyle::Ui12, Color::rgb(248, 113, 113));
            msg_x = clr_r.right() + 10;
        }
        if !self.sec_feedback.is_empty() {
            let fcol = if self.sec_feedback_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
            draw_text_clipped(canvas, msg_x, fy + 6, (bx + bw - 14 - msg_x).max(40), &self.sec_feedback, FontStyle::Ui12, fcol);
        }
        y += card1_h + 14;

        Self::draw_section_hdr(canvas, bx, y, "PROTECCIÓN DEL SISTEMA", theme);
        y += 20;
        Self::draw_group_box(canvas, bx, y, bw, 288, theme);
        let rows = [
            ("AppCheck", "Escáner IA entrenado contra malware OrbytOS y validación de firma KeySign"),
            ("AppVault", "Aislamiento estricto en su bóveda; sin permisos para salir ni ver otras apps"),
            ("PassKit", "Autenticación PBKDF2-SHA256 para formateo y privilegios"),
            ("KeySign", "Certificados oficiales (.ks) y firmas criptográficas para apps .orp"),
            ("Llavero", "Gestor AES-256-GCM de Orbit y KeyChainKit (solo escritura para apps)"),
            ("/System", "Solo lectura; protegido en Terminal, Explorer y FileKit"),
            ("ConsoleKit", "Pide autorización explícita cuando una app ejecuta comandos"),
            ("NotificationKit", "Notificaciones nativas con permiso por aplicación"),
        ];
        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = y + i as i32 * 36;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 10, k, FontStyle::Ui14Bold, theme.text_secondary);
            draw_text_clipped(canvas, bx + 126, ry + 10, bw - 140, v, FontStyle::Ui12, theme.text_primary);
        }
        y += 288 + 14;

        // ─── KeySign: certificados (.ks) y programas firmados ───
        Self::draw_section_hdr(canvas, bx, y, "KEYSIGN • CERTIFICADOS (.KS) Y PROGRAMAS FIRMADOS", theme);
        y += 20;
        let ks_lists = crate::keysign::load_ks_lists();
        let cert_rows = 3 + ks_lists.len();
        let certs_h = cert_rows as i32 * 36;
        Self::draw_group_box(canvas, bx, y, bw, certs_h, theme);

        // Row 0: Built-in official authority
        draw_text_clipped(canvas, bx + 16, y + 10, 130, "Oficial OrbytOS", FontStyle::Ui14Bold, theme.text_secondary);
        let off_line = format!(
            "{} • {}...",
            crate::keysign::OFFICIAL_ISSUER,
            &crate::keysign::official_fingerprint()[..12]
        );
        draw_text_clipped(canvas, bx + 150, y + 10, bw - 260, &off_line, FontStyle::Ui12, theme.text_primary);
        let ob_w = measure_text("Integrado", FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, bx + bw - 16 - ob_w, y + 7, ob_w, 22, 6, Color::rgba(34, 197, 94, 34));
        draw_text(canvas, bx + bw - 9 - ob_w, y + 10, "Integrado", FontStyle::Ui12, Color::rgb(74, 222, 128));

        // Row 1: OrbytAccount KeySign cert
        let ry1 = y + 36;
        Self::draw_row_divider(canvas, bx, ry1, bw, theme);
        draw_text_clipped(canvas, bx + 16, ry1 + 10, 130, "OrbytAccount", FontStyle::Ui14Bold, theme.text_secondary);
        let acc_info = crate::keysign::active_account_cert_info();
        let local_line = if let Some((ref cid, _, ref fp, _, blocked)) = acc_info {
            if blocked {
                format!("{} • BLOQUEADA por malware", cid)
            } else {
                format!("{} • {}...", cid, &fp[..12.min(fp.len())])
            }
        } else {
            String::from("Inicia sesión en OrbytAccount para firmar programas")
        };
        let local_col = if acc_info.as_ref().is_some_and(|x| x.4) {
            Color::rgb(248, 113, 113)
        } else {
            theme.text_primary
        };
        draw_text_clipped(canvas, bx + 150, ry1 + 10, bw - 270, &local_line, FontStyle::Ui12, local_col);
        let exp_r = Rect::new(bx + bw - 108, ry1 + 6, 92, 24);
        Self::draw_pill_btn(canvas, exp_r, "Exportar .ks", false, theme);

        // Row 2: Craft Developer status (account.erikhub.com/developerprogram.html)
        let ry2 = y + 72;
        Self::draw_row_divider(canvas, bx, ry2, bw, theme);
        draw_text_clipped(canvas, bx + 16, ry2 + 10, 130, "Craft Developer", FontStyle::Ui14Bold, theme.text_secondary);
        let (craft_txt, craft_col, craft_btn) = match acc_info.as_ref() {
            Some((_, _, _, status, blocked)) => {
                if *blocked || status == "blocked" {
                    ("Cuenta bloqueada por malware (KeySign)", Color::rgb(248, 113, 113), "Ver web")
                } else if status == "approved" {
                    ("Aprobado • Tus apps se abren sin lista .ks", Color::rgb(74, 222, 128), "Ver web")
                } else if status == "pending" {
                    ("Pendiente de aprobación en OrbytAccount", Color::rgb(251, 191, 36), "Ver web")
                } else {
                    ("Independiente • Solicítalo para evitar avisos", theme.text_primary, "Solicitar")
                }
            }
            None => ("Disponible al iniciar sesión en OrbytAccount", theme.text_muted, "Abrir web"),
        };
        draw_text_clipped(canvas, bx + 150, ry2 + 10, bw - 270, craft_txt, FontStyle::Ui12, craft_col);
        let craft_r = Rect::new(bx + bw - 108, ry2 + 6, 92, 24);
        Self::draw_pill_btn(canvas, craft_r, craft_btn, false, theme);

        // Installed .ks lists
        for (i, list) in ks_lists.iter().enumerate() {
            let ry = y + (3 + i) as i32 * 36;
            Self::draw_row_divider(canvas, bx, ry, bw, theme);
            draw_text_clipped(canvas, bx + 16, ry + 10, 130, &list.name, FontStyle::Ui14Bold, theme.text_secondary);
            let info_s = format!(
                "{} cert • {} programas • {}",
                list.certs.len(),
                list.programs.len(),
                list.source
            );
            draw_text_clipped(canvas, bx + 150, ry + 10, bw - 258, &info_s, FontStyle::Ui12, theme.text_primary);
            let rm_r = Rect::new(bx + bw - 96, ry + 6, 80, 24);
            fill_rounded_rect(canvas, rm_r.x, rm_r.y, rm_r.w, rm_r.h, 6, Color::rgba(239, 68, 68, 38));
            stroke_rounded_rect(canvas, rm_r.x, rm_r.y, rm_r.w, rm_r.h, 6, Color::rgba(239, 68, 68, 130));
            let lw = measure_text("Quitar", FontStyle::Ui12).0;
            draw_text(canvas, rm_r.x + (rm_r.w - lw) / 2, rm_r.y + 5, "Quitar", FontStyle::Ui12, Color::rgb(248, 113, 113));
        }
        y += certs_h + 14;

        Self::draw_section_hdr(canvas, bx, y, "KEYSIGN • APPS INSTALADAS (.ORP)", theme);
        y += 20;
        let installed_apps = crate::orp::installed_apps();
        let apps_h = (installed_apps.len().max(1) as i32) * 36;
        Self::draw_group_box(canvas, bx, y, bw, apps_h, theme);
        if installed_apps.is_empty() {
            draw_text_clipped(
                canvas,
                bx + 16,
                y + 10,
                bw - 32,
                "No hay apps .orp instaladas todavía.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
        }
        for (i, app) in installed_apps.iter().enumerate() {
            let ry = y + i as i32 * 36;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text_clipped(canvas, bx + 16, ry + 10, 128, &app.name, FontStyle::Ui14Bold, theme.text_secondary);
            let rep_opt = crate::appcheck::inspect_orp_file(&app.pkg_path).ok().map(|(_, r)| r);
            let (verified, st_col, st_line) = if let Some(ref rep) = rep_opt {
                let col = match rep.verdict {
                    crate::appcheck::Verdict::Trusted => Color::rgb(74, 222, 128),
                    crate::appcheck::Verdict::UnverifiedClean => Color::rgb(251, 191, 36),
                    crate::appcheck::Verdict::Suspicious => Color::rgb(251, 146, 60),
                    crate::appcheck::Verdict::Malware => Color::rgb(248, 113, 113),
                };
                let tag = match rep.verdict {
                    crate::appcheck::Verdict::Trusted => "Seguro",
                    crate::appcheck::Verdict::UnverifiedClean => "Limpio",
                    crate::appcheck::Verdict::Suspicious => "Sospechoso",
                    crate::appcheck::Verdict::Malware => "Malware",
                };
                let line = format!(
                    "{} • {} {}% • v{}",
                    rep.signature.short_label(),
                    tag,
                    rep.malware_score,
                    app.version
                );
                (rep.signature.is_verified(), col, line)
            } else {
                (false, Color::rgb(251, 191, 36), format!("Sin firmar • v{}", app.version))
            };
            draw_text_clipped(canvas, bx + 150, ry + 10, bw - 258, &st_line, FontStyle::Ui12, st_col);
            if !verified {
                let sr = Rect::new(bx + bw - 96, ry + 6, 80, 24);
                fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 6, theme.accent.with_alpha(34));
                stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 6, theme.accent);
                let sw = measure_text("Firmar", FontStyle::Ui12).0;
                draw_text(canvas, sr.x + (sr.w - sw) / 2, sr.y + 5, "Firmar", FontStyle::Ui12, theme.accent);
            } else {
                let vw = measure_text("Firmado", FontStyle::Ui12).0 + 14;
                fill_rounded_rect(canvas, bx + bw - 16 - vw, ry + 7, vw, 22, 6, Color::rgba(34, 197, 94, 30));
                draw_text(canvas, bx + bw - 9 - vw, ry + 10, "Firmado", FontStyle::Ui12, Color::rgb(74, 222, 128));
            }
        }
        y += apps_h + 14;

        // ─── AppCheck: modelo IA, análisis y cuarentena ───
        Self::draw_section_hdr(canvas, bx, y, "APPCHECK • PROTECCIÓN CONTRA MALWARE", theme);
        y += 20;
        let local_samples = crate::appcheck::load_local_samples();
        let quarantined = crate::appcheck::list_quarantined();
        let ac_card_h = if self.appcheck_last_summary.is_empty() { 82 } else { 104 };
        Self::draw_group_box(canvas, bx, y, bw, ac_card_h, theme);
        let model_line = format!(
            "Modelo {} • {} ejemplos ({} malware) • Precisión {}% • F1 {}%",
            crate::appcheck_model::MODEL_VERSION,
            crate::appcheck_model::MALWARE_SAMPLES + crate::appcheck_model::BENIGN_SAMPLES,
            crate::appcheck_model::MALWARE_SAMPLES,
            crate::appcheck_model::TEST_ACCURACY_PCT,
            crate::appcheck_model::TEST_F1_PCT
        );
        draw_text_clipped(canvas, bx + 16, y + 12, bw - 32, &model_line, FontStyle::Ui12, theme.text_primary);
        let local_mal = local_samples.iter().filter(|s| s.is_malware).count();
        let state_line = format!(
            "Entrenamiento local: {} muestras ({} malware) • Cuarentena: {} archivo(s)",
            local_samples.len(),
            local_mal,
            quarantined.len()
        );
        draw_text_clipped(canvas, bx + 16, y + 30, bw - 32, &state_line, FontStyle::Ui12, theme.text_secondary);
        let scan_r = Rect::new(bx + 16, y + 50, 128, 24);
        let test_r = Rect::new(scan_r.right() + 10, y + 50, 128, 24);
        Self::draw_pill_btn(canvas, scan_r, "Analizar todo", true, theme);
        Self::draw_pill_btn(canvas, test_r, "Autotest IA", false, theme);
        self.sec_hits.borrow_mut().push((scan_r, SecHit::AppCheckScanAll));
        self.sec_hits.borrow_mut().push((test_r, SecHit::AppCheckSelfTest));
        if !self.appcheck_last_summary.is_empty() {
            draw_text_clipped(canvas, bx + 16, y + 80, bw - 32, &self.appcheck_last_summary, FontStyle::Ui12, theme.accent);
        }
        y += ac_card_h + 10;

        if !quarantined.is_empty() {
            let qh = quarantined.len() as i32 * 36;
            Self::draw_group_box(canvas, bx, y, bw, qh, theme);
            for (i, (qname, qsz)) in quarantined.iter().enumerate() {
                let ry = y + i as i32 * 36;
                if i > 0 {
                    Self::draw_row_divider(canvas, bx, ry, bw, theme);
                }
                let qline = format!("Cuarentena: {} ({} B)", qname, qsz);
                draw_text_clipped(canvas, bx + 16, ry + 10, bw - 124, &qline, FontStyle::Ui12, Color::rgb(248, 113, 113));
                let dr = Rect::new(bx + bw - 96, ry + 6, 80, 24);
                fill_rounded_rect(canvas, dr.x, dr.y, dr.w, dr.h, 6, Color::rgba(239, 68, 68, 38));
                stroke_rounded_rect(canvas, dr.x, dr.y, dr.w, dr.h, 6, Color::rgba(239, 68, 68, 130));
                let lw = measure_text("Eliminar", FontStyle::Ui12).0;
                draw_text(canvas, dr.x + (dr.w - lw) / 2, dr.y + 5, "Eliminar", FontStyle::Ui12, Color::rgb(248, 113, 113));
                self.sec_hits.borrow_mut().push((dr, SecHit::AppCheckDeleteQuarantine(qname.clone())));
            }
            y += qh;
        }
        self.render_corevault_card(canvas, y + 14, bx, bw, theme, ctx, p)
    }

    fn cv_hit(&self, r: Rect, h: CvHit) {
        self.cv_hits.borrow_mut().push((r, h));
    }

    fn start_cv(&mut self, op: CvOp) {
        if self.cv_busy.is_some() {
            return;
        }
        self.cv_busy = Some(op);
        self.cv_busy_drawn.set(false);
        self.cv_feedback.clear();
    }

    fn tick_corevault(&mut self) -> bool {
        let Some(op) = self.cv_busy else { return false };
        if !self.cv_busy_drawn.get() {
            return false;
        }
        self.cv_busy = None;
        self.cv_busy_drawn.set(false);
        match op {
            CvOp::Enable => {
                let pass = core::mem::take(&mut self.cv_os_pass);
                if !prefs::verify_password(&pass) {
                    self.cv_feedback = String::from("Contraseña de usuario incorrecta");
                    self.cv_feedback_ok = false;
                    self.focus_field = F_CV_OS_PASS;
                    return true;
                }
                let snap = prefs::snapshot();
                match orbyt_kernel::corevault::enable(&pass, &snap.user_name, &snap.computer_name) {
                    Ok(key) => {
                        prefs::set_corevault_state(&key, false);
                        orbyt_kernel::persist::request_save_now();
                        self.cv_show_key = true;
                        self.focus_field = 0;
                        self.cv_feedback = String::from("CoreVault activado • Disco cifrado con AES-256-GCM");
                        self.cv_feedback_ok = true;
                    }
                    Err(e) => {
                        self.cv_feedback = String::from(e);
                        self.cv_feedback_ok = false;
                    }
                }
            }
            CvOp::Disable => {
                let pass = core::mem::take(&mut self.cv_os_pass);
                if !prefs::verify_password(&pass) {
                    self.cv_feedback = String::from("Contraseña de usuario incorrecta");
                    self.cv_feedback_ok = false;
                    self.focus_field = F_CV_OS_PASS;
                    return true;
                }
                orbyt_kernel::corevault::disable();
                prefs::clear_corevault_state();
                orbyt_kernel::persist::request_save_now();
                self.cv_confirm_disable = false;
                self.cv_show_key = false;
                self.focus_field = 0;
                self.cv_feedback = String::from("CoreVault desactivado • Disco sin cifrado");
                self.cv_feedback_ok = true;
            }
            CvOp::RegenKey => {
                match orbyt_kernel::corevault::regenerate_recovery_key() {
                    Ok(key) => {
                        prefs::set_corevault_state(&key, false);
                        orbyt_kernel::persist::request_save_now();
                        self.cv_confirm_regen = false;
                        self.cv_show_key = true;
                        self.cv_feedback = String::from("Nueva clave generada • Guárdala en OrbytAccount");
                        self.cv_feedback_ok = true;
                    }
                    Err(e) => {
                        self.cv_feedback = String::from(e);
                        self.cv_feedback_ok = false;
                    }
                }
            }
            CvOp::BackupKey => {
                let acc_pass = core::mem::take(&mut self.cv_acc_pass);
                let key = orbyt_kernel::corevault::recovery_key().unwrap_or_else(prefs::corevault_recovery_key);
                if key.is_empty() {
                    self.cv_feedback = String::from("Genera primero una clave CoreVault para guardarla.");
                    self.cv_feedback_ok = false;
                    return true;
                }
                match account::backup_corevault_key(&key, &acc_pass) {
                    Ok(fp) => {
                        orbyt_kernel::persist::request_save_now();
                        self.focus_field = 0;
                        self.cv_feedback = format!("Clave guardada en OrbytAccount (E2EE • {})", fp);
                        self.cv_feedback_ok = true;
                    }
                    Err(e) => {
                        self.cv_feedback = e;
                        self.cv_feedback_ok = false;
                        self.focus_field = F_CV_ACC_PASS;
                    }
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_corevault_card(
        &self,
        canvas: &mut Canvas,
        mut y: i32,
        bx: i32,
        bw: i32,
        theme: &Theme,
        ctx: &AppContext,
        p: &SystemPrefs,
    ) -> i32 {
        let enabled = orbyt_kernel::corevault::is_enabled();
        let backed_up = orbyt_kernel::corevault::has_account_backup() || p.corevault_backed_up;
        let signed_in = account::signed_in();

        Self::draw_section_hdr(canvas, bx, y, "COREVAULT (CIFRADO DE DISCO)", theme);
        y += 20;

        let card_h = if !enabled {
            if p.has_password { 154 } else { 110 }
        } else {
            let base = if signed_in { 268 } else { 244 };
            let extra_fb = if self.cv_feedback.is_empty() { 0 } else { 22 };
            base + extra_fb
        };

        Self::draw_group_box(canvas, bx, y, bw, card_h, theme);
        draw_text(canvas, bx + 16, y + 14, "CoreVault", FontStyle::Ui14Bold, theme.text_primary);

        let badge_txt = if enabled { "Activo · AES-256-GCM" } else { "Desactivado" };
        let badge_col = if enabled { Color::rgb(48, 209, 88) } else { theme.text_muted };
        let bw_b = measure_text(badge_txt, FontStyle::Ui12).0 + 16;
        fill_rounded_rect(canvas, bx + bw - 16 - bw_b, y + 12, bw_b, 22, 6, badge_col.with_alpha(38));
        draw_text(canvas, bx + bw - 8 - bw_b, y + 15, badge_txt, FontStyle::Ui12, badge_col);

        if !enabled {
            draw_text_clipped(
                canvas,
                bx + 16,
                y + 42,
                bw - 32,
                "Cifra tus archivos y preferencias para que nadie sin tu contraseña pueda leerlos.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
            if !p.has_password {
                draw_text_clipped(
                    canvas,
                    bx + 16,
                    y + 72,
                    bw - 32,
                    "Configura primero una contraseña de usuario arriba para activar CoreVault.",
                    FontStyle::Ui12,
                    Color::rgb(245, 158, 11),
                );
            } else {
                let fy = y + 72;
                let input_w = (bw - 200).max(150);
                self.draw_input_box(
                    canvas,
                    Rect::new(bx + 16, fy, input_w, 26),
                    &self.cv_os_pass,
                    "Confirma tu contraseña de OrbytOS",
                    true,
                    self.focus_field == F_CV_OS_PASS,
                    theme,
                    ctx,
                );
                self.cv_hit(Rect::new(bx + 16, fy, input_w, 26), CvHit::Field(F_CV_OS_PASS));
                let btn_r = Rect::new(bx + 24 + input_w, fy, (bw - 40 - input_w).max(120), 26);
                let btn_lbl = if self.cv_busy == Some(CvOp::Enable) { "Cifrando..." } else { "Activar CoreVault" };
                Self::draw_pill_btn(canvas, btn_r, btn_lbl, true, theme);
                self.cv_hit(btn_r, CvHit::Enable);
                if !self.cv_feedback.is_empty() {
                    let fcol = if self.cv_feedback_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
                    draw_text_clipped(canvas, bx + 16, fy + 38, bw - 32, &self.cv_feedback, FontStyle::Ui12, fcol);
                }
            }
            return y + card_h + 14;
        }

        // CoreVault is ON
        let vid_short: String = orbyt_kernel::corevault::vault_id_hex().unwrap_or_default().chars().take(12).collect();
        draw_text_clipped(
            canvas,
            bx + 16,
            y + 40,
            bw - 210,
            &format!("ID de bóveda: {}", vid_short.to_ascii_uppercase()),
            FontStyle::Ui12,
            theme.text_secondary,
        );
        let bk_txt = if backed_up { "Copia en OrbytAccount" } else { "Sin copia en OrbytAccount" };
        let bk_col = if backed_up { Color::rgb(74, 222, 128) } else { Color::rgb(245, 158, 11) };
        let bkw = measure_text(bk_txt, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, bx + bw - 16 - bkw, y + 37, bkw, 20, 6, bk_col.with_alpha(34));
        draw_text(canvas, bx + bw - 9 - bkw, y + 39, bk_txt, FontStyle::Ui12, bk_col);

        // Recovery key box
        let key_str = orbyt_kernel::corevault::recovery_key().unwrap_or_else(|| p.corevault_recovery_key.clone());
        let ky = y + 66;
        draw_text(canvas, bx + 16, ky, "Clave de recuperación (corevaultkey):", FontStyle::Ui12, theme.text_secondary);
        let key_box = Rect::new(bx + 16, ky + 18, bw - 32, 28);
        fill_rounded_rect(canvas, key_box.x, key_box.y, key_box.w, key_box.h, 7, theme.divider.with_alpha(90));
        stroke_rounded_rect(canvas, key_box.x, key_box.y, key_box.w, key_box.h, 7, theme.divider);
        let shown_key = if key_str.is_empty() {
            String::from("(pulsa 'Nueva clave' para generar una)")
        } else if self.cv_show_key {
            key_str.clone()
        } else {
            String::from("••••-••••-••••-••••-••••-••••-••••-••••")
        };
        draw_text_clipped(canvas, key_box.x + 10, key_box.y + 7, key_box.w - 20, &shown_key, FontStyle::Mono14, theme.text_primary);

        let by = ky + 52;
        let show_lbl = if self.cv_show_key { "Ocultar" } else { "Mostrar" };
        let r_show = Rect::new(bx + 16, by, 76, 24);
        Self::draw_pill_btn(canvas, r_show, show_lbl, false, theme);
        self.cv_hit(r_show, CvHit::ToggleShow);

        let r_copy = Rect::new(bx + 100, by, 76, 24);
        Self::draw_pill_btn(canvas, r_copy, "Copiar", false, theme);
        self.cv_hit(r_copy, CvHit::CopyKey);

        if self.cv_confirm_regen {
            let r_yes = Rect::new(bx + 184, by, 126, 24);
            Self::draw_pill_btn(canvas, r_yes, "Confirmar nueva", true, theme);
            self.cv_hit(r_yes, CvHit::RegenConfirm);
            let r_no = Rect::new(bx + 318, by, 82, 24);
            Self::draw_pill_btn(canvas, r_no, "Cancelar", false, theme);
            self.cv_hit(r_no, CvHit::RegenCancel);
        } else {
            let r_reg = Rect::new(bx + 184, by, 108, 24);
            Self::draw_pill_btn(canvas, r_reg, "Nueva clave", false, theme);
            self.cv_hit(r_reg, CvHit::RegenArm);
        }

        // Cloud backup row
        let cy = by + 36;
        Self::draw_row_divider(canvas, bx, cy - 6, bw, theme);
        if signed_in {
            draw_text(canvas, bx + 16, cy, "Guardar corevaultkey en OrbytAccount (cifrada con tu contraseña):", FontStyle::Ui12, theme.text_secondary);
            let iy = cy + 18;
            let iw = (bw - 216).max(140);
            self.draw_input_box(
                canvas,
                Rect::new(bx + 16, iy, iw, 26),
                &self.cv_acc_pass,
                "Contraseña de tu OrbytAccount",
                true,
                self.focus_field == F_CV_ACC_PASS,
                theme,
                ctx,
            );
            self.cv_hit(Rect::new(bx + 16, iy, iw, 26), CvHit::Field(F_CV_ACC_PASS));
            let b_r = Rect::new(bx + 24 + iw, iy, (bw - 40 - iw).max(136), 26);
            let b_lbl = if self.cv_busy == Some(CvOp::BackupKey) {
                "Guardando..."
            } else if backed_up {
                "Actualizar en cuenta"
            } else {
                "Guardar en cuenta"
            };
            Self::draw_pill_btn(canvas, b_r, b_lbl, true, theme);
            self.cv_hit(b_r, CvHit::BackupKey);
        } else {
            draw_text_clipped(
                canvas,
                bx + 16,
                cy + 4,
                bw - 176,
                "Inicia sesión en OrbytAccount para guardar una copia cifrada.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
            let go_r = Rect::new(bx + bw - 154, cy, 138, 26);
            Self::draw_pill_btn(canvas, go_r, "Abrir OrbytAccount", false, theme);
            self.cv_hit(go_r, CvHit::GoAccount);
        }

        // Disable CoreVault row
        let dy = if signed_in { cy + 54 } else { cy + 34 };
        Self::draw_row_divider(canvas, bx, dy - 6, bw, theme);
        if !self.cv_confirm_disable {
            let dis_r = Rect::new(bx + 16, dy + 2, 168, 24);
            fill_rounded_rect(canvas, dis_r.x, dis_r.y, dis_r.w, dis_r.h, 7, Color::rgba(239, 68, 68, 38));
            stroke_rounded_rect(canvas, dis_r.x, dis_r.y, dis_r.w, dis_r.h, 7, Color::rgba(239, 68, 68, 130));
            let dw = measure_text("Desactivar CoreVault", FontStyle::Ui12).0;
            draw_text(canvas, dis_r.x + (dis_r.w - dw) / 2, dis_r.y + 5, "Desactivar CoreVault", FontStyle::Ui12, Color::rgb(248, 113, 113));
            self.cv_hit(dis_r, CvHit::DisableArm);
        } else {
            let iw = (bw - 246).max(120);
            self.draw_input_box(
                canvas,
                Rect::new(bx + 16, dy, iw, 26),
                &self.cv_os_pass,
                "Contraseña OrbytOS",
                true,
                self.focus_field == F_CV_OS_PASS,
                theme,
                ctx,
            );
            self.cv_hit(Rect::new(bx + 16, dy, iw, 26), CvHit::Field(F_CV_OS_PASS));
            let ok_r = Rect::new(bx + 24 + iw, dy, 118, 26);
            fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 7, Color::rgb(220, 38, 38));
            let ow = measure_text("Confirmar", FontStyle::Ui12).0;
            draw_text(canvas, ok_r.x + (ok_r.w - ow) / 2, ok_r.y + 6, "Confirmar", FontStyle::Ui12, Color::WHITE);
            self.cv_hit(ok_r, CvHit::DisableConfirm);
            let no_r = Rect::new(ok_r.right() + 8, dy, 80, 26);
            Self::draw_pill_btn(canvas, no_r, "Cancelar", false, theme);
            self.cv_hit(no_r, CvHit::DisableCancel);
        }

        if !self.cv_feedback.is_empty() {
            let fcol = if self.cv_feedback_ok { Color::rgb(74, 222, 128) } else { Color::rgb(248, 113, 113) };
            draw_text_clipped(canvas, bx + 16, y + card_h - 22, bw - 32, &self.cv_feedback, FontStyle::Ui12, fcol);
        }

        y + card_h + 14
    }

    #[allow(clippy::too_many_arguments)]
    fn render_system(
        &self,
        canvas: &mut Canvas,
        top: i32,
        bx: i32,
        bw: i32,
        theme: &Theme,
        ctx: &AppContext,
        p: &SystemPrefs,
        lang: Language,
    ) -> i32 {
        let mut y = top;
        let cx = bx + bw / 2;
        draw_orbyt_logo(canvas, cx, y + 24, 44, theme.text_primary);
        let tw = measure_text("OrbytOS", FontStyle::Display32).0;
        draw_text(canvas, cx - tw / 2, y + 50, "OrbytOS", FontStyle::Display32, theme.text_primary);
        let sub = format!(
            "{} {} ({}) • x86_64 Bare-Metal",
            i18n::tr(lang, "Versión", "Version", "Versió"),
            orbyt_kernel::version::VERSION,
            orbyt_kernel::version::CODENAME
        );
        let sw = measure_text(&sub, FontStyle::Ui12).0;
        draw_text(canvas, cx - sw / 2, y + 84, &sub, FontStyle::Ui12, theme.text_secondary);
        y += 108;

        let cpu = io::cpu_info();
        let mem = memory::stats();
        let active_user = if p.user_name.is_empty() { "orbyt" } else { &p.user_name };
        let specs = [
            (i18n::tr(lang, "Usuario / Equipo", "User / Computer", "Usuari / Equip"), format!("{} @ {}", active_user, p.computer_name)),
            (i18n::tr(lang, "Procesador", "Processor", "Processador"), format!("{} ({})", cpu.brand_str(), cpu.logical_cores)),
            (i18n::tr(lang, "Memoria RAM", "Memory", "Memòria"), format!("{} MiB ({} MiB heap)", mem.total_ram_bytes / (1024 * 1024), mem.heap_total_bytes / (1024 * 1024))),
            (i18n::tr(lang, "Pantalla", "Display", "Pantalla"), format!("{} × {} px • 32bpp GOP", ctx.fb_width, ctx.fb_height)),
            ("Kernel / FS", format!("orbyt-kernel 0.1.0 • OrbytFS + {}", orbyt_kernel::persist::backend_name())),
        ];
        Self::draw_group_box(canvas, bx, y, bw, 150, theme);
        for (i, (k, v)) in specs.iter().enumerate() {
            let ry = y + i as i32 * 30;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 8, k, FontStyle::Ui12, theme.text_secondary);
            draw_text_clipped(canvas, bx + 148, ry + 8, bw - 164, v, FontStyle::Ui12, theme.text_primary);
        }
        y += 164;

        // Power Mode & Actions grouped card
        Self::draw_group_box(canvas, bx, y, bw, 94, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Perfil de energía", "Power Mode", "Energia"), FontStyle::Ui14, theme.text_primary);
        let pm_labels = [
            i18n::tr(lang, "Ahorro", "Saver", "Estalvi"),
            i18n::tr(lang, "Equilibrado", "Balanced", "Equilibrat"),
            i18n::tr(lang, "Rendimiento", "Performance", "Rendiment"),
        ];
        let pm_idx = PowerMode::ALL.iter().position(|&m| m == p.power_mode).unwrap_or(1);
        Self::draw_segmented(canvas, Rect::new(bx + bw - 266, y + 8, 250, 26), &pm_labels, pm_idx, theme);
        Self::draw_row_divider(canvas, bx, y + 46, bw, theme);

        let bw3 = (bw - 48) / 3;
        Self::draw_pill_btn(canvas, Rect::new(bx + 16, y + 56, bw3, 26), i18n::tr(lang, "Bloquear pantalla", "Lock Screen", "Bloqueja"), false, theme);
        Self::draw_pill_btn(canvas, Rect::new(bx + 24 + bw3, y + 56, bw3, 26), i18n::tr(lang, "Reiniciar", "Restart", "Reinicia"), false, theme);
        let shut_r = Rect::new(bx + 32 + bw3 * 2, y + 56, bw3, 26);
        fill_rounded_rect(canvas, shut_r.x, shut_r.y, shut_r.w, shut_r.h, 7, Color::rgba(239, 68, 68, 38));
        let sh_lbl = i18n::tr(lang, "Apagar", "Shut Down", "Apaga");
        let shw = measure_text(sh_lbl, FontStyle::Ui12).0;
        draw_text(canvas, shut_r.x + (shut_r.w - shw) / 2, shut_r.y + 6, sh_lbl, FontStyle::Ui12, Color::rgb(248, 113, 113));
        y += 108;

        // Erase / Format grouped card
        fill_rounded_rect(canvas, bx, y, bw, 84, 10, Color::rgba(239, 68, 68, 22));
        stroke_rounded_rect(canvas, bx, y, bw, 84, 10, Color::rgba(239, 68, 68, 120));
        draw_text(canvas, bx + 16, y + 10, i18n::tr(lang, "Formatear dispositivo", "Erase & Reset Device", "Formatar dispositiu"), FontStyle::Ui14Bold, Color::rgb(248, 113, 113));
        draw_text_clipped(
            canvas, bx + 16, y + 29, bw - 32,
            i18n::tr(lang, "Borra datos, apps y ajustes (pide PassKit si hay contraseña).", "Erases all data and settings (requires PassKit if password is set).", "Esborra dades i ajustos (demana PassKit)."),
            FontStyle::Ui12, theme.text_secondary,
        );
        if !self.confirm_format {
            let r_btn = Rect::new(bx + 16, y + 50, 176, 24);
            fill_rounded_rect(canvas, r_btn.x, r_btn.y, r_btn.w, r_btn.h, 6, Color::rgba(239, 68, 68, 45));
            stroke_rounded_rect(canvas, r_btn.x, r_btn.y, r_btn.w, r_btn.h, 6, Color::rgba(239, 68, 68, 170));
            let lbl = i18n::tr(lang, "Formatear OrbytOS", "Format OrbytOS", "Formatar OrbytOS");
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, r_btn.x + (r_btn.w - lw) / 2, r_btn.y + 5, lbl, FontStyle::Ui12, Color::rgb(252, 165, 165));
        } else {
            let r_ok = Rect::new(bx + 16, y + 50, 196, 24);
            fill_rounded_rect(canvas, r_ok.x, r_ok.y, r_ok.w, r_ok.h, 6, Color::rgb(220, 38, 38));
            let ok_lbl = i18n::tr(lang, "Confirmar formateo", "Confirm Reset", "Confirmar");
            let ow = measure_text(ok_lbl, FontStyle::Ui12).0;
            draw_text(canvas, r_ok.x + (r_ok.w - ow) / 2, r_ok.y + 5, ok_lbl, FontStyle::Ui12, Color::WHITE);
            Self::draw_pill_btn(canvas, Rect::new(bx + 220, y + 50, 96, 24), i18n::tr(lang, "Cancelar", "Cancel", "Cancel·lar"), false, theme);
        }
        y + 84
    }

    // ============================================================== OrbytAccount

    fn account_card_rect(rect: Rect) -> Rect {
        Rect::new(rect.x + 10, rect.y + 50, SIDEBAR_W - 20, 52)
    }

    fn enter_account_tab(&mut self) {
        if self.acc_email.is_empty() {
            if let Some(p) = account::profile() {
                self.acc_email = p.email;
            }
        }
        if account::signed_in() && !self.acc_refreshed && self.acc_busy.is_none() {
            self.acc_refreshed = true;
            self.start_acc(AccOp::Refresh { loud: false });
        } else if !account::signed_in() && account::pending_2fa().is_none() {
            self.focus_field = if self.acc_email.is_empty() { F_ACC_EMAIL } else { F_ACC_PASS };
        } else if account::pending_2fa().is_some() {
            self.focus_field = F_ACC_CODE;
        }
    }

    fn start_acc(&mut self, op: AccOp) {
        if self.acc_busy.is_some() {
            return;
        }
        self.acc_busy = Some(op);
        self.acc_busy_drawn.set(false);
        if !matches!(op, AccOp::Refresh { loud: false }) {
            self.acc_msg.clear();
        }
    }

    fn acc_set_msg(&mut self, msg: impl Into<String>, ok: bool) {
        self.acc_msg = msg.into();
        self.acc_msg_ok = ok;
    }

    /// Ejecuta la operación de red pendiente (bloqueante) una vez que el fotograma con
    /// "Conectando…" ya se ha dibujado. Devuelve true si hay que redibujar.
    pub fn tick(&mut self) -> bool {
        if self.tick_corevault() {
            return true;
        }
        // Update progress comes from another thread.
        if self.tab == SettingsTab::Update && self.upd_gen.get() != crate::updater::generation() {
            return true;
        }
        if self.tab == SettingsTab::Bluetooth {
            let gen = orbyt_kernel::bt::generation();
            if self.bt_gen.replace(gen) != gen {
                return true;
            }
        }
        if self.tab == SettingsTab::Network {
            let gen = orbyt_kernel::net::wifi::generation();
            if self.wifi_gen.replace(gen) != gen {
                return true;
            }
        }
        if self.tab == SettingsTab::Ai && self.ai_gen.get() != crate::aero::generation() {
            return true;
        }
        let Some(op) = self.acc_busy else { return false };
        if !self.acc_busy_drawn.get() {
            return false;
        }
        self.acc_busy = None;
        self.acc_busy_drawn.set(false);
        match op {
            AccOp::Login => {
                let (email, pass) = (self.acc_email.clone(), self.acc_pass.clone());
                match account::login(&email, &pass) {
                    Ok(account::LoginOutcome::SignedIn(p)) => {
                        self.acc_pass.clear();
                        self.focus_field = 0;
                        self.acc_refreshed = true;
                        self.acc_set_msg(format!("Sesión iniciada como {}", p.first_name()), true);
                    }
                    Ok(account::LoginOutcome::Needs2fa(_)) => {
                        self.acc_pass.clear();
                        self.acc_code.clear();
                        self.acc_method = 0;
                        self.focus_field = F_ACC_CODE;
                        self.acc_msg.clear();
                    }
                    Err(e) => {
                        self.acc_pass.clear();
                        self.focus_field = F_ACC_PASS;
                        self.acc_set_msg(e, false);
                    }
                }
            }
            AccOp::SendCode => match account::send_email_code() {
                Ok(()) => {
                    let to = account::pending_2fa().map(|p| p.email).unwrap_or_default();
                    self.focus_field = F_ACC_CODE;
                    self.acc_set_msg(format!("Código enviado a {}", to), true);
                }
                Err(e) => self.acc_set_msg(e, false),
            },
            AccOp::Verify => {
                let method = account::pending_2fa()
                    .and_then(|p| p.methods.get(self.acc_method).cloned())
                    .unwrap_or_default();
                let code = self.acc_code.clone();
                match account::verify_2fa(&method, &code) {
                    Ok(p) => {
                        self.acc_code.clear();
                        self.focus_field = 0;
                        self.acc_refreshed = true;
                        self.acc_set_msg(format!("Sesión iniciada como {}", p.first_name()), true);
                    }
                    Err(e) => {
                        self.acc_code.clear();
                        self.acc_set_msg(e, false);
                    }
                }
            }
            AccOp::Refresh { loud } => match account::refresh() {
                Ok(_) => {
                    if loud {
                        self.acc_set_msg("Datos actualizados", true);
                    }
                }
                Err(e) => {
                    if loud || !account::signed_in() {
                        self.acc_set_msg(e, false);
                    }
                    if !account::signed_in() {
                        self.focus_field = F_ACC_PASS;
                    }
                }
            },
            AccOp::Logout => {
                match account::logout() {
                    Ok(()) => self.acc_set_msg("Has cerrado sesión en este ordenador", true),
                    Err(e) => self.acc_set_msg(format!("Sesión cerrada aquí, pero el servidor no respondió: {}", e), false),
                }
                self.acc_email.clear();
                self.acc_pass.clear();
                self.acc_refreshed = false;
                self.focus_field = F_ACC_EMAIL;
            }
        }
        true
    }

    fn acc_hit(&self, r: Rect, h: AccHit) {
        self.acc_hits.borrow_mut().push((r, h));
    }

    fn wrap_lines(text: &str, max_w: i32, style: FontStyle) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in text.split(' ') {
            let cand = if cur.is_empty() { String::from(word) } else { format!("{} {}", cur, word) };
            if measure_text(&cand, style).0 > max_w && !cur.is_empty() {
                lines.push(core::mem::take(&mut cur));
                cur.push_str(word);
            } else {
                cur = cand;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    fn center_text(canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, text: &str, style: FontStyle, color: Color) {
        let w = measure_text(text, style).0.min(max_w);
        draw_text_clipped(canvas, cx - w / 2, y, max_w, text, style, color);
    }

    /// Párrafo centrado; devuelve la y de debajo.
    fn center_par(canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, text: &str, color: Color) -> i32 {
        let mut yy = y;
        for l in Self::wrap_lines(text, max_w, FontStyle::Ui12) {
            Self::center_text(canvas, cx, yy, max_w, &l, FontStyle::Ui12, color);
            yy += 17;
        }
        yy
    }

    /// Botón con texto centrado. `kind`: 0 = normal, 1 = principal (acento), 2 = peligro.
    fn acc_button(&self, canvas: &mut Canvas, r: Rect, label: &str, kind: u8, theme: &Theme, hit: AccHit) {
        let busy = self.acc_busy.is_some();
        match kind {
            1 => {
                let bg = if busy { theme.accent.with_alpha(140) } else { theme.accent };
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
                Self::center_text(canvas, r.x + r.w / 2, r.y + (r.h - 14) / 2, r.w - 8, label, FontStyle::Ui14Bold, Color::WHITE);
            }
            2 => {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, Color::rgba(239, 68, 68, 34));
                stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, Color::rgba(239, 68, 68, 120));
                Self::center_text(canvas, r.x + r.w / 2, r.y + (r.h - 13) / 2, r.w - 8, label, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }
            _ => {
                Self::draw_pill_btn(canvas, r, label, false, theme);
            }
        }
        self.acc_hit(r, hit);
    }

    fn acc_link(&self, canvas: &mut Canvas, x: i32, y: i32, label: &str, theme: &Theme, hit: AccHit) -> i32 {
        let w = measure_text(label, FontStyle::Ui12).0;
        draw_text(canvas, x, y, label, FontStyle::Ui12, theme.accent);
        self.acc_hit(Rect::new(x - 4, y - 4, w + 8, 22), hit);
        w
    }

    /// Avatar redondo: inicial si hay perfil, silueta si no.
    fn acc_avatar(canvas: &mut Canvas, cx: i32, cy: i32, r: i32, initial: Option<char>, theme: &Theme) {
        draw_soft_shadow(canvas, cx - r, cy - r, r * 2, r * 2, r, 10, 50);
        match initial {
            // Foto de OrbytAccount guardada en el sistema (también sin conexión).
            Some(_) if account::draw_photo(canvas, cx, cy, r) => {}
            Some(ch) => {
                fill_rounded_rect_vgradient(canvas, cx - r, cy - r, r * 2, r * 2, r, theme.accent.lerp(Color::WHITE, 40), theme.accent);
                let mut b = [0u8; 4];
                let s = ch.encode_utf8(&mut b);
                Self::center_text(canvas, cx, cy - 19, r * 2, s, FontStyle::Display32, Color::WHITE);
            }
            None => {
                fill_rounded_rect_vgradient(canvas, cx - r, cy - r, r * 2, r * 2, r, Color::rgb(90, 170, 255), Color::rgb(0, 102, 220));
                fill_circle_aa(canvas, cx, cy - r / 4, r / 3, Color::WHITE);
                fill_rounded_rect(canvas, cx - r / 2, cy + r / 6, r, r / 2, r / 4, Color::WHITE);
            }
        }
    }

    fn acc_status_line(&self, canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, theme: &Theme) -> i32 {
        if self.acc_busy.is_some() {
            let dots = ((orbyt_kernel::timer::uptime_ms() / 300) % 4) as usize;
            let txt = format!("Conectando con OrbytAccount{}", ".".repeat(dots));
            Self::center_text(canvas, cx, y, max_w, &txt, FontStyle::Ui12, theme.text_secondary);
            return y + 18;
        }
        if self.acc_msg.is_empty() {
            return y;
        }
        let col = if self.acc_msg_ok { Color::rgb(48, 209, 88) } else { Color::rgb(248, 113, 113) };
        let mut yy = y;
        for l in Self::wrap_lines(&self.acc_msg, max_w, FontStyle::Ui12).into_iter().take(3) {
            Self::center_text(canvas, cx, yy, max_w, &l, FontStyle::Ui12, col);
            yy += 17;
        }
        yy
    }

    #[allow(clippy::too_many_arguments)]
    fn render_account(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, lang: Language) -> i32 {
        if let Some(p2) = account::pending_2fa() {
            return self.render_account_2fa(canvas, top, bx, bw, theme, ctx, &p2);
        }
        if account::signed_in() {
            if let Some(p) = account::profile() {
                return self.render_account_info(canvas, top, bx, bw, theme, &p);
            }
        }
        self.render_account_login(canvas, top, bx, bw, theme, ctx, lang)
    }

    fn render_account_login(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, lang: Language) -> i32 {
        let cx = bx + bw / 2;
        let col_w = bw.min(460);
        let col_x = cx - col_w / 2;
        let expired = account::profile();
        Self::acc_avatar(canvas, cx, top + 40, 34, expired.as_ref().map(|p| p.initial()), theme);
        let title = match &expired {
            Some(p) if !p.name.is_empty() => p.name.clone(),
            _ => String::from("OrbytAccount"),
        };
        Self::center_text(canvas, cx, top + 84, bw, &title, FontStyle::Display32, theme.text_primary);
        let sub = match &expired {
            Some(p) => format!("Tu sesión ha caducado. Introduce la contraseña de {} para volver a entrar.", p.email),
            None => String::from(i18n::tr(
                lang,
                "Inicia sesión para usar tu cuenta en OrbytOS y entrar en apps con AccountKit.",
                "Sign in to use your account on OrbytOS and in apps with AccountKit.",
                "Inicia sessió per fer servir el teu compte a OrbytOS i a les apps amb AccountKit.",
            )),
        };
        let mut y = Self::center_par(canvas, cx, top + 126, col_w, &sub, theme.text_secondary) + 14;

        // Correo + contraseña
        Self::draw_group_box(canvas, col_x, y, col_w, 88, theme);
        let label_w = 110;
        let rows: [(u8, &str, &str, &str, bool); 2] = [
            (F_ACC_EMAIL, i18n::tr(lang, "Correo", "Email", "Correu"), &self.acc_email, "nombre@ejemplo.com", false),
            (F_ACC_PASS, i18n::tr(lang, "Contraseña", "Password", "Contrasenya"), &self.acc_pass, i18n::tr(lang, "Obligatoria", "Required", "Obligatòria"), true),
        ];
        for (i, &(id, label, value, ph, masked)) in rows.iter().enumerate() {
            let ry = y + i as i32 * 44;
            if i > 0 {
                Self::draw_row_divider(canvas, col_x, ry, col_w, theme);
            }
            draw_text(canvas, col_x + 16, ry + 14, label, FontStyle::Ui14, theme.text_primary);
            let ir = Rect::new(col_x + label_w, ry + 8, col_w - label_w - 12, 28);
            self.draw_input_box(canvas, ir, value, ph, masked, self.focus_field == id, theme, ctx);
            self.acc_hit(Rect::new(col_x, ry, col_w, 44), AccHit::Field(id));
        }
        y += 100;

        let btn_w = 220.min(col_w);
        let lbl = if expired.is_some() { "Volver a entrar" } else { i18n::tr(lang, "Iniciar sesión", "Sign In", "Inicia sessió") };
        self.acc_button(canvas, Rect::new(cx - btn_w / 2, y, btn_w, 32), lbl, 1, theme, AccHit::Login);
        y += 44;
        y = self.acc_status_line(canvas, cx, y, col_w, theme) + 6;

        // Enlaces
        let forgot = i18n::tr(lang, "¿Has olvidado la contraseña?", "Forgot password?", "Has oblidat la contrasenya?");
        let second = if expired.is_some() {
            i18n::tr(lang, "Usar otra cuenta", "Use another account", "Fes servir un altre compte")
        } else {
            i18n::tr(lang, "Crear una OrbytAccount", "Create an OrbytAccount", "Crea un OrbytAccount")
        };
        let w1 = measure_text(second, FontStyle::Ui12).0;
        let w2 = measure_text(forgot, FontStyle::Ui12).0;
        let lx = cx - (w1 + w2 + 28) / 2;
        self.acc_link(canvas, lx, y, second, theme, if expired.is_some() { AccHit::OtherAccount } else { AccHit::CreateAccount });
        draw_text(canvas, lx + w1 + 10, y, "·", FontStyle::Ui12, theme.text_muted);
        self.acc_link(canvas, lx + w1 + 24, y, forgot, theme, AccHit::Forgot);
        y += 34;

        // Qué incluye
        Self::draw_group_box(canvas, col_x, y, col_w, 3 * 50, theme);
        let feats: [(&str, &str, Color); 3] = [
            ("AccountKit", "Entra en las apps de OrbytOS con un clic, sin crear otra cuenta.", Color::rgb(0, 113, 227)),
            ("Orbit", "La sesión también queda iniciada en account.erikhub.com.", Color::rgb(48, 176, 199)),
            ("Seguridad", "Verificación en dos pasos y OrbytFire, como en la web.", Color::rgb(48, 209, 88)),
        ];
        for (i, (t, d, c)) in feats.iter().enumerate() {
            let ry = y + i as i32 * 50;
            if i > 0 {
                Self::draw_row_divider(canvas, col_x, ry, col_w, theme);
            }
            fill_rounded_rect(canvas, col_x + 14, ry + 13, 24, 24, 6, *c);
            fill_circle_aa(canvas, col_x + 26, ry + 25, 4, Color::WHITE);
            draw_text(canvas, col_x + 50, ry + 8, t, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, col_x + 50, ry + 27, col_w - 62, d, FontStyle::Ui12, theme.text_secondary);
        }
        y += 150 + 12;
        let pw = self.acc_link(canvas, cx - measure_text("Política de privacidad", FontStyle::Ui12).0 / 2, y, "Política de privacidad", theme, AccHit::Privacy);
        let _ = pw;
        y + 20
    }

    #[allow(clippy::too_many_arguments)]
    fn render_account_2fa(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, ctx: &AppContext, p2: &account::Pending2fa) -> i32 {
        let cx = bx + bw / 2;
        let col_w = bw.min(460);
        let col_x = cx - col_w / 2;
        // Candado
        draw_soft_shadow(canvas, cx - 34, top + 6, 68, 68, 18, 10, 50);
        fill_rounded_rect_vgradient(canvas, cx - 34, top + 6, 68, 68, 18, Color::rgb(90, 200, 120), Color::rgb(30, 150, 80));
        fill_rounded_rect(canvas, cx - 14, top + 38, 28, 22, 5, Color::WHITE);
        stroke_rounded_rect(canvas, cx - 9, top + 24, 18, 22, 8, Color::WHITE);
        stroke_rounded_rect(canvas, cx - 8, top + 25, 16, 20, 7, Color::WHITE);
        Self::center_text(canvas, cx, top + 84, bw, "Verificación en dos pasos", FontStyle::Display32, theme.text_primary);
        let who = if p2.name.is_empty() { p2.email.clone() } else { p2.name.clone() };
        let sub = format!("Hola, {}. Confirma que eres tú para terminar de iniciar sesión.", who);
        let mut y = Self::center_par(canvas, cx, top + 126, col_w, &sub, theme.text_secondary) + 14;

        let method = p2.methods.get(self.acc_method).cloned().unwrap_or_default();
        if p2.methods.len() > 1 {
            let labels: Vec<&str> = p2.methods.iter().map(|m| account::method_label(m)).collect();
            let seg = Rect::new(col_x, y, col_w, 28);
            Self::draw_segmented(canvas, seg, &labels, self.acc_method.min(labels.len() - 1), theme);
            let sw = (seg.w - 4) / labels.len() as i32;
            for i in 0..labels.len() {
                self.acc_hit(Rect::new(seg.x + 2 + i as i32 * sw, seg.y, sw, seg.h), AccHit::Method(i));
            }
            y += 40;
        }

        let hint = match method.as_str() {
            "email2fa" => format!("Te enviaremos un código de 6 dígitos a {}.", p2.email),
            "pin" => String::from("Escribe tu PIN de seguridad de 6 dígitos."),
            "totp" => String::from("Escribe el código de 6 dígitos de tu app autenticadora."),
            _ => String::from("Escribe el código de 6 dígitos."),
        };
        let rows = if method == "email2fa" { 2 } else { 1 };
        Self::draw_group_box(canvas, col_x, y, col_w, 44 * rows + 40, theme);
        draw_text_clipped(canvas, col_x + 16, y + 12, col_w - 32, &hint, FontStyle::Ui12, theme.text_secondary);
        let mut ry = y + 40;
        if method == "email2fa" {
            Self::draw_row_divider(canvas, col_x, ry, col_w, theme);
            let lbl = if p2.email_sent { "Reenviar código" } else { "Enviar código" };
            draw_text(canvas, col_x + 16, ry + 14, "Correo", FontStyle::Ui14, theme.text_primary);
            self.acc_button(canvas, Rect::new(col_x + col_w - 160, ry + 8, 146, 28), lbl, 0, theme, AccHit::SendCode);
            ry += 44;
        }
        Self::draw_row_divider(canvas, col_x, ry, col_w, theme);
        draw_text(canvas, col_x + 16, ry + 14, "Código", FontStyle::Ui14, theme.text_primary);
        let ir = Rect::new(col_x + 110, ry + 8, col_w - 122, 28);
        self.draw_input_box(canvas, ir, &self.acc_code, "123456", false, self.focus_field == F_ACC_CODE, theme, ctx);
        self.acc_hit(Rect::new(col_x, ry, col_w, 44), AccHit::Field(F_ACC_CODE));
        y = ry + 56;

        let bw2 = (col_w - 12) / 2;
        self.acc_button(canvas, Rect::new(col_x, y, bw2, 32), "Cancelar", 0, theme, AccHit::Cancel2fa);
        self.acc_button(canvas, Rect::new(col_x + bw2 + 12, y, bw2, 32), "Verificar", 1, theme, AccHit::Verify);
        y += 46;
        self.acc_status_line(canvas, cx, y, col_w, theme) + 10
    }

    fn render_account_info(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, p: &account::Profile) -> i32 {
        let cx = bx + bw / 2;
        Self::acc_avatar(canvas, cx, top + 42, 38, Some(p.initial()), theme);
        let name = if p.name.is_empty() { p.email.clone() } else { p.name.clone() };
        Self::center_text(canvas, cx, top + 90, bw, &name, FontStyle::Display32, theme.text_primary);
        Self::center_text(canvas, cx, top + 130, bw, &p.email, FontStyle::Ui14, theme.text_secondary);
        let mut y = top + 160;
        y = self.acc_status_line(canvas, cx, y, bw, theme);
        y += 8;

        let green = Color::rgb(48, 209, 88);
        let amber = Color::rgb(245, 158, 11);

        // Cuenta
        Self::draw_section_hdr(canvas, bx, y, "CUENTA", theme);
        y += 20;
        let rows: [(&str, String, Option<Color>); 4] = [
            ("Nombre", name.clone(), None),
            (
                "Correo",
                format!("{} · {}", p.email, if p.email_verified { "verificado" } else { "sin verificar" }),
                Some(if p.email_verified { green } else { amber }),
            ),
            ("OrbytID", p.id.clone(), None),
            ("Sincronizado", if p.synced.is_empty() { String::from("—") } else { p.synced.clone() }, None),
        ];
        Self::draw_group_box(canvas, bx, y, bw, rows.len() as i32 * 38, theme);
        for (i, (k, v, c)) in rows.iter().enumerate() {
            let ry = y + i as i32 * 38;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 11, k, FontStyle::Ui12, theme.text_secondary);
            draw_text_clipped(canvas, bx + 140, ry + 11, bw - 156, v, FontStyle::Ui12, c.unwrap_or(theme.text_primary));
        }
        y += rows.len() as i32 * 38 + 16;

        // Seguridad
        Self::draw_section_hdr(canvas, bx, y, "SEGURIDAD", theme);
        y += 20;
        let two = p.two_factor_summary();
        let sec: [(&str, String, bool); 3] = [
            ("Verificación en dos pasos", two, p.email2fa || p.has_pin || p.has_totp),
            ("OrbytFire", String::from(if p.erik_fire { "Activado" } else { "Desactivado" }), p.erik_fire),
            ("Cifrado de datos", String::from(if p.encrypted { "Activado (EE2EE)" } else { "Desactivado" }), p.encrypted),
        ];
        Self::draw_group_box(canvas, bx, y, bw, 3 * 38, theme);
        for (i, (k, v, on)) in sec.iter().enumerate() {
            let ry = y + i as i32 * 38;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 11, k, FontStyle::Ui12, theme.text_secondary);
            fill_circle_aa(canvas, bx + 190, ry + 19, 4, if *on { green } else { theme.text_muted });
            draw_text_clipped(canvas, bx + 202, ry + 11, bw - 218, v, FontStyle::Ui12, theme.text_primary);
        }
        y += 3 * 38 + 16;

        // AccountKit
        Self::draw_section_hdr(canvas, bx, y, "APPS QUE USAN ORBYTACCOUNT (ACCOUNTKIT)", theme);
        y += 20;
        let grants = account::grants();
        if grants.is_empty() {
            Self::draw_group_box(canvas, bx, y, bw, 56, theme);
            draw_text_clipped(canvas, bx + 16, y + 10, bw - 32, "Ninguna app ha usado tu cuenta todavía.", FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, bx + 16, y + 29, bw - 32, "Cuando una app use \"Continuar con OrbytAccount\" aparecerá aquí.", FontStyle::Ui12, theme.text_muted);
            y += 56;
        } else {
            let h = grants.len() as i32 * 50;
            Self::draw_group_box(canvas, bx, y, bw, h, theme);
            for (i, g) in grants.iter().enumerate() {
                let ry = y + i as i32 * 50;
                if i > 0 {
                    Self::draw_row_divider(canvas, bx, ry, bw, theme);
                }
                fill_rounded_rect_vgradient(canvas, bx + 14, ry + 10, 30, 30, 8, theme.accent.lerp(Color::WHITE, 30), theme.accent);
                let ini = g.app_name.chars().next().unwrap_or('A').to_ascii_uppercase();
                let mut b = [0u8; 4];
                Self::center_text(canvas, bx + 29, ry + 17, 30, ini.encode_utf8(&mut b), FontStyle::Ui14Bold, Color::WHITE);
                draw_text_clipped(canvas, bx + 56, ry + 8, bw - 170, &g.app_name, FontStyle::Ui14Bold, theme.text_primary);
                let detail = format!("Desde {} · correo {}", g.since, if g.share_email { "compartido" } else { "oculto" });
                draw_text_clipped(canvas, bx + 56, ry + 27, bw - 170, &detail, FontStyle::Ui12, theme.text_secondary);
                self.acc_button(canvas, Rect::new(bx + bw - 100, ry + 11, 86, 26), "Quitar", 2, theme, AccHit::Revoke(i));
            }
            y += h;
        }
        y += 18;

        let bw3 = (bw - 24) / 3;
        self.acc_button(canvas, Rect::new(bx, y, bw3, 30), "Actualizar", 0, theme, AccHit::Refresh);
        self.acc_button(canvas, Rect::new(bx + bw3 + 12, y, bw3, 30), "Gestionar en la web", 0, theme, AccHit::ManageWeb);
        self.acc_button(canvas, Rect::new(bx + (bw3 + 12) * 2, y, bw - (bw3 + 12) * 2, 30), "Cerrar sesión", 2, theme, AccHit::Logout);
        y + 30
    }

    fn on_account_click(&mut self, mx: i32, my: i32) -> AppAction {
        let hit = self.acc_hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|&(_, h)| h);
        let Some(hit) = hit else {
            self.focus_field = 0;
            return AppAction::None;
        };
        let busy = self.acc_busy.is_some();
        match hit {
            AccHit::Field(f) => self.focus_field = f,
            AccHit::Login if !busy => self.start_acc(AccOp::Login),
            AccHit::SendCode if !busy => self.start_acc(AccOp::SendCode),
            AccHit::Verify if !busy => self.start_acc(AccOp::Verify),
            AccHit::Refresh if !busy => self.start_acc(AccOp::Refresh { loud: true }),
            AccHit::Logout if !busy => self.start_acc(AccOp::Logout),
            AccHit::Method(i) => {
                self.acc_method = i;
                self.acc_code.clear();
                self.acc_msg.clear();
                self.focus_field = F_ACC_CODE;
            }
            AccHit::Cancel2fa if !busy => {
                account::cancel_2fa();
                self.acc_code.clear();
                self.acc_msg.clear();
                self.focus_field = F_ACC_PASS;
            }
            AccHit::OtherAccount if !busy => {
                account::forget_local();
                self.acc_email.clear();
                self.acc_pass.clear();
                self.acc_msg.clear();
                self.focus_field = F_ACC_EMAIL;
            }
            AccHit::Revoke(i) => {
                if let Some(g) = account::grants().get(i) {
                    account::revoke_grant(&g.app_id);
                    self.acc_set_msg(format!("{} ya no puede usar tu OrbytAccount", g.app_name), true);
                }
            }
            AccHit::CreateAccount | AccHit::ManageWeb => return AppAction::OpenUrl(String::from(account::WEB_URL)),
            AccHit::Forgot => return AppAction::OpenUrl(String::from(account::WEB_URL)),
            AccHit::Privacy => return AppAction::OpenUrl(String::from(account::PRIVACY_URL)),
            _ => {}
        }
        AppAction::None
    }

    /// Teclado de los campos de OrbytAccount. Devuelve false si la tecla no era para ellos.
    fn on_account_key(&mut self, key: KeyEvent) -> bool {
        let f = self.focus_field;
        if !matches!(f, F_ACC_EMAIL | F_ACC_PASS | F_ACC_CODE) {
            return false;
        }
        let push = |buf: &mut String, c: char| {
            let limit = match f {
                F_ACC_EMAIL => 96,
                F_ACC_PASS => 72,
                _ => 6,
            };
            if f == F_ACC_CODE && !c.is_ascii_digit() {
                return;
            }
            if f == F_ACC_EMAIL && c == ' ' {
                return;
            }
            if buf.chars().count() < limit {
                buf.push(c);
            }
        };
        let busy = self.acc_busy.is_some();
        if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            let clip = crate::clipboard::get_text();
            for c in clip.trim().chars().filter(|c| !c.is_control()) {
                match f {
                    F_ACC_EMAIL => push(&mut self.acc_email, c),
                    F_ACC_PASS => push(&mut self.acc_pass, c),
                    _ => push(&mut self.acc_code, c),
                }
            }
            return true;
        }
        match key.code {
            KeyCode::Tab if f != F_ACC_CODE => {
                self.focus_field = if f == F_ACC_EMAIL { F_ACC_PASS } else { F_ACC_EMAIL };
            }
            KeyCode::Escape => self.focus_field = 0,
            KeyCode::Backspace => {
                match f {
                    F_ACC_EMAIL => self.acc_email.pop(),
                    F_ACC_PASS => self.acc_pass.pop(),
                    _ => self.acc_code.pop(),
                };
            }
            KeyCode::Enter => {
                if busy {
                    return true;
                }
                match f {
                    F_ACC_EMAIL => self.focus_field = F_ACC_PASS,
                    F_ACC_PASS => self.start_acc(AccOp::Login),
                    _ => self.start_acc(AccOp::Verify),
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                match f {
                    F_ACC_EMAIL => push(&mut self.acc_email, c),
                    F_ACC_PASS => push(&mut self.acc_pass, c),
                    _ => push(&mut self.acc_code, c),
                }
                if f == F_ACC_CODE && self.acc_code.len() == 6 && !busy {
                    // Como en iOS: al escribir el sexto dígito se verifica solo.
                    self.start_acc(AccOp::Verify);
                }
            }
            _ => {}
        }
        true
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32, ctx: &AppContext) -> AppAction {
        if self.format_pass_modal {
            let (m, _input_r, cancel_r, ok_r) = Self::format_pass_rects(rect);
            if !m.contains(mx, my) || cancel_r.contains(mx, my) {
                self.close_format_pass_modal();
                return AppAction::None;
            }
            if ok_r.contains(mx, my) {
                return self.try_confirm_format_pass();
            }
            return AppAction::None;
        }

        if mx < rect.x + SIDEBAR_W {
            let search_r = Rect::new(rect.x + 12, rect.y + 12, SIDEBAR_W - 24, 28);
            if search_r.contains(mx, my) {
                self.focus_field = 8;
                return AppAction::None;
            }
            if self.search_query.trim().is_empty() && Self::account_card_rect(rect).contains(mx, my) {
                self.set_tab(SettingsTab::Account);
                return AppAction::None;
            }
            for (t, row_r, _) in self.sidebar_row_rects(rect, ctx.lang) {
                if row_r.contains(mx, my) && self.side_viewport(rect).contains(mx, my) {
                    self.set_tab(t);
                    return AppAction::None;
                }
            }
            self.focus_field = 0;
            return AppAction::None;
        }

        let (bx, bw) = Self::body_bounds(rect);
        let top = rect.y + 18 - self.scroll_y;
        let y = top + 50;
        let p = prefs::snapshot();

        if matches!(
            self.tab,
            SettingsTab::Accessibility | SettingsTab::Input | SettingsTab::Sharing | SettingsTab::Desktop | SettingsTab::Storage | SettingsTab::Update | SettingsTab::Ai
        ) {
            self.focus_field = 0;
            return self.x_click(mx, my).unwrap_or(AppAction::None);
        }

        match self.tab {
            SettingsTab::Account => return self.on_account_click(mx, my),
            SettingsTab::Network => {
                self.focus_field = 0;
                return self.x_click(mx, my).unwrap_or(AppAction::None);
            }
            SettingsTab::Bluetooth => {
                self.focus_field = 0;
                return self.x_click(mx, my).unwrap_or(AppAction::None);
            }
            SettingsTab::Appearance => {
                let card_w = (bw - 18) / 2;
                let card_h = 94;
                for (i, &mode) in [ThemeMode::Dark, ThemeMode::Light].iter().enumerate() {
                    let cx = bx + 14 + i as i32 * (card_w - 6);
                    let cw = card_w - 14;
                    if mx >= cx && mx < cx + cw && my >= y + 14 && my < y + 14 + card_h + 24 {
                        return AppAction::SetTheme(mode);
                    }
                }
                let acc_y = y + card_h + 80;
                let step = ((bw - 40) / AccentColor::ALL.len().max(1) as i32).max(48);
                for (i, &acc) in AccentColor::ALL.iter().enumerate() {
                    let cx = bx + 28 + i as i32 * step;
                    if (mx - cx).abs() <= 18 && (my - (acc_y + 28)).abs() <= 18 {
                        return AppAction::SetAccent(acc);
                    }
                }
            }
            SettingsTab::Wallpaper => {
                let card_w = (bw - 44) / 2;
                let card_h = 104;
                for (i, &wk) in WallpaperKind::ALL.iter().enumerate() {
                    let col = (i % 2) as i32;
                    let row = (i / 2) as i32;
                    let cx = bx + 14 + col * (card_w + 16);
                    let cy = y + 14 + row * (card_h + 34);
                    if mx >= cx && mx < cx + card_w && my >= cy && my < cy + card_h + 22 {
                        return AppAction::SetWallpaper(wk);
                    }
                }
            }
            SettingsTab::Display => {
                if Rect::new(bx + bw - 92, y + 9, 34, 24).contains(mx, my) {
                    prefs::set_brightness(p.brightness.saturating_sub(10));
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 50, y + 9, 34, 24).contains(mx, my) {
                    prefs::set_brightness(p.brightness.saturating_add(10));
                    return AppAction::None;
                }
                let slider = Rect::new(bx + 16, y + 42, bw - 32, 22);
                if slider.contains(mx, my) {
                    let pct = 30 + ((mx - slider.x).clamp(0, (slider.w).max(0)) * 70) / slider.w.max(1);
                    prefs::set_brightness(pct as u8);
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 60, y + 80, 48, 30).contains(mx, my) {
                    prefs::toggle_night_shift();
                    return AppAction::None;
                }
                let cy2 = y + 132;
                let seg_r = Rect::new(bx + bw - 266, cy2 + 8, 250, 26);
                if seg_r.contains(mx, my) {
                    let idx = (((mx - seg_r.x) * 4) / seg_r.w.max(1)).clamp(0, 3) as usize;
                    prefs::set_auto_lock_mins([0u16, 2, 5, 15][idx]);
                    return AppAction::None;
                }
            }
            SettingsTab::Sound => {
                if Rect::new(bx + bw - 92, y + 9, 34, 24).contains(mx, my) {
                    prefs::set_volume(p.volume.saturating_sub(10));
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 50, y + 9, 34, 24).contains(mx, my) {
                    prefs::set_volume(p.volume.saturating_add(10));
                    return AppAction::None;
                }
                let slider = Rect::new(bx + 16, y + 42, bw - 32, 22);
                if slider.contains(mx, my) {
                    let pct = ((mx - slider.x).clamp(0, (slider.w).max(0)) * 100) / slider.w.max(1);
                    prefs::set_volume(pct as u8);
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 60, y + 80, 48, 30).contains(mx, my) {
                    prefs::toggle_mute();
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 60, y + 124, 48, 30).contains(mx, my) {
                    prefs::toggle_alert_sounds();
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 60, y + 168, 48, 30).contains(mx, my) {
                    crate::notifications::toggle_dnd();
                    return AppAction::None;
                }
                if Rect::new(bx + 16, y + 220 + 10, 136, 26).contains(mx, my) {
                    if p.muted || p.volume == 0 {
                        self.sound_feedback = i18n::tr(ctx.lang, "Audio silenciado", "Audio muted", "Àudio silenciat");
                    } else {
                        io::pc_speaker_beep(880, 90);
                        self.sound_feedback = i18n::tr(ctx.lang, "Tono PIT 880 Hz reproducido", "880 Hz tone played", "To reproduït");
                        crate::notifications::push(
                            "orbyt_settings",
                            "Ajustes",
                            "Prueba de sonido",
                            "Las notificaciones y alertas están activas.",
                            crate::notifications::NotifKind::Info,
                        );
                    }
                    return AppAction::None;
                }
            }
            SettingsTab::Language => {
                let lw = (bw - 44) / 3;
                for (i, &l) in Language::ALL.iter().enumerate() {
                    if Rect::new(bx + 16 + i as i32 * (lw + 6), y + 40, lw, 30).contains(mx, my) {
                        prefs::set_language(l);
                        return AppAction::SetLanguage(l);
                    }
                }
                if Rect::new(bx + bw - 60, y + 92, 48, 30).contains(mx, my) {
                    prefs::set_rion_toolbar(!p.rion_toolbar);
                    return AppAction::None;
                }
                let y2 = y + 148;
                let cpw = ((bw - 32 - 5 * 6) / 6).max(52);
                for (i, &(_, full)) in COUNTRY_PILLS.iter().enumerate() {
                    if Rect::new(bx + 16 + i as i32 * (cpw + 6), y2 + 38, cpw, 24).contains(mx, my) {
                        prefs::set_country(full);
                        return AppAction::None;
                    }
                }
                let clk_r = Rect::new(bx + bw - 196, y2 + 80, 180, 26);
                if clk_r.contains(mx, my) {
                    prefs::set_clock_24h(mx < clk_r.x + clk_r.w / 2);
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 98, y2 + 126, 38, 24).contains(mx, my) {
                    prefs::adjust_tz(-1);
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 52, y2 + 126, 38, 24).contains(mx, my) {
                    prefs::adjust_tz(1);
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 120, y2 + 170, 106, 24).contains(mx, my) {
                    match orbyt_kernel::net::ntp::sync("pool.ntp.org", 3500) {
                        Ok(delta) => {
                            self.ntp_feedback = format!("OK ({:+} s)", delta);
                            self.ntp_ok = true;
                            crate::notifications::push(
                                "orbyt_settings",
                                "Ajustes",
                                "Hora sincronizada (NTP)",
                                &format!("Reloj ajustado ({:+} s respecto al RTC)", delta),
                                crate::notifications::NotifKind::Success,
                            );
                        }
                        Err(e) => {
                            self.ntp_feedback = String::from(e);
                            self.ntp_ok = false;
                        }
                    }
                    return AppAction::None;
                }
                let y3 = y2 + 220;
                let kw = ((bw - 32 - 5 * 6) / 6).max(48);
                for (i, &kl) in KeyboardLayout::ALL.iter().enumerate() {
                    if Rect::new(bx + 16 + i as i32 * (kw + 6), y3 + 38, kw, 24).contains(mx, my) {
                        prefs::set_kbd_layout(kl);
                        return AppAction::None;
                    }
                }
                let clear_r = Rect::new(bx + bw - 74, y3 + 80, 58, 24);
                let test_r = Rect::new(bx + 124, y3 + 80, (clear_r.x - (bx + 124) - 8).max(120), 24);
                if test_r.contains(mx, my) {
                    self.focus_field = 4;
                    return AppAction::None;
                }
                if clear_r.contains(mx, my) {
                    self.kbd_test_input.clear();
                    self.focus_field = 4;
                    return AppAction::None;
                }
                self.focus_field = 0;
            }
            SettingsTab::Security => {
                let mut fy = y + 48;
                let input_x = bx + 164;
                let input_w = (bw - 180).max(140);
                if p.has_password {
                    if Rect::new(input_x, fy, input_w, 26).contains(mx, my) {
                        self.focus_field = 7;
                        return AppAction::None;
                    }
                    fy += 34;
                }
                if Rect::new(input_x, fy, input_w, 26).contains(mx, my) {
                    self.focus_field = 5;
                    return AppAction::None;
                }
                fy += 34;
                if Rect::new(input_x, fy, input_w, 26).contains(mx, my) {
                    self.focus_field = 6;
                    return AppAction::None;
                }
                fy += 38;
                if Rect::new(bx + 16, fy, 152, 26).contains(mx, my) {
                    self.submit_security_password();
                    return AppAction::None;
                }
                if p.has_password && Rect::new(bx + 176, fy, 128, 26).contains(mx, my) {
                    match prefs::clear_password(&self.pass_cur_input) {
                        Ok(()) => {
                            self.pass_cur_input.clear();
                            self.pass_new_input.clear();
                            self.pass_conf_input.clear();
                            self.focus_field = 0;
                            self.sec_feedback = String::from("Contraseña eliminada • /System bloqueado");
                            self.sec_feedback_ok = true;
                        }
                        Err(e) => {
                            self.sec_feedback = String::from(e);
                            self.sec_feedback_ok = false;
                        }
                    }
                    return AppAction::None;
                }
                // AppCheck hit regions (recorded during render_security)
                let hit_action = self
                    .sec_hits
                    .borrow()
                    .iter()
                    .find(|(r, _)| r.contains(mx, my))
                    .map(|(_, h)| h.clone());
                if let Some(hit) = hit_action {
                    match hit {
                        SecHit::AppCheckScanAll => {
                            let res = crate::appcheck::scan_all_installed();
                            let alerts = res
                                .iter()
                                .filter(|(_, rep)| matches!(rep.verdict, crate::appcheck::Verdict::Suspicious | crate::appcheck::Verdict::Malware))
                                .count();
                            self.appcheck_last_summary = if alerts == 0 {
                                format!("Último escaneo: {} apps analizadas, 0 amenazas.", res.len())
                            } else {
                                format!("Último escaneo: {} apps analizadas, {} con alerta.", res.len(), alerts)
                            };
                            self.sec_feedback = self.appcheck_last_summary.clone();
                            self.sec_feedback_ok = alerts == 0;
                        }
                        SecHit::AppCheckSelfTest => {
                            let cases = crate::appcheck::run_selftest();
                            let passed = cases.iter().filter(|(_, _, _, ok)| *ok).count();
                            self.appcheck_last_summary = format!(
                                "Autotest IA AppCheck: {}/{} muestras de malware/benignas clasificadas bien.",
                                passed,
                                cases.len()
                            );
                            self.sec_feedback = self.appcheck_last_summary.clone();
                            self.sec_feedback_ok = passed == cases.len();
                        }
                        SecHit::AppCheckDeleteQuarantine(qname) => {
                            match crate::appcheck::delete_quarantined(&qname) {
                                Ok(()) => {
                                    self.sec_feedback = format!("AppCheck: '{}' eliminado de cuarentena", qname);
                                    self.sec_feedback_ok = true;
                                }
                                Err(e) => {
                                    self.sec_feedback = e;
                                    self.sec_feedback_ok = false;
                                }
                            }
                        }
                    }
                    return AppAction::None;
                }
                // KeySign: botones (misma geometría que render_security).
                let sec_y = top + 48;
                let card1_h = if p.has_password { 212 } else { 176 };
                let ks_y = sec_y + card1_h + 14 + 20 + 288 + 14 + 20;
                // Row 1: Exportar .ks
                if Rect::new(bx + bw - 108, ks_y + 36 + 6, 92, 24).contains(mx, my) {
                    match crate::keysign::export_local_ks("/Users/orbyt/Downloads/orbytos_cert.ks") {
                        Ok((p, cnt)) => {
                            self.sec_feedback = format!("KeySign: exportado {} ({} programas)", p, cnt);
                            self.sec_feedback_ok = true;
                        }
                        Err(e) => {
                            self.sec_feedback = e;
                            self.sec_feedback_ok = false;
                        }
                    }
                    return AppAction::None;
                }
                // Row 2: Craft Developer (OrbytAccount developerprogram.html)
                if Rect::new(bx + bw - 108, ks_y + 72 + 6, 92, 24).contains(mx, my) {
                    return AppAction::OpenUrl(String::from(crate::account::DEVELOPER_URL));
                }
                let ks_lists = crate::keysign::load_ks_lists();
                for (i, list) in ks_lists.iter().enumerate() {
                    let ry = ks_y + (3 + i) as i32 * 36;
                    if Rect::new(bx + bw - 96, ry + 6, 80, 24).contains(mx, my) {
                        match crate::keysign::remove_ks_list(&list.id) {
                            Ok(rem) => {
                                self.sec_feedback = format!("KeySign: lista '{}' eliminada", rem.name);
                                self.sec_feedback_ok = true;
                            }
                            Err(e) => {
                                self.sec_feedback = e;
                                self.sec_feedback_ok = false;
                            }
                        }
                        return AppAction::None;
                    }
                }
                let certs_h = (3 + ks_lists.len()) as i32 * 36;
                let apps_y = ks_y + certs_h + 14 + 20;
                let installed_apps = crate::orp::installed_apps();
                for (i, app) in installed_apps.iter().enumerate() {
                    let ry = apps_y + i as i32 * 36;
                    let verified = crate::keysign::verify_orp_file(&app.pkg_path)
                        .map(|(_, st)| st.is_verified())
                        .unwrap_or(false);
                    if !verified && Rect::new(bx + bw - 96, ry + 6, 80, 24).contains(mx, my) {
                        match crate::keysign::sign_orp_file(&app.pkg_path) {
                            Ok((rec, _)) => {
                                self.sec_feedback = format!("KeySign: '{}' firmado ({})", rec.name, rec.cert_id);
                                self.sec_feedback_ok = true;
                            }
                            Err(e) => {
                                self.sec_feedback = e;
                                self.sec_feedback_ok = false;
                            }
                        }
                        return AppAction::None;
                    }
                }
                if self.cv_busy.is_none() {
                    let cv_hits = self.cv_hits.borrow().clone();
                    for (r, h) in cv_hits.into_iter().rev() {
                        if !r.contains(mx, my) {
                            continue;
                        }
                        match h {
                            CvHit::Field(f) => {
                                self.focus_field = f;
                                self.cv_feedback.clear();
                            }
                            CvHit::Enable => self.start_cv(CvOp::Enable),
                            CvHit::ToggleShow => self.cv_show_key = !self.cv_show_key,
                            CvHit::CopyKey => {
                                let k = orbyt_kernel::corevault::recovery_key()
                                    .unwrap_or_else(prefs::corevault_recovery_key);
                                if !k.is_empty() {
                                    crate::clipboard::set_text(&k);
                                    self.cv_feedback = String::from("Clave CoreVault copiada al portapapeles");
                                    self.cv_feedback_ok = true;
                                }
                            }
                            CvHit::RegenArm => {
                                self.cv_confirm_regen = true;
                                self.cv_feedback.clear();
                            }
                            CvHit::RegenCancel => self.cv_confirm_regen = false,
                            CvHit::RegenConfirm => self.start_cv(CvOp::RegenKey),
                            CvHit::BackupKey => self.start_cv(CvOp::BackupKey),
                            CvHit::GoAccount => return AppAction::OpenSettingsTab(SettingsTab::Account),
                            CvHit::DisableArm => {
                                self.cv_confirm_disable = true;
                                self.cv_os_pass.clear();
                                self.focus_field = F_CV_OS_PASS;
                                self.cv_feedback.clear();
                            }
                            CvHit::DisableCancel => {
                                self.cv_confirm_disable = false;
                                self.cv_os_pass.clear();
                                self.focus_field = 0;
                            }
                            CvHit::DisableConfirm => self.start_cv(CvOp::Disable),
                        }
                        return AppAction::None;
                    }
                }
                self.focus_field = 0;
            }
            SettingsTab::System => {
                let sy = top + 108 + 164;
                let pm_r = Rect::new(bx + bw - 266, sy + 8, 250, 26);
                if pm_r.contains(mx, my) {
                    let idx = (((mx - pm_r.x) * 3) / pm_r.w.max(1)).clamp(0, 2) as usize;
                    prefs::set_power_mode(PowerMode::ALL[idx]);
                    return AppAction::None;
                }
                let bw3 = (bw - 48) / 3;
                if Rect::new(bx + 16, sy + 56, bw3, 26).contains(mx, my) {
                    return AppAction::LockScreen;
                }
                if Rect::new(bx + 24 + bw3, sy + 56, bw3, 26).contains(mx, my) {
                    return AppAction::Reboot;
                }
                if Rect::new(bx + 32 + bw3 * 2, sy + 56, bw3, 26).contains(mx, my) {
                    return AppAction::Shutdown;
                }
                let ry = sy + 108;
                if !self.confirm_format {
                    if Rect::new(bx + 16, ry + 50, 176, 24).contains(mx, my) {
                        self.confirm_format = true;
                        return AppAction::None;
                    }
                } else {
                    if Rect::new(bx + 16, ry + 50, 196, 24).contains(mx, my) {
                        if prefs::has_password() {
                            self.format_pass_modal = true;
                            self.format_pass_input.clear();
                            self.format_pass_err = None;
                            return AppAction::None;
                        }
                        return AppAction::FactoryReset;
                    }
                    if Rect::new(bx + 220, ry + 50, 96, 24).contains(mx, my) {
                        self.confirm_format = false;
                        return AppAction::None;
                    }
                }
            }
            SettingsTab::Accessibility | SettingsTab::Input | SettingsTab::Sharing | SettingsTab::Desktop | SettingsTab::Storage | SettingsTab::Update | SettingsTab::Ai => {}
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if self.format_pass_modal {
            if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                for ch in crate::clipboard::get_text().chars().filter(|c| !c.is_control()) {
                    if self.format_pass_input.len() >= 40 {
                        break;
                    }
                    self.format_pass_input.push(ch);
                    self.format_pass_err = None;
                }
                return AppAction::None;
            }
            match key.code {
                KeyCode::Escape => self.close_format_pass_modal(),
                KeyCode::Backspace => {
                    self.format_pass_input.pop();
                    self.format_pass_err = None;
                }
                KeyCode::Enter => return self.try_confirm_format_pass(),
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.format_pass_input.len() < 40 => {
                    self.format_pass_input.push(c);
                    self.format_pass_err = None;
                }
                _ => {}
            }
            return AppAction::None;
        }

        if self.tab == SettingsTab::Account && self.on_account_key(key) {
            return AppAction::None;
        }

        if key.ctrl {
            match key.code {
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    let s = match self.focus_field {
                        1 => Some(self.wifi_ssid_input.as_str()),
                        3 => Some(self.bt_name_input.as_str()),
                        4 => Some(self.kbd_test_input.as_str()),
                        8 => Some(self.search_query.as_str()),
                        _ => None,
                    };
                    if let Some(txt) = s {
                        if !txt.is_empty() {
                            crate::clipboard::set_text(txt);
                        }
                    }
                    return AppAction::None;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    let s = match self.focus_field {
                        1 => Some(&mut self.wifi_ssid_input),
                        3 => Some(&mut self.bt_name_input),
                        4 => Some(&mut self.kbd_test_input),
                        8 => Some(&mut self.search_query),
                        _ => None,
                    };
                    if let Some(buf) = s {
                        if !buf.is_empty() {
                            crate::clipboard::set_text(buf);
                            buf.clear();
                        }
                    }
                    return AppAction::None;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    let clip = crate::clipboard::get_text();
                    let limit = match self.focus_field {
                        1 => 32,
                        2 => 63,
                        4 => 48,
                        _ => 40,
                    };
                    let target = match self.focus_field {
                        1 => Some(&mut self.wifi_ssid_input),
                        2 => Some(&mut self.wifi_pass_input),
                        3 => Some(&mut self.bt_name_input),
                        4 => Some(&mut self.kbd_test_input),
                        5 => Some(&mut self.pass_new_input),
                        6 => Some(&mut self.pass_conf_input),
                        7 => Some(&mut self.pass_cur_input),
                        8 => Some(&mut self.search_query),
                        F_CV_OS_PASS => Some(&mut self.cv_os_pass),
                        F_CV_ACC_PASS => Some(&mut self.cv_acc_pass),
                        _ => None,
                    };
                    if let Some(buf) = target {
                        for ch in clip.chars().filter(|c| !c.is_control()) {
                            if buf.len() >= limit {
                                break;
                            }
                            buf.push(ch);
                        }
                    }
                    return AppAction::None;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Tab => {
                if self.tab == SettingsTab::Network && self.wifi_sel.as_deref() == Some("") {
                    self.focus_field = if self.focus_field == 1 { 2 } else { 1 };
                }
                if self.tab == SettingsTab::Security {
                    let has_p = prefs::has_password();
                    self.focus_field = match self.focus_field {
                        7 => 5,
                        5 => 6,
                        6 => if has_p { 7 } else { 5 },
                        _ => 5,
                    };
                }
            }
            KeyCode::Escape => {
                if self.focus_field == 8 && !self.search_query.is_empty() {
                    self.search_query.clear();
                } else {
                    self.focus_field = 0;
                }
            }
            KeyCode::Backspace => match self.focus_field {
                1 => { self.wifi_ssid_input.pop(); }
                2 => { self.wifi_pass_input.pop(); }
                3 => { self.bt_name_input.pop(); }
                4 => { self.kbd_test_input.pop(); }
                5 => { self.pass_new_input.pop(); }
                6 => { self.pass_conf_input.pop(); }
                7 => { self.pass_cur_input.pop(); }
                8 => { self.search_query.pop(); }
                F_CV_OS_PASS => { self.cv_os_pass.pop(); }
                F_CV_ACC_PASS => { self.cv_acc_pass.pop(); }
                _ => {}
            },
            KeyCode::Enter => match self.focus_field {
                1 | 2 => {
                    self.wifi_join();
                }
                3 => {
                    let nm = if self.bt_name_input.trim().is_empty() { "Orbyt Audio" } else { self.bt_name_input.trim() };
                    if prefs::pair_bt_device(nm, self.bt_kind) {
                        self.bt_name_input.clear();
                    }
                    self.focus_field = 0;
                }
                5 | 6 | 7 => self.submit_security_password(),
                F_CV_OS_PASS => {
                    if orbyt_kernel::corevault::is_enabled() && self.cv_confirm_disable {
                        self.start_cv(CvOp::Disable);
                    } else if !orbyt_kernel::corevault::is_enabled() {
                        self.start_cv(CvOp::Enable);
                    }
                }
                F_CV_ACC_PASS => {
                    if orbyt_kernel::corevault::is_enabled() {
                        self.start_cv(CvOp::BackupKey);
                    }
                }
                8 => {
                    if let Some((tab, _)) = self.filtered_entries(prefs::language()).into_iter().next() {
                        self.set_tab(tab);
                    }
                }
                _ => {}
            },
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => match self.focus_field {
                1 if self.wifi_ssid_input.len() < 32 => self.wifi_ssid_input.push(c),
                2 if self.wifi_pass_input.len() < 63 => self.wifi_pass_input.push(c),
                3 if self.bt_name_input.len() < 40 => self.bt_name_input.push(c),
                4 if self.kbd_test_input.len() < 48 => self.kbd_test_input.push(c),
                5 if self.pass_new_input.len() < 40 => self.pass_new_input.push(c),
                6 if self.pass_conf_input.len() < 40 => self.pass_conf_input.push(c),
                7 if self.pass_cur_input.len() < 40 => self.pass_cur_input.push(c),
                F_CV_OS_PASS if self.cv_os_pass.len() < 64 => self.cv_os_pass.push(c),
                F_CV_ACC_PASS if self.cv_acc_pass.len() < 64 => self.cv_acc_pass.push(c),
                8 if self.search_query.len() < 32 => {
                    self.search_query.push(c);
                    if let Some((tab, _)) = self.filtered_entries(prefs::language()).into_iter().next() {
                        self.tab = tab;
                        self.side_reveal.set(true);
                        self.scroll_y = 0;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        AppAction::None
    }
}

// ───────────────────── Paneles nuevos: accesibilidad, ratón, compartir… ─────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum XOpt {
    Contrast,
    Transparency,
    BoldCursor,
    Filter,
    FilterPct,
    Pointer,
    Zoom,
    ZoomLvl,
    Motion,
    Flash,
    Speed,
    Swap,
    Natural,
    Seconds,
    Date,
    Drop,
    Previews,
    Sleep,
    BkSoli,
    BkRemind,
    UpdCheck,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XHit {
    Toggle(XOpt),
    Choice(XOpt, u8),
    Slider(XOpt),
    Open(crate::apps::AppId),
    UpdSearch,
    UpdInstall,
    UpdRestart,
    AiSwitch,
    AiDownload,
    AiPause,
    AiDelete,
    AiKeep,
    AiAsk,
    BtSwitch,
    BtSearch,
    BtConnect([u8; 6]),
    BtForget([u8; 6]),
    WifiSwitch,
    Airplane,
    WifiSearch,
    WifiPick(u8),
    WifiForget(u8),
    WifiOther,
    WifiField(u8),
    WifiJoin,
}

const SLEEP_CHOICES: [u16; 5] = [0, 5, 10, 30, 60];

impl SettingsApp {
    fn x_switch_row(&self, canvas: &mut Canvas, bx: i32, y: i32, bw: i32, label: &str, sub: &str, on: bool, opt: XOpt, theme: &Theme) -> i32 {
        let h = if sub.is_empty() { 44 } else { 58 };
        draw_text_clipped(canvas, bx + 16, y + 13, bw - 90, label, FontStyle::Ui14, theme.text_primary);
        if !sub.is_empty() {
            draw_text_clipped(canvas, bx + 16, y + 33, bw - 90, sub, FontStyle::Ui12, theme.text_secondary);
        }
        Self::draw_switch(canvas, bx + bw - 54, y + (h - 21) / 2, on, theme);
        self.x_hits.borrow_mut().push((Rect::new(bx, y, bw, h), XHit::Toggle(opt)));
        y + h
    }

    fn x_choice_row(&self, canvas: &mut Canvas, bx: i32, y: i32, bw: i32, label: &str, labels: &[&str], idx: usize, opt: XOpt, theme: &Theme) -> i32 {
        let seg_w = (labels.len() as i32 * 74).min(bw - 180).max(labels.len() as i32 * 40);
        draw_text_clipped(canvas, bx + 16, y + 13, bw - seg_w - 40, label, FontStyle::Ui14, theme.text_primary);
        let r = Rect::new(bx + bw - 16 - seg_w, y + 9, seg_w, 26);
        Self::draw_segmented(canvas, r, labels, idx, theme);
        let n = labels.len().max(1) as i32;
        let mut hits = self.x_hits.borrow_mut();
        for i in 0..n {
            let x0 = r.x + i * r.w / n;
            let x1 = r.x + (i + 1) * r.w / n;
            hits.push((Rect::new(x0, r.y, x1 - x0, r.h), XHit::Choice(opt, i as u8)));
        }
        y + 44
    }

    fn x_slider_row(&self, canvas: &mut Canvas, bx: i32, y: i32, bw: i32, label: &str, value_lbl: &str, val: u8, lo: u8, hi: u8, opt: XOpt, theme: &Theme) -> i32 {
        draw_text_clipped(canvas, bx + 16, y + 12, bw - 120, label, FontStyle::Ui14, theme.text_primary);
        let vw = measure_text(value_lbl, FontStyle::Ui12).0;
        draw_text(canvas, bx + bw - 16 - vw, y + 13, value_lbl, FontStyle::Ui12, theme.text_secondary);
        let r = Rect::new(bx + 16, y + 34, bw - 32, 20);
        Self::draw_slider(canvas, r, val, lo, hi, theme);
        self.x_hits.borrow_mut().push((Rect::new(r.x - 6, r.y - 4, r.w + 12, r.h + 8), XHit::Slider(opt)));
        y + 62
    }

    /// Fondo de una tarjeta de altura conocida; devuelve la `y` de su primera fila.
    fn x_card(&self, canvas: &mut Canvas, bx: i32, y: i32, bw: i32, theme: &Theme, height: i32) -> i32 {
        Self::draw_group_box(canvas, bx, y, bw, height, theme);
        y
    }

    fn render_accessibility(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let a = prefs::a11y();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Accesibilidad", "Accessibility", "Accessibilitat"),
            i18n::tr(lang, "Visión, movimiento, audición y lupa. Atajos: Ctrl+Alt+Z lupa, Ctrl+Alt+8 invertir colores.", "Vision, motion, hearing and zoom. Shortcuts: Ctrl+Alt+Z zoom, Ctrl+Alt+8 invert colours.", "Visió, moviment, audició i lupa. Dreceres: Ctrl+Alt+Z lupa, Ctrl+Alt+8 invertir colors."),
            theme,
        );

        // Visión
        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "VISIÓN", "VISION", "VISIÓ"), theme);
        y += 18;
        let filter_on = a.color_filter != prefs::ColorFilter::None;
        // Contraste, transparencia, cursor, filtro (título + selector), [intensidad], puntero.
        let h = 58 + 58 + 44 + 70 + 44 + if filter_on { 62 } else { 0 };
        let c0 = self.x_card(canvas, bx, y, bw, theme, h);
        let mut r = c0;
        r = self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Aumentar contraste", "Increase contrast", "Augmentar contrast"), i18n::tr(lang, "Bordes más marcados y texto más oscuro.", "Stronger borders and darker text.", "Vores més marcades i text més fosc."), a.increase_contrast, XOpt::Contrast, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        r = self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Reducir transparencia", "Reduce transparency", "Reduir transparència"), i18n::tr(lang, "Fondos opacos en vez de cristal y desenfoque.", "Solid backgrounds instead of glass and blur.", "Fons opacs en lloc de vidre i desenfocament."), a.reduce_transparency, XOpt::Transparency, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        r = self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Cursor de texto más grueso", "Thicker text cursor", "Cursor de text més gruixut"), "", a.bold_text_cursor, XOpt::BoldCursor, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        let fl: Vec<&str> = prefs::ColorFilter::ALL.iter().map(|f| f.label()).collect();
        let fidx = prefs::ColorFilter::ALL.iter().position(|f| *f == a.color_filter).unwrap_or(0);
        draw_text(canvas, bx + 16, r + 13, i18n::tr(lang, "Filtro de color", "Colour filter", "Filtre de color"), FontStyle::Ui14, theme.text_primary);
        r += 36;
        let fr = Rect::new(bx + 16, r, bw - 32, 26);
        Self::draw_segmented(canvas, fr, &fl, fidx, theme);
        {
            let n = fl.len().max(1) as i32;
            let mut hits = self.x_hits.borrow_mut();
            for i in 0..n {
                let x0 = fr.x + i * fr.w / n;
                let x1 = fr.x + (i + 1) * fr.w / n;
                hits.push((Rect::new(x0, fr.y, x1 - x0, fr.h), XHit::Choice(XOpt::Filter, i as u8)));
            }
        }
        r += 34;
        if filter_on {
            r = self.x_slider_row(canvas, bx, r, bw, i18n::tr(lang, "Intensidad del filtro", "Filter intensity", "Intensitat del filtre"), &format!("{}%", a.filter_intensity), a.filter_intensity, 10, 100, XOpt::FilterPct, theme);
        }
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        r = self.x_choice_row(canvas, bx, r, bw, i18n::tr(lang, "Tamaño del puntero", "Pointer size", "Mida del punter"), &[i18n::tr(lang, "Normal", "Normal", "Normal"), "×1,5", "×2"], a.pointer_size.min(2) as usize, XOpt::Pointer, theme);
        let _ = r;
        y = c0 + h + 16;

        // Lupa
        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "LUPA", "ZOOM", "LUPA"), theme);
        y += 18;
        let h2 = 58 + 44;
        let c1 = self.x_card(canvas, bx, y, bw, theme, h2);
        let mut r = self.x_switch_row(canvas, bx, c1, bw, i18n::tr(lang, "Lupa junto al puntero", "Zoom lens around the pointer", "Lupa al costat del punter"), i18n::tr(lang, "Ctrl+Alt+Z la activa; Ctrl+Alt+ + / − cambia el aumento.", "Ctrl+Alt+Z toggles it; Ctrl+Alt+ + / − changes the zoom.", "Ctrl+Alt+Z l'activa; Ctrl+Alt+ + / − canvia l'augment."), a.zoom_on, XOpt::Zoom, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        r = self.x_choice_row(canvas, bx, r, bw, i18n::tr(lang, "Aumento", "Magnification", "Augment"), &["×2", "×3", "×4"], (a.zoom_level.clamp(2, 4) - 2) as usize, XOpt::ZoomLvl, theme);
        let _ = r;
        y = c1 + h2 + 16;

        // Movimiento y audición
        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "MOVIMIENTO Y AUDICIÓN", "MOTION AND HEARING", "MOVIMENT I AUDICIÓ"), theme);
        y += 18;
        let h3 = 58 + 58;
        let c2 = self.x_card(canvas, bx, y, bw, theme, h3);
        let r = self.x_switch_row(canvas, bx, c2, bw, i18n::tr(lang, "Reducir movimiento", "Reduce motion", "Reduir moviment"), i18n::tr(lang, "Sin animaciones al abrir, minimizar o en Launchpad.", "No animations when opening, minimising or in Launchpad.", "Sense animacions en obrir, minimitzar o al Launchpad."), a.reduce_motion, XOpt::Motion, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Destello de pantalla en alertas", "Flash the screen on alerts", "Centelleig de pantalla en alertes"), i18n::tr(lang, "Un destello blanco acompaña a cada sonido de alerta.", "A white flash accompanies every alert sound.", "Un centelleig blanc acompanya cada so d'alerta."), a.flash_alerts, XOpt::Flash, theme);
        y = c2 + h3 + 16;

        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "ATAJOS DE TECLADO", "KEYBOARD SHORTCUTS", "DRECERES DE TECLAT"), theme);
        y += 18;
        let shortcuts: [(&str, &str); 5] = [
            ("Ctrl+Alt+Z", i18n::tr(lang, "Activar o desactivar la lupa", "Toggle zoom lens", "Activar o desactivar la lupa")),
            ("Ctrl+Alt + / −", i18n::tr(lang, "Más o menos aumento", "Zoom in or out", "Més o menys augment")),
            ("Ctrl+Alt+8", i18n::tr(lang, "Invertir colores", "Invert colours", "Invertir colors")),
            ("Ctrl+Alt+Espacio", i18n::tr(lang, "Selector de emojis (también Alt+.)", "Emoji picker (also Alt+.)", "Selector d'emojis (també Alt+.)")),
            ("Ctrl+Espacio", "Spotlight"),
        ];
        let h4 = shortcuts.len() as i32 * 32 + 8;
        Self::draw_group_box(canvas, bx, y, bw, h4, theme);
        for (i, (k, d)) in shortcuts.iter().enumerate() {
            let ry = y + 4 + i as i32 * 32;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            let kw = measure_text(k, FontStyle::Ui12).0 + 14;
            fill_rounded_rect(canvas, bx + 16, ry + 7, kw, 20, 5, theme.surface_hover);
            draw_text(canvas, bx + 23, ry + 10, k, FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, bx + 30 + kw, ry + 9, bw - kw - 46, d, FontStyle::Ui14, theme.text_secondary);
        }
        y + h4
    }

    fn render_input(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let a = prefs::a11y();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Ratón y Teclado", "Mouse & Keyboard", "Ratolí i Teclat"),
            i18n::tr(lang, "Velocidad del puntero, botones y desplazamiento.", "Pointer speed, buttons and scrolling.", "Velocitat del punter, botons i desplaçament."),
            theme,
        );
        let h = 62 + 58 + 58;
        let c = self.x_card(canvas, bx, y, bw, theme, h);
        let speed_lbl = format!("{}%", a.pointer_speed);
        let speed_val = ((a.pointer_speed.clamp(25, 250) as u32 - 25) * 255 / 225) as u8;
        let mut r = self.x_slider_row(canvas, bx, c, bw, i18n::tr(lang, "Velocidad del puntero", "Pointer speed", "Velocitat del punter"), &speed_lbl, speed_val, 0, 255, XOpt::Speed, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        r = self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Intercambiar botones", "Swap mouse buttons", "Intercanviar botons"), i18n::tr(lang, "El botón derecho hace clic y el izquierdo abre menús.", "Right button clicks, left button opens menus.", "El botó dret fa clic i l'esquerre obre menús."), a.swap_buttons, XOpt::Swap, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Desplazamiento natural", "Natural scrolling", "Desplaçament natural"), i18n::tr(lang, "El contenido sigue el movimiento de la rueda, como en un panel táctil.", "Content follows the wheel, like on a touchpad.", "El contingut segueix la roda, com en un tauler tàctil."), a.natural_scroll, XOpt::Natural, theme);
        y = c + h + 10;
        draw_text_clipped(canvas, bx + 6, y, bw - 12, i18n::tr(lang, "En máquinas virtuales con ratón absoluto (tableta USB) la velocidad no se aplica.", "In virtual machines with an absolute pointer (USB tablet) speed does not apply.", "En màquines virtuals amb ratolí absolut la velocitat no s'aplica."), FontStyle::Ui12, theme.text_muted);
        y + 20
    }

    fn render_sharing(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let a = prefs::a11y();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Compartir y OrbytDrop", "Sharing & OrbytDrop", "Compartir i OrbytDrop"),
            i18n::tr(lang, "Quién puede verte y enviarte archivos con OrbytDrop.", "Who can see you and send you files with OrbytDrop.", "Qui et pot veure i enviar-te fitxers amb OrbytDrop."),
            theme,
        );
        let h = 44 + 52 + 44;
        let c = self.x_card(canvas, bx, y, bw, theme, h);
        let idx = match a.drop_visibility {
            prefs::DropVisibility::Off => 0,
            prefs::DropVisibility::Contacts => 1,
            prefs::DropVisibility::Everyone => 2,
        };
        let mut r = self.x_choice_row(
            canvas, bx, c, bw,
            i18n::tr(lang, "Recibir con OrbytDrop", "Receive with OrbytDrop", "Rebre amb OrbytDrop"),
            &[i18n::tr(lang, "Nadie", "No one", "Ningú"), i18n::tr(lang, "Contactos", "Contacts", "Contactes"), i18n::tr(lang, "Todos", "Everyone", "Tothom")],
            idx, XOpt::Drop, theme,
        );
        let desc = match a.drop_visibility {
            prefs::DropVisibility::Off => i18n::tr(lang, "No apareces para nadie y no recibes archivos.", "You are hidden and receive no files.", "No apareixes per a ningú."),
            prefs::DropVisibility::Contacts => i18n::tr(lang, "Solo te ven y te envían archivos las personas con las que hablas en Messages.", "Only people you chat with in Messages can see you and send files.", "Només et veuen les persones amb qui parles a Messages."),
            prefs::DropVisibility::Everyone => i18n::tr(lang, "Cualquier usuario de OrbytAccount cercano puede verte. Siempre debes aceptar cada envío.", "Any nearby OrbytAccount user can see you. You always accept each transfer.", "Qualsevol usuari proper et pot veure. Sempre acceptes cada enviament."),
        };
        draw_text_clipped(canvas, bx + 16, r + 2, bw - 32, desc, FontStyle::Ui12, theme.text_secondary);
        r += 52;
        Self::draw_row_divider(canvas, bx, r - 14, bw, theme);
        let br = Rect::new(bx + 16, r - 4, 160, 28);
        Self::draw_pill_btn(canvas, br, i18n::tr(lang, "Abrir OrbytDrop", "Open OrbytDrop", "Obrir OrbytDrop"), true, theme);
        self.x_hits.borrow_mut().push((br, XHit::Open(crate::apps::AppId::OrbytDrop)));
        y = c + h + 10;
        let me = account::profile().map(|p| p.email).unwrap_or_default();
        let who = if me.is_empty() {
            String::from(i18n::tr(lang, "Inicia sesión con OrbytAccount para usar OrbytDrop.", "Sign in with OrbytAccount to use OrbytDrop.", "Inicia sessió amb OrbytAccount per usar OrbytDrop."))
        } else {
            format!("{} {}", i18n::tr(lang, "Te ven como", "Visible as", "Et veuen com"), me)
        };
        draw_text_clipped(canvas, bx + 6, y, bw - 12, &who, FontStyle::Ui12, theme.text_muted);
        y + 20
    }

    fn render_desktop(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let a = prefs::a11y();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Barra de menús, notificaciones y energía", "Menu bar, notifications & energy", "Barra de menús, notificacions i energia"),
            i18n::tr(lang, "Reloj de la barra, vista previa de avisos y apagado de pantalla.", "Menu bar clock, notification previews and display sleep.", "Rellotge de la barra, avisos i apagada de pantalla."),
            theme,
        );
        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "RELOJ DE LA BARRA DE MENÚS", "MENU BAR CLOCK", "RELLOTGE DE LA BARRA"), theme);
        y += 18;
        let h = 88;
        let c = self.x_card(canvas, bx, y, bw, theme, h);
        let r = self.x_switch_row(canvas, bx, c, bw, i18n::tr(lang, "Mostrar la fecha", "Show the date", "Mostrar la data"), "", a.show_date, XOpt::Date, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Mostrar los segundos", "Show seconds", "Mostrar els segons"), "", a.show_seconds, XOpt::Seconds, theme);
        y = c + h + 16;

        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "NOTIFICACIONES", "NOTIFICATIONS", "NOTIFICACIONS"), theme);
        y += 18;
        let c = self.x_card(canvas, bx, y, bw, theme, 58);
        self.x_switch_row(canvas, bx, c, bw, i18n::tr(lang, "Mostrar vista previa", "Show previews", "Mostrar previsualització"), i18n::tr(lang, "Si lo desactivas, los avisos solo muestran la app y el título.", "When off, banners only show the app and title.", "Si ho desactives, els avisos només mostren l'app i el títol."), a.notif_previews, XOpt::Previews, theme);
        y = c + 58 + 16;

        Self::draw_section_hdr(canvas, bx, y, i18n::tr(lang, "ENERGÍA", "ENERGY", "ENERGIA"), theme);
        y += 18;
        let c = self.x_card(canvas, bx, y, bw, theme, 44);
        let sidx = SLEEP_CHOICES.iter().position(|&m| m == a.sleep_display_mins).unwrap_or(0);
        self.x_choice_row(canvas, bx, c, bw, i18n::tr(lang, "Apagar pantalla tras", "Turn display off after", "Apagar pantalla després de"), &[i18n::tr(lang, "Nunca", "Never", "Mai"), "5 min", "10 min", "30 min", "1 h"], sidx, XOpt::Sleep, theme);
        y = c + 44 + 10;
        draw_text_clipped(canvas, bx + 6, y, bw - 12, i18n::tr(lang, "Mueve el ratón o pulsa una tecla para volver a encenderla.", "Move the mouse or press a key to wake it.", "Mou el ratolí o prem una tecla per tornar-la a encendre."), FontStyle::Ui12, theme.text_muted);
        y + 20
    }

    fn render_storage(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let a = prefs::a11y();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Almacenamiento y copias", "Storage & Backups", "Emmagatzematge i còpies"),
            i18n::tr(lang, "Las copias se cifran con tu contraseña y viven en una partición aparte del sistema.", "Backups are encrypted with your password and live on a partition separate from the system.", "Les còpies es xifren amb la teva contrasenya en una partició a part."),
            theme,
        );
        // Partición de copias
        use orbyt_kernel::backupvol::{self, Look};
        let look = backupvol::look();
        let h = 96;
        Self::draw_group_box(canvas, bx, y, bw, h, theme);
        draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Partición de copias", "Backup partition", "Partició de còpies"), FontStyle::Ui14Bold, theme.text_primary);
        if let Look::Ready(list) = &look {
            let cap = backupvol::capacity_bytes().max(1);
            let used = list.iter().map(|e| e.bytes).fold(0u64, |a, b| a.saturating_add(b)).min(cap);
            let n = list.len();
            let txt = format!(
                "{} {} {} · {} {}",
                crate::apps::backup::human_size(used),
                i18n::tr(lang, "de", "of", "de"),
                crate::apps::backup::human_size(cap),
                n,
                i18n::tr(lang, "copias", "backups", "còpies")
            );
            let tw = measure_text(&txt, FontStyle::Ui12).0;
            draw_text(canvas, bx + bw - 16 - tw, y + 14, &txt, FontStyle::Ui12, theme.text_secondary);
            let bar = Rect::new(bx + 16, y + 42, bw - 32, 10);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 5, theme.surface_hover);
            let fw = ((used as u128 * bar.w as u128) / cap as u128) as i32;
            if fw > 0 {
                fill_rounded_rect(canvas, bar.x, bar.y, fw.max(10), bar.h, 5, theme.accent);
            }
            let last = if a.last_backup_unix > 0 {
                let days = (crate::apps::backup::now_unix() - a.last_backup_unix).max(0) / 86_400;
                match days {
                    0 => String::from(i18n::tr(lang, "Última copia: hoy", "Last backup: today", "Última còpia: avui")),
                    1 => String::from(i18n::tr(lang, "Última copia: ayer", "Last backup: yesterday", "Última còpia: ahir")),
                    d => format!("{} {} {}", i18n::tr(lang, "Última copia: hace", "Last backup:", "Última còpia: fa"), d, i18n::tr(lang, "días", "days ago", "dies")),
                }
            } else {
                String::from(i18n::tr(lang, "Todavía no has hecho ninguna copia.", "You have not made a backup yet.", "Encara no has fet cap còpia."))
            };
            draw_text_clipped(canvas, bx + 16, y + 66, bw - 200, &last, FontStyle::Ui12, theme.text_secondary);
        } else {
            let t = match look {
                Look::Absent => i18n::tr(lang, "Este disco no tiene partición de copias. Vuelve a generar la imagen del disco.", "This disk has no backup partition. Rebuild the disk image.", "Aquest disc no té partició de còpies."),
                Look::Failed(_) => i18n::tr(lang, "Ahora no se puede leer el disco. Se vuelve a intentar enseguida.", "The disk can't be read now. Trying again shortly.", "Ara no es pot llegir el disc. Es torna a provar de seguida."),
                _ => i18n::tr(lang, "Leyendo el disco…", "Reading the disk…", "Llegint el disc…"),
            };
            draw_text_clipped(canvas, bx + 16, y + 40, bw - 32, t, FontStyle::Ui12, theme.text_secondary);
        }
        let br = Rect::new(bx + bw - 186, y + 60, 170, 28);
        Self::draw_pill_btn(canvas, br, i18n::tr(lang, "Abrir Copias", "Open Backup", "Obrir Còpies"), true, theme);
        self.x_hits.borrow_mut().push((br, XHit::Open(crate::apps::AppId::Backup)));
        y += h + 16;

        let h2 = 58 + 58;
        let c = self.x_card(canvas, bx, y, bw, theme, h2);
        let r = self.x_switch_row(canvas, bx, c, bw, i18n::tr(lang, "Incluir programas Linux (~/.soli)", "Include Linux programs (~/.soli)", "Incloure programes Linux (~/.soli)"), i18n::tr(lang, "Ocupan mucho; se pueden volver a instalar con apt.", "They are large; you can reinstall them with apt.", "Ocupen molt; es poden reinstal·lar amb apt."), a.backup_include_soli, XOpt::BkSoli, theme);
        Self::draw_row_divider(canvas, bx, r, bw, theme);
        self.x_switch_row(canvas, bx, r, bw, i18n::tr(lang, "Recordarme hacer copia", "Remind me to back up", "Recorda'm fer còpia"), i18n::tr(lang, "Un aviso si pasan más de 7 días sin copia.", "A notice after 7 days without a backup.", "Un avís si passen més de 7 dies sense còpia."), a.backup_reminder, XOpt::BkRemind, theme);
        y = c + h2 + 16;

        y
    }

    /// Actualización de software: estado, novedades y botones (ver `crate::updater`).
    fn render_update(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        use crate::updater::{self, Stage};
        self.upd_gen.set(updater::generation());
        let st = updater::status();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            Self::tab_label(SettingsTab::Update, lang),
            i18n::tr(lang, "Tus archivos y ajustes se conservan al actualizar.", "Your files and settings are kept when you update.", "Els teus fitxers i ajustos es conserven en actualitzar."),
            theme,
        );

        let h = 104;
        Self::draw_group_box(canvas, bx, y, bw, h, theme);
        draw_orbyt_logo(canvas, bx + 44, y + 40, 40, theme.text_primary);
        let tx = bx + 84;
        let tw = bw - 100;
        let supported = updater::supported();
        let new_name = st.release.as_ref().map(|r| format!("OrbytOS {}", r.version)).unwrap_or_default();
        let this = orbyt_kernel::version::full_name();
        let mb = |n: usize| format!("{}.{} MB", n / 1_000_000, n % 1_000_000 / 100_000);
        let mut color = theme.text_secondary;
        let mut progress = None;
        // (title, detail, button)
        let (title, detail, button): (String, String, Option<(&str, XHit)>) = if !supported {
            (this, String::from(i18n::tr(lang, "Este equipo recibe las versiones nuevas sin que hagas nada.", "This computer gets new versions by itself.", "Aquest equip rep les versions noves tot sol.")), None)
        } else {
            let search = i18n::tr(lang, "Buscar actualizaciones", "Check for updates", "Cerca actualitzacions");
            match &st.stage {
                Stage::Idle => (this, String::from(i18n::tr(lang, "Todavía no se ha buscado ninguna versión nueva.", "Not checked for new versions yet.", "Encara no s'ha cercat cap versió nova.")), Some((search, XHit::UpdSearch))),
                Stage::Checking => (this, String::from(i18n::tr(lang, "Buscando actualizaciones…", "Checking for updates…", "Cercant actualitzacions…")), None),
                Stage::UpToDate => (this, String::from(i18n::tr(lang, "Tienes la última versión.", "You have the latest version.", "Tens l'última versió.")), Some((search, XHit::UpdSearch))),
                Stage::Available => {
                    let r = st.release.clone().unwrap_or_default();
                    let detail = if r.build == updater::failed_build() {
                        color = Color::rgb(245, 158, 11);
                        String::from(i18n::tr(lang, "Esta versión no pudo arrancar aquí la última vez.", "This version could not start here last time.", "Aquesta versió no va poder arrencar aquí l'últim cop."))
                    } else {
                        format!("{} · {} · {}", i18n::tr(lang, "Versión nueva", "New version", "Versió nova"), r.date, mb(r.packed_size))
                    };
                    (new_name, detail, Some((i18n::tr(lang, "Descargar e instalar", "Download and install", "Baixa i instal·la"), XHit::UpdInstall)))
                }
                Stage::Downloading(done) => {
                    let total = st.release.as_ref().map_or(1, |r| r.packed_size).max(1);
                    progress = Some((*done as u64 * 1000 / total as u64) as i32);
                    (new_name, format!("{} {} / {}", i18n::tr(lang, "Descargando…", "Downloading…", "Baixant…"), mb(*done), mb(total)), None)
                }
                Stage::Installing => {
                    progress = Some(1000);
                    (new_name, String::from(i18n::tr(lang, "Comprobando e instalando… No apagues el equipo.", "Verifying and installing… Keep the computer on.", "Comprovant i instal·lant… No apaguis l'equip.")), None)
                }
                Stage::Ready => (new_name, String::from(i18n::tr(lang, "Lista. Se usará al reiniciar.", "Ready. Restart to use it.", "A punt. S'usarà en reiniciar.")), Some((i18n::tr(lang, "Reiniciar ahora", "Restart now", "Reinicia ara"), XHit::UpdRestart))),
                Stage::Error(e) => {
                    color = Color::rgb(248, 113, 113);
                    let retry = if st.release.is_some() { XHit::UpdInstall } else { XHit::UpdSearch };
                    (if new_name.is_empty() { this } else { new_name }, e.clone(), Some((i18n::tr(lang, "Reintentar", "Try again", "Torna-ho a provar"), retry)))
                }
            }
        };
        draw_text_clipped(canvas, tx, y + 14, tw, &title, FontStyle::Ui14Bold, theme.text_primary);
        for (i, l) in Self::wrap_lines(&detail, tw, FontStyle::Ui12).iter().take(2).enumerate() {
            draw_text_clipped(canvas, tx, y + 34 + i as i32 * 16, tw, l, FontStyle::Ui12, color);
        }
        if let Some(p) = progress {
            let bar = Rect::new(tx, y + 76, tw, 8);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 4, theme.surface_hover);
            let fw = bar.w * p.clamp(0, 1000) / 1000;
            if fw > 0 {
                fill_rounded_rect(canvas, bar.x, bar.y, fw.max(8), bar.h, 4, theme.accent);
            }
        }
        if let Some((label, hit)) = button {
            let br = Rect::new(tx, y + 68, 190.min(tw), 26);
            Self::draw_pill_btn(canvas, br, label, hit != XHit::UpdSearch, theme);
            self.x_hits.borrow_mut().push((br, hit));
        }
        y += h + 16;

        // Novedades
        if let Some(r) = st.release.as_ref().filter(|r| !r.notes.is_empty()) {
            let mut lines: Vec<(bool, String)> = Vec::new();
            for n in &r.notes {
                for (i, l) in Self::wrap_lines(n, bw - 48, FontStyle::Ui12).into_iter().enumerate() {
                    lines.push((i == 0, l));
                }
            }
            let hn = 46 + lines.len() as i32 * 18;
            Self::draw_group_box(canvas, bx, y, bw, hn, theme);
            draw_text(canvas, bx + 16, y + 12, i18n::tr(lang, "Novedades", "What's new", "Novetats"), FontStyle::Ui14Bold, theme.text_primary);
            for (i, (first, l)) in lines.iter().enumerate() {
                let ly = y + 36 + i as i32 * 18;
                if *first {
                    fill_circle_aa(canvas, bx + 20, ly + 8, 2, theme.accent);
                }
                draw_text_clipped(canvas, bx + 32, ly, bw - 48, l, FontStyle::Ui12, theme.text_secondary);
            }
            y += hn + 16;
        }

        if supported {
            let c = self.x_card(canvas, bx, y, bw, theme, 58);
            self.x_switch_row(canvas, bx, c, bw, i18n::tr(lang, "Buscar automáticamente", "Check automatically", "Cerca automàticament"), i18n::tr(lang, "Te avisa cuando hay una versión nueva; tú decides cuándo instalarla.", "Tells you about new versions; you decide when to install.", "T'avisa quan hi ha una versió nova; tu decideixes quan instal·lar-la."), prefs::a11y().update_check, XOpt::UpdCheck, theme);
            y += 58;
        }
        y
    }

    fn draw_ai_star(canvas: &mut Canvas, cx: i32, cy: i32, r: i32, c: Color) {
        draw_line_aa(canvas, cx, cy - r, cx, cy + r, 14 + r * 2, c);
        draw_line_aa(canvas, cx - r, cy, cx + r, cy, 14 + r * 2, c);
        let d = r * 55 / 100;
        draw_line_aa(canvas, cx - d, cy - d, cx + d, cy + d, 10 + r, c);
        draw_line_aa(canvas, cx + d, cy - d, cx - d, cy + d, 10 + r, c);
    }

    fn render_ai(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        use crate::aero::{self, Stage};
        self.ai_gen.set(aero::generation());
        let st = aero::status();
        let on = aero::enabled();
        let why_not = aero::unsupported();
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            Self::tab_label(SettingsTab::Ai, lang),
            i18n::tr(lang, "Un asistente que funciona en este equipo, sin Internet y sin enviar nada a nadie.", "An assistant that runs on this computer, offline and without sending anything to anyone.", "Un assistent que funciona en aquest equip, sense Internet i sense enviar res a ningú."),
            theme,
        );

        // El interruptor.
        let c = self.x_card(canvas, bx, y, bw, theme, 58);
        draw_text_clipped(canvas, bx + 16, c + 13, bw - 90, i18n::tr(lang, "IA local", "Local AI", "IA local"), FontStyle::Ui14, theme.text_primary);
        let sub = why_not.unwrap_or(i18n::tr(lang, "RionAI contesta con el modelo descargado en vez de con su servidor.", "RionAI answers with the downloaded model instead of its server.", "RionAI contesta amb el model descarregat en lloc del seu servidor."));
        draw_text_clipped(canvas, bx + 16, c + 33, bw - 90, sub, FontStyle::Ui12, if why_not.is_some() { Color::rgb(245, 158, 11) } else { theme.text_secondary });
        Self::draw_switch(canvas, bx + bw - 54, c + 18, on && why_not.is_none(), theme);
        if why_not.is_none() {
            self.x_hits.borrow_mut().push((Rect::new(bx, c, bw, 58), XHit::AiSwitch));
        }
        y += 58 + 16;

        // El modelo.
        let h = 112;
        Self::draw_group_box(canvas, bx, y, bw, h, theme);
        orbyt_gfx::shapes::fill_rounded_rect_vgradient(canvas, bx + 18, y + 18, 52, 52, 13, Color::rgb(139, 92, 246), Color::rgb(79, 70, 229));
        Self::draw_ai_star(canvas, bx + 44, y + 44, 15, Color::WHITE);
        let tx = bx + 86;
        let tw = bw - 102;
        draw_text_clipped(canvas, tx, y + 14, tw, aero::NAME, FontStyle::Ui14Bold, theme.text_primary);
        let gb = |n: u64| format!("{},{:02} GB", (n + 5_000_000) / 1_000_000_000, (n + 5_000_000) % 1_000_000_000 / 10_000_000);
        let mut color = theme.text_secondary;
        let mut progress = None;
        let mut buttons: Vec<(&str, bool, XHit)> = Vec::new();
        let detail = match st.stage {
            _ if why_not.is_some() => String::from(i18n::tr(lang, "No disponible en este equipo.", "Not available on this computer.", "No disponible en aquest equip.")),
            Stage::Unknown | Stage::Absent => {
                if st.done > 0 {
                    progress = Some(st.done);
                }
                if on {
                    let label = if st.done > 0 {
                        i18n::tr(lang, "Continuar descarga", "Resume download", "Continua la baixada")
                    } else {
                        i18n::tr(lang, "Descargar modelo", "Download model", "Baixa el model")
                    };
                    buttons.push((label, true, XHit::AiDownload));
                }
                if st.done > 0 {
                    buttons.push((i18n::tr(lang, "Borrar", "Delete", "Esborra"), false, XHit::AiDelete));
                }
                if !st.error.is_empty() {
                    color = Color::rgb(248, 113, 113);
                    st.error.clone()
                } else if st.done > 0 {
                    format!("{} · {} / {}", i18n::tr(lang, "En pausa", "Paused", "En pausa"), gb(st.done), gb(aero::SIZE))
                } else if on {
                    format!("{} {} · {}", i18n::tr(lang, "Ocupa", "Takes", "Ocupa"), gb(aero::SIZE), aero::PAGE)
                } else {
                    format!("{} {}", i18n::tr(lang, "Activa la IA local para descargarlo. Ocupa", "Turn local AI on to download it. It takes", "Activa la IA local per baixar-lo. Ocupa"), gb(aero::SIZE))
                }
            }
            Stage::Downloading => {
                progress = Some(st.done);
                buttons.push((i18n::tr(lang, "Pausar", "Pause", "Pausa"), false, XHit::AiPause));
                let mut d = format!("{} / {}", gb(st.done), gb(aero::SIZE));
                if st.speed > 0 {
                    let left = (aero::SIZE - st.done.min(aero::SIZE)) / st.speed;
                    d.push_str(&format!(" · {},{} MB/s · ", st.speed / 1_000_000, st.speed % 1_000_000 / 100_000));
                    if left >= 60 {
                        d.push_str(&format!("{} min", left.div_ceil(60)));
                    } else {
                        d.push_str(&format!("{} s", left));
                    }
                }
                d
            }
            Stage::Checking => {
                progress = Some(st.done);
                String::from(i18n::tr(lang, "Comprobando que ha llegado bien…", "Checking the download…", "Comprovant que ha arribat bé…"))
            }
            Stage::Ready => {
                if on {
                    buttons.push((i18n::tr(lang, "Preguntar algo", "Ask something", "Pregunta alguna cosa"), true, XHit::AiAsk));
                }
                buttons.push((i18n::tr(lang, "Borrar modelo", "Delete model", "Esborra el model"), false, XHit::AiDelete));
                let state = if aero::loaded() {
                    i18n::tr(lang, "Listo, en memoria", "Ready, in memory", "A punt, a la memòria")
                } else {
                    i18n::tr(lang, "Listo", "Ready", "A punt")
                };
                format!("{} · {}", state, gb(aero::SIZE))
            }
        };
        if self.ai_confirm && buttons.iter().any(|b| b.2 == XHit::AiDelete) {
            buttons.clear();
            buttons.push((i18n::tr(lang, "Sí, borrarlo", "Yes, delete it", "Sí, esborra'l"), true, XHit::AiDelete));
            buttons.push((i18n::tr(lang, "Cancelar", "Cancel", "Cancel·la"), false, XHit::AiKeep));
        }
        draw_text_clipped(canvas, tx, y + 34, tw, &detail, FontStyle::Ui12, color);
        if let Some(p) = progress {
            let bar = Rect::new(tx, y + 57, tw, 6);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 3, theme.surface_hover);
            let fw = (bar.w as u64 * p.min(aero::SIZE) / aero::SIZE) as i32;
            if fw > 0 {
                fill_rounded_rect(canvas, bar.x, bar.y, fw.max(6), bar.h, 3, theme.accent);
            }
        }
        let mut x = tx;
        for (label, main, hit) in buttons {
            let w = measure_text(label, FontStyle::Ui12).0 + 36;
            let r = Rect::new(x, y + 74, w, 26);
            Self::draw_pill_btn(canvas, r, label, main, theme);
            self.x_hits.borrow_mut().push((r, hit));
            x += w + 10;
        }
        y += h + 16;

        // Lo que conviene saber.
        let facts = [
            i18n::tr(lang, "Tus preguntas no salen del equipo: puedes usarlo sin conexión.", "Your questions never leave the computer: it works offline.", "Les teves preguntes no surten de l'equip: funciona sense connexió."),
            i18n::tr(lang, "Usa unos 3 GB de memoria mientras contesta y los suelta a los cinco minutos.", "It uses about 3 GB of memory while answering and frees it after five minutes.", "Fa servir uns 3 GB de memòria mentre contesta i els allibera al cap de cinc minuts."),
            i18n::tr(lang, "La primera respuesta tarda un poco más, porque hay que cargar el modelo.", "The first answer takes a bit longer, because the model has to be loaded.", "La primera resposta triga una mica més, perquè cal carregar el model."),
            i18n::tr(lang, "Es pequeño: puede equivocarse. Comprueba lo importante.", "It is small: it can be wrong. Check what matters.", "És petit: es pot equivocar. Comprova el que sigui important."),
        ];
        let mut lines: Vec<(bool, String)> = Vec::new();
        for f in facts {
            for (i, l) in Self::wrap_lines(f, bw - 48, FontStyle::Ui12).into_iter().enumerate() {
                lines.push((i == 0, l));
            }
        }
        let hn = 24 + lines.len() as i32 * 18;
        Self::draw_group_box(canvas, bx, y, bw, hn, theme);
        for (i, (first, l)) in lines.iter().enumerate() {
            let ly = y + 12 + i as i32 * 18;
            if *first {
                fill_circle_aa(canvas, bx + 20, ly + 8, 2, theme.accent);
            }
            draw_text_clipped(canvas, bx + 32, ly, bw - 48, l, FontStyle::Ui12, theme.text_secondary);
        }
        y + hn + 8
    }

    fn x_click(&mut self, mx: i32, my: i32) -> Option<AppAction> {
        let hit = self.x_hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).copied()?;
        let (r, h) = hit;
        match h {
            XHit::Open(id) => return Some(AppAction::OpenApp(id)),
            XHit::UpdSearch => crate::updater::check_now(),
            XHit::UpdInstall => crate::updater::install_now(),
            XHit::UpdRestart => return Some(AppAction::Reboot),
            XHit::AiSwitch => {
                self.ai_confirm = false;
                crate::aero::set_enabled(!crate::aero::enabled());
            }
            XHit::AiDownload => crate::aero::start_download(),
            XHit::AiPause => crate::aero::pause_download(),
            XHit::AiDelete => {
                if core::mem::replace(&mut self.ai_confirm, true) {
                    self.ai_confirm = false;
                    crate::aero::delete_model();
                }
            }
            XHit::AiKeep => self.ai_confirm = false,
            XHit::AiAsk => crate::rion::open_soon(),
            XHit::BtSwitch => prefs::toggle_bluetooth(),
            XHit::BtSearch => orbyt_kernel::bt::search(!orbyt_kernel::bt::state().searching),
            XHit::BtConnect(a) => orbyt_kernel::bt::connect(a),
            XHit::BtForget(a) => orbyt_kernel::bt::forget(a),
            XHit::WifiSwitch => prefs::toggle_wifi(),
            XHit::Airplane => prefs::toggle_airplane(),
            XHit::WifiSearch => orbyt_kernel::net::wifi::search(),
            XHit::WifiField(f) => self.focus_field = f,
            XHit::WifiJoin => self.wifi_join(),
            XHit::WifiOther => {
                self.wifi_sel = Some(String::new());
                self.wifi_pass_input.clear();
                self.focus_field = 1;
            }
            XHit::WifiPick(i) | XHit::WifiForget(i) => {
                let name = self.wifi_names.borrow().get(i as usize).cloned().unwrap_or_default();
                let nets = orbyt_kernel::net::wifi::state().networks;
                let Some(n) = nets.into_iter().find(|n| n.name == name) else { return Some(AppAction::None) };
                self.wifi_sel = None;
                self.wifi_pass_input.clear();
                if matches!(h, XHit::WifiForget(_)) {
                    orbyt_kernel::net::wifi::forget(&name);
                } else if n.saved || n.security == orbyt_kernel::net::wifi::mlme::Security::Open {
                    prefs::connect_wifi(&name, "");
                } else {
                    self.wifi_sel = Some(name);
                    self.focus_field = 2;
                }
            }
            XHit::Toggle(o) => prefs::update_a11y(|a| match o {
                XOpt::Contrast => a.increase_contrast = !a.increase_contrast,
                XOpt::Transparency => a.reduce_transparency = !a.reduce_transparency,
                XOpt::BoldCursor => a.bold_text_cursor = !a.bold_text_cursor,
                XOpt::Zoom => a.zoom_on = !a.zoom_on,
                XOpt::Motion => a.reduce_motion = !a.reduce_motion,
                XOpt::Flash => a.flash_alerts = !a.flash_alerts,
                XOpt::Swap => a.swap_buttons = !a.swap_buttons,
                XOpt::Natural => a.natural_scroll = !a.natural_scroll,
                XOpt::Seconds => a.show_seconds = !a.show_seconds,
                XOpt::Date => a.show_date = !a.show_date,
                XOpt::Previews => a.notif_previews = !a.notif_previews,
                XOpt::BkSoli => a.backup_include_soli = !a.backup_include_soli,
                XOpt::BkRemind => a.backup_reminder = !a.backup_reminder,
                XOpt::UpdCheck => a.update_check = !a.update_check,
                _ => {}
            }),
            XHit::Choice(o, i) => prefs::update_a11y(|a| match o {
                XOpt::Filter => a.color_filter = prefs::ColorFilter::ALL.get(i as usize).copied().unwrap_or(prefs::ColorFilter::None),
                XOpt::Pointer => a.pointer_size = i.min(2),
                XOpt::ZoomLvl => a.zoom_level = 2 + i.min(2),
                XOpt::Drop => {
                    a.drop_visibility = match i {
                        0 => prefs::DropVisibility::Off,
                        1 => prefs::DropVisibility::Contacts,
                        _ => prefs::DropVisibility::Everyone,
                    }
                }
                XOpt::Sleep => a.sleep_display_mins = SLEEP_CHOICES.get(i as usize).copied().unwrap_or(0),
                _ => {}
            }),
            XHit::Slider(o) => {
                let inner = Rect::new(r.x + 6, r.y, (r.w - 12).max(1), r.h);
                let frac = (mx - inner.x).clamp(0, (inner.w).max(0)) as u32 * 1000 / inner.w as u32;
                prefs::update_a11y(|a| match o {
                    XOpt::FilterPct => a.filter_intensity = (10 + frac * 90 / 1000) as u8,
                    XOpt::Speed => a.pointer_speed = (25 + frac * 225 / 1000).min(250) as u8,
                    _ => {}
                });
            }
        }
        let _ = my;
        Some(AppAction::None)
    }
}

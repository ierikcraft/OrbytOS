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
}

#[derive(Clone, Copy)]
struct SidebarEntry {
    tab: SettingsTab,
    sep_before: bool,
    keywords: &'static str,
}

const SIDEBAR_ENTRIES: [SidebarEntry; 9] = [
    SidebarEntry { tab: SettingsTab::Network, sep_before: false, keywords: "wifi red ethernet internet ip avion network" },
    SidebarEntry { tab: SettingsTab::Bluetooth, sep_before: false, keywords: "bluetooth usb audio teclado dispositivos" },
    SidebarEntry { tab: SettingsTab::Appearance, sep_before: true, keywords: "apariencia aspecto oscuro claro acento color theme" },
    SidebarEntry { tab: SettingsTab::Wallpaper, sep_before: false, keywords: "fondo pantalla wallpaper escritorio" },
    SidebarEntry { tab: SettingsTab::Display, sep_before: false, keywords: "pantalla brillo resolucion night shift bloqueo display" },
    SidebarEntry { tab: SettingsTab::Sound, sep_before: false, keywords: "sonido audio volumen silenciar alertas sound" },
    SidebarEntry { tab: SettingsTab::Language, sep_before: true, keywords: "general idioma region pais hora fecha teclado rionai language" },
    SidebarEntry { tab: SettingsTab::Security, sep_before: false, keywords: "privacidad seguridad contrasena passkit system lock" },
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

// Campos de texto del panel de OrbytAccount (comparten `focus_field` con el resto).
const F_ACC_EMAIL: u8 = 9;
const F_ACC_PASS: u8 = 10;
const F_ACC_CODE: u8 = 11;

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
    confirm_format: bool,
    format_pass_modal: bool,
    format_pass_input: String,
    format_pass_err: Option<&'static str>,
    scroll_y: i32,
    max_scroll: Cell<i32>,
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
}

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
            confirm_format: false,
            format_pass_modal: false,
            format_pass_input: String::new(),
            format_pass_err: None,
            scroll_y: 0,
            max_scroll: Cell::new(0),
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
        self.focus_field = 0;
        self.scroll_y = 0;
        self.close_format_pass_modal();
        self.sec_feedback.clear();
        if tab == SettingsTab::Account {
            self.enter_account_tab();
        }
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.max_scroll.get();
        self.scroll_y = (self.scroll_y - delta * 36).clamp(0, max_s);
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

    fn sidebar_row_rects(&self, rect: Rect, lang: Language) -> Vec<(SettingsTab, Rect, Option<i32>)> {
        let entries = self.filtered_entries(lang);
        let search_empty = self.search_query.trim().is_empty();
        let mut y = if search_empty {
            rect.y + 114
        } else {
            rect.y + 52
        };
        let mut out = Vec::with_capacity(entries.len());
        for (i, (tab, sep)) in entries.into_iter().enumerate() {
            let mut sep_y = None;
            if sep && i > 0 {
                sep_y = Some(y + 3);
                y += SEP_GAP;
            }
            out.push((tab, Rect::new(rect.x + 10, y, SIDEBAR_W - 20, ROW_H), sep_y));
            y += ROW_H + 3;
        }
        out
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

    fn group_bg(theme: &Theme) -> Color {
        if theme.mode == ThemeMode::Dark {
            Color::rgba(255, 255, 255, 13)
        } else {
            Color::rgb(255, 255, 255)
        }
    }

    fn draw_group_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, theme: &Theme) {
        fill_rounded_rect(canvas, x, y, w, h, 10, Self::group_bg(theme));
        stroke_rounded_rect(canvas, x, y, w, h, 10, theme.divider);
    }

    fn draw_row_divider(canvas: &mut Canvas, x: i32, y: i32, w: i32, theme: &Theme) {
        canvas.fill_rect(x + 14, y, w - 28, 1, theme.divider);
    }

    fn draw_section_hdr(canvas: &mut Canvas, x: i32, y: i32, title: &str, theme: &Theme) {
        draw_text(canvas, x + 6, y, title, FontStyle::Ui12, theme.text_secondary);
    }

    fn draw_switch(canvas: &mut Canvas, x: i32, y: i32, on: bool, theme: &Theme) {
        let w = 38;
        let h = 21;
        let track = if on {
            Color::rgb(48, 209, 88)
        } else if theme.mode == ThemeMode::Dark {
            Color::rgb(68, 72, 84)
        } else {
            Color::rgb(202, 206, 214)
        };
        fill_rounded_rect(canvas, x, y, w, h, 11, track);
        let knob_x = if on { x + w - 11 } else { x + 10 };
        fill_circle_aa(canvas, knob_x + 1, y + h / 2 + 1, 8, Color::rgba(0, 0, 0, 35));
        fill_circle_aa(canvas, knob_x, y + h / 2, 8, Color::WHITE);
    }

    fn draw_segmented(
        canvas: &mut Canvas,
        r: Rect,
        labels: &[&str],
        active_idx: usize,
        theme: &Theme,
    ) {
        let track = if theme.mode == ThemeMode::Dark {
            Color::rgba(255, 255, 255, 18)
        } else {
            Color::rgb(228, 232, 238)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, track);
        if labels.is_empty() {
            return;
        }
        let seg_w = (r.w - 4) / labels.len() as i32;
        for (i, lbl) in labels.iter().enumerate() {
            let sx = r.x + 2 + i as i32 * seg_w;
            let sy = r.y + 2;
            let sw = if i + 1 == labels.len() { r.right() - 2 - sx } else { seg_w };
            let sh = r.h - 4;
            let active = i == active_idx;
            if active {
                let knob_bg = if theme.mode == ThemeMode::Dark {
                    Color::rgb(78, 82, 96)
                } else {
                    Color::WHITE
                };
                fill_rounded_rect(canvas, sx, sy, sw, sh, 6, knob_bg);
            }
            let fg = if active { theme.text_primary } else { theme.text_secondary };
            let tw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text_clipped(
                canvas,
                sx + ((sw - tw) / 2).max(4),
                sy + (sh - 13) / 2,
                (sw - 6).max(16),
                lbl,
                if active { FontStyle::Ui14Bold } else { FontStyle::Ui12 },
                fg,
            );
        }
    }

    fn draw_pill_btn(canvas: &mut Canvas, r: Rect, label: &str, active: bool, theme: &Theme) {
        let bg = if active {
            theme.accent
        } else if theme.mode == ThemeMode::Dark {
            Color::rgb(52, 56, 68)
        } else {
            Color::rgb(236, 240, 246)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
        if !active {
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, theme.divider);
        }
        let fg = if active { Color::WHITE } else { theme.text_primary };
        let (tw, _) = measure_text(label, FontStyle::Ui12);
        draw_text_clipped(
            canvas,
            r.x + ((r.w - tw) / 2).max(4),
            r.y + (r.h - 14) / 2,
            r.w - 8,
            label,
            FontStyle::Ui12,
            fg,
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
                canvas.fill_rect(tx, r.y + 6, 2, r.h - 12, theme.accent);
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
                canvas.fill_rect(tx + tw + 1, r.y + 6, 2, r.h - 12, theme.accent);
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
        let clamped = val.clamp(min_val, max_val) as i32;
        let fill_w = (((clamped - min_val as i32) * r.w) / span).clamp(4, r.w);
        fill_rounded_rect(canvas, r.x, track_y, fill_w, 4, 2, theme.accent);
        let knob_x = (r.x + fill_w).clamp(r.x + 8, r.right() - 8);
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
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let p = prefs::snapshot();
        let lang = ctx.lang;

        // Translucent-styled Apple sidebar
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, 1, rect.h, theme.divider);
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
                fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 9, theme.accent);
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
        for (tab, row_r, sep_y) in self.sidebar_row_rects(rect, lang) {
            if let Some(sy) = sep_y {
                canvas.fill_rect(rect.x + 14, sy, SIDEBAR_W - 28, 1, theme.divider);
            }
            if row_r.bottom() > rect.bottom() - 4 {
                break;
            }
            let selected = self.tab == tab;
            if selected {
                fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, theme.accent);
            }
            Self::draw_sidebar_icon(canvas, row_r.x + 8, row_r.y + 5, tab);
            let fg = if selected { Color::WHITE } else { theme.text_primary };
            draw_text_clipped(
                canvas,
                row_r.x + 36,
                row_r.y + 7,
                row_r.w - 42,
                Self::tab_label(tab, lang),
                FontStyle::Ui14,
                fg,
            );
        }

        // Right scrollable pane
        let right_vp = Rect::new(rect.x + SIDEBAR_W + 1, rect.y, rect.w - SIDEBAR_W - 1, rect.h);
        canvas.push_clip(right_vp);
        let (bx, bw) = Self::body_bounds(rect);
        let top = rect.y + 18 - self.scroll_y;
        self.acc_hits.borrow_mut().clear();
        let content_end = match self.tab {
            SettingsTab::Account => self.render_account(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Network => self.render_network(canvas, top, bx, bw, theme, &p, lang),
            SettingsTab::Bluetooth => self.render_bluetooth(canvas, top, bx, bw, theme, lang),
            SettingsTab::Appearance => self.render_appearance(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Wallpaper => self.render_wallpaper(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Display => self.render_display(canvas, top, bx, bw, theme, ctx, lang),
            SettingsTab::Sound => self.render_sound(canvas, top, bx, bw, theme, lang),
            SettingsTab::Language => self.render_language(canvas, top, bx, bw, theme, ctx, &p, lang),
            SettingsTab::Security => self.render_security(canvas, top, bx, bw, theme, ctx, &p, lang),
            SettingsTab::System => self.render_system(canvas, top, bx, bw, theme, ctx, &p, lang),
        };
        let total_h = (content_end - top) + 34;
        let max_s = (total_h - rect.h).max(0);
        self.max_scroll.set(max_s);
        if max_s > 0 && rect.h > 40 {
            let track_h = rect.h - 16;
            let thumb_h = ((rect.h * track_h) / total_h.max(1)).clamp(28, track_h);
            let thumb_y = rect.y + 8 + ((self.scroll_y.min(max_s) * (track_h - thumb_h)) / max_s.max(1));
            fill_rounded_rect(canvas, rect.right() - 8, thumb_y, 5, thumb_h, 2, theme.text_muted.with_alpha(120));
        }
        canvas.pop_clip();

        if self.acc_busy.is_some() {
            self.acc_busy_drawn.set(true);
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

    fn render_network(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, p: &SystemPrefs, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            i18n::tr(lang, "Wi-Fi y Red", "Wi-Fi & Network", "Wi-Fi i Xarxa"),
            i18n::tr(lang, "Adaptadores reales detectados y conectividad de OrbytOS.", "Detected hardware adapters and OrbytOS network state.", "Adaptadors detectats i estat de xarxa d'OrbytOS."),
            theme,
        );

        let wifi_hw = crate::nethw::wireless_adapter();
        let wifi_status = if p.airplane_mode {
            String::from(i18n::tr(lang, "Modo Avión activo", "Airplane Mode on", "Mode avió actiu"))
        } else {
            match &wifi_hw {
                None => String::from(i18n::tr(lang, "Sin tarjeta Wi-Fi hardware", "No hardware Wi-Fi card", "Sense targeta Wi-Fi")),
                Some(a) => format!("{} · {}", a.name, i18n::tr(lang, "sin driver todavía", "no driver yet", "sense driver encara")),
            }
        };

        Self::draw_group_box(canvas, bx, y, bw, 96, theme);
        draw_wifi_icon(canvas, bx + 20, y + 23, crate::nethw::online(), theme.accent);
        draw_text(canvas, bx + 38, y + 10, "Wi-Fi", FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, bx + 38, y + 28, bw - 110, &wifi_status, FontStyle::Ui12, theme.text_secondary);
        Self::draw_switch(canvas, bx + bw - 54, y + 14, !p.airplane_mode && p.wifi_enabled, theme);
        Self::draw_row_divider(canvas, bx, y + 48, bw, theme);
        draw_text(canvas, bx + 16, y + 58, i18n::tr(lang, "Modo Avión", "Airplane Mode", "Mode avió"), FontStyle::Ui14, theme.text_primary);
        draw_text_clipped(canvas, bx + 16, y + 75, bw - 110, i18n::tr(lang, "Desactiva comunicaciones inalámbricas", "Disable wireless radios", "Desactiva comunicacions sense fils"), FontStyle::Ui12, theme.text_secondary);
        Self::draw_switch(canvas, bx + bw - 54, y + 61, p.airplane_mode, theme);
        y += 110;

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
        let ip_s = if eth_ok {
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

    fn render_bluetooth(&self, canvas: &mut Canvas, top: i32, bx: i32, bw: i32, theme: &Theme, lang: Language) -> i32 {
        let mut y = Self::draw_pane_header(
            canvas, bx, bw, top,
            "Bluetooth",
            i18n::tr(lang, "Controladores inalámbricos de corto alcance.", "Short-range wireless controllers.", "Controladors sense fils de curt abast."),
            theme,
        );
        let usb = crate::nethw::usb_controllers();
        Self::draw_group_box(canvas, bx, y, bw, 128, theme);
        draw_bluetooth_icon(canvas, bx + 20, y + 25, false, theme.text_muted);
        draw_text(canvas, bx + 38, y + 17, "Bluetooth", FontStyle::Ui14Bold, theme.text_primary);
        draw_text(canvas, bx + bw - 108, y + 18, i18n::tr(lang, "No disponible", "Unavailable", "No disponible"), FontStyle::Ui12, theme.text_muted);
        Self::draw_row_divider(canvas, bx, y + 50, bw, theme);
        draw_text_clipped(
            canvas, bx + 16, y + 64, bw - 32,
            i18n::tr(lang, "No se detecta adaptador Bluetooth USB/HCI activo.", "No active USB/HCI Bluetooth adapter detected.", "No s'ha detectat cap adaptador Bluetooth."),
            FontStyle::Ui12, theme.text_secondary,
        );
        draw_text_clipped(
            canvas, bx + 16, y + 88, bw - 32,
            &format!("{}: {}", i18n::tr(lang, "Controladores USB detectados", "USB controllers detected", "Controladors USB"), usb),
            FontStyle::Ui12, theme.text_primary,
        );
        y += 128;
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

        Self::draw_group_box(canvas, bx, y, bw, 162, theme);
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
        y += 176;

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

        // Card 2: Country, Clock 24h/12h, Timezone
        Self::draw_group_box(canvas, bx, y, bw, 162, theme);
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
        y += 176;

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
        Self::draw_group_box(canvas, bx, y, bw, 108, theme);
        let rows = [
            ("PassKit", "Autenticación del usuario para formateo y privilegios"),
            ("/System", "Solo lectura; protegido en Terminal, Explorer y FileKit"),
            ("ConsoleKit", "Pide autorización explícita cuando una app ejecuta comandos"),
        ];
        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = y + i as i32 * 36;
            if i > 0 {
                Self::draw_row_divider(canvas, bx, ry, bw, theme);
            }
            draw_text(canvas, bx + 16, ry + 10, k, FontStyle::Ui14Bold, theme.text_secondary);
            draw_text_clipped(canvas, bx + 112, ry + 10, bw - 126, v, FontStyle::Ui12, theme.text_primary);
        }
        y + 108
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
        let sub = i18n::tr(lang, "Versión 1.0 (Aether) • x86_64 Bare-Metal", "Version 1.0 (Aether) • x86_64 Bare-Metal", "Versió 1.0 (Aether) • x86_64 Bare-Metal");
        let sw = measure_text(sub, FontStyle::Ui12).0;
        draw_text(canvas, cx - sw / 2, y + 84, sub, FontStyle::Ui12, theme.text_secondary);
        y += 108;

        let cpu = io::cpu_info();
        let mem = memory::stats();
        let active_user = if p.user_name.is_empty() { "orbyt" } else { &p.user_name };
        let specs = [
            (i18n::tr(lang, "Usuario / Equipo", "User / Computer", "Usuari / Equip"), format!("{} @ {}", active_user, p.computer_name)),
            (i18n::tr(lang, "Procesador", "Processor", "Processador"), format!("{} ({})", cpu.brand_str(), cpu.logical_cores)),
            (i18n::tr(lang, "Memoria RAM", "Memory", "Memòria"), format!("{} MiB ({} MiB heap)", mem.total_ram_bytes / (1024 * 1024), mem.heap_total_bytes / (1024 * 1024))),
            (i18n::tr(lang, "Pantalla", "Display", "Pantalla"), format!("{} × {} px • 32bpp GOP", ctx.fb_width, ctx.fb_height)),
            ("Kernel / FS", String::from("orbyt-kernel 0.1.0 • OrbytFS + AHCI")),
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
                if row_r.contains(mx, my) {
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

        match self.tab {
            SettingsTab::Account => return self.on_account_click(mx, my),
            SettingsTab::Network => {
                if Rect::new(bx + bw - 60, y + 10, 48, 30).contains(mx, my) {
                    prefs::toggle_wifi();
                    return AppAction::None;
                }
                if Rect::new(bx + bw - 60, y + 56, 48, 30).contains(mx, my) {
                    prefs::toggle_airplane();
                    return AppAction::None;
                }
                self.focus_field = 0;
            }
            SettingsTab::Bluetooth => {
                self.focus_field = 0;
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
                    let pct = 30 + ((mx - slider.x).clamp(0, slider.w) * 70) / slider.w.max(1);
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
                    let pct = ((mx - slider.x).clamp(0, slider.w) * 100) / slider.w.max(1);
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
                if Rect::new(bx + 16, y + 176 + 10, 136, 26).contains(mx, my) {
                    if p.muted || p.volume == 0 {
                        self.sound_feedback = i18n::tr(ctx.lang, "Audio silenciado", "Audio muted", "Àudio silenciat");
                    } else {
                        io::pc_speaker_beep(880, 90);
                        self.sound_feedback = i18n::tr(ctx.lang, "Tono PIT 880 Hz reproducido", "880 Hz tone played", "To reproduït");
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
                let y3 = y2 + 176;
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
                    let limit = if self.focus_field == 4 { 48 } else { 40 };
                    let target = match self.focus_field {
                        1 => Some(&mut self.wifi_ssid_input),
                        2 => Some(&mut self.wifi_pass_input),
                        3 => Some(&mut self.bt_name_input),
                        4 => Some(&mut self.kbd_test_input),
                        5 => Some(&mut self.pass_new_input),
                        6 => Some(&mut self.pass_conf_input),
                        7 => Some(&mut self.pass_cur_input),
                        8 => Some(&mut self.search_query),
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
                _ => {}
            },
            KeyCode::Enter => match self.focus_field {
                1 | 2 => {
                    let target = if self.wifi_ssid_input.trim().is_empty() { "Orbyt-WiFi-5G" } else { self.wifi_ssid_input.trim() };
                    prefs::connect_wifi(target);
                    self.focus_field = 0;
                }
                3 => {
                    let nm = if self.bt_name_input.trim().is_empty() { "Orbyt Audio" } else { self.bt_name_input.trim() };
                    if prefs::pair_bt_device(nm, self.bt_kind) {
                        self.bt_name_input.clear();
                    }
                    self.focus_field = 0;
                }
                5 | 6 | 7 => self.submit_security_password(),
                8 => {
                    if let Some((tab, _)) = self.filtered_entries(prefs::language()).into_iter().next() {
                        self.set_tab(tab);
                    }
                }
                _ => {}
            },
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => match self.focus_field {
                1 if self.wifi_ssid_input.len() < 40 => self.wifi_ssid_input.push(c),
                2 if self.wifi_pass_input.len() < 40 => self.wifi_pass_input.push(c),
                3 if self.bt_name_input.len() < 40 => self.bt_name_input.push(c),
                4 if self.kbd_test_input.len() < 48 => self.kbd_test_input.push(c),
                5 if self.pass_new_input.len() < 40 => self.pass_new_input.push(c),
                6 if self.pass_conf_input.len() < 40 => self.pass_conf_input.push(c),
                7 if self.pass_cur_input.len() < 40 => self.pass_cur_input.push(c),
                8 if self.search_query.len() < 32 => {
                    self.search_query.push(c);
                    if let Some((tab, _)) = self.filtered_entries(prefs::language()).into_iter().next() {
                        self.tab = tab;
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

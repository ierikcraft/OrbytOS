use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_bluetooth_icon, draw_orbyt_logo, draw_search_icon, draw_theme_icon, draw_volume_icon,
    draw_wifi_icon,
};
use orbyt_gfx::shapes::{
    fill_circle_aa, fill_rounded_rect,
    stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::{memory, rtc};

use crate::i18n::{self, Language};
use crate::osd;
use crate::prefs::{self, SystemPrefs};
use crate::theme::{Theme, ThemeMode};
use crate::widgets::{self, ButtonStyle};

pub const MENUBAR_H: i32 = 28;
const CC_PILL_W: i32 = 104;
const CC_POPOVER_W: i32 = 288;
const CC_POPOVER_H: i32 = 324;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMenu {
    None,
    Orbyt,
    File,
    Window,
    ControlCenter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    None,
    AboutOrbytOS,
    OpenLaunchpad,
    OpenSettings,
    LockScreen,
    Reboot,
    Shutdown,
    NewTerminal,
    NewNote,
    NewExplorer,
    NewBrowser,
    CloseWindow,
    MinimizeWindow,
    MaximizeWindow,
    ToggleMissionControl,
    ToggleClipboardHistory,
    EmojiPicker,
    TakeScreenshot,
    ToggleTheme,
    OpenSpotlight,
    ToggleNotifications,
    ReportProblem,
    SetLanguage(Language),
}

pub struct MenuBar {
    pub open_menu: OpenMenu,
}

impl MenuBar {
    pub fn new() -> Self {
        Self {
            open_menu: OpenMenu::None,
        }
    }

    pub fn close(&mut self) {
        self.open_menu = OpenMenu::None;
    }

    fn menu_positions(active_app_title: &str, lang: Language) -> (i32, i32, i32, i32) {
        let (aw, _) = measure_text(active_app_title, FontStyle::Ui14Bold);
        let file_lbl = i18n::tr(lang, "Archivo", "File", "Arxiu");
        let win_lbl = i18n::tr(lang, "Ventana", "Window", "Finestra");
        let file_w = measure_text(file_lbl, FontStyle::Ui14).0 + 16;
        let win_w = measure_text(win_lbl, FontStyle::Ui14).0 + 16;
        let file_x = 42 + crate::rion::menubar_offset() + aw + 18;
        let window_x = file_x + file_w + 4;
        (file_x, file_w, window_x, win_w)
    }

    pub(crate) fn right_positions(screen_w: i32, p: &SystemPrefs) -> (i32, i32, i32, i32, i32) {
        let clock_s = i18n::format_clock(rtc::read_datetime(), p.lang, p.clock_24h, p.tz_offset_hours);
        let cw = measure_text(&clock_s, FontStyle::Ui14).0;
        let cam_on = crate::orbytscript::camera_active();
        let mic_on = crate::orbytscript::mic_active();
        let notif_w = if crate::notifications::unread_count() > 0 || crate::notifications::is_dnd() { 18 } else { 0 };
        let extra_w = (if mic_on { 50 } else { 0 }) + (if cam_on { 52 } else { 0 }) + notif_w;
        let clock_x = screen_w - cw - 14 - extra_w;
        let cc_x = clock_x - CC_PILL_W - 10;
        let theme_cx = cc_x - 18;
        let search_cx = theme_cx - 24;
        (clock_x, cc_x, theme_cx, search_cx, cw)
    }

    fn dropdown_rect(&self, screen_w: i32, active_app_title: &str, lang: Language) -> Rect {
        let (file_x, _, window_x, _) = Self::menu_positions(active_app_title, lang);
        match self.open_menu {
            OpenMenu::None => Rect::new(0, 0, 0, 0),
            OpenMenu::Orbyt => Rect::new(8 + crate::rion::menubar_offset(), MENUBAR_H + 4, 248, 244),
            OpenMenu::File => Rect::new(file_x, MENUBAR_H + 4, 232, 162),
            OpenMenu::Window => Rect::new(window_x, MENUBAR_H + 4, 256, 170),
            OpenMenu::ControlCenter => Rect::new(
                (screen_w - CC_POPOVER_W - 12).max(8),
                MENUBAR_H + 6,
                CC_POPOVER_W,
                CC_POPOVER_H,
            ),
        }
    }

    fn menu_items(menu: OpenMenu, lang: Language) -> Vec<(&'static str, &'static str, MenuAction, bool)> {
        match menu {
            OpenMenu::Orbyt => alloc::vec![
                (i18n::tr(lang, "Acerca de OrbytOS", "About OrbytOS", "Quant a OrbytOS"), "", MenuAction::AboutOrbytOS, false),
                (i18n::tr(lang, "Abrir Launchpad", "Open Launchpad", "Obrir Launchpad"), "F4", MenuAction::OpenLaunchpad, true),
                (i18n::tr(lang, "Ajustes del Sistema...", "System Settings...", "Configuració del Sistema..."), "", MenuAction::OpenSettings, true),
                (i18n::tr(lang, "Informar de un problema...", "Report a Problem...", "Informa d'un problema..."), "", MenuAction::ReportProblem, true),
                (i18n::tr(lang, "Bloquear pantalla", "Lock Screen", "Bloqueja pantalla"), "Ctrl+Alt+L", MenuAction::LockScreen, true),
                (i18n::tr(lang, "Reiniciar...", "Restart...", "Reinicia..."), "", MenuAction::Reboot, false),
                (i18n::tr(lang, "Apagar...", "Shut Down...", "Apaga..."), "", MenuAction::Shutdown, false),
            ],
            OpenMenu::File => alloc::vec![
                (i18n::tr(lang, "Nueva ventana Explorer", "New Explorer Window", "Nova finestra Explorer"), "", MenuAction::NewExplorer, false),
                (i18n::tr(lang, "Nueva ventana Orbit", "New Orbit Window", "Nova finestra Orbit"), "", MenuAction::NewBrowser, false),
                (i18n::tr(lang, "Nueva Terminal", "New Terminal", "Nova Terminal"), "", MenuAction::NewTerminal, false),
                (i18n::tr(lang, "Nueva Nota", "New Note", "Nova Nota"), "", MenuAction::NewNote, true),
                (i18n::tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), "Ctrl+W", MenuAction::CloseWindow, false),
            ],
            OpenMenu::Window => alloc::vec![
                (i18n::tr(lang, "Minimizar", "Minimize", "Minimitza"), "", MenuAction::MinimizeWindow, false),
                (i18n::tr(lang, "Maximizar / Restaurar", "Zoom / Restore", "Maximitza / Restaura"), "Ctrl+Alt+↑", MenuAction::MaximizeWindow, true),
                ("Mission Control", "F9", MenuAction::ToggleMissionControl, false),
                (i18n::tr(lang, "Historial Portapapeles", "Clipboard History", "Historial Porta-retalls"), "Ctrl+Shift+V", MenuAction::ToggleClipboardHistory, false),
                (i18n::tr(lang, "Emoji y símbolos", "Emoji & Symbols", "Emoji i símbols"), "Ctrl+Alt+Espacio", MenuAction::EmojiPicker, true),
                (i18n::tr(lang, "Cambiar tema", "Toggle Theme", "Canvia el tema"), "", MenuAction::ToggleTheme, false),
            ],
            OpenMenu::None | OpenMenu::ControlCenter => Vec::new(),
        }
    }

    fn draw_battery(canvas: &mut Canvas, x: i32, y: i32, b: &orbyt_kernel::laptop::Battery, theme: &Theme) {
        stroke_rounded_rect(canvas, x, y, 24, 12, 4, theme.text_secondary);
        canvas.fill_rect(x + 25, y + 4, 2, 4, theme.text_secondary);
        let color = match b.percent {
            _ if b.charging || b.plugged => Color::rgb(52, 199, 89),
            0..=20 => Color::rgb(255, 69, 58),
            _ => theme.text_primary,
        };
        canvas.fill_rect(x + 3, y + 3, (18 * b.percent as i32 / 100).max(1), 6, color);
    }

    fn render_control_center(&self, canvas: &mut Canvas, r: Rect, theme: &Theme, p: &SystemPrefs, mx: i32, my: i32) {
        let lang = p.lang;
        crate::glassui::panel(canvas, r, 20, theme);

        // Row 1: 2x2 Modular Glass Tiles
        let wifi_on = prefs::is_network_allowed() && crate::nethw::online();
        let ssid = orbyt_kernel::net::wifi::connected();
        let wifi_hw = orbyt_kernel::net::wifi::present();
        let net_lbl = if wifi_hw { "Wi-Fi" } else if crate::nethw::wireless_adapter().is_none() { "Ethernet" } else { "Red" };
        let dnd_on = crate::notifications::is_dnd();
        let dark_on = theme.mode == ThemeMode::Dark;
        let tiles: [(Rect, bool, &str, &str); 4] = [
            (
                Rect::new(r.x + 12, r.y + 12, 128, 46),
                if wifi_hw { p.wifi_enabled && !p.airplane_mode } else { wifi_on },
                net_lbl,
                match &ssid {
                    Some(n) => n.as_str(),
                    None if wifi_hw && !(p.wifi_enabled && !p.airplane_mode) => "Desactivado",
                    None if wifi_on => "Conectado",
                    None => "Sin enlace",
                },
            ),
            (
                Rect::new(r.x + 148, r.y + 12, 128, 46),
                dnd_on,
                i18n::tr(lang, "No molestar", "Do Not Disturb", "No molestar"),
                if dnd_on { "Activo" } else { "Desactivado" },
            ),
            (
                Rect::new(r.x + 12, r.y + 64, 128, 46),
                p.night_shift,
                i18n::tr(lang, "Luz nocturna", "Night Shift", "Llum nocturna"),
                if p.night_shift { "Cálida" } else { "Normal" },
            ),
            (
                Rect::new(r.x + 148, r.y + 64, 128, 46),
                dark_on,
                i18n::tr(lang, "Aspecto", "Appearance", "Aparença"),
                if dark_on { "Oscuro" } else { "Claro" },
            ),
        ];

        for (i, (tr_r, on, title, sub)) in tiles.iter().enumerate() {
            widgets::draw_card(canvas, *tr_r, 10, theme);
            let badge_c = if *on {
                if i == 1 { Color::rgb(175, 82, 222) } else { theme.accent }
            } else {
                theme.surface_elevated
            };
            let cx = tr_r.x + 22;
            let cy = tr_r.y + 23;
            fill_circle_aa(canvas, cx, cy, 14, badge_c);
            let ic = if *on { Color::WHITE } else { theme.text_primary };
            match i {
                0 => draw_wifi_icon(canvas, cx, cy, *on, ic),
                1 => {
                    fill_circle_aa(canvas, cx, cy, 6, ic);
                    if *on {
                        fill_circle_aa(canvas, cx + 3, cy - 2, 4, badge_c);
                    }
                }
                2 => draw_theme_icon(canvas, cx, cy, true, ic),
                _ => draw_theme_icon(canvas, cx, cy, *on, ic),
            }
            draw_text(canvas, tr_r.x + 42, tr_r.y + 8, title, FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, tr_r.x + 42, tr_r.y + 24, 80, sub, FontStyle::Ui12, theme.text_muted);
        }

        // Row 2: Display Card
        let disp_card = Rect::new(r.x + 12, r.y + 118, r.w - 24, 52);
        widgets::draw_card(canvas, disp_card, 10, theme);
        draw_text(
            canvas,
            disp_card.x + 10,
            disp_card.y + 6,
            i18n::tr(lang, "Pantalla", "Display", "Pantalla"),
            FontStyle::Ui12,
            theme.text_secondary,
        );
        let b_pct = format!("{}%", p.brightness);
        let b_pw = measure_text(&b_pct, FontStyle::Ui12).0;
        draw_text(canvas, disp_card.right() - 10 - b_pw, disp_card.y + 6, &b_pct, FontStyle::Ui12, theme.text_primary);
        widgets::draw_thick_slider(
            canvas,
            Rect::new(r.x + 22, r.y + 142, r.w - 44, 20),
            p.brightness,
            30,
            100,
            theme,
        );

        // Row 3: Sound Card
        let snd_card = Rect::new(r.x + 12, r.y + 176, r.w - 24, 52);
        widgets::draw_card(canvas, snd_card, 10, theme);
        draw_text(
            canvas,
            snd_card.x + 10,
            snd_card.y + 6,
            i18n::tr(lang, "Sonido", "Sound", "So"),
            FontStyle::Ui12,
            theme.text_secondary,
        );
        let v_pct = if p.muted { String::from("Mute") } else { format!("{}%", p.volume) };
        let v_pw = measure_text(&v_pct, FontStyle::Ui12).0;
        draw_text(canvas, snd_card.right() - 10 - v_pw, snd_card.y + 6, &v_pct, FontStyle::Ui12, theme.text_primary);
        widgets::draw_thick_slider(
            canvas,
            Rect::new(r.x + 22, r.y + 200, r.w - 44, 20),
            if p.muted { 0 } else { p.volume },
            0,
            100,
            theme,
        );

        // Row 4: Language & Keyboard Compact Card
        let lk_card = Rect::new(r.x + 12, r.y + 234, r.w - 24, 48);
        widgets::draw_card(canvas, lk_card, 10, theme);
        let l_y = r.y + 240;
        draw_text(canvas, r.x + 20, l_y + 2, i18n::tr(lang, "Idioma", "Lang", "Idioma"), FontStyle::Ui12, theme.text_muted);
        for (i, &l) in Language::ALL.iter().enumerate() {
            let lr = Rect::new(r.x + 74 + i as i32 * 64, l_y, 58, 18);
            let active = lang == l;
            fill_rounded_rect(canvas, lr.x, lr.y, lr.w, lr.h, 5, if active { theme.accent } else { theme.surface_elevated });
            let cw = measure_text(l.code(), FontStyle::Ui12).0;
            draw_text(canvas, lr.x + (lr.w - cw) / 2, lr.y + 2, l.code(), FontStyle::Ui12, if active { Color::WHITE } else { theme.text_primary });
        }

        let k_y = r.y + 260;
        draw_text(canvas, r.x + 20, k_y + 2, i18n::tr(lang, "Teclado", "Kbd", "Teclat"), FontStyle::Ui12, theme.text_muted);
        for (i, &kl) in prefs::KeyboardLayout::ALL.iter().enumerate() {
            let kr = Rect::new(r.x + 74 + i as i32 * 33, k_y, 29, 18);
            let active = p.kbd_layout == kl;
            fill_rounded_rect(canvas, kr.x, kr.y, kr.w, kr.h, 5, if active { theme.accent } else { theme.surface_elevated });
            let lbl = match kl {
                prefs::KeyboardLayout::Latam => "LA",
                _ => kl.label(),
            };
            let kw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, kr.x + (kr.w - kw) / 2, kr.y + 2, lbl, FontStyle::Ui12, if active { Color::WHITE } else { theme.text_primary });
        }

        // Row 5: Quick Footer Actions
        let f_y = r.y + 288;
        let btns = [
            (Rect::new(r.x + 12, f_y, 84, 26), i18n::tr(lang, "Captura", "Capture", "Captura")),
            (Rect::new(r.x + 102, f_y, 84, 26), i18n::tr(lang, "Bloquear", "Lock", "Bloqueja")),
            (Rect::new(r.x + 192, f_y, 84, 26), i18n::tr(lang, "Ajustes...", "Settings...", "Ajustos...")),
        ];
        for (br, lbl) in btns {
            widgets::draw_button(canvas, br, lbl, ButtonStyle::Secondary, br.contains(mx, my), theme);
        }
    }

    pub fn render(
        &self,
        canvas: &mut Canvas,
        theme: &Theme,
        active_app_title: &str,
        mx: i32,
        my: i32,
    ) {
        let w = canvas.width as i32;
        let p = prefs::snapshot();
        let lang = p.lang;

        // Liquid Glass menu bar: no background at all. The text colour follows what is
        // behind it (light text over dark wallpaper, dark text over bright), with a very
        // faint shade at the top for legibility.
        let bright = strip_luma(canvas, MENUBAR_H) > 150;
        let full_theme = *theme;
        let mut bar_theme = *theme;
        if bright {
            bar_theme.text_primary = Color::rgb(18, 20, 26);
            bar_theme.text_secondary = Color::rgba(18, 20, 26, 170);
            bar_theme.surface_hover = Color::rgba(0, 0, 0, 26);
        } else {
            bar_theme.text_primary = Color::rgb(255, 255, 255);
            bar_theme.text_secondary = Color::rgba(255, 255, 255, 190);
            bar_theme.surface_hover = Color::rgba(255, 255, 255, 40);
            canvas.fill_rect_vgradient(0, 0, w, MENUBAR_H + 8, Color::rgba(0, 0, 0, 46), Color::rgba(0, 0, 0, 0));
        }
        if crate::prefs::a11y().reduce_transparency {
            canvas.fill_rect(0, 0, w, MENUBAR_H, theme.menubar_tint);
            bar_theme = *theme;
        }
        let theme = &bar_theme;

        // Left: [RionAI button slot] + Orbyt logo + bold app title + File + Window
        let off = crate::rion::menubar_offset();
        let orbyt_pill = Rect::new(6 + off, 3, 28, 22);
        if self.open_menu == OpenMenu::Orbyt {
            fill_rounded_rect(canvas, orbyt_pill.x, orbyt_pill.y, orbyt_pill.w, orbyt_pill.h, 11, theme.surface_hover);
        } else if orbyt_pill.contains(mx, my) {
            fill_rounded_rect(canvas, orbyt_pill.x, orbyt_pill.y, orbyt_pill.w, orbyt_pill.h, 11, theme.surface_hover);
        }
        draw_orbyt_logo(canvas, 20 + off, 14, 22, theme.text_primary);

        let app_x = 42 + off;
        draw_text(canvas, app_x, 6, active_app_title, FontStyle::Ui14Bold, theme.text_primary);

        let (file_x, file_w, window_x, window_w) = Self::menu_positions(active_app_title, lang);
        let file_pill = Rect::new(file_x, 3, file_w, 22);
        if self.open_menu == OpenMenu::File {
            fill_rounded_rect(canvas, file_pill.x, file_pill.y, file_pill.w, file_pill.h, 11, theme.surface_hover);
        } else if file_pill.contains(mx, my) {
            fill_rounded_rect(canvas, file_pill.x, file_pill.y, file_pill.w, file_pill.h, 11, theme.surface_hover);
        }
        draw_text(canvas, file_x + 8, 6, i18n::tr(lang, "Archivo", "File", "Arxiu"), FontStyle::Ui14, theme.text_primary);

        let win_pill = Rect::new(window_x, 3, window_w, 22);
        if self.open_menu == OpenMenu::Window {
            fill_rounded_rect(canvas, win_pill.x, win_pill.y, win_pill.w, win_pill.h, 11, theme.surface_hover);
        } else if win_pill.contains(mx, my) {
            fill_rounded_rect(canvas, win_pill.x, win_pill.y, win_pill.w, win_pill.h, 11, theme.surface_hover);
        }
        draw_text(canvas, window_x + 8, 6, i18n::tr(lang, "Ventana", "Window", "Finestra"), FontStyle::Ui14, theme.text_primary);

        // Right cluster: [Privacy LEDs (CAM / MIC)] <- Clock <- Control Center <- Theme <- Spotlight <- RAM pill
        let (clock_x, cc_x, theme_cx, search_cx, cw) = Self::right_positions(w, &p);
        let cam_on = crate::orbytscript::camera_active();
        let mic_on = crate::orbytscript::mic_active();
        let mut rx = w - 10;
        if mic_on {
            rx -= 46;
            fill_rounded_rect(canvas, rx, 5, 46, 18, 9, Color::rgba(22, 163, 74, 52));
            stroke_rounded_rect(canvas, rx, 5, 46, 18, 9, Color::rgba(34, 197, 94, 150));
            fill_circle_aa(canvas, rx + 9, 14, 5, Color::rgba(34, 197, 94, 80));
            fill_circle_aa(canvas, rx + 9, 14, 3, Color::rgb(34, 197, 94));
            draw_text(canvas, rx + 17, 6, "MIC", FontStyle::Ui12, Color::rgb(134, 239, 172));
            rx -= 4;
        }
        if cam_on {
            rx -= 48;
            fill_rounded_rect(canvas, rx, 5, 48, 18, 9, Color::rgba(22, 163, 74, 52));
            stroke_rounded_rect(canvas, rx, 5, 48, 18, 9, Color::rgba(34, 197, 94, 150));
            fill_circle_aa(canvas, rx + 9, 14, 5, Color::rgba(34, 197, 94, 80));
            fill_circle_aa(canvas, rx + 9, 14, 3, Color::rgb(34, 197, 94));
            draw_text(canvas, rx + 17, 6, "CAM", FontStyle::Ui12, Color::rgb(134, 239, 172));
        }

        let clock_s = i18n::format_clock(rtc::read_datetime(), lang, p.clock_24h, p.tz_offset_hours);
        let unread = crate::notifications::unread_count();
        let dnd = crate::notifications::is_dnd();
        let notif_open = crate::notifications::is_panel_open();
        let clock_pill_w = cw + if unread > 0 || dnd { 26 } else { 12 };
        if notif_open {
            fill_rounded_rect(canvas, clock_x - 6, 3, clock_pill_w, 22, 11, theme.surface_hover);
        }
        draw_text(canvas, clock_x, 6, &clock_s, FontStyle::Ui14, theme.text_primary);
        if dnd {
            fill_circle_aa(canvas, clock_x + cw + 9, 14, 4, Color::rgb(175, 82, 222));
        } else if unread > 0 {
            let badge_s = if unread > 9 { String::from("9+") } else { format!("{}", unread) };
            let bw = measure_text(&badge_s, FontStyle::Ui12).0 + 8;
            fill_rounded_rect(canvas, clock_x + cw + 5, 6, bw, 16, 8, theme.accent);
            draw_text(canvas, clock_x + cw + 9, 7, &badge_s, FontStyle::Ui12, Color::WHITE);
        }

        if self.open_menu == OpenMenu::ControlCenter {
            fill_rounded_rect(canvas, cc_x, 3, CC_PILL_W, 22, 11, theme.surface_hover);
        } else if Rect::new(cc_x, 3, CC_PILL_W, 22).contains(mx, my) {
            fill_rounded_rect(canvas, cc_x, 3, CC_PILL_W, 22, 11, theme.surface_hover);
        }
        let wifi_on = prefs::is_network_allowed() && crate::nethw::online();
        draw_wifi_icon(canvas, cc_x + 15, 14, wifi_on, theme.text_primary);
        draw_bluetooth_icon(canvas, cc_x + 37, 14, orbyt_kernel::bt::state().ready, theme.text_primary);
        draw_volume_icon(canvas, cc_x + 59, 14, p.volume, p.muted, theme.text_primary);
        draw_text(canvas, cc_x + 76, 7, lang.code(), FontStyle::Ui12, theme.text_primary);

        draw_theme_icon(
            canvas,
            theme_cx,
            14,
            theme.mode == ThemeMode::Dark,
            theme.text_primary,
        );
        draw_search_icon(canvas, search_cx, 14, theme.text_primary);

        let mem = memory::stats();
        let used_mb = (mem.heap_used_bytes / (1024 * 1024)).max(1);
        let total_mb = mem.heap_total_bytes / (1024 * 1024);
        let ram_s = format!("RAM {}/{}M", used_mb, total_mb);
        let rw = measure_text(&ram_s, FontStyle::Ui12).0;
        let pill_w = rw + 14;
        let right_edge = if crate::rion::toolbar_enabled() {
            crate::rion::button_rect(w).x
        } else {
            search_cx - 11
        };
        let pill_x = right_edge - pill_w - 8;
        draw_text(canvas, pill_x + 7, 6, &ram_s, FontStyle::Ui12, theme.text_secondary);
        if let Some(b) = orbyt_kernel::laptop::battery() {
            let s = format!("{}%", b.percent);
            let x = pill_x - 34 - measure_text(&s, FontStyle::Ui12).0;
            draw_text(canvas, x, 7, &s, FontStyle::Ui12, theme.text_primary);
            Self::draw_battery(canvas, pill_x - 28, 8, &b, theme);
        }

        // Popovers use the full theme (their glass is not over the wallpaper colour).
        let theme = &full_theme;
        // Active menu / Control Center popover
        if self.open_menu == OpenMenu::ControlCenter {
            let r = self.dropdown_rect(w, active_app_title, lang);
            self.render_control_center(canvas, r, theme, &p, mx, my);
        } else if self.open_menu != OpenMenu::None {
            let r = self.dropdown_rect(w, active_app_title, lang);
            crate::glassui::panel(canvas, r, 14, theme);

            let items = Self::menu_items(self.open_menu, lang);
            let mut iy = r.y + 6;
            for &(label, shortcut, _, sep_after) in &items {
                let row_r = Rect::new(r.x + 5, iy, r.w - 10, 26);
                let hovered = row_r.contains(mx, my);
                if hovered {
                    fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 6, theme.accent);
                }
                draw_text(
                    canvas,
                    row_r.x + 10,
                    row_r.y + 5,
                    label,
                    FontStyle::Ui14,
                    if hovered { Color::WHITE } else { theme.text_primary },
                );
                if !shortcut.is_empty() {
                    let sw = measure_text(shortcut, FontStyle::Ui12).0;
                    draw_text(
                        canvas,
                        row_r.right() - sw - 8,
                        row_r.y + 6,
                        shortcut,
                        FontStyle::Ui12,
                        if hovered { Color::rgba(255, 255, 255, 220) } else { theme.text_muted },
                    );
                }
                iy += 28;
                if sep_after {
                    canvas.fill_rect(r.x + 10, iy + 3, r.w - 20, 1, theme.divider);
                    iy += 8;
                }
            }
        }
    }

    pub fn on_mouse_down(
        &mut self,
        screen_w: i32,
        active_app_title: &str,
        mx: i32,
        my: i32,
    ) -> (bool, MenuAction) {
        let p = prefs::snapshot();
        let lang = p.lang;

        if self.open_menu == OpenMenu::ControlCenter {
            let r = self.dropdown_rect(screen_w, active_app_title, lang);
            if r.contains(mx, my) {
                let tiles = [
                    Rect::new(r.x + 12, r.y + 12, 128, 46),
                    Rect::new(r.x + 148, r.y + 12, 128, 46),
                    Rect::new(r.x + 12, r.y + 64, 128, 46),
                    Rect::new(r.x + 148, r.y + 64, 128, 46),
                ];
                for (i, tr_r) in tiles.iter().enumerate() {
                    if tr_r.contains(mx, my) {
                        match i {
                            0 => {
                                prefs::toggle_wifi();
                                let p = prefs::snapshot();
                                osd::show_toggle(if orbyt_kernel::net::wifi::present() { "Wi-Fi" } else { "Red" }, p.wifi_enabled && !p.airplane_mode);
                            }
                            1 => {
                                let dnd = crate::notifications::toggle_dnd();
                                osd::show_toggle("No molestar", dnd);
                            }
                            2 => {
                                prefs::toggle_night_shift();
                                osd::show_toggle("Luz nocturna", prefs::snapshot().night_shift);
                            }
                            _ => {
                                self.open_menu = OpenMenu::None;
                                return (true, MenuAction::ToggleTheme);
                            }
                        }
                        return (true, MenuAction::None);
                    }
                }
                let b_slider = Rect::new(r.x + 22, r.y + 142, r.w - 44, 20);
                if b_slider.contains(mx, my) {
                    let pct = 30 + ((mx - b_slider.x).clamp(0, (b_slider.w).max(0)) * 70) / b_slider.w.max(1);
                    let pct_u8 = pct as u8;
                    prefs::set_brightness(pct_u8);
                    osd::show_brightness(pct_u8);
                    return (true, MenuAction::None);
                }
                let v_slider = Rect::new(r.x + 22, r.y + 200, r.w - 44, 20);
                if v_slider.contains(mx, my) {
                    let pct = ((mx - v_slider.x).clamp(0, (v_slider.w).max(0)) * 100) / v_slider.w.max(1);
                    let pct_u8 = pct as u8;
                    prefs::set_volume(pct_u8);
                    osd::show_volume(pct_u8, pct_u8 == 0);
                    return (true, MenuAction::None);
                }
                let l_y = r.y + 240;
                for (i, &l) in Language::ALL.iter().enumerate() {
                    if Rect::new(r.x + 74 + i as i32 * 64, l_y, 58, 18).contains(mx, my) {
                        prefs::set_language(l);
                        return (true, MenuAction::SetLanguage(l));
                    }
                }
                let k_y = r.y + 260;
                for (i, &kl) in prefs::KeyboardLayout::ALL.iter().enumerate() {
                    if Rect::new(r.x + 74 + i as i32 * 33, k_y, 29, 18).contains(mx, my) {
                        prefs::set_kbd_layout(kl);
                        return (true, MenuAction::None);
                    }
                }
                let f_y = r.y + 288;
                if Rect::new(r.x + 12, f_y, 84, 26).contains(mx, my) {
                    self.open_menu = OpenMenu::None;
                    return (true, MenuAction::TakeScreenshot);
                }
                if Rect::new(r.x + 102, f_y, 84, 26).contains(mx, my) {
                    self.open_menu = OpenMenu::None;
                    return (true, MenuAction::LockScreen);
                }
                if Rect::new(r.x + 192, f_y, 84, 26).contains(mx, my) {
                    self.open_menu = OpenMenu::None;
                    return (true, MenuAction::OpenSettings);
                }
                return (true, MenuAction::None);
            }
        } else if self.open_menu != OpenMenu::None {
            let r = self.dropdown_rect(screen_w, active_app_title, lang);
            if r.contains(mx, my) {
                let items = Self::menu_items(self.open_menu, lang);
                let mut iy = r.y + 6;
                for &(_, _, action, sep_after) in &items {
                    let row_r = Rect::new(r.x + 5, iy, r.w - 10, 26);
                    if row_r.contains(mx, my) {
                        self.open_menu = OpenMenu::None;
                        return (true, action);
                    }
                    iy += 28;
                    if sep_after {
                        iy += 8;
                    }
                }
                return (true, MenuAction::None);
            }
        }

        if my >= 0 && my < MENUBAR_H {
            let (file_x, file_w, window_x, window_w) = Self::menu_positions(active_app_title, lang);
            let off = crate::rion::menubar_offset();
            if mx >= 4 + off && mx < 38 + off {
                self.open_menu = if self.open_menu == OpenMenu::Orbyt { OpenMenu::None } else { OpenMenu::Orbyt };
                return (true, MenuAction::None);
            }
            if mx >= file_x && mx < file_x + file_w {
                self.open_menu = if self.open_menu == OpenMenu::File { OpenMenu::None } else { OpenMenu::File };
                return (true, MenuAction::None);
            }
            if mx >= window_x && mx < window_x + window_w {
                self.open_menu = if self.open_menu == OpenMenu::Window { OpenMenu::None } else { OpenMenu::Window };
                return (true, MenuAction::None);
            }

            let (clock_x, cc_x, theme_cx, search_cx, cw) = Self::right_positions(screen_w, &p);
            if mx >= clock_x - 6 && mx < clock_x + cw + 28 {
                self.open_menu = OpenMenu::None;
                return (true, MenuAction::ToggleNotifications);
            }
            if mx >= cc_x && mx < cc_x + CC_PILL_W {
                self.open_menu = if self.open_menu == OpenMenu::ControlCenter {
                    OpenMenu::None
                } else {
                    OpenMenu::ControlCenter
                };
                return (true, MenuAction::None);
            }
            if (mx - theme_cx).abs() <= 11 {
                self.open_menu = OpenMenu::None;
                return (true, MenuAction::ToggleTheme);
            }
            if (mx - search_cx).abs() <= 11 {
                self.open_menu = OpenMenu::None;
                return (true, MenuAction::OpenSpotlight);
            }
            self.open_menu = OpenMenu::None;
            return (true, MenuAction::None);
        }

        if self.open_menu != OpenMenu::None {
            self.open_menu = OpenMenu::None;
            return (true, MenuAction::None);
        }

        (false, MenuAction::None)
    }
}

/// Average luma (0..255) of the top `h` rows of the canvas, sampled sparsely.
fn strip_luma(canvas: &Canvas, h: i32) -> u32 {
    let w = canvas.width;
    let (mut sum, mut n) = (0u32, 0u32);
    let mut y = 2usize;
    while y < h.max(1) as usize && y < canvas.height {
        let mut x = 4usize;
        while x < w {
            let (r, g, b) = Color::from_pixel(canvas.pixels[y * w + x], canvas.format);
            sum += (r as u32 * 54 + g as u32 * 183 + b as u32 * 19) >> 8;
            n += 1;
            x += 23;
        }
        y += 6;
    }
    if n == 0 { 128 } else { sum / n }
}

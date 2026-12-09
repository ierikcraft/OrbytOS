use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_bluetooth_icon, draw_orbyt_logo, draw_search_icon, draw_theme_icon, draw_volume_icon,
    draw_wifi_icon,
};
use orbyt_gfx::shapes::{
    draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::{memory, rtc};

use crate::i18n::{self, Language};
use crate::prefs::{self, SystemPrefs};
use crate::theme::{Theme, ThemeMode};

pub const MENUBAR_H: i32 = 28;
const CC_PILL_W: i32 = 104;
const CC_POPOVER_W: i32 = 264;
const CC_POPOVER_H: i32 = 262;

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
    ToggleTheme,
    OpenSpotlight,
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
        let extra_w = (if mic_on { 50 } else { 0 }) + (if cam_on { 52 } else { 0 });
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
            OpenMenu::Orbyt => Rect::new(8 + crate::rion::menubar_offset(), MENUBAR_H + 4, 224, 214),
            OpenMenu::File => Rect::new(file_x, MENUBAR_H + 4, 214, 154),
            OpenMenu::Window => Rect::new(window_x, MENUBAR_H + 4, 206, 126),
            OpenMenu::ControlCenter => Rect::new(
                (screen_w - CC_POPOVER_W - 12).max(8),
                MENUBAR_H + 6,
                CC_POPOVER_W,
                CC_POPOVER_H,
            ),
        }
    }

    fn menu_items(menu: OpenMenu, lang: Language) -> Vec<(&'static str, MenuAction, bool)> {
        match menu {
            OpenMenu::Orbyt => alloc::vec![
                (i18n::tr(lang, "Acerca de OrbytOS", "About OrbytOS", "Quant a OrbytOS"), MenuAction::AboutOrbytOS, false),
                (i18n::tr(lang, "Abrir Launchpad (F4)", "Open Launchpad (F4)", "Obrir Launchpad (F4)"), MenuAction::OpenLaunchpad, true),
                (i18n::tr(lang, "Ajustes del Sistema...", "System Settings...", "Configuració del Sistema..."), MenuAction::OpenSettings, true),
                (i18n::tr(lang, "Bloquear pantalla", "Lock Screen", "Bloqueja pantalla"), MenuAction::LockScreen, true),
                (i18n::tr(lang, "Reiniciar...", "Restart...", "Reinicia..."), MenuAction::Reboot, false),
                (i18n::tr(lang, "Apagar...", "Shut Down...", "Apaga..."), MenuAction::Shutdown, false),
            ],
            OpenMenu::File => alloc::vec![
                (i18n::tr(lang, "Nueva ventana Explorer", "New Explorer Window", "Nova finestra Explorer"), MenuAction::NewExplorer, false),
                (i18n::tr(lang, "Nueva ventana Orbit", "New Orbit Window", "Nova finestra Orbit"), MenuAction::NewBrowser, false),
                (i18n::tr(lang, "Nueva Terminal", "New Terminal", "Nova Terminal"), MenuAction::NewTerminal, false),
                (i18n::tr(lang, "Nueva Nota", "New Note", "Nova Nota"), MenuAction::NewNote, true),
                (i18n::tr(lang, "Cerrar ventana", "Close Window", "Tanca finestra"), MenuAction::CloseWindow, false),
            ],
            OpenMenu::Window => alloc::vec![
                (i18n::tr(lang, "Minimizar", "Minimize", "Minimitza"), MenuAction::MinimizeWindow, false),
                (i18n::tr(lang, "Maximizar / Restaurar", "Zoom / Restore", "Maximitza / Restaura"), MenuAction::MaximizeWindow, true),
                (i18n::tr(lang, "Cambiar tema", "Toggle Theme", "Canvia el tema"), MenuAction::ToggleTheme, false),
            ],
            OpenMenu::None | OpenMenu::ControlCenter => Vec::new(),
        }
    }

    fn render_control_center(&self, canvas: &mut Canvas, r: Rect, theme: &Theme, p: &SystemPrefs) {
        let lang = p.lang;
        draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 12, 16, 85);
        canvas.blur_rect_fast(r.x, r.y, r.w, r.h);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, theme.menu_bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, theme.window_border);

        // Top 3 quick toggles: Wi-Fi, Bluetooth, Night Shift
        // Real state: the network is on when an adapter with a driver has link; Bluetooth has no driver yet.
        let wifi_on = prefs::is_network_allowed() && crate::nethw::online();
        let net_lbl = if crate::nethw::wireless_adapter().is_none() { "Ethernet" } else { "Red" };
        let toggles: [(bool, &str); 3] = [
            (wifi_on, net_lbl),
            (false, "Bluetooth"),
            (p.night_shift, i18n::tr(lang, "Nocturna", "Night", "Nocturna")),
        ];
        for (i, &(on, lbl)) in toggles.iter().enumerate() {
            let tr_r = Rect::new(r.x + 12 + i as i32 * 83, r.y + 12, 74, 52);
            let bg = if on { theme.accent } else { theme.surface_elevated };
            fill_rounded_rect(canvas, tr_r.x, tr_r.y, tr_r.w, tr_r.h, 9, bg);
            if !on {
                stroke_rounded_rect(canvas, tr_r.x, tr_r.y, tr_r.w, tr_r.h, 9, theme.divider);
            }
            let ic = if on { Color::WHITE } else { theme.text_primary };
            match i {
                0 => draw_wifi_icon(canvas, tr_r.x + tr_r.w / 2, tr_r.y + 18, wifi_on, ic),
                1 => draw_bluetooth_icon(canvas, tr_r.x + tr_r.w / 2, tr_r.y + 18, false, ic),
                _ => draw_theme_icon(canvas, tr_r.x + tr_r.w / 2, tr_r.y + 18, true, ic),
            }
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            draw_text(canvas, tr_r.x + (tr_r.w - lw) / 2, tr_r.y + 32, lbl, FontStyle::Ui12, ic);
        }

        // Brightness slider
        let b_y = r.y + 74;
        draw_text(canvas, r.x + 14, b_y, i18n::tr(lang, "Brillo", "Brightness", "Brillantor"), FontStyle::Ui12, theme.text_secondary);
        let b_pct = format!("{}%", p.brightness);
        let b_pw = measure_text(&b_pct, FontStyle::Ui12).0;
        draw_text(canvas, r.right() - 14 - b_pw, b_y, &b_pct, FontStyle::Ui12, theme.text_primary);
        Self::draw_mini_slider(canvas, Rect::new(r.x + 14, b_y + 18, r.w - 28, 12), p.brightness, 30, 100, theme);

        // Volume slider
        let v_y = r.y + 114;
        draw_text(canvas, r.x + 14, v_y, i18n::tr(lang, "Volumen", "Volume", "Volum"), FontStyle::Ui12, theme.text_secondary);
        let v_pct = if p.muted {
            String::from("Mute")
        } else {
            format!("{}%", p.volume)
        };
        let v_pw = measure_text(&v_pct, FontStyle::Ui12).0;
        draw_text(canvas, r.right() - 14 - v_pw, v_y, &v_pct, FontStyle::Ui12, theme.text_primary);
        Self::draw_mini_slider(
            canvas,
            Rect::new(r.x + 14, v_y + 18, r.w - 28, 12),
            if p.muted { 0 } else { p.volume },
            0,
            100,
            theme,
        );

        // Quick language pills [ES] [EN] [CA]
        let l_y = r.y + 154;
        draw_text(canvas, r.x + 14, l_y + 5, i18n::tr(lang, "Idioma", "Lang", "Idioma"), FontStyle::Ui12, theme.text_secondary);
        for (i, &l) in Language::ALL.iter().enumerate() {
            let lr = Rect::new(r.x + 76 + i as i32 * 60, l_y, 54, 24);
            let active = lang == l;
            fill_rounded_rect(canvas, lr.x, lr.y, lr.w, lr.h, 6, if active { theme.accent } else { theme.surface_elevated });
            if !active {
                stroke_rounded_rect(canvas, lr.x, lr.y, lr.w, lr.h, 6, theme.divider);
            }
            let cw = measure_text(l.code(), FontStyle::Ui12).0;
            draw_text(canvas, lr.x + (lr.w - cw) / 2, lr.y + 5, l.code(), FontStyle::Ui12, if active { Color::WHITE } else { theme.text_primary });
        }

        // Quick keyboard layout pills [ES] [US] [CA] [LATAM] [FR] [DE]
        let k_y = r.y + 186;
        draw_text(canvas, r.x + 14, k_y + 5, i18n::tr(lang, "Teclado", "Kbd", "Teclat"), FontStyle::Ui12, theme.text_secondary);
        for (i, &kl) in prefs::KeyboardLayout::ALL.iter().enumerate() {
            let kr = Rect::new(r.x + 68 + i as i32 * 31, k_y, 28, 22);
            let active = p.kbd_layout == kl;
            fill_rounded_rect(canvas, kr.x, kr.y, kr.w, kr.h, 5, if active { theme.accent } else { theme.surface_elevated });
            if !active {
                stroke_rounded_rect(canvas, kr.x, kr.y, kr.w, kr.h, 5, theme.divider);
            }
            let lbl = match kl {
                prefs::KeyboardLayout::Latam => "LA",
                _ => kl.label(),
            };
            let kw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, kr.x + (kr.w - kw) / 2, kr.y + 4, lbl, FontStyle::Ui12, if active { Color::WHITE } else { theme.text_primary });
        }

        // Open Settings button
        let s_r = Rect::new(r.x + 12, r.y + 220, r.w - 24, 28);
        fill_rounded_rect(canvas, s_r.x, s_r.y, s_r.w, s_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, s_r.x, s_r.y, s_r.w, s_r.h, 7, theme.divider);
        let s_lbl = i18n::tr(lang, "Ajustes del Sistema...", "System Settings...", "Configuració del Sistema...");
        let sw = measure_text(s_lbl, FontStyle::Ui12).0;
        draw_text(canvas, s_r.x + (s_r.w - sw) / 2, s_r.y + 7, s_lbl, FontStyle::Ui12, theme.text_primary);
    }

    fn draw_mini_slider(canvas: &mut Canvas, r: Rect, val: u8, min_val: u8, max_val: u8, theme: &Theme) {
        let ty = r.y + r.h / 2 - 2;
        fill_rounded_rect(canvas, r.x, ty, r.w, 5, 2, theme.divider);
        let span = (max_val - min_val).max(1) as i32;
        let fill_w = (((val.clamp(min_val, max_val) as i32 - min_val as i32) * r.w) / span).clamp(5, r.w);
        fill_rounded_rect(canvas, r.x, ty, fill_w, 5, 2, theme.accent);
        let kx = (r.x + fill_w).clamp(r.x + 5, r.right() - 5);
        fill_circle_aa(canvas, kx, r.y + r.h / 2, 5, Color::WHITE);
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

        canvas.blur_rect_fast(0, 0, w, MENUBAR_H);
        canvas.fill_rect_alpha(0, 0, w, MENUBAR_H, theme.menubar_tint);
        canvas.fill_rect(0, MENUBAR_H - 1, w, 1, theme.menubar_border);

        // Left: [RionAI button slot] + Orbyt logo + bold app title + File + Window
        let off = crate::rion::menubar_offset();
        if self.open_menu == OpenMenu::Orbyt {
            fill_rounded_rect(canvas, 6 + off, 3, 28, 22, 5, theme.accent.with_alpha(65));
        }
        draw_orbyt_logo(canvas, 20 + off, 14, 22, theme.text_primary);

        let app_x = 42 + off;
        draw_text(canvas, app_x, 6, active_app_title, FontStyle::Ui14Bold, theme.text_primary);

        let (file_x, file_w, window_x, window_w) = Self::menu_positions(active_app_title, lang);
        if self.open_menu == OpenMenu::File {
            fill_rounded_rect(canvas, file_x, 3, file_w, 22, 5, theme.accent.with_alpha(65));
        }
        draw_text(canvas, file_x + 8, 6, i18n::tr(lang, "Archivo", "File", "Arxiu"), FontStyle::Ui14, theme.text_primary);

        if self.open_menu == OpenMenu::Window {
            fill_rounded_rect(canvas, window_x, 3, window_w, 22, 5, theme.accent.with_alpha(65));
        }
        draw_text(canvas, window_x + 8, 6, i18n::tr(lang, "Ventana", "Window", "Finestra"), FontStyle::Ui14, theme.text_primary);

        // Right cluster: [Privacy LEDs (CAM / MIC)] <- Clock <- Control Center <- Theme <- Spotlight <- RAM pill
        let (clock_x, cc_x, theme_cx, search_cx, _) = Self::right_positions(w, &p);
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
        draw_text(canvas, clock_x, 6, &clock_s, FontStyle::Ui14, theme.text_primary);

        if self.open_menu == OpenMenu::ControlCenter {
            fill_rounded_rect(canvas, cc_x, 3, CC_PILL_W, 22, 6, theme.accent.with_alpha(75));
        } else {
            fill_rounded_rect(canvas, cc_x, 3, CC_PILL_W, 22, 6, theme.surface_elevated.with_alpha(135));
        }
        let wifi_on = prefs::is_network_allowed() && crate::nethw::online();
        draw_wifi_icon(canvas, cc_x + 15, 14, wifi_on, theme.text_primary);
        draw_bluetooth_icon(canvas, cc_x + 37, 14, false, theme.text_primary);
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
            search_cx - 26 - 13
        } else {
            search_cx - 11
        };
        let pill_x = right_edge - pill_w - 8;
        fill_rounded_rect(canvas, pill_x, 5, pill_w, 18, 9, theme.surface_elevated.with_alpha(170));
        draw_text(canvas, pill_x + 7, 6, &ram_s, FontStyle::Ui12, theme.text_secondary);

        // Active menu / Control Center popover
        if self.open_menu == OpenMenu::ControlCenter {
            let r = self.dropdown_rect(w, active_app_title, lang);
            self.render_control_center(canvas, r, theme, &p);
        } else if self.open_menu != OpenMenu::None {
            let r = self.dropdown_rect(w, active_app_title, lang);
            draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 9, 12, 70);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 9, theme.menu_bg);
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 9, theme.window_border);

            let items = Self::menu_items(self.open_menu, lang);
            let mut iy = r.y + 6;
            for &(label, _, sep_after) in &items {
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
                for i in 0..3 {
                    let tr_r = Rect::new(r.x + 12 + i as i32 * 83, r.y + 12, 74, 52);
                    if tr_r.contains(mx, my) {
                        match i {
                            0 => prefs::toggle_wifi(),
                            1 => {} // no Bluetooth driver yet
                            _ => prefs::toggle_night_shift(),
                        }
                        return (true, MenuAction::None);
                    }
                }
                let b_slider = Rect::new(r.x + 14, r.y + 92, r.w - 28, 14);
                if b_slider.contains(mx, my) {
                    let pct = 30 + ((mx - b_slider.x).clamp(0, b_slider.w) * 70) / b_slider.w.max(1);
                    prefs::set_brightness(pct as u8);
                    return (true, MenuAction::None);
                }
                let v_slider = Rect::new(r.x + 14, r.y + 132, r.w - 28, 14);
                if v_slider.contains(mx, my) {
                    let pct = ((mx - v_slider.x).clamp(0, v_slider.w) * 100) / v_slider.w.max(1);
                    prefs::set_volume(pct as u8);
                    return (true, MenuAction::None);
                }
                let l_y = r.y + 154;
                for (i, &l) in Language::ALL.iter().enumerate() {
                    if Rect::new(r.x + 76 + i as i32 * 60, l_y, 54, 24).contains(mx, my) {
                        prefs::set_language(l);
                        return (true, MenuAction::SetLanguage(l));
                    }
                }
                let k_y = r.y + 186;
                for (i, &kl) in prefs::KeyboardLayout::ALL.iter().enumerate() {
                    if Rect::new(r.x + 68 + i as i32 * 31, k_y, 28, 22).contains(mx, my) {
                        prefs::set_kbd_layout(kl);
                        return (true, MenuAction::None);
                    }
                }
                if Rect::new(r.x + 12, r.y + 220, r.w - 24, 28).contains(mx, my) {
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
                for &(_, action, sep_after) in &items {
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

            let (_, cc_x, theme_cx, search_cx, _) = Self::right_positions(screen_w, &p);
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

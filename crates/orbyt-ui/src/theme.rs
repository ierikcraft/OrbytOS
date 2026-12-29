use orbyt_gfx::Color;

use crate::i18n::Language;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccentColor {
    Blue,
    Purple,
    Emerald,
    Amber,
    Graphite,
}

impl AccentColor {
    pub const ALL: [AccentColor; 5] = [
        AccentColor::Blue,
        AccentColor::Purple,
        AccentColor::Emerald,
        AccentColor::Amber,
        AccentColor::Graphite,
    ];

    pub fn color(self) -> Color {
        match self {
            AccentColor::Blue => Color::rgb(46, 134, 255),
            AccentColor::Purple => Color::rgb(156, 98, 245),
            AccentColor::Emerald => Color::rgb(42, 194, 130),
            AccentColor::Amber => Color::rgb(245, 162, 34),
            AccentColor::Graphite => Color::rgb(122, 130, 145),
        }
    }

    pub fn name(self) -> &'static str {
        self.name_for(Language::Es)
    }

    pub fn name_for(self, lang: Language) -> &'static str {
        match (self, lang) {
            (AccentColor::Blue, Language::Es) => "Azul",
            (AccentColor::Blue, Language::En) => "Blue",
            (AccentColor::Blue, Language::Ca) => "Blau",
            (AccentColor::Purple, Language::Es) => "Púrpura",
            (AccentColor::Purple, Language::En) => "Purple",
            (AccentColor::Purple, Language::Ca) => "Porpra",
            (AccentColor::Emerald, Language::Es) => "Esmeralda",
            (AccentColor::Emerald, Language::En) => "Emerald",
            (AccentColor::Emerald, Language::Ca) => "Maragda",
            (AccentColor::Amber, Language::Es) => "Ámbar",
            (AccentColor::Amber, Language::En) => "Amber",
            (AccentColor::Amber, Language::Ca) => "Àmbar",
            (AccentColor::Graphite, Language::Es) => "Grafito",
            (AccentColor::Graphite, Language::En) => "Graphite",
            (AccentColor::Graphite, Language::Ca) => "Grafit",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub mode: ThemeMode,
    pub accent: Color,
    pub window_bg: Color,
    pub titlebar_top: Color,
    pub titlebar_bot: Color,
    pub sidebar_bg: Color,
    pub sidebar_tint: Color,
    pub surface_elevated: Color,
    pub surface_hover: Color,
    pub card_bg: Color,
    pub card_border: Color,
    pub input_bg: Color,
    pub input_border: Color,
    pub btn_top: Color,
    pub btn_bot: Color,
    pub btn_border: Color,
    pub window_border: Color,
    pub window_highlight: Color,
    pub divider: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub menubar_tint: Color,
    pub menubar_border: Color,
    pub dock_tint: Color,
    pub dock_border: Color,
    pub menu_bg: Color,
    pub spotlight_bg: Color,
    pub glass_top: Color,
    pub glass_bot: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub traffic_close: Color,
    pub traffic_min: Color,
    pub traffic_max: Color,
    pub traffic_inactive: Color,
}

impl Theme {
    /// The theme for the given mode and accent, with the Accessibility options
    /// (Aumentar contraste, Reducir transparencia) applied.
    pub fn from_settings(mode: ThemeMode, accent: AccentColor) -> Self {
        let mut t = Self::base(mode, accent);
        let a = crate::prefs::a11y();
        let dark = mode == ThemeMode::Dark;
        if a.increase_contrast {
            let ink = if dark { Color::rgb(255, 255, 255) } else { Color::rgb(0, 0, 0) };
            t.text_primary = ink;
            t.text_secondary = if dark { Color::rgb(214, 218, 228) } else { Color::rgb(40, 44, 54) };
            t.text_muted = if dark { Color::rgb(176, 182, 196) } else { Color::rgb(70, 76, 90) };
            t.divider = if dark { Color::rgba(255, 255, 255, 90) } else { Color::rgba(0, 0, 0, 110) };
            t.card_border = if dark { Color::rgba(255, 255, 255, 120) } else { Color::rgba(0, 0, 0, 130) };
            t.input_border = t.card_border;
            t.btn_border = t.card_border;
            t.window_border = if dark { Color::rgba(255, 255, 255, 150) } else { Color::rgba(0, 0, 0, 200) };
            t.menubar_border = t.card_border;
            t.dock_border = t.card_border;
        }
        if a.reduce_transparency {
            let solid = |c: Color| Color::rgb(c.r, c.g, c.b);
            t.sidebar_tint = solid(t.sidebar_tint);
            t.menubar_tint = solid(t.menubar_tint);
            t.dock_tint = solid(t.dock_tint);
            t.menu_bg = solid(t.menu_bg);
            t.spotlight_bg = solid(t.spotlight_bg);
            t.input_bg = solid(t.input_bg);
        }
        t
    }

    fn base(mode: ThemeMode, accent: AccentColor) -> Self {
        let acc = accent.color();
        match mode {
            ThemeMode::Dark => Self {
                mode,
                accent: acc,
                window_bg: Color::rgb(26, 28, 35),
                titlebar_top: Color::rgb(30, 32, 40),
                titlebar_bot: Color::rgb(26, 28, 35),
                sidebar_bg: Color::rgb(20, 22, 28),
                sidebar_tint: Color::rgba(24, 26, 34, 205),
                surface_elevated: Color::rgb(38, 41, 50),
                surface_hover: Color::rgb(50, 54, 66),
                card_bg: Color::rgba(255, 255, 255, 14),
                card_border: Color::rgba(255, 255, 255, 22),
                input_bg: Color::rgba(12, 14, 18, 185),
                input_border: Color::rgba(255, 255, 255, 28),
                btn_top: Color::rgb(58, 62, 74),
                btn_bot: Color::rgb(46, 50, 60),
                btn_border: Color::rgba(255, 255, 255, 32),
                window_border: Color::rgba(255, 255, 255, 34),
                window_highlight: Color::rgba(255, 255, 255, 22),
                divider: Color::rgba(255, 255, 255, 20),
                text_primary: Color::rgb(242, 244, 248),
                text_secondary: Color::rgb(164, 170, 184),
                text_muted: Color::rgb(112, 118, 132),
                menubar_tint: Color::rgba(16, 18, 25, 168),
                menubar_border: Color::rgba(255, 255, 255, 26),
                dock_tint: Color::rgba(22, 24, 34, 166),
                dock_border: Color::rgba(255, 255, 255, 48),
                menu_bg: Color::rgba(30, 33, 42, 228),
                spotlight_bg: Color::rgba(24, 26, 35, 224),
                glass_top: Color::rgba(255, 255, 255, 26),
                glass_bot: Color::rgba(255, 255, 255, 4),
                success: Color::rgb(48, 209, 88),
                warning: Color::rgb(255, 159, 10),
                danger: Color::rgb(255, 69, 58),
                traffic_close: Color::rgb(255, 95, 87),
                traffic_min: Color::rgb(254, 188, 46),
                traffic_max: Color::rgb(40, 200, 64),
                traffic_inactive: Color::rgb(82, 86, 96),
            },
            ThemeMode::Light => Self {
                mode,
                accent: acc,
                window_bg: Color::rgb(250, 250, 252),
                titlebar_top: Color::rgb(250, 250, 252),
                titlebar_bot: Color::rgb(246, 247, 250),
                sidebar_bg: Color::rgb(238, 240, 246),
                sidebar_tint: Color::rgba(242, 244, 249, 208),
                surface_elevated: Color::rgb(232, 235, 242),
                surface_hover: Color::rgb(220, 224, 234),
                card_bg: Color::rgba(255, 255, 255, 230),
                card_border: Color::rgba(0, 0, 0, 18),
                input_bg: Color::rgb(255, 255, 255),
                input_border: Color::rgba(0, 0, 0, 28),
                btn_top: Color::rgb(255, 255, 255),
                btn_bot: Color::rgb(238, 240, 246),
                btn_border: Color::rgba(0, 0, 0, 28),
                window_border: Color::rgba(0, 0, 0, 26),
                window_highlight: Color::rgba(255, 255, 255, 210),
                divider: Color::rgba(0, 0, 0, 18),
                text_primary: Color::rgb(22, 24, 30),
                text_secondary: Color::rgb(96, 102, 114),
                text_muted: Color::rgb(142, 148, 160),
                menubar_tint: Color::rgba(246, 248, 252, 175),
                menubar_border: Color::rgba(0, 0, 0, 20),
                dock_tint: Color::rgba(244, 247, 252, 172),
                dock_border: Color::rgba(255, 255, 255, 210),
                menu_bg: Color::rgba(248, 250, 254, 232),
                spotlight_bg: Color::rgba(248, 249, 253, 230),
                glass_top: Color::rgba(255, 255, 255, 190),
                glass_bot: Color::rgba(255, 255, 255, 40),
                success: Color::rgb(40, 180, 78),
                warning: Color::rgb(230, 138, 0),
                danger: Color::rgb(235, 59, 50),
                traffic_close: Color::rgb(255, 95, 87),
                traffic_min: Color::rgb(254, 188, 46),
                traffic_max: Color::rgb(40, 200, 64),
                traffic_inactive: Color::rgb(202, 205, 212),
            },
        }
    }
}

/// Start time for UI animations: with Accesibilidad → "Reducir movimiento" every animation
/// starts already finished.
pub fn anim_start_ms() -> u64 {
    if crate::prefs::a11y().reduce_motion {
        0
    } else {
        orbyt_kernel::timer::uptime_ms()
    }
}

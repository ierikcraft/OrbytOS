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
    pub surface_elevated: Color,
    pub surface_hover: Color,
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
    pub traffic_close: Color,
    pub traffic_min: Color,
    pub traffic_max: Color,
    pub traffic_inactive: Color,
}

impl Theme {
    pub fn from_settings(mode: ThemeMode, accent: AccentColor) -> Self {
        let acc = accent.color();
        match mode {
            ThemeMode::Dark => Self {
                mode,
                accent: acc,
                window_bg: Color::rgb(28, 30, 36),
                titlebar_top: Color::rgb(44, 47, 56),
                titlebar_bot: Color::rgb(35, 37, 45),
                sidebar_bg: Color::rgb(22, 24, 29),
                surface_elevated: Color::rgb(40, 43, 52),
                surface_hover: Color::rgb(52, 56, 68),
                window_border: Color::rgba(255, 255, 255, 34),
                window_highlight: Color::rgba(255, 255, 255, 16),
                divider: Color::rgba(255, 255, 255, 20),
                text_primary: Color::rgb(242, 244, 248),
                text_secondary: Color::rgb(164, 170, 184),
                text_muted: Color::rgb(112, 118, 132),
                menubar_tint: Color::rgba(18, 20, 26, 178),
                menubar_border: Color::rgba(255, 255, 255, 26),
                dock_tint: Color::rgba(24, 26, 34, 184),
                dock_border: Color::rgba(255, 255, 255, 42),
                menu_bg: Color::rgb(34, 37, 45),
                spotlight_bg: Color::rgba(26, 28, 36, 232),
                traffic_close: Color::rgb(255, 95, 87),
                traffic_min: Color::rgb(254, 188, 46),
                traffic_max: Color::rgb(40, 200, 64),
                traffic_inactive: Color::rgb(82, 86, 96),
            },
            ThemeMode::Light => Self {
                mode,
                accent: acc,
                window_bg: Color::rgb(252, 252, 254),
                titlebar_top: Color::rgb(246, 247, 250),
                titlebar_bot: Color::rgb(235, 237, 242),
                sidebar_bg: Color::rgb(240, 242, 247),
                surface_elevated: Color::rgb(232, 235, 242),
                surface_hover: Color::rgb(220, 224, 234),
                window_border: Color::rgba(0, 0, 0, 28),
                window_highlight: Color::rgba(255, 255, 255, 160),
                divider: Color::rgba(0, 0, 0, 18),
                text_primary: Color::rgb(22, 24, 30),
                text_secondary: Color::rgb(96, 102, 114),
                text_muted: Color::rgb(142, 148, 160),
                menubar_tint: Color::rgba(248, 250, 253, 185),
                menubar_border: Color::rgba(0, 0, 0, 20),
                dock_tint: Color::rgba(246, 248, 252, 185),
                dock_border: Color::rgba(255, 255, 255, 180),
                menu_bg: Color::rgb(250, 251, 254),
                spotlight_bg: Color::rgba(248, 249, 252, 238),
                traffic_close: Color::rgb(255, 95, 87),
                traffic_min: Color::rgb(254, 188, 46),
                traffic_max: Color::rgb(40, 200, 64),
                traffic_inactive: Color::rgb(202, 205, 212),
            },
        }
    }
}

pub mod audiox;
pub mod backup;
pub mod browser;
pub mod browser_engine;
pub mod calculator;
pub mod calendar;
pub mod camera;
pub mod clock;
pub mod converter;
pub mod craft;
pub mod css;
pub mod diskutil;
pub mod dolphin;
pub mod dolphin_store;
pub mod explorer;
pub mod linuxwin;
pub mod lookin;
pub mod messages;
pub mod monitor;
pub mod notes;
pub mod orbytdrop;
pub mod oreo;
pub mod paint;
pub mod pdfer;
pub mod phone_mirror;
pub mod photos;
pub mod postits;
pub mod rionai;
pub mod settings;
pub mod shell;
pub mod tasks;
pub mod terminal;
pub mod translatekit;
pub mod vault;
pub mod weather;
pub mod zipper;

use alloc::string::String;
use orbyt_gfx::icons::AppIconKind;
use orbyt_gfx::wallpaper::WallpaperKind;
use orbyt_gfx::{Canvas, Rect};
use orbyt_kernel::ps2::KeyEvent;

use crate::i18n::{self, Language};
use crate::orp;
use crate::prefs;
use crate::theme::{AccentColor, Theme, ThemeMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppId {
    Explorer,
    Browser,
    Dolphin,
    Craft,
    Terminal,
    Notes,
    Calendar,
    Clock,
    Tasks,
    Converter,
    Calculator,
    ActivityMonitor,
    Settings,
    PostIts,
    Photos,
    Audiox,
    LookIn,
    Oreo,
    PhoneMirror,
    Paint,
    Vault,
    DiskUtil,
    TranslateKit,
    DolphinStore,
    Messages,
    OrbytDrop,
    Backup,
    Weather,
    PdFer,
    Zipper,
    /// Chromium for Linux, run by Soli: opening it starts the browser (TranslateKit installs it
    /// first if needed); it has no OrbytOS window of its own.
    Chromium,
    RionAi,
    Orp(u32),
}

impl AppId {
    pub const ALL: [AppId; 32] = [
        AppId::Explorer,
        AppId::Browser,
        AppId::Dolphin,
        AppId::Craft,
        AppId::Terminal,
        AppId::Notes,
        AppId::PostIts,
        AppId::Photos,
        AppId::Audiox,
        AppId::LookIn,
        AppId::Calendar,
        AppId::Clock,
        AppId::Tasks,
        AppId::Converter,
        AppId::Calculator,
        AppId::ActivityMonitor,
        AppId::Settings,
        // Al final: los índices de ALL se guardan en el layout del escritorio.
        AppId::Oreo,
        AppId::PhoneMirror,
        AppId::Paint,
        AppId::Vault,
        AppId::DiskUtil,
        AppId::TranslateKit,
        AppId::DolphinStore,
        AppId::Messages,
        AppId::OrbytDrop,
        AppId::Backup,
        AppId::Weather,
        AppId::PdFer,
        AppId::Chromium,
        AppId::Zipper,
        AppId::RionAi,
    ];

    pub fn is_available(self) -> bool {
        match self {
            AppId::Dolphin => dolphin::is_installed(),
            AppId::Craft => craft::is_installed(),
            AppId::Oreo => oreo::is_installed(),
            AppId::Orp(slot) => orp::find_by_slot(slot).is_some(),
            other => !crate::uninstall::is_builtin_hidden(other),
        }
    }

    pub fn title(self) -> &'static str {
        self.title_for(prefs::language())
    }

    pub fn title_string(self, lang: Language) -> String {
        if let AppId::Orp(slot) = self {
            if let Some(a) = orp::find_by_slot(slot) {
                return a.name;
            }
        }
        String::from(self.title_for(lang))
    }

    pub fn title_for(self, lang: Language) -> &'static str {
        match self {
            AppId::Explorer => "Explorer",
            AppId::Browser => "Orbit",
            AppId::Dolphin => "Dolphin",
            AppId::Craft => "Craft",
            AppId::Terminal => "Terminal",
            AppId::Notes => i18n::tr(lang, "Notas", "Notes", "Notes"),
            AppId::Calendar => i18n::tr(lang, "Calendario", "Calendar", "Calendari"),
            AppId::Clock => i18n::tr(lang, "Reloj", "Clock", "Rellotge"),
            AppId::Tasks => i18n::tr(lang, "Tareas", "Tasks", "Tasques"),
            AppId::Converter => i18n::tr(lang, "Conversor", "Converter", "Conversor"),
            AppId::Calculator => i18n::tr(lang, "Calculadora", "Calculator", "Calculadora"),
            AppId::ActivityMonitor => i18n::tr(lang, "Monitor de Actividad", "Activity Monitor", "Monitor d'Activitat"),
            AppId::Settings => i18n::tr(lang, "Ajustes del Sistema", "System Settings", "Configuració del Sistema"),
            AppId::PostIts => "Post-its",
            AppId::Photos => i18n::tr(lang, "Fotos", "Photos", "Fotos"),
            AppId::Audiox => "Audiox",
            AppId::LookIn => "LookIn",
            AppId::Oreo => "Oreo",
            AppId::PhoneMirror => "Phone Mirroring",
            AppId::Paint => i18n::tr(lang, "Dibujo", "Paint Studio", "Dibuix"),
            AppId::Vault => i18n::tr(lang, "Llavero", "PassVault", "Clauer"),
            AppId::DiskUtil => i18n::tr(lang, "Utilidad de Discos", "Disk Utility", "Utilitat de Discs"),
            AppId::TranslateKit => "TranslateKit",
            AppId::DolphinStore => "Dolphin Store",
            AppId::Messages => "Messages",
            AppId::OrbytDrop => "OrbytDrop",
            AppId::Backup => i18n::tr(lang, "Copias de Seguridad", "Backup", "Còpies de Seguretat"),
            AppId::Weather => i18n::tr(lang, "Tiempo", "Weather", "Temps"),
            AppId::PdFer => "PDFer",
            AppId::Zipper => i18n::tr(lang, "Compresor", "Archiver", "Compressor"),
            AppId::RionAi => "RionAI",
            AppId::Chromium => "Chromium",
            AppId::Orp(_) => "Orbyt App",
        }
    }

    pub fn category(self) -> &'static str {
        self.category_for(prefs::language())
    }

    pub fn category_string(self, lang: Language) -> String {
        if let AppId::Orp(slot) = self {
            if let Some(a) = orp::find_by_slot(slot) {
                return a.category;
            }
        }
        String::from(self.category_for(lang))
    }

    pub fn category_for(self, lang: Language) -> &'static str {
        match self {
            AppId::Explorer | AppId::ActivityMonitor | AppId::Settings | AppId::Oreo | AppId::PhoneMirror | AppId::DiskUtil | AppId::Backup => {
                i18n::tr(lang, "Sistema", "System", "Sistema")
            }
            AppId::Browser | AppId::Dolphin | AppId::DolphinStore | AppId::LookIn | AppId::Chromium => "Internet",
            AppId::Messages | AppId::OrbytDrop => "Social",
            AppId::Terminal | AppId::Craft | AppId::TranslateKit => i18n::tr(lang, "Desarrollo", "Developer", "Desenvolupament"),
            AppId::Notes | AppId::PostIts | AppId::Calendar | AppId::Clock | AppId::Tasks | AppId::RionAi => {
                i18n::tr(lang, "Productividad", "Productivity", "Productivitat")
            }
            AppId::Audiox | AppId::Paint => "Multimedia",
            AppId::Photos | AppId::Converter | AppId::Calculator | AppId::Vault | AppId::Weather | AppId::PdFer | AppId::Zipper => {
                i18n::tr(lang, "Utilidades", "Utilities", "Utilitats")
            }
            AppId::Orp(_) => "Paquete .orp",
        }
    }

    pub fn process_name(self) -> &'static str {
        match self {
            AppId::Explorer => "orbyt_explorer",
            AppId::Browser => "orbit_browser",
            AppId::Dolphin => "dolphin_dl",
            AppId::Craft => "craft_ide",
            AppId::Terminal => "orbyt_terminal",
            AppId::Notes => "orbyt_notes",
            AppId::Calendar => "orbyt_calendar",
            AppId::Clock => "orbyt_clock",
            AppId::Tasks => "orbyt_tasks",
            AppId::Converter => "orbyt_converter",
            AppId::Calculator => "calculator",
            AppId::ActivityMonitor => "activity_mon",
            AppId::Settings => "sys_settings",
            AppId::PostIts => "orbyt_postits",
            AppId::Photos => "orbyt_photos",
            AppId::Audiox => "orbyt_audiox",
            AppId::LookIn => "lookin_call",
            AppId::Oreo => "oreo_vmm",
            AppId::PhoneMirror => "phone_mirror",
            AppId::Paint => "orbyt_paint",
            AppId::Vault => "orbyt_vault",
            AppId::DiskUtil => "orbyt_diskutil",
            AppId::TranslateKit => "translatekit",
            AppId::DolphinStore => "dolphin_store",
            AppId::Messages => "messages",
            AppId::OrbytDrop => "orbytdrop",
            AppId::Backup => "orbyt_backup",
            AppId::Weather => "orbyt_weather",
            AppId::PdFer => "orbyt_pdfer",
            AppId::Zipper => "orbyt_zipper",
            AppId::RionAi => "rionai",
            AppId::Chromium => "chromium",
            AppId::Orp(_) => "orp_runtime",
        }
    }

    pub fn icon(self) -> AppIconKind {
        match self {
            AppId::Explorer => AppIconKind::Explorer,
            AppId::Browser => AppIconKind::Browser,
            AppId::Dolphin => AppIconKind::Dolphin,
            AppId::Craft => AppIconKind::Craft,
            AppId::Terminal => AppIconKind::Terminal,
            AppId::Notes => AppIconKind::Notes,
            AppId::Calendar => AppIconKind::Calendar,
            AppId::Clock => AppIconKind::Clock,
            AppId::Tasks => AppIconKind::Tasks,
            AppId::Converter => AppIconKind::Converter,
            AppId::Calculator => AppIconKind::Calculator,
            AppId::ActivityMonitor => AppIconKind::ActivityMonitor,
            AppId::Settings => AppIconKind::Settings,
            AppId::PostIts => AppIconKind::PostIts,
            AppId::Photos => AppIconKind::Photos,
            AppId::Audiox => AppIconKind::Audiox,
            AppId::LookIn => AppIconKind::LookIn,
            AppId::Oreo => AppIconKind::Oreo,
            AppId::PhoneMirror => AppIconKind::PhoneMirror,
            AppId::Paint => AppIconKind::Paint,
            AppId::Vault => AppIconKind::Vault,
            AppId::DiskUtil => AppIconKind::DiskUtil,
            AppId::TranslateKit => AppIconKind::TranslateKit,
            AppId::DolphinStore => AppIconKind::DolphinStore,
            AppId::Messages => AppIconKind::Messages,
            AppId::OrbytDrop => AppIconKind::OrbytDrop,
            AppId::Backup => AppIconKind::Backup,
            AppId::Weather => AppIconKind::Weather,
            AppId::PdFer => AppIconKind::PdFer,
            AppId::Zipper => AppIconKind::Zipper,
            AppId::RionAi => AppIconKind::RionAi,
            AppId::Chromium => AppIconKind::Chromium,
            AppId::Orp(_) => AppIconKind::Craft,
        }
    }

    pub fn default_size(self) -> (i32, i32) {
        match self {
            AppId::Explorer => (780, 480),
            AppId::Browser => (860, 540),
            AppId::Dolphin => (620, 440),
            AppId::Craft => (980, 580),
            AppId::Terminal => (644, 434),
            AppId::Notes => (478, 434),
            AppId::Calendar => (660, 440),
            AppId::Clock => (560, 412),
            AppId::Tasks => (600, 420),
            AppId::Converter => (560, 404),
            AppId::Calculator => (272, 392),
            AppId::ActivityMonitor => (680, 440),
            AppId::Settings => (800, 580),
            AppId::PostIts => (540, 410),
            AppId::Photos => (860, 560),
            AppId::Audiox => (740, 480),
            AppId::LookIn => (740, 490),
            AppId::Oreo => (1000, 640),
            AppId::PhoneMirror => (420, 668),
            AppId::Paint => (880, 580),
            AppId::Vault => (760, 500),
            AppId::DiskUtil => (740, 490),
            AppId::TranslateKit => (900, 580),
            AppId::DolphinStore => (860, 560),
            AppId::Messages => (820, 540),
            AppId::OrbytDrop => (820, 540),
            AppId::Backup => (780, 520),
            AppId::Weather => (860, 580),
            AppId::PdFer => (900, 640),
            AppId::Zipper => (680, 520),
            AppId::RionAi => (1000, 660),
            AppId::Chromium => (900, 580),
            AppId::Orp(slot) => {
                // La Cámara necesita una ventana grande para el visor en alta calidad.
                if crate::orp::find_by_slot(slot).map(|a| a.id == "camera").unwrap_or(false) {
                    (820, 600)
                } else {
                    (520, 420)
                }
            }
        }
    }

    pub fn min_size(self) -> (i32, i32) {
        match self {
            AppId::Calculator => (256, 360),
            AppId::Browser => (540, 360),
            AppId::Craft => (780, 480),
            AppId::Dolphin => (500, 360),
            AppId::Photos => (560, 380),
            AppId::Settings => (640, 420),
            AppId::Audiox => (580, 380),
            AppId::Oreo => (720, 460),
            AppId::PhoneMirror => (340, 520),
            AppId::Paint => (760, 490),
            AppId::Vault => (620, 400),
            AppId::DiskUtil => (580, 400),
            AppId::TranslateKit => (700, 440),
            AppId::DolphinStore => (660, 440),
            AppId::Messages => (620, 420),
            AppId::OrbytDrop => (640, 440),
            AppId::Backup => (620, 440),
            AppId::Weather => (700, 500),
            AppId::PdFer => (600, 420),
            AppId::Zipper => (560, 380),
            AppId::RionAi => (660, 520),
            AppId::Chromium => (700, 440),
            _ => (420, 280),
        }
    }

    pub fn mem_kb(self) -> u32 {
        match self {
            AppId::Explorer => 3200,
            AppId::Browser => 4800,
            AppId::Dolphin => 2200,
            AppId::Craft => 4600,
            AppId::Terminal => 2800,
            AppId::Notes => 2400,
            AppId::Calendar => 1800,
            AppId::Clock => 1600,
            AppId::Tasks => 1900,
            AppId::Converter => 1400,
            AppId::Calculator => 1200,
            AppId::ActivityMonitor => 2600,
            AppId::Settings => 2900,
            AppId::PostIts => 1600,
            AppId::Photos => 3200,
            AppId::Audiox => 3400,
            AppId::LookIn => 2800,
            AppId::Oreo => 3600,
            AppId::PhoneMirror => 3100,
            AppId::Paint => 3200,
            AppId::Vault => 1800,
            AppId::DiskUtil => 2000,
            AppId::TranslateKit => 3000,
            AppId::DolphinStore => 2800,
            AppId::Messages => 2600,
            AppId::OrbytDrop => 2200,
            AppId::Backup => 1800,
            AppId::Weather => 1600,
            AppId::PdFer => 6400,
            AppId::Zipper => 1200,
            AppId::RionAi => 2400,
            AppId::Chromium => 3000,
            AppId::Orp(_) => 1500,
        }
    }
}

#[derive(Clone, Debug)]
pub enum AppAction {
    None,
    OpenApp(AppId),
    ToggleLaunchpad,
    ToggleMissionControl,
    ToggleClipboardHistory,
    TakeScreenshot,
    InstallDolphin,
    OpenExplorerDir(String),
    OpenUrl(String),
    OpenNoteFile(String),
    OpenImageFile(String),
    OpenAudioFile(String),
    OpenPdfFile(String),
    OpenZipFile(String),
    /// A Windows program (WSoli).
    OpenExeFile(String),
    OpenOrpFile(String),
    OpenOrpId(String),
    OpenKsFile(String),
    PreviewOrpFile(String),
    SetTheme(ThemeMode),
    SetAccent(AccentColor),
    SetWallpaper(WallpaperKind),
    /// Use a photo (PNG/JPEG/GIF/BMP) as the desktop background.
    SetWallpaperImage(String),
    SetLanguage(Language),
    /// Abre Ajustes en un panel concreto (p. ej. OrbytAccount desde AccountKit).
    OpenSettingsTab(settings::SettingsTab),
    KillProcess(u32),
    LockScreen,
    Reboot,
    Shutdown,
    FactoryReset,
}

#[derive(Clone, Copy)]
pub struct AppContext {
    pub theme_mode: ThemeMode,
    pub accent: AccentColor,
    pub wallpaper: WallpaperKind,
    pub lang: Language,
    pub fb_width: usize,
    pub fb_height: usize,
    pub cursor_blink_on: bool,
}

pub enum AppState {
    Explorer(explorer::ExplorerApp),
    Browser(browser::BrowserApp),
    Dolphin(dolphin::DolphinApp),
    Craft(craft::CraftApp),
    Terminal(terminal::TerminalApp),
    Notes(notes::NotesApp),
    Calendar(calendar::CalendarApp),
    Clock(clock::ClockApp),
    Tasks(tasks::TasksApp),
    Converter(converter::ConverterApp),
    Calculator(calculator::CalculatorApp),
    Monitor(monitor::MonitorApp),
    Settings(settings::SettingsApp),
    PostIts(postits::PostItsApp),
    Photos(photos::PhotosApp),
    Audiox(audiox::AudioxApp),
    LookIn(lookin::LookInApp),
    Oreo(oreo::OreoApp),
    PhoneMirror(phone_mirror::PhoneMirrorApp),
    Paint(paint::PaintApp),
    Vault(vault::VaultApp),
    DiskUtil(diskutil::DiskUtilApp),
    TranslateKit(translatekit::TranslateKitApp),
    DolphinStore(dolphin_store::DolphinStoreApp),
    Messages(messages::MessagesApp),
    OrbytDrop(orbytdrop::OrbytDropApp),
    Backup(backup::BackupApp),
    Weather(weather::WeatherApp),
    PdFer(pdfer::PdferApp),
    Zipper(zipper::ZipperApp),
    RionAi(rionai::RionAiApp),
    OrpRunner(orp::OrpRunnerApp),
    /// App Cámara nativa (paquete oficial `camera`).
    Camera(camera::CameraApp),
    /// A window of a Linux program (Soli's display server).
    LinuxWin(linuxwin::LinuxWinApp),
}

impl AppState {
    pub fn new(id: AppId, ctx: &AppContext) -> Self {
        match id {
            AppId::Explorer => AppState::Explorer(explorer::ExplorerApp::new()),
            AppId::Browser => AppState::Browser(browser::BrowserApp::new(None, ctx)),
            AppId::Dolphin => AppState::Dolphin(dolphin::DolphinApp::new()),
            AppId::Craft => AppState::Craft(craft::CraftApp::new()),
            AppId::Terminal => AppState::Terminal(terminal::TerminalApp::new(ctx)),
            AppId::Notes => AppState::Notes(notes::NotesApp::new(None)),
            AppId::Calendar => AppState::Calendar(calendar::CalendarApp::new()),
            AppId::Clock => AppState::Clock(clock::ClockApp::new()),
            AppId::Tasks => AppState::Tasks(tasks::TasksApp::new()),
            AppId::Converter => AppState::Converter(converter::ConverterApp::new()),
            AppId::Calculator => AppState::Calculator(calculator::CalculatorApp::new()),
            AppId::ActivityMonitor => AppState::Monitor(monitor::MonitorApp::new()),
            AppId::Settings => AppState::Settings(settings::SettingsApp::new()),
            AppId::PostIts => AppState::PostIts(postits::PostItsApp::new()),
            AppId::Photos => AppState::Photos(photos::PhotosApp::new()),
            AppId::Audiox => AppState::Audiox(audiox::AudioxApp::new()),
            AppId::LookIn => AppState::LookIn(lookin::LookInApp::new()),
            AppId::Oreo => AppState::Oreo(oreo::OreoApp::new()),
            AppId::PhoneMirror => AppState::PhoneMirror(phone_mirror::PhoneMirrorApp::new()),
            AppId::Paint => AppState::Paint(paint::PaintApp::new()),
            AppId::Vault => AppState::Vault(vault::VaultApp::new()),
            AppId::DiskUtil => AppState::DiskUtil(diskutil::DiskUtilApp::new()),
            AppId::TranslateKit => AppState::TranslateKit(translatekit::TranslateKitApp::new()),
            AppId::DolphinStore => AppState::DolphinStore(dolphin_store::DolphinStoreApp::new()),
            AppId::Messages => AppState::Messages(messages::MessagesApp::new()),
            AppId::OrbytDrop => AppState::OrbytDrop(orbytdrop::OrbytDropApp::new()),
            AppId::Backup => AppState::Backup(backup::BackupApp::new()),
            AppId::Weather => AppState::Weather(weather::WeatherApp::new()),
            AppId::PdFer => AppState::PdFer(pdfer::PdferApp::new()),
            AppId::Zipper => AppState::Zipper(zipper::ZipperApp::new()),
            AppId::RionAi => AppState::RionAi(rionai::RionAiApp::new()),
            // Never opened as a window (the window manager starts Chromium instead); just in case.
            AppId::Chromium => AppState::TranslateKit(translatekit::TranslateKitApp::new()),
            AppId::Orp(slot) => {
                if orp::find_by_slot(slot).map(|a| a.id == "camera").unwrap_or(false) {
                    AppState::Camera(camera::CameraApp::new())
                } else {
                    AppState::OrpRunner(orp::OrpRunnerApp::from_installed(slot))
                }
            }
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        match self {
            AppState::Explorer(a) => a.render(canvas, rect, theme),
            AppState::Browser(a) => a.render(canvas, rect, theme, ctx),
            AppState::Dolphin(a) => a.render(canvas, rect, theme, ctx),
            AppState::Craft(a) => a.render(canvas, rect, theme, ctx.cursor_blink_on),
            AppState::Terminal(a) => a.render(canvas, rect, theme, ctx),
            AppState::Notes(a) => a.render(canvas, rect, theme, ctx),
            AppState::Calendar(a) => a.render(canvas, rect, theme, ctx),
            AppState::Clock(a) => a.render(canvas, rect, theme),
            AppState::Tasks(a) => a.render(canvas, rect, theme, ctx),
            AppState::Converter(a) => a.render(canvas, rect, theme),
            AppState::Calculator(a) => a.render(canvas, rect, theme),
            AppState::Monitor(a) => a.render(canvas, rect, theme, ctx),
            AppState::Settings(a) => a.render(canvas, rect, theme, ctx),
            AppState::PostIts(a) => a.render(canvas, rect, theme, ctx),
            AppState::Photos(a) => a.render(canvas, rect, theme, ctx),
            AppState::Audiox(a) => a.render(canvas, rect, theme),
            AppState::LookIn(a) => a.render(canvas, rect, theme, ctx),
            AppState::Oreo(a) => a.render(canvas, rect, theme, ctx),
            AppState::PhoneMirror(a) => a.render(canvas, rect, theme, ctx),
            AppState::Paint(a) => a.render(canvas, rect, theme),
            AppState::Vault(a) => a.render(canvas, rect, theme, ctx),
            AppState::DiskUtil(a) => a.render(canvas, rect, theme),
            AppState::TranslateKit(a) => a.render(canvas, rect, theme, ctx),
            AppState::DolphinStore(a) => a.render(canvas, rect, theme, ctx),
            AppState::Messages(a) => a.render(canvas, rect, theme, ctx),
            AppState::OrbytDrop(a) => a.render(canvas, rect, theme, ctx),
            AppState::Backup(a) => a.render(canvas, rect, theme, ctx),
            AppState::Weather(a) => a.render(canvas, rect, theme, ctx),
            AppState::PdFer(a) => a.render(canvas, rect, theme),
            AppState::Zipper(a) => a.render(canvas, rect, theme),
            AppState::RionAi(a) => a.render(canvas, rect, theme, ctx),
            AppState::OrpRunner(a) => a.render(canvas, rect, theme, ctx.cursor_blink_on),
            AppState::Camera(a) => a.render(canvas, rect, theme),
            AppState::LinuxWin(a) => a.render(canvas, rect, theme),
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32, ctx: &AppContext) -> AppAction {
        match self {
            AppState::Explorer(a) => a.on_mouse_down(rect, mx, my),
            AppState::Browser(a) => a.on_mouse_down(rect, mx, my, ctx),
            AppState::Dolphin(a) => a.on_mouse_down(rect, mx, my),
            AppState::Craft(a) => a.on_mouse_down(rect, mx, my),
            AppState::Terminal(a) => a.on_mouse_down(rect, mx, my),
            AppState::Notes(a) => a.on_mouse_down(rect, mx, my),
            AppState::Calendar(a) => a.on_mouse_down(rect, mx, my),
            AppState::Clock(a) => a.on_mouse_down(rect, mx, my),
            AppState::Tasks(a) => a.on_mouse_down(rect, mx, my),
            AppState::Converter(a) => a.on_mouse_down(rect, mx, my),
            AppState::Calculator(a) => a.on_mouse_down(rect, mx, my),
            AppState::Monitor(a) => a.on_mouse_down(rect, mx, my),
            AppState::Settings(a) => a.on_mouse_down(rect, mx, my, ctx),
            AppState::PostIts(a) => a.on_mouse_down(rect, mx, my),
            AppState::Photos(a) => a.on_mouse_down(rect, mx, my),
            AppState::Audiox(a) => a.on_mouse_down(rect, mx, my),
            AppState::LookIn(a) => a.on_mouse_down(rect, mx, my),
            AppState::Oreo(a) => a.on_mouse_down(rect, mx, my),
            AppState::PhoneMirror(a) => a.on_mouse_down(rect, mx, my),
            AppState::Paint(a) => a.on_mouse_down(rect, mx, my),
            AppState::Vault(a) => a.on_mouse_down(rect, mx, my),
            AppState::DiskUtil(a) => a.on_mouse_down(rect, mx, my),
            AppState::TranslateKit(a) => a.on_mouse_down(rect, mx, my),
            AppState::DolphinStore(a) => a.on_mouse_down(rect, mx, my),
            AppState::Messages(a) => a.on_mouse_down(rect, mx, my),
            AppState::OrbytDrop(a) => a.on_mouse_down(rect, mx, my),
            AppState::Backup(a) => a.on_mouse_down(rect, mx, my, ctx),
            AppState::Weather(a) => a.on_mouse_down(rect, mx, my),
            AppState::PdFer(a) => a.on_mouse_down(rect, mx, my),
            AppState::Zipper(a) => a.on_mouse_down(rect, mx, my),
            AppState::RionAi(a) => a.on_mouse_down(rect, mx, my),
            AppState::OrpRunner(a) => a.on_mouse_down(mx, my),
            AppState::Camera(a) => a.on_mouse_down(rect, mx, my),
            AppState::LinuxWin(a) => a.on_mouse_down(rect, mx, my),
        }
    }

    /// Mouse moved with the button held after a press inside the content area.
    pub fn on_mouse_drag(&mut self, rect: Rect, mx: i32, my: i32) -> bool {
        match self {
            AppState::Terminal(a) => a.on_mouse_drag(mx, my),
            AppState::Explorer(a) => a.on_mouse_drag(mx, my),
            AppState::Notes(a) => a.on_mouse_drag(rect, mx, my),
            AppState::Oreo(a) => a.on_mouse_drag(rect, mx, my),
            AppState::PhoneMirror(a) => a.on_mouse_drag(rect, mx, my),
            AppState::Paint(a) => a.on_mouse_drag(rect, mx, my),
            AppState::Photos(a) => a.on_mouse_drag(rect, mx, my),
            AppState::PdFer(a) => a.on_mouse_drag(rect, mx, my),
            AppState::LinuxWin(a) => a.on_mouse_drag(rect, mx, my),
            _ => false,
        }
    }

    pub fn on_mouse_up(&mut self) {
        match self {
            AppState::Explorer(a) => a.on_mouse_up(),
            AppState::Terminal(a) => a.on_mouse_up(),
            AppState::Notes(a) => a.on_mouse_up(),
            AppState::Oreo(a) => a.on_mouse_up(),
            AppState::PhoneMirror(a) => a.on_mouse_up(),
            AppState::Paint(a) => a.on_mouse_up(),
            AppState::Browser(a) => a.on_mouse_up(),
            AppState::Photos(a) => a.on_mouse_up(),
            AppState::PdFer(a) => a.on_mouse_up(),
            AppState::LinuxWin(a) => a.on_mouse_up(),
            _ => {}
        }
    }

    pub fn drop_on_trash(&mut self) -> bool {
        match self {
            AppState::Explorer(a) => a.drop_drag_on_trash(),
            _ => false,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        match self {
            AppState::Explorer(a) => a.on_key(key),
            AppState::Browser(a) => a.on_key(key, ctx),
            AppState::Dolphin(a) => a.on_key(key),
            AppState::Craft(a) => a.on_key(key),
            AppState::Terminal(a) => a.on_key(key, ctx),
            AppState::Notes(a) => a.on_key(key),
            AppState::Calendar(a) => a.on_key(key),
            AppState::Clock(a) => a.on_key(key),
            AppState::Tasks(a) => a.on_key(key),
            AppState::Converter(a) => a.on_key(key),
            AppState::Calculator(a) => a.on_key(key),
            AppState::Monitor(a) => a.on_key(key),
            AppState::Settings(a) => a.on_key(key),
            AppState::PostIts(a) => a.on_key(key),
            AppState::Photos(a) => a.on_key(key),
            AppState::Audiox(a) => a.on_key(key),
            AppState::LookIn(a) => a.on_key(key),
            AppState::Oreo(a) => a.on_key(key),
            AppState::PhoneMirror(a) => a.on_key(key),
            AppState::Paint(a) => a.on_key(key),
            AppState::Vault(a) => a.on_key(key),
            AppState::DiskUtil(a) => a.on_key(key),
            AppState::TranslateKit(a) => a.on_key(key),
            AppState::DolphinStore(a) => a.on_key(key),
            AppState::Messages(a) => a.on_key(key),
            AppState::OrbytDrop(a) => a.on_key(key),
            AppState::Backup(a) => a.on_key(key, ctx),
            AppState::Weather(a) => a.on_key(key),
            AppState::PdFer(a) => a.on_key(key),
            AppState::Zipper(a) => a.on_key(key),
            AppState::RionAi(a) => a.on_key(key),
            AppState::OrpRunner(a) => a.on_key(key),
            AppState::Camera(a) => a.on_key(key),
            AppState::LinuxWin(a) => a.on_key(key),
        }
    }

    pub fn on_scroll(&mut self, rect: Rect, mx: i32, _my: i32, delta: i32, _ctx: &AppContext) {
        match self {
            AppState::Explorer(a) => a.on_scroll(delta),
            AppState::Browser(a) => a.on_scroll(delta),
            AppState::Dolphin(a) => a.on_scroll(delta),
            AppState::Craft(a) => a.on_scroll(rect, mx, delta),
            AppState::Terminal(a) => a.on_scroll(delta),
            AppState::Notes(a) => a.on_scroll(delta),
            AppState::Tasks(a) => a.on_scroll(delta),
            AppState::Monitor(a) => a.on_scroll(delta),
            AppState::Settings(a) => a.on_scroll(rect, mx, delta),
            AppState::PostIts(a) => a.on_scroll(delta),
            AppState::Photos(a) => a.on_scroll(delta),
            AppState::Audiox(a) => a.on_scroll(delta),
            AppState::OrpRunner(a) => a.on_scroll(delta),
            AppState::Oreo(a) => a.on_scroll(rect, mx, _my, delta),
            AppState::PhoneMirror(a) => a.on_scroll(rect, mx, _my, delta),
            AppState::Vault(a) => a.on_scroll(delta),
            AppState::TranslateKit(a) => a.on_scroll(delta),
            AppState::DolphinStore(a) => a.on_scroll(delta),
            AppState::Messages(a) => a.on_scroll(delta),
            AppState::OrbytDrop(a) => a.on_scroll(delta),
            AppState::Backup(a) => a.on_scroll(delta),
            AppState::Weather(a) => a.on_scroll(delta),
            AppState::PdFer(a) => a.on_scroll(rect, mx, delta),
            AppState::Zipper(a) => a.on_scroll(delta),
            AppState::RionAi(a) => a.on_scroll(delta),
            AppState::LinuxWin(a) => a.on_scroll(mx, _my, delta),
            _ => {}
        }
    }
}

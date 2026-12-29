use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
pub use orbyt_kernel::ps2::KeyboardLayout;

use crate::i18n::Language;

pub const DEFAULT_POCKETBASE_URL: &str = "https://account.erikhub.com/api/apps?action=pb";

pub const COUNTRIES: [&str; 8] = [
    "España",
    "México",
    "Argentina",
    "Colombia",
    "Chile",
    "Estados Unidos",
    "Reino Unido",
    "Francia",
];

static PREFS_GEN: AtomicU64 = AtomicU64::new(1);
static SECURITY_CHANGED: AtomicBool = AtomicBool::new(false);

pub fn take_security_changed() -> bool {
    SECURITY_CHANGED.swap(false, Ordering::AcqRel)
}

fn home_name_from_user(user: &str) -> String {
    let mut name = String::new();
    let mut separator = false;
    for c in user.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if separator && !name.is_empty() { name.push('-'); }
            name.push(c);
            separator = false;
        } else {
            separator = true;
        }
    }
    if name.is_empty() { String::from("orbyt") } else { name }
}

pub fn generation() -> u64 {
    PREFS_GEN.load(Ordering::Acquire)
}

#[inline]
fn bump_gen() {
    PREFS_GEN.fetch_add(1, Ordering::Release);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerMode {
    pub const ALL: [PowerMode; 3] = [PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtDeviceKind {
    Audio,
    Keyboard,
    Mouse,
    Other,
}

impl BtDeviceKind {
    pub fn next(self) -> Self {
        match self {
            BtDeviceKind::Audio => BtDeviceKind::Keyboard,
            BtDeviceKind::Keyboard => BtDeviceKind::Mouse,
            BtDeviceKind::Mouse => BtDeviceKind::Other,
            BtDeviceKind::Other => BtDeviceKind::Audio,
        }
    }

    pub fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (BtDeviceKind::Audio, Language::Es) => "Audio",
            (BtDeviceKind::Audio, Language::En) => "Audio",
            (BtDeviceKind::Audio, Language::Ca) => "Àudio",
            (BtDeviceKind::Keyboard, Language::Es) => "Teclado",
            (BtDeviceKind::Keyboard, Language::En) => "Keyboard",
            (BtDeviceKind::Keyboard, Language::Ca) => "Teclat",
            (BtDeviceKind::Mouse, Language::Es) => "Ratón",
            (BtDeviceKind::Mouse, Language::En) => "Mouse",
            (BtDeviceKind::Mouse, Language::Ca) => "Ratolí",
            (BtDeviceKind::Other, Language::Es) => "Otro",
            (BtDeviceKind::Other, Language::En) => "Other",
            (BtDeviceKind::Other, Language::Ca) => "Altre",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BtDevice {
    pub name: String,
    pub kind: BtDeviceKind,
    pub connected: bool,
}

/// Filtros de color de Accesibilidad (se aplican a la imagen final de la pantalla).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFilter {
    None,
    Grayscale,
    Invert,
    Protanopia,
    Deuteranopia,
    Tritanopia,
}

impl ColorFilter {
    pub const ALL: [ColorFilter; 6] = [
        ColorFilter::None,
        ColorFilter::Grayscale,
        ColorFilter::Invert,
        ColorFilter::Protanopia,
        ColorFilter::Deuteranopia,
        ColorFilter::Tritanopia,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorFilter::None => "Ninguno",
            ColorFilter::Grayscale => "Escala de grises",
            ColorFilter::Invert => "Invertir colores",
            ColorFilter::Protanopia => "Rojo/verde (protanopía)",
            ColorFilter::Deuteranopia => "Verde/rojo (deuteranopía)",
            ColorFilter::Tritanopia => "Azul/amarillo (tritanopía)",
        }
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(c: u8) -> Self {
        *Self::ALL.get(c as usize).unwrap_or(&ColorFilter::None)
    }
}

/// Visibilidad de OrbytDrop (como AirDrop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropVisibility {
    Off,
    Contacts,
    Everyone,
}

impl DropVisibility {
    pub fn label(self) -> &'static str {
        match self {
            DropVisibility::Off => "Recepción desactivada",
            DropVisibility::Contacts => "Solo contactos",
            DropVisibility::Everyone => "Todos",
        }
    }
}

/// Ajustes de Accesibilidad, Ratón y Teclado, Compartir y extras del sistema.
/// Se guardan como líneas `clave=valor` al final del blob de preferencias (compatible con
/// discos anteriores: si falta, se usan los valores por defecto).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct A11yPrefs {
    // Visión
    pub increase_contrast: bool,
    pub reduce_transparency: bool,
    pub bold_text_cursor: bool,
    pub color_filter: ColorFilter,
    /// Intensidad del filtro de color (10–100 %).
    pub filter_intensity: u8,
    /// Tamaño del puntero: 0 normal, 1 grande, 2 muy grande.
    pub pointer_size: u8,
    /// Lupa: se activa con Ctrl+Alt+Z o desde Ajustes.
    pub zoom_on: bool,
    /// Aumento de la lupa (2–4).
    pub zoom_level: u8,
    // Movimiento
    pub reduce_motion: bool,
    // Audición
    pub flash_alerts: bool,
    // Ratón y teclado
    pub pointer_speed: u8,
    pub swap_buttons: bool,
    pub natural_scroll: bool,
    // Barra de menús y reloj
    pub show_seconds: bool,
    pub show_date: bool,
    // Compartir
    pub drop_visibility: DropVisibility,
    // Notificaciones
    pub notif_previews: bool,
    // Energía
    pub sleep_display_mins: u16,
    // Copias de seguridad
    pub backup_include_soli: bool,
    pub backup_reminder: bool,
    pub last_backup_unix: i64,
    // Tiempo
    pub weather_fahrenheit: bool,
    // Actualización de software: buscar versiones nuevas en segundo plano
    pub update_check: bool,
}

impl A11yPrefs {
    pub const fn defaults() -> Self {
        Self {
            increase_contrast: false,
            reduce_transparency: false,
            bold_text_cursor: false,
            color_filter: ColorFilter::None,
            filter_intensity: 100,
            pointer_size: 0,
            zoom_on: false,
            zoom_level: 2,
            reduce_motion: false,
            flash_alerts: false,
            pointer_speed: 100,
            swap_buttons: false,
            natural_scroll: false,
            show_seconds: false,
            show_date: true,
            drop_visibility: DropVisibility::Contacts,
            notif_previews: true,
            sleep_display_mins: 0,
            backup_include_soli: false,
            backup_reminder: true,
            last_backup_unix: 0,
            weather_fahrenheit: false,
            update_check: true,
        }
    }

    fn encode(&self) -> String {
        let b = |v: bool| if v { 1 } else { 0 };
        format!(
            "contrast={}\ntransparency={}\nboldcursor={}\nfilter={}\nfilterpct={}\npointer={}\nzoom={}\nzoomlvl={}\nmotion={}\nflash={}\nspeed={}\nswap={}\nnatural={}\nseconds={}\ndate={}\ndrop={}\npreviews={}\nsleep={}\nbk_soli={}\nbk_remind={}\nbk_last={}\nwx_f={}\nupd_check={}\n",
            b(self.increase_contrast),
            b(self.reduce_transparency),
            b(self.bold_text_cursor),
            self.color_filter.code(),
            self.filter_intensity,
            self.pointer_size,
            b(self.zoom_on),
            self.zoom_level,
            b(self.reduce_motion),
            b(self.flash_alerts),
            self.pointer_speed,
            b(self.swap_buttons),
            b(self.natural_scroll),
            b(self.show_seconds),
            b(self.show_date),
            match self.drop_visibility {
                DropVisibility::Off => 0,
                DropVisibility::Contacts => 1,
                DropVisibility::Everyone => 2,
            },
            b(self.notif_previews),
            self.sleep_display_mins,
            b(self.backup_include_soli),
            b(self.backup_reminder),
            self.last_backup_unix,
            b(self.weather_fahrenheit),
            b(self.update_check),
        )
    }

    fn decode(text: &str) -> Self {
        let mut a = Self::defaults();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let n: i64 = v.trim().parse().unwrap_or(0);
            let on = n != 0;
            match k.trim() {
                "contrast" => a.increase_contrast = on,
                "transparency" => a.reduce_transparency = on,
                "boldcursor" => a.bold_text_cursor = on,
                "filter" => a.color_filter = ColorFilter::from_code(n as u8),
                "filterpct" => a.filter_intensity = (n as u8).clamp(10, 100),
                "pointer" => a.pointer_size = (n as u8).min(2),
                "zoom" => a.zoom_on = on,
                "zoomlvl" => a.zoom_level = (n as u8).clamp(2, 4),
                "motion" => a.reduce_motion = on,
                "flash" => a.flash_alerts = on,
                "speed" => a.pointer_speed = (n as u8).clamp(25, 250),
                "swap" => a.swap_buttons = on,
                "natural" => a.natural_scroll = on,
                "seconds" => a.show_seconds = on,
                "date" => a.show_date = on,
                "drop" => {
                    a.drop_visibility = match n {
                        0 => DropVisibility::Off,
                        2 => DropVisibility::Everyone,
                        _ => DropVisibility::Contacts,
                    }
                }
                "previews" => a.notif_previews = on,
                "sleep" => a.sleep_display_mins = (n as u16).min(240),
                "bk_soli" => a.backup_include_soli = on,
                "bk_remind" => a.backup_reminder = on,
                "bk_last" => a.last_backup_unix = n,
                "wx_f" => a.weather_fahrenheit = on,
                "upd_check" => a.update_check = on,
                _ => {}
            }
        }
        a
    }
}

/// Ajustes de Accesibilidad y extras (copia).
pub fn a11y() -> A11yPrefs {
    with_prefs(|p| p.a11y)
}

/// Cambia ajustes de Accesibilidad/extras y aplica al momento los que viven en el kernel.
pub fn update_a11y(f: impl FnOnce(&mut A11yPrefs)) {
    mutate_prefs(|p| f(&mut p.a11y));
    apply_a11y_side_effects();
}

/// Lleva al kernel y al cursor los ajustes de ratón y puntero (al arrancar y al cambiarlos).
pub fn apply_a11y_side_effects() {
    let a = a11y();
    orbyt_kernel::ps2::set_mouse_options(a.pointer_speed as i32, a.swap_buttons, a.natural_scroll);
    crate::cursor_overlay::set_pointer_size(a.pointer_size);
}

#[derive(Clone)]
pub struct SystemPrefs {
    pub lang: Language,
    pub wifi_enabled: bool,
    pub wifi_connected: bool,
    pub wifi_ssid: String,
    pub airplane_mode: bool,
    pub bt_enabled: bool,
    pub bt_discoverable: bool,
    pub bt_devices: Vec<BtDevice>,
    pub brightness: u8,
    pub night_shift: bool,
    pub volume: u8,
    pub muted: bool,
    pub alert_sounds: bool,
    pub clock_24h: bool,
    pub tz_offset_hours: i8,
    pub kbd_layout: KeyboardLayout,
    pub power_mode: PowerMode,
    pub auto_lock_mins: u16,
    pub user_name: String,
    pub computer_name: String,
    pub country: String,
    pub has_password: bool,
    pub password_hash: u64,
    pub password_salt: [u8; 16],
    pub password_pbkdf2: [u8; 32],
    pub rion_toolbar: bool,
    /// RionAI API key (rion_...) obtained by linking this computer from rionai.xyz.
    pub rion_key: String,
    /// OrbytAccount: cookie de sesión `erikaccount_session` (vacía = sin sesión).
    pub account_token: String,
    /// OrbytAccount: perfil en caché (líneas `clave=valor`), se conserva si la sesión caduca.
    pub account_profile: String,
    /// OrbytAccount: id del dispositivo registrado en el servidor (`deviceDocId`).
    pub account_device: String,
    /// CoreVault: clave de recuperación formateada en caché para mostrarla en Ajustes.
    pub corevault_recovery_key: String,
    /// CoreVault: si la clave de recuperación ya se guardó cifrada en OrbytAccount.
    pub corevault_backed_up: bool,
    /// URL base de PocketBase para Dolphin Store, Craft Developer y Messages.
    pub pocketbase_url: String,
    /// Actualizaciones automáticas en Dolphin Store (por defecto desactivado).
    pub store_auto_update: bool,
    /// IA de Craft: proveedor, modelos y claves de API propias (OpenAI, Grok, Anthropic), líneas `clave=valor`.
    /// Como el resto de preferencias, queda cifrado en disco si CoreVault está activado.
    pub ai_config: String,
    /// Accesibilidad, Ratón y Teclado, Compartir (OrbytDrop) y otros extras.
    pub a11y: A11yPrefs,
    /// Dispositivos Bluetooth emparejados, con sus claves (ver `orbyt_kernel::bt`).
    pub bt_bonds: String,
    /// Redes Wi-Fi guardadas: líneas `nombre<tab>contraseña`, la última usada primero.
    pub wifi_nets: String,
}

impl SystemPrefs {
    fn new() -> Self {
        Self {
            lang: Language::Es,
            wifi_enabled: true,
            wifi_connected: true,
            wifi_ssid: String::new(),
            airplane_mode: false,
            bt_enabled: true,
            bt_discoverable: false,
            bt_devices: Vec::new(),
            brightness: 100,
            night_shift: false,
            volume: 75,
            muted: false,
            alert_sounds: true,
            clock_24h: true,
            tz_offset_hours: 0,
            kbd_layout: KeyboardLayout::Es,
            power_mode: PowerMode::Balanced,
            auto_lock_mins: 0,
            user_name: String::new(),
            computer_name: String::from("OrbytOS"),
            country: String::from("España"),
            has_password: false,
            password_hash: 0,
            password_salt: [0; 16],
            password_pbkdf2: [0; 32],
            rion_toolbar: true,
            rion_key: String::new(),
            account_token: String::new(),
            account_profile: String::new(),
            account_device: String::new(),
            corevault_recovery_key: String::new(),
            corevault_backed_up: false,
            pocketbase_url: String::from(DEFAULT_POCKETBASE_URL),
            store_auto_update: false,
            ai_config: String::new(),
            a11y: A11yPrefs::defaults(),
            bt_bonds: String::new(),
            wifi_nets: String::new(),
        }
    }
}

static PREFS: SpinLock<Option<SystemPrefs>> = SpinLock::new(None);

fn with_prefs<R>(f: impl FnOnce(&mut SystemPrefs) -> R) -> R {
    let mut guard = PREFS.lock();
    let prefs = guard.get_or_insert_with(SystemPrefs::new);
    f(prefs)
}

fn mutate_prefs<R>(f: impl FnOnce(&mut SystemPrefs) -> R) -> R {
    let res = with_prefs(f);
    bump_gen();
    sync_system_files();
    res
}

pub fn snapshot() -> SystemPrefs {
    with_prefs(|p| p.clone())
}

pub fn language() -> Language {
    with_prefs(|p| p.lang)
}

pub fn set_language(lang: Language) {
    mutate_prefs(|p| p.lang = lang);
}

/// The user's network switch (menu bar / Airplane Mode). Whether there is a real link is
/// `nethw::online()`; this only says whether OrbytOS is allowed to use it.
pub fn is_network_allowed() -> bool {
    // With a real Wi-Fi, its switch is only for the Wi-Fi: the cable goes on.
    let wifi = orbyt_kernel::net::wifi::present();
    with_prefs(|p| !p.airplane_mode && (p.wifi_enabled || wifi))
}

pub fn rion_toolbar() -> bool {
    with_prefs(|p| p.rion_toolbar)
}

pub fn set_rion_toolbar(on: bool) {
    mutate_prefs(|p| p.rion_toolbar = on);
}

pub fn rion_key() -> String {
    with_prefs(|p| p.rion_key.clone())
}

pub fn set_rion_key(key: &str) {
    // Only printable ASCII: the key travels inside an HTTP header.
    let clean: String = key.chars().filter(|c| c.is_ascii_graphic()).take(96).collect();
    mutate_prefs(|p| p.rion_key = clean);
}

/// Datos de OrbytAccount guardados: (token de sesión, perfil, deviceDocId).
pub fn account_data() -> (String, String, String) {
    with_prefs(|p| (p.account_token.clone(), p.account_profile.clone(), p.account_device.clone()))
}

/// Guarda los datos de OrbytAccount. `None` deja el campo como estaba.
pub fn set_account_data(token: Option<&str>, profile: Option<&str>, device: Option<&str>) {
    // El token y el id de dispositivo viajan en cabeceras HTTP: solo ASCII imprimible.
    let clean = |s: &str, max: usize| -> String { s.chars().filter(|c| c.is_ascii_graphic()).take(max).collect() };
    let token = token.map(|t| clean(t, 2048));
    let device = device.map(|d| clean(d, 96));
    let profile = profile.map(|p| String::from(&p[..p.len().min(4096)]));
    mutate_prefs(|p| {
        if let Some(t) = token {
            p.account_token = t;
        }
        if let Some(pr) = profile {
            p.account_profile = pr;
        }
        if let Some(d) = device {
            p.account_device = d;
        }
    });
}

pub fn corevault_recovery_key() -> String {
    with_prefs(|p| p.corevault_recovery_key.clone())
}

pub fn corevault_backed_up() -> bool {
    with_prefs(|p| p.corevault_backed_up)
}

pub fn set_corevault_state(recovery_key: &str, backed_up: bool) {
    let clean: String = recovery_key.chars().filter(|c| c.is_ascii_graphic()).take(64).collect();
    mutate_prefs(|p| {
        p.corevault_recovery_key = clean;
        p.corevault_backed_up = backed_up;
    });
}

pub fn clear_corevault_state() {
    mutate_prefs(|p| {
        p.corevault_recovery_key.clear();
        p.corevault_backed_up = false;
    });
}

pub fn pocketbase_url() -> String {
    String::from(DEFAULT_POCKETBASE_URL)
}

pub fn store_auto_update() -> bool {
    with_prefs(|p| p.store_auto_update)
}

/// Configuración de IA de Craft (ver `crate::ai`).
pub fn ai_config() -> String {
    with_prefs(|p| p.ai_config.clone())
}

pub fn set_ai_config(cfg: &str) {
    let clean: String = cfg.chars().filter(|c| *c == '\n' || *c == ' ' || c.is_ascii_graphic()).take(4096).collect();
    mutate_prefs(|p| p.ai_config = clean);
}

pub fn set_store_auto_update(on: bool) {
    mutate_prefs(|p| p.store_auto_update = on);
}

pub fn toggle_wifi() {
    mutate_prefs(|p| {
        if p.airplane_mode {
            p.airplane_mode = false;
            p.wifi_enabled = true;
            p.wifi_connected = true;
        } else {
            p.wifi_enabled = !p.wifi_enabled;
            p.wifi_connected = p.wifi_enabled;
        }
    });
}

/// Joins a Wi-Fi network; without password, with the one it was joined last time.
pub fn connect_wifi(ssid: &str, password: &str) {
    mutate_prefs(|p| {
        p.airplane_mode = false;
        p.wifi_enabled = true;
    });
    orbyt_kernel::net::wifi::connect(ssid, password);
}

pub fn disconnect_wifi() {
    mutate_prefs(|p| {
        p.wifi_connected = false;
        p.wifi_ssid.clear();
    });
}

pub fn toggle_airplane() {
    mutate_prefs(|p| {
        p.airplane_mode = !p.airplane_mode;
        if p.airplane_mode {
            p.wifi_enabled = false;
            p.wifi_connected = false;
            p.bt_enabled = false;
            p.bt_discoverable = false;
            for d in &mut p.bt_devices {
                d.connected = false;
            }
        } else {
            p.wifi_enabled = true;
            p.wifi_connected = true;
            p.bt_enabled = true;
        }
    });
}

/// Lleva al Bluetooth lo que dicen los ajustes, y guarda los dispositivos nuevos.
pub fn sync_radios() {
    if let Some(b) = orbyt_kernel::bt::take_bonds() {
        mutate_prefs(|p| p.bt_bonds = b);
    }
    if let Some(n) = orbyt_kernel::net::wifi::take_saved() {
        mutate_prefs(|p| p.wifi_nets = n);
    }
    static SEEN: AtomicU64 = AtomicU64::new(u64::MAX);
    let gen = generation();
    if SEEN.swap(gen, Ordering::Relaxed) != gen {
        orbyt_kernel::bt::set_enabled(with_prefs(|p| p.bt_enabled && !p.airplane_mode));
        // 30 to 100 on the slider: all the light there is, from its lowest.
        orbyt_kernel::laptop::set_brightness(with_prefs(|p| ((p.brightness.clamp(30, 100) as u16 - 30) * 100 / 70) as u8));
        orbyt_kernel::net::wifi::set_enabled(with_prefs(|p| p.wifi_enabled && !p.airplane_mode));
    }
}

pub fn toggle_bluetooth() {
    mutate_prefs(|p| {
        if p.airplane_mode {
            p.airplane_mode = false;
        }
        p.bt_enabled = !p.bt_enabled;
        if !p.bt_enabled {
            p.bt_discoverable = false;
            for d in &mut p.bt_devices {
                d.connected = false;
            }
        }
    });
}

pub fn toggle_bt_discoverable() {
    mutate_prefs(|p| {
        if !p.bt_enabled {
            p.bt_enabled = true;
        }
        p.bt_discoverable = !p.bt_discoverable;
    });
}

pub fn pair_bt_device(name: &str, kind: BtDeviceKind) -> bool {
    let clean = name.trim();
    if clean.is_empty() {
        return false;
    }
    mutate_prefs(|p| {
        p.airplane_mode = false;
        p.bt_enabled = true;
        if let Some(existing) = p.bt_devices.iter_mut().find(|d| d.name.eq_ignore_ascii_case(clean)) {
            existing.kind = kind;
            existing.connected = true;
        } else {
            p.bt_devices.push(BtDevice {
                name: String::from(clean),
                kind,
                connected: true,
            });
        }
        true
    })
}

pub fn toggle_bt_device(idx: usize) {
    mutate_prefs(|p| {
        if let Some(dev) = p.bt_devices.get_mut(idx) {
            if !p.bt_enabled {
                p.bt_enabled = true;
            }
            dev.connected = !dev.connected;
        }
    });
}

pub fn remove_bt_device(idx: usize) {
    mutate_prefs(|p| {
        if idx < p.bt_devices.len() {
            p.bt_devices.remove(idx);
        }
    });
}

/// The picture has to be darkened, because the light of the screen cannot be changed.
pub fn dimmed(p: &SystemPrefs) -> bool {
    p.brightness < 100 && !orbyt_kernel::laptop::has_brightness()
}

pub fn set_brightness(val: u8) {
    mutate_prefs(|p| p.brightness = val.clamp(30, 100));
}

pub fn toggle_night_shift() {
    mutate_prefs(|p| p.night_shift = !p.night_shift);
}

pub fn set_volume(val: u8) {
    mutate_prefs(|p| {
        p.volume = val.min(100);
        if p.volume > 0 {
            p.muted = false;
        }
    });
}

pub fn toggle_mute() {
    mutate_prefs(|p| p.muted = !p.muted);
}

pub fn toggle_alert_sounds() {
    mutate_prefs(|p| p.alert_sounds = !p.alert_sounds);
}

pub fn set_clock_24h(v: bool) {
    mutate_prefs(|p| p.clock_24h = v);
}

pub fn adjust_tz(delta: i8) {
    mutate_prefs(|p| {
        p.tz_offset_hours = (p.tz_offset_hours + delta).clamp(-12, 14);
    });
    crate::hora::by_hand();
}

/// The zone that the country has today (see `hora`).
pub fn set_tz(hours: i8) {
    if with_prefs(|p| p.tz_offset_hours) != hours {
        mutate_prefs(|p| p.tz_offset_hours = hours);
    }
}

pub fn set_kbd_layout(k: KeyboardLayout) {
    mutate_prefs(|p| p.kbd_layout = k);
    orbyt_kernel::ps2::set_layout(k);
}

pub fn set_power_mode(m: PowerMode) {
    mutate_prefs(|p| p.power_mode = m);
}

pub fn power_mode() -> PowerMode {
    with_prefs(|p| p.power_mode)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertTone {
    Notify,
    Chime,
    Error,
    Shutter,
    Trash,
}

/// Plays a short system sound via the kernel HDA driver when alert sounds are enabled and unmuted.
pub fn play_alert_sound(tone: AlertTone) {
    // Accesibilidad: destello de pantalla con las alertas (aunque el sonido esté apagado).
    if !matches!(tone, AlertTone::Shutter | AlertTone::Trash) {
        crate::a11y_fx::trigger_flash();
    }
    let p = snapshot();
    if !p.alert_sounds || p.muted || !orbyt_kernel::hda::present() {
        return;
    }
    orbyt_kernel::hda::set_volume(p.volume as u32);
    let (freq, ms) = match tone {
        AlertTone::Notify => (880, 70),
        AlertTone::Chime => (1046, 140),
        AlertTone::Error => (240, 120),
        AlertTone::Shutter => (1400, 45),
        AlertTone::Trash => (380, 65),
    };
    orbyt_kernel::hda::tone(freq, ms);
}

pub fn set_auto_lock_mins(mins: u16) {
    mutate_prefs(|p| p.auto_lock_mins = mins);
}

pub fn set_user_profile(user: &str, computer: &str) {
    let home_name = home_name_from_user(user);
    mutate_prefs(|p| {
        let u = user.trim();
        let c = computer.trim();
        p.user_name = String::from(u);
        p.computer_name = if c.is_empty() {
            String::from("OrbytOS")
        } else {
            String::from(c)
        };
    });
    fs::set_home_name(&home_name);
    let snap = snapshot();
    orbyt_kernel::corevault::set_hints(&snap.user_name, &snap.computer_name);
}

const PBKDF2_ITERS: u32 = 4096;

fn legacy_hash_password(pass: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (pass.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &b in pass.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        h ^= h >> 23;
    }
    h = h.wrapping_add(0x9e37_79b9_7f4a_7c15);
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (h ^ (h >> 31)).max(1)
}

pub fn has_password() -> bool {
    with_prefs(|p| p.has_password && (p.password_pbkdf2 != [0u8; 32] || p.password_hash != 0))
}

pub fn verify_password(candidate: &str) -> bool {
    let upgraded = with_prefs(|p| {
        if !p.has_password {
            return None;
        }
        if p.password_pbkdf2 != [0u8; 32] {
            let dk = orbyt_kernel::random::pbkdf2_hmac_sha256(
                candidate.as_bytes(),
                &p.password_salt,
                PBKDF2_ITERS,
            );
            let mut diff = 0u8;
            for i in 0..32 {
                diff |= dk[i] ^ p.password_pbkdf2[i];
            }
            return Some(diff == 0);
        }
        if p.password_hash != 0 && legacy_hash_password(candidate) == p.password_hash {
            // Transparently upgrade legacy 64-bit hash to salted PBKDF2-HMAC-SHA256.
            let mut salt = [0u8; 16];
            orbyt_kernel::random::fill(&mut salt);
            p.password_salt = salt;
            p.password_pbkdf2 =
                orbyt_kernel::random::pbkdf2_hmac_sha256(candidate.as_bytes(), &salt, PBKDF2_ITERS);
            p.password_hash = 1;
            SECURITY_CHANGED.store(true, Ordering::Release);
            return Some(true);
        }
        Some(false)
    });
    matches!(upgraded, Some(true))
}

pub fn set_password(new_pass: &str) -> Result<(), &'static str> {
    if new_pass.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    let mut salt = [0u8; 16];
    orbyt_kernel::random::fill(&mut salt);
    let dk = orbyt_kernel::random::pbkdf2_hmac_sha256(new_pass.as_bytes(), &salt, PBKDF2_ITERS);
    mutate_prefs(|p| {
        p.has_password = true;
        p.password_hash = 1;
        p.password_salt = salt;
        p.password_pbkdf2 = dk;
    });
    SECURITY_CHANGED.store(true, Ordering::Release);
    Ok(())
}

pub fn change_password(current: &str, new_pass: &str) -> Result<(), &'static str> {
    if has_password() && !verify_password(current) {
        return Err("Contraseña actual incorrecta");
    }
    if new_pass.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    if orbyt_kernel::corevault::is_enabled() {
        orbyt_kernel::corevault::rewrap_password(new_pass)?;
    }
    if crate::keysafe::has_vault_file() || crate::keysafe::is_unlocked() {
        crate::keysafe::rekey_on_password_change(current, new_pass)?;
    }
    set_password(new_pass)
}

pub fn reset_password_after_recovery(new_pass: &str) -> Result<(), &'static str> {
    if new_pass.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    if orbyt_kernel::corevault::is_enabled() {
        orbyt_kernel::corevault::rewrap_password(new_pass)?;
    }
    crate::keysafe::lock();
    set_password(new_pass)
}

pub fn clear_password(current: &str) -> Result<(), &'static str> {
    if orbyt_kernel::corevault::is_enabled() {
        return Err("Desactiva CoreVault antes de quitar la contraseña");
    }
    if crate::keysafe::has_vault_file() {
        return Err("Llavero necesita una contraseña de usuario activa");
    }
    if !has_password() {
        return Ok(());
    }
    if !verify_password(current) {
        return Err("Contraseña actual incorrecta");
    }
    mutate_prefs(|p| {
        p.has_password = false;
        p.password_hash = 0;
        p.password_salt = [0; 16];
        p.password_pbkdf2 = [0; 32];
    });
    SECURITY_CHANGED.store(true, Ordering::Release);
    Ok(())
}

pub fn country() -> String {
    with_prefs(|p| p.country.clone())
}

pub fn set_country(c: &str) {
    let clean = c.trim();
    if clean.is_empty() {
        return;
    }
    mutate_prefs(|p| p.country = String::from(clean));
    crate::hora::country_changed();
}

/// Writes up-to-date read-only system metadata files inside `/System`.
pub fn sync_system_files() {
    let p = snapshot();
    let _ = fs::mkdir_system("/System");

    let lang_s = match p.lang {
        Language::Es => "Español (es)",
        Language::En => "English (en)",
        Language::Ca => "Català (ca)",
    };
    let kbd_s = p.kbd_layout.full_name();
    let tz_s = if p.tz_offset_hours >= 0 {
        format!("UTC+{}", p.tz_offset_hours)
    } else {
        format!("UTC{}", p.tz_offset_hours)
    };
    let region_txt = format!(
        "Pais: {}\nIdioma: {}\nTeclado: {}\nZona horaria: {}\nFormato 24h: {}\n",
        p.country,
        lang_s,
        kbd_s,
        tz_s,
        if p.clock_24h { "Si" } else { "No" }
    );
    let _ = fs::write_system_file("/System/region.conf", region_txt.as_bytes());

    let user_s = if p.user_name.is_empty() { "orbyt" } else { p.user_name.as_str() };
    let mode_s = match p.power_mode {
        PowerMode::PowerSaver => "Ahorro de energia",
        PowerMode::Balanced => "Equilibrado",
        PowerMode::Performance => "Alto rendimiento",
    };
    let sys_txt = format!(
        "Sistema: {}\nEquipo: {}\nUsuario: {}\nPais: {}\nEnergia: {}\nContrasena: {}\nProteccion /System: Solo lectura\n",
        orbyt_kernel::version::full_name(),
        p.computer_name,
        user_s,
        p.country,
        mode_s,
        if p.has_password { "Configurada" } else { "No configurada" }
    );
    let _ = fs::write_system_file("/System/system.conf", sys_txt.as_bytes());

    let sec_txt = format!(
        "Contrasena de usuario: {}\nCoreVault: {}\nLlavero / KeyChainKit: Cifrado AES-256-GCM con tu contrasena\nAcceso Explorer /System: {}\nPassKit: Activo para apps OrbytScript\nBloqueo automatico: {} min\nIntegridad /System: Inmutable (protegido por kernel)\n",
        if p.has_password { "Configurada (PBKDF2-HMAC-SHA256 + sal)" } else { "No configurada" },
        if orbyt_kernel::corevault::is_enabled() { "Activo (AES-256-GCM)" } else { "Inactivo" },
        if p.has_password { "Protegido con contrasena" } else { "Bloqueado hasta configurar contrasena" },
        p.auto_lock_mins
    );
    let _ = fs::write_system_file("/System/security.conf", sec_txt.as_bytes());

    let net_txt = format!(
        "Wi-Fi: {}\nConectado: {}\nSSID: {}\nModo avion: {}\nBluetooth: {} ({} dispositivos)\n",
        if p.wifi_enabled { "Activo" } else { "Apagado" },
        if orbyt_kernel::net::wifi::link_up() { "Si" } else { "No" },
        orbyt_kernel::net::wifi::connected().unwrap_or_else(|| String::from("-")),
        if p.airplane_mode { "Si" } else { "No" },
        if p.bt_enabled { "Activo" } else { "Apagado" },
        p.bt_devices.len()
    );
    let _ = fs::write_system_file("/System/network.conf", net_txt.as_bytes());
}

fn push_str_lp(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn take_str_lp(cur: &mut &[u8]) -> Option<String> {
    if cur.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
    *cur = &cur[4..];
    if cur.len() < len {
        return None;
    }
    let s = core::str::from_utf8(&cur[..len]).ok()?;
    *cur = &cur[len..];
    Some(String::from(s))
}

pub fn serialize(
    theme_mode: crate::theme::ThemeMode,
    accent: crate::theme::AccentColor,
    wallpaper: orbyt_gfx::wallpaper::WallpaperKind,
) -> Vec<u8> {
    let p = snapshot();
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"PREF1");
    out.push(match p.lang {
        Language::Es => 0,
        Language::En => 1,
        Language::Ca => 2,
    });
    out.push(p.kbd_layout as u8);
    out.push(p.wifi_enabled as u8);
    out.push(p.wifi_connected as u8);
    out.push(p.airplane_mode as u8);
    out.push(p.bt_enabled as u8);
    out.push(p.bt_discoverable as u8);
    out.push(p.brightness);
    out.push(p.night_shift as u8);
    out.push(p.volume);
    out.push(p.muted as u8);
    out.push(p.alert_sounds as u8);
    out.push(p.clock_24h as u8);
    out.push(p.tz_offset_hours as u8);
    out.push(match p.power_mode {
        PowerMode::PowerSaver => 0,
        PowerMode::Balanced => 1,
        PowerMode::Performance => 2,
    });
    out.extend_from_slice(&p.auto_lock_mins.to_le_bytes());
    out.push(match theme_mode {
        crate::theme::ThemeMode::Dark => 0,
        crate::theme::ThemeMode::Light => 1,
    });
    out.push(match accent {
        crate::theme::AccentColor::Blue => 0,
        crate::theme::AccentColor::Purple => 1,
        crate::theme::AccentColor::Emerald => 2,
        crate::theme::AccentColor::Amber => 3,
        crate::theme::AccentColor::Graphite => 4,
    });
    out.push(match wallpaper {
        orbyt_gfx::wallpaper::WallpaperKind::ObsidianOrbit => 0,
        orbyt_gfx::wallpaper::WallpaperKind::SequoiaDawn => 1,
        orbyt_gfx::wallpaper::WallpaperKind::SilverMist => 2,
        orbyt_gfx::wallpaper::WallpaperKind::DeepSpace => 3,
        orbyt_gfx::wallpaper::WallpaperKind::Tide => 4,
        orbyt_gfx::wallpaper::WallpaperKind::TideNight => 5,
    });
    push_str_lp(&mut out, &p.wifi_ssid);
    push_str_lp(&mut out, &p.user_name);
    push_str_lp(&mut out, &p.computer_name);
    out.extend_from_slice(&(p.bt_devices.len() as u32).to_le_bytes());
    for d in &p.bt_devices {
        push_str_lp(&mut out, &d.name);
        out.push(match d.kind {
            BtDeviceKind::Audio => 0,
            BtDeviceKind::Keyboard => 1,
            BtDeviceKind::Mouse => 2,
            BtDeviceKind::Other => 3,
        });
        out.push(d.connected as u8);
    }
    push_str_lp(&mut out, &p.country);
    out.push(p.has_password as u8);
    out.extend_from_slice(&p.password_hash.to_le_bytes());
    out.push(p.rion_toolbar as u8);
    push_str_lp(&mut out, &p.rion_key);
    push_str_lp(&mut out, &p.account_token);
    push_str_lp(&mut out, &p.account_profile);
    push_str_lp(&mut out, &p.account_device);
    out.extend_from_slice(&p.password_salt);
    out.extend_from_slice(&p.password_pbkdf2);
    push_str_lp(&mut out, &p.corevault_recovery_key);
    out.push(p.corevault_backed_up as u8);
    push_str_lp(&mut out, &p.pocketbase_url);
    out.push(p.store_auto_update as u8);
    push_str_lp(&mut out, &p.ai_config);
    push_str_lp(&mut out, &p.a11y.encode());
    push_str_lp(&mut out, &p.bt_bonds);
    push_str_lp(&mut out, &p.wifi_nets);
    out
}

pub fn deserialize(
    data: &[u8],
) -> Option<(
    crate::theme::ThemeMode,
    crate::theme::AccentColor,
    orbyt_gfx::wallpaper::WallpaperKind,
)> {
    if data.len() < 25 || &data[0..5] != b"PREF1" {
        return None;
    }
    let mut cur = &data[5..];
    let byte = |c: &mut &[u8]| -> Option<u8> {
        let b = *c.first()?;
        *c = &c[1..];
        Some(b)
    };
    let lang = match byte(&mut cur)? {
        1 => Language::En,
        2 => Language::Ca,
        _ => Language::Es,
    };
    let kbd_layout = KeyboardLayout::from_u8(byte(&mut cur)?);
    let wifi_enabled = byte(&mut cur)? != 0;
    let wifi_connected = byte(&mut cur)? != 0;
    let airplane_mode = byte(&mut cur)? != 0;
    let bt_enabled = byte(&mut cur)? != 0;
    let bt_discoverable = byte(&mut cur)? != 0;
    let brightness = byte(&mut cur)?.clamp(30, 100);
    let night_shift = byte(&mut cur)? != 0;
    let volume = byte(&mut cur)?.min(100);
    let muted = byte(&mut cur)? != 0;
    let alert_sounds = byte(&mut cur)? != 0;
    let clock_24h = byte(&mut cur)? != 0;
    let tz_offset_hours = (byte(&mut cur)? as i8).clamp(-12, 14);
    let power_mode = match byte(&mut cur)? {
        0 => PowerMode::PowerSaver,
        2 => PowerMode::Performance,
        _ => PowerMode::Balanced,
    };
    let al_lo = byte(&mut cur)?;
    let al_hi = byte(&mut cur)?;
    let auto_lock_mins = u16::from_le_bytes([al_lo, al_hi]);

    let theme_mode = match byte(&mut cur)? {
        1 => crate::theme::ThemeMode::Light,
        _ => crate::theme::ThemeMode::Dark,
    };
    let accent = match byte(&mut cur)? {
        1 => crate::theme::AccentColor::Purple,
        2 => crate::theme::AccentColor::Emerald,
        3 => crate::theme::AccentColor::Amber,
        4 => crate::theme::AccentColor::Graphite,
        _ => crate::theme::AccentColor::Blue,
    };
    let wallpaper = match byte(&mut cur)? {
        1 => orbyt_gfx::wallpaper::WallpaperKind::SequoiaDawn,
        2 => orbyt_gfx::wallpaper::WallpaperKind::SilverMist,
        3 => orbyt_gfx::wallpaper::WallpaperKind::DeepSpace,
        4 => orbyt_gfx::wallpaper::WallpaperKind::Tide,
        5 => orbyt_gfx::wallpaper::WallpaperKind::TideNight,
        _ => orbyt_gfx::wallpaper::WallpaperKind::ObsidianOrbit,
    };

    let wifi_ssid = take_str_lp(&mut cur)?;
    let user_name = take_str_lp(&mut cur)?;
    let computer_name = take_str_lp(&mut cur)?;

    if cur.len() < 4 {
        return None;
    }
    let bt_cnt = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
    cur = &cur[4..];
    if bt_cnt > 128 {
        return None;
    }
    let mut bt_devices = Vec::with_capacity(bt_cnt);
    for _ in 0..bt_cnt {
        let name = take_str_lp(&mut cur)?;
        let kind = match byte(&mut cur)? {
            0 => BtDeviceKind::Audio,
            1 => BtDeviceKind::Keyboard,
            2 => BtDeviceKind::Mouse,
            _ => BtDeviceKind::Other,
        };
        let connected = byte(&mut cur)? != 0;
        bt_devices.push(BtDevice {
            name,
            kind,
            connected,
        });
    }

    let (country, has_password, password_hash) = if !cur.is_empty() {
        let c = take_str_lp(&mut cur).unwrap_or_else(|| String::from("España"));
        let hp = byte(&mut cur).unwrap_or(0) != 0;
        let ph = if cur.len() >= 8 {
            u64::from_le_bytes([cur[0], cur[1], cur[2], cur[3], cur[4], cur[5], cur[6], cur[7]])
        } else {
            0
        };
        if cur.len() >= 8 {
            cur = &cur[8..];
        }
        (
            if c.is_empty() { String::from("España") } else { c },
            hp,
            ph,
        )
    } else {
        (String::from("España"), false, 0)
    };
    // Optional trailing byte (added with RionAI): toolbar button visibility, default on.
    let rion_toolbar = cur.first().map(|&b| b != 0).unwrap_or(true);
    if !cur.is_empty() {
        cur = &cur[1..];
    }
    let rion_key = take_str_lp(&mut cur).unwrap_or_default();
    // Campos opcionales añadidos con OrbytAccount.
    let account_token = take_str_lp(&mut cur).unwrap_or_default();
    let account_profile = take_str_lp(&mut cur).unwrap_or_default();
    let account_device = take_str_lp(&mut cur).unwrap_or_default();
    let (password_salt, password_pbkdf2) = if cur.len() >= 48 {
        let mut salt = [0u8; 16];
        let mut dk = [0u8; 32];
        salt.copy_from_slice(&cur[..16]);
        dk.copy_from_slice(&cur[16..48]);
        cur = &cur[48..];
        (salt, dk)
    } else {
        ([0u8; 16], [0u8; 32])
    };
    let corevault_recovery_key = take_str_lp(&mut cur).unwrap_or_default();
    let corevault_backed_up = cur.first().map(|&b| b != 0).unwrap_or(false);
    if !cur.is_empty() {
        cur = &cur[1..];
    }
    let _stored_pb_url = take_str_lp(&mut cur);
    let pocketbase_url = String::from(DEFAULT_POCKETBASE_URL);
    let store_auto_update = cur.first().map(|&b| b != 0).unwrap_or(false);
    if !cur.is_empty() {
        cur = &cur[1..];
    }
    // Campo opcional añadido con los proveedores de IA de Craft.
    let ai_config = take_str_lp(&mut cur).unwrap_or_default();
    // Campo opcional añadido con Accesibilidad / OrbytDrop / Copias de seguridad.
    let a11y = take_str_lp(&mut cur).map(|t| A11yPrefs::decode(&t)).unwrap_or(A11yPrefs::defaults());
    // Campos opcionales añadidos con el Bluetooth y el Wi-Fi.
    let bt_bonds = take_str_lp(&mut cur);
    // Hasta entonces el interruptor de Bluetooth no hacía nada.
    let bt_enabled = bt_enabled || (bt_bonds.is_none() && !airplane_mode);
    let bt_bonds = bt_bonds.unwrap_or_default();
    let wifi_nets = take_str_lp(&mut cur).unwrap_or_default();
    let valid_hp = has_password && (password_pbkdf2 != [0u8; 32] || password_hash != 0);

    let home_name = home_name_from_user(&user_name);
    with_prefs(|p| {
        p.lang = lang;
        p.kbd_layout = kbd_layout;
        p.wifi_enabled = wifi_enabled;
        p.wifi_connected = wifi_connected;
        p.wifi_ssid = wifi_ssid;
        p.airplane_mode = airplane_mode;
        p.bt_enabled = bt_enabled;
        p.bt_discoverable = bt_discoverable;
        p.bt_devices = bt_devices;
        p.brightness = brightness;
        p.night_shift = night_shift;
        p.volume = volume;
        p.muted = muted;
        p.alert_sounds = alert_sounds;
        p.clock_24h = clock_24h;
        p.tz_offset_hours = tz_offset_hours;
        p.power_mode = power_mode;
        p.auto_lock_mins = auto_lock_mins;
        p.user_name = user_name;
        p.computer_name = if computer_name.is_empty() {
            String::from("OrbytOS")
        } else {
            computer_name
        };
        p.country = country;
        p.has_password = valid_hp;
        p.password_hash = if valid_hp { password_hash } else { 0 };
        p.password_salt = if valid_hp { password_salt } else { [0; 16] };
        p.password_pbkdf2 = if valid_hp { password_pbkdf2 } else { [0; 32] };
        p.rion_toolbar = rion_toolbar;
        p.rion_key = rion_key;
        p.account_token = account_token;
        p.account_profile = account_profile;
        p.account_device = account_device;
        p.corevault_recovery_key = corevault_recovery_key;
        p.corevault_backed_up = corevault_backed_up;
        p.pocketbase_url = pocketbase_url;
        p.store_auto_update = store_auto_update;
        p.ai_config = ai_config;
        p.a11y = a11y;
        p.bt_bonds = bt_bonds;
        p.wifi_nets = wifi_nets;
    });
    fs::set_home_name(&home_name);
    orbyt_kernel::ps2::set_layout(kbd_layout);
    sync_system_files();
    Some((theme_mode, accent, wallpaper))
}

/// Exchanges the live system preferences with `other` (an Oreo VM keeps its own set and swaps
/// it in only while the VM runs). Calling it again restores the previous preferences.
pub fn swap_prefs(other: &mut Option<SystemPrefs>) {
    core::mem::swap(&mut *PREFS.lock(), other);
}

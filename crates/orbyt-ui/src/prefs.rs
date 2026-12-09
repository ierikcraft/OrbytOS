use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
pub use orbyt_kernel::ps2::KeyboardLayout;

use crate::i18n::Language;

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
    pub rion_toolbar: bool,
    /// RionAI API key (rion_...) obtained by linking this computer from rionai.xyz.
    pub rion_key: String,
    /// OrbytAccount: cookie de sesión `erikaccount_session` (vacía = sin sesión).
    pub account_token: String,
    /// OrbytAccount: perfil en caché (líneas `clave=valor`), se conserva si la sesión caduca.
    pub account_profile: String,
    /// OrbytAccount: id del dispositivo registrado en el servidor (`deviceDocId`).
    pub account_device: String,
}

impl SystemPrefs {
    fn new() -> Self {
        Self {
            lang: Language::Es,
            wifi_enabled: true,
            wifi_connected: true,
            wifi_ssid: String::new(),
            airplane_mode: false,
            bt_enabled: false,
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
            rion_toolbar: true,
            rion_key: String::new(),
            account_token: String::new(),
            account_profile: String::new(),
            account_device: String::new(),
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
    with_prefs(|p| !p.airplane_mode && p.wifi_enabled)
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

pub fn connect_wifi(ssid: &str) {
    let clean = ssid.trim();
    mutate_prefs(|p| {
        p.airplane_mode = false;
        p.wifi_enabled = true;
        p.wifi_connected = true;
        if !clean.is_empty() {
            p.wifi_ssid = String::from(clean);
        }
    });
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
        }
    });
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
}

pub fn set_kbd_layout(k: KeyboardLayout) {
    mutate_prefs(|p| p.kbd_layout = k);
    orbyt_kernel::ps2::set_layout(k);
}

pub fn set_power_mode(m: PowerMode) {
    mutate_prefs(|p| p.power_mode = m);
}

pub fn set_auto_lock_mins(mins: u16) {
    mutate_prefs(|p| p.auto_lock_mins = mins);
}

pub fn set_user_profile(user: &str, computer: &str) {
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
}

fn hash_password(pass: &str) -> u64 {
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
    with_prefs(|p| p.has_password && p.password_hash != 0)
}

pub fn verify_password(candidate: &str) -> bool {
    with_prefs(|p| {
        if !p.has_password || p.password_hash == 0 {
            false
        } else {
            hash_password(candidate) == p.password_hash
        }
    })
}

pub fn set_password(new_pass: &str) -> Result<(), &'static str> {
    if new_pass.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    let h = hash_password(new_pass);
    mutate_prefs(|p| {
        p.has_password = true;
        p.password_hash = h;
    });
    Ok(())
}

pub fn change_password(current: &str, new_pass: &str) -> Result<(), &'static str> {
    if has_password() && !verify_password(current) {
        return Err("Contraseña actual incorrecta");
    }
    set_password(new_pass)
}

pub fn clear_password(current: &str) -> Result<(), &'static str> {
    if !has_password() {
        return Ok(());
    }
    if !verify_password(current) {
        return Err("Contraseña actual incorrecta");
    }
    mutate_prefs(|p| {
        p.has_password = false;
        p.password_hash = 0;
    });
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
        "Sistema: OrbytOS 1.0 (Aether)\nEquipo: {}\nUsuario: {}\nPais: {}\nEnergia: {}\nContrasena: {}\nProteccion /System: Solo lectura\n",
        p.computer_name,
        user_s,
        p.country,
        mode_s,
        if p.has_password { "Configurada" } else { "No configurada" }
    );
    let _ = fs::write_system_file("/System/system.conf", sys_txt.as_bytes());

    let sec_txt = format!(
        "Contrasena de usuario: {}\nAcceso Explorer /System: {}\nPassKit: Activo para apps OrbytScript\nBloqueo automatico: {} min\nIntegridad /System: Inmutable (protegido por kernel)\n",
        if p.has_password { "Configurada (hash 64-bit)" } else { "No configurada" },
        if p.has_password { "Protegido con contrasena" } else { "Bloqueado hasta configurar contrasena" },
        p.auto_lock_mins
    );
    let _ = fs::write_system_file("/System/security.conf", sec_txt.as_bytes());

    let net_txt = format!(
        "Wi-Fi: {}\nConectado: {}\nSSID: {}\nModo avion: {}\nBluetooth: {} ({} dispositivos)\n",
        if p.wifi_enabled { "Activo" } else { "Apagado" },
        if p.wifi_connected { "Si" } else { "No" },
        if p.wifi_ssid.is_empty() { "-" } else { p.wifi_ssid.as_str() },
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
        let valid_hp = hp && ph != 0;
        (
            if c.is_empty() { String::from("España") } else { c },
            valid_hp,
            if valid_hp { ph } else { 0 },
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
        p.has_password = has_password;
        p.password_hash = password_hash;
        p.rion_toolbar = rion_toolbar;
        p.rion_key = rion_key;
        p.account_token = account_token;
        p.account_profile = account_profile;
        p.account_device = account_device;
    });
    orbyt_kernel::ps2::set_layout(kbd_layout);
    sync_system_files();
    Some((theme_mode, accent, wallpaper))
}

/// Exchanges the live system preferences with `other` (an Oreo VM keeps its own set and swaps
/// it in only while the VM runs). Calling it again restores the previous preferences.
pub fn swap_prefs(other: &mut Option<SystemPrefs>) {
    core::mem::swap(&mut *PREFS.lock(), other);
}

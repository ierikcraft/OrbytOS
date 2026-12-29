//! OrbytAccount — la cuenta del sistema, integrada en Ajustes como el ID de Apple en iOS.
//!
//! Habla directamente con la API de account.erikhub.com (sin OAuth ni navegador), igual que
//! hace su web:
//!
//! - `POST /api/login {email, password, deviceDocId}` → cookie `erikaccount_session` y el
//!   usuario, o `requires2FA` + `methods` y una cookie `erikaccount_pre2fa` (10 min).
//! - `POST /api/verify-2fa {action:"send-email-2fa"}` envía el código por correo y
//!   `{action:"verify-2fa", method, code, deviceDocId}` completa el inicio de sesión.
//! - `GET /api/profile` con la cookie de sesión → `{authenticated, user}`.
//! - `POST /api/login {action:"logout", deviceDocId}` cierra la sesión y borra el dispositivo.
//!
//! La cookie se guarda en las preferencias del sistema y se manda a mano (`Cookie:`). Las
//! respuestas también pasan por el tarro de cookies del sistema, así que Orbit queda con la
//! sesión iniciada en account.erikhub.com.
//!
//! Crear una cuenta necesita Cloudflare Turnstile (un CAPTCHA), así que eso se hace en la web.
//!
//! AccountKit: las apps OrbytScript piden "Continuar con OrbytAccount"; el usuario lo acepta una
//! vez y la app recibe su nombre, un identificador privado solo para ella y, si quiere, su correo.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use orbyt_gfx::image::{decode_image, resize_rgba_area, resize_rgba_smart};
use orbyt_gfx::shapes::isqrt_u64;
use orbyt_gfx::{Canvas, Color};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net;
use orbyt_kernel::{fs, persist, rtc, timer};

use crate::json::{self, Json};
use crate::prefs;

pub const HOST: &str = "https://account.erikhub.com";
pub const WEB_URL: &str = "https://account.erikhub.com/index.html";
pub const DEVELOPER_URL: &str = "https://account.erikhub.com/developerprogram.html";
pub const PRIVACY_URL: &str = "https://account.erikhub.com/privacypolicy.html";
const SESSION_COOKIE: &str = "erikaccount_session";
const PRE2FA_COOKIE: &str = "erikaccount_pre2fa";
const USER_AGENT: &str = "Mozilla/5.0 (OrbytOS 1.0; x86_64) OrbytAccount/1.0";
const TIMEOUT_MS: u64 = 20_000;
/// The profile can carry the photo as a data URL (up to 2 MB on the server).
const MAX_BYTES: usize = 3 * 1024 * 1024;
const GRANTS_PATH: &str = "/Users/orbyt/.accountkit";

/// Perfil de la cuenta, tal y como lo devuelve la API (sin contraseñas ni secretos).
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub email: String,
    pub email_verified: bool,
    pub email2fa: bool,
    pub has_pin: bool,
    pub has_totp: bool,
    pub erik_fire: bool,
    pub encrypted: bool,
    pub social: bool,
    pub dev: bool,
    pub craft_dev: String,
    pub keysign_blocked: bool,
    /// Fecha de la última sincronización con el servidor.
    pub synced: String,
}

impl Profile {
    fn from_user(u: &Json) -> Self {
        Self {
            id: u.text_of("ID"),
            name: one_line(&u.text_of("Nombre")),
            email: one_line(&u.text_of("Mail")),
            email_verified: u.truthy("emailVerified"),
            email2fa: u.truthy("email2fa"),
            has_pin: u.truthy("hasPin"),
            has_totp: u.truthy("hasTotp"),
            erik_fire: u.truthy("erikFire"),
            encrypted: u.truthy("dataEncrypted") || u.truthy("ee2ee"),
            social: u.truthy("isSocialAccount"),
            dev: u.truthy("isDev"),
            craft_dev: one_line(&u.text_of("craftDev")),
            keysign_blocked: u.truthy("keysignBlocked"),
            synced: now_string(),
        }
    }

    fn encode(&self) -> String {
        let b = |v: bool| if v { "1" } else { "0" };
        format!(
            "id={}\nname={}\nemail={}\nverified={}\nemail2fa={}\npin={}\ntotp={}\nfire={}\nenc={}\nsocial={}\ndev={}\ncraft_dev={}\nks_blocked={}\nsynced={}\n",
            one_line(&self.id),
            one_line(&self.name),
            one_line(&self.email),
            b(self.email_verified),
            b(self.email2fa),
            b(self.has_pin),
            b(self.has_totp),
            b(self.erik_fire),
            b(self.encrypted),
            b(self.social),
            b(self.dev),
            one_line(&self.craft_dev),
            b(self.keysign_blocked),
            one_line(&self.synced),
        )
    }

    fn decode(src: &str) -> Option<Self> {
        let mut p = Profile::default();
        for line in src.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let on = v == "1";
            match k {
                "id" => p.id = String::from(v),
                "name" => p.name = String::from(v),
                "email" => p.email = String::from(v),
                "verified" => p.email_verified = on,
                "email2fa" => p.email2fa = on,
                "pin" => p.has_pin = on,
                "totp" => p.has_totp = on,
                "fire" => p.erik_fire = on,
                "enc" => p.encrypted = on,
                "social" => p.social = on,
                "dev" => p.dev = on,
                "craft_dev" => p.craft_dev = String::from(v),
                "ks_blocked" => p.keysign_blocked = on,
                "synced" => p.synced = String::from(v),
                _ => {}
            }
        }
        if p.id.is_empty() && p.email.is_empty() {
            None
        } else {
            Some(p)
        }
    }

    /// Nombre corto para botones ("Continuar como Erik").
    pub fn first_name(&self) -> String {
        let n = self.name.trim();
        let first = n.split_whitespace().next().unwrap_or("");
        if first.is_empty() {
            String::from(self.email.split('@').next().unwrap_or("usuario"))
        } else {
            String::from(first)
        }
    }

    pub fn initial(&self) -> char {
        self.name
            .trim()
            .chars()
            .next()
            .or_else(|| self.email.chars().next())
            .map(|c| c.to_uppercase().next().unwrap_or(c))
            .unwrap_or('O')
    }

    /// Métodos de verificación en dos pasos activos, en texto.
    pub fn two_factor_summary(&self) -> String {
        let mut v: Vec<&str> = Vec::new();
        if self.email2fa {
            v.push("Correo");
        }
        if self.has_pin {
            v.push("PIN");
        }
        if self.has_totp {
            v.push("Autenticador");
        }
        if v.is_empty() {
            String::from("Desactivada")
        } else {
            format!("Activada · {}", v.join(", "))
        }
    }
}

fn one_line(s: &str) -> String {
    s.chars().filter(|c| *c != '\n' && *c != '\r').take(200).collect()
}

fn now_string() -> String {
    let d = rtc::read_datetime();
    format!("{:02}/{:02}/{} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute)
}

// ------------------------------------------------------------------------------- estado

/// Inicio de sesión a medias: falta la verificación en dos pasos.
#[derive(Clone, Debug)]
pub struct Pending2fa {
    pre2fa: String,
    pub methods: Vec<String>,
    pub name: String,
    pub email: String,
    pub email_sent: bool,
}

static PENDING: SpinLock<Option<Pending2fa>> = SpinLock::new(None);

pub fn pending_2fa() -> Option<Pending2fa> {
    PENDING.lock().clone()
}

pub fn cancel_2fa() {
    *PENDING.lock() = None;
}

/// Hay una sesión válida guardada.
pub fn signed_in() -> bool {
    !prefs::account_data().0.is_empty()
}

/// Perfil guardado (también cuando la sesión ha caducado, para mostrar quién era).
pub fn profile() -> Option<Profile> {
    let mut p = Profile::decode(&prefs::account_data().1)?;
    let synced = SYNCED.lock();
    if !synced.is_empty() {
        p.synced = synced.clone();
    }
    Some(p)
}

/// Hora de la última sincronización en esta sesión (no se escribe a disco cada minuto).
static SYNCED: SpinLock<String> = SpinLock::new(String::new());

/// Hay perfil pero la sesión ya no vale: hay que volver a poner la contraseña.
pub fn session_expired() -> bool {
    !signed_in() && profile().is_some()
}

pub fn method_label(m: &str) -> &'static str {
    match m {
        "email2fa" => "Correo",
        "pin" => "PIN de seguridad",
        "totp" => "App autenticadora",
        _ => "Código",
    }
}

// ------------------------------------------------------------------------------- red

struct ApiReply {
    status: u16,
    json: Json,
    cookies: Vec<(String, String)>,
}

impl ApiReply {
    fn error_text(&self) -> String {
        if let Some(e) = self.json.str_of("error") {
            let mut msg = String::from(e);
            if self.json.truthy("blockedByErikFire") {
                let place = self.json.text_of("direccion");
                if !place.is_empty() {
                    msg = format!("{} (inicio de sesión desde {}). Revisa tu correo.", msg, place);
                }
            }
            return msg;
        }
        match self.status {
            0 => String::from("Sin respuesta del servidor"),
            429 => String::from("Demasiados intentos. Espera unos minutos."),
            500..=599 => format!("OrbytAccount no está disponible ahora mismo (HTTP {})", self.status),
            s => format!("Respuesta inesperada del servidor (HTTP {})", s),
        }
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

fn network_check() -> Result<(), String> {
    if !prefs::is_network_allowed() {
        return Err(String::from("La red está desactivada (modo avión o Wi-Fi apagado)."));
    }
    if !net::is_ready() {
        return Err(String::from("No hay conexión a Internet."));
    }
    Ok(())
}

/// Petición a la API. `cookie` = (nombre, valor) que se manda en la cabecera `Cookie:`.
fn api(method: &str, path: &str, body: Option<&str>, cookie: Option<(&str, &str)>) -> Result<ApiReply, String> {
    network_check()?;
    let url = format!("{}{}", HOST, path);
    let mut headers = format!("User-Agent: {}\r\nAccept: application/json\r\n", USER_AGENT);
    if let Some((k, v)) = cookie {
        if !v.is_empty() {
            headers.push_str(&format!("Cookie: {}={}\r\n", k, v));
        }
    }
    if body.is_some() {
        headers.push_str("Content-Type: application/json\r\n");
    }
    let resp = net::http_request(method, &url, &headers, body.map(|b| b.as_bytes()), TIMEOUT_MS, MAX_BYTES)
        .map_err(|e| format!("No se pudo conectar con OrbytAccount: {}", e))?;
    let text = core::str::from_utf8(&resp.body).unwrap_or("");
    let json = json::parse(text).unwrap_or(Json::Obj(Vec::new()));
    let mut cookies = Vec::new();
    for (k, v) in &resp.headers {
        if k == "set-cookie" {
            let first = v.split(';').next().unwrap_or("");
            if let Some((name, val)) = first.split_once('=') {
                cookies.push((String::from(name.trim()), String::from(val.trim())));
            }
        }
    }
    Ok(ApiReply { status: resp.status_code, json, cookies })
}

pub enum LoginOutcome {
    SignedIn(Profile),
    Needs2fa(Pending2fa),
}

fn finish_session(reply: &ApiReply) -> Result<Profile, String> {
    let token = reply.cookie(SESSION_COOKIE).filter(|t| !t.is_empty()).map(String::from);
    let Some(token) = token else {
        return Err(String::from("El servidor no devolvió la sesión. Inténtalo de nuevo."));
    };
    let Some(user) = reply.json.get("user") else {
        return Err(String::from("Respuesta del servidor sin datos de usuario."));
    };
    let profile = Profile::from_user(user);
    let device = reply.json.text_of("deviceDocId");
    prefs::set_account_data(
        Some(&token),
        Some(&profile.encode()),
        if device.is_empty() { None } else { Some(&device) },
    );
    *PENDING.lock() = None;
    // Si había apps de otra cuenta, dejan de valer.
    retain_grants_for(&profile.id);
    LAST_SYNC_MS.store(timer::uptime_ms().max(1), Ordering::Relaxed);
    *SYNCED.lock() = profile.synced.clone();
    sync_photo(&profile.id, user);
    Ok(profile)
}

/// Inicia sesión con correo y contraseña.
pub fn login(email: &str, password: &str) -> Result<LoginOutcome, String> {
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        return Err(String::from("Escribe el correo de tu OrbytAccount."));
    }
    if password.is_empty() {
        return Err(String::from("Escribe tu contraseña."));
    }
    let device = prefs::account_data().2;
    let body = json::object(&[("email", email), ("password", password), ("deviceDocId", &device)]);
    let reply = api("POST", "/api/login", Some(&body), None)?;
    if reply.status != 200 && reply.status != 201 {
        return Err(reply.error_text());
    }
    if reply.json.truthy("requires2FA") {
        let methods: Vec<String> = reply
            .json
            .get("methods")
            .map(|m| m.as_array().iter().filter_map(|x| if let Json::Str(s) = x { Some(s.clone()) } else { None }).collect())
            .unwrap_or_default();
        let pre = reply.cookie(PRE2FA_COOKIE).unwrap_or("");
        if pre.is_empty() || methods.is_empty() {
            return Err(String::from("No se pudo iniciar la verificación en dos pasos."));
        }
        let user = reply.json.get("user");
        let pending = Pending2fa {
            pre2fa: String::from(pre),
            methods,
            name: user.map(|u| one_line(&u.text_of("Nombre"))).unwrap_or_default(),
            email: user.map(|u| one_line(&u.text_of("Mail"))).unwrap_or_else(|| String::from(email)),
            email_sent: false,
        };
        *PENDING.lock() = Some(pending.clone());
        return Ok(LoginOutcome::Needs2fa(pending));
    }
    finish_session(&reply).map(LoginOutcome::SignedIn)
}

/// Envía el código de verificación al correo (método `email2fa`).
pub fn send_email_code() -> Result<(), String> {
    let Some(p) = pending_2fa() else { return Err(String::from("La verificación ha caducado. Vuelve a iniciar sesión.")) };
    let reply = api("POST", "/api/verify-2fa", Some(r#"{"action":"send-email-2fa"}"#), Some((PRE2FA_COOKIE, &p.pre2fa)))?;
    if reply.status != 200 {
        if reply.status == 401 {
            *PENDING.lock() = None;
        }
        return Err(reply.error_text());
    }
    if let Some(cur) = PENDING.lock().as_mut() {
        cur.email_sent = true;
    }
    Ok(())
}

/// Completa el inicio de sesión con el código de 6 dígitos.
pub fn verify_2fa(method: &str, code: &str) -> Result<Profile, String> {
    let Some(p) = pending_2fa() else { return Err(String::from("La verificación ha caducado. Vuelve a iniciar sesión.")) };
    let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if code.len() != 6 {
        return Err(String::from("El código tiene 6 dígitos."));
    }
    let device = prefs::account_data().2;
    let body = json::object(&[("action", "verify-2fa"), ("method", method), ("code", &code), ("deviceDocId", &device)]);
    let reply = api("POST", "/api/verify-2fa", Some(&body), Some((PRE2FA_COOKIE, &p.pre2fa)))?;
    if reply.status != 200 {
        if reply.status == 401 && reply.json.str_of("error").is_some_and(|e| e.contains("expirada") || e.contains("no encontrada")) {
            *PENDING.lock() = None;
        }
        return Err(reply.error_text());
    }
    finish_session(&reply)
}

/// Vuelve a leer el perfil del servidor. Si la sesión ya no vale, la marca como caducada.
pub fn refresh() -> Result<Profile, String> {
    let (token, _, _) = prefs::account_data();
    if token.is_empty() {
        return Err(String::from("No hay ninguna sesión iniciada."));
    }
    LAST_SYNC_MS.store(timer::uptime_ms().max(1), Ordering::Relaxed);
    let reply = api("GET", "/api/profile", None, Some((SESSION_COOKIE, &token)))?;
    if reply.status == 200 && reply.json.truthy("authenticated") {
        if let Some(user) = reply.json.get("user") {
            let fresh = Profile::from_user(user);
            // Only rewrite prefs when something besides the sync time changed, so the
            // once-a-minute refresh does not keep marking the disk dirty.
            let changed = profile().map_or(true, |old| {
                let mut a = old;
                a.synced = fresh.synced.clone();
                a.encode() != fresh.encode()
            });
            if changed {
                prefs::set_account_data(None, Some(&fresh.encode()), None);
            }
            *SYNCED.lock() = fresh.synced.clone();
            sync_photo(&fresh.id, user);
            return Ok(fresh);
        }
    }
    if reply.status == 403 && reply.json.truthy("keysignBlocked") {
        prefs::set_account_data(Some(""), None, None);
        return Err(String::from(
            "Tu OrbytAccount ha sido bloqueada por detección de malware con KeySign.",
        ));
    }
    if reply.status == 200 || reply.status == 401 {
        // Sesión caducada o contraseña cambiada en otro sitio.
        prefs::set_account_data(Some(""), None, None);
        return Err(String::from("Tu sesión ha caducado. Vuelve a introducir la contraseña."));
    }
    Err(reply.error_text())
}

// ------------------------------------------------------------------------------- OrbytVerify

/// Página para crear una cuenta (en el móvil: el registro necesita Cloudflare Turnstile).
pub const REGISTER_URL: &str = "https://account.erikhub.com/";
const EV_COOKIE: &str = "erikaccount_ev";
/// Los códigos de OrbytVerify caducan a los 10 minutos en el servidor.
pub const QR_TTL_MS: u64 = 10 * 60 * 1000;

/// Inicio de sesión con el móvil: este equipo enseña un QR, el móvil (con la sesión ya
/// iniciada) lo confirma y este equipo recibe la sesión al consultar el código.
#[derive(Clone, Debug)]
pub struct QrLogin {
    pub code: String,
    /// Cookie firmada que demuestra que este equipo creó el código.
    ev: String,
    pub url: String,
    pub started_ms: u64,
}

pub enum QrPoll {
    Waiting,
    SignedIn(Profile),
    Expired,
    Failed(String),
}

/// Pide un código nuevo de OrbytVerify.
pub fn qr_start() -> Result<QrLogin, String> {
    let reply = api("POST", "/api/profile", Some(r#"{"action":"erikverify-create"}"#), None)?;
    if reply.status != 200 && reply.status != 201 {
        return Err(reply.error_text());
    }
    let code = reply.json.text_of("code");
    let ev = reply.cookie(EV_COOKIE).unwrap_or("").to_string();
    if code.is_empty() || ev.is_empty() {
        return Err(String::from("El servidor no devolvió un código válido."));
    }
    Ok(QrLogin {
        url: format!("{}?qrdevice={}", REGISTER_URL, code),
        code,
        ev,
        started_ms: timer::uptime_ms(),
    })
}

/// Consulta si el móvil ya ha confirmado el código.
pub fn qr_poll(q: &QrLogin) -> QrPoll {
    if timer::uptime_ms().saturating_sub(q.started_ms) > QR_TTL_MS {
        return QrPoll::Expired;
    }
    let path = format!("/api/profile?erikverifyCode={}", q.code);
    let reply = match api("GET", &path, None, Some((EV_COOKIE, &q.ev))) {
        Ok(r) => r,
        // Un fallo de red puntual no cancela nada: se vuelve a intentar.
        Err(_) => return QrPoll::Waiting,
    };
    match reply.status {
        404 | 410 => QrPoll::Expired,
        200 if reply.json.truthy("signedIn") => match finish_session(&reply) {
            Ok(p) => QrPoll::SignedIn(p),
            Err(e) => QrPoll::Failed(e),
        },
        200 => QrPoll::Waiting,
        _ => QrPoll::Failed(reply.error_text()),
    }
}

/// Cierra la sesión en el servidor (borra este dispositivo) y en el sistema.
pub fn logout() -> Result<(), String> {
    let (token, _, device) = prefs::account_data();
    let mut result = Ok(());
    if !token.is_empty() {
        let body = json::object(&[("action", "logout"), ("deviceDocId", &device)]);
        match api("POST", "/api/login", Some(&body), Some((SESSION_COOKIE, &token))) {
            Ok(r) if r.status == 200 => {}
            Ok(r) => result = Err(r.error_text()),
            Err(e) => result = Err(e),
        }
    }
    forget_local();
    result
}

/// Borra la cuenta de este ordenador sin hablar con el servidor.
pub fn forget_local() {
    prefs::set_account_data(Some(""), Some(""), Some(""));
    *PENDING.lock() = None;
    net::cookies::clear(Some("account.erikhub.com"));
    clear_grants();
    remove_photo();
    SYNCED.lock().clear();
}

// ------------------------------------------------------------------------------- foto

/// Copia local de la foto de perfil: se ve sin conexión y se actualiza con la red.
const PHOTO_PATH: &str = "/Users/orbyt/.orbytaccount_photo";
/// Huella de la foto guardada (cuenta + URL), para no volver a bajarla si no ha cambiado.
const PHOTO_KEY_PATH: &str = "/Users/orbyt/.orbytaccount_photo.key";
const PHOTO_MAX: usize = 2 * 1024 * 1024;
/// Lado del cuadrado que se guarda en memoria; cada tamaño de avatar se escala desde aquí.
const PHOTO_SIDE: u32 = 256;
/// Con red, el perfil (y la foto) se vuelve a leer cada minuto…
const SYNC_EVERY_MS: u64 = 60_000;
/// …pero solo cuando el usuario lleva unos segundos sin tocar nada: la red bloquea.
const SYNC_IDLE_MS: u64 = 3_000;

struct PhotoCache {
    loaded: bool,
    side: u32,
    rgba: Vec<u8>,
    /// Versiones ya escaladas, por diámetro.
    scaled: Vec<(u32, Vec<u8>)>,
}

static PHOTO: SpinLock<PhotoCache> = SpinLock::new(PhotoCache { loaded: false, side: 0, rgba: Vec::new(), scaled: Vec::new() });
static PHOTO_GEN: AtomicU32 = AtomicU32::new(0);
static LAST_SYNC_MS: AtomicU64 = AtomicU64::new(0);

fn photo_key(account_id: &str, url: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in account_id.bytes().chain([0u8]).chain(url.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}:{}", h, url.len())
}

/// Recorta al cuadrado central y lo deja en `PHOTO_SIDE` como mucho.
fn square_photo(w: u32, h: u32, rgba: &[u8]) -> (u32, Vec<u8>) {
    let side = w.min(h);
    let (ox, oy) = ((w - side) / 2, (h - side) / 2);
    let mut sq = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        let start = (((oy + y) * w + ox) * 4) as usize;
        sq.extend_from_slice(&rgba[start..start + (side * 4) as usize]);
    }
    if side > PHOTO_SIDE {
        (PHOTO_SIDE, resize_rgba_area(&sq, side, side, PHOTO_SIDE, PHOTO_SIDE))
    } else {
        (side, sq)
    }
}

fn set_cache(img: Option<(u32, Vec<u8>)>) {
    let mut c = PHOTO.lock();
    c.loaded = true;
    c.scaled.clear();
    match img {
        Some((side, rgba)) => {
            c.side = side;
            c.rgba = rgba;
        }
        None => {
            c.side = 0;
            c.rgba = Vec::new();
        }
    }
    PHOTO_GEN.fetch_add(1, Ordering::Relaxed);
}

fn ensure_loaded(c: &mut PhotoCache) {
    if c.loaded {
        return;
    }
    c.loaded = true;
    let Ok(bytes) = fs::read_file(PHOTO_PATH) else { return };
    if let Ok(img) = decode_image(&bytes) {
        if img.width > 0 && img.height > 0 {
            let (side, rgba) = square_photo(img.width, img.height, &img.rgba);
            c.side = side;
            c.rgba = rgba;
        }
    }
}

fn remove_photo() {
    let had = fs::exists(PHOTO_PATH) || fs::exists(PHOTO_KEY_PATH);
    let _ = fs::remove(PHOTO_PATH);
    let _ = fs::remove(PHOTO_KEY_PATH);
    if had {
        persist::mark_dirty();
    }
    set_cache(None);
}

/// Guarda la foto del perfil (`photoURL`: data URL o https) si ha cambiado.
fn sync_photo(account_id: &str, user: &Json) {
    let mut url = user.text_of("photoURL");
    if url.is_empty() {
        url = user.text_of("Foto");
    }
    let url = String::from(url.trim());
    if url.is_empty() {
        if fs::exists(PHOTO_PATH) {
            remove_photo();
        }
        return;
    }
    let key = photo_key(account_id, &url);
    if fs::exists(PHOTO_PATH) && fs::read_to_string(PHOTO_KEY_PATH).is_ok_and(|k| k.trim() == key) {
        return;
    }
    let bytes = if let Some(rest) = url.strip_prefix("data:image/") {
        match rest.split_once(";base64,") {
            Some((_, b64)) => crate::apps::shell::b64_decode(b64),
            None => return,
        }
    } else if url.starts_with("https://") {
        let headers = format!("User-Agent: {}\r\nAccept: image/*\r\n", USER_AGENT);
        match net::http_request("GET", &url, &headers, None, TIMEOUT_MS, PHOTO_MAX) {
            Ok(r) if r.status_code == 200 => r.body,
            // Sin red o error: se queda la copia que hubiera.
            _ => return,
        }
    } else {
        return;
    };
    if bytes.is_empty() || bytes.len() > PHOTO_MAX {
        return;
    }
    // Solo se guarda si es una imagen que el sistema sabe pintar.
    let Ok(img) = decode_image(&bytes) else { return };
    if img.width == 0 || img.height == 0 {
        return;
    }
    let _ = fs::mkdir("/Users/orbyt");
    if fs::write_file(PHOTO_PATH, &bytes).is_ok() {
        let _ = fs::write_file(PHOTO_KEY_PATH, key.as_bytes());
        persist::mark_dirty();
    }
    set_cache(Some(square_photo(img.width, img.height, &img.rgba)));
}

/// Hay foto de perfil guardada en el sistema.
pub fn has_photo() -> bool {
    let mut c = PHOTO.lock();
    ensure_loaded(&mut c);
    !c.rgba.is_empty()
}

/// Cambia cada vez que la foto cambia (para redibujar).
pub fn photo_generation() -> u32 {
    PHOTO_GEN.load(Ordering::Relaxed)
}

/// Pinta la foto recortada en círculo (centro `cx,cy`, radio `r`). false si no hay foto.
pub fn draw_photo(canvas: &mut Canvas, cx: i32, cy: i32, r: i32) -> bool {
    if r <= 0 {
        return false;
    }
    let mut c = PHOTO.lock();
    ensure_loaded(&mut c);
    if c.rgba.is_empty() {
        return false;
    }
    let d = (r * 2) as u32;
    if !c.scaled.iter().any(|(s, _)| *s == d) {
        let img = if d == c.side {
            c.rgba.clone()
        } else if d < c.side {
            resize_rgba_area(&c.rgba, c.side, c.side, d, d)
        } else {
            resize_rgba_smart(&c.rgba, c.side, c.side, d, d)
        };
        if c.scaled.len() >= 6 {
            c.scaled.remove(0);
        }
        c.scaled.push((d, img));
    }
    let Some((_, px)) = c.scaled.iter().find(|(s, _)| *s == d) else { return false };
    let r16 = (r as i64) * 16;
    for y in 0..d as i32 {
        let dy = (y as i64) * 16 + 8 - r16;
        for x in 0..d as i32 {
            let dx = (x as i64) * 16 + 8 - r16;
            let sd = isqrt_u64((dx * dx + dy * dy) as u64) as i64 - r16;
            let cov = if sd <= -8 {
                255
            } else if sd >= 8 {
                continue;
            } else {
                ((8 - sd) * 255 / 16) as u32
            };
            let i = ((y as u32 * d + x as u32) * 4) as usize;
            let a = (px[i + 3] as u32 * cov / 255) as u8;
            if a > 0 {
                canvas.blend_pixel(cx - r + x, cy - r + y, Color::rgb(px[i], px[i + 1], px[i + 2]), a);
            }
        }
    }
    true
}

/// Llamado desde el bucle del sistema: con red y sesión, relee el perfil cada minuto
/// cuando el usuario está inactivo. Devuelve true si hay que redibujar.
pub fn background_tick(idle_ms: u64) -> bool {
    if !signed_in() || idle_ms < SYNC_IDLE_MS {
        return false;
    }
    let now = timer::uptime_ms();
    let last = LAST_SYNC_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < SYNC_EVERY_MS {
        return false;
    }
    if !prefs::is_network_allowed() || !net::is_ready() {
        return false;
    }
    let gen = photo_generation();
    let before = prefs::account_data();
    let _ = refresh();
    photo_generation() != gen || prefs::account_data() != before
}

// ------------------------------------------------------------------------------- AccountKit

/// Una app que ha entrado con OrbytAccount.
#[derive(Clone, Debug)]
pub struct Grant {
    pub app_id: String,
    pub app_name: String,
    pub share_email: bool,
    pub account_id: String,
    pub since: String,
}

fn clean_field(s: &str) -> String {
    s.chars().filter(|c| *c != '|' && *c != '\n' && *c != '\r').take(80).collect()
}

fn load_grants() -> Vec<Grant> {
    let Ok(txt) = fs::read_to_string(GRANTS_PATH) else { return Vec::new() };
    txt.lines()
        .filter_map(|l| {
            let mut it = l.split('|');
            Some(Grant {
                app_id: String::from(it.next()?),
                app_name: String::from(it.next()?),
                share_email: it.next()? == "1",
                account_id: String::from(it.next()?),
                since: String::from(it.next().unwrap_or("")),
            })
        })
        .collect()
}

fn save_grants(list: &[Grant]) {
    let mut out = String::new();
    for g in list {
        out.push_str(&format!(
            "{}|{}|{}|{}|{}\n",
            clean_field(&g.app_id),
            clean_field(&g.app_name),
            if g.share_email { "1" } else { "0" },
            clean_field(&g.account_id),
            clean_field(&g.since)
        ));
    }
    let _ = fs::mkdir("/Users/orbyt");
    if list.is_empty() {
        let _ = fs::remove(GRANTS_PATH);
    } else {
        let _ = fs::write_file(GRANTS_PATH, out.as_bytes());
    }
    persist::mark_dirty();
}

/// Apps que usan la cuenta actual.
pub fn grants() -> Vec<Grant> {
    let Some(p) = profile() else { return Vec::new() };
    load_grants().into_iter().filter(|g| g.account_id == p.id).collect()
}

pub fn grant_for(app_id: &str) -> Option<Grant> {
    let id = crate::orp::sanitize_id(app_id);
    grants().into_iter().find(|g| g.app_id == id)
}

pub fn add_grant(app_id: &str, app_name: &str, share_email: bool) {
    let Some(p) = profile() else { return };
    let id = crate::orp::sanitize_id(app_id);
    let mut list: Vec<Grant> = load_grants().into_iter().filter(|g| g.app_id != id).collect();
    list.push(Grant {
        app_id: id,
        app_name: String::from(app_name.trim()),
        share_email,
        account_id: p.id,
        since: now_string(),
    });
    save_grants(&list);
}

pub fn revoke_grant(app_id: &str) {
    let id = crate::orp::sanitize_id(app_id);
    let list: Vec<Grant> = load_grants().into_iter().filter(|g| g.app_id != id).collect();
    save_grants(&list);
}

pub fn clear_grants() {
    if fs::exists(GRANTS_PATH) {
        save_grants(&[]);
    }
}

fn retain_grants_for(account_id: &str) {
    let all = load_grants();
    let keep: Vec<Grant> = all.iter().filter(|g| g.account_id == account_id).cloned().collect();
    if keep.len() != all.len() {
        save_grants(&keep);
    }
}

/// Identificador privado de la cuenta para una app: siempre el mismo para esa app, pero
/// distinto en cada app, así dos apps no pueden cruzar sus datos.
pub fn app_scoped_id(app_id: &str) -> String {
    let Some(p) = profile() else { return String::new() };
    let id = crate::orp::sanitize_id(app_id);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in "orbytaccount:".bytes().chain(p.id.bytes()).chain(":".bytes()).chain(id.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    format!("oa_{:016x}", h)
}

/// Hash estable de 64 bits (FNV-1a + SplitMix64) compartido con OrbytLauncher para descubrir
/// dispositivos con la misma OrbytAccount en la misma red Wi-Fi.
pub fn continuity_hash(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in "orbyt-continuity-v1:".bytes().chain(key.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Etiqueta anónima de continuidad para la OrbytAccount activa, o `None` si no hay sesión válida.
pub fn continuity_account_tag() -> Option<u64> {
    if !signed_in() {
        return None;
    }
    let p = profile()?;
    let id_t = p.id.trim();
    if !id_t.is_empty() {
        Some(continuity_hash(id_t))
    } else {
        let em = p.email.trim().to_ascii_lowercase();
        if em.is_empty() {
            None
        } else {
            Some(continuity_hash(&em))
        }
    }
}

/// Nombre corto del usuario de OrbytAccount para mostrar en la tarjeta del móvil.
pub fn continuity_user_name() -> String {
    match profile() {
        Some(p) if !p.name.trim().is_empty() => p.first_name(),
        Some(p) => p.email,
        None => String::new(),
    }
}

/// Resumen en texto para la Terminal.
pub fn status_lines() -> Vec<String> {
    let mut out = Vec::new();
    match profile() {
        None => out.push(String::from("OrbytAccount: sin sesión (Ajustes → OrbytAccount)")),
        Some(p) => {
            out.push(format!(
                "OrbytAccount: {} <{}>{}",
                p.name,
                p.email,
                if signed_in() { "" } else { " (sesión caducada)" }
            ));
            out.push(format!("  OrbytID: {}   Verificación en dos pasos: {}", p.id, p.two_factor_summary()));
            out.push(format!("  Última sincronización: {}", p.synced));
            let g = grants();
            if g.is_empty() {
                out.push(String::from("  AccountKit: ninguna app ha usado tu cuenta todavía"));
            } else {
                out.push(format!("  AccountKit: {} app(s)", g.len()));
                for gr in g {
                    out.push(format!(
                        "    · {} ({}) desde {} — correo {}",
                        gr.app_name,
                        gr.app_id,
                        gr.since,
                        if gr.share_email { "compartido" } else { "oculto" }
                    ));
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------- CoreVault E2EE Backup & Recovery

pub struct CloudVaultEntry {
    pub vault_id: String,
    pub computer_name: String,
    pub salt: String,
    pub iv: String,
    pub iterations: u32,
    pub ciphertext: String,
    pub fingerprint: String,
}

pub enum OnlineRecoveryOutcome {
    RecoveredKey(String),
    Needs2fa(Pending2fa),
}

fn push_json_str_pair(out: &mut String, first: bool, k: &str, v: &str) {
    if !first {
        out.push(',');
    }
    json::push_str(out, k);
    out.push(':');
    json::push_str(out, v);
}

fn build_corevault_save_body(
    vault_id: &str,
    computer_name: &str,
    enc: &orbyt_kernel::corevault::EncryptedAccountKey,
    account_password: &str,
) -> String {
    let mut out = String::from("{");
    push_json_str_pair(&mut out, true, "action", "corevault-save");
    push_json_str_pair(&mut out, false, "vaultId", vault_id);
    push_json_str_pair(&mut out, false, "computerName", computer_name);
    push_json_str_pair(&mut out, false, "salt", &enc.salt_hex);
    push_json_str_pair(&mut out, false, "iv", &enc.iv_hex);
    out.push(',');
    json::push_str(&mut out, "iterations");
    out.push_str(&format!(":{}", enc.iterations));
    push_json_str_pair(&mut out, false, "ciphertext", &enc.ciphertext_hex);
    out.push(',');
    json::push_str(&mut out, "version");
    out.push_str(&format!(":{}", enc.version));
    push_json_str_pair(&mut out, false, "keyFingerprint", &enc.fingerprint);
    if !account_password.is_empty() {
        push_json_str_pair(&mut out, false, "currentPassword", account_password);
    }
    out.push('}');
    out
}

/// Cifra localmente la clave CoreVault con la contraseña de OrbytAccount y la guarda en el servidor.
pub fn backup_corevault_key(recovery_key: &str, account_password: &str) -> Result<String, String> {
    if account_password.is_empty() {
        return Err(String::from("Escribe la contraseña de tu OrbytAccount para cifrar la clave."));
    }
    let (token, _, _) = prefs::account_data();
    if token.is_empty() {
        return Err(String::from("Inicia sesión en OrbytAccount para guardar la clave."));
    }
    let Some(prof) = profile() else {
        return Err(String::from("No hay un perfil de OrbytAccount cargado."));
    };
    let Some(vault_id) = orbyt_kernel::corevault::vault_id_hex() else {
        return Err(String::from("CoreVault no está activado."));
    };
    let computer = prefs::snapshot().computer_name;
    let enc = orbyt_kernel::corevault::encrypt_key_for_account(
        recovery_key,
        account_password,
        &prof.id,
        &vault_id,
    );
    let fp = enc.fingerprint.clone();
    let body = build_corevault_save_body(&vault_id, &computer, &enc, account_password);
    let reply = api("POST", "/api/profile", Some(&body), Some((SESSION_COOKIE, &token)))?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    orbyt_kernel::corevault::set_account_backup(true);
    prefs::set_corevault_state(recovery_key, true);
    Ok(fp)
}

fn fetch_and_decrypt_cloud_key(
    token: &str,
    user_id: &str,
    account_password: &str,
    vault_id_hex: &str,
) -> Result<String, String> {
    let reply = api("GET", "/api/profile?include=corevault", None, Some((SESSION_COOKIE, token)))?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    let arr = reply
        .json
        .get("corevaultKeys")
        .map(|v| v.as_array())
        .unwrap_or(&[]);
    if arr.is_empty() {
        return Err(String::from("Esta cuenta no tiene ninguna clave CoreVault guardada."));
    }
    let entries: Vec<CloudVaultEntry> = arr
        .iter()
        .map(|item| CloudVaultEntry {
            vault_id: item.text_of("vaultId"),
            computer_name: item.text_of("computerName"),
            salt: item.text_of("salt"),
            iv: item.text_of("iv"),
            iterations: item.text_of("iterations").parse::<u32>().unwrap_or(100_000),
            ciphertext: item.text_of("ciphertext"),
            fingerprint: item.text_of("keyFingerprint"),
        })
        .collect();

    let target = vault_id_hex.trim().to_ascii_lowercase();
    let mut matched_vault = false;
    for e in entries.iter().filter(|e| e.vault_id.eq_ignore_ascii_case(&target)) {
        matched_vault = true;
        if let Some(key) = orbyt_kernel::corevault::decrypt_key_from_account(
            account_password,
            user_id,
            &e.vault_id,
            &e.salt,
            &e.iv,
            e.iterations,
            &e.ciphertext,
        ) {
            return Ok(key);
        }
    }
    if matched_vault {
        return Err(String::from("No se pudo desencriptar la clave CoreVault con esa contraseña."));
    }
    for e in &entries {
        if let Some(key) = orbyt_kernel::corevault::decrypt_key_from_account(
            account_password,
            user_id,
            &e.vault_id,
            &e.salt,
            &e.iv,
            e.iterations,
            &e.ciphertext,
        ) {
            return Ok(key);
        }
    }
    Err(String::from("No hay clave guardada para este equipo CoreVault o la contraseña no coincide."))
}

/// Recuperación pre-arranque sin tocar las preferencias locales (el disco sigue bloqueado).
pub fn recover_corevault_start(
    email: &str,
    account_password: &str,
    vault_id_hex: &str,
) -> Result<OnlineRecoveryOutcome, String> {
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        return Err(String::from("Escribe el correo de tu OrbytAccount."));
    }
    if account_password.is_empty() {
        return Err(String::from("Escribe la contraseña de tu OrbytAccount."));
    }
    let body = json::object(&[("email", email), ("password", account_password)]);
    let reply = api("POST", "/api/login", Some(&body), None)?;
    if reply.status != 200 && reply.status != 201 {
        return Err(reply.error_text());
    }
    if reply.json.truthy("requires2FA") {
        let methods: Vec<String> = reply
            .json
            .get("methods")
            .map(|m| m.as_array().iter().filter_map(|x| if let Json::Str(s) = x { Some(s.clone()) } else { None }).collect())
            .unwrap_or_default();
        let pre = reply.cookie(PRE2FA_COOKIE).unwrap_or("");
        if pre.is_empty() || methods.is_empty() {
            return Err(String::from("No se pudo iniciar la verificación en dos pasos."));
        }
        let user = reply.json.get("user");
        return Ok(OnlineRecoveryOutcome::Needs2fa(Pending2fa {
            pre2fa: String::from(pre),
            methods,
            name: user.map(|u| one_line(&u.text_of("Nombre"))).unwrap_or_default(),
            email: user.map(|u| one_line(&u.text_of("Mail"))).unwrap_or_else(|| String::from(email)),
            email_sent: false,
        }));
    }
    let token = reply.cookie(SESSION_COOKIE).filter(|t| !t.is_empty()).ok_or_else(|| {
        String::from("El servidor no devolvió una sesión válida.")
    })?;
    let user_id = reply
        .json
        .get("user")
        .map(|u| u.text_of("ID"))
        .unwrap_or_default();
    if user_id.is_empty() {
        return Err(String::from("No se recibió el identificador de la cuenta."));
    }
    let key = fetch_and_decrypt_cloud_key(token, &user_id, account_password, vault_id_hex)?;
    Ok(OnlineRecoveryOutcome::RecoveredKey(key))
}

pub fn recover_corevault_send_email_code(p: &mut Pending2fa) -> Result<(), String> {
    let reply = api("POST", "/api/verify-2fa", Some(r#"{"action":"send-email-2fa"}"#), Some((PRE2FA_COOKIE, &p.pre2fa)))?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    p.email_sent = true;
    Ok(())
}

pub fn recover_corevault_verify_2fa(
    p: &Pending2fa,
    method: &str,
    code: &str,
    account_password: &str,
    vault_id_hex: &str,
) -> Result<String, String> {
    let clean_code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if clean_code.len() != 6 {
        return Err(String::from("El código tiene 6 dígitos."));
    }
    let body = json::object(&[("action", "verify-2fa"), ("method", method), ("code", &clean_code)]);
    let reply = api("POST", "/api/verify-2fa", Some(&body), Some((PRE2FA_COOKIE, &p.pre2fa)))?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    let token = reply.cookie(SESSION_COOKIE).filter(|t| !t.is_empty()).ok_or_else(|| {
        String::from("El servidor no devolvió una sesión válida.")
    })?;
    let user_id = reply
        .json
        .get("user")
        .map(|u| u.text_of("ID"))
        .unwrap_or_default();
    if user_id.is_empty() {
        return Err(String::from("No se recibió el identificador de la cuenta."));
    }
    fetch_and_decrypt_cloud_key(token, &user_id, account_password, vault_id_hex)
}

// ------------------------------------------------------------------------------- KeySign / Craft Developer

#[derive(Clone, Debug, Default)]
pub struct RemoteCertStatus {
    pub found: bool,
    pub cert_id: String,
    pub user_id: String,
    pub issuer: String,
    pub fingerprint: String,
    pub craft_developer: bool,
    pub status: String,
    pub blocked: bool,
    pub blocked_reason: String,
}

fn url_encode_param(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn parse_remote_cert(j: &Json) -> RemoteCertStatus {
    RemoteCertStatus {
        found: j.truthy("found"),
        cert_id: one_line(&j.text_of("certId")),
        user_id: one_line(&j.text_of("userId")),
        issuer: one_line(&j.text_of("issuer")),
        fingerprint: one_line(&j.text_of("fingerprint")),
        craft_developer: j.truthy("craftDeveloper"),
        status: one_line(&j.text_of("status")),
        blocked: j.truthy("blocked") || j.truthy("keysignBlocked"),
        blocked_reason: one_line(&j.text_of("blockedReason")),
    }
}

pub fn keysign_register_cert(cert_id: &str, fingerprint: &str, issuer: &str) -> Result<RemoteCertStatus, String> {
    let (token, _, _) = prefs::account_data();
    if token.is_empty() {
        return Err(String::from("Inicia sesión en tu OrbytAccount primero."));
    }
    let body = json::object(&[
        ("certId", cert_id),
        ("fingerprint", fingerprint),
        ("issuer", issuer),
    ]);
    let reply = api("POST", "/api/apps?action=keysign-register", Some(&body), Some((SESSION_COOKIE, &token)))?;
    if reply.status == 403 && (reply.json.truthy("blocked") || reply.json.truthy("keysignBlocked")) {
        return Err(reply.error_text());
    }
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    Ok(parse_remote_cert(&reply.json))
}

pub fn keysign_verify_cert(cert_id: &str, user_id: &str) -> Result<RemoteCertStatus, String> {
    let path = format!(
        "/api/apps?action=keysign-verify&certId={}&userId={}",
        url_encode_param(cert_id),
        url_encode_param(user_id),
    );
    let reply = api("GET", &path, None, None)?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    Ok(parse_remote_cert(&reply.json))
}

pub fn keysign_report_malware(cert_id: &str, app_id: &str, app_hash: &str, reason: &str) -> Result<bool, String> {
    let (token, _, _) = prefs::account_data();
    if token.is_empty() {
        return Err(String::from("Sin sesión de OrbytAccount activa."));
    }
    let body = json::object(&[
        ("certId", cert_id),
        ("appId", app_id),
        ("appHash", app_hash),
        ("reason", reason),
    ]);
    let reply = api("POST", "/api/apps?action=keysign-malware", Some(&body), Some((SESSION_COOKIE, &token)))?;
    if reply.status != 200 {
        return Err(reply.error_text());
    }
    Ok(reply.json.truthy("blocked"))
}

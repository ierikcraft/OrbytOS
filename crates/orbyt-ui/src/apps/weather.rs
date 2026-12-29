//! Tiempo: previsión meteorológica con Open-Meteo (sin clave de API).
//!
//! * Ciudades guardadas en `~/.weather_cities` (una por línea:
//!   `nombre|región|país|lat|lon`); la primera vez se elige una según el país del sistema.
//! * Búsqueda con la API de geocodificación de Open-Meteo.
//! * Estado actual, próximas 24 horas, 7 días y detalles (sensación, humedad,
//!   viento, amanecer/atardecer). °C / °F.
//! * Las peticiones van en un hilo; la vista se refresca cada 15 minutos.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_rounded_rect, fill_rounded_rect_vgradient};
use orbyt_gfx::{emoji, Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, net, thread, timer};

use crate::apps::{AppAction, AppContext};
use crate::json::{self, Json};
use crate::prefs;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};

const REFRESH_MS: u64 = 15 * 60 * 1000;
const SIDEBAR_W: i32 = 214;

#[derive(Clone, Debug, PartialEq)]
pub struct City {
    pub name: String,
    pub admin: String,
    pub country: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Default)]
struct Hour {
    label: String,
    temp: f64,
    code: i32,
    precip: i32,
    is_day: bool,
}

#[derive(Clone, Default)]
struct Day {
    label: String,
    code: i32,
    max: f64,
    min: f64,
    precip: i32,
}

#[derive(Clone, Default)]
struct Forecast {
    lat: f64,
    lon: f64,
    temp: f64,
    feels: f64,
    humidity: i32,
    wind: f64,
    code: i32,
    is_day: bool,
    hours: Vec<Hour>,
    days: Vec<Day>,
    sunrise: String,
    sunset: String,
}

struct Shared {
    forecast: Option<Forecast>,
    results: Vec<City>,
    status: String,
}

static SHARED: SpinLock<Shared> = SpinLock::new(Shared { forecast: None, results: Vec::new(), status: String::new() });
static GEN: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let mut g = SHARED.lock();
    let r = f(&mut g);
    drop(g);
    r
}

fn bump() {
    GEN.fetch_add(1, Ordering::AcqRel);
}

fn set_status(s: &str) {
    with_shared(|sh| sh.status = String::from(s));
    bump();
}

// ───────────────────────────── Códigos WMO ─────────────────────────────

fn code_emoji(code: i32, day: bool) -> char {
    match code {
        0 => {
            if day {
                '☀'
            } else {
                '🌙'
            }
        }
        1 | 2 => {
            if day {
                '⛅'
            } else {
                '☁'
            }
        }
        3 => '☁',
        45 | 48 => '🌫',
        51..=57 => '☂',
        61..=67 | 80..=82 => '🌧',
        71..=77 | 85 | 86 => '❄',
        95..=99 => '⛈',
        _ => '☁',
    }
}

fn code_text(code: i32) -> &'static str {
    match code {
        0 => "Despejado",
        1 => "Mayormente despejado",
        2 => "Parcialmente nublado",
        3 => "Nublado",
        45 | 48 => "Niebla",
        51 | 53 | 55 => "Llovizna",
        56 | 57 => "Llovizna helada",
        61 => "Lluvia débil",
        63 => "Lluvia",
        65 => "Lluvia intensa",
        66 | 67 => "Lluvia helada",
        71 => "Nevada débil",
        73 => "Nieve",
        75 => "Nevada intensa",
        77 => "Granizo fino",
        80 | 81 => "Chubascos",
        82 => "Chubascos fuertes",
        85 | 86 => "Chubascos de nieve",
        95 => "Tormenta",
        96 | 99 => "Tormenta con granizo",
        _ => "—",
    }
}

/// Colores (arriba, abajo) del fondo según el cielo.
fn sky(code: i32, day: bool) -> (Color, Color) {
    if !day {
        return (Color::rgb(14, 26, 54), Color::rgb(44, 60, 104));
    }
    match code {
        0 | 1 => (Color::rgb(56, 132, 222), Color::rgb(124, 192, 244)),
        2 | 3 | 45 | 48 => (Color::rgb(94, 114, 136), Color::rgb(150, 166, 184)),
        51..=67 | 80..=82 => (Color::rgb(58, 80, 104), Color::rgb(104, 126, 152)),
        71..=77 | 85 | 86 => (Color::rgb(120, 150, 184), Color::rgb(206, 222, 238)),
        95..=99 => (Color::rgb(40, 40, 66), Color::rgb(86, 90, 122)),
        _ => (Color::rgb(56, 132, 222), Color::rgb(124, 192, 244)),
    }
}

// ───────────────────────────── Ciudades ─────────────────────────────

fn cities_path() -> String {
    format!("{}/.weather_cities", fs::home_dir())
}

fn default_city() -> City {
    let c = prefs::country().to_ascii_lowercase();
    let (name, admin, country, lat, lon) = if c.contains("méxico") || c.contains("mexico") {
        ("Ciudad de México", "CDMX", "México", 19.4326, -99.1332)
    } else if c.contains("argentin") {
        ("Buenos Aires", "Buenos Aires", "Argentina", -34.6037, -58.3816)
    } else if c.contains("colombia") {
        ("Bogotá", "Bogotá D.C.", "Colombia", 4.711, -74.0721)
    } else if c.contains("chile") {
        ("Santiago", "Santiago", "Chile", -33.4489, -70.6693)
    } else if c.contains("united states") || c.contains("estados unidos") || c == "usa" || c == "us" {
        ("New York", "New York", "Estados Unidos", 40.7128, -74.006)
    } else if c.contains("united kingdom") || c.contains("reino unido") || c == "uk" {
        ("London", "England", "Reino Unido", 51.5072, -0.1276)
    } else if c.contains("andorra") {
        ("Andorra la Vella", "Andorra la Vella", "Andorra", 42.5063, 1.5218)
    } else if c.contains("france") || c.contains("francia") {
        ("Paris", "Île-de-France", "Francia", 48.8566, 2.3522)
    } else {
        ("Madrid", "Comunidad de Madrid", "España", 40.4168, -3.7038)
    };
    City { name: name.into(), admin: admin.into(), country: country.into(), lat, lon }
}

fn parse_f64(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let mut int = 0f64;
    let mut frac = 0f64;
    let mut scale = 1f64;
    let mut seen_dot = false;
    for ch in body.chars() {
        match ch {
            '0'..='9' => {
                let d = (ch as u8 - b'0') as f64;
                if seen_dot {
                    scale /= 10.0;
                    frac += d * scale;
                } else {
                    int = int * 10.0 + d;
                }
            }
            '.' if !seen_dot => seen_dot = true,
            _ => return None,
        }
    }
    let v = int + frac;
    Some(if neg { -v } else { v })
}

fn load_cities() -> Vec<City> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string(&cities_path()) {
        for line in text.lines() {
            let p: Vec<&str> = line.split('|').collect();
            if p.len() < 5 {
                continue;
            }
            if let (Some(lat), Some(lon)) = (parse_f64(p[3]), parse_f64(p[4])) {
                out.push(City { name: p[0].into(), admin: p[1].into(), country: p[2].into(), lat, lon });
            }
        }
    }
    if out.is_empty() {
        out.push(default_city());
    }
    out
}

fn save_cities(list: &[City]) {
    let mut s = String::new();
    for c in list {
        let clean = |t: &str| t.replace('|', " ").replace('\n', " ");
        s.push_str(&format!("{}|{}|{}|{:.4}|{:.4}\n", clean(&c.name), clean(&c.admin), clean(&c.country), c.lat, c.lon));
    }
    let _ = fs::write_file(&cities_path(), s.as_bytes());
}

// ───────────────────────────── Red ─────────────────────────────

fn fabs(v: f64) -> f64 {
    if v < 0.0 {
        -v
    } else {
        v
    }
}

fn net_ok() -> bool {
    prefs::is_network_allowed() && net::is_ready()
}

fn num(j: &Json, key: &str) -> f64 {
    match j.get(key) {
        Some(Json::Num(n)) => *n,
        _ => 0.0,
    }
}

fn arr<'a>(j: &'a Json, key: &str) -> &'a [Json] {
    j.get(key).map(|v| v.as_array()).unwrap_or(&[])
}

fn jnum(v: Option<&Json>) -> f64 {
    match v {
        Some(Json::Num(n)) => *n,
        _ => 0.0,
    }
}

fn jstr(v: Option<&Json>) -> String {
    match v {
        Some(Json::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Day of week (0 = lunes) of a `YYYY-MM-DD` date.
fn weekday(date: &str) -> usize {
    let p: Vec<i32> = date.get(..10).unwrap_or("").split('-').filter_map(|x| x.parse().ok()).collect();
    if p.len() < 3 {
        return 0;
    }
    let (mut y, mut m, d) = (p[0], p[1], p[2]);
    if m < 3 {
        m += 12;
        y -= 1;
    }
    // Zeller: 0 = sábado.
    let h = (d + (13 * (m + 1)) / 5 + y + y / 4 - y / 100 + y / 400).rem_euclid(7);
    ((h + 5) % 7) as usize
}

const DAYS: [&str; 7] = ["Lun", "Mar", "Mié", "Jue", "Vie", "Sáb", "Dom"];

fn fetch_forecast(lat: f64, lon: f64) {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
&current=temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m,is_day\
&hourly=temperature_2m,weather_code,precipitation_probability,is_day\
&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,precipitation_probability_max\
&timezone=auto&forecast_days=7",
        lat, lon
    );
    let resp = match net::http_get(&url, 15_000, 400_000) {
        Ok(r) if r.status_code == 200 => r,
        Ok(r) => {
            set_status(&format!("El servicio del tiempo respondió {}.", r.status_code));
            return;
        }
        Err(_) => {
            set_status("No se pudo conectar con el servicio del tiempo.");
            return;
        }
    };
    let text = String::from_utf8_lossy(&resp.body);
    let Some(root) = json::parse(&text) else {
        set_status("Respuesta del tiempo no válida.");
        return;
    };
    let mut f = Forecast { lat, lon, ..Default::default() };
    let now_time;
    if let Some(cur) = root.get("current") {
        f.temp = num(cur, "temperature_2m");
        f.feels = num(cur, "apparent_temperature");
        f.humidity = num(cur, "relative_humidity_2m") as i32;
        f.wind = num(cur, "wind_speed_10m");
        f.code = num(cur, "weather_code") as i32;
        f.is_day = num(cur, "is_day") != 0.0;
        now_time = cur.text_of("time");
    } else {
        now_time = String::new();
    }
    if let Some(h) = root.get("hourly") {
        let times = arr(h, "time");
        let temps = arr(h, "temperature_2m");
        let codes = arr(h, "weather_code");
        let pp = arr(h, "precipitation_probability");
        let days = arr(h, "is_day");
        let key = now_time.get(..13).unwrap_or("");
        let start = times.iter().position(|t| jstr(Some(t)).get(..13).unwrap_or("") >= key).unwrap_or(0);
        for i in start..(start + 24).min(times.len()) {
            let t = jstr(times.get(i));
            let label = if i == start { String::from("Ahora") } else { String::from(t.get(11..13).unwrap_or("")) };
            f.hours.push(Hour {
                label,
                temp: jnum(temps.get(i)),
                code: jnum(codes.get(i)) as i32,
                precip: jnum(pp.get(i)) as i32,
                is_day: jnum(days.get(i)) != 0.0,
            });
        }
    }
    if let Some(d) = root.get("daily") {
        let times = arr(d, "time");
        let codes = arr(d, "weather_code");
        let maxs = arr(d, "temperature_2m_max");
        let mins = arr(d, "temperature_2m_min");
        let pp = arr(d, "precipitation_probability_max");
        for i in 0..times.len().min(7) {
            let t = jstr(times.get(i));
            let label = if i == 0 { String::from("Hoy") } else { String::from(DAYS[weekday(&t)]) };
            f.days.push(Day {
                label,
                code: jnum(codes.get(i)) as i32,
                max: jnum(maxs.get(i)),
                min: jnum(mins.get(i)),
                precip: jnum(pp.get(i)) as i32,
            });
        }
        f.sunrise = String::from(jstr(arr(d, "sunrise").first()).get(11..16).unwrap_or("—"));
        f.sunset = String::from(jstr(arr(d, "sunset").first()).get(11..16).unwrap_or("—"));
    }
    with_shared(|s| {
        s.forecast = Some(f);
        s.status.clear();
    });
    bump();
}

fn geocode(query: String) {
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=6&language=es&format=json",
        net::http::url_encode(&query)
    );
    let resp = match net::http_get(&url, 12_000, 200_000) {
        Ok(r) if r.status_code == 200 => r,
        _ => {
            set_status("No se pudo buscar la ciudad.");
            return;
        }
    };
    let text = String::from_utf8_lossy(&resp.body);
    let mut out = Vec::new();
    if let Some(root) = json::parse(&text) {
        for r in arr(&root, "results") {
            out.push(City {
                name: r.text_of("name"),
                admin: r.text_of("admin1"),
                country: r.text_of("country"),
                lat: num(r, "latitude"),
                lon: num(r, "longitude"),
            });
        }
    }
    let empty = out.is_empty();
    with_shared(|s| {
        s.results = out;
        s.status = if empty { String::from("No se encontró ninguna ciudad.") } else { String::new() };
    });
    bump();
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    let ok = thread::spawn(name, move || {
        f();
        BUSY.store(false, Ordering::Release);
        bump();
    })
    .is_ok();
    if !ok {
        BUSY.store(false, Ordering::Release);
    }
    bump();
}

// ───────────────────────────── App ─────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Search,
    Result(usize),
    City(usize),
    Remove(usize),
    Units(bool),
    Refresh,
}

pub struct WeatherApp {
    cities: Vec<City>,
    selected: usize,
    query: String,
    search_focus: bool,
    last_fetch_ms: u64,
    fetched_for: Option<(f64, f64)>,
    seen_gen: u32,
    hover: Option<Hit>,
    hits: RefCell<Vec<(Rect, Hit)>>,
}

impl WeatherApp {
    pub fn new() -> Self {
        let cities = load_cities();
        let mut app = WeatherApp {
            cities,
            selected: 0,
            query: String::new(),
            search_focus: false,
            last_fetch_ms: 0,
            fetched_for: None,
            seen_gen: u32::MAX,
            hover: None,
            hits: RefCell::new(Vec::new()),
        };
        app.refresh(false);
        app
    }

    fn fahrenheit() -> bool {
        prefs::a11y().weather_fahrenheit
    }

    fn deg(v: f64) -> String {
        let v = if Self::fahrenheit() { v * 9.0 / 5.0 + 32.0 } else { v };
        let s = format!("{:.0}°", v);
        if s == "-0°" {
            String::from("0°")
        } else {
            s
        }
    }

    fn refresh(&mut self, force: bool) {
        let Some(c) = self.cities.get(self.selected).cloned() else { return };
        let now = timer::uptime_ms();
        let same = self.fetched_for == Some((c.lat, c.lon));
        if !force && same && self.last_fetch_ms != 0 && now.saturating_sub(self.last_fetch_ms) < REFRESH_MS {
            return;
        }
        if !net_ok() {
            set_status("Sin conexión a Internet.");
            return;
        }
        if BUSY.load(Ordering::Acquire) {
            return;
        }
        self.last_fetch_ms = now;
        self.fetched_for = Some((c.lat, c.lon));
        if !same {
            with_shared(|s| s.forecast = None);
        }
        set_status("Cargando…");
        spawn("weather", move || fetch_forecast(c.lat, c.lon));
    }

    pub fn tick(&mut self) -> bool {
        let now = timer::uptime_ms();
        let need = self.last_fetch_ms == 0 || now.saturating_sub(self.last_fetch_ms) >= REFRESH_MS;
        if need && net_ok() && !BUSY.load(Ordering::Acquire) {
            self.refresh(true);
        }
        let g = GEN.load(Ordering::Acquire);
        let changed = g != self.seen_gen;
        self.seen_gen = g;
        changed
    }

    fn select(&mut self, i: usize) {
        if i < self.cities.len() && i != self.selected {
            self.selected = i;
            self.refresh(true);
        }
    }

    fn add_city(&mut self, c: City) {
        if let Some(i) = self.cities.iter().position(|x| fabs(x.lat - c.lat) < 0.01 && fabs(x.lon - c.lon) < 0.01) {
            self.select(i);
        } else {
            self.cities.push(c);
            save_cities(&self.cities);
            let i = self.cities.len() - 1;
            self.select(i);
        }
        self.query.clear();
        self.search_focus = false;
        with_shared(|s| s.results.clear());
        bump();
    }

    fn search(&mut self) {
        let q = String::from(self.query.trim());
        if q.chars().count() < 2 {
            return;
        }
        if !net_ok() {
            set_status("Sin conexión a Internet.");
            return;
        }
        set_status("Buscando…");
        spawn("weather-geo", move || geocode(q));
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        let (forecast, results, status) = with_shared(|s| (s.forecast.clone(), s.results.clone(), s.status.clone()));
        // Ignore a forecast that belongs to the previously selected city.
        let forecast = forecast.filter(|f| {
            self.cities.get(self.selected).map(|c| fabs(c.lat - f.lat) < 0.001 && fabs(c.lon - f.lon) < 0.001).unwrap_or(false)
        });

        // ── Barra lateral ──
        let sb = Rect::new(rect.x, rect.y, SIDEBAR_W.min(rect.w / 2), rect.h);
        canvas.fill_rect(sb.x, sb.y, sb.w, sb.h, theme.sidebar_bg);
        canvas.fill_rect(sb.right() - 1, sb.y, 1, sb.h, theme.divider);
        let in_r = Rect::new(sb.x + 12, sb.y + 12, sb.w - 24, 30);
        widgets::draw_input(canvas, in_r, &self.query, "Buscar ciudad…", self.search_focus, ctx.cursor_blink_on, false, theme);
        hits.push((in_r, Hit::Search));

        let mut y = in_r.bottom() + 12;
        if !results.is_empty() {
            draw_text(canvas, sb.x + 14, y, "Resultados", FontStyle::Ui12, theme.text_muted);
            y += 20;
            for (i, c) in results.iter().enumerate() {
                let r = Rect::new(sb.x + 6, y, sb.w - 12, 44);
                if self.hover == Some(Hit::Result(i)) {
                    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.surface_hover);
                }
                draw_text_clipped(canvas, r.x + 10, r.y + 6, r.w - 20, &c.name, FontStyle::Ui14Bold, theme.text_primary);
                let sub = if c.admin.is_empty() { c.country.clone() } else { format!("{}, {}", c.admin, c.country) };
                draw_text_clipped(canvas, r.x + 10, r.y + 25, r.w - 20, &sub, FontStyle::Ui12, theme.text_secondary);
                hits.push((r, Hit::Result(i)));
                y += 46;
            }
            canvas.fill_rect(sb.x + 12, y + 4, sb.w - 24, 1, theme.divider);
            y += 12;
        }
        draw_text(canvas, sb.x + 14, y, "Mis ciudades", FontStyle::Ui12, theme.text_muted);
        y += 20;
        for (i, c) in self.cities.iter().enumerate() {
            if y + 48 > sb.bottom() {
                break;
            }
            let r = Rect::new(sb.x + 6, y, sb.w - 12, 48);
            if i == self.selected {
                crate::liquidkit::select(canvas, "weather.cities", i as u64, orbyt_gfx::Rect::new(r.x, r.y, r.w, r.h), 9, theme.accent.with_alpha(52));
            } else if self.hover == Some(Hit::City(i)) {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 9, theme.surface_hover);
            }
            draw_text_clipped(canvas, r.x + 10, r.y + 7, r.w - 44, &c.name, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, r.x + 10, r.y + 27, r.w - 44, &c.country, FontStyle::Ui12, theme.text_secondary);
            hits.push((r, Hit::City(i)));
            if self.cities.len() > 1 {
                let xr = Rect::new(r.right() - 28, r.y + 14, 20, 20);
                let col = if self.hover == Some(Hit::Remove(i)) { theme.text_primary } else { theme.text_muted };
                draw_text(canvas, xr.x + 5, xr.y + 2, "×", FontStyle::Ui14, col);
                hits.push((xr, Hit::Remove(i)));
            }
            y += 52;
        }

        // ── Panel principal ──
        let m = Rect::new(sb.right(), rect.y, rect.w - sb.w, rect.h);
        let (code, day) = forecast.as_ref().map(|f| (f.code, f.is_day)).unwrap_or((0, true));
        let (top, bot) = sky(code, day);
        fill_rounded_rect_vgradient(canvas, m.x, m.y, m.w, m.h, 0, top, bot);
        let white = Color::rgb(255, 255, 255);
        let soft = Color::rgba(255, 255, 255, 200);
        let glass = Color::rgba(255, 255, 255, 34);

        // Unidades y actualizar (arriba a la derecha).
        let seg = Rect::new(m.right() - 112, m.y + 14, 96, 26);
        widgets::draw_segmented(canvas, seg, &["°C", "°F"], if Self::fahrenheit() { 1 } else { 0 }, theme);
        hits.push((Rect::new(seg.x, seg.y, seg.w / 2, seg.h), Hit::Units(false)));
        hits.push((Rect::new(seg.x + seg.w / 2, seg.y, seg.w / 2, seg.h), Hit::Units(true)));
        let rf = Rect::new(seg.x - 96, seg.y, 88, 26);
        widgets::draw_button(canvas, rf, "Actualizar", ButtonStyle::Ghost, self.hover == Some(Hit::Refresh), theme);
        hits.push((rf, Hit::Refresh));

        let city = self.cities.get(self.selected);
        let px = m.x + 28;
        if let Some(c) = city {
            draw_text_clipped(canvas, px, m.y + 18, m.w - 260, &c.name, FontStyle::Display32, white);
            let sub = if c.admin.is_empty() { c.country.clone() } else { format!("{}, {}", c.admin, c.country) };
            draw_text_clipped(canvas, px, m.y + 58, m.w - 260, &sub, FontStyle::Ui14, soft);
        }

        let Some(f) = forecast else {
            let msg = if status.is_empty() { "Cargando…" } else { status.as_str() };
            let (tw, _) = measure_text(msg, FontStyle::Ui14);
            draw_text(canvas, m.x + (m.w - tw) / 2, m.y + m.h / 2, msg, FontStyle::Ui14, white);
            return;
        };

        // Temperatura actual.
        let t = Self::deg(f.temp);
        draw_text(canvas, px, m.y + 84, &t, FontStyle::Hero56, white);
        let (tw, _) = measure_text(&t, FontStyle::Hero56);
        emoji::draw(canvas, px + tw + 18, m.y + 88, 56, code_emoji(f.code, f.is_day));
        let line = match f.days.first() {
            Some(d) => format!("{}  ·  Máx {}  Mín {}", code_text(f.code), Self::deg(d.max), Self::deg(d.min)),
            None => String::from(code_text(f.code)),
        };
        draw_text_clipped(canvas, px, m.y + 152, m.w - 56, &line, FontStyle::Ui14Bold, white);
        if !status.is_empty() {
            draw_text_clipped(canvas, px, m.y + 172, m.w - 56, &status, FontStyle::Ui12, soft);
        }

        // Próximas horas.
        let hr = Rect::new(m.x + 20, m.y + 194, m.w - 40, 100);
        fill_rounded_rect(canvas, hr.x, hr.y, hr.w, hr.h, 14, glass);
        let n = ((hr.w - 16) / 58).clamp(1, 24) as usize;
        let cw = (hr.w - 16) / n as i32;
        for (i, h) in f.hours.iter().take(n).enumerate() {
            let cx = hr.x + 8 + i as i32 * cw + cw / 2;
            let (lw, _) = measure_text(&h.label, FontStyle::Ui12);
            draw_text(canvas, cx - lw / 2, hr.y + 10, &h.label, FontStyle::Ui12, soft);
            emoji::draw(canvas, cx - 13, hr.y + 32, 26, code_emoji(h.code, h.is_day));
            let tt = Self::deg(h.temp);
            let (ttw, _) = measure_text(&tt, FontStyle::Ui14Bold);
            draw_text(canvas, cx - ttw / 2, hr.y + 64, &tt, FontStyle::Ui14Bold, white);
            if h.precip >= 20 {
                let p = format!("{}%", h.precip);
                let (pw, _) = measure_text(&p, FontStyle::Ui12);
                draw_text(canvas, cx - pw / 2, hr.y + 82, &p, FontStyle::Ui12, Color::rgb(170, 220, 255));
            }
        }

        // 7 días (izquierda) y detalles (derecha).
        let by = hr.bottom() + 12;
        let bh = (m.bottom() - 16 - by).max(60);
        let lw = ((m.w - 52) * 56 / 100).max(200);
        let dr = Rect::new(m.x + 20, by, lw, bh);
        fill_rounded_rect(canvas, dr.x, dr.y, dr.w, dr.h, 14, glass);
        draw_text(canvas, dr.x + 14, dr.y + 10, "PREVISIÓN DE 7 DÍAS", FontStyle::Ui12, soft);
        let row_h = ((dr.h - 34) / 7).clamp(18, 34);
        let (gmin, gmax) = f.days.iter().fold((f64::MAX, f64::MIN), |(a, b), d| (a.min(d.min), b.max(d.max)));
        let span = (gmax - gmin).max(1.0);
        for (i, d) in f.days.iter().enumerate() {
            let ry = dr.y + 30 + i as i32 * row_h;
            if ry + row_h > dr.bottom() + 2 {
                break;
            }
            let mid = ry + row_h / 2;
            draw_text(canvas, dr.x + 14, mid - 8, &d.label, FontStyle::Ui14Bold, white);
            emoji::draw(canvas, dr.x + 62, mid - 10, 20, code_emoji(d.code, true));
            if d.precip >= 20 {
                draw_text(canvas, dr.x + 88, mid - 7, &format!("{}%", d.precip), FontStyle::Ui12, Color::rgb(170, 220, 255));
            }
            let lo = Self::deg(d.min);
            let hi = Self::deg(d.max);
            let bar_x = dr.x + 160;
            let bar_w = (dr.w - 160 - 56).max(20);
            draw_text(canvas, bar_x - 40, mid - 8, &lo, FontStyle::Ui14, soft);
            draw_text(canvas, bar_x + bar_w + 10, mid - 8, &hi, FontStyle::Ui14Bold, white);
            fill_rounded_rect(canvas, bar_x, mid - 2, bar_w, 5, 2, Color::rgba(255, 255, 255, 50));
            let a = ((d.min - gmin) / span * bar_w as f64) as i32;
            let b = ((d.max - gmin) / span * bar_w as f64) as i32;
            fill_rounded_rect_vgradient(
                canvas,
                bar_x + a,
                mid - 2,
                (b - a).max(5),
                5,
                2,
                Color::rgb(120, 210, 255),
                Color::rgb(255, 196, 90),
            );
        }

        let gx = dr.right() + 12;
        let gw = m.right() - 20 - gx;
        let cell_w = (gw - 10) / 2;
        let cell_h = (bh - 10) / 2;
        let details: [(char, &str, String); 4] = [
            ('☀', "SENSACIÓN", Self::deg(f.feels)),
            ('💧', "HUMEDAD", format!("{}%", f.humidity)),
            ('💨', "VIENTO", format!("{:.0} km/h", f.wind)),
            ('🌅', "SOL", format!("{} – {}", f.sunrise, f.sunset)),
        ];
        for (i, (e, label, val)) in details.iter().enumerate() {
            let cx = gx + (i as i32 % 2) * (cell_w + 10);
            let cy = by + (i as i32 / 2) * (cell_h + 10);
            fill_rounded_rect(canvas, cx, cy, cell_w, cell_h, 14, glass);
            emoji::draw(canvas, cx + 12, cy + 10, 18, *e);
            draw_text_clipped(canvas, cx + 36, cy + 12, cell_w - 44, label, FontStyle::Ui12, soft);
            let style = if measure_text(val, FontStyle::Display32).0 <= cell_w - 24 { FontStyle::Display32 } else { FontStyle::Ui14Bold };
            draw_text_clipped(canvas, cx + 12, cy + cell_h / 2, cell_w - 24, val, style, white);
        }
    }

    fn hit_at(&self, mx: i32, my: i32) -> Option<Hit> {
        self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|(_, h)| *h)
    }

    pub fn on_mouse_move(&mut self, mx: i32, my: i32) -> bool {
        let h = self.hit_at(mx, my);
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        let hit = self.hit_at(mx, my);
        self.search_focus = hit == Some(Hit::Search);
        match hit {
            Some(Hit::Result(i)) => {
                if let Some(c) = with_shared(|s| s.results.get(i).cloned()) {
                    self.add_city(c);
                }
            }
            Some(Hit::City(i)) => self.select(i),
            Some(Hit::Remove(i)) => {
                if self.cities.len() > 1 && i < self.cities.len() {
                    self.cities.remove(i);
                    save_cities(&self.cities);
                    if self.selected >= self.cities.len() || self.selected == i {
                        self.selected = 0;
                        self.refresh(true);
                    } else if self.selected > i {
                        self.selected -= 1;
                    }
                }
            }
            Some(Hit::Units(fahr)) => prefs::update_a11y(|a| a.weather_fahrenheit = fahr),
            Some(Hit::Refresh) => self.refresh(true),
            _ => {}
        }
        bump();
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed || !self.search_focus {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Enter => self.search(),
            KeyCode::Escape => {
                self.query.clear();
                self.search_focus = false;
                with_shared(|s| s.results.clear());
            }
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.query.chars().count() < 48 => {
                self.query.push(c)
            }
            _ => {}
        }
        bump();
        AppAction::None
    }

    pub fn on_scroll(&mut self, _delta: i32) {}
}

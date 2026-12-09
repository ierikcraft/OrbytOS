//! `.orp` / `.orbytpackage` application bundle format, `/Applications` registry,
//! official OrbytOS catalog, and standalone `OrpRunnerApp` runtime window.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_app_icon, draw_app_icon_24, draw_app_icon_64, draw_camera_icon, draw_orp_default_icon,
    AppIconKind,
};
use orbyt_gfx::png::{decode_png, encode_png_rgba};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{net, persist};

use crate::apps::{craft, dolphin, oreo, AppAction};
use crate::orbytscript::{AppWindowInfo, OrbytRuntime};
use crate::prefs;
use crate::theme::Theme;

pub const APPS_DIR: &str = "/Applications";

pub fn is_orp_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".orp") || lower.ends_with(".orbytpackage")
}

pub fn sanitize_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else if ch == ' ' && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.is_empty() {
        String::from("mi_app")
    } else {
        out
    }
}

#[derive(Clone)]
pub struct OrpPackage {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub category: String,
    pub description: String,
    pub entry: String,
    pub native: bool,
    pub icon_png: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl OrpPackage {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: sanitize_id(id),
            name: String::from(name),
            version: String::from("1.0.0"),
            author: String::from("OrbytOS"),
            category: String::from("Utilidades"),
            description: String::from("Aplicación creada para OrbytOS"),
            entry: String::from("main.orb"),
            native: false,
            icon_png: String::from("assets/icon.png"),
            files: BTreeMap::new(),
        }
    }
}

pub fn encode_orp(pkg: &OrpPackage) -> Vec<u8> {
    let mut out = Vec::new();
    let header = format!(
        "ORBPKG1\nid={}\nname={}\nversion={}\nauthor={}\ncategory={}\ndescription={}\nentry={}\nnative={}\nicon={}\nFILES={}\n",
        sanitize_id(&pkg.id),
        pkg.name.replace('\n', " "),
        pkg.version.replace('\n', " "),
        pkg.author.replace('\n', " "),
        pkg.category.replace('\n', " "),
        pkg.description.replace('\n', " "),
        pkg.entry.replace('\n', " "),
        if pkg.native { "true" } else { "false" },
        pkg.icon_png.replace('\n', " "),
        pkg.files.len()
    );
    out.extend_from_slice(header.as_bytes());
    for (path, bytes) in &pkg.files {
        let fh = format!("FILE {} {}\n", path, bytes.len());
        out.extend_from_slice(fh.as_bytes());
        out.extend_from_slice(bytes);
        out.push(b'\n');
    }
    out
}

pub fn decode_orp(data: &[u8]) -> Result<OrpPackage, &'static str> {
    if !data.starts_with(b"ORBPKG1\n") {
        return Err("Formato .orp / .orbytpackage invalido");
    }
    let mut pos = b"ORBPKG1\n".len();

    let read_line = |buf: &[u8], p: &mut usize| -> Option<String> {
        if *p >= buf.len() {
            return None;
        }
        let rel = buf[*p..].iter().position(|&b| b == b'\n')?;
        let line = core::str::from_utf8(&buf[*p..*p + rel]).ok()?;
        *p += rel + 1;
        Some(String::from(line.trim_end_matches('\r')))
    };

    let mut pkg = OrpPackage::new("app", "Orbyt App");
    let mut file_count = 0usize;

    while let Some(line) = read_line(data, &mut pos) {
        if let Some(rest) = line.strip_prefix("FILES=") {
            file_count = rest.parse::<usize>().unwrap_or(0);
            break;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "id" => pkg.id = sanitize_id(v),
                "name" => pkg.name = String::from(v),
                "version" => pkg.version = String::from(v),
                "author" => pkg.author = String::from(v),
                "category" => pkg.category = String::from(v),
                "description" => pkg.description = String::from(v),
                "entry" => pkg.entry = String::from(v),
                "native" => pkg.native = v.eq_ignore_ascii_case("true"),
                "icon" => pkg.icon_png = String::from(v),
                _ => {}
            }
        }
    }

    if file_count > 128 {
        return Err("Demasiados archivos en paquete .orp");
    }
    for _ in 0..file_count {
        let header = read_line(data, &mut pos).ok_or("Tabla FILE truncada en .orp")?;
        let rest = header.strip_prefix("FILE ").ok_or("Entrada FILE invalida en .orp")?;
        let (path, len_s) = rest.rsplit_once(' ').ok_or("Tamano FILE faltante en .orp")?;
        let len = len_s.parse::<usize>().map_err(|_| "Tamano FILE invalido")?;
        if pos + len > data.len() {
            return Err("Contenido de archivo truncado en .orp");
        }
        pkg.files
            .insert(String::from(path), data[pos..pos + len].to_vec());
        pos += len;
        if pos < data.len() && data[pos] == b'\n' {
            pos += 1;
        }
    }

    Ok(pkg)
}

// ───────────────────────────── Registry ─────────────────────────────

#[derive(Clone)]
pub struct InstalledOrp {
    pub slot: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub pkg_path: String,
    pub icon_24: Option<Vec<u8>>,
    pub icon_48: Option<Vec<u8>>,
    pub icon_64: Option<Vec<u8>>,
}

static REGISTRY: SpinLock<Vec<InstalledOrp>> = SpinLock::new(Vec::new());

fn id_hash(id: &str) -> u32 {
    let mut h = 2166136261u32;
    for b in id.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

pub fn rescan_applications() {
    let _ = fs::mkdir(APPS_DIR);
    let entries = fs::list_dir(APPS_DIR).unwrap_or_default();
    let mut found = Vec::new();
    let mut has_dolphin = false;
    let mut has_craft = false;
    let mut has_oreo = false;

    for e in entries {
        if e.is_dir || !is_orp_filename(&e.name) {
            continue;
        }
        let full = format!("{}/{}", APPS_DIR, e.name);
        let Ok(bytes) = fs::read_file(&full) else { continue };
        let Ok(pkg) = decode_orp(&bytes) else { continue };

        if pkg.native && pkg.id == "dolphin" {
            has_dolphin = true;
            continue;
        }
        if pkg.native && pkg.id == "craft" {
            has_craft = true;
            continue;
        }
        if pkg.native && pkg.id == "oreo" {
            has_oreo = true;
            continue;
        }

        let (i24, i48, i64) = if let Some(icon_bytes) = pkg.files.get(&pkg.icon_png) {
            if let Ok(dec) = decode_png(icon_bytes) {
                (
                    Some(orbyt_gfx::image::resize_rgba_smart(&dec.rgba, dec.width, dec.height, 24, 24)),
                    Some(orbyt_gfx::image::resize_rgba_smart(&dec.rgba, dec.width, dec.height, 48, 48)),
                    Some(orbyt_gfx::image::resize_rgba_smart(&dec.rgba, dec.width, dec.height, 64, 64)),
                )
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };

        found.push(InstalledOrp {
            slot: id_hash(&pkg.id),
            id: pkg.id,
            name: pkg.name,
            version: pkg.version,
            category: pkg.category,
            pkg_path: full,
            icon_24: i24,
            icon_48: i48,
            icon_64: i64,
        });
    }

    dolphin::set_installed(has_dolphin);
    craft::set_installed(has_craft);
    oreo::set_installed(has_oreo);
    *REGISTRY.lock() = found;
}

pub fn installed_apps() -> Vec<InstalledOrp> {
    REGISTRY.lock().clone()
}

pub fn find_by_slot(slot: u32) -> Option<InstalledOrp> {
    REGISTRY.lock().iter().find(|a| a.slot == slot).cloned()
}

/// True si la app Cámara (paquete `camera`) está instalada; CameraKit depende de ella.
pub fn camera_installed() -> bool {
    REGISTRY.lock().iter().any(|a| a.id == "camera")
}

/// Error que devuelve CameraKit cuando la app Cámara no está instalada.
pub const CAMERAKIT_NO_CAMERA: &str =
    "CameraKit no disponible: la app Cámara no está instalada. Reinstálala desde Dolphin para usar la cámara.";

pub fn find_by_id(id: &str) -> Option<InstalledOrp> {
    let clean = sanitize_id(id);
    REGISTRY
        .lock()
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(&clean) || a.name.eq_ignore_ascii_case(id.trim()))
        .cloned()
}

pub fn draw_installed_icon(canvas: &mut Canvas, slot: u32, x: i32, y: i32, size: i32) {
    if let Some(app) = find_by_slot(slot) {
        if app.id == "camera" {
            draw_camera_icon(canvas, x, y, size);
            return;
        }
        let data = match size {
            24 => app.icon_24.as_deref(),
            48 => app.icon_48.as_deref(),
            _ => app.icon_64.as_deref(),
        };
        if let Some(rgba) = data {
            canvas.blit_rgba(x, y, size, size, rgba);
            return;
        }
        draw_orp_default_icon(canvas, x, y, size);
        return;
    }
    let _ = (draw_app_icon, draw_app_icon_24, draw_app_icon_64, AppIconKind::Dolphin);
    draw_orp_default_icon(canvas, x, y, size);
}

/// Validates and installs raw `.orp` / `.orbytpackage` bytes into `/Applications/<id>.orp`.
/// Returns `(installed_path, pkg, is_native_dolphin)`.
pub fn install_orp_bytes(bytes: &[u8]) -> Result<(String, OrpPackage, bool), &'static str> {
    let pkg = decode_orp(bytes)?;
    let _ = fs::mkdir(APPS_DIR);
    let dest = format!("{}/{}.orp", APPS_DIR, pkg.id);
    fs::write_file(&dest, bytes)?;
    let is_dolphin = pkg.native && pkg.id == "dolphin";
    crate::uninstall::forget(&pkg.id);
    rescan_applications();
    Ok((dest, pkg, is_dolphin))
}

/// Installs an `.orp`/`.orbytpackage` file already saved in OrbytFS.
pub fn install_orp_file(path: &str) -> Result<(String, OrpPackage, bool), &'static str> {
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm)?;
    install_orp_bytes(&bytes)
}

// ───────────────────────────── Official Catalog ─────────────────────────────

/// Version of the built-in Cámara app; older installed copies are upgraded on boot.
pub const CAMERA_APP_VERSION: &str = "2.0.1";

/// Replaces outdated copies of official apps (e.g. the low-res Cámara 1.x) with the current build.
pub fn upgrade_official_apps() {
    let outdated = REGISTRY
        .lock()
        .iter()
        .any(|a| a.id == "camera" && a.version != CAMERA_APP_VERSION);
    if outdated {
        if let Some((_, bytes)) = build_official_orp("camera") {
            if install_orp_bytes(&bytes).is_ok() {
                persist::mark_dirty();
            }
        }
    }
}

pub struct OfficialEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
}

/// Apps del catálogo oficial que se ofrecen como descarga en Dolphin.
pub const OFFICIAL_CATALOG: [OfficialEntry; 4] = [
    OfficialEntry {
        id: "camera",
        name: "Cámara",
        summary: "App de camara con CameraKit, captura PNG y galeria",
    },
    OfficialEntry {
        id: "dolphin",
        name: "Dolphin",
        summary: "Descargador HTTP/HTTPS e instalador de paquetes .orp",
    },
    OfficialEntry {
        id: "craft",
        name: "Craft",
        summary: "IDE visual para programar, probar y empaquetar apps .orp",
    },
    OfficialEntry {
        id: "oreo",
        name: "Oreo",
        summary: "Maquinas virtuales: OrbytOS dentro de OrbytOS (RAM, vCPU y pantalla)",
    },
];

fn make_solid_gradient_icon_png(c1: [u8; 3], c2: [u8; 3], glyph: fn(usize, usize) -> bool) -> Vec<u8> {
    let size = 16usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let off = (y * size + x) * 4;
            let corner = (x == 0 && (y == 0 || y == size - 1))
                || (x == size - 1 && (y == 0 || y == size - 1));
            if corner {
                rgba[off..off + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            if glyph(x, y) {
                rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            } else {
                let r = ((c1[0] as usize * (15 - y) + c2[0] as usize * y) / 15) as u8;
                let g = ((c1[1] as usize * (15 - y) + c2[1] as usize * y) / 15) as u8;
                let b = ((c1[2] as usize * (15 - y) + c2[2] as usize * y) / 15) as u8;
                rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    encode_png_rgba(16, 16, &rgba)
}

fn make_camera_icon_png() -> Vec<u8> {
    let size = 64usize;
    let mut offscreen = Canvas::new(size, size, PixelFormat::Rgbx);
    offscreen.pixels.fill(Color::rgb(28, 32, 42).to_pixel(PixelFormat::Rgbx));
    draw_camera_icon(&mut offscreen, 0, 0, size as i32);

    let r = 14i32;
    let s = size as i32;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..s {
        for x in 0..s {
            let off = ((y as usize) * size + (x as usize)) * 4;
            let cx = if x < r {
                r
            } else if x >= s - r {
                s - 1 - r
            } else {
                x
            };
            let cy = if y < r {
                r
            } else if y >= s - r {
                s - 1 - r
            } else {
                y
            };
            let dx = x - cx;
            let dy = y - cy;
            if dx * dx + dy * dy > r * r {
                continue;
            }
            let (cr, cg, cb) = Color::from_pixel(
                offscreen.pixels[(y as usize) * size + (x as usize)],
                PixelFormat::Rgbx,
            );
            rgba[off..off + 4].copy_from_slice(&[cr, cg, cb, 255]);
        }
    }
    encode_png_rgba(size as u32, size as u32, &rgba)
}

pub fn build_dolphin_orp_bytes() -> Vec<u8> {
    let mut pkg = OrpPackage::new("dolphin", "Dolphin");
    pkg.native = true;
    pkg.category = String::from("Internet");
    pkg.description = String::from("Descargador HTTP/HTTPS e instalador de paquetes .orp");
    pkg.entry = String::from("native::dolphin");
    pkg.files.insert(
        String::from("manifest.txt"),
        b"OrbytOS Native Application (.orp)\nId: dolphin\nName: Dolphin\nDownloads: /Users/orbyt/Downloads\n".to_vec(),
    );
    encode_orp(&pkg)
}

pub fn build_craft_orp_bytes() -> Vec<u8> {
    let mut pkg = OrpPackage::new("craft", "Craft");
    pkg.native = true;
    pkg.category = String::from("Desarrollo");
    pkg.description = String::from("IDE visual para programar, probar y empaquetar apps .orp");
    pkg.entry = String::from("native::craft");
    pkg.files.insert(
        String::from("manifest.txt"),
        b"OrbytOS Native Application (.orp)\nId: craft\nName: Craft\nLanguage: OrbytScript (.orb)\n".to_vec(),
    );
    encode_orp(&pkg)
}

pub fn build_oreo_orp_bytes() -> Vec<u8> {
    let mut pkg = OrpPackage::new("oreo", "Oreo");
    pkg.native = true;
    pkg.category = String::from("Sistema");
    pkg.description = String::from("Orbyt Recursive Emulator for OrbytOS: maquinas virtuales de OrbytOS");
    pkg.entry = String::from("native::oreo");
    pkg.files.insert(
        String::from("manifest.txt"),
        b"OrbytOS Native Application (.orp)
Id: oreo
Name: Oreo (Orbyt Recursive Emulator for OrbytOS)
VMs: /Users/orbyt/Oreo
".to_vec(),
    );
    encode_orp(&pkg)
}

pub fn build_official_orp(name_or_id: &str) -> Option<(OrpPackage, Vec<u8>)> {
    let key = name_or_id.trim().to_ascii_lowercase();
    let norm_key = key
        .strip_suffix(".orp")
        .or_else(|| key.strip_suffix(".orbytpackage"))
        .unwrap_or(&key);

    if matches!(norm_key, "dolphin" | "app" | "desktop" | "gui" | "dolphin.app") {
        let bytes = build_dolphin_orp_bytes();
        let pkg = decode_orp(&bytes).ok()?;
        return Some((pkg, bytes));
    }
    if matches!(norm_key, "craft" | "studio" | "ide" | "craft.app") {
        let bytes = build_craft_orp_bytes();
        let pkg = decode_orp(&bytes).ok()?;
        return Some((pkg, bytes));
    }
    if matches!(norm_key, "oreo" | "oreo.app" | "vm" | "emulador" | "emulator") {
        let bytes = build_oreo_orp_bytes();
        let pkg = decode_orp(&bytes).ok()?;
        return Some((pkg, bytes));
    }

    let (id, title, cat, code, icon_png) = match norm_key {
        "pomodoro" => (
            "pomodoro",
            "Pomodoro Focus",
            "Productividad",
            r#"state mins = 25
state cycles = 0
state running = false
state goal = 4

ui {
    vstack(10) {
        title("Pomodoro Focus")
        muted("Sesiones de concentracion en OrbytOS")
        card("Sesion actual") {
            title("{mins}:00 min")
            progress((cycles * 100) / goal)
            text("Ciclos completados: {cycles} / {goal}")
        }
        toggle(running, "Temporizador activo")
        hstack(8) {
            button("25 min", "primary") { mins = 25 }
            button("Descanso 5m", "secondary") { mins = 5 }
            button("+1 ciclo", "primary") {
                cycles += 1
                log("Ciclo completado: {cycles}")
            }
            button("Reiniciar", "danger") {
                cycles = 0
                running = false
            }
        }
    }
}
"#,
            make_solid_gradient_icon_png([239, 68, 68], [249, 115, 22], |x, y| {
                let dx = x as i32 - 8;
                let dy = y as i32 - 8;
                dx * dx + dy * dy <= 20 && (x == 8 || y == 8)
            }),
        ),
        "counter" => (
            "counter",
            "Contador Pro",
            "Utilidades",
            r#"state count = 0
state step = 1
state target = 20

fn add_val(v) {
    count += v
    log("Contador: {count}")
}

ui {
    vstack(10) {
        title("Contador Pro")
        card("Marcador") {
            title("Total: {count}")
            progress((count * 100) / target)
            muted("Meta actual: {target}")
        }
        hstack(8) {
            button("+1", "primary") { add_val(step) }
            button("+5", "secondary") { add_val(5) }
            button("-1", "secondary") { count -= 1 }
            button("Reset", "danger") { count = 0 }
        }
        hstack(8) {
            button("Meta +10", "secondary") { target += 10 }
            button("Paso +1", "secondary") { step += 1 }
        }
    }
}
"#,
            make_solid_gradient_icon_png([16, 185, 129], [5, 150, 105], |x, y| {
                (x == 8 && (4..=11).contains(&y)) || (y == 8 && (4..=11).contains(&x))
            }),
        ),
        "palette" => (
            "palette",
            "Color Studio",
            "Diseño",
            r##"state selected = "Orbyt Blue (#2E86FF)"
state hex = "#2E86FF"

ui {
    vstack(10) {
        title("Color Studio")
        card("Color seleccionado") {
            badge(selected, "ok")
            text("Codigo HEX: {hex}")
        }
        hstack(6) {
            button("Azul", "primary") {
                selected = "Orbyt Blue (#2E86FF)"
                hex = "#2E86FF"
            }
            button("Esmeralda", "secondary") {
                selected = "Emerald (#2AC282)"
                hex = "#2AC282"
            }
            button("Coral", "danger") {
                selected = "Coral (#EF4444)"
                hex = "#EF4444"
            }
        }
        muted("Usuario: {sys.user()}  •  Hora: {sys.time()}")
    }
}
"##,
            make_solid_gradient_icon_png([168, 85, 247], [236, 72, 153], |x, y| {
                (x >= 5 && x <= 10) && (y >= 5 && y <= 10) && (x + y) % 2 == 0
            }),
        ),
        "checklist" => (
            "checklist",
            "Checklist Rapida",
            "Productividad",
            r#"state draft = ""
state items = ["Revisar OrbytOS", "Probar Craft IDE", "Empaquetar app .orp"]

ui {
    vstack(8) {
        title("Checklist Rapida")
        hstack(8) {
            input(draft, "Nueva tarea...")
            button("Agregar", "primary") {
                if len(trim(draft)) > 0 {
                    push(items, trim(draft))
                    draft = ""
                }
            }
        }
        card("Pendientes ({len(items)})") {
            for item in items {
                text("• {item}")
            }
            if len(items) == 0 {
                muted("Todo completado.")
            }
        }
        button("Limpiar todo", "danger") { clear(items) }
    }
}
"#,
            make_solid_gradient_icon_png([59, 130, 246], [99, 102, 241], |x, y| {
                (y == 5 || y == 8 || y == 11) && (4..=11).contains(&x)
            }),
        ),
        "camera" | "camara" | "cámara" => (
            "camera",
            "Cámara",
            "Multimedia",
            r#"state count = 0
state ultima_foto = ""
state estado = "Pulsa Encender para activar la camara"

ui {
    vstack(10) {
        title("Camara")
        camera_view(420)
        hstack(8) {
            if CameraKit.active() {
                button("Apagar", "danger") {
                    CameraKit.stop()
                    estado = "Camara apagada"
                }
            } else {
                button("Encender", "primary") {
                    CameraKit.start()
                    estado = "Camara activa"
                }
            }
            button("Tomar foto", "primary") {
                count += 1
                ultima_foto = CameraKit.capture("/Users/orbyt/Downloads/foto_{count}.png")
                estado = "Foto #{count} guardada a resolucion completa"
            }
            button("Galeria", "secondary") {
                FileKit.pick_image(ultima_foto)
            }
        }
        card("Ultima captura ({count})") {
            muted(estado)
            if len(ultima_foto) > 0 {
                badge("Archivo: {FileKit.name(ultima_foto)}", "green")
                image(ultima_foto, 56)
                muted("{ultima_foto}")
            } else {
                muted("Las fotos se guardan en /Users/orbyt/Downloads")
            }
        }
    }
}
"#,
            make_camera_icon_png(),
        ),
        _ => return None,
    };

    let mut pkg = OrpPackage::new(id, title);
    pkg.category = String::from(cat);
    if id == "camera" {
        pkg.version = String::from(CAMERA_APP_VERSION);
    }
    if let Some(entry) = OFFICIAL_CATALOG.iter().find(|e| e.id == id) {
        pkg.description = String::from(entry.summary);
    }
    pkg.files.insert(String::from("main.orb"), code.as_bytes().to_vec());
    pkg.files.insert(String::from("assets/icon.png"), icon_png);
    let bytes = encode_orp(&pkg);
    Some((pkg, bytes))
}

pub fn fetch_orp_package(source: &str) -> Result<(OrpPackage, Vec<u8>), String> {
    let mut s = source.trim();
    loop {
        if s.len() >= 2
            && ((s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\''))
                || (s.starts_with('(') && s.ends_with(')')))
        {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    if s.is_empty() {
        return Err(String::from("Especifica un ID oficial, ruta .orp o URL"));
    }
    if let Some((pkg, bytes)) = build_official_orp(s) {
        return Ok((pkg, bytes));
    }
    let resolved_ext_url;
    let s = if let Some(ext) = dolphin::resolve_external_app(s) {
        resolved_ext_url = ext.url;
        resolved_ext_url.as_str()
    } else {
        s
    };
    let local_opt = s.strip_prefix("file://").or_else(|| if s.starts_with('/') { Some(s) } else { None });
    if let Some(local_p) = local_opt {
        let norm = fs::normalize_path("/", local_p);
        let bytes = fs::read_file(&norm).map_err(|_| format!("No se pudo leer {}", norm))?;
        let pkg = decode_orp(&bytes).map_err(String::from)?;
        return Ok((pkg, bytes));
    }
    if !s.contains("://") && !s.contains('.') {
        return Err(format!("Paquete '{}' no encontrado en el catálogo oficial ni en listas externas (.dl)", s));
    }
    if !prefs::is_network_allowed() || !net::is_ready() {
        return Err(String::from("Red no disponible para descargar el paquete .orp"));
    }
    let url = dolphin::normalize_url(s);
    if url.is_empty() {
        return Err(String::from("URL invalida para .orp"));
    }
    let resp = net::http_get(&url, 15_000, 4 * 1024 * 1024)?;
    if resp.status_code >= 400 {
        return Err(format!("HTTP {} al descargar paquete .orp", resp.status_code));
    }
    let pkg = decode_orp(&resp.body).map_err(|e| format!("Paquete invalido ({})", e))?;
    Ok((pkg, resp.body))
}

#[derive(Clone, Debug)]
pub enum InstallModalResult {
    Open,
    Cancelled,
    Installed {
        name: String,
        path: String,
        is_dolphin: bool,
    },
    Error(String),
}

pub struct AppInstallModal {
    pub pkg: OrpPackage,
    pub bytes: Vec<u8>,
    pub source: String,
    icon_48: Option<Vec<u8>>,
}

impl AppInstallModal {
    pub fn new(pkg: OrpPackage, bytes: Vec<u8>, source: String) -> Self {
        let icon_48 = pkg.files.get(&pkg.icon_png).and_then(|raw| {
            let dec = decode_png(raw).ok()?;
            Some(orbyt_gfx::image::resize_rgba_smart(&dec.rgba, dec.width, dec.height, 48, 48))
        });
        Self {
            pkg,
            bytes,
            source,
            icon_48,
        }
    }

    fn rects(rect: Rect) -> (Rect, Rect, Rect) {
        let mw = (rect.w - 24).clamp(250, 404);
        let mh = 236;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let btn_w = (mw - 42) / 2;
        let by = my + mh - 42;
        let cancel_r = Rect::new(mx + 16, by, btn_w, 28);
        let install_r = Rect::new(cancel_r.right() + 10, by, btn_w, 28);
        (modal, cancel_r, install_r)
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 175));
        let (m, cancel_r, install_r) = Self::rects(rect);

        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 130);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.accent);

        let badge_txt = "AppInstallKit";
        let bw = measure_text(badge_txt, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, m.x + 16, m.y + 14, bw, 19, 5, theme.accent.with_alpha(45));
        draw_text(canvas, m.x + 23, m.y + 16, badge_txt, FontStyle::Ui12, theme.accent);

        draw_text_clipped(
            canvas,
            m.x + 16,
            m.y + 39,
            m.w - 32,
            "¿Quiere instalar esta app?",
            FontStyle::Ui14Bold,
            theme.text_primary,
        );

        let card = Rect::new(m.x + 16, m.y + 66, m.w - 32, 114);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.divider);

        let ix = card.x + 12;
        let iy = card.y + 14;
        if self.pkg.native && self.pkg.id == "dolphin" {
            draw_app_icon(canvas, ix, iy, AppIconKind::Dolphin);
        } else if self.pkg.native && self.pkg.id == "craft" {
            draw_app_icon(canvas, ix, iy, AppIconKind::Craft);
        } else if self.pkg.native && self.pkg.id == "oreo" {
            draw_app_icon(canvas, ix, iy, AppIconKind::Oreo);
        } else if self.pkg.id == "camera" {
            draw_camera_icon(canvas, ix, iy, 48);
        } else if let Some(ref rgba) = self.icon_48 {
            canvas.blit_rgba(ix, iy, 48, 48, rgba);
        } else {
            draw_orp_default_icon(canvas, ix, iy, 48);
        }

        let tx = ix + 58;
        let tw = (card.right() - tx - 10).max(60);
        let title = format!("{}  v{}", self.pkg.name, self.pkg.version);
        draw_text_clipped(canvas, tx, card.y + 12, tw, &title, FontStyle::Ui14Bold, theme.text_primary);
        let author_line = format!("Por {} • {}", self.pkg.author, self.pkg.category);
        draw_text_clipped(canvas, tx, card.y + 32, tw, &author_line, FontStyle::Ui12, theme.accent);

        let desc = if self.pkg.description.trim().is_empty() {
            "Aplicación para OrbytOS (.orp)"
        } else {
            self.pkg.description.trim()
        };
        let mut l1 = String::new();
        let mut l2 = String::new();
        for w_s in desc.split_whitespace() {
            let cand = if l1.is_empty() { String::from(w_s) } else { format!("{} {}", l1, w_s) };
            if l2.is_empty() && measure_text(&cand, FontStyle::Ui12).0 <= tw {
                l1 = cand;
            } else {
                if !l2.is_empty() {
                    l2.push(' ');
                }
                l2.push_str(w_s);
            }
        }
        draw_text_clipped(canvas, tx, card.y + 52, tw, &l1, FontStyle::Ui12, theme.text_secondary);
        if !l2.is_empty() {
            draw_text_clipped(canvas, tx, card.y + 68, tw, &l2, FontStyle::Ui12, theme.text_secondary);
        }
        draw_text_clipped(
            canvas,
            card.x + 12,
            card.bottom() - 22,
            card.w - 24,
            &format!("Origen: {}", self.source),
            FontStyle::Ui12,
            theme.text_muted,
        );

        fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.divider);
        let cw = measure_text("Cancelar", FontStyle::Ui12).0;
        draw_text(canvas, cancel_r.x + (cancel_r.w - cw) / 2, cancel_r.y + 7, "Cancelar", FontStyle::Ui12, theme.text_primary);

        fill_rounded_rect(canvas, install_r.x, install_r.y, install_r.w, install_r.h, 7, theme.accent);
        let iw = measure_text("Instalar", FontStyle::Ui12).0;
        draw_text(canvas, install_r.x + (install_r.w - iw) / 2, install_r.y + 7, "Instalar", FontStyle::Ui12, Color::WHITE);
    }

    pub fn perform_install(&self) -> InstallModalResult {
        let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
        let dl_path = format!("{}/{}.orp", dolphin::DOWNLOADS_DIR, self.pkg.id);
        let _ = fs::write_file(&dl_path, &self.bytes);

        if self.pkg.native && self.pkg.id == "dolphin" {
            let (p, _, _) = dolphin::install_desktop_app();
            return InstallModalResult::Installed {
                name: String::from("Dolphin"),
                path: String::from(p),
                is_dolphin: true,
            };
        }
        if self.pkg.native && self.pkg.id == "craft" {
            let (p, _, _) = craft::install_desktop_app();
            return InstallModalResult::Installed {
                name: String::from("Craft"),
                path: String::from(p),
                is_dolphin: false,
            };
        }
        if self.pkg.native && self.pkg.id == "oreo" {
            let (p, _, _) = oreo::install_desktop_app();
            return InstallModalResult::Installed {
                name: String::from("Oreo"),
                path: String::from(p),
                is_dolphin: false,
            };
        }
        match install_orp_bytes(&self.bytes) {
            Ok((inst_path, pkg, is_dolphin)) => {
                persist::mark_dirty();
                InstallModalResult::Installed {
                    name: pkg.name,
                    path: inst_path,
                    is_dolphin,
                }
            }
            Err(e) => InstallModalResult::Error(String::from(e)),
        }
    }

    pub fn on_mouse_down(&self, rect: Rect, mx: i32, my: i32) -> InstallModalResult {
        let (m, cancel_r, install_r) = Self::rects(rect);
        if !m.contains(mx, my) || cancel_r.contains(mx, my) {
            return InstallModalResult::Cancelled;
        }
        if install_r.contains(mx, my) {
            return self.perform_install();
        }
        InstallModalResult::Open
    }

    pub fn on_key(&self, key: KeyEvent) -> InstallModalResult {
        if !key.pressed {
            return InstallModalResult::Open;
        }
        match key.code {
            KeyCode::Escape => InstallModalResult::Cancelled,
            KeyCode::Enter => self.perform_install(),
            _ => InstallModalResult::Open,
        }
    }
}

/// Ensures built-in `.orp` packages that ship pre-installed exist in `/Applications`.
pub fn ensure_preinstalled_apps() {
    let cam_path = "/Applications/camera.orp";
    // Si el usuario desinstaló Cámara, no se vuelve a instalar sola al arrancar.
    if !fs::exists(cam_path) && !crate::uninstall::is_uninstalled_id("camera") {
        let _ = fs::mkdir(APPS_DIR);
        if let Some((_, bytes)) = build_official_orp("camera") {
            let _ = fs::write_file(cam_path, &bytes);
        }
    }
}

// ───────────────────────────── Standalone Window App ─────────────────────────────

pub struct OrpRunnerApp {
    pub slot: u32,
    pub id: String,
    pub name: String,
    pub pkg_path: String,
    runtime: RefCell<OrbytRuntime>,
    load_error: Option<String>,
}

impl OrpRunnerApp {
    pub fn from_installed(slot: u32) -> Self {
        if let Some(info) = find_by_slot(slot) {
            if let Ok(bytes) = fs::read_file(&info.pkg_path) {
                if let Ok(pkg) = decode_orp(&bytes) {
                    let mut rt = OrbytRuntime::empty();
                    rt.set_app_id(&pkg.id, &pkg.name);
                    rt.load_files(&pkg.files, &pkg.entry);
                    return Self {
                        slot,
                        id: pkg.id,
                        name: pkg.name,
                        pkg_path: info.pkg_path,
                        runtime: RefCell::new(rt),
                        load_error: None,
                    };
                }
            }
        }
        Self {
            slot,
            id: String::from("unknown"),
            name: String::from("Orbyt App"),
            pkg_path: String::new(),
            runtime: RefCell::new(OrbytRuntime::empty()),
            load_error: Some(String::from("No se pudo cargar el paquete .orp")),
        }
    }

    pub fn from_package(pkg: &OrpPackage, pkg_path: &str) -> Self {
        let mut rt = OrbytRuntime::empty();
        rt.set_app_id(&pkg.id, &pkg.name);
        rt.load_files(&pkg.files, &pkg.entry);
        Self {
            slot: id_hash(&pkg.id),
            id: pkg.id.clone(),
            name: pkg.name.clone(),
            pkg_path: String::from(pkg_path),
            runtime: RefCell::new(rt),
            load_error: None,
        }
    }

    pub fn set_window_info(&self, info: AppWindowInfo) {
        self.runtime.borrow().set_window_info(info);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, blink_on: bool) {
        if let Some(err) = &self.load_error {
            canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
            draw_text_clipped(
                canvas,
                rect.x + 16,
                rect.y + 18,
                rect.w - 32,
                err,
                FontStyle::Ui14Bold,
                Color::rgb(248, 113, 113),
            );
            draw_text(
                canvas,
                rect.x + 16,
                rect.y + 42,
                &self.pkg_path,
                FontStyle::Ui12,
                theme.text_muted,
            );
            return;
        }
        self.runtime.borrow_mut().render(canvas, rect, theme, blink_on);
    }

    pub fn on_mouse_down(&mut self, mx: i32, my: i32) -> AppAction {
        let mut rt = self.runtime.borrow_mut();
        rt.on_mouse_down(mx, my);
        rt.take_action()
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        let mut rt = self.runtime.borrow_mut();
        rt.on_key(key);
        rt.take_action()
    }

    pub fn on_scroll(&mut self, delta: i32) {
        self.runtime.borrow_mut().on_scroll(delta);
    }
}

/// Exchanges the installed-apps registry (and the native app flags derived from it) with
/// `other`. Used by Oreo so each VM sees only the apps installed on its own disk.
pub fn swap_registry(other: &mut (Vec<InstalledOrp>, [bool; 3])) {
    core::mem::swap(&mut *REGISTRY.lock(), &mut other.0);
    let host = [dolphin::is_installed(), craft::is_installed(), oreo::is_installed()];
    dolphin::set_installed(other.1[0]);
    craft::set_installed(other.1[1]);
    oreo::set_installed(other.1[2]);
    other.1 = host;
}

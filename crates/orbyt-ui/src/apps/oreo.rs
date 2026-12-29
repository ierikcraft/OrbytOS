//! Oreo — *Orbyt Recursive Emulator for OrbytOS*.
//!
//! Crea máquinas virtuales que ejecutan una instancia propia del escritorio de OrbytOS dentro
//! de una ventana: framebuffer virtual a la resolución elegida, su propio gestor de ventanas,
//! Dock, barra de menú, Launchpad y pantalla de bloqueo, con tema y fondo independientes.
//!
//! No es virtualización por hardware (VT-x): el invitado comparte el kernel, OrbytFS y la red
//! del anfitrión. Lo que sí es real:
//! - **RAM**: cada operación del invitado se mide sobre el heap del kernel y se limita a la
//!   cuota elegida (si la supera, Oreo cierra la última ventana del invitado).
//! - **vCPU**: presupuesto de planificación del invitado (frecuencia de tick y velocidad de arranque).
//! - **Pantalla**: resolución del framebuffer virtual (se escala si no cabe en la ventana).
//!
//! Se instala con `dolphin - download oreo`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_orbyt_logo, AppIconKind};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::ps2::{self, KeyCode, KeyEvent};
use orbyt_kernel::{fs, io, memory, persist, task, timer};

use crate::apps::{dolphin, AppAction, AppContext, AppId};
use crate::clipboard::{self, ClipboardState};
use crate::i18n::Language;
use crate::dock::{Dock, DockItem};
use crate::launchpad::Launchpad;
use crate::menubar::{MenuAction, MenuBar};
use crate::orp::{self, InstalledOrp};
use crate::prefs::{self, SystemPrefs};
use crate::theme::{AccentColor, Theme, ThemeMode};
use crate::wm::WindowManager;

pub const OREO_ORP_PATH: &str = "/Applications/oreo.orp";
pub const VMS_DIR: &str = "/Users/orbyt/Oreo";

/// Máquinas encendidas a la vez (todas comparten los 64 MiB de heap del kernel).
const MAX_RUNNING: usize = 3;
const MIB: i64 = 1024 * 1024;
const SIDEBAR_W: i32 = 228;
const TOOLBAR_H: i32 = 40;

const RAM_OPTS: [u32; 5] = [8, 12, 16, 24, 32];
const CPU_OPTS: [u32; 4] = [1, 2, 4, 8];
const RES_OPTS: [(i32, i32); 4] = [(640, 400), (800, 500), (1024, 640), (1280, 800)];

static OREO_INSTALLED: AtomicBool = AtomicBool::new(false);
static RUNNING_VMS: AtomicUsize = AtomicUsize::new(0);

pub fn is_installed() -> bool {
    OREO_INSTALLED.load(Ordering::Acquire)
}

pub fn set_installed(installed: bool) {
    OREO_INSTALLED.store(installed, Ordering::Release);
}

/// Empaqueta Oreo como `/Users/orbyt/Downloads/oreo.orp` y lo instala en `/Applications/oreo.orp`.
/// Devuelve `(ruta_instalada, bytes, ya_estaba_instalado)`.
pub fn install_desktop_app() -> (&'static str, usize, bool) {
    let already = OREO_INSTALLED.load(Ordering::Acquire);
    let bytes = orp::build_oreo_orp_bytes();
    let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
    let _ = fs::write_file("/Users/orbyt/Downloads/oreo.orp", &bytes);
    let _ = orp::install_orp_bytes(&bytes);
    let _ = fs::mkdir(VMS_DIR);
    OREO_INSTALLED.store(true, Ordering::Release);
    persist::mark_dirty();
    (OREO_ORP_PATH, bytes.len(), already)
}

fn heap_used() -> i64 {
    memory::raw_stats().heap_used_bytes as i64
}

fn fmt_mb(bytes: i64) -> String {
    let tenths = (bytes.max(0) * 10) / MIB;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn wallpaper_name(k: WallpaperKind) -> &'static str {
    match k {
        WallpaperKind::ObsidianOrbit => "Obsidian",
        WallpaperKind::SequoiaDawn => "Sequoia",
        WallpaperKind::SilverMist => "Silver",
        WallpaperKind::DeepSpace => "Deep Space",
        WallpaperKind::Tide => "Tide",
        WallpaperKind::TideNight => "Tide Night",
    }
}

// ───────────────────────────── Configuración de una VM ─────────────────────────────

#[derive(Clone)]
pub struct VmConfig {
    pub id: String,
    pub name: String,
    pub ram_mb: u32,
    pub cpus: u32,
    pub w: i32,
    pub h: i32,
    pub dark: bool,
    pub wallpaper: WallpaperKind,
}

impl VmConfig {
    fn path(&self) -> String {
        format!("{}/{}.oreovm", VMS_DIR, self.id)
    }

    /// Disco virtual de la VM: sus archivos, apps y ajustes, guardados en el sistema anfitrión.
    fn disk_path(&self) -> String {
        format!("{}/{}.oreodisk", VMS_DIR, self.id)
    }

    /// Bytes que necesita el framebuffer virtual (lienzo + fondo + miniatura del Launchpad).
    fn framebuffer_bytes(w: i32, h: i32) -> i64 {
        let px = (w as i64) * (h as i64);
        px * 4 * 2 + (px / 16) * 3
    }

    fn encode(&self) -> String {
        let wp = WallpaperKind::ALL.iter().position(|k| *k == self.wallpaper).unwrap_or(0);
        format!(
            "ORBYTVM1\nname={}\nram={}\ncpus={}\nw={}\nh={}\ntheme={}\nwallpaper={}\n",
            self.name,
            self.ram_mb,
            self.cpus,
            self.w,
            self.h,
            if self.dark { "dark" } else { "light" },
            wp
        )
    }

    fn decode(id: &str, text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()?.trim() != "ORBYTVM1" {
            return None;
        }
        let mut cfg = VmConfig {
            id: String::from(id),
            name: String::from(id),
            ram_mb: 16,
            cpus: 2,
            w: 800,
            h: 500,
            dark: true,
            wallpaper: WallpaperKind::ObsidianOrbit,
        };
        for line in lines {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "name" => cfg.name = String::from(v),
                "ram" => cfg.ram_mb = v.parse().unwrap_or(16),
                "cpus" => cfg.cpus = v.parse().unwrap_or(2),
                "w" => cfg.w = v.parse().unwrap_or(800),
                "h" => cfg.h = v.parse().unwrap_or(500),
                "theme" => cfg.dark = v != "light",
                "wallpaper" => {
                    let i: usize = v.parse().unwrap_or(0);
                    cfg.wallpaper = WallpaperKind::ALL.get(i).copied().unwrap_or(WallpaperKind::ObsidianOrbit);
                }
                _ => {}
            }
        }
        cfg.ram_mb = cfg.ram_mb.clamp(4, 48);
        cfg.cpus = cfg.cpus.clamp(1, 8);
        cfg.w = cfg.w.clamp(480, 1280);
        cfg.h = cfg.h.clamp(320, 800);
        Some(cfg)
    }

    fn summary(&self) -> String {
        format!("{} MB · {} vCPU · {}×{}", self.ram_mb, self.cpus, self.w, self.h)
    }
}

pub fn list_vms() -> Vec<VmConfig> {
    let mut out = Vec::new();
    for e in fs::list_dir(VMS_DIR).unwrap_or_default() {
        if e.is_dir {
            continue;
        }
        let Some(id) = e.name.strip_suffix(".oreovm") else { continue };
        let Ok(text) = fs::read_to_string(&format!("{}/{}", VMS_DIR, e.name)) else { continue };
        if let Some(cfg) = VmConfig::decode(id, &text) {
            out.push(cfg);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

// ───────────────────────────── Mundo aislado de cada VM ─────────────────────────────

/// Todo lo que hace que una VM sea "otra máquina": su propio disco (OrbytFS con sus apps,
/// fotos, notas y Papelera), sus ajustes del sistema, sus apps instaladas y su portapapeles.
///
/// Mientras corre código de la VM, este estado está montado en el sistema y el del
/// anfitrión queda guardado aquí; al terminar se vuelve a intercambiar. Así ninguna app
/// necesita saber que está dentro de una VM.
struct World {
    volume: fs::FsVolume,
    prefs: Option<SystemPrefs>,
    apps: (Vec<InstalledOrp>, [bool; 3]),
    clipboard: ClipboardState,
    /// RAM y vCPU que ven las apps de la VM (en lugar del hardware real).
    mem_view: Option<memory::MemView>,
    vcpus: u8,
    /// `true` mientras el mundo de la VM está montado.
    mounted: bool,
}

impl World {
    fn new() -> Self {
        Self {
            volume: fs::FsVolume::fresh(),
            prefs: None,
            apps: (Vec::new(), [false; 3]),
            clipboard: ClipboardState::new(),
            mem_view: None,
            vcpus: 0,
            mounted: false,
        }
    }

    /// Monta o desmonta el mundo de la VM (la misma llamada hace las dos cosas).
    fn swap(&mut self) {
        fs::swap_volume(&mut self.volume);
        prefs::swap_prefs(&mut self.prefs);
        orp::swap_registry(&mut self.apps);
        clipboard::swap(&mut self.clipboard);
        memory::swap_view(&mut self.mem_view);
        io::swap_vcpus(&mut self.vcpus);
        self.mounted = !self.mounted;
    }
}

const DISK_MAGIC: &[u8; 8] = b"OREODSK1";

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn take_lp<'a>(cur: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = u32::from_le_bytes(cur.get(..4)?.try_into().ok()?) as usize;
    let data = cur.get(4..4 + len)?;
    *cur = &cur[4 + len..];
    Some(data)
}

struct DiskImage {
    prefs_blob: Vec<u8>,
    entries: Vec<fs::SnapshotEntry>,
    origins: Vec<(String, String)>,
}

fn encode_disk(img: &DiskImage) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(DISK_MAGIC);
    push_lp(&mut out, &img.prefs_blob);
    out.extend_from_slice(&(img.entries.len() as u32).to_le_bytes());
    for (path, is_dir, data) in &img.entries {
        push_lp(&mut out, path.as_bytes());
        out.push(*is_dir as u8);
        push_lp(&mut out, data);
    }
    out.extend_from_slice(&(img.origins.len() as u32).to_le_bytes());
    for (k, v) in &img.origins {
        push_lp(&mut out, k.as_bytes());
        push_lp(&mut out, v.as_bytes());
    }
    out
}

fn decode_disk(data: &[u8]) -> Option<DiskImage> {
    let mut cur = data.strip_prefix(DISK_MAGIC.as_slice())?;
    let prefs_blob = take_lp(&mut cur)?.to_vec();
    let n = u32::from_le_bytes(cur.get(..4)?.try_into().ok()?) as usize;
    cur = &cur[4..];
    let mut entries = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let path = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        let is_dir = *cur.first()? != 0;
        cur = &cur[1..];
        entries.push((path, is_dir, alloc::sync::Arc::new(take_lp(&mut cur)?.to_vec())));
    }
    let m = u32::from_le_bytes(cur.get(..4)?.try_into().ok()?) as usize;
    cur = &cur[4..];
    let mut origins = Vec::with_capacity(m.min(4096));
    for _ in 0..m {
        let k = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        let v = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        origins.push((k, v));
    }
    Some(DiskImage { prefs_blob, entries, origins })
}

// ───────────────────────────── Máquina invitada ─────────────────────────────

struct Guest {
    world: World,
    lang: Language,
    /// Hay cambios en el disco o los ajustes de la VM sin guardar (y desde cuándo).
    disk_dirty_since: Option<u64>,
    cfg: VmConfig,
    canvas: Canvas,
    wallpaper: Vec<u32>,
    wallpaper_kind: WallpaperKind,
    theme_mode: ThemeMode,
    accent: AccentColor,
    wm: WindowManager,
    menubar: MenuBar,
    launchpad: Launchpad,
    boot_start: u64,
    boot_len: u64,
    booting: bool,
    locked: bool,
    power_off: bool,
    started_ms: u64,
    last_tick_ms: u64,
    last_sec: u64,
    /// Bytes de heap atribuidos al invitado (medidos alrededor de cada operación suya).
    mem_bytes: i64,
    toast: Option<(String, u64)>,
}

impl Guest {
    fn new(cfg: VmConfig, fmt: PixelFormat) -> Self {
        let (w, h) = (cfg.w as usize, cfg.h as usize);
        let mut wallpaper_kind = cfg.wallpaper;
        let mut theme_mode = if cfg.dark { ThemeMode::Dark } else { ThemeMode::Light };
        let mut accent = AccentColor::Blue;
        let now = timer::uptime_ms();
        let boot_len = 1800 + 2400 / cfg.cpus as u64;

        // Disco de la VM: se lee del anfitrión antes de montar el mundo de la VM.
        let saved = fs::read_file(&cfg.disk_path()).ok().and_then(|b| decode_disk(&b));
        let mut world = World::new();
        world.swap();
        if let Some(img) = &saved {
            fs::restore_user_tree(&img.entries, &img.origins);
            if let Some((tm, ac, wp)) = prefs::deserialize(&img.prefs_blob) {
                theme_mode = tm;
                accent = ac;
                wallpaper_kind = wp;
            }
        }
        orp::ensure_preinstalled_apps();
        orp::rescan_applications();
        prefs::sync_system_files();
        let lang = prefs::language();
        let wm = WindowManager::new();
        let menubar = MenuBar::new();
        let launchpad = Launchpad::new();
        world.swap();

        Self {
            world,
            lang,
            disk_dirty_since: if saved.is_none() { Some(0) } else { None },
            canvas: Canvas::new(w, h, fmt),
            wallpaper: render_wallpaper(w, h, wallpaper_kind, fmt),
            wallpaper_kind,
            theme_mode,
            accent,
            wm,
            menubar,
            launchpad,
            boot_start: now,
            boot_len,
            booting: true,
            locked: false,
            power_off: false,
            started_ms: now,
            last_tick_ms: now,
            last_sec: 0,
            mem_bytes: 0,
            toast: None,
            cfg,
        }
    }

    fn quota(&self) -> i64 {
        self.cfg.ram_mb as i64 * MIB
    }

    fn ctx(&self, blink: bool) -> AppContext {
        AppContext {
            theme_mode: self.theme_mode,
            accent: self.accent,
            wallpaper: self.wallpaper_kind,
            lang: self.lang,
            fb_width: self.cfg.w as usize,
            fb_height: self.cfg.h as usize,
            cursor_blink_on: blink,
        }
    }

    /// Ejecuta `f` dentro de la VM: monta su mundo (disco, ajustes, apps, portapapeles),
    /// contabiliza en el invitado la variación del heap que produce y vuelve a desmontarlo.
    fn metered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.world.mounted {
            // Llamada anidada: el mundo de la VM ya está montado.
            return f(self);
        }
        let before = heap_used();
        // Lo que verán las apps de la VM: su RAM asignada y lo que lleva usado, y sus vCPU.
        self.world.mem_view = Some(memory::MemView {
            ram_bytes: self.quota() as u64,
            used_bytes: self.mem_bytes.max(0) as usize,
        });
        self.world.vcpus = self.cfg.cpus as u8;
        self.world.swap();
        let gens = (fs::generation(), prefs::generation());
        let r = f(self);
        let changed = gens != (fs::generation(), prefs::generation());
        self.lang = prefs::language();
        self.world.swap();
        let after = heap_used();
        self.mem_bytes = (self.mem_bytes + after - before).max(0);
        if changed && self.disk_dirty_since.is_none() {
            self.disk_dirty_since = Some(timer::uptime_ms());
        }
        r
    }

    /// Guarda el disco virtual (archivos, apps y ajustes de la VM) en el anfitrión.
    fn save_disk(&mut self) {
        let (theme, accent, wp) = (self.theme_mode, self.accent, self.wallpaper_kind);
        let img = self.metered(|_| {
            let (entries, origins) = fs::snapshot_user_tree();
            DiskImage { prefs_blob: prefs::serialize(theme, accent, wp), entries, origins }
        });
        let bytes = encode_disk(&img);
        let _ = fs::mkdir(VMS_DIR);
        if fs::write_file(&self.cfg.disk_path(), &bytes).is_ok() {
            persist::mark_dirty();
        }
        self.disk_dirty_since = None;
    }

    fn notify(&mut self, msg: String) {
        self.toast = Some((msg, timer::uptime_ms()));
    }

    fn kill_all_windows(&mut self) {
        for w in self.wm.windows.drain(..) {
            let _ = task::kill_process(w.pid);
        }
    }

    /// Reinicio en caliente: cierra todo y vuelve a pasar por el firmware.
    fn reboot(&mut self) {
        self.metered(|g| {
            g.kill_all_windows();
            g.wm = WindowManager::new();
            g.menubar = MenuBar::new();
            g.launchpad = Launchpad::new();
        });
        let now = timer::uptime_ms();
        self.booting = true;
        self.locked = false;
        self.boot_start = now;
        self.started_ms = now;
        self.toast = None;
    }

    /// ¿Cabe una app más en la RAM del invitado?
    fn admit(&mut self, app: AppId) -> bool {
        let need = app.mem_kb() as i64 * 1024;
        let host_free = memory::raw_stats().heap_free_bytes as i64;
        if self.mem_bytes + need > self.quota() {
            let msg = format!(
                "Memoria insuficiente en la VM: {} / {} MB",
                fmt_mb(self.mem_bytes),
                self.cfg.ram_mb
            );
            self.notify(msg);
            return false;
        }
        if host_free < 4 * MIB {
            self.notify(String::from("El anfitrión se ha quedado sin memoria libre"));
            return false;
        }
        true
    }

    /// Si el invitado supera su cuota, cierra su última ventana (OOM killer).
    fn enforce_quota(&mut self) -> bool {
        if self.mem_bytes <= self.quota() {
            return false;
        }
        let Some((id, title)) = self.wm.windows.last().map(|w| (w.id, w.title.clone())) else {
            return false;
        };
        self.metered(|g| g.wm.close_window(id));
        let msg = format!("RAM agotada ({} MB): se cerró {}", self.cfg.ram_mb, title);
        self.notify(msg);
        true
    }

    fn set_theme(&mut self, mode: ThemeMode) {
        self.theme_mode = mode;
        if mode == ThemeMode::Light && self.wallpaper_kind == WallpaperKind::ObsidianOrbit {
            self.set_wallpaper(WallpaperKind::SilverMist);
        } else if mode == ThemeMode::Dark && self.wallpaper_kind == WallpaperKind::SilverMist {
            self.set_wallpaper(WallpaperKind::ObsidianOrbit);
        }
    }

    fn set_wallpaper(&mut self, kind: WallpaperKind) {
        self.wallpaper_kind = kind;
        self.wallpaper = render_wallpaper(self.cfg.w as usize, self.cfg.h as usize, kind, self.canvas.format);
    }

    fn toggle_launchpad(&mut self) {
        if self.launchpad.open {
            self.launchpad.close();
        } else {
            self.compose(true, -1, -1, false);
            self.launchpad.open_from_canvas(&self.canvas);
        }
    }

    fn apply(&mut self, action: AppAction) {
        let ctx = self.ctx(true);
        // Tema, color y fondo de la VM se guardan en su disco virtual.
        if matches!(
            action,
            AppAction::SetTheme(_) | AppAction::SetAccent(_) | AppAction::SetWallpaper(_)
        ) && self.disk_dirty_since.is_none()
        {
            self.disk_dirty_since = Some(timer::uptime_ms());
        }
        match action {
            AppAction::None
            | AppAction::ToggleMissionControl
            | AppAction::ToggleClipboardHistory
            | AppAction::TakeScreenshot => {}
            AppAction::ToggleLaunchpad => self.toggle_launchpad(),
            AppAction::InstallDolphin => {
                let _ = dolphin::install_desktop_app();
            }
            AppAction::OpenApp(id) => {
                if self.wm.window_is_open(id) || self.admit(id) {
                    self.wm.focus_or_open(id, &ctx);
                }
            }
            AppAction::OpenExplorerDir(p) => {
                if self.admit(AppId::Explorer) {
                    self.wm.open_explorer_dir(&p, &ctx);
                }
            }
            AppAction::OpenUrl(u) => {
                if self.admit(AppId::Browser) {
                    self.wm.open_browser_url(&u, &ctx);
                }
            }
            AppAction::OpenNoteFile(p) => {
                if self.admit(AppId::Notes) {
                    self.wm.open_note_file(&p, &ctx);
                }
            }
            AppAction::OpenImageFile(p) => {
                if self.admit(AppId::Photos) {
                    self.wm.open_photo_file(&p, &ctx);
                }
            }
            AppAction::OpenAudioFile(p) => {
                if self.admit(AppId::Audiox) {
                    self.wm.open_audio_file(&p, &ctx);
                }
            }
            // Windows programs run on the PC, not inside the cloud one.
            AppAction::OpenExeFile(_) => {}
            AppAction::OpenZipFile(p) => {
                if self.admit(AppId::Zipper) {
                    self.wm.open_zip_file(&p, &ctx);
                }
            }
            AppAction::OpenPdfFile(p) => {
                if self.admit(AppId::PdFer) {
                    self.wm.open_pdf_file(&p, &ctx);
                }
            }
            AppAction::OpenOrpFile(p) => {
                if self.admit(AppId::Orp(0)) {
                    self.wm.open_orp_file(&p, &ctx);
                }
            }
            AppAction::OpenOrpId(id) => {
                if self.admit(AppId::Orp(0)) {
                    self.wm.open_orp_id(&id, &ctx);
                }
            }
            AppAction::OpenKsFile(p) => {
                match crate::keysign::install_ks_source(&p, None) {
                    Ok(res) => {
                        let verb = if res.updated { "actualizada" } else { "instalada" };
                        self.notify(format!(
                            "KeySign: lista '{}' {} ({} cert, {} apps)",
                            res.list.name,
                            verb,
                            res.list.certs.len(),
                            res.list.programs.len()
                        ));
                    }
                    Err(e) => self.notify(format!("KeySign: {}", e)),
                }
            }
            AppAction::PreviewOrpFile(p) => self.wm.preview_orp_file(&p, &ctx),
            AppAction::SetTheme(mode) => self.set_theme(mode),
            AppAction::SetAccent(a) => self.accent = a,
            AppAction::SetWallpaper(k) => self.set_wallpaper(k),
            AppAction::SetWallpaperImage(path) => {
                let norm = fs::normalize_path("/Users/orbyt", &path);
                if let Ok(bytes) = fs::read_file(&norm) {
                    if let Ok(img) = orbyt_gfx::image::decode_image(&bytes) {
                        self.wallpaper = orbyt_gfx::wallpaper::render_image_wallpaper(
                            self.cfg.w as usize,
                            self.cfg.h as usize,
                            &img.rgba,
                            img.width,
                            img.height,
                            self.canvas.format,
                        );
                    }
                }
            }
            AppAction::SetLanguage(lang) => {
                prefs::set_language(lang);
                self.wm.refresh_titles(lang);
            }
            AppAction::KillProcess(pid) => {
                if self.wm.windows.iter().any(|w| w.pid == pid) {
                    self.wm.kill_by_pid(pid);
                } else {
                    self.notify(String::from("Ese proceso pertenece al anfitrión, no a esta VM"));
                }
            }
            AppAction::OpenSettingsTab(tab) => {
                let ctx = self.ctx(true);
                self.wm.open_settings_tab(tab, &ctx);
            }
            AppAction::LockScreen => self.locked = true,
            AppAction::Reboot => self.reboot(),
            AppAction::Shutdown => self.power_off = true,
            AppAction::FactoryReset => {
                // Formatea solo el disco de esta VM: el anfitrión y las demás VMs no se tocan.
                self.metered(|g| {
                    g.kill_all_windows();
                    fs::restore_user_tree(&[], &[]);
                    let mut old = None;
                    prefs::swap_prefs(&mut old);
                    clipboard::swap(&mut ClipboardState::new());
                    orp::ensure_preinstalled_apps();
                    orp::rescan_applications();
                    prefs::sync_system_files();
                });
                self.disk_dirty_since = Some(0);
                self.theme_mode = if self.cfg.dark { ThemeMode::Dark } else { ThemeMode::Light };
                self.accent = AccentColor::Blue;
                let wp = self.cfg.wallpaper;
                self.set_wallpaper(wp);
                self.reboot();
            }
        }
        if let Some(_q) = self.wm.take_rion_request() {
            self.notify(String::from("RionAI solo está disponible en el anfitrión"));
        }
    }

    fn menu_action(&mut self, act: MenuAction) -> AppAction {
        let ctx = self.ctx(true);
        let (w, h) = (self.cfg.w as usize, self.cfg.h as usize);
        match act {
            MenuAction::None
            | MenuAction::OpenSpotlight
            | MenuAction::ToggleNotifications
            | MenuAction::ReportProblem
            | MenuAction::ToggleMissionControl
            | MenuAction::ToggleClipboardHistory
            | MenuAction::EmojiPicker
            | MenuAction::TakeScreenshot => AppAction::None,
            MenuAction::AboutOrbytOS => {
                self.wm.open_about(&ctx);
                AppAction::None
            }
            MenuAction::OpenLaunchpad => AppAction::ToggleLaunchpad,
            MenuAction::OpenSettings => AppAction::OpenApp(AppId::Settings),
            MenuAction::LockScreen => AppAction::LockScreen,
            MenuAction::Reboot => AppAction::Reboot,
            MenuAction::Shutdown => AppAction::Shutdown,
            MenuAction::NewTerminal => AppAction::OpenApp(AppId::Terminal),
            MenuAction::NewNote => AppAction::OpenApp(AppId::Notes),
            MenuAction::NewExplorer => AppAction::OpenApp(AppId::Explorer),
            MenuAction::NewBrowser => AppAction::OpenApp(AppId::Browser),
            MenuAction::CloseWindow => {
                self.wm.close_focused();
                AppAction::None
            }
            MenuAction::MinimizeWindow => {
                self.wm.minimize_focused();
                AppAction::None
            }
            MenuAction::MaximizeWindow => {
                self.wm.toggle_maximize_focused(w, h);
                AppAction::None
            }
            MenuAction::ToggleTheme => AppAction::SetTheme(if self.theme_mode == ThemeMode::Dark {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            }),
            MenuAction::SetLanguage(l) => AppAction::SetLanguage(l),
        }
    }

    fn mouse_down(&mut self, gx: i32, gy: i32) {
        if self.booting || self.power_off {
            return;
        }
        if self.locked {
            self.locked = false;
            return;
        }
        let ctx = self.ctx(true);
        let (w, h) = (self.cfg.w as usize, self.cfg.h as usize);
        let action = self.metered(|g| {
            let (lp_handled, lp_act) = g.launchpad.on_mouse_down(w, gx, gy);
            if lp_handled {
                return lp_act;
            }
            let title = g.wm.focused_app_title();
            let (mb_handled, mb_act) = g.menubar.on_mouse_down(w as i32, &title, gx, gy);
            if mb_handled {
                return g.menu_action(mb_act);
            }
            let running = g.wm.running_apps();
            if let Some(item) = Dock::on_mouse_down(w, h, gx, gy, &running) {
                return match item {
                    DockItem::Launchpad => AppAction::ToggleLaunchpad,
                    DockItem::App(app) => AppAction::OpenApp(app),
                    DockItem::Trash => AppAction::OpenExplorerDir(String::from(fs::TRASH_DIR)),
                };
            }
            let (_, act) = g.wm.on_mouse_down(gx, gy, &ctx);
            act
        });
        self.metered(|g| g.apply(action));
        self.enforce_quota();
    }

    fn mouse_drag(&mut self, gx: i32, gy: i32) -> bool {
        if self.booting || self.locked || self.launchpad.open {
            return false;
        }
        let (w, h) = (self.cfg.w as usize, self.cfg.h as usize);
        self.metered(|g| g.wm.on_mouse_move(gx, gy, w, h))
    }

    fn key(&mut self, key: KeyEvent) {
        if self.booting || self.power_off {
            return;
        }
        if self.locked {
            if key.pressed && matches!(key.code, KeyCode::Enter | KeyCode::Escape | KeyCode::Char(' ')) {
                self.locked = false;
            }
            return;
        }
        // F4 / Alt+L: el Launchpad de la VM (el anfitrión se los cede cuando la VM tiene el foco).
        if key.pressed
            && (key.code == KeyCode::F4
                || (key.alt && !key.ctrl && matches!(key.code, KeyCode::Char('l') | KeyCode::Char('L'))))
        {
            self.metered(|g| g.toggle_launchpad());
            return;
        }
        let ctx = self.ctx(true);
        let action = self.metered(|g| {
            if g.launchpad.is_visible() {
                g.launchpad.on_key(key)
            } else {
                g.wm.on_key(key, &ctx)
            }
        });
        self.metered(|g| g.apply(action));
        self.enforce_quota();
    }

    fn scroll(&mut self, gx: i32, gy: i32, delta: i32) {
        if self.booting || self.locked {
            return;
        }
        let ctx = self.ctx(true);
        self.metered(|g| {
            if g.launchpad.is_visible() {
                g.launchpad.on_scroll(delta);
            } else {
                g.wm.on_scroll(gx, gy, delta, &ctx);
            }
        });
    }

    fn tick(&mut self) -> bool {
        let now = timer::uptime_ms();
        if self.booting {
            if now.saturating_sub(self.boot_start) >= self.boot_len {
                self.booting = false;
                self.started_ms = now;
            }
            return true;
        }
        let mut changed = false;
        // vCPU = presupuesto de planificación: más núcleos, más ticks del invitado por segundo.
        let interval = 400 / self.cfg.cpus as u64;
        if now.saturating_sub(self.last_tick_ms) >= interval {
            self.last_tick_ms = now;
            changed |= self.metered(|g| g.wm.tick_apps());
        }
        changed |= self.metered(|g| g.launchpad.tick());
        let sec = now.saturating_sub(self.started_ms) / 1000;
        if sec != self.last_sec {
            self.last_sec = sec;
            changed = true;
        }
        if let Some((_, t0)) = &self.toast {
            if now.saturating_sub(*t0) > 3500 {
                self.toast = None;
                changed = true;
            }
        }
        changed |= self.enforce_quota();
        if let Some(t0) = self.disk_dirty_since {
            if now.saturating_sub(t0) >= 1500 {
                self.save_disk();
            }
        }
        changed
    }

    fn is_animating(&self) -> bool {
        self.booting || self.wm.is_animating() || self.launchpad.is_animating()
    }

    /// Compone un fotograma completo del invitado en su framebuffer virtual.
    fn compose(&mut self, blink: bool, gmx: i32, gmy: i32, overlays: bool) {
        let ctx = self.ctx(blink);
        let theme = Theme::from_settings(self.theme_mode, self.accent);
        if self.booting {
            self.draw_boot();
            return;
        }
        self.canvas.blit_full(&self.wallpaper);
        if overlays && self.launchpad.is_visible() && !self.launchpad.is_animating() {
            self.launchpad.render(&mut self.canvas, gmx, gmy, blink);
        } else {
            self.wm.render(&mut self.canvas, &theme, &ctx, gmx, gmy);
            let running = self.wm.running_apps();
            Dock::render(&mut self.canvas, &theme, gmx, gmy, &running);
            self.wm.render_overlay_anims(&mut self.canvas);
            let title = self.wm.focused_app_title();
            self.menubar.render(&mut self.canvas, &theme, &title, gmx, gmy);
            if overlays && self.launchpad.is_visible() {
                self.launchpad.render(&mut self.canvas, gmx, gmy, blink);
            }
        }
        if !overlays {
            return;
        }
        if let Some((msg, _)) = &self.toast {
            let (tw, _) = measure_text(msg, FontStyle::Ui12);
            let bw = tw + 28;
            let bx = self.cfg.w - bw - 12;
            let by = 34;
            fill_rounded_rect(&mut self.canvas, bx, by, bw, 32, 9, Color::rgba(20, 22, 30, 235));
            stroke_rounded_rect(&mut self.canvas, bx, by, bw, 32, 9, Color::rgba(255, 255, 255, 40));
            draw_text(&mut self.canvas, bx + 14, by + 9, msg, FontStyle::Ui12, Color::WHITE);
        }
        if self.locked {
            let (w, h) = (self.cfg.w, self.cfg.h);
            self.canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(0, 0, 0, 150));
            draw_orbyt_logo(&mut self.canvas, w / 2, h / 2 - 30, 72, Color::WHITE);
            let msg = "Pantalla bloqueada — haz clic o pulsa Enter";
            let (tw, _) = measure_text(msg, FontStyle::Ui14);
            draw_text(&mut self.canvas, (w - tw) / 2, h / 2 + 24, msg, FontStyle::Ui14, Color::rgba(255, 255, 255, 220));
        }
    }

    /// Firmware virtual (POST) y después logo de arranque con barra de progreso.
    fn draw_boot(&mut self) {
        let (w, h) = (self.cfg.w, self.cfg.h);
        let elapsed = timer::uptime_ms().saturating_sub(self.boot_start);
        let t = ((elapsed * 1000) / self.boot_len.max(1)).min(1000) as i32;
        self.canvas.clear(Color::rgb(0, 0, 0));
        if t < 450 {
            let fg = Color::rgb(200, 205, 215);
            let hi = Color::rgb(168, 140, 255);
            let ok = Color::rgb(74, 222, 128);
            let counted = ((self.cfg.ram_mb as i64 * 1024 * t.min(300) as i64) / 300) as i64;
            let lines: [(String, Color); 6] = [
                (String::from("Oreo Virtual Firmware 1.0 — Orbyt Recursive Emulator"), hi),
                (format!("Maquina: {}", self.cfg.name), fg),
                (format!("vCPU: {} x Orbyt Virtual Core", self.cfg.cpus), fg),
                (format!("Memoria: {} KB {}", counted, if t >= 300 { "OK" } else { "" }), if t >= 300 { ok } else { fg }),
                (format!("Pantalla: {}x{} 32bpp (framebuffer virtual)", w, h), fg),
                (String::from("Cargando OrbytOS desde oreo-disk0..."), fg),
            ];
            let shown = (1 + (t as usize * lines.len()) / 380).min(lines.len());
            for (i, (line, col)) in lines.iter().take(shown).enumerate() {
                draw_text(&mut self.canvas, 24, 24 + i as i32 * 22, line, FontStyle::Mono14, *col);
            }
        } else {
            let p = ((t - 450) * 1000) / 550;
            draw_orbyt_logo(&mut self.canvas, w / 2, h / 2 - 20, 72, Color::WHITE);
            let bw = 180.min(w / 3);
            let bx = (w - bw) / 2;
            let by = h / 2 + 46;
            fill_rounded_rect(&mut self.canvas, bx, by, bw, 5, 2, Color::rgba(255, 255, 255, 50));
            let fw = ((bw * p) / 1000).clamp(5, (bw).max(5));
            fill_rounded_rect(&mut self.canvas, bx, by, fw, 5, 2, Color::WHITE);
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        if self.world.mounted {
            self.world.swap();
        }
        // Las apps se cierran dentro de su propio mundo (pueden escribir al cerrarse).
        self.metered(|g| g.kill_all_windows());
        if self.disk_dirty_since.is_some() {
            self.save_disk();
        }
        RUNNING_VMS.fetch_sub(1, Ordering::AcqRel);
    }
}

// ───────────────────────────── App anfitriona ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Library,
    Create,
}

struct Form {
    name: String,
    ram: usize,
    cpu: usize,
    res: usize,
    dark: bool,
    wallpaper: usize,
}

impl Form {
    fn new(n: usize) -> Self {
        Self {
            name: format!("OrbytOS {}", n + 1),
            ram: 2,
            cpu: 1,
            res: 1,
            dark: true,
            wallpaper: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum Hit {
    None,
    Vm(usize),
    New,
    Start,
    Delete,
    Ram(usize),
    Cpu(usize),
    Res(usize),
    Theme(bool),
    Wallpaper(usize),
    Cancel,
    Create,
    Restart,
    PowerOff,
    Screen,
}

pub struct OreoApp {
    vms: Vec<VmConfig>,
    selected: usize,
    mode: Mode,
    form: Form,
    error: Option<String>,
    guest: RefCell<Option<Box<Guest>>>,
    format: Cell<PixelFormat>,
}

impl OreoApp {
    pub fn new() -> Self {
        let _ = fs::mkdir(VMS_DIR);
        let vms = list_vms();
        let mode = if vms.is_empty() { Mode::Create } else { Mode::Library };
        Self {
            form: Form::new(vms.len()),
            vms,
            selected: 0,
            mode,
            error: None,
            guest: RefCell::new(None),
            format: Cell::new(PixelFormat::Bgrx),
        }
    }

    pub fn is_running(&self) -> bool {
        self.guest.borrow().is_some()
    }

    pub fn is_animating(&self) -> bool {
        self.guest.borrow().as_ref().map(|g| g.is_animating()).unwrap_or(false)
    }

    pub fn tick(&mut self) -> bool {
        let g = self.guest.get_mut();
        let Some(guest) = g.as_mut() else { return false };
        let changed = guest.tick();
        if guest.power_off {
            *g = None;
            return true;
        }
        changed
    }

    // ── Geometría ──

    fn screen_area(rect: Rect) -> Rect {
        Rect::new(rect.x, rect.y + TOOLBAR_H, rect.w, (rect.h - TOOLBAR_H).max(1))
    }

    /// Rectángulo donde se dibuja la pantalla del invitado (1:1 si cabe, si no escalado).
    fn screen_dst(rect: Rect, gw: i32, gh: i32) -> Rect {
        let area = Self::screen_area(rect);
        let pad = 10;
        let aw = (area.w - pad * 2).max(1);
        let ah = (area.h - pad * 2).max(1);
        let (dw, dh) = if gw <= aw && gh <= ah {
            (gw, gh)
        } else if gw * ah > gh * aw {
            (aw, (gh * aw) / gw)
        } else {
            ((gw * ah) / gh, ah)
        };
        Rect::new(area.x + (area.w - dw) / 2, area.y + (area.h - dh) / 2, dw.max(1), dh.max(1))
    }

    fn to_guest(rect: Rect, gw: i32, gh: i32, mx: i32, my: i32) -> Option<(i32, i32)> {
        let d = Self::screen_dst(rect, gw, gh);
        if !d.contains(mx, my) {
            return None;
        }
        Some((((mx - d.x) * gw) / d.w, ((my - d.y) * gh) / d.h))
    }

    fn to_guest_clamped(rect: Rect, gw: i32, gh: i32, mx: i32, my: i32) -> (i32, i32) {
        let d = Self::screen_dst(rect, gw, gh);
        (
            (((mx - d.x) * gw) / d.w).clamp(0, (gw - 1).max(0)),
            (((my - d.y) * gh) / d.h).clamp(0, (gh - 1).max(0)),
        )
    }

    fn toolbar_buttons(rect: Rect) -> (Rect, Rect) {
        let y = rect.y + 7;
        let off = Rect::new(rect.right() - 96, y, 84, 26);
        let rst = Rect::new(off.x - 92, y, 84, 26);
        (rst, off)
    }

    fn row_rect(rect: Rect, i: usize) -> Rect {
        Rect::new(rect.x + 10, rect.y + 48 + i as i32 * 56, SIDEBAR_W - 20, 50)
    }

    fn new_button(rect: Rect) -> Rect {
        Rect::new(rect.x + 12, rect.bottom() - 50, SIDEBAR_W - 24, 36)
    }

    fn pane(rect: Rect) -> Rect {
        Rect::new(rect.x + SIDEBAR_W, rect.y, (rect.w - SIDEBAR_W).max(1), rect.h)
    }

    fn form_row_y(pane: Rect, row: i32) -> i32 {
        pane.y + 66 + row * 48
    }

    fn chip(pane: Rect, row: i32, i: usize) -> Rect {
        Rect::new(pane.x + 150 + i as i32 * 96, Self::form_row_y(pane, row), 88, 30)
    }

    fn form_buttons(pane: Rect) -> (Rect, Rect) {
        let y = Self::form_row_y(pane, 6) + 20;
        let cancel = Rect::new(pane.x + 150, y, 110, 34);
        let create = Rect::new(cancel.right() + 10, y, 150, 34);
        (cancel, create)
    }

    fn detail_buttons(pane: Rect) -> (Rect, Rect) {
        let y = pane.y + 262;
        let start = Rect::new(pane.x + 32, y, 150, 36);
        let del = Rect::new(start.right() + 10, y, 110, 36);
        (start, del)
    }

    fn hit(&self, rect: Rect, mx: i32, my: i32) -> Hit {
        if let Some(g) = self.guest.borrow().as_ref() {
            let (rst, off) = Self::toolbar_buttons(rect);
            if rst.contains(mx, my) {
                return Hit::Restart;
            }
            if off.contains(mx, my) {
                return Hit::PowerOff;
            }
            if Self::screen_dst(rect, g.cfg.w, g.cfg.h).contains(mx, my) {
                return Hit::Screen;
            }
            return Hit::None;
        }
        if Self::new_button(rect).contains(mx, my) {
            return Hit::New;
        }
        for i in 0..self.vms.len() {
            if Self::row_rect(rect, i).contains(mx, my) {
                return Hit::Vm(i);
            }
        }
        let pane = Self::pane(rect);
        match self.mode {
            Mode::Create => {
                for i in 0..RAM_OPTS.len() {
                    if Self::chip(pane, 1, i).contains(mx, my) {
                        return Hit::Ram(i);
                    }
                }
                for i in 0..CPU_OPTS.len() {
                    if Self::chip(pane, 2, i).contains(mx, my) {
                        return Hit::Cpu(i);
                    }
                }
                for i in 0..RES_OPTS.len() {
                    if Self::chip(pane, 3, i).contains(mx, my) {
                        return Hit::Res(i);
                    }
                }
                for i in 0..2 {
                    if Self::chip(pane, 4, i).contains(mx, my) {
                        return Hit::Theme(i == 0);
                    }
                }
                for i in 0..WallpaperKind::ALL.len() {
                    if Self::chip(pane, 5, i).contains(mx, my) {
                        return Hit::Wallpaper(i);
                    }
                }
                let (cancel, create) = Self::form_buttons(pane);
                if cancel.contains(mx, my) {
                    return Hit::Cancel;
                }
                if create.contains(mx, my) {
                    return Hit::Create;
                }
            }
            Mode::Library => {
                if !self.vms.is_empty() {
                    let (start, del) = Self::detail_buttons(pane);
                    if start.contains(mx, my) {
                        return Hit::Start;
                    }
                    if del.contains(mx, my) {
                        return Hit::Delete;
                    }
                }
            }
        }
        Hit::None
    }

    // ── Acciones ──

    fn create_vm(&mut self) {
        let name = String::from(self.form.name.trim());
        if name.is_empty() {
            self.error = Some(String::from("Ponle un nombre a la máquina"));
            return;
        }
        let (w, h) = RES_OPTS[self.form.res];
        let ram_mb = RAM_OPTS[self.form.ram];
        let need = VmConfig::framebuffer_bytes(w, h) + 3 * MIB;
        if (ram_mb as i64) * MIB < need {
            self.error = Some(format!(
                "{}×{} necesita al menos {} MB de RAM (pantalla virtual + sistema)",
                w,
                h,
                (need + MIB - 1) / MIB
            ));
            return;
        }
        let mut id = orp::sanitize_id(&name);
        let base = id.clone();
        let mut n = 2;
        while fs::exists(&format!("{}/{}.oreovm", VMS_DIR, id)) {
            id = format!("{}_{}", base, n);
            n += 1;
        }
        let cfg = VmConfig {
            id,
            name,
            ram_mb,
            cpus: CPU_OPTS[self.form.cpu],
            w,
            h,
            dark: self.form.dark,
            wallpaper: WallpaperKind::ALL[self.form.wallpaper],
        };
        let _ = fs::mkdir(VMS_DIR);
        if let Err(e) = fs::write_file(&cfg.path(), cfg.encode().as_bytes()) {
            self.error = Some(format!("No se pudo guardar la VM: {}", e));
            return;
        }
        persist::mark_dirty();
        let new_id = cfg.id.clone();
        self.vms = list_vms();
        self.selected = self.vms.iter().position(|v| v.id == new_id).unwrap_or(0);
        self.mode = Mode::Library;
        self.error = None;
    }

    fn delete_selected(&mut self) {
        if let Some(cfg) = self.vms.get(self.selected) {
            let _ = fs::remove(&cfg.path());
            let _ = fs::remove(&cfg.disk_path());
            persist::mark_dirty();
        }
        self.vms = list_vms();
        self.selected = self.selected.min(self.vms.len().saturating_sub(1));
        self.error = None;
    }

    fn start_selected(&mut self) {
        let Some(cfg) = self.vms.get(self.selected).cloned() else { return };
        if RUNNING_VMS.load(Ordering::Acquire) >= MAX_RUNNING {
            self.error = Some(format!("Ya hay {} máquinas encendidas (máximo)", MAX_RUNNING));
            return;
        }
        let fb = VmConfig::framebuffer_bytes(cfg.w, cfg.h);
        let free = memory::raw_stats().heap_free_bytes as i64;
        if free < fb + 6 * MIB {
            self.error = Some(format!(
                "El anfitrión solo tiene {} MB libres; esta VM necesita {} MB para arrancar",
                fmt_mb(free),
                fmt_mb(fb + 6 * MIB)
            ));
            return;
        }
        RUNNING_VMS.fetch_add(1, Ordering::AcqRel);
        let before = heap_used();
        let mut guest = Box::new(Guest::new(cfg, self.format.get()));
        guest.mem_bytes = (heap_used() - before).max(0);
        *self.guest.get_mut() = Some(guest);
        self.error = None;
    }

    // ── Eventos ──

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        match self.hit(rect, mx, my) {
            Hit::None => {}
            Hit::Vm(i) => {
                self.selected = i;
                self.mode = Mode::Library;
                self.error = None;
            }
            Hit::New => {
                self.form = Form::new(self.vms.len());
                self.mode = Mode::Create;
                self.error = None;
            }
            Hit::Start => self.start_selected(),
            Hit::Delete => self.delete_selected(),
            Hit::Ram(i) => self.form.ram = i,
            Hit::Cpu(i) => self.form.cpu = i,
            Hit::Res(i) => self.form.res = i,
            Hit::Theme(d) => self.form.dark = d,
            Hit::Wallpaper(i) => self.form.wallpaper = i,
            Hit::Cancel => {
                self.mode = Mode::Library;
                self.error = None;
            }
            Hit::Create => self.create_vm(),
            Hit::Restart => {
                if let Some(g) = self.guest.get_mut().as_mut() {
                    g.reboot();
                }
            }
            Hit::PowerOff => *self.guest.get_mut() = None,
            Hit::Screen => {
                if let Some(g) = self.guest.get_mut().as_mut() {
                    if let Some((gx, gy)) = Self::to_guest(rect, g.cfg.w, g.cfg.h, mx, my) {
                        g.mouse_down(gx, gy);
                    }
                }
            }
        }
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, rect: Rect, mx: i32, my: i32) -> bool {
        let Some(g) = self.guest.get_mut().as_mut() else { return false };
        let (gx, gy) = Self::to_guest_clamped(rect, g.cfg.w, g.cfg.h, mx, my);
        g.mouse_drag(gx, gy)
    }

    pub fn on_mouse_up(&mut self) {
        if let Some(g) = self.guest.get_mut().as_mut() {
            g.metered(|g| g.wm.on_mouse_up());
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if let Some(g) = self.guest.get_mut().as_mut() {
            g.key(key);
            return AppAction::None;
        }
        if !key.pressed {
            return AppAction::None;
        }
        if self.mode == Mode::Library {
            match key.code {
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => self.selected = (self.selected + 1).min(self.vms.len().saturating_sub(1)),
                KeyCode::Enter => self.start_selected(),
                KeyCode::Char('n') | KeyCode::Char('N') if key.ctrl => {
                    self.form = Form::new(self.vms.len());
                    self.mode = Mode::Create;
                    self.error = None;
                }
                _ => {}
            }
            return AppAction::None;
        }
        match key.code {
            KeyCode::Backspace => {
                self.form.name.pop();
            }
            KeyCode::Enter => self.create_vm(),
            KeyCode::Escape => {
                if !self.vms.is_empty() {
                    self.mode = Mode::Library;
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.form.name.chars().count() < 28 => {
                self.form.name.push(c);
            }
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, rect: Rect, mx: i32, my: i32, delta: i32) {
        if let Some(g) = self.guest.get_mut().as_mut() {
            if let Some((gx, gy)) = Self::to_guest(rect, g.cfg.w, g.cfg.h, mx, my) {
                g.scroll(gx, gy, delta);
            }
        }
    }

    // ── Dibujo ──

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.format.set(canvas.format);
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
        let mut guest = self.guest.borrow_mut();
        if let Some(g) = guest.as_mut() {
            Self::render_running(g, canvas, rect, theme, ctx);
            return;
        }
        drop(guest);
        self.render_sidebar(canvas, rect, theme);
        let pane = Self::pane(rect);
        match self.mode {
            Mode::Create => self.render_form(canvas, pane, theme),
            Mode::Library => self.render_details(canvas, pane, theme),
        }
    }

    fn render_running(g: &mut Guest, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        // Barra de herramientas
        canvas.fill_rect(rect.x, rect.y, rect.w, TOOLBAR_H, theme.surface_elevated);
        canvas.fill_rect(rect.x, rect.y + TOOLBAR_H - 1, rect.w, 1, theme.divider);
        let dot = if g.booting { Color::rgb(250, 204, 21) } else { Color::rgb(74, 222, 128) };
        fill_circle_aa(canvas, rect.x + 18, rect.y + TOOLBAR_H / 2, 5, dot);
        draw_text(canvas, rect.x + 32, rect.y + 12, &g.cfg.name, FontStyle::Ui14Bold, theme.text_primary);
        let (nw, _) = measure_text(&g.cfg.name, FontStyle::Ui14Bold);
        let up = timer::uptime_ms().saturating_sub(g.started_ms) / 1000;
        let status = if g.booting {
            String::from("Arrancando…")
        } else {
            format!(
                "RAM {} / {} MB  ·  {} vCPU  ·  {}×{}  ·  {:02}:{:02}",
                fmt_mb(g.mem_bytes),
                g.cfg.ram_mb,
                g.cfg.cpus,
                g.cfg.w,
                g.cfg.h,
                up / 60,
                up % 60
            )
        };
        draw_text(canvas, rect.x + 44 + nw, rect.y + 13, &status, FontStyle::Ui12, theme.text_secondary);

        // Medidor de RAM
        let (rst, off) = Self::toolbar_buttons(rect);
        let bar_w = 90;
        let bar_x = rst.x - bar_w - 14;
        let pct = ((g.mem_bytes * 1000) / g.quota().max(1)).clamp(0, 1000) as i32;
        fill_rounded_rect(canvas, bar_x, rect.y + 18, bar_w, 5, 2, theme.divider);
        let bar_col = if pct > 850 { Color::rgb(248, 113, 113) } else { theme.accent };
        fill_rounded_rect(canvas, bar_x, rect.y + 18, ((bar_w * pct) / 1000).max(4), 5, 2, bar_col);

        for (r, label, danger) in [(rst, "Reiniciar", false), (off, "Apagar", true)] {
            let bg = if danger { Color::rgb(220, 38, 38) } else { theme.surface_hover };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, bg);
            let (tw, _) = measure_text(label, FontStyle::Ui12);
            let fg = if danger { Color::WHITE } else { theme.text_primary };
            draw_text(canvas, r.x + (r.w - tw) / 2, r.y + 7, label, FontStyle::Ui12, fg);
        }

        // Pantalla del invitado
        let area = Self::screen_area(rect);
        canvas.fill_rect(area.x, area.y, area.w, area.h, Color::rgb(10, 10, 14));
        let dst = Self::screen_dst(rect, g.cfg.w, g.cfg.h);
        let (hmx, hmy) = ps2::current_mouse_pos();
        let (gmx, gmy) = Self::to_guest(rect, g.cfg.w, g.cfg.h, hmx, hmy).unwrap_or((-1, -1));
        g.metered(|g| g.compose(ctx.cursor_blink_on, gmx, gmy, true));
        canvas.blit_pixels_scaled_alpha(dst, g.cfg.w, g.cfg.h, &g.canvas.pixels, 255, 6);
        stroke_rounded_rect(canvas, dst.x - 1, dst.y - 1, dst.w + 2, dst.h + 2, 7, Color::rgba(255, 255, 255, 30));
    }

    fn render_sidebar(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W - 1, rect.y, 1, rect.h, theme.divider);
        draw_text(canvas, rect.x + 16, rect.y + 18, "Máquinas virtuales", FontStyle::Ui14Bold, theme.text_primary);
        for (i, vm) in self.vms.iter().enumerate() {
            let r = Self::row_rect(rect, i);
            if r.bottom() > Self::new_button(rect).y - 6 {
                break;
            }
            let sel = self.mode == Mode::Library && i == self.selected;
            if sel {
                crate::liquidkit::select(canvas, "oreo.vms", i as u64, orbyt_gfx::Rect::new(r.x, r.y, r.w, r.h), 9, theme.accent.with_alpha(60));
            }
            draw_vm_glyph(canvas, r.x + 10, r.y + 11, 28, vm.dark);
            draw_text(canvas, r.x + 48, r.y + 9, &vm.name, FontStyle::Ui14, theme.text_primary);
            draw_text(canvas, r.x + 48, r.y + 28, &vm.summary(), FontStyle::Ui12, theme.text_muted);
        }
        let nb = Self::new_button(rect);
        fill_rounded_rect(canvas, nb.x, nb.y, nb.w, nb.h, 9, theme.accent);
        let label = "+  Nueva máquina";
        let (tw, _) = measure_text(label, FontStyle::Ui14);
        draw_text(canvas, nb.x + (nb.w - tw) / 2, nb.y + 10, label, FontStyle::Ui14, Color::WHITE);
    }

    fn render_chip(canvas: &mut Canvas, r: Rect, label: &str, on: bool, theme: &Theme) {
        if on {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.accent);
        } else {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.divider);
        }
        let (tw, _) = measure_text(label, FontStyle::Ui12);
        let fg = if on { Color::WHITE } else { theme.text_primary };
        draw_text(canvas, r.x + (r.w - tw) / 2, r.y + 9, label, FontStyle::Ui12, fg);
    }

    fn render_form(&self, canvas: &mut Canvas, pane: Rect, theme: &Theme) {
        let x = pane.x + 32;
        draw_text(canvas, x, pane.y + 22, "Nueva máquina virtual", FontStyle::Ui14Bold, theme.text_primary);
        let labels = ["Nombre", "Memoria RAM", "vCPU", "Pantalla", "Tema", "Fondo"];
        for (row, label) in labels.iter().enumerate() {
            draw_text(canvas, x, Self::form_row_y(pane, row as i32) + 8, label, FontStyle::Ui14, theme.text_secondary);
        }
        // Nombre
        let nf = Rect::new(pane.x + 150, Self::form_row_y(pane, 0), 280, 30);
        fill_rounded_rect(canvas, nf.x, nf.y, nf.w, nf.h, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, nf.x, nf.y, nf.w, nf.h, 8, theme.accent);
        draw_text(canvas, nf.x + 10, nf.y + 8, &self.form.name, FontStyle::Ui14, theme.text_primary);
        let (tw, _) = measure_text(&self.form.name, FontStyle::Ui14);
        if (timer::uptime_ms() / 500) % 2 == 0 {
            canvas.fill_rect(nf.x + 11 + tw, nf.y + 7, 1, 16, theme.text_primary);
        }

        for (i, mb) in RAM_OPTS.iter().enumerate() {
            Self::render_chip(canvas, Self::chip(pane, 1, i), &format!("{} MB", mb), i == self.form.ram, theme);
        }
        for (i, c) in CPU_OPTS.iter().enumerate() {
            Self::render_chip(canvas, Self::chip(pane, 2, i), &format!("{}", c), i == self.form.cpu, theme);
        }
        for (i, (w, h)) in RES_OPTS.iter().enumerate() {
            Self::render_chip(canvas, Self::chip(pane, 3, i), &format!("{}×{}", w, h), i == self.form.res, theme);
        }
        Self::render_chip(canvas, Self::chip(pane, 4, 0), "Oscuro", self.form.dark, theme);
        Self::render_chip(canvas, Self::chip(pane, 4, 1), "Claro", !self.form.dark, theme);
        for (i, k) in WallpaperKind::ALL.iter().enumerate() {
            Self::render_chip(canvas, Self::chip(pane, 5, i), wallpaper_name(*k), i == self.form.wallpaper, theme);
        }

        let (w, h) = RES_OPTS[self.form.res];
        let fb = VmConfig::framebuffer_bytes(w, h);
        let hint = format!(
            "La pantalla virtual ocupa {} MB de la RAM de la VM. Heap libre del anfitrión: {} MB.",
            fmt_mb(fb),
            fmt_mb(memory::raw_stats().heap_free_bytes as i64)
        );
        draw_text(canvas, x, Self::form_row_y(pane, 6) - 4, &hint, FontStyle::Ui12, theme.text_muted);

        let (cancel, create) = Self::form_buttons(pane);
        if !self.vms.is_empty() {
            fill_rounded_rect(canvas, cancel.x, cancel.y, cancel.w, cancel.h, 9, theme.surface_hover);
            let (tw, _) = measure_text("Cancelar", FontStyle::Ui14);
            draw_text(canvas, cancel.x + (cancel.w - tw) / 2, cancel.y + 10, "Cancelar", FontStyle::Ui14, theme.text_primary);
        }
        fill_rounded_rect(canvas, create.x, create.y, create.w, create.h, 9, theme.accent);
        let (tw, _) = measure_text("Crear máquina", FontStyle::Ui14);
        draw_text(canvas, create.x + (create.w - tw) / 2, create.y + 10, "Crear máquina", FontStyle::Ui14, Color::WHITE);

        if let Some(err) = &self.error {
            draw_text(canvas, x, create.bottom() + 16, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
        }
    }

    fn render_details(&self, canvas: &mut Canvas, pane: Rect, theme: &Theme) {
        let x = pane.x + 32;
        let Some(vm) = self.vms.get(self.selected) else {
            draw_app_icon(canvas, x, pane.y + 32, AppIconKind::Oreo);
            draw_text(canvas, x, pane.y + 100, "Aún no hay máquinas virtuales", FontStyle::Ui14Bold, theme.text_primary);
            draw_text(canvas, x, pane.y + 124, "Pulsa \"+ Nueva máquina\" para crear una.", FontStyle::Ui12, theme.text_muted);
            return;
        };
        draw_app_icon(canvas, x, pane.y + 28, AppIconKind::Oreo);
        draw_text(canvas, x + 64, pane.y + 34, &vm.name, FontStyle::Ui14Bold, theme.text_primary);
        draw_text(canvas, x + 64, pane.y + 56, &format!("{}/{}.oreovm", VMS_DIR, vm.id), FontStyle::Ui12, theme.text_muted);

        let specs = [
            ("Memoria", format!("{} MB", vm.ram_mb)),
            ("vCPU", format!("{}", vm.cpus)),
            ("Pantalla", format!("{}×{}", vm.w, vm.h)),
            ("Tema", String::from(if vm.dark { "Oscuro" } else { "Claro" })),
            ("Fondo", String::from(wallpaper_name(vm.wallpaper))),
        ];
        let card_w = ((pane.w - 64 - 4 * 10) / 5).clamp(80, 130);
        for (i, (k, v)) in specs.iter().enumerate() {
            let cx = x + i as i32 * (card_w + 10);
            let cy = pane.y + 100;
            fill_rounded_rect(canvas, cx, cy, card_w, 62, 10, theme.surface_elevated);
            draw_text(canvas, cx + 12, cy + 12, k, FontStyle::Ui12, theme.text_muted);
            draw_text(canvas, cx + 12, cy + 33, v, FontStyle::Ui14Bold, theme.text_primary);
        }
        let info = [
            "Arranca una instancia propia del escritorio de OrbytOS: ventanas, Dock, Launchpad,",
            "tema y fondo independientes. La RAM se mide sobre el heap real del kernel y se limita",
            "a la cuota elegida. Comparte con el anfitrión el kernel, OrbytFS y la red.",
        ];
        for (i, line) in info.iter().enumerate() {
            draw_text(canvas, x, pane.y + 186 + i as i32 * 20, line, FontStyle::Ui12, theme.text_secondary);
        }

        let (start, del) = Self::detail_buttons(pane);
        fill_rounded_rect(canvas, start.x, start.y, start.w, start.h, 9, theme.accent);
        let (tw, _) = measure_text("Iniciar", FontStyle::Ui14);
        draw_text(canvas, start.x + (start.w - tw) / 2, start.y + 10, "Iniciar", FontStyle::Ui14, Color::WHITE);
        fill_rounded_rect(canvas, del.x, del.y, del.w, del.h, 9, theme.surface_hover);
        let (tw, _) = measure_text("Eliminar", FontStyle::Ui14);
        draw_text(canvas, del.x + (del.w - tw) / 2, del.y + 10, "Eliminar", FontStyle::Ui14, Color::rgb(248, 113, 113));

        if let Some(err) = &self.error {
            draw_text(canvas, x, start.bottom() + 16, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
        }
    }
}

/// Pequeño monitor con una pantalla anidada (icono de fila de VM).
fn draw_vm_glyph(canvas: &mut Canvas, x: i32, y: i32, size: i32, dark: bool) {
    let h = (size * 3) / 4;
    let bg = if dark { Color::rgb(30, 27, 75) } else { Color::rgb(224, 231, 255) };
    fill_rounded_rect(canvas, x, y, size, h, 4, Color::rgb(99, 102, 241));
    fill_rounded_rect(canvas, x + 3, y + 3, size - 6, h - 6, 2, bg);
    fill_rounded_rect(canvas, x + size / 2 - 5, y + h / 2 - 3, 10, 6, 1, Color::rgb(167, 139, 250));
    canvas.fill_rect(x + size / 2 - 1, y + h, 2, 3, Color::rgb(99, 102, 241));
    canvas.fill_rect(x + size / 2 - 6, y + h + 3, 12, 2, Color::rgb(99, 102, 241));
}

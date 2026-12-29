//! CraftSetup.exe — instala Craft para OrbytOS como una app normal de Windows.
//!
//! Instalación por usuario (sin permisos de administrador) en `%LOCALAPPDATA%\Programs\Craft para OrbytOS`:
//! copia CraftOrbytOS.exe y WebView2Loader.dll (van dentro de este .exe), crea el acceso directo del menú Inicio
//! (y, si se quiere, el del escritorio) y registra la app en «Aplicaciones instaladas» con su desinstalador.
//! Así Craft se puede anclar a la barra de tareas y al Inicio como cualquier otra app.
//!
//! Uso: `CraftSetup.exe` (con ventanas) · `--silent` (sin preguntar) · `--uninstall [--silent]`.
//! Los proyectos (`%USERPROFILE%\CraftOrbytOS`) no se tocan nunca, ni al desinstalar.

#![windows_subsystem = "windows"]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{BOOL, HANDLE, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, SW_SHOWNORMAL, WM_CLOSE};

const APP_NAME: &str = "Craft para OrbytOS";
const EXE_NAME: &str = "CraftOrbytOS.exe";
const UNINSTALLER: &str = "Desinstalar.exe";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const REG_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\CraftOrbytOS";
const WEBVIEW2_ID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

static CRAFT_EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/CraftOrbytOS.exe"));
static LOADER_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/WebView2Loader.dll"));

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ID_INSTALL: i32 = 100;
const ID_OPEN: i32 = 101;
const ID_UNINSTALL: i32 = 102;
const ID_RETRY: i32 = 103;
const ID_CONTINUE: i32 = 104;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

// ───────────────────────── carpetas ─────────────────────────

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), HANDLE::default()).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Fixed install folder. Never taken from the command line: the uninstaller only ever deletes this one.
fn install_dir() -> PathBuf {
    known_folder(&FOLDERID_UserProgramFiles)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Programs")))
        .expect("no encuentro %LOCALAPPDATA%")
        .join(APP_NAME)
}

fn start_menu_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs).map(|p| p.join(format!("{}.lnk", APP_NAME)))
}

fn desktop_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop).map(|p| p.join(format!("{}.lnk", APP_NAME)))
}

// ───────────────────────── diálogos ─────────────────────────

unsafe extern "system" fn dialog_callback(_: HWND, msg: TASKDIALOG_NOTIFICATIONS, _: WPARAM, lparam: LPARAM, _: isize) -> windows::core::HRESULT {
    if msg == TDN_HYPERLINK_CLICKED {
        ShellExecuteW(None, windows::core::w!("open"), PCWSTR(lparam.0 as *const u16), None, None, SW_SHOWNORMAL);
    }
    S_OK
}

struct Dialog<'a> {
    heading: &'a str,
    text: &'a str,
    buttons: &'a [(i32, &'a str)],
    cancel: bool,
    check: Option<(&'a str, bool)>,
    footer: Option<&'a str>,
    warning: bool,
}

impl<'a> Dialog<'a> {
    fn new(heading: &'a str, text: &'a str) -> Self {
        Dialog { heading, text, buttons: &[], cancel: false, check: None, footer: None, warning: false }
    }

    /// Shows the dialog; returns (button pressed, checkbox ticked). Cancel / closing gives IDCANCEL (2).
    fn show(&self) -> (i32, bool) {
        // Not just APP_NAME: Craft's own window is found by that exact title.
        let title = wide(format!("Instalador de {}", APP_NAME));
        let heading = wide(self.heading);
        let text = wide(self.text);
        let labels: Vec<Vec<u16>> = self.buttons.iter().map(|(_, l)| wide(l)).collect();
        let buttons: Vec<TASKDIALOG_BUTTON> = self
            .buttons
            .iter()
            .zip(&labels)
            .map(|((id, _), l)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(l.as_ptr()) })
            .collect();
        let check = self.check.map(|(t, _)| wide(t));
        let footer = self.footer.map(wide);
        unsafe {
            let mut cfg = TASKDIALOGCONFIG::default();
            cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
            cfg.hInstance = GetModuleHandleW(None).unwrap_or_default().into();
            cfg.dwFlags = TDF_ENABLE_HYPERLINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
            if self.buttons.len() > 1 {
                cfg.dwFlags = cfg.dwFlags | TDF_USE_COMMAND_LINKS;
            }
            if self.check.map_or(false, |(_, on)| on) {
                cfg.dwFlags = cfg.dwFlags | TDF_VERIFICATION_FLAG_CHECKED;
            }
            cfg.dwCommonButtons = if self.cancel { TDCBF_CANCEL_BUTTON } else if self.buttons.is_empty() { TDCBF_CLOSE_BUTTON } else { TASKDIALOG_COMMON_BUTTON_FLAGS(0) };
            cfg.pszWindowTitle = PCWSTR(title.as_ptr());
            cfg.Anonymous1.pszMainIcon = if self.warning { TD_WARNING_ICON } else { PCWSTR(1 as *const u16) }; // our icon (resource 1)
            cfg.pszMainInstruction = PCWSTR(heading.as_ptr());
            cfg.pszContent = PCWSTR(text.as_ptr());
            cfg.cButtons = buttons.len() as u32;
            cfg.pButtons = buttons.as_ptr();
            cfg.nDefaultButton = self.buttons.first().map_or(0, |b| b.0);
            if let Some(c) = &check {
                cfg.pszVerificationText = PCWSTR(c.as_ptr());
            }
            if let Some(f) = &footer {
                cfg.pszFooter = PCWSTR(f.as_ptr());
                cfg.Anonymous2.pszFooterIcon = TD_INFORMATION_ICON;
            }
            cfg.pfCallback = Some(dialog_callback);
            let mut pressed = 0i32;
            let mut checked = BOOL(0);
            if TaskDialogIndirect(&cfg, Some(&mut pressed), None, Some(&mut checked)).is_err() {
                return (2, false);
            }
            (pressed, checked.as_bool())
        }
    }
}

fn error_box(heading: &str, text: &str) {
    let mut d = Dialog::new(heading, text);
    d.warning = true;
    d.show();
}

// ───────────────────────── registro ─────────────────────────

fn reg_set(key: HKEY, name: &str, value: &str) {
    let v = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR(wide(name).as_ptr()), 0, REG_SZ, Some(bytes));
    }
}

fn reg_set_dword(key: HKEY, name: &str, value: u32) {
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR(wide(name).as_ptr()), 0, REG_DWORD, Some(&value.to_le_bytes()));
    }
}

fn webview2_installed() -> bool {
    let paths = [
        (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{}", WEBVIEW2_ID)),
        (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{}", WEBVIEW2_ID)),
        (HKEY_CURRENT_USER, format!(r"Software\Microsoft\EdgeUpdate\Clients\{}", WEBVIEW2_ID)),
    ];
    paths.iter().any(|(root, sub)| {
        let mut buf = [0u16; 64];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(*root, PCWSTR(wide(sub).as_ptr()), windows::core::w!("pv"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
        r.is_ok() && buf[0] != 0 && String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]) != "0.0.0.0"
    })
}

fn register_uninstaller(dir: &Path) {
    let exe = dir.join(EXE_NAME);
    let un = dir.join(UNINSTALLER);
    let size_kb = ((CRAFT_EXE.len() + LOADER_DLL.len()) / 1024) as u32 + std::fs::metadata(&un).map(|m| m.len() / 1024).unwrap_or(0) as u32;
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(REG_KEY).as_ptr()), 0, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).is_err() {
            return;
        }
        reg_set(key, "DisplayName", APP_NAME);
        reg_set(key, "DisplayVersion", VERSION);
        reg_set(key, "Publisher", "OrbytOS");
        reg_set(key, "DisplayIcon", &format!("{},0", exe.display()));
        reg_set(key, "InstallLocation", &dir.display().to_string());
        reg_set(key, "UninstallString", &format!("\"{}\" --uninstall", un.display()));
        reg_set(key, "QuietUninstallString", &format!("\"{}\" --uninstall --silent", un.display()));
        reg_set(key, "URLInfoAbout", "https://store.erikhub.com/");
        reg_set(key, "InstallDate", &today());
        reg_set_dword(key, "EstimatedSize", size_kb);
        reg_set_dword(key, "NoModify", 1);
        reg_set_dword(key, "NoRepair", 1);
        let _ = RegCloseKey(key);
    }
}

fn is_installed() -> bool {
    let mut key = HKEY::default();
    let ok = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(REG_KEY).as_ptr()), 0, KEY_READ, &mut key).is_ok() };
    if ok {
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    ok || install_dir().join(EXE_NAME).exists()
}

/// yyyymmdd (UTC) without pulling in a date crate.
fn today() -> String {
    let days = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) / 86400) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{:04}{:02}{:02}", y, m, d)
}

// ───────────────────────── accesos directos ─────────────────────────

fn create_shortcut(link: &Path, target: &Path, dir: &Path) -> windows::core::Result<()> {
    unsafe {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(PCWSTR(wide(target).as_ptr()))?;
        sl.SetWorkingDirectory(PCWSTR(wide(dir).as_ptr()))?;
        sl.SetDescription(windows::core::w!("Crea apps para OrbytOS"))?;
        sl.SetIconLocation(PCWSTR(wide(target).as_ptr()), 0)?;
        let pf: IPersistFile = sl.cast()?;
        if let Some(parent) = link.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        pf.Save(PCWSTR(wide(link).as_ptr()), true)
    }
}

fn refresh_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

// ───────────────────────── Craft abierto ─────────────────────────

/// Asks a running Craft to close (it saves unsaved work first) and waits until its files are free.
fn close_running_craft(dir: &Path) -> bool {
    let title = wide(APP_NAME);
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, PCWSTR(title.as_ptr())) {
            if !hwnd.is_invalid() {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    let exe = dir.join(EXE_NAME);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        // A running .exe can't be opened for writing, so this tells us whether Craft has exited.
        if !exe.exists() || std::fs::OpenOptions::new().write(true).open(&exe).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ───────────────────────── instalar ─────────────────────────

fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("nuevo");
    std::fs::write(&tmp, data)?;
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    std::fs::rename(&tmp, path)
}

fn install_files(dir: &Path, desktop: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("No se pudo crear {}: {}", dir.display(), e))?;
    write_file(&dir.join(EXE_NAME), CRAFT_EXE).map_err(|e| format!("No se pudo copiar {}: {}", EXE_NAME, e))?;
    write_file(&dir.join("WebView2Loader.dll"), LOADER_DLL).map_err(|e| format!("No se pudo copiar WebView2Loader.dll: {}", e))?;
    // The uninstaller is this same program.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let un = dir.join(UNINSTALLER);
    if me != un {
        let bytes = std::fs::read(&me).map_err(|e| e.to_string())?;
        write_file(&un, &bytes).map_err(|e| format!("No se pudo copiar el desinstalador: {}", e))?;
    }
    let exe = dir.join(EXE_NAME);
    if let Some(l) = start_menu_link() {
        create_shortcut(&l, &exe, dir).map_err(|e| format!("No se pudo crear el acceso directo del menú Inicio: {}", e))?;
    }
    if let Some(l) = desktop_link() {
        if desktop {
            let _ = create_shortcut(&l, &exe, dir);
        } else {
            let _ = std::fs::remove_file(l);
        }
    }
    register_uninstaller(dir);
    refresh_shell();
    Ok(())
}

fn launch(dir: &Path) {
    let _ = Command::new(dir.join(EXE_NAME)).current_dir(dir).spawn();
}

fn install(silent: bool) -> i32 {
    let dir = install_dir();
    let update = is_installed();
    let mut desktop = desktop_link().map_or(false, |l| l.exists()) || !update;
    if !silent {
        let text = format!(
            "Se instalará en tu usuario, sin permisos de administrador:\n{}\n\nTendrás Craft en el menú Inicio y podrás anclarlo a la barra de tareas. Tus proyectos no se tocan.",
            dir.display()
        );
        let heading = if update { format!("Actualizar {} a la versión {}", APP_NAME, VERSION) } else { format!("Instalar {} {}", APP_NAME, VERSION) };
        let label = if update { "Actualizar\nSe cerrará Craft si está abierto (guarda antes tus cambios)." } else { "Instalar" };
        let buttons = [(ID_INSTALL, label)];
        let mut d = Dialog::new(&heading, &text);
        d.buttons = &buttons;
        d.cancel = true;
        d.check = Some(("Crear un acceso directo en el escritorio", desktop));
        let (b, c) = d.show();
        if b != ID_INSTALL {
            return 1;
        }
        desktop = c;
        if !webview2_installed() {
            let text = format!(
                "Craft usa Microsoft Edge WebView2 para su ventana, y no lo encuentro en este PC (Windows 10 y 11 suelen traerlo).\n\n<a href=\"{}\">Descargar WebView2 de Microsoft</a>\n\nSi sigues sin él, Craft se abrirá en Edge.",
                WEBVIEW2_URL
            );
            let buttons = [(ID_CONTINUE, "Instalar igualmente")];
            let mut d = Dialog::new("Falta WebView2", &text);
            d.buttons = &buttons;
            d.cancel = true;
            d.warning = true;
            if d.show().0 != ID_CONTINUE {
                return 1;
            }
        }
    }
    loop {
        if !close_running_craft(&dir) {
            if silent {
                return 3;
            }
            let buttons = [(ID_RETRY, "Reintentar")];
            let mut d = Dialog::new("Craft sigue abierto", "Cierra Craft para OrbytOS y pulsa Reintentar.");
            d.buttons = &buttons;
            d.cancel = true;
            d.warning = true;
            if d.show().0 != ID_RETRY {
                return 1;
            }
            continue;
        }
        match install_files(&dir, desktop) {
            Ok(()) => break,
            Err(e) => {
                if silent {
                    return 2;
                }
                let buttons = [(ID_RETRY, "Reintentar")];
                let mut d = Dialog::new("No se pudo instalar", &e);
                d.buttons = &buttons;
                d.cancel = true;
                d.warning = true;
                if d.show().0 != ID_RETRY {
                    return 2;
                }
            }
        }
    }
    if silent {
        return 0;
    }
    let buttons = [(ID_OPEN, "Abrir Craft")];
    let heading = if update { "Craft se ha actualizado" } else { "Craft está instalado" };
    let mut d = Dialog::new(
        heading,
        "Lo encontrarás en el menú Inicio como «Craft para OrbytOS».\n\nPara tenerlo en la barra de tareas: ábrelo, haz clic derecho en su icono de la barra y elige «Anclar a la barra de tareas».",
    );
    d.buttons = &buttons;
    d.footer = Some("Para quitarlo: Configuración → Aplicaciones → Aplicaciones instaladas.");
    if d.show().0 == ID_OPEN {
        launch(&dir);
    }
    0
}

// ───────────────────────── desinstalar ─────────────────────────

fn remove_everything(dir: &Path) {
    for l in [start_menu_link(), desktop_link()].into_iter().flatten() {
        let _ = std::fs::remove_file(l);
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide(REG_KEY).as_ptr()));
    }
    // Only our own files, then the (now empty) folder: nothing else that might have been put there.
    for f in [EXE_NAME, "WebView2Loader.dll", UNINSTALLER] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let _ = std::fs::remove_dir(dir);
    // WebView2 cache and window size (not the projects, which live in %USERPROFILE%\CraftOrbytOS).
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        let _ = std::fs::remove_dir_all(PathBuf::from(l).join("CraftOrbytOS"));
    }
    refresh_shell();
}

fn uninstall(silent: bool) -> i32 {
    let dir = install_dir();
    if !silent {
        let buttons = [(ID_UNINSTALL, "Desinstalar")];
        let heading = format!("¿Desinstalar {}?", APP_NAME);
        let mut d = Dialog::new(
            &heading,
            "Se quitarán la app, sus accesos directos y su entrada en Aplicaciones instaladas.\n\nTus proyectos y paquetes (carpeta CraftOrbytOS de tu usuario) se conservan.",
        );
        d.buttons = &buttons;
        d.cancel = true;
        if d.show().0 != ID_UNINSTALL {
            return 1;
        }
    }
    if !close_running_craft(&dir) {
        if !silent {
            error_box("Craft sigue abierto", "Cierra Craft para OrbytOS y vuelve a desinstalarlo.");
        }
        return 3;
    }
    let me = std::env::current_exe().unwrap_or_default();
    if me.parent() == Some(dir.as_path()) {
        // Windows can't delete a running .exe: continue from a copy in %TEMP%, which deletes itself at the end.
        let tmp = std::env::temp_dir().join(format!("CraftDesinstalar-{}.exe", std::process::id()));
        if std::fs::copy(&me, &tmp).is_ok() {
            let pid = std::process::id().to_string();
            let mut c = Command::new(&tmp);
            c.args(["--uninstall-continue", pid.as_str()]);
            if silent {
                c.arg("--silent");
            }
            if c.spawn().is_ok() {
                return 0;
            }
        }
    }
    finish_uninstall(silent)
}

fn finish_uninstall(silent: bool) -> i32 {
    let dir = install_dir();
    // Wait for the copy in the install folder to exit.
    let un = dir.join(UNINSTALLER);
    let deadline = Instant::now() + Duration::from_secs(10);
    while un.exists() && std::fs::remove_file(&un).is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
    }
    remove_everything(&dir);
    if !silent {
        let mut d = Dialog::new("Craft se ha desinstalado", "Tus proyectos siguen en la carpeta CraftOrbytOS de tu usuario.");
        d.footer = None;
        d.show();
    }
    // A temporary copy deletes itself once it has exited.
    if let Ok(me) = std::env::current_exe() {
        if me.starts_with(std::env::temp_dir()) && me.file_name().map_or(false, |n| n.to_string_lossy().starts_with("CraftDesinstalar-")) {
            let _ = Command::new("cmd")
                .raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", me.display()))
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }
    0
}

fn main() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a == "--silent" || a == "/S");
    let code = if args.iter().any(|a| a == "--uninstall-continue") {
        finish_uninstall(silent)
    } else if args.iter().any(|a| a == "--uninstall") {
        uninstall(silent)
    } else {
        install(silent)
    };
    std::process::exit(code);
}

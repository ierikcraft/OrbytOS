//! **AppVault** — encierro estricto (sandbox) de cada app de OrbytOS.
//!
//! Cada app OrbytScript / `.orp` vive aislada en su propia bóveda:
//!
//! | Zona | Acceso |
//! | --- | --- |
//! | Su contenedor `~/.appdata/<id>` | lectura y escritura |
//! | Su propio paquete `/Applications/<id>.orp` | solo lectura |
//! | `/System`, `~/.orbit`, cuentas, contraseñas, ajustes (`~/.*`) | **denegado siempre** |
//! | Contenedores y paquetes de **otras apps** | **denegado siempre** (ni se listan ni piden permiso) |
//! | Carpetas fuera de su bóveda (Documentos, Descargas, Escritorio…) | **denegado** (sin diálogos de escape) |
//! | Archivos elegidos por el usuario en `FileKit.pick` (no sensibles) | ese archivo, durante la sesión |
//!
//! La regla se aplica en dos sitios:
//! * el módulo `fs` del runtime OrbytScript (FileKit, EditKit, SaveKit, imágenes…), y
//! * el kernel (`orbyt_kernel::fs::enter_sandbox`) mientras una app ejecuta comandos
//!   con ConsoleKit, para que `cat`, `ls`, `rm`, `cp`… tampoco puedan escapar.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_kernel::fs::{self as kfs, FsAccess};
use orbyt_kernel::memory::SpinLock;

/// Carpeta de contenedores privados de las apps, relativa al home.
const APPDATA_DIR: &str = ".appdata";
const APPS_DIR: &str = "/Applications";

/// Qué quiere hacer la app con una ruta.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Read,
    Write,
    List,
    /// Solo saber si existe (no revela contenido).
    Stat,
}

impl Access {
    fn writes(self) -> bool {
        matches!(self, Access::Write)
    }
}

impl From<FsAccess> for Access {
    fn from(a: FsAccess) -> Self {
        match a {
            FsAccess::Read => Access::Read,
            FsAccess::Write => Access::Write,
            FsAccess::List => Access::List,
            FsAccess::Stat => Access::Stat,
        }
    }
}

/// Resultado estricto de consultar la bóveda.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny(&'static str),
}

pub const MSG_SYSTEM: &str = "AppVault: las apps no pueden acceder a /System";
pub const MSG_SENSITIVE: &str = "AppVault: zona protegida del sistema (cuentas, contraseñas y ajustes)";
pub const MSG_BUNDLE_RO: &str = "AppVault: los paquetes de /Applications son de solo lectura (usa AppInstallKit)";
pub const MSG_OUTSIDE_VAULT: &str = "AppVault: las apps no pueden salir de su bóveda";
pub const MSG_OTHER_APP: &str = "AppVault: las apps no pueden acceder a los datos de otras apps";

struct VaultState {
    /// Archivos que el usuario eligió en el selector (solo esta sesión): app → rutas.
    picked: BTreeMap<String, BTreeSet<String>>,
}

static STATE: SpinLock<VaultState> = SpinLock::new(VaultState {
    picked: BTreeMap::new(),
});

/// App que está ejecutando código ahora mismo (pila de contextos del hilo de UI).
static CURRENT: SpinLock<Vec<String>> = SpinLock::new(Vec::new());

// ───────────────────────────── Contexto ─────────────────────────────

/// Marca que el código de `app_id` se está ejecutando (RAII).
pub fn enter(app_id: &str) -> AppScope {
    CURRENT.lock().push(crate::orp::sanitize_id(app_id));
    AppScope { _priv: () }
}

pub struct AppScope {
    _priv: (),
}

impl Drop for AppScope {
    fn drop(&mut self) {
        CURRENT.lock().pop();
    }
}

/// App dentro de la que se está ejecutando código, si hay alguna.
pub fn current_app() -> Option<String> {
    CURRENT.lock().last().cloned()
}

/// Encierra también al kernel (para ConsoleKit): todo acceso a archivos de este hilo
/// pasa por la bóveda de la app actual mientras viva el guard devuelto.
pub fn enter_kernel_sandbox() -> kfs::SandboxScope {
    kfs::enter_sandbox(kernel_guard)
}

fn kernel_guard(path: &str, access: FsAccess) -> Result<(), &'static str> {
    let Some(app) = current_app() else {
        return Err(MSG_OUTSIDE_VAULT);
    };
    match check(&app, path, access.into()) {
        Verdict::Allow => Ok(()),
        Verdict::Deny(m) => Err(m),
    }
}

// ───────────────────────────── Política ─────────────────────────────

fn home() -> String {
    kfs::home_dir()
}

/// Carpeta privada (contenedor) de una app.
pub fn container_of(app_id: &str) -> String {
    format!("{}/{}/{}", home(), APPDATA_DIR, crate::orp::sanitize_id(app_id))
}

/// Crea (con permisos del sistema) el contenedor de la app y devuelve su ruta.
pub fn ensure_container(app_id: &str) -> String {
    let root = format!("{}/{}", home(), APPDATA_DIR);
    let dir = container_of(app_id);
    let _ = kfs::mkdir(&root);
    let _ = kfs::mkdir(&dir);
    dir
}

fn under(path: &str, base: &str) -> bool {
    path == base || (path.len() > base.len() && path.starts_with(base) && path.as_bytes()[base.len()] == b'/')
}

fn under_ci(path_lower: &str, base: &str) -> bool {
    under(path_lower, &base.to_ascii_lowercase())
}

/// Decide si `app_id` puede hacer `access` sobre `path`.
pub fn check(app_id: &str, path: &str, access: Access) -> Verdict {
    let app = crate::orp::sanitize_id(app_id);
    let p = kfs::normalize_path("/", path.trim());
    let lower = p.to_ascii_lowercase();
    let home = home();
    let home_l = home.to_ascii_lowercase();

    // 1. Núcleo del sistema: jamás.
    if kfs::is_system_path(&p) {
        return Verdict::Deny(MSG_SYSTEM);
    }

    // 2. Raíz y carpetas de navegación: solo se pueden listar / consultar.
    if p == "/" || lower == "/users" || lower == home_l {
        return match access {
            Access::List | Access::Stat => Verdict::Allow,
            Access::Read => Verdict::Deny("AppVault: es una carpeta"),
            Access::Write => Verdict::Deny(MSG_SENSITIVE),
        };
    }

    // 3. Paquetes de apps instaladas: solo lectura de su propio paquete.
    if under_ci(&lower, APPS_DIR) {
        if lower == "/applications" {
            return match access {
                Access::Stat | Access::List => Verdict::Allow, // filtrado por visible_to_current
                _ => Verdict::Deny(MSG_BUNDLE_RO),
            };
        }
        let rest = &p[APPS_DIR.len() + 1..];
        let first = rest.split('/').next().unwrap_or(rest);
        let owner = bundle_owner(first);
        if access.writes() {
            return Verdict::Deny(MSG_BUNDLE_RO);
        }
        if owner == app {
            return Verdict::Allow;
        }
        return Verdict::Deny(MSG_OTHER_APP);
    }

    // 4. Dentro del home: solo su contenedor `~/.appdata/<app>` o archivos elegidos en FileKit.pick.
    if under_ci(&lower, &home) {
        let rest = &p[home.len() + 1..];
        let first = rest.split('/').next().unwrap_or(rest);
        if first.eq_ignore_ascii_case(APPDATA_DIR) {
            let mut parts = rest.split('/');
            parts.next();
            return match parts.next() {
                None => match access {
                    // El índice de contenedores: se lista filtrado (solo el suyo).
                    Access::List | Access::Stat => Verdict::Allow,
                    _ => Verdict::Deny(MSG_OTHER_APP),
                },
                Some(owner_raw) => {
                    let owner = crate::orp::sanitize_id(owner_raw);
                    if owner == app && owner_raw == owner {
                        Verdict::Allow
                    } else {
                        Verdict::Deny(MSG_OTHER_APP)
                    }
                }
            };
        }
        if first.starts_with('.') {
            return Verdict::Deny(MSG_SENSITIVE);
        }
        if picked_file(&app, &p) {
            return Verdict::Allow;
        }
        return Verdict::Deny(MSG_OUTSIDE_VAULT);
    }

    // 5. Otros usuarios.
    if under_ci(&lower, "/users") {
        return Verdict::Deny(MSG_SENSITIVE);
    }

    // 6. Cualquier otra ruta fuera de la bóveda (salvo archivo explícito en FileKit.pick).
    if picked_file(&app, &p) {
        return Verdict::Allow;
    }
    let top = p[1..].split('/').next().unwrap_or("");
    if top.starts_with('.') {
        return Verdict::Deny(MSG_SENSITIVE);
    }
    Verdict::Deny(MSG_OUTSIDE_VAULT)
}

/// `/Applications/<x>` → id de la app dueña (`notas.orp` → `notas`).
fn bundle_owner(entry: &str) -> String {
    let lower = entry.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".orp")
        .or_else(|| lower.strip_suffix(".orbytpackage"))
        .unwrap_or(&lower);
    crate::orp::sanitize_id(stem)
}

fn picked_file(app: &str, p: &str) -> bool {
    let st = STATE.lock();
    st.picked.get(app).is_some_and(|set| set.contains(p))
}

/// Quita accesos temporales de sesión de una app (p. ej. al desinstalarla).
pub fn revoke_all(app_id: &str) {
    let app = crate::orp::sanitize_id(app_id);
    let mut st = STATE.lock();
    st.picked.remove(&app);
}

/// El usuario eligió `path` en el selector de archivos: esa app puede usarlo esta sesión
/// (nunca rutas sensibles del sistema, paquetes ni otros contenedores).
pub fn grant_picked_file(app_id: &str, path: &str) {
    let app = crate::orp::sanitize_id(app_id);
    let p = kfs::normalize_path("/", path);
    let lower = p.to_ascii_lowercase();
    if kfs::is_system_path(&p) || under_ci(&lower, APPS_DIR) {
        return;
    }
    let home = home();
    if under_ci(&lower, &home) {
        let rest = &p[home.len() + 1..];
        let first = rest.split('/').next().unwrap_or(rest);
        if first.starts_with('.') {
            return;
        }
    }
    if p[1..].split('/').any(|seg| seg.starts_with('.')) {
        return;
    }
    let mut st = STATE.lock();
    st.picked.entry(app).or_default().insert(p);
}

/// Comprueba el acceso de la app actual. Sin app en ejecución (código del sistema) solo protege /System.
pub fn guard_current(path: &str, access: Access) -> Result<(), &'static str> {
    let Some(app) = current_app() else {
        return if kfs::is_system_path(&kfs::normalize_path("/", path)) { Err(MSG_SYSTEM) } else { Ok(()) };
    };
    match check(&app, path, access) {
        Verdict::Allow => Ok(()),
        Verdict::Deny(m) => Err(m),
    }
}

/// Si la entrada `full` debe aparecer al listar su carpeta para la app actual.
pub fn visible_to_current(full: &str) -> bool {
    let Some(app) = current_app() else {
        return !kfs::is_system_path(full);
    };
    matches!(check(&app, full, Access::Stat), Verdict::Allow)
}

/// Resumen de la política, para `AppVault.info()`.
pub fn summary(app_id: &str) -> String {
    format!(
        "AppVault • {}\nContenedor: {}\nAislamiento estricto: sin acceso fuera de la bóveda ni a otras apps.\n",
        crate::orp::sanitize_id(app_id),
        container_of(app_id)
    )
}

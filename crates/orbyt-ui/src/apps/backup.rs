//! Copias de seguridad (OrbytBackup).
//!
//! Each backup holds the user's files (`~`, `/Applications`, Trash bookkeeping) and the system
//! settings. It is encrypted on this machine with **AES-256-GCM**, using a key derived from the
//! user's password with PBKDF2-HMAC-SHA256 (random salt and nonce per backup), and then stored
//! on the **ORBYTOS BACKUP** partition (`orbyt_kernel::backupvol`), separate from the system:
//! formatting OrbytOS or rebuilding the disk image keeps it.
//!
//! Without the password a backup cannot be read: there is no recovery path by design.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::backupvol::{self, BackupEntry};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net::aes_gcm::AesGcm;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, random, rtc, thread, timer};

use crate::apps::{AppAction, AppContext};
use crate::i18n;
use crate::notifications::{self, NotifKind};
use crate::prefs;
use crate::theme::{AccentColor, Theme, ThemeMode};
use crate::widgets::{self, ButtonStyle};

const MAGIC: &[u8; 6] = b"OBAK1\0";
const PAYLOAD_MAGIC: &[u8; 5] = b"OBKP1";
const KDF_ITERS: u32 = 60_000;
const HEADER_LEN: usize = 6 + 1 + 1 + 4 + 16 + 12;
const SOLI_DIR: &str = "/.soli";

// ───────────────────────────── Format ─────────────────────────────

fn push_lp(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn take_lp<'a>(cur: &mut &'a [u8]) -> Option<&'a [u8]> {
    if cur.len() < 4 {
        return None;
    }
    let n = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
    if cur.len() < 4 + n {
        return None;
    }
    let out = &cur[4..4 + n];
    *cur = &cur[4 + n..];
    Some(out)
}

fn take_u32(cur: &mut &[u8]) -> Option<u32> {
    if cur.len() < 4 {
        return None;
    }
    let v = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]);
    *cur = &cur[4..];
    Some(v)
}

struct Payload {
    prefs_blob: Vec<u8>,
    entries: Vec<fs::SnapshotEntry>,
    origins: Vec<(String, String)>,
}

fn build_payload(prefs_blob: &[u8], include_soli: bool) -> (Vec<u8>, usize, u64) {
    let (entries, origins) = fs::snapshot_user_tree();
    let soli_prefix = format!("{}{}", fs::home_dir(), SOLI_DIR);
    let keep = |p: &str| include_soli || !(p == soli_prefix || p.starts_with(&format!("{}/", soli_prefix)));
    let total: usize = entries.iter().map(|e| e.0.len() + e.2.len() + 9).sum();
    let mut out = Vec::with_capacity(total + prefs_blob.len() + 64);
    out.extend_from_slice(PAYLOAD_MAGIC);
    push_lp(&mut out, prefs_blob);
    let kept: Vec<&fs::SnapshotEntry> = entries.iter().filter(|e| keep(&e.0)).collect();
    out.extend_from_slice(&(kept.len() as u32).to_le_bytes());
    let mut files = 0usize;
    let mut bytes = 0u64;
    for (path, is_dir, data) in kept {
        push_lp(&mut out, path.as_bytes());
        out.push(*is_dir as u8);
        push_lp(&mut out, data);
        if !*is_dir {
            files += 1;
            bytes += data.len() as u64;
        }
    }
    out.extend_from_slice(&(origins.len() as u32).to_le_bytes());
    for (k, v) in &origins {
        push_lp(&mut out, k.as_bytes());
        push_lp(&mut out, v.as_bytes());
    }
    (out, files, bytes)
}

fn parse_payload(data: &[u8]) -> Option<Payload> {
    if data.len() < 5 || &data[..5] != PAYLOAD_MAGIC {
        return None;
    }
    let mut cur = &data[5..];
    let prefs_blob = take_lp(&mut cur)?.to_vec();
    let n = take_u32(&mut cur)? as usize;
    let mut entries = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        let path = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        let is_dir = *cur.first()? != 0;
        cur = &cur[1..];
        let body = take_lp(&mut cur)?.to_vec();
        entries.push((path, is_dir, alloc::sync::Arc::new(body)));
    }
    let m = take_u32(&mut cur).unwrap_or(0) as usize;
    let mut origins = Vec::new();
    for _ in 0..m {
        let k = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        let v = String::from(core::str::from_utf8(take_lp(&mut cur)?).ok()?);
        origins.push((k, v));
    }
    Some(Payload { prefs_blob, entries, origins })
}

fn derive_key(password: &str, salt: &[u8; 16], iters: u32) -> [u8; 32] {
    random::pbkdf2_hmac_sha256(password.as_bytes(), salt, iters)
}

/// Encrypts a payload into a backup blob: header (also authenticated as AAD) + ciphertext.
fn seal(password: &str, payload: &[u8]) -> Vec<u8> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut nonce);
    let key = derive_key(password, &salt, KDF_ITERS);
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(MAGIC);
    header.push(1); // version
    header.push(0); // flags
    header.extend_from_slice(&KDF_ITERS.to_le_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce);
    let ct = AesGcm::new(&key).seal(&nonce, &header, payload);
    let mut out = header;
    out.extend_from_slice(&ct);
    out
}

fn open(password: &str, blob: &[u8]) -> Result<Vec<u8>, &'static str> {
    if blob.len() < HEADER_LEN + 16 || &blob[..6] != MAGIC {
        return Err("No es una copia de OrbytBackup");
    }
    let iters = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]).clamp(1, 10_000_000);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&blob[12..28]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&blob[28..40]);
    let key = derive_key(password, &salt, iters);
    AesGcm::new(&key)
        .open(&nonce, &blob[..HEADER_LEN], &blob[HEADER_LEN..])
        .ok_or("Contraseña incorrecta o copia dañada")
}

pub fn now_unix() -> i64 {
    rtc::datetime_to_unix(rtc::read_datetime())
}

fn date_label(ts: i64) -> String {
    let p = prefs::snapshot();
    let d = i18n::adjust_datetime(rtc::unix_to_datetime(ts), p.tz_offset_hours);
    format!("{:02}/{:02}/{} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute)
}

pub fn human_size(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{}.{} GiB", b >> 30, ((b % (1 << 30)) * 10) >> 30)
    } else if b >= 1 << 20 {
        format!("{}.{} MiB", b >> 20, ((b % (1 << 20)) * 10) >> 20)
    } else if b >= 1024 {
        format!("{} KiB", b >> 10)
    } else {
        format!("{} B", b)
    }
}

// ───────────────────────────── Background jobs ─────────────────────────────

enum JobResult {
    Created { files: usize, bytes: u64, evicted: usize },
    Restored { files: usize, with_prefs: bool },
    Failed(String),
}

static JOB: SpinLock<Option<JobResult>> = SpinLock::new(None);

fn finish(r: JobResult) {
    *JOB.lock() = Some(r);
}

fn run_backup(password: String, prefs_blob: Vec<u8>, include_soli: bool) {
    let (payload, files, bytes) = build_payload(&prefs_blob, include_soli);
    let blob = seal(&password, &payload);
    drop(payload);
    let cap = backupvol::capacity_bytes();
    if blob.len() as u64 > cap {
        finish(JobResult::Failed(format!(
            "La copia ({}) no cabe en la partición ({})",
            human_size(blob.len() as u64),
            human_size(cap)
        )));
        return;
    }
    let label = format!("{} archivos · {}", files, human_size(bytes));
    let ts = now_unix();
    // Like Time Machine: when the partition is full, the oldest backups make room.
    let mut evicted = 0usize;
    loop {
        match backupvol::write(&label, ts, &blob) {
            Ok(_) => break,
            Err(e) if e.starts_with("sin espacio") || e.starts_with("Se ha alcanzado") => {
                let list = backupvol::list().unwrap_or_default();
                match list.last() {
                    Some(oldest) if list.len() > 0 => {
                        if backupvol::delete(oldest.id).is_err() {
                            finish(JobResult::Failed(String::from(e)));
                            return;
                        }
                        evicted += 1;
                    }
                    _ => {
                        finish(JobResult::Failed(String::from(e)));
                        return;
                    }
                }
            }
            Err(e) => {
                finish(JobResult::Failed(String::from(e)));
                return;
            }
        }
    }
    prefs::update_a11y(|a| a.last_backup_unix = ts);
    finish(JobResult::Created { files, bytes, evicted });
}

fn run_restore(id: u32, password: String, with_files: bool, with_prefs: bool) {
    let blob = match backupvol::read(id) {
        Ok(b) => b,
        Err(e) => return finish(JobResult::Failed(String::from(e))),
    };
    let payload = match open(&password, &blob) {
        Ok(p) => p,
        Err(e) => return finish(JobResult::Failed(String::from(e))),
    };
    drop(blob);
    let Some(p) = parse_payload(&payload) else {
        return finish(JobResult::Failed(String::from("El contenido de la copia no es válido")));
    };
    drop(payload);
    let files = p.entries.iter().filter(|e| !e.1).count();
    if with_files {
        fs::restore_user_tree(&p.entries, &p.origins);
    }
    let mut theme = ThemeMode::Dark;
    let mut accent = AccentColor::Blue;
    if with_prefs {
        // The settings of the backup replace the current ones (password included).
        let keep_last = prefs::a11y().last_backup_unix;
        let mut wallpaper = orbyt_gfx::wallpaper::WallpaperKind::ObsidianOrbit;
        if let Some((t, a, w)) = prefs::deserialize(&p.prefs_blob) {
            theme = t;
            accent = a;
            wallpaper = w;
        }
        prefs::update_a11y(|a| a.last_backup_unix = a.last_backup_unix.max(keep_last));
        // Save at once so a reboot loads the restored settings, theme and wallpaper.
        let _ = persist::save_state(true, &prefs::serialize(theme, accent, wallpaper));
    } else {
        persist::request_save_now();
    }
    finish(JobResult::Restored { files, with_prefs });
}

// ───────────────────────────── Reminder ─────────────────────────────

static REMINDED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Called from the desktop heartbeat: once per boot, reminds the user to make a backup when
/// the last one is older than a week (Ajustes → Copias de seguridad can turn it off).
pub fn background_tick() {
    if REMINDED.load(core::sync::atomic::Ordering::Acquire) || timer::uptime_ms() < 180_000 {
        return;
    }
    REMINDED.store(true, core::sync::atomic::Ordering::Release);
    let a = prefs::a11y();
    if !a.backup_reminder {
        return;
    }
    match backupvol::look() {
        // The desktop never waits for the disk: next time it is known.
        backupvol::Look::Reading => {
            REMINDED.store(false, core::sync::atomic::Ordering::Release);
            return;
        }
        backupvol::Look::Ready(_) => {}
        _ => return,
    }
    let now = now_unix();
    if a.last_backup_unix == 0 || now - a.last_backup_unix > 7 * 86_400 {
        notifications::push_with_action(
            "backup",
            "Copias de seguridad",
            if a.last_backup_unix == 0 { "Aún no tienes copias de seguridad" } else { "Hace más de una semana de tu última copia" },
            "Haz una copia cifrada de tus archivos y ajustes en la partición de copias.",
            NotifKind::Reminder,
            Some(crate::apps::AppId::Backup),
            None,
        );
    }
}

// ───────────────────────────── App ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    PassField,
    ConfirmField,
    ToggleSoli,
    BackupNow,
    Refresh,
    Restore(u32),
    Delete(u32),
    ConfirmDelete(u32),
    CancelModal,
    ModalPass,
    ModalFiles,
    ModalPrefs,
    ModalGo,
    Reboot,
    OpenSettings,
}

enum Modal {
    Restore { id: u32, label: String, pass: String, files: bool, prefs: bool, err: String },
    Delete { id: u32, label: String },
}

pub struct BackupApp {
    list: Vec<BackupEntry>,
    list_err: String,
    /// The disk has not answered yet.
    reading: bool,
    pass: String,
    confirm: String,
    focus: u8,
    busy: Option<&'static str>,
    status: String,
    status_ok: bool,
    modal: Option<Modal>,
    reboot_hint: bool,
    scroll: i32,
    hits: RefCell<Vec<(Rect, Hit)>>,
}

impl BackupApp {
    pub fn new() -> Self {
        let mut a = Self {
            list: Vec::new(),
            list_err: String::new(),
            reading: false,
            pass: String::new(),
            confirm: String::new(),
            focus: 1,
            busy: None,
            status: String::new(),
            status_ok: true,
            modal: None,
            reboot_hint: false,
            scroll: 0,
            hits: RefCell::new(Vec::new()),
        };
        a.refresh();
        a
    }

    fn refresh(&mut self) {
        self.reading = false;
        self.list_err.clear();
        match backupvol::look() {
            backupvol::Look::Ready(l) => self.list = l,
            other => {
                self.list.clear();
                match other {
                    backupvol::Look::Reading => self.reading = true,
                    backupvol::Look::Failed(e) => self.list_err = String::from(e),
                    _ => self.list_err = String::from("Este disco no tiene partición de copias de seguridad"),
                }
            }
        }
    }

    /// Polls the background job. Returns true when the window must be redrawn.
    pub fn tick(&mut self) -> bool {
        let Some(r) = JOB.lock().take() else {
            if self.reading {
                self.refresh();
                return !self.reading;
            }
            return self.busy.is_some();
        };
        self.busy = None;
        match r {
            JobResult::Created { files, bytes, evicted } => {
                self.status = if evicted > 0 {
                    format!("Copia cifrada creada: {} archivos ({}). Se borraron {} copias antiguas para hacer sitio.", files, human_size(bytes), evicted)
                } else {
                    format!("Copia cifrada creada: {} archivos ({}).", files, human_size(bytes))
                };
                self.status_ok = true;
                self.pass.clear();
                self.confirm.clear();
                notifications::push("backup", "Copias de seguridad", "Copia completada", &self.status, NotifKind::Success);
            }
            JobResult::Restored { files, with_prefs } => {
                self.status = format!("Copia restaurada ({} archivos).", files);
                if with_prefs {
                    self.status.push_str(" Reinicia para aplicar todos los ajustes.");
                    self.reboot_hint = true;
                }
                self.status_ok = true;
                self.modal = None;
            }
            JobResult::Failed(e) => {
                if let Some(Modal::Restore { err, .. }) = self.modal.as_mut() {
                    *err = e.clone();
                }
                self.status = e;
                self.status_ok = false;
            }
        }
        self.refresh();
        true
    }

    fn start_backup(&mut self, ctx: &AppContext) {
        if self.busy.is_some() {
            return;
        }
        if self.reading {
            return;
        }
        if !backupvol::available() {
            self.status = String::from("Este disco no tiene la partición ORBYTOS BACKUP (reconstruye la imagen con make_disk_image.py).");
            self.status_ok = false;
            return;
        }
        let pass = self.pass.clone();
        if prefs::has_password() {
            if !prefs::verify_password(&pass) {
                self.status = String::from("La contraseña no coincide con la de tu usuario.");
                self.status_ok = false;
                return;
            }
        } else {
            if pass.chars().count() < 6 {
                self.status = String::from("Elige una contraseña de copia de al menos 6 caracteres.");
                self.status_ok = false;
                return;
            }
            if pass != self.confirm {
                self.status = String::from("Las contraseñas no coinciden.");
                self.status_ok = false;
                return;
            }
        }
        let blob = prefs::serialize(ctx.theme_mode, ctx.accent, ctx.wallpaper);
        let soli = prefs::a11y().backup_include_soli;
        *JOB.lock() = None;
        match thread::spawn("backup", move || run_backup(pass, blob, soli)) {
            Ok(_) => {
                self.busy = Some("Cifrando y guardando la copia…");
                self.status.clear();
            }
            Err(e) => {
                self.status = format!("No se pudo iniciar la copia: {}", e);
                self.status_ok = false;
            }
        }
    }

    fn start_restore(&mut self) {
        let Some(Modal::Restore { id, pass, files, prefs: with_prefs, err, .. }) = self.modal.as_mut() else {
            return;
        };
        if !*files && !*with_prefs {
            *err = String::from("Elige qué quieres restaurar.");
            return;
        }
        let (id, pass, files, with_prefs) = (*id, pass.clone(), *files, *with_prefs);
        err.clear();
        *JOB.lock() = None;
        if thread::spawn("restore", move || run_restore(id, pass, files, with_prefs)).is_ok() {
            self.busy = Some("Descifrando y restaurando…");
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        let dark = theme.mode == ThemeMode::Dark;
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Header band
        let hb = Rect::new(rect.x, rect.y, rect.w, 86);
        fill_rounded_rect_vgradient(
            canvas, hb.x, hb.y, hb.w, hb.h, 0,
            if dark { Color::rgb(26, 44, 74) } else { Color::rgb(220, 234, 255) },
            theme.window_bg,
        );
        orbyt_gfx::icons::draw_app_icon(canvas, rect.x + 20, rect.y + 18, orbyt_gfx::icons::AppIconKind::Backup);
        draw_text(canvas, rect.x + 82, rect.y + 20, "Copias de seguridad", FontStyle::Ui14Bold, theme.text_primary);
        let avail = !self.reading && backupvol::available();
        let sub = if self.reading {
            String::from("Leyendo el disco…")
        } else if avail {
            let used: u64 = self.list.iter().map(|e| e.bytes).sum();
            format!(
                "Partición ORBYTOS BACKUP · {} usados de {} · {} copias",
                human_size(used),
                human_size(backupvol::capacity_bytes()),
                self.list.len()
            )
        } else {
            String::from("Este disco no tiene partición de copias de seguridad")
        };
        draw_text_clipped(canvas, rect.x + 82, rect.y + 42, rect.w - 100, &sub, FontStyle::Ui12, theme.text_secondary);
        if avail {
            let cap = backupvol::capacity_bytes().max(1);
            let used: u64 = self.list.iter().map(|e| e.bytes).sum();
            let bar = Rect::new(rect.x + 82, rect.y + 62, (rect.w - 110).min(360), 6);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 3, theme.divider);
            let fw = ((used * bar.w as u64) / cap).max(4).min(bar.w as u64) as i32;
            fill_rounded_rect(canvas, bar.x, bar.y, fw, bar.h, 3, theme.accent);
        }

        let x = rect.x + 20;
        let w = rect.w - 40;
        let mut y = rect.y + 96 - self.scroll;
        canvas.push_clip(Rect::new(rect.x, rect.y + 88, rect.w, rect.h - 88));

        // New backup card
        let has_sys_pass = prefs::has_password();
        let card_h = if has_sys_pass { 168 } else { 206 };
        widgets::draw_card(canvas, Rect::new(x, y, w, card_h), 12, theme);
        draw_text(canvas, x + 16, y + 14, "Nueva copia cifrada", FontStyle::Ui14Bold, theme.text_primary);
        let expl = if has_sys_pass {
            "Se cifra con tu contraseña de usuario (AES-256-GCM). Sin ella no se puede abrir."
        } else {
            "Tu usuario no tiene contraseña: elige una para esta copia. Sin ella no se puede abrir."
        };
        draw_text_clipped(canvas, x + 16, y + 36, w - 32, expl, FontStyle::Ui12, theme.text_secondary);
        let pr = Rect::new(x + 16, y + 60, (w - 32).min(340), 30);
        widgets::draw_input(
            canvas, pr, &self.pass,
            if has_sys_pass { "Contraseña de tu usuario" } else { "Contraseña de la copia" },
            self.focus == 1 && self.modal.is_none(), ctx.cursor_blink_on, true, theme,
        );
        hits.push((pr, Hit::PassField));
        let mut yy = y + 98;
        if !has_sys_pass {
            let cr = Rect::new(x + 16, yy, (w - 32).min(340), 30);
            widgets::draw_input(canvas, cr, &self.confirm, "Repite la contraseña", self.focus == 2 && self.modal.is_none(), ctx.cursor_blink_on, true, theme);
            hits.push((cr, Hit::ConfirmField));
            yy += 38;
        }
        let a = prefs::a11y();
        widgets::draw_toggle(canvas, x + 16, yy + 2, a.backup_include_soli, theme);
        draw_text(canvas, x + 64, yy + 4, "Incluir el entorno Linux de Soli (~/.soli)", FontStyle::Ui12, theme.text_primary);
        hits.push((Rect::new(x + 16, yy, 300, 24), Hit::ToggleSoli));
        let bb = Rect::new(x + 16, yy + 32, 170, 30);
        widgets::draw_button(canvas, bb, if self.busy.is_some() { "Trabajando…" } else { "Hacer copia ahora" }, ButtonStyle::Primary, false, theme);
        hits.push((bb, Hit::BackupNow));
        let rb = Rect::new(bb.right() + 10, yy + 32, 110, 30);
        widgets::draw_button(canvas, rb, "Actualizar", ButtonStyle::Secondary, false, theme);
        hits.push((rb, Hit::Refresh));
        y += card_h + 12;

        // Status line
        if let Some(b) = self.busy {
            let t = (timer::uptime_ms() / 120) as i32;
            for i in 0..3 {
                let on = (t % 3) == i;
                fill_circle_aa(canvas, x + 8 + i * 12, y + 9, 4, if on { theme.accent } else { theme.divider });
            }
            draw_text(canvas, x + 46, y + 2, b, FontStyle::Ui12, theme.text_primary);
            y += 26;
        } else if !self.status.is_empty() {
            let col = if self.status_ok { theme.success } else { theme.danger };
            draw_text_clipped(canvas, x, y + 2, w - 130, &self.status, FontStyle::Ui12, col);
            if self.reboot_hint {
                let rr = Rect::new(rect.right() - 140, y - 4, 120, 26);
                widgets::draw_button(canvas, rr, "Reiniciar ahora", ButtonStyle::Primary, false, theme);
                hits.push((rr, Hit::Reboot));
            }
            y += 26;
        }

        // Backup list
        draw_text(canvas, x, y + 4, "Copias guardadas", FontStyle::Ui14Bold, theme.text_primary);
        let lk = Rect::new(rect.right() - 210, y + 2, 190, 22);
        draw_text_clipped(canvas, lk.x, lk.y + 2, lk.w, "Recordatorios en Ajustes ›", FontStyle::Ui12, theme.accent);
        hits.push((lk, Hit::OpenSettings));
        y += 30;
        if !self.list_err.is_empty() {
            draw_text_clipped(canvas, x, y + 4, w, &self.list_err, FontStyle::Ui12, theme.text_muted);
            y += 26;
        } else if self.list.is_empty() {
            draw_text(canvas, x, y + 4, "Todavía no hay copias. La primera puede tardar un poco.", FontStyle::Ui12, theme.text_muted);
            y += 26;
        }
        for (i, e) in self.list.iter().enumerate() {
            let row = Rect::new(x, y, w, 52);
            widgets::draw_card(canvas, row, 10, theme);
            fill_circle_aa(canvas, row.x + 24, row.y + 26, 13, if i == 0 { theme.accent } else { theme.text_muted.with_alpha(120) });
            orbyt_gfx::emoji::draw(canvas, row.x + 15, row.y + 17, 18, '🔒');
            let title = if i == 0 { format!("{} · más reciente", date_label(e.created)) } else { date_label(e.created) };
            draw_text_clipped(canvas, row.x + 48, row.y + 9, w - 260, &title, FontStyle::Ui14, theme.text_primary);
            let sub = format!("{} · cifrada {}", e.label, human_size(e.bytes));
            draw_text_clipped(canvas, row.x + 48, row.y + 29, w - 260, &sub, FontStyle::Ui12, theme.text_secondary);
            let rr = Rect::new(row.right() - 196, row.y + 12, 100, 28);
            widgets::draw_button(canvas, rr, "Restaurar…", ButtonStyle::Secondary, false, theme);
            hits.push((rr, Hit::Restore(e.id)));
            let dr = Rect::new(row.right() - 88, row.y + 12, 76, 28);
            widgets::draw_button(canvas, dr, "Borrar", ButtonStyle::Danger, false, theme);
            hits.push((dr, Hit::Delete(e.id)));
            y += 60;
        }
        canvas.pop_clip();

        // Modals
        match &self.modal {
            None => {}
            Some(m) => {
                canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(0, 0, 0, 140));
                let mh = if matches!(m, Modal::Restore { .. }) { 270 } else { 150 };
                let mr = Rect::new(rect.x + (rect.w - 420) / 2, rect.y + (rect.h - mh) / 2, 420, mh);
                draw_soft_shadow(canvas, mr.x, mr.y, mr.w, mr.h, 14, 18, 120);
                fill_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 14, theme.window_bg);
                stroke_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 14, theme.card_border);
                hits.push((rect, Hit::CancelModal));
                hits.push((mr, Hit::ModalPass)); // clicks inside the dialog don't close it
                match m {
                    Modal::Restore { label, pass, files, prefs: wp, err, .. } => {
                        draw_text(canvas, mr.x + 18, mr.y + 16, "Restaurar copia", FontStyle::Ui14Bold, theme.text_primary);
                        draw_text_clipped(canvas, mr.x + 18, mr.y + 38, mr.w - 36, label, FontStyle::Ui12, theme.text_secondary);
                        let pr = Rect::new(mr.x + 18, mr.y + 62, mr.w - 36, 30);
                        widgets::draw_input(canvas, pr, pass, "Contraseña con la que se hizo la copia", true, ctx.cursor_blink_on, true, theme);
                        hits.push((pr, Hit::ModalPass));
                        widgets::draw_toggle(canvas, mr.x + 18, mr.y + 104, *files, theme);
                        draw_text(canvas, mr.x + 66, mr.y + 106, "Archivos (sustituye tu carpeta personal)", FontStyle::Ui12, theme.text_primary);
                        hits.push((Rect::new(mr.x + 18, mr.y + 100, mr.w - 36, 26), Hit::ModalFiles));
                        widgets::draw_toggle(canvas, mr.x + 18, mr.y + 136, *wp, theme);
                        draw_text(canvas, mr.x + 66, mr.y + 138, "Ajustes del sistema (incluida la contraseña)", FontStyle::Ui12, theme.text_primary);
                        hits.push((Rect::new(mr.x + 18, mr.y + 132, mr.w - 36, 26), Hit::ModalPrefs));
                        let warn = if err.is_empty() {
                            "Lo que restaures sustituye a lo que tienes ahora."
                        } else {
                            err.as_str()
                        };
                        draw_text_clipped(canvas, mr.x + 18, mr.y + 172, mr.w - 36, warn, FontStyle::Ui12, if err.is_empty() { theme.warning } else { theme.danger });
                        let cb = Rect::new(mr.right() - 236, mr.bottom() - 46, 100, 30);
                        widgets::draw_button(canvas, cb, "Cancelar", ButtonStyle::Secondary, false, theme);
                        hits.push((cb, Hit::CancelModal));
                        let gb = Rect::new(mr.right() - 126, mr.bottom() - 46, 108, 30);
                        widgets::draw_button(canvas, gb, if self.busy.is_some() { "…" } else { "Restaurar" }, ButtonStyle::Danger, false, theme);
                        hits.push((gb, Hit::ModalGo));
                    }
                    Modal::Delete { id, label } => {
                        draw_text(canvas, mr.x + 18, mr.y + 16, "¿Borrar esta copia?", FontStyle::Ui14Bold, theme.text_primary);
                        draw_text_clipped(canvas, mr.x + 18, mr.y + 40, mr.w - 36, label, FontStyle::Ui12, theme.text_secondary);
                        draw_text_clipped(canvas, mr.x + 18, mr.y + 62, mr.w - 36, "No se puede deshacer.", FontStyle::Ui12, theme.danger);
                        let cb = Rect::new(mr.right() - 236, mr.bottom() - 46, 100, 30);
                        widgets::draw_button(canvas, cb, "Cancelar", ButtonStyle::Secondary, false, theme);
                        hits.push((cb, Hit::CancelModal));
                        let gb = Rect::new(mr.right() - 126, mr.bottom() - 46, 108, 30);
                        widgets::draw_button(canvas, gb, "Borrar", ButtonStyle::Danger, false, theme);
                        hits.push((gb, Hit::ConfirmDelete(*id)));
                    }
                }
            }
        }
        let _ = measure_text;
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32, ctx: &AppContext) -> AppAction {
        let hit = self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|(_, h)| *h);
        let Some(hit) = hit else {
            return AppAction::None;
        };
        if self.modal.is_some()
            && !matches!(hit, Hit::CancelModal | Hit::ModalPass | Hit::ModalFiles | Hit::ModalPrefs | Hit::ModalGo | Hit::ConfirmDelete(_))
        {
            return AppAction::None;
        }
        match hit {
            Hit::PassField => self.focus = 1,
            Hit::ConfirmField => self.focus = 2,
            Hit::ToggleSoli => prefs::update_a11y(|a| a.backup_include_soli = !a.backup_include_soli),
            Hit::BackupNow => self.start_backup(ctx),
            Hit::Refresh => self.refresh(),
            Hit::Restore(id) => {
                let label = self
                    .list
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| format!("{} · {}", date_label(e.created), e.label))
                    .unwrap_or_default();
                self.modal = Some(Modal::Restore { id, label, pass: String::new(), files: true, prefs: false, err: String::new() });
            }
            Hit::Delete(id) => {
                let label = self.list.iter().find(|e| e.id == id).map(|e| date_label(e.created)).unwrap_or_default();
                self.modal = Some(Modal::Delete { id, label });
            }
            Hit::ConfirmDelete(id) => {
                match backupvol::delete(id) {
                    Ok(()) => {
                        self.status = String::from("Copia borrada.");
                        self.status_ok = true;
                    }
                    Err(e) => {
                        self.status = String::from(e);
                        self.status_ok = false;
                    }
                }
                self.modal = None;
                self.refresh();
            }
            Hit::CancelModal => {
                if self.busy.is_none() {
                    self.modal = None;
                }
            }
            Hit::ModalPass => {}
            Hit::ModalFiles => {
                if let Some(Modal::Restore { files, .. }) = self.modal.as_mut() {
                    *files = !*files;
                }
            }
            Hit::ModalPrefs => {
                if let Some(Modal::Restore { prefs, .. }) = self.modal.as_mut() {
                    *prefs = !*prefs;
                }
            }
            Hit::ModalGo => {
                if self.busy.is_none() {
                    self.start_restore();
                }
            }
            Hit::Reboot => return AppAction::Reboot,
            Hit::OpenSettings => return AppAction::OpenSettingsTab(crate::apps::settings::SettingsTab::Storage),
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(Modal::Restore { pass, .. }) = self.modal.as_mut() {
            match key.code {
                KeyCode::Escape => {
                    if self.busy.is_none() {
                        self.modal = None;
                    }
                }
                KeyCode::Enter => {
                    if self.busy.is_none() {
                        self.start_restore();
                    }
                }
                KeyCode::Backspace => {
                    pass.pop();
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && pass.len() < 128 => pass.push(c),
                _ => {}
            }
            return AppAction::None;
        }
        if self.modal.is_some() {
            if key.code == KeyCode::Escape {
                self.modal = None;
            }
            return AppAction::None;
        }
        let field = if self.focus == 2 { &mut self.confirm } else { &mut self.pass };
        match key.code {
            KeyCode::Enter => self.start_backup(ctx),
            KeyCode::Tab => self.focus = if self.focus == 1 && !prefs::has_password() { 2 } else { 1 },
            KeyCode::Backspace => {
                field.pop();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && field.len() < 128 => field.push(c),
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max = (self.list.len() as i32 * 60 + 260 - 300).max(0);
        self.scroll = (self.scroll + delta * 30).clamp(0, (max).max(0));
    }
}

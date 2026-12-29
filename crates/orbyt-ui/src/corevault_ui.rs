//! CoreVault pre-boot unlock screen.
//!
//! Uses the exact OrbytOS lock-screen aesthetic (centered Orbyt logo, live RTC
//! clock/date, greeting, and translucent rounded password pill) plus a
//! "¿Has olvidado la contraseña?" flow where the user can unlock with their
//! `corevaultkey` recovery key or recover it via OrbytAccount.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::draw_orbyt_logo;
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::io::hlt;
use orbyt_kernel::ps2::{self, KeyCode, KeyEvent};
use orbyt_kernel::{persist, power, rtc, serial_println, timer};

use crate::account::{self, OnlineRecoveryOutcome, Pending2fa};
use crate::{cursor_overlay, i18n};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryMode {
    RecoveryKey,
    OrbytAccount,
}

/// Unlock running on a thread of its own (key derivation + decryption on all cores),
/// so the lock screen keeps drawing and shows the progress.
struct UnlockJob {
    slot: alloc::sync::Arc<orbyt_kernel::memory::SpinLock<Option<Option<persist::PersistedState>>>>,
    recovery: bool,
    started_ms: u64,
}

/// Phase of a running unlock, for the progress shown on screen.
enum UnlockPhase {
    /// Checking the password (deriving the key).
    Checking,
    /// Decrypting: fraction done (0..=1).
    Decrypting(f32),
    /// Decrypted: rebuilding files and settings.
    Preparing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BusyOp {
    UnlockPassword,
    UnlockRecovery,
    CloudStart,
    CloudSendCode,
    CloudVerify2fa,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    OpenForgot,
    CloseForgot,
    RecMode(RecoveryMode),
    Field(u8),
    Submit,
    Method(usize),
    SendCode,
    Cancel2fa,
    Reboot,
    Shutdown,
    WipeArm,
    WipeConfirm,
    WipeCancel,
}

const F_PASS: u8 = 1;
const F_REC: u8 = 2;
const F_ACC_EMAIL: u8 = 3;
const F_ACC_PASS: u8 = 4;
const F_ACC_CODE: u8 = 5;

struct UnlockState {
    show_recovery: bool,
    rec_mode: RecoveryMode,
    focus: u8,
    os_pass: String,
    rec_key: String,
    acc_email: String,
    acc_pass: String,
    acc_code: String,
    acc_method: usize,
    pending_2fa: Option<Pending2fa>,
    saved_acc_pass: String,
    err: Option<String>,
    info: Option<String>,
    busy: Option<BusyOp>,
    confirm_wipe: bool,
    hits: RefCell<Vec<(Rect, Hit)>>,
    job: Option<UnlockJob>,
    /// Decryption progress was seen (so "0 of 0" afterwards means it finished).
    saw_decrypt: core::cell::Cell<bool>,
}

impl UnlockState {
    fn new() -> Self {
        Self {
            show_recovery: false,
            rec_mode: RecoveryMode::RecoveryKey,
            focus: F_PASS,
            os_pass: String::new(),
            rec_key: String::new(),
            acc_email: String::new(),
            acc_pass: String::new(),
            acc_code: String::new(),
            acc_method: 0,
            pending_2fa: None,
            saved_acc_pass: String::new(),
            err: None,
            info: None,
            busy: None,
            confirm_wipe: false,
            hits: RefCell::new(Vec::new()),
            job: None,
            saw_decrypt: core::cell::Cell::new(false),
        }
    }

    fn hit(&self, r: Rect, h: Hit) {
        self.hits.borrow_mut().push((r, h));
    }

    fn open_recovery(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.show_recovery = true;
        self.err = None;
        self.info = None;
        self.confirm_wipe = false;
        self.focus = match self.rec_mode {
            RecoveryMode::RecoveryKey => F_REC,
            RecoveryMode::OrbytAccount => {
                if self.pending_2fa.is_some() {
                    F_ACC_CODE
                } else if self.acc_email.is_empty() {
                    F_ACC_EMAIL
                } else {
                    F_ACC_PASS
                }
            }
        };
    }

    fn close_recovery(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.show_recovery = false;
        self.err = None;
        self.info = None;
        self.confirm_wipe = false;
        self.focus = F_PASS;
    }

    fn set_rec_mode(&mut self, mode: RecoveryMode) {
        if self.busy.is_some() {
            return;
        }
        self.rec_mode = mode;
        self.err = None;
        self.info = None;
        self.confirm_wipe = false;
        self.focus = match mode {
            RecoveryMode::RecoveryKey => F_REC,
            RecoveryMode::OrbytAccount => {
                if self.pending_2fa.is_some() {
                    F_ACC_CODE
                } else if self.acc_email.is_empty() {
                    F_ACC_EMAIL
                } else {
                    F_ACC_PASS
                }
            }
        };
    }

    fn start_submit(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.err = None;
        self.info = None;
        if !self.show_recovery {
            self.busy = Some(BusyOp::UnlockPassword);
            return;
        }
        self.busy = Some(match self.rec_mode {
            RecoveryMode::RecoveryKey => BusyOp::UnlockRecovery,
            RecoveryMode::OrbytAccount => {
                if self.pending_2fa.is_some() {
                    BusyOp::CloudVerify2fa
                } else {
                    BusyOp::CloudStart
                }
            }
        });
    }

    fn on_click(&mut self, mx: i32, my: i32) {
        if self.busy.is_some() {
            return;
        }
        let hits = self.hits.borrow().clone();
        for (r, h) in hits.into_iter().rev() {
            if !r.contains(mx, my) {
                continue;
            }
            match h {
                Hit::OpenForgot => self.open_recovery(),
                Hit::CloseForgot => self.close_recovery(),
                Hit::RecMode(m) => self.set_rec_mode(m),
                Hit::Field(f) => {
                    self.focus = f;
                    self.err = None;
                }
                Hit::Submit => self.start_submit(),
                Hit::Method(i) => {
                    self.acc_method = i;
                    self.acc_code.clear();
                    self.err = None;
                    self.focus = F_ACC_CODE;
                }
                Hit::SendCode => {
                    self.err = None;
                    self.busy = Some(BusyOp::CloudSendCode);
                }
                Hit::Cancel2fa => {
                    self.pending_2fa = None;
                    self.saved_acc_pass.clear();
                    self.acc_code.clear();
                    self.err = None;
                    self.info = None;
                    self.focus = F_ACC_PASS;
                }
                Hit::Reboot => power::reboot(),
                Hit::Shutdown => power::shutdown(),
                Hit::WipeArm => self.confirm_wipe = true,
                Hit::WipeCancel => self.confirm_wipe = false,
                Hit::WipeConfirm => {
                    let _ = persist::wipe_state();
                    power::reboot();
                }
            }
            return;
        }
    }

    fn on_key(&mut self, ke: KeyEvent) {
        if !ke.pressed || self.busy.is_some() {
            return;
        }
        let f = self.focus;
        match ke.code {
            KeyCode::Escape if self.show_recovery => self.close_recovery(),
            KeyCode::Tab => {
                if self.show_recovery && self.rec_mode == RecoveryMode::OrbytAccount && self.pending_2fa.is_none() {
                    self.focus = if f == F_ACC_EMAIL { F_ACC_PASS } else { F_ACC_EMAIL };
                }
            }
            KeyCode::Enter => {
                if self.show_recovery && self.rec_mode == RecoveryMode::OrbytAccount && self.pending_2fa.is_none() && f == F_ACC_EMAIL {
                    self.focus = F_ACC_PASS;
                } else {
                    self.start_submit();
                }
            }
            KeyCode::Backspace => {
                self.err = None;
                match f {
                    F_PASS => {
                        self.os_pass.pop();
                    }
                    F_REC => {
                        self.rec_key.pop();
                    }
                    F_ACC_EMAIL => {
                        self.acc_email.pop();
                    }
                    F_ACC_PASS => {
                        self.acc_pass.pop();
                    }
                    F_ACC_CODE => {
                        self.acc_code.pop();
                    }
                    _ => {}
                }
            }
            KeyCode::Char(c) if !ke.ctrl && !ke.alt && !c.is_control() => {
                self.err = None;
                match f {
                    F_PASS if self.os_pass.len() < 64 => self.os_pass.push(c),
                    F_REC if self.rec_key.len() < 48 => self.rec_key.push(c.to_ascii_uppercase()),
                    F_ACC_EMAIL if self.acc_email.len() < 96 => self.acc_email.push(c),
                    F_ACC_PASS if self.acc_pass.len() < 64 => self.acc_pass.push(c),
                    F_ACC_CODE if self.acc_code.len() < 6 && c.is_ascii_digit() => {
                        self.acc_code.push(c);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Whether an unlock is running in the background.
    fn working(&self) -> bool {
        self.job.is_some()
    }

    /// Starts unlocking on a thread of its own; `pump` collects the result.
    fn start_unlock(&mut self, vault: &persist::LockedVault, secret: String, recovery: bool, op: BusyOp) {
        let slot = alloc::sync::Arc::new(orbyt_kernel::memory::SpinLock::new(None));
        let out = slot.clone();
        let fallback = secret.clone();
        // The lock screen does not return (so `vault` stays alive) until the job is done.
        let vp = vault as *const persist::LockedVault as usize;
        let run = move || {
            let v = unsafe { &*(vp as *const persist::LockedVault) };
            let r = if recovery { v.unlock_with_recovery_key(&secret) } else { v.unlock_with_password(&secret) };
            *out.lock() = Some(r);
        };
        self.saw_decrypt.set(false);
        self.busy = Some(op);
        self.job = Some(UnlockJob { slot: slot.clone(), recovery, started_ms: timer::uptime_ms() });
        if orbyt_kernel::thread::spawn("corevault:desbloqueo", run).is_err() {
            // No thread: do it here (the screen waits, as before).
            let r = if recovery { vault.unlock_with_recovery_key(&fallback) } else { vault.unlock_with_password(&fallback) };
            *slot.lock() = Some(r);
        }
    }

    fn phase(&self) -> UnlockPhase {
        let (done, total) = orbyt_kernel::net::aes_gcm::progress();
        if total > 0 {
            self.saw_decrypt.set(true);
            UnlockPhase::Decrypting((done as f32 / total as f32).clamp(0.0, 1.0))
        } else if self.saw_decrypt.get() {
            UnlockPhase::Preparing
        } else {
            UnlockPhase::Checking
        }
    }

    fn pump(&mut self, vault: &persist::LockedVault) -> Option<(persist::PersistedState, bool)> {
        if let Some(job) = self.job.as_ref() {
            let res = job.slot.lock().take();
            let Some(res) = res else { return None };
            let job = self.job.take()?;
            let op = self.busy.take();
            serial_println!("[COREVAULT] desbloqueo en {} ms", timer::uptime_ms().saturating_sub(job.started_ms));
            match res {
                Some(st) => {
                    self.rec_key.clear();
                    return Some((st, job.recovery));
                }
                None => {
                    self.err = Some(String::from(match op {
                        Some(BusyOp::UnlockPassword) => "Contraseña incorrecta",
                        Some(BusyOp::UnlockRecovery) => "Clave CoreVault incorrecta o incompleta.",
                        _ => "La clave recuperada no corresponde a este volumen.",
                    }));
                    return None;
                }
            }
        }
        let op = self.busy.take()?;
        match op {
            BusyOp::UnlockPassword => {
                let pass = core::mem::take(&mut self.os_pass);
                if pass.is_empty() {
                    self.err = Some(String::from("Introduce tu contraseña"));
                    return None;
                }
                self.start_unlock(vault, pass, false, BusyOp::UnlockPassword);
            }
            BusyOp::UnlockRecovery => {
                let key = self.rec_key.clone();
                if key.trim().is_empty() {
                    self.err = Some(String::from("Escribe la clave de recuperación CoreVault."));
                    return None;
                }
                self.start_unlock(vault, key, true, BusyOp::UnlockRecovery);
            }
            BusyOp::CloudStart => {
                let email = self.acc_email.clone();
                let pass = core::mem::take(&mut self.acc_pass);
                let vault_id = vault.vault_id_hex();
                match account::recover_corevault_start(&email, &pass, &vault_id) {
                    Ok(OnlineRecoveryOutcome::RecoveredKey(key)) => {
                        if let Some(st) = vault.unlock_with_recovery_key(&key) {
                            return Some((st, true));
                        }
                        self.err = Some(String::from("La clave recuperada no corresponde a este volumen."));
                    }
                    Ok(OnlineRecoveryOutcome::Needs2fa(pending)) => {
                        self.saved_acc_pass = pass;
                        self.pending_2fa = Some(pending);
                        self.acc_method = 0;
                        self.acc_code.clear();
                        self.focus = F_ACC_CODE;
                        self.info = Some(String::from("Completa la verificación en dos pasos de tu OrbytAccount."));
                    }
                    Err(e) => {
                        self.err = Some(e);
                        self.focus = F_ACC_PASS;
                    }
                }
            }
            BusyOp::CloudSendCode => {
                if let Some(p) = self.pending_2fa.as_mut() {
                    match account::recover_corevault_send_email_code(p) {
                        Ok(()) => {
                            self.info = Some(format!("Código enviado a {}", p.email));
                        }
                        Err(e) => {
                            self.err = Some(e);
                        }
                    }
                }
                self.focus = F_ACC_CODE;
            }
            BusyOp::CloudVerify2fa => {
                let Some(p) = self.pending_2fa.as_ref() else {
                    self.err = Some(String::from("La verificación ha caducado."));
                    return None;
                };
                let method = p.methods.get(self.acc_method).cloned().unwrap_or_default();
                let code = core::mem::take(&mut self.acc_code);
                let vault_id = vault.vault_id_hex();
                match account::recover_corevault_verify_2fa(p, &method, &code, &self.saved_acc_pass, &vault_id) {
                    Ok(key) => {
                        self.saved_acc_pass.clear();
                        self.pending_2fa = None;
                        if let Some(st) = vault.unlock_with_recovery_key(&key) {
                            return Some((st, true));
                        }
                        self.err = Some(String::from("La clave recuperada no corresponde a este volumen."));
                    }
                    Err(e) => {
                        self.err = Some(e);
                    }
                }
            }
        }
        None
    }

    fn draw_recovery_input(
        &self,
        canvas: &mut Canvas,
        r: Rect,
        text: &str,
        placeholder: &str,
        masked: bool,
        focused: bool,
        blink: bool,
        hit_id: u8,
    ) {
        let bg = if focused { Color::rgba(255, 255, 255, 34) } else { Color::rgba(255, 255, 255, 20) };
        let border = if focused { Color::rgb(10, 132, 255) } else { Color::rgba(255, 255, 255, 70) };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 10, bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 10, border);
        let disp: String = if masked { "•".repeat(text.chars().count()) } else { String::from(text) };
        let shown = if disp.is_empty() { placeholder } else { disp.as_str() };
        let col = if disp.is_empty() { Color::rgba(255, 255, 255, 135) } else { Color::WHITE };
        draw_text_clipped(canvas, r.x + 12, r.y + 9, r.w - 24, shown, FontStyle::Ui14, col);
        if focused && blink && self.busy.is_none() {
            let tw = if disp.is_empty() { 0 } else { measure_text(&disp, FontStyle::Ui14).0.min(r.w - 24) };
            canvas.fill_rect(r.x + 12 + tw + 1, r.y + 8, 2, 18, Color::rgb(10, 132, 255));
        }
        self.hit(r, Hit::Field(hit_id));
    }

    /// Progress of a running unlock inside the password capsule: what it is doing, the
    /// percentage while decrypting, and a bar with a light sweeping across it.
    fn draw_progress(&self, canvas: &mut Canvas, r: Rect) {
        let now = timer::uptime_ms();
        let (msg, frac) = match self.phase() {
            UnlockPhase::Checking => (String::from("Comprobando contraseña..."), None),
            UnlockPhase::Decrypting(f) => (format!("Descifrando CoreVault... {} %", (f * 100.0) as u32), Some(f)),
            UnlockPhase::Preparing => (String::from("Preparando tu escritorio..."), Some(1.0)),
        };
        let mw = measure_text(&msg, FontStyle::Ui12).0;
        draw_text(canvas, r.x + (r.w - mw) / 2, r.y + 8, &msg, FontStyle::Ui12, Color::rgba(255, 255, 255, 230));
        // Bar along the bottom of the capsule.
        let track = Rect::new(r.x + 22, r.bottom() - 8, r.w - 44, 3);
        fill_rounded_rect(canvas, track.x, track.y, track.w, track.h, 1, Color::rgba(255, 255, 255, 40));
        match frac {
            Some(f) => {
                let fw = ((track.w as f32) * f) as i32;
                if fw > 0 {
                    fill_rounded_rect(canvas, track.x, track.y, fw, track.h, 1, Color::rgb(120, 190, 255));
                }
            }
            None => {
                // Not measurable yet: a segment gliding back and forth.
                let seg = track.w / 4;
                let period = 1400u64;
                let t = (now % period) as f32 / period as f32;
                let tri = if t < 0.5 { t * 2.0 } else { 2.0 - t * 2.0 };
                let ease = tri * tri * (3.0 - 2.0 * tri);
                let sx = track.x + ((track.w - seg) as f32 * ease) as i32;
                fill_rounded_rect(canvas, sx, track.y, seg, track.h, 1, Color::rgb(120, 190, 255));
            }
        }
    }

    fn render_lock_view(&self, canvas: &mut Canvas, vault: &persist::LockedVault, mx: i32, my: i32, _blink: bool) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;

        let dt = rtc::read_datetime();
        let (time_s, date_s) = i18n::format_lock_date(dt, i18n::Language::Es, true, 0);
        let (tw, _) = measure_text(&time_s, FontStyle::Display32);
        let (dw, _) = measure_text(&date_s, FontStyle::Ui14);

        draw_orbyt_logo(canvas, w / 2, h / 3 - 58, 72, Color::WHITE);
        draw_text(canvas, (w - tw) / 2, h / 3, &time_s, FontStyle::Display32, Color::WHITE);
        draw_text(canvas, (w - dw) / 2, h / 3 + 44, &date_s, FontStyle::Ui14, Color::rgb(210, 216, 228));

        let badge = "CoreVault • Volumen cifrado";
        let bw = measure_text(badge, FontStyle::Ui12).0;
        draw_text(canvas, (w - bw) / 2, h / 3 + 72, badge, FontStyle::Ui12, Color::rgba(210, 220, 238, 175));

        let pill_y = h - 134;
        let clean_user = vault.header.hint_user.trim();
        if !clean_user.is_empty() {
            let hello = format!("Hola, {}", clean_user);
            let (hw, _) = measure_text(&hello, FontStyle::Ui14Bold);
            draw_text(canvas, (w - hw) / 2, pill_y - 30, &hello, FontStyle::Ui14Bold, Color::WHITE);
        }

        let pill_w = 296;
        let pill_x = (w - pill_w) / 2;
        let pill_r = Rect::new(pill_x, pill_y, pill_w, 34);
        let has_err = self.err.is_some();
        fill_rounded_rect(canvas, pill_x, pill_y, pill_w, 34, 17, Color::rgba(255, 255, 255, 36));
        stroke_rounded_rect(
            canvas,
            pill_x,
            pill_y,
            pill_w,
            34,
            17,
            if has_err { Color::rgb(248, 113, 113) } else { Color::rgba(255, 255, 255, 95) },
        );

        if self.busy == Some(BusyOp::UnlockPassword) {
            self.draw_progress(canvas, pill_r);
        } else if self.os_pass.is_empty() {
            let ph = "Introduce contraseña y pulsa Enter";
            let pw = measure_text(ph, FontStyle::Ui12).0;
            draw_text(canvas, pill_x + (pill_w - pw) / 2, pill_y + 10, ph, FontStyle::Ui12, Color::rgba(255, 255, 255, 195));
        } else {
            let dots = "•".repeat(self.os_pass.chars().count());
            let dw_s = measure_text(&dots, FontStyle::Ui14).0.min(pill_w - 28);
            draw_text_clipped(canvas, pill_x + (pill_w - dw_s) / 2, pill_y + 8, pill_w - 28, &dots, FontStyle::Ui14, Color::WHITE);
        }
        self.hit(pill_r, Hit::Field(F_PASS));

        if let Some(err) = self.err.as_ref() {
            let ew = measure_text(err, FontStyle::Ui12).0;
            draw_text(canvas, (w - ew) / 2, pill_y + 42, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
        }

        // "¿Has olvidado la contraseña?" button right below the password pill
        let forgot_lbl = "¿Has olvidado la contraseña?";
        let fw = measure_text(forgot_lbl, FontStyle::Ui12).0 + 28;
        let forgot_y = if has_err { pill_y + 66 } else { pill_y + 50 };
        let forgot_r = Rect::new((w - fw) / 2, forgot_y, fw, 26);
        let fbg = if forgot_r.contains(mx, my) { Color::rgba(255, 255, 255, 36) } else { Color::rgba(255, 255, 255, 16) };
        fill_rounded_rect(canvas, forgot_r.x, forgot_r.y, forgot_r.w, forgot_r.h, 13, fbg);
        stroke_rounded_rect(canvas, forgot_r.x, forgot_r.y, forgot_r.w, forgot_r.h, 13, Color::rgba(255, 255, 255, 55));
        let flw = measure_text(forgot_lbl, FontStyle::Ui12).0;
        draw_text(canvas, forgot_r.x + (forgot_r.w - flw) / 2, forgot_r.y + 6, forgot_lbl, FontStyle::Ui12, Color::rgb(228, 234, 245));
        self.hit(forgot_r, Hit::OpenForgot);

        // Subtle power actions in bottom-right corner
        let reb_r = Rect::new(w - 196, h - 42, 84, 24);
        let off_r = Rect::new(w - 104, h - 42, 84, 24);
        for (r, lbl, act) in [(reb_r, "Reiniciar", Hit::Reboot), (off_r, "Apagar", Hit::Shutdown)] {
            let bg = if r.contains(mx, my) { Color::rgba(255, 255, 255, 32) } else { Color::rgba(255, 255, 255, 14) };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, bg);
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, r.x + (r.w - lw) / 2, r.y + 5, lbl, FontStyle::Ui12, Color::rgba(225, 230, 240, 210));
            self.hit(r, act);
        }
    }

    fn render_recovery_view(&self, canvas: &mut Canvas, vault: &persist::LockedVault, mx: i32, my: i32, blink: bool) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(0, 0, 0, 75));

        let card_w = 480;
        let card_h = match self.rec_mode {
            RecoveryMode::RecoveryKey => 320,
            RecoveryMode::OrbytAccount => if self.pending_2fa.is_some() { 392 } else { 366 },
        };
        let cx = w / 2;
        let card_x = cx - card_w / 2;
        let card_y = ((h - card_h) / 2 - 14).max(24);
        let card = Rect::new(card_x, card_y, card_w, card_h);

        draw_soft_shadow(canvas, card.x, card.y, card.w, card.h, 18, 22, 150);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 18, Color::rgba(22, 25, 34, 242));
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 18, Color::rgba(255, 255, 255, 55));

        // Top bar inside card: "< Volver" + title
        let back_r = Rect::new(card.x + 20, card.y + 18, 84, 26);
        let back_bg = if back_r.contains(mx, my) { Color::rgba(255, 255, 255, 34) } else { Color::rgba(255, 255, 255, 18) };
        fill_rounded_rect(canvas, back_r.x, back_r.y, back_r.w, back_r.h, 13, back_bg);
        let blbl = "< Volver";
        let blw = measure_text(blbl, FontStyle::Ui12).0;
        draw_text(canvas, back_r.x + (back_r.w - blw) / 2, back_r.y + 6, blbl, FontStyle::Ui12, Color::WHITE);
        self.hit(back_r, Hit::CloseForgot);

        let title = "Recuperar acceso";
        let tw = measure_text(title, FontStyle::Ui14Bold).0;
        draw_text(canvas, cx - tw / 2, card.y + 23, title, FontStyle::Ui14Bold, Color::WHITE);

        let sub = "Usa tu clave de recuperación o tu OrbytAccount";
        let sw = measure_text(sub, FontStyle::Ui12).0;
        draw_text(canvas, cx - sw / 2, card.y + 52, sub, FontStyle::Ui12, Color::rgb(172, 180, 198));

        // 2-tab segmented control
        let ix = card.x + 26;
        let iw = card.w - 52;
        let seg_y = card.y + 82;
        fill_rounded_rect(canvas, ix, seg_y, iw, 30, 9, Color::rgba(255, 255, 255, 16));
        let bw2 = iw / 2;
        for (i, (m, lbl)) in [
            (RecoveryMode::RecoveryKey, "Clave de recuperación"),
            (RecoveryMode::OrbytAccount, "OrbytAccount"),
        ]
        .iter()
        .enumerate()
        {
            let mr = Rect::new(ix + i as i32 * bw2 + 2, seg_y + 2, bw2 - 4, 26);
            if self.rec_mode == *m {
                fill_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 7, Color::rgb(10, 132, 255));
            }
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            let fg = if self.rec_mode == *m { Color::WHITE } else { Color::rgb(190, 198, 214) };
            draw_text(canvas, mr.x + (mr.w - lw) / 2, mr.y + 6, lbl, FontStyle::Ui12, fg);
            self.hit(mr, Hit::RecMode(*m));
        }

        let mut fy = seg_y + 44;
        match self.rec_mode {
            RecoveryMode::RecoveryKey => {
                draw_text(canvas, ix, fy, "Introduce tu corevaultkey:", FontStyle::Ui12, Color::rgb(195, 204, 220));
                fy += 20;
                self.draw_recovery_input(
                    canvas,
                    Rect::new(ix, fy, iw, 34),
                    &self.rec_key,
                    "XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX",
                    false,
                    self.focus == F_REC,
                    blink,
                    F_REC,
                );
                fy += 46;
            }
            RecoveryMode::OrbytAccount => {
                if let Some(p2) = self.pending_2fa.as_ref() {
                    draw_text_clipped(canvas, ix, fy, iw, &format!("Verificación en dos pasos ({})", p2.email), FontStyle::Ui12, Color::rgb(195, 204, 220));
                    fy += 20;
                    let m_cnt = p2.methods.len().max(1) as i32;
                    let mw = (iw - (m_cnt - 1) * 6) / m_cnt;
                    for (idx, m) in p2.methods.iter().enumerate() {
                        let mr = Rect::new(ix + idx as i32 * (mw + 6), fy, mw, 26);
                        let sel = self.acc_method == idx;
                        fill_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 7, if sel { Color::rgb(10, 132, 255) } else { Color::rgba(255, 255, 255, 22) });
                        let lbl = account::method_label(m);
                        let lw = measure_text(lbl, FontStyle::Ui12).0;
                        draw_text(canvas, mr.x + (mr.w - lw) / 2, mr.y + 6, lbl, FontStyle::Ui12, Color::WHITE);
                        self.hit(mr, Hit::Method(idx));
                    }
                    fy += 34;
                    self.draw_recovery_input(canvas, Rect::new(ix, fy, iw, 34), &self.acc_code, "Código de 6 dígitos", false, self.focus == F_ACC_CODE, blink, F_ACC_CODE);
                    fy += 42;
                    if p2.methods.get(self.acc_method).map(|s| s.as_str()) == Some("email2fa") {
                        let send_r = Rect::new(ix, fy, 148, 26);
                        fill_rounded_rect(canvas, send_r.x, send_r.y, send_r.w, send_r.h, 7, Color::rgba(255, 255, 255, 24));
                        let sl = "Enviar código";
                        let slw = measure_text(sl, FontStyle::Ui12).0;
                        draw_text(canvas, send_r.x + (send_r.w - slw) / 2, send_r.y + 6, sl, FontStyle::Ui12, Color::WHITE);
                        self.hit(send_r, Hit::SendCode);
                    }
                    let back2_r = Rect::new(ix + iw - 96, fy, 96, 26);
                    fill_rounded_rect(canvas, back2_r.x, back2_r.y, back2_r.w, back2_r.h, 7, Color::rgba(255, 255, 255, 24));
                    let bl = "Cancelar";
                    let blw = measure_text(bl, FontStyle::Ui12).0;
                    draw_text(canvas, back2_r.x + (back2_r.w - blw) / 2, back2_r.y + 6, bl, FontStyle::Ui12, Color::WHITE);
                    self.hit(back2_r, Hit::Cancel2fa);
                    fy += 34;
                } else {
                    draw_text(canvas, ix, fy, "Inicia sesión para descargar tu clave CoreVault cifrada:", FontStyle::Ui12, Color::rgb(195, 204, 220));
                    fy += 20;
                    self.draw_recovery_input(canvas, Rect::new(ix, fy, iw, 32), &self.acc_email, "Correo de OrbytAccount", false, self.focus == F_ACC_EMAIL, blink, F_ACC_EMAIL);
                    fy += 40;
                    self.draw_recovery_input(canvas, Rect::new(ix, fy, iw, 32), &self.acc_pass, "Contraseña de OrbytAccount", true, self.focus == F_ACC_PASS, blink, F_ACC_PASS);
                    fy += 44;
                }
            }
        }

        let btn_lbl = match self.busy {
            Some(BusyOp::UnlockRecovery) if self.working() => match self.phase() {
                UnlockPhase::Checking => "Comprobando la clave...",
                UnlockPhase::Decrypting(_) => "Descifrando CoreVault...",
                UnlockPhase::Preparing => "Preparando tu escritorio...",
            },
            Some(BusyOp::UnlockRecovery) => "Descifrando CoreVault...",
            Some(BusyOp::CloudStart) | Some(BusyOp::CloudSendCode) | Some(BusyOp::CloudVerify2fa) => "Conectando con OrbytAccount...",
            _ => match self.rec_mode {
                RecoveryMode::OrbytAccount if self.pending_2fa.is_none() => "Recuperar y desbloquear",
                _ => "Desbloquear",
            },
        };
        let btn_r = Rect::new(ix, fy, iw, 34);
        let btn_bg = if self.busy.is_some() {
            Color::rgb(52, 86, 140)
        } else if btn_r.contains(mx, my) {
            Color::rgb(30, 148, 255)
        } else {
            Color::rgb(10, 132, 255)
        };
        fill_rounded_rect(canvas, btn_r.x, btn_r.y, btn_r.w, btn_r.h, 10, btn_bg);
        let bw = measure_text(btn_lbl, FontStyle::Ui14Bold).0;
        draw_text(canvas, btn_r.x + (btn_r.w - bw) / 2, btn_r.y + 9, btn_lbl, FontStyle::Ui14Bold, Color::WHITE);
        self.hit(btn_r, Hit::Submit);
        fy += 42;

        if let Some(err) = self.err.as_ref() {
            draw_text_clipped(canvas, ix, fy, iw, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
        } else if let Some(info) = self.info.as_ref() {
            draw_text_clipped(canvas, ix, fy, iw, info, FontStyle::Ui12, Color::rgb(74, 222, 128));
        }

        let vid_short: String = vault.vault_id_hex().chars().take(12).collect();
        let footer = if vault.header.has_account_backup {
            format!("ID: {} • Copia en OrbytAccount", vid_short.to_ascii_uppercase())
        } else {
            format!("ID: {}", vid_short.to_ascii_uppercase())
        };
        draw_text_clipped(canvas, ix, card.bottom() - 26, iw - 120, &footer, FontStyle::Ui12, Color::rgb(130, 138, 156));

        // 2-step "Borrar disco" inside recovery view
        if self.confirm_wipe {
            let r_no = Rect::new(card.right() - 94, card.bottom() - 32, 72, 22);
            let r_yes = Rect::new(r_no.x - 134, card.bottom() - 32, 126, 22);
            fill_rounded_rect(canvas, r_yes.x, r_yes.y, r_yes.w, r_yes.h, 6, Color::rgb(220, 38, 38));
            let yw = measure_text("Confirmar borrado", FontStyle::Ui12).0;
            draw_text(canvas, r_yes.x + (r_yes.w - yw) / 2, r_yes.y + 4, "Confirmar borrado", FontStyle::Ui12, Color::WHITE);
            self.hit(r_yes, Hit::WipeConfirm);

            fill_rounded_rect(canvas, r_no.x, r_no.y, r_no.w, r_no.h, 6, Color::rgba(255, 255, 255, 24));
            let nw = measure_text("Cancelar", FontStyle::Ui12).0;
            draw_text(canvas, r_no.x + (r_no.w - nw) / 2, r_no.y + 4, "Cancelar", FontStyle::Ui12, Color::WHITE);
            self.hit(r_no, Hit::WipeCancel);
        } else {
            let r_w = Rect::new(card.right() - 118, card.bottom() - 32, 96, 22);
            fill_rounded_rect(canvas, r_w.x, r_w.y, r_w.w, r_w.h, 6, Color::rgba(239, 68, 68, 38));
            stroke_rounded_rect(canvas, r_w.x, r_w.y, r_w.w, r_w.h, 6, Color::rgba(239, 68, 68, 120));
            let ww = measure_text("Borrar disco", FontStyle::Ui12).0;
            draw_text(canvas, r_w.x + (r_w.w - ww) / 2, r_w.y + 4, "Borrar disco", FontStyle::Ui12, Color::rgb(252, 165, 165));
            self.hit(r_w, Hit::WipeArm);
        }
    }

    fn render(&self, canvas: &mut Canvas, bg_buf: &[u32], vault: &persist::LockedVault, mx: i32, my: i32, blink: bool) {
        self.hits.borrow_mut().clear();
        canvas.blit_full(bg_buf);
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(6, 8, 14, 155));

        if self.show_recovery {
            self.render_recovery_view(canvas, vault, mx, my, blink);
        } else {
            self.render_lock_view(canvas, vault, mx, my, blink);
        }
    }
}

pub fn run_unlock_screen(
    canvas: &mut Canvas,
    fb_ptr: *mut u32,
    stride: usize,
    fmt: PixelFormat,
    vault: &persist::LockedVault,
) -> (persist::PersistedState, bool) {
    while ps2::pop_mouse().is_some() {}
    while ps2::pop_key().is_some() {}

    let w = canvas.width;
    let h = canvas.height;
    let bg_buf = render_wallpaper(w, h, WallpaperKind::ObsidianOrbit, fmt);
    cursor_overlay::init(fb_ptr, stride, w, h, fmt);

    let mut state = UnlockState::new();
    let (mut mx, mut my) = ps2::current_mouse_pos();
    let mut prev_left = false;
    let mut last_blink = true;
    let mut last_clock_min = rtc::read_datetime().minute;
    let mut dirty = true;
    let mut last_frame_ms = 0u64;

    serial_println!("[COREVAULT] Pre-boot lock screen active");

    loop {
        let mut had_input = false;

        while let Some(me) = ps2::pop_mouse() {
            had_input = true;
            mx = me.x;
            my = me.y;
            dirty = true;
            if me.left && !prev_left {
                state.on_click(mx, my);
            }
            prev_left = me.left;
        }

        while let Some(ke) = ps2::pop_key() {
            had_input = true;
            dirty = true;
            state.on_key(ke);
        }

        let dt_now = rtc::read_datetime();
        if dt_now.minute != last_clock_min {
            last_clock_min = dt_now.minute;
            dirty = true;
        }

        let blink_now = (timer::ticks() / 125) % 2 == 0;
        if blink_now != last_blink {
            last_blink = blink_now;
            dirty = true;
        }
        // Unlocking in the background: redraw ~30 times a second for the progress.
        if state.working() && timer::uptime_ms().saturating_sub(last_frame_ms) >= 33 {
            dirty = true;
        }

        if dirty {
            dirty = false;
            last_frame_ms = timer::uptime_ms();
            state.render(canvas, &bg_buf, vault, mx, my, last_blink);
            cursor_overlay::present(canvas, fb_ptr, stride, true);

            if let Some(unlocked) = state.pump(vault) {
                serial_println!("[COREVAULT] Volume unlocked");
                return unlocked;
            }
            if state.working() {
                // Keep the screen moving while the thread works.
            } else if state.err.is_some() || state.info.is_some() || state.pending_2fa.is_some() {
                dirty = true;
            }
        }

        if !had_input && !dirty {
            unsafe { hlt() };
        }
    }
}

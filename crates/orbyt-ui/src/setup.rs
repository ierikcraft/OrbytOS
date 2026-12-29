//! OrbytOS Setup Assistant — macOS-style first-run experience.
//!
//! Layout follows Apple's Setup Assistant: an animated multilingual "hello", then one solid
//! window per step with a centered icon, a title and subtitle, inset grouped lists and the
//! "Back" / "Continue" buttons in the bottom-right corner.
//!
//! Steps: Hello → Language → Keyboard & time → Network (real hardware) → OrbytAccount sign-in →
//! RionAI account link → Local AI (optional download) → Computer account → Appearance → Welcome.
//!
//! Hit-testing uses the rectangles recorded while rendering the last frame, so layout and click
//! handling never drift apart.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_bluetooth_icon, draw_orbyt_logo, draw_wifi_icon};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient,
    stroke_rounded_rect,
};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::io::hlt;
use orbyt_kernel::ps2::{self, KeyCode, KeyEvent};
use orbyt_kernel::{serial_println, timer};

use crate::account;
use crate::i18n::{self, Language};
use crate::nethw;
use crate::prefs::{self, KeyboardLayout};
use crate::qr::QrCode;
use crate::rion::{self, LinkRequest, LinkStatus};
use crate::theme::{AccentColor, Theme, ThemeMode};

const STEP_HELLO: u8 = 0;
const STEP_LANGUAGE: u8 = 1;
const STEP_KEYBOARD: u8 = 2;
const STEP_NETWORK: u8 = 3;
const STEP_ORBYT: u8 = 4;
const STEP_RION: u8 = 5;
const STEP_AI: u8 = 6;
const STEP_ACCOUNT: u8 = 7;
const STEP_LOOK: u8 = 8;
const STEP_DONE: u8 = 9;

// OrbytAccount fields (share `focus` with the computer-account fields 1..=4).
const F_ACC_EMAIL: u8 = 5;
const F_ACC_PASS: u8 = 6;
const F_ACC_CODE: u8 = 7;
/// Wi-Fi password.
const F_WIFI: u8 = 8;

const WIN_W: i32 = 820;
const WIN_H: i32 = 600;
const ROW_H: i32 = 44;
const LINK_POLL_MS: u64 = 3_000;
const LINK_TTL_MS: u64 = 10 * 60 * 1000;

const GREETINGS: [&str; 8] = ["hola", "hello", "bon dia", "bonjour", "ciao", "hallo", "olá", "hej"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Start,
    Back,
    Next,
    Skip,
    Lang(Language),
    Kbd(KeyboardLayout),
    Clock24(bool),
    TzMinus,
    TzPlus,
    Field(u8),
    Mode(ThemeMode),
    Accent(AccentColor),
    LinkRetry,
    AiGet,
    AiPause,
    AccMethod(usize),
    AccSendCode,
    AccCancel2fa,
    AccMode(AccMode),
    AccQrRetry,
    ToggleCoreVault,
    BackupCoreVault,
    /// A Wi-Fi network, by its place in the list.
    Wifi(u8),
    WifiJoin,
}

/// Blocking OrbytAccount request, run by `pump_account` once its "connecting" frame is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccOp {
    Login,
    SendCode,
    Verify,
    QrStart,
    BackupCoreVault,
}

/// How the OrbytAccount step signs in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccMode {
    /// Email + password typed here.
    Password,
    /// OrbytVerify QR: confirm on a phone that is already signed in.
    Qr,
    /// QR to account.erikhub.com to create the account on the phone (it needs a CAPTCHA).
    Create,
}

/// How often the QR sign-in asks the server whether the phone confirmed.
const QR_POLL_MS: u64 = 3_000;

#[derive(Clone)]
enum LinkUi {
    /// Code not requested yet (requested right after the next frame is on screen).
    Idle,
    Waiting(LinkRequest),
    Linked,
    Failed(String),
}

struct SetupState {
    step: u8,
    start_ms: u64,
    custom_wallpaper: bool,
    // Account fields: 1 = full name, 2 = computer name, 3 = password, 4 = verify
    user_name: String,
    computer_name: String,
    password: String,
    password2: String,
    focus: u8,
    account_error: Option<&'static str>,
    link: LinkUi,
    last_poll_ms: u64,
    acc_email: String,
    acc_pass: String,
    acc_code: String,
    acc_method: usize,
    acc_msg: Option<(String, bool)>,
    acc_busy: Option<AccOp>,
    acc_mode: AccMode,
    /// Active OrbytVerify code and its QR.
    acc_qr: Option<(account::QrLogin, QrCode)>,
    acc_qr_expired: bool,
    acc_last_poll: u64,
    /// QR of the account website (create-account mode).
    register_qr: Option<QrCode>,
    cv_enabled: bool,
    cv_recovery_key: String,
    cv_acc_pass_cache: String,
    cv_backup_msg: Option<(String, bool)>,
    /// Wi-Fi networks as drawn, the one chosen and its password.
    wifi_names: RefCell<Vec<String>>,
    wifi_sel: Option<String>,
    wifi_pass: String,
    hits: RefCell<Vec<(Rect, Hit)>>,
}

// ------------------------------------------------------------------------------------ palette

pub(crate) struct Pal {
    pub window: Color,
    pub list: Color,
    pub list_border: Color,
    pub sep: Color,
    pub text: Color,
    pub text2: Color,
    pub text3: Color,
    pub accent: Color,
    pub button: Color,
    pub dark: bool,
}

impl Pal {
    pub fn new(theme: &Theme) -> Self {
        let dark = theme.mode == ThemeMode::Dark;
        if dark {
            Self {
                window: Color::rgb(36, 36, 38),
                list: Color::rgb(48, 48, 51),
                list_border: Color::rgb(60, 60, 64),
                sep: Color::rgb(64, 64, 68),
                text: Color::rgb(242, 242, 245),
                text2: Color::rgb(170, 170, 178),
                text3: Color::rgb(120, 120, 128),
                accent: theme.accent,
                button: Color::rgb(72, 72, 76),
                dark,
            }
        } else {
            Self {
                window: Color::rgb(246, 246, 248),
                list: Color::WHITE,
                list_border: Color::rgb(222, 222, 226),
                sep: Color::rgb(229, 229, 234),
                text: Color::rgb(28, 28, 30),
                text2: Color::rgb(110, 110, 116),
                text3: Color::rgb(160, 160, 166),
                accent: theme.accent,
                button: Color::rgb(226, 226, 230),
                dark,
            }
        }
    }
}

// ------------------------------------------------------------------------------------ helpers

pub(crate) fn center_text(canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, text: &str, style: FontStyle, color: Color) {
    let w = measure_text(text, style).0.min(max_w);
    draw_text_clipped(canvas, cx - w / 2, y, max_w, text, style, color);
}

/// Wraps `text` into lines no wider than `max_w`.
pub(crate) fn wrap(text: &str, max_w: i32, style: FontStyle) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ') {
        let cand = if cur.is_empty() { String::from(word) } else { format!("{} {}", cur, word) };
        if measure_text(&cand, style).0 > max_w && !cur.is_empty() {
            lines.push(core::mem::take(&mut cur));
            cur.push_str(word);
        } else {
            cur = cand;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

pub(crate) fn center_paragraph(canvas: &mut Canvas, cx: i32, y: i32, max_w: i32, text: &str, color: Color) -> i32 {
    let mut yy = y;
    for line in wrap(text, max_w, FontStyle::Ui14) {
        center_text(canvas, cx, yy, max_w, &line, FontStyle::Ui14, color);
        yy += 20;
    }
    yy
}

pub(crate) fn draw_check(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    draw_line_aa(canvas, cx - 6, cy, cx - 2, cy + 4, 30, color);
    draw_line_aa(canvas, cx - 2, cy + 4, cx + 6, cy - 5, 30, color);
}

pub(crate) fn draw_spinner(canvas: &mut Canvas, cx: i32, cy: i32, r: i32, color: Color) {
    const DIRS: [(i32, i32); 8] = [(0, -10), (7, -7), (10, 0), (7, 7), (0, 10), (-7, 7), (-10, 0), (-7, -7)];
    let phase = ((timer::uptime_ms() / 110) % 8) as usize;
    for (i, &(dx, dy)) in DIRS.iter().enumerate() {
        let age = (i + 8 - phase) % 8;
        let a = 255u32.saturating_sub(age as u32 * 28) as u8;
        draw_line_aa(
            canvas,
            cx + dx * r / 20,
            cy + dy * r / 20,
            cx + dx * r / 10,
            cy + dy * r / 10,
            36,
            color.with_alpha(a.max(50)),
        );
    }
}

/// Rounded "app icon" tile with a vertical gradient, used at the top of each step.
pub(crate) fn icon_tile(canvas: &mut Canvas, cx: i32, cy: i32, top: Color, bottom: Color) {
    draw_soft_shadow(canvas, cx - 32, cy - 32, 64, 64, 16, 10, 60);
    fill_rounded_rect_vgradient(canvas, cx - 32, cy - 32, 64, 64, 16, top, bottom);
}

fn draw_globe(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    orbyt_gfx::shapes::stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 18 * 16, 14, c);
    draw_line_aa(canvas, cx - 18, cy, cx + 18, cy, 22, c);
    draw_line_aa(canvas, cx, cy - 18, cx, cy + 18, 22, c);
    orbyt_gfx::shapes::stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 9 * 16, 12, c.with_alpha(200));
    draw_line_aa(canvas, cx - 15, cy - 9, cx + 15, cy - 9, 18, c);
    draw_line_aa(canvas, cx - 15, cy + 9, cx + 15, cy + 9, 18, c);
}

fn draw_keyboard_glyph(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    stroke_rounded_rect(canvas, cx - 20, cy - 12, 40, 24, 4, c);
    for row in 0..2 {
        for col in 0..5 {
            canvas.fill_rect(cx - 15 + col * 7, cy - 7 + row * 6, 4, 3, c);
        }
    }
    canvas.fill_rect(cx - 9, cy + 6, 18, 3, c);
}

fn draw_ethernet_glyph(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    stroke_rounded_rect(canvas, cx - 8, cy - 7, 16, 12, 2, c);
    canvas.fill_rect(cx - 3, cy + 5, 6, 3, c);
    for i in 0..3 {
        canvas.fill_rect(cx - 5 + i * 4, cy - 4, 2, 4, c);
    }
}

fn draw_person(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    fill_circle_aa(canvas, cx, cy - 8, 8, c);
    fill_rounded_rect(canvas, cx - 15, cy + 4, 30, 14, 7, c);
}

fn draw_spark(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    draw_line_aa(canvas, cx, cy - 16, cx, cy + 16, 40, c);
    draw_line_aa(canvas, cx - 16, cy, cx + 16, cy, 40, c);
    draw_line_aa(canvas, cx - 9, cy - 9, cx + 9, cy + 9, 26, c);
    draw_line_aa(canvas, cx + 9, cy - 9, cx - 9, cy + 9, 26, c);
}

fn draw_brush(canvas: &mut Canvas, cx: i32, cy: i32, c: Color) {
    fill_circle_aa(canvas, cx - 6, cy - 4, 9, c.with_alpha(230));
    fill_circle_aa(canvas, cx + 7, cy - 4, 9, c.with_alpha(170));
    fill_circle_aa(canvas, cx, cy + 7, 9, c.with_alpha(120));
}

impl SetupState {
    fn new(start_ms: u64) -> Self {
        Self {
            step: STEP_HELLO,
            start_ms,
            custom_wallpaper: false,
            user_name: String::new(),
            computer_name: String::from("OrbytOS"),
            password: String::new(),
            password2: String::new(),
            focus: 0,
            account_error: None,
            link: if rion::is_linked() { LinkUi::Linked } else { LinkUi::Idle },
            last_poll_ms: 0,
            acc_email: account::profile().map(|p| p.email).unwrap_or_default(),
            acc_pass: String::new(),
            acc_code: String::new(),
            acc_method: 0,
            acc_msg: None,
            acc_busy: None,
            acc_mode: AccMode::Password,
            acc_qr: None,
            acc_qr_expired: false,
            acc_last_poll: 0,
            register_qr: crate::qr::encode(account::REGISTER_URL.as_bytes()),
            cv_enabled: true,
            cv_recovery_key: String::new(),
            cv_acc_pass_cache: String::new(),
            cv_backup_msg: None,
            wifi_names: RefCell::new(Vec::new()),
            wifi_sel: None,
            wifi_pass: String::new(),
            hits: RefCell::new(Vec::new()),
        }
    }

    fn hit(&self, r: Rect, h: Hit) {
        self.hits.borrow_mut().push((r, h));
    }

    fn window_rect(w: usize, h: usize) -> Rect {
        let ww = WIN_W.min(w as i32 - 40);
        let wh = WIN_H.min(h as i32 - 40);
        Rect::new((w as i32 - ww) / 2, (h as i32 - wh) / 2, ww, wh)
    }

    fn go(&mut self, step: u8) {
        self.step = step.min(STEP_DONE);
        self.focus = match self.step {
            STEP_ACCOUNT => 1,
            STEP_ORBYT if account::pending_2fa().is_some() => F_ACC_CODE,
            STEP_ORBYT if self.acc_mode != AccMode::Password => 0,
            STEP_ORBYT if !account::signed_in() => {
                if self.acc_email.is_empty() { F_ACC_EMAIL } else { F_ACC_PASS }
            }
            _ => 0,
        };
        self.account_error = None;
    }

    /// Validates the current step and moves on. Returns true when setup is finished.
    fn next(&mut self) -> bool {
        match self.step {
            STEP_ACCOUNT => {
                if self.user_name.trim().is_empty() {
                    self.account_error = Some("name");
                    self.focus = 1;
                    return false;
                }
                if self.password != self.password2 {
                    self.account_error = Some("mismatch");
                    self.focus = 4;
                    return false;
                }
                if !self.password.is_empty() && prefs::set_password(&self.password).is_err() {
                    self.account_error = Some("weak");
                    self.focus = 3;
                    return false;
                }
                let computer = if self.computer_name.trim().is_empty() { "OrbytOS" } else { self.computer_name.trim() };
                prefs::set_user_profile(self.user_name.trim(), computer);
                if !self.password.is_empty() && self.cv_enabled {
                    if let Ok(key) = orbyt_kernel::corevault::enable(&self.password, self.user_name.trim(), computer) {
                        prefs::set_corevault_state(&key, false);
                        self.cv_recovery_key = key;
                    }
                } else {
                    orbyt_kernel::corevault::disable();
                    prefs::clear_corevault_state();
                    self.cv_recovery_key.clear();
                }
                self.go(STEP_LOOK);
            }
            STEP_ORBYT => {
                if self.acc_busy.is_some() {
                    return false;
                }
                if account::signed_in() {
                    self.adopt_account_name();
                    self.go(STEP_RION);
                } else if account::pending_2fa().is_some() {
                    self.acc_busy = Some(AccOp::Verify);
                } else if self.acc_mode == AccMode::Create {
                    // "I've created it": sign in with the phone, which is now signed in.
                    self.set_acc_mode(AccMode::Qr);
                } else if self.acc_mode == AccMode::Qr {
                    self.go(STEP_RION);
                } else if self.acc_email.trim().is_empty() && self.acc_pass.is_empty() {
                    // Nothing typed: "Set Up Later".
                    self.go(STEP_RION);
                } else {
                    self.acc_busy = Some(AccOp::Login);
                }
            }
            STEP_DONE => return true,
            s => self.go(s + 1),
        }
        false
    }

    fn set_acc_mode(&mut self, mode: AccMode) {
        self.acc_mode = mode;
        self.acc_msg = None;
        self.focus = 0;
        match mode {
            AccMode::Password => {
                self.focus = if self.acc_email.is_empty() { F_ACC_EMAIL } else { F_ACC_PASS };
            }
            AccMode::Qr => {
                let stale = self.acc_qr_expired
                    || self.acc_qr.as_ref().map_or(true, |(q, _)| {
                        timer::uptime_ms().saturating_sub(q.started_ms) > account::QR_TTL_MS - 30_000
                    });
                if stale && self.acc_busy.is_none() {
                    self.acc_qr = None;
                    self.acc_busy = Some(AccOp::QrStart);
                }
            }
            AccMode::Create => {}
        }
    }

    /// QR sign-in: asks the server every few seconds whether the phone confirmed.
    /// Blocks for one request; the cursor keeps moving thanks to the IRQ overlay.
    fn poll_qr(&mut self) -> bool {
        if self.step != STEP_ORBYT || self.acc_mode != AccMode::Qr || self.acc_qr_expired || account::signed_in() {
            return false;
        }
        let Some((q, _)) = &self.acc_qr else { return false };
        let now = timer::uptime_ms();
        if now.saturating_sub(self.acc_last_poll) < QR_POLL_MS {
            return false;
        }
        self.acc_last_poll = now;
        match account::qr_poll(q) {
            account::QrPoll::Waiting => false,
            account::QrPoll::SignedIn(p) => {
                serial_println!("[SETUP] OrbytAccount: signed in with QR as {}", p.id);
                self.acc_qr = None;
                self.acc_msg = None;
                self.adopt_account_name();
                true
            }
            account::QrPoll::Expired => {
                self.acc_qr_expired = true;
                true
            }
            account::QrPoll::Failed(e) => {
                self.acc_qr_expired = true;
                self.acc_msg = Some((e, false));
                true
            }
        }
    }

    /// Uses the OrbytAccount name for the computer account if none was typed yet.
    fn adopt_account_name(&mut self) {
        if self.user_name.trim().is_empty() {
            if let Some(p) = account::profile() {
                self.user_name = p.name.chars().take(32).collect();
            }
        }
    }

    fn back(&mut self) {
        if self.step > STEP_HELLO {
            self.go(self.step - 1);
        }
    }

    // -------------------------------------------------------------------------------- render

    fn render(&self, canvas: &mut Canvas, wallpaper_buf: &[u32], theme: &Theme, mx: i32, my: i32, blink: bool) {
        self.hits.borrow_mut().clear();
        let pal = Pal::new(theme);
        let lang = prefs::language();

        if self.step == STEP_HELLO {
            self.render_hello(canvas, wallpaper_buf, &pal, lang, mx, my);
            return;
        }

        canvas.blit_full(wallpaper_buf);
        canvas.fill_rect_alpha(0, 0, canvas.width as i32, canvas.height as i32, Color::rgba(0, 0, 0, if pal.dark { 90 } else { 40 }));

        let win = Self::window_rect(canvas.width, canvas.height);
        draw_soft_shadow(canvas, win.x, win.y, win.w, win.h, 14, 34, 120);
        fill_rounded_rect(canvas, win.x, win.y, win.w, win.h, 14, pal.window);
        stroke_rounded_rect(canvas, win.x, win.y, win.w, win.h, 14, if pal.dark { Color::rgb(70, 70, 74) } else { Color::rgb(210, 210, 214) });

        let cx = win.x + win.w / 2;
        let col_w = 520.min(win.w - 120);
        let col_x = cx - col_w / 2;

        let next_label = match self.step {
            STEP_ORBYT => {
                if account::signed_in() {
                    i18n::tr(lang, "Continuar", "Continue", "Continua")
                } else if account::pending_2fa().is_some() {
                    i18n::tr(lang, "Verificar", "Verify", "Verifica")
                } else if self.acc_mode == AccMode::Create {
                    i18n::tr(lang, "Ya la he creado", "I've Created It", "Ja l'he creat")
                } else if self.acc_mode == AccMode::Qr {
                    i18n::tr(lang, "Omitir", "Skip", "Omet")
                } else if self.acc_email.trim().is_empty() && self.acc_pass.is_empty() {
                    i18n::tr(lang, "Omitir", "Skip", "Omet")
                } else {
                    i18n::tr(lang, "Iniciar sesión", "Sign In", "Inicia sessió")
                }
            }
            STEP_RION => match self.link {
                LinkUi::Linked => i18n::tr(lang, "Continuar", "Continue", "Continua"),
                _ => i18n::tr(lang, "Omitir", "Skip", "Omet"),
            },
            STEP_AI if crate::aero::enabled() => i18n::tr(lang, "Continuar", "Continue", "Continua"),
            STEP_AI => i18n::tr(lang, "Ahora no", "Not Now", "Ara no"),
            STEP_DONE => i18n::tr(lang, "Empezar", "Get Started", "Comença"),
            _ => i18n::tr(lang, "Continuar", "Continue", "Continua"),
        };

        match self.step {
            STEP_LANGUAGE => self.render_language(canvas, &pal, lang, cx, col_x, col_w, win, mx, my),
            STEP_KEYBOARD => self.render_keyboard(canvas, &pal, lang, cx, col_x, col_w, win, mx, my),
            STEP_NETWORK => self.render_network(canvas, &pal, lang, cx, col_x, col_w, win, blink),
            STEP_ORBYT => self.render_orbyt(canvas, &pal, lang, cx, col_x, col_w, win, mx, my, blink),
            STEP_RION => self.render_rion(canvas, &pal, lang, cx, col_x, col_w, win, mx, my),
            STEP_AI => self.render_ai(canvas, &pal, lang, cx, col_x, col_w, win, mx, my),
            STEP_ACCOUNT => self.render_account(canvas, &pal, lang, cx, col_x, col_w, win, blink),
            STEP_LOOK => self.render_look(canvas, &pal, theme, lang, cx, win, mx, my),
            _ => self.render_done(canvas, &pal, lang, cx, col_w, win),
        }

        // Footer: [Atrás] [Continuar] bottom-right, like macOS.
        let by = win.bottom() - 52;
        let next_w = measure_text(next_label, FontStyle::Ui14).0 + 44;
        let next_r = Rect::new(win.right() - 28 - next_w, by, next_w, 30);
        let back_lbl = i18n::tr(lang, "Atrás", "Back", "Enrere");
        let back_w = measure_text(back_lbl, FontStyle::Ui14).0 + 44;
        let back_r = Rect::new(next_r.x - 12 - back_w, by, back_w, 30);

        let back_hover = back_r.contains(mx, my);
        fill_rounded_rect(canvas, back_r.x, back_r.y, back_r.w, back_r.h, 8, if back_hover { pal.button.lerp(pal.text, 20) } else { pal.button });
        center_text(canvas, back_r.x + back_r.w / 2, back_r.y + 7, back_r.w, back_lbl, FontStyle::Ui14, pal.text);
        self.hit(back_r, Hit::Back);

        let next_hover = next_r.contains(mx, my);
        let next_bg = if next_hover { pal.accent.lerp(Color::WHITE, 30) } else { pal.accent };
        fill_rounded_rect(canvas, next_r.x, next_r.y, next_r.w, next_r.h, 8, next_bg);
        center_text(canvas, next_r.x + next_r.w / 2, next_r.y + 7, next_r.w, next_label, FontStyle::Ui14, Color::WHITE);
        self.hit(next_r, Hit::Next);
    }

    fn render_header(
        &self,
        canvas: &mut Canvas,
        pal: &Pal,
        cx: i32,
        win: Rect,
        col_w: i32,
        title: &str,
        subtitle: &str,
        icon: impl FnOnce(&mut Canvas, i32, i32),
    ) -> i32 {
        let icon_cy = win.y + 74;
        icon(canvas, cx, icon_cy);
        center_text(canvas, cx, win.y + 122, col_w + 80, title, FontStyle::Display32, pal.text);
        center_paragraph(canvas, cx, win.y + 168, col_w, subtitle, pal.text2) + 14
    }

    fn render_hello(&self, canvas: &mut Canvas, wallpaper_buf: &[u32], pal: &Pal, lang: Language, mx: i32, my: i32) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        canvas.blit_full(wallpaper_buf);
        canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(0, 0, 0, 70));

        // Cycle greetings with a fade-in / hold / fade-out every 2.2 s.
        let t = timer::uptime_ms().saturating_sub(self.start_ms);
        let period = 2200u64;
        let idx = ((t / period) as usize) % GREETINGS.len();
        let phase = t % period;
        let alpha = if phase < 450 {
            (phase * 255 / 450) as u8
        } else if phase > period - 450 {
            ((period - phase) * 255 / 450) as u8
        } else {
            255
        };
        let greeting = GREETINGS[idx];
        let gw = measure_text(greeting, FontStyle::Hero56).0;
        let rise = if phase < 450 { ((450 - phase) / 30) as i32 } else { 0 };
        draw_text(canvas, (w - gw) / 2, h / 2 - 70 + rise, greeting, FontStyle::Hero56, Color::WHITE.with_alpha(alpha));

        // Round arrow button + hint, like Apple's "hello" screen.
        let bcx = w / 2;
        let bcy = h / 2 + 70;
        let r = Rect::new(bcx - 26, bcy - 26, 52, 52);
        let hover = r.contains(mx, my);
        fill_circle_aa(canvas, bcx, bcy, 26, Color::rgba(255, 255, 255, if hover { 90 } else { 55 }));
        draw_line_aa(canvas, bcx - 9, bcy, bcx + 9, bcy, 40, Color::WHITE);
        draw_line_aa(canvas, bcx + 1, bcy - 8, bcx + 9, bcy, 40, Color::WHITE);
        draw_line_aa(canvas, bcx + 1, bcy + 8, bcx + 9, bcy, 40, Color::WHITE);
        self.hit(r, Hit::Start);

        let hint = i18n::tr(lang, "Pulsa Intro o haz clic para empezar", "Press Return or click to get started", "Prem Retorn o fes clic per començar");
        center_text(canvas, bcx, bcy + 46, w, hint, FontStyle::Ui14, Color::rgba(255, 255, 255, 190));

        draw_orbyt_logo(canvas, w / 2, h - 60, 28, Color::rgba(255, 255, 255, 170));
        let _ = pal;
    }

    fn render_language(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, mx: i32, my: i32) {
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "Selecciona tu idioma", "Select Your Language", "Selecciona el teu idioma"),
            i18n::tr(
                lang,
                "OrbytOS usará este idioma en todo el sistema. Puedes cambiarlo después en Ajustes.",
                "OrbytOS will use this language everywhere. You can change it later in Settings.",
                "OrbytOS farà servir aquest idioma a tot el sistema. Pots canviar-lo després a Configuració.",
            ),
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(90, 170, 255), Color::rgb(30, 110, 235));
                draw_globe(c, x, y, Color::WHITE);
            },
        );
        let list = Rect::new(col_x, y, col_w, ROW_H * 3);
        fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
        stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
        for (i, &l) in Language::ALL.iter().enumerate() {
            let r = Rect::new(list.x, list.y + i as i32 * ROW_H, list.w, ROW_H);
            let sel = lang == l;
            if sel {
                fill_rounded_rect(canvas, r.x + 4, r.y + 4, r.w - 8, r.h - 8, 7, pal.accent);
            } else if r.contains(mx, my) {
                fill_rounded_rect(canvas, r.x + 4, r.y + 4, r.w - 8, r.h - 8, 7, pal.sep);
            }
            let fg = if sel { Color::WHITE } else { pal.text };
            draw_text(canvas, r.x + 18, r.y + 13, l.native_name(), FontStyle::Ui14, fg);
            let (rw, _) = measure_text(l.locale_region(), FontStyle::Ui12);
            draw_text(canvas, r.right() - 44 - rw, r.y + 14, l.locale_region(), FontStyle::Ui12, if sel { Color::rgba(255, 255, 255, 200) } else { pal.text3 });
            if sel {
                draw_check(canvas, r.right() - 24, r.y + 22, Color::WHITE);
            }
            if i < 2 && !sel && lang != Language::ALL[i + 1] {
                canvas.fill_rect(r.x + 18, r.bottom() - 1, r.w - 36, 1, pal.sep);
            }
            self.hit(r, Hit::Lang(l));
        }
    }

    fn render_keyboard(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, mx: i32, my: i32) {
        let p = prefs::snapshot();
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "Teclado y hora", "Keyboard & Time", "Teclat i hora"),
            i18n::tr(
                lang,
                "Elige la distribución de tu teclado y cómo quieres ver la hora.",
                "Choose your keyboard layout and how the time is shown.",
                "Tria la distribució del teu teclat i com vols veure l'hora.",
            ),
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(150, 150, 160), Color::rgb(92, 92, 102));
                draw_keyboard_glyph(c, x, y, Color::WHITE);
            },
        );
        let list = Rect::new(col_x, y, col_w, ROW_H * 3);
        fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
        stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);

        // Row 1: keyboard layout segmented control
        let r1 = Rect::new(list.x, list.y, list.w, ROW_H);
        draw_text(canvas, r1.x + 16, r1.y + 13, i18n::tr(lang, "Teclado", "Keyboard", "Teclat"), FontStyle::Ui14, pal.text);
        let n = KeyboardLayout::ALL.len() as i32;
        let seg_w = 48;
        let seg = Rect::new(r1.right() - 12 - seg_w * n, r1.y + 8, seg_w * n, 28);
        fill_rounded_rect(canvas, seg.x, seg.y, seg.w, seg.h, 7, pal.button);
        for (i, &kl) in KeyboardLayout::ALL.iter().enumerate() {
            let sr = Rect::new(seg.x + i as i32 * seg_w, seg.y, seg_w, seg.h);
            let sel = p.kbd_layout == kl;
            if sel {
                fill_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, if pal.dark { Color::rgb(110, 110, 116) } else { Color::WHITE });
            } else if sr.contains(mx, my) {
                fill_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, pal.sep);
            }
            let lbl = if kl == KeyboardLayout::Latam { "LA" } else { kl.label() };
            center_text(canvas, sr.x + sr.w / 2, sr.y + 7, sr.w, lbl, FontStyle::Ui12, pal.text);
            self.hit(sr, Hit::Kbd(kl));
        }
        canvas.fill_rect(list.x + 16, r1.bottom() - 1, list.w - 32, 1, pal.sep);

        // Row 2: 24-hour switch
        let r2 = Rect::new(list.x, list.y + ROW_H, list.w, ROW_H);
        draw_text(canvas, r2.x + 16, r2.y + 13, i18n::tr(lang, "Formato de 24 horas", "24-hour time", "Format de 24 hores"), FontStyle::Ui14, pal.text);
        let sw = Rect::new(r2.right() - 60, r2.y + 11, 44, 24);
        draw_switch(canvas, sw, p.clock_24h, pal);
        self.hit(sw, Hit::Clock24(!p.clock_24h));
        canvas.fill_rect(list.x + 16, r2.bottom() - 1, list.w - 32, 1, pal.sep);

        // Row 3: time zone stepper
        let r3 = Rect::new(list.x, list.y + ROW_H * 2, list.w, ROW_H);
        draw_text(canvas, r3.x + 16, r3.y + 13, i18n::tr(lang, "Zona horaria", "Time zone", "Fus horari"), FontStyle::Ui14, pal.text);
        let tz = if p.tz_offset_hours >= 0 { format!("UTC+{}", p.tz_offset_hours) } else { format!("UTC{}", p.tz_offset_hours) };
        let minus = Rect::new(r3.right() - 76, r3.y + 9, 28, 26);
        let plus = Rect::new(r3.right() - 44, r3.y + 9, 28, 26);
        let tzw = measure_text(&tz, FontStyle::Ui14).0;
        draw_text(canvas, minus.x - 14 - tzw, r3.y + 13, &tz, FontStyle::Ui14, pal.text2);
        for (r, s, h) in [(minus, "-", Hit::TzMinus), (plus, "+", Hit::TzPlus)] {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 6, if r.contains(mx, my) { pal.sep } else { pal.button });
            center_text(canvas, r.x + r.w / 2, r.y + 5, r.w, s, FontStyle::Ui14, pal.text);
            self.hit(r, h);
        }

        let now = i18n::format_clock(orbyt_kernel::rtc::read_datetime(), lang, p.clock_24h, p.tz_offset_hours);
        let note = format!("{}  {}", i18n::tr(lang, "Hora actual:", "Current time:", "Hora actual:"), now);
        center_text(canvas, cx, list.bottom() + 16, col_w, &note, FontStyle::Ui12, pal.text3);
    }

    /// Wi-Fi networks, as many as fit, and the password of the one chosen.
    fn render_wifi(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, y: i32, col_x: i32, col_w: i32, bottom: i32, blink: bool) {
        use orbyt_kernel::net::wifi::mlme::Security;
        const ROW: i32 = 34;
        let st = orbyt_kernel::net::wifi::state();
        let mut names = self.wifi_names.borrow_mut();
        names.clear();
        let head = match (&st.message, &st.connecting) {
            (_, Some(n)) => format!("{} {}…", i18n::tr(lang, "Conectando a", "Connecting to", "Connectant a"), n),
            (Some(m), _) => m.clone(),
            _ if st.networks.is_empty() => String::from(i18n::tr(lang, "Buscando redes Wi-Fi…", "Looking for Wi-Fi networks…", "Cercant xarxes Wi-Fi…")),
            _ => String::from(i18n::tr(lang, "Elige tu red Wi-Fi:", "Choose your Wi-Fi network:", "Tria la teva xarxa Wi-Fi:")),
        };
        draw_text_clipped(canvas, col_x + 4, y, col_w - 8, &head, FontStyle::Ui12, pal.text2);
        let y = y + 20;
        let sel = self.wifi_sel.as_ref();
        let room = ((bottom - y - if sel.is_some() { ROW_H } else { 0 }) / ROW).max(0) as usize;
        let mut nets: Vec<_> = st.networks.iter().filter(|n| matches!(n.security, Security::Open | Security::Wpa2)).collect();
        nets.sort_by_key(|n| (sel != Some(&n.name), st.connected.as_ref() != Some(&n.name)));
        nets.truncate(room);
        if nets.is_empty() {
            return;
        }
        let open = sel.is_some_and(|s| nets[0].name == *s);
        let list = Rect::new(col_x, y, col_w, nets.len() as i32 * ROW + if open { ROW_H } else { 0 });
        fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
        stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
        let mut ry = y;
        for (i, n) in nets.iter().enumerate() {
            let r = Rect::new(list.x, ry, list.w, ROW);
            names.push(n.name.clone());
            for b in 0..4 {
                let bh = 4 + b * 3;
                canvas.fill_rect(r.x + 18 + b * 5, r.y + 24 - bh, 3, bh, if (b as u8) < n.bars { pal.accent } else { pal.sep });
            }
            draw_text_clipped(canvas, r.x + 56, r.y + 9, r.w - 200, &n.name, FontStyle::Ui14, pal.text);
            let right = if st.connected.as_ref() == Some(&n.name) {
                i18n::tr(lang, "Conectado", "Connected", "Connectat")
            } else if n.security == Security::Open {
                i18n::tr(lang, "Abierta", "Open", "Oberta")
            } else {
                ""
            };
            draw_text_clipped(canvas, r.right() - 120, r.y + 10, 104, right, FontStyle::Ui12, pal.text2);
            self.hit(r, Hit::Wifi(i as u8));
            ry += ROW;
            if open && i == 0 {
                let f = Rect::new(list.x, ry, list.w - 96, ROW_H);
                self.field_row(canvas, pal, f, F_WIFI, i18n::tr(lang, "Contraseña", "Password", "Contrasenya"), &self.wifi_pass, "", true, blink);
                let b = Rect::new(list.right() - 92, ry + 8, 80, 28);
                fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 8, pal.accent);
                draw_text(canvas, b.x + 22, b.y + 7, i18n::tr(lang, "Entrar", "Join", "Entra"), FontStyle::Ui12, Color::WHITE);
                self.hit(b, Hit::WifiJoin);
                ry += ROW_H;
            }
            if i + 1 < nets.len() {
                canvas.fill_rect(r.x + 56, ry - 1, r.w - 72, 1, pal.sep);
            }
        }
    }

    fn wifi_join(&mut self) {
        let Some(name) = self.wifi_sel.clone() else { return };
        if self.wifi_pass.len() < 8 {
            self.focus = F_WIFI;
            return;
        }
        prefs::connect_wifi(&name, &self.wifi_pass);
        self.wifi_pass.clear();
        self.wifi_sel = None;
        self.focus = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn render_network(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, blink: bool) {
        let online = nethw::online();
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "Conéctate a Internet", "Connect to the Internet", "Connecta't a Internet"),
            if online {
                i18n::tr(lang, "Este ordenador ya tiene conexión. Esto es lo que OrbytOS ha encontrado.", "This computer is already online. This is what OrbytOS found.", "Aquest ordinador ja té connexió. Això és el que OrbytOS ha trobat.")
            } else {
                i18n::tr(lang, "OrbytOS no ha encontrado ninguna conexión activa. Puedes continuar sin red.", "OrbytOS found no active connection. You can continue offline.", "OrbytOS no ha trobat cap connexió activa. Pots continuar sense xarxa.")
            },
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(80, 200, 255), Color::rgb(20, 130, 230));
                draw_wifi_icon(c, x, y - 2, true, Color::WHITE);
            },
        );

        // Rows: wired adapter, wireless adapter, Bluetooth — all from the real PCI scan.
        let wired = nethw::wired_adapter();
        let wireless = nethw::wireless_adapter();
        let mut rows: Vec<(u8, String, String, Color)> = Vec::new(); // (icon, title, detail, dot)
        let green = Color::rgb(52, 199, 89);
        let gray = pal.text3;
        let orange = Color::rgb(255, 159, 10);
        match &wired {
            Some(a) if a.driver && a.link_up => rows.push((0, String::from("Ethernet"), format!("{} · {} · {}", i18n::tr(lang, "Conectado", "Connected", "Connectat"), nethw::ip_string(), a.name), green)),
            Some(a) if a.driver => rows.push((0, String::from("Ethernet"), format!("{} · {}", i18n::tr(lang, "Cable desconectado", "Cable unplugged", "Cable desconnectat"), a.name), gray)),
            Some(a) => rows.push((0, String::from("Ethernet"), format!("{} · {}", a.name, i18n::tr(lang, "sin driver", "no driver", "sense driver")), orange)),
            None => rows.push((0, String::from("Ethernet"), String::from(i18n::tr(lang, "No hay adaptador de red por cable", "No wired adapter", "No hi ha adaptador per cable")), gray)),
        }
        match &wireless {
            Some(a) if a.link_up => rows.push((1, String::from("Wi-Fi"), format!("{} · {}", i18n::tr(lang, "Conectado", "Connected", "Connectat"), orbyt_kernel::net::wifi::connected().unwrap_or_default()), green)),
            Some(a) if a.driver => rows.push((1, String::from("Wi-Fi"), format!("{} · {}", a.name, i18n::tr(lang, "sin conectar", "not connected", "sense connectar")), gray)),
            Some(a) => rows.push((1, String::from("Wi-Fi"), format!("{} · {}", a.name, i18n::tr(lang, "sin controlador todavía", "no driver yet", "sense controlador encara")), orange)),
            None => rows.push((1, String::from("Wi-Fi"), String::from(i18n::tr(lang, "No se ha encontrado hardware Wi-Fi", "No Wi-Fi hardware found", "No s'ha trobat maquinari Wi-Fi")), gray)),
        }
        let bt = orbyt_kernel::bt::state().present;
        let bt_detail = String::from(if bt {
            i18n::tr(lang, "Teclados y ratones: conéctalos después en Ajustes", "Keyboards and mice: connect them later in Settings", "Teclats i ratolins: connecta'ls després a Configuració")
        } else {
            i18n::tr(lang, "No se ha encontrado ningún controlador", "No controller found", "No s'ha trobat cap controlador")
        });
        rows.push((2, String::from("Bluetooth"), bt_detail, if bt { green } else { gray }));

        let row_h = 52;
        let list = Rect::new(col_x, y, col_w, row_h * rows.len() as i32);
        fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
        stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
        for (i, (icon, title, detail, dot)) in rows.iter().enumerate() {
            let r = Rect::new(list.x, list.y + i as i32 * row_h, list.w, row_h);
            let icx = r.x + 30;
            let icy = r.y + row_h / 2;
            fill_circle_aa(canvas, icx, icy, 15, pal.accent.with_alpha(40));
            match icon {
                0 => draw_ethernet_glyph(canvas, icx, icy, pal.accent),
                1 => draw_wifi_icon(canvas, icx, icy - 2, true, pal.accent),
                _ => draw_bluetooth_icon(canvas, icx, icy, true, pal.accent),
            }
            draw_text(canvas, r.x + 56, r.y + 8, title, FontStyle::Ui14Bold, pal.text);
            draw_text_clipped(canvas, r.x + 56, r.y + 28, r.w - 96, detail, FontStyle::Ui12, pal.text2);
            fill_circle_aa(canvas, r.right() - 22, icy, 5, *dot);
            if i + 1 < rows.len() {
                canvas.fill_rect(r.x + 56, r.bottom() - 1, r.w - 72, 1, pal.sep);
            }
        }
        if orbyt_kernel::net::wifi::present() {
            self.render_wifi(canvas, pal, lang, list.bottom() + 12, col_x, col_w, win.bottom() - 66, blink);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_orbyt(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, mx: i32, my: i32, blink: bool) {
        let signed = account::signed_in();
        let pending = account::pending_2fa();
        let subtitle = if signed {
            i18n::tr(lang, "Este ordenador ya está conectado a tu cuenta.", "This computer is connected to your account.", "Aquest ordinador ja està connectat al teu compte.")
        } else if pending.is_some() {
            i18n::tr(lang, "Tu cuenta tiene verificación en dos pasos. Confirma que eres tú.", "Your account uses two-step verification. Confirm it's you.", "El teu compte té verificació en dos passos. Confirma que ets tu.")
        } else if self.acc_mode == AccMode::Create {
            i18n::tr(
                lang,
                "Créala en un minuto desde el móvil y vuelve aquí para entrar.",
                "Create it in a minute on your phone, then come back here to sign in.",
                "Crea-la en un minut des del mòbil i torna aquí per entrar.",
            )
        } else if self.acc_mode == AccMode::Qr {
            i18n::tr(
                lang,
                "Sin escribir contraseñas: confirma desde el móvil donde ya tienes la sesión iniciada.",
                "No passwords to type: confirm on the phone where you're already signed in.",
                "Sense escriure contrasenyes: confirma des del mòbil on ja tens la sessió iniciada.",
            )
        } else {
            i18n::tr(
                lang,
                "Usa tu cuenta en todo el sistema y entra en las apps con AccountKit, sin crear otra cuenta.",
                "Use your account across the system and sign in to apps with AccountKit, no new account needed.",
                "Fes servir el teu compte a tot el sistema i entra a les apps amb AccountKit, sense crear-ne cap altre.",
            )
        };
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            if self.acc_mode == AccMode::Create && !signed && pending.is_none() {
                i18n::tr(lang, "Crea tu OrbytAccount", "Create Your OrbytAccount", "Crea el teu OrbytAccount")
            } else {
                i18n::tr(lang, "Inicia sesión con OrbytAccount", "Sign In with OrbytAccount", "Inicia sessió amb OrbytAccount")
            },
            subtitle,
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(90, 170, 255), Color::rgb(0, 102, 220));
                draw_person(c, x, y + 2, Color::WHITE);
            },
        );

        if signed {
            let p = account::profile().unwrap_or_default();
            let box_r = Rect::new(col_x, y, col_w, 120);
            fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, pal.list);
            stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, pal.list_border);
            if !account::draw_photo(canvas, cx, box_r.y + 40, 24) {
                fill_circle_aa(canvas, cx, box_r.y + 40, 24, pal.accent);
                let mut b = [0u8; 4];
                center_text(canvas, cx, box_r.y + 30, 40, p.initial().encode_utf8(&mut b), FontStyle::Ui14Bold, Color::WHITE);
            }
            fill_circle_aa(canvas, cx + 18, box_r.y + 58, 9, Color::rgb(52, 199, 89));
            draw_check(canvas, cx + 18, box_r.y + 58, Color::WHITE);
            center_text(canvas, cx, box_r.y + 74, col_w, &p.name, FontStyle::Ui14Bold, pal.text);
            center_text(canvas, cx, box_r.y + 94, col_w, &p.email, FontStyle::Ui12, pal.text2);
            return;
        }

        let mut yy = y;
        if let Some(p2) = &pending {
            if p2.methods.len() > 1 {
                let n = p2.methods.len() as i32;
                let seg = Rect::new(col_x, yy, col_w, 30);
                fill_rounded_rect(canvas, seg.x, seg.y, seg.w, seg.h, 8, pal.button);
                let sw = seg.w / n;
                for (i, m) in p2.methods.iter().enumerate() {
                    let sr = Rect::new(seg.x + i as i32 * sw, seg.y, sw, seg.h);
                    if i == self.acc_method {
                        fill_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, if pal.dark { Color::rgb(110, 110, 116) } else { Color::WHITE });
                    } else if sr.contains(mx, my) {
                        fill_rounded_rect(canvas, sr.x + 2, sr.y + 2, sr.w - 4, sr.h - 4, 6, pal.sep);
                    }
                    center_text(canvas, sr.x + sr.w / 2, sr.y + 8, sr.w, account::method_label(m), FontStyle::Ui12, pal.text);
                    self.hit(sr, Hit::AccMethod(i));
                }
                yy += 42;
            }
            let method = p2.methods.get(self.acc_method).cloned().unwrap_or_default();
            let email_m = method == "email2fa";
            let rows = if email_m { 2 } else { 1 };
            let list = Rect::new(col_x, yy, col_w, ROW_H * rows);
            fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
            stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
            let mut ry = list.y;
            if email_m {
                draw_text_clipped(canvas, list.x + 16, ry + 14, list.w - 180, &p2.email, FontStyle::Ui14, pal.text);
                let lbl = if p2.email_sent { "Reenviar código" } else { "Enviar código" };
                let bw = measure_text(lbl, FontStyle::Ui14).0 + 28;
                let br = Rect::new(list.right() - 12 - bw, ry + 8, bw, 28);
                fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 7, if br.contains(mx, my) { pal.sep } else { pal.button });
                center_text(canvas, br.x + br.w / 2, br.y + 6, br.w, lbl, FontStyle::Ui14, pal.text);
                self.hit(br, Hit::AccSendCode);
                canvas.fill_rect(list.x + 16, ry + ROW_H - 1, list.w - 32, 1, pal.sep);
                ry += ROW_H;
            }
            let r = Rect::new(list.x, ry, list.w, ROW_H);
            self.field_row(canvas, pal, r, F_ACC_CODE, account::method_label(&method), &self.acc_code, "123456", false, blink);
            yy = list.bottom() + 14;
            let cancel = i18n::tr(lang, "Usar otra cuenta", "Use another account", "Fes servir un altre compte");
            let cw = measure_text(cancel, FontStyle::Ui12).0;
            let cr = Rect::new(cx - cw / 2, yy, cw, 18);
            draw_text(canvas, cr.x, cr.y, cancel, FontStyle::Ui12, if cr.contains(mx, my) { pal.accent.lerp(Color::WHITE, 30) } else { pal.accent });
            self.hit(cr, Hit::AccCancel2fa);
            yy += 26;
        } else if self.acc_mode == AccMode::Password {
            let list = Rect::new(col_x, yy, col_w, ROW_H * 2);
            fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
            stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
            let r1 = Rect::new(list.x, list.y, list.w, ROW_H);
            self.field_row(canvas, pal, r1, F_ACC_EMAIL, i18n::tr(lang, "Correo", "Email", "Correu"), &self.acc_email, "nombre@ejemplo.com", false, blink);
            canvas.fill_rect(list.x + 16, r1.bottom() - 1, list.w - 32, 1, pal.sep);
            let r2 = Rect::new(list.x, list.y + ROW_H, list.w, ROW_H);
            self.field_row(canvas, pal, r2, F_ACC_PASS, i18n::tr(lang, "Contraseña", "Password", "Contrasenya"), &self.acc_pass, "", true, blink);
            yy = list.bottom() + 16;
            yy = self.render_mode_links(
                canvas,
                pal,
                lang,
                cx,
                yy,
                mx,
                my,
                [
                    (AccMode::Qr, i18n::tr(lang, "Iniciar sesión con el móvil", "Sign in with your phone", "Inicia sessió amb el mòbil")),
                    (AccMode::Create, i18n::tr(lang, "Crear una cuenta", "Create an account", "Crea un compte")),
                ],
            );
        } else {
            yy = self.render_qr_panel(canvas, pal, lang, col_x, col_w, yy, mx, my);
            let links = if self.acc_mode == AccMode::Create {
                [
                    (AccMode::Qr, i18n::tr(lang, "Ya tengo cuenta: entrar con el móvil", "I have an account: use my phone", "Ja en tinc: entra amb el mòbil")),
                    (AccMode::Password, i18n::tr(lang, "Usar correo y contraseña", "Use email and password", "Fes servir correu i contrasenya")),
                ]
            } else {
                [
                    (AccMode::Password, i18n::tr(lang, "Usar correo y contraseña", "Use email and password", "Fes servir correu i contrasenya")),
                    (AccMode::Create, i18n::tr(lang, "Crear una cuenta", "Create an account", "Crea un compte")),
                ]
            };
            yy = self.render_mode_links(canvas, pal, lang, cx, yy, mx, my, links);
        }

        if self.acc_busy.is_some() {
            draw_spinner(canvas, cx - 110, yy + 8, 9, pal.text2);
            draw_text(canvas, cx - 94, yy, i18n::tr(lang, "Conectando con OrbytAccount...", "Connecting to OrbytAccount...", "Connectant amb OrbytAccount..."), FontStyle::Ui12, pal.text2);
        } else if let Some((msg, ok)) = &self.acc_msg {
            let col = if *ok { Color::rgb(52, 199, 89) } else { Color::rgb(255, 69, 58) };
            let mut ly = yy;
            for line in wrap(msg, col_w, FontStyle::Ui12).into_iter().take(2) {
                center_text(canvas, cx, ly, col_w, &line, FontStyle::Ui12, col);
                ly += 16;
            }
        }

        let skip = i18n::tr(lang, "Configurar más tarde en Ajustes", "Set up later in Settings", "Configura-ho més tard a Configuració");
        let sw = measure_text(skip, FontStyle::Ui12).0;
        let sr = Rect::new(win.x + 28, win.bottom() - 45, sw, 18);
        draw_text(canvas, sr.x, sr.y, skip, FontStyle::Ui12, if sr.contains(mx, my) { pal.accent } else { pal.text2 });
        self.hit(sr, Hit::Skip);
    }

    /// "Link · Link" row that switches between sign-in modes.
    #[allow(clippy::too_many_arguments)]
    fn render_mode_links(&self, canvas: &mut Canvas, pal: &Pal, _lang: Language, cx: i32, y: i32, mx: i32, my: i32, links: [(AccMode, &str); 2]) -> i32 {
        let w0 = measure_text(links[0].1, FontStyle::Ui12).0;
        let w1 = measure_text(links[1].1, FontStyle::Ui12).0;
        let mut x = cx - (w0 + w1 + 28) / 2;
        for (i, (mode, label)) in links.iter().enumerate() {
            let w = if i == 0 { w0 } else { w1 };
            let r = Rect::new(x - 4, y - 3, w + 8, 20);
            let c = if r.contains(mx, my) { pal.accent.lerp(Color::WHITE, 35) } else { pal.accent };
            draw_text(canvas, x, y, label, FontStyle::Ui12, c);
            self.hit(r, Hit::AccMode(*mode));
            x += w;
            if i == 0 {
                draw_text(canvas, x + 10, y, "·", FontStyle::Ui12, pal.text3);
                x += 28;
            }
        }
        y + 26
    }

    /// QR on the left, numbered steps on the right (create-account and phone sign-in modes).
    #[allow(clippy::too_many_arguments)]
    fn render_qr_panel(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, col_x: i32, col_w: i32, y: i32, mx: i32, my: i32) -> i32 {
        let box_sz = 176;
        let panel = Rect::new(col_x, y, col_w, box_sz + 20);
        fill_rounded_rect(canvas, panel.x, panel.y, panel.w, panel.h, 12, pal.list);
        stroke_rounded_rect(canvas, panel.x, panel.y, panel.w, panel.h, 12, pal.list_border);
        let qx = panel.x + 10;
        let qy = panel.y + 10;
        let creating = self.acc_mode == AccMode::Create;

        // QR (or its placeholder / expired state)
        let qr = if creating { self.register_qr.as_ref() } else { self.acc_qr.as_ref().map(|(_, c)| c) };
        if let (Some(qr), false) = (qr, !creating && self.acc_qr_expired) {
            let quiet = 2usize;
            let total = qr.size + quiet * 2;
            let cell = ((box_sz - 8) / total as i32).max(2);
            let draw = cell * total as i32;
            let fx = qx + (box_sz - draw) / 2;
            let fy = qy + (box_sz - draw) / 2;
            fill_rounded_rect(canvas, qx, qy, box_sz, box_sz, 10, Color::WHITE);
            let ox = fx + quiet as i32 * cell;
            let oy = fy + quiet as i32 * cell;
            for my_ in 0..qr.size {
                for mx_ in 0..qr.size {
                    if qr.get(mx_, my_) {
                        canvas.fill_rect(ox + mx_ as i32 * cell, oy + my_ as i32 * cell, cell, cell, Color::rgb(14, 16, 22));
                    }
                }
            }
        } else {
            fill_rounded_rect(canvas, qx, qy, box_sz, box_sz, 10, pal.button);
            let ccx = qx + box_sz / 2;
            if self.acc_qr_expired && !creating {
                center_text(canvas, ccx, qy + 58, box_sz - 16, i18n::tr(lang, "El código ha caducado", "The code expired", "El codi ha caducat"), FontStyle::Ui12, pal.text2);
                let lbl = i18n::tr(lang, "Generar otro", "New Code", "Genera'n un altre");
                let bw = measure_text(lbl, FontStyle::Ui12).0 + 24;
                let br = Rect::new(ccx - bw / 2, qy + 86, bw, 28);
                fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 7, if br.contains(mx, my) { pal.accent.lerp(Color::WHITE, 25) } else { pal.accent });
                center_text(canvas, ccx, br.y + 7, bw, lbl, FontStyle::Ui12, Color::WHITE);
                self.hit(br, Hit::AccQrRetry);
            } else {
                draw_spinner(canvas, ccx, qy + box_sz / 2 - 10, 9, pal.text2);
                center_text(canvas, ccx, qy + box_sz / 2 + 12, box_sz - 16, i18n::tr(lang, "Generando código…", "Generating code…", "Generant codi…"), FontStyle::Ui12, pal.text2);
            }
        }

        // Steps
        let tx = qx + box_sz + 22;
        let tw = panel.right() - tx - 16;
        let mut ty = panel.y + 18;
        let title = if creating {
            i18n::tr(lang, "Crea la cuenta con el móvil", "Create it on your phone", "Crea el compte amb el mòbil")
        } else {
            i18n::tr(lang, "Escanea con tu móvil", "Scan with your phone", "Escaneja amb el mòbil")
        };
        draw_text_clipped(canvas, tx, ty, tw, title, FontStyle::Ui14Bold, pal.text);
        ty += 28;
        let steps: [&str; 3] = if creating {
            [
                i18n::tr(lang, "Escanea el código con la cámara.", "Scan the code with the camera.", "Escaneja el codi amb la càmera."),
                i18n::tr(lang, "Toca «Crear cuenta» y sigue los pasos.", "Tap “Create account” and follow the steps.", "Toca «Crear compte» i segueix els passos."),
                i18n::tr(lang, "Vuelve y pulsa «Ya la he creado».", "Come back and press “I've Created It”.", "Torna i prem «Ja l'he creat»."),
            ]
        } else {
            [
                i18n::tr(lang, "Escanea el código con la cámara.", "Scan the code with the camera.", "Escaneja el codi amb la càmera."),
                i18n::tr(lang, "Inicia sesión en el móvil si lo pide.", "Sign in on the phone if asked.", "Inicia sessió al mòbil si t'ho demana."),
                i18n::tr(lang, "Toca «Confirmar»: aquí entrarás solo.", "Tap “Confirm”: this computer signs in.", "Toca «Confirmar»: aquí entraràs sol."),
            ]
        };
        for (i, s) in steps.iter().enumerate() {
            fill_circle_aa(canvas, tx + 9, ty + 8, 9, pal.accent);
            let mut b = [0u8; 4];
            let n = char::from(b'1' + i as u8).encode_utf8(&mut b);
            center_text(canvas, tx + 9, ty + 1, 18, n, FontStyle::Ui12, Color::WHITE);
            let mut ly = ty;
            for line in wrap(s, tw - 28, FontStyle::Ui12).into_iter().take(2) {
                draw_text(canvas, tx + 28, ly + 1, &line, FontStyle::Ui12, pal.text2);
                ly += 16;
            }
            ty = ly.max(ty + 20) + 8;
        }

        // Footer of the steps: website (create) or code + waiting state (sign in).
        let fy = panel.bottom() - 30;
        if creating {
            draw_text_clipped(canvas, tx, fy, tw, "account.erikhub.com", FontStyle::Ui12, pal.text3);
        } else if let Some((q, _)) = &self.acc_qr {
            if !self.acc_qr_expired {
                let code = if q.code.len() == 6 { format!("{} {}", &q.code[..3], &q.code[3..]) } else { q.code.clone() };
                draw_spinner(canvas, tx + 8, fy + 7, 7, pal.text2);
                let msg = format!("{} · {}", i18n::tr(lang, "Esperando confirmación", "Waiting for confirmation", "Esperant confirmació"), code);
                draw_text_clipped(canvas, tx + 22, fy, tw - 22, &msg, FontStyle::Ui12, pal.text2);
            }
        }
        panel.bottom() + 16
    }

    /// One "label ........ value" input row of an inset list.
    #[allow(clippy::too_many_arguments)]
    fn field_row(&self, canvas: &mut Canvas, pal: &Pal, r: Rect, id: u8, label: &str, value: &str, placeholder: &str, masked: bool, blink: bool) {
        let focused = self.focus == id;
        if focused {
            stroke_rounded_rect(canvas, r.x + 3, r.y + 3, r.w - 6, r.h - 6, 7, pal.accent);
        }
        draw_text(canvas, r.x + 16, r.y + 13, label, FontStyle::Ui14, pal.text);
        let label_w = 170;
        let vx = r.x + label_w;
        let shown = if masked { "•".repeat(value.chars().count()) } else { String::from(value) };
        if shown.is_empty() && !focused {
            draw_text(canvas, vx, r.y + 13, placeholder, FontStyle::Ui14, pal.text3);
        } else {
            draw_text_clipped(canvas, vx, r.y + 13, r.w - label_w - 20, &shown, FontStyle::Ui14, pal.text);
        }
        if focused && blink {
            let tw = measure_text(&shown, FontStyle::Ui14).0.min(r.w - label_w - 24);
            canvas.fill_rect(vx + tw + 1, r.y + 12, 2, 20, pal.accent);
        }
        self.hit(r, Hit::Field(id));
    }

    /// Network work for the OrbytAccount step. Runs after a frame is presented because it blocks.
    fn pump_account(&mut self) -> bool {
        let Some(op) = self.acc_busy.take() else { return self.poll_qr() };
        match op {
            AccOp::QrStart => match account::qr_start() {
                Ok(q) => {
                    let code = crate::qr::encode(q.url.as_bytes());
                    match code {
                        Some(c) => {
                            self.acc_qr = Some((q, c));
                            self.acc_qr_expired = false;
                            self.acc_last_poll = timer::uptime_ms();
                        }
                        None => self.acc_msg = Some((String::from("No se pudo generar el código QR."), false)),
                    }
                }
                Err(e) => {
                    self.acc_qr_expired = true;
                    self.acc_msg = Some((e, false));
                }
            },
            AccOp::Login => {
                let (email, pass) = (self.acc_email.clone(), self.acc_pass.clone());
                self.acc_pass.clear();
                match account::login(&email, &pass) {
                    Ok(account::LoginOutcome::SignedIn(p)) => {
                        self.acc_msg = None;
                        self.focus = 0;
                        self.cv_acc_pass_cache = pass;
                        self.adopt_account_name();
                        serial_println!("[SETUP] OrbytAccount: signed in as {}", p.id);
                    }
                    Ok(account::LoginOutcome::Needs2fa(_)) => {
                        self.acc_msg = None;
                        self.acc_method = 0;
                        self.acc_code.clear();
                        self.cv_acc_pass_cache = pass;
                        self.focus = F_ACC_CODE;
                    }
                    Err(e) => {
                        self.acc_msg = Some((e, false));
                        self.focus = F_ACC_PASS;
                    }
                }
            }
            AccOp::SendCode => {
                self.acc_msg = Some(match account::send_email_code() {
                    Ok(()) => (String::from("Código enviado. Revisa tu correo."), true),
                    Err(e) => (e, false),
                });
                self.focus = F_ACC_CODE;
            }
            AccOp::Verify => {
                let method = account::pending_2fa().and_then(|p| p.methods.get(self.acc_method).cloned()).unwrap_or_default();
                let code = core::mem::take(&mut self.acc_code);
                match account::verify_2fa(&method, &code) {
                    Ok(_) => {
                        self.acc_msg = None;
                        self.focus = 0;
                        self.adopt_account_name();
                    }
                    Err(e) => self.acc_msg = Some((e, false)),
                }
            }
            AccOp::BackupCoreVault => {
                let pass = core::mem::take(&mut self.cv_acc_pass_cache);
                let key = self.cv_recovery_key.clone();
                if !key.is_empty() && !pass.is_empty() {
                    self.cv_backup_msg = Some(match account::backup_corevault_key(&key, &pass) {
                        Ok(fp) => (format!("Clave guardada en OrbytAccount ({})", fp), true),
                        Err(e) => (e, false),
                    });
                }
            }
        }
        true
    }

    fn render_rion(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, mx: i32, my: i32) {
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "Inicia sesión con RionAI", "Sign In with RionAI", "Inicia sessió amb RionAI"),
            i18n::tr(
                lang,
                "Vincula este ordenador a tu cuenta de RionAI para usar el asistente desde la barra de menús.",
                "Link this computer to your RionAI account to use the assistant from the menu bar.",
                "Vincula aquest ordinador al teu compte de RionAI per fer servir l'assistent des de la barra de menús.",
            ),
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(160, 110, 255), Color::rgb(80, 60, 220));
                draw_spark(c, x, y, Color::WHITE);
            },
        );
        let box_r = Rect::new(col_x, y, col_w, 176);
        fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, pal.list);
        stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 12, pal.list_border);

        match &self.link {
            LinkUi::Idle => {
                draw_spinner(canvas, cx, box_r.y + 70, 16, pal.text2);
                center_text(canvas, cx, box_r.y + 104, col_w, i18n::tr(lang, "Pidiendo un código a rionai.xyz...", "Requesting a code from rionai.xyz...", "Demanant un codi a rionai.xyz..."), FontStyle::Ui14, pal.text2);
            }
            LinkUi::Waiting(req) => {
                let s1 = i18n::tr(lang, "En tu móvil u ordenador, abre", "On your phone or computer, open", "Al teu mòbil o ordinador, obre");
                center_text(canvas, cx, box_r.y + 16, col_w, s1, FontStyle::Ui14, pal.text2);
                center_text(canvas, cx, box_r.y + 38, col_w, &req.url, FontStyle::Ui14Bold, pal.accent);
                center_text(canvas, cx, box_r.y + 60, col_w, i18n::tr(lang, "e introduce este código:", "and enter this code:", "i introdueix aquest codi:"), FontStyle::Ui14, pal.text2);

                // Code in big letter boxes: ABCD-2345
                let chars: Vec<char> = req.code.chars().collect();
                let cell = 34;
                let gap = 6;
                let dash = 18;
                let total = chars.iter().map(|&c| if c == '-' { dash + gap } else { cell + gap }).sum::<i32>() - gap;
                let mut x = cx - total / 2;
                let cy = box_r.y + 88;
                for &c in &chars {
                    if c == '-' {
                        canvas.fill_rect(x + 4, cy + 22, dash - 8, 3, pal.text3);
                        x += dash + gap;
                        continue;
                    }
                    fill_rounded_rect(canvas, x, cy, cell, 46, 8, pal.button);
                    let s = format!("{}", c);
                    center_text(canvas, x + cell / 2, cy + 7, cell, &s, FontStyle::Display32, pal.text);
                    x += cell + gap;
                }
                draw_spinner(canvas, box_r.x + 26, box_r.bottom() - 20, 9, pal.text3);
                let wait = i18n::tr(lang, "Esperando a que aceptes en el navegador...", "Waiting for you to accept in the browser...", "Esperant que acceptis al navegador...");
                draw_text(canvas, box_r.x + 42, box_r.bottom() - 28, wait, FontStyle::Ui12, pal.text3);
            }
            LinkUi::Linked => {
                fill_circle_aa(canvas, cx, box_r.y + 62, 26, Color::rgb(52, 199, 89));
                draw_check(canvas, cx + 1, box_r.y + 63, Color::WHITE);
                center_text(canvas, cx, box_r.y + 102, col_w, i18n::tr(lang, "Este ordenador está vinculado a RionAI", "This computer is linked to RionAI", "Aquest ordinador està vinculat a RionAI"), FontStyle::Ui14Bold, pal.text);
                center_text(canvas, cx, box_r.y + 124, col_w, i18n::tr(lang, "Pulsa el icono de chat arriba a la izquierda para hablar con RionAI.", "Click the chat icon in the top-left corner to talk to RionAI.", "Prem la icona de xat a dalt a l'esquerra per parlar amb RionAI."), FontStyle::Ui12, pal.text2);
            }
            LinkUi::Failed(msg) => {
                fill_circle_aa(canvas, cx, box_r.y + 46, 20, Color::rgb(255, 159, 10));
                canvas.fill_rect(cx - 1, box_r.y + 34, 3, 15, Color::WHITE);
                canvas.fill_rect(cx - 1, box_r.y + 53, 3, 3, Color::WHITE);
                center_text(canvas, cx, box_r.y + 78, col_w, i18n::tr(lang, "No se ha podido vincular", "Couldn't link this computer", "No s'ha pogut vincular"), FontStyle::Ui14Bold, pal.text);
                let mut yy = box_r.y + 100;
                for line in wrap(msg, col_w - 40, FontStyle::Ui12).into_iter().take(2) {
                    center_text(canvas, cx, yy, col_w - 40, &line, FontStyle::Ui12, pal.text2);
                    yy += 16;
                }
                let lbl = i18n::tr(lang, "Reintentar", "Try Again", "Torna-ho a provar");
                let bw = measure_text(lbl, FontStyle::Ui14).0 + 36;
                let br = Rect::new(cx - bw / 2, box_r.bottom() - 42, bw, 28);
                fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, if br.contains(mx, my) { pal.sep } else { pal.button });
                center_text(canvas, cx, br.y + 6, br.w, lbl, FontStyle::Ui14, pal.text);
                self.hit(br, Hit::LinkRetry);
            }
        }

        if !matches!(self.link, LinkUi::Linked) {
            let skip = i18n::tr(lang, "Configurar más tarde (Terminal: rion link)", "Set up later (Terminal: rion link)", "Configura-ho més tard (Terminal: rion link)");
            let sw = measure_text(skip, FontStyle::Ui12).0;
            let sr = Rect::new(win.x + 28, win.bottom() - 45, sw, 18);
            draw_text(canvas, sr.x, sr.y, skip, FontStyle::Ui12, if sr.contains(mx, my) { pal.accent } else { pal.text2 });
            self.hit(sr, Hit::Skip);
        }
    }

    /// The local AI: what it is and, if wanted, its download (it goes on in the background).
    fn render_ai(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, mx: i32, my: i32) {
        use crate::aero::{self, Stage};
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "IA en este equipo", "AI on This Computer", "IA en aquest equip"),
            i18n::tr(
                lang,
                "RionSilicon Aero contesta tus preguntas sin Internet y sin que salgan de aquí. Es opcional: también puedes activarla luego en Ajustes.",
                "RionSilicon Aero answers your questions offline, and they never leave this computer. It is optional: you can also turn it on later in Settings.",
                "RionSilicon Aero contesta les teves preguntes sense Internet i sense que surtin d'aquí. És opcional: també la pots activar després a Ajustos.",
            ),
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(139, 92, 246), Color::rgb(79, 70, 229));
                draw_spark(c, x, y, Color::WHITE);
            },
        );
        let b = Rect::new(col_x, y, col_w, 176);
        fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 12, pal.list);
        stroke_rounded_rect(canvas, b.x, b.y, b.w, b.h, 12, pal.list_border);
        let st = aero::status();
        let gb = |n: u64| format!("{},{:02} GB", (n + 5_000_000) / 1_000_000_000, (n + 5_000_000) % 1_000_000_000 / 10_000_000);
        let button = |canvas: &mut Canvas, label: &str, main: bool, hit: Hit| {
            let bw = measure_text(label, FontStyle::Ui14).0 + 44;
            let r = Rect::new(cx - bw / 2, b.bottom() - 52, bw, 32);
            let hover = r.contains(mx, my);
            let bg = match (main, hover) {
                (true, true) => pal.accent.lerp(Color::WHITE, 30),
                (true, false) => pal.accent,
                (false, true) => pal.sep,
                (false, false) => pal.button,
            };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
            center_text(canvas, cx, r.y + 8, r.w, label, FontStyle::Ui14, if main { Color::WHITE } else { pal.text });
            self.hit(r, hit);
        };
        let bar = |canvas: &mut Canvas, done: u64| {
            let r = Rect::new(b.x + 40, b.y + 78, b.w - 80, 8);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 4, pal.sep);
            let w = (r.w as u64 * done.min(aero::SIZE) / aero::SIZE) as i32;
            if w > 0 {
                fill_rounded_rect(canvas, r.x, r.y, w.max(8), r.h, 4, pal.accent);
            }
        };
        if let Some(why) = aero::unsupported() {
            center_text(canvas, cx, b.y + 56, col_w, i18n::tr(lang, "No disponible en este equipo", "Not available on this computer", "No disponible en aquest equip"), FontStyle::Ui14Bold, pal.text);
            center_text(canvas, cx, b.y + 82, col_w - 30, why, FontStyle::Ui12, pal.text2);
            return;
        }
        match st.stage {
            Stage::Unknown | Stage::Absent => {
                center_text(canvas, cx, b.y + 26, col_w, aero::NAME, FontStyle::Ui14Bold, pal.text);
                let detail = if !st.error.is_empty() {
                    st.error.clone()
                } else if st.done > 0 {
                    format!("{} {} / {}", i18n::tr(lang, "Descargados", "Downloaded", "Baixats"), gb(st.done), gb(aero::SIZE))
                } else {
                    format!("{} {} · {}", i18n::tr(lang, "Descarga de", "Download of", "Baixada de"), gb(aero::SIZE), aero::PAGE)
                };
                center_text(canvas, cx, b.y + 50, col_w - 30, &detail, FontStyle::Ui12, if st.error.is_empty() { pal.text2 } else { Color::rgb(248, 113, 113) });
                if st.done > 0 {
                    bar(canvas, st.done);
                }
                let label = if st.done > 0 {
                    i18n::tr(lang, "Continuar la descarga", "Resume Download", "Continua la baixada")
                } else {
                    i18n::tr(lang, "Activar y descargar", "Turn On and Download", "Activa i baixa")
                };
                button(canvas, label, true, Hit::AiGet);
            }
            Stage::Downloading => {
                center_text(canvas, cx, b.y + 22, col_w, i18n::tr(lang, "Descargando RionSilicon Aero…", "Downloading RionSilicon Aero…", "Baixant RionSilicon Aero…"), FontStyle::Ui14Bold, pal.text);
                let mut d = format!("{} / {}", gb(st.done), gb(aero::SIZE));
                if st.speed > 0 {
                    d.push_str(&format!(" · {},{} MB/s", st.speed / 1_000_000, st.speed % 1_000_000 / 100_000));
                }
                center_text(canvas, cx, b.y + 48, col_w, &d, FontStyle::Ui12, pal.text2);
                bar(canvas, st.done);
                center_text(canvas, cx, b.y + 96, col_w, i18n::tr(lang, "Puedes continuar: seguirá descargándose mientras usas el equipo.", "You can go on: it keeps downloading while you use the computer.", "Pots continuar: es seguirà baixant mentre fas servir l'equip."), FontStyle::Ui12, pal.text3);
                button(canvas, i18n::tr(lang, "Pausar", "Pause", "Pausa"), false, Hit::AiPause);
            }
            Stage::Checking => {
                center_text(canvas, cx, b.y + 36, col_w, i18n::tr(lang, "Comprobando que ha llegado bien…", "Checking the download…", "Comprovant que ha arribat bé…"), FontStyle::Ui14Bold, pal.text);
                bar(canvas, st.done);
            }
            Stage::Ready => {
                fill_circle_aa(canvas, cx, b.y + 54, 24, Color::rgb(52, 199, 89));
                draw_check(canvas, cx + 1, b.y + 55, Color::WHITE);
                center_text(canvas, cx, b.y + 94, col_w, i18n::tr(lang, "El modelo está en este equipo", "The model is on this computer", "El model és en aquest equip"), FontStyle::Ui14Bold, pal.text);
                if !aero::enabled() {
                    button(canvas, i18n::tr(lang, "Activar", "Turn On", "Activa"), true, Hit::AiGet);
                }
            }
        }
    }

    fn render_account(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_x: i32, col_w: i32, win: Rect, blink: bool) {
        let initial = self.user_name.trim().chars().next().map(|c| c.to_ascii_uppercase());
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            col_w,
            i18n::tr(lang, "Crea una cuenta de ordenador", "Create a Computer Account", "Crea un compte d'ordinador"),
            i18n::tr(
                lang,
                "La contraseña es opcional: si la pones, la pedirá la pantalla de bloqueo.",
                "The password is optional: if you set one, the lock screen will ask for it.",
                "La contrasenya és opcional: si en poses una, la demanarà la pantalla de bloqueig.",
            ),
            |c, x, y| {
                fill_circle_aa(c, x, y, 32, pal.accent);
                match initial {
                    Some(ch) => {
                        let s = format!("{}", ch);
                        center_text(c, x, y - 19, 60, &s, FontStyle::Display32, Color::WHITE);
                    }
                    None => draw_person(c, x, y, Color::WHITE),
                }
            },
        );

        let fields: [(u8, &str, &str, bool); 4] = [
            (1, i18n::tr(lang, "Nombre completo", "Full name", "Nom complet"), self.user_name.as_str(), false),
            (2, i18n::tr(lang, "Nombre del ordenador", "Computer name", "Nom de l'ordinador"), self.computer_name.as_str(), false),
            (3, i18n::tr(lang, "Contraseña", "Password", "Contrasenya"), self.password.as_str(), true),
            (4, i18n::tr(lang, "Verificar", "Verify", "Verifica"), self.password2.as_str(), true),
        ];
        let list = Rect::new(col_x, y, col_w, ROW_H * 4);
        fill_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list);
        stroke_rounded_rect(canvas, list.x, list.y, list.w, list.h, 10, pal.list_border);
        let label_w = 170;
        for (i, &(id, label, value, masked)) in fields.iter().enumerate() {
            let r = Rect::new(list.x, list.y + i as i32 * ROW_H, list.w, ROW_H);
            let focused = self.focus == id;
            if focused {
                stroke_rounded_rect(canvas, r.x + 3, r.y + 3, r.w - 6, r.h - 6, 7, pal.accent);
            }
            draw_text(canvas, r.x + 16, r.y + 13, label, FontStyle::Ui14, pal.text);
            let vx = r.x + label_w;
            let shown = if masked { "•".repeat(value.chars().count()) } else { String::from(value) };
            if shown.is_empty() && !focused {
                let ph = match id {
                    1 => i18n::tr(lang, "Obligatorio", "Required", "Obligatori"),
                    2 => "OrbytOS",
                    3 => i18n::tr(lang, "Opcional", "Optional", "Opcional"),
                    _ => "",
                };
                draw_text(canvas, vx, r.y + 13, ph, FontStyle::Ui14, pal.text3);
            } else {
                draw_text_clipped(canvas, vx, r.y + 13, r.w - label_w - 20, &shown, FontStyle::Ui14, pal.text);
            }
            if focused && blink {
                let tw = measure_text(&shown, FontStyle::Ui14).0.min(r.w - label_w - 24);
                canvas.fill_rect(vx + tw + 1, r.y + 12, 2, 20, pal.accent);
            }
            if i < 3 {
                canvas.fill_rect(r.x + 16, r.bottom() - 1, r.w - 32, 1, pal.sep);
            }
            self.hit(r, Hit::Field(id));
        }

        let toggle_y = list.bottom() + 12;
        let toggle_r = Rect::new(col_x, toggle_y, col_w, 38);
        fill_rounded_rect(canvas, toggle_r.x, toggle_r.y, toggle_r.w, toggle_r.h, 10, pal.list);
        stroke_rounded_rect(canvas, toggle_r.x, toggle_r.y, toggle_r.w, toggle_r.h, 10, pal.list_border);
        let active = !self.password.is_empty() && self.cv_enabled;
        let chk = Rect::new(toggle_r.x + 14, toggle_r.y + 10, 18, 18);
        if active {
            fill_rounded_rect(canvas, chk.x, chk.y, chk.w, chk.h, 5, pal.accent);
            draw_line_aa(canvas, chk.x + 4, chk.y + 9, chk.x + 8, chk.y + 13, 18, Color::WHITE);
            draw_line_aa(canvas, chk.x + 8, chk.y + 13, chk.x + 14, chk.y + 5, 18, Color::WHITE);
        } else {
            stroke_rounded_rect(canvas, chk.x, chk.y, chk.w, chk.h, 5, pal.list_border);
        }
        let cv_lbl = if self.password.is_empty() {
            i18n::tr(lang, "Activar CoreVault (requiere contraseña)", "Enable CoreVault (requires password)", "Activa CoreVault (requereix contrasenya)")
        } else {
            i18n::tr(lang, "Activar CoreVault (cifrado de disco AES-256-GCM)", "Enable CoreVault (AES-256-GCM disk encryption)", "Activa CoreVault (xifrat de disc AES-256-GCM)")
        };
        draw_text_clipped(
            canvas,
            chk.right() + 10,
            toggle_r.y + 11,
            toggle_r.w - 50,
            cv_lbl,
            FontStyle::Ui12,
            if self.password.is_empty() { pal.text3 } else { pal.text },
        );
        self.hit(toggle_r, Hit::ToggleCoreVault);

        if let Some(err) = self.account_error {
            let msg = match err {
                "name" => i18n::tr(lang, "Escribe tu nombre para continuar.", "Enter your name to continue.", "Escriu el teu nom per continuar."),
                "mismatch" => i18n::tr(lang, "Las contraseñas no coinciden.", "The passwords don't match.", "Les contrasenyes no coincideixen."),
                _ => i18n::tr(lang, "La contraseña no es válida (mínimo 3 caracteres).", "That password isn't valid (at least 3 characters).", "La contrasenya no és vàlida (mínim 3 caràcters)."),
            };
            center_text(canvas, cx, toggle_r.bottom() + 10, col_w, msg, FontStyle::Ui12, Color::rgb(255, 69, 58));
        }
    }

    fn render_look(&self, canvas: &mut Canvas, pal: &Pal, theme: &Theme, lang: Language, cx: i32, win: Rect, mx: i32, my: i32) {
        let y = self.render_header(
            canvas,
            pal,
            cx,
            win,
            520,
            i18n::tr(lang, "Elige tu aspecto", "Choose Your Look", "Tria el teu aspecte"),
            i18n::tr(lang, "Puedes cambiarlo cuando quieras en Ajustes.", "You can change this at any time in Settings.", "Pots canviar-ho quan vulguis a Configuració."),
            |c, x, y| {
                icon_tile(c, x, y, Color::rgb(255, 120, 150), Color::rgb(220, 60, 120));
                draw_brush(c, x, y, Color::WHITE);
            },
        );

        let card_w = 190;
        let card_h = 124;
        let gap = 34;
        let x0 = cx - card_w - gap / 2;
        for (i, (mode, label)) in [
            (ThemeMode::Light, i18n::tr(lang, "Claro", "Light", "Clar")),
            (ThemeMode::Dark, i18n::tr(lang, "Oscuro", "Dark", "Fosc")),
        ]
        .into_iter()
        .enumerate()
        {
            let r = Rect::new(x0 + i as i32 * (card_w + gap), y, card_w, card_h);
            let (top, bot, win_c, bar) = if mode == ThemeMode::Light {
                (Color::rgb(190, 214, 245), Color::rgb(236, 226, 246), Color::WHITE, Color::rgb(232, 232, 236))
            } else {
                (Color::rgb(20, 30, 62), Color::rgb(58, 30, 70), Color::rgb(44, 44, 48), Color::rgb(30, 30, 33))
            };
            fill_rounded_rect_vgradient(canvas, r.x, r.y, r.w, r.h, 10, top, bot);
            fill_rounded_rect(canvas, r.x + 24, r.y + 22, r.w - 48, r.h - 44, 6, win_c);
            fill_rounded_rect(canvas, r.x + 24, r.y + 22, r.w - 48, 14, 6, bar);
            for (k, col) in [Color::rgb(255, 95, 87), Color::rgb(254, 188, 46), Color::rgb(40, 200, 64)].iter().enumerate() {
                fill_circle_aa(canvas, r.x + 33 + k as i32 * 8, r.y + 29, 2, *col);
            }
            fill_rounded_rect(canvas, r.x + 34, r.y + 46, 60, 6, 3, pal.accent.with_alpha(200));
            fill_rounded_rect(canvas, r.x + 34, r.y + 58, 90, 5, 2, if mode == ThemeMode::Light { Color::rgb(210, 210, 216) } else { Color::rgb(80, 80, 86) });
            let sel = theme.mode == mode;
            if sel {
                stroke_rounded_rect(canvas, r.x - 3, r.y - 3, r.w + 6, r.h + 6, 13, pal.accent);
                stroke_rounded_rect(canvas, r.x - 4, r.y - 4, r.w + 8, r.h + 8, 14, pal.accent);
            } else if r.contains(mx, my) {
                stroke_rounded_rect(canvas, r.x - 3, r.y - 3, r.w + 6, r.h + 6, 13, pal.sep);
            }
            center_text(canvas, r.x + r.w / 2, r.bottom() + 12, r.w, label, FontStyle::Ui14, if sel { pal.text } else { pal.text2 });
            self.hit(Rect::new(r.x, r.y, r.w, r.h + 32), Hit::Mode(mode));
        }

        // Accent color dots
        let ay = y + card_h + 66;
        let n = AccentColor::ALL.len() as i32;
        let step = 34;
        let ax0 = cx - (n - 1) * step / 2;
        let acc_lbl = i18n::tr(lang, "Color de resalte", "Accent color", "Color de realçat");
        center_text(canvas, cx, ay - 34, 300, acc_lbl, FontStyle::Ui12, pal.text2);
        for (i, &acc) in AccentColor::ALL.iter().enumerate() {
            let dx = ax0 + i as i32 * step;
            if theme.accent == acc.color() {
                fill_circle_aa(canvas, dx, ay, 14, pal.text2.with_alpha(120));
            }
            fill_circle_aa(canvas, dx, ay, 11, acc.color());
            if theme.accent == acc.color() {
                fill_circle_aa(canvas, dx, ay, 4, Color::WHITE);
            }
            self.hit(Rect::new(dx - 14, ay - 14, 28, 28), Hit::Accent(acc));
        }
    }

    fn render_done(&self, canvas: &mut Canvas, pal: &Pal, lang: Language, cx: i32, col_w: i32, win: Rect) {
        let p = prefs::snapshot();
        draw_orbyt_logo(canvas, cx, win.y + 150, 120, pal.text);
        let name = p.user_name.trim();
        let title = if name.is_empty() {
            String::from(i18n::tr(lang, "Te damos la bienvenida a OrbytOS", "Welcome to OrbytOS", "Et donem la benvinguda a OrbytOS"))
        } else {
            match lang {
                Language::Es => format!("Te damos la bienvenida, {}", name),
                Language::En => format!("Welcome, {}", name),
                Language::Ca => format!("Et donem la benvinguda, {}", name),
            }
        };
        center_text(canvas, cx, win.y + 248, col_w + 100, &title, FontStyle::Display32, pal.text);
        center_paragraph(
            canvas,
            cx,
            win.y + 296,
            col_w,
            i18n::tr(
                lang,
                "Tu ordenador está listo. Abre el Launchpad con F4, busca con Ctrl+Espacio y habla con RionAI desde el icono de chat de la barra de menús.",
                "Your computer is ready. Open Launchpad with F4, search with Ctrl+Space and talk to RionAI from the chat icon in the menu bar.",
                "El teu ordinador està a punt. Obre el Launchpad amb F4, cerca amb Ctrl+Espai i parla amb RionAI des de la icona de xat de la barra de menús.",
            ),
            pal.text2,
        );
        let linked = if rion::is_linked() {
            i18n::tr(lang, "RionAI: vinculado", "RionAI: linked", "RionAI: vinculat")
        } else {
            i18n::tr(lang, "RionAI: sin vincular (rion link en la Terminal)", "RionAI: not linked (rion link in Terminal)", "RionAI: sense vincular (rion link a la Terminal)")
        };
        center_text(canvas, cx, win.y + 364, col_w, linked, FontStyle::Ui12, pal.text3);

        if !self.cv_recovery_key.is_empty() {
            let box_w = col_w.max(460);
            let box_x = cx - box_w / 2;
            let box_y = win.y + 390;
            let box_h = 112;
            fill_rounded_rect(canvas, box_x, box_y, box_w, box_h, 12, pal.list);
            stroke_rounded_rect(canvas, box_x, box_y, box_w, box_h, 12, pal.list_border);
            center_text(
                canvas,
                cx,
                box_y + 10,
                box_w - 20,
                "CoreVault activado • Tu clave de recuperación (corevaultkey):",
                FontStyle::Ui12,
                pal.text2,
            );
            center_text(canvas, cx, box_y + 32, box_w - 24, &self.cv_recovery_key, FontStyle::Mono14, pal.accent);

            if let Some((msg, ok)) = self.cv_backup_msg.as_ref() {
                let col = if *ok { Color::rgb(48, 209, 88) } else { Color::rgb(248, 113, 113) };
                center_text(canvas, cx, box_y + 66, box_w - 24, msg, FontStyle::Ui12, col);
            } else if self.acc_busy == Some(AccOp::BackupCoreVault) {
                center_text(canvas, cx, box_y + 66, box_w - 24, "Guardando clave en OrbytAccount...", FontStyle::Ui12, pal.text2);
            } else if account::signed_in() && !self.cv_acc_pass_cache.is_empty() {
                let bw = 248;
                let br = Rect::new(cx - bw / 2, box_y + 64, bw, 30);
                fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, pal.accent);
                center_text(canvas, cx, br.y + 7, br.w, "Guardar clave en OrbytAccount", FontStyle::Ui12, Color::WHITE);
                self.hit(br, Hit::BackupCoreVault);
            } else if account::signed_in() {
                center_text(
                    canvas,
                    cx,
                    box_y + 66,
                    box_w - 24,
                    "Guarda esta clave en Ajustes -> Seguridad -> CoreVault.",
                    FontStyle::Ui12,
                    pal.text2,
                );
            } else {
                center_text(
                    canvas,
                    cx,
                    box_y + 66,
                    box_w - 24,
                    "Anótala en un lugar seguro o guárdala luego en OrbytAccount.",
                    FontStyle::Ui12,
                    pal.text2,
                );
            }
        }
    }

    // -------------------------------------------------------------------------------- input

    /// Returns true when setup is finished.
    #[allow(clippy::too_many_arguments)]
    fn on_click(
        &mut self,
        w: usize,
        h: usize,
        fmt: PixelFormat,
        mx: i32,
        my: i32,
        theme_mode: &mut ThemeMode,
        accent: &mut AccentColor,
        wallpaper_kind: &mut WallpaperKind,
        wallpaper_buf: &mut Vec<u32>,
    ) -> bool {
        let hit = self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|&(_, h)| h);
        let Some(hit) = hit else {
            if self.step == STEP_ACCOUNT || self.step == STEP_ORBYT {
                self.focus = 0;
            }
            return false;
        };
        match hit {
            Hit::Start => self.go(STEP_LANGUAGE),
            Hit::AiGet => {
                crate::aero::set_enabled(true);
                crate::aero::start_download();
            }
            Hit::AiPause => crate::aero::pause_download(),
            Hit::Back => self.back(),
            Hit::Next => return self.next(),
            Hit::Skip => self.go(self.step + 1),
            Hit::Lang(l) => prefs::set_language(l),
            Hit::Kbd(k) => prefs::set_kbd_layout(k),
            Hit::Clock24(v) => prefs::set_clock_24h(v),
            Hit::TzMinus => prefs::adjust_tz(-1),
            Hit::TzPlus => prefs::adjust_tz(1),
            Hit::Field(f) => self.focus = f,
            Hit::Mode(m) => {
                *theme_mode = m;
                if !self.custom_wallpaper {
                    let wp = if m == ThemeMode::Light { WallpaperKind::Tide } else { WallpaperKind::TideNight };
                    if *wallpaper_kind != wp {
                        *wallpaper_kind = wp;
                        *wallpaper_buf = render_wallpaper(w, h, wp, fmt);
                    }
                }
            }
            Hit::Accent(a) => *accent = a,
            Hit::LinkRetry => self.link = LinkUi::Idle,
            Hit::AccMethod(i) => {
                self.acc_method = i;
                self.acc_code.clear();
                self.acc_msg = None;
                self.focus = F_ACC_CODE;
            }
            Hit::AccSendCode => {
                if self.acc_busy.is_none() {
                    self.acc_busy = Some(AccOp::SendCode);
                }
            }
            Hit::AccCancel2fa => {
                account::cancel_2fa();
                self.acc_msg = None;
                self.acc_code.clear();
                self.acc_mode = AccMode::Password;
                self.focus = F_ACC_EMAIL;
            }
            Hit::AccMode(m) => {
                if self.acc_busy.is_none() {
                    self.set_acc_mode(m);
                }
            }
            Hit::AccQrRetry => {
                if self.acc_busy.is_none() {
                    self.acc_msg = None;
                    self.acc_qr = None;
                    self.acc_qr_expired = false;
                    self.acc_busy = Some(AccOp::QrStart);
                }
            }
            Hit::WifiJoin => self.wifi_join(),
            Hit::Wifi(i) => {
                let name = self.wifi_names.borrow().get(i as usize).cloned().unwrap_or_default();
                let nets = orbyt_kernel::net::wifi::state().networks;
                if let Some(n) = nets.into_iter().find(|n| n.name == name) {
                    self.wifi_sel = None;
                    self.wifi_pass.clear();
                    if n.saved || n.security == orbyt_kernel::net::wifi::mlme::Security::Open {
                        prefs::connect_wifi(&name, "");
                    } else {
                        self.wifi_sel = Some(name);
                        self.focus = F_WIFI;
                    }
                }
            }
            Hit::ToggleCoreVault => {
                self.cv_enabled = !self.cv_enabled;
            }
            Hit::BackupCoreVault => {
                if self.acc_busy.is_none() && !self.cv_recovery_key.is_empty() && !self.cv_acc_pass_cache.is_empty() {
                    self.acc_busy = Some(AccOp::BackupCoreVault);
                }
            }
        }
        false
    }

    /// Returns true when setup is finished.
    fn on_key(&mut self, key: KeyEvent) -> bool {
        if !key.pressed {
            return false;
        }
        match key.code {
            KeyCode::Enter if self.step == STEP_ORBYT && self.focus == F_ACC_EMAIL => {
                self.focus = F_ACC_PASS;
            }
            KeyCode::Enter if self.step == STEP_NETWORK && self.focus == F_WIFI => self.wifi_join(),
            KeyCode::Enter => return self.next(),
            KeyCode::Escape => {
                if self.focus != 0 {
                    self.focus = 0;
                } else {
                    self.back();
                }
            }
            // The button in the middle, without a mouse.
            KeyCode::Char(' ') if self.step == STEP_AI && crate::aero::unsupported().is_none() => match crate::aero::status().stage {
                crate::aero::Stage::Downloading => crate::aero::pause_download(),
                crate::aero::Stage::Checking => {}
                _ => {
                    crate::aero::set_enabled(true);
                    crate::aero::start_download();
                }
            },
            KeyCode::Tab if self.step == STEP_ACCOUNT => {
                self.focus = if key.shift { (self.focus + 2) % 4 + 1 } else { self.focus % 4 + 1 };
            }
            KeyCode::Tab if self.step == STEP_ORBYT && account::pending_2fa().is_none() && self.acc_mode == AccMode::Password => {
                self.focus = if self.focus == F_ACC_EMAIL { F_ACC_PASS } else { F_ACC_EMAIL };
            }
            KeyCode::Up if self.step == STEP_LANGUAGE => {
                let cur = prefs::language();
                let i = Language::ALL.iter().position(|&l| l == cur).unwrap_or(0);
                prefs::set_language(Language::ALL[(i + 2) % 3]);
            }
            KeyCode::Down if self.step == STEP_LANGUAGE => {
                let cur = prefs::language();
                let i = Language::ALL.iter().position(|&l| l == cur).unwrap_or(0);
                prefs::set_language(Language::ALL[(i + 1) % 3]);
            }
            KeyCode::Backspace => {
                if let Some(f) = self.field_mut() {
                    f.pop();
                }
                self.account_error = None;
                self.acc_msg = None;
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                let (limit, digits_only) = match self.focus {
                    F_ACC_EMAIL => (96, false),
                    F_ACC_PASS => (72, false),
                    F_ACC_CODE => (6, true),
                    F_WIFI => (63, false),
                    _ => (32, false),
                };
                let code_field = self.step == STEP_ORBYT && self.focus == F_ACC_CODE;
                if let Some(f) = self.field_mut() {
                    if f.chars().count() < limit && (!digits_only || c.is_ascii_digit()) {
                        f.push(c);
                    }
                }
                self.account_error = None;
                if code_field && self.acc_code.len() == 6 && self.acc_busy.is_none() {
                    self.acc_busy = Some(AccOp::Verify);
                }
            }
            _ => {}
        }
        false
    }

    fn field_mut(&mut self) -> Option<&mut String> {
        if self.step == STEP_ORBYT {
            if self.acc_busy.is_some() {
                return None;
            }
            return match self.focus {
                F_ACC_EMAIL => Some(&mut self.acc_email),
                F_ACC_PASS => Some(&mut self.acc_pass),
                F_ACC_CODE => Some(&mut self.acc_code),
                _ => None,
            };
        }
        if self.step == STEP_NETWORK {
            return (self.focus == F_WIFI).then_some(&mut self.wifi_pass);
        }
        if self.step != STEP_ACCOUNT {
            return None;
        }
        match self.focus {
            1 => Some(&mut self.user_name),
            2 => Some(&mut self.computer_name),
            3 => Some(&mut self.password),
            4 => Some(&mut self.password2),
            _ => None,
        }
    }

    /// Network work for the RionAI step. Runs after a frame is presented because it blocks.
    /// Returns true when the screen changed.
    fn pump_link(&mut self) -> bool {
        if self.step != STEP_RION {
            return false;
        }
        let now = timer::uptime_ms();
        match &self.link {
            LinkUi::Idle => {
                let name = {
                    let p = prefs::snapshot();
                    if p.computer_name.trim().is_empty() { String::from("OrbytOS") } else { p.computer_name }
                };
                self.link = match rion::link_start(&name) {
                    Ok(req) => LinkUi::Waiting(req),
                    Err(e) => LinkUi::Failed(e),
                };
                self.last_poll_ms = now;
                true
            }
            LinkUi::Waiting(req) => {
                if now.saturating_sub(self.last_poll_ms) < LINK_POLL_MS {
                    return false;
                }
                self.last_poll_ms = now;
                if now.saturating_sub(req.started_ms) > LINK_TTL_MS {
                    self.link = LinkUi::Failed(String::from("El código ha caducado."));
                    return true;
                }
                let req = req.clone();
                match rion::link_poll(&req) {
                    LinkStatus::Pending => false,
                    LinkStatus::Linked => {
                        self.link = LinkUi::Linked;
                        true
                    }
                    LinkStatus::Denied => {
                        self.link = LinkUi::Failed(String::from("Has rechazado la vinculación en el navegador."));
                        true
                    }
                    LinkStatus::Expired => {
                        self.link = LinkUi::Failed(String::from("El código ha caducado."));
                        true
                    }
                    LinkStatus::Error(e) => {
                        self.link = LinkUi::Failed(e);
                        true
                    }
                }
            }
            _ => false,
        }
    }

    fn animating(&self) -> bool {
        self.step == STEP_HELLO
            || (self.step == STEP_RION && matches!(self.link, LinkUi::Idle | LinkUi::Waiting(_)))
            || (self.step == STEP_AI && matches!(crate::aero::status().stage, crate::aero::Stage::Downloading | crate::aero::Stage::Checking))
            || (self.step == STEP_ORBYT && self.acc_busy.is_some())
            // QR sign-in waiting: keep the spinner turning and the polls coming.
            || (self.step == STEP_ORBYT
                && self.acc_mode == AccMode::Qr
                && self.acc_qr.is_some()
                && !self.acc_qr_expired
                && !account::signed_in())
    }
}

fn draw_switch(canvas: &mut Canvas, r: Rect, on: bool, pal: &Pal) {
    let track = if on { Color::rgb(52, 199, 89) } else if pal.dark { Color::rgb(72, 72, 76) } else { Color::rgb(220, 220, 224) };
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, r.h / 2, track);
    let kx = if on { r.right() - r.h / 2 } else { r.x + r.h / 2 };
    fill_circle_aa(canvas, kx, r.y + r.h / 2, r.h / 2 - 2, Color::WHITE);
}

/// Presents the frame. The cursor is not drawn into it: the 250 Hz IRQ overlay stamps it on
/// the screen, so it keeps moving while a blocking network request runs.
pub(crate) fn present_with_display_filters(canvas: &mut Canvas, fb_ptr: *mut u32, stride: usize, cursor: bool) {
    let disp = prefs::snapshot();
    if disp.night_shift {
        canvas.fill_rect_alpha(0, 0, canvas.width as i32, canvas.height as i32, Color::rgba(255, 138, 28, 34));
    }
    if disp.brightness < 100 {
        let dark_a = (((100 - disp.brightness) as u16 * 190) / 70).min(200) as u8;
        if dark_a > 0 {
            canvas.fill_rect_alpha(0, 0, canvas.width as i32, canvas.height as i32, Color::rgba(0, 0, 0, dark_a));
        }
    }
    crate::cursor_overlay::present(canvas, fb_ptr, stride, cursor);
}

#[allow(clippy::too_many_arguments)]
pub fn run_setup_assistant(
    canvas: &mut Canvas,
    fb_ptr: *mut u32,
    stride: usize,
    fmt: PixelFormat,
    theme_mode: &mut ThemeMode,
    accent: &mut AccentColor,
    wallpaper_kind: &mut WallpaperKind,
    wallpaper_buf: &mut Vec<u32>,
) {
    while ps2::pop_mouse().is_some() {}
    while ps2::pop_key().is_some() {}

    let w = canvas.width;
    let h = canvas.height;
    let mut state = SetupState::new(timer::uptime_ms());
    let (mut mx, mut my) = ps2::current_mouse_pos();
    let mut prev_left = false;
    let mut last_blink = true;
    let mut last_anim_ms = 0u64;
    let mut ai_seen = 0;

    // Fade in from the boot splash
    {
        let theme = Theme::from_settings(*theme_mode, *accent);
        state.render(canvas, wallpaper_buf, &theme, mx, my, true);
        let snap = canvas.pixels.clone();
        for &black_alpha in &[230u8, 180, 120, 70, 30, 0] {
            canvas.blit_full(&snap);
            if black_alpha > 0 {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, black_alpha));
            }
            unsafe { canvas.present_to_framebuffer(fb_ptr, stride) };
            crate::screens::show(canvas, 0, h, false);
            timer::sleep_ms(24);
        }
    }

    serial_println!("[SETUP] OrbytOS Setup Assistant ready");
    orbyt_kernel::refresh_boot_log();

    let mut dirty = true;
    loop {
        let mut had_input = false;
        let mut finished = false;
        // Ratón/teclado USB y touchpad I2C (en PCs reales no llegan por PS/2).
        crate::poll_input_devices();
        crate::keep_online();

        while let Some(me) = ps2::pop_mouse() {
            had_input = true;
            mx = me.x;
            my = me.y;
            dirty = true;
            if me.left && !prev_left
                && state.on_click(w, h, fmt, mx, my, theme_mode, accent, wallpaper_kind, wallpaper_buf)
            {
                finished = true;
            }
            prev_left = me.left;
            if finished {
                break;
            }
        }

        if !finished {
            while let Some(ke) = ps2::pop_key() {
                had_input = true;
                dirty = true;
                if state.on_key(ke) {
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            break;
        }

        let blink_now = (timer::ticks() / 125) % 2 == 0;
        if blink_now != last_blink {
            last_blink = blink_now;
            dirty = true;
        }
        let now = timer::uptime_ms();
        if state.step == STEP_AI && ai_seen != crate::aero::generation() {
            ai_seen = crate::aero::generation();
            dirty = true;
        }
        if state.animating() && now.saturating_sub(last_anim_ms) >= 40 {
            last_anim_ms = now;
            dirty = true;
        }

        if dirty {
            dirty = false;
            let theme = Theme::from_settings(*theme_mode, *accent);
            state.render(canvas, wallpaper_buf, &theme, mx, my, last_blink);
            present_with_display_filters(canvas, fb_ptr, stride, true);

            if state.pump_account() {
                dirty = true;
            }
            if state.pump_link() {
                dirty = true;
                // Input that arrived during the blocking request is still queued and handled next loop.
            }
        }

        if !had_input && !dirty {
            unsafe { hlt() };
        }
    }

    serial_println!("[SETUP] Setup complete -> launching Desktop");

    for &black_alpha in &[45u8, 100, 160, 210] {
        let theme = Theme::from_settings(*theme_mode, *accent);
        state.render(canvas, wallpaper_buf, &theme, mx, my, false);
        canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, black_alpha));
        present_with_display_filters(canvas, fb_ptr, stride, false);
        timer::sleep_ms(18);
    }
}

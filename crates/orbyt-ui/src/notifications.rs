//! Sistema global de notificaciones de OrbytOS y centro de notificaciones.
//!
//! Muestra banners flotantes en la esquina superior derecha, mantiene un historial reciente
//! accesible haciendo clic en el reloj de la barra de menú, soporta "No molestar" (DND),
//! acciones al hacer clic y permisos persistentes por aplicación mediante `NotificationKit`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::glyphs::fill_triangle;
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa,
    fill_rounded_rect, fill_rounded_rect_vgradient, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::{memory, rtc, timer};

use crate::apps::{AppAction, AppId};
use crate::i18n;
use crate::menubar::MENUBAR_H;
use crate::prefs::{self, AlertTone, PowerMode};
use crate::theme::{Theme, ThemeMode};

const MAX_NOTIFS: usize = 50;
const BANNER_DURATION_MS: u64 = 5500;
const ENTER_ANIM_MS: u64 = 220;
const MAX_BANNERS: usize = 3;
const PANEL_W: i32 = 356;
const BANNER_W: i32 = 344;
const CARD_H: i32 = 76;
const CARD_GAP: i32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifKind {
    Info,
    Success,
    Warning,
    Error,
    Reminder,
}

impl NotifKind {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "success" | "ok" | "done" | "exito" | "éxito" => NotifKind::Success,
            "warning" | "warn" | "aviso" | "alerta" => NotifKind::Warning,
            "error" | "err" | "danger" | "fallo" => NotifKind::Error,
            "reminder" | "alarm" | "alarma" | "recordatorio" | "timer" => NotifKind::Reminder,
            _ => NotifKind::Info,
        }
    }

    pub fn color(self, accent: Color) -> Color {
        match self {
            NotifKind::Info => accent,
            NotifKind::Success => Color::rgb(48, 209, 88),
            NotifKind::Warning => Color::rgb(255, 159, 10),
            NotifKind::Error => Color::rgb(255, 69, 58),
            NotifKind::Reminder => Color::rgb(175, 82, 222),
        }
    }

    fn palette(self, accent: Color) -> (Color, Color, Color) {
        match self {
            NotifKind::Info => (
                accent.lerp(Color::WHITE, 55),
                accent,
                accent.lerp(Color::WHITE, 25),
            ),
            NotifKind::Success => (
                Color::rgb(52, 211, 153),
                Color::rgb(16, 185, 129),
                Color::rgb(52, 211, 153),
            ),
            NotifKind::Warning => (
                Color::rgb(251, 191, 36),
                Color::rgb(217, 119, 6),
                Color::rgb(251, 191, 36),
            ),
            NotifKind::Error => (
                Color::rgb(248, 113, 113),
                Color::rgb(220, 38, 38),
                Color::rgb(248, 113, 113),
            ),
            NotifKind::Reminder => (
                Color::rgb(192, 132, 252),
                Color::rgb(126, 34, 206),
                Color::rgb(192, 132, 252),
            ),
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            NotifKind::Info => "INFO",
            NotifKind::Success => "OK",
            NotifKind::Warning => "AVISO",
            NotifKind::Error => "ERROR",
            NotifKind::Reminder => "ALARMA",
        }
    }
}

#[derive(Clone)]
pub struct Notification {
    pub id: u64,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub kind: NotifKind,
    pub time_str: String,
    pub created_ms: u64,
    pub banner_until_ms: u64,
    pub read: bool,
    pub banner_closed: bool,
    pub action_app: Option<AppId>,
    pub action_path: Option<String>,
}

struct NotifStore {
    items: Vec<Notification>,
    dnd: bool,
    panel_open: bool,
    next_id: u64,
    scroll: i32,
    dirty: bool,
    last_banner_count: usize,
}

impl NotifStore {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            dnd: false,
            panel_open: false,
            next_id: 1,
            scroll: 0,
            dirty: false,
            last_banner_count: 0,
        }
    }
}

static NOTIFS: SpinLock<NotifStore> = SpinLock::new(NotifStore::new());

fn current_hhmm() -> String {
    let p = prefs::snapshot();
    let adj = i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
    format!("{:02}:{:02}", adj.hour % 24, adj.minute % 60)
}

/// Sends a notification to Notification Center and displays a floating banner unless DND is active.
pub fn push(app_id: &str, app_name: &str, title: &str, body: &str, kind: NotifKind) -> u64 {
    push_with_action(app_id, app_name, title, body, kind, None, None)
}

/// Sends a notification with an optional target app/path triggered when the user clicks it.
pub fn push_with_action(
    app_id: &str,
    app_name: &str,
    title: &str,
    body: &str,
    kind: NotifKind,
    action_app: Option<AppId>,
    action_path: Option<String>,
) -> u64 {
    let clean_title = title.trim();
    let clean_body = body.trim();
    let now = timer::uptime_ms();
    let time_str = current_hhmm();
    let (id, play_sound) = {
        let mut s = NOTIFS.lock();
        let id = s.next_id;
        s.next_id = s.next_id.wrapping_add(1).max(1);
        let dnd = s.dnd;
        let notif = Notification {
            id,
            app_id: String::from(if app_id.is_empty() { "system" } else { app_id }),
            app_name: String::from(if app_name.is_empty() { "OrbytOS" } else { app_name }),
            title: String::from(if clean_title.is_empty() { "Notificación" } else { clean_title }),
            body: String::from(clean_body),
            kind,
            time_str,
            created_ms: now,
            banner_until_ms: if dnd { 0 } else { now + BANNER_DURATION_MS },
            read: s.panel_open,
            banner_closed: dnd || s.panel_open,
            action_app,
            action_path,
        };
        s.items.insert(0, notif);
        if s.items.len() > MAX_NOTIFS {
            s.items.truncate(MAX_NOTIFS);
        }
        s.scroll = 0;
        s.dirty = true;
        (id, !dnd)
    };

    if play_sound {
        prefs::play_alert_sound(match kind {
            NotifKind::Reminder => AlertTone::Chime,
            NotifKind::Error => AlertTone::Error,
            _ => AlertTone::Notify,
        });
    }
    id
}

pub fn list() -> Vec<Notification> {
    NOTIFS.lock().items.clone()
}

pub fn count() -> usize {
    NOTIFS.lock().items.len()
}

pub fn unread_count() -> usize {
    NOTIFS.lock().items.iter().filter(|n| !n.read).count()
}

pub fn dismiss(id: u64) {
    let mut s = NOTIFS.lock();
    let before = s.items.len();
    s.items.retain(|n| n.id != id);
    if s.items.len() != before {
        s.dirty = true;
    }
}

pub fn clear_all() {
    let mut s = NOTIFS.lock();
    if !s.items.is_empty() {
        s.items.clear();
        s.scroll = 0;
        s.dirty = true;
    }
}

pub fn clear_for_app(app_id: &str) {
    let mut s = NOTIFS.lock();
    let before = s.items.len();
    s.items.retain(|n| !n.app_id.eq_ignore_ascii_case(app_id));
    if s.items.len() != before {
        s.dirty = true;
    }
}

pub fn set_dnd(on: bool) {
    let mut s = NOTIFS.lock();
    if s.dnd != on {
        s.dnd = on;
        if on {
            for n in &mut s.items {
                n.banner_closed = true;
            }
        }
        s.dirty = true;
    }
}

pub fn is_dnd() -> bool {
    NOTIFS.lock().dnd
}

pub fn toggle_dnd() -> bool {
    let mut s = NOTIFS.lock();
    s.dnd = !s.dnd;
    if s.dnd {
        for n in &mut s.items {
            n.banner_closed = true;
        }
    }
    s.dirty = true;
    s.dnd
}

pub fn is_panel_open() -> bool {
    NOTIFS.lock().panel_open
}

pub fn toggle_panel() {
    let mut s = NOTIFS.lock();
    s.panel_open = !s.panel_open;
    if s.panel_open {
        for n in &mut s.items {
            n.read = true;
            n.banner_closed = true;
        }
        s.scroll = 0;
    }
    s.dirty = true;
}

pub fn close_panel() {
    let mut s = NOTIFS.lock();
    if s.panel_open {
        s.panel_open = false;
        s.dirty = true;
    }
}

pub fn has_active_banners() -> bool {
    let now = timer::uptime_ms();
    let s = NOTIFS.lock();
    !s.panel_open
        && !s.dnd
        && s.items
            .iter()
            .any(|n| !n.banner_closed && now < n.banner_until_ms)
}

pub fn is_animating() -> bool {
    has_active_banners()
}

/// Polls banner expiration so expired floating toasts disappear smoothly from the desktop.
pub fn tick() -> bool {
    let now = timer::uptime_ms();
    let mut s = NOTIFS.lock();
    let active = if s.panel_open || s.dnd {
        0
    } else {
        s.items
            .iter()
            .filter(|n| !n.banner_closed && now < n.banner_until_ms)
            .take(MAX_BANNERS)
            .count()
    };
    let dirty = s.dirty || active != s.last_banner_count;
    s.dirty = false;
    s.last_banner_count = active;
    dirty
}

fn panel_rect(screen_w: i32, screen_h: i32) -> Rect {
    let pw = PANEL_W.min((screen_w - 16).max(220));
    let ph = (screen_h - MENUBAR_H - 92).clamp(240, 560);
    Rect::new((screen_w - pw - 10).max(8), MENUBAR_H + 6, pw, ph)
}

fn panel_dnd_rect(pr: Rect) -> Rect {
    Rect::new(pr.right() - 166, pr.y + 10, 82, 24)
}

fn panel_clear_rect(pr: Rect) -> Rect {
    Rect::new(pr.right() - 76, pr.y + 10, 64, 24)
}

fn today_widget_rect(pr: Rect) -> Rect {
    Rect::new(pr.x + 10, pr.y + 50, pr.w - 20, 98)
}

fn today_disks_rect(pr: Rect) -> Rect {
    let w = today_widget_rect(pr);
    Rect::new(w.right() - 82, w.y + 10, 72, 22)
}

fn panel_body_rect(pr: Rect) -> Rect {
    Rect::new(pr.x + 10, pr.y + 158, pr.w - 20, (pr.h - 168).max(40))
}

fn banner_rect(screen_w: i32, idx: usize) -> Rect {
    let bw = BANNER_W.min((screen_w - 20).max(220));
    let x = (screen_w - bw - 12).max(8);
    let y = MENUBAR_H + 10 + (idx as i32) * (CARD_H + CARD_GAP);
    Rect::new(x, y, bw, CARD_H)
}

fn close_btn_rect(card: Rect) -> Rect {
    Rect::new(card.right() - 26, card.y + 8, 18, 18)
}

fn ease_out_cubic_256(t_num: u64, t_den: u64) -> i32 {
    if t_den == 0 || t_num >= t_den {
        return 256;
    }
    let inv = 256 - ((t_num * 256) / t_den) as i32;
    256 - ((inv * inv * inv) >> 16)
}

fn draw_kind_glyph(canvas: &mut Canvas, kind: NotifKind, cx: i32, cy: i32) {
    let w = Color::WHITE;
    match kind {
        NotifKind::Success => {
            draw_line_aa(canvas, cx - 7, cy + 1, cx - 2, cy + 6, 30, w);
            draw_line_aa(canvas, cx - 2, cy + 6, cx + 8, cy - 5, 30, w);
        }
        NotifKind::Info => {
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 9 * 16, 11, w);
            fill_circle_aa(canvas, cx, cy - 4, 1, w);
            canvas.fill_rect(cx - 1, cy - 1, 2, 6, w);
        }
        NotifKind::Warning => {
            fill_triangle(
                canvas,
                (cx as f32, (cy - 9) as f32),
                ((cx - 9) as f32, (cy + 7) as f32),
                ((cx + 9) as f32, (cy + 7) as f32),
                w,
            );
            let dark = Color::rgb(120, 53, 15);
            canvas.fill_rect(cx - 1, cy - 3, 2, 5, dark);
            canvas.fill_rect(cx - 1, cy + 4, 2, 2, dark);
        }
        NotifKind::Error => {
            draw_line_aa(canvas, cx - 6, cy - 6, cx + 6, cy + 6, 28, w);
            draw_line_aa(canvas, cx + 6, cy - 6, cx - 6, cy + 6, 28, w);
        }
        NotifKind::Reminder => {
            stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 9 * 16, 12, w);
            draw_line_aa(canvas, cx, cy, cx, cy - 5, 22, w);
            draw_line_aa(canvas, cx, cy, cx + 4, cy + 2, 22, w);
        }
    }
}

fn action_for(n: &Notification) -> AppAction {
    match (n.action_app, n.action_path.as_ref()) {
        (Some(AppId::Photos), Some(p)) => AppAction::OpenImageFile(p.clone()),
        (Some(AppId::Explorer), Some(p)) => AppAction::OpenExplorerDir(p.clone()),
        (Some(AppId::Notes), Some(p)) => AppAction::OpenNoteFile(p.clone()),
        (Some(AppId::Audiox), Some(p)) => AppAction::OpenAudioFile(p.clone()),
        (Some(AppId::PdFer), Some(p)) => AppAction::OpenPdfFile(p.clone()),
        (Some(AppId::Zipper), Some(p)) => AppAction::OpenZipFile(p.clone()),
        (Some(AppId::Messages), Some(p)) => {
            crate::apps::messages::set_pending_chat_email(p);
            AppAction::OpenApp(AppId::Messages)
        }
        (Some(AppId::Settings), Some(p)) if p == crate::updater::NOTIF_PATH => {
            AppAction::OpenSettingsTab(crate::apps::settings::SettingsTab::Update)
        }
        (Some(app), _) => AppAction::OpenApp(app),
        (None, Some(p)) => AppAction::OpenExplorerDir(p.clone()),
        (None, None) => AppAction::None,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_notif_card(
    canvas: &mut Canvas,
    r: Rect,
    n: &Notification,
    time_label: &str,
    now: u64,
    theme: &Theme,
    mx: i32,
    my: i32,
    blur_bg: bool,
    show_countdown: bool,
) {
    let dark = theme.mode == ThemeMode::Dark;
    let hovered = r.contains(mx, my);
    let (c_top, c_bot, c_accent) = n.kind.palette(theme.accent);

    // Liquid Glass card (in the panel the cards sit on glass already: a lighter fill).
    if blur_bg {
        crate::glassui::panel(canvas, r, 20, theme);
    } else {
        let fill = if dark { Color::rgba(255, 255, 255, if hovered { 26 } else { 16 }) } else { Color::rgba(255, 255, 255, if hovered { 200 } else { 150 }) };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 16, fill);
    }
    let _ = fill_rounded_rect_vgradient;

    // Subtle radial category glow behind the squircle medallion, clipped inside card
    canvas.push_clip(Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2));
    let ic_cx = r.x + 31;
    let ic_cy = r.y + r.h / 2;
    fill_circle_aa(canvas, ic_cx, ic_cy, 34, c_accent.with_alpha(if dark { 24 } else { 20 }));
    fill_circle_aa(canvas, ic_cx, ic_cy, 22, c_accent.with_alpha(if dark { 32 } else { 24 }));

    // Countdown progress bar on live floating banners
    if show_countdown && n.banner_until_ms > now {
        let rem = n.banner_until_ms.saturating_sub(now);
        let track_w = (r.w - 28).max(20);
        let fill_w = ((track_w as u64 * rem) / BANNER_DURATION_MS).min(track_w as u64) as i32;
        fill_rounded_rect(canvas, r.x + 14, r.bottom() - 3, track_w, 2, 1, theme.divider);
        if fill_w > 0 {
            fill_rounded_rect(canvas, r.x + 14, r.bottom() - 3, fill_w, 2, 1, c_accent.with_alpha(220));
        }
    }
    canvas.pop_clip();

    if hovered {
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, if blur_bg { 20 } else { 16 }, c_accent.with_alpha(if dark { 155 } else { 175 }));
    }

    // 38x38 Squircle Icon Medallion
    let mr = Rect::new(r.x + 12, r.y + (r.h - 38) / 2, 38, 38);
    fill_rounded_rect_vgradient(canvas, mr.x, mr.y, mr.w, mr.h, 11, c_top, c_bot);
    stroke_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 11, Color::rgba(255, 255, 255, 62));
    draw_kind_glyph(canvas, n.kind, mr.x + 19, mr.y + 19);

    // Text content column
    let tx = mr.right() + 12;
    let right_pad = if hovered { 34 } else { 14 };
    let max_w = (r.right() - tx - right_pad).max(60);

    let tw = measure_text(time_label, FontStyle::Ui12).0;
    let app_w = (max_w - tw - 8).max(32);
    draw_text_clipped(canvas, tx, r.y + 10, app_w, &n.app_name, FontStyle::Ui12, c_accent);
    draw_text(
        canvas,
        r.right() - right_pad - tw,
        r.y + 10,
        time_label,
        FontStyle::Ui12,
        theme.text_muted,
    );

    draw_text_clipped(canvas, tx, r.y + 28, r.right() - tx - right_pad, &n.title, FontStyle::Ui14Bold, theme.text_primary);
    // Ajustes → Barra de menús y energía → "Mostrar vista previa" desactivado: sin el cuerpo.
    let hide_preview = !crate::prefs::a11y().notif_previews && !n.body.is_empty();
    let body_text = if n.body.is_empty() || hide_preview { n.kind.tag() } else { n.body.as_str() };
    let body_col = if n.body.is_empty() { c_accent } else { theme.text_secondary };
    draw_text_clipped(canvas, tx, r.y + 48, r.right() - tx - 14, body_text, FontStyle::Ui12, body_col);

    if hovered {
        let cr = close_btn_rect(r);
        let c_hov = cr.contains(mx, my);
        let cbg = if c_hov {
            Color::rgba(239, 68, 68, 220)
        } else if dark {
            Color::rgba(255, 255, 255, 32)
        } else {
            Color::rgba(0, 0, 0, 26)
        };
        fill_circle_aa(canvas, cr.x + 9, cr.y + 9, 9, cbg);
        let xcol = if c_hov || dark { Color::WHITE } else { Color::rgb(40, 44, 54) };
        draw_line_aa(canvas, cr.x + 6, cr.y + 6, cr.x + 12, cr.y + 12, 20, xcol);
        draw_line_aa(canvas, cr.x + 12, cr.y + 6, cr.x + 6, cr.y + 12, 20, xcol);
    }
}

pub fn render(canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
    let w = canvas.width as i32;
    let h = canvas.height as i32;
    let now = timer::uptime_ms();
    let blur = prefs::power_mode() != PowerMode::PowerSaver;
    let lang = prefs::language();

    let (panel_open, dnd, scroll, items) = {
        let s = NOTIFS.lock();
        (s.panel_open, s.dnd, s.scroll, s.items.clone())
    };

    if panel_open {
        let pr = panel_rect(w, h);
        crate::glassui::panel(canvas, pr, 20, theme);

        let title = i18n::tr(lang, "Notificaciones", "Notifications", "Notificacions");
        draw_text(canvas, pr.x + 14, pr.y + 13, title, FontStyle::Ui14Bold, theme.text_primary);

        let dnd_r = panel_dnd_rect(pr);
        let dnd_bg = if dnd { Color::rgb(175, 82, 222) } else { theme.surface_elevated };
        fill_rounded_rect(canvas, dnd_r.x, dnd_r.y, dnd_r.w, dnd_r.h, 7, dnd_bg);
        if !dnd {
            stroke_rounded_rect(canvas, dnd_r.x, dnd_r.y, dnd_r.w, dnd_r.h, 7, theme.divider);
        }
        let dnd_lbl = if dnd { "DND: ON" } else { i18n::tr(lang, "No molestar", "Do Not Disturb", "No molestar") };
        let dw = measure_text(dnd_lbl, FontStyle::Ui12).0;
        draw_text_clipped(
            canvas,
            dnd_r.x + ((dnd_r.w - dw) / 2).max(4),
            dnd_r.y + 5,
            dnd_r.w - 8,
            dnd_lbl,
            FontStyle::Ui12,
            if dnd { Color::WHITE } else { theme.text_primary },
        );

        let clr_r = panel_clear_rect(pr);
        crate::widgets::draw_button(
            canvas,
            clr_r,
            i18n::tr(lang, "Limpiar", "Clear", "Neteja"),
            crate::widgets::ButtonStyle::Secondary,
            clr_r.contains(mx, my),
            theme,
        );

        canvas.fill_rect(pr.x + 10, pr.y + 42, pr.w - 20, 1, theme.divider);

        // Today System Widget Card
        let tw_r = today_widget_rect(pr);
        crate::widgets::draw_card(canvas, tw_r, 11, theme);
        let p_snap = prefs::snapshot();
        let dt_now = rtc::read_datetime();
        let (time_s, date_s) = i18n::format_lock_date(dt_now, lang, p_snap.clock_24h, p_snap.tz_offset_hours);
        draw_text(canvas, tw_r.x + 12, tw_r.y + 8, &time_s, FontStyle::Display32, theme.text_primary);
        draw_text_clipped(canvas, tw_r.x + 12, tw_r.y + 44, tw_r.w - 24, &date_s, FontStyle::Ui12, theme.text_secondary);

        let disks_r = today_disks_rect(pr);
        crate::widgets::draw_button(
            canvas,
            disks_r,
            i18n::tr(lang, "Discos", "Disks", "Discs"),
            crate::widgets::ButtonStyle::Secondary,
            disks_r.contains(mx, my),
            theme,
        );

        let mem = memory::stats();
        let used_mb = (mem.heap_used_bytes / (1024 * 1024)).max(1);
        let total_mb = mem.heap_total_bytes.max(1) / (1024 * 1024);
        let pct = ((mem.heap_used_bytes * 100) / mem.heap_total_bytes.max(1)).min(100) as i32;
        let ram_lbl = format!("RAM: {} / {} MB ({}%)", used_mb, total_mb, pct);
        draw_text(canvas, tw_r.x + 12, tw_r.y + 64, &ram_lbl, FontStyle::Ui12, theme.text_muted);
        let bar_x = tw_r.x + 12;
        let bar_y = tw_r.y + 82;
        let bar_w = tw_r.w - 24;
        fill_rounded_rect(canvas, bar_x, bar_y, bar_w, 6, 3, theme.divider);
        let fill_w = ((bar_w * pct) / 100).max(6);
        fill_rounded_rect(canvas, bar_x, bar_y, fill_w, 6, 3, theme.accent);

        let body = panel_body_rect(pr);
        canvas.push_clip(body);
        if items.is_empty() {
            let empty = i18n::tr(lang, "Sin notificaciones recientes", "No recent notifications", "Sense notificacions recents");
            let ew = measure_text(empty, FontStyle::Ui14).0;
            draw_text(canvas, body.x + (body.w - ew) / 2, body.y + body.h / 2 - 14, empty, FontStyle::Ui14, theme.text_muted);
        } else {
            let max_scroll = ((items.len() as i32) * (CARD_H + CARD_GAP) - body.h).max(0);
            let sc = scroll.clamp(0, (max_scroll).max(0));
            for (i, n) in items.iter().enumerate() {
                let cy = body.y + (i as i32) * (CARD_H + CARD_GAP) - sc;
                if cy + CARD_H < body.y || cy > body.bottom() {
                    continue;
                }
                let cr = Rect::new(body.x, cy, body.w, CARD_H);
                draw_notif_card(canvas, cr, n, &n.time_str, now, theme, mx, my, false, false);
            }
        }
        canvas.pop_clip();
        return;
    }

    if dnd {
        return;
    }

    let mut shown = 0usize;
    for n in &items {
        if n.banner_closed || now >= n.banner_until_ms {
            continue;
        }
        let base = banner_rect(w, shown);
        if base.bottom() > h - 80 {
            break;
        }
        let elapsed = now.saturating_sub(n.created_ms);
        let p = ease_out_cubic_256(elapsed, ENTER_ANIM_MS);
        let offset_x = ((BANNER_W + 24) * (256 - p)) >> 8;
        let br = Rect::new(base.x + offset_x, base.y, base.w, base.h);
        draw_notif_card(canvas, br, n, "ahora", now, theme, mx, my, blur, true);
        shown += 1;
        if shown >= MAX_BANNERS {
            break;
        }
    }
}

pub fn on_mouse_down(screen_w: i32, screen_h: i32, mx: i32, my: i32) -> (bool, AppAction) {
    let now = timer::uptime_ms();
    let (panel_open, dnd, scroll, items) = {
        let s = NOTIFS.lock();
        (s.panel_open, s.dnd, s.scroll, s.items.clone())
    };

    if panel_open {
        let pr = panel_rect(screen_w, screen_h);
        if !pr.contains(mx, my) {
            // Do not close prematurely on menubar clicks so clicking the clock toggles cleanly;
            // non-clock menubar handlers call close_panel() themselves.
            if my >= MENUBAR_H {
                close_panel();
                return (true, AppAction::None);
            }
            return (false, AppAction::None);
        }
        if panel_dnd_rect(pr).contains(mx, my) {
            let dnd = toggle_dnd();
            crate::osd::show_toggle("No molestar", dnd);
            return (true, AppAction::None);
        }
        if panel_clear_rect(pr).contains(mx, my) {
            clear_all();
            return (true, AppAction::None);
        }
        if today_disks_rect(pr).contains(mx, my) {
            close_panel();
            return (true, AppAction::OpenApp(AppId::DiskUtil));
        }
        let body = panel_body_rect(pr);
        if body.contains(mx, my) {
            let max_scroll = ((items.len() as i32) * (CARD_H + CARD_GAP) - body.h).max(0);
            let sc = scroll.clamp(0, (max_scroll).max(0));
            for (i, n) in items.iter().enumerate() {
                let cy = body.y + (i as i32) * (CARD_H + CARD_GAP) - sc;
                let cr = Rect::new(body.x, cy, body.w, CARD_H);
                if cr.contains(mx, my) {
                    if close_btn_rect(cr).contains(mx, my) {
                        dismiss(n.id);
                        return (true, AppAction::None);
                    }
                    let act = action_for(n);
                    if !matches!(act, AppAction::None) {
                        close_panel();
                    }
                    return (true, act);
                }
            }
        }
        return (true, AppAction::None);
    }

    if !dnd {
        let mut shown = 0usize;
        for n in &items {
            if n.banner_closed || now >= n.banner_until_ms {
                continue;
            }
            let br = banner_rect(screen_w, shown);
            if br.contains(mx, my) {
                let is_close = close_btn_rect(br).contains(mx, my);
                {
                    let mut s = NOTIFS.lock();
                    if let Some(item) = s.items.iter_mut().find(|x| x.id == n.id) {
                        item.banner_closed = true;
                        item.read = true;
                    }
                    s.dirty = true;
                }
                if is_close {
                    return (true, AppAction::None);
                }
                return (true, action_for(n));
            }
            shown += 1;
            if shown >= MAX_BANNERS {
                break;
            }
        }
    }

    (false, AppAction::None)
}

pub fn on_scroll(screen_w: i32, screen_h: i32, mx: i32, my: i32, delta: i32) -> bool {
    let mut s = NOTIFS.lock();
    if !s.panel_open {
        return false;
    }
    let pr = panel_rect(screen_w, screen_h);
    if !pr.contains(mx, my) {
        return false;
    }
    let body = panel_body_rect(pr);
    let max_scroll = ((s.items.len() as i32) * (CARD_H + CARD_GAP) - body.h).max(0);
    s.scroll = (s.scroll - delta * 34).clamp(0, (max_scroll).max(0));
    s.dirty = true;
    true
}

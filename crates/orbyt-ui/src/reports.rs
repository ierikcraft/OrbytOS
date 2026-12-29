//! Reports: when an app closes by itself, stops answering or does not open, OrbytOS keeps what
//! happened and offers to send it. The person can also tell of a problem from the Orbyt menu.
//!
//! Nothing leaves the computer without pressing "Enviar", and the dialog shows exactly what goes.
//! Names of people, computers, networks and addresses are taken out before (see [`clean`]).
//! Every report stays as a text file in `Documents/Informes`; the ones that could not be sent
//! are tried again later.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, serial_println, thread, timer};

use crate::i18n::tr;
use crate::notifications::{self, NotifKind};
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};
use crate::{pocketbase, prefs};

/// Where they are kept (the home folder's real name is put by `fs`).
fn folder() -> String {
    format!("{}/Documents/Informes", fs::home_dir())
}
/// Ends the name of one that waits to be sent.
const WAITING: &str = " (sin enviar).txt";
const KEEP: usize = 30;
const COLLECTION: &str = "orbyt_reports";
const DETAIL_LINES: usize = 40;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// It closed by itself.
    Crash,
    /// It stopped answering and was closed.
    Hang,
    /// It did not get to open.
    NoOpen,
    /// OrbytOS itself stopped, the start before.
    System,
    /// The person tells it.
    Person,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Crash => "cierre",
            Kind::Hang => "no-responde",
            Kind::NoOpen => "no-abre",
            Kind::System => "sistema",
            Kind::Person => "persona",
        }
    }
}

#[derive(Clone)]
pub struct Report {
    kind: Kind,
    app: String,
    reason: String,
    details: String,
    when: String,
}

/// What happened and nobody has been asked about yet.
static PENDING: SpinLock<VecDeque<Report>> = SpinLock::new(VecDeque::new());
/// The last of each app: one that fails again and again does not ask each time.
static LAST: SpinLock<Vec<(String, u64)>> = SpinLock::new(Vec::new());

/// Keeps what happened to `app` and asks the person if it is sent.
pub fn add(kind: Kind, app: &str, reason: &str) {
    add_with(kind, app, reason, "");
}

/// `said`: what the program wrote.
pub fn add_with(kind: Kind, app: &str, reason: &str, said: &str) {
    let now = timer::uptime_ms();
    serial_println!("[INFORME] {} · {}: {}", kind.tag(), app, reason);
    {
        let mut l = LAST.lock();
        l.retain(|x| now < x.1 + 5 * 60_000);
        if l.iter().any(|x| x.0 == app) {
            return;
        }
        l.push((String::from(app), now));
    }
    let mut q = PENDING.lock();
    if q.len() < 5 {
        let mut d = tail(&orbyt_kernel::serial::boot_log());
        if !said.trim().is_empty() {
            d = format!("{}\n--- lo que dijo el programa ---\n{}", d, tail(said));
        }
        q.push_back(make(kind, app, reason, &d));
    }
}

fn make(kind: Kind, app: &str, reason: &str, details: &str) -> Report {
    Report { kind, app: clean(app), reason: clean(reason), details: clean(details), when: pocketbase::now_label() }
}

/// The last lines of a log.
fn tail(log: &str) -> String {
    let l: Vec<&str> = log.lines().rev().filter(|l| !l.trim().is_empty()).take(DETAIL_LINES).collect();
    l.into_iter().rev().collect::<Vec<_>>().join("\n")
}

/// Takes out what tells who somebody is: names of the user, the computer and the networks, mail
/// addresses, network addresses and what comes after `?` in the ones of pages.
pub fn clean(text: &str) -> String {
    let p = prefs::snapshot();
    let mut t = String::from(text);
    let home = fs::home_dir();
    let user = home.rsplit('/').next().unwrap_or("");
    let nets = orbyt_kernel::net::wifi::known_names();
    for (word, by) in [(p.user_name.as_str(), "[usuario]"), (user, "[usuario]"), (p.computer_name.as_str(), "[equipo]")]
        .into_iter()
        .chain(nets.iter().map(|n| (n.as_str(), "[red]")))
    {
        // "orbyt" is everybody's folder, and very short names are part of any word.
        if word.chars().count() >= 3 && !word.eq_ignore_ascii_case("orbyt") && !word.eq_ignore_ascii_case("orbytos") {
            t = t.replace(word, by);
        }
    }
    let one = |w: &str| -> String {
        let core = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let hex = |n: usize, sep: char| {
            let v: Vec<&str> = core.split(sep).collect();
            v.len() == n && v.iter().all(|x| !x.is_empty() && x.len() <= 2 && x.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        let ip = {
            let v: Vec<&str> = core.split([':', '/']).next().unwrap_or("").split('.').collect();
            v.len() == 4 && v.iter().all(|x| x.parse::<u8>().is_ok())
        };
        if hex(6, ':') || hex(6, '-') || ip {
            return w.replace(core, "[dirección]");
        }
        if let Some(at) = w.find('@') {
            if at > 0 && w[at..].contains('.') {
                return String::from("[correo]");
            }
        }
        if let (true, Some(q)) = (w.contains("://"), w.find('?')) {
            return format!("{}?…", &w[..q]);
        }
        String::from(w)
    };
    t.lines().map(|l| l.split(' ').map(one).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n")
}

/// The computer, without what makes it unique.
fn machine() -> String {
    let cpu = orbyt_kernel::io::cpu_info();
    let m = orbyt_kernel::memory::stats();
    format!(
        "{} · {} · {} núcleos · {} MB de memoria · {} min encendido",
        orbyt_kernel::version::full_name(),
        cpu.brand_str().trim(),
        orbyt_kernel::smp::cpus_online(),
        m.heap_total_bytes >> 20,
        timer::uptime_ms() / 60_000
    )
}

fn text_of(r: &Report, comment: &str, technical: bool) -> String {
    let mut t = format!("Fecha: {}\nTipo: {}\nApp: {}\nQué pasó: {}\n", r.when, r.kind.tag(), r.app, r.reason);
    if !comment.trim().is_empty() {
        t.push_str(&format!("Comentario: {}\n", clean(comment.trim())));
    }
    if technical {
        t.push_str(&format!("Equipo: {}\n\nÚltimos mensajes del sistema:\n{}\n", machine(), r.details));
    }
    t
}

/// A report as a file: the first line that is not `Clave: valor` ends the head.
fn keep(text: &str, waiting: bool) -> String {
    let dir = folder();
    let _ = fs::mkdir(&dir);
    let mut old: Vec<String> = fs::list_dir(&dir).unwrap_or_default().into_iter().filter(|e| !e.is_dir).map(|e| e.name).collect();
    old.sort();
    while old.len() >= KEEP {
        let _ = fs::remove(&format!("{}/{}", dir, old.remove(0)));
    }
    let d = orbyt_kernel::rtc::read_datetime();
    let stem = format!("Informe {:04}-{:02}-{:02} {:02}.{:02}.{:02}", d.year, d.month, d.day, d.hour, d.minute, d.second);
    let path = format!("{}/{}{}", dir, stem, if waiting { WAITING } else { ".txt" });
    let _ = fs::write_file(&path, text.as_bytes());
    persist::mark_dirty();
    path
}

fn send(text: &str) -> Result<(), String> {
    let of = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("").trim().to_string();
    let q = |s: &str| pocketbase::json_escape(s);
    let body = pocketbase::json_obj_raw(&[
        ("kind", q(&of("Tipo:"))),
        ("app", q(&of("App:"))),
        ("reason", q(&of("Qué pasó:"))),
        ("comment", q(&of("Comentario:"))),
        ("version", q(&orbyt_kernel::version::full_name())),
        ("details", q(&text.chars().take(18_000).collect::<String>())),
    ]);
    pocketbase::create_record(COLLECTION, &body).map(|_| ())
}

static SENDING: AtomicBool = AtomicBool::new(false);
static TRY_AT: AtomicU64 = AtomicU64::new(120_000);

/// Sends the ones that wait, on a thread. `tell`: the person has just asked for it.
fn send_waiting(tell: bool) {
    if SENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = thread::spawn("sys:informes", move || {
        let dir = folder();
        let list: Vec<String> = fs::list_dir(&dir).unwrap_or_default().into_iter().map(|e| e.name).filter(|n| n.ends_with(WAITING)).collect();
        let mut failed = None;
        for n in list {
            let from = format!("{}/{}", dir, n);
            let Ok(text) = fs::read_to_string(&from) else { continue };
            match send(&text) {
                Ok(()) => {
                    let _ = fs::write_file(&format!("{}/{}.txt", dir, n.trim_end_matches(WAITING)), text.as_bytes());
                    let _ = fs::remove(&from);
                    persist::mark_dirty();
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = &failed {
            serial_println!("[INFORME] no se ha podido enviar: {}", e);
        }
        if tell {
            let lang = prefs::language();
            let (title, body) = match failed {
                None => (
                    tr(lang, "Informe enviado", "Report sent", "Informe enviat"),
                    tr(lang, "Gracias: ayuda a que OrbytOS funcione mejor.", "Thank you: it helps make OrbytOS better.", "Gràcies: ajuda que OrbytOS funcioni millor."),
                ),
                Some(_) => (
                    tr(lang, "Informe guardado", "Report saved", "Informe desat"),
                    tr(
                        lang,
                        "Ahora no se puede enviar. Está en Documentos, Informes, y se volverá a intentar más tarde.",
                        "It can't be sent now. It is in Documents, Informes, and will be tried again later.",
                        "Ara no es pot enviar. És a Documents, Informes, i es tornarà a provar més tard.",
                    ),
                ),
            };
            notifications::push("system", "OrbytOS", title, body, NotifKind::Info);
        }
        SENDING.store(false, Ordering::Release);
    });
    if started.is_err() {
        SENDING.store(false, Ordering::Release);
    }
}

/// Once, when the desktop is up: whether the start before ended with OrbytOS itself stopped.
fn look_back() {
    let Some(log) = persist::previous_log() else { return };
    let at = log.rfind("[KERNEL PANIC]").or_else(|| log.rfind("[KERNEL EXCEPTION]"));
    let Some(at) = at else { return };
    let from = log[..at].char_indices().rev().filter(|c| c.1 == '\n').nth(DETAIL_LINES / 2).map_or(0, |c| c.0);
    let reason = log[at..].lines().next().unwrap_or("").trim();
    serial_println!("[INFORME] el arranque anterior terminó con un fallo: {}", reason);
    PENDING.lock().push_back(make(Kind::System, "OrbytOS", reason, &log[from..].lines().take(DETAIL_LINES).collect::<Vec<_>>().join("\n")));
}

/// Call from the desktop's loop: opens the dialog for what is waiting.
pub fn tick(open: &mut Option<Dialog>) -> bool {
    static BACK: AtomicBool = AtomicBool::new(false);
    let now = timer::uptime_ms();
    if now > 8_000 && !BACK.swap(true, Ordering::Relaxed) {
        // It reads the disk.
        let _ = thread::spawn("sys:informes0", look_back);
    }
    if now > TRY_AT.load(Ordering::Relaxed) {
        TRY_AT.store(now + 30 * 60_000, Ordering::Relaxed);
        send_waiting(false);
    }
    for (name, why, opened) in soli::take_failed() {
        add(if opened { Kind::Crash } else { Kind::NoOpen }, &name, &why);
    }
    static LOOK: AtomicU64 = AtomicU64::new(0);
    if now > LOOK.load(Ordering::Relaxed) {
        LOOK.store(now + 700, Ordering::Relaxed);
        crate::winapps::tick(now);
        crate::hora::tick(now);
        for (name, why, opened, said) in wsoli::take_failed() {
            add_with(if opened { Kind::Crash } else { Kind::NoOpen }, &name, &why, &said);
        }
    }
    if open.is_some() {
        return false;
    }
    let Some(r) = PENDING.lock().pop_front() else { return false };
    *open = Some(Dialog::new(r));
    true
}

// ───────────────────────── The dialog ─────────────────────────

pub struct Dialog {
    report: Report,
    comment: String,
    technical: bool,
    /// Shows what goes, from this line on.
    look: Option<usize>,
    /// "Enviar" was pressed with nothing written.
    missing: bool,
}

/// Whether the dialog goes on.
pub enum After {
    Stay,
    Close,
}

struct Places {
    card: Rect,
    title: Vec<String>,
    body: Vec<String>,
    input: Rect,
    check: Rect,
    see: Rect,
    box_: Option<Rect>,
    no: Rect,
    yes: Rect,
}

const W: i32 = 500;

fn wrap(text: &str, style: FontStyle, max_w: i32) -> Vec<String> {
    let mut lines = Vec::new();
    for l in text.lines() {
        let mut cur = String::new();
        for word in l.split(' ') {
            let cand = if cur.is_empty() { String::from(word) } else { format!("{} {}", cur, word) };
            if measure_text(&cand, style).0 > max_w && !cur.is_empty() {
                lines.push(core::mem::replace(&mut cur, String::from(word)));
            } else {
                cur = cand;
            }
        }
        lines.push(cur);
    }
    lines
}

impl Dialog {
    fn new(report: Report) -> Self {
        Self { report, comment: String::new(), technical: true, look: None, missing: false }
    }

    /// The person wants to tell something.
    pub fn person(app: &str) -> Self {
        let r = make(Kind::Person, if app.is_empty() { "OrbytOS" } else { app }, "Lo cuenta la persona", &tail(&orbyt_kernel::serial::boot_log()));
        Self::new(r)
    }

    fn words(&self) -> (String, String) {
        let lang = prefs::language();
        let a = &self.report.app;
        let ask = tr(
            lang,
            "¿Quieres enviar un informe para que se arregle? Tus archivos no se incluyen.",
            "Do you want to send a report so it gets fixed? Your files are not included.",
            "Vols enviar un informe perquè s'arregli? Els teus fitxers no s'hi inclouen.",
        );
        let title = match self.report.kind {
            Kind::Crash => format!("«{}» {}", a, tr(lang, "se ha cerrado por un fallo", "closed unexpectedly", "s'ha tancat per una fallada")),
            Kind::Hang => format!("«{}» {}", a, tr(lang, "dejó de responder", "stopped responding", "ha deixat de respondre")),
            Kind::NoOpen => format!("«{}» {}", a, tr(lang, "no se ha podido abrir", "could not be opened", "no s'ha pogut obrir")),
            Kind::System => String::from(tr(lang, "OrbytOS se paró la última vez", "OrbytOS stopped last time", "OrbytOS es va aturar l'última vegada")),
            Kind::Person => String::from(tr(lang, "Informar de un problema", "Report a problem", "Informa d'un problema")),
        };
        let body = match self.report.kind {
            Kind::Person => String::from(tr(
                lang,
                "Cuenta qué ha salido mal: qué hacías y qué esperabas que pasara.",
                "Tell what went wrong: what you were doing and what you expected.",
                "Explica què ha anat malament: què feies i què esperaves que passés.",
            )),
            // Why it did not open is something the person can often solve.
            Kind::NoOpen => {
                let why = &self.report.reason;
                let tip = if why.contains("le falta") {
                    tr(lang, " Suele venir en su misma carpeta: descomprime el programa entero antes de abrirlo.", " It usually comes in its own folder: extract the whole program before opening it.", " Sol venir a la seva mateixa carpeta: descomprimeix el programa sencer abans d'obrir-lo.")
                } else {
                    ""
                };
                format!("{}: {}.{}\n{}", tr(lang, "Motivo", "Reason", "Motiu"), why.trim_end_matches('.'), tip, ask)
            }
            _ => String::from(ask),
        };
        (title, body)
    }

    fn places(&self, w: usize, h: usize) -> Places {
        let (t, b) = self.words();
        let inner = W - 48;
        let title = wrap(&t, FontStyle::Ui14Bold, inner);
        let mut body = wrap(&b, FontStyle::Ui12, inner);
        body.truncate(6);
        let head = 22 + title.len() as i32 * 20 + 6 + body.len() as i32 * 18 + 12;
        let see_h = if self.look.is_some() { 190 } else { 0 };
        let ph = head + 34 + 14 + 24 + see_h + 18 + 32 + 20;
        let x = (w as i32 - W) / 2;
        let y = ((h as i32 - ph) / 2 - 20).max(36);
        let input = Rect::new(x + 24, y + head, inner, 34);
        let check = Rect::new(x + 24, input.bottom() + 14, 250, 24);
        let see = Rect::new(x + W - 24 - 160, check.y, 160, 24);
        let box_ = self.look.map(|_| Rect::new(x + 24, check.bottom() + 8, inner, see_h - 8));
        let by = y + ph - 20 - 32;
        let yes = Rect::new(x + W - 24 - 130, by, 130, 32);
        Places { card: Rect::new(x, y, W, ph), title, body, input, check, see, box_, no: Rect::new(yes.x - 10 - 120, by, 120, 32), yes }
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32, blink: bool) {
        let (w, h) = (canvas.width, canvas.height);
        let p = self.places(w, h);
        let lang = prefs::language();
        canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, 90));
        draw_soft_shadow(canvas, p.card.x, p.card.y, p.card.w, p.card.h, 16, 28, 90);
        fill_rounded_rect(canvas, p.card.x, p.card.y, p.card.w, p.card.h, 16, theme.surface_elevated);
        stroke_rounded_rect(canvas, p.card.x, p.card.y, p.card.w, p.card.h, 16, theme.window_border);
        let (x, mut y) = (p.card.x + 24, p.card.y + 22);
        for l in &p.title {
            draw_text(canvas, x, y, l, FontStyle::Ui14Bold, theme.text_primary);
            y += 20;
        }
        y += 6;
        for l in &p.body {
            draw_text(canvas, x, y, l, FontStyle::Ui12, theme.text_secondary);
            y += 18;
        }
        let hint = match self.report.kind {
            _ if self.missing => tr(lang, "Escribe qué ha pasado para poder enviarlo", "Write what happened so it can be sent", "Escriu què ha passat per poder enviar-lo"),
            Kind::Person => tr(lang, "¿Qué ha pasado?", "What happened?", "Què ha passat?"),
            _ => tr(lang, "¿Qué estabas haciendo? (opcional)", "What were you doing? (optional)", "Què feies? (opcional)"),
        };
        // The end of a long text is what is being written.
        let mut shown = self.comment.as_str();
        while measure_text(shown, FontStyle::Ui14).0 > p.input.w - 30 {
            shown = &shown[shown.chars().next().map_or(1, |c| c.len_utf8())..];
        }
        widgets::draw_input(canvas, p.input, shown, hint, true, blink, false, theme);

        let c = Rect::new(p.check.x, p.check.y + 3, 18, 18);
        fill_rounded_rect(canvas, c.x, c.y, c.w, c.h, 5, if self.technical { theme.accent } else { theme.surface_hover });
        if self.technical {
            for (a, b, n) in [(4, 9, 4), (7, 11, 7)] {
                for i in 0..n {
                    let (px, py) = if n == 4 { (a + i, b + i) } else { (a + i, b - i) };
                    canvas.fill_rect(c.x + px, c.y + py, 2, 2, Color::WHITE);
                }
            }
        } else {
            stroke_rounded_rect(canvas, c.x, c.y, c.w, c.h, 5, theme.divider);
        }
        draw_text(canvas, c.right() + 8, p.check.y + 4, tr(lang, "Incluir datos técnicos", "Include technical data", "Inclou dades tècniques"), FontStyle::Ui12, theme.text_primary);
        let see = if self.look.is_some() { tr(lang, "Ocultar", "Hide", "Amaga") } else { tr(lang, "Ver qué se envía", "See what is sent", "Mostra què s'envia") };
        let sw = measure_text(see, FontStyle::Ui12).0;
        draw_text(canvas, p.see.right() - sw, p.see.y + 4, see, FontStyle::Ui12, theme.accent);

        if let (Some(b), Some(from)) = (p.box_, self.look) {
            fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 8, theme.window_bg);
            stroke_rounded_rect(canvas, b.x, b.y, b.w, b.h, 8, theme.divider);
            let text = text_of(&self.report, &self.comment, self.technical);
            for (i, l) in wrap(&text, FontStyle::Ui12, b.w - 24).iter().skip(from).take((b.h - 14) as usize / 16).enumerate() {
                draw_text_clipped(canvas, b.x + 12, b.y + 8 + i as i32 * 16, b.w - 24, l, FontStyle::Ui12, theme.text_secondary);
            }
        }
        let no = if self.report.kind == Kind::Person { tr(lang, "Cancelar", "Cancel", "Cancel·la") } else { tr(lang, "No enviar", "Don't send", "No l'enviïs") };
        widgets::draw_button(canvas, p.no, no, ButtonStyle::Secondary, p.no.contains(mx, my), theme);
        widgets::draw_button(canvas, p.yes, tr(lang, "Enviar", "Send", "Envia"), ButtonStyle::Primary, p.yes.contains(mx, my), theme);
    }

    fn done(&mut self, send: bool) -> After {
        if send && self.report.kind == Kind::Person && self.comment.trim().is_empty() {
            self.missing = true;
            return After::Stay;
        }
        // Not sent, it stays on this computer all the same (but not something never written).
        if send || self.report.kind != Kind::Person {
            keep(&text_of(&self.report, &self.comment, self.technical), send);
        }
        if send {
            serial_println!("[INFORME] se envía: {} · {}", self.report.kind.tag(), self.report.app);
            pocketbase::reset_backoff();
            send_waiting(true);
        }
        After::Close
    }

    pub fn on_mouse_down(&mut self, w: usize, h: usize, mx: i32, my: i32) -> After {
        let p = self.places(w, h);
        if p.yes.contains(mx, my) {
            return self.done(true);
        }
        if p.no.contains(mx, my) {
            return self.done(false);
        }
        if p.check.contains(mx, my) {
            self.technical = !self.technical;
            self.look = self.look.map(|_| 0);
        } else if p.see.contains(mx, my) {
            self.look = if self.look.is_some() { None } else { Some(0) };
        }
        After::Stay
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if let Some(from) = self.look.as_mut() {
            let n = wrap(&text_of(&self.report, &self.comment, self.technical), FontStyle::Ui12, W - 72).len();
            *from = (*from as i32 - delta * 3).clamp(0, (n as i32 - 8).max(0)) as usize;
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> After {
        if !k.pressed {
            return After::Stay;
        }
        match k.code {
            KeyCode::Escape => return self.done(false),
            KeyCode::Enter => return self.done(true),
            KeyCode::Backspace => {
                self.comment.pop();
            }
            KeyCode::Char(c) if !k.ctrl && !c.is_control() && self.comment.chars().count() < 500 => {
                self.comment.push(c);
                self.missing = false;
            }
            _ => {}
        }
        After::Stay
    }
}

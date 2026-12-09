//! RionAI — asistente de chat compacto anclado en la barra de menú.
//!
//! El botón (icono de chat) vive en la barra de menú y abre un pequeño panel flotante.
//! Las preguntas y la vinculación de dispositivo se envían directamente por HTTPS
//! (`https://www.rionai.xyz`) mediante la pila de red nativa de OrbytOS (DNS + TCP + TLS 1.3),
//! manteniendo la conversación por sesión en memoria del kernel.
//! Si no hay red o el servidor no responde, RionAI contesta en modo local con lo que sabe del sistema.
//!
//! Se puede ocultar desde la Terminal con `rion toolbar off` (y volver con `rion toolbar on`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{rtc, timer};

use crate::i18n;
use crate::json::{self, Json};
use crate::menubar::MENUBAR_H;
use crate::prefs;
use crate::rion_actions::RionAction;
use crate::theme::Theme;

pub fn button_rect(screen_w: i32) -> Rect {
    let p = prefs::snapshot();
    let (_, _, _, search_cx, _) = crate::menubar::MenuBar::right_positions(screen_w, &p);
    let cx = search_cx - 26;
    Rect::new(cx - 13, 3, 26, 22)
}

const PANEL_W: i32 = 340;
const PANEL_H: i32 = 430;
const HEADER_H: i32 = 40;
const INPUT_H: i32 = 32;
const PAD: i32 = 10;
const LINE_H: i32 = 17;
const MAX_INPUT: usize = 280;
const MAX_MESSAGES: usize = 40;

struct Message {
    from_user: bool,
    text: String,
}

pub struct RionChat {
    pub open: bool,
    input: String,
    messages: Vec<Message>,
    pending: Option<String>,
    /// Pixels scrolled up from the bottom of the conversation.
    scroll: i32,
    session_id: u64,
    /// Actions RionAI asked for, waiting for the desktop to run them.
    actions: Vec<RionAction>,
}

pub fn panel_rect(screen_w: i32) -> Rect {
    let br = button_rect(screen_w);
    let x = (br.right() - PANEL_W).clamp(8, (screen_w - PANEL_W - 8).max(8));
    Rect::new(x, MENUBAR_H + 6, PANEL_W, PANEL_H)
}

/// Whether the RionAI button is shown in the right menu-bar tray beside Spotlight.
pub fn toolbar_enabled() -> bool {
    prefs::rion_toolbar()
}

/// Horizontal offset for left-side menus (0 now that RionAI lives on the right).
pub fn menubar_offset() -> i32 {
    0
}

impl RionChat {
    pub fn new() -> Self {
        Self {
            open: false,
            input: String::new(),
            messages: Vec::new(),
            pending: None,
            scroll: 0,
            session_id: timer::ticks() ^ 0x5249_4F4E,
            actions: Vec::new(),
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.scroll = 0;
        }
    }

    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    fn reset(&mut self) {
        if self.pending.is_some() {
            return;
        }
        self.messages.clear();
        self.input.clear();
        self.scroll = 0;
        clear_session(self.session_id);
        self.session_id = self.session_id.wrapping_mul(6364136223846793005).wrapping_add(timer::ticks());
    }

    fn submit(&mut self) {
        let q = String::from(self.input.trim());
        if q.is_empty() || self.pending.is_some() {
            return;
        }
        self.input.clear();
        self.push(true, q.clone());
        self.pending = Some(q);
        self.scroll = 0;
    }

    fn push(&mut self, from_user: bool, text: String) {
        self.messages.push(Message { from_user, text });
        if self.messages.len() > MAX_MESSAGES {
            let extra = self.messages.len() - MAX_MESSAGES;
            self.messages.drain(0..extra);
        }
    }

    /// Runs the queued request (blocking). Call it after the "thinking" frame has been presented.
    pub fn run_pending(&mut self) -> bool {
        let Some(q) = self.pending.take() else {
            return false;
        };
        // Sin vincular, las órdenes sencillas se hacen igualmente con el analizador local.
        let offline_acts = if is_linked() { Vec::new() } else { crate::rion_actions::local_intents(&q) };
        let (mut text, mut acts) = if offline_acts.is_empty() {
            let answer = ask(self.session_id, &q);
            crate::rion_actions::parse_reply(&answer)
        } else {
            (String::from("Hecho:"), offline_acts)
        };
        if acts.is_empty() {
            acts = crate::rion_actions::local_intents(&q);
        }
        let mut notes: Vec<String> = Vec::new();
        let mut ready = Vec::new();
        for a in acts {
            match a {
                RionAction::CreateApp { name, desc, .. } => {
                    if !crate::apps::craft::is_installed() {
                        notes.push(String::from("• Craft no está instalado: instálalo desde Dolphin (craft.orp) y vuelve a pedírmelo."));
                        continue;
                    }
                    let prompt = if desc.trim().is_empty() { format!("Crea una app llamada {}", name) } else { desc.clone() };
                    let (reply, code) = ask_craft(self.session_id ^ 0xC2AF7, &prompt, "");
                    if code.is_none() && !reply.is_empty() {
                        notes.push(reply);
                    }
                    ready.push(RionAction::CreateApp { name, desc, code });
                }
                RionAction::Download(u) if !crate::apps::dolphin::is_installed() => {
                    notes.push(format!("• Dolphin no está instalado, no puedo descargar {}.", u));
                }
                other => ready.push(other),
            }
        }
        for a in &ready {
            notes.push(a.describe());
        }
        if !notes.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&notes.join("\n"));
        }
        if text.trim().is_empty() {
            text = String::from("Hecho.");
        }
        self.actions.extend(ready);
        self.push(false, text);
        self.scroll = 0;
        true
    }

    /// Actions produced by the last answer (run them on the desktop).
    pub fn take_actions(&mut self) -> Vec<RionAction> {
        core::mem::take(&mut self.actions)
    }

    /// Opens the panel and asks RionAI `q` right away (used by Craft's AI tab).
    pub fn ask_now(&mut self, q: &str) {
        self.open = true;
        self.input = String::from(q);
        self.submit();
    }

    // ---------------------------------------------------------------- input

    /// Returns true when the click was consumed by RionAI.
    pub fn on_mouse_down(&mut self, screen_w: i32, mx: i32, my: i32) -> bool {
        if !toolbar_enabled() {
            self.open = false;
            return false;
        }
        if button_rect(screen_w).contains(mx, my) {
            self.toggle();
            return true;
        }
        if !self.open {
            return false;
        }
        let r = panel_rect(screen_w);
        if !r.contains(mx, my) {
            // Click outside: dismiss like a popover, and let the click reach the desktop.
            self.open = false;
            return false;
        }
        if close_btn(r).contains(mx, my) {
            self.open = false;
        } else if reset_btn(r).contains(mx, my) {
            self.reset();
        } else if send_btn(r).contains(mx, my) {
            self.submit();
        }
        true
    }

    pub fn on_scroll(&mut self, screen_w: i32, mx: i32, my: i32, delta: i32) -> bool {
        if !self.open || !panel_rect(screen_w).contains(mx, my) {
            return false;
        }
        // PS/2 wheel: positive = scroll up (see older content)
        self.scroll = (self.scroll + delta * LINE_H * 3).max(0);
        true
    }

    pub fn on_key(&mut self, ke: KeyEvent) {
        if !ke.pressed {
            return;
        }
        if ke.ctrl {
            match ke.code {
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if !self.input.is_empty() {
                        crate::clipboard::set_text(&self.input);
                    } else if let Some(last) = self.messages.iter().rev().find(|m| !m.from_user) {
                        crate::clipboard::set_text(&last.text);
                    }
                    return;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if !self.input.is_empty() {
                        crate::clipboard::set_text(&self.input);
                        self.input.clear();
                    }
                    return;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    let clip = crate::clipboard::get_text();
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        if self.input.chars().count() >= MAX_INPUT {
                            break;
                        }
                        self.input.push(ch);
                    }
                    return;
                }
                _ => {}
            }
        }
        match ke.code {
            KeyCode::Escape => self.open = false,
            KeyCode::Enter => self.submit(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::PageUp | KeyCode::Up => self.scroll += LINE_H * 4,
            KeyCode::PageDown | KeyCode::Down => self.scroll = (self.scroll - LINE_H * 4).max(0),
            KeyCode::Char(c) if !ke.ctrl && !ke.alt && !c.is_control() => {
                if self.input.chars().count() < MAX_INPUT {
                    self.input.push(c);
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- render

    /// Draws the chat button into the (already rendered) menu bar.
    pub fn render_button(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
        if !toolbar_enabled() {
            return;
        }
        let b = button_rect(canvas.width as i32);
        if self.open {
            fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 5, theme.accent.with_alpha(75));
        } else if b.contains(mx, my) {
            fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 5, theme.surface_hover.with_alpha(160));
        }
        draw_chat_icon(canvas, b.x + b.w / 2, b.y + b.h / 2, theme.text_primary, self.is_busy());
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, blink_on: bool) {
        if !self.open || !toolbar_enabled() {
            return;
        }
        let lang = prefs::language();
        let r = panel_rect(canvas.width as i32);
        draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 14, 18, 90);
        canvas.blur_rect_fast(r.x, r.y, r.w, r.h);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, theme.menu_bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, theme.window_border);

        // Header: avatar + title + status, reset & close buttons
        let hy = r.y;
        fill_circle_aa(canvas, r.x + 24, hy + 20, 12, theme.accent);
        draw_spark(canvas, r.x + 24, hy + 20, Color::WHITE);
        draw_text(canvas, r.x + 44, hy + 6, "RionAI", FontStyle::Ui14Bold, theme.text_primary);
        let status = if self.is_busy() {
            i18n::tr(lang, "Pensando...", "Thinking...", "Pensant...")
        } else {
            i18n::tr(lang, "Asistente de OrbytOS", "OrbytOS assistant", "Assistent d'OrbytOS")
        };
        draw_text(canvas, r.x + 44, hy + 22, status, FontStyle::Ui12, theme.text_secondary);

        let rb = reset_btn(r);
        fill_rounded_rect(canvas, rb.x, rb.y, rb.w, rb.h, 6, theme.surface_elevated);
        let rl = i18n::tr(lang, "Nuevo", "New", "Nou");
        let rw = measure_text(rl, FontStyle::Ui12).0;
        draw_text(canvas, rb.x + (rb.w - rw) / 2, rb.y + 4, rl, FontStyle::Ui12, theme.text_primary);

        let cb = close_btn(r);
        fill_rounded_rect(canvas, cb.x, cb.y, cb.w, cb.h, 6, theme.surface_elevated);
        let ccx = cb.x + cb.w / 2;
        let ccy = cb.y + cb.h / 2;
        orbyt_gfx::shapes::draw_line_aa(canvas, ccx - 4, ccy - 4, ccx + 4, ccy + 4, 24, theme.text_primary);
        orbyt_gfx::shapes::draw_line_aa(canvas, ccx + 4, ccy - 4, ccx - 4, ccy + 4, 24, theme.text_primary);

        canvas.fill_rect(r.x + 1, r.y + HEADER_H, r.w - 2, 1, theme.divider);

        // Conversation area
        let area = Rect::new(r.x + PAD, r.y + HEADER_H + 6, r.w - PAD * 2, r.h - HEADER_H - INPUT_H - 24);
        self.render_messages(canvas, theme, area, lang);

        // Input field
        let ir = input_rect(r);
        fill_rounded_rect(canvas, ir.x, ir.y, ir.w, ir.h, 9, theme.surface_elevated);
        stroke_rounded_rect(canvas, ir.x, ir.y, ir.w, ir.h, 9, theme.accent.with_alpha(140));
        let text_max_w = ir.w - 20;
        if self.input.is_empty() {
            let ph = i18n::tr(lang, "Pregunta a RionAI...", "Ask RionAI...", "Pregunta a RionAI...");
            draw_text(canvas, ir.x + 10, ir.y + 8, ph, FontStyle::Ui12, theme.text_muted);
            if blink_on && !self.is_busy() {
                canvas.fill_rect(ir.x + 9, ir.y + 8, 1, 15, theme.accent);
            }
        } else {
            let shown = tail_fitting(&self.input, text_max_w, FontStyle::Ui12);
            draw_text(canvas, ir.x + 10, ir.y + 8, shown, FontStyle::Ui12, theme.text_primary);
            if blink_on && !self.is_busy() {
                let cw = measure_text(shown, FontStyle::Ui12).0;
                canvas.fill_rect(ir.x + 11 + cw, ir.y + 8, 1, 15, theme.accent);
            }
        }

        let sb = send_btn(r);
        let can_send = !self.input.trim().is_empty() && !self.is_busy();
        fill_circle_aa(canvas, sb.x + sb.w / 2, sb.y + sb.h / 2, sb.w / 2, if can_send { theme.accent } else { theme.divider });
        let scx = sb.x + sb.w / 2;
        let scy = sb.y + sb.h / 2;
        orbyt_gfx::shapes::draw_line_aa(canvas, scx, scy + 6, scx, scy - 5, 32, Color::WHITE);
        orbyt_gfx::shapes::draw_line_aa(canvas, scx - 5, scy, scx, scy - 5, 32, Color::WHITE);
        orbyt_gfx::shapes::draw_line_aa(canvas, scx + 5, scy, scx, scy - 5, 32, Color::WHITE);
    }

    fn render_messages(&self, canvas: &mut Canvas, theme: &Theme, area: Rect, lang: i18n::Language) {
        let bubble_max = area.w - 46;
        let style = FontStyle::Ui12;

        // Layout every bubble bottom-up so the newest message sits at the bottom.
        let mut items: Vec<(bool, Vec<String>, i32)> = Vec::new();
        if self.messages.is_empty() {
            let hello = i18n::tr(
                lang,
                "¡Hola! Soy RionAI. Pregúntame lo que quieras sobre OrbytOS o cualquier otra cosa.",
                "Hi! I'm RionAI. Ask me anything about OrbytOS or anything else.",
                "Hola! Sóc RionAI. Pregunta'm el que vulguis sobre OrbytOS o qualsevol altra cosa.",
            );
            let lines = wrap_text(hello, bubble_max - 20, style);
            let bw = lines.iter().map(|l| measure_text(l, style).0).max().unwrap_or(0) + 20;
            items.push((false, lines, bw));
        }
        for m in &self.messages {
            let lines = wrap_text(&m.text, bubble_max - 20, style);
            let bw = lines.iter().map(|l| measure_text(l, style).0).max().unwrap_or(0) + 20;
            items.push((m.from_user, lines, bw));
        }
        if self.is_busy() {
            items.push((false, alloc::vec![String::from("· · ·")], 52));
        }

        let gap = 8;
        let total_h: i32 = items.iter().map(|(_, l, _)| l.len() as i32 * LINE_H + 12 + gap).sum();
        let max_scroll = (total_h - area.h).max(0);
        let scroll = self.scroll.min(max_scroll);

        canvas.push_clip(area);
        let mut y = area.bottom() - total_h + scroll;
        for (from_user, lines, bw) in &items {
            let bh = lines.len() as i32 * LINE_H + 12;
            if y + bh >= area.y && y <= area.bottom() {
                let bx = if *from_user { area.right() - bw } else { area.x };
                let (bg, fg) = if *from_user {
                    (theme.accent, Color::WHITE)
                } else {
                    (theme.surface_elevated, theme.text_primary)
                };
                fill_rounded_rect(canvas, bx, y, *bw, bh, 10, bg);
                if !*from_user {
                    stroke_rounded_rect(canvas, bx, y, *bw, bh, 10, theme.divider);
                }
                let mut ly = y + 6;
                for l in lines {
                    draw_text(canvas, bx + 10, ly, l, style, fg);
                    ly += LINE_H;
                }
            }
            y += bh + gap;
        }
        canvas.pop_clip();

        if max_scroll > 0 && scroll < max_scroll {
            // Fade hint at the top when there is older content above.
            canvas.fill_rect_alpha(area.x, area.y, area.w, 2, theme.accent.with_alpha(90));
        }
    }
}

// -------------------------------------------------------------------- geometry

fn close_btn(r: Rect) -> Rect {
    Rect::new(r.right() - 34, r.y + 9, 24, 22)
}

fn reset_btn(r: Rect) -> Rect {
    Rect::new(r.right() - 92, r.y + 9, 52, 22)
}

fn input_rect(r: Rect) -> Rect {
    Rect::new(r.x + PAD, r.bottom() - INPUT_H - PAD, r.w - PAD * 2 - 38, INPUT_H)
}

fn send_btn(r: Rect) -> Rect {
    Rect::new(r.right() - PAD - 32, r.bottom() - INPUT_H - PAD, 32, 32)
}

// -------------------------------------------------------------------- drawing helpers

fn draw_chat_icon(canvas: &mut Canvas, cx: i32, cy: i32, color: Color, busy: bool) {
    // Speech bubble outline with a tail and three dots inside.
    stroke_rounded_rect(canvas, cx - 9, cy - 7, 18, 12, 4, color);
    stroke_rounded_rect(canvas, cx - 8, cy - 6, 16, 10, 3, color.with_alpha(120));
    orbyt_gfx::shapes::draw_line_aa(canvas, cx - 5, cy + 5, cx - 7, cy + 9, 24, color);
    orbyt_gfx::shapes::draw_line_aa(canvas, cx - 7, cy + 9, cx - 1, cy + 5, 24, color);
    let phase = if busy { ((timer::ticks() / 40) % 3) as i32 } else { -1 };
    for i in 0..3 {
        let a = if phase == i { 255 } else if busy { 120 } else { 255 };
        fill_circle_aa(canvas, cx - 4 + i * 4, cy - 1, 1, color.with_alpha(a));
    }
}

fn draw_spark(canvas: &mut Canvas, cx: i32, cy: i32, color: Color) {
    orbyt_gfx::shapes::draw_line_aa(canvas, cx, cy - 7, cx, cy + 7, 28, color);
    orbyt_gfx::shapes::draw_line_aa(canvas, cx - 7, cy, cx + 7, cy, 28, color);
    orbyt_gfx::shapes::draw_line_aa(canvas, cx - 4, cy - 4, cx + 4, cy + 4, 18, color);
    orbyt_gfx::shapes::draw_line_aa(canvas, cx + 4, cy - 4, cx - 4, cy + 4, 18, color);
}

/// Greedy word wrap; very long words are split by characters.
fn wrap_text(text: &str, max_w: i32, style: FontStyle) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() {
                String::from(word)
            } else {
                format!("{} {}", line, word)
            };
            if measure_text(&candidate, style).0 <= max_w {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(core::mem::take(&mut line));
            }
            // Word alone may still be too wide: hard-split it.
            for ch in word.chars() {
                line.push(ch);
                if measure_text(&line, style).0 > max_w {
                    line.pop();
                    out.push(core::mem::take(&mut line));
                    line.push(ch);
                }
            }
        }
        out.push(line);
    }
    while out.len() > 1 && out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out
}

/// Longest suffix of `s` that fits in `max_w` pixels (keeps the caret visible while typing).
fn tail_fitting(s: &str, max_w: i32, style: FontStyle) -> &str {
    let mut start = 0;
    for (i, _) in s.char_indices() {
        if measure_text(&s[i..], style).0 <= max_w {
            start = i;
            break;
        }
        start = s.len();
    }
    &s[start..]
}

// -------------------------------------------------------------------- backend

const RION_API_URL: &str = "https://www.rionai.xyz/api/v1/rion";
const RION_AUTH_URL: &str = "https://www.rionai.xyz/api/auth";
const RION_LINK_PAGE: &str = "rionai.xyz/orbytos";
const RION_MODEL: &str = "rionbolt-a8";
const RION_USER_AGENT: &str = "Mozilla/5.0 (OrbytOS 1.0; x86_64) RionAI/1.0";
const RION_MAX_TURNS: usize = 12;
const RION_MAX_SESSIONS: usize = 8;
const RION_EXTRA_GLYPHS: &str = "áéíóúñüàèòçïÁÉÍÓÚÑÜÀÈÒÇÏ·¿¡°×÷—•←→−…";

const RION_SYSTEM: &str = concat!(
    "Estás integrado en OrbytOS, un sistema operativo bare-metal x86_64 escrito desde cero en Rust ",
    "(arranque UEFI, kernel propio, gestor de ventanas propio y apps como Explorer, Orbit, Terminal, ",
    "Notas, Calculadora y Ajustes). Vives en un panel de chat pequeño arriba a la derecha de la pantalla: ",
    "responde breve (pocas frases), solo texto plano, sin Markdown, sin emojis y sin tablas. ",
    "Idioma preferido del usuario: {lang}. El botón del chat se oculta desde la Terminal con ",
    "'rion toolbar off' y se vuelve a mostrar con 'rion toolbar on'.\n",
    "PUEDES HACER ACCIONES EN ORBYTOS. Cuando el usuario te pida hacer algo en el ordenador, ",
    "respóndele en una frase corta y añade al final una línea por acción, exactamente con este formato ",
    "(sin comillas, sin Markdown, una por línea):\n",
    ">>ACCION abrir_app | <Notas|Craft|Dolphin|Orbit|Terminal|Explorer|Fotos|Audiox|LookIn|Phone Mirroring|Calendario|Reloj|Tareas|Calculadora|Ajustes>\n",
    ">>ACCION escribir_nota | <título corto> | <texto completo de la nota; escribe la secuencia \\n para cada salto de línea>\n",
    ">>ACCION crear_app | <nombre de la app> | <descripción detallada de qué debe hacer y cómo es su interfaz>\n",
    ">>ACCION descargar | <URL completa a descargar con Dolphin>\n",
    ">>ACCION abrir_url | <URL completa para abrir en el navegador Orbit>\n",
    ">>ACCION buscar | <texto a buscar en Google desde Orbit>\n",
    ">>ACCION fondo | <ruta de una imagen para el fondo de pantalla>\n",
    "Las apps de Craft las creas TÚ con crear_app (Craft no tiene IA propia). Escribir una nota ya abre Notas, ",
    "no añadas abrir_app además. No inventes URLs de descarga: usa solo las que te dé el usuario. ",
    "Si el usuario solo pregunta algo, responde sin acciones."
);

const RION_CRAFT_SYSTEM: &str = r##"Eres el asistente de desarrollo de Craft Studio en OrbytOS. Tu trabajo es generar código válido de OrbytScript (.orb) que funcione directamente en el intérprete de OrbytOS.
Sintaxis de OrbytScript:
- Estado reactivo global: state nombre = valor (enteros, strings, bool, listas [a, b]).
- Funciones: fn mi_fn(a, b) { let x = a + b; return x }
- UI declarativa: ui { vstack { ... } }
- Contenedores: vstack { }, hstack(gap) { }, grid(cols, gap) { }, card("Título") { }, scroll { }
- Controles: title(".."), text(".."), muted(".."), badge("..", "green"|"amber"|"red"), stat("Etiqueta", valor), color_box("#hex", altura), divider, spacer(px), progress(0..100), input(estado, "placeholder"), textarea(estado, "placeholder", alto), tabs(estado, "Tab1", "Tab2"), toggle(estado, "etiqueta"), slider(estado, min, max), button("Texto", "primary"|"danger") { ... }, list_item("Título", "Subtítulo") { ... }, camera_view(alto), mic_meter, image(ruta, tam).
- Flujo UI: if cond { ... } else { ... }, for item in lista { ... }.
- Builtins: len(x), str(x), int(x), contains(s, sub), upper(s), lower(s), trim(s), log(msg), toast(msg).
- Módulos y Kits:
  * SaveKit: almacenamiento privado en /Users/orbyt/.appdata/<app>/ SIN permisos salvo archivos .orp.
    SaveKit.save(nombre, txt), SaveKit.load(nombre), SaveKit.append(nombre, txt), SaveKit.set(k, v), SaveKit.get(k, def), SaveKit.list(), SaveKit.delete(nombre), SaveKit.exists(nombre), SaveKit.dir().
  * EditKit: edición y creación directa de archivos reales SIN FileKit (pide permiso persistente 1 vez).
    EditKit.write(ruta, txt), EditKit.append(ruta, txt), EditKit.replace(ruta, viejo, nuevo), EditKit.read(ruta), EditKit.mkdir(ruta), EditKit.delete(ruta), EditKit.exists(ruta), EditKit.list(dir), EditKit.allowed().
  * AppInstallKit: instala apps .orp mostrando diálogo seguro '¿Quiere instalar esta app?' al usuario.
    AppInstallKit.install(id_o_ruta_o_url), AppInstallKit.installed(id), AppInstallKit.last_status(), AppInstallKit.last_app().
  * AudioxKit: reproduce archivos .mp3/.wav o abre el reproductor Audiox.
    AudioxKit.play(ruta_o_url), AudioxKit.open(ruta), AudioxKit.open_player(), AudioxKit.pause(), AudioxKit.resume(), AudioxKit.toggle(), AudioxKit.stop(), AudioxKit.seek(ms), AudioxKit.set_volume(0..100), AudioxKit.volume(), AudioxKit.set_loop(bool), AudioxKit.tone(hz, ms), AudioxKit.playing(), AudioxKit.track().
  * AppInfoKit: indica si la app está minimizada, abierta en pantalla o con foco actual del usuario.
    AppInfoKit.minimized(), AppInfoKit.open(), AppInfoKit.visible(), AppInfoKit.focused(), AppInfoKit.maximized(), AppInfoKit.state(), AppInfoKit.minimized_count(), AppInfoKit.focus_count().
  * AccountKit: "Continuar con OrbytAccount" (como Iniciar sesión con Apple). La app se crea una cuenta con la OrbytAccount del sistema sin contraseñas ni formularios.
    AccountKit.signin(estado, "motivo") abre la hoja del sistema y pone estado=true si el usuario acepta (la 2ª vez entra solo). AccountKit.signed_in(), AccountKit.available() (hay cuenta en el sistema), AccountKit.id() (ID privado y estable solo para esta app: úsalo como clave en SaveKit), AccountKit.name(), AccountKit.first_name(), AccountKit.email() (vacío si el usuario lo oculta), AccountKit.initial(), AccountKit.since(), AccountKit.signout().
  * Otros Kits: FileKit.pick(estado, ".txt"), CameraKit.start(), CameraKit.capture(ruta), MicroKit.start(), MicroKit.record(ruta), JavaKit.eval(js), ClipboardKit.copy(txt), ClipboardKit.paste(), ControlKit.volume(), ControlKit.set_volume(v), ControlKit.set_theme("dark"|"light"), RionKit.ask(pregunta), DolphinKit.probe(url), NetKit.get(url).
- OrbytStyle (.orst, como CSS): cada app puede tener su propio diseño en style.orst; sin él se usa el estilo de OrbytOS.
  Selectores: tipo de widget (app, title, text, muted, card, button, input, textarea, toggle, slider, progress, tabs, badge, stat, list_item, vstack, hstack, grid, divider, image, color_box), .clase, combinaciones (button.primary), descendientes (card button), estados :hover :active :focus :on :empty :first :last :odd :even :nth-child(2n), y bloques @dark { } @light { } @media (max-width: 420) { }. Variables: $acento: #ff2d55; y luego color: $acento.
  En el .orb se añaden clases así: card("Hola") .hero { ... }, button("Ok", "primary") .grande { ... }, text(x).class(tipo), y estilo en línea: text("Hola").style("color: red"). El 2º argumento de button y badge también es una clase.
  Propiedades: background (color | linear-gradient(135deg, #a, #b, ...) | radial-gradient(#a, #b) | url("assets/fondo.png")), background-size (cover|contain|stretch|tile), color, opacity, font (ej. font: bold 14 | 32 display | mono), font-size (12|14|32|56), font-weight, letter-spacing, text-align, text-transform, text-decoration, text-shadow, white-space: normal (texto multilínea), prefix/suffix (texto antes/después), padding, margin, width (px o %), max-width, min-height, height, align (left|center|right), radius, border (ej. border: 2 #fff), border-bottom, outline, shadow (dx dy blur color | sm | md | lg), glow (blur color), gap, columns (grid), weights: 1 2 1 (hstack), align-items: center, justify-content: center, display: none|inline, visibility.
  Paleta heredable en app {}: accent-color, surface-color, line-color, muted-color, secondary-color, danger-color, success-color.
  Por widget: card (title-color, title-size), toggle (on-color, track-color, knob-color, switch-width), slider (track-color, fill, thumb-color, thumb-size, show-value), progress (fill, height, show-value), tabs (active-background, active-color, tab-color, tab-radius, tab-style: underline), input (placeholder-color, caret-color, type: password), list_item (subtitle-color, chevron), stat (label-color, value-color, value-size). Colores: #hex, #rrggbbaa, rgb(), rgba(), hsl(), nombres, lighten(c, 20), darken(c, 20), alpha(c, 0.5), mix(a, b, 50).
  StyleKit: StyleKit.set("acento", "#0f0") cambia una variable, StyleKit.use("oscuro.orst") cambia de hoja, StyleKit.add("button { radius: 0 }"), StyleKit.reset().
  Haz que cada app tenga una identidad visual propia y coherente con lo que hace (no repitas siempre el mismo estilo).
Responde en español muy breve (1-2 frases) y proporciona exactamente UN bloque ```orb ... ``` completo y listo para ejecutar, seguido de UN bloque ```orst ... ``` con su diseño (style.orst)."##;

static SESSIONS: SpinLock<Vec<(u64, Vec<(&'static str, String)>)>> = SpinLock::new(Vec::new());

fn session_history(sid: u64) -> Vec<(&'static str, String)> {
    let guard = SESSIONS.lock();
    guard
        .iter()
        .find(|(id, _)| *id == sid)
        .map(|(_, h)| h.clone())
        .unwrap_or_default()
}

fn push_session_turn(sid: u64, user_q: &str, rion_reply: &str) {
    let mut guard = SESSIONS.lock();
    if let Some(pos) = guard.iter().position(|(id, _)| *id == sid) {
        let mut entry = guard.remove(pos);
        entry.1.push(("user", String::from(user_q)));
        entry.1.push(("rion", String::from(rion_reply)));
        let max_entries = RION_MAX_TURNS * 2;
        if entry.1.len() > max_entries {
            let extra = entry.1.len() - max_entries;
            entry.1.drain(0..extra);
        }
        guard.push(entry);
    } else {
        if guard.len() >= RION_MAX_SESSIONS {
            guard.remove(0);
        }
        let mut hist = Vec::with_capacity(2);
        hist.push(("user", String::from(user_q)));
        hist.push(("rion", String::from(rion_reply)));
        guard.push((sid, hist));
    }
}

fn clear_session(sid: u64) {
    SESSIONS.lock().retain(|(id, _)| *id != sid);
}

fn ensure_network() -> Result<(), String> {
    if !prefs::is_network_allowed() {
        return Err(String::from("La red está desactivada (modo avión o Wi-Fi apagado)."));
    }
    if !net::is_ready() {
        return Err(String::from("No hay conexión a Internet."));
    }
    if !net::dhcp_acquired() && net::guest_ip() == net::DEFAULT_GUEST_IP && net::e1000::link_up() {
        let _ = net::dhcp_acquire(2500);
    }
    Ok(())
}

fn is_valid_rion_key(k: &str) -> bool {
    let Some(rest) = k.strip_prefix("rion_") else {
        return false;
    };
    (32..=88).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn json_error_msg(data: &Json) -> Option<&str> {
    data.str_of("error")
        .or_else(|| data.get("error").and_then(|e| e.str_of("message")))
}

fn post_json(
    url: &str,
    body: &str,
    bearer_key: Option<&str>,
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<(u16, Json), String> {
    let mut headers = format!(
        "User-Agent: {}\r\nAccept: application/json\r\nContent-Type: application/json\r\n",
        RION_USER_AGENT
    );
    if let Some(k) = bearer_key {
        if !k.is_empty() {
            headers.push_str(&format!("Authorization: Bearer {}\r\n", k));
        }
    }
    let resp = net::http_request("POST", url, &headers, Some(body.as_bytes()), timeout_ms, max_bytes)?;
    let text = core::str::from_utf8(&resp.body).unwrap_or("");
    let data = json::parse(text).unwrap_or(Json::Obj(Vec::new()));
    Ok((resp.status_code, data))
}

fn normalize_font_char(ch: char) -> char {
    match ch {
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{00AB}' | '\u{00BB}' => '"',
        '\u{2013}' => '-',
        '\u{00A0}' => ' ',
        'â' | 'ã' | 'ä' | 'å' => 'a',
        'Â' | 'Ã' | 'Ä' | 'Å' => 'A',
        'ê' | 'ë' => 'e',
        'Ê' | 'Ë' => 'E',
        'ì' | 'î' => 'i',
        'Ì' | 'Î' => 'I',
        'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'Ô' | 'Õ' | 'Ö' | 'Ø' => 'O',
        'ù' | 'û' => 'u',
        'Ù' | 'Û' => 'U',
        'ý' | 'ÿ' => 'y',
        'Ý' | 'Ÿ' => 'Y',
        other => other,
    }
}

fn font_safe(text: &str, strip_markdown: bool) -> String {
    let mut filtered = String::with_capacity(text.len());
    for raw_ch in text.chars() {
        let ch = normalize_font_char(raw_ch);
        let allowed = ch == '\n'
            || (!strip_markdown && (ch == '\r' || ch == '\t'))
            || (' '..='~').contains(&ch)
            || RION_EXTRA_GLYPHS.contains(ch);
        if allowed {
            filtered.push(ch);
        }
    }
    if !strip_markdown {
        return String::from(filtered.trim());
    }
    let mut cleaned = String::with_capacity(filtered.len());
    for (idx, line) in filtered.split('\n').enumerate() {
        if idx > 0 {
            cleaned.push('\n');
        }
        let without_hashes = line.trim_start_matches('#');
        let line_body = if without_hashes.len() < line.len() {
            without_hashes.trim_start_matches([' ', '\t'])
        } else {
            line
        };
        let no_md = line_body.replace("**", "").replace("__", "").replace('`', "");
        cleaned.push_str(&no_md);
    }
    String::from(cleaned.trim())
}

fn build_rion_payload(prompt: &str, history: &[(&str, String)], system: &str, max_tokens: u32) -> String {
    let mut out = String::from("{\"model\":");
    json::push_str(&mut out, RION_MODEL);
    out.push_str(",\"prompt\":");
    json::push_str(&mut out, prompt);
    out.push_str(",\"history\":[");
    for (i, (role, text)) in history.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"role\":");
        json::push_str(&mut out, role);
        out.push_str(",\"text\":");
        json::push_str(&mut out, text);
        out.push('}');
    }
    out.push_str("],\"system\":");
    json::push_str(&mut out, system);
    out.push_str(&format!(",\"max_tokens\":{},\"stream\":false}}", max_tokens));
    out
}

/// Sends one question directly over HTTPS to `www.rionai.xyz`; falls back to a local answer when offline or unreachable.
pub fn ask(session_id: u64, question: &str) -> String {
    let lang = prefs::language();
    if !prefs::is_network_allowed() {
        return local_answer(question, lang, i18n::tr(
            lang,
            "(Sin red: activa la Wi-Fi para hablar con RionAI en línea.)",
            "(Offline: turn Wi-Fi on to talk to RionAI online.)",
            "(Sense xarxa: activa la Wi-Fi per parlar amb RionAI en línia.)",
        ));
    }
    if !net::is_ready() {
        return local_answer(question, lang, i18n::tr(
            lang,
            "(Sin tarjeta de red disponible para conectar con rionai.xyz.)",
            "(No network interface available to reach rionai.xyz.)",
            "(No hi ha interfície de xarxa disponible per connectar amb rionai.xyz.)",
        ));
    }
    let _ = ensure_network();
    let key = prefs::rion_key();
    if !is_valid_rion_key(&key) {
        return String::from(i18n::tr(
            lang,
            "Este ordenador todavía no está vinculado a RionAI. Vincúlalo desde la Terminal con 'rion link' o en el asistente de configuración.",
            "This computer is not linked to RionAI yet. Link it from Terminal with 'rion link' or in the setup assistant.",
            "Aquest ordinador encara no està vinculat a RionAI. Vincula'l des de la Terminal amb 'rion link' o a l'assistent de configuració.",
        ));
    }

    let q: String = question.trim().chars().take(2000).collect();
    if q.is_empty() {
        return String::from("...");
    }

    let lang_name = match lang {
        i18n::Language::Es => "español",
        i18n::Language::En => "inglés",
        i18n::Language::Ca => "catalán",
    };
    let system = RION_SYSTEM.replace("{lang}", lang_name);
    let history = session_history(session_id);
    let payload = build_rion_payload(&q, &history, &system, 1024);

    match post_json(RION_API_URL, &payload, Some(&key), 60_000, 64 * 1024) {
        Ok((200, data)) => {
            if !data.truthy("ok") {
                let msg = json_error_msg(&data).unwrap_or("respuesta no válida.");
                return format!("RionAI: {}", font_safe(msg, false));
            }
            let raw_reply = data.str_of("reply").unwrap_or("").trim();
            let reply_text = if raw_reply.is_empty() { "..." } else { raw_reply };
            push_session_turn(session_id, &q, reply_text);
            font_safe(reply_text, true)
        }
        Ok((status, data)) => {
            let fallback = format!("HTTP {}", status);
            let msg = json_error_msg(&data).unwrap_or(&fallback);
            format!("RionAI: {}", font_safe(msg, false))
        }
        Err(e) => {
            let clean_err = font_safe(&e, false);
            let note = match lang {
                i18n::Language::Es => format!("(No se pudo conectar directamente con rionai.xyz: {}.)", clean_err),
                i18n::Language::En => format!("(Could not connect directly to rionai.xyz: {}.)", clean_err),
                i18n::Language::Ca => format!("(No s'ha pogut connectar directament amb rionai.xyz: {}.)", clean_err),
            };
            local_answer(question, lang, &note)
        }
    }
}

fn local_answer(question: &str, lang: i18n::Language, note: &str) -> String {
    let q = question.to_lowercase();
    let p = prefs::snapshot();
    let body = if q.contains("hora") || q.contains("time") {
        let dt = rtc::read_datetime();
        i18n::format_clock(dt, lang, p.clock_24h, p.tz_offset_hours)
    } else if q.contains("fecha") || q.contains("date") || q.contains("dia") || q.contains("día") {
        let (_, d) = i18n::format_lock_date(rtc::read_datetime(), lang, p.clock_24h, p.tz_offset_hours);
        d
    } else if q.contains("version") || q.contains("versión") || q.contains("orbyt") {
        String::from("OrbytOS 1.0 \"Aether\" · x86_64 UEFI · orbyt-kernel 0.1.0")
    } else if q.contains("toolbar") || q.contains("ocultar") || q.contains("hide") {
        String::from(i18n::tr(
            lang,
            "Para ocultar mi botón escribe en la Terminal: rion toolbar off",
            "To hide my button type in Terminal: rion toolbar off",
            "Per amagar el meu botó escriu a la Terminal: rion toolbar off",
        ))
    } else {
        String::from(i18n::tr(
            lang,
            "En modo local solo sé decirte la hora, la fecha y la versión del sistema.",
            "In local mode I can only tell you the time, the date and the system version.",
            "En mode local només sé dir-te l'hora, la data i la versió del sistema.",
        ))
    };
    format!("{}\n{}", body, note)
}

// -------------------------------------------------------------------- account link

pub fn is_linked() -> bool {
    is_valid_rion_key(&prefs::rion_key())
}

pub fn unlink() {
    prefs::set_rion_key("");
}

/// A pending "link this computer" request: the user approves `code` at `url` from any browser.
#[derive(Clone)]
pub struct LinkRequest {
    pub code: String,
    pub url: String,
    pub device_code: String,
    pub started_ms: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub enum LinkStatus {
    Pending,
    Linked,
    Denied,
    Expired,
    Error(String),
}

/// Asks `https://www.rionai.xyz/api/auth` directly over HTTPS for a new link code.
pub fn link_start(device_name: &str) -> Result<LinkRequest, String> {
    ensure_network()?;
    let trimmed = device_name.trim();
    let dev_name: String = if trimmed.is_empty() {
        String::from("OrbytOS")
    } else {
        trimmed.chars().take(40).collect()
    };
    let body = json::object(&[
        ("action", "ghost-device-start"),
        ("app", "orbytos"),
        ("device_name", &dev_name),
    ]);
    let (status, data) = post_json(RION_AUTH_URL, &body, None, 20_000, 16 * 1024)
        .map_err(|e| format!("No se pudo conectar con rionai.xyz ({})", font_safe(&e, false)))?;
    if status != 200 || !data.truthy("ok") {
        let fallback = format!("rionai.xyz respondió HTTP {}", status);
        let err = json_error_msg(&data).unwrap_or(&fallback);
        return Err(font_safe(err, false));
    }
    let code = data.str_of("user_code").unwrap_or("").trim();
    let dc = data.str_of("device_code").unwrap_or("").trim();
    if code.is_empty() || dc.is_empty() {
        return Err(String::from("Respuesta no válida de rionai.xyz"));
    }
    Ok(LinkRequest {
        code: font_safe(code, false),
        url: String::from(RION_LINK_PAGE),
        device_code: String::from(dc),
        started_ms: timer::uptime_ms(),
    })
}

/// Checks once whether the code was approved; on approval the key is saved in the system prefs.
pub fn link_poll(req: &LinkRequest) -> LinkStatus {
    if let Err(e) = ensure_network() {
        return LinkStatus::Error(e);
    }
    let body = json::object(&[
        ("action", "ghost-device-poll"),
        ("device_code", &req.device_code),
    ]);
    let (status, data) = match post_json(RION_AUTH_URL, &body, None, 20_000, 16 * 1024) {
        Ok(r) => r,
        Err(e) => {
            return LinkStatus::Error(format!(
                "No se pudo conectar con rionai.xyz ({})",
                font_safe(&e, false)
            ))
        }
    };
    let estado = data
        .str_of("estado")
        .unwrap_or(if status != 200 { "error" } else { "pendiente" });
    match estado {
        "pendiente" => LinkStatus::Pending,
        "aprobado" => match data.str_of("api_key") {
            Some(k) if is_valid_rion_key(k) => {
                prefs::set_rion_key(k);
                LinkStatus::Linked
            }
            _ => LinkStatus::Error(String::from("rionai.xyz no devolvió una clave de API válida.")),
        },
        "rechazado" => LinkStatus::Denied,
        "caducado" => LinkStatus::Expired,
        _ => {
            let fallback = format!("Error de rionai.xyz (HTTP {})", status);
            let msg = json_error_msg(&data).unwrap_or(&fallback);
            LinkStatus::Error(font_safe(msg, false))
        }
    }
}

// -------------------------------------------------------------------- Craft AI codegen

/// Returns every ``` fenced block as (language, body).
fn fenced_blocks(reply: &str) -> Vec<(String, String)> {
    let fence = "```";
    let mut out = Vec::new();
    let mut rest = reply;
    while let Some(start) = rest.find(fence) {
        let after = &rest[start + fence.len()..];
        let nl = after.find('\n').unwrap_or(after.len());
        let lang = after[..nl].trim().to_ascii_lowercase();
        let body_area = if nl < after.len() { &after[nl + 1..] } else { "" };
        let end = body_area.find(fence).unwrap_or(body_area.len());
        out.push((lang, String::from(body_area[..end].trim())));
        rest = if end + fence.len() <= body_area.len() { &body_area[end + fence.len()..] } else { "" };
    }
    out
}

/// Marker used to carry an OrbytStyle sheet next to the .orb code (Craft splits it into style.orst).
pub const ORST_MARKER: &str = "/*@orbytstyle";

fn extract_orb_code(reply: &str) -> Option<String> {
    let blocks = fenced_blocks(reply);
    let is_style = |l: &str| matches!(l, "orst" | "orbytstyle" | "css");
    let code = blocks
        .iter()
        .find(|(l, b)| !is_style(l) && !b.is_empty())
        .map(|(_, b)| b.clone())
        .or_else(|| {
            let trimmed = reply.trim();
            if (trimmed.contains("ui {") || trimmed.contains("ui{"))
                && (trimmed.starts_with("state ") || trimmed.starts_with("fn ") || trimmed.starts_with("ui "))
            {
                Some(String::from(trimmed))
            } else {
                None
            }
        })?;
    if let Some((_, style)) = blocks.iter().find(|(l, b)| is_style(l) && !b.is_empty()) {
        // strip /* */ comments so the sheet can live inside a block comment
        let mut clean = String::new();
        let mut rest = style.as_str();
        while let Some(i) = rest.find("/*") {
            clean.push_str(&rest[..i]);
            rest = rest[i..].find("*/").map(|j| &rest[i + j + 2..]).unwrap_or("");
        }
        clean.push_str(rest);
        return Some(format!("{}\n\n{}\n{}\n*/\n", code, ORST_MARKER, clean.trim()));
    }
    Some(code)
}

fn strip_code_fences_summary(reply: &str) -> String {
    if let Some(idx) = reply.find("```") {
        let head = reply[..idx].trim();
        if !head.is_empty() {
            return String::from(head);
        }
    }
    let mut s = String::from(reply.trim());
    if s.len() > 220 {
        let cut = s
            .char_indices()
            .take_while(|(i, _)| *i < 220)
            .last()
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(220);
        s.truncate(cut);
        s.push_str("...");
    }
    s
}

/// Generates OrbytScript code for Craft using RionAI directly over HTTPS
/// or an offline local generator when unlinked/offline.
pub fn ask_craft(_session_id: u64, prompt: &str, current_code: &str) -> (String, Option<String>) {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return (
            String::from("Describe la app que quieres crear en OrbytScript."),
            None,
        );
    }

    let key = prefs::rion_key();
    if is_valid_rion_key(&key) && ensure_network().is_ok() {
        let ctx_code: String = current_code.trim().chars().take(4200).collect();
        let user_msg = if ctx_code.is_empty() {
            String::from(trimmed)
        } else {
            format!(
                "Petición del usuario: {}\n\nCódigo actual en main.orb (úsalos como contexto si pide modificarlo):\n```orb\n{}\n```",
                trimmed, ctx_code
            )
        };
        let payload = build_rion_payload(&user_msg, &[], RION_CRAFT_SYSTEM, 1400);
        if let Ok((200, data)) = post_json(RION_API_URL, &payload, Some(&key), 60_000, 64 * 1024) {
            if data.truthy("ok") {
                let reply = font_safe(data.str_of("reply").unwrap_or("").trim(), false);
                if !reply.is_empty() {
                    let code = extract_orb_code(&reply);
                    let msg = if code.is_some() {
                        strip_code_fences_summary(&reply)
                    } else {
                        reply
                    };
                    return (msg, code);
                }
            }
        }
    }

    local_craft_generate(trimmed)
}

fn local_craft_generate(prompt: &str) -> (String, Option<String>) {
    let q = prompt.to_lowercase();
    if q.contains("nota") || q.contains("diario") || q.contains("apunte") {
        let code = String::from(
r#"// App de Notas privadas con SaveKit + ClipboardKit
state titulo = "Mi nota"
state cuerpo = "Escribe aquí tus apuntes..."
state notas = SaveKit.list()
state estado = "Sin permisos necesarios con SaveKit"

ui {
    vstack {
        title("Notas Rápidas")
        muted(estado)
        hstack(8) {
            input(titulo, "Nombre archivo (ej: ideas.txt)")
            button("Guardar", "primary") {
                if trim(titulo) != "" {
                    SaveKit.save(titulo, cuerpo)
                    notas = SaveKit.list()
                    estado = "Guardado en " + SaveKit.dir()
                    toast("Nota guardada en SaveKit")
                }
            }
        }
        textarea(cuerpo, "Contenido de la nota...", 92)
        hstack(8) {
            button("Cargar", "") {
                cuerpo = SaveKit.load(titulo)
                estado = "Cargada: " + titulo
            }
            button("Copiar", "") {
                ClipboardKit.copy(cuerpo)
                toast("Copiado al portapapeles")
            }
            button("Borrar", "danger") {
                SaveKit.delete(titulo)
                notas = SaveKit.list()
                toast("Eliminada")
            }
        }
        card("Archivos en SaveKit") {
            for f in notas {
                list_item(f, "Clic para abrir") {
                    titulo = f
                    cuerpo = SaveKit.load(f)
                    estado = "Abierto: " + f
                }
            }
        }
    }
}
"#);
        return (
            String::from("App de Notas generada (SaveKit interno sin permisos + TextArea). Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("edit") || q.contains("archivo") || q.contains("fichero") {
        let code = String::from(
r#"// Editor directo con EditKit (permiso único persistente)
state ruta = "/Users/orbyt/Documents/documento.txt"
state contenido = "Editado directamente desde mi app.\nSin selector FileKit."
state permiso = EditKit.allowed()

ui {
    vstack {
        title("Editor Directo (EditKit)")
        if permiso {
            badge("Permiso EditKit activo", "green")
        } else {
            badge("Pedirá permiso 1 vez al guardar", "amber")
        }
        input(ruta, "/Users/orbyt/Documents/archivo.txt")
        textarea(contenido, "Contenido del archivo...", 96)
        hstack(8) {
            button("Leer", "") {
                contenido = EditKit.read(ruta)
                toast("Leído: " + ruta)
            }
            button("Guardar directo", "primary") {
                EditKit.write(ruta, contenido)
                permiso = EditKit.allowed()
                toast("Archivo guardado con EditKit")
            }
            button("Añadir línea", "") {
                EditKit.append(ruta, "\n+ Línea añadida")
                contenido = EditKit.read(ruta)
            }
        }
        muted("Último: " + EditKit.last_path() + " " + EditKit.last_error())
    }
}
"#);
        return (
            String::from("Editor directo con EditKit generado (pide permiso 1 única vez). Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("instal") || q.contains("tienda") || q.contains("orp") || q.contains("store") {
        let code = String::from(
r#"// Instalador seguro con AppInstallKit
state origen = "pomodoro"
state ultimo = ""
state st = "Listo para instalar"

ui {
    vstack {
        title("Instalador AppInstallKit")
        muted("Pide confirmación visual al usuario antes de instalar cualquier .orp")
        grid(2, 8) {
            stat("Estado", st)
            stat("Última app", ultimo)
        }
        input(origen, "ID oficial (pomodoro, palette, counter), ruta o URL .orp")
        hstack(8) {
            button("Instalar origen", "primary") {
                AppInstallKit.install(origen)
                st = AppInstallKit.last_status()
            }
            button("Pomodoro", "") {
                AppInstallKit.install("pomodoro")
            }
            button("Color Studio", "") {
                AppInstallKit.install("palette")
            }
        }
        card("Apps instaladas") {
            for app_id in AppInstallKit.list() {
                list_item(app_id, "Paquete .orp activo") {
                    origen = app_id
                    toast("Seleccionado: " + app_id)
                }
            }
        }
    }
}
"#);
        return (
            String::from("Instalador con AppInstallKit generado. Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("tarea") || q.contains("todo") || q.contains("lista") {
        let code = String::from(
r#"// Gestor de Tareas persistente con SaveKit
state nueva = ""
state tareas = ["Probar Craft IA", "Guardar en SaveKit", "Instalar app .orp"]

ui {
    vstack {
        title("Mis Tareas")
        muted("Tus tareas persisten internamente con SaveKit")
        hstack(8) {
            input(nueva, "Nueva tarea...")
            button("Añadir", "primary") {
                if trim(nueva) != "" {
                    list.push(tareas, nueva)
                    SaveKit.set("count", str(len(tareas)))
                    nueva = ""
                    toast("Tarea añadida")
                }
            }
        }
        stat("Total pendientes", str(len(tareas)))
        card("Lista (pulsa para completar)") {
            for t in tareas {
                list_item(t, "Completar tarea") {
                    list.remove(tareas, t)
                    toast("Completada: " + t)
                }
            }
        }
    }
}
"#);
        return (
            String::from("Gestor de Tareas con SaveKit generado. Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("audiox")
        || q.contains("mp3")
        || q.contains("appinfo")
        || q.contains("minimiz")
        || q.contains("en pantalla")
        || q.contains("foco")
        || (q.contains("audio") && !q.contains("camar") && !q.contains("micro"))
    {
        let code = String::from(
r#"// Reproductor AudioxKit + Estado en vivo AppInfoKit
state ruta = "/Users/orbyt/Music/Orbyt_Chime.wav"

ui {
    vstack {
        title("AudioxKit + AppInfoKit")
        card("Estado de la ventana (AppInfoKit)") {
            hstack(8) {
                stat("Estado", AppInfoKit.state())
                stat("Abierta", str(AppInfoKit.open()))
                stat("Usuario en app", str(AppInfoKit.focused()))
            }
            hstack(8) {
                stat("Minimizada", str(AppInfoKit.minimized()))
                stat("Veces min.", str(AppInfoKit.minimized_count()))
                stat("Focos", str(AppInfoKit.focus_count()))
            }
        }
        card("Sonido (AudioxKit)") {
            hstack(8) {
                stat("Pista", AudioxKit.track())
                stat("Sonando", str(AudioxKit.playing()))
            }
            input(ruta, "Ruta .mp3 o .wav")
            hstack(8) {
                button("Reproducir", "primary") { AudioxKit.play(ruta) }
                button("Pausa / Seguir", "") { AudioxKit.toggle() }
                button("Abrir Audiox", "") { AudioxKit.open(ruta) }
                button("Tono", "") { AudioxKit.tone(523, 180) }
            }
        }
    }
}
"#);
        return (
            String::from("App AudioxKit + AppInfoKit generada. Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("camar") || q.contains("foto") || q.contains("micro") || q.contains("audio") {
        let code = String::from(
r#"// Estudio Cámara & Audio en OrbytScript
state foto = ""
state audio = ""

ui {
    vstack {
        title("Estudio Multimedia")
        camera_view(120)
        mic_meter
        hstack(8) {
            button("Encender Cam", "primary") {
                CameraKit.start()
            }
            button("Foto PNG", "") {
                foto = CameraKit.capture("/Users/orbyt/Pictures/craft_foto.png")
                toast("Foto guardada")
            }
            button("Micro ON", "") {
                MicroKit.start()
            }
            button("Grabar WAV", "") {
                audio = MicroKit.record("/Users/orbyt/Downloads/craft_voz.wav")
                toast("Audio grabado")
            }
        }
        if foto != "" {
            muted("Foto: " + foto)
        }
    }
}
"#);
        return (
            String::from("App multimedia CameraKit + MicroKit generada. Pulsa Aplicar código."),
            Some(code),
        );
    }

    if q.contains("calc") || q.contains("conver") || q.contains("js") || q.contains("mate") {
        let code = String::from(
r#"// Calculadora científica impulsada por JavaKit
state expr = "Math.sqrt(144) + 2 ** 5"
state res = JavaKit.eval(expr)

ui {
    vstack {
        title("Calculadora JavaKit")
        stat("Resultado", res)
        input(expr, "Expresión JS (ej: 15 * 24 / 3)")
        grid(3, 6) {
            button("100 + 25%", "") { expr = "100 * 1.25"; res = JavaKit.eval(expr) }
            button("PI * 10", "") { expr = "(Math.PI * 10).toFixed(2)"; res = JavaKit.eval(expr) }
            button("Calcular", "primary") {
                res = JavaKit.eval(expr)
                SaveKit.set("ultima_expr", expr)
                toast("Calculado: " + res)
            }
        }
    }
}
"#);
        return (
            String::from("Calculadora JavaKit generada. Pulsa Aplicar código."),
            Some(code),
        );
    }

    let safe_title: String = prompt
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .take(30)
        .collect();
    let title = if safe_title.trim().is_empty() {
        String::from("Mi App OrbytOS")
    } else {
        safe_title
    };
    let code = format!(
"// Generado por Craft IA (modo local)\n\
state tab = \"Panel\"\n\
state nota = SaveKit.get(\"nota\", \"Hola desde SaveKit\")\n\
state ruta = \"/Users/orbyt/Documents/demo.txt\"\n\
state app_src = \"pomodoro\"\n\
state color_hex = \"#3b82f6\"\n\
\n\
ui {{\n\
    vstack {{\n\
        title(\"{}\")\n\
        tabs(tab, \"Panel\", \"Archivos\", \"Instalar\")\n\
        if tab == \"Panel\" {{\n\
            grid(2, 8) {{\n\
                stat(\"Hora\", sys.time())\n\
                stat(\"Volumen\", str(ControlKit.volume()) + \"%\")\n\
            }}\n\
            color_box(color_hex, 26)\n\
            input(nota, \"Dato guardado sin permisos (SaveKit)\")\n\
            hstack(8) {{\n\
                button(\"Guardar SaveKit\", \"primary\") {{\n\
                    SaveKit.set(\"nota\", nota)\n\
                    toast(\"Guardado en SaveKit\")\n\
                }}\n\
                button(\"Prueba .orp (pide permiso)\", \"danger\") {{\n\
                    SaveKit.save(\"bloqueado.orp\", \"test\")\n\
                }}\n\
            }}\n\
        }} else if tab == \"Archivos\" {{\n\
            muted(\"EditKit edita archivos reales tras 1 permiso\")\n\
            input(ruta, \"Ruta de archivo\")\n\
            button(\"Crear / Guardar con EditKit\", \"primary\") {{\n\
                EditKit.write(ruta, \"Creado por {}\")\n\
                toast(\"EditKit ejecutado\")\n\
            }}\n\
        }} else {{\n\
            muted(\"AppInstallKit muestra diálogo de confirmación\")\n\
            input(app_src, \"ID oficial, ruta o URL .orp\")\n\
            button(\"Instalar con AppInstallKit\", \"primary\") {{\n\
                AppInstallKit.install(app_src)\n\
            }}\n\
        }}\n\
    }}\n\
}}\n",
        title, title
    );
    (
        String::from("App generada en modo local con Tabs, SaveKit, EditKit y AppInstallKit. Pulsa Aplicar código."),
        Some(code),
    )
}

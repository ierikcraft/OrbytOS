//! Orbit's engine picker: shown on the browser's first launch and from its settings
//! (`orbyt://motores`, right-click › Motores de Orbit).
//!
//! JavaScript: QuickJS (recommended) or JavaKit (100 % OrbytOS). Browser engine:
//! always OrbitEngine — the HTML/CSS renderer is OrbytOS's own.

use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::orbit_engines::JsEngineKind;
use crate::theme::{Theme, ThemeMode};

pub struct EnginePicker {
    pub sel: JsEngineKind,
    pub first_run: bool,
}

pub enum PickerAction {
    None,
    Done(JsEngineKind),
    Cancel,
}

struct Layout {
    card: Rect,
    title_y: i32,
    sub: Vec<String>,
    sub_y: i32,
    js_label_y: i32,
    qjs: Rect,
    jk: Rect,
    web_label_y: i32,
    orbit: Rect,
    note_y: i32,
    ok: Rect,
    cancel: Option<Rect>,
}

const PAD: i32 = 26;
const ROW_H: i32 = 76;

const QJS_DESC: &str = "Motor JavaScript moderno y completo (ES2023): clases, async/await, módulos y apps web grandes. El mejor para webs actuales e inicios de sesión.";
const JK_DESC: &str = "Motor 100 % nuestro, hecho completamente para OrbytOS desde cero. Más ligero; algunas webs muy modernas pueden no funcionar.";
const ORBIT_DESC: &str = "El renderizado HTML/CSS siempre es nuestro: OrbitEngine, creado para OrbytOS. El motor JavaScript solo ejecuta los scripts de las páginas.";

/// Splits `text` into lines that fit `max_w` pixels.
fn wrap(text: &str, style: FontStyle, max_w: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ') {
        let cand = if cur.is_empty() { String::from(word) } else { alloc::format!("{} {}", cur, word) };
        if measure_text(&cand, style).0 > max_w && !cur.is_empty() {
            lines.push(core::mem::replace(&mut cur, String::from(word)));
        } else {
            cur = cand;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

impl EnginePicker {
    pub fn new(current: JsEngineKind, first_run: bool) -> Self {
        Self { sel: current, first_run }
    }

    fn layout(&self, rect: Rect) -> Layout {
        let w = (rect.w - 40).clamp(320, 620);
        let inner = w - PAD * 2;
        let sub = wrap(
            if self.first_run {
                "Antes de empezar, elige con qué motor JavaScript quieres navegar. Puedes cambiarlo cuando quieras en los ajustes de Orbit. Orbit aún no carga todas las páginas: de momento te recomendamos usar Chromium."
            } else {
                "Elige con qué motor JavaScript se ejecutan las páginas. El cambio se aplica al recargar."
            },
            FontStyle::Ui14,
            inner,
        );
        let sub_h = sub.len() as i32 * 19;
        let h = PAD + 38 + 8 + sub_h + 18 + 22 + ROW_H * 2 + 10 + 18 + 22 + ROW_H + 18 + 34 + PAD;
        let x = rect.x + (rect.w - w) / 2;
        let y = rect.y + ((rect.h - h) / 2).max(8);
        let card = Rect::new(x, y, w, h);
        let mut cy = y + PAD;
        let title_y = cy;
        cy += 38 + 8;
        let sub_y = cy;
        cy += sub_h + 18;
        let js_label_y = cy;
        cy += 22;
        let qjs = Rect::new(x + PAD, cy, inner, ROW_H);
        cy += ROW_H + 10;
        let jk = Rect::new(x + PAD, cy, inner, ROW_H);
        cy += ROW_H + 18;
        let web_label_y = cy;
        cy += 22;
        let orbit = Rect::new(x + PAD, cy, inner, ROW_H);
        cy += ROW_H + 18;
        let note_y = cy + 9;
        let ok = Rect::new(x + w - PAD - 128, cy, 128, 34);
        let cancel = if self.first_run { None } else { Some(Rect::new(ok.x - 112, cy, 100, 34)) };
        Layout { card, title_y, sub, sub_y, js_label_y, qjs, jk, web_label_y, orbit, note_y, ok, cancel }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, mx: i32, my: i32) {
        let dark = theme.mode == ThemeMode::Dark;
        let l = self.layout(rect);
        canvas.push_clip(rect);
        // dimmed, frosted backdrop over the page
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, if dark { Color::rgba(6, 8, 12, 170) } else { Color::rgba(20, 24, 32, 110) });
        let c = l.card;
        draw_soft_shadow(canvas, c.x, c.y + 6, c.w, c.h, 18, 22, if dark { 140 } else { 70 });
        let (top, bot) = if dark { (Color::rgb(40, 43, 52), Color::rgb(30, 32, 40)) } else { (Color::rgb(255, 255, 255), Color::rgb(246, 247, 250)) };
        fill_rounded_rect_vgradient(canvas, c.x, c.y, c.w, c.h, 18, top, bot);
        stroke_rounded_rect(canvas, c.x, c.y, c.w, c.h, 18, theme.window_border);

        // header: Orbit mark + title
        let mark_x = c.x + PAD + 18;
        let mark_y = l.title_y + 18;
        fill_circle_aa(canvas, mark_x, mark_y, 18, theme.accent);
        fill_circle_aa(canvas, mark_x, mark_y, 9, if dark { Color::rgb(30, 32, 40) } else { Color::WHITE });
        fill_circle_aa(canvas, mark_x + 12, mark_y - 12, 5, theme.accent.lerp(Color::WHITE, 90));
        draw_text(canvas, c.x + PAD + 48, l.title_y + 2, "Motores de Orbit", FontStyle::Display32, theme.text_primary);
        let mut sy = l.sub_y;
        for line in &l.sub {
            draw_text(canvas, c.x + PAD, sy, line, FontStyle::Ui14, theme.text_secondary);
            sy += 19;
        }

        draw_text(canvas, c.x + PAD, l.js_label_y, "MOTOR JAVASCRIPT", FontStyle::Ui12, theme.text_muted);
        self.option(canvas, theme, l.qjs, "QuickJS", "JS", Color::rgb(234, 179, 8), Some(("Recomendado", theme.accent)), QJS_DESC, self.sel == JsEngineKind::QuickJs, l.qjs.contains(mx, my), false);
        self.option(canvas, theme, l.jk, "JavaKit", "JK", Color::rgb(56, 189, 148), Some(("100 % OrbytOS", Color::rgb(56, 189, 148))), JK_DESC, self.sel == JsEngineKind::JavaKit, l.jk.contains(mx, my), false);

        draw_text(canvas, c.x + PAD, l.web_label_y, "MOTOR DE NAVEGADOR (HTML/CSS)", FontStyle::Ui12, theme.text_muted);
        self.option(canvas, theme, l.orbit, "OrbitEngine", "OE", theme.accent, Some(("Propio de OrbytOS", theme.accent)), ORBIT_DESC, true, false, true);

        let note = if self.first_run { "Se guarda en tu carpeta de usuario." } else { "Se aplica al recargar la página." };
        let note_max = l.cancel.map(|r| r.x).unwrap_or(l.ok.x) - c.x - PAD - 12;
        if measure_text(note, FontStyle::Ui12).0 <= note_max {
            draw_text(canvas, c.x + PAD, l.note_y, note, FontStyle::Ui12, theme.text_muted);
        }
        if let Some(cr) = l.cancel {
            let hov = cr.contains(mx, my);
            fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 9, if hov { theme.surface_hover } else { theme.surface_elevated });
            stroke_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 9, theme.divider);
            let tw = measure_text("Cancelar", FontStyle::Ui14).0;
            draw_text(canvas, cr.x + (cr.w - tw) / 2, cr.y + 8, "Cancelar", FontStyle::Ui14, theme.text_primary);
        }
        let ok = l.ok;
        let hov = ok.contains(mx, my);
        let base = if hov { theme.accent.lerp(Color::WHITE, 30) } else { theme.accent };
        fill_rounded_rect_vgradient(canvas, ok.x, ok.y, ok.w, ok.h, 9, base.lerp(Color::WHITE, 24), base);
        let label = if self.first_run { "Empezar" } else { "Guardar" };
        let tw = measure_text(label, FontStyle::Ui14Bold).0;
        draw_text(canvas, ok.x + (ok.w - tw) / 2, ok.y + 8, label, FontStyle::Ui14Bold, Color::WHITE);
        canvas.pop_clip();
    }

    #[allow(clippy::too_many_arguments)]
    fn option(&self, canvas: &mut Canvas, theme: &Theme, r: Rect, name: &str, glyph: &str, icon: Color, badge: Option<(&str, Color)>, desc: &str, selected: bool, hover: bool, locked: bool) {
        let dark = theme.mode == ThemeMode::Dark;
        let bg = if selected {
            theme.accent.with_alpha(if dark { 40 } else { 22 })
        } else if hover {
            theme.surface_hover
        } else if dark {
            Color::rgba(255, 255, 255, 8)
        } else {
            Color::rgba(0, 0, 0, 6)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, bg);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, if selected { theme.accent.with_alpha(200) } else { theme.divider });
        // icon tile
        let ix = r.x + 14;
        let iy = r.y + (r.h - 44) / 2;
        fill_rounded_rect_vgradient(canvas, ix, iy, 44, 44, 11, icon.lerp(Color::WHITE, 40), icon);
        let gw = measure_text(glyph, FontStyle::Ui14Bold).0;
        draw_text(canvas, ix + (44 - gw) / 2, iy + 13, glyph, FontStyle::Ui14Bold, Color::WHITE);
        // name + badge
        let tx = ix + 44 + 14;
        let radio_x = r.right() - 26;
        draw_text(canvas, tx, r.y + 11, name, FontStyle::Ui14Bold, theme.text_primary);
        if let Some((b, bc)) = badge {
            let nw = measure_text(name, FontStyle::Ui14Bold).0;
            let bw = measure_text(b, FontStyle::Ui12).0 + 14;
            let bx = tx + nw + 8;
            if bx + bw < radio_x - 16 {
                fill_rounded_rect(canvas, bx, r.y + 10, bw, 19, 9, bc.with_alpha(if dark { 60 } else { 36 }));
                draw_text(canvas, bx + 7, r.y + 12, b, FontStyle::Ui12, if dark { bc.lerp(Color::WHITE, 120) } else { bc.lerp(Color::BLACK, 60) });
            }
        }
        // description (two lines max)
        let lines = wrap(desc, FontStyle::Ui12, radio_x - 16 - tx);
        let mut ly = r.y + 33;
        for (i, line) in lines.iter().enumerate().take(2) {
            let mut s = line.clone();
            if i == 1 && lines.len() > 2 {
                s.push('…');
            }
            draw_text(canvas, tx, ly, &s, FontStyle::Ui12, theme.text_secondary);
            ly += 16;
        }
        // radio / lock
        let cy = r.y + r.h / 2;
        if locked {
            fill_circle_aa(canvas, radio_x, cy, 10, theme.accent);
            // check mark
            orbyt_gfx::shapes::draw_line_aa(canvas, radio_x - 5, cy, radio_x - 1, cy + 4, 30, Color::WHITE);
            orbyt_gfx::shapes::draw_line_aa(canvas, radio_x - 1, cy + 4, radio_x + 5, cy - 4, 30, Color::WHITE);
        } else if selected {
            fill_circle_aa(canvas, radio_x, cy, 10, theme.accent);
            fill_circle_aa(canvas, radio_x, cy, 4, Color::WHITE);
        } else {
            fill_circle_aa(canvas, radio_x, cy, 10, theme.divider);
            fill_circle_aa(canvas, radio_x, cy, 8, if dark { Color::rgb(36, 38, 46) } else { Color::WHITE });
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> PickerAction {
        let l = self.layout(rect);
        if l.qjs.contains(mx, my) {
            self.sel = JsEngineKind::QuickJs;
        } else if l.jk.contains(mx, my) {
            self.sel = JsEngineKind::JavaKit;
        } else if l.ok.contains(mx, my) {
            return PickerAction::Done(self.sel);
        } else if l.cancel.map(|c| c.contains(mx, my)).unwrap_or(false) {
            return PickerAction::Cancel;
        }
        PickerAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> PickerAction {
        if !key.pressed {
            return PickerAction::None;
        }
        match key.code {
            KeyCode::Up | KeyCode::Left => self.sel = JsEngineKind::QuickJs,
            KeyCode::Down | KeyCode::Right => self.sel = JsEngineKind::JavaKit,
            KeyCode::Tab => {
                self.sel = if self.sel == JsEngineKind::QuickJs { JsEngineKind::JavaKit } else { JsEngineKind::QuickJs };
            }
            KeyCode::Enter => return PickerAction::Done(self.sel),
            KeyCode::Escape if !self.first_run => return PickerAction::Cancel,
            _ => {}
        }
        PickerAction::None
    }
}

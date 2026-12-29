use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::shell::{fcos, fln, fpow, fsin, fsqrt};
use crate::apps::AppAction;
use crate::theme::{Theme, ThemeMode};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

pub struct CalculatorApp {
    display: String,
    acc: f64,
    pending_op: Option<Op>,
    reset_next: bool,
    expr_label: String,
    scientific: bool,
    history: Vec<String>,
}

const BUTTONS: [[&str; 4]; 5] = [
    ["C", "±", "%", "÷"],
    ["7", "8", "9", "×"],
    ["4", "5", "6", "−"],
    ["1", "2", "3", "+"],
    ["0", "", ".", "="],
];

const SCI_BUTTONS: [[&str; 6]; 2] = [
    ["sin", "cos", "tan", "√", "x²", "1/x"],
    ["ln", "log", "π", "e", "^", "DEL"],
];

impl CalculatorApp {
    pub fn new() -> Self {
        Self {
            display: String::from("0"),
            acc: 0.0,
            pending_op: None,
            reset_next: true,
            expr_label: String::new(),
            scientific: false,
            history: Vec::new(),
        }
    }

    fn current_val(&self) -> f64 {
        parse_f64(&self.display).unwrap_or(0.0)
    }

    fn set_val(&mut self, v: f64) {
        self.display = format_f64(v);
    }

    fn push_history(&mut self, entry: String) {
        if self.history.len() >= 6 {
            self.history.remove(0);
        }
        self.history.push(entry);
    }

    fn apply_op(a: f64, b: f64, op: Op) -> f64 {
        match op {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => a * b,
            Op::Div => {
                if b == 0.0 {
                    f64::NAN
                } else {
                    a / b
                }
            }
            Op::Pow => fpow(a, b),
        }
    }

    fn press_label(&mut self, label: &str) {
        match label {
            "C" => {
                self.display = String::from("0");
                self.acc = 0.0;
                self.pending_op = None;
                self.reset_next = true;
                self.expr_label.clear();
            }
            "DEL" => {
                if !self.reset_next && self.display.len() > 1 {
                    self.display.pop();
                } else {
                    self.display = String::from("0");
                    self.reset_next = true;
                }
            }
            "±" => {
                let v = -self.current_val();
                self.set_val(v);
            }
            "%" => {
                let v = self.current_val() / 100.0;
                self.set_val(v);
            }
            "sin" | "cos" | "tan" | "√" | "x²" | "1/x" | "ln" | "log" => {
                let v = self.current_val();
                let res = match label {
                    "sin" => fsin(v),
                    "cos" => fcos(v),
                    "tan" => {
                        let c = fcos(v);
                        if c > -1e-12 && c < 1e-12 { f64::NAN } else { fsin(v) / c }
                    }
                    "√" => fsqrt(v),
                    "x²" => v * v,
                    "1/x" => {
                        if v == 0.0 { f64::NAN } else { 1.0 / v }
                    }
                    "ln" => fln(v),
                    _ => fln(v) / core::f64::consts::LN_10,
                };
                self.expr_label = format!("{}({}) =", label, format_f64(v));
                self.set_val(res);
                self.reset_next = true;
                self.push_history(format!("{} {}", self.expr_label, self.display));
            }
            "π" => {
                self.set_val(core::f64::consts::PI);
                self.reset_next = false;
            }
            "e" => {
                self.set_val(core::f64::consts::E);
                self.reset_next = false;
            }
            "+" | "−" | "×" | "÷" | "^" => {
                let op = match label {
                    "+" => Op::Add,
                    "−" => Op::Sub,
                    "×" => Op::Mul,
                    "^" => Op::Pow,
                    _ => Op::Div,
                };
                if let Some(prev) = self.pending_op {
                    if !self.reset_next {
                        let res = Self::apply_op(self.acc, self.current_val(), prev);
                        self.acc = res;
                        self.set_val(res);
                    }
                } else {
                    self.acc = self.current_val();
                }
                self.pending_op = Some(op);
                self.reset_next = true;
                self.expr_label = format!("{} {}", format_f64(self.acc), label);
            }
            "=" => {
                if let Some(op) = self.pending_op.take() {
                    let rhs = self.current_val();
                    let sym = match op {
                        Op::Add => "+",
                        Op::Sub => "−",
                        Op::Mul => "×",
                        Op::Pow => "^",
                        Op::Div => "÷",
                    };
                    self.expr_label = format!("{} {} {} =", format_f64(self.acc), sym, format_f64(rhs));
                    let res = Self::apply_op(self.acc, rhs, op);
                    self.acc = res;
                    self.set_val(res);
                    self.reset_next = true;
                    self.push_history(format!("{} {}", self.expr_label, self.display));
                }
            }
            "." => {
                if self.reset_next {
                    self.display = String::from("0.");
                    self.reset_next = false;
                } else if !self.display.contains('.') {
                    self.display.push('.');
                }
            }
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                if self.reset_next || self.display == "0" || self.display == "Error" {
                    self.display = d.to_string();
                    self.reset_next = false;
                } else if self.display.len() < 14 {
                    self.display.push_str(d);
                }
            }
            _ => {}
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(26, 28, 33)
        } else {
            Color::rgb(245, 246, 249)
        };
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, bg);

        let pad = 12;
        let disp_h = 88;

        // Top mode switch + recent calculation history strip
        let seg_r = Rect::new(rect.x + pad, rect.y + 8, 108, 22);
        crate::widgets::draw_segmented(
            canvas,
            seg_r,
            &["Básica", "Cient."],
            if self.scientific { 1 } else { 0 },
            theme,
        );

        if let Some(last_h) = self.history.last() {
            let hx = seg_r.right() + 8;
            let hw = (rect.right() - pad - hx).max(40);
            let lw = measure_text(last_h, FontStyle::Ui12).0.min(hw);
            draw_text_clipped(canvas, rect.right() - pad - lw, rect.y + 10, hw, last_h, FontStyle::Ui12, theme.text_muted);
        }

        // Expression sub-label
        if !self.expr_label.is_empty() {
            let (ew, _) = measure_text(&self.expr_label, FontStyle::Ui12);
            draw_text_clipped(
                canvas,
                rect.x + rect.w - pad - ew.min(rect.w - pad * 2),
                rect.y + 30,
                rect.w - pad * 2,
                &self.expr_label,
                FontStyle::Ui12,
                theme.text_muted,
            );
        }

        // Main numeric readout (Display32)
        let (tw, _) = measure_text(&self.display, FontStyle::Display32);
        let dx = (rect.x + rect.w - pad - tw).max(rect.x + pad);
        draw_text_clipped(
            canvas,
            dx,
            rect.y + 46,
            rect.w - pad * 2,
            &self.display,
            FontStyle::Display32,
            theme.text_primary,
        );

        let top_fn_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(78, 82, 92)
        } else {
            Color::rgb(214, 218, 226)
        };
        let num_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(52, 55, 64)
        } else {
            Color::rgb(255, 255, 255)
        };
        let sci_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(42, 46, 56)
        } else {
            Color::rgb(228, 232, 240)
        };
        let op_bg = Color::rgb(255, 154, 12);

        let mut basic_y = rect.y + disp_h;
        if self.scientific {
            let sci_gap = 6;
            let sci_h = 30;
            let sci_w = (rect.w - pad * 2 - sci_gap * 5) / 6;
            for (r_idx, row) in SCI_BUTTONS.iter().enumerate() {
                for (c_idx, &label) in row.iter().enumerate() {
                    let bx = rect.x + pad + (c_idx as i32) * (sci_w + sci_gap);
                    let by = basic_y + (r_idx as i32) * (sci_h + sci_gap);
                    let bg = if label == "^" { op_bg } else { sci_bg };
                    let fg = if label == "^" { Color::WHITE } else { theme.text_primary };
                    fill_rounded_rect(canvas, bx, by, sci_w, sci_h, 8, bg);
                    let (lw, lh) = measure_text(label, FontStyle::Ui12);
                    draw_text(canvas, bx + (sci_w - lw) / 2, by + (sci_h - lh) / 2, label, FontStyle::Ui12, fg);
                }
            }
            basic_y += 2 * (sci_h + sci_gap) + 2;
        }

        let gap = 8;
        let cols = 4;
        let rows = 5;
        let btn_w = (rect.w - pad * 2 - gap * (cols - 1)) / cols;
        let btn_h = ((rect.bottom() - basic_y - pad - gap * (rows - 1)) / rows).max(26);

        for (r_idx, row) in BUTTONS.iter().enumerate() {
            for (c_idx, &label) in row.iter().enumerate() {
                if label.is_empty() {
                    continue;
                }
                let bx = rect.x + pad + (c_idx as i32) * (btn_w + gap);
                let by = basic_y + (r_idx as i32) * (btn_h + gap);
                let w = if r_idx == 4 && c_idx == 0 {
                    btn_w * 2 + gap
                } else {
                    btn_w
                };

                let (fill, fg) = if c_idx == 3 {
                    (op_bg, Color::WHITE)
                } else if r_idx == 0 {
                    (top_fn_bg, theme.text_primary)
                } else {
                    (num_bg, theme.text_primary)
                };

                let top_c = fill.lerp(Color::WHITE, if theme.mode == ThemeMode::Dark { 18 } else { 12 });
                let bot_c = fill.lerp(Color::BLACK, 14);
                orbyt_gfx::shapes::fill_rounded_rect_vgradient(canvas, bx, by, w, btn_h, 10, top_c, bot_c);
                canvas.fill_rect(bx + 10, by + 1, (w - 20).max(0), 1, Color::rgba(255, 255, 255, 42));
                stroke_rounded_rect(canvas, bx, by, w, btn_h, 10, theme.divider);
                let (lw, lh) = measure_text(label, FontStyle::Ui14Bold);
                let tx = if r_idx == 4 && c_idx == 0 {
                    bx + btn_w / 2 - lw / 2
                } else {
                    bx + (w - lw) / 2
                };
                draw_text(canvas, tx, by + (btn_h - lh) / 2, label, FontStyle::Ui14Bold, fg);
            }
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let pad = 12;
        let disp_h = 88;
        let seg_r = Rect::new(rect.x + pad, rect.y + 8, 108, 22);
        if seg_r.contains(mx, my) {
            self.scientific = mx >= seg_r.x + seg_r.w / 2;
            return AppAction::None;
        }

        let mut basic_y = rect.y + disp_h;
        if self.scientific {
            let sci_gap = 6;
            let sci_h = 30;
            let sci_w = (rect.w - pad * 2 - sci_gap * 5) / 6;
            for (r_idx, row) in SCI_BUTTONS.iter().enumerate() {
                for (c_idx, &label) in row.iter().enumerate() {
                    let bx = rect.x + pad + (c_idx as i32) * (sci_w + sci_gap);
                    let by = basic_y + (r_idx as i32) * (sci_h + sci_gap);
                    if mx >= bx && mx < bx + sci_w && my >= by && my < by + sci_h {
                        self.press_label(label);
                        return AppAction::None;
                    }
                }
            }
            basic_y += 2 * (sci_h + sci_gap) + 2;
        }

        let gap = 8;
        let cols = 4;
        let rows = 5;
        let btn_w = (rect.w - pad * 2 - gap * (cols - 1)) / cols;
        let btn_h = ((rect.bottom() - basic_y - pad - gap * (rows - 1)) / rows).max(26);

        for (r_idx, row) in BUTTONS.iter().enumerate() {
            for (c_idx, &label) in row.iter().enumerate() {
                if label.is_empty() {
                    continue;
                }
                let bx = rect.x + pad + (c_idx as i32) * (btn_w + gap);
                let by = basic_y + (r_idx as i32) * (btn_h + gap);
                let w = if r_idx == 4 && c_idx == 0 {
                    btn_w * 2 + gap
                } else {
                    btn_w
                };
                if mx >= bx && mx < bx + w && my >= by && my < by + btn_h {
                    self.press_label(label);
                    return AppAction::None;
                }
            }
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            self.scientific = !self.scientific;
            return AppAction::None;
        }
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let mut buf = [0u8; 4];
                self.press_label(c.encode_utf8(&mut buf));
            }
            KeyCode::Char('.') | KeyCode::Char(',') => self.press_label("."),
            KeyCode::Char('+') => self.press_label("+"),
            KeyCode::Char('-') => self.press_label("−"),
            KeyCode::Char('*') => self.press_label("×"),
            KeyCode::Char('/') => self.press_label("÷"),
            KeyCode::Char('%') => self.press_label("%"),
            KeyCode::Char('^') => self.press_label("^"),
            KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Escape => self.press_label("C"),
            KeyCode::Enter | KeyCode::Char('=') => self.press_label("="),
            KeyCode::Backspace => self.press_label("DEL"),
            _ => {}
        }
        AppAction::None
    }
}

pub fn parse_f64(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return None;
    }
    let mut parts = rest.split('.');
    let int_part = parts.next()?;
    let frac_part = parts.next();
    if parts.next().is_some() {
        return None;
    }

    let mut val = 0.0f64;
    for b in int_part.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10.0 + (b - b'0') as f64;
    }
    if let Some(frac) = frac_part {
        let mut mul = 0.1f64;
        for b in frac.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            val += (b - b'0') as f64 * mul;
            mul *= 0.1;
        }
    }
    Some(if neg { -val } else { val })
}

pub fn format_f64(v: f64) -> String {
    if v.is_nan() || v.is_infinite() {
        return String::from("Error");
    }
    let neg = v < 0.0;
    let abs = if neg { -v } else { v };
    if abs >= 1e12 {
        return String::from("Overflow");
    }
    // Round to 6 decimal places using integer scaling
    let scaled = (abs * 1_000_000.0 + 0.5) as u64;
    let int_part = scaled / 1_000_000;
    let frac_part = scaled % 1_000_000;

    if frac_part == 0 {
        if neg && int_part > 0 {
            format!("-{}", int_part)
        } else {
            format!("{}", int_part)
        }
    } else {
        let mut frac_str = format!("{:06}", frac_part);
        while frac_str.ends_with('0') {
            frac_str.pop();
        }
        if neg {
            format!("-{}.{}", int_part, frac_str)
        } else {
            format!("{}.{}", int_part, frac_str)
        }
    }
}

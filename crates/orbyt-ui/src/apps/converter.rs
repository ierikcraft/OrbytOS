use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::calculator::{format_f64, parse_f64};
use crate::apps::AppAction;
use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConvCategory {
    Length,
    Weight,
    Temperature,
    Data,
    Programmer,
}

impl ConvCategory {
    const ALL: [ConvCategory; 5] = [
        ConvCategory::Length,
        ConvCategory::Weight,
        ConvCategory::Temperature,
        ConvCategory::Data,
        ConvCategory::Programmer,
    ];

    fn label(self) -> &'static str {
        match self {
            ConvCategory::Length => "Longitud",
            ConvCategory::Weight => "Peso",
            ConvCategory::Temperature => "Temp",
            ConvCategory::Data => "Datos",
            ConvCategory::Programmer => "Prog",
        }
    }

    fn units(self) -> &'static [(&'static str, &'static str, f64)] {
        match self {
            ConvCategory::Length => &[
                ("m", "Metros", 1.0),
                ("km", "Kilómetros", 1000.0),
                ("cm", "Centímetros", 0.01),
                ("mi", "Millas", 1609.344),
                ("ft", "Pies", 0.3048),
                ("in", "Pulgadas", 0.0254),
            ],
            ConvCategory::Weight => &[
                ("kg", "Kilogramos", 1.0),
                ("g", "Gramos", 0.001),
                ("lb", "Libras", 0.45359237),
                ("oz", "Onzas", 0.0283495),
                ("t", "Toneladas", 1000.0),
            ],
            ConvCategory::Temperature => &[
                ("°C", "Celsius", 1.0),
                ("°F", "Fahrenheit", 1.0),
                ("K", "Kelvin", 1.0),
            ],
            ConvCategory::Data => &[
                ("B", "Bytes", 1.0),
                ("KB", "Kilobytes", 1024.0),
                ("MB", "Megabytes", 1048576.0),
                ("GB", "Gigabytes", 1073741824.0),
                ("TB", "Terabytes", 1099511627776.0),
            ],
            ConvCategory::Programmer => &[
                ("DEC", "Decimal", 10.0),
                ("HEX", "Hexadecimal", 16.0),
                ("BIN", "Binario", 2.0),
                ("OCT", "Octal", 8.0),
            ],
        }
    }
}

pub struct ConverterApp {
    category: ConvCategory,
    source_unit: usize,
    input: String,
}

impl ConverterApp {
    pub fn new() -> Self {
        Self {
            category: ConvCategory::Length,
            source_unit: 0,
            input: String::new(),
        }
    }

    fn convert_rows(&self) -> Vec<(&'static str, &'static str, String)> {
        let units = self.category.units();
        let mut rows = Vec::with_capacity(units.len());

        if self.category == ConvCategory::Programmer {
            let radix = match self.source_unit {
                1 => 16,
                2 => 2,
                3 => 8,
                _ => 10,
            };
            let cleaned = self.input.trim().trim_start_matches("0x").trim_start_matches("0b");
            let parsed = if cleaned.is_empty() {
                Some(0u64)
            } else {
                u64::from_str_radix(cleaned, radix).ok()
            };
            for (i, &(short, name, _)) in units.iter().enumerate() {
                let val_s = match parsed {
                    Some(v) => match i {
                        1 => format!("0x{:X}", v),
                        2 => format!("0b{:b}", v),
                        3 => format!("0o{:o}", v),
                        _ => format!("{}", v),
                    },
                    None => String::from("Entrada inválida"),
                };
                rows.push((short, name, val_s));
            }
            return rows;
        }

        let Some(val) = parse_f64(&self.input) else {
            for &(short, name, _) in units {
                rows.push((short, name, String::from("—")));
            }
            return rows;
        };

        if self.category == ConvCategory::Temperature {
            let celsius = match self.source_unit {
                1 => (val - 32.0) * 5.0 / 9.0,
                2 => val - 273.15,
                _ => val,
            };
            let vals = [celsius, celsius * 9.0 / 5.0 + 32.0, celsius + 273.15];
            for (i, &(short, name, _)) in units.iter().enumerate() {
                rows.push((short, name, format_f64(vals[i])));
            }
            return rows;
        }

        let src_factor = units[self.source_unit.min(units.len() - 1)].2;
        let base = val * src_factor;
        for &(short, name, factor) in units {
            rows.push((short, name, format_f64(base / factor)));
        }
        rows
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Top category pills
        let cat_w = 88;
        let gap = 8;
        let cx0 = rect.x + (rect.w - (cat_w * 5 + gap * 4)) / 2;
        let cy = rect.y + 12;
        for (i, &cat) in ConvCategory::ALL.iter().enumerate() {
            let bx = cx0 + i as i32 * (cat_w + gap);
            let active = self.category == cat;
            fill_rounded_rect(
                canvas,
                bx,
                cy,
                cat_w,
                28,
                7,
                if active { theme.accent } else { theme.surface_elevated },
            );
            if !active {
                stroke_rounded_rect(canvas, bx, cy, cat_w, 28, 7, theme.divider);
            }
            let (lw, _) = measure_text(cat.label(), FontStyle::Ui12);
            draw_text(
                canvas,
                bx + (cat_w - lw) / 2,
                cy + 7,
                cat.label(),
                FontStyle::Ui12,
                if active { Color::WHITE } else { theme.text_primary },
            );
        }

        // Input box
        let ix = rect.x + 22;
        let iw = rect.w - 44;
        let iy = rect.y + 54;
        fill_rounded_rect(canvas, ix, iy, iw, 48, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, ix, iy, iw, 48, 10, theme.accent);

        let units = self.category.units();
        let src_short = units[self.source_unit.min(units.len() - 1)].0;
        let val_str = if self.input.is_empty() { "0" } else { &self.input };
        draw_text_clipped(canvas, ix + 16, iy + 11, iw - 140, val_str, FontStyle::Ui14Bold, theme.text_primary);

        let clear_w = 62;
        let clear_x = ix + iw - clear_w - 10;
        fill_rounded_rect(canvas, clear_x, iy + 11, clear_w, 26, 6, theme.window_bg);
        stroke_rounded_rect(canvas, clear_x, iy + 11, clear_w, 26, 6, theme.divider);
        draw_text(canvas, clear_x + 11, iy + 17, "Borrar", FontStyle::Ui12, theme.text_secondary);

        let (uw, _) = measure_text(src_short, FontStyle::Ui12);
        let badge_x = clear_x - uw - 24;
        fill_rounded_rect(canvas, badge_x, iy + 12, uw + 16, 24, 6, theme.accent.with_alpha(45));
        draw_text(canvas, badge_x + 8, iy + 17, src_short, FontStyle::Ui12, theme.accent);

        // Unit selector pills
        let mut ux = ix;
        let uy = iy + 60;
        for (i, &(short, _, _)) in units.iter().enumerate() {
            let (sw, _) = measure_text(short, FontStyle::Ui12);
            let pw = (sw + 20).max(46);
            let sel = i == self.source_unit;
            fill_rounded_rect(
                canvas,
                ux,
                uy,
                pw,
                26,
                7,
                if sel { theme.accent } else { theme.surface_elevated },
            );
            if !sel {
                stroke_rounded_rect(canvas, ux, uy, pw, 26, 7, theme.divider);
            }
            draw_text(
                canvas,
                ux + (pw - sw) / 2,
                uy + 6,
                short,
                FontStyle::Ui12,
                if sel { Color::WHITE } else { theme.text_primary },
            );
            ux += pw + 8;
        }

        // Conversion result cards (2 columns)
        let rows = self.convert_rows();
        let col_gap = 12;
        let col_w = (iw - col_gap) / 2;
        let gy = uy + 40;
        for (i, (short, name, val_s)) in rows.iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let cx = ix + col * (col_w + col_gap);
            let cy_c = gy + row * 56;
            let active = i == self.source_unit;

            fill_rounded_rect(canvas, cx, cy_c, col_w, 48, 9, theme.surface_elevated);
            stroke_rounded_rect(
                canvas,
                cx,
                cy_c,
                col_w,
                48,
                9,
                if active { theme.accent } else { theme.divider },
            );
            let hdr = format!("{} ({})", name, short);
            draw_text_clipped(canvas, cx + 12, cy_c + 7, col_w - 24, &hdr, FontStyle::Ui12, theme.text_muted);
            draw_text_clipped(
                canvas,
                cx + 12,
                cy_c + 24,
                col_w - 24,
                val_s,
                FontStyle::Mono14,
                if active { theme.accent } else { theme.text_primary },
            );
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let cat_w = 88;
        let gap = 8;
        let cx0 = rect.x + (rect.w - (cat_w * 5 + gap * 4)) / 2;
        let cy = rect.y + 12;
        if my >= cy && my <= cy + 28 {
            for (i, &cat) in ConvCategory::ALL.iter().enumerate() {
                let bx = cx0 + i as i32 * (cat_w + gap);
                if mx >= bx && mx < bx + cat_w {
                    self.category = cat;
                    self.source_unit = 0;
                    self.input.clear();
                    return AppAction::None;
                }
            }
        }

        let ix = rect.x + 22;
        let iw = rect.w - 44;
        let iy = rect.y + 54;
        let clear_x = ix + iw - 72;
        if my >= iy + 11 && my <= iy + 37 && mx >= clear_x && mx <= clear_x + 62 {
            self.input.clear();
            return AppAction::None;
        }

        let units = self.category.units();
        let mut ux = ix;
        let uy = iy + 60;
        if my >= uy && my <= uy + 26 {
            for (i, &(short, _, _)) in units.iter().enumerate() {
                let (sw, _) = measure_text(short, FontStyle::Ui12);
                let pw = (sw + 20).max(46);
                if mx >= ux && mx < ux + pw {
                    self.source_unit = i;
                    return AppAction::None;
                }
                ux += pw + 8;
            }
        }

        let col_gap = 12;
        let col_w = (iw - col_gap) / 2;
        let gy = uy + 40;
        for i in 0..units.len() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let cx = ix + col * (col_w + col_gap);
            let cy_c = gy + row * 56;
            if mx >= cx && mx < cx + col_w && my >= cy_c && my < cy_c + 48 {
                self.source_unit = i;
                return AppAction::None;
            }
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Escape | KeyCode::Delete => {
                self.input.clear();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt => {
                if self.input.len() >= 18 {
                    return AppAction::None;
                }
                if self.category == ConvCategory::Programmer {
                    let ok = match self.source_unit {
                        1 => c.is_ascii_hexdigit(),
                        2 => matches!(c, '0' | '1'),
                        3 => matches!(c, '0'..='7'),
                        _ => c.is_ascii_digit(),
                    };
                    if ok {
                        self.input.push(c.to_ascii_uppercase());
                    }
                } else if c.is_ascii_digit()
                    || (c == '.' && !self.input.contains('.'))
                    || (c == '-' && self.input.is_empty() && self.category == ConvCategory::Temperature)
                {
                    self.input.push(c);
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

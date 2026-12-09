use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, rtc};

use crate::apps::AppAction;
use crate::theme::{Theme, ThemeMode};

const CAL_PATH: &str = "/Users/orbyt/calendar.txt";

#[derive(Clone)]
struct CalEvent {
    year: u16,
    month: u8,
    day: u8,
    title: String,
}

pub struct CalendarApp {
    view_year: u16,
    view_month: u8,
    selected_day: u8,
    events: Vec<CalEvent>,
    input: String,
    input_focused: bool,
}

impl CalendarApp {
    pub fn new() -> Self {
        let now = rtc::read_datetime();
        let mut app = Self {
            view_year: now.year,
            view_month: now.month,
            selected_day: now.day,
            events: Vec::new(),
            input: String::new(),
            input_focused: true,
        };
        app.load_events();
        app
    }

    fn load_events(&mut self) {
        self.events.clear();
        if let Ok(raw) = fs::read_to_string(CAL_PATH) {
            for line in raw.lines() {
                if let Some((date_s, title)) = line.split_once('|') {
                    let mut p = date_s.split('-');
                    if let (Some(ys), Some(ms), Some(ds)) = (p.next(), p.next(), p.next()) {
                        if let (Ok(y), Ok(m), Ok(d)) =
                            (ys.parse::<u16>(), ms.parse::<u8>(), ds.parse::<u8>())
                        {
                            let t = title.trim();
                            if !t.is_empty() {
                                self.events.push(CalEvent {
                                    year: y,
                                    month: m,
                                    day: d,
                                    title: String::from(t),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn save_events(&self) {
        let mut out = String::new();
        for ev in &self.events {
            out.push_str(&format!(
                "{:04}-{:02}-{:02}|{}\n",
                ev.year, ev.month, ev.day, ev.title
            ));
        }
        let _ = fs::write_file(CAL_PATH, out.as_bytes());
    }

    fn add_selected_event(&mut self) {
        let t = self.input.trim().to_string();
        if t.is_empty() {
            return;
        }
        self.events.push(CalEvent {
            year: self.view_year,
            month: self.view_month,
            day: self.selected_day,
            title: t,
        });
        self.input.clear();
        self.save_events();
    }

    fn has_event(&self, y: u16, m: u8, d: u8) -> bool {
        self.events
            .iter()
            .any(|e| e.year == y && e.month == m && e.day == d)
    }

    fn selected_indices(&self) -> Vec<usize> {
        self.events
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.year == self.view_year && e.month == self.view_month && e.day == self.selected_day
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn step_month(&mut self, delta: i32) {
        if delta < 0 {
            if self.view_month == 1 {
                self.view_month = 12;
                self.view_year = self.view_year.saturating_sub(1).max(2000);
            } else {
                self.view_month -= 1;
            }
        } else if self.view_month == 12 {
            self.view_month = 1;
            self.view_year = (self.view_year + 1).min(2099);
        } else {
            self.view_month += 1;
        }
        let max_d = days_in_month(self.view_year, self.view_month);
        if self.selected_day > max_d {
            self.selected_day = max_d;
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &crate::apps::AppContext) {
        let side_w = 222;
        let main_w = (rect.w - side_w).max(200);
        let today = rtc::read_datetime();

        canvas.fill_rect(rect.x, rect.y, main_w, rect.h, theme.window_bg);
        canvas.fill_rect(rect.x + main_w, rect.y, side_w, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + main_w, rect.y, 1, rect.h, theme.divider);

        // Header bar
        let hx = rect.x + 18;
        let hy = rect.y + 14;
        let header_w = main_w - 36;
        let title_s = format!("{} {}", month_name_es(self.view_month), self.view_year);
        draw_text(canvas, hx, hy + 4, &title_s, FontStyle::Ui14Bold, theme.text_primary);

        let next_x = hx + header_w - 28;
        let prev_x = next_x - 32;
        let today_x = prev_x - 54;

        for (bx, bw, lbl) in [(today_x, 48, "Hoy"), (prev_x, 26, "<"), (next_x, 26, ">")] {
            fill_rounded_rect(canvas, bx, hy, bw, 24, 6, theme.surface_elevated);
            stroke_rounded_rect(canvas, bx, hy, bw, 24, 6, theme.divider);
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            draw_text(canvas, bx + (bw - lw) / 2, hy + 5, lbl, FontStyle::Ui12, theme.text_primary);
        }

        // Weekday header
        let col_w = (header_w / 7).max(28);
        let grid_x = rect.x + (main_w - col_w * 7) / 2;
        let wy = hy + 36;
        let wdays = ["Lun", "Mar", "Mié", "Jue", "Vie", "Sáb", "Dom"];
        for (i, wlbl) in wdays.iter().enumerate() {
            let (lw, _) = measure_text(wlbl, FontStyle::Ui12);
            let fg = if i >= 5 { theme.text_muted } else { theme.text_secondary };
            draw_text(canvas, grid_x + i as i32 * col_w + (col_w - lw) / 2, wy, wlbl, FontStyle::Ui12, fg);
        }

        // 6x7 day cells
        let first_wd = weekday_mon0(self.view_year, self.view_month, 1) as i32;
        let total_days = days_in_month(self.view_year, self.view_month);
        let cell_h = ((rect.h - 92) / 6).clamp(32, 52);
        let gy = wy + 24;

        for d in 1..=total_days {
            let idx = first_wd + (d as i32 - 1);
            let row = idx / 7;
            let col = idx % 7;
            let cx = grid_x + col * col_w;
            let cy = gy + row * cell_h;

            let is_today = self.view_year == today.year && self.view_month == today.month && d == today.day;
            let is_sel = d == self.selected_day;
            let has_ev = self.has_event(self.view_year, self.view_month, d);

            let box_r = Rect::new(cx + 3, cy + 2, col_w - 6, cell_h - 4);
            if is_sel {
                fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 8, theme.accent);
            } else if is_today {
                fill_rounded_rect(
                    canvas,
                    box_r.x,
                    box_r.y,
                    box_r.w,
                    box_r.h,
                    8,
                    theme.accent.with_alpha(48),
                );
                stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 8, theme.accent);
            }

            let d_str = format!("{}", d);
            let (dw, _) = measure_text(&d_str, FontStyle::Ui14);
            let num_col = if is_sel {
                Color::WHITE
            } else if is_today {
                theme.accent
            } else if col >= 5 {
                theme.text_secondary
            } else {
                theme.text_primary
            };
            draw_text(
                canvas,
                box_r.x + (box_r.w - dw) / 2,
                box_r.y + (box_r.h - 18) / 2 - if has_ev { 2 } else { 0 },
                &d_str,
                if is_today || is_sel { FontStyle::Ui14Bold } else { FontStyle::Ui14 },
                num_col,
            );
            if has_ev {
                fill_circle_aa(
                    canvas,
                    box_r.x + box_r.w / 2,
                    box_r.bottom() - 6,
                    2,
                    if is_sel { Color::WHITE } else { theme.accent },
                );
            }
        }

        // Right Sidebar: Events for selected day
        let sx = rect.x + main_w + 14;
        let sw = side_w - 28;
        let sel_hdr = format!("{} de {}", self.selected_day, month_name_es(self.view_month));
        draw_text_clipped(canvas, sx, rect.y + 16, sw, &sel_hdr, FontStyle::Ui14Bold, theme.text_primary);
        draw_text(canvas, sx, rect.y + 38, "Eventos del día", FontStyle::Ui12, theme.text_secondary);
        canvas.fill_rect(sx, rect.y + 58, sw, 1, theme.divider);

        let indices = self.selected_indices();
        let mut ey = rect.y + 68;
        if indices.is_empty() {
            draw_text_clipped(canvas, sx, ey + 6, sw, "Sin eventos programados", FontStyle::Ui12, theme.text_muted);
        } else {
            for &ev_idx in indices.iter().take(6) {
                let row_r = Rect::new(sx, ey, sw, 34);
                let bg = if theme.mode == ThemeMode::Dark {
                    Color::rgb(38, 42, 52)
                } else {
                    Color::WHITE
                };
                fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, bg);
                stroke_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, theme.divider);
                canvas.fill_rect(row_r.x + 6, row_r.y + 7, 3, 20, theme.accent);
                draw_text_clipped(
                    canvas,
                    row_r.x + 14,
                    row_r.y + 9,
                    sw - 38,
                    &self.events[ev_idx].title,
                    FontStyle::Ui12,
                    theme.text_primary,
                );
                draw_text(
                    canvas,
                    row_r.right() - 16,
                    row_r.y + 8,
                    "×",
                    FontStyle::Ui14,
                    theme.text_muted,
                );
                ey += 40;
            }
        }

        // Bottom Add Event input bar
        let in_y = rect.bottom() - 44;
        let add_w = 28;
        let in_w = sw - add_w - 6;
        fill_rounded_rect(canvas, sx, in_y, in_w, 28, 7, theme.window_bg);
        stroke_rounded_rect(
            canvas,
            sx,
            in_y,
            in_w,
            28,
            7,
            if self.input_focused { theme.accent } else { theme.divider },
        );
        if self.input.is_empty() {
            draw_text_clipped(canvas, sx + 8, in_y + 7, in_w - 14, "Nuevo evento...", FontStyle::Ui12, theme.text_muted);
        } else {
            draw_text_clipped(canvas, sx + 8, in_y + 7, in_w - 14, &self.input, FontStyle::Ui12, theme.text_primary);
        }
        if self.input_focused && ctx.cursor_blink_on {
            let cw = measure_text(&self.input, FontStyle::Ui12).0.min(in_w - 16);
            canvas.fill_rect(sx + 8 + cw + 1, in_y + 6, 2, 16, theme.accent);
        }

        fill_rounded_rect(canvas, sx + in_w + 6, in_y, add_w, 28, 7, theme.accent);
        draw_text(canvas, sx + in_w + 15, in_y + 6, "+", FontStyle::Ui14Bold, Color::WHITE);
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let side_w = 222;
        let main_w = (rect.w - side_w).max(200);
        let hx = rect.x + 18;
        let hy = rect.y + 14;
        let header_w = main_w - 36;
        let next_x = hx + header_w - 28;
        let prev_x = next_x - 32;
        let today_x = prev_x - 54;

        if my >= hy && my <= hy + 26 {
            if mx >= today_x && mx < today_x + 48 {
                let now = rtc::read_datetime();
                self.view_year = now.year;
                self.view_month = now.month;
                self.selected_day = now.day;
                return AppAction::None;
            }
            if mx >= prev_x && mx < prev_x + 26 {
                self.step_month(-1);
                return AppAction::None;
            }
            if mx >= next_x && mx < next_x + 26 {
                self.step_month(1);
                return AppAction::None;
            }
        }

        // Day cells
        let col_w = (header_w / 7).max(28);
        let grid_x = rect.x + (main_w - col_w * 7) / 2;
        let cell_h = ((rect.h - 92) / 6).clamp(32, 52);
        let gy = hy + 60;
        let first_wd = weekday_mon0(self.view_year, self.view_month, 1) as i32;
        let total_days = days_in_month(self.view_year, self.view_month);
        if mx >= grid_x && mx < grid_x + col_w * 7 && my >= gy && my < gy + cell_h * 6 {
            let col = (mx - grid_x) / col_w;
            let row = (my - gy) / cell_h;
            let cell = row * 7 + col - first_wd + 1;
            if cell >= 1 && cell <= total_days as i32 {
                self.selected_day = cell as u8;
            }
            return AppAction::None;
        }

        // Sidebar interactions
        let sx = rect.x + main_w + 14;
        let sw = side_w - 28;
        let in_y = rect.bottom() - 44;
        let add_w = 28;
        let in_w = sw - add_w - 6;

        if my >= in_y && my <= in_y + 28 {
            if mx >= sx + in_w + 6 && mx <= sx + sw {
                self.add_selected_event();
                return AppAction::None;
            }
            if mx >= sx && mx < sx + in_w {
                self.input_focused = true;
                return AppAction::None;
            }
        }

        let indices = self.selected_indices();
        let mut ey = rect.y + 68;
        for &ev_idx in indices.iter().take(6) {
            let row_r = Rect::new(sx, ey, sw, 34);
            if row_r.contains(mx, my) && mx >= row_r.right() - 24 {
                self.events.remove(ev_idx);
                self.save_events();
                return AppAction::None;
            }
            ey += 40;
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Enter => {
                self.add_selected_event();
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Left => {
                if self.selected_day > 1 {
                    self.selected_day -= 1;
                }
            }
            KeyCode::Right => {
                let max_d = days_in_month(self.view_year, self.view_month);
                if self.selected_day < max_d {
                    self.selected_day += 1;
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && self.input.len() < 42 => {
                if !c.is_control() && c != '|' {
                    self.input.push(c);
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

fn is_leap_year(y: u16) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: u16, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap_year(y) { 29 } else { 28 },
        _ => 30,
    }
}

fn month_name_es(m: u8) -> &'static str {
    match m {
        1 => "Enero",
        2 => "Febrero",
        3 => "Marzo",
        4 => "Abril",
        5 => "Mayo",
        6 => "Junio",
        7 => "Julio",
        8 => "Agosto",
        9 => "Septiembre",
        10 => "Octubre",
        11 => "Noviembre",
        12 => "Diciembre",
        _ => "Mes",
    }
}

/// Returns 0 = Monday .. 6 = Sunday for any Gregorian date.
fn weekday_mon0(year: u16, month: u8, day: u8) -> u8 {
    const T: [u16; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    if month < 3 {
        y = y.saturating_sub(1);
    }
    let idx = (month as usize).saturating_sub(1).min(11);
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[idx] + day as u16) % 7;
    ((sun0 + 6) % 7) as u8
}

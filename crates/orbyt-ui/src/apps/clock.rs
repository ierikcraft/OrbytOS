use alloc::format;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa, fill_rounded_rect, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{rtc, timer};

use crate::apps::AppAction;
use crate::theme::{Theme, ThemeMode};

// Precomputed sin(i * 6 deg) * 1024 for 60 clock positions (0 = 12 o'clock clockwise -> dx=sin, dy=-cos)
const SIN60: [i32; 60] = [
    0, 107, 213, 316, 416, 512, 602, 685, 761, 828, 887, 935, 974, 1002, 1018, 1024, 1018, 1002,
    974, 935, 887, 828, 761, 685, 602, 512, 416, 316, 213, 107, 0, -107, -213, -316, -416, -512,
    -602, -685, -761, -828, -887, -935, -974, -1002, -1018, -1024, -1018, -1002, -974, -935, -887,
    -828, -761, -685, -602, -512, -416, -316, -213, -107,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClockTab {
    World,
    Stopwatch,
    Timer,
}

pub struct ClockApp {
    tab: ClockTab,
    sw_running: bool,
    sw_start_ms: u64,
    sw_accum_ms: u64,
    sw_laps: Vec<u64>,
    timer_running: bool,
    timer_total_ms: u64,
    timer_rem_ms: u64,
    timer_last_tick_ms: u64,
    timer_done: bool,
}

impl ClockApp {
    pub fn new() -> Self {
        Self {
            tab: ClockTab::World,
            sw_running: false,
            sw_start_ms: 0,
            sw_accum_ms: 0,
            sw_laps: Vec::new(),
            timer_running: false,
            timer_total_ms: 5 * 60 * 1000,
            timer_rem_ms: 5 * 60 * 1000,
            timer_last_tick_ms: 0,
            timer_done: false,
        }
    }

    pub fn needs_fast_tick(&self) -> bool {
        self.sw_running || self.timer_running
    }

    pub fn tick(&mut self) {
        if self.timer_running {
            let now = timer::uptime_ms();
            let elapsed = now.saturating_sub(self.timer_last_tick_ms);
            self.timer_last_tick_ms = now;
            if elapsed >= self.timer_rem_ms {
                self.timer_rem_ms = 0;
                self.timer_running = false;
                self.timer_done = true;
            } else {
                self.timer_rem_ms -= elapsed;
            }
        }
    }

    fn stopwatch_elapsed_ms(&self) -> u64 {
        if self.sw_running {
            self.sw_accum_ms + timer::uptime_ms().saturating_sub(self.sw_start_ms)
        } else {
            self.sw_accum_ms
        }
    }

    fn toggle_stopwatch(&mut self) {
        if self.sw_running {
            self.sw_accum_ms = self.stopwatch_elapsed_ms();
            self.sw_running = false;
        } else {
            self.sw_start_ms = timer::uptime_ms();
            self.sw_running = true;
        }
    }

    fn toggle_timer(&mut self) {
        if self.timer_rem_ms == 0 {
            self.timer_rem_ms = self.timer_total_ms;
            self.timer_done = false;
        }
        if self.timer_running {
            self.tick();
            self.timer_running = false;
        } else {
            self.timer_last_tick_ms = timer::uptime_ms();
            self.timer_running = true;
            self.timer_done = false;
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Segmented control
        let seg_w = 342;
        let seg_h = 28;
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        fill_rounded_rect(canvas, seg_x, seg_y, seg_w, seg_h, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, seg_x, seg_y, seg_w, seg_h, 8, theme.divider);

        let tabs = [
            (ClockTab::World, "Reloj"),
            (ClockTab::Stopwatch, "Cronómetro"),
            (ClockTab::Timer, "Temporizador"),
        ];
        let tab_w = seg_w / 3;
        for (i, &(t, lbl)) in tabs.iter().enumerate() {
            let tx = seg_x + i as i32 * tab_w;
            if self.tab == t {
                fill_rounded_rect(canvas, tx + 2, seg_y + 2, tab_w - 4, seg_h - 4, 6, theme.accent);
            }
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            let fg = if self.tab == t { Color::WHITE } else { theme.text_secondary };
            draw_text(canvas, tx + (tab_w - lw) / 2, seg_y + 7, lbl, FontStyle::Ui12, fg);
        }

        match self.tab {
            ClockTab::World => self.render_world(canvas, rect, theme),
            ClockTab::Stopwatch => self.render_stopwatch(canvas, rect, theme),
            ClockTab::Timer => self.render_timer(canvas, rect, theme),
        }
    }

    fn render_world(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let dt = rtc::read_datetime();
        let cx = rect.x + 148;
        let cy = rect.y + 206;
        let r = 92;

        let dial_bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(36, 40, 50)
        } else {
            Color::WHITE
        };
        fill_circle_aa(canvas, cx, cy, r + 4, theme.surface_elevated);
        fill_circle_aa(canvas, cx, cy, r, dial_bg);
        stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, r * 16, 20, theme.divider);

        for i in 0..12 {
            let pos = i * 5;
            let sin_v = SIN60[pos];
            let cos_v = SIN60[(pos + 15) % 60];
            let r_in = if i % 3 == 0 { 74 } else { 80 };
            let x1 = cx + (sin_v * r_in) / 1024;
            let y1 = cy - (cos_v * r_in) / 1024;
            let x2 = cx + (sin_v * 86) / 1024;
            let y2 = cy - (cos_v * 86) / 1024;
            draw_line_aa(
                canvas,
                x1,
                y1,
                x2,
                y2,
                if i % 3 == 0 { 28 } else { 16 },
                theme.text_secondary,
            );
        }

        let sec_pos = (dt.second as usize) % 60;
        let min_pos = (dt.minute as usize) % 60;
        let hr_pos = (((dt.hour as usize % 12) * 5) + (dt.minute as usize / 12)) % 60;

        let draw_hand = |c: &mut Canvas, pos: usize, len: i32, w16: i32, col: Color| {
            let sin_v = SIN60[pos];
            let cos_v = SIN60[(pos + 15) % 60];
            let hx = cx + (sin_v * len) / 1024;
            let hy = cy - (cos_v * len) / 1024;
            draw_line_aa(c, cx, cy, hx, hy, w16, col);
        };

        draw_hand(canvas, hr_pos, 48, 48, theme.text_primary);
        draw_hand(canvas, min_pos, 70, 32, theme.text_primary);
        draw_hand(canvas, sec_pos, 78, 16, Color::rgb(255, 138, 28));
        fill_circle_aa(canvas, cx, cy, 4, Color::rgb(255, 138, 28));

        // Digital readout + world time cards on right
        let rx = rect.x + 286;
        let rw = (rect.right() - rx - 24).max(160);
        let time_s = format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        draw_text(canvas, rx, rect.y + 68, &time_s, FontStyle::Display32, theme.text_primary);
        let date_s = format!("{} {} de {} de {}", dt.weekday_es(), dt.day, dt.month_es(), dt.year);
        draw_text_clipped(canvas, rx, rect.y + 110, rw, &date_s, FontStyle::Ui14, theme.text_secondary);

        let zones: [(&str, &str, i32); 4] = [
            ("Madrid (Local)", "CET", 0),
            ("Londres", "GMT -1h", -1),
            ("Nueva York", "EST -6h", -6),
            ("Tokio", "JST +8h", 8),
        ];
        let mut zy = rect.y + 148;
        for &(city, zone_tag, offset) in &zones {
            let h = ((dt.hour as i32 + offset + 24) % 24) as u8;
            fill_rounded_rect(canvas, rx, zy, rw, 44, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, rx, zy, rw, 44, 8, theme.divider);
            draw_text(canvas, rx + 12, zy + 7, city, FontStyle::Ui14Bold, theme.text_primary);
            draw_text(canvas, rx + 12, zy + 25, zone_tag, FontStyle::Ui12, theme.text_muted);
            let zt = format!("{:02}:{:02}", h, dt.minute);
            let (zw, _) = measure_text(&zt, FontStyle::Ui14Bold);
            draw_text(canvas, rx + rw - zw - 12, zy + 13, &zt, FontStyle::Ui14Bold, theme.accent);
            zy += 52;
        }
    }

    fn render_stopwatch(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let ms = self.stopwatch_elapsed_ms();
        let mins = (ms / 60_000) % 100;
        let secs = (ms / 1_000) % 60;
        let cs = (ms / 10) % 100;
        let disp = format!("{:02}:{:02}.{:02}", mins, secs, cs);
        let (dw, _) = measure_text(&disp, FontStyle::Display32);
        draw_text(canvas, rect.x + (rect.w - dw) / 2, rect.y + 72, &disp, FontStyle::Display32, theme.text_primary);

        let btns = [
            if self.sw_running { "Pausar" } else { "Iniciar" },
            "Vuelta",
            "Reiniciar",
        ];
        let bw = 96;
        let gap = 12;
        let bx0 = rect.x + (rect.w - (bw * 3 + gap * 2)) / 2;
        let by = rect.y + 132;
        for (i, lbl) in btns.iter().enumerate() {
            let bx = bx0 + i as i32 * (bw + gap);
            let bg = if i == 0 {
                if self.sw_running { Color::rgb(235, 84, 72) } else { theme.accent }
            } else {
                theme.surface_elevated
            };
            fill_rounded_rect(canvas, bx, by, bw, 32, 8, bg);
            if i != 0 {
                stroke_rounded_rect(canvas, bx, by, bw, 32, 8, theme.divider);
            }
            let (lw, _) = measure_text(lbl, FontStyle::Ui14Bold);
            draw_text(
                canvas,
                bx + (bw - lw) / 2,
                by + 7,
                lbl,
                FontStyle::Ui14Bold,
                if i == 0 { Color::WHITE } else { theme.text_primary },
            );
        }

        // Laps card
        let lx = rect.x + 64;
        let lw = rect.w - 128;
        let ly = rect.y + 186;
        let lh = rect.bottom() - ly - 24;
        fill_rounded_rect(canvas, lx, ly, lw, lh, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, lx, ly, lw, lh, 10, theme.divider);
        draw_text(canvas, lx + 14, ly + 10, "Vueltas registradas", FontStyle::Ui12, theme.text_secondary);

        if self.sw_laps.is_empty() {
            draw_text(canvas, lx + 14, ly + 38, "Pulsa 'Vuelta' durante el conteo", FontStyle::Ui14, theme.text_muted);
        } else {
            let mut ry = ly + 34;
            for (idx, &lap_ms) in self.sw_laps.iter().rev().take(5).enumerate() {
                let lap_num = self.sw_laps.len() - idx;
                let lm = (lap_ms / 60_000) % 100;
                let ls = (lap_ms / 1_000) % 60;
                let lc = (lap_ms / 10) % 100;
                let left = format!("Vuelta {}", lap_num);
                let right = format!("{:02}:{:02}.{:02}", lm, ls, lc);
                draw_text(canvas, lx + 16, ry, &left, FontStyle::Ui14, theme.text_primary);
                let (rw, _) = measure_text(&right, FontStyle::Mono14);
                draw_text(canvas, lx + lw - rw - 16, ry, &right, FontStyle::Mono14, theme.accent);
                ry += 24;
            }
        }
    }

    fn render_timer(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let secs_total = (self.timer_rem_ms + 999) / 1000;
        let mins = secs_total / 60;
        let secs = secs_total % 60;
        let disp = format!("{:02}:{:02}", mins, secs);
        let (dw, _) = measure_text(&disp, FontStyle::Display32);
        draw_text(
            canvas,
            rect.x + (rect.w - dw) / 2,
            rect.y + 68,
            &disp,
            FontStyle::Display32,
            if self.timer_done { Color::rgb(245, 92, 82) } else { theme.text_primary },
        );

        // Progress bar
        let bar_x = rect.x + 74;
        let bar_w = rect.w - 148;
        let bar_y = rect.y + 118;
        fill_rounded_rect(canvas, bar_x, bar_y, bar_w, 8, 4, theme.surface_elevated);
        if self.timer_total_ms > 0 {
            let fill = ((self.timer_rem_ms * bar_w as u64) / self.timer_total_ms) as i32;
            if fill > 4 {
                fill_rounded_rect(canvas, bar_x, bar_y, fill, 8, 4, theme.accent);
            }
        }

        // Preset pills
        let presets = ["1m", "5m", "10m", "25m", "+30s"];
        let pw = 62;
        let pgap = 10;
        let px0 = rect.x + (rect.w - (pw * 5 + pgap * 4)) / 2;
        let py = rect.y + 148;
        for (i, lbl) in presets.iter().enumerate() {
            let px = px0 + i as i32 * (pw + pgap);
            fill_rounded_rect(canvas, px, py, pw, 28, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, px, py, pw, 28, 7, theme.divider);
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            draw_text(canvas, px + (pw - lw) / 2, py + 7, lbl, FontStyle::Ui12, theme.text_primary);
        }

        // Start/Pause & Reset buttons
        let bw = 120;
        let bgap = 16;
        let bx0 = rect.x + (rect.w - (bw * 2 + bgap)) / 2;
        let by = rect.y + 202;
        let start_lbl = if self.timer_running { "Pausar" } else { "Iniciar" };
        fill_rounded_rect(
            canvas,
            bx0,
            by,
            bw,
            34,
            8,
            if self.timer_running { Color::rgb(235, 84, 72) } else { theme.accent },
        );
        let (sw, _) = measure_text(start_lbl, FontStyle::Ui14Bold);
        draw_text(canvas, bx0 + (bw - sw) / 2, by + 8, start_lbl, FontStyle::Ui14Bold, Color::WHITE);

        fill_rounded_rect(canvas, bx0 + bw + bgap, by, bw, 34, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, bx0 + bw + bgap, by, bw, 34, 8, theme.divider);
        let (rw, _) = measure_text("Reiniciar", FontStyle::Ui14Bold);
        draw_text(canvas, bx0 + bw + bgap + (bw - rw) / 2, by + 8, "Reiniciar", FontStyle::Ui14Bold, theme.text_primary);

        if self.timer_done {
            let msg = "¡Temporizador completado!";
            let (mw, _) = measure_text(msg, FontStyle::Ui14Bold);
            let pill_w = mw + 32;
            let pill_x = rect.x + (rect.w - pill_w) / 2;
            fill_rounded_rect(canvas, pill_x, rect.y + 266, pill_w, 34, 17, Color::rgb(245, 92, 82).with_alpha(45));
            stroke_rounded_rect(canvas, pill_x, rect.y + 266, pill_w, 34, 17, Color::rgb(245, 92, 82));
            draw_text(canvas, pill_x + 16, rect.y + 274, msg, FontStyle::Ui14Bold, Color::rgb(252, 120, 110));
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let seg_w = 342;
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        let tab_w = seg_w / 3;
        if my >= seg_y && my <= seg_y + 28 && mx >= seg_x && mx < seg_x + seg_w {
            let idx = (mx - seg_x) / tab_w;
            self.tab = match idx {
                0 => ClockTab::World,
                1 => ClockTab::Stopwatch,
                _ => ClockTab::Timer,
            };
            return AppAction::None;
        }

        match self.tab {
            ClockTab::World => {}
            ClockTab::Stopwatch => {
                let bw = 96;
                let gap = 12;
                let bx0 = rect.x + (rect.w - (bw * 3 + gap * 2)) / 2;
                let by = rect.y + 132;
                if my >= by && my <= by + 32 {
                    if mx >= bx0 && mx < bx0 + bw {
                        self.toggle_stopwatch();
                    } else if mx >= bx0 + bw + gap && mx < bx0 + bw * 2 + gap {
                        let cur = self.stopwatch_elapsed_ms();
                        if cur > 0 {
                            self.sw_laps.push(cur);
                        }
                    } else if mx >= bx0 + (bw + gap) * 2 && mx < bx0 + bw * 3 + gap * 2 {
                        self.sw_running = false;
                        self.sw_accum_ms = 0;
                        self.sw_laps.clear();
                    }
                }
            }
            ClockTab::Timer => {
                let pw = 62;
                let pgap = 10;
                let px0 = rect.x + (rect.w - (pw * 5 + pgap * 4)) / 2;
                let py = rect.y + 148;
                if my >= py && my <= py + 28 {
                    let dur_ms = [60_000, 300_000, 600_000, 1_500_000];
                    for (i, &ms) in dur_ms.iter().enumerate() {
                        let px = px0 + i as i32 * (pw + pgap);
                        if mx >= px && mx < px + pw {
                            self.timer_running = false;
                            self.timer_total_ms = ms;
                            self.timer_rem_ms = ms;
                            self.timer_done = false;
                            return AppAction::None;
                        }
                    }
                    let px_plus = px0 + 4 * (pw + pgap);
                    if mx >= px_plus && mx < px_plus + pw {
                        self.timer_total_ms += 30_000;
                        self.timer_rem_ms += 30_000;
                        self.timer_done = false;
                    }
                }

                let bw = 120;
                let bgap = 16;
                let bx0 = rect.x + (rect.w - (bw * 2 + bgap)) / 2;
                let by = rect.y + 202;
                if my >= by && my <= by + 34 {
                    if mx >= bx0 && mx < bx0 + bw {
                        self.toggle_timer();
                    } else if mx >= bx0 + bw + bgap && mx < bx0 + bw * 2 + bgap {
                        self.timer_running = false;
                        self.timer_rem_ms = self.timer_total_ms;
                        self.timer_done = false;
                    }
                }
            }
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if key.code == KeyCode::Char(' ') {
            match self.tab {
                ClockTab::Stopwatch => self.toggle_stopwatch(),
                ClockTab::Timer => self.toggle_timer(),
                ClockTab::World => {}
            }
        }
        AppAction::None
    }
}

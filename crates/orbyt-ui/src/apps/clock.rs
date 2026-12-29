use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, fill_circle_aa, fill_rounded_rect, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, rtc, timer};

use crate::apps::{AppAction, AppId};
use crate::notifications::{self, NotifKind};
use crate::theme::{Theme, ThemeMode};
use crate::{i18n, prefs};

const ALARMS_PATH: &str = "/Users/orbyt/.clock_alarms.txt";

#[derive(Clone)]
struct Alarm {
    enabled: bool,
    hour: u8,
    minute: u8,
    label: String,
}

struct AlarmStore {
    loaded: bool,
    alarms: Vec<Alarm>,
    last_fired_key: u32,
}

static ALARMS: SpinLock<AlarmStore> = SpinLock::new(AlarmStore {
    loaded: false,
    alarms: Vec::new(),
    last_fired_key: u32::MAX,
});

fn load_alarms_locked(s: &mut AlarmStore) {
    if s.loaded {
        return;
    }
    s.loaded = true;
    if let Ok(raw) = fs::read_to_string(ALARMS_PATH) {
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let mut parts = t.splitn(4, '|');
            let en = parts.next().unwrap_or("1") != "0";
            let h = parts.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0) % 24;
            let m = parts.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0) % 60;
            let lbl = parts.next().unwrap_or("Alarma").trim();
            s.alarms.push(Alarm {
                enabled: en,
                hour: h,
                minute: m,
                label: if lbl.is_empty() {
                    String::from("Alarma")
                } else {
                    String::from(lbl)
                },
            });
        }
    }
}

fn save_alarms_slice(list: &[Alarm]) {
    let mut out = String::new();
    for a in list {
        out.push_str(&format!(
            "{}|{:02}|{:02}|{}\n",
            if a.enabled { 1 } else { 0 },
            a.hour % 24,
            a.minute % 60,
            a.label.replace(['|', '\n', '\r'], " ")
        ));
    }
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(ALARMS_PATH, out.as_bytes());
    persist::mark_dirty();
}

fn alarms_snapshot() -> Vec<Alarm> {
    let mut s = ALARMS.lock();
    load_alarms_locked(&mut s);
    s.alarms.clone()
}

fn add_alarm(hour: u8, minute: u8) {
    let snapshot = {
        let mut s = ALARMS.lock();
        load_alarms_locked(&mut s);
        if s.alarms.len() >= 12 {
            return;
        }
        let n = s.alarms.len() + 1;
        s.alarms.push(Alarm {
            enabled: true,
            hour: hour % 24,
            minute: minute % 60,
            label: format!("Alarma {}", n),
        });
        s.alarms.clone()
    };
    save_alarms_slice(&snapshot);
}

fn toggle_alarm(idx: usize) {
    let snapshot = {
        let mut s = ALARMS.lock();
        load_alarms_locked(&mut s);
        if let Some(a) = s.alarms.get_mut(idx) {
            a.enabled = !a.enabled;
            Some(s.alarms.clone())
        } else {
            None
        }
    };
    if let Some(list) = snapshot {
        save_alarms_slice(&list);
    }
}

fn remove_alarm(idx: usize) {
    let snapshot = {
        let mut s = ALARMS.lock();
        load_alarms_locked(&mut s);
        if idx < s.alarms.len() {
            s.alarms.remove(idx);
            Some(s.alarms.clone())
        } else {
            None
        }
    };
    if let Some(list) = snapshot {
        save_alarms_slice(&list);
    }
}

/// Checks scheduled alarms against local time once per minute, even if Clock is closed.
pub fn tick_alarms_global() {
    let p = prefs::snapshot();
    let dt = i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
    let key = ((dt.month as u32) << 18)
        | ((dt.day as u32) << 12)
        | ((dt.hour as u32) << 6)
        | (dt.minute as u32);
    let triggered: Vec<Alarm> = {
        let mut s = ALARMS.lock();
        load_alarms_locked(&mut s);
        if s.last_fired_key == key {
            return;
        }
        s.last_fired_key = key;
        s.alarms
            .iter()
            .filter(|a| a.enabled && a.hour == dt.hour && a.minute == dt.minute)
            .cloned()
            .collect()
    };
    for a in triggered {
        let body = format!("{:02}:{:02} — {}", a.hour, a.minute, a.label);
        notifications::push_with_action(
            "orbyt_clock",
            "Reloj",
            "Alarma",
            &body,
            NotifKind::Reminder,
            Some(AppId::Clock),
            None,
        );
    }
}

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
    Alarms,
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
    alarm_hour: u8,
    alarm_min: u8,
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
            alarm_hour: 7,
            alarm_min: 30,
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
                let was_done = self.timer_done;
                self.timer_rem_ms = 0;
                self.timer_running = false;
                self.timer_done = true;
                if !was_done {
                    notifications::push_with_action(
                        "orbyt_clock",
                        "Reloj",
                        "Temporizador",
                        "¡Temporizador completado!",
                        NotifKind::Reminder,
                        Some(AppId::Clock),
                        None,
                    );
                }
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
        let seg_w = 420.min(rect.w - 24);
        let seg_h = 28;
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        fill_rounded_rect(canvas, seg_x, seg_y, seg_w, seg_h, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, seg_x, seg_y, seg_w, seg_h, 8, theme.divider);

        let tabs = [
            (ClockTab::World, "Reloj"),
            (ClockTab::Alarms, "Alarmas"),
            (ClockTab::Stopwatch, "Cronómetro"),
            (ClockTab::Timer, "Temporizador"),
        ];
        let tab_w = seg_w / 4;
        for (i, &(t, lbl)) in tabs.iter().enumerate() {
            let tx = seg_x + i as i32 * tab_w;
            if self.tab == t {
                crate::liquidkit::select(canvas, "clock.tabs", i as u64, orbyt_gfx::Rect::new(tx + 2, seg_y + 2, tab_w - 4, seg_h - 4), 6, theme.accent);
            }
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            let fg = if self.tab == t { Color::WHITE } else { theme.text_secondary };
            draw_text(canvas, tx + (tab_w - lw) / 2, seg_y + 7, lbl, FontStyle::Ui12, fg);
        }

        match self.tab {
            ClockTab::World => self.render_world(canvas, rect, theme),
            ClockTab::Alarms => self.render_alarms(canvas, rect, theme),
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

    fn render_alarms(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let cx = rect.x + 24;
        let cw = (rect.w - 48).max(260);
        let cy = rect.y + 56;
        let ch = 76;

        // Top creator card
        fill_rounded_rect(canvas, cx, cy, cw, ch, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, cx, cy, cw, ch, 10, theme.divider);
        draw_text(canvas, cx + 14, cy + 10, "Nueva alarma", FontStyle::Ui12, theme.text_secondary);

        let ry = cy + 36;
        let small_btn = |c: &mut Canvas, bx: i32, bw: i32, lbl: &str| {
            fill_rounded_rect(c, bx, ry, bw, 26, 6, theme.window_bg);
            stroke_rounded_rect(c, bx, ry, bw, 26, 6, theme.divider);
            let (lw, _) = measure_text(lbl, FontStyle::Ui12);
            draw_text(c, bx + (bw - lw) / 2, ry + 6, lbl, FontStyle::Ui12, theme.text_primary);
        };

        small_btn(canvas, cx + 14, 26, "-");
        let h_str = format!("{:02}", self.alarm_hour % 24);
        draw_text(canvas, cx + 46, ry + 5, &h_str, FontStyle::Ui14Bold, theme.text_primary);
        small_btn(canvas, cx + 70, 26, "+");

        draw_text(canvas, cx + 102, ry + 5, ":", FontStyle::Ui14Bold, theme.text_secondary);

        small_btn(canvas, cx + 114, 28, "-5");
        small_btn(canvas, cx + 146, 24, "-");
        let m_str = format!("{:02}", self.alarm_min % 60);
        draw_text(canvas, cx + 176, ry + 5, &m_str, FontStyle::Ui14Bold, theme.text_primary);
        small_btn(canvas, cx + 200, 24, "+");
        small_btn(canvas, cx + 228, 28, "+5");

        let add_x = cx + cw - 110;
        fill_rounded_rect(canvas, add_x, ry, 96, 26, 7, theme.accent);
        let (aw, _) = measure_text("+ Añadir", FontStyle::Ui12);
        draw_text(canvas, add_x + (96 - aw) / 2, ry + 6, "+ Añadir", FontStyle::Ui12, Color::WHITE);

        // Saved alarms list card
        let ly = cy + 88;
        let lh = (rect.bottom() - ly - 18).max(60);
        fill_rounded_rect(canvas, cx, ly, cw, lh, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, cx, ly, cw, lh, 10, theme.divider);
        draw_text(canvas, cx + 14, ly + 10, "Alarmas guardadas", FontStyle::Ui12, theme.text_secondary);

        let list = alarms_snapshot();
        if list.is_empty() {
            draw_text(
                canvas,
                cx + 14,
                ly + 40,
                "No hay alarmas configuradas. Añade una arriba.",
                FontStyle::Ui14,
                theme.text_muted,
            );
            return;
        }

        let row_h = 36;
        let list_y0 = ly + 32;
        let max_rows = ((lh - 38) / row_h).max(1) as usize;
        for (i, a) in list.iter().take(max_rows).enumerate() {
            let row_y = list_y0 + i as i32 * row_h;
            if i > 0 {
                canvas.fill_rect(cx + 12, row_y, cw - 24, 1, theme.divider);
            }
            let ts = format!("{:02}:{:02}", a.hour % 24, a.minute % 60);
            let tcol = if a.enabled { theme.text_primary } else { theme.text_muted };
            draw_text(canvas, cx + 14, row_y + 9, &ts, FontStyle::Ui14Bold, tcol);
            draw_text_clipped(
                canvas,
                cx + 78,
                row_y + 10,
                (cw - 180).max(40),
                &a.label,
                FontStyle::Ui12,
                if a.enabled { theme.text_secondary } else { theme.text_muted },
            );

            let tog_x = cx + cw - 92;
            let tog_bg = if a.enabled { Color::rgb(48, 209, 88) } else { theme.window_bg };
            fill_rounded_rect(canvas, tog_x, row_y + 5, 48, 24, 6, tog_bg);
            if !a.enabled {
                stroke_rounded_rect(canvas, tog_x, row_y + 5, 48, 24, 6, theme.divider);
            }
            let tlbl = if a.enabled { "ON" } else { "OFF" };
            let (tw, _) = measure_text(tlbl, FontStyle::Ui12);
            draw_text(
                canvas,
                tog_x + (48 - tw) / 2,
                row_y + 10,
                tlbl,
                FontStyle::Ui12,
                if a.enabled { Color::WHITE } else { theme.text_muted },
            );

            let del_x = cx + cw - 36;
            fill_rounded_rect(canvas, del_x, row_y + 5, 24, 24, 6, Color::rgba(239, 68, 68, 36));
            draw_text(canvas, del_x + 8, row_y + 9, "x", FontStyle::Ui12, Color::rgb(248, 113, 113));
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
        let seg_w = 420.min(rect.w - 24);
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        let tab_w = seg_w / 4;
        if my >= seg_y && my <= seg_y + 28 && mx >= seg_x && mx < seg_x + seg_w {
            let idx = (mx - seg_x) / tab_w;
            self.tab = match idx {
                0 => ClockTab::World,
                1 => ClockTab::Alarms,
                2 => ClockTab::Stopwatch,
                _ => ClockTab::Timer,
            };
            return AppAction::None;
        }

        match self.tab {
            ClockTab::World => {}
            ClockTab::Alarms => {
                let cx = rect.x + 24;
                let cw = (rect.w - 48).max(260);
                let cy = rect.y + 56;
                let ry = cy + 36;
                if my >= ry && my < ry + 26 {
                    if mx >= cx + 14 && mx < cx + 40 {
                        self.alarm_hour = (self.alarm_hour + 23) % 24;
                        return AppAction::None;
                    }
                    if mx >= cx + 70 && mx < cx + 96 {
                        self.alarm_hour = (self.alarm_hour + 1) % 24;
                        return AppAction::None;
                    }
                    if mx >= cx + 114 && mx < cx + 142 {
                        self.alarm_min = (self.alarm_min + 55) % 60;
                        return AppAction::None;
                    }
                    if mx >= cx + 146 && mx < cx + 170 {
                        self.alarm_min = (self.alarm_min + 59) % 60;
                        return AppAction::None;
                    }
                    if mx >= cx + 200 && mx < cx + 224 {
                        self.alarm_min = (self.alarm_min + 1) % 60;
                        return AppAction::None;
                    }
                    if mx >= cx + 228 && mx < cx + 256 {
                        self.alarm_min = (self.alarm_min + 5) % 60;
                        return AppAction::None;
                    }
                    if mx >= cx + cw - 110 && mx < cx + cw - 14 {
                        add_alarm(self.alarm_hour, self.alarm_min);
                        return AppAction::None;
                    }
                }
                let ly = cy + 88;
                let lh = (rect.bottom() - ly - 18).max(60);
                let row_h = 36;
                let list_y0 = ly + 32;
                let max_rows = ((lh - 38) / row_h).max(1) as usize;
                let count = alarms_snapshot().len().min(max_rows);
                for i in 0..count {
                    let row_y = list_y0 + i as i32 * row_h;
                    if my >= row_y + 5 && my < row_y + 29 {
                        if mx >= cx + cw - 92 && mx < cx + cw - 44 {
                            toggle_alarm(i);
                            return AppAction::None;
                        }
                        if mx >= cx + cw - 36 && mx < cx + cw - 12 {
                            remove_alarm(i);
                            return AppAction::None;
                        }
                    }
                }
            }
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
                ClockTab::World | ClockTab::Alarms => {}
            }
        }
        AppAction::None
    }
}

use alloc::format;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, FontStyle};
use orbyt_gfx::shapes::{draw_line_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::task::ProcessKind;
use orbyt_kernel::{io, memory, pci, smp, task, thread, timer};

use crate::apps::{AppAction, AppContext};
use crate::prefs::{self, PowerMode};
use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MonitorTab {
    Processes,
    Memory,
    Hardware,
    Threads,
}

pub struct MonitorApp {
    tab: MonitorTab,
    selected_pid: Option<u32>,
    scroll: usize,
    history: Vec<u8>,
    last_sample_tick: u64,
}

impl MonitorApp {
    pub fn new() -> Self {
        let mut history = Vec::with_capacity(48);
        let mem = memory::stats();
        let pct = if mem.heap_total_bytes > 0 {
            ((mem.heap_used_bytes * 100) / mem.heap_total_bytes).clamp(1, 98) as u8
        } else {
            0
        };
        history.push(pct);
        Self {
            tab: MonitorTab::Processes,
            selected_pid: None,
            scroll: 0,
            history,
            last_sample_tick: timer::ticks(),
        }
    }

    pub fn tick_sample(&mut self) {
        let now = timer::ticks();
        if now.saturating_sub(self.last_sample_tick) >= 125 {
            self.last_sample_tick = now;
            let mem = memory::stats();
            let pct = if mem.heap_total_bytes > 0 {
                ((mem.heap_used_bytes * 100) / mem.heap_total_bytes).clamp(4, 98) as u8
            } else {
                10
            };
            if self.history.len() >= 48 {
                self.history.remove(0);
            }
            self.history.push(pct);
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Top segmented pill bar
        let seg_w = 430.min(rect.w - 24);
        let seg_h = 28;
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        let active_tab = match self.tab {
            MonitorTab::Processes => 0,
            MonitorTab::Memory => 1,
            MonitorTab::Hardware => 2,
            MonitorTab::Threads => 3,
        };
        crate::widgets::draw_segmented(
            canvas,
            Rect::new(seg_x, seg_y, seg_w, seg_h),
            &["Procesos", "Memoria", "Hardware", "Hilos/SMP"],
            active_tab,
            theme,
        );

        let body = Rect::new(rect.x + 16, seg_y + seg_h + 14, rect.w - 32, rect.h - seg_h - 40);

        match self.tab {
            MonitorTab::Processes => {
                // Header bar
                fill_rounded_rect(canvas, body.x, body.y, body.w, 26, 6, theme.surface_elevated);
                draw_text(canvas, body.x + 12, body.y + 6, "PID", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 74, body.y + 6, "Proceso", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 280, body.y + 6, "Estado", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 370, body.y + 6, "Est. Mem", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 460, body.y + 6, "Actividad", FontStyle::Ui12, theme.text_secondary);

                let procs = task::list_processes();
                let row_h = 26;
                let max_rows = ((body.h - 72) / row_h).max(1) as usize;
                for (i, p) in procs.iter().take(max_rows).enumerate() {
                    let ry = body.y + 32 + i as i32 * row_h;
                    let selected = self.selected_pid == Some(p.pid);
                    if selected {
                        crate::liquidkit::select(canvas, "monitor.procs", p.pid as u64, orbyt_gfx::Rect::new(body.x, ry, body.w, row_h - 2), 6, theme.accent.with_alpha(45));
                    } else if i % 2 == 1 {
                        fill_rounded_rect(canvas, body.x, ry, body.w, row_h - 2, 4, theme.surface_elevated.with_alpha(90));
                    }
                    let pid_s = format!("{}", p.pid);
                    let mem_s = format!("{} KB", p.mem_kb);
                    let ticks_s = format!("{} ticks", p.cpu_ticks);
                    draw_text(canvas, body.x + 12, ry + 4, &pid_s, FontStyle::Mono14, theme.text_secondary);
                    draw_text_clipped(canvas, body.x + 74, ry + 4, 195, &p.name, FontStyle::Ui14, theme.text_primary);
                    let state_c = if p.state == task::ProcessState::Running {
                        Color::rgb(52, 211, 153)
                    } else {
                        theme.text_muted
                    };
                    draw_text(canvas, body.x + 280, ry + 5, p.state.as_str(), FontStyle::Ui12, state_c);
                    draw_text(canvas, body.x + 370, ry + 5, &mem_s, FontStyle::Ui12, theme.text_secondary);
                    draw_text(canvas, body.x + 460, ry + 5, &ticks_s, FontStyle::Ui12, theme.text_muted);
                }

                // Bottom status + "Finalizar" button
                let foot_y = body.bottom() - 32;
                let total_s = format!("Procesos activos: {}  •  Uptime: {} s", procs.len(), timer::uptime_ms() / 1000);
                draw_text(canvas, body.x + 4, foot_y + 8, &total_s, FontStyle::Ui12, theme.text_secondary);

                let can_kill = self
                    .selected_pid
                    .and_then(|pid| procs.iter().find(|p| p.pid == pid))
                    .map(|p| p.kind == ProcessKind::App)
                    .unwrap_or(false);
                let btn_x = body.right() - 126;
                crate::widgets::draw_button(
                    canvas,
                    Rect::new(btn_x, foot_y, 126, 28),
                    "Finalizar tarea",
                    if can_kill {
                        crate::widgets::ButtonStyle::Danger
                    } else {
                        crate::widgets::ButtonStyle::Secondary
                    },
                    false,
                    theme,
                );
            }
            MonitorTab::Memory => {
                let mem = memory::stats();
                let used_mb = mem.heap_used_bytes as f64 / (1024.0 * 1024.0);
                let total_mb = mem.heap_total_bytes / (1024 * 1024);
                let ram_mb = mem.total_ram_bytes / (1024 * 1024);
                let fb_mb = (ctx.fb_width * ctx.fb_height * 4) / (1024 * 1024);

                // Memory bar card
                crate::widgets::draw_card(canvas, Rect::new(body.x, body.y, body.w, 108), 10, theme);

                draw_text(canvas, body.x + 16, body.y + 14, "Uso de memoria del Kernel Heap", FontStyle::Ui14Bold, theme.text_primary);
                let summary = format!(
                    "RAM Física: {} MiB   •   Heap asignado: {:.2} / {} MiB   •   Framebuffer: {} MiB",
                    ram_mb, used_mb, total_mb, fb_mb
                );
                draw_text(canvas, body.x + 16, body.y + 38, &summary, FontStyle::Ui12, theme.text_secondary);

                let bar_x = body.x + 16;
                let bar_y = body.y + 68;
                let bar_w = body.w - 32;
                fill_rounded_rect(canvas, bar_x, bar_y, bar_w, 18, 6, theme.window_bg);
                let fill_w = if mem.heap_total_bytes > 0 {
                    ((mem.heap_used_bytes * bar_w as usize) / mem.heap_total_bytes)
                        .clamp(12, (bar_w as usize).max(12)) as i32
                } else {
                    12
                };
                fill_rounded_rect(canvas, bar_x, bar_y, fill_w, 18, 6, theme.accent);

                // Sparkline history card
                let sp_y = body.y + 124;
                let sp_h = body.h - 124;
                crate::widgets::draw_card(canvas, Rect::new(body.x, sp_y, body.w, sp_h), 10, theme);
                draw_text(canvas, body.x + 16, sp_y + 14, "Historial de carga de memoria (%)", FontStyle::Ui14Bold, theme.text_primary);

                let gx = body.x + 16;
                let gy = sp_y + 44;
                let gw = body.w - 32;
                let gh = (sp_h - 60).max(40);
                fill_rounded_rect(canvas, gx, gy, gw, gh, 6, theme.window_bg);

                if self.history.len() >= 2 {
                    let step_x = gw / (self.history.len() as i32 - 1).max(1);
                    for i in 0..self.history.len() - 1 {
                        let x0 = gx + i as i32 * step_x;
                        let x1 = gx + (i + 1) as i32 * step_x;
                        let y0 = gy + gh - 8 - ((self.history[i] as i32 * (gh - 16)) / 100);
                        let y1 = gy + gh - 8 - ((self.history[i + 1] as i32 * (gh - 16)) / 100);
                        for px in x0..=x1 {
                            let dx = (x1 - x0).max(1);
                            let py = y0 + ((y1 - y0) * (px - x0)) / dx;
                            let bot = gy + gh - 2;
                            if bot > py {
                                canvas.fill_rect_vgradient(
                                    px,
                                    py,
                                    1,
                                    bot - py,
                                    Color::rgba(52, 211, 153, 72),
                                    Color::rgba(52, 211, 153, 6),
                                );
                            }
                        }
                        draw_line_aa(canvas, x0, y0, x1, y1, 24, Color::rgb(52, 211, 153));
                    }
                }
            }
            MonitorTab::Hardware => {
                let cpu = io::cpu_info();
                fill_rounded_rect(canvas, body.x, body.y, body.w, 88, 10, theme.surface_elevated);
                stroke_rounded_rect(canvas, body.x, body.y, body.w, 88, 10, theme.divider);
                draw_text_clipped(
                    canvas,
                    body.x + 16,
                    body.y + 12,
                    body.w - 32,
                    &format!("CPU: {} ({} hilos)", cpu.brand_str(), cpu.logical_cores),
                    FontStyle::Ui14Bold,
                    theme.text_primary,
                );
                let feats = format!(
                    "Vendor: {}   •   SSE: {}  SSE2: {}  SSE4.2: {}  AVX: {}",
                    cpu.vendor_str(),
                    if cpu.sse { "Si" } else { "No" },
                    if cpu.sse2 { "Si" } else { "No" },
                    if cpu.sse4_2 { "Si" } else { "No" },
                    if cpu.avx { "Si" } else { "No" }
                );
                draw_text_clipped(canvas, body.x + 16, body.y + 38, body.w - 32, &feats, FontStyle::Ui12, theme.text_secondary);

                let devs = pci::devices();
                let pci_hdr = format!("Bus PCI ({} dispositivos detectados):", devs.len());
                draw_text(canvas, body.x + 16, body.y + 60, &pci_hdr, FontStyle::Ui12, theme.accent);

                let list_y = body.y + 100;
                let row_h = 24;
                let max_rows = ((body.h - 104) / row_h).max(1) as usize;
                for (i, d) in devs.iter().skip(self.scroll).take(max_rows).enumerate() {
                    let ry = list_y + i as i32 * row_h;
                    if i % 2 == 0 {
                        fill_rounded_rect(canvas, body.x, ry, body.w, row_h - 2, 4, theme.surface_elevated.with_alpha(120));
                    }
                    let line = format!(
                        "{:02x}:{:02x}.{}   [{:04x}:{:04x}]   {} — {}",
                        d.bus, d.slot, d.func, d.vendor_id, d.device_id, d.vendor_name(), d.class_name()
                    );
                    draw_text_clipped(canvas, body.x + 10, ry + 4, body.w - 20, &line, FontStyle::Mono14, theme.text_primary);
                }
            }
            MonitorTab::Threads => {
                fill_rounded_rect(canvas, body.x, body.y, body.w, 74, 10, theme.surface_elevated);
                stroke_rounded_rect(canvas, body.x, body.y, body.w, 74, 10, theme.divider);
                draw_text(
                    canvas,
                    body.x + 16,
                    body.y + 10,
                    "SMP y Planificador de Hilos del Kernel",
                    FontStyle::Ui14Bold,
                    theme.text_primary,
                );
                let smp_s = format!(
                    "Núcleos online: {}   •   APs ocupados: {}   •   Trabajos SMP: {}",
                    smp::cpus_online(),
                    smp::busy(),
                    smp::jobs_done()
                );
                draw_text_clipped(canvas, body.x + 16, body.y + 34, body.w - 32, &smp_s, FontStyle::Ui12, theme.text_secondary);
                let pm_lbl = match prefs::power_mode() {
                    PowerMode::PowerSaver => "Ahorro de energía",
                    PowerMode::Balanced => "Equilibrado",
                    PowerMode::Performance => "Alto rendimiento",
                };
                draw_text(
                    canvas,
                    body.x + 16,
                    body.y + 52,
                    &format!("Perfil de energía activo: {}", pm_lbl),
                    FontStyle::Ui12,
                    theme.accent,
                );

                let ty = body.y + 88;
                fill_rounded_rect(canvas, body.x, ty, body.w, 26, 6, theme.surface_elevated);
                draw_text(canvas, body.x + 12, ty + 6, "TID", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 74, ty + 6, "Hilo", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 280, ty + 6, "Estado", FontStyle::Ui12, theme.text_secondary);
                draw_text(canvas, body.x + 410, ty + 6, "Ticks", FontStyle::Ui12, theme.text_secondary);

                let threads = thread::list();
                let row_h = 26;
                let max_rows = ((body.bottom() - (ty + 32)) / row_h).max(1) as usize;
                for (i, t) in threads.iter().take(max_rows).enumerate() {
                    let ry = ty + 32 + i as i32 * row_h;
                    if i % 2 == 1 {
                        fill_rounded_rect(canvas, body.x, ry, body.w, row_h - 2, 4, theme.surface_elevated.with_alpha(90));
                    }
                    let (st_lbl, st_col) = match t.state {
                        thread::State::Ready => ("Listo", Color::rgb(52, 211, 153)),
                        thread::State::Sleeping(_) => ("Durmiendo", Color::rgb(250, 204, 21)),
                        thread::State::Finished => ("Finalizado", theme.text_muted),
                    };
                    draw_text(canvas, body.x + 12, ry + 4, &format!("{}", t.id), FontStyle::Mono14, theme.text_secondary);
                    draw_text_clipped(canvas, body.x + 74, ry + 4, 196, &t.name, FontStyle::Ui14, theme.text_primary);
                    draw_text(canvas, body.x + 280, ry + 5, st_lbl, FontStyle::Ui12, st_col);
                    draw_text(canvas, body.x + 410, ry + 5, &format!("{}", t.ticks), FontStyle::Mono14, theme.text_muted);
                }
            }
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let seg_w = 430.min(rect.w - 24);
        let seg_h = 28;
        let seg_x = rect.x + (rect.w - seg_w) / 2;
        let seg_y = rect.y + 12;
        if mx >= seg_x && mx < seg_x + seg_w && my >= seg_y && my < seg_y + seg_h {
            let tab_w = seg_w / 4;
            let idx = (mx - seg_x) / tab_w;
            self.tab = match idx {
                0 => MonitorTab::Processes,
                1 => MonitorTab::Memory,
                2 => MonitorTab::Hardware,
                _ => MonitorTab::Threads,
            };
            return AppAction::None;
        }

        if self.tab == MonitorTab::Processes {
            let body = Rect::new(rect.x + 16, seg_y + seg_h + 14, rect.w - 32, rect.h - seg_h - 40);
            let procs = task::list_processes();
            let foot_y = body.bottom() - 32;
            let btn_x = body.right() - 126;
            if mx >= btn_x && mx < btn_x + 126 && my >= foot_y && my < foot_y + 28 {
                if let Some(pid) = self.selected_pid {
                    return AppAction::KillProcess(pid);
                }
                return AppAction::None;
            }
            let row_h = 26;
            let max_rows = ((body.h - 72) / row_h).max(1) as usize;
            for (i, p) in procs.iter().take(max_rows).enumerate() {
                let ry = body.y + 32 + i as i32 * row_h;
                if mx >= body.x && mx < body.right() && my >= ry && my < ry + row_h {
                    self.selected_pid = Some(p.pid);
                    break;
                }
            }
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if self.tab == MonitorTab::Hardware {
            let total = pci::devices().len();
            match key.code {
                KeyCode::Down if self.scroll + 1 < total => self.scroll += 1,
                KeyCode::Up if self.scroll > 0 => self.scroll -= 1,
                _ => {}
            }
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.tab == MonitorTab::Hardware {
            let max_s = pci::devices().len().saturating_sub(1);
            if delta > 0 {
                self.scroll = (self.scroll + delta as usize).min(max_s);
            } else if delta < 0 {
                self.scroll = self.scroll.saturating_sub((-delta) as usize);
            }
        }
    }
}

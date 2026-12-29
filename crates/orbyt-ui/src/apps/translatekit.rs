//! TranslateKit — the app for Soli (Separated Orbyt Linux Instance), OrbytOS's separate
//! Linux compatibility module. It is not a terminal: its console accepts only `apt`
//! (install/remove Linux packages) and `curl` (download URLs).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::draw_app_icon_64;
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::thread;
use soli::apt as tk;

use crate::apps::{AppAction, AppContext, AppIconKind};
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};

const SIDE_W: i32 = 190;
const ROW_H: i32 = 58;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Discover,
    Installed,
    Apt,
    Soli,
    WSoli,
    Kits,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    None,
    Search,
    Command,
}

struct Line {
    text: String,
    kind: u8, // 0 output, 1 command, 2 info, 3 error, 4 warning
}

pub struct TranslateKitApp {
    tab: Tab,
    focus: Focus,
    query: String,
    results: Vec<usize>,
    scroll: i32,
    progress: tk::ProgressCell,
    index_job: Option<Arc<SpinLock<Option<Result<usize, String>>>>>,
    index_error: Option<String>,
    cmd: String,
    history: Vec<String>,
    hist_pos: usize,
    lines: Vec<Line>,
    out_scroll: i32,
    run_in: u8,
    pending: Option<String>,
    status: String,
    installed: Vec<(String, String)>,
    last_mx: i32,
    last_my: i32,
    /// When a program with windows was started (for the session status).
    launched_ms: Option<u64>,
    /// A program to open once it is installed (Chromium from the Dock or Launchpad).
    open_after: Option<String>,
    /// Self test: click this screen point at this time (ORBYT_TK_GUI="@click:x,y").
    test_click: Option<(i32, i32, u64)>,
    session_seen: Option<String>,
    gui_seen: Option<u64>,
    gui_step: u8,
    /// The first-run welcome covers the app until "Continuar".
    welcome: bool,
    /// A Windows program to open once WSoli is ready (double click on an .exe).
    windows_after: Option<String>,
    /// The .NET package that program is waiting for.
    net_needed: Option<&'static str>,
    /// The .NET package being installed from its button.
    net_installing: Option<&'static str>,
}

/// A program the rest of the system wants TranslateKit to open (installing it first).
static PENDING_OPEN: SpinLock<Option<String>> = SpinLock::new(None);

/// A Windows program (`/Users/….exe`) waiting for WSoli to be turned on or installed.
static PENDING_WINDOWS: SpinLock<Option<String>> = SpinLock::new(None);

/// Asks TranslateKit to open a Windows program once WSoli can.
pub fn request_windows(path: &str) {
    *PENDING_WINDOWS.lock() = Some(path.to_string());
}

/// Exists once the welcome was seen.
fn welcome_flag() -> String {
    format!("{}/bienvenida", soli::state_dir())
}

/// Asks TranslateKit to open `name`, installing it with apt first if it is not there.
pub fn request_open(name: &str) {
    *PENDING_OPEN.lock() = Some(name.to_string());
}

impl TranslateKitApp {
    pub fn new() -> Self {
        if soli::enabled() || wsoli::enabled() {
            tk::bootstrap();
        }
        let mut app = Self {
            tab: Tab::Discover,
            focus: Focus::Search,
            query: String::new(),
            results: Vec::new(),
            scroll: 0,
            progress: Arc::new(SpinLock::new(tk::Progress::default())),
            index_job: None,
            index_error: None,
            cmd: String::new(),
            history: Vec::new(),
            hist_pos: 0,
            lines: Vec::new(),
            out_scroll: 0,
            run_in: 0,
            pending: None,
            status: String::new(),
            installed: Vec::new(),
            last_mx: -1,
            last_my: -1,
            launched_ms: None,
            open_after: None,
            test_click: None,
            session_seen: None,
            gui_seen: None,
            gui_step: 0,
            welcome: !orbyt_kernel::fs::exists(&welcome_flag()) && (option_env!("ORBYT_TK_SELFTEST").is_none() || option_env!("ORBYT_TK_WELCOME").is_some()),
            windows_after: None,
            net_needed: None,
            net_installing: None,
        };
        app.reload_installed();
        app.info("Consola de TranslateKit: solo admite apt y curl. Escribe apt help.");
        if !soli::enabled() {
            app.tab = Tab::Soli;
            app.focus = Focus::None;
        }
        if option_env!("ORBYT_TK_SELFTEST").is_some() {
            app.tab = Tab::Apt;
            app.focus = Focus::Command;
            for c in ["apt list", "curl -I http://dl-cdn.alpinelinux.org/alpine/", "uname -a"] {
                app.lines.push(Line { text: format!("$ {}", c), kind: 1 });
                app.lines.push(Line { text: String::new(), kind: 2 });
                app.run_now(c);
            }
            app.open_program(
                "python3",
                &["-c", "import threading; r=[]; ts=[threading.Thread(target=lambda i=i: r.append(i*i)) for i in range(4)]; [t.start() for t in ts]; [t.join() for t in ts]; print('hilos de Python en Soli:', sorted(r))"],
            );
            if let Some(at) = option_env!("ORBYT_TK_GUI").and_then(|g| g.strip_prefix("@click:")) {
                // Click a point of the desktop (a Dock icon) instead of starting a program.
                let mut it = at.split(',').filter_map(|v| v.trim().parse::<i32>().ok());
                if let (Some(x), Some(y)) = (it.next(), it.next()) {
                    let now = orbyt_kernel::timer::uptime_ms();
                    app.test_click = Some((x, y, now + 3000));
                    app.launched_ms = Some(now);
                }
            } else if let Some(gui) = option_env!("ORBYT_TK_GUI") {
                let words = tk::split_command(gui);
                let args: Vec<&str> = words[1..].iter().map(|w| w.as_str()).collect();
                app.launch_program(&words[0], &args);
            }
        }
        app
    }

    fn info(&mut self, t: &str) {
        self.lines.push(Line { text: t.to_string(), kind: 2 });
    }

    fn reload_installed(&mut self) {
        self.installed = if soli::enabled() { tk::installed().into_iter().collect() } else { Vec::new() };
    }

    fn start_index_download(&mut self) {
        if self.index_job.is_some() || tk::index().is_some() || !soli::enabled() {
            return;
        }
        self.index_error = None;
        let cell = Arc::new(SpinLock::new(None));
        let w = cell.clone();
        if thread::spawn("soli-indice", move || {
            let r = tk::refresh_index(&|_| {}).map(|i| i.pkgs.len());
            *w.lock() = Some(r);
        })
        .is_ok()
        {
            self.index_job = Some(cell);
        }
    }

    fn do_search(&mut self) {
        self.scroll = 0;
        match tk::index() {
            Some(idx) => self.results = idx.search(&self.query, 60),
            None => self.start_index_download(),
        }
    }

    /// Queues a console line; it runs on a later frame so "…" shows first.
    fn queue(&mut self, line: String) {
        let line = line.trim().to_string();
        if line.is_empty() {
            return;
        }
        if self.history.last() != Some(&line) {
            self.history.push(line.clone());
        }
        self.hist_pos = self.history.len();
        self.lines.push(Line { text: format!("$ {}", line), kind: 1 });
        self.lines.push(Line { text: String::from("…"), kind: 2 });
        self.pending = Some(line);
        self.run_in = 2;
        self.out_scroll = 0;
    }

    fn push_text(&mut self, t: &str, kind: u8) {
        for l in tk::strip_ansi(t).lines() {
            self.lines.push(Line { text: l.replace('\t', "    "), kind });
        }
        if self.lines.len() > 4000 {
            let cut = self.lines.len() - 4000;
            self.lines.drain(..cut);
        }
    }

    /// Runs one console line: only `apt` and `curl` exist here.
    fn run_now(&mut self, line: &str) {
        self.lines.pop(); // "…"
        if line == "clear" {
            self.lines.clear();
            return;
        }
        if !soli::enabled() {
            self.push_text("Soli está desactivada. Actívala en la pestaña Soli.", 3);
            return;
        }
        let words = tk::split_command(line);
        let Some((cmd, args)) = words.split_first() else { return };
        match cmd.as_str() {
            "apt" | "apt-get" | "apk" => match tk::apt(args, &self.progress) {
                Ok(tk::AptOutcome::Text(t)) => {
                    self.push_text(&t, 0);
                    self.reload_installed();
                }
                Ok(tk::AptOutcome::Started(what)) => {
                    self.status = format!("{}…", what);
                    self.push_text(&format!("{}: en curso (progreso abajo a la izquierda)", what), 2);
                }
                Err(e) => self.push_text(&e, 3),
            },
            "curl" => match soli::curl::curl(args) {
                Ok(t) => self.push_text(&t, 0),
                Err(e) => self.push_text(&e, 3),
            },
            "help" => self.push_text("Esta consola solo admite apt y curl. Escribe apt help.", 2),
            other => {
                let msg = format!("{}: TranslateKit no es una terminal; aquí solo existen apt y curl.", other);
                self.push_text(&msg, 3)
            }
        }
    }

    /// Starts a program with windows in the background: they open as OrbytOS windows.
    fn launch_program(&mut self, prog: &str, args: &[&str]) {
        self.tab = Tab::Apt;
        let req = soli::RunRequest {
            program: prog.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            stdin: Vec::new(),
            cwd: String::from("/root"),
            budget_ms: 1 << 40,
            heap_mb: 768,
            own_memory: true,
        };
        match soli::launch(req) {
            Ok(()) => self.push_text(&format!("{} se está abriendo con Soli; sus ventanas aparecerán en el escritorio.", prog), 2),
            Err(e) => self.push_text(&e, 3),
        }
        self.launched_ms = Some(orbyt_kernel::timer::uptime_ms());
    }

    /// Opens an installed program: in a window if it has one, else shows what it printed.
    fn open_installed(&mut self, name: &str) {
        // The package index is only in memory after `apt update`; a program with a
        // launcher (.desktop file) has a window too.
        let graphical = tk::index().and_then(|i| i.get(name).map(|p| p.is_graphical())).unwrap_or(false)
            || orbyt_kernel::fs::exists(&soli::host_path(&format!("/usr/share/applications/{}.desktop", name)));
        if graphical {
            self.launch_program(name, &[]);
        } else {
            self.open_program(name, &[]);
        }
    }

    /// Opens an installed program (no arguments typed by the user) and shows what it printed.
    fn open_program(&mut self, prog: &str, args: &[&str]) {
        self.tab = Tab::Apt;
        self.lines.push(Line { text: format!("Abriendo {} con Soli…", prog), kind: 1 });
        let req = soli::RunRequest {
            program: prog.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            stdin: Vec::new(),
            cwd: String::from("/root"),
            budget_ms: 20_000,
            heap_mb: 0,
            own_memory: false,
        };
        match soli::run(&req) {
            Ok(r) => {
                self.push_text(&r.output, 0);
                if let Some(f) = &r.fault {
                    self.push_text(&format!("Soli detuvo el programa: {}", f), 3);
                }
                self.push_text(&format!("[{} terminó: código {} · {} ms]", prog, r.code, r.ms), if r.code == 0 { 2 } else { 4 });
                if !r.missing.is_empty() {
                    let names: Vec<String> = r.missing.iter().map(|(n, s)| format!("{} ({})", s, n)).collect();
                    self.push_text(&format!("Llamadas de Linux que Soli aún no tiene: {}", names.join(", ")), 4);
                }
            }
            Err(e) => self.push_text(&e, 3),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.progress.lock().busy || self.index_job.is_some() || self.pending.is_some()
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(path) = PENDING_WINDOWS.lock().take() {
            self.tab = Tab::WSoli;
            self.focus = Focus::None;
            self.windows_after = Some(path);
            self.net_needed = None;
            changed = true;
        }
        if self.windows_after.is_some()
            && wsoli::enabled()
            && !self.is_busy()
            && wsoli::installed()
            && self.net_needed.is_none_or(wsoli::net_installed)
        {
            let path = self.windows_after.take().unwrap_or_default();
            self.net_needed = None;
            self.status = match wsoli::open(&path) {
                Ok(t) => t,
                Err(wsoli::Refused::NeedsNet(n)) => {
                    self.windows_after = Some(path);
                    self.net_needed = Some(n);
                    String::new()
                }
                Err(wsoli::Refused::Other(e)) => e,
                Err(_) => String::new(),
            };
            changed = true;
        }
        // Open a program asked for elsewhere (Chromium's Dock icon): install it first if needed.
        if let Some(name) = PENDING_OPEN.lock().take() {
            self.tab = Tab::Apt;
            if soli::enabled() && !tk::complete(&name) {
                self.push_text(&format!("Instalando {} para abrirlo…", name), 2);
                self.queue(format!("apt install {}", name));
            }
            self.open_after = Some(name);
            changed = true;
        }
        if let Some(name) = self.open_after.clone() {
            if !self.is_busy() {
                self.open_after = None;
                if !soli::enabled() {
                    self.push_text("Soli está desactivada. Actívala en la pestaña Soli.", 3);
                } else if tk::installed().contains_key(&name) {
                    self.reload_installed();
                    self.launch_program(&name, &[]);
                }
                changed = true;
            }
        }
        if let Some((_, false, Some(r))) = soli::session() {
            if self.session_seen.as_ref() != Some(&r) {
                self.session_seen = Some(r.clone());
                self.push_text(&r, 2);
                changed = true;
            }
        }
        if let Some((x, y, when)) = self.test_click {
            if orbyt_kernel::timer::uptime_ms() >= when {
                self.test_click = None;
                use orbyt_kernel::ps2::inject_mouse;
                inject_mouse(-10000, -10000, 0, 0);
                inject_mouse(x, y, 0, 0);
                inject_mouse(0, 0, 1, 0);
                inject_mouse(0, 0, 0, 0);
                orbyt_kernel::serial_println!("[TKTEST] clic en {},{}", x, y);
                // Its program needs a while to show a window (Chromium: install + start).
                self.launched_ms = Some(orbyt_kernel::timer::uptime_ms());
            }
        }
        if let (Some(_), Some(t)) = (option_env!("ORBYT_TK_GUI"), self.launched_ms) {
            // Self test through the real input path (PS/2 injection → desktop → Soli): clicks,
            // a menu, typing, resizing and closing galculator's window.
            let now = orbyt_kernel::timer::uptime_ms();
            if !soli::wl::windows().is_empty() || self.gui_seen.is_some() {
                use orbyt_kernel::ps2::{inject_mouse, inject_set1};
                let first = *self.gui_seen.get_or_insert(now);
                // Absolute moves only with the button up (they pass through the corner).
                let goto = |x: i32, y: i32| {
                    inject_mouse(-10000, -10000, 0, 0);
                    inject_mouse(x, y, 0, 0);
                };
                let click = |x: i32, y: i32| {
                    goto(x, y);
                    inject_mouse(0, 0, 1, 0);
                    inject_mouse(0, 0, 0, 0);
                };
                const STEPS: [u64; 10] = [4000, 6000, 7000, 9000, 10000, 12000, 13000, 17000, 18000, 23000];
                // ORBYT_TK_GUI_SLOW=n: watch n times longer (videos).
                let slow: u64 = option_env!("ORBYT_TK_GUI_SLOW").and_then(|v| v.parse().ok()).unwrap_or(1);
                while (self.gui_step as usize) < STEPS.len() && now > first + STEPS[self.gui_step as usize] * slow {
                    let step = self.gui_step;
                    self.gui_step += 1;
                    // ORBYT_TK_GUI_SCROLL: scroll the page down, then measure frames.
                    if option_env!("ORBYT_TK_GUI_SCROLL").is_some() && (3..=7).contains(&step) {
                        goto(500, 450);
                        for _ in 0..12 {
                            inject_mouse(0, 0, 0, -3);
                        }
                        orbyt_kernel::serial_println!("[TKTEST] desplazado en {} ms", now - first);
                    }
                    // ORBYT_TK_GUI_CLICKS="step:x,y;step:x,y": clicks at those steps.
                    for c in option_env!("ORBYT_TK_GUI_CLICKS").unwrap_or("").split(';') {
                        let mut n = c.split([':', ',']).filter_map(|v| v.trim().parse::<i32>().ok());
                        if let (Some(at), Some(x), Some(y)) = (n.next(), n.next(), n.next()) {
                            if at == step as i32 {
                                click(x, y);
                                orbyt_kernel::serial_println!("[TKTEST] clic en {},{} (paso {})", x, y, step);
                            }
                        }
                    }
                    // ORBYT_TK_GUI_WATCH: only screenshots (for apps other than galculator).
                    let watch = option_env!("ORBYT_TK_GUI_WATCH").is_some();
                    // ORBYT_TK_GUI_TYPE: in watch mode, type an address (Ctrl+L, text, Enter).
                    if watch && step == 2 {
                        if let Some(text) = option_env!("ORBYT_TK_GUI_TYPE") {
                            let mut sc: alloc::vec::Vec<u8> = alloc::vec![0x1D, 0x26, 0xA6, 0x9D];
                            for ch in text.chars() {
                                let c = match ch {
                                    'a' => 0x1E, 'b' => 0x30, 'c' => 0x2E, 'd' => 0x20, 'e' => 0x12, 'f' => 0x21, 'g' => 0x22,
                                    'h' => 0x23, 'i' => 0x17, 'j' => 0x24, 'k' => 0x25, 'l' => 0x26, 'm' => 0x32, 'n' => 0x31,
                                    'o' => 0x18, 'p' => 0x19, 'q' => 0x10, 'r' => 0x13, 's' => 0x1F, 't' => 0x14, 'u' => 0x16,
                                    'v' => 0x2F, 'w' => 0x11, 'x' => 0x2D, 'y' => 0x15, 'z' => 0x2C, '.' => 0x34, '/' => 0x35,
                                    _ => continue,
                                };
                                sc.push(c);
                                sc.push(c | 0x80);
                            }
                            sc.extend_from_slice(&[0x1C, 0x9C]);
                            inject_set1(&sc);
                            orbyt_kernel::serial_println!("[TKTEST] escrito {}", text);
                        }
                    }
                    match if watch && step != 9 { 1 } else { step } {
                        0 => {
                            for (x, y) in [(391, 473), (607, 593), (463, 473), (679, 573)] {
                                click(x, y);
                            }
                        }
                        2 => click(425, 287), // Edit menu
                        4 => inject_set1(&[0x01, 0x81, 0x1B, 0x9B, 0x03, 0x83, 0x1C, 0x9C]), // Esc + 2 ⏎
                        6 => {
                            // Drag the bottom-right corner 150×80 px further.
                            goto(718, 615);
                            inject_mouse(0, 0, 1, 0);
                            for _ in 0..10 {
                                inject_mouse(15, 8, 1, 0);
                            }
                            inject_mouse(0, 0, 0, 0);
                        }
                        8 => click(373, 222), // close button
                        9 if watch => {
                            // Stop the program so its messages get printed, then "fin".
                            for (id, title, w, h, serial) in soli::wl::windows() {
                                orbyt_kernel::serial_println!("[TKTEST] ventana {} '{}' {}x{} imagenes={}", id, title, w, h, serial);
                            }
                            soli::stop();
                        }
                        9 => {
                            for (id, title, w, h, serial) in soli::wl::windows() {
                                orbyt_kernel::serial_println!("[TKTEST] ventana {} '{}' {}x{} imagenes={}", id, title, w, h, serial);
                            }
                            if let Some((n, run, r)) = soli::session() {
                                orbyt_kernel::serial_println!("[TKTEST] sesion {} activa={} {:?}", n, run, r);
                            }
                            orbyt_kernel::serial_println!("[TKTEST] fin");
                            self.launched_ms = None;
                        }
                        _ => {
                            for (id, title, w, h, serial) in soli::wl::windows() {
                                orbyt_kernel::serial_println!("[TKTEST] ventana {} '{}' {}x{} imagenes={}", id, title, w, h, serial);
                            }
                            orbyt_kernel::serial_println!("[TKTEST] captura {} en {} ms", if watch { step } else { step / 2 }, now - first);
                        }
                    }
                }
                if option_env!("ORBYT_TK_GUI_WATCH").is_some()
                    && self.gui_step as usize >= STEPS.len()
                    && matches!(soli::session(), Some((_, false, _)))
                {
                    orbyt_kernel::serial_println!("[TKTEST] fin");
                    self.launched_ms = None;
                }
                return true;
            }
            if now.saturating_sub(t) > 240_000 || matches!(soli::session(), Some((_, false, _))) {
                self.launched_ms = None;
                for (id, title, w, h, serial) in soli::wl::windows() {
                    orbyt_kernel::serial_println!("[TKTEST] ventana {} '{}' {}x{} imagenes={}", id, title, w, h, serial);
                }
                if let Some((n, run, r)) = soli::session() {
                    orbyt_kernel::serial_println!("[TKTEST] sesion {} activa={} {:?}", n, run, r);
                }
                orbyt_kernel::serial_println!("[TKTEST] fin");
            }
        }
        if let Some(job) = &self.index_job {
            let r = job.lock().take();
            if let Some(r) = r {
                self.index_job = None;
                match r {
                    Ok(_) => {
                        if !self.query.trim().is_empty() {
                            self.do_search();
                        }
                    }
                    Err(e) => self.index_error = Some(e),
                }
                changed = true;
            }
        }
        let (finished, error, busy) = {
            let mut p = self.progress.lock();
            (p.finished.take(), p.error.take(), p.busy)
        };
        if let Some(msg) = finished {
            self.status = msg.lines().last().unwrap_or("").to_string();
            self.push_text(&msg, 0);
            self.reload_installed();
            if wsoli::enabled() && wsoli::installed() && !wsoli::prepared() && self.windows_after.is_none() {
                // Windows' folders are made now: the first program opens at once later.
                if let Err(e) = wsoli::prepare() {
                    self.status = e;
                }
            }
            if self.net_installing.take().is_some() && self.windows_after.is_none() && wsoli::prepared() {
                if let Err(e) = wsoli::prepare_net() {
                    self.status = e;
                }
            }
            if tk::ensure_busybox_links() {
                self.push_text("Utilidades de busybox registradas (busybox se ejecutó en Soli).", 2);
            }
            if !self.query.trim().is_empty() {
                self.do_search();
            }
            changed = true;
        } else if let Some(e) = error {
            self.status = e.clone();
            self.push_text(&e, 3);
            self.reload_installed();
            changed = true;
        } else if busy {
            changed = true;
        }
        if let Some(line) = self.pending.clone() {
            if self.run_in > 0 {
                self.run_in -= 1;
            } else {
                self.pending = None;
                self.run_now(&line);
            }
            changed = true;
        }
        changed
    }

    // ───────────── Layout ─────────────

    fn content(rect: Rect) -> Rect {
        Rect::new(rect.x + SIDE_W, rect.y, rect.w - SIDE_W, rect.h)
    }

    fn tab_rects(rect: Rect) -> [(Tab, Rect, &'static str); 6] {
        let x = rect.x + 10;
        let w = SIDE_W - 20;
        let y0 = rect.y + 112;
        [
            (Tab::Discover, Rect::new(x, y0, w, 30), "Descubrir"),
            (Tab::Installed, Rect::new(x, y0 + 34, w, 30), "Instalados"),
            (Tab::Apt, Rect::new(x, y0 + 68, w, 30), "apt y curl"),
            (Tab::Soli, Rect::new(x, y0 + 102, w, 30), "Soli · Linux"),
            (Tab::WSoli, Rect::new(x, y0 + 136, w, 30), "WSoli · Windows"),
            (Tab::Kits, Rect::new(x, y0 + 170, w, 30), "Kits · Permisos"),
        ]
    }

    fn search_rect(rect: Rect) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + 18, c.y + 16, c.w - 36, 32)
    }

    fn list_top(rect: Rect) -> i32 {
        rect.y + 86
    }

    /// Rows of the Discover tab: (name, version, description, installed size, graphical).
    fn discover_rows(&self) -> Vec<(String, String, String, u64, bool)> {
        let idx = tk::index();
        if self.query.trim().is_empty() || idx.is_none() {
            return tk::FEATURED
                .iter()
                .map(|(n, d)| match idx.as_ref().and_then(|i| i.get(n)) {
                    Some(p) => (p.name.clone(), p.version.clone(), d.to_string(), p.isize, p.is_graphical()),
                    None => (n.to_string(), String::new(), d.to_string(), 0, *n == "chromium"),
                })
                .collect();
        }
        let idx = idx.unwrap();
        self.results
            .iter()
            .map(|&i| {
                let p = &idx.pkgs[i];
                (p.name.clone(), p.version.clone(), p.desc.clone(), p.isize, p.is_graphical())
            })
            .collect()
    }

    fn row_button(rect: Rect, row_y: i32) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + c.w - 124, row_y + (ROW_H - 28) / 2, 104, 28)
    }

    fn input_rect(rect: Rect) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + 18, c.y + 16, c.w - 36 - 110, 32)
    }

    fn send_rect(rect: Rect) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + c.w - 18 - 100, c.y + 16, 100, 32)
    }

    const EXAMPLES: [&'static str; 5] = ["apt update", "apt search editor", "apt list", "apt help", "curl -I https://alpinelinux.org"];

    fn example_rects(rect: Rect) -> Vec<(Rect, &'static str)> {
        let c = Self::content(rect);
        let mut x = c.x + 18;
        let y = c.y + 56;
        let mut out = Vec::new();
        for e in Self::EXAMPLES {
            let (tw, _) = measure_text(e, FontStyle::Ui12);
            let w = tw + 18;
            if x + w > c.x + c.w - 18 {
                break;
            }
            out.push((Rect::new(x, y, w, 22), e));
            x += w + 6;
        }
        out
    }

    fn toggle_rect(&self, rect: Rect) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + c.w - 150, c.y + 14 - self.scroll, 128, 32)
    }

    const BUILTIN: [(&'static str, &'static str); 6] =
        [("notepad", "Bloc de notas"), ("winefile", "Archivos"), ("regedit", "Registro"), ("winecfg", "Ajustes"), ("winemine", "Buscaminas"), ("uninstaller", "Quitar programas")];

    fn builtin_rects(&self, rect: Rect) -> Vec<(Rect, &'static str, &'static str)> {
        let c = Self::content(rect);
        let mut x = c.x + 22;
        let y = c.y + 214 - self.scroll;
        let mut out = Vec::new();
        for (cmd, label) in Self::BUILTIN {
            let w = measure_text(label, FontStyle::Ui12).0 + 28;
            out.push((Rect::new(x, y, w, 28), cmd, label));
            x += w + 8;
        }
        out
    }

    /// What is added apart: (button or badge, package, label).
    fn net_rects(&self, rect: Rect) -> Vec<(Rect, &'static str, &'static str)> {
        let c = Self::content(rect);
        let mut x = c.x + 22;
        let y = c.y + 304 - self.scroll;
        let mut out = Vec::new();
        for p in [wsoli::MONO, wsoli::NET64, wsoli::NET32, wsoli::GRAPHICS, wsoli::WEB] {
            let label = wsoli::net_label(p);
            let w = measure_text(label, FontStyle::Ui12).0 + 28;
            out.push((Rect::new(x, y, w, 28), p, label));
            x += w + 8;
        }
        out
    }

    fn install_net(&mut self, package: &'static str) {
        match tk::install_async(wsoli::parts(package), self.progress.clone()) {
            Ok(()) => {
                self.net_installing = Some(package);
                self.status = format!("Instalando {}…", wsoli::net_label(package));
            }
            Err(e) => self.status = e,
        }
    }

    /// The welcome's card: (whole card, Windows row, Linux row, button).
    fn welcome_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let w = (rect.w - 60).min(520);
        let h = 420.min(rect.h - 20);
        let card = Rect::new(rect.x + (rect.w - w) / 2, rect.y + (rect.h - h) / 2, w, h);
        let row = |y: i32| Rect::new(card.x + 30, card.y + y, card.w - 60, 70);
        let b = Rect::new(card.x + (card.w - 180) / 2, card.y + card.h - 54, 180, 34);
        (card, row(182), row(262), b)
    }

    fn end_welcome(&mut self) {
        self.welcome = false;
        let _ = orbyt_kernel::fs::mkdir(&soli::root());
        let _ = orbyt_kernel::fs::mkdir(&soli::state_dir());
        let _ = orbyt_kernel::fs::write_file(&welcome_flag(), b"vista\n");
        orbyt_kernel::persist::mark_dirty();
        if wsoli::enabled() && !wsoli::installed() {
            self.tab = Tab::WSoli;
            self.focus = Focus::None;
            self.install_windows();
        } else if !soli::enabled() {
            self.tab = if wsoli::enabled() { Tab::WSoli } else { Tab::Soli };
            self.focus = Focus::None;
        }
    }

    fn set_soli(&mut self, on: bool) {
        soli::set_enabled(on);
        if on {
            tk::bootstrap();
        }
        self.status = String::from(if on { "Soli activada" } else { "Soli desactivada" });
        self.reload_installed();
    }

    fn set_wsoli(&mut self, on: bool) {
        wsoli::set_enabled(on);
        if on {
            tk::bootstrap();
        }
        self.status = String::from(if on { "WSoli activada" } else { "WSoli desactivada" });
    }

    /// Installs Wine and what it needs, with the usual progress card.
    fn install_windows(&mut self) {
        let names = wsoli::PACKAGES.iter().map(|p| p.to_string()).collect();
        match tk::install_async(names, self.progress.clone()) {
            Ok(()) => self.status = String::from("Instalando WSoli…"),
            Err(e) => self.status = e,
        }
    }

    // ───────────── Rendering ─────────────

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, SIDE_W, rect.h), theme);
        let c = Self::content(rect);
        canvas.fill_rect(c.x, c.y, c.w, c.h, theme.window_bg);

        draw_app_icon_64(canvas, rect.x + 14, rect.y + 12, AppIconKind::TranslateKit);
        draw_text(canvas, rect.x + 14, rect.y + 84, "TranslateKit", FontStyle::Ui14Bold, theme.text_primary);
        if self.welcome {
            self.render_welcome(canvas, rect, theme);
            return;
        }
        let n_inst = format!("{}", self.installed.len());
        for (tab, r, label) in Self::tab_rects(rect) {
            let dot = match tab {
                Tab::Soli => Some(if soli::enabled() { theme.success } else { theme.danger }),
                Tab::WSoli => Some(if wsoli::enabled() { theme.success } else { theme.danger }),
                _ => None,
            };
            let badge = if tab == Tab::Installed && !self.installed.is_empty() { Some(n_inst.as_str()) } else { None };
            widgets::draw_sidebar_item(canvas, r, label, badge, dot, self.tab == tab, theme);
        }

        let p = self.progress.lock().clone();
        let by = rect.y + rect.h - 92;
        if p.busy || !self.status.is_empty() || self.index_job.is_some() {
            let card = Rect::new(rect.x + 10, by, SIDE_W - 20, 80);
            fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.card_bg);
            stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.card_border);
            let (title, body) = if p.busy {
                ("apt", p.step.clone())
            } else if self.index_job.is_some() {
                ("Índice", String::from("Descargando la lista de paquetes…"))
            } else {
                ("Estado", self.status.clone())
            };
            draw_text(canvas, card.x + 10, card.y + 8, title, FontStyle::Ui12, theme.accent);
            draw_wrapped(canvas, card.x + 10, card.y + 26, card.w - 20, 3, &body, FontStyle::Ui12, theme.text_secondary);
            if p.busy && p.total > 0 {
                let bw = card.w - 20;
                fill_rounded_rect(canvas, card.x + 10, card.y + card.h - 10, bw, 4, 2, theme.divider);
                let fw = (bw as usize * p.done / p.total) as i32;
                fill_rounded_rect(canvas, card.x + 10, card.y + card.h - 10, fw.max(4), 4, 2, theme.accent);
            }
        }

        canvas.push_clip(c);
        if !soli::enabled() && !matches!(self.tab, Tab::Soli | Tab::WSoli | Tab::Kits) {
            draw_text(canvas, c.x + 24, c.y + 24, "Soli está desactivada", FontStyle::Ui14Bold, theme.text_primary);
            draw_text(
                canvas,
                c.x + 24,
                c.y + 48,
                "Sin Soli, OrbytOS no ejecuta programas de Linux. Actívala en la pestaña Soli.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
        } else {
            match self.tab {
                Tab::Discover => self.render_discover(canvas, rect, theme, ctx),
                Tab::Installed => self.render_installed(canvas, rect, theme),
                Tab::Apt => self.render_console(canvas, rect, theme, ctx),
                Tab::Soli => self.render_soli(canvas, rect, theme),
                Tab::WSoli => self.render_wsoli(canvas, rect, theme),
                Tab::Kits => self.render_kits(canvas, rect, theme),
            }
        }
        canvas.pop_clip();
    }

    fn render_discover(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let c = Self::content(rect);
        widgets::draw_input(
            canvas,
            Self::search_rect(rect),
            &self.query,
            "Buscar entre miles de programas de Linux (Intro)",
            self.focus == Focus::Search,
            ctx.cursor_blink_on,
            false,
            theme,
        );
        let info = match (tk::index(), &self.index_error) {
            (Some(i), _) => {
                if self.query.trim().is_empty() {
                    format!("Destacados · {} paquetes de Alpine Linux v3.21 disponibles para Soli", i.pkgs.len())
                } else {
                    format!("{} resultados para «{}»", self.results.len(), self.query.trim())
                }
            }
            (None, Some(e)) => format!("No se pudo descargar el índice: {}", e),
            (None, None) if self.index_job.is_some() => String::from("Descargando el índice de paquetes…"),
            (None, None) => String::from("Destacados · busca para descargar el índice completo"),
        };
        draw_text_clipped(canvas, c.x + 20, c.y + 58, c.w - 40, &info, FontStyle::Ui12, theme.text_muted);

        let busy = self.progress.lock().busy;
        let mut y = Self::list_top(rect) - self.scroll;
        for (name, ver, desc, isize, graphical) in self.discover_rows() {
            if y + ROW_H >= c.y + 80 && y < c.y + c.h {
                let row = Rect::new(c.x + 12, y, c.w - 24, ROW_H - 6);
                if row.contains(self.last_mx, self.last_my) {
                    fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 10, theme.surface_hover);
                }
                draw_text(canvas, c.x + 24, y + 8, &name, FontStyle::Ui14Bold, theme.text_primary);
                let (nw, _) = measure_text(&name, FontStyle::Ui14Bold);
                let mut bx = c.x + 24 + nw + 8;
                if !ver.is_empty() {
                    draw_text(canvas, bx, y + 10, &ver, FontStyle::Ui12, theme.text_muted);
                    bx += measure_text(&ver, FontStyle::Ui12).0 + 8;
                }
                if graphical {
                    widgets::draw_pill_badge(canvas, bx, y + 8, "Gráfica", theme.warning);
                }
                let size = if isize > 0 { format!(" · {}", fmt_size(isize)) } else { String::new() };
                draw_text_clipped(canvas, c.x + 24, y + 30, c.w - 180, &format!("{}{}", desc, size), FontStyle::Ui12, theme.text_secondary);
                let br = Self::row_button(rect, y);
                let is_inst = self.installed.iter().any(|(n, _)| *n == name);
                let (label, style) = if is_inst { ("Abrir", ButtonStyle::Secondary) } else { ("Instalar", ButtonStyle::Primary) };
                if !(busy && !is_inst) {
                    widgets::draw_button(canvas, br, label, style, br.contains(self.last_mx, self.last_my), theme);
                }
            }
            y += ROW_H;
        }
    }

    fn render_installed(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let c = Self::content(rect);
        draw_text(canvas, c.x + 20, c.y + 18, "Programas de Linux instalados en Soli", FontStyle::Ui14Bold, theme.text_primary);
        draw_text(
            canvas,
            c.x + 20,
            c.y + 42,
            "Viven en ~/.soli (se guardan con tus archivos) y los ejecuta Soli, aparte del kernel.",
            FontStyle::Ui12,
            theme.text_muted,
        );
        if self.installed.is_empty() {
            draw_text(canvas, c.x + 20, c.y + 90, "Aún no hay nada. Usa Descubrir o apt install <paquete>.", FontStyle::Ui12, theme.text_secondary);
            return;
        }
        let mut y = Self::list_top(rect) - self.scroll;
        for (name, ver) in &self.installed {
            if y + ROW_H >= c.y + 80 && y < c.y + c.h {
                draw_text(canvas, c.x + 24, y + 8, name, FontStyle::Ui14Bold, theme.text_primary);
                let (nw, _) = measure_text(name, FontStyle::Ui14Bold);
                draw_text(canvas, c.x + 32 + nw, y + 10, ver, FontStyle::Ui12, theme.text_muted);
                let cmds = tk::commands_of(name);
                let txt = if cmds.is_empty() { String::from("Biblioteca") } else { format!("Programas: {}", cmds.join(", ")) };
                draw_text_clipped(canvas, c.x + 24, y + 30, c.w - 260, &txt, FontStyle::Ui12, theme.text_secondary);
                let br = Self::row_button(rect, y);
                if cmds.iter().any(|c| c == name) {
                    widgets::draw_button(canvas, br, "Abrir", ButtonStyle::Secondary, br.contains(self.last_mx, self.last_my), theme);
                }
                let dr = Rect::new(br.x - 112, br.y, 104, br.h);
                widgets::draw_button(canvas, dr, "Desinstalar", ButtonStyle::Danger, dr.contains(self.last_mx, self.last_my), theme);
            }
            y += ROW_H;
        }
    }

    fn render_console(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let c = Self::content(rect);
        widgets::draw_input(canvas, Self::input_rect(rect), &self.cmd, "apt … o curl …", self.focus == Focus::Command, ctx.cursor_blink_on, false, theme);
        let rb = Self::send_rect(rect);
        widgets::draw_button(canvas, rb, "Enviar", ButtonStyle::Primary, rb.contains(self.last_mx, self.last_my), theme);
        for (r, e) in Self::example_rects(rect) {
            let bg = if r.contains(self.last_mx, self.last_my) { theme.surface_hover } else { theme.card_bg };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 11, bg);
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 11, theme.card_border);
            draw_text(canvas, r.x + 9, r.y + 4, e, FontStyle::Ui12, theme.text_secondary);
        }

        let out = Rect::new(c.x + 18, c.y + 88, c.w - 36, c.h - 104);
        fill_rounded_rect(canvas, out.x, out.y, out.w, out.h, 10, Color::rgb(15, 18, 26));
        canvas.push_clip(Rect::new(out.x + 4, out.y + 4, out.w - 8, out.h - 8));
        let (cw, lh) = measure_text("M", FontStyle::Mono14);
        let lh = lh + 3;
        let cols = ((out.w - 24) / cw.max(1)).max(10) as usize;
        let mut wrapped: Vec<(String, u8)> = Vec::new();
        for l in &self.lines {
            let chars: Vec<char> = l.text.chars().collect();
            if chars.is_empty() {
                wrapped.push((String::new(), l.kind));
            }
            for chunk in chars.chunks(cols) {
                wrapped.push((chunk.iter().collect(), l.kind));
            }
        }
        let visible = ((out.h - 20) / lh).max(1) as usize;
        let max_scroll = wrapped.len().saturating_sub(visible);
        let first = max_scroll.saturating_sub(self.out_scroll.max(0) as usize);
        let mut y = out.y + 10;
        for (t, k) in wrapped.iter().skip(first).take(visible + 1) {
            let col = match k {
                1 => Color::rgb(94, 234, 212),
                2 => Color::rgb(148, 163, 184),
                3 => Color::rgb(248, 113, 113),
                4 => Color::rgb(251, 191, 36),
                _ => Color::rgb(226, 232, 240),
            };
            draw_text(canvas, out.x + 12, y, t, FontStyle::Mono14, col);
            y += lh;
        }
        canvas.pop_clip();
    }

    fn render_soli(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let c = Self::content(rect);
        let x = c.x + 22;
        let mut y = c.y + 20 - self.scroll;
        draw_text(canvas, x, y, "Soli · Separated Orbyt Linux Instance", FontStyle::Ui14Bold, theme.text_primary);
        let tr = self.toggle_rect(rect);
        let on = soli::enabled();
        widgets::draw_button(
            canvas,
            tr,
            if on { "Desactivar" } else { "Activar" },
            if on { ButtonStyle::Danger } else { ButtonStyle::Primary },
            tr.contains(self.last_mx, self.last_my),
            theme,
        );
        y += 30;
        let active = soli::enabled();
        let w = widgets::draw_pill_badge(canvas, x, y, if active { "Activa" } else { "Desactivada" }, if active { theme.success } else { theme.danger });
        let state = if active {
            "El kernel tiene registrada la ABI de Linux de Soli."
        } else {
            "Los programas de Linux no se abren hasta que la actives."
        };
        draw_text(canvas, x + w + 10, y + 2, state, FontStyle::Ui12, theme.text_secondary);
        y += 32;
        for l in [
            "Soli es un módulo aparte (crates/soli): no forma parte del kernel de OrbytOS. El kernel",
            "solo ofrece una «ABI externa» genérica; Soli la usa para traducir las llamadas de Linux.",
            "Se activa y desactiva aparte de WSoli, que abre los programas de Windows.",
        ] {
            draw_text(canvas, x, y, l, FontStyle::Ui12, theme.text_secondary);
            y += 18;
        }
        y += 12;
        let items: [(bool, &str); 20] = [
            (true, "Ejecutables PIE estáticos y dinámicos (ld-musl y bibliotecas .so)"),
            (true, "Hilos: clone, futex, set_tid_address"),
            (true, "Scripts #! y execve"),
            (true, "Archivos, directorios y enlaces simbólicos en ~/.soli; /Users compartido"),
            (true, "Memoria: brk, mmap, munmap, mremap · TLS · hora · getrandom · /dev · /proc"),
            (true, "Procesos: fork, execve, wait4, tuberías, grupos y señales con manejador"),
            (true, "apt (paquetes reales de Alpine Linux) y curl, con la red de OrbytOS"),
            (true, "Memoria compartida (MAP_SHARED, memfd, /dev/shm, SysV shm), epoll y eventfd"),
            (true, "Sockets: AF_UNIX (con paso de descriptores), TCP y UDP por la red de OrbytOS, y DNS"),
            (true, "Servidores TCP y UDP: para este equipo, y para otros si activas NetKit"),
            (true, "IPv6 dentro de este equipo (fuera se usa IPv4)"),
            (true, "Arrastrar entre ventanas de Linux y de Windows"),
            (true, "Servidor gráfico Wayland: las ventanas de Linux (GTK, Qt, SDL…) son ventanas de OrbytOS, con ratón y teclado"),
            (true, "Scripts y triggers de los paquetes (cachés de fuentes, imágenes, MIME, iconos)"),
            (false, "X11 y aceleración por GPU (EGL/dmabuf)"),
            (true, "Varios procesos e hilos en distintas CPU a la vez"),
            (true, "Ejecutables no PIE (ET_EXEC)"),
            (true, "timerfd, signalfd e inotify"),
            (true, "Varios programas a la vez, de Linux y de Windows"),
            (true, "Sin límite de tamaño por instalación (los archivos caben en el disco y la RAM de OrbytOS)"),
        ];
        for (ok, t) in items {
            let w = widgets::draw_pill_badge(canvas, x, y, if ok { "Sí" } else { "Aún no" }, if ok { theme.success } else { theme.warning });
            draw_text_clipped(canvas, x + w + 10, y + 2, c.w - w - 50, t, FontStyle::Ui12, theme.text_primary);
            y += 26;
        }
    }

    fn render_wsoli(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let c = Self::content(rect);
        let x = c.x + 22;
        let mut y = c.y + 20 - self.scroll;
        let hover = |r: Rect| r.contains(self.last_mx, self.last_my);
        draw_text(canvas, x, y, "WSoli · Soli for Windows", FontStyle::Ui14Bold, theme.text_primary);
        let tr = self.toggle_rect(rect);
        let on = wsoli::enabled();
        widgets::draw_button(
            canvas,
            tr,
            if on { "Desactivar" } else { "Activar" },
            if on { ButtonStyle::Danger } else { ButtonStyle::Primary },
            hover(tr),
            theme,
        );
        y += 30;
        let ready = wsoli::installed();
        let (badge, color, text) = match (on, ready, wsoli::prepared(), wsoli::running()) {
            (false, ..) => ("Desactivada", theme.danger, "Los programas de Windows no se abren hasta que la actives."),
            (_, false, ..) => ("Sin instalar", theme.warning, "Falta instalar Wine: ocupa unos 750 MB (con sus bibliotecas y fuentes)."),
            (_, _, false, true) => ("Preparando", theme.warning, "Creando las carpetas y el registro de Windows…"),
            (_, _, _, true) => ("En uso", theme.success, "Hay programas de Windows abiertos."),
            _ => ("Activa", theme.success, "Haz doble clic en un .exe en el Explorador o el escritorio."),
        };
        let w = widgets::draw_pill_badge(canvas, x, y, badge, color);
        draw_text_clipped(canvas, x + w + 10, y + 2, c.w - w - 50, text, FontStyle::Ui12, theme.text_secondary);
        y += 32;
        for l in [
            "WSoli abre programas de Windows (.exe, .msi y .bat, de 32 y 64 bits). Las funciones de",
            "Windows las pone Wine, que se instala con apt y corre de forma nativa sobre Soli, sin",
            "máquina virtual. Cada programa tiene su propia memoria y sus ventanas son de OrbytOS.",
        ] {
            draw_text_clipped(canvas, x, y, c.w - 44, l, FontStyle::Ui12, theme.text_secondary);
            y += 18;
        }
        if let Some(p) = &self.windows_after {
            let name = p.rsplit('/').next().unwrap_or(p);
            let t = match self.net_needed {
                Some(n) => format!("{} necesita {}: pulsa su botón aquí abajo y se abrirá al terminar.", name, wsoli::net_label(n)),
                None => format!("{} se abrirá en cuanto WSoli esté lista.", name),
            };
            draw_text_clipped(canvas, x, y + 8, c.w - 44, &t, FontStyle::Ui12, theme.accent);
        }
        if on && ready {
            draw_text(canvas, x, c.y + 188 - self.scroll, "Incluidos con WSoli", FontStyle::Ui14Bold, theme.text_primary);
            for (r, _, label) in self.builtin_rects(rect) {
                widgets::draw_button(canvas, r, label, ButtonStyle::Secondary, hover(r), theme);
            }
            draw_text(canvas, x, c.y + 258 - self.scroll, "Añadidos: .NET, gráficos 3D y páginas web", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(
                canvas,
                x,
                c.y + 280 - self.scroll,
                c.w - 44,
                "De WineHQ (.NET Framework y páginas web), Microsoft (.NET 5 a 10, con su licencia) y Alpine (3D). Unos 200 MB cada uno.",
                FontStyle::Ui12,
                theme.text_secondary,
            );
            for (r, p, label) in self.net_rects(rect) {
                if wsoli::net_installed(p) {
                    widgets::draw_pill_badge(canvas, r.x, r.y + 4, label, theme.success);
                } else {
                    let style = if self.net_needed == Some(p) { ButtonStyle::Primary } else { ButtonStyle::Secondary };
                    widgets::draw_button(canvas, r, label, style, hover(r), theme);
                }
            }
        } else if on {
            let r = Self::install_rect(rect, self.scroll);
            if self.progress.lock().busy {
                draw_text(canvas, r.x, r.y + 6, "Instalando… (progreso abajo a la izquierda)", FontStyle::Ui12, theme.text_muted);
            } else {
                widgets::draw_button(canvas, r, "Instalar", ButtonStyle::Primary, hover(r), theme);
            }
        }
        y = c.y + if on && ready { 352 } else { 266 } - self.scroll;
        let items: [(bool, &str); 13] = [
            (true, "Programas de 64 y de 32 bits, instaladores .exe y .msi, consolas y archivos .bat"),
            (true, "Varios programas de Windows a la vez"),
            (true, "Tus carpetas: Documentos, Descargas, Escritorio… (y todo OrbytOS en la unidad Z:)"),
            (true, "Red, fuentes, registro y servicios de Windows; servidores que otros equipos usan (NetKit)"),
            (true, "Avisos y cerrojos entre hilos sin intermediario, para programas con muchos hilos y juegos"),
            (true, "Sonido, micrófono, cámara, portapapeles y avisos (permisos en la pestaña Kits)"),
            (true, "Programas hechos con .NET Framework y con .NET 5 a 10 (se añade aparte)"),
            (true, "Gráficos 3D: DirectX, OpenGL y Vulkan, dibujados con el procesador (sin tarjeta gráfica)"),
            (true, "Páginas web dentro de programas (se añade aparte)"),
            (false, "Juegos 3D exigentes a buena velocidad: hace falta usar la tarjeta gráfica"),
            (true, "Programas de Linux y de Windows a la vez"),
            (false, "Juegos con antitrampas de núcleo y programas que instalan controladores: no es posible"),
            (false, "Programas de 16 bits, de MS-DOS o para procesadores ARM: no es posible"),
        ];
        for (ok, t) in items {
            let label = if ok { "Sí" } else if t.ends_with("no es posible") { "No" } else { "Aún no" };
            let w = widgets::draw_pill_badge(canvas, x, y, label, if ok { theme.success } else { theme.warning });
            draw_text_clipped(canvas, x + w + 10, y + 2, c.w - w - 50, t.trim_end_matches(": no es posible"), FontStyle::Ui12, theme.text_primary);
            y += 26;
        }
    }

    /// Every Kit programs can use: its switch, name and what it gives them.
    const KITS: [(soli::kits::Kit, &'static str, &'static str); 6] = [
        (soli::kits::Kit::Camera, "CameraKit", "Usar tu cámara, a la vez que las apps de OrbytOS"),
        (soli::kits::Kit::Mic, "MicroKit", "Escuchar por tu micrófono"),
        (soli::kits::Kit::Clipboard, "ClipboardKit", "Copiar y pegar entre OrbytOS, Linux y Windows"),
        (soli::kits::Kit::Notify, "NotificationKit", "Mostrar avisos en el Centro de notificaciones"),
        (soli::kits::Kit::Open, "FileKit", "Abrir archivos, carpetas y direcciones con sus apps de OrbytOS"),
        (soli::kits::Kit::Net, "NetKit", "Dejar que otros equipos de tu red se conecten a sus servidores (apagado si no lo activas)"),
    ];

    fn kit_rows(rect: Rect, scroll: i32) -> Vec<(Rect, &'static (soli::kits::Kit, &'static str, &'static str))> {
        let c = Self::content(rect);
        Self::KITS.iter().enumerate().map(|(i, k)| (Rect::new(c.x + 22, c.y + 104 + i as i32 * 64 - scroll, c.w - 44, 56), k)).collect()
    }

    fn render_kits(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let c = Self::content(rect);
        let (x, y) = (c.x + 22, c.y + 20 - self.scroll);
        draw_text(canvas, x, y, "Kits de OrbytOS para Linux y Windows", FontStyle::Ui14Bold, theme.text_primary);
        for (i, l) in ["Los programas de Linux y de Windows usan estos Kits como si estuvieran en su sistema.", "Elige aquí qué les permites. OrbytOS te avisa cuando usan la cámara o el micrófono."]
            .iter()
            .enumerate()
        {
            draw_text_clipped(canvas, x, y + 30 + i as i32 * 18, c.w - 44, l, FontStyle::Ui12, theme.text_secondary);
        }
        for (r, k) in Self::kit_rows(rect, self.scroll) {
            let over = r.contains(self.last_mx, self.last_my);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, if over { theme.surface_hover } else { theme.card_bg });
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 12, theme.card_border);
            draw_text(canvas, r.x + 16, r.y + 10, k.1, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, r.x + 16, r.y + 32, r.w - 90, k.2, FontStyle::Ui12, theme.text_secondary);
            widgets::draw_toggle(canvas, r.right() - 58, r.y + (r.h - 21) / 2, soli::kits::allowed(k.0), theme);
        }
    }

    fn install_rect(rect: Rect, scroll: i32) -> Rect {
        let c = Self::content(rect);
        Rect::new(c.x + 22, c.y + 214 - scroll, 128, 32)
    }

    /// First run: what TranslateKit is for, each half with its own switch.
    fn render_welcome(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
        let (card, win, lin, button) = Self::welcome_rects(rect);
        draw_app_icon_64(canvas, card.x + (card.w - 64) / 2, card.y + 8, AppIconKind::TranslateKit);
        let center = |canvas: &mut Canvas, y: i32, t: &str, st: FontStyle, col: Color| {
            let w = measure_text(t, st).0;
            draw_text(canvas, card.x + (card.w - w) / 2, y, t, st, col);
        };
        center(canvas, card.y + 90, "Bienvenido a TranslateKit", FontStyle::Display32, theme.text_primary);
        center(canvas, card.y + 130, "Descubre más", FontStyle::Ui14, theme.text_secondary);
        for (r, title, text, on) in [
            (win, "Corre apps de Windows", "WSoli · abre archivos .exe como una app más", wsoli::enabled()),
            (lin, "Corre apps de Linux", "Soli · miles de programas con apt", soli::enabled()),
        ] {
            let over = r.contains(self.last_mx, self.last_my);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, if over { theme.surface_hover } else { theme.card_bg });
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, theme.card_border);
            draw_text(canvas, r.x + 20, r.y + 14, title, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, r.x + 20, r.y + 38, r.w - 100, text, FontStyle::Ui12, theme.text_secondary);
            widgets::draw_toggle(canvas, r.right() - 58, r.y + (r.h - 21) / 2, on, theme);
        }
        if wsoli::enabled() && !wsoli::installed() {
            center(canvas, win.y - 20, "Al continuar se instala lo necesario para Windows (unos 750 MB)", FontStyle::Ui12, theme.text_muted);
        }
        widgets::draw_button(canvas, button, "Continuar", ButtonStyle::Primary, button.contains(self.last_mx, self.last_my), theme);
    }

    // ───────────── Input ─────────────

    pub fn on_hover(&mut self, mx: i32, my: i32) -> bool {
        let changed = (mx, my) != (self.last_mx, self.last_my);
        self.last_mx = mx;
        self.last_my = my;
        changed
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        self.last_mx = mx;
        self.last_my = my;
        if self.welcome {
            let (_, win, lin, button) = Self::welcome_rects(rect);
            if win.contains(mx, my) {
                self.set_wsoli(!wsoli::enabled());
            } else if lin.contains(mx, my) {
                self.set_soli(!soli::enabled());
            } else if button.contains(mx, my) {
                self.end_welcome();
            }
            return AppAction::None;
        }
        for (tab, r, _) in Self::tab_rects(rect) {
            if r.contains(mx, my) {
                self.tab = tab;
                self.scroll = 0;
                self.focus = match tab {
                    Tab::Discover => Focus::Search,
                    Tab::Apt => Focus::Command,
                    _ => Focus::None,
                };
                if tab == Tab::Installed {
                    self.reload_installed();
                }
                return AppAction::None;
            }
        }
        if self.tab == Tab::Kits {
            if let Some((r, k)) = Self::kit_rows(rect, self.scroll).into_iter().find(|(r, _)| r.contains(mx, my)) {
                let _ = r;
                soli::kits::allow(k.0, !soli::kits::allowed(k.0));
            }
            return AppAction::None;
        }
        if self.tab == Tab::Soli {
            if self.toggle_rect(rect).contains(mx, my) {
                self.set_soli(!soli::enabled());
            }
            return AppAction::None;
        }
        if self.tab == Tab::WSoli {
            if self.toggle_rect(rect).contains(mx, my) {
                self.set_wsoli(!wsoli::enabled());
            } else if wsoli::enabled() && !wsoli::installed() {
                if Self::install_rect(rect, self.scroll).contains(mx, my) && !self.progress.lock().busy {
                    self.install_windows();
                }
            } else if wsoli::enabled() {
                if let Some((_, cmd, _)) = self.builtin_rects(rect).into_iter().find(|b| b.0.contains(mx, my)) {
                    self.status = match wsoli::open_builtin(cmd) {
                        Ok(t) => t,
                        Err(wsoli::Refused::Other(e)) => e,
                        Err(_) => String::new(),
                    };
                } else if let Some((_, p, _)) = self.net_rects(rect).into_iter().find(|b| b.0.contains(mx, my)) {
                    if !wsoli::net_installed(p) && !self.is_busy() {
                        self.install_net(p);
                    }
                }
            }
            return AppAction::None;
        }
        if !soli::enabled() {
            return AppAction::None;
        }
        match self.tab {
            Tab::Discover => {
                if Self::search_rect(rect).contains(mx, my) {
                    self.focus = Focus::Search;
                    return AppAction::None;
                }
                let busy = self.progress.lock().busy;
                let mut y = Self::list_top(rect) - self.scroll;
                for (name, ..) in self.discover_rows() {
                    if Self::row_button(rect, y).contains(mx, my) && my >= Self::list_top(rect) - 6 {
                        if self.installed.iter().any(|(n, _)| *n == name) {
                            self.open_installed(&name);
                        } else if !busy {
                            self.tab = Tab::Apt;
                            self.focus = Focus::Command;
                            self.queue(format!("apt install {}", name));
                        }
                        return AppAction::None;
                    }
                    y += ROW_H;
                }
            }
            Tab::Installed => {
                let mut y = Self::list_top(rect) - self.scroll;
                for (name, _) in self.installed.clone() {
                    let br = Self::row_button(rect, y);
                    let dr = Rect::new(br.x - 112, br.y, 104, br.h);
                    if br.contains(mx, my) && tk::commands_of(&name).iter().any(|c| *c == name) {
                        self.open_installed(&name);
                        return AppAction::None;
                    }
                    if dr.contains(mx, my) {
                        self.tab = Tab::Apt;
                        self.focus = Focus::Command;
                        self.queue(format!("apt remove {}", name));
                        return AppAction::None;
                    }
                    y += ROW_H;
                }
            }
            Tab::Apt => {
                if Self::input_rect(rect).contains(mx, my) {
                    self.focus = Focus::Command;
                } else if Self::send_rect(rect).contains(mx, my) {
                    let l = core::mem::take(&mut self.cmd);
                    self.queue(l);
                } else if let Some((_, e)) = Self::example_rects(rect).into_iter().find(|(r, _)| r.contains(mx, my)) {
                    self.queue(e.to_string());
                }
            }
            Tab::Soli | Tab::WSoli | Tab::Kits => {}
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if self.welcome {
            if key.code == KeyCode::Enter {
                self.end_welcome();
            }
            return AppAction::None;
        }
        match self.focus {
            Focus::Search => match key.code {
                KeyCode::Char(ch) if !key.ctrl => self.query.push(ch),
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Enter => self.do_search(),
                KeyCode::Escape => {
                    self.query.clear();
                    self.results.clear();
                }
                _ => {}
            },
            Focus::Command => match key.code {
                KeyCode::Char('l') if key.ctrl => self.lines.clear(),
                KeyCode::Char(ch) if !key.ctrl => self.cmd.push(ch),
                KeyCode::Backspace => {
                    self.cmd.pop();
                }
                KeyCode::Enter => {
                    let l = core::mem::take(&mut self.cmd);
                    self.queue(l);
                }
                KeyCode::Up => {
                    if self.hist_pos > 0 {
                        self.hist_pos -= 1;
                        self.cmd = self.history[self.hist_pos].clone();
                    }
                }
                KeyCode::Down => {
                    if self.hist_pos + 1 < self.history.len() {
                        self.hist_pos += 1;
                        self.cmd = self.history[self.hist_pos].clone();
                    } else {
                        self.hist_pos = self.history.len();
                        self.cmd.clear();
                    }
                }
                KeyCode::PageUp => self.out_scroll += 10,
                KeyCode::PageDown => self.out_scroll = (self.out_scroll - 10).max(0),
                _ => {}
            },
            Focus::None => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.tab == Tab::Apt {
            self.out_scroll = (self.out_scroll - delta * 3).max(0);
        } else {
            self.scroll = (self.scroll + delta * 40).clamp(0, 20_000);
        }
    }
}

fn fmt_size(b: u64) -> String {
    if b >= 1 << 20 {
        format!("{}.{} MB", b >> 20, ((b & 0xF_FFFF) * 10) >> 20)
    } else {
        format!("{} KB", (b >> 10).max(1))
    }
}

/// Draws text wrapped on word boundaries, at most `max_lines` lines.
fn draw_wrapped(canvas: &mut Canvas, x: i32, y: i32, w: i32, max_lines: usize, text: &str, style: FontStyle, color: Color) {
    let mut line = String::new();
    let mut n = 0;
    let mut yy = y;
    let (_, lh) = measure_text("Ag", style);
    for word in text.split(' ') {
        let cand = if line.is_empty() { word.to_string() } else { format!("{} {}", line, word) };
        if measure_text(&cand, style).0 > w && !line.is_empty() {
            draw_text_clipped(canvas, x, yy, w, &line, style, color);
            yy += lh + 2;
            n += 1;
            if n >= max_lines {
                return;
            }
            line = word.to_string();
        } else {
            line = cand;
        }
    }
    if !line.is_empty() && n < max_lines {
        draw_text_clipped(canvas, x, yy, w, &line, style, color);
    }
}

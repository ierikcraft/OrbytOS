use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, io, memory, net, pci, persist, power, rtc, task, timer};

use crate::appcheck;
use crate::appcheck_model;
use crate::apps::{craft, dolphin, oreo, shell, AppAction, AppContext, AppId};
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::i18n::Language;
use crate::keysign;
use crate::orp::{self, AppInstallModal, InstallModalResult};
use crate::orbytscript;
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

#[derive(Clone)]
struct TermLine {
    spans: Vec<(Color, String)>,
}

impl TermLine {
    fn plain(color: Color, text: impl Into<String>) -> Self {
        Self {
            spans: vec![(color, text.into())],
        }
    }

    fn plain_text(&self) -> String {
        let mut s = String::new();
        for (_, part) in &self.spans {
            s.push_str(part);
        }
        s
    }
}

pub struct TerminalApp {
    cwd: String,
    lines: Vec<TermLine>,
    input: String,
    cursor_col: usize,
    history: Vec<String>,
    hist_idx: Option<usize>,
    scroll_offset: usize,
    rion_link: Option<crate::rion::LinkRequest>,
    /// The local AI is answering `rion ask`.
    rion_waiting: bool,
    from_app_console: bool,
    last_rect: Cell<Rect>,
    install_modal: Option<AppInstallModal>,
    file_picker: Option<FilePickerModal>,
    cam_active: bool,
    cam_frame: Option<(u32, u32, Vec<u8>)>,
    cam_last_poll_ms: u64,
    cam_bridge_live: bool,
    cam_seq: u64,
    mic_active: bool,
    mic_level: i64,
    mic_bars: [i32; 16],
    mic_last_poll_ms: u64,
    env: shell::ShellEnv,
    /// Text selection: (anchor, focus) as (row, char col); row == lines.len() is the prompt row.
    sel: Option<((usize, usize), (usize, usize))>,
    selecting: bool,
    view_start: Cell<usize>,
    last_click: ((usize, usize), u64),
}

/// Commands implemented directly by the terminal (used by `which` and Tab completion).
pub const BUILTINS: &[&str] = &[
    "help", "clear", "rion", "uname", "neofetch", "sysinfo", "pwd", "cd", "mv", "write", "tree", "ps", "kill", "mem", "lspci", "cpu",
    "uptime", "ifconfig", "net", "dhcp", "ip", "ping", "nslookup", "ntp", "curl", "dolphin", "keysign", "appcheck", "install", "lang", "theme", "open", "kit", "reboot", "shutdown",
    "poweroff", "source", "repeat", "exit", "ring3", "ejecutar", "hilos", "nvme", "usb", "lsusb", "dmesg", "diag",
];

impl Drop for TerminalApp {
    fn drop(&mut self) {
        if self.cam_active {
            orbytscript::terminal_camera_set(false);
        }
        if self.mic_active {
            orbytscript::terminal_micro_set(false);
        }
    }
}

impl TerminalApp {
    pub fn new(ctx: &AppContext) -> Self {
        let mut t = Self {
            cwd: String::from("/Users/orbyt"),
            lines: Vec::new(),
            input: String::new(),
            cursor_col: 0,
            history: Vec::new(),
            hist_idx: None,
            scroll_offset: 0,
            rion_link: None,
            rion_waiting: false,
            from_app_console: false,
            last_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            install_modal: None,
            file_picker: None,
            cam_active: false,
            cam_frame: None,
            cam_last_poll_ms: 0,
            cam_bridge_live: false,
            cam_seq: 0,
            mic_active: false,
            mic_level: 0,
            mic_bars: [12; 16],
            mic_last_poll_ms: 0,
            env: shell::ShellEnv::new(),
            sel: None,
            selecting: false,
            view_start: Cell::new(0),
            last_click: ((usize::MAX, 0), 0),
        };
        t.run_neofetch(ctx);
        t.push_plain(
            Color::rgb(136, 144, 160),
            "Escribe 'help' para ver los comandos de OrbytShell.",
        );
        t.push_plain(Color::WHITE, "");
        t
    }

    pub fn has_live_kit(&self) -> bool {
        self.cam_active || self.mic_active
    }

    fn set_cam_active(&mut self, active: bool) {
        if active == self.cam_active {
            return;
        }
        self.cam_active = active;
        if active {
            self.cam_bridge_live = orbytscript::terminal_camera_set(true);
            self.cam_last_poll_ms = 0;
            self.cam_seq = 0;
            self.cam_frame = None;
        } else {
            orbytscript::terminal_camera_set(false);
            self.cam_frame = None;
            self.cam_bridge_live = false;
        }
    }

    fn set_mic_active(&mut self, active: bool) {
        if active == self.mic_active {
            return;
        }
        self.mic_active = active;
        if active {
            orbytscript::terminal_micro_set(true);
            self.mic_last_poll_ms = 0;
        } else {
            orbytscript::terminal_micro_set(false);
            self.mic_level = 0;
            self.mic_bars = [12; 16];
        }
    }

    /// Each terminal has its own conversation with the local AI.
    fn rion_session(&self) -> u64 {
        0x7E57_0000_0000_0000 ^ self as *const Self as u64
    }

    pub fn tick(&mut self) -> bool {
        let now = timer::uptime_ms();
        let mut dirty = false;
        if self.rion_waiting {
            if let Some(answer) = crate::rion::take_local(self.rion_session()) {
                self.rion_waiting = false;
                for line in answer.lines() {
                    self.push_plain(Color::rgb(170, 200, 255), format!("RionAI: {}", line));
                }
                dirty = true;
            }
        }
        if self.cam_active && now.saturating_sub(self.cam_last_poll_ms) >= 120 {
            self.cam_last_poll_ms = now;
            let mut seq = self.cam_seq;
            match orbytscript::poll_camera_frame(&mut seq) {
                orbytscript::CamPoll::Frame(w, h, rgba) => {
                    self.cam_seq = seq;
                    self.cam_frame = Some((w, h, rgba));
                    self.cam_bridge_live = true;
                }
                orbytscript::CamPoll::Warmup => {
                    self.cam_bridge_live = true;
                }
                orbytscript::CamPoll::Offline => {
                    // Sin cámara real no se inventa imagen.
                    self.cam_bridge_live = false;
                    self.cam_frame = None;
                }
            }
            dirty = true;
        }
        if self.mic_active && now.saturating_sub(self.mic_last_poll_ms) >= 140 {
            self.mic_last_poll_ms = now;
            match orbytscript::poll_mic_level_from_bridge() {
                Ok((lvl, bars)) => {
                    self.mic_level = lvl;
                    self.mic_bars = bars;
                }
                Err(()) => {
                    let t = (now / 140) as i32;
                    for i in 0..16i32 {
                        let phase = (t * 3 + i * 7) % 24;
                        let wave = if phase > 12 { 24 - phase } else { phase };
                        self.mic_bars[i as usize] = (14 + wave * 6).clamp(8, 92);
                    }
                    self.mic_level = self.mic_bars[4] as i64;
                }
            }
            dirty = true;
        }
        dirty
    }

    fn live_dock_height(&self) -> i32 {
        match (self.cam_active, self.mic_active) {
            (true, true) => 198,
            (true, false) => 154,
            (false, true) => 64,
            (false, false) => 0,
        }
    }

    fn dock_button_rects(&self, rect: Rect) -> (Option<Rect>, Option<Rect>, Option<Rect>) {
        let cam_photo = if self.cam_active {
            Some(Rect::new(rect.x + 202, rect.y + 60, 108, 28))
        } else {
            None
        };
        let cam_close = if self.cam_active {
            Some(Rect::new(rect.x + 318, rect.y + 60, 86, 28))
        } else {
            None
        };
        let mic_close = if self.mic_active {
            let my = rect.y + if self.cam_active { 150 } else { 8 };
            Some(Rect::new(rect.right() - 94, my + 8, 80, 28))
        } else {
            None
        };
        (cam_photo, cam_close, mic_close)
    }

    fn push_plain(&mut self, color: Color, text: impl Into<String>) {
        self.lines.push(TermLine::plain(color, text));
        self.trim_lines();
    }

    fn trim_lines(&mut self) {
        if self.lines.len() > MAX_LINES {
            let extra = self.lines.len() - MAX_LINES;
            self.lines.drain(0..extra);
        }
        self.scroll_offset = 0;
        self.sel = None;
    }

    /// Appends text that may contain ANSI SGR color codes (`\x1b[...m`) and tabs.
    fn push_ansi(&mut self, text: &str) {
        let default = Color::rgb(220, 226, 236);
        let body = text.strip_suffix('\n').unwrap_or(text);
        if body.is_empty() && text.is_empty() {
            return;
        }
        let mut color = default;
        for raw_line in body.split('\n') {
            let mut spans: Vec<(Color, String)> = Vec::new();
            let mut cur = String::new();
            let mut col = 0usize;
            let mut it = raw_line.chars().peekable();
            while let Some(c) = it.next() {
                if c == '\x1b' && it.peek() == Some(&'[') {
                    it.next();
                    let mut code = String::new();
                    let mut fin = 'm';
                    for d in it.by_ref() {
                        if d.is_ascii_alphabetic() {
                            fin = d;
                            break;
                        }
                        code.push(d);
                    }
                    if fin != 'm' {
                        continue;
                    }
                    let new_c = sgr_color(&code, color, default);
                    if new_c != color {
                        if !cur.is_empty() {
                            spans.push((color, core::mem::take(&mut cur)));
                        }
                        color = new_c;
                    }
                    continue;
                }
                match c {
                    '\t' => {
                        let n = 8 - col % 8;
                        for _ in 0..n {
                            cur.push(' ');
                        }
                        col += n;
                    }
                    '\r' => {}
                    c if (c as u32) < 32 => {}
                    _ => {
                        cur.push(c);
                        col += 1;
                    }
                }
            }
            if !cur.is_empty() || spans.is_empty() {
                spans.push((color, cur));
            }
            self.lines.push(TermLine { spans });
        }
        self.trim_lines();
    }

    fn short_cwd(&self) -> String {
        if self.cwd == "/Users/orbyt" {
            String::from("~")
        } else if let Some(rest) = self.cwd.strip_prefix("/Users/orbyt/") {
            format!("~/{}", rest)
        } else {
            self.cwd.clone()
        }
    }

    /// `curl [-I] [-i] [-o archivo] <url>`. Redirects are always followed.
    fn exec_curl(&mut self, args: &[&str], fg: Color, dim: Color, ok_c: Color, err_c: Color) {
        let (mut url, mut out) = (None, None);
        let (mut head, mut include) = (false, false);
        let mut it = args.iter();
        while let Some(&a) = it.next() {
            match a {
                "-I" | "--head" => head = true,
                "-i" | "--include" => include = true,
                "-o" | "--output" => match it.next() {
                    Some(&f) => out = Some(f),
                    None => return self.push_plain(err_c, "curl: falta el archivo de -o"),
                },
                "--silent" | "--location" | "--fail" | "--show-error" => {}
                _ if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| "sLfS".contains(c)) => {}
                _ if a.starts_with('-') => return self.push_plain(err_c, format!("curl: opción no soportada {}", a)),
                _ => url = Some(a),
            }
        }
        let Some(url) = url else {
            return self.push_plain(dim, "Uso: curl [-I cabeceras] [-i] [-o archivo] <http://...|https://...>");
        };
        let url = if url.starts_with("http://") || url.starts_with("https://") { String::from(url) } else { format!("https://{}", url) };
        let method = if head { "HEAD" } else { "GET" };
        // A file may be bigger than what is worth printing.
        let max = if out.is_some() { 8 * 1024 * 1024 } else { 120_000 };
        let resp = match net::http_request(method, &url, "", None, 15_000, max) {
            Ok(r) => r,
            Err(e) => return self.push_plain(err_c, format!("curl: {}", e)),
        };
        if head || include {
            self.push_plain(ok_c, format!("HTTP {}", resp.status_code));
            for (k, v) in &resp.headers {
                self.push_plain(fg, format!("{}: {}", k, v).chars().take(200).collect::<String>());
            }
            if head {
                return;
            }
        } else {
            self.push_plain(ok_c, format!("HTTP {} | {} | {} bytes", resp.status_code, resp.content_type, resp.body.len()));
        }
        if let Some(f) = out {
            let path = fs::normalize_path(&self.cwd, f);
            match fs::write_file(&path, &resp.body) {
                Ok(()) => {
                    orbyt_kernel::persist::mark_dirty();
                    self.push_plain(fg, format!("{} bytes guardados en {}", resp.body.len(), path));
                }
                Err(e) => self.push_plain(err_c, format!("curl: {}", e)),
            }
            return;
        }
        let text = String::from_utf8_lossy(&resp.body);
        for line in text.lines().take(20) {
            self.push_plain(fg, line.chars().take(92).collect::<String>());
        }
    }

    fn run_neofetch(&mut self, ctx: &AppContext) {
        let cpu = io::cpu_info();
        let mem = memory::stats();
        let up_s = timer::uptime_ms() / 1000;
        let used_kb = mem.heap_used_bytes / 1024;
        let heap_mb = mem.heap_total_bytes / (1024 * 1024);
        let ram_mb = mem.total_ram_bytes / (1024 * 1024);

        let accent = Color::rgb(96, 175, 255);
        let label = Color::rgb(138, 198, 255);
        let val = Color::rgb(228, 234, 244);

        let art = [
            "    .---.     ",
            " .-'  o  '-.  ",
            "/   .-=-.   \\ ",
            "|  (  *  )  | ",
            "\\   '-=-'   / ",
            " '-.     .-'  ",
            "    '---'     ",
        ];

        let os_name = orbyt_kernel::version::full_name();
        let info = [
            (os_name.as_str(), String::new()),
            ("OS: ", String::from("OrbytOS x86_64 UEFI")),
            ("Kernel: ", String::from("orbyt-kernel 0.1.0 (#[no_std])")),
            ("CPU: ", format!("{} ({} hilos)", cpu.brand_str(), cpu.logical_cores)),
            ("Memoria: ", format!("{} KB / {} MiB heap ({} MiB RAM)", used_kb, heap_mb, ram_mb)),
            ("Pantalla: ", format!("{}x{} 32bpp GOP", ctx.fb_width, ctx.fb_height)),
            ("Uptime: ", format!("{}s  •  PIT 250Hz", up_s)),
        ];

        for i in 0..art.len() {
            let mut spans = Vec::new();
            spans.push((accent, String::from(art[i])));
            if i == 0 {
                spans.push((Color::rgb(245, 248, 255), String::from(info[0].0)));
            } else {
                spans.push((label, String::from(info[i].0)));
                spans.push((val, info[i].1.clone()));
            }
            self.lines.push(TermLine { spans });
        }
    }

    fn execute(&mut self, raw: &str, ctx: &AppContext) -> AppAction {
        let typed = raw.trim();
        let prompt_str = format!("orbyt@orbytos {} % ", self.short_cwd());
        self.lines.push(TermLine {
            spans: vec![
                (Color::rgb(92, 214, 148), prompt_str),
                (Color::rgb(240, 244, 250), String::from(typed)),
            ],
        });
        self.trim_lines();
        if typed.is_empty() {
            return AppAction::None;
        }
        // History expansion: !! and !N
        let mut cmdline = String::from(typed);
        if cmdline.contains("!!") {
            if let Some(last) = self.history.last() {
                cmdline = cmdline.replace("!!", last);
            }
        } else if let Some(n) = cmdline.strip_prefix('!').and_then(|r| r.trim().parse::<usize>().ok()) {
            if let Some(h) = self.history.get(n.saturating_sub(1)) {
                cmdline = h.clone();
            }
        }
        if cmdline != typed {
            self.push_plain(Color::rgb(145, 154, 170), cmdline.clone());
        }
        if self.history.last().map(|l| l != &cmdline).unwrap_or(true) {
            self.history.push(cmdline.clone());
            if self.history.len() > 1000 {
                self.history.remove(0);
            }
        }
        self.hist_idx = None;
        self.run_line(&cmdline, ctx, 0)
    }

    /// Parses and runs a full command line (`;`, `&&`, `||`, pipes and redirections).
    fn run_line(&mut self, line: &str, ctx: &AppContext, depth: u32) -> AppAction {
        let err_c = Color::rgb(248, 113, 113);
        if depth > 8 {
            self.push_plain(err_c, "orbytsh: demasiada recursión");
            return AppAction::None;
        }
        self.env.vars.insert(String::from("PWD"), self.cwd.clone());
        let list = match shell::parse(line, &self.env, &self.cwd) {
            Ok(l) => l,
            Err(e) => {
                self.push_plain(err_c, format!("orbytsh: {}", e));
                self.env.last_status = 2;
                return AppAction::None;
            }
        };
        let mut action = AppAction::None;
        for (pipe, sep) in list {
            match sep {
                shell::Sep::And if self.env.last_status != 0 => continue,
                shell::Sep::Or if self.env.last_status == 0 => continue,
                _ => {}
            }
            let n = pipe.len();
            let mut stdin: Option<String> = None;
            for (i, stage) in pipe.into_iter().enumerate() {
                let last = i + 1 == n;
                if stage.argv.is_empty() {
                    for (k, v) in &stage.assigns {
                        self.env.vars.insert(k.clone(), v.clone());
                    }
                    self.env.last_status = 0;
                    continue;
                }
                if let Some(f) = &stage.input {
                    let p = fs::normalize_path(&self.cwd, f);
                    match fs::read_to_string(&p) {
                        Ok(t) => stdin = Some(t),
                        Err(e) => {
                            self.push_plain(err_c, format!("orbytsh: {}: {}", f, e));
                            self.env.last_status = 1;
                            break;
                        }
                    }
                }
                // VAR=x cmd: temporary variables for this command
                let saved: Vec<(String, Option<String>)> = stage
                    .assigns
                    .iter()
                    .map(|(k, v)| (k.clone(), self.env.vars.insert(k.clone(), v.clone())))
                    .collect();
                let capture = !last || stage.out.is_some();
                let (text, status, act) = self.run_stage(&stage.argv, stdin.take(), capture, ctx, depth);
                for (k, old) in saved {
                    match old {
                        Some(v) => {
                            self.env.vars.insert(k, v);
                        }
                        None => {
                            self.env.vars.remove(&k);
                        }
                    }
                }
                self.env.last_status = status;
                if !matches!(act, AppAction::None) {
                    action = act;
                }
                if let Some((f, append)) = &stage.out {
                    let p = fs::normalize_path(&self.cwd, f);
                    let mut data = if *append { fs::read_file(&p).unwrap_or_default() } else { Vec::new() };
                    data.extend_from_slice(shell::strip_ansi(&text).as_bytes());
                    if let Err(e) = fs::write_file(&p, &data) {
                        self.push_plain(err_c, format!("orbytsh: {}: {}", f, e));
                        self.env.last_status = 1;
                    } else {
                        persist::mark_dirty();
                    }
                } else if !last {
                    stdin = Some(text);
                } else if !text.is_empty() {
                    self.push_ansi(&text);
                }
            }
        }
        action
    }

    /// Runs one command. When `capture` is true its output is returned instead of printed.
    fn run_stage(&mut self, argv: &[String], stdin: Option<String>, capture: bool, ctx: &AppContext, depth: u32) -> (String, i32, AppAction) {
        if let Some(bad) = appvault_blocked(argv) {
            return (
                format!("\x1b[38;2;248;113;113mAppVault: '{}' no está disponible para apps (toca el sistema u otras apps)\x1b[0m\n", bad),
                126,
                AppAction::None,
            );
        }
        let cmd = argv[0].as_str();
        match cmd {
            "source" | "." | "sh" | "bash" | "orbytsh" => {
                let Some(f) = argv.get(1) else {
                    return (String::from("\x1b[38;2;248;113;113muso: source ARCHIVO\x1b[0m\n"), 2, AppAction::None);
                };
                let p = fs::normalize_path(&self.cwd, f);
                let script = match fs::read_to_string(&p) {
                    Ok(t) => t,
                    Err(e) => return (format!("\x1b[38;2;248;113;113m{}: {}: {}\x1b[0m\n", cmd, f, e), 1, AppAction::None),
                };
                let before = self.lines.len();
                let mut act = AppAction::None;
                for l in script.lines() {
                    let l = l.trim();
                    if l.is_empty() || l.starts_with('#') {
                        continue;
                    }
                    let a = self.run_line(l, ctx, depth + 1);
                    if !matches!(a, AppAction::None) {
                        act = a;
                    }
                }
                let st = self.env.last_status;
                return (if capture { self.take_lines_since(before) } else { String::new() }, st, act);
            }
            "repeat" => {
                let count = argv.get(1).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0).min(100);
                if count == 0 || argv.len() < 3 {
                    return (String::from("\x1b[38;2;248;113;113muso: repeat N COMANDO...\x1b[0m\n"), 2, AppAction::None);
                }
                let mut out = String::new();
                let mut st = 0;
                for _ in 0..count {
                    let (t, s2, _) = self.run_stage(&argv[2..], stdin.clone(), true, ctx, depth + 1);
                    out.push_str(&t);
                    st = s2;
                }
                if !capture {
                    self.push_ansi(&out);
                    return (String::new(), st, AppAction::None);
                }
                return (out, st, AppAction::None);
            }
            "exit" | "logout" => {
                return (String::from("Cierra la ventana con el botón rojo o Ctrl+W.\n"), 0, AppAction::None);
            }
            "help" if argv.len() > 1 && argv[1] == "all" => {
                let mut out = String::new();
                for (n, d) in shell::COMMANDS {
                    out.push_str(&format!("\x1b[38;2;92;214;148m{:<11}\x1b[0m {}\n", n, d));
                }
                return self.emit(out, 0, capture);
            }
            _ => {}
        }
        {
            let mut sctx = shell::ShCtx { cwd: &self.cwd, env: &mut self.env, history: &mut self.history };
            if let Some(out) = shell::run(argv, stdin.as_deref(), &mut sctx) {
                return self.emit(out.text, out.status, capture);
            }
        }
        // Built-in terminal commands (print straight to the screen).
        let before = self.lines.len();
        let act = self.exec_simple(argv, ctx);
        let err_c = Color::rgb(248, 113, 113);
        let failed = self.lines.len() > before && self.lines[before..].iter().any(|l| l.spans.iter().any(|(c, _)| *c == err_c));
        let status = if failed { 1 } else { 0 };
        let text = if capture { self.take_lines_since(before) } else { String::new() };
        (text, status, act)
    }

    fn emit(&mut self, text: String, status: i32, capture: bool) -> (String, i32, AppAction) {
        if capture {
            (text, status, AppAction::None)
        } else {
            self.push_ansi(&text);
            (String::new(), status, AppAction::None)
        }
    }

    fn take_lines_since(&mut self, before: usize) -> String {
        let before = before.min(self.lines.len());
        let mut out = String::new();
        for l in self.lines.drain(before..) {
            out.push_str(&l.plain_text());
            out.push('\n');
        }
        out
    }

    fn exec_simple(&mut self, argv: &[String], ctx: &AppContext) -> AppAction {
        let parts: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        let cmd = parts[0];
        let args = &parts[1..];
        let fg = Color::rgb(220, 226, 236);
        let dim = Color::rgb(145, 154, 170);
        let ok_c = Color::rgb(92, 214, 148);
        let err_c = Color::rgb(248, 113, 113);

        match cmd {
            "help" => {
                self.push_plain(Color::rgb(110, 180, 255), "Comandos disponibles en OrbytShell:");
                self.push_plain(fg, "  Sistema:  neofetch, sysinfo, uname, cpu, mem, lspci, ps, kill <pid>");
                self.push_plain(fg, "            date, uptime, theme <dark|light>, lang <es|en|ca>, open <app>");
                self.push_plain(fg, "  Archivos: ls [ruta], cd [ruta], pwd, cat <f>, touch <f>, mkdir <d>");
                self.push_plain(fg, "            rm <ruta>, write <f> <texto...>, tree [ruta]");
                self.push_plain(fg, "  Red:      ifconfig, net, dhcp, ip set ..., ping <host|ip>, nslookup <dom>, ntp, curl <url>");
                self.push_plain(fg, "  Procesos: ring3 [hola|memoria|privilegio|bucle], ejecutar <programa.elf>, hilos");
                self.push_plain(fg, "  Discos:   nvme [sector], usb (teclado, ratón, memorias USB)");
                self.push_plain(fg, "            dolphin - download <url|nombre|app> [-o nombre]");
                self.push_plain(fg, "            dolphin - list [url.dl | update | rm <id>], install <archivo.orp|nombre>");
                self.push_plain(fg, "            dolphin - keysign [url|ruta.ks | update | rm <id>]");
                self.push_plain(fg, "  KeySign:  keysign <status|certs|programs|sign|verify|export>");
                self.push_plain(fg, "  AppCheck: appcheck <status|scan|scan-all|selftest|sample|train|quarantine>");
                self.push_plain(fg, "  Kits:     kit - <Kit> [args...] (ej: kit - CameraKit, kit - AppInstallKit <id>)");
                self.push_plain(fg, "  RionAI:   rion toolbar <on|off|status>, rion ask <pregunta>");
                self.push_plain(fg, "  Control:  clear, echo <texto>, reboot, shutdown, source <script>, repeat N <cmd>");
                self.push_plain(Color::rgb(110, 180, 255), "Herramientas de texto y datos (combinables con | > >> < && || ;):");
                self.push_plain(fg, "  Texto:    grep, sed, awk, sort, uniq, cut, tr, head, tail, wc, rev, tac, nl, fold, diff, jq");
                self.push_plain(fg, "  Archivos: cp -r, rm -rf, mkdir -p, find, du, df, stat, file, tee, wget, zip, unzip [-l], basename, dirname");
                self.push_plain(fg, "  Datos:    calc, factor, primes, conv, seq, base64, sha256sum, md5sum, xxd, uuidgen, random");
                self.push_plain(fg, "  Sistema:  top, free, lscpu, lsblk, env, export, alias, history, which, cal, date +FMT");
                self.push_plain(fg, "  Extras:   cowsay, figlet, lolcat, fortune, colors, matrix, weather <ciudad>");
                self.push_plain(dim, "  Escribe 'help all' para la lista completa o 'man <comando>'. Tab autocompleta, ↑/↓ historial.");
                self.push_plain(dim, "  Ejemplo: ls -l | grep .txt | sort -r > lista.txt && cat lista.txt | lolcat");
            }
            "clear" | "reset" => {
                self.lines.clear();
                self.sel = None;
            }
            "rion" => {
                // Accepts `rion toolbar off`, `rion - toolbar off`, `rion --toolbar off`...
                let words: Vec<&str> = args
                    .iter()
                    .map(|a| a.trim_start_matches('-'))
                    .filter(|a| !a.is_empty())
                    .collect();
                match words.as_slice() {
                    ["toolbar", "off"] | ["toolbar", "0"] | ["toolbar", "hide"] => {
                        crate::prefs::set_rion_toolbar(false);
                        self.push_plain(ok_c, "RionAI: botón de la barra superior desactivado.");
                        self.push_plain(dim, "Vuelve a activarlo con: rion toolbar on");
                    }
                    ["toolbar", "on"] | ["toolbar", "1"] | ["toolbar", "show"] => {
                        crate::prefs::set_rion_toolbar(true);
                        self.push_plain(ok_c, "RionAI: botón de la barra superior activado (arriba a la izquierda).");
                    }
                    ["toolbar"] | ["toolbar", "status"] => {
                        let on = crate::prefs::rion_toolbar();
                        self.push_plain(fg, format!("RionAI toolbar: {}", if on { "on" } else { "off" }));
                    }
                    ["status"] => {
                        let on = crate::prefs::rion_toolbar();
                        self.push_plain(fg, format!("RionAI toolbar: {}", if on { "on" } else { "off" }));
                        if crate::aero::active() {
                            self.push_plain(ok_c, "IA local: activada (RionSilicon Aero, sin Internet)");
                        }
                        if crate::rion::is_linked() {
                            self.push_plain(ok_c, "RionAI: vinculado (conexión directa HTTPS a rionai.xyz)");
                        } else {
                            self.push_plain(dim, "RionAI: sin vincular (usa 'rion link')");
                        }
                    }
                    ["link"] => match crate::rion::link_start(&crate::prefs::snapshot().computer_name) {
                        Ok(req) => {
                            self.push_plain(Color::rgb(110, 180, 255), "Vincular este ordenador con RionAI:");
                            self.push_plain(fg, format!("  1. Abre {} en el navegador", req.url));
                            self.push_plain(ok_c, format!("  2. Introduce el código  {}", req.code));
                            self.push_plain(dim, "  3. Cuando lo aceptes, escribe: rion link check");
                            self.rion_link = Some(req);
                        }
                        Err(e) => self.push_plain(err_c, format!("rion link: {}", e)),
                    },
                    ["link", "check"] => {
                        let req = self.rion_link.clone();
                        match req {
                            None => self.push_plain(dim, "No hay ninguna vinculación en curso. Empieza con: rion link"),
                            Some(req) => match crate::rion::link_poll(&req) {
                                crate::rion::LinkStatus::Linked => {
                                    self.rion_link = None;
                                    self.push_plain(ok_c, "RionAI: ordenador vinculado. Ya puedes usar el chat.");
                                }
                                crate::rion::LinkStatus::Pending => {
                                    self.push_plain(dim, format!("Todavía pendiente. Acepta el código {} en el navegador.", req.code));
                                }
                                crate::rion::LinkStatus::Denied => {
                                    self.rion_link = None;
                                    self.push_plain(err_c, "Vinculación rechazada.");
                                }
                                crate::rion::LinkStatus::Expired => {
                                    self.rion_link = None;
                                    self.push_plain(err_c, "El código ha caducado. Vuelve a empezar con: rion link");
                                }
                                crate::rion::LinkStatus::Error(e) => self.push_plain(err_c, format!("rion link: {}", e)),
                            },
                        }
                    }
                    ["unlink"] => {
                        crate::rion::unlink();
                        self.push_plain(ok_c, "RionAI: clave borrada de este ordenador. (Puedes revocarla también en rionai.xyz.)");
                    }
                    ["ask", rest @ ..] if !rest.is_empty() => {
                        let q = rest.join(" ");
                        if self.rion_waiting {
                            self.push_plain(dim, "RionAI todavía está contestando.");
                            return AppAction::None;
                        }
                        if crate::aero::active() && crate::rion::ask_local_async(self.rion_session(), &q) {
                            self.rion_waiting = true;
                            self.push_plain(dim, "Aero está pensando… (en este equipo)");
                            return AppAction::None;
                        }
                        let answer = crate::rion::ask(0x7E57, &q);
                        for line in answer.lines() {
                            self.push_plain(Color::rgb(170, 200, 255), format!("RionAI: {}", line));
                        }
                    }
                    _ => {
                        self.push_plain(Color::rgb(110, 180, 255), "RionAI — asistente de OrbytOS");
                        self.push_plain(fg, "  rion toolbar off     Oculta el botón de chat de la barra superior");
                        self.push_plain(fg, "  rion toolbar on      Lo vuelve a mostrar");
                        self.push_plain(fg, "  rion toolbar status  Muestra el estado actual");
                        self.push_plain(fg, "  rion ask <pregunta>  Pregunta a RionAI desde la terminal");
                        self.push_plain(fg, "  rion link            Vincula este ordenador con tu cuenta RionAI");
                        self.push_plain(fg, "  rion link check      Comprueba si ya aceptaste el código");
                        self.push_plain(fg, "  rion unlink          Borra la clave de RionAI de este ordenador");
                    }
                }
            }
            "echo" => {
                self.push_plain(fg, args.join(" "));
            }
            "uname" => {
                self.push_plain(
                    fg,
                    format!(
                        "OrbytOS {} {} (compilación {}) x86_64 bare-metal UEFI",
                        orbyt_kernel::version::VERSION,
                        orbyt_kernel::version::CODENAME,
                        orbyt_kernel::version::BUILD
                    ),
                );
            }
            "dmesg" | "diag" => {
                // dmesg [palabras...]: líneas del registro de arranque que contienen alguna
                // de las palabras (sin distinguir mayúsculas). diag: además, el estado actual
                // y copia todo a BOOTLOG.TXT del pendrive.
                let log = orbyt_kernel::serial::boot_log();
                let words: Vec<String> = args.iter().map(|a| a.to_lowercase()).collect();
                let wanted = |l: &str| words.is_empty() || words.iter().any(|w| l.to_lowercase().contains(w.as_str()));
                if cmd == "dmesg" {
                    for line in log.lines().filter(|l| wanted(l)) {
                        self.push_plain(fg, line);
                    }
                } else {
                    for line in log.lines().filter(|l| {
                        let l = l.to_lowercase();
                        ["usb", "i2c", "hid", "touchpad", "ps/2", "pantalla", "err", "warn"].iter().any(|k| l.contains(k))
                    }) {
                        self.push_plain(fg, line);
                    }
                    for line in orbyt_kernel::diagnostics_text().lines() {
                        self.push_plain(fg, line);
                    }
                    match orbyt_kernel::save_diagnostics() {
                        Ok(_) => self.push_plain(dim, "Copiado a BOOTLOG.TXT del pendrive."),
                        Err(e) => self.push_plain(err_c, format!("BOOTLOG.TXT: {}", e)),
                    }
                }
            }
            "usb" | "lsusb" => {
                use orbyt_kernel::usb;
                if !usb::controller_present() {
                    self.push_plain(dim, "No hay controlador USB 3 (xHCI).");
                    return AppAction::None;
                }
                let devs = usb::describe_devices();
                if devs.is_empty() {
                    self.push_plain(dim, "No hay dispositivos USB conectados.");
                }
                for d in devs {
                    self.push_plain(fg, d);
                }
                if let Some((_, _, blocks, bs)) = usb::storage::info() {
                    let mut buf = vec![0u8; bs as usize];
                    match usb::storage::read_sectors(0, 1, &mut buf) {
                        Ok(()) => {
                            let sig = if buf.len() >= 512 && buf[510] == 0x55 && buf[511] == 0xAA { "con tabla de particiones/arranque" } else { "sin firma de arranque" };
                            self.push_plain(dim, format!("Memoria USB: {} bloques, sector 0 leído ({})", blocks, sig));
                        }
                        Err(e) => self.push_plain(err_c, format!("usb: {}", e)),
                    }
                }
            }
            "nvme" => {
                use orbyt_kernel::nvme;
                match nvme::info() {
                    None => self.push_plain(dim, "No hay ningún disco NVMe (añade un controlador NVMe a la máquina)."),
                    Some(i) => {
                        self.push_plain(fg, format!("Modelo:    {}", i.model));
                        self.push_plain(fg, format!("Serie:     {}", i.serial));
                        self.push_plain(fg, format!("Firmware:  {}", i.firmware));
                        if let Some((ma, mi)) = nvme::version() {
                            self.push_plain(fg, format!("NVMe:      {}.{}", ma, mi));
                        }
                        self.push_plain(
                            fg,
                            format!("Capacidad: {} MiB ({} sectores de {} bytes)", i.sectors * i.sector_size as u64 / (1024 * 1024), i.sectors, i.sector_size),
                        );
                        let lba = args.first().and_then(|a| a.parse::<u64>().ok()).unwrap_or(0);
                        let mut buf = vec![0u8; i.sector_size as usize];
                        let t0 = timer::uptime_ms();
                        match nvme::read_sectors(lba, 1, &mut buf) {
                            Ok(()) => {
                                self.push_plain(dim, format!("Sector {} ({} ms):", lba, timer::uptime_ms() - t0));
                                for row in buf.chunks(16).take(4) {
                                    let hex: Vec<String> = row.iter().map(|b| format!("{:02x}", b)).collect();
                                    let txt: String = row.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
                                    self.push_plain(fg, format!("  {}  {}", hex.join(" "), txt));
                                }
                            }
                            Err(e) => self.push_plain(err_c, format!("nvme: {}", e)),
                        }
                    }
                }
            }
            "hilos" => {
                use alloc::sync::Arc;
                use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
                use orbyt_kernel::{smp, thread};
                fn primes(from: u64, to: u64) -> u64 {
                    (from.max(2)..to).filter(|&n| (2..).take_while(|d| d * d <= n).all(|d| n % d != 0)).count() as u64
                }
                let t0 = timer::uptime_ms();
                // Three kernel threads on this core, preempted by the timer.
                let mut ids = Vec::new();
                let results: Arc<[AtomicU64; 3]> = Arc::new([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]);
                for i in 0..3u64 {
                    let r = results.clone();
                    match thread::spawn(&format!("primos-{}", i + 1), move || {
                        r[i as usize].store(primes(i * 40_000, (i + 1) * 40_000), Ordering::Relaxed);
                    }) {
                        Ok(id) => ids.push(id),
                        Err(e) => self.push_plain(err_c, format!("hilos: {}", e)),
                    }
                }
                // One job on another core, if there is one.
                let done = Arc::new(AtomicBool::new(false));
                let ap_res = Arc::new(AtomicU64::new(0));
                let ap_cpu = Arc::new(AtomicUsize::new(usize::MAX));
                {
                    let (d, r, c) = (done.clone(), ap_res.clone(), ap_cpu.clone());
                    smp::run_anywhere(move || {
                        c.store(smp::cpu_index(), Ordering::Relaxed);
                        r.store(primes(120_000, 160_000), Ordering::Relaxed);
                        d.store(true, Ordering::Release);
                    });
                }
                for id in &ids {
                    thread::join(*id);
                }
                let deadline = timer::uptime_ms() + 5_000;
                while !done.load(Ordering::Acquire) && timer::uptime_ms() < deadline {
                    unsafe {
                        orbyt_kernel::io::sti();
                        orbyt_kernel::io::hlt();
                    }
                }
                for (i, id) in ids.iter().enumerate() {
                    self.push_plain(
                        fg,
                        format!("Hilo {} (primos-{}): {} primos entre {} y {}", id, i + 1, results[i].load(Ordering::Relaxed), i * 40_000, (i + 1) * 40_000),
                    );
                }
                if done.load(Ordering::Acquire) {
                    let cpu = ap_cpu.load(Ordering::Relaxed);
                    self.push_plain(
                        fg,
                        format!("Núcleo {}: {} primos entre 120000 y 160000{}", cpu, ap_res.load(Ordering::Relaxed), if cpu == 0 { " (no hay otros núcleos)" } else { "" }),
                    );
                } else {
                    self.push_plain(err_c, "El trabajo enviado al otro núcleo no terminó a tiempo");
                }
                self.push_plain(ok_c, format!("Hecho en {} ms · {} núcleos en marcha", timer::uptime_ms() - t0, smp::cpus_online()));
            }
            "ring3" | "ejecutar" => {
                use orbyt_kernel::usermode::{self, demos, Image};
                let image = if cmd == "ejecutar" {
                    let Some(&target) = args.first() else {
                        self.push_plain(dim, "Uso: ejecutar <programa> (ELF x86-64 estático enlazado en 0x8000000000, o binario plano)");
                        return AppAction::None;
                    };
                    let norm = fs::normalize_path(&self.cwd, target);
                    match fs::read_file(&norm) {
                        Ok(bytes) if bytes.starts_with(b"ELF") => match Image::elf(&bytes) {
                            Ok(img) => img,
                            Err(e) => {
                                self.push_plain(err_c, format!("ejecutar: {}", e));
                                return AppAction::None;
                            }
                        },
                        Ok(bytes) => Image::flat(&bytes),
                        Err(e) => {
                            self.push_plain(err_c, format!("ejecutar: {}", e));
                            return AppAction::None;
                        }
                    }
                } else {
                    let (code, what) = match args.first().copied().unwrap_or("hola") {
                        "memoria" => (demos::read_kernel(), "intenta leer la memoria del kernel"),
                        "privilegio" => (demos::privileged(), "intenta ejecutar una instrucción privilegiada (cli)"),
                        "bucle" => (demos::spin(), "se queda en un bucle infinito"),
                        _ => (demos::hello(), "escribe un saludo con la llamada al sistema write"),
                    };
                    self.push_plain(dim, format!("Programa de prueba en ring 3: {}.", what));
                    Image::flat(&code)
                };
                let budget = if cmd == "ring3" { 2_000 } else { 10_000 };
                match usermode::run(&image, budget) {
                    Ok(out) => {
                        for line in out.output.lines() {
                            self.push_plain(fg, line);
                        }
                        match out.fault {
                            Some(why) => self.push_plain(
                                err_c,
                                format!("[pid {}] el kernel detuvo el programa: {} — el sistema sigue funcionando", out.pid, why),
                            ),
                            None => self.push_plain(ok_c, format!("[pid {}] terminó con código {} ({} ms)", out.pid, out.code, out.ms)),
                        }
                    }
                    Err(e) => self.push_plain(err_c, format!("{}: {}", cmd, e)),
                }
            }
            "neofetch" | "sysinfo" => {
                self.run_neofetch(ctx);
            }
            "pwd" => {
                self.push_plain(fg, self.cwd.clone());
            }
            "cd" => {
                let target = args.first().copied().unwrap_or("~");
                let norm = fs::normalize_path(&self.cwd, target);
                if fs::is_dir(&norm) {
                    self.cwd = norm;
                } else {
                    self.push_plain(err_c, format!("cd: no existe el directorio: {}", norm));
                }
            }
            "ls" => {
                let target = args.first().copied().unwrap_or(".");
                let norm = fs::normalize_path(&self.cwd, target);
                match fs::list_dir(&norm) {
                    Ok(entries) => {
                        if entries.is_empty() {
                            self.push_plain(dim, "(directorio vacío)");
                        }
                        for e in entries {
                            if e.is_dir {
                                self.push_plain(Color::rgb(104, 182, 255), format!("  {}/", e.name));
                            } else {
                                self.push_plain(fg, format!("  {:<26} {:>6} B", e.name, e.size));
                            }
                        }
                    }
                    Err(e) => self.push_plain(err_c, format!("ls: {}", e)),
                }
            }
            "cat" => {
                if let Some(&target) = args.first() {
                    let norm = fs::normalize_path(&self.cwd, target);
                    match fs::read_to_string(&norm) {
                        Ok(txt) => {
                            for line in txt.lines() {
                                self.push_plain(fg, line);
                            }
                        }
                        Err(e) => self.push_plain(err_c, format!("cat: {}", e)),
                    }
                } else {
                    self.push_plain(dim, "Uso: cat <archivo>");
                }
            }
            "touch" => {
                if let Some(&target) = args.first() {
                    let norm = fs::normalize_path(&self.cwd, target);
                    match fs::write_file(&norm, b"") {
                        Ok(()) => self.push_plain(ok_c, format!("Creado {}", norm)),
                        Err(e) => self.push_plain(err_c, format!("touch: {}", e)),
                    }
                }
            }
            "mkdir" => {
                if let Some(&target) = args.first() {
                    let norm = fs::normalize_path(&self.cwd, target);
                    match fs::mkdir(&norm) {
                        Ok(()) => self.push_plain(ok_c, format!("Directorio creado: {}", norm)),
                        Err(e) => self.push_plain(err_c, format!("mkdir: {}", e)),
                    }
                }
            }
            "rm" => {
                if let Some(&target) = args.first() {
                    let norm = fs::normalize_path(&self.cwd, target);
                    match fs::remove(&norm) {
                        Ok(()) => self.push_plain(ok_c, format!("Eliminado {}", norm)),
                        Err(e) => self.push_plain(err_c, format!("rm: {}", e)),
                    }
                }
            }
            "mv" => {
                if args.len() >= 2 {
                    let src = fs::normalize_path(&self.cwd, args[0]);
                    let dst = fs::normalize_path(&self.cwd, args[1]);
                    match fs::rename(&src, &dst) {
                        Ok(()) => self.push_plain(ok_c, format!("Movido {} -> {}", src, dst)),
                        Err(e) => self.push_plain(err_c, format!("mv: {}", e)),
                    }
                } else {
                    self.push_plain(dim, "Uso: mv <origen> <destino>");
                }
            }
            "write" => {
                if args.len() >= 2 {
                    let norm = fs::normalize_path(&self.cwd, args[0]);
                    let content = args[1..].join(" ");
                    match fs::write_file(&norm, content.as_bytes()) {
                        Ok(()) => self.push_plain(ok_c, format!("Escrito {} B en {}", content.len(), norm)),
                        Err(e) => self.push_plain(err_c, format!("write: {}", e)),
                    }
                } else {
                    self.push_plain(dim, "Uso: write <archivo> <contenido...>");
                }
            }
            "tree" => {
                let target = args.first().copied().unwrap_or(".");
                let norm = fs::normalize_path(&self.cwd, target);
                match fs::tree_lines(&norm) {
                    Ok(lines) => {
                        for l in lines {
                            self.push_plain(fg, l);
                        }
                    }
                    Err(e) => self.push_plain(err_c, format!("tree: {}", e)),
                }
            }
            "ps" => {
                self.push_plain(Color::rgb(110, 180, 255), "  PID  NOMBRE              ESTADO   MEMORIA");
                for p in task::list_processes() {
                    self.push_plain(
                        fg,
                        format!("  {:>3}  {:<18}  {:<7}  {:>5} KB", p.pid, p.name, p.state.as_str(), p.mem_kb),
                    );
                }
            }
            "kill" => {
                if let Some(pid_s) = args.first() {
                    if let Ok(pid) = pid_s.parse::<u32>() {
                        return AppAction::KillProcess(pid);
                    }
                }
                self.push_plain(dim, "Uso: kill <pid>");
            }
            "mem" => {
                let m = memory::stats();
                self.push_plain(fg, format!("RAM Física Total: {} MiB", m.total_ram_bytes / (1024 * 1024)));
                self.push_plain(fg, format!("Kernel Heap Total: {} MiB", m.heap_total_bytes / (1024 * 1024)));
                self.push_plain(fg, format!("Kernel Heap Usado: {} KB ({} asignaciones)", m.heap_used_bytes / 1024, m.alloc_count));
                self.push_plain(fg, format!("Kernel Heap Libre: {} MiB", m.heap_free_bytes / (1024 * 1024)));
            }
            "lspci" => {
                for d in pci::devices() {
                    self.push_plain(
                        fg,
                        format!(
                            "  {:02x}:{:02x}.{} [{:04x}:{:04x}] {} — {}",
                            d.bus, d.slot, d.func, d.vendor_id, d.device_id, d.vendor_name(), d.class_name()
                        ),
                    );
                }
            }
            "cpu" => {
                let c = io::cpu_info();
                self.push_plain(fg, format!("Vendor: {}", c.vendor_str()));
                self.push_plain(fg, format!("Modelo: {}", c.brand_str()));
                self.push_plain(fg, format!("Hilos:  {}", c.logical_cores));
                self.push_plain(
                    fg,
                    format!(
                        "Núcleos en marcha: {} (trabajos hechos en otros núcleos: {})",
                        orbyt_kernel::smp::cpus_online(),
                        orbyt_kernel::smp::jobs_done()
                    ),
                );
                self.push_plain(
                    fg,
                    format!(
                        "Aleatorio por hardware: {}",
                        if orbyt_kernel::random::hardware_available() { "sí (RDRAND/RDSEED)" } else { "no (entropía de temporización)" }
                    ),
                );
                self.push_plain(
                    fg,
                    format!(
                        "Flags:  SSE={} SSE2={} SSE4.2={} AVX={}",
                        c.sse, c.sse2, c.sse4_2, c.avx
                    ),
                );
            }
            "date" => {
                let dt = rtc::read_datetime();
                self.push_plain(
                    fg,
                    format!(
                        "{} {:02} {} {:04}  {:02}:{:02}:{:02}",
                        dt.weekday_es(),
                        dt.day,
                        dt.month_es(),
                        dt.year,
                        dt.hour,
                        dt.minute,
                        dt.second
                    ),
                );
            }
            "uptime" => {
                let ms = timer::uptime_ms();
                self.push_plain(fg, format!("Activo desde hace {} s ({} ticks @ 250 Hz)", ms / 1000, timer::ticks()));
            }
            "ifconfig" | "net" => {
                if !net::is_ready() {
                    self.push_plain(err_c, "eth0: adaptador Intel e1000 no detectado.");
                } else {
                    let cfg = net::net_config();
                    let (tx, rx, dev_id, mmio) = net::e1000::stats();
                    let link = net::e1000::link_up();
                    let mac = net::format_mac(net::e1000::mac_addr());
                    let mode_tag = if cfg.via_dhcp { "DHCP" } else { "estática" };
                    self.push_plain(ok_c, format!("eth0: Intel e1000 [8086:{:04x}] MMIO 0x{:x} ({})", dev_id, mmio, if link { "LINK UP" } else { "LINK DOWN" }));
                    self.push_plain(fg, format!("  MAC:     {}", mac));
                    self.push_plain(fg, format!("  IPv4:    {} / {} ({})", net::format_ip(cfg.ip), net::format_ip(cfg.mask), mode_tag));
                    self.push_plain(fg, format!("  Gateway: {}   DNS: {}", net::format_ip(cfg.gateway), net::format_ip(cfg.dns)));
                    self.push_plain(fg, format!("  Tráfico: TX {} paquetes, RX {} paquetes", tx, rx));
                    if let Some(p) = net::http_server::listening_port() {
                        self.push_plain(ok_c, format!("  Servidor directo HTTP: {}:{}", net::format_ip(cfg.ip), p));
                    }
                    for (ip, amac) in net::arp_entries() {
                        self.push_plain(dim, format!("  ARP:     {} -> {}", net::format_ip(ip), net::format_mac(amac)));
                    }
                }
            }
            "dhcp" => {
                if !net::is_ready() {
                    self.push_plain(err_c, "dhcp: adaptador Ethernet no inicializado");
                } else {
                    self.push_plain(dim, "Solicitando configuración por DHCP...");
                    if let Some(cfg) = net::dhcp_acquire(3500) {
                        self.push_plain(
                            ok_c,
                            format!(
                                "DHCP OK -> IP {}  Máscara {}  Gateway {}  DNS {}",
                                net::format_ip(cfg.ip),
                                net::format_ip(cfg.mask),
                                net::format_ip(cfg.gateway),
                                net::format_ip(cfg.dns),
                            ),
                        );
                    } else {
                        self.push_plain(err_c, "DHCP: sin respuesta del servidor en la red");
                    }
                }
            }
            "ip" => {
                if args.len() >= 4 && args[0] == "set" {
                    let p_ip = net::parse_ipv4(args[1]);
                    let p_mask = net::parse_ipv4(args[2]);
                    let p_gw = net::parse_ipv4(args[3]);
                    let p_dns = args.get(4).and_then(|s| net::parse_ipv4(s));
                    if let (Some(ip), Some(mask), Some(gw)) = (p_ip, p_mask, p_gw) {
                        let dns = p_dns.unwrap_or(gw);
                        net::set_config(net::NetConfig {
                            ip,
                            mask,
                            gateway: gw,
                            dns,
                            dhcp_server: [0, 0, 0, 0],
                            lease_secs: 0,
                            via_dhcp: false,
                        });
                        net::send_gratuitous_arp();
                        self.push_plain(
                            ok_c,
                            format!(
                                "IP estática aplicada: {} / {} gw {} dns {}",
                                net::format_ip(ip),
                                net::format_ip(mask),
                                net::format_ip(gw),
                                net::format_ip(dns),
                            ),
                        );
                    } else {
                        self.push_plain(err_c, "Formato IPv4 inválido. Uso: ip set <ip> <mascara> <gateway> [dns]");
                    }
                } else {
                    let cfg = net::net_config();
                    self.push_plain(
                        fg,
                        format!(
                            "IPv4 actual: {} / {} gw {} dns {}",
                            net::format_ip(cfg.ip),
                            net::format_ip(cfg.mask),
                            net::format_ip(cfg.gateway),
                            net::format_ip(cfg.dns),
                        ),
                    );
                    self.push_plain(dim, "Uso: ip set <ip> <mascara> <gateway> [dns]");
                }
            }
            "ping" => {
                if let Some(&target) = args.first() {
                    if !net::is_ready() {
                        self.push_plain(err_c, "ping: interfaz de red no inicializada");
                    } else {
                        match net::dns_resolve(target) {
                            Ok(ip) => {
                                let ip_s = net::format_ip(ip);
                                self.push_plain(fg, format!("PING {} ({}) 32 bytes de datos ICMP:", target, ip_s));
                                let mut ok_cnt = 0u32;
                                for seq in 1..=4u16 {
                                    match net::ping(ip, seq, 1500) {
                                        Some(rtt) => {
                                            ok_cnt += 1;
                                            self.push_plain(ok_c, format!("  Respuesta desde {}: seq={} ttl=64 tiempo={} ms", ip_s, seq, rtt));
                                        }
                                        None => {
                                            self.push_plain(err_c, format!("  Tiempo agotado para {} (seq={})", ip_s, seq));
                                        }
                                    }
                                }
                                let loss = (4 - ok_cnt) * 25;
                                self.push_plain(dim, format!("--- {} estadísticas: 4 enviados, {} recibidos, {}% pérdida ---", target, ok_cnt, loss));
                            }
                            Err(e) => self.push_plain(err_c, format!("ping: {}: {}", target, e)),
                        }
                    }
                } else {
                    self.push_plain(dim, "Uso: ping <host|ip>");
                }
            }
            "nslookup" => {
                if let Some(&domain) = args.first() {
                    match net::dns_resolve(domain) {
                        Ok(ip) => {
                            self.push_plain(dim, format!("Servidor DNS: {}", net::format_ip(net::dns_ip())));
                            self.push_plain(ok_c, format!("{} -> {}", domain, net::format_ip(ip)));
                        }
                        Err(e) => self.push_plain(err_c, format!("nslookup: {}", e)),
                    }
                } else {
                    self.push_plain(dim, "Uso: nslookup <dominio>");
                }
            }
            "curl" => self.exec_curl(args, fg, dim, ok_c, err_c),
            "dolphin" => {
                return self.exec_dolphin(args, fg, dim, ok_c, err_c);
            }
            "keysign" => {
                return self.exec_keysign(args, fg, dim, ok_c, err_c);
            }
            "appcheck" => {
                return self.exec_appcheck(args, fg, dim, ok_c, err_c);
            }
            "install" | "instalar" => {
                let mut force = false;
                let mut target_arg: Option<&str> = None;
                for &a in args {
                    if matches!(a, "--force" | "-f") {
                        force = true;
                    } else if target_arg.is_none() {
                        target_arg = Some(Self::strip_token_wrappers(a));
                    }
                }
                if let Some(arg) = target_arg.filter(|s| !s.is_empty()) {
                    if keysign::is_ks_source(arg) {
                        self.apply_keysign_list(arg, fg, dim, ok_c, err_c);
                        return AppAction::None;
                    }
                    let norm = fs::normalize_path(&self.cwd, arg);
                    if fs::exists(&norm) {
                        if keysign::is_ks_source(&norm) {
                            self.apply_keysign_list(&norm, fg, dim, ok_c, err_c);
                            return AppAction::None;
                        }
                        if let Ok(bytes) = fs::read_file(&norm) {
                            if let Ok((pkg, ks)) = keysign::verify_orp_bytes(&bytes) {
                                let ks_live = keysign::verify_package_online(&pkg);
                                if ks_live.is_blocked() || ks.is_blocked() {
                                    self.push_plain(
                                        err_c,
                                        format!("BLOQUEADO por KeySign: '{}' — {}", pkg.name, ks_live.detail_line()),
                                    );
                                    return AppAction::None;
                                }
                            }
                        }
                        if !force {
                            if let Ok(bytes) = fs::read_file(&norm) {
                                if let Ok((pkg, report)) = appcheck::inspect_orp_bytes(&bytes) {
                                    if report.verdict != appcheck::Verdict::Trusted {
                                        let col = if report.verdict == appcheck::Verdict::Malware {
                                            err_c
                                        } else {
                                            Color::rgb(251, 191, 36)
                                        };
                                        self.push_plain(
                                            col,
                                            format!(
                                                "AppCheck [{}]: '{}' (riesgo {}/100, firma {})",
                                                report.verdict.short_label(),
                                                pkg.name,
                                                report.malware_score,
                                                report.signature.short_label()
                                            ),
                                        );
                                        for fnd in report.findings.iter().take(3) {
                                            self.push_plain(dim, format!("  • [{}] {}: {}", fnd.severity.label(), fnd.title, fnd.detail));
                                        }
                                        if report.verdict != appcheck::Verdict::Malware {
                                            self.push_plain(
                                                dim,
                                                "  Confirma en el diálogo o usa 'install --force <archivo.orp>'.",
                                            );
                                        }
                                        self.install_modal = Some(AppInstallModal::new(pkg, bytes, norm));
                                        return AppAction::None;
                                    } else {
                                        self.push_plain(
                                            ok_c,
                                            format!(
                                                "AppCheck: Verificado y seguro (riesgo {}%, {})",
                                                report.malware_score,
                                                report.signature.short_label()
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        match orp::install_orp_file(&norm) {
                            Ok((dest, pkg, is_dolphin)) => {
                                persist::mark_dirty();
                                self.push_plain(
                                    ok_c,
                                    format!("Instalado {} v{} en {}", pkg.name, pkg.version, dest),
                                );
                                if is_dolphin {
                                    return AppAction::InstallDolphin;
                                }
                            }
                            Err(e) => self.push_plain(err_c, format!("install: {}", e)),
                        }
                    } else if let Some((pkg, bytes)) = orp::build_official_orp(arg) {
                        if pkg.native && pkg.id == "dolphin" {
                            let (p, sz, _) = dolphin::install_desktop_app();
                            self.push_plain(ok_c, format!("Instalado Dolphin (.orp) en {} ({} B)", p, sz));
                            return AppAction::InstallDolphin;
                        }
                        if pkg.native && pkg.id == "craft" {
                            let (p, sz, _) = craft::install_desktop_app();
                            self.push_plain(ok_c, format!("Instalado Craft (.orp) en {} ({} B)", p, sz));
                            return AppAction::None;
                        }
                        if pkg.native && pkg.id == "oreo" {
                            let (p, sz, _) = oreo::install_desktop_app();
                            self.push_plain(ok_c, format!("Instalado Oreo (.orp) en {} ({} B)", p, sz));
                            return AppAction::None;
                        }
                        let _ = fs::write_file(&format!("{}/{}.orp", dolphin::DOWNLOADS_DIR, pkg.id), &bytes);
                        if let Ok((dest, _, _)) = orp::install_orp_bytes(&bytes) {
                            persist::mark_dirty();
                            self.push_plain(ok_c, format!("Instalado {} (.orp) en {}", pkg.name, dest));
                        }
                    } else if let Some(ext) = dolphin::resolve_external_app(arg) {
                        self.push_plain(
                            Color::rgb(56, 189, 248),
                            format!(
                                "install: descargando '{}' desde lista '{}' ({})...",
                                ext.name, ext.list_id, ext.url
                            ),
                        );
                        match dolphin::download_url(&ext.url, None) {
                            Ok(res) => {
                                if let Ok((pkg, ks_live)) = keysign::verify_orp_file_online(&res.path) {
                                    if ks_live.is_blocked() {
                                        self.push_plain(
                                            err_c,
                                            format!("BLOQUEADO por KeySign: '{}' — {}", pkg.name, ks_live.detail_line()),
                                        );
                                        return AppAction::None;
                                    }
                                }
                                if !force {
                                    if let Ok(bytes) = fs::read_file(&res.path) {
                                        if let Ok((pkg, report)) = appcheck::inspect_orp_bytes(&bytes) {
                                            if report.verdict != appcheck::Verdict::Trusted {
                                                let col = if report.verdict == appcheck::Verdict::Malware {
                                                    err_c
                                                } else {
                                                    Color::rgb(251, 191, 36)
                                                };
                                                self.push_plain(
                                                    col,
                                                    format!(
                                                        "AppCheck [{}]: '{}' (riesgo {}/100, firma {})",
                                                        report.verdict.short_label(),
                                                        pkg.name,
                                                        report.malware_score,
                                                        report.signature.short_label()
                                                    ),
                                                );
                                                for fnd in report.findings.iter().take(3) {
                                                    self.push_plain(dim, format!("  • [{}] {}: {}", fnd.severity.label(), fnd.title, fnd.detail));
                                                }
                                                self.install_modal = Some(AppInstallModal::new(pkg, bytes, res.path));
                                                return AppAction::None;
                                            }
                                        }
                                    }
                                }
                                match orp::install_orp_file(&res.path) {
                                    Ok((dest, pkg, is_dolphin)) => {
                                        persist::mark_dirty();
                                        self.push_plain(
                                            ok_c,
                                            format!("Instalado {} v{} en {}", pkg.name, pkg.version, dest),
                                        );
                                        if is_dolphin {
                                            return AppAction::InstallDolphin;
                                        }
                                    }
                                    Err(e) => self.push_plain(err_c, format!("install: {}", e)),
                                }
                            }
                            Err(e) => self.push_plain(err_c, format!("install: {}", e)),
                        }
                    } else {
                        self.push_plain(
                            err_c,
                            format!(
                                "install: no existe '{}' ni esta en el catalogo oficial ni en listas .dl",
                                arg
                            ),
                        );
                    }
                } else {
                    self.push_plain(dim, "Uso: install [--force] <archivo.orp | archivo.ks | nombre_oficial | app_de_lista>");
                }
            }
            "lang" | "idioma" => {
                match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("es") | Some("español") | Some("espanol") | Some("spanish") => {
                        self.push_plain(ok_c, "Idioma cambiado a Español (ES)");
                        return AppAction::SetLanguage(Language::Es);
                    }
                    Some("en") | Some("english") | Some("ingles") | Some("inglés") => {
                        self.push_plain(ok_c, "Language switched to English (EN)");
                        return AppAction::SetLanguage(Language::En);
                    }
                    Some("ca") | Some("catala") | Some("català") | Some("catalan") | Some("catalán") => {
                        self.push_plain(ok_c, "Idioma canviat a Català (CA)");
                        return AppAction::SetLanguage(Language::Ca);
                    }
                    _ => self.push_plain(dim, "Uso: lang <es|en|ca>"),
                }
            }
            "theme" => {
                match args.first().copied() {
                    Some("light") | Some("claro") => {
                        self.push_plain(ok_c, "Cambiando a modo Claro...");
                        return AppAction::SetTheme(ThemeMode::Light);
                    }
                    Some("dark") | Some("oscuro") => {
                        self.push_plain(ok_c, "Cambiando a modo Oscuro...");
                        return AppAction::SetTheme(ThemeMode::Dark);
                    }
                    _ => self.push_plain(dim, "Uso: theme <dark|light>"),
                }
            }
            "open" => {
                if let Some(&arg) = args.first() {
                    if arg.starts_with("orbyt://")
                        || arg.starts_with("file://")
                        || arg.starts_with("http://")
                        || arg.starts_with("https://")
                    {
                        return AppAction::OpenUrl(String::from(arg));
                    }
                    match arg.to_lowercase().as_str() {
                        "explorer" | "finder" => return AppAction::OpenApp(AppId::Explorer),
                        "orbit" | "browser" | "navegador" => return AppAction::OpenApp(AppId::Browser),
                        "craft" | "studio" | "ide" => {
                            if craft::is_installed() {
                                return AppAction::OpenApp(AppId::Craft);
                            } else {
                                self.push_plain(
                                    err_c,
                                    "open: Craft no está instalado. Ejecuta: dolphin - download craft",
                                );
                            }
                        }
                        "oreo" | "vm" => {
                            if oreo::is_installed() {
                                return AppAction::OpenApp(AppId::Oreo);
                            } else {
                                self.push_plain(
                                    err_c,
                                    "open: Oreo no está instalado. Ejecuta: dolphin - download oreo",
                                );
                            }
                        }
                        "dolphin" => {
                            if dolphin::is_installed() {
                                return AppAction::OpenApp(AppId::Dolphin);
                            } else {
                                self.push_plain(
                                    err_c,
                                    "open: Dolphin no está instalado. Ejecuta: dolphin - download app",
                                );
                            }
                        }
                        "terminal" => return AppAction::OpenApp(AppId::Terminal),
                        "rionai" => return AppAction::OpenApp(AppId::RionAi),
                        "notes" | "notas" => return AppAction::OpenApp(AppId::Notes),
                        "calendar" | "calendario" => return AppAction::OpenApp(AppId::Calendar),
                        "clock" | "reloj" => return AppAction::OpenApp(AppId::Clock),
                        "tasks" | "tareas" => return AppAction::OpenApp(AppId::Tasks),
                        "converter" | "conversor" => return AppAction::OpenApp(AppId::Converter),
                        "calc" | "calculator" | "calculadora" => return AppAction::OpenApp(AppId::Calculator),
                        "monitor" | "activity" => return AppAction::OpenApp(AppId::ActivityMonitor),
                        "settings" | "ajustes" | "config" | "configuracion" | "configuracio" => {
                            return AppAction::OpenApp(AppId::Settings);
                        }
                        "audiox" | "music" | "musica" => return AppAction::OpenApp(AppId::Audiox),
                        "phone" | "mirroring" | "phonemirror" | "phone-mirroring" => {
                            return AppAction::OpenApp(AppId::PhoneMirror);
                        }
                        "paint" | "dibujo" | "canvas" => {
                            return AppAction::OpenApp(AppId::Paint);
                        }
                        "vault" | "llavero" | "keychain" | "passvault" | "keysafe" => {
                            return AppAction::OpenApp(AppId::Vault);
                        }
                        "diskutil" | "discos" | "disks" => {
                            return AppAction::OpenApp(AppId::DiskUtil);
                        }
                        "launchpad" => return AppAction::ToggleLaunchpad,
                        _ => {
                            if let Some(app) = orp::find_by_id(arg) {
                                return AppAction::OpenOrpId(app.id);
                            }
                            let norm = fs::normalize_path(&self.cwd, arg);
                            let lower = norm.to_ascii_lowercase();
                            if fs::exists(&norm) && !fs::is_dir(&norm) {
                                if keysign::is_ks_source(&lower) {
                                    return AppAction::OpenKsFile(norm);
                                }
                                if orp::is_orp_filename(&lower) {
                                    return AppAction::OpenOrpFile(norm);
                                }
                                if lower.ends_with(".png")
                                    || lower.ends_with(".avi")
                                    || orbyt_gfx::image::is_image_filename(&lower)
                                {
                                    return AppAction::OpenImageFile(norm);
                                }
                                if crate::apps::audiox::is_audio_filename(&lower) {
                                    return AppAction::OpenAudioFile(norm);
                                }
                                if crate::apps::pdfer::is_pdf_filename(&lower) {
                                    return AppAction::OpenPdfFile(norm);
                                }
                                if crate::zipkit::is_zip_filename(&lower) {
                                    return AppAction::OpenZipFile(norm);
                                }
                                if lower.ends_with(".html") || lower.ends_with(".htm") {
                                    return AppAction::OpenUrl(format!("file://{}", norm));
                                }
                                return AppAction::OpenNoteFile(norm);
                            } else {
                                self.push_plain(err_c, format!("open: no se encontró '{}'", arg));
                            }
                        }
                    }
                } else {
                    self.push_plain(dim, "Uso: open <launchpad|explorer|orbit|dolphin|oreo|notes|calendar|clock|tasks|converter|calc|monitor|settings|url>");
                }
            }
            "kit" => return self.exec_kit(args, ctx, fg, dim, ok_c, err_c),
            "ntp" => {
                if !prefs::is_network_allowed() || !net::is_ready() {
                    self.push_plain(err_c, "ntp: red no disponible");
                } else {
                    let srv = args.first().copied().unwrap_or("");
                    match net::ntp::sync(srv, 3500) {
                        Ok(unix) => {
                            let p = prefs::snapshot();
                            let adj = crate::i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
                            self.push_plain(
                                ok_c,
                                format!(
                                    "NTP sincronizado (unix {}): {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                                    unix, adj.year, adj.month, adj.day, adj.hour, adj.minute, adj.second
                                ),
                            );
                        }
                        Err(e) => self.push_plain(err_c, e),
                    }
                }
            }
            "arranque" => {
                let l = orbyt_kernel::guard::level();
                if args.first() == Some(&"normal") {
                    match orbyt_kernel::guard::forget() {
                        Ok(()) => self.push_plain(Color::WHITE, "El próximo arranque será normal."),
                        Err(e) => self.push_plain(Color::WHITE, format!("No se pudo: {}", e)),
                    }
                } else {
                    self.push_plain(Color::WHITE, format!("Arranque {}. «arranque normal» deja el modo seguro.", if l == 0 { "normal" } else { "en modo seguro" }));
                }
            }
            "reboot" => power::reboot(),
            "shutdown" | "poweroff" => power::shutdown(),
            other => {
                let near: Vec<&str> = shell::COMMANDS
                    .iter()
                    .map(|(n, _)| *n)
                    .chain(BUILTINS.iter().copied())
                    .filter(|n| n.len() > 1 && (n.starts_with(&other[..other.len().min(2)]) && edit_distance(n, other) <= 2))
                    .take(3)
                    .collect();
                self.push_plain(err_c, format!("orbytsh: comando no encontrado: {}", other));
                if !near.is_empty() {
                    self.push_plain(dim, format!("¿Quisiste decir: {}?", near.join(", ")));
                }
                self.env.last_status = 127;
            }
        }

        AppAction::None
    }

    fn exec_kit(
        &mut self,
        args: &[&str],
        ctx: &AppContext,
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) -> AppAction {
        if self.from_app_console {
            self.push_plain(
                err_c,
                "kit: solo permitido en la Terminal interactiva (bloqueado desde ConsoleKit)",
            );
            return AppAction::None;
        }
        let rest = if args.first() == Some(&"-") { &args[1..] } else { args };
        if rest.is_empty() {
            self.push_plain(Color::rgb(56, 189, 248), "Uso: kit - <NombreDelKit> [argumentos...]");
            self.push_plain(dim, "Escribe 'kit - list' para ver los Kits ejecutables desde Terminal.");
            return AppAction::None;
        }
        let kit = rest[0].trim_start_matches('-');
        let kargs = &rest[1..];
        match kit.to_ascii_lowercase().as_str() {
            "list" | "help" | "h" => {
                self.push_plain(Color::rgb(56, 189, 248), "Kits disponibles en Terminal interactiva:");
                self.push_plain(fg, "  kit - CameraKit [start|stop|capture [ruta]]   Visor en vivo / foto PNG");
                self.push_plain(fg, "  kit - MicroKit [start|stop]                  Medidor de micrófono en vivo");
                self.push_plain(fg, "  kit - AppInstallKit <id|ruta.orp|url>        Diálogo visual de instalación");
                self.push_plain(fg, "  kit - FileKit [pick [ext]]                   Selector gráfico de archivos");
                self.push_plain(fg, "  kit - SaveKit <dir|list|save|load|delete>    Almacenamiento interno terminal");
                self.push_plain(fg, "  kit - EditKit <read|write|append|mkdir|del>  Edición directa (sin /System)");
                self.push_plain(fg, "  kit - JavaKit <expresión JS>                 Evalúa JavaScript con JavaKit");
                self.push_plain(fg, "  kit - ControlKit <vol|bright|mute|theme|wifi|bt|lock>");
                self.push_plain(fg, "  kit - DolphinKit <download|probe> <url|id>   Descargador DolphinKit");
                self.push_plain(fg, "  kit - RionKit <pregunta>                     Consulta RionAI");
                self.push_plain(fg, "  kit - AudioxKit <play|open|pause|vol|tone|status>");
                self.push_plain(fg, "  kit - AppInfoKit                             Estado de ventana en pantalla");
                self.push_plain(fg, "  kit - ClipboardKit <get|set <texto>>         Portapapeles");
                self.push_plain(fg, "  kit - EmojiKit [open|search <texto>|random]  Selector de emojis del sistema");
                self.push_plain(fg, "  kit - PassKit | SystemKit                    Estado contraseña / sistema");
                self.push_plain(fg, "  kit - AccountKit                             OrbytAccount y apps conectadas");
                self.push_plain(fg, "  kit - KeySignKit [status|certs|sign|verify]  Certificados .ks y firmas");
                self.push_plain(fg, "  kit - NotificationKit <send|list|clear|dnd>  Notificaciones del escritorio");
            }
            "camerakit" | "camera" | "cam" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                if !orp::camera_installed() {
                    self.set_cam_active(false);
                    self.push_plain(err_c, orp::CAMERAKIT_NO_CAMERA);
                    return AppAction::None;
                }
                match sub.as_str() {
                    "stop" | "off" | "close" | "cerrar" => {
                        self.set_cam_active(false);
                        self.push_plain(dim, "CameraKit: cámara detenida");
                    }
                    "capture" | "photo" | "foto" => {
                        let dest = kargs
                            .get(1)
                            .map(|s| String::from(Self::strip_token_wrappers(s)))
                            .unwrap_or_else(|| String::from("/Users/orbyt/Pictures/terminal_cam.png"));
                        match orbytscript::capture_camera_png_to_path(&dest) {
                            Ok((p, sz, real)) => {
                                self.push_plain(
                                    ok_c,
                                    format!(
                                        "CameraKit: {} guardada en {} ({} B)",
                                        if real { "foto" } else { "foto" },
                                        p,
                                        sz
                                    ),
                                );
                            }
                            Err(e) => self.push_plain(err_c, format!("CameraKit: {}", e)),
                        }
                    }
                    _ => {
                        self.set_cam_active(true);
                        if self.cam_bridge_live {
                            self.push_plain(ok_c, "CameraKit: visor en directo abierto (Esc o 'Cerrar' para salir)");
                        } else {
                            self.set_cam_active(false);
                            self.push_plain(err_c, format!("CameraKit: {}", orbytscript::NO_CAMERA_MSG));
                        }
                    }
                }
            }
            "microkit" | "micro" | "mic" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                match sub.as_str() {
                    "stop" | "off" | "close" | "cerrar" => {
                        self.set_mic_active(false);
                        self.push_plain(dim, "MicroKit: micrófono cerrado");
                    }
                    _ => {
                        self.set_mic_active(true);
                        self.push_plain(ok_c, "MicroKit: medidor de audio abierto (Esc o 'Cerrar' para salir)");
                    }
                }
            }
            "appinstallkit" | "installkit" | "appinstall" | "install" => {
                let src_joined = kargs.join(" ");
                let src = Self::strip_token_wrappers(&src_joined);
                if src.is_empty() {
                    self.push_plain(dim, "Uso: kit - AppInstallKit <id_oficial | ruta.orp | url>");
                    return AppAction::None;
                }
                match orp::fetch_orp_package(src) {
                    Ok((pkg, bytes)) => {
                        let name = pkg.name.clone();
                        self.install_modal = Some(AppInstallModal::new(pkg, bytes, String::from(src)));
                        self.push_plain(ok_c, format!("AppInstallKit: ¿Quiere instalar '{}'?", name));
                    }
                    Err(e) => self.push_plain(err_c, format!("AppInstallKit: {}", e)),
                }
            }
            "filekit" | "file" => {
                let ext = kargs
                    .iter()
                    .find(|a| a.starts_with('.'))
                    .copied()
                    .unwrap_or("");
                self.file_picker = Some(FilePickerModal::new("FileKit — Terminal", &self.cwd, ext));
                self.push_plain(ok_c, "FileKit: selector de archivos abierto");
            }
            "savekit" | "save" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("list"));
                match sub.as_str() {
                    "dir" => {
                        if let Ok((dir, _, _)) = orbytscript::resolve_savekit_path("terminal", "probe.txt") {
                            self.push_plain(fg, format!("SaveKit dir: {}", dir));
                        }
                    }
                    "list" | "ls" => {
                        let _ = orbytscript::resolve_savekit_path("terminal", "probe.txt");
                        let dir = "/Users/orbyt/.appdata/terminal";
                        let entries = fs::list_dir(dir).unwrap_or_default();
                        self.push_plain(Color::rgb(56, 189, 248), format!("SaveKit ({}):", dir));
                        if entries.is_empty() {
                            self.push_plain(dim, "  (vacío)");
                        }
                        for e in entries {
                            self.push_plain(fg, format!("  {} ({} B)", e.name, e.size));
                        }
                    }
                    "save" | "write" => {
                        let Some(&fname) = kargs.get(1) else {
                            self.push_plain(dim, "Uso: kit - SaveKit save <archivo> <contenido...>");
                            return AppAction::None;
                        };
                        let body = if kargs.len() > 2 { kargs[2..].join(" ") } else { String::new() };
                        match orbytscript::resolve_savekit_path("terminal", fname) {
                            Ok((_, full, leaf)) => {
                                if orp::is_orp_filename(&leaf) {
                                    self.push_plain(err_c, "SaveKit: archivo .orp restringido; usa AppInstallKit");
                                } else if fs::write_file(&full, body.as_bytes()).is_ok() {
                                    persist::mark_dirty();
                                    self.push_plain(ok_c, format!("SaveKit: guardado {} ({} B)", full, body.len()));
                                } else {
                                    self.push_plain(err_c, "SaveKit: error al guardar");
                                }
                            }
                            Err(e) => self.push_plain(err_c, e),
                        }
                    }
                    "load" | "read" => {
                        let Some(&fname) = kargs.get(1) else {
                            self.push_plain(dim, "Uso: kit - SaveKit load <archivo>");
                            return AppAction::None;
                        };
                        match orbytscript::resolve_savekit_path("terminal", fname) {
                            Ok((_, full, _)) => match fs::read_to_string(&full) {
                                Ok(s) => self.push_plain(fg, s),
                                Err(e) => self.push_plain(err_c, format!("SaveKit: {}", e)),
                            },
                            Err(e) => self.push_plain(err_c, e),
                        }
                    }
                    "delete" | "del" | "rm" => {
                        let Some(&fname) = kargs.get(1) else {
                            self.push_plain(dim, "Uso: kit - SaveKit delete <archivo>");
                            return AppAction::None;
                        };
                        match orbytscript::resolve_savekit_path("terminal", fname) {
                            Ok((_, full, _)) => {
                                if fs::remove(&full).is_ok() {
                                    persist::mark_dirty();
                                    self.push_plain(ok_c, format!("SaveKit: eliminado {}", fname));
                                } else {
                                    self.push_plain(err_c, "SaveKit: no encontrado");
                                }
                            }
                            Err(e) => self.push_plain(err_c, e),
                        }
                    }
                    _ => self.push_plain(dim, "Uso: kit - SaveKit <dir|list|save|load|delete> ..."),
                }
            }
            "editkit" | "edit" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                let Some(&raw_p) = kargs.get(1) else {
                    self.push_plain(dim, "Uso: kit - EditKit <read|write|append|mkdir|delete> <ruta> [texto...]");
                    return AppAction::None;
                };
                match sub.as_str() {
                    "read" | "cat" => {
                        let norm = fs::normalize_path(&self.cwd, raw_p);
                        match fs::read_to_string(&norm) {
                            Ok(txt) => {
                                for l in txt.lines() {
                                    self.push_plain(fg, l);
                                }
                            }
                            Err(e) => self.push_plain(err_c, format!("EditKit: {}", e)),
                        }
                    }
                    "write" | "create" | "append" => {
                        let body = if kargs.len() > 2 { kargs[2..].join(" ") } else { String::new() };
                        match orbytscript::validate_edit_path(&fs::normalize_path(&self.cwd, raw_p)) {
                            Ok(norm) => {
                                orbytscript::OrbytRuntime::ensure_parent_dirs(&norm);
                                let data = if sub == "append" {
                                    let mut prev = fs::read_to_string(&norm).unwrap_or_default();
                                    prev.push_str(&body);
                                    prev
                                } else {
                                    body
                                };
                                if fs::write_file(&norm, data.as_bytes()).is_ok() {
                                    persist::mark_dirty();
                                    self.push_plain(ok_c, format!("EditKit: guardado {} ({} B)", norm, data.len()));
                                } else {
                                    self.push_plain(err_c, format!("EditKit: no se pudo escribir {}", norm));
                                }
                            }
                            Err(e) => self.push_plain(err_c, e),
                        }
                    }
                    "mkdir" => match orbytscript::validate_edit_path(&fs::normalize_path(&self.cwd, raw_p)) {
                        Ok(norm) => {
                            orbytscript::OrbytRuntime::ensure_parent_dirs(&format!("{}/_", norm));
                            if fs::is_dir(&norm) || fs::mkdir(&norm).is_ok() {
                                persist::mark_dirty();
                                self.push_plain(ok_c, format!("EditKit: carpeta {}", norm));
                            } else {
                                self.push_plain(err_c, format!("EditKit: error creando {}", norm));
                            }
                        }
                        Err(e) => self.push_plain(err_c, e),
                    },
                    "delete" | "del" | "rm" => match orbytscript::validate_edit_path(&fs::normalize_path(&self.cwd, raw_p)) {
                        Ok(norm) => {
                            if fs::remove(&norm).is_ok() {
                                persist::mark_dirty();
                                self.push_plain(ok_c, format!("EditKit: eliminado {}", norm));
                            } else {
                                self.push_plain(err_c, format!("EditKit: no se pudo eliminar {}", norm));
                            }
                        }
                        Err(e) => self.push_plain(err_c, e),
                    },
                    _ => self.push_plain(dim, "Uso: kit - EditKit <read|write|append|mkdir|delete> <ruta> [texto]"),
                }
            }
            "javakit" | "js" | "java" => {
                let code = kargs.join(" ");
                if code.trim().is_empty() {
                    self.push_plain(dim, "Uso: kit - JavaKit <expresión JavaScript>");
                    return AppAction::None;
                }
                let mut js = crate::javakit::JsEngine::new();
                match js.eval(&code) {
                    Ok(v) => {
                        for line in js.logs() {
                            self.push_plain(dim, format!("  [js] {}", line));
                        }
                        self.push_plain(ok_c, format!("JavaKit => {}", v.to_js_string()));
                    }
                    Err(e) => self.push_plain(err_c, format!("JavaKit error: {}", e)),
                }
            }
            "controlkit" | "control" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                match sub.as_str() {
                    "vol" | "volume" | "volumen" => {
                        if let Some(Ok(v)) = kargs.get(1).map(|s| s.parse::<i64>()) {
                            let cl = v.clamp(0, 100) as u8;
                            crate::prefs::set_volume(cl);
                            self.push_plain(ok_c, format!("ControlKit: volumen = {}%", cl));
                        } else {
                            self.push_plain(fg, format!("ControlKit: volumen = {}%", crate::prefs::snapshot().volume));
                        }
                    }
                    "bright" | "brillo" => {
                        if let Some(Ok(v)) = kargs.get(1).map(|s| s.parse::<i64>()) {
                            let cl = v.clamp(10, 100) as u8;
                            crate::prefs::set_brightness(cl);
                            self.push_plain(ok_c, format!("ControlKit: brillo = {}%", cl));
                        } else {
                            self.push_plain(fg, format!("ControlKit: brillo = {}%", crate::prefs::snapshot().brightness));
                        }
                    }
                    "mute" => {
                        crate::prefs::toggle_mute();
                        self.push_plain(ok_c, format!("ControlKit: mute = {}", crate::prefs::snapshot().muted));
                    }
                    "wifi" => {
                        crate::prefs::toggle_wifi();
                        self.push_plain(ok_c, format!("ControlKit: wifi = {}", crate::prefs::snapshot().wifi_enabled));
                    }
                    "bt" | "bluetooth" => {
                        crate::prefs::toggle_bluetooth();
                        self.push_plain(ok_c, format!("ControlKit: bluetooth = {}", crate::prefs::snapshot().bt_enabled));
                    }
                    "theme" | "tema" => match kargs.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                        Some("light") | Some("claro") => return AppAction::SetTheme(ThemeMode::Light),
                        Some("dark") | Some("oscuro") => return AppAction::SetTheme(ThemeMode::Dark),
                        _ => self.push_plain(dim, "Uso: kit - ControlKit theme <dark|light>"),
                    },
                    "lock" => return AppAction::LockScreen,
                    _ => self.push_plain(dim, "Uso: kit - ControlKit <vol [n]|bright [n]|mute|wifi|bt|theme|lock>"),
                }
            }
            "dolphinkit" | "dolphin" => return self.exec_dolphin(kargs, fg, dim, ok_c, err_c),
            "keysignkit" | "keysign" => return self.exec_keysign(kargs, fg, dim, ok_c, err_c),
            "appcheckkit" | "appcheck" => return self.exec_appcheck(kargs, fg, dim, ok_c, err_c),
            "rionkit" | "rion" => {
                let q = kargs.join(" ");
                if q.trim().is_empty() {
                    self.push_plain(dim, "Uso: kit - RionKit <pregunta>");
                } else {
                    let ans = crate::rion::ask(0x5445_524D_u64, &q);
                    for l in ans.lines() {
                        self.push_plain(Color::rgb(170, 200, 255), format!("RionKit: {}", l));
                    }
                }
            }
            "audioxkit" | "audiox" | "audio" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("status"));
                match sub.as_str() {
                    "open" => {
                        if let Some(&p) = kargs.get(1) {
                            let target = Self::strip_token_wrappers(p);
                            let norm = fs::normalize_path(&self.cwd, target);
                            self.push_plain(ok_c, format!("AudioxKit: abriendo {} en Audiox", norm));
                            return AppAction::OpenAudioFile(norm);
                        } else {
                            self.push_plain(ok_c, "AudioxKit: abriendo reproductor Audiox");
                            return AppAction::OpenApp(AppId::Audiox);
                        }
                    }
                    "play" => {
                        if let Some(&p) = kargs.get(1) {
                            let target = Self::strip_token_wrappers(p);
                            if target.starts_with("http://") || target.starts_with("https://") {
                                match crate::apps::audiox::play_url(target) {
                                    Ok(t) => self.push_plain(ok_c, format!("AudioxKit: reproduciendo {}", t)),
                                    Err(e) => self.push_plain(err_c, format!("AudioxKit: {}", e)),
                                }
                            } else {
                                let norm = fs::normalize_path(&self.cwd, target);
                                match crate::apps::audiox::play_file(&norm) {
                                    Ok(t) => self.push_plain(ok_c, format!("AudioxKit: reproduciendo {} ({})", t, norm)),
                                    Err(e) => self.push_plain(err_c, format!("AudioxKit: {}", e)),
                                }
                            }
                        } else {
                            crate::apps::audiox::resume();
                            self.push_plain(ok_c, "AudioxKit: reproduciendo");
                        }
                    }
                    "pause" => {
                        crate::apps::audiox::pause();
                        self.push_plain(fg, "AudioxKit: en pausa");
                    }
                    "resume" | "continue" => {
                        crate::apps::audiox::resume();
                        self.push_plain(ok_c, "AudioxKit: reanudado");
                    }
                    "stop" => {
                        crate::apps::audiox::stop();
                        self.push_plain(fg, "AudioxKit: detenido");
                    }
                    "vol" | "volume" | "volumen" => {
                        if let Some(Ok(v)) = kargs.get(1).map(|s| s.parse::<u8>()) {
                            crate::apps::audiox::set_volume(v);
                            self.push_plain(ok_c, format!("AudioxKit: volumen {}%", v.min(100)));
                        } else {
                            let st = crate::apps::audiox::snapshot();
                            self.push_plain(fg, format!("AudioxKit volumen: {}%", st.volume));
                        }
                    }
                    "tone" | "beep" => {
                        let hz = kargs.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(523);
                        let ms = kargs.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(180);
                        let ok = crate::apps::audiox::play_tone(hz, ms);
                        self.push_plain(if ok { ok_c } else { err_c }, format!("AudioxKit: tono {} Hz ({} ms)", hz, ms));
                    }
                    _ => {
                        let st = crate::apps::audiox::snapshot();
                        let track = if st.title.is_empty() { "(ninguna)" } else { &st.title };
                        self.push_plain(
                            fg,
                            format!(
                                "AudioxKit: playing={} paused={} vol={}% pista={}",
                                st.playing, st.paused, st.volume, track
                            ),
                        );
                    }
                }
            }
            "appinfokit" | "appinfo" => {
                self.push_plain(
                    fg,
                    "AppInfoKit (Terminal): estado=activa open=true visible=true focused=true minimized=false",
                );
            }
            "clipboardkit" | "clipboard" | "clip" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("get"));
                if matches!(sub.as_str(), "set" | "copy") && kargs.len() > 1 {
                    let txt = kargs[1..].join(" ");
                    crate::clipboard::set_text(&txt);
                    self.push_plain(ok_c, format!("ClipboardKit: copiado ({} chars)", txt.chars().count()));
                } else {
                    let txt = crate::clipboard::get_text();
                    self.push_plain(fg, if txt.is_empty() { "(portapapeles vacío)" } else { &txt });
                }
            }
            "emojikit" | "emoji" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("open"));
                match sub.as_str() {
                    "search" | "buscar" => {
                        let q = kargs[1..].join(" ");
                        let found: String = orbyt_gfx::emoji::search(&q, 60)
                            .into_iter()
                            .filter_map(orbyt_gfx::emoji::entry)
                            .map(|(c, _, _)| c)
                            .collect();
                        self.push_plain(fg, if found.is_empty() { String::from("(sin resultados)") } else { found });
                    }
                    "random" | "aleatorio" => {
                        let n = orbyt_gfx::emoji::count().max(1);
                        let i = (orbyt_kernel::random::u32() as usize) % n;
                        if let Some((c, _, name)) = orbyt_gfx::emoji::entry(i) {
                            self.push_plain(fg, format!("{}  {}", c, name));
                        }
                    }
                    _ => {
                        crate::emojikit::open("terminal");
                        self.push_plain(ok_c, "EmojiKit: selector abierto (el emoji se escribe aquí)");
                    }
                }
            }
            "accountkit" | "account" | "orbytaccount" => {
                for line in crate::account::status_lines() {
                    self.push_plain(fg, line);
                }
            }
            "passkit" | "pass" => {
                self.push_plain(
                    fg,
                    format!(
                        "PassKit: contraseña de usuario {}",
                        if crate::prefs::has_password() { "configurada" } else { "no configurada" }
                    ),
                );
            }
            "systemkit" | "system" | "sys" => {
                self.run_neofetch(ctx);
            }
            "notificationkit" | "notify" | "notif" => {
                let sub = kargs.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("list"));
                match sub.as_str() {
                    "send" | "notify" => {
                        let mut kind = "info";
                        let mut parts: Vec<&str> = Vec::new();
                        let mut i = 1usize;
                        while i < kargs.len() {
                            if (kargs[i] == "--kind" || kargs[i] == "-k") && i + 1 < kargs.len() {
                                kind = kargs[i + 1];
                                i += 2;
                            } else {
                                parts.push(kargs[i]);
                                i += 1;
                            }
                        }
                        if parts.is_empty() {
                            self.push_plain(dim, "Uso: kit - NotificationKit send [--kind info|success|warning|error|reminder] <título> [mensaje...]");
                        } else {
                            let title = parts[0];
                            let body = if parts.len() > 1 { parts[1..].join(" ") } else { String::new() };
                            let id = crate::notifications::push(
                                "orbyt_terminal",
                                "Terminal",
                                title,
                                &body,
                                crate::notifications::NotifKind::from_str(kind),
                            );
                            self.push_plain(ok_c, format!("NotificationKit: enviada #{} \"{}\"", id, title));
                        }
                    }
                    "clear" => {
                        crate::notifications::clear_all();
                        self.push_plain(ok_c, "NotificationKit: centro de notificaciones vacío");
                    }
                    "dnd" => {
                        let arg = kargs.get(1).map(|s| s.to_ascii_lowercase());
                        match arg.as_deref() {
                            Some("on") | Some("1") | Some("true") => crate::notifications::set_dnd(true),
                            Some("off") | Some("0") | Some("false") => crate::notifications::set_dnd(false),
                            _ => {
                                let _ = crate::notifications::toggle_dnd();
                            }
                        }
                        self.push_plain(
                            ok_c,
                            format!("NotificationKit: No molestar {}", if crate::notifications::is_dnd() { "activado" } else { "desactivado" }),
                        );
                    }
                    _ => {
                        let list = crate::notifications::list();
                        if list.is_empty() {
                            self.push_plain(dim, "NotificationKit: sin notificaciones recientes");
                        } else {
                            for n in list.iter().take(12) {
                                self.push_plain(
                                    fg,
                                    format!("#{} [{} {}] {}: {}", n.id, n.time_str, n.app_name, n.title, n.body),
                                );
                            }
                        }
                    }
                }
            }
            _ => {
                self.push_plain(err_c, format!("kit: Kit desconocido '{}'. Usa: kit - list", kit));
            }
        }
        AppAction::None
    }

    fn strip_token_wrappers(mut s: &str) -> &str {
        s = s.trim();
        loop {
            if s.len() >= 2
                && ((s.starts_with('(') && s.ends_with(')'))
                    || (s.starts_with('"') && s.ends_with('"'))
                    || (s.starts_with('\'') && s.ends_with('\'')))
            {
                s = s[1..s.len() - 1].trim();
            } else {
                break;
            }
        }
        s
    }

    fn apply_keysign_list(
        &mut self,
        raw_src: &str,
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) {
        let clean = Self::strip_token_wrappers(raw_src);
        self.push_plain(Color::rgb(56, 189, 248), format!("KeySign: instalando lista {}...", clean));
        match keysign::install_ks_source(clean, Some(&self.cwd)) {
            Ok(res) => {
                let verb = if res.updated { "actualizada" } else { "instalada" };
                self.push_plain(
                    ok_c,
                    format!(
                        "  Lista '{}' ({}) {} — {} cert, {} programas",
                        res.list.name,
                        res.list.id,
                        verb,
                        res.list.certs.len(),
                        res.list.programs.len()
                    ),
                );
                for c in res.list.certs.iter().take(6) {
                    let fp_short = &c.fingerprint[..16.min(c.fingerprint.len())];
                    self.push_plain(fg, format!("    Cert [{}] {} ({}...)", c.id, c.issuer, fp_short));
                }
                for p in res.list.programs.iter().take(12) {
                    let h_short = &p.sha256[..12.min(p.sha256.len())];
                    self.push_plain(fg, format!("    Prog {:<14} v{:<8} sha256:{}...", p.id, p.version, h_short));
                }
                if res.list.programs.len() > 12 {
                    self.push_plain(dim, format!("    ... y {} programas más (usa 'keysign programs')", res.list.programs.len() - 12));
                }
            }
            Err(e) => {
                self.push_plain(err_c, format!("keysign: {}", e));
            }
        }
    }

    fn exec_dolphin_keysign(
        &mut self,
        kargs: &[&str],
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) -> AppAction {
        if kargs.is_empty() {
            let lists = keysign::load_ks_lists();
            self.push_plain(Color::rgb(56, 189, 248), "KeySign • Certificados oficiales (.ks):");
            self.push_plain(
                ok_c,
                format!(
                    "  [Integrado] {} ({}) • {}...",
                    keysign::OFFICIAL_CERT_ID,
                    keysign::OFFICIAL_ISSUER,
                    &keysign::official_fingerprint()[..16]
                ),
            );
            if let Some((cid, iss, fp, craft, blocked)) = keysign::active_account_cert_info() {
                let st_txt = if blocked {
                    "BLOQUEADO (Malware)"
                } else if craft == "approved" {
                    "Craft Developer (aprobado)"
                } else if craft == "pending" {
                    "Craft Developer (pendiente)"
                } else {
                    "Independiente"
                };
                self.push_plain(
                    if blocked { err_c } else { fg },
                    format!("  [OrbytAccount] {} ({}) • {} • {}...", cid, iss, st_txt, &fp[..16.min(fp.len())]),
                );
            } else {
                self.push_plain(dim, "  [OrbytAccount] Sin sesión activa (inicia sesión en Ajustes → OrbytAccount para firmar)");
            }
            let blocked_list = keysign::load_blocked_certs();
            if !blocked_list.is_empty() {
                self.push_plain(err_c, format!("  Certificados bloqueados por malware: {}", blocked_list.len()));
            }
            if lists.is_empty() {
                self.push_plain(dim, "  (ninguna lista .ks instalada; usa: dolphin - keysign <url|ruta.ks>)");
            } else {
                self.push_plain(Color::rgb(56, 189, 248), format!("Listas .ks instaladas ({}):", lists.len()));
                for (idx, l) in lists.iter().enumerate() {
                    self.push_plain(
                        ok_c,
                        format!(
                            "  [{}] {} ({}) — {} cert, {} apps • {}",
                            idx + 1,
                            l.id,
                            l.name,
                            l.certs.len(),
                            l.programs.len(),
                            l.source
                        ),
                    );
                }
            }
            let signed = keysign::all_signed_programs();
            self.push_plain(dim, format!("Total programas firmados registrados: {} (usa 'keysign programs' o 'keysign sign <app>')", signed.len()));
            return AppAction::None;
        }
        let sub = kargs[0].to_ascii_lowercase();
        match sub.as_str() {
            "rm" | "remove" | "del" | "delete" | "borrar" | "eliminar" => {
                let Some(&sel) = kargs.get(1) else {
                    self.push_plain(dim, "Uso: dolphin - keysign rm <id|nº|url>");
                    return AppAction::None;
                };
                match keysign::remove_ks_list(sel) {
                    Ok(rem) => self.push_plain(ok_c, format!("Lista KeySign '{}' eliminada ({})", rem.id, rem.source)),
                    Err(e) => self.push_plain(err_c, format!("dolphin keysign rm: {}", e)),
                }
            }
            "update" | "refresh" | "actualizar" => {
                let sel = kargs.get(1).copied().map(Self::strip_token_wrappers);
                match keysign::refresh_ks_lists(sel) {
                    Ok(results) => {
                        for (id, res) in results {
                            match res {
                                Ok((cc, pc)) => self.push_plain(ok_c, format!("  [{}] actualizada ({} cert, {} apps)", id, cc, pc)),
                                Err(e) => self.push_plain(err_c, format!("  [{}] error: {}", id, e)),
                            }
                        }
                    }
                    Err(e) => self.push_plain(err_c, format!("dolphin keysign update: {}", e)),
                }
            }
            "add" | "install" | "instalar" | "añadir" | "anadir" => {
                let Some(&src) = kargs.get(1) else {
                    self.push_plain(dim, "Uso: dolphin - keysign <url|ruta.ks>");
                    return AppAction::None;
                };
                self.apply_keysign_list(src, fg, dim, ok_c, err_c);
            }
            _ => {
                self.apply_keysign_list(kargs[0], fg, dim, ok_c, err_c);
            }
        }
        AppAction::None
    }

    fn exec_keysign(
        &mut self,
        args: &[&str],
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) -> AppAction {
        let sub = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("status"));
        match sub.as_str() {
            "-h" | "--help" | "help" => {
                self.push_plain(Color::rgb(56, 189, 248), "KeySign — Certificados oficiales (.ks) y firma de programas OrbytOS");
                self.push_plain(fg, "  keysign status | certs                 Muestra autoridad oficial, certificado local y listas .ks");
                self.push_plain(fg, "  keysign programs | list                Lista todos los programas firmados registrados");
                self.push_plain(fg, "  keysign install <url|ruta.ks>          Instala una lista de certificados (.ks)");
                self.push_plain(fg, "  keysign update [id|nº]                 Actualiza listas .ks instaladas");
                self.push_plain(fg, "  keysign rm <id|nº|url>                 Elimina una lista .ks");
                self.push_plain(fg, "  keysign sign <ruta.orp | id_app>       Firma un programa usando OrbytOS");
                self.push_plain(fg, "  keysign unsign <id_app>                Elimina la firma local de un programa");
                self.push_plain(fg, "  keysign verify <ruta.orp | id_app>     Verifica firma KeySign (consulta OrbytAccount)");
                self.push_plain(fg, "  keysign accepted | blocked             Lista apps independientes aceptadas / certs bloqueados");
                self.push_plain(fg, "  keysign export [ruta.ks]               Exporta tu certificado y firmas locales a .ks");
            }
            "status" | "certs" | "info" => {
                return self.exec_dolphin_keysign(&[], fg, dim, ok_c, err_c);
            }
            "programs" | "programas" | "list" | "ls" => {
                let all = keysign::all_signed_programs();
                self.push_plain(Color::rgb(56, 189, 248), format!("Programas firmados en KeySign ({}):", all.len()));
                for p in &all {
                    let h_short = &p.sha256[..12.min(p.sha256.len())];
                    self.push_plain(
                        fg,
                        format!("  {:<14} v{:<7} cert:{:<18} sha256:{}...", p.id, p.version, p.cert_id, h_short),
                    );
                }
            }
            "install" | "add" => {
                let Some(&src) = args.get(1) else {
                    self.push_plain(dim, "Uso: keysign install <url|ruta.ks>");
                    return AppAction::None;
                };
                self.apply_keysign_list(src, fg, dim, ok_c, err_c);
            }
            "rm" | "remove" | "update" | "refresh" => {
                return self.exec_dolphin_keysign(args, fg, dim, ok_c, err_c);
            }
            "sign" | "firmar" => {
                let Some(&target) = args.get(1) else {
                    self.push_plain(dim, "Uso: keysign sign <ruta.orp | id_app>");
                    return AppAction::None;
                };
                match keysign::sign_installed_or_path(target, &self.cwd) {
                    Ok((rec, path)) => {
                        self.push_plain(
                            ok_c,
                            format!(
                                "KeySign: '{}' v{} firmado con OrbytOS ({}) -> {}",
                                rec.name, rec.version, rec.cert_id, path
                            ),
                        );
                        self.push_plain(dim, format!("  SHA-256: {}", rec.sha256));
                    }
                    Err(e) => self.push_plain(err_c, format!("keysign sign: {}", e)),
                }
            }
            "unsign" => {
                let Some(&id) = args.get(1) else {
                    self.push_plain(dim, "Uso: keysign unsign <id_app>");
                    return AppAction::None;
                };
                match keysign::unsign_local_program(id) {
                    Ok(rem) => self.push_plain(ok_c, format!("KeySign: firma local de '{}' eliminada", rem.id)),
                    Err(e) => self.push_plain(err_c, format!("keysign unsign: {}", e)),
                }
            }
            "verify" | "verificar" => {
                let Some(&target) = args.get(1) else {
                    self.push_plain(dim, "Uso: keysign verify <ruta.orp | id_app>");
                    return AppAction::None;
                };
                let clean = Self::strip_token_wrappers(target);
                let res = if !clean.contains('/') && !clean.contains('.') {
                    if let Some(info) = orp::find_by_id(clean) {
                        keysign::verify_orp_file_online(&info.pkg_path).map(|(p, s)| (p, s, info.pkg_path))
                    } else {
                        let norm = fs::normalize_path(&self.cwd, clean);
                        keysign::verify_orp_file_online(&norm).map(|(p, s)| (p, s, norm))
                    }
                } else {
                    let norm = fs::normalize_path(&self.cwd, clean);
                    if fs::exists(&norm) {
                        keysign::verify_orp_file_online(&norm).map(|(p, s)| (p, s, norm))
                    } else if let Some(info) = orp::find_by_id(clean) {
                        keysign::verify_orp_file_online(&info.pkg_path).map(|(p, s)| (p, s, info.pkg_path))
                    } else {
                        Err("Archivo o app no encontrado")
                    }
                };
                match res {
                    Ok((pkg, st, p)) => {
                        let col = if st.is_blocked() {
                            err_c
                        } else if st.is_verified() {
                            ok_c
                        } else {
                            Color::rgb(251, 191, 36)
                        };
                        self.push_plain(col, format!("KeySign [{}]: {} v{} ({})", st.short_label(), pkg.name, pkg.version, p));
                        self.push_plain(fg, format!("  {}", st.detail_line()));
                    }
                    Err(e) => self.push_plain(err_c, format!("keysign verify: {}", e)),
                }
            }
            "accepted" | "aceptados" => {
                let list = keysign::load_accepted_independent();
                self.push_plain(Color::rgb(56, 189, 248), format!("Apps de desarrolladores independientes aceptadas ({}):", list.len()));
                for (aid, cid, sha) in list {
                    self.push_plain(fg, format!("  {:<14} cert:{:<20} sha256:{}...", aid, cid, &sha[..12.min(sha.len())]));
                }
            }
            "blocked" | "bloqueados" => {
                let list = keysign::load_blocked_certs();
                self.push_plain(Color::rgb(56, 189, 248), format!("Certificados bloqueados por malware ({}):", list.len()));
                for (cid, uid, reason) in list {
                    self.push_plain(err_c, format!("  {} (cuenta {}) — {}", cid, uid, reason));
                }
            }
            "export" | "exportar" => {
                let dest = args
                    .get(1)
                    .copied()
                    .map(Self::strip_token_wrappers)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("/Users/orbyt/Downloads/orbytos_cert.ks");
                let norm = fs::normalize_path(&self.cwd, dest);
                match keysign::export_local_ks(&norm) {
                    Ok((out_path, count)) => {
                        self.push_plain(ok_c, format!("KeySign: lista .ks exportada en {} ({} programas firmados)", out_path, count));
                    }
                    Err(e) => self.push_plain(err_c, format!("keysign export: {}", e)),
                }
            }
            _ => {
                self.push_plain(err_c, format!("keysign: subcomando '{}' desconocido (usa 'keysign help')", sub));
            }
        }
        AppAction::None
    }

    fn print_appcheck_report(
        &mut self,
        report: &appcheck::AppCheckReport,
        source_label: &str,
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) {
        let vcol = match report.verdict {
            appcheck::Verdict::Trusted => ok_c,
            appcheck::Verdict::UnverifiedClean => Color::rgb(251, 191, 36),
            appcheck::Verdict::Suspicious => Color::rgb(251, 146, 60),
            appcheck::Verdict::Malware => err_c,
        };
        self.push_plain(
            vcol,
            format!(
                "AppCheck [{}]: {} v{} ({})",
                report.verdict.short_label(),
                report.app_name,
                report.version,
                source_label
            ),
        );
        self.push_plain(
            fg,
            format!(
                "  Firma KeySign: {} — {}",
                report.signature.short_label(),
                report.signature.detail_line()
            ),
        );
        self.push_plain(
            fg,
            format!(
                "  IA AppCheck: Riesgo {}/100 (ML {}%) • Familia: {} ({}%) • Archivos: {}",
                report.malware_score,
                report.ml_probability,
                report.threat_family.label(),
                report.family_confidence,
                report.scanned_files
            ),
        );
        self.push_plain(dim, format!("  SHA-256: {}", report.sha256));
        for fnd in &report.findings {
            let fcol = match fnd.severity {
                appcheck::Severity::Critical => err_c,
                appcheck::Severity::High => Color::rgb(251, 146, 60),
                appcheck::Severity::Warning => Color::rgb(251, 191, 36),
                appcheck::Severity::Info => ok_c,
            };
            self.push_plain(fcol, format!("  [{}] {}: {}", fnd.severity.label(), fnd.title, fnd.detail));
        }
    }

    fn exec_appcheck(
        &mut self,
        args: &[&str],
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) -> AppAction {
        let sub = args
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| String::from("status"));
        match sub.as_str() {
            "help" | "-h" | "--help" => {
                self.push_plain(Color::rgb(56, 189, 248), "AppCheck — Escáner IA de malware y firma KeySign para OrbytOS:");
                self.push_plain(fg, "  appcheck status                       Estado del modelo IA, entrenamiento y cuarentena");
                self.push_plain(fg, "  appcheck scan <ruta|id_app>           Analiza paquete .orp, script .orb/.js o app");
                self.push_plain(fg, "  appcheck scan-all                     Analiza todas las apps en /Applications");
                self.push_plain(fg, "  appcheck selftest                     Prueba el modelo con muestras de malware OrbytOS");
                self.push_plain(fg, "  appcheck sample <tipo>                Crea .orp de prueba inofensivo en Downloads");
                self.push_plain(dim, "    Tipos: stealer | ransomware | spyware | shell | dropper | sabotage | tampered | clean");
                self.push_plain(fg, "  appcheck train <malware|safe> <ruta>  Entrena AppCheck localmente con un ejemplo");
                self.push_plain(fg, "  appcheck samples                      Lista los ejemplos entrenados localmente");
                self.push_plain(fg, "  appcheck forget <hash_o_id>           Elimina un ejemplo del entrenamiento local");
                self.push_plain(fg, "  appcheck quarantine [list|add|rm]     Gestiona la carpeta de cuarentena");
            }
            "status" | "info" => {
                let samples = appcheck::load_local_samples();
                let mal_local = samples.iter().filter(|s| s.is_malware).count();
                let safe_local = samples.len() - mal_local;
                let quar = appcheck::list_quarantined();
                self.push_plain(Color::rgb(56, 189, 248), format!("AppCheck ({})", appcheck_model::MODEL_VERSION));
                self.push_plain(
                    fg,
                    format!(
                        "  Dataset base OrbytOS: {} ejemplos ({} malware, {} benignos) • train={} / test={}",
                        appcheck_model::MALWARE_SAMPLES + appcheck_model::BENIGN_SAMPLES,
                        appcheck_model::MALWARE_SAMPLES,
                        appcheck_model::BENIGN_SAMPLES,
                        appcheck_model::TRAIN_SAMPLES,
                        appcheck_model::TEST_SAMPLES
                    ),
                );
                self.push_plain(
                    ok_c,
                    format!(
                        "  Métricas test: Precisión {}% • F1 {}% • Familias {}%",
                        appcheck_model::TEST_ACCURACY_PCT,
                        appcheck_model::TEST_F1_PCT,
                        appcheck_model::FAMILY_ACCURACY_PCT
                    ),
                );
                self.push_plain(
                    fg,
                    format!(
                        "  Entrenamiento local: {} muestras ({} malware, {} seguras)",
                        samples.len(),
                        mal_local,
                        safe_local
                    ),
                );
                self.push_plain(fg, format!("  Cuarentena: {} archivo(s) en {}", quar.len(), appcheck::QUARANTINE_DIR));
            }
            "scan" | "check" | "analizar" => {
                let Some(&target) = args.get(1) else {
                    self.push_plain(dim, "Uso: appcheck scan <ruta.orp | ruta.orb | ruta.js | id_app>");
                    return AppAction::None;
                };
                let clean = Self::strip_token_wrappers(target);
                let norm = fs::normalize_path(&self.cwd, clean);
                let lower = norm.to_ascii_lowercase();
                if (lower.ends_with(".orb") || lower.ends_with(".js")) && fs::exists(&norm) {
                    match appcheck::inspect_script_file(&norm) {
                        Ok(rep) => self.print_appcheck_report(&rep, &norm, fg, dim, ok_c, err_c),
                        Err(e) => self.push_plain(err_c, format!("appcheck scan: {}", e)),
                    }
                    return AppAction::None;
                }
                match appcheck::resolve_target_orp(clean, &self.cwd) {
                    Ok((pkg, path)) => {
                        let rep = appcheck::inspect_package(&pkg);
                        self.print_appcheck_report(&rep, &path, fg, dim, ok_c, err_c);
                    }
                    Err(e) => self.push_plain(err_c, format!("appcheck scan: {}", e)),
                }
            }
            "scan-all" | "all" | "scanall" => {
                let results = appcheck::scan_all_installed();
                self.push_plain(Color::rgb(56, 189, 248), format!("AppCheck: analizando {} apps instaladas...", results.len()));
                let mut threats = 0usize;
                for (app, rep) in &results {
                    let col = match rep.verdict {
                        appcheck::Verdict::Trusted => ok_c,
                        appcheck::Verdict::UnverifiedClean => Color::rgb(251, 191, 36),
                        appcheck::Verdict::Suspicious => {
                            threats += 1;
                            Color::rgb(251, 146, 60)
                        }
                        appcheck::Verdict::Malware => {
                            threats += 1;
                            err_c
                        }
                    };
                    self.push_plain(
                        col,
                        format!(
                            "  {:<18} {:<24} riesgo {:>3}/100  firma:{}",
                            app.id,
                            rep.verdict.short_label(),
                            rep.malware_score,
                            rep.signature.short_label()
                        ),
                    );
                }
                if threats == 0 {
                    self.push_plain(ok_c, "Resumen AppCheck: 0 amenazas detectadas.");
                } else {
                    self.push_plain(err_c, format!("Resumen AppCheck: {} paquete(s) con alerta.", threats));
                }
            }
            "selftest" | "test" => {
                let cases = appcheck::run_selftest();
                let mut passed = 0usize;
                self.push_plain(Color::rgb(56, 189, 248), "AppCheck Self-Test (ejemplos de malware y apps oficiales de OrbytOS):");
                for (name, expected, rep, ok) in &cases {
                    if *ok {
                        passed += 1;
                    }
                    let col = if *ok { ok_c } else { err_c };
                    let tag = if *ok { "PASS" } else { "FAIL" };
                    self.push_plain(
                        col,
                        format!(
                            "  [{}] {:<18} -> {:<24} riesgo {:>3}/100 ({}) [esp: {}]",
                            tag,
                            name,
                            rep.verdict.short_label(),
                            rep.malware_score,
                            rep.threat_family.short_label(),
                            expected
                        ),
                    );
                }
                self.push_plain(
                    if passed == cases.len() { ok_c } else { err_c },
                    format!("Resultado Self-Test: {}/{} pruebas superadas.", passed, cases.len()),
                );
            }
            "sample" | "ejemplo" | "demo" => {
                let Some(&kind) = args.get(1) else {
                    self.push_plain(dim, "Uso: appcheck sample <stealer|ransomware|spyware|shell|dropper|sabotage|tampered|clean>");
                    return AppAction::None;
                };
                match appcheck::build_demo_sample(kind) {
                    Ok((_, bytes)) => {
                        let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
                        let clean_k = kind.trim().to_ascii_lowercase();
                        let out_p = format!("{}/test_{}.orp", dolphin::DOWNLOADS_DIR, clean_k);
                        match fs::write_file(&out_p, &bytes) {
                            Ok(()) => {
                                persist::mark_dirty();
                                self.push_plain(ok_c, format!("Muestra inofensiva '{}' guardada en {}", clean_k, out_p));
                                self.push_plain(dim, format!("  Pruébala con: appcheck scan {}  o  install {}", out_p, out_p));
                            }
                            Err(e) => self.push_plain(err_c, format!("appcheck sample: {}", e)),
                        }
                    }
                    Err(e) => self.push_plain(err_c, format!("appcheck sample: {}", e)),
                }
            }
            "train" | "entrenar" => {
                let (Some(&lbl), Some(&target)) = (args.get(1), args.get(2)) else {
                    self.push_plain(dim, "Uso: appcheck train <malware|safe> <ruta.orp | id_app>");
                    return AppAction::None;
                };
                let is_mal = match lbl.to_ascii_lowercase().as_str() {
                    "malware" | "mal" | "bad" | "threat" => true,
                    "safe" | "clean" | "benign" | "seguro" | "limpio" => false,
                    _ => {
                        self.push_plain(err_c, "Etiqueta inválida: usa 'malware' o 'safe'");
                        return AppAction::None;
                    }
                };
                match appcheck::train_local_sample(is_mal, target, &self.cwd) {
                    Ok(s) => {
                        let tag = if s.is_malware { "MALWARE" } else { "SEGURO" };
                        self.push_plain(
                            ok_c,
                            format!(
                                "AppCheck entrenado: '{}' ({}) marcado como {} [{}...]",
                                s.name,
                                s.app_id,
                                tag,
                                &s.sha256[..12.min(s.sha256.len())]
                            ),
                        );
                    }
                    Err(e) => self.push_plain(err_c, format!("appcheck train: {}", e)),
                }
            }
            "samples" | "muestras" => {
                let all = appcheck::load_local_samples();
                self.push_plain(Color::rgb(56, 189, 248), format!("Muestras locales de AppCheck ({}):", all.len()));
                if all.is_empty() {
                    self.push_plain(dim, "  (ninguna todavía; usa 'appcheck train <malware|safe> <ruta.orp>')");
                }
                for s in &all {
                    let tag = if s.is_malware { "malware" } else { "safe   " };
                    let col = if s.is_malware { err_c } else { ok_c };
                    self.push_plain(
                        col,
                        format!("  [{}] {:<16} {}  sha256:{}...", tag, s.app_id, s.name, &s.sha256[..12]),
                    );
                }
            }
            "forget" | "olvidar" => {
                let Some(&pref) = args.get(1) else {
                    self.push_plain(dim, "Uso: appcheck forget <hash_o_id>");
                    return AppAction::None;
                };
                match appcheck::forget_local_sample(pref) {
                    Ok(rem) => self.push_plain(ok_c, format!("AppCheck: eliminada muestra '{}'", rem.name)),
                    Err(e) => self.push_plain(err_c, format!("appcheck forget: {}", e)),
                }
            }
            "quarantine" | "cuarentena" => {
                let qsub = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| String::from("list"));
                match qsub.as_str() {
                    "list" | "ls" => {
                        let q = appcheck::list_quarantined();
                        self.push_plain(Color::rgb(56, 189, 248), format!("Cuarentena AppCheck ({}):", q.len()));
                        if q.is_empty() {
                            self.push_plain(dim, "  (vacía)");
                        }
                        for (name, sz) in q {
                            self.push_plain(fg, format!("  {} ({} B)", name, sz));
                        }
                    }
                    "add" | "put" => {
                        let Some(&target) = args.get(2) else {
                            self.push_plain(dim, "Uso: appcheck quarantine add <ruta.orp>");
                            return AppAction::None;
                        };
                        let norm = fs::normalize_path(&self.cwd, Self::strip_token_wrappers(target));
                        match appcheck::quarantine_orp_file(&norm) {
                            Ok(qp) => self.push_plain(ok_c, format!("Movido a cuarentena: {}", qp)),
                            Err(e) => self.push_plain(err_c, format!("appcheck quarantine: {}", e)),
                        }
                    }
                    "rm" | "del" | "delete" => {
                        let Some(&name) = args.get(2) else {
                            self.push_plain(dim, "Uso: appcheck quarantine rm <nombre>");
                            return AppAction::None;
                        };
                        match appcheck::delete_quarantined(name) {
                            Ok(()) => self.push_plain(ok_c, format!("Eliminado de cuarentena: {}", name)),
                            Err(e) => self.push_plain(err_c, format!("appcheck quarantine: {}", e)),
                        }
                    }
                    _ => self.push_plain(dim, "Uso: appcheck quarantine <list | add <ruta> | rm <nombre>>"),
                }
            }
            _ => {
                self.push_plain(err_c, format!("appcheck: subcomando '{}' desconocido (usa 'appcheck help')", sub));
            }
        }
        AppAction::None
    }

    fn apply_dolphin_list(
        &mut self,
        raw_src: &str,
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) {
        let clean = Self::strip_token_wrappers(raw_src);
        self.push_plain(Color::rgb(56, 189, 248), format!("Dolphin: cargando lista {}...", clean));
        match dolphin::add_or_update_external_list(clean, Some(&self.cwd)) {
            Ok(res) => {
                let verb = if res.updated { "actualizada" } else { "aplicada" };
                let count = res.list.entries.len();
                let unit = if count == 1 { "app" } else { "apps" };
                self.push_plain(
                    ok_c,
                    format!("  Lista '{}' {} ({} {}) — {}", res.list.id, verb, count, unit, res.list.source),
                );
                for entry in res.list.entries.iter().take(20) {
                    self.push_plain(fg, format!("    {:<14} {}", entry.name, entry.url));
                }
                if count > 20 {
                    self.push_plain(dim, format!("    ... y {} más (usa 'dolphin - list' para ver todas)", count - 20));
                }
                self.push_plain(dim, "  Descarga cualquiera con: dolphin - download <nombre>");
            }
            Err(e) => {
                self.push_plain(err_c, format!("dolphin list: {}", e));
            }
        }
    }

    fn exec_dolphin(
        &mut self,
        args: &[&str],
        fg: Color,
        dim: Color,
        ok_c: Color,
        err_c: Color,
    ) -> AppAction {
        if args.is_empty() || matches!(args[0], "-h" | "--help" | "help") {
            self.push_plain(Color::rgb(56, 189, 248), "Dolphin 1.0 — Descargador e instalador .orp nativo de OrbytOS");
            self.push_plain(fg, "Uso:");
            self.push_plain(fg, "  dolphin - download <url> [-o nombre]     Descarga un archivo (.orp se instala solo)");
            self.push_plain(fg, "  dolphin - download <nombre|app>          Instala una app oficial o de una lista .dl");
            self.push_plain(fg, "  dolphin - list                           Muestra el catálogo oficial y listas externas .dl");
            self.push_plain(fg, "  dolphin - list <url|ruta.dl>             Aplica o actualiza una lista externa (.dl)");
            self.push_plain(fg, "  dolphin - list update [id|nº]            Actualiza las listas externas (.dl)");
            self.push_plain(fg, "  dolphin - list rm <id|nº|url>            Elimina una lista externa (.dl)");
            self.push_plain(fg, "  dolphin - keysign                        Muestra certificados KeySign y listas .ks");
            self.push_plain(fg, "  dolphin - keysign <url|ruta.ks>          Instala o actualiza una lista de certificados (.ks)");
            self.push_plain(fg, "  dolphin - keysign update | rm <id|nº>    Gestiona listas KeySign (.ks)");
            self.push_plain(fg, "  dolphin -I <url|nombre>                  Inspecciona estado, Content-Type y tamaño");
            self.push_plain(fg, "  dolphin ls                               Lista los archivos en Descargas");
            return AppAction::None;
        }

        let ks_args: Option<&[&str]> = if args[0] == "-"
            && args
                .get(1)
                .map(|s| s.eq_ignore_ascii_case("keysign") || s.eq_ignore_ascii_case("ks"))
                .unwrap_or(false)
        {
            Some(&args[2..])
        } else if matches!(
            args[0].to_ascii_lowercase().as_str(),
            "-keysign" | "--keysign" | "-ks" | "--ks" | "keysign"
        ) {
            Some(&args[1..])
        } else {
            None
        };
        if let Some(kargs) = ks_args {
            return self.exec_dolphin_keysign(kargs, fg, dim, ok_c, err_c);
        }

        let list_args: Option<&[&str]> = if args[0] == "-"
            && args
                .get(1)
                .map(|s| s.eq_ignore_ascii_case("list") || s.eq_ignore_ascii_case("catalog"))
                .unwrap_or(false)
        {
            Some(&args[2..])
        } else if matches!(
            args[0].to_ascii_lowercase().as_str(),
            "-list" | "--list" | "-catalog" | "--catalog" | "catalog" | "catalogo"
        ) {
            Some(&args[1..])
        } else if args[0].eq_ignore_ascii_case("list") && args.len() > 1 {
            Some(&args[1..])
        } else {
            None
        };

        if let Some(largs) = list_args {
            if largs.is_empty() {
                self.push_plain(Color::rgb(56, 189, 248), "Catálogo oficial de paquetes .orp (.orbytpackage):");
                for entry in &orp::OFFICIAL_CATALOG {
                    self.push_plain(fg, format!("  {:<12}  {} — {}", entry.id, entry.name, entry.summary));
                }
                let ext_lists = dolphin::load_external_lists();
                self.push_plain(Color::WHITE, "");
                if ext_lists.is_empty() {
                    self.push_plain(Color::rgb(56, 189, 248), "Listas externas (.dl):");
                    self.push_plain(dim, "  (ninguna lista externa añadida)");
                    self.push_plain(dim, "  Añade una con: dolphin - list <url.dl>");
                } else {
                    self.push_plain(
                        Color::rgb(56, 189, 248),
                        format!("Listas externas (.dl) ({}):", ext_lists.len()),
                    );
                    for (idx, list) in ext_lists.iter().enumerate() {
                        let count = list.entries.len();
                        let unit = if count == 1 { "app" } else { "apps" };
                        self.push_plain(
                            ok_c,
                            format!("  [{}] {} — {} ({} {})", idx + 1, list.id, list.source, count, unit),
                        );
                        for app in &list.entries {
                            self.push_plain(fg, format!("      {:<14} {}", app.name, app.url));
                        }
                    }
                    self.push_plain(dim, "Gestionar: dolphin - list <url.dl> | update | rm <id|nº>");
                }
                let ks_lists = keysign::load_ks_lists();
                self.push_plain(Color::WHITE, "");
                if ks_lists.is_empty() {
                    self.push_plain(Color::rgb(56, 189, 248), "Listas KeySign (.ks): (ninguna instalada; usa 'dolphin - keysign <url.ks>')");
                } else {
                    self.push_plain(Color::rgb(56, 189, 248), format!("Listas KeySign (.ks) ({}):", ks_lists.len()));
                    for (idx, kl) in ks_lists.iter().enumerate() {
                        self.push_plain(ok_c, format!("  [{}] {} ({}) — {} cert, {} apps", idx + 1, kl.id, kl.name, kl.certs.len(), kl.programs.len()));
                    }
                }
                self.push_plain(dim, "Instala cualquier app con: dolphin - download <nombre>");
                return AppAction::None;
            }

            let sub = largs[0].to_ascii_lowercase();
            match sub.as_str() {
                "rm" | "remove" | "del" | "delete" | "borrar" | "eliminar" => {
                    let Some(&sel) = largs.get(1) else {
                        self.push_plain(dim, "Uso: dolphin - list rm <id|nº|url>");
                        return AppAction::None;
                    };
                    match dolphin::remove_external_list(sel) {
                        Ok(removed) => {
                            self.push_plain(ok_c, format!("Lista '{}' eliminada ({})", removed.id, removed.source));
                        }
                        Err(e) => self.push_plain(err_c, format!("dolphin list rm: {}", e)),
                    }
                }
                "update" | "refresh" | "actualizar" => {
                    let sel = largs.get(1).copied().map(Self::strip_token_wrappers);
                    match dolphin::refresh_external_lists(sel) {
                        Ok(results) => {
                            for (id, res) in results {
                                match res {
                                    Ok(count) => {
                                        let unit = if count == 1 { "app" } else { "apps" };
                                        self.push_plain(ok_c, format!("  [{}] actualizada ({} {})", id, count, unit));
                                    }
                                    Err(e) => {
                                        self.push_plain(err_c, format!("  [{}] error: {}", id, e));
                                    }
                                }
                            }
                        }
                        Err(e) => self.push_plain(err_c, format!("dolphin list update: {}", e)),
                    }
                }
                "add" | "añadir" | "anadir" => {
                    let Some(&src) = largs.get(1) else {
                        self.push_plain(dim, "Uso: dolphin - list <url|ruta.dl>");
                        return AppAction::None;
                    };
                    if keysign::is_ks_source(src) {
                        self.apply_keysign_list(src, fg, dim, ok_c, err_c);
                    } else {
                        self.apply_dolphin_list(src, fg, dim, ok_c, err_c);
                    }
                }
                _ => {
                    if keysign::is_ks_source(largs[0]) {
                        self.apply_keysign_list(largs[0], fg, dim, ok_c, err_c);
                    } else {
                        self.apply_dolphin_list(largs[0], fg, dim, ok_c, err_c);
                    }
                }
            }
            return AppAction::None;
        }

        if matches!(args[0], "ls" | "list") {
            match fs::list_dir(dolphin::DOWNLOADS_DIR) {
                Ok(entries) => {
                    self.push_plain(Color::rgb(56, 189, 248), format!("Contenido de {}:", dolphin::DOWNLOADS_DIR));
                    if entries.is_empty() {
                        self.push_plain(dim, "  (carpeta Descargas vacía)");
                    }
                    for e in entries {
                        if e.is_dir {
                            self.push_plain(Color::rgb(104, 182, 255), format!("  {}/", e.name));
                        } else {
                            self.push_plain(fg, format!("  {:<28} {:>8}", e.name, dolphin::format_size(e.size)));
                        }
                    }
                }
                Err(e) => self.push_plain(err_c, format!("dolphin ls: {}", e)),
            }
            return AppAction::None;
        }

        let mut i = 0usize;
        if args[0] == "-" && args.get(1).map(|s| s.eq_ignore_ascii_case("download")).unwrap_or(false) {
            i = 2;
        } else if matches!(args[0].to_ascii_lowercase().as_str(), "-download" | "--download" | "-d" | "download") {
            i = 1;
        }

        let mut head_only = false;
        let mut out_name: Option<String> = None;
        let mut target: Option<&str> = None;

        while i < args.len() {
            let tok = args[i];
            if matches!(tok, "-I" | "--head" | "--info") {
                head_only = true;
                i += 1;
            } else if matches!(tok, "-o" | "--output") {
                if let Some(&next) = args.get(i + 1) {
                    let clean = Self::strip_token_wrappers(next);
                    if !clean.is_empty() {
                        out_name = Some(String::from(clean));
                    }
                    i += 2;
                } else {
                    self.push_plain(err_c, "dolphin: falta el nombre tras '-o'");
                    return AppAction::None;
                }
            } else if target.is_none() {
                let clean = Self::strip_token_wrappers(tok);
                if !clean.is_empty() {
                    target = Some(clean);
                }
                i += 1;
            } else {
                i += 1;
            }
        }

        let Some(target) = target else {
            self.push_plain(err_c, "dolphin: falta la URL o 'app'. Ejemplo: dolphin - download https://example.com");
            return AppAction::None;
        };

        if head_only {
            let probe_target = if let Some(ext) = dolphin::resolve_external_app(target) {
                self.push_plain(
                    Color::rgb(56, 189, 248),
                    format!("Dolphin: '{}' (lista '{}') -> {}", ext.name, ext.list_id, ext.url),
                );
                ext.url
            } else {
                String::from(target)
            };
            let norm = dolphin::normalize_url(&probe_target);
            self.push_plain(dim, format!("Dolphin: inspeccionando {}...", norm));
            match dolphin::probe_url(&probe_target) {
                Ok((code, ct, final_url, bytes, ms)) => {
                    self.push_plain(
                        ok_c,
                        format!("  HTTP {}  •  {}  •  {}  •  {} ms", code, ct, dolphin::format_size(bytes), ms),
                    );
                    self.push_plain(dim, format!("  URL final: {}", final_url));
                }
                Err(e) => self.push_plain(err_c, format!("dolphin: {}", e)),
            }
            return AppAction::None;
        }

        if keysign::is_ks_source(target) {
            self.apply_keysign_list(target, fg, dim, ok_c, err_c);
            return AppAction::None;
        }

        if let Some((pkg, bytes)) = orp::build_official_orp(target) {
            if pkg.native && pkg.id == "dolphin" {
                let (pkg_path, pkg_bytes, already) = dolphin::install_desktop_app();
                if already {
                    self.push_plain(dim, "Dolphin: dolphin.orp ya estaba instalado; verificando acceso...");
                } else {
                    self.push_plain(Color::rgb(56, 189, 248), "Dolphin: descargando paquete dolphin.orp...");
                }
                self.push_plain(ok_c, format!("  [100%] Instalado {} ({} B)", pkg_path, pkg_bytes));
                self.push_plain(fg, "  Acceso disponible en Escritorio, Launchpad, Spotlight y 'open dolphin'.");
                return AppAction::InstallDolphin;
            }
            if pkg.native && pkg.id == "craft" {
                let (pkg_path, pkg_bytes, already) = craft::install_desktop_app();
                if already {
                    self.push_plain(dim, "Dolphin: craft.orp ya estaba instalado; verificando acceso...");
                } else {
                    self.push_plain(Color::rgb(56, 189, 248), "Dolphin: descargando paquete craft.orp...");
                }
                self.push_plain(ok_c, format!("  [100%] Instalado {} ({} B)", pkg_path, pkg_bytes));
                self.push_plain(fg, "  Acceso disponible en Launchpad, Spotlight y 'open craft'.");
                return AppAction::None;
            }
            if pkg.native && pkg.id == "oreo" {
                let (pkg_path, pkg_bytes, already) = oreo::install_desktop_app();
                if already {
                    self.push_plain(dim, "Dolphin: oreo.orp ya estaba instalado; verificando acceso...");
                } else {
                    self.push_plain(Color::rgb(56, 189, 248), "Dolphin: descargando paquete oreo.orp...");
                }
                self.push_plain(ok_c, format!("  [100%] Instalado {} ({} B)", pkg_path, pkg_bytes));
                self.push_plain(fg, "  Oreo = Orbyt Recursive Emulator for OrbytOS (máquinas virtuales).");
                self.push_plain(fg, "  Acceso disponible en Launchpad, Spotlight y 'open oreo'.");
                return AppAction::None;
            }
            let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
            let dl_path = format!("{}/{}.orp", dolphin::DOWNLOADS_DIR, pkg.id);
            let _ = fs::write_file(&dl_path, &bytes);
            match orp::install_orp_bytes(&bytes) {
                Ok((inst_path, _, _)) => {
                    persist::mark_dirty();
                    self.push_plain(Color::rgb(56, 189, 248), format!("Dolphin: descargando {}.orp...", pkg.id));
                    self.push_plain(ok_c, format!("  [100%] Paquete {} instalado en {} ({} B)", pkg.name, inst_path, bytes.len()));
                    self.push_plain(fg, format!("  Disponible en Launchpad, Spotlight y 'open {}'.", pkg.id));
                }
                Err(e) => self.push_plain(err_c, format!("dolphin: error instalando .orp: {}", e)),
            }
            return AppAction::None;
        }

        let ext_match = dolphin::resolve_external_app(target);
        let dl_target = if let Some(ref ext) = ext_match {
            self.push_plain(
                Color::rgb(56, 189, 248),
                format!("Dolphin: '{}' encontrada en lista '{}' -> {}", ext.name, ext.list_id, ext.url),
            );
            ext.url.as_str()
        } else {
            if !target.contains("://") && !target.contains('.') && !target.eq_ignore_ascii_case("localhost") {
                self.push_plain(
                    err_c,
                    format!(
                        "dolphin: '{}' no está en el catálogo oficial ni en ninguna lista externa (.dl).",
                        target
                    ),
                );
                self.push_plain(
                    dim,
                    "Usa 'dolphin - list' para ver las apps o 'dolphin - list <url.dl>' para añadir una lista.",
                );
                return AppAction::None;
            }
            target
        };

        let norm = dolphin::normalize_url(dl_target);
        self.push_plain(Color::rgb(56, 189, 248), format!("Dolphin: conectando con {}...", norm));
        match dolphin::download_url(dl_target, out_name.as_deref()) {
            Ok(res) => {
                self.push_plain(
                    ok_c,
                    format!(
                        "  HTTP {}  |  {}  |  {}  |  {} ms",
                        res.status_code,
                        if res.content_type.is_empty() { "binary" } else { &res.content_type },
                        dolphin::format_size(res.bytes),
                        res.elapsed_ms
                    ),
                );
                self.push_plain(fg, format!("  Guardado en: {}", res.path));
                if keysign::is_ks_source(&res.filename) || keysign::is_ks_source(&res.path) {
                    self.apply_keysign_list(&res.path, fg, dim, ok_c, err_c);
                } else if dolphin::is_orp_file_or_magic(&res.filename, &res.path) {
                    if let Ok((pkg, ks_live)) = keysign::verify_orp_file_online(&res.path) {
                        if ks_live.is_blocked() {
                            self.push_plain(
                                err_c,
                                format!("  BLOQUEADO por KeySign: '{}' — {}", pkg.name, ks_live.detail_line()),
                            );
                            if let Ok(bytes) = fs::read_file(&res.path) {
                                self.install_modal = Some(AppInstallModal::new(pkg, bytes, res.path));
                            }
                            return AppAction::None;
                        }
                    }
                    match appcheck::inspect_orp_file(&res.path) {
                        Ok((_, report)) if report.verdict == appcheck::Verdict::Trusted => {
                            self.push_plain(
                                ok_c,
                                format!(
                                    "  AppCheck + KeySign: Verificado y seguro (riesgo {}%, {})",
                                    report.malware_score,
                                    report.signature.detail_line()
                                ),
                            );
                            match orp::install_orp_file(&res.path) {
                                Ok((inst_path, pkg, is_dolphin)) => {
                                    persist::mark_dirty();
                                    self.push_plain(ok_c, format!("  Instalado paquete .orp '{}' -> {}", pkg.name, inst_path));
                                    if is_dolphin {
                                        return AppAction::InstallDolphin;
                                    }
                                }
                                Err(e) => {
                                    self.push_plain(err_c, format!("  Error instalando .orp: {}", e));
                                }
                            }
                        }
                        Ok((pkg, report)) => {
                            let col = if report.verdict == appcheck::Verdict::Malware {
                                err_c
                            } else {
                                Color::rgb(251, 191, 36)
                            };
                            self.push_plain(
                                col,
                                format!(
                                    "  AppCheck [{}]: '{}' (riesgo {}/100, firma {})",
                                    report.verdict.short_label(),
                                    pkg.name,
                                    report.malware_score,
                                    report.signature.short_label()
                                ),
                            );
                            if let Ok(bytes) = fs::read_file(&res.path) {
                                self.install_modal = Some(AppInstallModal::new(pkg, bytes, res.path));
                            }
                        }
                        Err(e) => {
                            self.push_plain(err_c, format!("  Error .orp: {}", e));
                        }
                    }
                }
            }
            Err(e) => {
                self.push_plain(err_c, format!("dolphin: {}", e));
            }
        }
        AppAction::None
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.last_rect.set(rect);
        let bg = if theme.mode == ThemeMode::Dark {
            Color::rgb(17, 19, 24)
        } else {
            Color::rgb(250, 251, 254)
        };
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, bg);

        let dock_h = self.live_dock_height();
        if dock_h > 0 {
            canvas.fill_rect(rect.x, rect.y, rect.w, dock_h - 1, theme.surface_elevated);
            canvas.fill_rect(rect.x, rect.y + dock_h - 1, rect.w, 1, theme.divider);

            let (cam_photo_r, cam_close_r, mic_close_r) = self.dock_button_rects(rect);

            if self.cam_active {
                let vr = Rect::new(rect.x + 12, rect.y + 10, 176, 132);
                if let Some((fw, fh, ref rgba)) = self.cam_frame {
                    let scaled = orbyt_gfx::image::resize_rgba_bilinear(rgba, fw, fh, vr.w as u32, vr.h as u32);
                    canvas.blit_rgba(vr.x, vr.y, vr.w, vr.h, &scaled);
                } else {
                    fill_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, 8, Color::rgb(14, 18, 28));
                }
                stroke_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, 8, Color::rgb(34, 197, 94));
                fill_rounded_rect(canvas, vr.x + 6, vr.y + 6, 54, 17, 8, Color::rgba(0, 0, 0, 150));
                fill_circle_aa(canvas, vr.x + 14, vr.y + 14, 4, Color::rgb(34, 197, 94));
                draw_text(canvas, vr.x + 21, vr.y + 7, "CAM", FontStyle::Ui12, Color::rgb(134, 239, 172));

                draw_text(canvas, rect.x + 202, rect.y + 14, "CameraKit (Terminal)", FontStyle::Ui14Bold, theme.text_primary);
                let sub = if self.cam_frame.is_some() {
                    "Webcam USB en directo"
                } else if self.cam_bridge_live {
                    "Conectando con la webcam USB..."
                } else {
                    orbytscript::NO_CAMERA_MSG
                };
                draw_text(canvas, rect.x + 202, rect.y + 34, sub, FontStyle::Ui12, theme.text_secondary);

                if let Some(pr) = cam_photo_r {
                    fill_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 7, theme.accent);
                    let tw = measure_text("Tomar foto", FontStyle::Ui12).0;
                    draw_text(canvas, pr.x + (pr.w - tw) / 2, pr.y + 7, "Tomar foto", FontStyle::Ui12, Color::WHITE);
                }
                if let Some(cr) = cam_close_r {
                    fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 7, theme.window_bg);
                    stroke_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 7, theme.divider);
                    let tw = measure_text("Cerrar", FontStyle::Ui12).0;
                    draw_text(canvas, cr.x + (cr.w - tw) / 2, cr.y + 7, "Cerrar", FontStyle::Ui12, theme.text_primary);
                }
            }

            if self.mic_active {
                let my = rect.y + if self.cam_active { 150 } else { 8 };
                draw_text(canvas, rect.x + 14, my + 12, "MicroKit", FontStyle::Ui14Bold, theme.text_primary);
                let mx0 = rect.x + 90;
                let mw = (rect.w - 196).max(64);
                let mr = Rect::new(mx0, my + 6, mw, 32);
                fill_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 7, theme.window_bg);
                stroke_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, 7, Color::rgb(34, 197, 94));
                let bars = 16i32;
                let bw = ((mr.w - 16 - (bars - 1) * 3) / bars).max(3);
                for i in 0..bars {
                    let bx = mr.x + 8 + i * (bw + 3);
                    let pct = self.mic_bars[i as usize];
                    let bh = (pct * 20 / 100).max(3);
                    let col = if pct > 80 {
                        Color::rgb(239, 68, 68)
                    } else if pct > 60 {
                        Color::rgb(245, 158, 11)
                    } else {
                        Color::rgb(34, 197, 94)
                    };
                    fill_rounded_rect(canvas, bx, mr.bottom() - 6 - bh, bw, bh, 2, col);
                }
                if let Some(cr) = mic_close_r {
                    fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 7, theme.window_bg);
                    stroke_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 7, theme.divider);
                    let tw = measure_text("Cerrar", FontStyle::Ui12).0;
                    draw_text(canvas, cr.x + (cr.w - tw) / 2, cr.y + 7, "Cerrar", FontStyle::Ui12, theme.text_primary);
                }
            }
        }

        let shell_rect = Rect::new(rect.x, rect.y + dock_h, rect.w, (rect.h - dock_h).max(40));
        let pad = 14;
        let line_h = FontStyle::Mono14.line_height() + 3;
        let max_rows = ((shell_rect.h - pad * 2) / line_h).max(1) as usize;

        // Total lines including active prompt row
        let total = self.lines.len() + 1;
        let end = total.saturating_sub(self.scroll_offset);
        let start = end.saturating_sub(max_rows);
        self.view_start.set(start);
        let sel = self.sel_range();
        let cw = measure_text("M", FontStyle::Mono14).0.max(1);
        let sel_bg = if theme.mode == ThemeMode::Dark { Color::rgba(80, 140, 255, 110) } else { Color::rgba(60, 120, 255, 70) };

        canvas.push_clip(shell_rect);
        for (vis_i, row_idx) in (start..end).enumerate() {
            let py = shell_rect.y + pad + vis_i as i32 * line_h;
            if let Some(((r0, c0), (r1, c1))) = sel {
                if row_idx >= r0 && row_idx <= r1 {
                    let len = self.row_text(row_idx).chars().count();
                    let a = if row_idx == r0 { c0.min(len) } else { 0 };
                    let b = if row_idx == r1 { c1.min(len) } else { len + 1 };
                    if b > a {
                        canvas.fill_rect(shell_rect.x + pad + a as i32 * cw, py - 1, (b - a) as i32 * cw, line_h, sel_bg);
                    }
                }
            }
            if row_idx < self.lines.len() {
                let mut cx = shell_rect.x + pad;
                for (col, text) in &self.lines[row_idx].spans {
                    let c = if theme.mode == ThemeMode::Light { on_light(*col, theme) } else { *col };
                    draw_text(canvas, cx, py, text, FontStyle::Mono14, c);
                    cx += measure_text(text, FontStyle::Mono14).0;
                }
            } else {
                // Active prompt line
                let prompt = format!("orbyt@orbytos {} % ", self.short_cwd());
                let prompt_c = if theme.mode == ThemeMode::Dark {
                    Color::rgb(92, 214, 148)
                } else {
                    Color::rgb(22, 138, 86)
                };
                draw_text(canvas, shell_rect.x + pad, py, &prompt, FontStyle::Mono14, prompt_c);
                let pw = measure_text(&prompt, FontStyle::Mono14).0;
                draw_text(
                    canvas,
                    shell_rect.x + pad + pw,
                    py,
                    &self.input,
                    FontStyle::Mono14,
                    theme.text_primary,
                );

                if ctx.cursor_blink_on {
                    let b_idx = self
                        .input
                        .char_indices()
                        .nth(self.cursor_col)
                        .map(|(i, _)| i)
                        .unwrap_or(self.input.len());
                    let cur_w = measure_text(&self.input[..b_idx], FontStyle::Mono14).0;
                    canvas.fill_rect(shell_rect.x + pad + pw + cur_w, py + 1, 7, line_h - 4, theme.accent);
                }
            }
        }
        canvas.pop_clip();

        if let Some(ref fp) = self.file_picker {
            fp.render(canvas, rect, theme);
        } else if let Some(ref inst) = self.install_modal {
            inst.render(canvas, rect, theme);
        }
    }

    /// Copies the selected text. Without a selection nothing is copied.
    pub fn copy_to_clipboard(&self) {
        if let Some(t) = self.selected_text() {
            crate::clipboard::set_text(&t);
        }
    }

    pub fn has_selection(&self) -> bool {
        self.selected_text().is_some()
    }

    fn byte_at(&self, col: usize) -> usize {
        self.input.char_indices().nth(col).map(|(i, _)| i).unwrap_or(self.input.len())
    }

    fn prompt_text(&self) -> String {
        format!("orbyt@orbytos {} % ", self.short_cwd())
    }

    /// Plain text of a row (row == lines.len() is the live prompt row).
    fn row_text(&self, row: usize) -> String {
        if row < self.lines.len() {
            self.lines[row].plain_text()
        } else {
            let mut s = self.prompt_text();
            s.push_str(&self.input);
            s
        }
    }

    fn sel_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.sel?;
        let (s, e) = if a <= b { (a, b) } else { (b, a) };
        if s == e {
            None
        } else {
            Some((s, e))
        }
    }

    fn selected_text(&self) -> Option<String> {
        let ((r0, c0), (r1, c1)) = self.sel_range()?;
        let mut out = String::new();
        for r in r0..=r1.min(self.lines.len()) {
            let t: Vec<char> = self.row_text(r).chars().collect();
            let a = if r == r0 { c0.min(t.len()) } else { 0 };
            let b = if r == r1 { c1.min(t.len()) } else { t.len() };
            if a < b {
                out.extend(t[a..b].iter());
            }
            if r != r1 {
                // trim trailing spaces of full lines
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
        }
        if out.trim().is_empty() {
            None
        } else {
            Some(out)
        }
    }

    fn hit_cell(&self, mx: i32, my: i32) -> (usize, usize) {
        let rect = self.last_rect.get();
        let dock_h = self.live_dock_height();
        let pad = 14;
        let line_h = FontStyle::Mono14.line_height() + 3;
        let top = rect.y + dock_h + pad;
        let vis = if my < top { -1 } else { (my - top) / line_h };
        let total = self.lines.len() + 1;
        let row = (self.view_start.get() as i64 + vis as i64).clamp(0, (total as i64 - 1).max(0)) as usize;
        let cw = measure_text("M", FontStyle::Mono14).0.max(1);
        let col = ((mx - rect.x - pad + cw / 2) / cw).max(0) as usize;
        let len = self.row_text(row).chars().count();
        (row, col.min(len))
    }

    pub fn on_mouse_drag(&mut self, mx: i32, my: i32) -> bool {
        if !self.selecting {
            return false;
        }
        let rect = self.last_rect.get();
        // auto-scroll while dragging past the edges
        if my < rect.y + 8 {
            self.scroll_offset = (self.scroll_offset + 1).min(self.lines.len());
        } else if my > rect.bottom() - 8 {
            self.scroll_offset = self.scroll_offset.saturating_sub(1);
        }
        let cell = self.hit_cell(mx, my);
        if let Some((a, _)) = self.sel {
            self.sel = Some((a, cell));
        }
        true
    }

    pub fn on_mouse_up(&mut self) {
        self.selecting = false;
        if let Some((a, b)) = self.sel {
            if a == b {
                self.sel = None;
            }
        }
    }

    pub fn paste_from_clipboard(&mut self) {
        if !crate::clipboard::has_text() {
            return;
        }
        let clip = crate::clipboard::get_text();
        self.sel = None;
        for ch in clip.chars() {
            let ch = if ch == '\n' || ch == '\t' { ' ' } else { ch };
            if !ch.is_control() {
                let b_idx = self
                    .input
                    .char_indices()
                    .nth(self.cursor_col)
                    .map(|(i, _)| i)
                    .unwrap_or(self.input.len());
                self.input.insert(b_idx, ch);
                self.cursor_col += 1;
            }
        }
    }

    fn finish_install_result(&mut self, res: InstallModalResult) -> AppAction {
        match res {
            InstallModalResult::Installed { name, path, is_dolphin } => {
                self.push_plain(
                    Color::rgb(92, 214, 148),
                    format!("AppInstallKit: '{}' instalado en {}", name, path),
                );
                if is_dolphin {
                    return AppAction::InstallDolphin;
                }
            }
            InstallModalResult::Cancelled => {
                self.push_plain(Color::rgb(145, 154, 170), "AppInstallKit: instalación cancelada");
            }
            InstallModalResult::Error(e) => {
                self.push_plain(Color::rgb(248, 113, 113), format!("AppInstallKit error: {}", e));
            }
            InstallModalResult::Open => {}
        }
        AppAction::None
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some(mut fp) = self.file_picker.take() {
            match fp.on_mouse_down(rect, mx, my) {
                PickerResult::Open => self.file_picker = Some(fp),
                PickerResult::Cancelled => {
                    self.push_plain(Color::rgb(145, 154, 170), "FileKit: cancelado");
                }
                PickerResult::Selected(path) => {
                    self.push_plain(Color::rgb(92, 214, 148), format!("FileKit: {}", path));
                }
            }
            return AppAction::None;
        }
        if let Some(inst) = self.install_modal.take() {
            let res = inst.on_mouse_down(rect, mx, my);
            if matches!(res, InstallModalResult::Open) {
                self.install_modal = Some(inst);
                return AppAction::None;
            }
            return self.finish_install_result(res);
        }
        let (cam_photo_r, cam_close_r, mic_close_r) = self.dock_button_rects(rect);
        if cam_photo_r.is_some_and(|r| r.contains(mx, my)) {
            match orbytscript::capture_camera_png_to_path("/Users/orbyt/Pictures/terminal_cam.png") {
                Ok((p, sz, real)) => {
                    self.push_plain(
                        Color::rgb(92, 214, 148),
                        format!(
                            "CameraKit: {} en {} ({} B)",
                            if real { "foto" } else { "foto" },
                            p,
                            sz
                        ),
                    );
                }
                Err(e) => self.push_plain(Color::rgb(248, 113, 113), format!("CameraKit: {}", e)),
            }
            return AppAction::None;
        }
        if cam_close_r.is_some_and(|r| r.contains(mx, my)) {
            self.set_cam_active(false);
            self.push_plain(Color::rgb(145, 154, 170), "CameraKit: cámara cerrada");
            return AppAction::None;
        }
        if mic_close_r.is_some_and(|r| r.contains(mx, my)) {
            self.set_mic_active(false);
            self.push_plain(Color::rgb(145, 154, 170), "MicroKit: micrófono cerrado");
            return AppAction::None;
        }
        if my >= rect.y + self.live_dock_height() {
            let cell = self.hit_cell(mx, my);
            let now = timer::uptime_ms();
            // double click selects a word
            if self.last_click.0 == cell && now.saturating_sub(self.last_click.1) < 400 {
                let t: Vec<char> = self.row_text(cell.0).chars().collect();
                let is_w = |c: char| !c.is_whitespace();
                let mut a = cell.1.min(t.len());
                let mut b = a;
                while a > 0 && is_w(t[a - 1]) {
                    a -= 1;
                }
                while b < t.len() && is_w(t[b]) {
                    b += 1;
                }
                self.sel = Some(((cell.0, a), (cell.0, b)));
                self.selecting = false;
                self.last_click = ((usize::MAX, 0), 0);
                return AppAction::None;
            }
            self.last_click = (cell, now);
            self.sel = Some((cell, cell));
            self.selecting = true;
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent, ctx: &AppContext) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(mut fp) = self.file_picker.take() {
            match fp.on_key(self.last_rect.get(), key) {
                PickerResult::Open => self.file_picker = Some(fp),
                PickerResult::Cancelled => {
                    self.push_plain(Color::rgb(145, 154, 170), "FileKit: cancelado");
                }
                PickerResult::Selected(path) => {
                    self.push_plain(Color::rgb(92, 214, 148), format!("FileKit: {}", path));
                }
            }
            return AppAction::None;
        }
        if let Some(inst) = self.install_modal.take() {
            let res = inst.on_key(key);
            if matches!(res, InstallModalResult::Open) {
                self.install_modal = Some(inst);
                return AppAction::None;
            }
            return self.finish_install_result(res);
        }
        if key.code == KeyCode::Escape && (self.cam_active || self.mic_active) {
            self.set_cam_active(false);
            self.set_mic_active(false);
            self.push_plain(Color::rgb(145, 154, 170), "Vista en vivo de Kit cerrada");
            return AppAction::None;
        }
        if key.ctrl {
            match key.code {
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.lines.clear();
                    self.sel = None;
                    return AppAction::None;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    // Copy only when there is selected text; otherwise Ctrl+C cancels the line.
                    if self.selected_text().is_some() {
                        self.copy_to_clipboard();
                    } else {
                        let prompt_str = format!("orbyt@orbytos {} % ", self.short_cwd());
                        let typed = core::mem::take(&mut self.input);
                        self.cursor_col = 0;
                        self.lines.push(TermLine {
                            spans: vec![
                                (Color::rgb(92, 214, 148), prompt_str),
                                (Color::rgb(240, 244, 250), typed),
                                (Color::rgb(145, 154, 170), String::from("^C")),
                            ],
                        });
                        self.trim_lines();
                        self.env.last_status = 130;
                    }
                    return AppAction::None;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    self.paste_from_clipboard();
                    return AppAction::None;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    // Select everything (output + current line)
                    let last = self.lines.len();
                    let end_col = self.row_text(last).chars().count();
                    self.sel = Some(((0, 0), (last, end_col)));
                    return AppAction::None;
                }
                KeyCode::Char('e') | KeyCode::Char('E') => {
                    self.cursor_col = self.input.chars().count();
                    return AppAction::None;
                }
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    let b = self.byte_at(self.cursor_col);
                    self.input.drain(..b);
                    self.cursor_col = 0;
                    return AppAction::None;
                }
                KeyCode::Char('k') | KeyCode::Char('K') => {
                    let b = self.byte_at(self.cursor_col);
                    self.input.truncate(b);
                    return AppAction::None;
                }
                KeyCode::Char('w') | KeyCode::Char('W') if !self.input.is_empty() => {
                    // delete previous word
                    let chars: Vec<char> = self.input.chars().collect();
                    let mut i = self.cursor_col.min(chars.len());
                    while i > 0 && chars[i - 1] == ' ' {
                        i -= 1;
                    }
                    while i > 0 && chars[i - 1] != ' ' {
                        i -= 1;
                    }
                    let (a, b) = (self.byte_at(i), self.byte_at(self.cursor_col));
                    self.input.drain(a..b);
                    self.cursor_col = i;
                    return AppAction::None;
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Tab {
            let (new_input, new_cur, cands) = shell::complete(&self.input, self.cursor_col, &self.cwd, &self.env);
            self.input = new_input;
            self.cursor_col = new_cur;
            if cands.len() > 1 {
                let prompt_str = format!("orbyt@orbytos {} % ", self.short_cwd());
                self.lines.push(TermLine {
                    spans: vec![(Color::rgb(92, 214, 148), prompt_str), (Color::rgb(240, 244, 250), self.input.clone())],
                });
                let w = cands.iter().map(|c| c.chars().count()).max().unwrap_or(8) + 2;
                let cols = (96 / w).clamp(1, 8);
                for chunk in cands.chunks(cols).take(40) {
                    let mut l = String::new();
                    for c in chunk {
                        l.push_str(c);
                        l.push_str(&" ".repeat(w - c.chars().count()));
                    }
                    self.lines.push(TermLine::plain(Color::rgb(104, 182, 255), String::from(l.trim_end())));
                }
                self.trim_lines();
            }
            return AppAction::None;
        }
        if matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete | KeyCode::Enter) && !key.ctrl {
            self.sel = None;
        }

        match key.code {
            KeyCode::Char(c) if !key.ctrl && !key.alt => {
                let b_idx = self
                    .input
                    .char_indices()
                    .nth(self.cursor_col)
                    .map(|(i, _)| i)
                    .unwrap_or(self.input.len());
                self.input.insert(b_idx, c);
                self.cursor_col += 1;
            }
            KeyCode::Backspace => {
                if self.cursor_col > 0 {
                    let end_b = self
                        .input
                        .char_indices()
                        .nth(self.cursor_col)
                        .map(|(i, _)| i)
                        .unwrap_or(self.input.len());
                    let start_b = self
                        .input
                        .char_indices()
                        .nth(self.cursor_col - 1)
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.input.drain(start_b..end_b);
                    self.cursor_col -= 1;
                }
            }
            KeyCode::Delete => {
                let len = self.input.chars().count();
                if self.cursor_col < len {
                    let start_b = self
                        .input
                        .char_indices()
                        .nth(self.cursor_col)
                        .map(|(i, _)| i)
                        .unwrap_or(self.input.len());
                    let end_b = self
                        .input
                        .char_indices()
                        .nth(self.cursor_col + 1)
                        .map(|(i, _)| i)
                        .unwrap_or(self.input.len());
                    self.input.drain(start_b..end_b);
                }
            }
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                }
            }
            KeyCode::Right => {
                if self.cursor_col < self.input.chars().count() {
                    self.cursor_col += 1;
                }
            }
            KeyCode::Home => self.cursor_col = 0,
            KeyCode::End => self.cursor_col = self.input.chars().count(),
            KeyCode::Up => {
                if !self.history.is_empty() {
                    let idx = match self.hist_idx {
                        Some(i) => i.saturating_sub(1),
                        None => self.history.len() - 1,
                    };
                    self.hist_idx = Some(idx);
                    self.input = self.history[idx].clone();
                    self.cursor_col = self.input.chars().count();
                }
            }
            KeyCode::Down => {
                if let Some(i) = self.hist_idx {
                    if i + 1 < self.history.len() {
                        self.hist_idx = Some(i + 1);
                        self.input = self.history[i + 1].clone();
                    } else {
                        self.hist_idx = None;
                        self.input.clear();
                    }
                    self.cursor_col = self.input.chars().count();
                }
            }
            KeyCode::PageUp => {
                self.scroll_offset = (self.scroll_offset + 5).min(self.lines.len());
            }
            KeyCode::PageDown => {
                self.scroll_offset = self.scroll_offset.saturating_sub(5);
            }
            KeyCode::Enter => {
                let cmd = core::mem::take(&mut self.input);
                self.cursor_col = 0;
                return self.execute(&cmd, ctx);
            }
            _ => {}
        }

        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.install_modal.is_some() {
            return;
        }
        if let Some(ref mut fp) = self.file_picker {
            fp.on_scroll(delta);
            return;
        }
        if delta < 0 {
            self.scroll_offset = (self.scroll_offset + (-delta) as usize * 3).min(self.lines.len());
        } else if delta > 0 {
            self.scroll_offset = self.scroll_offset.saturating_sub(delta as usize * 3);
        }
    }
}

/// Runs a single OrbytShell command headlessly from a persistent working directory
/// and returns its plain-text output (excluding the echoed shell prompt).
/// Comandos que una app encerrada por AppVault (ConsoleKit) no puede usar: controlan
/// otras apps (`kill`, `open`, `ps`), cambian el sistema (`theme`, `lang`, `ntp`, red),
/// instalan software o acceden al hardware/kernel directamente.
const APPVAULT_BLOCKED: &[&str] = &[
    "kill", "open", "ps", "hilos", "top", "htop", "kit", "theme", "lang", "install", "dolphin", "keysign", "appcheck", "rion", "ring3",
    "ejecutar", "nvme", "usb", "lsusb", "diag", "dmesg", "dhcp", "ntp", "net", "reboot", "shutdown", "poweroff",
];

/// Si el hilo está dentro de un sandbox AppVault y `argv` usa un comando vetado, lo devuelve.
fn appvault_blocked(argv: &[String]) -> Option<String> {
    if !fs::sandboxed() {
        return None;
    }
    let mut i = 0;
    while let Some(word) = argv.get(i) {
        let w = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
        if matches!(w.as_str(), "sudo" | "doas" | "time" | "nohup" | "env" | "command" | "exec") {
            i += 1;
            continue;
        }
        if w == "repeat" {
            i += 2; // repeat N COMANDO…
            continue;
        }
        return if APPVAULT_BLOCKED.contains(&w.as_str()) { Some(w) } else { None };
    }
    None
}

pub fn run_command_capture(cwd: &mut String, cmdline: &str) -> String {
    let trimmed = cmdline.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(first) = trimmed.split_whitespace().next() {
        if matches!(first, "reboot" | "shutdown" | "poweroff") {
            return format!("ConsoleKit: comando '{}' bloqueado por seguridad", first);
        }
    }
    let p = crate::prefs::snapshot();
    let ctx = AppContext {
        theme_mode: ThemeMode::Dark,
        accent: crate::theme::AccentColor::Blue,
        wallpaper: orbyt_gfx::wallpaper::WallpaperKind::ObsidianOrbit,
        lang: p.lang,
        fb_width: 1280,
        fb_height: 800,
        cursor_blink_on: false,
    };
    let mut term = TerminalApp {
        cwd: if cwd.is_empty() {
            String::from("/Users/orbyt")
        } else {
            cwd.clone()
        },
        lines: Vec::new(),
        input: String::new(),
        cursor_col: 0,
        history: Vec::new(),
        hist_idx: None,
        scroll_offset: 0,
        rion_link: None,
        rion_waiting: false,
        from_app_console: true,
        last_rect: Cell::new(Rect::new(0, 0, 800, 500)),
        install_modal: None,
        file_picker: None,
        cam_active: false,
        cam_frame: None,
        cam_last_poll_ms: 0,
        cam_bridge_live: false,
        cam_seq: 0,
        mic_active: false,
        mic_level: 0,
        mic_bars: [12; 16],
        mic_last_poll_ms: 0,
        env: shell::ShellEnv::new(),
        sel: None,
        selecting: false,
        view_start: Cell::new(0),
        last_click: ((usize::MAX, 0), 0),
    };
    let _ = term.execute(trimmed, &ctx);
    *cwd = core::mem::take(&mut term.cwd);
    if term.lines.len() <= 1 {
        return String::new();
    }
    let mut out = String::new();
    for (idx, line) in term.lines[1..].iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        for (_, span_text) in &line.spans {
            out.push_str(span_text);
        }
    }
    out
}

const MAX_LINES: usize = 3000;

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Terminal colours are chosen for a dark background: on a light one, whites and pale greys
/// become the normal text colour and the rest is darkened until it can be read.
fn on_light(c: Color, theme: &Theme) -> Color {
    let (r, g, b) = (c.r as u32, c.g as u32, c.b as u32);
    let luma = (r * 299 + g * 587 + b * 114) / 1000;
    if luma > 200 && r.max(g).max(b) - r.min(g).min(b) < 40 {
        return theme.text_primary;
    }
    if luma <= 105 {
        return c;
    }
    let k = |v: u32| (v * 105 / luma) as u8;
    Color::rgba(k(r), k(g), k(b), c.a)
}

/// Applies an SGR parameter string (e.g. `38;2;r;g;b`, `0`, `31`, `1;92`) to a color.
fn sgr_color(code: &str, cur: Color, default: Color) -> Color {
    let nums: Vec<u32> = code.split(';').map(|p| p.parse::<u32>().unwrap_or(0)).collect();
    let mut c = cur;
    let mut i = 0;
    const BASIC: [(u8, u8, u8); 8] = [(90, 96, 110), (248, 113, 113), (92, 214, 148), (250, 204, 21), (104, 182, 255), (232, 121, 249), (56, 189, 248), (228, 234, 244)];
    while i < nums.len() {
        match nums[i] {
            0 | 39 => c = default,
            n @ 30..=37 => {
                let (r, g, b) = BASIC[(n - 30) as usize];
                c = Color::rgb(r, g, b);
            }
            n @ 90..=97 => {
                let (r, g, b) = BASIC[(n - 90) as usize];
                c = Color::rgb(r.saturating_add(20), g.saturating_add(20), b.saturating_add(20));
            }
            38 if nums.get(i + 1) == Some(&2) && i + 4 < nums.len() => {
                c = Color::rgb(nums[i + 2] as u8, nums[i + 3] as u8, nums[i + 4] as u8);
                i += 4;
            }
            48 if nums.get(i + 1) == Some(&2) => i += 4,
            _ => {}
        }
        i += 1;
    }
    c
}

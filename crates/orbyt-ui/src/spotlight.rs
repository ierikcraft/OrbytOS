use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon_24, draw_finder_icon_18, draw_launchpad_icon_24, draw_search_icon};
use orbyt_gfx::shapes::{
    fill_rounded_rect, };
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::apps::calculator::{format_f64, parse_f64};
use crate::apps::{AppAction, AppId};
use crate::i18n;
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

#[derive(Clone)]
enum SpotlightKind {
    CalcResult,
    App(AppId),
    /// A program of Windows: its shortcut.
    Windows(String),
    File(String),
    Action(SpotlightAction),
}

#[derive(Clone, Copy)]
enum SpotlightAction {
    OpenLaunchpad,
    OpenMissionControl,
    OpenClipboardHistory,
    ToggleTheme,
    LockScreen,
    Reboot,
    Shutdown,
}

#[derive(Clone)]
struct SpotlightItem {
    title: String,
    subtitle: &'static str,
    kind: SpotlightKind,
}

pub struct Spotlight {
    pub open: bool,
    query: String,
    selected: usize,
    items: Vec<SpotlightItem>,
}

impl Spotlight {
    pub fn new() -> Self {
        let mut s = Self {
            open: false,
            query: String::new(),
            selected: 0,
            items: Vec::new(),
        };
        s.rebuild_results();
        s
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.query.clear();
            self.selected = 0;
            self.rebuild_results();
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    fn bounds(screen_w: usize, screen_h: usize, count: usize) -> Rect {
        let w = 560.min(screen_w as i32 - 40);
        let h = 54 + if count == 0 { 44 } else { count as i32 * 40 + 34 };
        let x = (screen_w as i32 - w) / 2;
        let y = (screen_h as i32) / 5;
        Rect::new(x, y, w, h)
    }

    fn rebuild_results(&mut self) {
        self.items.clear();
        let lang = prefs::language();
        let q = self.query.trim();
        let ql = q.to_lowercase();

        // 1. Inline arithmetic expression evaluation (e.g., "12 * 8" or "= 24 + 5")
        let expr_str = q.strip_prefix('=').unwrap_or(q).trim();
        if !expr_str.is_empty() && expr_str.bytes().any(|b| b.is_ascii_digit()) {
            if let Some(val) = eval_simple_expr(expr_str) {
                self.items.push(SpotlightItem {
                    title: format!("= {}", format_f64(val)),
                    subtitle: i18n::tr(lang, "Cálculo", "Calculation", "Càlcul"),
                    kind: SpotlightKind::CalcResult,
                });
            }
        }

        // 2. Applications (built-in + installed .orp)
        for &app in &AppId::ALL {
            if !app.is_available() {
                continue;
            }
            let title = app.title_for(lang);
            if ql.is_empty()
                || title.to_lowercase().contains(&ql)
                || app.title().to_lowercase().contains(&ql)
            {
                self.items.push(SpotlightItem {
                    title: String::from(title),
                    subtitle: i18n::tr(lang, "Aplicación", "Application", "Aplicació"),
                    kind: SpotlightKind::App(app),
                });
            }
        }
        for inst in crate::orp::installed_apps() {
            if ql.is_empty()
                || inst.name.to_lowercase().contains(&ql)
                || inst.id.to_lowercase().contains(&ql)
            {
                self.items.push(SpotlightItem {
                    title: inst.name,
                    subtitle: i18n::tr(lang, "Aplicación .orp", ".orp Application", "Aplicació .orp"),
                    kind: SpotlightKind::App(AppId::Orp(inst.slot)),
                });
            }
        }

        for w in crate::winapps::list().iter() {
            if !ql.is_empty() && w.name.to_lowercase().contains(&ql) {
                self.items.push(SpotlightItem {
                    title: w.name.clone(),
                    subtitle: i18n::tr(lang, "Programa de Windows", "Windows program", "Programa de Windows"),
                    kind: SpotlightKind::Windows(w.path.clone()),
                });
            }
        }

        // 3. Files in OrbytFS (when query is non-empty)
        if !ql.is_empty() {
            for m in fs::search(q, 5) {
                if !m.is_dir {
                    self.items.push(SpotlightItem {
                        title: m.name,
                        subtitle: i18n::tr(lang, "Archivo OrbytFS", "OrbytFS File", "Fitxer OrbytFS"),
                        kind: SpotlightKind::File(m.path),
                    });
                }
            }
        }

        // 4. Quick OS Actions
        let actions = [
            (
                i18n::tr(lang, "Launchpad (Todas las aplicaciones)", "Launchpad (All Apps)", "Launchpad (Totes les apps)"),
                SpotlightAction::OpenLaunchpad,
            ),
            (
                "Mission Control",
                SpotlightAction::OpenMissionControl,
            ),
            (
                i18n::tr(lang, "Historial del portapapeles", "Clipboard History", "Historial del porta-retalls"),
                SpotlightAction::OpenClipboardHistory,
            ),
            (
                i18n::tr(lang, "Cambiar tema Claro / Oscuro", "Toggle Light / Dark Theme", "Canvia el tema Clar / Fosc"),
                SpotlightAction::ToggleTheme,
            ),
            (
                i18n::tr(lang, "Bloquear pantalla", "Lock Screen", "Bloqueja pantalla"),
                SpotlightAction::LockScreen,
            ),
            (
                i18n::tr(lang, "Reiniciar OrbytOS", "Restart OrbytOS", "Reinicia OrbytOS"),
                SpotlightAction::Reboot,
            ),
            (
                i18n::tr(lang, "Apagar equipo", "Shut Down", "Apaga l'equip"),
                SpotlightAction::Shutdown,
            ),
        ];
        for &(label, act) in &actions {
            if !ql.is_empty() && label.to_lowercase().contains(&ql) {
                self.items.push(SpotlightItem {
                    title: String::from(label),
                    subtitle: i18n::tr(lang, "Acción del sistema", "System Action", "Acció del sistema"),
                    kind: SpotlightKind::Action(act),
                });
            }
        }

        self.items.truncate(8);
        if self.selected >= self.items.len() {
            self.selected = 0;
        }
    }

    fn activate(&mut self, idx: usize, current_mode: ThemeMode) -> AppAction {
        let Some(item) = self.items.get(idx).cloned() else {
            return AppAction::None;
        };
        self.open = false;
        match item.kind {
            SpotlightKind::CalcResult => AppAction::OpenApp(AppId::Calculator),
            SpotlightKind::App(app) => AppAction::OpenApp(app),
            SpotlightKind::Windows(path) => AppAction::OpenExeFile(path),
            SpotlightKind::File(path) => {
                let lower = path.to_ascii_lowercase();
                if crate::orp::is_orp_filename(&lower) {
                    AppAction::OpenOrpFile(path)
                } else if orbyt_gfx::image::is_image_filename(&lower) {
                    AppAction::OpenImageFile(path)
                } else if crate::apps::pdfer::is_pdf_filename(&lower) {
                    AppAction::OpenPdfFile(path)
                } else if crate::zipkit::is_zip_filename(&lower) {
                    AppAction::OpenZipFile(path)
                } else if crate::apps::audiox::is_audio_filename(&lower) {
                    AppAction::OpenAudioFile(path)
                } else if wsoli::is_windows_filename(&lower) {
                    AppAction::OpenExeFile(path)
                } else if lower.ends_with(".html") || lower.ends_with(".htm") {
                    AppAction::OpenUrl(format!("file://{}", path))
                } else {
                    AppAction::OpenNoteFile(path)
                }
            }
            SpotlightKind::Action(act) => match act {
                SpotlightAction::OpenLaunchpad => AppAction::ToggleLaunchpad,
                SpotlightAction::OpenMissionControl => AppAction::ToggleMissionControl,
                SpotlightAction::OpenClipboardHistory => AppAction::ToggleClipboardHistory,
                SpotlightAction::ToggleTheme => AppAction::SetTheme(if current_mode == ThemeMode::Dark {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                }),
                SpotlightAction::LockScreen => AppAction::LockScreen,
                SpotlightAction::Reboot => AppAction::Reboot,
                SpotlightAction::Shutdown => AppAction::Shutdown,
            },
        }
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, blink_on: bool) {
        if !self.open {
            return;
        }
        let r = Self::bounds(canvas.width, canvas.height, self.items.len());
        crate::glassui::panel(canvas, r, 26, theme);

        // Search input header
        draw_search_icon(canvas, r.x + 24, r.y + 26, theme.text_secondary);
        if self.query.is_empty() {
            draw_text(
                canvas,
                r.x + 48,
                r.y + 17,
                i18n::tr(
                    prefs::language(),
                    "Búsqueda en Spotlight (apps, archivos, 24*7...)",
                    "Spotlight Search (apps, files, 24*7...)",
                    "Cerca a Spotlight (apps, fitxers, 24*7...)",
                ),
                FontStyle::Ui14,
                theme.text_muted,
            );
            if blink_on {
                canvas.fill_rect(r.x + 48, r.y + 16, 2, 20, theme.accent);
            }
        } else {
            draw_text_clipped(
                canvas,
                r.x + 48,
                r.y + 17,
                r.w - 64,
                &self.query,
                FontStyle::Ui14Bold,
                theme.text_primary,
            );
            if blink_on {
                let qw = measure_text(&self.query, FontStyle::Ui14Bold).0.min(r.w - 64);
                canvas.fill_rect(r.x + 48 + qw + 1, r.y + 16, 2, 20, theme.accent);
            }
        }

        canvas.fill_rect(r.x + 12, r.y + 52, r.w - 24, 1, theme.divider);

        if self.items.is_empty() {
            draw_text(
                canvas,
                r.x + 24,
                r.y + 66,
                i18n::tr(prefs::language(), "Sin resultados en OrbytOS", "No results in OrbytOS", "Sense resultats a OrbytOS"),
                FontStyle::Ui14,
                theme.text_muted,
            );
            return;
        }

        for (i, item) in self.items.iter().enumerate() {
            let iy = r.y + 58 + i as i32 * 40;
            let sel = i == self.selected;
            if sel {
                fill_rounded_rect(canvas, r.x + 10, iy, r.w - 20, 36, 8, theme.accent);
            }
            match &item.kind {
                SpotlightKind::File(path) => {
                    let is_code = path.ends_with(".rs")
                        || path.ends_with(".conf")
                        || path.ends_with(".md");
                    draw_finder_icon_18(canvas, r.x + 19, iy + 9, false, is_code);
                }
                SpotlightKind::App(app) => {
                    if let AppId::Orp(slot) = app {
                        crate::orp::draw_installed_icon(canvas, *slot, r.x + 16, iy + 6, 24);
                    } else {
                        draw_app_icon_24(canvas, r.x + 16, iy + 6, app.icon());
                    }
                }
                SpotlightKind::Windows(path) => {
                    if let Some(w) = crate::winapps::list().iter().find(|w| w.path == *path) {
                        crate::winapps::draw_icon(canvas, w, r.x + 16, iy + 6, 24);
                    }
                }
                SpotlightKind::Action(SpotlightAction::OpenLaunchpad) => {
                    draw_launchpad_icon_24(canvas, r.x + 16, iy + 6);
                }
                _ => draw_search_icon(
                    canvas,
                    r.x + 27,
                    iy + 18,
                    if sel { Color::WHITE } else { theme.text_secondary },
                ),
            }
            let fg = if sel { Color::WHITE } else { theme.text_primary };
            draw_text_clipped(canvas, r.x + 46, iy + 9, r.w - 190, &item.title, FontStyle::Ui14, fg);
            let sw = measure_text(item.subtitle, FontStyle::Ui12).0 + 14;
            if sel {
                fill_rounded_rect(canvas, r.right() - sw - 16, iy + 9, sw, 18, 9, Color::rgba(255, 255, 255, 42));
                draw_text(canvas, r.right() - sw - 9, iy + 11, item.subtitle, FontStyle::Ui12, Color::WHITE);
            } else {
                crate::widgets::draw_pill_badge(canvas, r.right() - sw - 16, iy + 9, item.subtitle, theme.accent);
            }
        }

        let hint = i18n::tr(
            prefs::language(),
            "↑↓ Navegar  •  ↵ Abrir  •  Esc Cerrar",
            "↑↓ Navigate  •  ↵ Open  •  Esc Close",
            "↑↓ Navega  •  ↵ Obre  •  Esc Tanca",
        );
        let hw = measure_text(hint, FontStyle::Ui12).0;
        draw_text(
            canvas,
            r.x + (r.w - hw) / 2,
            r.bottom() - 22,
            hint,
            FontStyle::Ui12,
            theme.text_muted,
        );
    }

    pub fn on_mouse_down(
        &mut self,
        screen_w: usize,
        screen_h: usize,
        mx: i32,
        my: i32,
        current_mode: ThemeMode,
    ) -> (bool, AppAction) {
        if !self.open {
            return (false, AppAction::None);
        }
        let r = Self::bounds(screen_w, screen_h, self.items.len());
        if !r.contains(mx, my) {
            self.open = false;
            return (true, AppAction::None);
        }
        for i in 0..self.items.len() {
            let iy = r.y + 58 + i as i32 * 40;
            if my >= iy && my < iy + 36 {
                let act = self.activate(i, current_mode);
                return (true, act);
            }
        }
        (true, AppAction::None)
    }

    pub fn on_key(&mut self, key: KeyEvent, current_mode: ThemeMode) -> AppAction {
        if !key.pressed || !self.open {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Escape => self.open = false,
            KeyCode::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            KeyCode::Down => {
                if self.selected + 1 < self.items.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Enter => return self.activate(self.selected, current_mode),
            KeyCode::Backspace => {
                self.query.pop();
                self.rebuild_results();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt => {
                if self.query.len() < 48 {
                    self.query.push(c);
                    self.rebuild_results();
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

fn eval_simple_expr(s: &str) -> Option<f64> {
    // Simple tokenizer for numbers and + - * /
    let mut nums: Vec<f64> = Vec::new();
    let mut ops: Vec<char> = Vec::new();
    let mut cur = String::new();
    let mut has_op = false;

    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        if ch.is_ascii_digit() || ch == '.' {
            cur.push(ch);
        } else if matches!(ch, '+' | '-' | '*' | '/') {
            if cur.is_empty() && ch == '-' && nums.len() == ops.len() {
                cur.push('-');
                continue;
            }
            let n = parse_f64(&cur)?;
            cur.clear();
            nums.push(n);
            ops.push(ch);
            has_op = true;
        } else {
            return None;
        }
    }
    if cur.is_empty() || !has_op {
        return None;
    }
    nums.push(parse_f64(&cur)?);

    // First pass: * and /
    let mut i = 0;
    while i < ops.len() {
        if ops[i] == '*' || ops[i] == '/' {
            let a = nums[i];
            let b = nums[i + 1];
            let res = if ops[i] == '*' {
                a * b
            } else if b == 0.0 {
                return None;
            } else {
                a / b
            };
            nums[i] = res;
            nums.remove(i + 1);
            ops.remove(i);
        } else {
            i += 1;
        }
    }

    // Second pass: + and -
    let mut acc = nums[0];
    for (j, &op) in ops.iter().enumerate() {
        if op == '+' {
            acc += nums[j + 1];
        } else {
            acc -= nums[j + 1];
        }
    }
    Some(acc)
}

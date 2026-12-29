//! The installer: what the "normal" OrbytOS stick shows. Chooses one of the PC's internal disks,
//! erases it and leaves OrbytOS on it (the work is in `orbyt_kernel::install`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, FontStyle};
use orbyt_gfx::font::measure_text;
use orbyt_gfx::icons::draw_orbyt_logo;
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::boot_info::BootInfo;
use orbyt_kernel::install::{self, Content, Disk, Problem};
use orbyt_kernel::io::hlt;
use orbyt_kernel::ps2::{self, KeyCode};
use orbyt_kernel::{power, serial_println, splash, timer};

use crate::i18n::{tr, Language};
use crate::prefs;
use crate::setup::{center_paragraph, center_text, draw_check, draw_spinner, icon_tile, present_with_display_filters, Pal};
use crate::theme::{AccentColor, Theme, ThemeMode};

#[derive(Clone, PartialEq, Eq)]
enum Page {
    Choose,
    Confirm,
    Working,
    Done,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Lang(Language),
    Disk(usize),
    Agree,
    Back,
    Next,
}

struct State {
    page: Page,
    disks: Vec<Disk>,
    chosen: Option<usize>,
    agreed: bool,
    hits: Vec<(Rect, Hit)>,
}

const RED: Color = Color::rgb(224, 62, 54);
/// Disks shown at once.
const ROWS: usize = 5;

impl State {
    /// First of the disks on screen: the chosen one is always among them.
    fn first_row(&self) -> usize {
        self.chosen.map_or(0, |c| c.saturating_sub(ROWS - 1))
    }

    fn look_for_disks(&mut self) {
        self.disks = install::disks();
        self.chosen = self.disks.iter().position(|d| d.problem.is_none());
        self.agreed = false;
    }

    fn render(&mut self, canvas: &mut Canvas, wallpaper: &[u32], mx: i32, my: i32) {
        let lang = prefs::language();
        let theme = Theme::from_settings(ThemeMode::Dark, AccentColor::Blue);
        let pal = Pal::new(&theme);
        let mut hits = Vec::new();
        let (w, h) = (canvas.width as i32, canvas.height as i32);
        canvas.blit_full(wallpaper);
        canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(0, 0, 0, 90));
        let (ww, wh) = (820.min(w - 40), 600.min(h - 40));
        let win = Rect::new((w - ww) / 2, (h - wh) / 2, ww, wh);
        draw_soft_shadow(canvas, win.x, win.y, win.w, win.h, 14, 34, 120);
        fill_rounded_rect(canvas, win.x, win.y, win.w, win.h, 14, pal.window);
        stroke_rounded_rect(canvas, win.x, win.y, win.w, win.h, 14, pal.list_border);
        let cx = win.x + win.w / 2;
        let col_w = 580.min(win.w - 60);
        let col_x = cx - col_w / 2;

        let disk = self.chosen.and_then(|i| self.disks.get(i));
        let named = disk.map(|d| format!("{} ({})", d.name, install::size_text(d.sectors))).unwrap_or_default();
        let (title, text): (&str, String) = match &self.page {
            Page::Choose => (
                tr(lang, "Instalar OrbytOS", "Install OrbytOS", "Instal·la OrbytOS"),
                tr(
                    lang,
                    "Elige el disco de este PC donde quieres OrbytOS. Se borrará todo lo que tenga, y después ya no hará falta la memoria USB.",
                    "Choose the disk of this PC for OrbytOS. Everything on it will be erased, and the USB stick won't be needed afterwards.",
                    "Tria el disc d'aquest PC on vols OrbytOS. S'esborrarà tot el que tingui, i després ja no caldrà la memòria USB.",
                )
                .into(),
            ),
            Page::Confirm => (tr(lang, "¿Borrar este disco?", "Erase This Disk?", "Vols esborrar aquest disc?"), named.clone()),
            Page::Working => (
                tr(lang, "Instalando OrbytOS", "Installing OrbytOS", "S'està instal·lant OrbytOS"),
                tr(lang, "No apagues el PC ni quites la memoria USB.", "Don't turn off the PC or remove the USB stick.", "No apaguis el PC ni treguis la memòria USB.").into(),
            ),
            Page::Done => (
                tr(lang, "OrbytOS está instalado", "OrbytOS Is Installed", "OrbytOS està instal·lat"),
                tr(
                    lang,
                    "Quita la memoria USB y pulsa Reiniciar. A partir de ahora, el PC arranca OrbytOS desde su disco.",
                    "Remove the USB stick and press Restart. From now on, the PC starts OrbytOS from its own disk.",
                    "Treu la memòria USB i prem Reinicia. A partir d'ara, el PC arrenca OrbytOS des del seu disc.",
                )
                .into(),
            ),
            Page::Failed(e) => (tr(lang, "No se pudo instalar", "Could Not Install", "No s'ha pogut instal·lar"), format!("{}.", e)),
        };
        icon_tile(canvas, cx, win.y + 66, Color::rgb(90, 170, 255), Color::rgb(30, 110, 235));
        draw_orbyt_logo(canvas, cx, win.y + 66, 38, Color::WHITE);
        center_text(canvas, cx, win.y + 112, col_w + 80, title, FontStyle::Display32, pal.text);
        let y = center_paragraph(canvas, cx, win.y + 158, col_w, &text, pal.text2) + 14;

        match &self.page {
            Page::Choose => {
                // Languages, top right.
                let mut x = win.right() - 20;
                for l in Language::ALL.into_iter().rev() {
                    let tw = measure_text(l.native_name(), FontStyle::Ui12).0 + 20;
                    x -= tw;
                    let r = Rect::new(x, win.y + 16, tw, 24);
                    if l == lang {
                        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, pal.button);
                    }
                    center_text(canvas, r.x + tw / 2, r.y + 5, tw, l.native_name(), FontStyle::Ui12, if l == lang { pal.text } else { pal.text2 });
                    hits.push((r, Hit::Lang(l)));
                }
                if self.disks.is_empty() {
                    let why = if install::ready().is_err() {
                        tr(
                            lang,
                            "El instalador tiene que arrancar desde una memoria USB conectada al PC.",
                            "The installer has to be started from a USB stick plugged into the PC.",
                            "L'instal·lador ha d'arrencar des d'una memòria USB connectada al PC.",
                        )
                    } else {
                        tr(
                            lang,
                            "No se encuentra ningún disco dentro de este PC. Si lo tiene, su controlador no es compatible todavía.",
                            "No disk was found inside this PC. If it has one, its controller is not supported yet.",
                            "No es troba cap disc dins d'aquest PC. Si en té, el seu controlador encara no és compatible.",
                        )
                    };
                    center_paragraph(canvas, cx, y + 40, col_w - 40, why, pal.text);
                }
                let row = 56;
                let from = self.first_row();
                let shown = self.disks.len().min(ROWS).min(((win.bottom() - 100 - y) / row).max(1) as usize);
                if shown > 0 {
                    fill_rounded_rect(canvas, col_x, y, col_w, row * shown as i32, 10, pal.list);
                    stroke_rounded_rect(canvas, col_x, y, col_w, row * shown as i32, 10, pal.list_border);
                }
                for (i, d) in self.disks.iter().enumerate().skip(from).take(shown) {
                    let r = Rect::new(col_x, y + (i - from) as i32 * row, col_w, row);
                    let sel = self.chosen == Some(i);
                    if sel {
                        fill_rounded_rect(canvas, r.x + 4, r.y + 4, r.w - 8, r.h - 8, 7, pal.accent);
                    } else if d.problem.is_none() && r.contains(mx, my) {
                        fill_rounded_rect(canvas, r.x + 4, r.y + 4, r.w - 8, r.h - 8, 7, pal.sep);
                    }
                    let fg = if sel { Color::WHITE } else if d.problem.is_some() { pal.text3 } else { pal.text };
                    let fg2 = if sel { Color::rgba(255, 255, 255, 210) } else { pal.text2 };
                    let size = install::size_text(d.sectors);
                    let sw = measure_text(&size, FontStyle::Ui14).0;
                    draw_text_clipped(canvas, r.x + 18, r.y + 9, r.w - sw - 60, &d.name, FontStyle::Ui14Bold, fg);
                    draw_text(canvas, r.right() - 18 - sw, r.y + 19, &size, FontStyle::Ui14, fg);
                    draw_text(canvas, r.x + 18, r.y + 31, &format!("{} · {}", d.bus, holds(d, lang)), FontStyle::Ui12, fg2);
                    hits.push((r, Hit::Disk(i)));
                }
            }
            Page::Confirm => {
                let what = match disk.map(|d| d.content) {
                    Some(Content::Windows) => tr(
                        lang,
                        "Este disco tiene Windows. Se borrarán Windows, los programas y todos los documentos y fotos que contiene.",
                        "This disk has Windows. Windows, its programs and all the documents and photos on it will be erased.",
                        "Aquest disc té Windows. S'esborraran Windows, els programes i tots els documents i fotos que conté.",
                    ),
                    Some(Content::OrbytOs) => tr(
                        lang,
                        "Este disco ya tiene OrbytOS. Se borrarán ese sistema, sus archivos y sus copias de seguridad. Para ponerlo al día sin perder nada, usa Ajustes › Actualización de software.",
                        "This disk already has OrbytOS. That system, its files and its backups will be erased. To bring it up to date without losing anything, use Settings › Software Update.",
                        "Aquest disc ja té OrbytOS. S'esborraran aquest sistema, els fitxers i les còpies de seguretat. Per posar-lo al dia sense perdre res, fes servir Configuració › Actualització de programari.",
                    ),
                    _ => tr(
                        lang,
                        "Se borrará todo lo que contiene este disco.",
                        "Everything on this disk will be erased.",
                        "S'esborrarà tot el que conté aquest disc.",
                    ),
                };
                let y = center_paragraph(canvas, cx, y + 14, col_w, what, pal.text) + 6;
                let y = center_paragraph(
                    canvas,
                    cx,
                    y,
                    col_w,
                    tr(
                        lang,
                        "No se puede deshacer. Si hay algo que quieras guardar, cópialo antes en otro disco.",
                        "This can't be undone. If there is anything you want to keep, copy it to another disk first.",
                        "No es pot desfer. Si hi ha res que vulguis guardar, copia-ho abans en un altre disc.",
                    ),
                    pal.text,
                );
                let label = tr(lang, "Entiendo que se borrará todo", "I understand that everything will be erased", "Entenc que s'esborrarà tot");
                let tw = measure_text(label, FontStyle::Ui14).0;
                let r = Rect::new(cx - tw / 2 - 26, y + 22, tw + 44, 30);
                let b = Rect::new(r.x + 4, r.y + 5, 20, 20);
                fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 5, if self.agreed { pal.accent } else { pal.list });
                stroke_rounded_rect(canvas, b.x, b.y, b.w, b.h, 5, if self.agreed { pal.accent } else { pal.text3 });
                if self.agreed {
                    draw_check(canvas, b.x + 10, b.y + 10, Color::WHITE);
                }
                draw_text(canvas, b.right() + 10, r.y + 7, label, FontStyle::Ui14, pal.text);
                hits.push((r, Hit::Agree));
            }
            Page::Working => {
                let p = install::progress().min(1000) as i32;
                let bar = Rect::new(cx - 200, y + 60, 400, 8);
                fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 4, pal.button);
                fill_rounded_rect(canvas, bar.x, bar.y, (bar.w * p / 1000).max(8), bar.h, 4, pal.accent);
                center_text(canvas, cx, bar.bottom() + 16, 200, &format!("{} %", p / 10), FontStyle::Ui14, pal.text2);
                draw_spinner(canvas, cx, bar.y - 34, 12, pal.text2);
            }
            Page::Done => {
                let r = Rect::new(cx - 30, y + 50, 60, 60);
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 30, Color::rgb(52, 199, 89));
                draw_check(canvas, cx, r.y + 30, Color::WHITE);
            }
            Page::Failed(_) => {
                center_paragraph(
                    canvas,
                    cx,
                    y + 20,
                    col_w,
                    tr(
                        lang,
                        "El disco puede haber quedado sin sistema. Puedes intentarlo otra vez o elegir otro disco.",
                        "The disk may be left without a system. You can try again or choose another disk.",
                        "El disc pot haver quedat sense sistema. Pots tornar-ho a provar o triar un altre disc.",
                    ),
                    pal.text,
                );
            }
        }

        // Buttons, bottom right.
        let off = tr(lang, "Apagar", "Shut Down", "Apaga");
        let (back, next) = match self.page {
            Page::Choose if self.chosen.is_none() => (Some(off), tr(lang, "Buscar otra vez", "Look Again", "Torna a buscar")),
            Page::Choose => (Some(off), tr(lang, "Continuar", "Continue", "Continua")),
            Page::Confirm => (Some(tr(lang, "Atrás", "Back", "Enrere")), tr(lang, "Borrar e instalar", "Erase and Install", "Esborra i instal·la")),
            Page::Working => (None, ""),
            Page::Done => (None, tr(lang, "Reiniciar", "Restart", "Reinicia")),
            Page::Failed(_) => (Some(off), tr(lang, "Volver a empezar", "Start Again", "Torna a començar")),
        };
        let mut right = win.right() - 28;
        let live = self.page != Page::Confirm || self.agreed;
        for (label, hit) in [(Some(next).filter(|n| !n.is_empty()), Hit::Next), (back, Hit::Back)] {
            let Some(label) = label else { continue };
            let bw = measure_text(label, FontStyle::Ui14).0 + 44;
            let r = Rect::new(right - bw, win.bottom() - 52, bw, 30);
            let base = match hit {
                Hit::Next if !live => pal.sep,
                Hit::Next if self.page == Page::Confirm => RED,
                Hit::Next => pal.accent,
                _ => pal.button,
            };
            let bg = if r.contains(mx, my) && (live || hit != Hit::Next) { base.lerp(Color::WHITE, 30) } else { base };
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
            center_text(canvas, r.x + bw / 2, r.y + 7, bw, label, FontStyle::Ui14, if hit == Hit::Next && !live { pal.text3 } else { Color::WHITE });
            hits.push((r, hit));
            right = r.x - 12;
        }
        self.hits = hits;
    }

    fn act(&mut self, hit: Hit) {
        match hit {
            Hit::Lang(l) => prefs::set_language(l),
            Hit::Disk(i) => {
                if self.disks.get(i).is_some_and(|d| d.problem.is_none()) {
                    self.chosen = Some(i);
                }
            }
            Hit::Agree => self.agreed = !self.agreed,
            Hit::Back if self.page == Page::Confirm => {
                self.agreed = false;
                self.page = Page::Choose;
            }
            Hit::Back if self.page != Page::Working && self.page != Page::Done => power::shutdown(),
            Hit::Back => {}
            Hit::Next => match self.page {
                Page::Choose if self.chosen.is_none() => self.look_for_disks(),
                Page::Choose => {
                    self.agreed = false;
                    self.page = Page::Confirm;
                }
                Page::Confirm if self.agreed => {
                    if let Some(d) = self.chosen.and_then(|i| self.disks.get(i)) {
                        install::start(d);
                        self.page = Page::Working;
                    }
                }
                Page::Confirm | Page::Working => {}
                Page::Done => install::restart(),
                Page::Failed(_) => {
                    self.look_for_disks();
                    self.page = Page::Choose;
                }
            },
        }
    }

    fn key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Enter => self.act(Hit::Next),
            // Never turns the PC off by itself.
            KeyCode::Escape if self.page == Page::Confirm => self.act(Hit::Back),
            KeyCode::Char(' ') if self.page == Page::Confirm => self.act(Hit::Agree),
            KeyCode::Up | KeyCode::Down if self.page == Page::Choose => {
                let ok: Vec<usize> = (0..self.disks.len()).filter(|&i| self.disks[i].problem.is_none()).collect();
                if let Some(at) = ok.iter().position(|&i| Some(i) == self.chosen) {
                    let to = if code == KeyCode::Up { at.saturating_sub(1) } else { (at + 1).min(ok.len() - 1) };
                    self.chosen = Some(ok[to]);
                }
            }
            _ => {}
        }
    }
}

/// What is on a disk, or why it cannot be used.
fn holds(d: &Disk, lang: Language) -> &'static str {
    match (d.problem, d.content) {
        (Some(Problem::TooSmall), _) => tr(lang, "demasiado pequeño (hacen falta 8 GB)", "too small (8 GB needed)", "massa petit (calen 8 GB)"),
        (Some(Problem::Sectors), _) => tr(lang, "no compatible: sectores de 4096 bytes", "not supported: 4096-byte sectors", "no compatible: sectors de 4096 bytes"),
        (_, Content::Windows) => tr(lang, "tiene Windows", "has Windows", "té Windows"),
        (_, Content::Linux) => tr(lang, "tiene Linux", "has Linux", "té Linux"),
        (_, Content::OrbytOs) => tr(lang, "tiene OrbytOS", "has OrbytOS", "té OrbytOS"),
        (_, Content::Other) => tr(lang, "tiene datos", "has data", "té dades"),
        (_, Content::Empty) => tr(lang, "sin particiones", "no partitions", "sense particions"),
    }
}

pub fn run(info: &BootInfo) -> ! {
    let fb = &info.framebuffer;
    let (w, h, fmt) = (fb.width, fb.height, fb.pixel_format);
    let ptr = fb.base as *mut u32;
    serial_println!("[INSTALL] Memoria USB de instalación");
    let mut canvas = Canvas::new(w, h, fmt);
    let wallpaper = render_wallpaper(w, h, WallpaperKind::TideNight, fmt);
    let mut st = State { page: Page::Choose, disks: Vec::new(), chosen: None, agreed: false, hits: Vec::new() };
    st.look_for_disks();
    splash::finish();
    crate::cursor_overlay::init(ptr, fb.stride, w, h, fmt);
    while ps2::pop_mouse().is_some() {}
    while ps2::pop_key().is_some() {}
    let (mut mx, mut my) = ps2::current_mouse_pos();
    let (mut was_down, mut dirty, mut drawn) = (false, true, 0u64);
    // Failures are easier to understand with the log on the stick.
    orbyt_kernel::refresh_boot_log();
    loop {
        crate::poll_input_devices();
        while let Some(m) = ps2::pop_mouse() {
            (mx, my) = (m.x, m.y);
            dirty = true;
            if m.left && !was_down {
                if let Some(hit) = st.hits.iter().rev().find(|(r, _)| r.contains(mx, my)).map(|x| x.1) {
                    st.act(hit);
                    // What was under the pointer is no longer there.
                    st.hits.clear();
                }
            }
            was_down = m.left;
        }
        while let Some(k) = ps2::pop_key() {
            if k.pressed {
                dirty = true;
                st.key(k.code);
            }
        }
        if st.page == Page::Working {
            if let Some(r) = install::result() {
                st.page = r.map_or_else(Page::Failed, |_| Page::Done);
                dirty = true;
            } else if timer::uptime_ms() > drawn + 100 {
                dirty = true;
            }
        }
        if dirty {
            dirty = false;
            drawn = timer::uptime_ms();
            st.render(&mut canvas, &wallpaper, mx, my);
            present_with_display_filters(&mut canvas, ptr, fb.stride, true);
        } else {
            unsafe { hlt() };
        }
    }
}

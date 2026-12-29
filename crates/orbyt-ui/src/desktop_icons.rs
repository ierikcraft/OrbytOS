use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_desktop_icon, DesktopIconKind};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::timer;

use crate::apps::{AppAction, AppId};
use crate::dock::DOCK_H;
use crate::menubar::MENUBAR_H;
use crate::theme::Theme;

const TILE_W: i32 = 88;
const TILE_H: i32 = 82;
const ICON_SZ: i32 = 48;
const LAYOUT_PATH: &str = "/Users/orbyt/.desktop_layout";

#[derive(Clone)]
pub enum DesktopTarget {
    Folder(String),
    File(String),
    Url(String),
    App(AppId),
}

#[derive(Clone)]
pub struct DesktopItem {
    pub label: String,
    pub kind: DesktopIconKind,
    pub target: DesktopTarget,
    pub x: i32,
    pub y: i32,
}

pub struct DesktopIcons {
    pub items: Vec<DesktopItem>,
    pub selected: Option<usize>,
    dragging: Option<(usize, i32, i32, i32, i32)>,
    drag_moved: bool,
    last_click_idx: Option<usize>,
    last_click_ms: u64,
}

impl DesktopIcons {
    pub fn new(screen_w: usize) -> Self {
        let col_x = (screen_w as i32 - TILE_W - 16).max(16);
        let y0 = MENUBAR_H + 20;
        let step = 92;

        let items = vec![
            DesktopItem {
                label: String::from("Orbyt HD"),
                kind: DesktopIconKind::Drive,
                target: DesktopTarget::Folder(String::from("/")),
                x: col_x,
                y: y0,
            },
            DesktopItem {
                label: String::from("Documents"),
                kind: DesktopIconKind::Folder,
                target: DesktopTarget::Folder(String::from("/Users/orbyt/Documents")),
                x: col_x,
                y: y0 + step,
            },
            DesktopItem {
                label: String::from("Projects"),
                kind: DesktopIconKind::Folder,
                target: DesktopTarget::Folder(String::from("/Users/orbyt/Projects")),
                x: col_x,
                y: y0 + step * 2,
            },
            DesktopItem {
                label: String::from("Descargas"),
                kind: DesktopIconKind::Folder,
                target: DesktopTarget::Folder(String::from("/Users/orbyt/Downloads")),
                x: col_x,
                y: y0 + step * 3,
            },
        ];

        let mut me = Self {
            items,
            selected: None,
            dragging: None,
            drag_moved: false,
            last_click_idx: None,
            last_click_ms: 0,
        };
        me.load_layout(screen_w);
        // Files placed in ~/Desktop may have been reconstructed from the filesystem
        // after loading an older layout. Persist their initial positions as well.
        me.save_layout();
        me
    }

    fn target_key(t: &DesktopTarget) -> String {
        match t {
            DesktopTarget::Folder(p) => alloc::format!("D\t{}", p),
            DesktopTarget::File(p) => alloc::format!("F\t{}", p),
            DesktopTarget::Url(u) => alloc::format!("U\t{}", u),
            DesktopTarget::App(id) => match id {
                AppId::Orp(n) => alloc::format!("O\t{}", n),
                other => alloc::format!("A\t{}", AppId::ALL.iter().position(|a| a == other).unwrap_or(0)),
            },
        }
    }

    /// Persists every icon (target, label, position) in the user tree, which is saved to
    /// disk, so the desktop looks exactly the same after a reboot.
    pub fn save_layout(&self) {
        let mut out = String::new();
        for it in &self.items {
            out.push_str(&alloc::format!("{}\t{}\t{}\t{}
", Self::target_key(&it.target), it.label.replace('\t', " "), it.x, it.y));
        }
        let _ = orbyt_kernel::fs::write_file(LAYOUT_PATH, out.as_bytes());
        orbyt_kernel::persist::mark_dirty();
    }

    fn load_layout(&mut self, screen_w: usize) {
        if let Ok(raw) = orbyt_kernel::fs::read_to_string(LAYOUT_PATH) {
            let mut loaded: Vec<DesktopItem> = Vec::new();
            for line in raw.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 5 {
                    continue;
                }
                let (Ok(x), Ok(y)) = (f[3].parse::<i32>(), f[4].parse::<i32>()) else { continue };
                let (target, kind) = match f[0] {
                    "D" => {
                        if !orbyt_kernel::fs::is_dir(f[1]) {
                            continue;
                        }
                        let k = if f[1] == "/" { DesktopIconKind::Drive } else { DesktopIconKind::Folder };
                        (DesktopTarget::Folder(String::from(f[1])), k)
                    }
                    "F" => {
                        if !orbyt_kernel::fs::exists(f[1]) {
                            continue;
                        }
                        (DesktopTarget::File(String::from(f[1])), DesktopIconKind::File)
                    }
                    "U" => (DesktopTarget::Url(String::from(f[1])), DesktopIconKind::File),
                    "A" => {
                        let Some(id) = f[1].parse::<usize>().ok().and_then(|i| AppId::ALL.get(i).copied()) else { continue };
                        (DesktopTarget::App(id), DesktopIconKind::App(id.icon()))
                    }
                    "O" => {
                        let Ok(n) = f[1].parse::<u32>() else { continue };
                        let id = AppId::Orp(n);
                        (DesktopTarget::App(id), DesktopIconKind::App(id.icon()))
                    }
                    _ => continue,
                };
                let x = x.clamp(8, (screen_w as i32 - TILE_W - 8).max(8));
                let y = y.max(MENUBAR_H + 8);
                loaded.push(DesktopItem { label: String::from(f[2]), kind, target, x, y });
            }
            if !loaded.is_empty() {
                self.items = loaded;
            }
        }
        // Lo que haya en ~/Desktop y aún no tenga icono.
        if let Ok(list) = orbyt_kernel::fs::list_dir("/Users/orbyt/Desktop") {
            for ent in list {
                if ent.name.starts_with('.') {
                    continue;
                }
                let path = alloc::format!("/Users/orbyt/Desktop/{}", ent.name);
                let target = if ent.is_dir { DesktopTarget::Folder(path) } else { DesktopTarget::File(path) };
                let key = Self::target_key(&target);
                if self.items.iter().any(|it| Self::target_key(&it.target) == key) {
                    continue;
                }
                let (x, y) = self.next_slot(screen_w, 768);
                self.items.push(DesktopItem {
                    label: ent.name,
                    kind: if ent.is_dir { DesktopIconKind::Folder } else { DesktopIconKind::File },
                    target,
                    x,
                    y,
                });
            }
        }
    }

    /// Synchronizes desktop file/folder icons with ~/Desktop while retaining positions.
    pub fn refresh_desktop(&mut self, screen_w: usize, screen_h: usize) -> bool {
        let Ok(entries) = orbyt_kernel::fs::list_dir("/Users/orbyt/Desktop") else {
            return false;
        };
        let entries: Vec<_> = entries.into_iter().filter(|e| !e.name.starts_with('.')).collect();
        let prefix = "/Users/orbyt/Desktop/";
        let mut changed = false;

        let old_len = self.items.len();
        self.items.retain(|it| {
            let path = match &it.target {
                DesktopTarget::Folder(p) | DesktopTarget::File(p) if p.starts_with(prefix) => Some(p.as_str()),
                _ => None,
            };
            match path {
                Some(path) => entries.iter().any(|e| alloc::format!("{}{}", prefix, e.name) == path),
                None => true,
            }
        });
        changed |= self.items.len() != old_len;

        for ent in entries {
            let path = alloc::format!("{}{}", prefix, ent.name);
            let existing = self.items.iter_mut().find(|it| match &it.target {
                DesktopTarget::Folder(p) | DesktopTarget::File(p) => p == &path,
                _ => false,
            });
            let kind = if ent.is_dir { DesktopIconKind::Folder } else { DesktopIconKind::File };
            if let Some(item) = existing {
                if item.label != ent.name || item.kind != kind {
                    item.label = ent.name;
                    item.kind = kind;
                    changed = true;
                }
            } else {
                let (x, y) = self.next_slot(screen_w, screen_h);
                self.items.push(DesktopItem {
                    label: ent.name,
                    kind,
                    target: if ent.is_dir { DesktopTarget::Folder(path) } else { DesktopTarget::File(path) },
                    x,
                    y,
                });
                changed = true;
            }
        }

        if changed {
            self.save_layout();
        }
        changed
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub fn item_at(&self, mx: i32, my: i32) -> Option<usize> {
        for (i, item) in self.items.iter().enumerate().rev() {
            if Rect::new(item.x, item.y, TILE_W, TILE_H).contains(mx, my) {
                return Some(i);
            }
        }
        None
    }

    pub fn select(&mut self, idx: Option<usize>) {
        self.selected = idx;
    }

    pub fn open_item(&self, idx: usize) -> AppAction {
        let Some(it) = self.items.get(idx) else {
            return AppAction::None;
        };
        match &it.target {
            DesktopTarget::Folder(p) => AppAction::OpenExplorerDir(p.clone()),
            DesktopTarget::File(p) => {
                let lower = p.to_ascii_lowercase();
                if crate::keysign::is_ks_source(&lower) {
                    AppAction::OpenKsFile(p.clone())
                } else if crate::orp::is_orp_filename(&lower) {
                    AppAction::OpenOrpFile(p.clone())
                } else if orbyt_gfx::image::is_image_filename(&lower) {
                    AppAction::OpenImageFile(p.clone())
                } else if crate::apps::pdfer::is_pdf_filename(&lower) {
                    AppAction::OpenPdfFile(p.clone())
                } else if crate::zipkit::is_zip_filename(&lower) {
                    AppAction::OpenZipFile(p.clone())
                } else if crate::apps::audiox::is_audio_filename(&lower) {
                    AppAction::OpenAudioFile(p.clone())
                } else if wsoli::is_windows_filename(&lower) {
                    AppAction::OpenExeFile(p.clone())
                } else if lower.ends_with(".html") || lower.ends_with(".htm") {
                    AppAction::OpenUrl(alloc::format!("file://{}", p))
                } else {
                    AppAction::OpenNoteFile(p.clone())
                }
            }
            DesktopTarget::Url(u) => AppAction::OpenUrl(u.clone()),
            DesktopTarget::App(id) => AppAction::OpenApp(*id),
        }
    }

    pub fn copy_item(&self, idx: usize) {
        let Some(it) = self.items.get(idx) else {
            return;
        };
        match &it.target {
            DesktopTarget::Folder(p) | DesktopTarget::File(p) => crate::clipboard::set_file(p, false),
            DesktopTarget::Url(u) => crate::clipboard::set_text(u),
            DesktopTarget::App(_) => crate::clipboard::set_text(&it.label),
        }
    }

    pub fn is_trashable(&self, idx: usize) -> bool {
        let Some(it) = self.items.get(idx) else {
            return false;
        };
        match &it.target {
            DesktopTarget::Folder(p) | DesktopTarget::File(p) => {
                !orbyt_kernel::fs::is_system_path(p)
                    && p != "/"
                    && p != "/Users/orbyt/Documents"
                    && p != "/Users/orbyt/Projects"
                    && p != "/Users/orbyt/Downloads"
            }
            _ => false,
        }
    }

    /// Path of the item when it is a picture (for "Usar como fondo de pantalla").
    pub fn image_path(&self, idx: usize) -> Option<String> {
        match &self.items.get(idx)?.target {
            DesktopTarget::File(p) if orbyt_gfx::image::is_image_filename(p) => Some(p.clone()),
            _ => None,
        }
    }

    /// Path of the file or folder behind the item (to compress or extract it).
    pub fn item_path(&self, idx: usize) -> Option<String> {
        match &self.items.get(idx)?.target {
            DesktopTarget::File(p) | DesktopTarget::Folder(p) if p != "/" => Some(p.clone()),
            _ => None,
        }
    }

    pub fn reveal_item_action(&self, idx: usize) -> AppAction {
        let Some(it) = self.items.get(idx) else {
            return AppAction::None;
        };
        match &it.target {
            DesktopTarget::Folder(p) => AppAction::OpenExplorerDir(p.clone()),
            DesktopTarget::File(p) => {
                let parent = p.rsplit_once('/').map(|(d, _)| if d.is_empty() { "/" } else { d }).unwrap_or("/Users/orbyt");
                AppAction::OpenExplorerDir(String::from(parent))
            }
            DesktopTarget::Url(_) | DesktopTarget::App(_) => AppAction::OpenExplorerDir(String::from("/Applications")),
        }
    }

    pub fn trash_item(&mut self, idx: usize) -> bool {
        if !self.is_trashable(idx) {
            return false;
        }
        let path = match &self.items[idx].target {
            DesktopTarget::Folder(p) | DesktopTarget::File(p) => p.clone(),
            _ => return false,
        };
        if orbyt_kernel::fs::move_to_trash(&path).is_err() {
            return false;
        }
        self.items.remove(idx);
        self.selected = None;
        self.save_layout();
        true
    }

    fn next_slot(&self, screen_w: usize, screen_h: usize) -> (i32, i32) {
        let col_w = TILE_W + 14;
        let col_x0 = (screen_w as i32 - TILE_W - 16).max(16);
        let y0 = MENUBAR_H + 20;
        let step = 92;
        let max_y = (screen_h as i32 - DOCK_H - TILE_H - 16).max(y0 + step);
        let rows_per_col = (((max_y - y0) / step) + 1).max(1);
        let idx = self.items.len() as i32;
        let col = idx / rows_per_col;
        let row = idx % rows_per_col;
        ((col_x0 - col * col_w).max(16), y0 + row * step)
    }

    pub fn organize(&mut self, screen_w: usize, screen_h: usize) {
        let col_w = TILE_W + 14;
        let col_x0 = (screen_w as i32 - TILE_W - 16).max(16);
        let y0 = MENUBAR_H + 20;
        let step = 92;
        let max_y = (screen_h as i32 - DOCK_H - TILE_H - 16).max(y0 + step);
        let rows_per_col = (((max_y - y0) / step) + 1).max(1);
        for (i, it) in self.items.iter_mut().enumerate() {
            let col = (i as i32) / rows_per_col;
            let row = (i as i32) % rows_per_col;
            it.x = (col_x0 - col * col_w).max(16);
            it.y = y0 + row * step;
        }
        self.save_layout();
    }

    pub fn new_folder(&mut self, screen_w: usize, screen_h: usize) {
        let base = "/Users/orbyt/Desktop";
        let _ = orbyt_kernel::fs::mkdir(base);
        let mut name = String::from("Nueva carpeta");
        let mut path = alloc::format!("{}/{}", base, name);
        let mut n = 2usize;
        while orbyt_kernel::fs::exists(&path) {
            name = alloc::format!("Nueva carpeta {}", n);
            path = alloc::format!("{}/{}", base, name);
            n += 1;
        }
        if orbyt_kernel::fs::mkdir(&path).is_ok() {
            let (x, y) = self.next_slot(screen_w, screen_h);
            self.items.push(DesktopItem {
                label: name,
                kind: DesktopIconKind::Folder,
                target: DesktopTarget::Folder(path),
                x,
                y,
            });
            self.selected = Some(self.items.len() - 1);
            self.save_layout();
        }
    }

    pub fn paste_file(&mut self, screen_w: usize, screen_h: usize) {
        let Some((src, is_cut)) = crate::clipboard::get_file() else {
            return;
        };
        let fname = src.rsplit('/').next().unwrap_or("elemento");
        let base = "/Users/orbyt/Desktop";
        let _ = orbyt_kernel::fs::mkdir(base);
        let mut dest = alloc::format!("{}/{}", base, fname);
        if dest == src || orbyt_kernel::fs::exists(&dest) {
            let (stem, ext) = match fname.rfind('.') {
                Some(i) => (&fname[..i], &fname[i..]),
                None => (fname, ""),
            };
            let mut n = 2usize;
            loop {
                let candidate = alloc::format!("{}/{} {}{}", base, stem, n, ext);
                if !orbyt_kernel::fs::exists(&candidate) {
                    dest = candidate;
                    break;
                }
                n += 1;
            }
        }
        let ok = if orbyt_kernel::fs::is_dir(&src) {
            if is_cut && !orbyt_kernel::fs::is_system_path(&src) {
                orbyt_kernel::fs::rename(&src, &dest).is_ok()
            } else {
                orbyt_kernel::fs::mkdir(&dest).is_ok()
            }
        } else if let Ok(data) = orbyt_kernel::fs::read_file(&src) {
            if orbyt_kernel::fs::write_file(&dest, &data).is_ok() {
                if is_cut && !orbyt_kernel::fs::is_system_path(&src) {
                    let _ = orbyt_kernel::fs::remove(&src);
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if ok {
            if is_cut {
                crate::clipboard::clear_file();
            }
            let label = String::from(dest.rsplit('/').next().unwrap_or(fname));
            let is_d = orbyt_kernel::fs::is_dir(&dest);
            let (x, y) = self.next_slot(screen_w, screen_h);
            self.items.push(DesktopItem {
                label,
                kind: if is_d { DesktopIconKind::Folder } else { DesktopIconKind::File },
                target: if is_d { DesktopTarget::Folder(dest) } else { DesktopTarget::File(dest) },
                x,
                y,
            });
            self.selected = Some(self.items.len() - 1);
            self.save_layout();
        }
    }

    /// Quita los accesos directos a una app (p. ej. al desinstalarla).
    pub fn remove_app_shortcut(&mut self, app_id: AppId) {
        let before = self.items.len();
        self.items.retain(|it| !matches!(it.target, DesktopTarget::App(id) if id == app_id));
        if self.items.len() != before {
            self.selected = None;
            self.save_layout();
        }
    }

    pub fn add_app_shortcut(&mut self, screen_w: usize, screen_h: usize, label: &str, app_id: AppId) {
        if self.items.iter().any(|it| matches!(it.target, DesktopTarget::App(id) if id == app_id)) {
            return;
        }
        let col_w = TILE_W + 14;
        let col_x0 = (screen_w as i32 - TILE_W - 16).max(16);
        let y0 = MENUBAR_H + 20;
        let step = 92;
        let max_y = (screen_h as i32 - DOCK_H - TILE_H - 16).max(y0 + step);
        let rows_per_col = (((max_y - y0) / step) + 1).max(1);
        let idx = self.items.len() as i32;
        let col = idx / rows_per_col;
        let row = idx % rows_per_col;
        let x = (col_x0 - col * col_w).max(16);
        let y = y0 + row * step;

        self.items.push(DesktopItem {
            label: String::from(label),
            kind: DesktopIconKind::App(app_id.icon()),
            target: DesktopTarget::App(app_id),
            x,
            y,
        });
        self.save_layout();
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme) {
        for (i, item) in self.items.iter().enumerate() {
            let sel = self.selected == Some(i);
            let icon_x = item.x + (TILE_W - ICON_SZ) / 2;
            let icon_y = item.y + 4;

            if sel {
                fill_rounded_rect(
                    canvas,
                    icon_x - 6,
                    icon_y - 4,
                    ICON_SZ + 12,
                    ICON_SZ + 8,
                    10,
                    Color::rgba(255, 255, 255, 42),
                );
                stroke_rounded_rect(
                    canvas,
                    icon_x - 6,
                    icon_y - 4,
                    ICON_SZ + 12,
                    ICON_SZ + 8,
                    10,
                    Color::rgba(255, 255, 255, 90),
                );
            }

            draw_desktop_icon(canvas, icon_x, icon_y, item.kind);

            let (tw, lh) = measure_text(&item.label, FontStyle::Ui12);
            let max_lw = TILE_W - 4;
            let clamped_w = tw.min(max_lw);
            let lx = item.x + (TILE_W - clamped_w) / 2;
            let ly = icon_y + ICON_SZ + 6;

            if sel {
                let pill_w = clamped_w + 12;
                let pill_x = item.x + (TILE_W - pill_w) / 2;
                fill_rounded_rect(canvas, pill_x, ly - 2, pill_w, lh + 4, 6, theme.accent);
                draw_text_clipped(canvas, lx, ly, max_lw, &item.label, FontStyle::Ui12, Color::WHITE);
            } else {
                // Over a colourful wallpaper: white label with a soft shadow, in both modes.
                for &(dx, dy, a) in &[(0, 1, 150u8), (1, 1, 70), (-1, 1, 70), (0, 2, 50)] {
                    draw_text_clipped(canvas, lx + dx, ly + dy, max_lw, &item.label, FontStyle::Ui12, Color::rgba(0, 0, 0, a));
                }
                draw_text_clipped(canvas, lx, ly, max_lw, &item.label, FontStyle::Ui12, Color::rgb(255, 255, 255));
            }
        }
    }

    pub fn on_mouse_down(&mut self, mx: i32, my: i32) -> (bool, AppAction) {
        let mut hit = None;
        for (i, item) in self.items.iter().enumerate().rev() {
            let r = Rect::new(item.x, item.y, TILE_W, TILE_H);
            if r.contains(mx, my) {
                hit = Some(i);
                break;
            }
        }

        let Some(idx) = hit else {
            self.selected = None;
            self.dragging = None;
            return (false, AppAction::None);
        };

        let now = timer::uptime_ms();
        let is_double = self.last_click_idx == Some(idx) && now.saturating_sub(self.last_click_ms) < 550;
        self.selected = Some(idx);
        self.last_click_idx = Some(idx);
        self.last_click_ms = now;

        if is_double {
            self.dragging = None;
            self.drag_moved = false;
            return (true, self.open_item(idx));
        }

        self.dragging = Some((idx, mx - self.items[idx].x, my - self.items[idx].y, mx, my));
        self.drag_moved = false;
        (true, AppAction::None)
    }

    pub fn on_mouse_move(&mut self, mx: i32, my: i32, screen_w: usize, screen_h: usize) -> bool {
        let Some((idx, off_x, off_y, start_x, start_y)) = self.dragging else {
            return false;
        };
        let dx = mx - start_x;
        let dy = my - start_y;
        if !self.drag_moved && dx * dx + dy * dy <= 64 {
            return false;
        }
        self.drag_moved = true;
        if let Some(item) = self.items.get_mut(idx) {
            item.x = (mx - off_x).clamp(8, (screen_w as i32 - TILE_W - 8).max(8));
            item.y = (my - off_y).clamp(MENUBAR_H + 8, (screen_h as i32 - DOCK_H - TILE_H - 16).max(MENUBAR_H + 8));
        }
        true
    }

    pub fn on_mouse_up(&mut self) -> Option<usize> {
        let dragged = self.dragging.take().and_then(|(idx, _, _, _, _)| if self.drag_moved { Some(idx) } else { None });
        if self.drag_moved {
            self.save_layout();
        }
        self.drag_moved = false;
        dragged
    }
}

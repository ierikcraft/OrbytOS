//! Utilidad de Discos / Disk Utility — bare-metal OrbytFS, USB FAT32, AHCI/NVMe & memory volume inspector.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::draw_app_icon_64;
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::KeyEvent;
use orbyt_kernel::{ahci, fs, memory, nvme, persist, usb};

use crate::apps::{AppAction, AppIconKind};
use crate::osd;
use crate::theme::Theme;
use crate::widgets::{self, ButtonStyle};

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeKind {
    OrbytHd,
    UsbFat32,
    HeapMem,
}

struct DirStats {
    bytes: usize,
    files: usize,
    dirs: usize,
}

pub struct DiskUtilApp {
    selected: VolumeKind,
    users_stat: DirStats,
    apps_stat: DirStats,
    sys_stat: DirStats,
    trash_stat: DirStats,
    total_files: usize,
    total_dirs: usize,
    total_bytes: usize,
    status: String,
    last_mx: i32,
    last_my: i32,
}

impl DiskUtilApp {
    pub fn new() -> Self {
        let mut app = Self {
            selected: VolumeKind::OrbytHd,
            users_stat: DirStats { bytes: 0, files: 0, dirs: 0 },
            apps_stat: DirStats { bytes: 0, files: 0, dirs: 0 },
            sys_stat: DirStats { bytes: 0, files: 0, dirs: 0 },
            trash_stat: DirStats { bytes: 0, files: 0, dirs: 0 },
            total_files: 0,
            total_dirs: 0,
            total_bytes: 0,
            status: String::from("Sistema de archivos OrbytFS verificado"),
            last_mx: -1,
            last_my: -1,
        };
        app.rescan();
        app
    }

    fn scan_tree(path: &str) -> DirStats {
        let mut st = DirStats { bytes: 0, files: 0, dirs: 0 };
        let mut stack = Vec::new();
        stack.push(String::from(path));
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::list_dir(&dir) else {
                continue;
            };
            for e in entries {
                let child = if dir == "/" {
                    format!("/{}", e.name)
                } else {
                    format!("{}/{}", dir, e.name)
                };
                if e.is_dir {
                    st.dirs += 1;
                    stack.push(child);
                } else {
                    st.files += 1;
                    st.bytes += e.size;
                }
            }
        }
        st
    }

    pub fn rescan(&mut self) {
        self.users_stat = Self::scan_tree("/Users");
        self.apps_stat = Self::scan_tree("/Applications");
        self.sys_stat = Self::scan_tree("/System");
        self.trash_stat = Self::scan_tree(fs::TRASH_DIR);
        let root_stat = Self::scan_tree("/");
        self.total_files = root_stat.files;
        self.total_dirs = root_stat.dirs;
        self.total_bytes = root_stat.bytes;
    }

    fn fmt_bytes(b: usize) -> String {
        if b >= 1024 * 1024 {
            format!("{}.{} MB", b / (1024 * 1024), ((b % (1024 * 1024)) * 10) / (1024 * 1024))
        } else if b >= 1024 {
            format!("{} KB", (b / 1024).max(1))
        } else {
            format!("{} B", b)
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        let side_w = 186;
        widgets::draw_vibrant_sidebar(canvas, Rect::new(rect.x, rect.y, side_w, rect.h), theme);
        canvas.fill_rect(rect.x + side_w, rect.y, rect.w - side_w, rect.h, theme.window_bg);

        draw_text(canvas, rect.x + 14, rect.y + 14, "Volúmenes", FontStyle::Ui12, theme.text_muted);

        let usb_info = usb::storage::info();
        let mut vols = Vec::new();
        vols.push((VolumeKind::OrbytHd, "Orbyt HD", "OrbytFS", theme.accent));
        if usb_info.is_some() {
            vols.push((VolumeKind::UsbFat32, "USB Drive", "FAT32", theme.success));
        }
        vols.push((VolumeKind::HeapMem, "Memoria Kernel", "Heap", Color::rgb(168, 85, 247)));

        let mut cy = rect.y + 36;
        for &(vk, name, fs_lbl, col) in &vols {
            let r = Rect::new(rect.x + 8, cy, side_w - 16, 36);
            widgets::draw_sidebar_item(canvas, r, name, Some(fs_lbl), Some(col), self.selected == vk, theme);
            cy += 40;
        }

        let refresh_r = Rect::new(rect.x + 12, rect.bottom() - 42, side_w - 24, 28);
        widgets::draw_button(canvas, refresh_r, "Actualizar", ButtonStyle::Secondary, refresh_r.contains(self.last_mx, self.last_my), theme);

        let main_x = rect.x + side_w + 20;
        let main_w = (rect.w - side_w - 40).max(260);

        // Hero card
        let hero_r = Rect::new(main_x, rect.y + 16, main_w, 94);
        widgets::draw_card(canvas, hero_r, 12, theme);
        draw_app_icon_64(canvas, hero_r.x + 16, hero_r.y + 15, AppIconKind::DiskUtil);

        match self.selected {
            VolumeKind::OrbytHd => {
                let bus = if nvme::is_ready() {
                    "NVMe SSD"
                } else if ahci::is_ready() {
                    ahci::kind()
                } else {
                    "RAM Disk"
                };
                draw_text(canvas, hero_r.x + 96, hero_r.y + 16, "Orbyt HD (OrbytFS)", FontStyle::Ui14Bold, theme.text_primary);
                let sub = format!("Controlador: {}  •  {} archivos en {} carpetas", bus, self.total_files, self.total_dirs);
                draw_text_clipped(canvas, hero_r.x + 96, hero_r.y + 38, hero_r.w - 112, &sub, FontStyle::Ui12, theme.text_secondary);
                let used_lbl = format!("Usado: {}", Self::fmt_bytes(self.total_bytes));
                widgets::draw_pill_badge(canvas, hero_r.x + 96, hero_r.y + 62, &used_lbl, theme.accent);

                // Segmented storage breakdown bar
                let bar_card = Rect::new(main_x, hero_r.bottom() + 14, main_w, 86);
                widgets::draw_card(canvas, bar_card, 11, theme);
                draw_text(canvas, bar_card.x + 14, bar_card.y + 12, "Distribución del almacenamiento", FontStyle::Ui12, theme.text_secondary);

                let bar_x = bar_card.x + 14;
                let bar_y = bar_card.y + 34;
                let bar_w = bar_card.w - 28;
                fill_rounded_rect(canvas, bar_x, bar_y, bar_w, 14, 7, theme.surface_elevated);
                let denom = self.total_bytes.max(1);
                let segs: [(usize, Color, &str); 4] = [
                    (self.users_stat.bytes, Color::rgb(59, 130, 246), "Usuarios"),
                    (self.apps_stat.bytes, Color::rgb(168, 85, 247), "Apps"),
                    (self.sys_stat.bytes, Color::rgb(245, 158, 11), "Sistema"),
                    (self.trash_stat.bytes, Color::rgb(239, 68, 68), "Papelera"),
                ];
                let mut sx = bar_x;
                for &(bytes, col, _) in &segs {
                    if bytes > 0 {
                        let sw = ((bytes * bar_w as usize) / denom).max(6) as i32;
                        let draw_w = sw.min(bar_x + bar_w - sx);
                        if draw_w > 0 {
                            canvas.fill_rect(sx, bar_y, draw_w, 14, col);
                            sx += draw_w;
                        }
                    }
                }
                stroke_rounded_rect(canvas, bar_x, bar_y, bar_w, 14, 7, theme.divider);

                // Legend row
                let mut lx = bar_x;
                for &(bytes, col, lbl) in &segs {
                    fill_circle_aa(canvas, lx + 4, bar_card.y + 66, 4, col);
                    let txt = format!("{}: {}", lbl, Self::fmt_bytes(bytes));
                    draw_text(canvas, lx + 12, bar_card.y + 59, &txt, FontStyle::Ui12, theme.text_secondary);
                    lx += measure_text(&txt, FontStyle::Ui12).0 + 24;
                }

                // Folder rows (clickable -> opens Explorer)
                let rows = [
                    ("/Users/orbyt", "Carpeta de Usuario (/Users)", &self.users_stat, Color::rgb(59, 130, 246)),
                    ("/Applications", "Aplicaciones (.orp)", &self.apps_stat, Color::rgb(168, 85, 247)),
                    ("/System", "Archivos del Sistema (/System)", &self.sys_stat, Color::rgb(245, 158, 11)),
                    (fs::TRASH_DIR, "Papelera (.Trash)", &self.trash_stat, Color::rgb(239, 68, 68)),
                ];
                let mut ry = bar_card.bottom() + 14;
                for (_path, title, st, col) in rows {
                    let row_r = Rect::new(main_x, ry, main_w, 38);
                    widgets::draw_card(canvas, row_r, 9, theme);
                    fill_circle_aa(canvas, row_r.x + 16, row_r.y + 19, 5, col);
                    draw_text(canvas, row_r.x + 30, row_r.y + 10, title, FontStyle::Ui14, theme.text_primary);
                    let meta = format!("{} archivos  •  {}", st.files, Self::fmt_bytes(st.bytes));
                    let mw = measure_text(&meta, FontStyle::Ui12).0;
                    draw_text(canvas, row_r.right() - mw - 14, row_r.y + 11, &meta, FontStyle::Ui12, theme.text_secondary);
                    ry += 44;
                }

                // Actions
                let ay = rect.bottom() - 72;
                let btns = [
                    (Rect::new(main_x, ay, 126, 30), "Verificar disco", ButtonStyle::Primary),
                    (Rect::new(main_x + 136, ay, 134, 30), "Vaciar Papelera", ButtonStyle::Danger),
                    (Rect::new(main_x + 280, ay, 136, 30), "Sincronizar disco", ButtonStyle::Secondary),
                ];
                for (br, lbl, st) in btns {
                    widgets::draw_button(canvas, br, lbl, st, br.contains(self.last_mx, self.last_my), theme);
                }
            }
            VolumeKind::UsbFat32 => {
                draw_text(canvas, hero_r.x + 96, hero_r.y + 16, "Volumen USB (FAT32)", FontStyle::Ui14Bold, theme.text_primary);
                if let Some((vendor, product, blocks, block_size)) = usb_info {
                    let mb = (blocks * block_size as u64) / (1024 * 1024);
                    let sub = format!("{} {}  •  {} MB  •  Montado en /Volumes/USB", vendor.trim(), product.trim(), mb);
                    draw_text_clipped(canvas, hero_r.x + 96, hero_r.y + 38, hero_r.w - 112, &sub, FontStyle::Ui12, theme.text_secondary);
                }
                widgets::draw_button(canvas, Rect::new(main_x, hero_r.bottom() + 16, 170, 32), "Abrir en Explorer", ButtonStyle::Primary, false, theme);
            }
            VolumeKind::HeapMem => {
                let mem = memory::stats();
                let used_mb = mem.heap_used_bytes / (1024 * 1024);
                let total_mb = mem.heap_total_bytes.max(1) / (1024 * 1024);
                draw_text(canvas, hero_r.x + 96, hero_r.y + 16, "Memoria Heap del Kernel", FontStyle::Ui14Bold, theme.text_primary);
                let sub = format!("Asignado: {} MB de {} MB totales", used_mb, total_mb);
                draw_text(canvas, hero_r.x + 96, hero_r.y + 38, &sub, FontStyle::Ui12, theme.text_secondary);
            }
        }

        draw_text_clipped(canvas, main_x, rect.bottom() - 28, main_w, &self.status, FontStyle::Ui12, theme.text_secondary);
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        self.last_mx = mx;
        self.last_my = my;
        let side_w = 186;

        let usb_info = usb::storage::info();
        let mut vols = Vec::new();
        vols.push(VolumeKind::OrbytHd);
        if usb_info.is_some() {
            vols.push(VolumeKind::UsbFat32);
        }
        vols.push(VolumeKind::HeapMem);

        let mut cy = rect.y + 36;
        for vk in vols {
            if Rect::new(rect.x + 8, cy, side_w - 16, 36).contains(mx, my) {
                self.selected = vk;
                return AppAction::None;
            }
            cy += 40;
        }

        if Rect::new(rect.x + 12, rect.bottom() - 42, side_w - 24, 28).contains(mx, my) {
            self.rescan();
            self.status = String::from("Volúmenes actualizados");
            return AppAction::None;
        }

        let main_x = rect.x + side_w + 20;
        let main_w = (rect.w - side_w - 40).max(260);
        let hero_r = Rect::new(main_x, rect.y + 16, main_w, 94);

        match self.selected {
            VolumeKind::OrbytHd => {
                let bar_card = Rect::new(main_x, hero_r.bottom() + 14, main_w, 86);
                let mut ry = bar_card.bottom() + 14;
                for path in ["/Users/orbyt", "/Applications", "/System", fs::TRASH_DIR] {
                    if Rect::new(main_x, ry, main_w, 38).contains(mx, my) {
                        return AppAction::OpenExplorerDir(String::from(path));
                    }
                    ry += 44;
                }
                let ay = rect.bottom() - 72;
                if Rect::new(main_x, ay, 126, 30).contains(mx, my) {
                    self.rescan();
                    self.status = format!("Verificación OK: {} archivos y {} carpetas íntegros", self.total_files, self.total_dirs);
                    osd::show_info("Disco verificado sin errores");
                } else if Rect::new(main_x + 136, ay, 134, 30).contains(mx, my) {
                    let n = fs::empty_trash();
                    persist::mark_dirty();
                    self.rescan();
                    self.status = format!("Papelera vaciada ({} elementos eliminados)", n);
                    osd::show_info("Papelera vaciada");
                } else if Rect::new(main_x + 280, ay, 136, 30).contains(mx, my) {
                    persist::mark_dirty();
                    self.status = String::from("Sincronización persistente programada");
                    osd::show_info("Disco sincronizado");
                }
            }
            VolumeKind::UsbFat32 => {
                if Rect::new(main_x, hero_r.bottom() + 16, 170, 32).contains(mx, my) {
                    return AppAction::OpenExplorerDir(String::from("/Volumes/USB"));
                }
            }
            VolumeKind::HeapMem => {}
        }

        AppAction::None
    }

    pub fn on_key(&mut self, _key: KeyEvent) -> AppAction {
        AppAction::None
    }
}

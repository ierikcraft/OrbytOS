use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    fill_rounded_rect, };
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::timer;

use crate::apps::AppId;
use crate::menubar::MENUBAR_H;
use crate::theme::Theme;

const ITEM_H: i32 = 26;
const SEP_H: i32 = 8;
const MENU_PAD_Y: i32 = 6;
const ANIM_MS: u64 = 110;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextAction {
    None,
    NewDesktopFolder,
    NewPostIt,
    DesktopPaste,
    OpenWallpaperSettings,
    OpenTerminal,
    OpenSettings,
    OrganizeDesktop,
    OpenDesktopItem(usize),
    CopyDesktopItem(usize),
    RevealDesktopItem(usize),
    TrashDesktopItem(usize),
    WallpaperDesktopItem(usize),
    CompressDesktopItem(usize),
    ExtractDesktopItem(usize),
    ExplorerSetWallpaper(u32),
    WindowCopy(u32),
    WindowCut(u32),
    WindowPaste(u32),
    ExplorerOpen(u32),
    ExplorerRename(u32),
    ExplorerNewFolder(u32),
    ExplorerTrash(u32),
    /// Enviar el archivo seleccionado con OrbytDrop.
    ExplorerShareDrop(u32),
    /// Crear un ZIP con lo seleccionado / extraer el ZIP seleccionado (Compresor).
    ExplorerCompress(u32),
    ExplorerExtract(u32),
    BrowserCopyUrl(u32),
    BrowserPasteGo(u32),
    BrowserReload(u32),
    BrowserBack(u32),
    BrowserToggleJs(u32),
    BrowserEngines(u32),
    OpenInChromium(u32),
    CloseWindow(u32),
    DockOpen(AppId),
    DockClose(AppId),
    /// Fijar la app en el Dock.
    DockPin(AppId),
    /// Quitar la app del Dock (sin desinstalarla).
    DockUnpin(AppId),
}

#[derive(Clone)]
pub struct ContextItem {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub action: ContextAction,
    pub enabled: bool,
    pub danger: bool,
    pub sep_after: bool,
}

impl ContextItem {
    pub fn new(label: &'static str, action: ContextAction) -> Self {
        Self {
            label,
            shortcut: "",
            action,
            enabled: true,
            danger: false,
            sep_after: false,
        }
    }

    pub fn shortcut(mut self, s: &'static str) -> Self {
        self.shortcut = s;
        self
    }

    pub fn enabled(mut self, ok: bool) -> Self {
        self.enabled = ok;
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn sep(mut self) -> Self {
        self.sep_after = true;
        self
    }
}

pub struct ContextMenu {
    pub open: bool,
    rect: Rect,
    items: Vec<ContextItem>,
    open_ms: u64,
}

impl ContextMenu {
    pub fn new() -> Self {
        Self {
            open: false,
            rect: Rect::new(0, 0, 0, 0),
            items: Vec::new(),
            open_ms: 0,
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.items.clear();
    }

    pub fn is_animating(&self) -> bool {
        self.open && timer::uptime_ms().saturating_sub(self.open_ms) < ANIM_MS
    }

    pub fn open_at(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        x: i32,
        y: i32,
        items: Vec<ContextItem>,
    ) {
        if items.is_empty() {
            self.close();
            return;
        }
        let mut max_w = 188i32;
        let mut total_h = MENU_PAD_Y * 2;
        for (idx, it) in items.iter().enumerate() {
            let lw = measure_text(it.label, FontStyle::Ui14).0;
            let sw = if it.shortcut.is_empty() {
                0
            } else {
                measure_text(it.shortcut, FontStyle::Ui12).0 + 18
            };
            max_w = max_w.max(lw + sw + 30);
            total_h += ITEM_H;
            if it.sep_after && idx + 1 < items.len() {
                total_h += SEP_H;
            }
        }
        let w = max_w.min(screen_w - 16);
        let h = total_h.min(screen_h - MENUBAR_H - 16);
        let px = x.clamp(8, (screen_w - w - 8).max(8));
        let py = y.clamp(MENUBAR_H + 4, (screen_h - h - 8).max(MENUBAR_H + 4));
        self.rect = Rect::new(px, py, w, h);
        self.items = items;
        self.open = true;
        self.open_ms = timer::uptime_ms();
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
        if !self.open {
            return;
        }
        let elapsed = timer::uptime_ms().saturating_sub(self.open_ms);
        let alpha = if elapsed >= ANIM_MS {
            255u8
        } else {
            ((elapsed * 200 / ANIM_MS) + 55).min(255) as u8
        };
        let r = self.rect;
        // Pop-in: the glass grows from 92 % to full size from its anchor corner.
        let grow = 236 + (alpha as i32 - 55) * 20 / 200;
        let gr = Rect::new(r.x, r.y, (r.w * grow / 256).max(8), (r.h * grow / 256).max(8));
        crate::glassui::panel(canvas, gr, 14, theme);

        let mut iy = r.y + MENU_PAD_Y;
        let last_idx = self.items.len().saturating_sub(1);
        for (idx, it) in self.items.iter().enumerate() {
            let row = Rect::new(r.x + 5, iy, r.w - 10, ITEM_H);
            let hovered = it.enabled && row.contains(mx, my);
            if hovered {
                let bg = if it.danger {
                    Color::rgb(220, 38, 38)
                } else {
                    theme.accent
                };
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 6, bg.mul_alpha(alpha));
            }
            let fg = if !it.enabled {
                theme.text_muted
            } else if hovered {
                Color::WHITE
            } else if it.danger {
                Color::rgb(248, 113, 113)
            } else {
                theme.text_primary
            }
            .mul_alpha(alpha);
            draw_text(canvas, row.x + 10, row.y + 5, it.label, FontStyle::Ui14, fg);

            if !it.shortcut.is_empty() {
                let sw = measure_text(it.shortcut, FontStyle::Ui12).0;
                let sc = if hovered {
                    Color::rgba(255, 255, 255, 220)
                } else {
                    theme.text_muted
                }
                .mul_alpha(alpha);
                draw_text(canvas, row.right() - sw - 8, row.y + 6, it.shortcut, FontStyle::Ui12, sc);
            }

            iy += ITEM_H;
            if it.sep_after && idx < last_idx {
                canvas.fill_rect_alpha(
                    r.x + 10,
                    iy + 3,
                    r.w - 20,
                    1,
                    theme.divider.mul_alpha(alpha),
                );
                iy += SEP_H;
            }
        }
    }

    pub fn on_mouse_down(&mut self, mx: i32, my: i32) -> (bool, ContextAction) {
        if !self.open {
            return (false, ContextAction::None);
        }
        if !self.rect.contains(mx, my) {
            self.close();
            return (false, ContextAction::None);
        }
        let mut iy = self.rect.y + MENU_PAD_Y;
        let last_idx = self.items.len().saturating_sub(1);
        for (idx, it) in self.items.iter().enumerate() {
            let row = Rect::new(self.rect.x + 5, iy, self.rect.w - 10, ITEM_H);
            if row.contains(mx, my) {
                let act = if it.enabled {
                    it.action
                } else {
                    ContextAction::None
                };
                self.close();
                return (true, act);
            }
            iy += ITEM_H;
            if it.sep_after && idx < last_idx {
                iy += SEP_H;
            }
        }
        (true, ContextAction::None)
    }
}

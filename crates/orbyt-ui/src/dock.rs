use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_launchpad_icon, draw_trash_icon};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::persist;

use crate::apps::AppId;
use crate::i18n;
use crate::prefs;
use crate::theme::Theme;

pub const DOCK_H: i32 = 68;
const ICON_SIZE: i32 = 48;
const ICON_GAP: i32 = 10;
const DIVIDER_W: i32 = 14;
const PAD_X: i32 = 14;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DockItem {
    Launchpad,
    App(AppId),
    Trash,
}

/// Apps fijadas por defecto (antes de que el usuario cambie el Dock).
const DEFAULT_PINNED: [DockItem; 9] = [
    DockItem::App(AppId::Explorer),
    DockItem::Launchpad,
    DockItem::App(AppId::Browser),
    DockItem::App(AppId::Terminal),
    DockItem::App(AppId::Notes),
    DockItem::App(AppId::Calendar),
    DockItem::App(AppId::Tasks),
    DockItem::App(AppId::PhoneMirror),
    DockItem::App(AppId::Settings),
];

// ───────────────────────────── Apps fijadas (persistentes) ─────────────────────────────

/// Fijados del Dock: `/Users/orbyt` persiste entre reinicios.
const PINS_PATH: &str = "/Users/orbyt/.dock_pins";

/// `None` = aún no leído del disco.
static PINS: SpinLock<Option<Vec<DockItem>>> = SpinLock::new(None);

fn item_key(item: DockItem) -> String {
    match item {
        DockItem::Launchpad => String::from("launchpad"),
        DockItem::Trash => String::from("trash"),
        DockItem::App(AppId::Orp(slot)) => format!("orp:{}", slot),
        DockItem::App(app) => String::from(app.process_name()),
    }
}

fn item_from_key(key: &str) -> Option<DockItem> {
    match key {
        "launchpad" => return Some(DockItem::Launchpad),
        "trash" => return None,
        _ => {}
    }
    if let Some(n) = key.strip_prefix("orp:") {
        return n.parse::<u32>().ok().map(|s| DockItem::App(AppId::Orp(s)));
    }
    AppId::ALL.iter().copied().find(|a| a.process_name() == key).map(DockItem::App)
}

fn load_pins() -> Vec<DockItem> {
    let Ok(txt) = fs::read_to_string(PINS_PATH) else {
        return DEFAULT_PINNED.to_vec();
    };
    let mut out: Vec<DockItem> = Vec::new();
    for line in txt.lines() {
        if let Some(it) = item_from_key(line.trim()) {
            if !out.contains(&it) {
                out.push(it);
            }
        }
    }
    // El Launchpad no se puede quitar del Dock.
    if !out.contains(&DockItem::Launchpad) {
        out.insert(0, DockItem::Launchpad);
    }
    out
}

fn with_pins<R>(f: impl FnOnce(&mut Vec<DockItem>) -> R) -> R {
    let mut g = PINS.lock();
    if g.is_none() {
        *g = Some(load_pins());
    }
    f(g.as_mut().unwrap())
}

fn save_pins(list: &[DockItem]) {
    let mut out = String::new();
    for &it in list {
        out.push_str(&item_key(it));
        out.push('\n');
    }
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(PINS_PATH, out.as_bytes());
    persist::mark_dirty();
}

/// Vuelve a leer los fijados del disco (llamar tras restaurar `/Users/orbyt` en el arranque).
pub fn reload_pins() {
    *PINS.lock() = Some(load_pins());
}

/// Fijados visibles ahora mismo (sin las apps desinstaladas).
fn visible_pins() -> Vec<DockItem> {
    with_pins(|l| {
        l.iter()
            .copied()
            .filter(|it| match it {
                DockItem::App(a) => a.is_available(),
                _ => true,
            })
            .collect()
    })
}

pub fn is_pinned(app: AppId) -> bool {
    with_pins(|l| l.contains(&DockItem::App(app)))
}

/// Fija la app en la posición `visible_idx` de los fijados visibles (o la mueve allí si ya estaba).
pub fn pin_at(app: AppId, visible_idx: usize) {
    let target = DockItem::App(app);
    let vis = visible_pins();
    // Elemento visible delante del cual insertar (sin contar la propia app si se está moviendo).
    let before: Option<DockItem> = vis.iter().copied().filter(|&it| it != target).nth({
        let own = vis.iter().position(|&it| it == target);
        match own {
            Some(p) if p < visible_idx => visible_idx - 1,
            _ => visible_idx,
        }
    });
    with_pins(|l| {
        l.retain(|&it| it != target);
        let pos = before.and_then(|b| l.iter().position(|&it| it == b)).unwrap_or(l.len());
        l.insert(pos, target);
        save_pins(l);
    });
}

/// Quita la app del Dock (sin desinstalarla). Devuelve true si estaba fijada.
pub fn unpin(app: AppId) -> bool {
    with_pins(|l| {
        let before = l.len();
        l.retain(|&it| it != DockItem::App(app));
        let changed = l.len() != before;
        if changed {
            save_pins(l);
        }
        changed
    })
}

enum DockSlot {
    Item { item: DockItem, x_off: i32 },
    Divider { x_off: i32 },
}

pub struct Dock;

impl Dock {
    fn layout(running_apps: &[AppId]) -> (Vec<DockSlot>, i32) {
        let mut slots = Vec::with_capacity(14);
        let mut x = PAD_X;

        // Las apps desinstaladas desaparecen del Dock.
        let pinned = visible_pins();
        for (i, &item) in pinned.iter().enumerate() {
            slots.push(DockSlot::Item { item, x_off: x });
            x += ICON_SIZE;
            if i + 1 < pinned.len() {
                x += ICON_GAP;
            }
        }

        let extras: Vec<AppId> = running_apps
            .iter()
            .copied()
            .filter(|&a| !pinned.contains(&DockItem::App(a)))
            .collect();

        if !extras.is_empty() {
            x += 8;
            slots.push(DockSlot::Divider { x_off: x + 4 });
            x += DIVIDER_W;
            for (i, &app) in extras.iter().enumerate() {
                slots.push(DockSlot::Item {
                    item: DockItem::App(app),
                    x_off: x,
                });
                x += ICON_SIZE;
                if i + 1 < extras.len() {
                    x += ICON_GAP;
                }
            }
        }

        // Trash always lives at the far end, after its own divider (macOS style)
        x += 8;
        slots.push(DockSlot::Divider { x_off: x + 4 });
        x += DIVIDER_W;
        slots.push(DockSlot::Item {
            item: DockItem::Trash,
            x_off: x,
        });
        x += ICON_SIZE;

        (slots, x + PAD_X)
    }

    pub fn bounds(screen_w: usize, screen_h: usize, running_apps: &[AppId]) -> Rect {
        let (_, w) = Self::layout(running_apps);
        let x = (screen_w as i32 - w) / 2;
        let y = screen_h as i32 - DOCK_H - 10;
        Rect::new(x, y, w, DOCK_H)
    }

    pub fn icon_center(screen_w: usize, screen_h: usize, app: AppId, running_apps: &[AppId]) -> (i32, i32) {
        let (slots, w) = Self::layout(running_apps);
        let dx = (screen_w as i32 - w) / 2;
        let dy = screen_h as i32 - DOCK_H - 10;
        for slot in &slots {
            if let DockSlot::Item { item: DockItem::App(id), x_off } = slot {
                if *id == app {
                    return (dx + *x_off + ICON_SIZE / 2, dy + DOCK_H / 2);
                }
            }
        }
        (screen_w as i32 / 2, dy + DOCK_H / 2)
    }

    pub fn hovered_item(
        screen_w: usize,
        screen_h: usize,
        mx: i32,
        my: i32,
        running_apps: &[AppId],
    ) -> Option<(usize, DockItem, i32)> {
        let (slots, w) = Self::layout(running_apps);
        let r = Rect::new((screen_w as i32 - w) / 2, screen_h as i32 - DOCK_H - 10, w, DOCK_H);
        if !r.contains(mx, my) {
            return None;
        }
        for (idx, slot) in slots.iter().enumerate() {
            if let DockSlot::Item { item, x_off } = slot {
                let ix = r.x + *x_off;
                if mx >= ix - 4 && mx < ix + ICON_SIZE + 4 {
                    return Some((idx, *item, ix));
                }
            }
        }
        None
    }

    pub fn render(
        canvas: &mut Canvas,
        theme: &Theme,
        mx: i32,
        my: i32,
        running_apps: &[AppId],
    ) {
        let (slots, w) = Self::layout(running_apps);
        let r = Rect::new(
            (canvas.width as i32 - w) / 2,
            canvas.height as i32 - DOCK_H - 10,
            w,
            DOCK_H,
        );

        draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 20, 16, 75);
        canvas.blur_rect_fast(r.x, r.y, r.w, r.h);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 20, theme.dock_tint);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 20, theme.dock_border);

        let hovered = Self::hovered_item(canvas.width, canvas.height, mx, my, running_apps);

        for (i, slot) in slots.iter().enumerate() {
            match *slot {
                DockSlot::Divider { x_off } => {
                    canvas.fill_rect(r.x + x_off, r.y + 14, 1, DOCK_H - 28, theme.divider);
                }
                DockSlot::Item { item, x_off } => {
                    let ix = r.x + x_off;
                    let is_hov = hovered.map(|(hi, _, _)| hi == i).unwrap_or(false);
                    let lift = if is_hov { 4 } else { 0 };
                    let iy = r.y + 7 - lift;

                    match item {
                        DockItem::Launchpad => draw_launchpad_icon(canvas, ix, iy),
                        DockItem::Trash => draw_trash_icon(canvas, ix, iy, fs::trash_count() > 0),
                        DockItem::App(app) => {
                            if let AppId::Orp(slot) = app {
                                crate::orp::draw_installed_icon(canvas, slot, ix, iy, 48);
                            } else {
                                draw_app_icon(canvas, ix, iy, app.icon());
                            }
                            if running_apps.contains(&app) {
                                fill_circle_aa(
                                    canvas,
                                    ix + ICON_SIZE / 2,
                                    r.y + DOCK_H - 6,
                                    2,
                                    theme.text_primary.with_alpha(220),
                                );
                            }
                        }
                    }

                    if is_hov {
                        let label = match item {
                            DockItem::Launchpad => alloc::string::String::from("Launchpad"),
                            DockItem::Trash => alloc::string::String::from(i18n::tr(prefs::language(), "Papelera", "Trash", "Paperera")),
                            DockItem::App(app) => app.title_string(prefs::language()),
                        };
                        let (tw, lh) = measure_text(&label, FontStyle::Ui12);
                        let tip_w = tw + 16;
                        let tip_h = lh + 8;
                        let tip_x = ix + (ICON_SIZE - tip_w) / 2;
                        let tip_y = r.y - tip_h - 8;
                        fill_rounded_rect(canvas, tip_x, tip_y, tip_w, tip_h, 7, theme.menu_bg);
                        stroke_rounded_rect(canvas, tip_x, tip_y, tip_w, tip_h, 7, theme.window_border);
                        draw_text(
                            canvas,
                            tip_x + 8,
                            tip_y + 4,
                            &label,
                            FontStyle::Ui12,
                            theme.text_primary,
                        );
                    }
                }
            }
        }
    }

    /// True si (mx, my) cae dentro del Dock.
    pub fn contains(screen_w: usize, screen_h: usize, mx: i32, my: i32, running_apps: &[AppId]) -> bool {
        // Margen extra por arriba: es más cómodo soltar un icono "sobre" el Dock.
        let r = Self::bounds(screen_w, screen_h, running_apps);
        mx >= r.x - 24 && mx < r.right() + 24 && my >= r.y - 28 && my < r.bottom() + 10
    }

    /// Posición (entre los fijados visibles) donde caería un icono soltado en `mx`.
    pub fn insert_index(screen_w: usize, screen_h: usize, mx: i32, running_apps: &[AppId]) -> usize {
        let (slots, w) = Self::layout(running_apps);
        let dx = (screen_w as i32 - w) / 2;
        let _ = screen_h;
        let mut idx = 0;
        for slot in &slots {
            match slot {
                DockSlot::Divider { .. } => break,
                DockSlot::Item { x_off, .. } => {
                    if mx > dx + *x_off + ICON_SIZE / 2 {
                        idx += 1;
                    }
                }
            }
        }
        idx
    }

    /// True si (mx, my) está sobre el icono de la Papelera del Dock.
    pub fn is_over_trash(screen_w: usize, screen_h: usize, mx: i32, my: i32, running_apps: &[AppId]) -> bool {
        matches!(
            Self::hovered_item(screen_w, screen_h, mx, my, running_apps),
            Some((_, DockItem::Trash, _))
        )
    }

    pub fn on_mouse_down(
        screen_w: usize,
        screen_h: usize,
        mx: i32,
        my: i32,
        running_apps: &[AppId],
    ) -> Option<DockItem> {
        Self::hovered_item(screen_w, screen_h, mx, my, running_apps).map(|(_, item, _)| item)
    }
}

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon_64, draw_launchpad_icon, draw_trash_icon};
use orbyt_gfx::shapes::fill_circle_aa;
use orbyt_gfx::{Canvas, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::persist;

use crate::apps::AppId;
use crate::i18n;
use crate::prefs;
use crate::theme::Theme;

pub const DOCK_H: i32 = 70;
/// Magnification: how far it reaches (px) and how much an icon can grow (px).
const MAG_RADIUS: i32 = 150;
const MAG_EXTRA: i32 = 26;
const BOUNCE_MS: u64 = 1100;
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
const DEFAULT_PINNED: [DockItem; 13] = [
    DockItem::App(AppId::Explorer),
    DockItem::Launchpad,
    DockItem::App(AppId::Chromium),
    DockItem::App(AppId::Browser),
    DockItem::App(AppId::Messages),
    DockItem::App(AppId::RionAi),
    DockItem::App(AppId::DolphinStore),
    DockItem::App(AppId::Terminal),
    DockItem::App(AppId::Notes),
    DockItem::App(AppId::Calendar),
    DockItem::App(AppId::Tasks),
    DockItem::App(AppId::PhoneMirror),
    DockItem::App(AppId::Settings),
];

/// Line in the pins file meaning "Chromium was already offered": a Dock saved before Chromium
/// existed gets it once, and it stays removed if the user takes it out.
const CHROMIUM_OFFERED: &str = "#chromium";
/// The same for RionAI.
const RIONAI_OFFERED: &str = "#rionai";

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
    let offered = txt.lines().any(|l| l.trim() == CHROMIUM_OFFERED);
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
    if !txt.lines().any(|l| l.trim() == RIONAI_OFFERED) && !out.contains(&DockItem::App(AppId::RionAi)) {
        let at = out.iter().position(|&it| it == DockItem::App(AppId::Messages)).map_or(out.len(), |i| i + 1);
        out.insert(at, DockItem::App(AppId::RionAi));
    }
    if !offered && !out.contains(&DockItem::App(AppId::Chromium)) {
        let at = out.iter().position(|&it| it == DockItem::App(AppId::Settings)).unwrap_or(out.len());
        out.insert(at, DockItem::App(AppId::Chromium));
        save_pins(&out);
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
    for mark in [CHROMIUM_OFFERED, RIONAI_OFFERED] {
        out.push_str(mark);
        out.push('\n');
    }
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
        let now = orbyt_kernel::timer::uptime_ms();

        // ── Magnification: eased in/out over time, shaped by the distance to the cursor.
        let inside = mx >= r.x - 8 && mx < r.right() + 8 && my >= r.y - 6 && my < canvas.height as i32;
        let target = if inside && !crate::prefs::a11y().reduce_motion { 256 } else { 0 };
        let mag = step_mag(target, now);

        // Sizes and positions with magnification, anchored so the icon under the cursor
        // stays where it is and its neighbours are pushed aside.
        let n = slots.len();
        let mut size = alloc::vec![ICON_SIZE; n];
        let mut base_x = alloc::vec![0i32; n];
        for (i, slot) in slots.iter().enumerate() {
            match *slot {
                DockSlot::Item { x_off, .. } => {
                    base_x[i] = r.x + x_off;
                    if mag > 0 {
                        let c = r.x + x_off + ICON_SIZE / 2;
                        let d = (mx - c).abs();
                        if d < MAG_RADIUS {
                            // Smoothstep of (1 - d/R): a soft bell around the cursor.
                            let t = 256 - d * 256 / MAG_RADIUS;
                            let f = t * t * (768 - 2 * t) / 65536;
                            size[i] = ICON_SIZE + MAG_EXTRA * f / 256 * mag / 256;
                        }
                    }
                }
                DockSlot::Divider { x_off } => {
                    base_x[i] = r.x + x_off;
                    size[i] = 0;
                }
            }
        }
        // Lay out left to right with the grown sizes, then shift so the anchor matches.
        let mut new_x = alloc::vec![0i32; n];
        let mut x = r.x + PAD_X;
        let mut prev_end = r.x + PAD_X;
        for i in 0..n {
            let gap_before = if i == 0 { 0 } else { base_x[i] - (base_x[i - 1] + if size_is_icon(&slots[i - 1]) { ICON_SIZE } else { 0 }) };
            x = if i == 0 { r.x + PAD_X } else { prev_end + gap_before };
            new_x[i] = x;
            prev_end = x + size[i];
        }
        let _ = x;
        let mut anchor_shift = 0;
        if mag > 0 {
            // The anchor is the cursor's relative position inside the base row.
            let base_w = w - 2 * PAD_X;
            let new_w = prev_end - (r.x + PAD_X);
            let rel = (mx - (r.x + PAD_X)).clamp(0, (base_w).max(0));
            anchor_shift = -(new_w - base_w) * rel / base_w.max(1);
        }
        let grown_left = r.x + anchor_shift;
        let grown_w = prev_end - (r.x + PAD_X) + 2 * PAD_X;
        let glass_r = Rect::new(grown_left, r.y, grown_w, r.h);

        crate::glassui::bar(canvas, glass_r, 24, theme);

        let hovered = Self::hovered_item(canvas.width, canvas.height, mx, my, running_apps);

        for (i, slot) in slots.iter().enumerate() {
            let sx = new_x[i] + anchor_shift;
            match *slot {
                DockSlot::Divider { .. } => {
                    canvas.fill_rect(sx, r.y + 16, 1, DOCK_H - 32, theme.divider);
                }
                DockSlot::Item { item, .. } => {
                    let sz = size[i];
                    let mut iy = r.y + DOCK_H - 10 - sz;
                    if let DockItem::App(app) = item {
                        iy -= bounce_offset(app, now);
                    }
                    draw_item_icon(canvas, item, sx, iy, sz);

                    if let DockItem::App(app) = item {
                        if running_apps.contains(&app) {
                            fill_circle_aa(canvas, sx + sz / 2, r.y + DOCK_H - 5, 2, theme.text_primary.with_alpha(200));
                        }
                    }

                    let is_hov = hovered.map(|(hi, _, _)| hi == i).unwrap_or(false);
                    if is_hov {
                        let label = match item {
                            DockItem::Launchpad => alloc::string::String::from("Launchpad"),
                            DockItem::Trash => alloc::string::String::from(i18n::tr(prefs::language(), "Papelera", "Trash", "Paperera")),
                            DockItem::App(app) => app.title_string(prefs::language()),
                        };
                        let (tw, lh) = measure_text(&label, FontStyle::Ui12);
                        let tip_w = tw + 22;
                        let tip_h = lh + 12;
                        let tip_x = (sx + (sz - tip_w) / 2).clamp(8, (canvas.width as i32 - tip_w - 8).max(8));
                        let tip_y = iy - tip_h - 10;
                        crate::glassui::panel(canvas, Rect::new(tip_x, tip_y, tip_w, tip_h), tip_h / 2, theme);
                        draw_text(canvas, tip_x + 11, tip_y + 6, &label, FontStyle::Ui12, theme.text_primary);
                    }
                }
            }
        }
    }

    /// True while the Dock still has something moving (magnification easing, bounces).
    pub fn is_animating() -> bool {
        let now = orbyt_kernel::timer::uptime_ms();
        let m = MAG.load(Ordering::Relaxed);
        let t = MAG_TARGET.load(Ordering::Relaxed);
        m != t || BOUNCE.lock().iter().any(|&(_, s)| now.saturating_sub(s) < BOUNCE_MS)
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

// ───────────────────────────── Animation state ─────────────────────────────

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static MAG: AtomicU32 = AtomicU32::new(0);
static MAG_TARGET: AtomicU32 = AtomicU32::new(0);
static MAG_MS: AtomicU64 = AtomicU64::new(0);
static BOUNCE: SpinLock<Vec<(AppId, u64)>> = SpinLock::new(Vec::new());

/// Moves the magnification towards `target` (0..256) with an exponential ease (~120 ms).
fn step_mag(target: u32, now: u64) -> i32 {
    MAG_TARGET.store(target, Ordering::Relaxed);
    let last = MAG_MS.swap(now, Ordering::Relaxed);
    let dt = now.saturating_sub(last).min(100) as u32;
    let cur = MAG.load(Ordering::Relaxed);
    let next = if cur == target {
        cur
    } else {
        // Fraction of the remaining distance covered in dt ms (≈ 1 - e^(-dt/45)).
        let k = (dt * 256 / (dt + 45)).max(1);
        let diff = target as i32 - cur as i32;
        let step = diff * k as i32 / 256;
        let step = if step == 0 { diff.signum() } else { step };
        (cur as i32 + step).clamp(0, 256) as u32
    };
    MAG.store(next, Ordering::Relaxed);
    next as i32
}

/// Starts the launch bounce of a Dock icon.
pub fn bounce(app: AppId) {
    if crate::prefs::a11y().reduce_motion {
        return;
    }
    let now = orbyt_kernel::timer::uptime_ms();
    let mut b = BOUNCE.lock();
    b.retain(|&(a, s)| a != app && now.saturating_sub(s) < BOUNCE_MS);
    b.push((app, now));
}

/// Height (px) of the icon's bounce right now: two hops that get smaller.
fn bounce_offset(app: AppId, now: u64) -> i32 {
    let b = BOUNCE.lock();
    let Some(&(_, start)) = b.iter().find(|&&(a, _)| a == app) else { return 0 };
    let t = now.saturating_sub(start);
    if t >= BOUNCE_MS {
        return 0;
    }
    // Each hop is a parabola; the second is lower.
    let hop = BOUNCE_MS / 2;
    let (local, height) = if t < hop { (t, 22i64) } else { (t - hop, 11i64) };
    let x = local as i64 * 256 / hop as i64; // 0..256
    (height * 4 * x * (256 - x) / 65536) as i32
}

fn size_is_icon(s: &DockSlot) -> bool {
    matches!(s, DockSlot::Item { .. })
}

// ───────────────────────────── Icon cache (RGBA, for smooth scaling) ─────────────────────────────

static ICONS: SpinLock<Vec<(String, i32, Vec<u8>)>> = SpinLock::new(Vec::new());

/// Whether the Trash has items, recomputed only when the filesystem changed
/// (it used to list the Trash folder on every frame).
pub fn trash_full() -> bool {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static GEN: AtomicU64 = AtomicU64::new(0);
    static FULL: AtomicBool = AtomicBool::new(false);
    let g = fs::generation();
    if GEN.load(Ordering::Acquire) != g {
        FULL.store(fs::trash_count() > 0, Ordering::Release);
        GEN.store(g, Ordering::Release);
    }
    FULL.load(Ordering::Acquire)
}

fn draw_item_icon(canvas: &mut Canvas, item: DockItem, x: i32, y: i32, size: i32) {
    let full = matches!(item, DockItem::Trash) && trash_full();
    let key = match item {
        _ if full => String::from("trash-full"),
        // The Calendar shows today's date: a new day is a new icon.
        DockItem::App(AppId::Calendar) => format!("{}:{}", item_key(item), orbyt_gfx::icons::calendar_stamp()),
        _ => item_key(item),
    };
    let mut cache = ICONS.lock();
    if !cache.iter().any(|(k, _, _)| *k == key) {
        let (src, rgba) = match item {
            DockItem::Launchpad => (48, orbyt_gfx::glass::render_to_rgba(48, 48, |c| draw_launchpad_icon(c, 0, 0))),
            DockItem::Trash => (48, orbyt_gfx::glass::render_to_rgba(48, 48, |c| draw_trash_icon(c, 0, 0, full))),
            DockItem::App(AppId::Orp(slot)) => {
                (64, orbyt_gfx::glass::render_to_rgba(64, 64, |c| crate::orp::draw_installed_icon(c, slot, 0, 0, 64)))
            }
            DockItem::App(app) => (64, orbyt_gfx::glass::render_to_rgba(64, 64, |c| draw_app_icon_64(c, 0, 0, app.icon()))),
        };
        if cache.len() > 48 {
            cache.remove(0);
        }
        cache.push((key.clone(), src, rgba));
    }
    if let Some((_, src, rgba)) = cache.iter().find(|(k, _, _)| *k == key) {
        canvas.blit_rgba_smooth(x, y, size, size, *src, *src, rgba, 255);
    }
}

/// Forget cached icons (an app was installed/updated).
pub fn clear_icon_cache() {
    ICONS.lock().clear();
}

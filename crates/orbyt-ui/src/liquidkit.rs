//! LiquidKit: the Liquid Glass building blocks of OrbytOS (Tahoe style), shared by the
//! system apps and the OrbytScript apps.
//!
//! The main piece is [`select`]: the highlight of the selected item in a sidebar, a tab
//! bar, a list or a grid. Apps call it where they used to paint a flat accent rectangle;
//! LiquidKit remembers where the highlight was and, when the selection changes, slides
//! it to the new item as a drop of glass: it stretches along the way, overshoots a little
//! and settles, turning from a clear lens into the solid selection colour. The app keeps
//! drawing frames while a slide is running ([`animating_here`]).
//!
//! Highlights are kept per thread (every app draws in a thread of its own) and per group
//! name, so two windows of the same app do not share them.

use alloc::vec::Vec;
use orbyt_gfx::glass::{self, Glass};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;

use crate::prefs::{self, PowerMode};
use crate::theme::{Theme, ThemeMode};

/// How long a slide lasts.
pub const SLIDE_MS: u64 = 520;

#[derive(Clone, Copy)]
struct Highlight {
    group: u64,
    thread: u32,
    /// What is selected (an id the app chooses: index, hash of a name…).
    item: u64,
    /// Rect the slide started from, and when (0 = at rest).
    from: Rect,
    start_ms: u64,
    /// Last rect drawn (a new slide starts from there if one is interrupted).
    last: Rect,
    /// Last frame it was drawn (stale entries are recycled).
    seen_ms: u64,
}

static HIGHLIGHTS: SpinLock<Vec<Highlight>> = SpinLock::new(Vec::new());
const MAX_HIGHLIGHTS: usize = 96;

/// FNV-1a hash of a string: a stable id for [`select`] groups and items.
pub fn id_of(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether animations may run (Reduce Motion and Power Saver turn them off).
pub fn motion_allowed() -> bool {
    !prefs::a11y().reduce_motion && prefs::power_mode() != PowerMode::PowerSaver
}

/// Whether glass may be drawn as glass (Reduce Transparency and Power Saver make it solid).
pub fn glass_allowed() -> bool {
    crate::widgets::blur_allowed()
}

/// Whether a highlight drawn by this thread is still sliding: its app keeps redrawing.
pub fn animating_here() -> bool {
    let tid = orbyt_kernel::thread::current_id();
    let now = orbyt_kernel::timer::uptime_ms();
    let sliding = HIGHLIGHTS
        .lock()
        .iter()
        .any(|h| h.thread == tid && h.start_ms != 0 && now.saturating_sub(h.start_ms) < SLIDE_MS + 30);
    sliding || crate::widgets::seg_animating_here()
}

/// Back-out easing: reaches 1 a bit early, overshoots slightly and settles.
fn ease_back_out(p: f32) -> f32 {
    let c1 = 0.95f32;
    let c3 = c1 + 1.0;
    let q = p - 1.0;
    1.0 + c3 * q * q * q + c1 * q * q
}

/// sin(πp) for p in 0..1 (Bhaskara's approximation: plenty for motion).
fn bump(p: f32) -> f32 {
    let x = p.clamp(0.0, 1.0) * core::f32::consts::PI;
    let pi = core::f32::consts::PI;
    16.0 * x * (pi - x) / (5.0 * pi * pi - 4.0 * x * (pi - x))
}

fn lerp_i(a: i32, b: i32, t: f32) -> i32 {
    a + ((b - a) as f32 * t) as i32
}

/// Where the highlight of `group` is drawn this frame, and how far into its slide it is
/// (`None` when at rest).
fn place(group: u64, item: u64, target: Rect) -> (Rect, Option<f32>) {
    let tid = orbyt_kernel::thread::current_id();
    let now = orbyt_kernel::timer::uptime_ms();
    let motion = motion_allowed();
    let mut hs = HIGHLIGHTS.lock();
    let idx = match hs.iter().position(|h| h.group == group && h.thread == tid) {
        Some(i) => i,
        None => {
            if hs.len() >= MAX_HIGHLIGHTS {
                // Recycle the one drawn longest ago.
                if let Some(old) = hs.iter().enumerate().min_by_key(|(_, h)| h.seen_ms).map(|(i, _)| i) {
                    hs.remove(old);
                }
            }
            hs.push(Highlight { group, thread: tid, item, from: target, start_ms: 0, last: target, seen_ms: now });
            hs.len() - 1
        }
    };
    let h = &mut hs[idx];
    // Not drawn for a while (the view was hidden): appear in place instead of sliding in.
    let stale = now.saturating_sub(h.seen_ms) > 1500;
    h.seen_ms = now;
    if h.item != item {
        h.item = item;
        if motion && !stale {
            h.from = h.last;
            h.start_ms = now.max(1);
        } else {
            h.start_ms = 0;
        }
    }
    if h.start_ms == 0 {
        // Same item: follow the app's layout (scrolling, resizing) without lag.
        h.last = target;
        return (target, None);
    }
    let t = now.saturating_sub(h.start_ms);
    if t >= SLIDE_MS {
        h.start_ms = 0;
        h.last = target;
        return (target, None);
    }
    let p = t as f32 / SLIDE_MS as f32;
    let e = ease_back_out(p);
    let from = h.from;
    let r = Rect::new(
        lerp_i(from.x, target.x, e),
        lerp_i(from.y, target.y, e),
        lerp_i(from.w, target.w, e.min(1.0)).max(4),
        lerp_i(from.h, target.h, e.min(1.0)).max(4),
    );
    h.last = r;

    // Liquid stretch along the direction of travel, a little squash across it.
    let (dx, dy) = ((target.x - from.x).abs(), (target.y - from.y).abs());
    let w = bump(p);
    let out = if dy >= dx {
        let grow = ((dy.min(target.h * 3) as f32) * 0.28 * w) as i32;
        let pinch = ((r.w as f32) * 0.035 * w) as i32;
        Rect::new(r.x + pinch, r.y - grow / 2, r.w - pinch * 2, r.h + grow)
    } else {
        let grow = ((dx.min(target.w * 3) as f32) * 0.28 * w) as i32;
        let pinch = ((r.h as f32) * 0.08 * w) as i32;
        Rect::new(r.x - grow / 2, r.y + pinch, r.w + grow, r.h - pinch * 2)
    };
    (out, Some(p))
}

/// Draws the selection highlight of `group` for `item`, whose resting place is `r`,
/// in `color` (what the app used to fill the selected row with). Slides there as Liquid
/// Glass when the selected item changes.
pub fn select(canvas: &mut Canvas, group: &str, item: u64, r: Rect, radius: i32, color: Color) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let (pr, progress) = place(id_of(group), item, r);
    let radius = radius.min(pr.h / 2).min(pr.w / 2).max(0);
    glass::set_enabled(glass_allowed());
    match progress {
        None => {
            // At rest: the app's own colour, with the glass rim and sheen on top.
            if color.a >= 200 || !glass::enabled() {
                orbyt_gfx::shapes::fill_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, radius, color);
                if pr.w > radius * 2 + 4 {
                    canvas.fill_rect(pr.x + radius, pr.y + 1, pr.w - radius * 2, 1, Color::rgba(255, 255, 255, 60));
                }
            } else {
                let g = Glass::clear(radius).with_tint(color);
                glass::liquid_glass(canvas, pr, &g);
            }
        }
        Some(p) => {
            // Moving: a clear lens that fills with colour as it arrives.
            let lens = bump(p);
            let a_move = color.a.min(110);
            let a = (color.a as f32 + (a_move as f32 - color.a as f32) * lens) as u8;
            let a = if p > 0.8 { a.max((color.a as f32 * ((p - 0.8) / 0.2)) as u8) } else { a };
            glass::soft_shadow(canvas, pr, radius, 2, 6, (40.0 * lens) as u8);
            let g = Glass::clear(radius).with_tint(color.with_alpha(a));
            glass::liquid_glass(canvas, pr, &g);
        }
    }
}

/// Like [`select`] with the accent colour of `theme` (the usual sidebar highlight).
pub fn select_accent(canvas: &mut Canvas, group: &str, item: u64, r: Rect, radius: i32, theme: &Theme) {
    select(canvas, group, item, r, radius, theme.accent);
}

/// A Liquid Glass panel (cards, popovers, floating bars): blur, refraction and rim.
pub fn panel(canvas: &mut Canvas, r: Rect, radius: i32, theme: &Theme) {
    crate::glassui::panel(canvas, r, radius, theme);
}

/// A clear glass capsule (buttons and controls floating over content).
pub fn capsule(canvas: &mut Canvas, r: Rect, theme: &Theme) {
    glass::set_enabled(glass_allowed());
    let dark = theme.mode == ThemeMode::Dark;
    let tint = if dark { Color::rgba(40, 42, 52, 120) } else { Color::rgba(255, 255, 255, 110) };
    glass::glass_shadow(canvas, r, r.h / 2, if dark { 70 } else { 36 });
    glass::liquid_glass(canvas, r, &Glass::clear(r.h / 2).with_tint(tint));
}

/// A tinted glass surface of any colour and radius.
pub fn tinted(canvas: &mut Canvas, r: Rect, radius: i32, tint: Color) {
    glass::set_enabled(glass_allowed());
    glass::liquid_glass(canvas, r, &Glass::clear(radius).with_tint(tint));
}

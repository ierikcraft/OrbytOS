//! Liquid Glass surfaces for the shell (menus, panels, Dock, popovers), on top of
//! `orbyt_gfx::glass`. Honours Accesibilidad → Reducir transparencia and the power saver.

use orbyt_gfx::glass::{self, Glass};
use orbyt_gfx::{Canvas, Color, Rect};

use crate::theme::{Theme, ThemeMode};

fn sync_enabled() {
    glass::set_enabled(crate::widgets::blur_allowed());
}

/// Frosted glass panel with its shadow: menus, Control Center, Spotlight, popovers.
pub fn panel(canvas: &mut Canvas, r: Rect, radius: i32, theme: &Theme) {
    sync_enabled();
    let dark = theme.mode == ThemeMode::Dark;
    glass::glass_shadow(canvas, r, radius, if dark { 150 } else { 110 });
    glass::liquid_glass(canvas, r, &Glass::menu(dark, radius));
}

/// Glass bar (Dock, floating toolbars): more see-through, stronger lensing.
pub fn bar(canvas: &mut Canvas, r: Rect, radius: i32, theme: &Theme) {
    sync_enabled();
    let dark = theme.mode == ThemeMode::Dark;
    glass::glass_shadow(canvas, r, radius, if dark { 140 } else { 90 });
    glass::liquid_glass(canvas, r, &Glass::bar(dark, radius));
}

/// Small clear glass capsule (buttons, pills, the lock-screen field), no shadow.
pub fn pill(canvas: &mut Canvas, r: Rect, radius: i32, theme: &Theme) {
    sync_enabled();
    let g = if theme.mode == ThemeMode::Dark {
        Glass::clear(radius).with_tint(Color::rgba(20, 22, 30, 60))
    } else {
        Glass::clear(radius)
    };
    glass::liquid_glass(canvas, r, &g);
}

/// Window shadow (wide and soft).
pub fn window_shadow(canvas: &mut Canvas, r: Rect, radius: i32, focused: bool) {
    glass::window_shadow(canvas, r, radius, focused);
}

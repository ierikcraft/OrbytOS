//! A window of a Linux program: shows what Soli's display server (Wayland) composed for
//! one toplevel and passes the mouse and keyboard back to the program.

use alloc::vec::Vec;
use core::cell::Cell;
use orbyt_gfx::font::{draw_text, FontStyle};
use orbyt_gfx::{Canvas, Color, PixelFormat, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::KeyEvent;
use soli::wl::{self, Input};

use crate::apps::AppAction;
use crate::theme::Theme;

/// Linux windows the user closed (never opened again, even if the program keeps them).
static DISMISSED: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());

pub fn dismissed(win: u32) -> bool {
    DISMISSED.lock().contains(&win)
}

/// Draws the program's current image straight from Soli into `rect`, only inside `part`
/// (screen coordinates). False if there is no image yet.
pub fn draw(canvas: &mut Canvas, win: u32, rect: Rect, part: Rect) -> bool {
    let fmt = canvas.format;
    let clip = part.intersect(rect).intersect(Rect::new(0, 0, canvas.width as i32, canvas.height as i32));
    if clip.is_empty() {
        return true;
    }
    let width = canvas.width;
    let t0 = orbyt_kernel::timer::uptime_ms();
    loop {
        let done = wl::with_window(win, |w| {
            if w.pixels.len() < (w.w * w.h) as usize || w.w == 0 {
                return false;
            }
            let x1 = clip.right().min(rect.x + w.w as i32);
            let y1 = clip.bottom().min(rect.y + w.h as i32);
            if clip.x >= x1 {
                return true;
            }
            for y in clip.y..y1 {
                let at = (y - rect.y) as usize * w.w as usize;
                let src = &w.pixels[at + (clip.x - rect.x) as usize..at + (x1 - rect.x) as usize];
                let to = y as usize * width;
                let dst = &mut canvas.pixels[to + clip.x as usize..to + x1 as usize];
                if fmt == PixelFormat::Bgrx {
                    dst.copy_from_slice(src);
                } else {
                    for (d, p) in dst.iter_mut().zip(src) {
                        *d = Color::rgb((p >> 16) as u8, (p >> 8) as u8, *p as u8).to_pixel(fmt);
                    }
                }
            }
            true
        });
        match done {
            Some(true) => return true,
            None => return false,
            // Soli is drawing on it: that takes a moment.
            Some(false) if orbyt_kernel::timer::uptime_ms() < t0 + 8 => core::hint::spin_loop(),
            Some(false) => return false,
        }
    }
}

pub struct LinuxWinApp {
    pub win: u32,
    /// Last image shown.
    pub serial: u64,
    /// Size of the program's image.
    pub img: (u32, u32),
    /// Size last asked of the program.
    pub asked: (u32, u32),
    origin: Cell<(i32, i32)>,
    pressed: bool,
}

impl LinuxWinApp {
    pub fn new(win: u32, w: u32, h: u32) -> Self {
        Self { win, serial: 0, img: (w, h), asked: (w, h), origin: Cell::new((0, 0)), pressed: false }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.origin.set((rect.x, rect.y));
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, Color::rgb(32, 32, 36));
        let fmt = canvas.format;
        let (cw, ch) = (canvas.width as i32, canvas.height as i32);
        let shown = wl::with_window(self.win, |w| {
            if w.pixels.is_empty() {
                return false;
            }
            let x0 = rect.x.max(0);
            let x1 = (rect.x + (w.w as i32).min(rect.w)).min(cw);
            let y0 = rect.y.max(0);
            let y1 = (rect.y + (w.h as i32).min(rect.h)).min(ch);
            for y in y0..y1 {
                let src = ((y - rect.y) as usize) * w.w as usize;
                let dst = y as usize * canvas.width;
                for x in x0..x1 {
                    let p = w.pixels[src + (x - rect.x) as usize];
                    canvas.pixels[dst + x as usize] = Color::rgb((p >> 16) as u8, (p >> 8) as u8, p as u8).to_pixel(fmt);
                }
            }
            true
        });
        if shown != Some(true) {
            draw_text(canvas, rect.x + 16, rect.y + 16, "Esperando la primera imagen del programa…", FontStyle::Ui12, theme.text_secondary);
        }
    }

    fn local(&self, mx: i32, my: i32) -> (i32, i32) {
        let (ox, oy) = self.origin.get();
        (mx - ox, my - oy)
    }

    pub fn on_hover(&mut self, mx: i32, my: i32) -> bool {
        let (x, y) = self.local(mx, my);
        wl::send(Input::Motion { win: self.win, x, y });
        false
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        let (x, y) = self.local(mx, my);
        wl::send(Input::Motion { win: self.win, x, y });
        wl::send(Input::Button { win: self.win, button: wl::BTN_LEFT, pressed: true });
        self.pressed = true;
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, _rect: Rect, mx: i32, my: i32) -> bool {
        let (x, y) = self.local(mx, my);
        wl::send(Input::Motion { win: self.win, x, y });
        false
    }

    pub fn on_mouse_up(&mut self) {
        if self.pressed {
            self.pressed = false;
            wl::send(Input::Button { win: self.win, button: wl::BTN_LEFT, pressed: false });
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        wl::send(Input::Key { win: self.win, key });
        AppAction::None
    }

    pub fn on_scroll(&mut self, mx: i32, my: i32, delta: i32) {
        // The wheel goes to the surface under the pointer: say where it is first.
        let (x, y) = self.local(mx, my);
        wl::send(Input::Motion { win: self.win, x, y });
        wl::send(Input::Scroll { win: self.win, dy: delta });
    }
}

impl Drop for LinuxWinApp {
    fn drop(&mut self) {
        DISMISSED.lock().push(self.win);
        wl::send(Input::Close { win: self.win });
    }
}

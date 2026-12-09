#![no_std]

extern crate alloc;

pub mod account;
pub mod apps;
pub mod clipboard;
pub mod cursor_overlay;
pub mod context_menu;
pub mod desktop_icons;
pub mod dock;
pub mod file_picker;
pub mod i18n;
pub mod javakit;
pub mod json;
pub mod javakit_rt;
pub mod launchpad;
pub mod media_c;
pub mod menubar;
pub mod nethw;
pub mod orbit_engines;
pub mod orbytscript;
pub mod orbytstyle;
pub mod orp;
pub mod prefs;
pub mod qjs;
pub mod qr;
pub mod rion;
pub mod rion_actions;
pub mod script_engine;
pub mod setup;
pub mod spotlight;
pub mod theme;
pub mod uninstall;
pub mod web;
pub mod wm;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_cursor, draw_orbyt_logo};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color};
use orbyt_kernel::boot_info::BootInfo;
use orbyt_kernel::io::hlt;
use orbyt_kernel::ps2::{self, KeyCode};
use orbyt_kernel::{fs, persist, power, rtc, serial_println, task, timer};

use crate::apps::{AppAction, AppContext, AppId};
use crate::desktop_icons::DesktopIcons;
use crate::dock::{Dock, DockItem};
use crate::launchpad::Launchpad;
use crate::menubar::{MenuAction, MenuBar};
use crate::rion::RionChat;
use crate::spotlight::Spotlight;
use crate::theme::{AccentColor, Theme, ThemeMode};
use crate::wm::WindowManager;

fn run_boot_splash(canvas: &mut Canvas, fb_ptr: *mut u32, fb_stride: usize) {
    let w = canvas.width as i32;
    let h = canvas.height as i32;
    let logo_cx = w / 2;
    let logo_cy = h / 2 - 42;
    let bar_w = 240;
    let bar_h = 6;
    let bar_x = (w - bar_w) / 2;
    let bar_y = h / 2 + 72;

    // Phase 1: Pure black Apple-style boot screen with smooth Orbyt logo fade-in
    for step in 0..12 {
        let alpha = ((step * 255) / 11).min(255) as u8;
        canvas.clear(Color::BLACK);
        draw_orbyt_logo(canvas, logo_cx, logo_cy, 144, Color::WHITE.with_alpha(alpha));
        unsafe { canvas.present_to_framebuffer(fb_ptr, fb_stride) };
        timer::sleep_ms(26);
    }

    // Phase 2: Sleek white Apple progress pill advancing from 0% to 100%
    let total_frames = 32;
    for frame in 0..=total_frames {
        let pct = match frame {
            0..=6 => frame * 4,
            7..=22 => 24 + (frame - 6) * 3,
            _ => 72 + ((frame - 22) * 28) / 10,
        }
        .min(100);

        canvas.clear(Color::BLACK);
        draw_orbyt_logo(canvas, logo_cx, logo_cy, 144, Color::WHITE);

        fill_rounded_rect(canvas, bar_x, bar_y, bar_w, bar_h, 3, Color::rgb(42, 42, 46));
        stroke_rounded_rect(canvas, bar_x, bar_y, bar_w, bar_h, 3, Color::rgb(68, 68, 74));
        let fill_w = ((bar_w * pct) / 100).max(6);
        fill_rounded_rect(canvas, bar_x, bar_y, fill_w, bar_h, 3, Color::rgb(245, 245, 248));

        unsafe { canvas.present_to_framebuffer(fb_ptr, fb_stride) };
        if frame == 14 {
            serial_println!("[BOOT_UI] Apple boot splash active");
        }
        timer::sleep_ms(if frame >= 14 { 42 } else { 28 });
    }
}

pub fn run(boot_info: &'static BootInfo) -> ! {
    let w = boot_info.framebuffer.width;
    let h = boot_info.framebuffer.height;
    let stride = boot_info.framebuffer.stride;
    let fmt = boot_info.framebuffer.pixel_format;
    let fb_ptr = boot_info.framebuffer.base as *mut u32;

    media_c::init();
    let mut canvas = Canvas::new(w, h, fmt);
    run_boot_splash(&mut canvas, fb_ptr, stride);

    let mut theme_mode = ThemeMode::Dark;
    let mut accent = AccentColor::Blue;
    let mut wallpaper_kind = WallpaperKind::ObsidianOrbit;
    let mut wallpaper_buf: Vec<u32> = render_wallpaper(w, h, wallpaper_kind, fmt);

    let mut restored_from_disk = false;
    if let Some(saved) = persist::load_state() {
        if saved.setup_done {
            fs::restore_user_tree(&saved.entries, &saved.trash_origins);
            uninstall::reload();
            dock::reload_pins();
            if let Some((tm, ac, wp)) = prefs::deserialize(&saved.prefs_blob) {
                theme_mode = tm;
                accent = ac;
                wallpaper_kind = wp;
                wallpaper_buf = render_wallpaper(w, h, wallpaper_kind, fmt);
            }
            if let Some(buf) = load_custom_wallpaper(w, h, fmt) {
                wallpaper_buf = buf;
            }
            orp::ensure_preinstalled_apps();
            orp::rescan_applications();
            orp::upgrade_official_apps();
            prefs::sync_system_files();
            restored_from_disk = true;
            serial_println!("[PERSIST] Restored saved state -> skipping Setup Assistant");
        }
    }

    if !restored_from_disk {
        // The IRQ cursor overlay also drives the Setup's pointer, so it keeps moving while
        // a blocking network request (OrbytAccount, RionAI) is running.
        cursor_overlay::init(fb_ptr, stride, w, h, fmt);
        setup::run_setup_assistant(
            &mut canvas,
            fb_ptr,
            stride,
            fmt,
            &mut theme_mode,
            &mut accent,
            &mut wallpaper_kind,
            &mut wallpaper_buf,
        );
        orp::ensure_preinstalled_apps();
        orp::rescan_applications();
        orp::upgrade_official_apps();
        prefs::sync_system_files();
        let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
        if persist::save_state(true, &blob).is_ok() {
            serial_println!("[PERSIST] Saved initial setup to disk");
        }
    }

    let mut menubar = MenuBar::new();
    let mut spotlight = Spotlight::new();
    let mut rion = RionChat::new();
    let mut context_menu = crate::context_menu::ContextMenu::new();
    let mut launchpad = Launchpad::new();
    let mut desktop_icons = DesktopIcons::new(w);
    if apps::dolphin::is_installed() {
        desktop_icons.add_app_shortcut(w, h, "Dolphin", AppId::Dolphin);
    }
    let mut wm = WindowManager::new();
    let mut locked = false;
    let mut lock_input = String::new();
    let mut lock_err = false;
    // Icono de app arrastrado desde el Dock o el Launchpad (soltarlo en la Papelera lo desinstala).
    let mut app_drag: Option<AppDrag> = None;
    let mut uninstall_prompt: Option<uninstall::UninstallPrompt> = None;

    let mut last_prefs_gen = prefs::generation();
    let mut last_fs_gen = fs::generation();
    let mut last_visual_sig = (theme_mode, accent, wallpaper_kind);
    let mut pending_save_at: Option<u64> = None;

    let mut ctx = AppContext {
        theme_mode,
        accent,
        wallpaper: wallpaper_kind,
        lang: prefs::language(),
        fb_width: w,
        fb_height: h,
        cursor_blink_on: true,
    };

    // Clean empty desktop on boot (zero apps opened automatically)
    let _ = &ctx;

    let (mut mx, mut my) = ps2::current_mouse_pos();
    let mut prev_left = false;
    let mut prev_right = false;
    let mut last_clock_min = rtc::read_datetime().minute;
    let mut last_clock_sec = rtc::read_datetime().second;
    let mut last_blink_state = true;
    let mut last_heartbeat_tick = timer::ticks();
    let mut last_activity_ms = timer::uptime_ms();

    // Render initial desktop frame and smoothly fade in from Setup transition
    {
        let theme = Theme::from_settings(theme_mode, accent);
        canvas.blit_full(&wallpaper_buf);
        desktop_icons.render(&mut canvas, &theme);
        wm.render(&mut canvas, &theme, &ctx, mx, my);
        let running = wm.running_apps();
        Dock::render(&mut canvas, &theme, mx, my, &running);
        menubar.render(&mut canvas, &theme, &wm.focused_app_title(), mx, my);
        rion.render_button(&mut canvas, &theme, mx, my);
        draw_cursor(&mut canvas, mx, my);

        let disp = prefs::snapshot();
        if disp.night_shift {
            canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(255, 138, 28, 34));
        }
        if disp.brightness < 100 {
            let dark_a = (((100 - disp.brightness) as u16 * 190) / 70).min(200) as u8;
            if dark_a > 0 {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, dark_a));
            }
        }

        let snap = canvas.pixels.clone();
        // The fade writes the framebuffer directly: keep the overlay cursor out of the way.
        cursor_overlay::suspend();
        for &black_alpha in &[210u8, 160, 110, 65, 25, 0] {
            canvas.blit_full(&snap);
            if black_alpha > 0 {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, black_alpha));
            }
            unsafe { canvas.present_to_framebuffer(fb_ptr, stride) };
            timer::sleep_ms(22);
        }
    }
    cursor_overlay::init(fb_ptr, stride, w, h, fmt);
    // Present once more so the overlay cursor replaces the one baked into the fade-in frame.
    let mut dirty = true;

    serial_println!("[OK] OrbytOS Desktop ready ({}x{})", w, h);
    orbyt_kernel::refresh_boot_log();

    let mut dhcp_retry_count: u8 = 0;
    let mut last_dhcp_retry_ms: u64 = 0;
    let mut last_pm_tick_ms: u64 = 0;
    let mut phone_fast_rect: Option<orbyt_gfx::Rect> = None;
    let mut last_disc_account: Option<u64> = account::continuity_account_tag();
    orbyt_kernel::net::phone_udp::set_discovery_account(last_disc_account);

    loop {
        let mut had_input = false;

        if prefs::is_network_allowed() && orbyt_kernel::net::is_ready() {
            let now_ms = timer::uptime_ms();
            if !orbyt_kernel::net::dhcp_acquired()
                && dhcp_retry_count < 3
                && orbyt_kernel::net::e1000::link_up()
            {
                let wait_gap = if dhcp_retry_count == 0 { 0 } else { 4000 };
                if dhcp_retry_count == 0 || now_ms.saturating_sub(last_dhcp_retry_ms) >= wait_gap {
                    dhcp_retry_count += 1;
                    last_dhcp_retry_ms = now_ms;
                    if let Some(cfg) = orbyt_kernel::net::dhcp_acquire(2500) {
                        serial_println!(
                            "[OK] DHCP (auto): IP {} / {} gw {} dns {}",
                            orbyt_kernel::net::format_ip(cfg.ip),
                            orbyt_kernel::net::format_ip(cfg.mask),
                            orbyt_kernel::net::format_ip(cfg.gateway),
                            orbyt_kernel::net::format_ip(cfg.dns),
                        );
                        orbyt_kernel::refresh_boot_log();
                        dirty = true;
                    }
                }
            }
            orbyt_kernel::net::poll_background();
            if orbyt_kernel::net::http_server::has_pending_requests()
                || orbyt_kernel::net::phone_udp::has_pending_work()
                || orbyt_kernel::net::phone_udp::discovery_has_update()
                || (wm.has_phone_mirror_open() && now_ms.saturating_sub(last_pm_tick_ms) >= 35)
            {
                last_pm_tick_ms = now_ms;
                match wm.tick_phone_mirror_fast() {
                    crate::apps::phone_mirror::MirrorTickResult::None => {}
                    crate::apps::phone_mirror::MirrorTickResult::FrameOnly(sr) => {
                        phone_fast_rect = Some(sr);
                    }
                    crate::apps::phone_mirror::MirrorTickResult::Full => {
                        dirty = true;
                    }
                }
            }
        }

        // 1. Drain PS/2 Mouse events
        while let Some(me) = ps2::pop_mouse() {
            had_input = true;
            mx = me.x;
            my = me.y;
            dirty = true;
            last_activity_ms = timer::uptime_ms();

            if locked {
                if me.left && !prev_left && !prefs::has_password() {
                    locked = false;
                    lock_input.clear();
                    lock_err = false;
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if let Some(prompt) = uninstall_prompt.as_ref() {
                if me.left && !prev_left {
                    match prompt.on_mouse_down(w, h, mx, my) {
                        uninstall::PromptResult::None => {}
                        uninstall::PromptResult::Close => uninstall_prompt = None,
                        uninstall::PromptResult::Confirm => {
                            let app = prompt.app;
                            uninstall_prompt = Some(run_uninstall(app, &mut wm, &mut desktop_icons));
                        }
                    }
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if me.scroll_x != 0 && !locked && !spotlight.open && launchpad.open {
                context_menu.close();
                launchpad.on_scroll_x(me.scroll_x);
            }
            if me.scroll != 0 && !locked && !spotlight.open {
                context_menu.close();
                if !launchpad.open && rion.on_scroll(w as i32, mx, my, me.scroll) {
                    // consumed by the RionAI panel
                } else if launchpad.open {
                    launchpad.on_scroll(me.scroll);
                } else {
                    wm.on_scroll(mx, my, me.scroll, &ctx);
                }
            }

            if me.right && !prev_right && !launchpad.open {
                menubar.close();
                spotlight.close();
                rion.close();
                let lang = ctx.lang;
                let items = {
                    let running = wm.running_apps();
                    if let Some(dock_item) = Dock::on_mouse_down(w, h, mx, my, &running) {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        match dock_item {
                            DockItem::App(id) => {
                                let mut v = alloc::vec![
                                    ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::DockOpen(id)),
                                ];
                                if dock::is_pinned(id) {
                                    v.push(ContextItem::new(tr(lang, "Quitar del Dock", "Remove from Dock", "Treu del Dock"), ContextAction::DockUnpin(id)));
                                } else {
                                    v.push(ContextItem::new(tr(lang, "Mantener en el Dock", "Keep in Dock", "Mantén al Dock"), ContextAction::DockPin(id)));
                                }
                                if wm.window_is_open(id) {
                                    v.push(
                                        ContextItem::new(tr(lang, "Cerrar", "Quit", "Tanca"), ContextAction::DockClose(id))
                                            .danger(),
                                    );
                                }
                                Some(v)
                            }
                            DockItem::Trash => Some(alloc::vec![
                                ContextItem::new(tr(lang, "Abrir Papelera", "Open Trash", "Obre Paperera"), ContextAction::RevealDesktopItem(usize::MAX)),
                            ]),
                            DockItem::Launchpad => Some(alloc::vec![
                                ContextItem::new(tr(lang, "Abrir Launchpad", "Open Launchpad", "Obre Launchpad"), ContextAction::OpenDesktopItem(usize::MAX)),
                            ]),
                        }
                    } else if let Some(win_items) = wm.build_context_menu(mx, my, lang) {
                        desktop_icons.clear_selection();
                        Some(win_items)
                    } else if let Some(idx) = desktop_icons.item_at(mx, my) {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        desktop_icons.select(Some(idx));
                        let mut v = alloc::vec![
                            ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::OpenDesktopItem(idx)),
                            ContextItem::new(tr(lang, "Copiar", "Copy", "Copia"), ContextAction::CopyDesktopItem(idx)).shortcut("Ctrl+C"),
                            ContextItem::new(tr(lang, "Mostrar en Explorer", "Reveal in Explorer", "Mostra a Explorer"), ContextAction::RevealDesktopItem(idx)),
                        ];
                        if desktop_icons.image_path(idx).is_some() {
                            v.push(ContextItem::new(tr(lang, "Usar como fondo de pantalla", "Set as Wallpaper", "Fes-la servir de fons"), ContextAction::WallpaperDesktopItem(idx)));
                        }
                        if desktop_icons.is_trashable(idx) {
                            v.push(
                                ContextItem::new(tr(lang, "Mover a Papelera", "Move to Trash", "Envia a la Paperera"), ContextAction::TrashDesktopItem(idx))
                                    .danger(),
                            );
                        }
                        Some(v)
                    } else {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        desktop_icons.clear_selection();
                        Some(alloc::vec![
                            ContextItem::new(tr(lang, "Nueva carpeta", "New Folder", "Nova carpeta"), ContextAction::NewDesktopFolder),
                            ContextItem::new(tr(lang, "Nuevo Post-it", "New Post-it", "Nou Post-it"), ContextAction::NewPostIt),
                            ContextItem::new(tr(lang, "Pegar", "Paste", "Enganxa"), ContextAction::DesktopPaste)
                                .shortcut("Ctrl+V")
                                .enabled(crate::clipboard::has_file())
                                .sep(),
                            ContextItem::new(tr(lang, "Ordenar iconos", "Clean Up Icons", "Ordena icones"), ContextAction::OrganizeDesktop),
                            ContextItem::new(tr(lang, "Cambiar fondo...", "Change Wallpaper...", "Canvia el fons..."), ContextAction::OpenWallpaperSettings).sep(),
                            ContextItem::new(tr(lang, "Abrir Terminal", "Open Terminal", "Obre Terminal"), ContextAction::OpenTerminal),
                            ContextItem::new(tr(lang, "Ajustes del Sistema", "System Settings", "Configuració del Sistema"), ContextAction::OpenSettings),
                        ])
                    }
                };
                if let Some(items) = items {
                    context_menu.open_at(w as i32, h as i32, mx, my, items);
                }
            }

            if me.left && !prev_left {
                let mut action = AppAction::None;
                let mut cm_consumed = false;
                if context_menu.open {
                    let (hit, cm_act) = context_menu.on_mouse_down(mx, my);
                    if hit {
                        cm_consumed = true;
                        action = dispatch_context_menu(
                            cm_act,
                            w,
                            h,
                            &mut wm,
                            &mut desktop_icons,
                            &ctx,
                        );
                    }
                }

                if !cm_consumed {
                    // Priority: RionAI -> Spotlight -> Launchpad -> MenuBar -> Dock -> WindowManager -> DesktopIcons
                    let rion_handled = !launchpad.open && rion.on_mouse_down(w as i32, mx, my);
                    if rion_handled && rion.open {
                        menubar.close();
                        spotlight.close();
                    }
                    let (sp_handled, sp_act) = if rion_handled {
                        (true, AppAction::None)
                    } else {
                        spotlight.on_mouse_down(w, h, mx, my, theme_mode)
                    };
                    if sp_handled {
                        action = sp_act;
                    } else {
                        let (lp_handled, lp_act) = if let Some(app) = launchpad.app_at(w, mx, my) {
                            // Se abre al soltar sin moverse; si se arrastra, puede ir a la Papelera.
                            app_drag = Some(AppDrag { app, sx: mx, sy: my, active: false, from_launchpad: true });
                            (true, AppAction::None)
                        } else {
                            launchpad.on_mouse_down(w, mx, my)
                        };
                        if lp_handled {
                            action = lp_act;
                        } else {
                            let (mb_handled, mb_act) =
                                menubar.on_mouse_down(w as i32, &wm.focused_app_title(), mx, my);
                            if mb_handled {
                                action = match mb_act {
                                    MenuAction::None => AppAction::None,
                                    MenuAction::AboutOrbytOS => {
                                        wm.open_about(&ctx);
                                        AppAction::None
                                    }
                                    MenuAction::OpenLaunchpad => AppAction::ToggleLaunchpad,
                                    MenuAction::OpenSettings => AppAction::OpenApp(AppId::Settings),
                                    MenuAction::LockScreen => AppAction::LockScreen,
                                    MenuAction::Reboot => AppAction::Reboot,
                                    MenuAction::Shutdown => AppAction::Shutdown,
                                    MenuAction::NewExplorer => AppAction::OpenApp(AppId::Explorer),
                                    MenuAction::NewBrowser => AppAction::OpenApp(AppId::Browser),
                                    MenuAction::NewTerminal => AppAction::OpenApp(AppId::Terminal),
                                    MenuAction::NewNote => AppAction::OpenApp(AppId::Notes),
                                    MenuAction::CloseWindow => {
                                        wm.close_focused();
                                        AppAction::None
                                    }
                                    MenuAction::MinimizeWindow => {
                                        wm.minimize_focused();
                                        AppAction::None
                                    }
                                    MenuAction::MaximizeWindow => {
                                        wm.toggle_maximize_focused(w, h);
                                        AppAction::None
                                    }
                                    MenuAction::ToggleTheme => AppAction::SetTheme(if theme_mode == ThemeMode::Dark {
                                        ThemeMode::Light
                                    } else {
                                        ThemeMode::Dark
                                    }),
                                    MenuAction::OpenSpotlight => {
                                        spotlight.toggle();
                                        AppAction::None
                                    }
                                    MenuAction::SetLanguage(lang) => AppAction::SetLanguage(lang),
                                };
                            } else {
                                let running = wm.running_apps();
                                if let Some(dock_item) = Dock::on_mouse_down(w, h, mx, my, &running) {
                                    action = match dock_item {
                                        DockItem::Launchpad => AppAction::ToggleLaunchpad,
                                        DockItem::App(app) => {
                                            // Se abre al soltar sin moverse; si se arrastra, puede ir a la Papelera.
                                            app_drag = Some(AppDrag { app, sx: mx, sy: my, active: false, from_launchpad: false });
                                            AppAction::None
                                        }
                                        DockItem::Trash => AppAction::OpenExplorerDir(
                                            String::from(orbyt_kernel::fs::TRASH_DIR),
                                        ),
                                    };
                                } else {
                                    let (wm_handled, wm_act) = wm.on_mouse_down(mx, my, &ctx);
                                    if wm_handled {
                                        desktop_icons.clear_selection();
                                        action = wm_act;
                                    } else {
                                        let (_, di_act) = desktop_icons.on_mouse_down(mx, my);
                                        action = di_act;
                                    }
                                }
                            }
                        }
                    }
                }

                if matches!(action, AppAction::ToggleLaunchpad) {
                    menubar.close();
                    spotlight.close();
                    if launchpad.open {
                        launchpad.close();
                    } else {
                        let base_theme = Theme::from_settings(theme_mode, accent);
                        canvas.blit_full(&wallpaper_buf);
                        desktop_icons.render(&mut canvas, &base_theme);
                        wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                        let running = wm.running_apps();
                        Dock::render(&mut canvas, &base_theme, mx, my, &running);
                        menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                        launchpad.open_from_canvas(&canvas);
                    }
                } else {
                    apply_action(
                        action,
                        &mut theme_mode,
                        &mut accent,
                        &mut wallpaper_kind,
                        &mut wallpaper_buf,
                        &mut wm,
                        &mut desktop_icons,
                        &mut locked,
                        &mut ctx,
                        fmt,
                    );
                }
            } else if !me.left && prev_left {
                if let Some(drag) = app_drag.take() {
                    if drag.active {
                        let running = wm.running_apps();
                        if Dock::is_over_trash(w, h, mx, my, &running) {
                            uninstall_prompt = Some(match uninstall::precheck(drag.app) {
                                Some(p) => p,
                                None => run_uninstall(drag.app, &mut wm, &mut desktop_icons),
                            });
                        } else if Dock::contains(w, h, mx, my, &running) {
                            // Soltar en el Dock: fijar la app ahí (o moverla si ya estaba).
                            let idx = Dock::insert_index(w, h, mx, &running);
                            dock::pin_at(drag.app, idx);
                        } else if !drag.from_launchpad {
                            // Sacar un icono del Dock lo quita del Dock; la app sigue en el Launchpad.
                            dock::unpin(drag.app);
                        }
                    } else {
                        if drag.from_launchpad {
                            launchpad.close();
                        }
                        apply_action(
                            AppAction::OpenApp(drag.app),
                            &mut theme_mode,
                            &mut accent,
                            &mut wallpaper_kind,
                            &mut wallpaper_buf,
                            &mut wm,
                            &mut desktop_icons,
                            &mut locked,
                            &mut ctx,
                            fmt,
                        );
                    }
                }
                wm.on_mouse_up();
                desktop_icons.on_mouse_up();
            } else if me.left {
                if let Some(drag) = app_drag.as_mut() {
                    let (dx, dy) = (mx - drag.sx, my - drag.sy);
                    if !drag.active && dx * dx + dy * dy > 64 {
                        drag.active = true;
                        if drag.from_launchpad {
                            // Muestra el escritorio y el Dock para poder soltar en la Papelera.
                            launchpad.close_immediate();
                        }
                    }
                } else if !launchpad.open && !wm.on_mouse_move(mx, my, w, h) {
                    let _ = desktop_icons.on_mouse_move(mx, my, w, h);
                }
            }

            prev_left = me.left;
            prev_right = me.right;
            // Resize arrows when hovering/dragging a window edge.
            cursor_overlay::set_kind(if launchpad.open || locked { 0 } else { wm.cursor_kind(mx, my) });
        }

        // 2. Drain PS/2 Keyboard events
        while let Some(ke) = ps2::pop_key() {
            had_input = true;
            dirty = true;
            last_activity_ms = timer::uptime_ms();

            if locked {
                if ke.pressed {
                    if !prefs::has_password() {
                        if matches!(ke.code, KeyCode::Enter | KeyCode::Escape | KeyCode::Char(' ')) {
                            locked = false;
                            lock_input.clear();
                            lock_err = false;
                        }
                    } else {
                        match ke.code {
                            KeyCode::Enter => {
                                if prefs::verify_password(&lock_input) {
                                    locked = false;
                                    lock_input.clear();
                                    lock_err = false;
                                } else {
                                    lock_input.clear();
                                    lock_err = true;
                                }
                            }
                            KeyCode::Backspace => {
                                lock_input.pop();
                                lock_err = false;
                            }
                            KeyCode::Char(c) if !ke.ctrl && !ke.alt && !c.is_control() && lock_input.len() < 40 => {
                                lock_input.push(c);
                                lock_err = false;
                            }
                            _ => {}
                        }
                    }
                }
                continue;
            }

            if ke.pressed {
                context_menu.close();
                // Global Spotlight shortcut: Ctrl+Space or Alt+Space
                if (ke.ctrl || ke.alt) && ke.code == KeyCode::Char(' ') {
                    menubar.close();
                    launchpad.close();
                    spotlight.toggle();
                    continue;
                }
                // Global RionAI shortcut: F3 or Alt+R (without Ctrl)
                if ke.code == KeyCode::F3
                    || (ke.alt && !ke.ctrl && matches!(ke.code, KeyCode::Char('r') | KeyCode::Char('R')))
                {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    rion.toggle();
                    continue;
                }
                // Global Launchpad shortcut: F4 or Alt+L (without Ctrl).
                // With a running Oreo VM focused, the shortcut belongs to the VM's own Launchpad.
                let oreo_vm_focused = wm
                    .focused_window()
                    .map(|win| matches!(&win.state, apps::AppState::Oreo(o) if o.is_running()))
                    .unwrap_or(false);
                let is_launchpad_key = ke.code == KeyCode::F4
                    || (ke.alt && !ke.ctrl && matches!(ke.code, KeyCode::Char('l') | KeyCode::Char('L')));
                if is_launchpad_key && (!oreo_vm_focused || launchpad.open) {
                    menubar.close();
                    spotlight.close();
                    if launchpad.open {
                        launchpad.close();
                    } else {
                        let base_theme = Theme::from_settings(theme_mode, accent);
                        canvas.blit_full(&wallpaper_buf);
                        desktop_icons.render(&mut canvas, &base_theme);
                        wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                        let running = wm.running_apps();
                        Dock::render(&mut canvas, &base_theme, mx, my, &running);
                        menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                        launchpad.open_from_canvas(&canvas);
                    }
                    continue;
                }
                // Global Lock shortcut: Ctrl+Alt+L anywhere, or Ctrl+L outside Terminal/Orbit
                let focused_uses_ctrl_l = wm
                    .focused_window()
                    .map(|win| matches!(win.app_id, AppId::Terminal | AppId::Browser))
                    .unwrap_or(false);
                if ke.ctrl
                    && matches!(ke.code, KeyCode::Char('l') | KeyCode::Char('L'))
                    && (ke.alt || !focused_uses_ctrl_l)
                {
                    launchpad.close();
                    locked = true;
                    lock_input.clear();
                    lock_err = false;
                    continue;
                }
            }

            if let Some(prompt) = uninstall_prompt.as_ref() {
                match prompt.on_key(ke) {
                    uninstall::PromptResult::None => {}
                    uninstall::PromptResult::Close => uninstall_prompt = None,
                    uninstall::PromptResult::Confirm => {
                        let app = prompt.app;
                        uninstall_prompt = Some(run_uninstall(app, &mut wm, &mut desktop_icons));
                    }
                }
                continue;
            }

            let action = if rion.open && !launchpad.open && !spotlight.open {
                rion.on_key(ke);
                AppAction::None
            } else if spotlight.open {
                spotlight.on_key(ke, theme_mode)
            } else if launchpad.open {
                launchpad.on_key(ke)
            } else {
                wm.on_key(ke, &ctx)
            };

            if matches!(action, AppAction::ToggleLaunchpad) {
                menubar.close();
                spotlight.close();
                if launchpad.open {
                    launchpad.close();
                } else {
                    let base_theme = Theme::from_settings(theme_mode, accent);
                    canvas.blit_full(&wallpaper_buf);
                    desktop_icons.render(&mut canvas, &base_theme);
                    wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                    let running = wm.running_apps();
                    Dock::render(&mut canvas, &base_theme, mx, my, &running);
                    menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                    launchpad.open_from_canvas(&canvas);
                }
            } else {
                let was_locked = locked;
                apply_action(
                    action,
                    &mut theme_mode,
                    &mut accent,
                    &mut wallpaper_kind,
                    &mut wallpaper_buf,
                    &mut wm,
                    &mut desktop_icons,
                    &mut locked,
                    &mut ctx,
                    fmt,
                );
                if !was_locked && locked {
                    lock_input.clear();
                    lock_err = false;
                }
            }
        }

        // 3. Periodic UI timers (clock minute/second rollover, cursor blink, process & clock heartbeat)
        let now_ticks = timer::ticks();
        let blink_now = (now_ticks / 125) % 2 == 0; // 500ms blink @ 250 Hz
        if blink_now != last_blink_state {
            last_blink_state = blink_now;
            dirty = true;
        }

        let dt_now = rtc::read_datetime();
        if dt_now.minute != last_clock_min {
            last_clock_min = dt_now.minute;
            dirty = true;
        }

        let (clock_open, fast_clock) = wm.has_running_clock();
        if clock_open && dt_now.second != last_clock_sec {
            last_clock_sec = dt_now.second;
            dirty = true;
        }

        let live_kit = orbytscript::camera_active() || orbytscript::mic_active();
        let hb_interval = if fast_clock || live_kit || wm.browser_loading() { 25 } else { 125 };
        if now_ticks.saturating_sub(last_heartbeat_tick) >= hb_interval {
            last_heartbeat_tick = now_ticks;
            let cur_acc = account::continuity_account_tag();
            if cur_acc != last_disc_account {
                last_disc_account = cur_acc;
                orbyt_kernel::net::phone_udp::set_discovery_account(cur_acc);
            }
            let active_pid = wm.focused_window().map(|win| win.pid);
            task::heartbeat(active_pid);
            let _ = wm.tick_apps();

            // OrbytAccount: refresh profile + photo every minute while online and idle.
            let _ = account::background_tick(timer::uptime_ms().saturating_sub(last_activity_ms));

            let p_lock = prefs::snapshot();
            if !locked && p_lock.auto_lock_mins > 0 {
                let idle_ms = timer::uptime_ms().saturating_sub(last_activity_ms);
                if idle_ms >= (p_lock.auto_lock_mins as u64) * 60_000 {
                    locked = true;
                    lock_input.clear();
                    lock_err = false;
                    launchpad.close_immediate();
                    menubar.close();
                    spotlight.close();
                }
            }
            dirty = true;
        }

        // Pila USB nativa (webcam UVC, conexiones en caliente) y ventanas de la Cámara.
        orbyt_kernel::usb::poll();
        if wm.tick_camera_apps() {
            dirty = true;
        }

        if launchpad.tick() {
            dirty = true;
        }

        // Periodic / debounced AHCI persistence check
        let cur_prefs_gen = prefs::generation();
        let cur_fs_gen = fs::generation();
        let cur_visual_sig = (theme_mode, accent, wallpaper_kind);
        if cur_prefs_gen != last_prefs_gen
            || cur_fs_gen != last_fs_gen
            || cur_visual_sig != last_visual_sig
            || persist::take_dirty()
        {
            last_prefs_gen = cur_prefs_gen;
            last_fs_gen = cur_fs_gen;
            last_visual_sig = cur_visual_sig;
            pending_save_at = Some(timer::uptime_ms());
        }
        if let Some(t0) = pending_save_at {
            if timer::uptime_ms().saturating_sub(t0) >= 800 {
                pending_save_at = None;
                let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
                let _ = persist::save_state(true, &blob);
            }
        }

        ctx.theme_mode = theme_mode;
        ctx.accent = accent;
        ctx.wallpaper = wallpaper_kind;
        ctx.lang = prefs::language();
        ctx.cursor_blink_on = last_blink_state;

        let disp = prefs::snapshot();
        if !dirty {
            if let Some(sr) = phone_fast_rect.take() {
                let unobstructed = !locked
                    && !launchpad.is_visible()
                    && !spotlight.open
                    && !rion.open
                    && !context_menu.open
                    && menubar.open_menu == menubar::OpenMenu::None
                    && !wm.is_animating()
                    && !disp.night_shift
                    && disp.brightness == 100
                    && sr.x >= 0
                    && sr.y >= menubar::MENUBAR_H
                    && sr.right() <= w as i32
                    && sr.bottom() <= (h as i32) - (dock::DOCK_H + 14);
                if unobstructed && wm.render_topmost_phone_screen(&mut canvas, sr) {
                    cursor_overlay::present_rect(&canvas, fb_ptr, stride, sr, true);
                } else {
                    dirty = true;
                }
            }
        } else {
            phone_fast_rect = None;
        }

        // 4. Composite & present frame if dirty
        if dirty {
            dirty = false;
            let theme = Theme::from_settings(theme_mode, accent);
            canvas.blit_full(&wallpaper_buf);

            if locked {
                render_lock_screen(&mut canvas, &lock_input, lock_err);
            } else if launchpad.is_visible() && !launchpad.is_animating() {
                launchpad.render(&mut canvas, mx, my, ctx.cursor_blink_on);
            } else {
                desktop_icons.render(&mut canvas, &theme);
                wm.render(&mut canvas, &theme, &ctx, mx, my);
                let running = wm.running_apps();
                Dock::render(&mut canvas, &theme, mx, my, &running);
                wm.render_overlay_anims(&mut canvas);
                menubar.render(&mut canvas, &theme, &wm.focused_app_title(), mx, my);
                rion.render_button(&mut canvas, &theme, mx, my);
                rion.render(&mut canvas, &theme, ctx.cursor_blink_on);
                spotlight.render(&mut canvas, &theme, ctx.cursor_blink_on);
                context_menu.render(&mut canvas, &theme, mx, my);
                if launchpad.is_visible() {
                    launchpad.render(&mut canvas, mx, my, ctx.cursor_blink_on);
                }
                if let Some(drag) = app_drag.as_ref().filter(|d| d.active) {
                    let hint = if Dock::is_over_trash(w, h, mx, my, &running) {
                        uninstall::DragHint::Trash
                    } else if Dock::contains(w, h, mx, my, &running) {
                        uninstall::DragHint::AddToDock
                    } else if !drag.from_launchpad && dock::is_pinned(drag.app) {
                        uninstall::DragHint::RemoveFromDock
                    } else {
                        uninstall::DragHint::None
                    };
                    uninstall::render_drag_ghost(&mut canvas, &theme, drag.app, mx, my, hint);
                }
                if let Some(prompt) = uninstall_prompt.as_ref() {
                    prompt.render(&mut canvas, &theme);
                }
            }

            if disp.night_shift {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(255, 138, 28, 34));
            }
            if disp.brightness < 100 {
                let dark_a = (((100 - disp.brightness) as u16 * 190) / 70).min(200) as u8;
                if dark_a > 0 {
                    canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, dark_a));
                }
            }

            // The cursor is drawn by the 250 Hz overlay, not into the frame: it stays fluid
            // even when a frame takes long to build (e.g. live webcam).
            cursor_overlay::present(&canvas, fb_ptr, stride, true);

            // The "thinking" frame is on screen now: run the (blocking) RionAI request.
            if rion.run_pending() {
                dirty = true;
                // Drop input that piled up while waiting so stray keys don't leak elsewhere.
                while ps2::pop_key().is_some() {}
                for act in rion.take_actions() {
                    if let Some(action) = run_rion_action(act, &mut wm, &ctx) {
                        apply_action(
                            action,
                            &mut theme_mode,
                            &mut accent,
                            &mut wallpaper_kind,
                            &mut wallpaper_buf,
                            &mut wm,
                            &mut desktop_icons,
                            &mut locked,
                            &mut ctx,
                            fmt,
                        );
                    }
                }
            }
            if let Some(q) = wm.take_rion_request() {
                rion.ask_now(&q);
                dirty = true;
            }
        }

        if rion.open && !rion::toolbar_enabled() {
            rion.close();
            dirty = true;
        }
        let animating = wm.is_animating() || launchpad.is_animating() || context_menu.is_animating();
        if animating {
            dirty = true;
            timer::sleep_ms(16);
        }

        if !had_input && !animating {
            unsafe { hlt() };
        }
    }
}

/// Icono de app que se está arrastrando desde el Dock o el Launchpad.
struct AppDrag {
    app: AppId,
    sx: i32,
    sy: i32,
    /// Pasa a true al moverse unos píxeles; si no, al soltar se abre la app.
    active: bool,
    from_launchpad: bool,
}

/// Desinstala la app, cierra sus ventanas y accesos directos, y devuelve el diálogo con el resultado.
fn run_uninstall(app: AppId, wm: &mut WindowManager, desktop_icons: &mut DesktopIcons) -> uninstall::UninstallPrompt {
    if uninstall::is_mandatory(app) {
        return uninstall::UninstallPrompt::mandatory(app);
    }
    // Cerrar antes de borrar: con el paquete ya borrado, `Orp(slot)` deja de resolverse.
    wm.close_all_of(app);
    let res = uninstall::uninstall(app);
    if res.is_ok() {
        desktop_icons.remove_app_shortcut(app);
        serial_println!("[UNINSTALL] {:?} desinstalada", app);
    }
    uninstall::result_prompt(app, res)
}

fn dispatch_context_menu(
    act: crate::context_menu::ContextAction,
    w: usize,
    h: usize,
    wm: &mut WindowManager,
    desktop_icons: &mut DesktopIcons,
    ctx: &AppContext,
) -> AppAction {
    use crate::context_menu::ContextAction;
    match act {
        ContextAction::None => AppAction::None,
        ContextAction::NewDesktopFolder => {
            desktop_icons.new_folder(w, h);
            AppAction::None
        }
        ContextAction::NewPostIt => AppAction::OpenApp(AppId::PostIts),
        ContextAction::DesktopPaste => {
            desktop_icons.paste_file(w, h);
            AppAction::None
        }
        ContextAction::OrganizeDesktop => {
            desktop_icons.organize(w, h);
            AppAction::None
        }
        ContextAction::OpenWallpaperSettings => {
            wm.open_settings_tab(crate::apps::settings::SettingsTab::Wallpaper, ctx);
            AppAction::None
        }
        ContextAction::OpenSettings => AppAction::OpenApp(AppId::Settings),
        ContextAction::OpenTerminal => AppAction::OpenApp(AppId::Terminal),
        ContextAction::OpenDesktopItem(i) => {
            if i == usize::MAX {
                AppAction::ToggleLaunchpad
            } else {
                desktop_icons.open_item(i)
            }
        }
        ContextAction::WallpaperDesktopItem(i) => match desktop_icons.image_path(i) {
            Some(p) => AppAction::SetWallpaperImage(p),
            None => AppAction::None,
        },
        ContextAction::CopyDesktopItem(i) => {
            desktop_icons.copy_item(i);
            AppAction::None
        }
        ContextAction::RevealDesktopItem(i) => {
            if i == usize::MAX {
                AppAction::OpenExplorerDir(String::from(orbyt_kernel::fs::TRASH_DIR))
            } else {
                desktop_icons.reveal_item_action(i)
            }
        }
        ContextAction::TrashDesktopItem(i) => {
            desktop_icons.trash_item(i);
            AppAction::None
        }
        ContextAction::DockOpen(id) => AppAction::OpenApp(id),
        ContextAction::DockPin(id) => {
            dock::pin_at(id, usize::MAX);
            AppAction::None
        }
        ContextAction::DockUnpin(id) => {
            dock::unpin(id);
            AppAction::None
        }
        ContextAction::DockClose(id) => {
            wm.close_all_of(id);
            AppAction::None
        }
        other => wm.dispatch_context_action(other, ctx),
    }
}

/// Runs one RionAI action on the desktop. Simple ones become an `AppAction`.
fn run_rion_action(act: crate::rion_actions::RionAction, wm: &mut WindowManager, ctx: &AppContext) -> Option<AppAction> {
    use crate::rion_actions::{app_by_name, RionAction};
    match act {
        RionAction::OpenApp(name) => {
            if let Some(id) = app_by_name(&name) {
                if id == AppId::Craft && !apps::craft::is_installed() {
                    return None;
                }
                if id == AppId::Dolphin && !apps::dolphin::is_installed() {
                    return None;
                }
                if id == AppId::Oreo && !apps::oreo::is_installed() {
                    return None;
                }
                return Some(AppAction::OpenApp(id));
            }
            // An installed .orp app?
            let lname = name.to_lowercase();
            crate::orp::installed_apps()
                .into_iter()
                .find(|a| a.name.to_lowercase() == lname || a.id.to_lowercase() == lname)
                .map(|a| AppAction::OpenOrpId(a.id))
        }
        RionAction::WriteNote { title, text } => {
            let _ = fs::mkdir("/Users/orbyt/Notes");
            let mut safe: String = title.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect();
            if safe.trim().is_empty() {
                safe = String::from("Nota de RionAI");
            }
            let mut path = format!("/Users/orbyt/Notes/{}.txt", safe.trim());
            let mut n = 2;
            while fs::exists(&path) {
                path = format!("/Users/orbyt/Notes/{} {}.txt", safe.trim(), n);
                n += 1;
            }
            let _ = fs::write_file(&path, text.as_bytes());
            persist::mark_dirty();
            Some(AppAction::OpenNoteFile(path))
        }
        RionAction::OpenUrl(u) => Some(AppAction::OpenUrl(u)),
        RionAction::Search(q) => Some(AppAction::OpenUrl(format!("https://www.google.com/search?q={}", orbyt_kernel::net::url_encode(&q)))),
        RionAction::Download(u) => {
            wm.dolphin_download(&u, ctx);
            None
        }
        RionAction::CreateApp { name, desc, code } => {
            wm.craft_create_project(&name, &desc, code.as_deref(), ctx);
            None
        }
        RionAction::Wallpaper(p) => Some(AppAction::SetWallpaperImage(p)),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_action(
    action: AppAction,
    theme_mode: &mut ThemeMode,
    accent: &mut AccentColor,
    wallpaper_kind: &mut WallpaperKind,
    wallpaper_buf: &mut Vec<u32>,
    wm: &mut WindowManager,
    desktop_icons: &mut DesktopIcons,
    locked: &mut bool,
    ctx: &mut AppContext,
    fmt: orbyt_gfx::PixelFormat,
) {
    match action {
        AppAction::None | AppAction::ToggleLaunchpad => {}
        AppAction::InstallDolphin => {
            let _ = apps::dolphin::install_desktop_app();
            desktop_icons.add_app_shortcut(ctx.fb_width, ctx.fb_height, "Dolphin", AppId::Dolphin);
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
        }
        AppAction::SetLanguage(lang) => {
            prefs::set_language(lang);
            ctx.lang = lang;
            wm.refresh_titles(lang);
        }
        AppAction::OpenApp(id) => {
            // Las apps desinstaladas no se pueden abrir (Spotlight, RionAI, Terminal…).
            if id.is_available() {
                wm.focus_or_open(id, ctx);
            }
        }
        AppAction::OpenSettingsTab(tab) => {
            wm.open_settings_tab(tab, ctx);
        }
        AppAction::OpenExplorerDir(path) => {
            wm.open_explorer_dir(&path, ctx);
        }
        AppAction::OpenUrl(url) => {
            wm.open_browser_url(&url, ctx);
        }
        AppAction::OpenNoteFile(path) => {
            wm.open_note_file(&path, ctx);
        }
        AppAction::OpenImageFile(path) => {
            wm.open_photo_file(&path, ctx);
        }
        AppAction::OpenAudioFile(path) => {
            wm.open_audio_file(&path, ctx);
        }
        AppAction::OpenOrpFile(path) => {
            wm.open_orp_file(&path, ctx);
            if apps::dolphin::is_installed() {
                desktop_icons.add_app_shortcut(ctx.fb_width, ctx.fb_height, "Dolphin", AppId::Dolphin);
            }
        }
        AppAction::OpenOrpId(id) => {
            wm.open_orp_id(&id, ctx);
        }
        AppAction::PreviewOrpFile(path) => {
            wm.preview_orp_file(&path, ctx);
        }
        AppAction::SetTheme(mode) => {
            *theme_mode = mode;
            if fs::exists(CUSTOM_WALLPAPER_FILE) {
                return;
            }
            // Smart default wallpaper swap only if user hasn't picked a custom wallpaper
            if mode == ThemeMode::Light && *wallpaper_kind == WallpaperKind::ObsidianOrbit {
                *wallpaper_kind = WallpaperKind::SilverMist;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            } else if mode == ThemeMode::Dark && *wallpaper_kind == WallpaperKind::SilverMist {
                *wallpaper_kind = WallpaperKind::ObsidianOrbit;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            }
        }
        AppAction::SetAccent(acc) => {
            *accent = acc;
        }
        AppAction::SetWallpaper(wk) => {
            *wallpaper_kind = wk;
            *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, wk, fmt);
            if fs::exists(CUSTOM_WALLPAPER_FILE) {
                let _ = fs::remove(CUSTOM_WALLPAPER_FILE);
                persist::mark_dirty();
            }
        }
        AppAction::SetWallpaperImage(path) => {
            let norm = fs::normalize_path("/Users/orbyt", &path);
            if let Ok(bytes) = fs::read_file(&norm) {
                match orbyt_gfx::image::decode_image(&bytes) {
                    Ok(img) => {
                        *wallpaper_buf = orbyt_gfx::wallpaper::render_image_wallpaper(ctx.fb_width, ctx.fb_height, &img.rgba, img.width, img.height, fmt);
                        // Copia propia: el fondo sigue aunque se borre o mueva la foto original.
                        let _ = fs::write_file(CUSTOM_WALLPAPER_FILE, &bytes);
                        persist::mark_dirty();
                        serial_println!("[WALLPAPER] {} ({}x{})", norm, img.width, img.height);
                    }
                    Err(e) => serial_println!("[WALLPAPER] {}: {}", norm, e),
                }
            }
        }
        AppAction::KillProcess(pid) => {
            wm.kill_by_pid(pid);
        }
        AppAction::LockScreen => {
            *locked = true;
        }
        AppAction::Reboot => {
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
            power::reboot();
        }
        AppAction::Shutdown => {
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
            power::shutdown();
        }
        AppAction::FactoryReset => {
            let _ = persist::wipe_state();
            power::reboot();
        }
    }
}

/// The user's photo wallpaper (a private copy, saved with the rest of their files).
pub const CUSTOM_WALLPAPER_FILE: &str = "/Users/orbyt/.wallpaper_image";

fn load_custom_wallpaper(w: usize, h: usize, fmt: orbyt_gfx::PixelFormat) -> Option<Vec<u32>> {
    let bytes = fs::read_file(CUSTOM_WALLPAPER_FILE).ok()?;
    let img = orbyt_gfx::image::decode_image(&bytes).ok()?;
    Some(orbyt_gfx::wallpaper::render_image_wallpaper(w, h, &img.rgba, img.width, img.height, fmt))
}

fn render_lock_screen(canvas: &mut Canvas, lock_input: &str, lock_err: bool) {
    let w = canvas.width as i32;
    let h = canvas.height as i32;
    canvas.fill_rect_alpha(0, 0, w, h, Color::rgba(6, 8, 14, 155));

    let p = prefs::snapshot();
    let dt = rtc::read_datetime();
    let (time_s, date_s) = i18n::format_lock_date(dt, p.lang, p.clock_24h, p.tz_offset_hours);

    let (tw, _) = measure_text(&time_s, FontStyle::Display32);
    let (dw, _) = measure_text(&date_s, FontStyle::Ui14);

    draw_orbyt_logo(canvas, w / 2, h / 3 - 58, 72, Color::WHITE);
    draw_text(canvas, (w - tw) / 2, h / 3, &time_s, FontStyle::Display32, Color::WHITE);
    draw_text(
        canvas,
        (w - dw) / 2,
        h / 3 + 44,
        &date_s,
        FontStyle::Ui14,
        Color::rgb(210, 216, 228),
    );

    let pill_y = h - 110;

    // OrbytAccount photo (local copy, works offline).
    if account::has_photo() {
        orbyt_gfx::shapes::fill_circle_aa(canvas, w / 2, pill_y - 82, 38, Color::rgba(255, 255, 255, 70));
        account::draw_photo(canvas, w / 2, pill_y - 82, 36);
    }

    let clean_user = p.user_name.trim();
    if !clean_user.is_empty() {
        let hello = match p.lang {
            i18n::Language::Es => format!("Hola, {}", clean_user),
            i18n::Language::En => format!("Hello, {}", clean_user),
            i18n::Language::Ca => format!("Hola, {}", clean_user),
        };
        let (hw, _) = measure_text(&hello, FontStyle::Ui14Bold);
        draw_text(canvas, (w - hw) / 2, pill_y - 30, &hello, FontStyle::Ui14Bold, Color::WHITE);
    }

    if prefs::has_password() {
        let pill_w = 276;
        let pill_x = (w - pill_w) / 2;
        fill_rounded_rect(canvas, pill_x, pill_y, pill_w, 34, 17, Color::rgba(255, 255, 255, 36));
        stroke_rounded_rect(
            canvas,
            pill_x,
            pill_y,
            pill_w,
            34,
            17,
            if lock_err { Color::rgb(248, 113, 113) } else { Color::rgba(255, 255, 255, 95) },
        );
        if lock_input.is_empty() {
            let ph = i18n::tr(p.lang, "Introduce contraseña y pulsa Enter", "Enter password & press Enter", "Introdueix contrasenya i prem Enter");
            let pw = measure_text(ph, FontStyle::Ui12).0;
            draw_text(canvas, pill_x + (pill_w - pw) / 2, pill_y + 10, ph, FontStyle::Ui12, Color::rgba(255, 255, 255, 195));
        } else {
            let dots = "•".repeat(lock_input.chars().count());
            let dw_s = measure_text(&dots, FontStyle::Ui14).0;
            draw_text(canvas, pill_x + (pill_w - dw_s) / 2, pill_y + 8, &dots, FontStyle::Ui14, Color::WHITE);
        }
        if lock_err {
            let err_s = i18n::tr(p.lang, "Contraseña incorrecta", "Incorrect password", "Contrasenya incorrecta");
            let ew = measure_text(err_s, FontStyle::Ui12).0;
            draw_text(canvas, (w - ew) / 2, pill_y + 42, err_s, FontStyle::Ui12, Color::rgb(248, 113, 113));
        }
    } else {
        let prompt = i18n::tr(
            p.lang,
            "Pulsa Enter o haz clic para desbloquear",
            "Press Enter or click to unlock",
            "Prem Enter o fes clic per desbloquejar",
        );
        let (pw, _) = measure_text(prompt, FontStyle::Ui14);
        let pill_w = pw + 36;
        let pill_x = (w - pill_w) / 2;
        fill_rounded_rect(canvas, pill_x, pill_y, pill_w, 34, 17, Color::rgba(255, 255, 255, 30));
        stroke_rounded_rect(canvas, pill_x, pill_y, pill_w, 34, 17, Color::rgba(255, 255, 255, 65));
        draw_text(canvas, pill_x + 18, pill_y + 8, prompt, FontStyle::Ui14, Color::WHITE);
    }
}

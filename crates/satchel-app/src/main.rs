//! Satchel 桌面界面。只显示和调用 `satchel-core`，不含业务逻辑。

mod actions;
mod assets;
mod changes;
mod csv_data;
mod edit;
mod find;
mod forms;
mod history;
mod kind;
mod listing;
mod load;
mod memory;
mod picture;
mod prefs;
mod preview;
mod projects;
mod settings;
mod shell;
mod store;
mod table_view;
#[cfg(test)]
mod tests;
mod theme;
mod trace;
mod trash;
mod tray;
mod widgets;

use gpui_kit::{
    AnyWindowHandle, App, Bounds, Entity, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};
use satchel_core::{Caller, Satchel};
use std::{cell::RefCell, rc::Rc, time::Instant};

type ActiveSlot = Rc<RefCell<Option<(AnyWindowHandle, Entity<shell::Shell>)>>>;

fn open_main_window(
    started: Instant,
    slot: &ActiveSlot,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<shell::Shell>)> {
    let prefs = prefs::UiPrefs::load();
    theme::apply_choice(prefs.theme, prefs.font_scale, cx.window_appearance(), cx);
    let win_w = prefs.window_width.unwrap_or(1280.).clamp(480., 3840.);
    let win_h = prefs.window_height.unwrap_or(800.).clamp(400., 2160.);
    let options = WindowOptions {
        app_id: Some("satchel".into()),
        titlebar: Some(TitlebarOptions { title: Some("Satchel".into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(win_w), px(win_h)), cx))),
        window_min_size: Some(size(px(400.), px(360.))),
        ..Default::default()
    };
    // 容量为 1：已有一个待处理的信号时，再来多少变化都合成一次扫描。
    let changes = async_channel::bounded(1);
    let store = store::Store::new(|| Satchel::open(Caller::human(), None), changes.0.clone());
    match gpui_kit::open_window(options, cx, |window, cx| {
        theme::apply_choice(prefs.theme, prefs.font_scale, window.appearance(), cx);
        window.on_next_frame(move |_, _| trace::log(|| format!("启动 {} ms", started.elapsed().as_millis())));
        cx.new(|cx| shell::Shell::new(store, changes, window, cx))
    }) {
        Ok(opened) => {
            *slot.borrow_mut() = Some(opened.clone());
            Some(opened)
        }
        Err(e) => {
            eprintln!("窗口打不开：{e:#}");
            None
        }
    }
}

fn main() {
    let started = Instant::now();
    gpui_kit::application().with_quit_mode(QuitMode::Explicit).with_assets(assets::AppAssets).run(move |cx| {
        gpui_kit::init(cx);
        actions::bind(cx);
        let slot: ActiveSlot = Rc::new(RefCell::new(None));
        if open_main_window(started, &slot, cx).is_none() {
            std::process::exit(1);
        }

        let tray = tray::start();
        let has_tray = tray.is_some();
        let slot_closed = slot.clone();
        cx.on_window_closed(move |cx, window| {
            let mut active = slot_closed.borrow_mut();
            let was_main = active.as_ref().is_some_and(|(w, _)| w.window_id() == window);
            if was_main {
                *active = None;
            }
            drop(active);
            if !has_tray || !prefs::UiPrefs::load().close_to_tray {
                cx.quit();
            }
        })
        .detach();

        if let Some((handle, rx)) = tray {
            let slot_tray = slot.clone();
            cx.spawn(async move |cx| {
                // 保持托盘句柄存活，直到程序退出。
                let _keep = handle;
                while let Ok(cmd) = rx.recv().await {
                    cx.update(|cx| match cmd {
                        tray::TrayCommand::Show => {
                            let existing = slot_tray.borrow().clone();
                            if let Some((win, _)) = existing {
                                _ = win.update(cx, |_, window, _| window.activate_window());
                            } else {
                                open_main_window(Instant::now(), &slot_tray, cx);
                            }
                        }
                        tray::TrayCommand::QuickAdd => {
                            let target =
                                slot_tray.borrow().clone().or_else(|| open_main_window(Instant::now(), &slot_tray, cx));
                            if let Some((win, shell)) = target {
                                _ = win.update(cx, |_, window, cx| {
                                    window.activate_window();
                                    shell.update(cx, |s, cx| s.add(window, cx));
                                });
                            }
                        }
                        tray::TrayCommand::Quit => {
                            let existing = slot_tray.borrow().clone();
                            if let Some((win, shell)) = existing {
                                let ok = win
                                    .update(cx, |_, window, cx| {
                                        let can = shell.update(cx, |s, cx| s.may_close(window, cx));
                                        if can {
                                            window.remove_window();
                                        }
                                        can
                                    })
                                    .unwrap_or(true);
                                if ok {
                                    cx.quit();
                                }
                            } else {
                                cx.quit();
                            }
                        }
                    });
                }
            })
            .detach();
        }
    });
}

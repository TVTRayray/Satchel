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
mod widgets;

use gpui_kit::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use satchel_core::{Caller, Satchel};
use std::time::Instant;

fn main() {
    let started = Instant::now();
    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx| {
        gpui_kit::init(cx);
        actions::bind(cx);
        theme::apply(theme::is_dark(cx.window_appearance()), cx);
        let options = WindowOptions {
            app_id: Some("satchel".into()),
            titlebar: Some(TitlebarOptions { title: Some("Satchel".into()), ..Default::default() }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(400.), px(360.))),
            ..Default::default()
        };
        // 容量为 1：已有一个待处理的信号时，再来多少变化都合成一次扫描。
        let changes = async_channel::bounded(1);
        let store = store::Store::new(|| Satchel::open(Caller::human(), None), changes.0.clone());
        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            theme::follow_system(window, cx);
            window.on_next_frame(move |_, _| trace::log(|| format!("启动 {} ms", started.elapsed().as_millis())));
            cx.new(|cx| shell::Shell::new(store, changes, window, cx))
        });
        if let Err(e) = opened {
            eprintln!("窗口打不开：{e:#}");
            std::process::exit(1);
        }
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}

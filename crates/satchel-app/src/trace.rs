//! 量性能用：设了环境变量 `SATCHEL_TRACE` 才把耗时写到标准错误。

use gpui_kit::{AnyElement, IntoElement as _, Styled as _, canvas};
use std::{cell::RefCell, sync::OnceLock, time::Instant};

thread_local! {
    /// 正在打开的文件、开始时刻、内容是否已就绪。
    static OPENING: RefCell<Option<(String, Instant, bool)>> = const { RefCell::new(None) };
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SATCHEL_TRACE").is_some())
}

pub fn log(message: impl FnOnce() -> String) {
    if on() {
        eprintln!("[satchel] {}", message());
    }
}

pub fn started(name: &str) {
    if on() {
        OPENING.set(Some((name.to_owned(), Instant::now(), false)));
    }
}

pub fn ready(notes: &[String]) {
    if on() {
        OPENING.with_borrow_mut(|o| {
            if let Some((name, at, ready)) = o {
                *ready = true;
                eprintln!("[satchel] 读完 {name} {} ms {notes:?}", at.elapsed().as_millis());
            }
        });
    }
}

/// 放在预览的最后，画到这里说明内容已经画好。
pub fn first_paint(loading: bool) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |_, _, _, _| {
            if on() && !loading {
                OPENING.with_borrow_mut(|o| {
                    if let Some((name, at, _)) = o.take_if(|(_, _, ready)| *ready) {
                        eprintln!("[satchel] 首次显示 {name} {} ms", at.elapsed().as_millis());
                    }
                });
            }
        },
    )
    .size_0()
    .into_any_element()
}

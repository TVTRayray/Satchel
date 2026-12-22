//! 把用完的内存还给系统。
//!
//! 大文件在后台线程里解码和解析，glibc 给这些线程各留一块内存，释放后也攥着不还，
//! 来回切换几个 5 MB 的文件就能涨到 1 GB 以上。

use gpui_kit::App;
use std::{cell::Cell, time::Duration};

/// 离开文件多久以后再还：等组件把旧内容的后台任务收尾，也免得快速切换时反复做。
const DELAY: Duration = Duration::from_millis(800);

thread_local! {
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

pub fn give_back_soon(cx: &mut App) {
    if PENDING.replace(true) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(DELAY).await;
        PENDING.set(false);
        cx.background_executor().spawn(async { give_back() }).await;
    })
    .detach();
}

#[cfg(target_env = "gnu")]
fn give_back() {
    // 安全：`malloc_trim` 没有前提条件，任何线程随时都能调用。
    unsafe { libc::malloc_trim(0) };
}

#[cfg(not(target_env = "gnu"))]
fn give_back() {}

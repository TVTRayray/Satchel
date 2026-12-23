//! 回收站页：恢复、永久删除，以及清理旧版本。真正的删除由主窗口询问之后执行。

use crate::{
    load::size,
    preview::when,
    store::Store,
    theme::{SMALL, bold, colors, note},
    widgets::{Probe as _, blank, button},
};
use gpui_kit::{
    Context, EventEmitter, Task, Window,
    component::{Disableable as _, button::ButtonVariants as _},
    div,
    prelude::*,
    px, uniform_list,
};
use jiff::{SignedDuration, Timestamp};
use satchel_core::{Cleanup, KEEP_DAYS, KEEP_VERSIONS, Overview, TrashEntry};
use std::{ops::Range, rc::Rc};

/// 删除超过这么多天后提示清理。
pub const OLD_DAYS: i64 = 30;

pub fn is_old(entry: &TrashEntry) -> bool {
    entry.deleted_at < Timestamp::now() - SignedDuration::from_hours(OLD_DAYS * 24)
}

pub enum TrashEvent {
    /// 窄窗口里回到文件列表。
    Back,
    Restore {
        id: String,
        name: String,
    },
    /// 永久删除这些条目。
    Purge {
        ids: Vec<String>,
        all: bool,
    },
    Clean(Cleanup),
}

pub struct TrashPage {
    store: Store,
    overview: Option<Rc<Overview>>,
    /// 清理旧版本会删多少，还没算出来时为空。
    cleanup: Option<Result<Cleanup, String>>,
    _plan: Task<()>,
}

impl EventEmitter<TrashEvent> for TrashPage {}

impl TrashPage {
    pub fn new(store: Store) -> TrashPage {
        TrashPage { store, overview: None, cleanup: None, _plan: Task::ready(()) }
    }

    /// 打开这一页，或资料有变化时调用。
    pub fn show(&mut self, overview: Rc<Overview>, cx: &mut Context<Self>) {
        self.overview = Some(overview);
        let store = self.store.clone();
        self._plan = cx.spawn(async move |this, cx| {
            let plan = cx.background_executor().spawn(async move { store.run(|s| s.plan_cleanup()) }).await;
            _ = this.update(cx, |this, cx| {
                this.cleanup = Some(plan.map_err(|e| e.to_string()));
                cx.notify();
            });
        });
        cx.notify();
    }

    fn entries(&self) -> &[TrashEntry] {
        self.overview.as_ref().map_or(&[], |o| &o.trash)
    }

    fn rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<impl IntoElement + use<>> {
        let c = colors(cx);
        let entries = range.filter_map(|i| Some((i, self.entries().get(i)?)));
        entries
            .map(|(i, entry)| {
                let old = is_old(entry).then(|| format!("已超过 {OLD_DAYS} 天，"));
                let when = format!("{}，{}", when(entry.deleted_at), entry.deleted_by);
                let (id, name) = (entry.trash_id.clone(), entry.name.clone());
                div()
                    .id(("trash-row", i))
                    .aria_label(entry.name.clone())
                    .test_support()
                    .h(px(56.))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(div().flex_1().min_w_0().child(div().truncate().child(entry.name.clone())).child(
                        note(cx).truncate().child(format!("{} / {} / {}", entry.client, entry.project, entry.original)),
                    ))
                    .child(
                        div()
                            .flex_none()
                            .text_right()
                            .child(
                                note(cx)
                                    .flex()
                                    .justify_end()
                                    .children(old.map(|text| div().text_color(c.danger).child(text)))
                                    .child(when),
                            )
                            .child(note(cx).child(size(entry.size))),
                    )
                    .child(button(("restore", i), "恢复").on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(TrashEvent::Restore { id: id.clone(), name: name.clone() });
                    })))
            })
            .collect()
    }

    fn versions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (text, plan) = match &self.cleanup {
            None => ("正在统计旧版本占用的空间……".to_owned(), None),
            Some(Err(e)) => (format!("旧版本占用的空间统计不出来：{e}"), None),
            Some(Ok(plan)) if plan.versions == 0 => {
                (format!("旧版本占用 {}，现在没有可以清理的。", size(plan.used)), None)
            }
            Some(Ok(plan)) => {
                let text = format!(
                    "旧版本占用 {}，其中 {} 个可以清理，能释放 {}。",
                    size(plan.used),
                    plan.versions,
                    size(plan.freed)
                );
                (text, Some(plan.clone()))
            }
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(240.))
                    .child(div().id("versions-used").aria_label(text.clone()).test_support().child(text))
                    .child(note(cx).child(format!(
                        "每个文件最近 {KEEP_VERSIONS} 个旧版本和 {KEEP_DAYS} 天内的旧版本都会保留，回收站里的文件不受影响。"
                    ))),
            )
            .child(button("clean-versions", "清理旧版本").disabled(plan.is_none()).on_click(cx.listener(
                move |_, _, _, cx| {
                    if let Some(plan) = plan.clone() {
                        cx.emit(TrashEvent::Clean(plan));
                    }
                },
            )))
    }
}

impl Render for TrashPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let count = self.entries().len();
        let old: Vec<String> = self.entries().iter().filter(|e| is_old(e)).map(|e| e.trash_id.clone()).collect();
        let unreadable = self.overview.as_ref().map_or(0, |o| o.unreadable_trash.len());
        let heading =
            |text: &str| div().text_size(px(18.)).line_height(px(24.)).font_weight(bold()).child(text.to_owned());
        let narrow = window.viewport_size().width <= px(680.);
        let old_count = old.len();
        let list = if count == 0 {
            blank("回收站是空的", "删除的文件会先放在这里。", cx).into_any_element()
        } else {
            uniform_list("trash-rows", count, cx.processor(Self::rows)).flex_1().min_h_0().into_any_element()
        };
        div()
            .id("trash-page")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(24.))
            .py(px(18.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .when(narrow, |d| {
                        d.child(
                            button("trash-back", "返回").on_click(cx.listener(|_, _, _, cx| cx.emit(TrashEvent::Back))),
                        )
                    })
                    .child(heading("回收站").flex_1())
                    .when(old_count > 0 && old_count < count, |d| {
                        d.child(button("purge-old", format!("只删超过 {OLD_DAYS} 天的 {old_count} 个")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(TrashEvent::Purge { ids: old.clone(), all: false });
                            }),
                        ))
                    })
                    .child(button("purge", "清空回收站").danger().disabled(count == 0).on_click(cx.listener(
                        |this, _, _, cx| {
                            let ids = this.entries().iter().map(|e| e.trash_id.clone()).collect();
                            cx.emit(TrashEvent::Purge { ids, all: true });
                        },
                    ))),
            )
            .child(note(cx).child("删除的文件都先放在这里，不会自动清空。清空只能在界面上操作，agent 不能执行。"))
            .when(unreadable > 0, |d| {
                d.child(
                    div()
                        .text_size(SMALL)
                        .child(format!("另有 {unreadable} 个条目读不出来，没有动它们，位置见底栏的提示。")),
                )
            })
            .child(div().flex_1().min_h_0().flex().flex_col().border_t_1().border_color(c.line).child(list))
            .child(div().flex_none().border_t_1().border_color(c.line).pt(px(12.)).child(self.versions(cx)))
    }
}

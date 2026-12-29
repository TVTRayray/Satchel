//! 回收站页：搜索筛选、多选批量恢复/删除、单条永久删除、内容预览，以及清理旧版本。

use crate::{
    load::size,
    preview::when,
    store::Store,
    theme::{SMALL, bold, colors, note},
    widgets::{Probe as _, blank, button, heading},
};
use gpui_kit::{
    Context, Entity, EventEmitter, Subscription, Task, Window,
    component::{
        Disableable as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::*,
    px, uniform_list,
};
use jiff::{SignedDuration, Timestamp};
use satchel_core::{Cleanup, KEEP_DAYS, KEEP_VERSIONS, Overview, TrashEntry};
use std::{collections::BTreeSet, io::Read as _, ops::Range, rc::Rc};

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
    RestoreMany(Vec<(String, String)>),
    /// 永久删除这些条目。
    Purge {
        ids: Vec<String>,
        all: bool,
    },
    Clean(Cleanup),
}

enum TrashPreview {
    Loading(String),
    Text { name: String, text: String, truncated: bool },
    Note { name: String, text: String },
}

pub struct TrashPage {
    store: Store,
    overview: Option<Rc<Overview>>,
    /// 清理旧版本会删多少，还没算出来时为空。
    cleanup: Option<Result<Cleanup, String>>,
    filter: Option<Entity<InputState>>,
    filter_text: String,
    selected: BTreeSet<String>,
    preview_id: Option<String>,
    preview: Option<TrashPreview>,
    _plan: Task<()>,
    _preview_task: Task<()>,
    _sub: Option<Subscription>,
}

impl EventEmitter<TrashEvent> for TrashPage {}

impl TrashPage {
    pub fn new(store: Store) -> TrashPage {
        TrashPage {
            store,
            overview: None,
            cleanup: None,
            filter: None,
            filter_text: String::new(),
            selected: BTreeSet::new(),
            preview_id: None,
            preview: None,
            _plan: Task::ready(()),
            _preview_task: Task::ready(()),
            _sub: None,
        }
    }

    /// 打开这一页，或资料有变化时调用。
    pub fn show(&mut self, overview: Rc<Overview>, cx: &mut Context<Self>) {
        let valid: BTreeSet<&str> = overview.trash.iter().map(|t| t.trash_id.as_str()).collect();
        self.selected.retain(|id| valid.contains(id.as_str()));
        if self.preview_id.as_deref().is_some_and(|id| !valid.contains(id)) {
            self.preview_id = None;
            self.preview = None;
        }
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

    fn all_entries(&self) -> &[TrashEntry] {
        self.overview.as_ref().map_or(&[], |o| &o.trash)
    }

    fn visible_indices(&self) -> Vec<usize> {
        let q = self.filter_text.trim().to_lowercase();
        let all = self.all_entries();
        if q.is_empty() {
            return (0..all.len()).collect();
        }
        all.iter()
            .enumerate()
            .filter(|(_, e)| {
                e.name.to_lowercase().contains(&q)
                    || e.client.to_lowercase().contains(&q)
                    || e.project.to_lowercase().contains(&q)
                    || e.original.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn load_preview(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        if self.preview_id.as_deref() == Some(id.as_str()) {
            self.preview_id = None;
            self.preview = None;
            cx.notify();
            return;
        }
        self.preview_id = Some(id.clone());
        self.preview = Some(TrashPreview::Loading(name.clone()));
        cx.notify();
        let store = self.store.clone();
        self._preview_task = cx.spawn(async move |this, cx| {
            let work = async move {
                store.run(|s| {
                    let (_, mut file, total) = s.read_trash(&id)?;
                    const LIMIT: usize = 64 * 1024;
                    let mut buf = Vec::new();
                    let _ = file.by_ref().take((LIMIT + 1) as u64).read_to_end(&mut buf);
                    let truncated = buf.len() > LIMIT;
                    if truncated {
                        buf.truncate(LIMIT);
                    }
                    Ok((buf, total, truncated))
                })
            };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update(cx, |this, cx| {
                this.preview = Some(match result {
                    Ok((bytes, total, truncated)) => match satchel_core::text::decode(&bytes, truncated) {
                        Some(decoded) => TrashPreview::Text { name, text: decoded.content, truncated },
                        None => TrashPreview::Note {
                            name,
                            text: format!("非文本文件（大小 {}），恢复后可用外部软件查看。", size(total)),
                        },
                    },
                    Err(e) => TrashPreview::Note { name, text: format!("读取失败：{e}") },
                });
                cx.notify();
            });
        });
    }

    fn rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<impl IntoElement + use<>> {
        let c = colors(cx);
        let visible = self.visible_indices();
        let all = self.all_entries();
        let mut out = Vec::new();
        for i in range {
            let Some(&idx) = visible.get(i) else { continue };
            let Some(entry) = all.get(idx) else { continue };
            let old = is_old(entry).then(|| format!("已超过 {OLD_DAYS} 天，"));
            let when = format!("{}，{}", when(entry.deleted_at), entry.deleted_by);
            let (id, name) = (entry.trash_id.clone(), entry.name.clone());
            let (id_sel, id_del, id_prev, name_prev) = (id.clone(), id.clone(), id.clone(), name.clone());
            let checked = self.selected.contains(&id);
            let previewing = self.preview_id.as_deref() == Some(id.as_str());
            out.push(
                div()
                    .id(("trash-row", i))
                    .aria_label(entry.name.clone())
                    .test_support()
                    .h(px(56.))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(c.line)
                    .when(previewing, |d| d.bg(c.selected))
                    .child(Checkbox::new(("trash-check", i)).checked(checked).on_change(cx.listener(
                        move |this, on: &bool, _, cx| {
                            if *on {
                                this.selected.insert(id_sel.clone());
                            } else {
                                this.selected.remove(&id_sel);
                            }
                            cx.notify();
                        },
                    )))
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
                    .child(button(("trash-preview", i), if previewing { "收起" } else { "预览" }).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.load_preview(id_prev.clone(), name_prev.clone(), cx);
                        }),
                    ))
                    .child(button(("restore", i), "恢复").on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(TrashEvent::Restore { id: id.clone(), name: name.clone() });
                    })))
                    .child(button(("purge-one", i), "删除").danger().on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(TrashEvent::Purge { ids: vec![id_del.clone()], all: false });
                    }))),
            );
        }
        out
    }

    fn preview_box(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let c = colors(cx);
        let preview = self.preview.as_ref()?;
        let (title, body) = match preview {
            TrashPreview::Loading(name) => (name.clone(), "正在读取……".to_owned()),
            TrashPreview::Note { name, text } => (name.clone(), text.clone()),
            TrashPreview::Text { name, text, truncated } => {
                let note = if *truncated { "\n\n……（仅预览前 64 KB）" } else { "" };
                (name.clone(), format!("{text}{note}"))
            }
        };
        Some(
            div()
                .flex_none()
                .h(px(200.))
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(c.strong_line)
                .bg(c.band)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .px(px(12.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(c.line)
                        .child(div().flex_1().font_weight(bold()).truncate().child(format!("预览：{title}")))
                        .child(button("trash-preview-close", "关闭").on_click(cx.listener(|this, _, _, cx| {
                            this.preview_id = None;
                            this.preview = None;
                            cx.notify();
                        }))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .px(px(12.))
                        .py(px(8.))
                        .font_family(gpui_kit::component::Theme::global(cx).mono_font_family.clone())
                        .text_size(SMALL)
                        .child(body),
                ),
        )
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
        if self.filter.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("按文件名、客户或项目筛选回收站"));
            let sub = cx.subscribe_in(&input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.filter_text = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            self.filter = Some(input);
            self._sub = Some(sub);
        }
        let c = colors(cx);
        let total = self.all_entries().len();
        let count = self.visible_indices().len();
        let old: Vec<String> = self.all_entries().iter().filter(|e| is_old(e)).map(|e| e.trash_id.clone()).collect();
        let unreadable = self.overview.as_ref().map_or(0, |o| o.unreadable_trash.len());
        let narrow = window.viewport_size().width <= px(680.);
        let old_count = old.len();
        let selected_count = self.selected.len();
        let selected_restore: Vec<(String, String)> = self
            .all_entries()
            .iter()
            .filter(|e| self.selected.contains(&e.trash_id))
            .map(|e| (e.trash_id.clone(), e.name.clone()))
            .collect();
        let selected_ids: Vec<String> = self.selected.iter().cloned().collect();
        let list = if total == 0 {
            blank("回收站是空的", "删除的文件会先放在这里。", cx).into_any_element()
        } else if count == 0 {
            blank("没有匹配的条目", "换个筛选词试试。", cx).into_any_element()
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
                    .when(selected_count > 0, |d| {
                        d.child(button("restore-selected", format!("恢复选中 {selected_count} 个")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.selected.clear();
                                cx.emit(TrashEvent::RestoreMany(selected_restore.clone()));
                            }),
                        ))
                        .child(
                            button("purge-selected", format!("删除选中 {selected_count} 个")).danger().on_click(
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(TrashEvent::Purge { ids: selected_ids.clone(), all: false });
                                }),
                            ),
                        )
                    })
                    .when(old_count > 0 && old_count < total, |d| {
                        d.child(button("purge-old", format!("只删超过 {OLD_DAYS} 天的 {old_count} 个")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(TrashEvent::Purge { ids: old.clone(), all: false });
                            }),
                        ))
                    })
                    .child(button("purge", "清空回收站").danger().disabled(total == 0).on_click(cx.listener(
                        |this, _, _, cx| {
                            let ids = this.all_entries().iter().map(|e| e.trash_id.clone()).collect();
                            cx.emit(TrashEvent::Purge { ids, all: true });
                        },
                    ))),
            )
            .child(note(cx).child("删除的文件都先放在这里，不会自动清空。清空只能在界面上操作，agent 不能执行。"))
            .when(total > 0, |d| {
                d.children(self.filter.as_ref().map(|input| {
                    div().max_w(px(360.)).child(
                        Input::new(input)
                            .id("trash-filter")
                            .aria_label("筛选回收站")
                            .h(px(32.))
                            .bg(c.field)
                            .cleanable(true),
                    )
                }))
            })
            .when(unreadable > 0, |d| {
                d.child(
                    div()
                        .text_size(SMALL)
                        .child(format!("另有 {unreadable} 个条目读不出来，没有动它们，位置见底栏的提示。")),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .bg(c.card)
                    .border_1()
                    .border_color(c.line)
                    .px(px(12.))
                    .child(list)
                    .children(self.preview_box(cx)),
            )
            .child(div().flex_none().bg(c.card).border_1().border_color(c.line).p(px(14.)).child(self.versions(cx)))
    }
}

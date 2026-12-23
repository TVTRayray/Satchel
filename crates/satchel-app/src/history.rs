//! “版本”标签页：旧版本清单、与当前内容的差别、全文。恢复由主窗口执行。

use crate::{
    load::{self, Comparison, Content, Options, TEXT_LIMIT},
    preview::when,
    store::Store,
    theme::{bold, colors, note},
    widgets::{Probe as _, blank, button, focus_frame, tool},
};
use gpui_kit::{
    AnyElement, Context, Entity, EventEmitter, Role, Task, Window,
    component::{
        diff::{Diff, DiffFile, DiffHunkSeparator, DiffState},
        input::{Editor, EditorState},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::*,
    px, relative,
};
use satchel_core::{Error, FileInfo, Satchel, Target, VersionRecord};

pub enum HistoryEvent {
    Revert(u32),
    /// 用外部软件打开这一版。
    Open(u32),
}

enum Shown {
    Loading,
    Changes(Entity<DiffState>, Option<&'static str>),
    Text(Entity<EditorState>),
    Note(String),
}

pub struct History {
    store: Store,
    file: FileInfo,
    /// 旧的在前。
    versions: Option<Result<Vec<VersionRecord>, String>>,
    picked: Option<u32>,
    /// 显示全文，而不是与当前内容的差别。
    full: bool,
    shown: Shown,
    _list: Task<()>,
    _show: Task<()>,
}

impl EventEmitter<HistoryEvent> for History {}

pub fn target(file: &FileInfo) -> Target {
    let project = satchel_core::ProjectName::new(&file.client, &file.project).ok();
    Target { file: file.id.clone(), project, expected: None }
}

enum Prepared {
    Patch(String, Option<&'static str>),
    Text(load::TextDoc),
    Note(String),
}

/// 在后台线程执行。
fn prepare(satchel: &Satchel, file: &FileInfo, version: u32, full: bool) -> Result<Prepared, Error> {
    let target = target(file);
    let mut old = satchel.read(&target, Some(version))?;
    let note = |text: &str| Ok(Prepared::Note(text.into()));
    if old.size == 0 && full {
        return note("这一版是空的。");
    }
    if full {
        return Ok(match load::load(file, old, &Options { source: true, ..Options::default() }) {
            Ok(Content::Text(doc)) => Prepared::Text(doc),
            Ok(_) => Prepared::Note("这种内容不能在这里显示，可以用外部软件打开这一版。".into()),
            Err(e) => Prepared::Note(e),
        });
    }
    let mut new = satchel.read(&target, None)?;
    if old.size.max(new.size) > TEXT_LIMIT {
        return note("内容超过 5 MB，不能对比。可以看全文，或用外部软件打开这一版。");
    }
    Ok(match load::compare(&old.bytes()?.0, &new.bytes()?.0) {
        Comparison::Patch(patch, aside) => Prepared::Patch(patch, aside),
        Comparison::Note(text) => Prepared::Note(text.into()),
    })
}

impl History {
    pub fn new(store: Store, file: FileInfo, window: &mut Window, cx: &mut Context<Self>) -> History {
        let mut this = History {
            store,
            file,
            versions: None,
            picked: None,
            full: false,
            shown: Shown::Loading,
            _list: Task::ready(()),
            _show: Task::ready(()),
        };
        this.reload(window, cx);
        this
    }

    /// 文件更新了：清单和差别都要重来。
    pub fn follow(&mut self, file: &FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        let key = |f: &FileInfo| (f.id.clone(), f.revision.clone(), f.keeps_versions);
        let changed = key(&self.file) != key(file);
        self.file = file.clone();
        if changed {
            self.reload(window, cx);
        }
        cx.notify();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (store, target) = (self.store.clone(), target(&self.file));
        self._list = cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.run(|s| s.versions(&target)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                let list = result.map(|v| v.versions).map_err(|e| e.to_string());
                let numbers = list.iter().flatten().map(|v| v.n).collect::<Vec<_>>();
                this.versions = Some(list);
                let kept = this.picked.filter(|n| numbers.contains(n));
                this.pick(kept.or(numbers.last().copied()), window, cx);
            });
        });
    }

    fn pick(&mut self, version: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = version;
        cx.notify();
        let Some(n) = version else { return };
        let (store, file, full) = (self.store.clone(), self.file.clone(), self.full);
        self._show = cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.run(|s| prepare(s, &file, n, full)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.shown = match result {
                    Ok(Prepared::Patch(patch, aside)) => this.changes(&patch, aside, cx),
                    Ok(Prepared::Text(doc)) => {
                        let wrap = doc.text.len() <= load::SMALL_TEXT;
                        Shown::Text(cx.new(|cx| {
                            let mut state = EditorState::new(window, cx)
                                .language(doc.language)
                                .soft_wrap(wrap)
                                .searchable(false)
                                .replaceable(false);
                            state.set_value(doc.text, window, cx);
                            state
                        }))
                    }
                    Ok(Prepared::Note(text)) => Shown::Note(text),
                    Err(e) => Shown::Note(e.to_string()),
                };
                cx.notify();
            });
        });
    }

    fn changes(&self, patch: &str, aside: Option<&'static str>, cx: &mut Context<Self>) -> Shown {
        let language = crate::kind::language(&self.file.name);
        match DiffFile::parse(patch) {
            Ok(files) => {
                let files = files.into_iter().map(|f| f.with_language(language)).collect::<Vec<_>>();
                Shown::Changes(cx.new(|cx| DiffState::new(files, cx)), aside)
            }
            Err(e) => Shown::Note(format!("差别显示不出来：{e}")),
        }
    }

    fn set_full(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.full != full {
            self.full = full;
            self.shown = Shown::Loading;
            self.pick(self.picked, window, cx);
        }
    }

    /// 现在显示的内容，还没准备好时为空。
    #[cfg(test)]
    pub fn text(&self, cx: &gpui_kit::App) -> Option<String> {
        match &self.shown {
            Shown::Loading => None,
            Shown::Changes(_, aside) => Some(format!("改动{}", aside.unwrap_or_default())),
            Shown::Text(editor) => Some(editor.read(cx).value().to_string()),
            Shown::Note(text) => Some(text.clone()),
        }
    }

    fn row(&self, version: &VersionRecord, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let n = version.n;
        let on = self.picked == Some(n);
        let frame = focus_frame(cx);
        div()
            .id(("version", n as usize))
            .role(Role::ListBoxOption)
            .aria_label(format!("第 {n} 版"))
            .aria_selected(on)
            .test_support()
            .tab_index(0)
            .focus_visible(|s| s.shadow(frame))
            .flex()
            .gap(px(12.))
            .px(px(14.))
            .py(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(c.hover))
            .when(on, |d| d.bg(c.selected).font_weight(bold()))
            .child(div().w(px(72.)).flex_none().child(format!("第 {n} 版")))
            .child(div().flex_1().min_w_0().truncate().child(format!(
                "{}　{}",
                when(version.written_at),
                version.written_by
            )))
            .child(note(cx).flex_none().child(load::size(version.size)))
            .on_click(cx.listener(move |this, _, window, cx| this.pick(Some(n), window, cx)))
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.shown {
            Shown::Loading => blank("正在读取……", "", cx).into_any_element(),
            Shown::Note(text) => {
                let note = div().id("version-note").aria_label(text.clone()).test_support();
                note.px(px(14.)).py(px(16.)).child(text.clone()).into_any_element()
            }
            Shown::Changes(state, aside) => {
                let diff = Diff::new(state)
                    .header_visible(false)
                    .hunk_separator(DiffHunkSeparator::Simple)
                    .size_full()
                    .border_0();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .children(aside.map(|text| note(cx).flex_none().px(px(14.)).py(px(6.)).child(text)))
                    .child(div().flex_1().min_h_0().child(diff))
                    .into_any_element()
            }
            Shown::Text(editor) => {
                Editor::new(editor).h(relative(1.)).bordered(false).readonly(true).into_any_element()
            }
        }
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let base = div().size_full().flex().flex_col();
        let versions = match &self.versions {
            _ if !self.file.keeps_versions => {
                return base.child(blank("这个文件不留旧版本", "日志和超过 50 MB 的文件都不留。", cx));
            }
            None => return base.child(blank("正在读取……", "", cx)),
            Some(Err(e)) => return base.child(blank("旧版本读不出来", e.clone(), cx)),
            Some(Ok(list)) if list.is_empty() => {
                return base.child(blank("还没有旧版本", "内容被修改时，会先留下修改前的样子。", cx));
            }
            Some(Ok(list)) => list,
        };
        let now = format!("{}　{}", when(self.file.changed_at), self.file.changed_by);
        let rows = versions.iter().rev().map(|v| self.row(v, cx).into_any_element()).collect::<Vec<_>>();
        let list = div()
            .id("versions")
            .role(Role::ListBox)
            .aria_label("旧版本")
            .test_support()
            .flex_none()
            .max_h(px(190.))
            .overflow_y_scrollbar()
            .border_b_1()
            .border_color(c.line)
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(5.))
                    .child(div().w(px(72.)).flex_none().child("当前"))
                    .child(div().flex_1().min_w_0().truncate().child(now))
                    .child(note(cx).flex_none().child(load::size(self.file.size))),
            )
            .children(rows);
        let Some(n) = self.picked else { return base.child(list) };
        let actions = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .border_b_1()
            .border_color(c.line)
            .child(
                tool("version-changes", "与当前的差别", Some(!self.full))
                    .on_click(cx.listener(|this, _, window, cx| this.set_full(false, window, cx))),
            )
            .child(
                tool("version-full", "全文", Some(self.full))
                    .on_click(cx.listener(|this, _, window, cx| this.set_full(true, window, cx))),
            )
            .child(div().flex_1())
            .child(
                button("version-open", "用外部软件打开")
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(HistoryEvent::Open(n)))),
            )
            .child(
                button("version-revert", format!("恢复第 {n} 版"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(HistoryEvent::Revert(n)))),
            );
        base.child(list).child(actions).child(div().flex_1().min_h_0().child(self.body(cx)))
    }
}

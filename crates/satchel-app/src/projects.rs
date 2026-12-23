//! 项目登记页和它的表单：登记、改信息、增减代码目录，装卸提交前检查。真正的改动由主窗口执行。

use crate::{
    forms::{choose_folder, entry, field, footer, hold_focus, problem, text_field},
    store::Store,
    theme::{bold, colors, note},
    widgets::{Probe as _, blank, button, heading},
};
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Subscription, Task, Window,
    component::{
        Disableable as _, Sizable as _, WindowExt as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        input::{InputEvent, InputState},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::*,
    px,
};
use satchel_core::{
    BrokenProject, DEFAULT_CLIENT, Error, HookState, Overview, Project, ProjectName, Registration, Satchel, expand,
    hook_state, printable,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    rc::Rc,
};

pub enum ProjectsEvent {
    /// 窄窗口里回到文件列表。
    Back,
    /// 登记新项目，或给已有资料的项目补上登记。
    Register(Option<ProjectName>),
    Edit(Project),
    Unregister {
        name: ProjectName,
        /// 登记文件读不出来，只是挪开它。
        broken: bool,
    },
    Hook {
        dir: PathBuf,
        on: bool,
    },
}

/// 代码目录在磁盘上的样子。
#[derive(Clone)]
struct Folder {
    exists: bool,
    hook: HookState,
}

pub struct ProjectsPage {
    overview: Option<Rc<Overview>>,
    /// 还没看过的不在里面。
    folders: BTreeMap<PathBuf, Folder>,
    _look: Task<()>,
}

impl EventEmitter<ProjectsEvent> for ProjectsPage {}

/// 有资料、但没有登记的项目。
fn unregistered(overview: &Overview) -> Vec<ProjectName> {
    let named = |client: &str, name: &str| ProjectName { client: client.into(), name: name.into() };
    let mut found: BTreeSet<ProjectName> = overview.tasks.iter().map(|(p, _)| p.clone()).collect();
    found.extend(overview.files.iter().map(|f| named(&f.client, &f.project)));
    found.extend(overview.trash.iter().map(|t| named(&t.client, &t.project)));
    for known in overview.projects.iter().map(|p| &p.name).chain(overview.broken_projects.iter().map(|b| &b.name)) {
        found.remove(known);
    }
    found.into_iter().collect()
}

impl ProjectsPage {
    pub fn new() -> ProjectsPage {
        ProjectsPage { overview: None, folders: BTreeMap::new(), _look: Task::ready(()) }
    }

    /// 打开这一页，或资料有变化时调用。
    pub fn show(&mut self, overview: Rc<Overview>, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = overview.projects.iter().flat_map(|p| &p.repos).map(|r| r.dir.clone()).collect();
        self.overview = Some(overview);
        self._look = cx.spawn(async move |this, cx| {
            let look = async move {
                let look = |dir: PathBuf| {
                    let folder = Folder { exists: dir.is_dir(), hook: hook_state(&dir) };
                    (dir, folder)
                };
                dirs.into_iter().map(look).collect()
            };
            let folders = cx.background_executor().spawn(look).await;
            _ = this.update(cx, |this, cx| {
                this.folders = folders;
                cx.notify();
            });
        });
        cx.notify();
    }

    fn folder(&self, i: usize, dir: &PathBuf, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let danger = colors(cx).danger;
        let folder = self.folders.get(dir);
        let act = |label: &'static str, on: bool| {
            let dir = dir.clone();
            button(("hook", i), label)
                .small()
                .h(px(26.))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(ProjectsEvent::Hook { dir: dir.clone(), on })))
        };
        let (text, action) = match folder {
            None => (String::new(), None),
            Some(Folder { exists: false, .. }) => ("目录不在了".to_owned(), None),
            Some(Folder { hook, .. }) => match hook {
                HookState::NoRepo => ("不是 git 仓库".into(), None),
                HookState::Off => ("没有装提交前检查".into(), Some(act("安装", true))),
                HookState::On => ("提交前检查已装好".into(), Some(act("去掉", false))),
                HookState::Outdated => ("提交前检查是旧的，或被改过".into(), Some(act("重装", true))),
                HookState::Unusable(why) => (format!("装不了提交前检查：{}", printable(why)), None),
            },
        };
        let missing = folder.is_some_and(|f| !f.exists);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.))
            .min_h(px(30.))
            .child(div().min_w_0().child(printable(&dir.display().to_string())))
            .child(
                note(cx)
                    .id(("hook-state", i))
                    .aria_label(text.clone())
                    .test_support()
                    .min_w_0()
                    .when(missing, |d| d.text_color(danger))
                    .child(text),
            )
            .children(action)
    }
}

/// 一个项目占一块：名称和按钮一行，下面是代码目录或说明。
fn block(name: &ProjectName, extra: impl Into<SharedString>, cx: &App) -> (gpui_kit::Div, gpui_kit::Div) {
    let title = format!("{} / {}", printable(&name.client), printable(&name.name));
    let line = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(div().min_w_0().font_weight(bold()).child(title))
        .child(note(cx).flex_1().child(extra.into()));
    (div().flex().flex_col().gap(px(4.)).py(px(12.)).border_b_1().border_color(colors(cx).line), line)
}

impl Render for ProjectsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width <= px(680.);
        let Some(overview) = self.overview.clone() else { return div().into_any_element() };
        let count = |p: &ProjectName| {
            let files = overview.files.iter().filter(|f| f.client == p.client && f.project == p.name).count();
            format!("{files} 个文件")
        };
        let mut rows = Vec::new();
        let mut dirs = 0;
        for (i, project) in overview.projects.iter().enumerate() {
            let (body, line) = block(&project.name, count(&project.name), cx);
            let (edit, name) = (project.clone(), project.name.clone());
            let line = line
                .child(
                    button(("project-edit", i), "编辑")
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ProjectsEvent::Edit(edit.clone())))),
                )
                .child(button(("project-remove", i), "取消登记").on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ProjectsEvent::Unregister { name: name.clone(), broken: false });
                })));
            let mut folders = Vec::new();
            for repo in &project.repos {
                folders.push(self.folder(dirs, &repo.dir, cx));
                dirs += 1;
            }
            let none = project.repos.is_empty().then(|| note(cx).child("没有代码目录，只存放资料"));
            rows.push(body.child(line).children(folders).children(none));
        }
        for (i, BrokenProject { name, message }) in overview.broken_projects.iter().enumerate() {
            let (body, line) = block(name, "登记读不出来", cx);
            let gone = name.clone();
            let line =
                line.child(button(("broken-remove", i), "挪开登记文件").on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ProjectsEvent::Unregister { name: gone.clone(), broken: true })
                })));
            rows.push(body.child(line).child(div().text_color(colors(cx).danger).child(printable(message))));
        }
        for (i, name) in unregistered(&overview).into_iter().enumerate() {
            let (body, line) = block(&name, count(&name), cx);
            let hint = "有资料，但没有登记，agent 不能使用它";
            let line = line.child(
                button(("project-claim", i), "登记")
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(ProjectsEvent::Register(Some(name.clone()))))),
            );
            rows.push(body.child(line).child(note(cx).child(hint)));
        }
        let list = if rows.is_empty() {
            blank("还没有登记项目", "点“登记项目”，选好代码目录就可以了。", cx).into_any_element()
        } else {
            div().flex().flex_col().children(rows).into_any_element()
        };
        div()
            .id("projects-page")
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
                            button("projects-back", "返回")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ProjectsEvent::Back))),
                        )
                    })
                    .child(heading("项目登记").flex_1())
                    .child(
                        button("register", "登记项目")
                            .primary()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ProjectsEvent::Register(None)))),
                    ),
            )
            .child(note(cx).child(
                "agent 在代码目录或它的 worktree 里运行命令时，按这里的登记判断文件存到哪个项目。\
                 提交前检查只写在本地 .git/hooks 里，拦下新增的文档、日志、Office 和 PDF。",
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .border_t_1()
                    .border_color(colors(cx).line)
                    .child(div().size_full().overflow_y_scrollbar().child(list)),
            )
            .into_any_element()
    }
}

// ---- 登记和编辑 ----

pub struct Registered {
    pub project: ProjectName,
    /// 登记办成了，但有些附带的事没办成。
    pub notes: Vec<String>,
    pub edited: bool,
}

pub struct ProjectForm {
    store: Store,
    /// 正在改的项目；登记新项目时没有。
    editing: Option<Project>,
    client: Entity<InputState>,
    name: Entity<InputState>,
    dirs: Vec<PathBuf>,
    /// 手工输入的目录。
    typed: Entity<InputState>,
    hook: bool,
    pub busy: bool,
    problem: Option<String>,
    focus: FocusHandle,
    _keep: Vec<Subscription>,
}

impl EventEmitter<Registered> for ProjectForm {}

impl Focusable for ProjectForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ProjectForm {
    /// `name` 是给已有资料补登记时的项目，名称先填好。
    pub fn new(
        store: Store,
        editing: Option<Project>,
        name: Option<ProjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ProjectForm {
        let name = editing.as_ref().map(|p| p.name.clone()).or(name);
        let (client, name) = name.map_or((DEFAULT_CLIENT.into(), String::new()), |p| (p.client, p.name));
        let client = entry(client, window, cx);
        let name = entry(name, window, cx);
        name.update(cx, |i, cx| i.set_placeholder("不填就用代码目录的名称", window, cx));
        let typed = entry("", window, cx);
        typed.update(cx, |i, cx| i.set_placeholder("~/Projects/……", window, cx));
        let mut _keep = vec![hold_focus(window, cx)];
        for input in [&client, &name] {
            _keep.push(cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            }));
        }
        _keep.push(cx.subscribe_in(&typed, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                // 没填目录时按回车就是确定。
                if this.typed.read(cx).value().trim().is_empty() {
                    this.submit(window, cx);
                } else {
                    this.add_typed(window, cx);
                }
            }
        }));
        let dirs = editing.iter().flat_map(|p| &p.repos).map(|r| r.dir.clone()).collect();
        let focus = cx.focus_handle();
        ProjectForm { store, editing, client, name, dirs, typed, hook: true, busy: false, problem: None, focus, _keep }
    }

    fn add_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.problem = None;
        if !self.dirs.contains(&dir) {
            self.dirs.push(dir);
        }
        cx.notify();
    }

    /// 返回 `false` 表示填得不对，没有加上。
    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = self.typed.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return true;
        }
        match expand(text.as_ref()) {
            Ok(dir) => {
                self.typed.update(cx, |i, cx| i.set_value("", window, cx));
                self.add_dir(dir, cx);
                true
            }
            Err(e) => {
                self.problem = Some(e.to_string());
                cx.notify();
                false
            }
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose_folder(window, cx, |this: &mut Self, answer, _, cx| match answer {
            Ok(dir) => this.add_dir(dir, cx),
            Err(e) => {
                this.problem = Some(e);
                cx.notify();
            }
        });
    }

    fn is_new(&self, dir: &PathBuf) -> bool {
        self.editing.as_ref().is_none_or(|p| p.repos.iter().all(|r| &r.dir != dir))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.add_typed(window, cx) {
            return;
        }
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (client, name) = (read(&self.client), read(&self.name));
        if client.is_empty() {
            self.problem = Some("先填客户，自己的项目填“个人”。".into());
            return cx.notify();
        }
        if name.is_empty() && (self.dirs.is_empty() || self.editing.is_some()) {
            self.problem = Some("先填项目名。".into());
            return cx.notify();
        }
        let (editing, dirs, hook) = (self.editing.clone(), self.dirs.clone(), self.hook);
        let edited = editing.is_some();
        self.busy = true;
        self.problem = None;
        cx.notify();
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let work = async move { store.run(|s| save(s, editing.as_ref(), client, name, dirs, hook)) };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((project, notes)) => {
                        cx.emit(Registered { project, notes, edited });
                        window.close_dialog(cx);
                    }
                    Err(e) => this.problem = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// 写登记，再给新加的 git 仓库装提交前检查。装不上不影响登记，只说明原因。
fn save(
    satchel: &Satchel,
    editing: Option<&Project>,
    client: String,
    name: String,
    dirs: Vec<PathBuf>,
    hook: bool,
) -> Result<(ProjectName, Vec<String>), Error> {
    let (project, mut notes) = match editing {
        Some(old) => {
            let done = satchel.edit_project(&old.name, &ProjectName { client, name }, &dirs)?;
            (done.project, done.notes)
        }
        None => {
            // 核心库遇到同名项目会往里追加目录。在“登记项目”里这多半是没注意到已经有了。
            let named = Some(name).filter(|n| !n.is_empty());
            let taken = named.as_ref().map(|name| ProjectName { client: client.clone(), name: name.clone() });
            let known = satchel.projects()?.projects;
            if let Some(taken) = taken.filter(|t| known.iter().any(|p| &p.name == t)) {
                return Err(Error::Exists(format!(
                    "“{} / {}”已经登记过，请在列表里编辑它。",
                    taken.client, taken.name
                )));
            }
            (satchel.register(&Registration { client: Some(client), name: named, repos: dirs })?, Vec::new())
        }
    };
    let known = |dir: &PathBuf| editing.is_some_and(|p| p.repos.iter().any(|r| &r.dir == dir));
    for repo in project.repos.iter().filter(|r| hook && !known(&r.dir)) {
        if !matches!(hook_state(&repo.dir), HookState::NoRepo | HookState::On)
            && let Err(e) = satchel.set_hook(&repo.dir, true)
        {
            notes.push(format!("提交前检查没有装上：{e}"));
        }
    }
    Ok((project.name, notes))
}

impl Render for ProjectForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.dirs.iter().enumerate().map(|(i, dir)| {
            let drop =
                button(("dir-drop", i), "去掉").disabled(self.busy).on_click(cx.listener(move |this, _, _, cx| {
                    this.dirs.remove(i);
                    cx.notify();
                }));
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(printable(&dir.display().to_string())))
                .child(drop)
        });
        let rows = rows.collect::<Vec<_>>();
        let typed = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(div().flex_1().min_w(px(180.)).child(text_field(&self.typed, "dir", "代码目录", cx)))
            .child(
                button("choose-dir", "选择目录")
                    .track_focus(&self.focus)
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
            );
        let dirs = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().max_h(px(200.)).overflow_y_scrollbar().flex().flex_col().gap(px(8.)).children(rows))
            .child(typed);
        let adding = self.dirs.iter().any(|d| self.is_new(d));
        let hook = Checkbox::new("form-hook")
            .label("给新加的 git 仓库装上提交前检查")
            .checked(self.hook)
            .disabled(self.busy)
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                this.hook = *on;
                cx.notify();
            }));
        let (ok, busy, hint) = match &self.editing {
            Some(_) => ("保存", "正在保存……", "改客户或项目名时，资料、旧版本和回收站都跟着走。"),
            None => ("登记", "正在登记……", "仓库里已有的文件不会移动。"),
        };
        div()
            .id("project-form")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("代码目录（可以有多个，只存放资料的项目不用填）", dirs, cx))
            .child(field("客户", text_field(&self.client, "client", "客户", cx), cx))
            .child(field("项目", text_field(&self.name, "project-name", "项目", cx), cx))
            .when(adding || self.editing.is_none(), |d| d.child(hook))
            .child(note(cx).child(hint))
            .children(self.problem.as_ref().map(|p| problem(p, cx)))
            .child(
                footer()
                    .child(
                        button("form-cancel", "取消")
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        button("form-ok", if self.busy { busy } else { ok })
                            .primary()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

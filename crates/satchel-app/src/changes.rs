//! 主窗口里的改动：新增、改名、删除、恢复、清理，以及离开编辑之前的询问、结果提示和撤销。

use crate::{
    forms::{
        self, AddEvent, AddForm, Ask, BatchMoveForm, BatchTagForm, Choice, MoveForm, NO_PICTURE, NameForm, Preset,
        Relocated, Spot, TaskMoveForm,
    },
    history, kind,
    listing::Place,
    load::size,
    preview::PreviewEvent,
    projects::{ProjectForm, ProjectsEvent, Registered},
    settings::{RootEvent, RootForm, SettingsEvent},
    shell::{Page, Shell},
    theme::{self, colors},
    trash::TrashEvent,
    widgets::{Probe as _, button},
};
use gpui_kit::{
    Context, IntoElement, Role, Subscription, Task, WeakEntity, Window, component::WindowExt as _, div, prelude::*, px,
};
use satchel_core::{Cleanup, Destination, Error, FileInfo, Project, ProjectName, Satchel, Target};
use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, rc::Rc, time::Duration};

type Then = Box<dyn FnOnce(&mut Shell, &mut Window, &mut Context<Shell>)>;
/// 撤销要做的事。做完后转到返回的那个文件。
type Undo = Box<dyn FnOnce(&Satchel) -> satchel_core::Result<FileInfo> + Send>;

/// 一次操作的结果，浮在窗口下方。
struct Toast {
    text: String,
    failed: bool,
    undo: Option<Undo>,
}

/// 等着在列表里出现、然后要打开的文件。
pub struct Reveal {
    pub id: String,
    /// 打开后直接开始编辑。
    pub edit: bool,
}

/// 主窗口里与改动有关的状态。
#[derive(Default)]
pub struct Changes {
    toast: Option<Toast>,
    /// 提示显示一会儿就收起；出错的不自动收。
    _fade: Option<Task<()>>,
    pub reveal: Option<Reveal>,
    /// 保存之后接着做的事。
    after_save: Option<Then>,
    asking: Option<WeakEntity<Ask>>,
    /// 正在复制存放目录。
    moving: bool,
    _form: Option<Subscription>,
}

impl Shell {
    // ---- 提示 ----

    fn say(&mut self, text: impl Into<String>, undo: Option<Undo>, window: &mut Window, cx: &mut Context<Self>) {
        const SHORT: Duration = Duration::from_millis(3500);
        const LONG: Duration = Duration::from_secs(8);
        let time = if undo.is_some() { LONG } else { SHORT };
        self.changes.toast = Some(Toast { text: text.into(), failed: false, undo });
        self.changes._fade = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(time).await;
            _ = this.update(cx, |this, cx| {
                this.changes.toast = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fail(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.changes._fade = None;
        self.changes.toast = Some(Toast { text: text.into(), failed: true, undo: None });
        cx.notify();
    }

    pub fn toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let c = colors(cx);
        let toast = self.changes.toast.as_ref()?;
        let undo = toast.undo.is_some().then(|| {
            button("undo", "撤销").on_click(cx.listener(|this, _, window, cx| {
                if let Some(undo) = this.changes.toast.take().and_then(|t| t.undo) {
                    this.perform(window, cx, undo, |this, file, window, cx| {
                        this.changes.reveal = Some(Reveal { id: file.id, edit: false });
                        this.say("已撤销", None, window, cx);
                    });
                }
            }))
        });
        let close = button("toast-close", "关闭").on_click(cx.listener(|this, _, _, cx| {
            this.changes.toast = None;
            cx.notify();
        }));
        let text = div()
            .id("toast")
            .role(if toast.failed { Role::Alert } else { Role::Status })
            .aria_label(toast.text.clone())
            .test_support()
            .min_w_0()
            .when(toast.failed, |d| d.text_color(c.danger))
            .child(toast.text.clone());
        let stripe = if toast.failed { c.danger } else { c.accent };
        let bar = div()
            .relative()
            .flex()
            .items_center()
            .gap(px(12.))
            .max_w(px(640.))
            .pl(px(17.))
            .pr(px(14.))
            .py(px(9.))
            .border_1()
            .border_color(c.strong_line)
            .bg(c.card)
            .shadow_md()
            .occlude()
            .child(div().absolute().left_0().top_0().bottom_0().w(px(3.)).bg(stripe))
            .child(text)
            .children(undo)
            .child(close);
        Some(div().absolute().bottom(px(14.)).left_0().right_0().px(px(14.)).flex().justify_center().child(bar))
    }

    // ---- 执行 ----

    /// 在后台做一件事，做完扫描一遍。出错时说明原因，不会悄悄没了下文。
    fn perform<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Satchel) -> satchel_core::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.attempt(window, cx, work, |this, result, window, cx| match result {
            Ok(value) => done(this, value, window, cx),
            Err(e) => this.fail(format!("没有完成：{}", forms::explain(&e)), cx),
        });
    }

    fn attempt<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Satchel) -> satchel_core::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, satchel_core::Result<T>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { store.run(work) }).await;
            _ = this.update_in(cx, |this, window, cx| {
                done(this, result, window, cx);
                this.request_refresh();
            });
        })
        .detach();
    }

    /// 离开正在编辑的内容之前调用。有未保存的修改时先问，选了保存或不保存才接着做 `then`。
    ///
    /// 返回 `true` 表示已经做了，`false` 表示在等用户回答。
    pub fn guard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        // 已经在保存了，问“要不要保存”没有意义：存好再走，没存成就留下。
        if self.preview.read(cx).saving() {
            self.changes.after_save = Some(Box::new(then));
            return false;
        }
        self.changes.after_save = None;
        if !self.preview.read(cx).dirty(cx) {
            if self.preview.read(cx).editing() {
                self.preview.update(cx, |p, cx| p.close_edit(window, cx));
            }
            then(self, window, cx);
            return true;
        }
        if self.changes.asking.as_ref().is_some_and(|ask| ask.upgrade().is_some()) && window.has_active_dialog(cx) {
            return false;
        }
        // 点了别处才走到这里，焦点可能已经离开。选“取消”时要回到正在改的地方。
        self.preview.update(cx, |p, cx| p.focus_body(window, cx));
        let name = self.preview.read(cx).file().map(|f| f.name.clone()).unwrap_or_default();
        let then: Rc<RefCell<Option<Then>>> = Rc::new(RefCell::new(Some(Box::new(then))));
        let shell = cx.entity().downgrade();
        let choice = |id, label: &str, act: fn(&mut Shell, Then, &mut Window, &mut Context<Shell>)| {
            let (shell, then) = (shell.clone(), then.clone());
            Choice::new(id, label, move |window, cx| {
                if let Some(then) = then.borrow_mut().take() {
                    _ = shell.update(cx, |shell, cx| act(shell, then, window, cx));
                }
            })
        };
        let choices = vec![
            Choice::cancel(),
            choice("ask-discard", "不保存", |shell, then, window, cx| {
                shell.preview.update(cx, |p, cx| p.close_edit(window, cx));
                then(shell, window, cx);
            }),
            choice("ask-save", "保存", |shell, then, window, cx| {
                shell.changes.after_save = Some(then);
                shell.preview.update(cx, |p, cx| p.save(window, cx));
            }),
        ];
        let ask = Ask::open("保存修改？", format!("“{name}”有未保存的修改。"), choices, window, cx);
        self.changes.asking = Some(ask.downgrade());
        false
    }

    /// 关闭窗口之前问一声。返回能不能现在就关。
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let size = window.viewport_size();
        self.prefs.window_width = Some(f32::from(size.width));
        self.prefs.window_height = Some(f32::from(size.height));
        self.prefs.save();
        if self.changes.moving {
            self.say("正在更换存放路径，完成后再关窗口", None, window, cx);
            return false;
        }
        if !self.preview.read(cx).dirty(cx) {
            return true;
        }
        self.guard(window, cx, |_, window, _| window.remove_window())
    }

    pub fn preview_event(&mut self, event: &PreviewEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            PreviewEvent::Back => {
                self.guard(window, cx, |this, window, cx| {
                    this.detail_open = false;
                    window.focus(&this.list_focus, cx);
                    cx.notify();
                });
            }
            PreviewEvent::Navigate(place) => {
                let place = place.clone();
                self.go(place, window, cx);
            }
            PreviewEvent::Relocate => {
                self.guard(window, cx, |this, window, cx| this.relocate(window, cx));
            }
            PreviewEvent::Delete => self.delete(window, cx),
            PreviewEvent::Revert(n) => {
                let n = *n;
                self.guard(window, cx, move |this, window, cx| this.revert(n, window, cx));
            }
            PreviewEvent::Leave => {
                self.guard(window, cx, |_, _, _| {});
            }
            PreviewEvent::PasteImage => self.paste(window, cx),
            PreviewEvent::Saved { file, version } => {
                self.selected = Some(file.id.clone());
                self.gone = None;
                match version {
                    Some(n) => {
                        let undo = back_to(file, *n);
                        self.say(format!("已保存，修改前的内容留作第 {n} 版"), Some(undo), window, cx);
                    }
                    // 没有留下旧版本：文件原来不在，是新存进去的。
                    None => self.say(format!("已存入 {} / {}", place(file), file.name), None, window, cx),
                }
                self.request_refresh();
            }
            PreviewEvent::Stashed(version) => {
                let kept = version.map_or(String::new(), |n| format!("，你的修改留作第 {n} 版"));
                self.say(format!("已载入新内容{kept}"), None, window, cx);
                self.request_refresh();
            }
            PreviewEvent::EditClosed => {
                self.request_refresh();
                if let Some(then) = self.changes.after_save.take() {
                    then(self, window, cx);
                }
            }
            PreviewEvent::EditKept => {
                if self.changes.after_save.take().is_some() {
                    self.preview.update(cx, |p, cx| p.focus_body(window, cx));
                }
                self.request_refresh();
            }
        }
        cx.notify();
    }

    // ---- 新增 ----

    /// 表单一开始填现在所在的位置；在“全部文件”里时用选中文件的位置。
    fn preset(&self) -> Preset {
        let query = &self.listing.query;
        let (mut project, mut task) = query.place.parts();
        if project.is_none()
            && let Some(file) =
                self.selected.as_ref().and_then(|id| self.overview.as_ref()?.files.iter().find(|f| &f.id == id))
        {
            project = ProjectName::new(&file.client, &file.project).ok();
            task = Some(file.task.clone());
        }
        Preset { project, task, usage: query.usage, tags: Vec::new() }
    }

    fn add_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        fill: impl FnOnce(&mut AddForm, &mut Window, &mut Context<AddForm>),
    ) {
        let Some(overview) = self.overview.clone() else { return };
        if window.has_active_dialog(cx) {
            return;
        }
        if overview.projects.is_empty() {
            return self.fail("还没有登记项目，先在“项目登记”里登记一个。", cx);
        }
        let (store, preset) = (self.store.clone(), self.preset());
        let form = cx.new(|cx| AddForm::new(store, overview, preset, window, cx));
        form.update(cx, |form, cx| fill(form, window, cx));
        self.changes._form = Some(cx.subscribe_in(&form, window, |this, _, event, window, cx| {
            let AddEvent::Stored { files, notes, done, blank } = event;
            this.request_refresh();
            let Some(first) = files.first() else { return };
            if *done {
                window.close_dialog(cx);
            }
            // 正在改别的文件时不跳过去。
            if !this.preview.read(cx).dirty(cx) {
                this.changes.reveal = Some(Reveal { id: first.id.clone(), edit: *blank && files.len() == 1 });
            }
            let place = place(first);
            let what =
                if files.len() == 1 { format!("“{}”", first.name) } else { format!("{} 个文件", files.len()) };
            if notes.is_empty() {
                this.say(format!("已把{what}存入 {place}"), None, window, cx);
            } else {
                this.fail(format!("已把{what}存入 {place}。{}", notes.join("；")), cx);
            }
        }));
        forms::show("新增", &form, |form| form.busy, window, cx);
    }

    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_form(window, cx, |_, _, _| {});
    }

    pub fn add_in_place(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.go(place, window, cx);
        self.add(window, cx);
    }

    pub fn add_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.add_form(window, cx, |form, window, cx| form.add_paths(paths, window, cx));
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match forms::clipboard_picture(cx) {
            Some(picture) => self.add_form(window, cx, |form, window, cx| form.add_picture(picture, window, cx)),
            None => self.say(NO_PICTURE, None, window, cx),
        }
    }

    // ---- 左侧目录树管理（增、删、改名、移动） ----

    pub fn create_task_in(&mut self, project: ProjectName, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let prompt = format!("在“{} / {}”下新建任务：", project.client, project.name);
        NameForm::open_labeled(
            "新建任务",
            prompt,
            "任务名称",
            String::new(),
            "新建",
            move |task, window, cx| {
                _ = shell.update(cx, |this, cx| {
                    let (p, t) = (project.clone(), task.clone());
                    this.perform(
                        window,
                        cx,
                        move |s| s.create_task(&p, &t),
                        move |this, (), window, cx| {
                            this.expanded_projects.insert(project.clone());
                            this.go(Place::Task(project, task.clone()), window, cx);
                            this.say(format!("已新建任务“{task}”"), None, window, cx);
                        },
                    );
                });
            },
            window,
            cx,
        );
    }

    pub fn rename_or_move_task(
        &mut self,
        project: ProjectName,
        task: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(overview) = self.overview.clone() else { return };
        let shell = cx.entity().downgrade();
        let (from_p, from_t) = (project.clone(), task.clone());
        TaskMoveForm::open(
            overview,
            project,
            task,
            move |to_p, to_t, window, cx| {
                _ = shell.update(cx, |this, cx| {
                    let (fp, ft, tp, tt) = (from_p.clone(), from_t.clone(), to_p.clone(), to_t.clone());
                    this.perform(
                        window,
                        cx,
                        move |s| s.move_task(&fp, &ft, &tp, &tt),
                        move |this, (), window, cx| {
                            this.expanded_projects.insert(to_p.clone());
                            this.go(Place::Task(to_p, to_t.clone()), window, cx);
                            this.say(format!("已移动到任务“{to_t}”"), None, window, cx);
                        },
                    );
                });
            },
            window,
            cx,
        );
    }

    pub fn drop_move_task(
        &mut self,
        from_project: ProjectName,
        from_task: String,
        to_project: ProjectName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from_project == to_project {
            return;
        }
        let (fp, ft, tp, tt) = (from_project, from_task.clone(), to_project.clone(), from_task);
        self.perform(
            window,
            cx,
            move |s| s.move_task(&fp, &ft, &tp, &tt),
            move |this, (), window, cx| {
                this.expanded_projects.insert(to_project.clone());
                this.say(format!("已将任务移至 {} / {}", to_project.client, to_project.name), None, window, cx);
            },
        );
    }

    pub fn ask_delete_task(&mut self, project: ProjectName, task: String, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.overview.as_ref().map_or(0, |o| {
            o.files.iter().filter(|f| f.client == project.client && f.project == project.name && f.task == task).count()
        });
        let text = if count == 0 {
            format!("空任务“{task}”会被直接删除。")
        } else {
            format!("任务“{task}”里的 {count} 个文件会移入回收站（可随时恢复），随后删除该任务目录。")
        };
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                this.guard(window, cx, move |this, window, cx| {
                    let (p, t, name) = (project.clone(), task.clone(), task.clone());
                    this.perform(
                        window,
                        cx,
                        move |s| s.delete_task(&p, &t),
                        move |this, n, window, cx| {
                            let msg = if n == 0 {
                                format!("已删除任务“{name}”")
                            } else {
                                format!("已删除任务“{name}”，{n} 个文件已移入回收站")
                            };
                            this.say(msg, None, window, cx);
                        },
                    );
                });
            });
        };
        Ask::open(
            "删除任务？",
            text,
            vec![Choice::cancel(), Choice::new("ask-del-task", "删除任务", act).danger()],
            window,
            cx,
        );
    }

    pub fn edit_project_by_name(&mut self, name: ProjectName, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.overview.as_ref().and_then(|o| o.projects.iter().find(|p| p.name == name).cloned());
        match existing {
            Some(project) => self.project_form(Some(project), None, window, cx),
            None => self.project_form(None, Some(name), window, cx),
        }
    }

    pub fn register_for_client(&mut self, client: String, window: &mut Window, cx: &mut Context<Self>) {
        self.project_form(None, Some(ProjectName { client, name: String::new() }), window, cx);
    }

    pub fn ask_delete_project(&mut self, name: ProjectName, window: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .overview
            .as_ref()
            .map_or(0, |o| o.files.iter().filter(|f| f.client == name.client && f.project == name.name).count());
        let shown = format!("{} / {}", name.client, name.name);
        let text = format!("“{shown}”的 {count} 个文件会移入回收站（可随时恢复），同时取消项目登记并去掉提交前检查。");
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                this.guard(window, cx, move |this, window, cx| {
                    let target = name.clone();
                    let label = shown.clone();
                    this.manage(
                        window,
                        cx,
                        move |s| s.delete_project(&target),
                        move |(n, notes)| {
                            let msg = if n == 0 {
                                format!("已删除项目 {label}")
                            } else {
                                format!("已删除项目 {label}，{n} 个文件已移入回收站")
                            };
                            (msg, notes)
                        },
                    );
                });
            });
        };
        Ask::open(
            "删除项目？",
            text,
            vec![Choice::cancel(), Choice::new("ask-del-project", "删除项目", act).danger()],
            window,
            cx,
        );
    }

    pub fn rename_client_dialog(&mut self, client: String, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let from = client.clone();
        NameForm::open_labeled(
            "重命名客户",
            format!("将客户“{client}”下的所有项目移至新客户名："),
            "客户名称",
            client,
            "重命名",
            move |to, window, cx| {
                _ = shell.update(cx, |this, cx| {
                    let (f, t, label) = (from.clone(), to.clone(), to.clone());
                    this.perform(
                        window,
                        cx,
                        move |s| s.rename_client(&f, &t),
                        move |this, n, window, cx| {
                            if n > 0 {
                                this.go(Place::Client(label.clone()), window, cx);
                                this.say(format!("已重命名为“{label}”（共 {n} 个项目）"), None, window, cx);
                            }
                        },
                    );
                });
            },
            window,
            cx,
        );
    }

    pub fn ask_delete_client(&mut self, client: String, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.overview.as_ref().map_or(0, |o| o.files.iter().filter(|f| f.client == client).count());
        let text = format!("客户“{client}”下所有项目的 {count} 个文件都会移入回收站，并取消所有项目登记。");
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                this.guard(window, cx, move |this, window, cx| {
                    let target = client.clone();
                    let label = client.clone();
                    this.manage(
                        window,
                        cx,
                        move |s| s.delete_client(&target),
                        move |(n, notes)| (format!("已删除客户“{label}”，{n} 个文件已移入回收站"), notes),
                    );
                });
            });
        };
        Ask::open(
            "删除客户？",
            text,
            vec![Choice::cancel(), Choice::new("ask-del-client", "删除客户", act).danger()],
            window,
            cx,
        );
    }

    pub fn reveal_place_in_fm(&mut self, place: &Place, cx: &mut Context<Self>) {
        let Some(overview) = &self.overview else { return };
        let path = match place {
            Place::All => overview.root.clone(),
            Place::Client(c) => overview.root.join(c),
            Place::Project(p) => overview.root.join(&p.client).join(&p.name),
            Place::Task(p, t) => overview.root.join(&p.client).join(&p.name).join(t),
        };
        if let Err(e) = kind::open_folder(&path) {
            self.fail(e, cx);
        }
    }

    pub fn reveal_file_in_fm(&mut self, file: &FileInfo, cx: &mut Context<Self>) {
        if let Err(e) = kind::open_folder(&file.path) {
            self.fail(e, cx);
        }
    }

    // ---- 批量文件操作 & 拖拽移动 ----

    pub fn move_files_to_place(
        &mut self,
        file_ids: Vec<String>,
        target: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project, task) = match target {
            Place::Project(p) => (p, None),
            Place::Task(p, t) => (p, Some(t)),
            _ => return,
        };
        let Some(overview) = &self.overview else { return };
        let files: Vec<FileInfo> = overview.files.iter().filter(|f| file_ids.contains(&f.id)).cloned().collect();
        if files.is_empty() {
            return;
        }
        let dest_label = match &task {
            Some(t) => format!("{} / {} / {t}", project.client, project.name),
            None => format!("{} / {}", project.client, project.name),
        };
        self.perform(
            window,
            cx,
            move |s| {
                let mut moved = 0usize;
                for file in &files {
                    let dest = Destination {
                        project: Some(project.clone())
                            .filter(|p| (&p.client, &p.name) != (&file.client, &file.project)),
                        task: task.clone().filter(|t| *t != file.task),
                        usage: None,
                        name: None,
                    };
                    if dest.project.is_some() || dest.task.is_some() {
                        s.relocate(&history::target(file), &dest)?;
                        moved += 1;
                    }
                }
                Ok(moved)
            },
            move |this, moved, window, cx| {
                if moved > 0 {
                    this.selected_ids.clear();
                    this.say(format!("已将 {moved} 个文件移至 {dest_label}"), None, window, cx);
                }
            },
        );
    }

    pub fn batch_move_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overview) = self.overview.clone() else { return };
        let ids: Vec<String> = self.selected_ids.iter().cloned().collect();
        if ids.is_empty() {
            return;
        }
        let files: Vec<FileInfo> = overview.files.iter().filter(|f| ids.contains(&f.id)).cloned().collect();
        let count = files.len();
        let preset = self.preset();
        let shell = cx.entity().downgrade();
        BatchMoveForm::open(
            overview,
            preset,
            count,
            move |project, task, usage, window, cx| {
                _ = shell.update(cx, |this, cx| {
                    this.perform(
                        window,
                        cx,
                        move |s| {
                            let mut moved = 0usize;
                            for file in &files {
                                let dest = Destination {
                                    project: Some(project.clone())
                                        .filter(|p| (&p.client, &p.name) != (&file.client, &file.project)),
                                    task: Some(task.clone()).filter(|t| *t != file.task),
                                    usage: usage.filter(|u| Some(*u) != file.usage),
                                    name: None,
                                };
                                if dest.project.is_some() || dest.task.is_some() || dest.usage.is_some() {
                                    s.relocate(&history::target(file), &dest)?;
                                    moved += 1;
                                }
                            }
                            Ok(moved)
                        },
                        |this, moved, window, cx| {
                            this.selected_ids.clear();
                            this.say(format!("已移动 {moved} 个文件"), None, window, cx);
                        },
                    );
                });
            },
            window,
            cx,
        );
    }

    pub fn batch_tag_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overview) = self.overview.clone() else { return };
        let ids: Vec<String> = self.selected_ids.iter().cloned().collect();
        if ids.is_empty() {
            return;
        }
        let files: Vec<FileInfo> = overview.files.iter().filter(|f| ids.contains(&f.id)).cloned().collect();
        let count = files.len();
        let shell = cx.entity().downgrade();
        BatchTagForm::open(
            &overview,
            count,
            move |add, remove, window, cx| {
                if add.is_empty() && remove.is_empty() {
                    return;
                }
                _ = shell.update(cx, |this, cx| {
                    this.perform(
                        window,
                        cx,
                        move |s| {
                            let mut changed = 0usize;
                            for file in &files {
                                if s.tag(&history::target(file), &add, &remove)?.changed {
                                    changed += 1;
                                }
                            }
                            Ok(changed)
                        },
                        |this, changed, window, cx| {
                            this.say(format!("已更新 {changed} 个文件的标签"), None, window, cx);
                        },
                    );
                });
            },
            window,
            cx,
        );
    }

    pub fn batch_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overview) = self.overview.clone() else { return };
        let ids: Vec<String> = self.selected_ids.iter().cloned().collect();
        let files: Vec<FileInfo> = overview.files.iter().filter(|f| ids.contains(&f.id)).cloned().collect();
        if files.is_empty() {
            return;
        }
        self.guard(window, cx, move |this, window, cx| {
            this.perform(
                window,
                cx,
                move |s| {
                    let mut count = 0usize;
                    for file in &files {
                        s.delete(&history::target(file))?;
                        count += 1;
                    }
                    Ok(count)
                },
                |this, count, window, cx| {
                    this.selected_ids.clear();
                    this.say(format!("已将 {count} 个文件移入回收站"), None, window, cx);
                },
            );
        });
    }

    pub fn relocate_file(&mut self, file: FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overview) = self.overview.clone() else { return };
        let store = self.store.clone();
        let form = cx.new(|cx| MoveForm::new(store, overview, file, window, cx));
        self.changes._form = Some(cx.subscribe_in(&form, window, |this, _, event, window, cx| {
            let Relocated { before, after } = event;
            this.request_refresh();
            if (&before.path, &before.tags) == (&after.path, &after.tags) {
                return;
            }
            this.changes.reveal = Some(Reveal { id: after.id.clone(), edit: false });
            this.say("已保存", put_back(before, after), window, cx);
        }));
        forms::show("改名、移动和标签", &form, |form| form.busy, window, cx);
    }

    pub fn delete_file(&mut self, file: FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.guard(window, cx, move |this, window, cx| {
            let target = history::target(&file);
            this.perform(
                window,
                cx,
                move |s| s.delete(&target),
                move |this, entry, window, cx| {
                    this.selected_ids.remove(&file.id);
                    if this.selected.as_deref() == Some(&file.id) {
                        this.selected = None;
                        this.detail_open = false;
                        this.preview.update(cx, |p, cx| p.show(None, window, cx));
                        window.focus(&this.list_focus, cx);
                    }
                    let id = entry.trash_id;
                    let undo: Undo = Box::new(move |s| s.restore(&id, None));
                    this.say(format!("“{}”已移入回收站", file.name), Some(undo), window, cx);
                },
            );
        });
    }

    // ---- 改动选中的文件 ----

    fn current(&self, cx: &Context<Self>) -> Option<FileInfo> {
        self.selected.as_ref()?;
        self.preview.read(cx).file().cloned()
    }

    fn relocate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(file), Some(overview)) = (self.current(cx), self.overview.clone()) else { return };
        let store = self.store.clone();
        let form = cx.new(|cx| MoveForm::new(store, overview, file, window, cx));
        self.changes._form = Some(cx.subscribe_in(&form, window, |this, _, event, window, cx| {
            let Relocated { before, after } = event;
            this.request_refresh();
            if (&before.path, &before.tags) == (&after.path, &after.tags) {
                return;
            }
            this.changes.reveal = Some(Reveal { id: after.id.clone(), edit: false });
            this.say("已保存", put_back(before, after), window, cx);
        }));
        forms::show("改名、移动和标签", &form, |form| form.busy, window, cx);
    }

    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guard(window, cx, |this, window, cx| {
            let Some(file) = this.current(cx) else { return };
            let target = history::target(&file);
            this.perform(
                window,
                cx,
                move |s| s.delete(&target),
                move |this, entry, window, cx| {
                    if this.selected.as_deref() == Some(&file.id) && this.preview.read(cx).dirty(cx) {
                        // 删除完成之前又开始改了：修改留着，由用户决定。
                        this.preview.update(cx, |p, cx| p.lost("你刚把它移入了回收站。".into(), cx));
                    } else if this.selected.as_deref() == Some(&file.id) {
                        this.selected = None;
                        this.detail_open = false;
                        this.preview.update(cx, |p, cx| p.show(None, window, cx));
                        window.focus(&this.list_focus, cx);
                    }
                    let id = entry.trash_id;
                    let undo: Undo = Box::new(move |s| s.restore(&id, None));
                    this.say(format!("“{}”已移入回收站", file.name), Some(undo), window, cx);
                },
            );
        });
    }

    fn revert(&mut self, version: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.current(cx) else { return };
        // 用户看到的是这一份内容；之后又被改过时先不动。
        let target = Target { expected: Some(file.revision.clone()), ..history::target(&file) };
        self.perform(
            window,
            cx,
            move |s| s.revert(&target, version),
            move |this, changed, window, cx| match changed.saved_version {
                Some(n) => {
                    let undo = back_to(&changed.file, n);
                    this.say(format!("已恢复第 {version} 版，刚才的内容留作第 {n} 版"), Some(undo), window, cx);
                }
                None => this.say(format!("第 {version} 版与当前内容相同，没有改动"), None, window, cx),
            },
        );
    }

    // ---- 其他页面 ----

    pub fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.guard(window, cx, move |this, _, cx| {
            this.nav_open = false;
            this.page = page;
            this.fill_page(cx);
            cx.notify();
        });
    }

    // ---- 项目登记 ----

    /// 做完说一声；`done` 给出要说的话和没能一起办成的事。
    fn manage<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Satchel) -> satchel_core::Result<T> + Send + 'static,
        done: impl FnOnce(T) -> (String, Vec<String>) + 'static,
    ) {
        self.attempt(window, cx, work, |this, result, window, cx| match result.map(done) {
            Ok((said, notes)) if notes.is_empty() => this.say(said, None, window, cx),
            Ok((said, notes)) => this.fail(format!("{said}。{}", notes.join("；")), cx),
            Err(e) => this.fail(format!("没有完成：{e}"), cx),
        });
    }

    pub fn projects_event(&mut self, event: &ProjectsEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ProjectsEvent::Back => self.page = Page::Files,
            ProjectsEvent::Open(name) => {
                self.expanded_projects.insert(name.clone());
                self.go(Place::Project(name.clone()), window, cx);
            }
            ProjectsEvent::Register(name) => self.register(name.clone(), window, cx),
            ProjectsEvent::Edit(project) => self.project_form(Some(project.clone()), None, window, cx),
            ProjectsEvent::Unregister { name, broken } => self.ask_unregister(name.clone(), *broken, window, cx),
            ProjectsEvent::Hook { dir, on } => {
                let (dir, on) = (dir.clone(), *on);
                let said = if on { "提交前检查已装好" } else { "提交前检查已去掉" };
                self.manage(
                    window,
                    cx,
                    move |s| s.set_hook(&dir, on),
                    move |note| (said.into(), note.into_iter().collect()),
                );
            }
        }
        cx.notify();
    }

    pub fn register(&mut self, name: Option<ProjectName>, window: &mut Window, cx: &mut Context<Self>) {
        self.project_form(None, name, window, cx);
    }

    fn project_form(
        &mut self,
        editing: Option<Project>,
        name: Option<ProjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let title = if editing.is_some() { "编辑项目" } else { "登记项目" };
        let store = self.store.clone();
        let form = cx.new(|cx| ProjectForm::new(store, editing, name, window, cx));
        self.changes._form = Some(cx.subscribe_in(&form, window, |this, _, event, window, cx| {
            let Registered { project, notes, edited } = event;
            this.request_refresh();
            let said = if *edited { "已保存" } else { "已登记" };
            let said = format!("{said} {} / {}", project.client, project.name);
            if notes.is_empty() {
                this.say(said, None, window, cx);
            } else {
                this.fail(format!("{said}。{}", notes.join("；")), cx);
            }
        }));
        forms::show(title, &form, |form| form.busy, window, cx);
    }

    fn ask_unregister(&mut self, name: ProjectName, broken: bool, window: &mut Window, cx: &mut Context<Self>) {
        let shown = format!("{} / {}", name.client, name.name);
        let (title, text, label) = if broken {
            let text = format!("“{shown}”的登记文件会改名留在原处，之后可以重新登记。资料不受影响。");
            ("挪开登记文件？", text, "挪开")
        } else {
            let text = format!(
                "“{shown}”的资料、旧版本和回收站都会留着。取消后 agent 在它的代码目录里不能再存取资料，提交前检查也会去掉。"
            );
            ("取消登记？", text, "取消登记")
        };
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                let said = format!("已{} {shown}", if broken { "挪开登记文件：" } else { "取消登记" });
                this.manage(window, cx, move |s| s.unregister(&name), move |notes| (said, notes));
            });
        };
        let go = Choice::new("ask-unregister", label, act).danger();
        let stay = if broken { Choice::cancel() } else { Choice::keep("保留登记") };
        Ask::open(title, text, vec![stay, go], window, cx);
    }

    // ---- 设置 ----

    pub fn settings_event(&mut self, event: &SettingsEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Back => self.page = Page::Files,
            SettingsEvent::Permissions(wanted, said) => {
                let (wanted, said) = (*wanted, said.clone());
                self.attempt(
                    window,
                    cx,
                    move |s| s.set_permissions(wanted),
                    move |this, result, window, cx| {
                        match result {
                            Ok(()) => this.say(said, None, window, cx),
                            Err(e) => this.fail(format!("没有改成：{e}"), cx),
                        }
                        this.settings.update(cx, |p, cx| p.show(cx));
                    },
                );
            }
            SettingsEvent::OpenWith(map) => {
                let map = map.clone();
                self.attempt(
                    window,
                    cx,
                    move |s| s.set_open_with(map),
                    |this, result, window, cx| {
                        match result {
                            Ok(()) => this.say("外部打开方式已保存", None, window, cx),
                            Err(e) => this.fail(format!("没有保存：{e}"), cx),
                        }
                        this.settings.update(cx, |p, cx| p.show(cx));
                    },
                );
            }
            SettingsEvent::OpenConfig(path) => {
                if let Err(e) = kind::Opener::of("config.toml", &BTreeMap::new()).run(path) {
                    self.fail(e, cx);
                }
            }
            SettingsEvent::OpenRoot(path) => {
                if let Err(e) = kind::open_folder(path) {
                    self.fail(e, cx);
                }
            }
            SettingsEvent::Theme(choice) => {
                self.prefs.theme = *choice;
                self.prefs.save();
                theme::apply_choice(self.prefs.theme, self.prefs.font_scale, window.appearance(), cx);
            }
            SettingsEvent::FontScale(scale) => {
                self.prefs.font_scale = *scale;
                self.prefs.save();
                theme::apply_choice(self.prefs.theme, self.prefs.font_scale, window.appearance(), cx);
            }
            SettingsEvent::CloseToTray(on) => {
                self.prefs.close_to_tray = *on;
                self.prefs.save();
            }
            SettingsEvent::ChangeRoot => self.change_root(window, cx),
            SettingsEvent::DeleteOldRoot(path) => self.ask_delete_root(path.clone(), window, cx),
            SettingsEvent::Reindex => {
                self.say("正在重建索引……", None, window, cx);
                self.manage(
                    window,
                    cx,
                    |s| s.reindex(),
                    |done| (format!("索引已重建，共 {} 个文件", done.files), Vec::new()),
                );
            }
        }
        cx.notify();
    }

    fn change_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let store = self.store.clone();
        let form = cx.new(|cx| RootForm::new(store, None, window, cx));
        self.changes._form = Some(cx.subscribe_in(&form, window, |this, _, event, window, cx| match event {
            RootEvent::Moving(on) => this.changes.moving = *on,
            RootEvent::Moved(moved) => {
                let to = moved.to.display();
                let text = format!("已换到 {to}，共 {}。旧目录还留着，确认没问题后在这里删除", size(moved.bytes));
                this.say(text, None, window, cx);
                this.request_refresh();
            }
            RootEvent::Created => {}
        }));
        forms::show("更换存放路径", &form, |form| form.busy, window, cx);
    }

    fn ask_delete_root(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let shown = path.display().to_string();
        let text =
            format!("{shown} 会被永久删除，无法恢复。里面的内容在更换时已经完整复制过；换走之后又有改动的话，不会删。");
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                this.settings.update(cx, |p, cx| p.deleting(&path, cx));
                this.attempt(
                    window,
                    cx,
                    move |s| s.delete_old_root(&path),
                    move |this, result, window, cx| {
                        match result {
                            Ok(()) => this.say(format!("已删除旧目录 {shown}"), None, window, cx),
                            Err(e) => this.fail(format!("没有删完：{e}"), cx),
                        }
                        this.settings.update(cx, |p, cx| p.show(cx));
                    },
                );
            });
        };
        let delete = Choice::new("ask-delete-root", "永久删除旧目录", act).danger();
        Ask::open("删除旧目录？", text, vec![Choice::cancel(), delete], window, cx);
    }

    // ---- 回收站 ----

    pub fn trash_event(&mut self, event: &TrashEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TrashEvent::Back => self.page = Page::Files,
            TrashEvent::Restore { id, name } => self.restore(id.clone(), name.clone(), None, window, cx),
            TrashEvent::RestoreMany(items) => {
                let items = items.clone();
                self.perform(
                    window,
                    cx,
                    move |s| {
                        let mut ok = 0usize;
                        let mut skipped = 0usize;
                        for (id, _) in &items {
                            match s.restore(id, None) {
                                Ok(_) => ok += 1,
                                Err(_) => skipped += 1,
                            }
                        }
                        Ok((ok, skipped))
                    },
                    |this, (ok, skipped), window, cx| {
                        if skipped == 0 {
                            this.say(format!("已恢复 {ok} 个文件"), None, window, cx);
                        } else {
                            this.fail(format!("已恢复 {ok} 个文件，另有 {skipped} 个因原位置同名等原因未恢复"), cx);
                        }
                    },
                );
            }
            TrashEvent::Purge { ids, all } => self.ask_purge(ids.clone(), *all, window, cx),
            TrashEvent::Clean(plan) => self.ask_clean(plan.clone(), window, cx),
        }
        cx.notify();
    }

    fn restore(
        &mut self,
        id: String,
        name: String,
        rename: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (trash_id, wanted) = (id.clone(), rename.clone());
        let work = move |s: &Satchel| s.restore(&trash_id, wanted.as_deref());
        self.attempt(window, cx, work, move |this, result, window, cx| match result {
            Ok(file) => {
                let place = place(&file);
                this.say(format!("“{}”已恢复到 {place}", file.name), None, window, cx);
            }
            Err(Error::Exists(_)) => {
                let taken = rename.unwrap_or_else(|| name.clone());
                let shell = cx.entity().downgrade();
                let again = move |new: String, window: &mut Window, cx: &mut gpui_kit::App| {
                    _ = shell.update(cx, |this, cx| this.restore(id, name, Some(new), window, cx));
                };
                let text = format!("原来的位置已经有“{taken}”，换个名字再恢复。");
                NameForm::open("恢复", text, taken, "恢复", again, window, cx);
            }
            Err(e) => this.fail(format!("没有恢复：{}", forms::explain(&e)), cx),
        });
    }

    fn ask_purge(&mut self, ids: Vec<String>, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = ids.len();
        let title = if all { "清空回收站？" } else { "永久删除？" };
        let text = format!("{count} 个文件和它们的旧版本会被永久删除，无法恢复。");
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                this.perform(
                    window,
                    cx,
                    move |s| s.purge_trash(&ids),
                    |this, purged, window, cx| {
                        let text = format!("已永久删除 {} 个文件，释放 {}", purged.files, size(purged.freed));
                        this.say(text, None, window, cx);
                    },
                );
            });
        };
        let purge = Choice::new("ask-purge", format!("永久删除 {count} 个文件"), act).danger();
        Ask::open(title, text, vec![Choice::cancel(), purge], window, cx);
    }

    fn ask_clean(&mut self, plan: Cleanup, window: &mut Window, cx: &mut Context<Self>) {
        let text = format!(
            "会永久删除 {} 个文件的 {} 个旧版本，释放 {}，无法恢复。",
            plan.files,
            plan.versions,
            size(plan.freed)
        );
        let label = format!("删除 {} 个旧版本", plan.versions);
        let shell = cx.entity().downgrade();
        let act = move |window: &mut Window, cx: &mut gpui_kit::App| {
            _ = shell.update(cx, |this, cx| {
                let done = format!("已删除 {} 个旧版本，释放 {}", plan.versions, size(plan.freed));
                this.perform(
                    window,
                    cx,
                    move |s| s.clean_versions(&plan),
                    |this, (), window, cx| {
                        this.preview.update(cx, |p, cx| p.reload_history(window, cx));
                        this.say(done, None, window, cx);
                    },
                );
            });
        };
        let clean = Choice::new("ask-clean", label, act).danger();
        Ask::open("清理旧版本？", text, vec![Choice::cancel(), clean], window, cx);
    }
}

fn place(file: &FileInfo) -> String {
    format!("{} / {} / {}", file.client, file.project, file.task)
}

/// 撤销保存或恢复：回到第 `version` 版。之后又被别人改过时不动。
fn back_to(file: &FileInfo, version: u32) -> Undo {
    let target = Target { expected: Some(file.revision.clone()), ..history::target(file) };
    Box::new(move |s| Ok(s.revert(&target, version)?.file))
}

/// 撤销改名、移动和改标签。原来不在四个用途目录里的文件放不回去，不提供。
fn put_back(before: &FileInfo, after: &FileInfo) -> Option<Undo> {
    if before.usage != after.usage && before.usage.is_none() {
        return None;
    }
    let to = Spot {
        project: ProjectName::new(&before.client, &before.project).ok()?,
        task: before.task.clone(),
        usage: before.usage,
        tags: before.tags.clone(),
    };
    let (name, mut file) = (before.name.clone(), after.clone());
    Some(Box::new(move |s| forms::arrange(s, &mut file, &to, &name).map(|()| file)))
}

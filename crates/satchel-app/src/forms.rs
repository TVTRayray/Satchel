//! 对话框：询问、新增、改名或移动。

use crate::{
    history,
    load::size,
    store::Store,
    theme::{bold, colors, note},
    widgets::{Probe as _, button, tab},
};
use gpui_kit::{
    AnyElement, App, ClipboardEntry, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    PathPromptOptions, Role, SharedString, Subscription, Window,
    component::{
        Disableable as _, WindowExt as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div,
    prelude::*,
    px,
};
use satchel_core::{
    DEFAULT_TASK, Destination, Error, FileInfo, Input as Source, NewFile, Overview, ProjectName, SHARED_PROJECT, Usage,
    repo_of,
};
use std::{
    cell::Cell,
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

/// 对话框内容的按键范围。组件库把对话框里任何位置的回车都当作“确定”，焦点在“取消”上也一样，
/// 所以在这一层关掉（见 `actions.rs`），由按钮和输入框各自处理。
pub const BODY: &str = "DialogBody";

/// 给用户看的错误。核心库有些说明是写给命令行的，换成界面里的做法。
pub fn explain(e: &Error) -> String {
    match e {
        Error::Exists(_) => "那里已经有同名文件，没有覆盖。请换个名字。".into(),
        Error::Conflict { .. } => "文件刚被别人改过，没有动它。请看过现在的内容再试。".into(),
        e => e.to_string(),
    }
}

/// 打开对话框。`busy` 时不能用 Esc 关掉，免得看不到结果。
pub fn show<V: Render + Focusable>(
    title: impl Into<SharedString>,
    view: &Entity<V>,
    busy: impl Fn(&V) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, view, busy) = (title.into(), view.clone(), Rc::new(busy));
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            view.focus_handle(cx).focus(window, cx);
        }
        let (held, busy) = (view.clone(), busy.clone());
        dialog
            .title(title.clone())
            .w(px(560.))
            .close_button(false)
            // 点到外面不关闭，免得填了一半丢掉。
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| !busy(held.read(cx)))
            .child(div().key_context(BODY).text_size(px(15.)).line_height(px(22.)).child(view.clone()))
    });
}

/// 有焦点的控件消失或变灰后，焦点回到默认的地方，否则按键和 Esc 都没有去处。
pub fn hold_focus<V: Focusable>(window: &mut Window, cx: &mut Context<V>) -> Subscription {
    cx.on_focus_lost(window, |this, window, cx| {
        if window.has_active_dialog(cx) {
            this.focus_handle(cx).focus(window, cx);
        }
    })
}

// ---- 询问 ----

type Act = Box<dyn FnOnce(&mut Window, &mut App)>;

pub struct Choice {
    id: &'static str,
    label: String,
    danger: bool,
    act: Option<Act>,
}

impl Choice {
    pub fn new(
        id: &'static str,
        label: impl Into<String>,
        act: impl FnOnce(&mut Window, &mut App) + 'static,
    ) -> Choice {
        Choice { id, label: label.into(), danger: false, act: Some(Box::new(act)) }
    }

    pub fn cancel() -> Choice {
        Choice { id: "ask-cancel", label: "取消".into(), danger: false, act: None }
    }

    /// “取消”容易看错意思时，写明是不做什么。
    pub fn keep(label: &str) -> Choice {
        Choice { label: label.into(), ..Choice::cancel() }
    }

    pub fn danger(mut self) -> Choice {
        self.danger = true;
        self
    }
}

/// 说明一件事，让用户选怎么办。按 Esc 等于取消。
pub struct Ask {
    text: String,
    choices: Vec<Choice>,
    focus: FocusHandle,
}

impl Focusable for Ask {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Ask {
    /// 焦点先放在第一个选项上，所以第一个必须是不会丢东西的。
    pub fn open(
        title: impl Into<SharedString>,
        text: impl Into<String>,
        choices: Vec<Choice>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Ask> {
        let ask = cx.new(|cx| Ask { text: text.into(), choices, focus: cx.focus_handle() });
        show(title, &ask, |_| false, window, cx);
        ask
    }

    fn choose(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        // 连点两下时，第二下已经没有东西可做。
        let choices = std::mem::take(&mut self.choices);
        let Some(choice) = choices.into_iter().nth(i) else { return };
        window.close_dialog(cx);
        if let Some(act) = choice.act {
            // 动作可能会更新正在处理这次点击的窗口内容，等这一轮结束再做。
            window.defer(cx, act);
        }
    }
}

impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let buttons = self.choices.iter().enumerate().map(|(i, choice)| {
            button(choice.id, choice.label.clone())
                .when(i == 0, |b| b.track_focus(&self.focus))
                .when(choice.danger, |b| b.danger())
                .on_click(cx.listener(move |this, _, window, cx| this.choose(i, window, cx)))
        });
        let buttons = buttons.collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div().id("ask").role(Role::Alert).aria_label(self.text.clone()).test_support().child(self.text.clone()),
            )
            .child(footer().children(buttons))
    }
}

pub fn footer() -> Div {
    div().flex().flex_wrap().justify_end().gap(px(8.))
}

pub fn field(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    div().flex().flex_col().gap(px(4.)).child(note(cx).child(label)).child(control)
}

pub fn text_field(
    state: &Entity<InputState>,
    id: impl Into<gpui_kit::ElementId>,
    label: &'static str,
    cx: &App,
) -> Input {
    Input::new(state).id(id).aria_label(label).h(px(32.)).bg(colors(cx).field)
}

pub fn problem(text: &str, cx: &App) -> impl IntoElement + use<> {
    let text = text.to_owned();
    div()
        .id("form-problem")
        .role(Role::Alert)
        .aria_label(text.clone())
        .test_support()
        .text_color(colors(cx).danger)
        .child(text)
}

pub fn entry(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let text = text.into();
    cx.new(|cx| InputState::new(window, cx).default_value(text))
}

/// 让用户选一个目录，选好或打不开时交给 `then`；取消了就什么也不做。
pub fn choose_folder<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, Result<PathBuf, String>, &mut Window, &mut Context<V>) + 'static,
) {
    let options = PathPromptOptions { files: false, directories: true, multiple: false, prompt: None };
    let answer = cx.prompt_for_paths(options);
    cx.spawn_in(window, async move |this, cx| {
        let picked = match answer.await {
            Ok(Ok(Some(paths))) => paths.into_iter().next().map(Ok),
            Ok(Err(e)) => Some(Err(format!("选择目录的窗口打不开：{e}。可以直接填路径。"))),
            _ => None,
        };
        if let Some(picked) = picked {
            _ = this.update_in(cx, |this, window, cx| then(this, picked, window, cx));
        }
    })
    .detach();
}

// ---- 存到哪里 ----

/// 表单里的项目、任务、用途和标签。
pub struct Spot {
    pub project: ProjectName,
    pub task: String,
    /// 空的表示按文件类型决定。
    pub usage: Option<Usage>,
    pub tags: Vec<String>,
}

pub struct Where {
    overview: Rc<Overview>,
    projects: Vec<ProjectName>,
    project: Option<ProjectName>,
    task: Entity<InputState>,
    usage: Option<Usage>,
    /// 可以不选用途，由软件按类型决定。
    guess: bool,
    pub tags: Entity<InputState>,
}

/// 表单一开始填什么。
#[derive(Default)]
pub struct Preset {
    pub project: Option<ProjectName>,
    pub task: Option<String>,
    pub usage: Option<Usage>,
    pub tags: Vec<String>,
}

impl Where {
    fn new(overview: Rc<Overview>, preset: Preset, adding: bool, window: &mut Window, cx: &mut Context<Self>) -> Where {
        let mut projects: BTreeSet<ProjectName> = overview.projects.iter().map(|p| p.name.clone()).collect();
        // 只有一个项目时直接选好，“公共”不算。
        let mut own = projects.iter().filter(|p| p.name != SHARED_PROJECT);
        let only = own.next().filter(|_| own.next().is_none()).cloned();
        if adding {
            // 客户的“公共”在第一次存入时自动建立。
            let clients: Vec<_> = projects.iter().map(|p| p.client.clone()).collect();
            projects.extend(clients.iter().filter_map(|c| ProjectName::new(c, SHARED_PROJECT).ok()));
        } else {
            projects.extend(preset.project.clone());
        }
        let known = preset.project.filter(|p| projects.contains(p));
        Where {
            project: known.or(only),
            projects: projects.into_iter().collect(),
            overview,
            task: entry(preset.task.unwrap_or_else(|| DEFAULT_TASK.into()), window, cx),
            usage: preset.usage,
            guess: adding,
            tags: entry(preset.tags.join("，"), window, cx),
        }
    }

    fn read(&self, cx: &App) -> Result<Spot, String> {
        let project = self.project.clone().ok_or("先选一个项目。")?;
        let task = self.task.read(cx).value().trim().to_owned();
        if task.is_empty() {
            return Err("先填任务名。".into());
        }
        let tags = self.tags.read(cx).value();
        let tags = tags.split([',', '，', '、']).map(str::trim).filter(|t| !t.is_empty());
        Ok(Spot { project, task, usage: self.usage, tags: tags.map(str::to_owned).collect() })
    }
}

impl Render for Where {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.project.as_ref().map_or("选择项目".into(), |p| format!("{} / {}", p.client, p.name));
        let (this, projects, chosen) = (cx.entity().downgrade(), self.projects.clone(), self.project.clone());
        let project = button("project", shown).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            projects.iter().fold(menu.scrollable(true).max_h(px(320.)), |menu, project| {
                let (this, project) = (this.clone(), project.clone());
                let label = format!("{} / {}", project.client, project.name);
                menu.item(PopupMenuItem::new(label).checked(chosen.as_ref() == Some(&project)).on_click(
                    move |_, _, cx| {
                        _ = this.update(cx, |this, cx| {
                            this.project = Some(project.clone());
                            cx.notify();
                        });
                    },
                ))
            })
        });
        let here = self.overview.tasks.iter().filter(|(p, _)| Some(p) == self.project.as_ref());
        let tasks: Vec<String> = here.map(|(_, t)| t.clone()).collect();
        let input = self.task.clone();
        let existing = button("tasks", "已有任务").dropdown_caret(true).disabled(tasks.is_empty()).dropdown_menu(
            move |menu, _, _| {
                tasks.iter().fold(menu.scrollable(true).max_h(px(320.)), |menu, task| {
                    let (input, task) = (input.clone(), task.clone());
                    menu.item(PopupMenuItem::new(task.clone()).on_click(move |_, window, cx| {
                        input.update(cx, |i, cx| i.set_value(task.clone(), window, cx));
                    }))
                })
            },
        );
        let task = div()
            .flex()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(text_field(&self.task, "task", "任务", cx)))
            .child(existing);
        let guess = self.guess.then_some(None);
        let usages = guess.into_iter().chain(Usage::ALL.map(Some)).enumerate().map(|(i, usage)| {
            tab(("form-usage", i), usage.map_or("按类型", Usage::as_str), self.usage == usage, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.usage = usage;
                    cx.notify();
                }))
                .test_support()
        });
        let usages = div().flex().flex_wrap().gap_x(px(16.)).children(usages.collect::<Vec<_>>());
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("项目", div().flex().child(project), cx))
            .child(field("任务（填新名字就会新建）", task, cx))
            .child(field("用途", usages, cx))
            .child(field("标签（用逗号分隔）", text_field(&self.tags, "tags", "标签", cx), cx))
    }
}

// ---- 新增 ----

enum Origin {
    File(PathBuf),
    Bytes(Arc<[u8]>),
}

struct Item {
    origin: Origin,
    name: Entity<InputState>,
    size: u64,
    /// 为什么只能复制，不能移动。
    stay: Option<String>,
    error: Option<String>,
}

pub enum AddEvent {
    /// 存好了一些。`done` 表示全部存好，可以关掉对话框。
    Stored { files: Vec<FileInfo>, notes: Vec<String>, done: bool, blank: bool },
}

/// 一张截图：内容和扩展名。
pub struct Picture(pub Vec<u8>, pub &'static str);

pub struct AddForm {
    store: Store,
    items: Vec<Item>,
    place: Entity<Where>,
    /// 存好后删除原文件。
    remove: bool,
    blank: bool,
    pub busy: bool,
    /// 有几批拖进来的文件还在检查，这时不能存入，否则会漏掉它们。
    looking: usize,
    problem: Option<String>,
    focus: FocusHandle,
    _keep: Vec<Subscription>,
}

impl EventEmitter<AddEvent> for AddForm {}

impl Focusable for AddForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.items.first().map_or(self.focus.clone(), |item| item.name.focus_handle(cx))
    }
}

/// 剪贴板里的图片。文件管理器里复制的文件、以及同时有文字的情况，第一版不支持。
pub fn clipboard_picture(cx: &App) -> Option<Picture> {
    cx.read_from_clipboard()?.into_entries().find_map(|entry| match entry {
        ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
            let extension = image.format.extension();
            Some(Picture(image.bytes, extension))
        }
        _ => None,
    })
}

pub const NO_PICTURE: &str = "剪贴板里没有可存入的图片，可以把文件拖进来。";

impl AddForm {
    pub fn new(
        store: Store,
        overview: Rc<Overview>,
        preset: Preset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AddForm {
        let place = cx.new(|cx| Where::new(overview, preset, true, window, cx));
        let mut this = AddForm {
            store,
            items: Vec::new(),
            place: place.clone(),
            remove: false,
            blank: false,
            busy: false,
            looking: 0,
            problem: None,
            focus: cx.focus_handle(),
            _keep: Vec::new(),
        };
        let (task, tags) = (place.read(cx).task.clone(), place.read(cx).tags.clone());
        this._keep = [task, tags].map(|input| this.submit_on_enter(&input, window, cx)).into();
        this._keep.push(hold_focus(window, cx));
        this
    }

    fn submit_on_enter(&self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        })
    }

    fn push(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            item.name.focus_handle(cx).focus(window, cx);
        }
        self._keep.push(self.submit_on_enter(&item.name, window, cx));
        self.items.push(item);
        self.problem = None;
        cx.notify();
    }

    pub fn add_picture(&mut self, Picture(bytes, extension): Picture, window: &mut Window, cx: &mut Context<Self>) {
        let name = format!("截图 {}.{extension}", jiff::Zoned::now().strftime("%Y-%m-%d %H%M%S"));
        self.add_bytes(name, bytes, window, cx);
    }

    fn add_blank(&mut self, extension: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.blank = true;
        self.add_bytes(format!("未命名.{extension}"), Vec::new(), window, cx);
        if let Some(item) = self.items.last() {
            item.name.update(cx, |i, cx| i.select_all(window, cx));
        }
    }

    fn add_bytes(&mut self, name: String, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let size = bytes.len() as u64;
        let name = entry(name, window, cx);
        self.push(Item { origin: Origin::Bytes(bytes.into()), name, size, stay: None, error: None }, window, cx);
    }

    /// 加入这些文件。大小、在不在 git 仓库里要看磁盘，放到后台。
    pub fn add_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.looking += 1;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let look = async move { paths.into_iter().map(|p| (inspect(&p), p)).collect::<Vec<_>>() };
            let found = cx.background_executor().spawn(look).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.looking -= 1;
                let mut refused = Vec::new();
                for (seen, path) in found {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    match seen {
                        Ok((size, stay)) => {
                            let name = entry(name, window, cx);
                            this.push(Item { origin: Origin::File(path), name, size, stay, error: None }, window, cx);
                        }
                        Err(why) => refused.push(format!("“{name}”{why}")),
                    }
                }
                if !refused.is_empty() {
                    this.problem = Some(format!("{}。", refused.join("；")));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: true, directories: false, multiple: true, prompt: None };
        let answer = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => this.add_paths(paths, window, cx),
                Ok(Err(e)) => {
                    this.problem = Some(format!("选择文件的窗口打不开：{e}。可以把文件拖进来。"));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    /// 不能移动的原因。全部是磁盘上的文件、又都不在 git 仓库里时才能移动。
    fn why_copy_only(&self) -> Option<String> {
        self.items.iter().find_map(|item| item.stay.clone())
    }

    fn can_remove(&self) -> bool {
        self.items.iter().all(|item| matches!(item.origin, Origin::File(_)) && item.stay.is_none())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.looking > 0 || self.items.is_empty() {
            return;
        }
        let spot = match self.place.read(cx).read(cx) {
            Ok(spot) => spot,
            Err(e) => {
                self.problem = Some(e);
                return cx.notify();
            }
        };
        self.busy = true;
        self.problem = None;
        let remove = self.remove && self.can_remove();
        let new = |item: &Item| {
            let source = match &item.origin {
                Origin::File(path) => Ok(path.clone()),
                Origin::Bytes(bytes) => Err(bytes.clone()),
            };
            let new = NewFile {
                project: Some(spot.project.clone()),
                task: Some(spot.task.clone()),
                usage: spot.usage,
                name: Some(item.name.read(cx).value().trim().to_owned()),
                tags: spot.tags.clone(),
                remove_source: remove,
            };
            (source, new)
        };
        let work: Vec<_> = self.items.iter().map(new).collect();
        let store = self.store.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let add = move |(source, new): (Result<PathBuf, Arc<[u8]>>, NewFile)| {
                store.run(|s| match &source {
                    Ok(path) => s.add(Source::Path(path), &new),
                    Err(bytes) => s.add(Source::Reader(&mut &bytes[..]), &new),
                })
            };
            let all = async move { work.into_iter().map(add).collect::<Vec<_>>() };
            let results = cx.background_executor().spawn(all).await;
            _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                let (mut files, mut notes, mut left) = (Vec::new(), Vec::new(), Vec::new());
                // 存入期间，选择文件的窗口还可能加进新的，它们不在这次结果里。
                let mut sent = std::mem::take(&mut this.items);
                let later = sent.split_off(results.len());
                for (mut item, result) in sent.into_iter().zip(results) {
                    match result {
                        Ok(added) => {
                            notes.extend(added.source_kept.map(|why| format!("原文件没能删除：{why}")));
                            files.push(added.file);
                        }
                        Err(e) => {
                            item.error = Some(explain(&e));
                            left.push(item);
                        }
                    }
                }
                left.extend(later);
                this.items = left;
                if !files.is_empty() && !this.items.is_empty() {
                    this.problem = Some(format!("已存入 {} 个，下面这些没有存入。", files.len()));
                }
                cx.emit(AddEvent::Stored { files, notes, done: this.items.is_empty(), blank: this.blank });
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(16.))
            .py(px(20.))
            .border_1()
            .border_color(c.strong_line)
            .bg(c.band)
            .child("把文件拖到这里，或者：")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        button("choose-files", "选择文件")
                            .track_focus(&self.focus)
                            .on_click(cx.listener(|this, _, window, cx| this.choose_files(window, cx))),
                    )
                    .child(button("paste-picture", "粘贴截图").on_click(cx.listener(|this, _, window, cx| {
                        match clipboard_picture(cx) {
                            Some(picture) => this.add_picture(picture, window, cx),
                            None => this.problem = Some(NO_PICTURE.into()),
                        }
                        cx.notify();
                    })))
                    .child(
                        button("blank-md", "新建 Markdown")
                            .on_click(cx.listener(|this, _, window, cx| this.add_blank("md", window, cx))),
                    )
                    .child(
                        button("blank-sql", "新建 SQL")
                            .on_click(cx.listener(|this, _, window, cx| this.add_blank("sql", window, cx))),
                    ),
            )
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let danger = colors(cx).danger;
        let rows = self.items.iter().enumerate().map(|(i, item)| {
            let row = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(text_field(&item.name, ("item-name", i), "文件名", cx)))
                .child(note(cx).flex_none().child(size(item.size)))
                .child(button(("item-drop", i), "去掉").disabled(self.busy).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.items.remove(i);
                        cx.notify();
                    },
                )));
            let error = item.error.clone().map(|e| div().text_color(danger).child(e));
            div().flex().flex_col().gap(px(2.)).child(row).children(error)
        });
        let rows = rows.collect::<Vec<_>>();
        field("文件名", div().max_h(px(220.)).overflow_y_scrollbar().flex().flex_col().gap(px(8.)).children(rows), cx)
            .into_any_element()
    }
}

/// 存入前看一眼：大小，以及为什么不能移动。
fn inspect(path: &Path) -> Result<(u64, Option<String>), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("读不了：{e}"))?;
    if meta.is_dir() {
        return Err("是文件夹，请选里面的文件".into());
    }
    if !meta.is_file() {
        return Err("不是普通文件".into());
    }
    let stay = if path.is_symlink() {
        Some("有文件是符号链接，只能复制。".into())
    } else {
        repo_of(path).map(|repo| format!("有文件在 git 仓库 {} 里，只能复制，以免改动项目。", repo.display()))
    };
    Ok((meta.len(), stay))
}

impl Render for AddForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.items.is_empty();
        let from_disk = self.items.iter().any(|item| matches!(item.origin, Origin::File(_)));
        let movable = self.can_remove();
        let base = div()
            .id("add-form")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(14.))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if !this.busy {
                    this.add_paths(paths.paths().to_vec(), window, cx);
                }
            }))
            .child(if empty { self.start(cx).into_any_element() } else { self.list(cx) })
            .child(self.place.clone());
        let mode = from_disk.then(|| {
            let check = Checkbox::new("remove-source")
                .label("存好后删除原文件")
                .checked(self.remove && movable)
                .disabled(!movable || self.busy)
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    this.remove = *on;
                    cx.notify();
                }));
            let why = self
                .why_copy_only()
                .map(|why| note(cx).id("copy-only").aria_label(why.clone()).test_support().child(why));
            div().flex().flex_col().gap(px(2.)).child(check).children(why)
        });
        let label = match self.items.len() {
            _ if self.busy => "正在存入……".to_owned(),
            0 | 1 => "存入".into(),
            n => format!("存入 {n} 个文件"),
        };
        base.children(mode).children(self.problem.as_ref().map(|p| problem(p, cx))).child(
            footer()
                .child(
                    button("form-cancel", "取消").disabled(self.busy).on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    button("form-ok", label)
                        .primary()
                        .disabled(empty || self.busy || self.looking > 0)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
        )
    }
}

// ---- 改名或移动 ----

/// 改好了。`before` 是改之前的样子，撤销时用。
pub struct Relocated {
    pub before: FileInfo,
    pub after: FileInfo,
}

pub struct MoveForm {
    store: Store,
    /// 打开表单时的样子。
    before: FileInfo,
    /// 现在的样子：位置改成了、标签没改成时，与上面不同。
    file: FileInfo,
    name: Entity<InputState>,
    place: Entity<Where>,
    pub busy: bool,
    problem: Option<String>,
    _keep: Vec<Subscription>,
}

impl EventEmitter<Relocated> for MoveForm {}

impl Focusable for MoveForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl MoveForm {
    pub fn new(
        store: Store,
        overview: Rc<Overview>,
        file: FileInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MoveForm {
        let preset = Preset {
            project: ProjectName::new(&file.client, &file.project).ok(),
            task: Some(file.task.clone()),
            usage: file.usage,
            tags: file.tags.clone(),
        };
        let place = cx.new(|cx| Where::new(overview, preset, false, window, cx));
        let name = entry(file.name.clone(), window, cx);
        let inputs = [name.clone(), place.read(cx).task.clone(), place.read(cx).tags.clone()];
        let enters = inputs.map(|input| {
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            })
        });
        let _keep = enters.into_iter().chain([hold_focus(window, cx)]).collect();
        MoveForm { store, before: file.clone(), file, name, place, busy: false, problem: None, _keep }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let spot = match self.place.read(cx).read(cx) {
            Ok(spot) => spot,
            Err(e) => {
                self.problem = Some(e);
                return cx.notify();
            }
        };
        let name = self.name.read(cx).value().trim().to_owned();
        self.busy = true;
        self.problem = None;
        let (store, file) = (self.store.clone(), self.file.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let work = async move {
                let mut now = file.clone();
                let result = store.run(|s| arrange(s, &mut now, &spot, &name));
                (now, result)
            };
            let (now, result) = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let moved = now.path != this.file.path;
                this.file = now.clone();
                match result {
                    Ok(()) => {
                        cx.emit(Relocated { before: this.before.clone(), after: now });
                        window.close_dialog(cx);
                    }
                    Err(e) if moved => {
                        this.problem = Some(format!("位置和名字已经改好，标签没有改成：{}", explain(&e)));
                    }
                    Err(e) => this.problem = Some(explain(&e)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// 把 `file` 改成要求的位置、名字和标签，只动不一样的部分。做成一步就更新 `file`。
pub fn arrange(satchel: &satchel_core::Satchel, file: &mut FileInfo, to: &Spot, name: &str) -> Result<(), Error> {
    let target = history::target(file);
    let there = Destination {
        project: Some(to.project.clone()).filter(|p| (&p.client, &p.name) != (&file.client, &file.project)),
        task: Some(to.task.clone()).filter(|t| *t != file.task),
        usage: to.usage.filter(|u| Some(*u) != file.usage),
        name: Some(name.to_owned()).filter(|n| *n != file.name),
    };
    if there.project.is_some() || there.task.is_some() || there.usage.is_some() || there.name.is_some() {
        *file = satchel.relocate(&target, &there)?.file;
    }
    let missing = |from: &[String], other: &[String]| -> Vec<String> {
        from.iter().filter(|t| !other.contains(t)).cloned().collect()
    };
    let (add, remove) = (missing(&to.tags, &file.tags), missing(&file.tags, &to.tags));
    if !add.is_empty() || !remove.is_empty() {
        *file = satchel.tag(&history::target(file), &add, &remove)?.file;
    }
    Ok(())
}

impl Render for MoveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("move-form")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("文件名", text_field(&self.name, "new-name", "文件名", cx), cx))
            .child(self.place.clone())
            .children(self.problem.as_ref().map(|p| problem(p, cx)))
            .child(
                footer()
                    .child(
                        button("form-cancel", "取消")
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        button("form-ok", if self.busy { "正在保存……" } else { "保存" })
                            .primary()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

// ---- 换个名字 ----

type UseName = Box<dyn FnOnce(String, &mut Window, &mut App)>;

/// 恢复到原位置时名字被占用了，换一个再恢复。
pub struct NameForm {
    text: String,
    name: Entity<InputState>,
    ok: &'static str,
    act: Option<UseName>,
    _enter: Subscription,
}

impl Focusable for NameForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl NameForm {
    pub fn open(
        title: &'static str,
        text: String,
        name: String,
        ok: &'static str,
        act: impl FnOnce(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let name = entry(name, window, cx);
        let form = cx.new(|cx| {
            let _enter = cx.subscribe_in(&name, window, |this: &mut NameForm, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            });
            NameForm { text, name, ok, act: Some(Box::new(act)), _enter }
        });
        show(title, &form, |_| false, window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        if let Some(act) = self.act.take() {
            window.close_dialog(cx);
            window.defer(cx, move |window, cx| act(name, window, cx));
        }
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("name-form")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().font_weight(bold()).child(self.text.clone()))
            .child(field("文件名", text_field(&self.name, "new-name", "文件名", cx), cx))
            .child(
                footer().child(button("form-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    button("form-ok", self.ok)
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

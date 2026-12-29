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
    ListAlignment, ListOffset, ListState, PathPromptOptions, Role, SharedString, Subscription, Window,
    component::{
        Disableable as _, WindowExt as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
    },
    div, list,
    prelude::*,
    px,
};
use satchel_core::{
    DEFAULT_TASK, Destination, Error, FileInfo, Input as Source, NewFile, Overview, ProjectName, SHARED_PROJECT, Usage,
    printable, repo_of,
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
    /// 任务是用户选的，不要替他改成文件夹的名称。
    task_chosen: bool,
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
            task_chosen: preset.task.is_some(),
            task: entry(preset.task.unwrap_or_else(|| DEFAULT_TASK.into()), window, cx),
            usage: preset.usage,
            guess: adding,
            tags: entry(preset.tags.join("，"), window, cx),
        }
    }

    /// 加入一个文件夹时，没选过任务就用它的名称。
    fn suggest_task(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.task_chosen && self.task.read(cx).value().trim() == DEFAULT_TASK {
            self.task.update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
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
        let current_tags: BTreeSet<String> = self
            .tags
            .read(cx)
            .value()
            .split([',', '，', '、'])
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        let mut tag_counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for f in &self.overview.files {
            if self.project.as_ref().is_none_or(|p| p.client == f.client && p.name == f.project) {
                for t in &f.tags {
                    *tag_counts.entry(t.as_str()).or_default() += 1;
                }
            }
        }
        let mut suggestions: Vec<(&str, usize)> =
            tag_counts.into_iter().filter(|(t, _)| !current_tags.contains(*t)).collect();
        suggestions.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        suggestions.truncate(10);
        let tags_input = self.tags.clone();
        let c = colors(cx);
        let chips = (!suggestions.is_empty()).then(|| {
            let items = suggestions.into_iter().enumerate().map(|(i, (tag, _))| {
                let tag_owned = tag.to_owned();
                let tags_input = tags_input.clone();
                div()
                    .id(("tag-suggest", i))
                    .px(px(6.))
                    .py(px(1.))
                    .border_1()
                    .border_color(c.line)
                    .bg(c.band)
                    .text_size(crate::theme::SMALL)
                    .text_color(c.muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(c.hover).text_color(c.ink))
                    .child(format!("+ {tag}"))
                    .on_click(move |_, window, cx| {
                        tags_input.update(cx, |input, cx| {
                            let old = input.value().trim().to_owned();
                            let next = if old.is_empty() { tag_owned.clone() } else { format!("{old}，{tag_owned}") };
                            input.set_value(next, window, cx);
                        });
                    })
            });
            div().flex().flex_wrap().gap(px(6.)).pt(px(2.)).children(items)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("项目", div().flex().child(project), cx))
            .child(field("任务（填新名字就会新建）", task, cx))
            .child(field("用途", usages, cx))
            .child(field(
                "标签（用逗号分隔）",
                div().flex().flex_col().gap(px(4.)).child(text_field(&self.tags, "tags", "标签", cx)).children(chips),
                cx,
            ))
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
    /// 从文件夹加进来的，原来在哪里。存入后不保留这个层级。
    from: Option<String>,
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
    /// 文件很多时的滚动位置和行高。
    rows: ListState,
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
            rows: ListState::new(0, ListAlignment::Top, px(200.)),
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
            match event {
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                // 改了名称，重名的标记也要跟着变。
                InputEvent::Change => cx.notify(),
                _ => {}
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
        self.push(
            Item { origin: Origin::Bytes(bytes.into()), name, size, from: None, stay: None, error: None },
            window,
            cx,
        );
    }

    /// 加入这些文件，文件夹就加入里面的全部文件。要看磁盘，放到后台。
    pub fn add_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.looking += 1;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let look = async move {
                let folder = match &paths[..] {
                    [one] if one.is_dir() => one.file_name().map(|n| n.to_string_lossy().into_owned()),
                    _ => None,
                };
                (folder, look_into(paths))
            };
            let (folder, (found, refused)) = cx.background_executor().spawn(look).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.looking -= 1;
                if let Some(folder) = folder.filter(|_| !found.is_empty()) {
                    this.place.update(cx, |place, cx| place.suggest_task(&folder, window, cx));
                }
                for Found { path, from, size, stay } in found {
                    // 文件夹和里面的文件一起拖进来，或拖了两次。
                    if this.items.iter().any(|item| matches!(&item.origin, Origin::File(p) if *p == path)) {
                        continue;
                    }
                    let name = entry(file_name(&path), window, cx);
                    this.push(Item { origin: Origin::File(path), name, size, from, stay, error: None }, window, cx);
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

    fn choose_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose_folder(window, cx, |this, picked, window, cx| match picked {
            Ok(dir) => this.add_paths(vec![dir], window, cx),
            Err(_) => {
                this.problem = Some("选择文件夹的窗口打不开。可以把文件夹拖进来。".into());
                cx.notify();
            }
        });
    }

    /// 与前面的重名的。它们会存到同一个任务里，后一个会被拒绝。
    fn repeated(&self, cx: &App) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let names = self.items.iter().map(|item| item.name.read(cx).value().trim().to_owned());
        names.enumerate().filter(|(_, name)| !seen.insert(name.clone())).map(|(i, _)| i).collect()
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
        let repeated = self.repeated(cx);
        if let Some(&first) = repeated.first() {
            let name = self.items[first].name.read(cx).value();
            let count = repeated.len();
            self.problem = Some(format!("有 {count} 个文件与前面的重名，例如“{name}”。改名或去掉后再存入。"));
            self.rows.scroll_to(ListOffset { item_ix: first, offset_in_item: px(0.) });
            return cx.notify();
        }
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
            .child("把文件或文件夹拖到这里，或者：")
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
                    .child(
                        button("choose-folder", "选择文件夹")
                            .on_click(cx.listener(|this, _, window, cx| this.choose_directory(window, cx))),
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

    fn row(&self, i: usize, repeated: bool, cx: &mut Context<Self>) -> Div {
        let Some(item) = self.items.get(i) else { return div() };
        let danger = colors(cx).danger;
        let row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(text_field(&item.name, ("item-name", i), "文件名", cx)))
            .child(note(cx).flex_none().child(size(item.size)))
            .child(button(("item-drop", i), "去掉").disabled(self.busy).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.items.remove(i);
                    if this.rows.item_count() > i {
                        this.rows.splice(i..i + 1, 0);
                    }
                    cx.notify();
                },
            )));
        let same = repeated.then(|| "与前面的文件重名，请改名或去掉".to_owned());
        let error = same.or(item.error.clone());
        let error =
            error.map(|e| div().id(("item-error", i)).aria_label(e.clone()).test_support().text_color(danger).child(e));
        let from = item.from.clone().map(|from| note(cx).truncate().child(from));
        div().flex().flex_col().gap(px(2.)).pb(px(8.)).child(row).children(from).children(error)
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let (repeated, count) = (self.repeated(cx), self.items.len());
        let rows = if count <= FEW {
            let rows = (0..count).map(|i| self.row(i, repeated.contains(&i), cx)).collect::<Vec<_>>();
            div().max_h(px(220.)).overflow_y_scrollbar().flex().flex_col().children(rows).into_any_element()
        } else {
            // 全画出来的话，几百行时每一帧都要一百多毫秒。
            match self.rows.item_count() {
                known if known < count => self.rows.splice(known..known, count - known),
                known if known > count => self.rows.reset(count),
                _ => {}
            }
            let draw = cx.processor(move |this: &mut Self, i: usize, _: &mut Window, cx: &mut Context<Self>| {
                this.row(i, repeated.contains(&i), cx).into_any_element()
            });
            let rows = list(self.rows.clone(), draw).size_full();
            div().relative().h(px(220.)).child(rows).vertical_scrollbar(&self.rows).into_any_element()
        };
        field("文件名", rows, cx).into_any_element()
    }
}

/// 超过这么多行，就只画看得见的。
const FEW: usize = 40;

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 要加入的一个文件。
struct Found {
    path: PathBuf,
    from: Option<String>,
    size: u64,
    stay: Option<String>,
}

/// 一次最多加入这么多，免得不小心拖进来整个主目录。
const MOST: usize = 500;

/// 把文件夹换成里面的全部文件。隐藏的（包括 `.git`）和指向文件夹的链接跳过。返回找到的，和加不了的原因。
fn look_into(paths: Vec<PathBuf>) -> (Vec<Found>, Vec<String>) {
    let (mut files, mut refused) = (Vec::new(), Vec::new());
    for path in paths {
        if !path.is_dir() {
            files.push((path, None));
            continue;
        }
        let name = file_name(&path);
        match files_in(&path, MOST.saturating_sub(files.len())) {
            Ok(inner) if inner.is_empty() => refused.push(format!("“{name}”里没有可以存入的文件")),
            Ok(inner) => files.extend(inner.into_iter().map(|(path, from)| (path, Some(from)))),
            Err(why) => refused.push(format!("“{name}”{why}，没有加入")),
        }
    }
    let mut found = Vec::new();
    for (path, from) in files {
        match inspect(&path) {
            Ok((size, stay)) => found.push(Found { path, from, size, stay }),
            Err(why) => refused.push(format!("“{}”{why}", file_name(&path))),
        }
    }
    (found, refused)
}

/// 每个文件和它原来的位置。按名称排列，先是本层的文件，再是子文件夹。
fn files_in(top: &Path, most: usize) -> Result<Vec<(PathBuf, String)>, String> {
    let base = top.parent().unwrap_or(top);
    let shown = |path: &Path| path.strip_prefix(base).unwrap_or(path).display().to_string();
    let mut found = Vec::new();
    let mut pending = vec![top.to_owned()];
    while let Some(dir) = pending.pop() {
        let failed = |e: std::io::Error| format!("里的“{}”读不了：{e}", printable(&shown(&dir)));
        let mut inner = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(failed)? {
            inner.push(entry.map_err(failed)?.path());
        }
        inner.retain(|p| !file_name(p).starts_with('.'));
        inner.sort();
        let (dirs, files): (Vec<_>, Vec<_>) = inner.into_iter().partition(|p| p.is_dir());
        found.extend(files.into_iter().map(|path| (path.clone(), printable(&shown(&path)))));
        if found.len() > most {
            return Err(format!("里的文件太多，一次最多加入 {MOST} 个，请分开添加"));
        }
        pending.extend(dirs.into_iter().filter(|d| !d.is_symlink()).rev());
    }
    Ok(found)
}

/// 存入前看一眼：大小，以及为什么不能移动。
fn inspect(path: &Path) -> Result<(u64, Option<String>), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("读不了：{e}"))?;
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
    field_label: &'static str,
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
        Self::open_labeled(title, text, "文件名", name, ok, act, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_labeled(
        title: &'static str,
        text: String,
        field_label: &'static str,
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
            NameForm { text, field_label, name, ok, act: Some(Box::new(act)), _enter }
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
            .when(!self.text.is_empty(), |d| d.child(div().font_weight(bold()).child(self.text.clone())))
            .child(field(self.field_label, text_field(&self.name, "new-name", self.field_label, cx), cx))
            .child(
                footer().child(button("form-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    button("form-ok", self.ok)
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

// ---- 移动任务 ----

type MoveTaskAct = Box<dyn FnOnce(ProjectName, String, &mut Window, &mut App)>;

pub struct TaskMoveForm {
    projects: Vec<ProjectName>,
    project: ProjectName,
    task: Entity<InputState>,
    act: Option<MoveTaskAct>,
    _keep: Vec<Subscription>,
}

impl Focusable for TaskMoveForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.task.focus_handle(cx)
    }
}

impl TaskMoveForm {
    pub fn open(
        overview: Rc<Overview>,
        from_project: ProjectName,
        from_task: String,
        act: impl FnOnce(ProjectName, String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut projects: BTreeSet<ProjectName> = overview.projects.iter().map(|p| p.name.clone()).collect();
        let clients: Vec<_> = projects.iter().map(|p| p.client.clone()).collect();
        projects.extend(clients.iter().filter_map(|c| ProjectName::new(c, SHARED_PROJECT).ok()));
        projects.insert(from_project.clone());
        let task = entry(from_task, window, cx);
        let form = cx.new(|cx| {
            let enter = cx.subscribe_in(&task, window, |this: &mut TaskMoveForm, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            });
            TaskMoveForm {
                projects: projects.into_iter().collect(),
                project: from_project,
                task,
                act: Some(Box::new(act)),
                _keep: vec![enter, hold_focus(window, cx)],
            }
        });
        show("改名或移动任务", &form, |_| false, window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.task.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let project = self.project.clone();
        if let Some(act) = self.act.take() {
            window.close_dialog(cx);
            window.defer(cx, move |window, cx| act(project, name, window, cx));
        }
    }
}

impl Render for TaskMoveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = format!("{} / {}", self.project.client, self.project.name);
        let (this, projects, chosen) = (cx.entity().downgrade(), self.projects.clone(), self.project.clone());
        let project = button("task-move-project", shown).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            projects.iter().fold(menu.scrollable(true).max_h(px(320.)), |menu, project| {
                let (this, project) = (this.clone(), project.clone());
                let label = format!("{} / {}", project.client, project.name);
                menu.item(PopupMenuItem::new(label).checked(chosen == project).on_click(move |_, _, cx| {
                    _ = this.update(cx, |this, cx| {
                        this.project = project.clone();
                        cx.notify();
                    });
                }))
            })
        });
        div()
            .id("task-move-form")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("目标项目", div().flex().child(project), cx))
            .child(field("任务名称", text_field(&self.task, "task-move-name", "任务名称", cx), cx))
            .child(
                footer().child(button("form-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    button("form-ok", "确定")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

// ---- 批量移动 ----

type BatchMoveAct = Box<dyn FnOnce(ProjectName, String, Option<Usage>, &mut Window, &mut App)>;

pub struct BatchMoveForm {
    count: usize,
    place: Entity<Where>,
    problem: Option<String>,
    act: Option<BatchMoveAct>,
    focus: FocusHandle,
    _keep: Vec<Subscription>,
}

impl Focusable for BatchMoveForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BatchMoveForm {
    pub fn open(
        overview: Rc<Overview>,
        preset: Preset,
        count: usize,
        act: impl FnOnce(ProjectName, String, Option<Usage>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let form = cx.new(|cx| {
            let place = cx.new(|cx| Where::new(overview, preset, true, window, cx));
            let task = place.read(cx).task.clone();
            let enter = cx.subscribe_in(&task, window, |this: &mut BatchMoveForm, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            });
            BatchMoveForm {
                count,
                place,
                problem: None,
                act: Some(Box::new(act)),
                focus: cx.focus_handle(),
                _keep: vec![enter, hold_focus(window, cx)],
            }
        });
        show("批量移动文件", &form, |_| false, window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spot = match self.place.read(cx).read(cx) {
            Ok(spot) => spot,
            Err(e) => {
                self.problem = Some(e);
                return cx.notify();
            }
        };
        if let Some(act) = self.act.take() {
            window.close_dialog(cx);
            window.defer(cx, move |window, cx| act(spot.project, spot.task, spot.usage, window, cx));
        }
    }
}

impl Render for BatchMoveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("batch-move-form")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                note(cx)
                    .child(format!("将选中的 {} 个文件移动到以下位置（用途选“按类型”则保持各自原用途）：", self.count)),
            )
            .child(self.place.clone())
            .children(self.problem.as_ref().map(|p| problem(p, cx)))
            .child(
                footer().child(button("form-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    button("form-ok", format!("移动 {} 个文件", self.count))
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

// ---- 批量打标签 ----

type BatchTagAct = Box<dyn FnOnce(Vec<String>, Vec<String>, &mut Window, &mut App)>;

pub struct BatchTagForm {
    count: usize,
    add: Entity<InputState>,
    remove: Entity<InputState>,
    suggestions: Vec<String>,
    act: Option<BatchTagAct>,
    _keep: Vec<Subscription>,
}

impl Focusable for BatchTagForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.add.focus_handle(cx)
    }
}

impl BatchTagForm {
    pub fn open(
        overview: &Overview,
        count: usize,
        act: impl FnOnce(Vec<String>, Vec<String>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for f in &overview.files {
            for t in &f.tags {
                *counts.entry(t.as_str()).or_default() += 1;
            }
        }
        let mut suggestions: Vec<_> = counts.into_iter().collect();
        suggestions.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let suggestions: Vec<String> = suggestions.into_iter().take(12).map(|(t, _)| t.to_owned()).collect();
        let add = entry("", window, cx);
        let remove = entry("", window, cx);
        let form = cx.new(|cx| {
            let e1 = cx.subscribe_in(&add, window, |this: &mut BatchTagForm, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            });
            let e2 = cx.subscribe_in(&remove, window, |this: &mut BatchTagForm, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            });
            BatchTagForm {
                count,
                add,
                remove,
                suggestions,
                act: Some(Box::new(act)),
                _keep: vec![e1, e2, hold_focus(window, cx)],
            }
        });
        show("批量修改标签", &form, |_| false, window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parse = |input: &Entity<InputState>| -> Vec<String> {
            input
                .read(cx)
                .value()
                .split([',', '，', '、'])
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let (add, remove) = (parse(&self.add), parse(&self.remove));
        if let Some(act) = self.act.take() {
            window.close_dialog(cx);
            window.defer(cx, move |window, cx| act(add, remove, window, cx));
        }
    }
}

impl Render for BatchTagForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let add_input = self.add.clone();
        let chips = (!self.suggestions.is_empty()).then(|| {
            let items = self.suggestions.iter().enumerate().map(|(i, tag)| {
                let tag_owned = tag.clone();
                let add_input = add_input.clone();
                div()
                    .id(("batch-tag-suggest", i))
                    .px(px(6.))
                    .py(px(1.))
                    .border_1()
                    .border_color(c.line)
                    .bg(c.band)
                    .text_size(crate::theme::SMALL)
                    .text_color(c.muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(c.hover).text_color(c.ink))
                    .child(format!("+ {tag}"))
                    .on_click(move |_, window, cx| {
                        add_input.update(cx, |input, cx| {
                            let old = input.value().trim().to_owned();
                            let next = if old.is_empty() { tag_owned.clone() } else { format!("{old}，{tag_owned}") };
                            input.set_value(next, window, cx);
                        });
                    })
            });
            div().flex().flex_wrap().gap(px(6.)).children(items)
        });
        div()
            .id("batch-tag-form")
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(note(cx).child(format!("对选中的 {} 个文件批量添加或移除标签（用逗号分隔）：", self.count)))
            .child(field("添加标签", text_field(&self.add, "batch-add-tags", "添加标签", cx), cx))
            .children(chips)
            .child(field("移除标签", text_field(&self.remove, "batch-remove-tags", "移除标签", cx), cx))
            .child(
                footer().child(button("form-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    button("form-ok", "应用")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

// ---- 快捷键速查 ----

pub struct ShortcutsDialog {
    focus: FocusHandle,
}

impl Focusable for ShortcutsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ShortcutsDialog {
    pub fn open(window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| ShortcutsDialog { focus: cx.focus_handle() });
        show("快捷键速查", &dialog, |_| false, window, cx);
    }
}

impl Render for ShortcutsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let rows = [
            ("Ctrl+K", "搜索文件名和正文"),
            ("Ctrl+N", "新增文件"),
            ("Ctrl+V", "粘贴剪贴板截图（编辑 Markdown 时直接插入图片）"),
            ("Ctrl+B", "折叠 / 展开左侧目录栏"),
            ("Ctrl+F / F3 / Shift+F3", "文件内查找 / 下一处 / 上一处"),
            ("Ctrl+O", "用外部软件打开当前文件"),
            ("Ctrl+S", "保存正在编辑的文件"),
            ("Ctrl+A", "在文件列表中全选"),
            ("Ctrl+点击 / Shift+点击", "在文件列表中多选 / 连续区间选择"),
            ("F2", "重命名当前选中的目录节点或文件"),
            ("Delete", "删除当前选中的目录节点或文件（移入回收站）"),
            ("F5", "立即重新扫描存放目录"),
            ("Ctrl+/", "打开快捷键速查"),
            ("Esc", "逐层关闭查找条、搜索、编辑、多选或返回"),
        ];
        div()
            .id("shortcuts-dialog")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().max_h(px(400.)).overflow_y_scrollbar().flex().flex_col().children(rows.into_iter().map(
                |(key, desc)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(c.line)
                        .child(
                            div()
                                .w(px(190.))
                                .flex_none()
                                .font_family(gpui_kit::component::Theme::global(cx).mono_font_family.clone())
                                .text_size(crate::theme::SMALL)
                                .font_weight(bold())
                                .child(key),
                        )
                        .child(div().flex_1().min_w_0().child(desc))
                },
            )))
            .child(footer().child(button("shortcuts-close", "关闭").primary().on_click(|_, window, cx| {
                window.close_dialog(cx);
            })))
    }
}

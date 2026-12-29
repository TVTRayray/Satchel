//! 设置页：agent 的五个权限开关、存放路径。也有第一次使用时选存放目录的表单。

use crate::{
    forms::{choose_folder, entry, field, footer, hold_focus, problem, text_field},
    prefs::ThemeChoice,
    preview::when,
    store::Store,
    theme::{colors, note},
    widgets::{Probe as _, button, card, heading},
};
use gpui_kit::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Task, Window,
    component::{
        Disableable as _, WindowExt as _,
        button::ButtonVariants as _,
        input::{InputEvent, InputState},
        scroll::ScrollableElement as _,
        switch::Switch,
    },
    div,
    prelude::*,
    px,
};
use satchel_core::{Config, Moved, OldRoot, Permissions, Result, expand, printable};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub enum SettingsEvent {
    Back,
    Permissions(Permissions, String),
    OpenWith(BTreeMap<String, String>),
    OpenConfig(PathBuf),
    OpenRoot(PathBuf),
    Theme(ThemeChoice),
    FontScale(f32),
    CloseToTray(bool),
    ChangeRoot,
    DeleteOldRoot(PathBuf),
    Reindex,
}

struct Known {
    config: PathBuf,
    root: PathBuf,
    permissions: Permissions,
    open_with: BTreeMap<String, String>,
    /// 读不出来时只影响这一项，开关照样能用。
    old: Result<Vec<OldRoot>, String>,
}

pub struct SettingsPage {
    store: Store,
    known: Option<Result<Known, String>>,
    /// 正在写配置，写完重新读过之前不能再点，否则先后两次可能互相盖掉。
    pub saving: bool,
    /// 正在删除的旧目录。
    deleting: Option<PathBuf>,
    theme_choice: ThemeChoice,
    font_scale: f32,
    close_to_tray: bool,
    new_ext: Option<Entity<InputState>>,
    new_cmd: Option<Entity<InputState>>,
    _load: Task<()>,
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

/// 一个开关：编号、名称、说明、现在开没开、改成什么。
type Item = (&'static str, &'static str, &'static str, bool, fn(&mut Permissions, bool));

fn items(p: &Permissions) -> [Item; 5] {
    [
        ("perm-add", "新增", "在当前项目或当前客户的“公共”存入文件", p.add, |p, on| p.add = on),
        ("perm-view", "查看", "列出、搜索、读取当前项目的文件", p.view, |p, on| p.view = on),
        ("perm-edit", "修改", "改内容、改名、移动、改标签，修改前留旧版本", p.edit, |p, on| {
            p.edit = on
        }),
        ("perm-delete", "删除", "移入回收站，也可以从回收站恢复", p.delete, |p, on| p.delete = on),
        (
            "perm-cross",
            "跨项目访问",
            "列出、搜索、读取其他项目的文件，不能写入",
            p.cross_project,
            |p, on| p.cross_project = on,
        ),
    ]
}

impl SettingsPage {
    pub fn new(store: Store) -> SettingsPage {
        SettingsPage {
            store,
            known: None,
            saving: false,
            deleting: None,
            theme_choice: ThemeChoice::System,
            font_scale: 1.0,
            close_to_tray: true,
            new_ext: None,
            new_cmd: None,
            _load: Task::ready(()),
        }
    }

    pub fn set_appearance(&mut self, theme: ThemeChoice, font_scale: f32, close_to_tray: bool, cx: &mut Context<Self>) {
        self.theme_choice = theme;
        self.font_scale = font_scale;
        self.close_to_tray = close_to_tray;
        cx.notify();
    }

    /// 打开这一页，或配置可能有变化时调用。
    pub fn show(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        self._load = cx.spawn(async move |this, cx| {
            let read = async move {
                store.run(|s| {
                    let Config { path, permissions, open_with, .. } = s.config().clone();
                    let old = s.old_roots().map_err(|e| e.to_string());
                    Ok(Known { config: path, root: s.root().to_owned(), permissions, open_with, old })
                })
            };
            let known = cx.background_executor().spawn(read).await;
            _ = this.update(cx, |this, cx| {
                this.known = Some(known.map_err(|e| e.to_string()));
                this.saving = false;
                this.deleting = None;
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn deleting(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.deleting = Some(path.to_owned());
        cx.notify();
    }

    fn switches(&self, known: &Known, cx: &mut Context<Self>) -> Div {
        let permissions = known.permissions;
        let rows = items(&permissions).map(|(id, label, hint, on, set)| {
            // 关着“查看”时什么都不能看，打开这一个也没有用。
            let idle = id == "perm-cross" && on && !permissions.view;
            let hint = if idle { "“查看”关着，现在不起作用" } else { hint };
            let switch = Switch::new(id).accessibility_label(label).checked(on).disabled(self.saving).on_change(
                cx.listener(move |this, on: &bool, _, cx| {
                    if this.saving {
                        return;
                    }
                    let mut wanted = permissions;
                    set(&mut wanted, *on);
                    this.saving = true;
                    let said = format!("已{}“{label}”", if *on { "打开" } else { "关闭" });
                    cx.emit(SettingsEvent::Permissions(wanted, said));
                    cx.notify();
                }),
            );
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .py(px(8.))
                .border_b_1()
                .border_color(colors(cx).line)
                .child(div().flex_1().min_w_0().child(label).child(note(cx).child(hint)))
                .child(switch)
        });
        div().w_full().flex().flex_col().children(rows)
    }

    fn storage(&self, known: &Known, cx: &mut Context<Self>) -> Div {
        let unreadable = known.old.as_ref().err().map(|e| {
            let text = format!("以前换走的旧目录读不出来：{}", printable(e));
            div().id("old-roots-problem").test_support().text_color(colors(cx).danger).child(text)
        });
        let old = known.old.iter().flatten().enumerate().map(|(i, old)| {
            let path = old.path.clone();
            let deleting = self.deleting.as_ref() == Some(&path);
            let state = if deleting { "正在删除……" } else { "还没有删除" };
            let text =
                format!("旧目录 {}，{} 换走的，{state}", printable(&path.display().to_string()), when(old.moved_at));
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(12.))
                .child(div().id(("old-root", i)).aria_label(text.clone()).test_support().min_w_0().child(text))
                .child(
                    button(("old-root-delete", i), "删除旧目录")
                        .disabled(self.deleting.is_some())
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsEvent::DeleteOldRoot(path.clone())))),
                )
        });
        let old = old.collect::<Vec<_>>();
        let root_path = known.root.clone();
        let root = printable(&known.root.display().to_string());
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.))
                    .child(div().id("root").aria_label(root.clone()).test_support().min_w_0().child(root))
                    .child(
                        button("open-root-dir", "打开目录").on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(SettingsEvent::OpenRoot(root_path.clone()))),
                        ),
                    )
                    .child(
                        button("change-root", "更换")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::ChangeRoot))),
                    ),
            )
            .child(note(cx).child("旧版本和回收站也在这个目录里，复制整个目录就是一份完整备份。"))
            .children(old)
            .children(unreadable)
    }

    fn appearance(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let themes = ThemeChoice::ALL.into_iter().enumerate().map(|(i, choice)| {
            let on = self.theme_choice == choice;
            button(("theme", i), choice.label()).toggled(on).when(on, |b| b.border_color(c.ink)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.theme_choice = choice;
                    cx.emit(SettingsEvent::Theme(choice));
                    cx.notify();
                },
            ))
        });
        let scales = [(0.9_f32, "较小"), (1.0, "标准"), (1.1, "较大"), (1.2, "大")];
        let sizes = scales.into_iter().enumerate().map(|(i, (scale, label))| {
            let on = (self.font_scale - scale).abs() < 0.02;
            button(("font-scale", i), label).toggled(on).when(on, |b| b.border_color(c.ink)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.font_scale = scale;
                    cx.emit(SettingsEvent::FontScale(scale));
                    cx.notify();
                },
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(note(cx).w(px(56.)).child("主题"))
                    .children(themes),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(note(cx).w(px(56.)).child("字号"))
                    .children(sizes),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(c.line)
                    .child(
                        div().flex_1().min_w_0().child("关闭窗口时最小化到系统托盘").child(
                            note(cx).child("开启后点窗口关闭按钮会收起到托盘，退出请在托盘菜单选择“退出 Satchel”"),
                        ),
                    )
                    .child(
                        Switch::new("close-to-tray")
                            .accessibility_label("关闭窗口时最小化到系统托盘")
                            .checked(self.close_to_tray)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                this.close_to_tray = *on;
                                cx.emit(SettingsEvent::CloseToTray(*on));
                                cx.notify();
                            })),
                    ),
            )
    }

    fn open_with_section(&mut self, known: &Known, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let ext_input = self.new_ext.get_or_insert_with(|| {
            let input = entry("", window, cx);
            input.update(cx, |i, cx| i.set_placeholder("类型或扩展名，如 md / py", window, cx));
            input
        });
        let cmd_input = self.new_cmd.get_or_insert_with(|| {
            let input = entry("", window, cx);
            input.update(cx, |i, cx| i.set_placeholder("命令，如 kate / code", window, cx));
            input
        });
        let (ext_input, cmd_input) = (ext_input.clone(), cmd_input.clone());
        let current = known.open_with.clone();
        let rows = current.iter().enumerate().map(|(i, (k, v))| {
            let key = k.clone();
            let mut without = current.clone();
            without.remove(&key);
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(5.))
                .border_b_1()
                .border_color(c.line)
                .child(div().w(px(90.)).flex_none().child(k.clone()))
                .child(div().flex_1().min_w_0().child(v.clone()))
                .child(button(("open-with-del", i), "删除").disabled(self.saving).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.saving = true;
                        cx.emit(SettingsEvent::OpenWith(without.clone()));
                        cx.notify();
                    },
                )))
        });
        let add_map = current.clone();
        let (ext_for_add, cmd_for_add) = (ext_input.clone(), cmd_input.clone());
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                note(cx)
                    .child("按扩展名或类型（md / sql / code / json / html / log / csv / image / other）指定外部软件。"),
            )
            .children(rows)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(div().w(px(160.)).child(text_field(&ext_input, "open-with-ext", "类型或扩展名", cx)))
                    .child(div().flex_1().min_w(px(160.)).child(text_field(&cmd_input, "open-with-cmd", "命令", cx)))
                    .child(button("open-with-add", "添加").disabled(self.saving).on_click(cx.listener(
                        move |this, _, window, cx| {
                            let k = ext_for_add.read(cx).value().trim().trim_start_matches('.').to_lowercase();
                            let v = cmd_for_add.read(cx).value().trim().to_owned();
                            if k.is_empty() || v.is_empty() {
                                return;
                            }
                            let mut next = add_map.clone();
                            next.insert(k, v);
                            ext_for_add.update(cx, |i, cx| i.set_value("", window, cx));
                            cmd_for_add.update(cx, |i, cx| i.set_value("", window, cx));
                            this.saving = true;
                            cx.emit(SettingsEvent::OpenWith(next));
                            cx.notify();
                        },
                    ))),
            )
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width <= px(680.);
        let section = |text: &str| heading(text).text_size(px(15.));
        let known_snapshot = self.known.as_ref().map(|r| {
            r.as_ref().map(|k| Known {
                config: k.config.clone(),
                root: k.root.clone(),
                permissions: k.permissions,
                open_with: k.open_with.clone(),
                old: k.old.clone(),
            })
        });
        let body = match known_snapshot {
            None => div().child("正在读取设置……"),
            Some(Err(e)) => div().text_color(colors(cx).danger).child(e.clone()),
            Some(Ok(known)) => {
                let config_path = known.config.clone();
                let config = printable(&known.config.display().to_string());
                let open_with_ui = self.open_with_section(&known, window, cx);
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .pt(px(6.))
                    .pr(px(12.))
                    .child(
                        card(cx)
                            .p(px(14.))
                            .gap(px(6.))
                            .child(section("agent 权限"))
                            .child(note(cx).child("只约束命令行，对所有 agent 和项目生效；你在界面上的操作不受限制。"))
                            .child(self.switches(&known, cx)),
                    )
                    .child(card(cx).p(px(14.)).gap(px(6.)).child(section("存放路径")).child(self.storage(&known, cx)))
                    .child(card(cx).p(px(14.)).gap(px(8.)).child(section("外观")).child(self.appearance(cx)))
                    .child(card(cx).p(px(14.)).gap(px(8.)).child(section("外部打开方式")).child(open_with_ui))
                    .child(
                        card(cx)
                            .p(px(14.))
                            .gap(px(8.))
                            .child(section("索引与配置文件"))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(12.))
                                    .child(
                                        note(cx).flex_1().child("搜索结果不对时可以重建，不影响文件、标签和旧版本。"),
                                    )
                                    .child(
                                        button("reindex", "重建索引")
                                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Reindex))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(12.))
                                    .pt(px(6.))
                                    .border_t_1()
                                    .border_color(colors(cx).line)
                                    .child(note(cx).flex_1().child(config))
                                    .child(button("open-config", "打开配置文件").on_click(cx.listener(
                                        move |_, _, _, cx| {
                                            cx.emit(SettingsEvent::OpenConfig(config_path.clone()));
                                        },
                                    ))),
                            ),
                    )
            }
        };
        div().id("settings-page").test_support().size_full().child(
            div()
                .size_full()
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(24.))
                .py(px(18.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when(narrow, |d| {
                            d.child(
                                button("settings-back", "返回")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Back))),
                            )
                        })
                        .child(heading("设置").flex_1()),
                )
                .child(body),
        )
    }
}

// ---- 选存放目录 ----

pub enum RootEvent {
    /// 开始和结束更换，期间不能关窗口。
    Moving(bool),
    Moved(Moved),
    /// 新配置写好了。
    Created,
}

/// 选一个空目录：第一次使用时写配置，之后是把资料换过去。
pub struct RootForm {
    store: Store,
    /// 第一次使用时要新建的配置文件。
    config: Option<PathBuf>,
    path: Entity<InputState>,
    pub busy: bool,
    /// 已处理和总共的字节数。
    progress: Arc<(AtomicU64, AtomicU64)>,
    problem: Option<String>,
    focus: FocusHandle,
    _tick: Task<()>,
    _keep: Vec<Subscription>,
}

impl EventEmitter<RootEvent> for RootForm {}

impl Focusable for RootForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.busy { self.focus.clone() } else { self.path.focus_handle(cx) }
    }
}

impl RootForm {
    pub fn new(store: Store, config: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> RootForm {
        let path = entry("", window, cx);
        path.update(cx, |i, cx| i.set_placeholder("~/satchel", window, cx));
        let enter = cx.subscribe_in(&path, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        });
        RootForm {
            store,
            config,
            path,
            busy: false,
            progress: Arc::default(),
            problem: None,
            focus: cx.focus_handle(),
            _tick: Task::ready(()),
            _keep: vec![enter, hold_focus(window, cx)],
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        choose_folder(window, cx, |this: &mut Self, answer, window, cx| {
            match answer {
                Ok(dir) => {
                    let text = dir.display().to_string();
                    this.path.update(cx, |i, cx| i.set_value(text, window, cx));
                    this.problem = None;
                }
                Err(e) => this.problem = Some(e),
            }
            cx.notify();
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let text = self.path.read(cx).value().trim().to_owned();
        let to = match expand(text.as_ref()) {
            _ if text.is_empty() => Err("先填一个目录。".to_owned()),
            other => other.map_err(|e| e.to_string()),
        };
        let to = match to {
            Ok(to) => to,
            Err(e) => {
                self.problem = Some(e);
                return cx.notify();
            }
        };
        self.busy = true;
        self.problem = None;
        self.progress = Arc::default();
        // 输入框变灰之前先接住焦点。
        if self.config.is_none() {
            self.focus.focus(window, cx);
            cx.emit(RootEvent::Moving(true));
        }
        self._tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        let (store, config, progress) = (self.store.clone(), self.config.clone(), self.progress.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let work = async move {
                if let Some(config) = config {
                    return Config::create(&config, &to).map(|()| None);
                }
                let report = |done, total| {
                    progress.0.store(done, Ordering::Relaxed);
                    progress.1.store(total, Ordering::Relaxed);
                };
                store.run(|s| s.change_root(&to, &report)).map(Some)
            };
            let result = cx.background_executor().spawn(work).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this._tick = Task::ready(());
                if this.config.is_none() {
                    cx.emit(RootEvent::Moving(false));
                }
                match result {
                    Ok(None) => cx.emit(RootEvent::Created),
                    Ok(Some(moved)) => {
                        cx.emit(RootEvent::Moved(moved));
                        window.close_dialog(cx);
                    }
                    Err(e) => this.problem = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn progress(&self) -> String {
        let (done, total) = (self.progress.0.load(Ordering::Relaxed), self.progress.1.load(Ordering::Relaxed));
        match total {
            0 => "正在准备……".into(),
            total => format!("正在复制和校验，{}%……", done * 100 / total),
        }
    }
}

impl Render for RootForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let setup = self.config.is_some();
        let input = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .child(text_field(&self.path, "new-root", "存放目录", cx).disabled(self.busy)),
            )
            .child(
                button("choose-root", "选择目录")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
            );
        let hint = "要用已经建好的空目录，不要放在任何 git 仓库里。";
        let more = "先复制并逐个校验，全部一致才切换；中途失败就继续用现在的目录。旧目录会留着，由你确认后再删。";
        let ok = button("form-ok", if setup { "开始使用" } else { "复制并切换" })
            .primary()
            .disabled(self.busy)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let busy = (self.busy && !setup).then(|| {
            let text = self.progress();
            div().id("moving").aria_label(text.clone()).test_support().child(text)
        });
        div()
            .id("root-form")
            .test_support()
            .track_focus(&self.focus)
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("存放目录", input, cx))
            .child(note(cx).child(hint).when(!setup, |d| d.child(more)))
            .children(busy)
            .children(self.problem.as_ref().map(|p| problem(p, cx)))
            .child(if setup {
                div().flex().child(ok)
            } else {
                footer()
                    .child(
                        button("form-cancel", "取消")
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(ok)
            })
    }
}

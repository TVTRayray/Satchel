//! 主窗口：顶栏搜索、左侧导航、中间列表、右侧详情、底栏。改动在 `changes.rs`。

use crate::{
    actions::*,
    assets::{file_icon, file_icon_color},
    changes::{Changes, Reveal},
    forms::ShortcutsDialog,
    kind::Opener,
    listing::{Finder, Listing, NavItem, Period, Place, Query, SortOrder, nav_items_tree},
    prefs::{SavedPlace, ThemeChoice, UiPrefs},
    preview::Preview,
    projects::ProjectsPage,
    settings::{RootEvent, RootForm, SettingsPage},
    store::{Loaded, Problem, Store},
    theme::{self, bold, colors, note},
    trace,
    trash::{self, TrashPage},
    widgets::{Probe as _, badge, blank, button, focus_frame, focus_ring, icon, kbd, marked, tab, tool},
};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, CursorStyle, Div, DragMoveEvent, Entity, ExternalPaths, FocusHandle,
    Focusable, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, PlatformInput, Role, ScrollHandle, ScrollStrategy,
    SharedString, Subscription, Task, Window,
    assets::IconName,
    component::{
        Selectable as _, Sizable as _, VirtualListScrollHandle, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_virtual_list,
    },
    div,
    prelude::*,
    px, size,
};
use satchel_core::{FileInfo, Overview, ProjectName, Usage, Warning, is_under, printable};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

/// 收到变化后等一下，把连续的几次合成一次扫描。
const SETTLE: Duration = Duration::from_millis(200);
/// 不能监视目录时，隔多久扫描一次；存放目录不可用时，隔多久重试一次。
const POLL: Duration = Duration::from_secs(3);
/// 两次扫描之间最多歇这么久。
const LONGEST_REST: Duration = Duration::from_secs(10);
/// 停止输入多久后开始搜索。
const TYPING: Duration = Duration::from_millis(150);

/// 窗口窄到这个宽度，导航收成按钮。
const MEDIUM: Pixels = px(940.);
/// 再窄就只显示列表和详情中的一个。
const NARROW: Pixels = px(680.);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Splitter {
    Nav,
    List,
}

#[derive(Clone)]
struct DragFiles {
    ids: Vec<String>,
    label: String,
}

#[derive(Clone)]
struct DragTask {
    project: ProjectName,
    task: String,
}

struct DragBadge(String);

impl Render for DragBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        div()
            .px(px(10.))
            .py(px(5.))
            .bg(c.paper)
            .border_1()
            .border_color(c.accent)
            .text_color(c.ink)
            .text_size(theme::SMALL)
            .child(self.0.clone())
    }
}

pub struct Gone {
    id: String,
    name: String,
    why: String,
}

/// 中间显示什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Files,
    Trash,
    Projects,
    Settings,
}

pub struct Shell {
    pub store: Store,
    changed: async_channel::Sender<()>,
    pub overview: Option<Rc<Overview>>,
    problem: Option<Problem>,
    /// 一时的错误，例如正被占用；会自动再试。
    trouble: Option<String>,
    live: bool,

    pub listing: Listing,
    finder: Finder,
    input: Entity<InputState>,
    search_open: bool,
    nav_filter: Entity<InputState>,
    nav_filter_text: String,
    pub selected: Option<String>,
    /// 多选的文件编号集合。
    pub selected_ids: BTreeSet<String>,
    anchor_row: Option<usize>,
    /// 刚才还选中、现在已经不在的文件。
    pub gone: Option<Gone>,
    pub preview: Entity<Preview>,
    pub trash: Entity<TrashPage>,
    pub projects: Entity<ProjectsPage>,
    pub settings: Entity<SettingsPage>,
    /// 第一次使用时选存放目录。
    setup: Option<Entity<RootForm>>,
    pub page: Page,
    pub changes: Changes,
    pub prefs: UiPrefs,
    pub expanded_projects: BTreeSet<ProjectName>,
    collapsed_projects: BTreeSet<ProjectName>,
    collapsed_clients: BTreeSet<String>,
    open_with: BTreeMap<String, String>,
    dragging: Option<Splitter>,

    /// 只发生一次的事。命令行随后可能从磁盘上取走，这里收到了就留着，直到用户点“知道了”。
    once: Vec<Warning>,
    /// 现在一直存在的情况，解决后自己消失。
    lasting: Vec<Warning>,
    /// 用户点过“知道了”的，不再主动显示。
    seen: Vec<Warning>,
    show_all_notices: bool,

    nav: Vec<NavItem>,
    pub nav_open: bool,
    pub detail_open: bool,
    nav_focus: FocusHandle,
    pub list_focus: FocusHandle,
    nav_scroll: ScrollHandle,
    list_scroll: VirtualListScrollHandle,
    _refresh: Task<()>,
    _poll: Task<()>,
    _search: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Shell {
    pub fn new(
        store: Store,
        changes: (async_channel::Sender<()>, async_channel::Receiver<()>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Shell {
        let (changed, incoming) = changes;
        let prefs = UiPrefs::load();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索文件名和正文"));
        let nav_filter = cx.new(|cx| InputState::new(window, cx).placeholder("筛选目录"));
        let preview = cx.new(|cx| Preview::new(store.clone(), window, cx));
        let trash = cx.new(|_| TrashPage::new(store.clone()));
        let projects = cx.new(|_| ProjectsPage::new());
        let settings = cx.new(|_| SettingsPage::new(store.clone()));
        settings.update(cx, |s, cx| s.set_appearance(prefs.theme, prefs.font_scale, prefs.close_to_tray, cx));
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::PressEnter { .. } => this.enter_list(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&nav_filter, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.nav_filter_text = input.read(cx).value().to_string();
                    this.rebuild(cx);
                }
            }),
            cx.subscribe_in(&preview, window, |this, _, event, window, cx| this.preview_event(event, window, cx)),
            cx.on_focus_lost(window, Self::regain_focus),
            cx.subscribe_in(&trash, window, |this, _, event, window, cx| this.trash_event(event, window, cx)),
            cx.subscribe_in(&projects, window, |this, _, event, window, cx| this.projects_event(event, window, cx)),
            cx.subscribe_in(&settings, window, |this, _, event, window, cx| this.settings_event(event, window, cx)),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.prefs.theme == ThemeChoice::System {
                    theme::apply_choice(this.prefs.theme, this.prefs.font_scale, window.appearance(), cx);
                }
            }),
            // 切回窗口时补看一眼，网络盘等监视不到的变化也能赶上。
            cx.observe_window_activation(window, |this, window, _| {
                if window.is_window_active() {
                    this.request_refresh();
                }
            }),
        ];
        let mut listing = Listing::default();
        if let Some(saved) = prefs.last_place.clone() {
            listing.query.place = saved.into_place();
        }
        let list_focus = cx.focus_handle().tab_stop(true);
        window.focus(&list_focus, cx);
        Shell {
            changed: changed.clone(),
            overview: None,
            problem: None,
            trouble: None,
            live: true,
            listing,
            finder: Finder::default(),
            input,
            search_open: false,
            nav_filter,
            nav_filter_text: String::new(),
            selected: None,
            selected_ids: BTreeSet::new(),
            anchor_row: None,
            gone: None,
            preview,
            trash,
            projects,
            settings,
            setup: None,
            page: Page::Files,
            changes: Changes::default(),
            prefs,
            expanded_projects: BTreeSet::new(),
            collapsed_projects: BTreeSet::new(),
            collapsed_clients: BTreeSet::new(),
            open_with: BTreeMap::new(),
            dragging: None,
            once: Vec::new(),
            lasting: Vec::new(),
            seen: Vec::new(),
            show_all_notices: false,
            nav: Vec::new(),
            nav_open: false,
            detail_open: false,
            nav_focus: cx.focus_handle().tab_stop(true),
            list_focus,
            nav_scroll: ScrollHandle::new(),
            list_scroll: VirtualListScrollHandle::new(),
            _refresh: Self::keep_fresh(store.clone(), incoming, window, cx),
            _poll: Self::poll(changed, window, cx),
            _search: Task::ready(()),
            _subscriptions: subscriptions,
            store,
        }
    }

    // ---- 刷新 ----

    pub fn request_refresh(&self) {
        _ = self.changed.try_send(());
    }

    /// 所有扫描都在这一个任务里依次进行：同一时间只有一次，来不及处理的变化合并成下一次。
    fn keep_fresh(
        store: Store,
        incoming: async_channel::Receiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let started = Instant::now();
                let store = store.clone();
                let result = cx.background_executor().spawn(async move { store.load() }).await;
                let took = started.elapsed();
                trace::log(|| format!("扫描 {} ms", took.as_millis()));
                if this.update_in(cx, |this, window, cx| this.loaded(result, window, cx)).is_err() {
                    return;
                }
                // 文件不断变化时，扫描最多占四分之一的时间。
                // 等别人释放锁也算在用时里，所以要有上限，不然等过一次锁就会很久不刷新。
                cx.background_executor().timer((took * 3).min(LONGEST_REST)).await;
                if incoming.recv().await.is_err() {
                    return;
                }
                cx.background_executor().timer(SETTLE).await;
                while incoming.try_recv().is_ok() {}
            }
        })
    }

    fn poll(changed: async_channel::Sender<()>, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let Ok(needed) =
                    this.update(cx, |this, _| !this.live || this.problem.is_some() || this.trouble.is_some())
                else {
                    return;
                };
                if needed {
                    _ = changed.try_send(());
                }
            }
        })
    }

    fn loaded(&mut self, result: Result<Loaded, Problem>, window: &mut Window, cx: &mut Context<Self>) {
        self.trouble = None;
        match result {
            Ok(loaded) => self.accept(loaded, window, cx),
            // 已经有内容时，一时的错误不必把内容撤下。
            Err(Problem::Busy(message)) => self.trouble = Some(message),
            Err(problem) => {
                self.prepare_setup(&problem, window, cx);
                // 目录都不可用了，继续显示旧内容会让人误以为还在。
                self.problem = Some(problem);
                self.overview = None;
                self.nav.clear();
                self.listing.clear();
            }
        }
        cx.notify();
    }

    fn accept(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        let Loaded { overview, open_with, live } = loaded;
        self.problem = None;
        self.setup = None;
        self.live = live;
        self.collect_notices(&overview);
        let overview = Rc::new(overview);
        self.overview = Some(overview.clone());
        self.open_with = open_with.clone();
        self.listing.query.place.settle(&overview);
        let valid_ids: BTreeSet<&str> = overview.files.iter().map(|f| f.id.as_str()).collect();
        self.selected_ids.retain(|id| valid_ids.contains(id.as_str()));
        self.rebuild(cx);
        self.preview.update(cx, |p, cx| p.configure(&overview.root, open_with, cx));
        self.fill_page(cx);
        self.reveal(&overview, window, cx);

        // 读不了的任务修好、或移动完成之后，接着看原来那个文件。
        if let Some(gone) = self.gone.take_if(|gone| overview.files.iter().any(|f| f.id == gone.id)) {
            self.selected = Some(gone.id);
        }
        // 有没保存的修改时，选中的总是正在改的那个，否则下面会换掉编辑器。
        if self.preview.read(cx).dirty(cx) {
            self.selected = self.preview.read(cx).file().map(|f| f.id.clone());
            self.gone = None;
        }
        if let Some(id) = &self.selected {
            // 按编号跟着走，改名和移动后仍是同一个文件。
            let file = overview.files.iter().find(|f| &f.id == id).cloned();
            if file.is_none() && self.preview.read(cx).dirty(cx) {
                // 没保存的修改还在编辑器里，留着让用户决定。
                let why = self.preview.read(cx).file().map(|f| why_gone(&overview, f));
                self.preview.update(cx, |p, cx| p.lost(why.unwrap_or_default(), cx));
                return self.search_again(cx);
            }
            if file.is_none() {
                let gone = |f: &FileInfo| Gone { id: f.id.clone(), name: f.name.clone(), why: why_gone(&overview, f) };
                self.gone = self.preview.read(cx).file().map(gone);
                self.selected = None;
                // 正文连同焦点一起消失，快捷键会失灵，所以交还给列表。
                if !self.nav_focus.is_focused(window) && !self.input.focus_handle(cx).is_focused(window) {
                    window.focus(&self.list_focus, cx);
                }
            }
            self.preview.update(cx, |p, cx| p.show(file, window, cx));
        }
        self.search_again(cx);
    }

    /// 除了文件列表，其他页面打开时、资料或配置有变化时都重新取一遍内容。
    pub fn fill_page(&mut self, cx: &mut Context<Self>) {
        let Some(overview) = self.overview.clone() else { return };
        match self.page {
            Page::Files => {}
            Page::Trash => self.trash.update(cx, |p, cx| p.show(overview, cx)),
            Page::Projects => self.projects.update(cx, |p, cx| p.show(overview, cx)),
            Page::Settings => self.settings.update(cx, |p, cx| p.show(cx)),
        }
    }

    /// 还没有配置时准备好表单。已经在填的不换掉。
    fn prepare_setup(&mut self, problem: &Problem, window: &mut Window, cx: &mut Context<Self>) {
        let Problem::NotConfigured(path) = problem else {
            self.setup = None;
            return;
        };
        if self.setup.is_none() {
            let form = cx.new(|cx| RootForm::new(self.store.clone(), Some(path.clone()), window, cx));
            cx.subscribe(&form, |this, _, _: &RootEvent, _| this.request_refresh()).detach();
            window.focus(&form.focus_handle(cx), cx);
            self.setup = Some(form);
        }
    }

    fn search_again(&mut self, cx: &mut Context<Self>) {
        if self.finder.active() {
            self.request_search(cx);
        }
    }

    /// 刚存入或改过的文件出现之后转过去。
    fn reveal(&mut self, overview: &Overview, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reveal) = self.changes.reveal.take() else { return };
        let Some(file) = overview.files.iter().find(|f| f.id == reveal.id) else {
            // 这次扫描开始得早，还没看到它。
            self.changes.reveal = Some(reveal);
            return;
        };
        let Reveal { edit, .. } = reveal;
        self.page = Page::Files;
        if !self.listing.query.filter().accepts(file) {
            self.listing.query = Query { place: Place::of(file), ..Query::default() };
            self.rebuild(cx);
        }
        let file = file.clone();
        self.guard(window, cx, move |this, window, cx| {
            if let Some(i) = this.listing.position(&file.id) {
                this.list_scroll.scroll_to_item(i, ScrollStrategy::Top);
            }
            this.gone = None;
            this.selected = Some(file.id.clone());
            this.preview.update(cx, |p, cx| {
                p.show(Some(file), window, cx);
                if edit {
                    p.start_edit(window, cx);
                }
            });
            this.detail_open |= edit;
            cx.notify();
        });
    }

    // ---- 提示 ----

    fn collect_notices(&mut self, overview: &Overview) {
        self.lasting = lasting_notices(overview);
        // 情况解决、或磁盘上已经去掉之后，再次发生时要重新提示。
        self.seen.retain(|w| self.lasting.contains(w) || overview.alerts.contains(w));
        for alert in &overview.alerts {
            if !self.once.contains(alert) && !self.seen.contains(alert) {
                self.once.push(alert.clone());
            }
        }
    }

    /// 要主动显示的提示。
    fn unseen(&self) -> Vec<Warning> {
        let lasting = self.lasting.iter().filter(|w| w.urgent && !self.seen.contains(w));
        self.once.iter().chain(lasting).cloned().collect()
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        let shown = self.unseen();
        let once = std::mem::take(&mut self.once);
        self.seen.extend(shown.iter().cloned());
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let work = async move { store.dismiss_alerts(&shown) };
            if let Err(e) = cx.background_executor().spawn(work).await {
                // 没能从磁盘上去掉，下次打开还会出现，所以重新显示。
                _ = this.update(cx, |this, cx| {
                    this.seen.retain(|w| !once.contains(w));
                    this.once.extend(once);
                    this.trouble = Some(format!("提示没能标为已读：{e}"));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    // ---- 列表 ----

    /// 按现在的位置和筛选重排列表与导航。
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(overview) = &self.overview else { return };
        self.nav = nav_items_tree(
            overview,
            &self.listing.query.place,
            &self.collapsed_clients,
            &self.expanded_projects,
            &self.collapsed_projects,
            &self.nav_filter_text,
        );
        if !self.finder.active() {
            self.listing.browse(overview);
        }
        cx.notify();
    }

    /// 换位置或筛选之后调用。
    fn requery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_scroll.set_offset(Default::default());
        self.rebuild(cx);
        if self.finder.active() {
            self.request_search(cx);
        } else if self.selected.as_ref().is_some_and(|id| self.listing.position(id).is_none())
            // 有没保存的修改时留着，不为了换个位置就打断。
            && !self.preview.read(cx).dirty(cx)
        {
            self.select(None, window, cx);
        }
    }

    pub fn go(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Files {
            self.page = Page::Files;
            cx.notify();
        }
        if self.listing.query.place != place {
            if let Some(proj) = place.project() {
                self.collapsed_projects.remove(proj);
            }
            self.listing.query.place = place.clone();
            self.selected_ids.clear();
            self.anchor_row = None;
            self.prefs.last_place = Some(SavedPlace::from_place(&place));
            self.prefs.save();
            self.requery(window, cx);
        }
    }

    fn change_query(&mut self, change: impl FnOnce(&mut Query), window: &mut Window, cx: &mut Context<Self>) {
        change(&mut self.listing.query);
        self.requery(window, cx);
    }

    /// 返回 `false` 表示有未保存的修改，正在问用户。
    fn select(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let picked =
            row.and_then(|i| self.listing.rows.get(i)).map(|r| (r.file.clone(), r.first_match(&self.listing.terms)));
        let (file, term) = picked.unzip();
        if let Some(i) = row {
            self.list_scroll.scroll_to_item(i, ScrollStrategy::Top);
        }
        if file.is_some() && file.as_ref().map(|f| &f.id) == self.selected.as_ref() && self.preview.read(cx).editing() {
            return true;
        }
        self.guard(window, cx, move |this, window, cx| {
            this.gone = None;
            this.selected = file.as_ref().map(|f| f.id.clone());
            this.preview.update(cx, |p, cx| {
                p.show(file, window, cx);
                if let Some(term) = term.flatten() {
                    p.find_text(&term, window, cx);
                }
            });
            cx.notify();
        })
    }

    fn move_selection(&mut self, to: impl FnOnce(usize) -> usize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.listing.rows.len();
        if count == 0 {
            return;
        }
        let row = match self.selected.as_ref().and_then(|id| self.listing.position(id)) {
            Some(at) => to(at).min(count - 1),
            None => 0,
        };
        self.select(Some(row), window, cx);
    }

    fn enter_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        if self.selected.as_ref().and_then(|id| self.listing.position(id)).is_none() {
            self.move_selection(|_| 0, window, cx);
        }
    }

    fn open_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            self.detail_open = true;
            self.preview.update(cx, |p, cx| p.focus_body(window, cx));
            cx.notify();
        }
    }

    fn move_nav(&mut self, to: impl FnOnce(usize) -> usize, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.nav.iter().position(|n| n.place == self.listing.query.place).unwrap_or(0);
        let to = to(at).min(self.nav.len().saturating_sub(1));
        if let Some(item) = self.nav.get(to) {
            self.go(item.place.clone(), window, cx);
            // 展开别的项目后位置会变。
            let at = self.nav.iter().position(|n| n.place == self.listing.query.place);
            self.nav_scroll.scroll_to_item(at.unwrap_or(0));
        }
    }

    // ---- 搜索 ----

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.page = Page::Files;
        let text = self.input.read(cx).value();
        self.finder.terms = text.split_whitespace().map(str::to_owned).collect();
        if self.finder.active() {
            self.request_search(cx);
        } else {
            self.finder.stop();
            self.listing.terms.clear();
            self.list_scroll.set_offset(Default::default());
            self.rebuild(cx);
        }
        cx.notify();
    }

    /// 同一时间只有一个搜索。结果回来时条件已经变了，就丢掉再搜一次。
    fn request_search(&mut self, cx: &mut Context<Self>) {
        self.finder.generation += 1;
        cx.notify();
        if self.finder.running {
            return;
        }
        self.finder.running = true;
        let store = self.store.clone();
        self._search = cx.spawn(async move |this, cx| {
            loop {
                let Ok(before) = this.update(cx, |this, _| this.finder.generation) else { return };
                cx.background_executor().timer(TYPING).await;
                let next = this.update(cx, |this, _| {
                    let current = this.finder.generation;
                    if !this.finder.active() {
                        this.finder.running = false;
                        return None;
                    }
                    // 还在输入，接着等。
                    let request = (current == before)
                        .then(|| (this.finder.terms.clone(), this.listing.query.search_filter(this.finder.everywhere)));
                    Some((current, request))
                });
                let Ok(Some((generation, request))) = next else { return };
                let Some((terms, filter)) = request else { continue };
                let store = store.clone();
                let started = Instant::now();
                let words = terms.clone();
                let work = async move { store.search(&words, &filter, Listing::LIMIT) };
                let result = cx.background_executor().spawn(work).await;
                trace::log(|| format!("搜索 {terms:?} {} ms", started.elapsed().as_millis()));
                let done = this.update(cx, |this, cx| {
                    if this.finder.generation != generation {
                        return false;
                    }
                    this.finder.running = false;
                    match result {
                        Ok(found) => {
                            this.finder.failed = None;
                            this.listing.found(terms, found);
                        }
                        Err(Problem::NotConfigured(_)) => this.request_refresh(),
                        Err(Problem::BadConfig(e) | Problem::BadRoot(e) | Problem::Busy(e)) => {
                            this.finder.failed = Some(e);
                        }
                    }
                    cx.notify();
                    true
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        });
    }

    /// 有焦点的按钮随内容一起消失后，由列表或正文接住，快捷键才继续有用。
    fn regain_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let alone = window.viewport_size().width <= NARROW && self.detail_open;
        if alone && self.page == Page::Files && self.gone.is_none() && self.problem.is_none() {
            self.preview.update(cx, |p, cx| p.focus_body(window, cx));
        } else {
            window.focus(&self.list_focus, cx);
        }
    }

    fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        self.typed(cx);
        window.focus(&self.list_focus, cx);
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Files;
        self.search_open = true;
        self.input.update(cx, |i, cx| {
            i.focus(window, cx);
            i.select_all(window, cx);
        });
        cx.notify();
    }

    /// Esc 依次关闭：目录、回收站等页面、查找条、编辑、搜索、多选、详情。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_open {
            self.nav_open = false;
        } else if self.page != Page::Files {
            self.page = Page::Files;
            window.focus(&self.list_focus, cx);
        } else if self.preview.update(cx, |p, cx| p.close_find(window, cx)) {
        } else if self.preview.read(cx).editing() {
            self.guard(window, cx, |this, window, cx| this.preview.update(cx, |p, cx| p.focus_body(window, cx)));
        } else if self.finder.active() || self.search_open {
            self.leave_search(window, cx);
        } else if self.selected_ids.len() > 1 {
            self.selected_ids.clear();
        } else if self.detail_open {
            self.detail_open = false;
            window.focus(&self.list_focus, cx);
        }
        cx.notify();
    }

    fn toggle_nav(&mut self, cx: &mut Context<Self>) {
        self.prefs.nav_collapsed = !self.prefs.nav_collapsed;
        self.prefs.save();
        cx.notify();
    }

    fn rename_nav_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.listing.query.place.clone() {
            Place::Client(c) => self.rename_client_dialog(c, window, cx),
            Place::Project(p) => self.edit_project_by_name(p, window, cx),
            Place::Task(p, t) => self.rename_or_move_task(p, t, window, cx),
            Place::All => {}
        }
    }

    fn delete_nav_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.listing.query.place.clone() {
            Place::Client(c) => self.ask_delete_client(c, window, cx),
            Place::Project(p) => self.ask_delete_project(p, window, cx),
            Place::Task(p, t) => self.ask_delete_task(p, t, window, cx),
            Place::All => {}
        }
    }

    // ---- 绘制 ----

    fn notices(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let c = colors(cx);
        let all = self.show_all_notices;
        let list = if all { self.every_notice() } else { self.unseen() };
        if list.is_empty() {
            return None;
        }
        let action = if all {
            button("hide-notices", "收起").on_click(cx.listener(|this, _, _, cx| {
                this.show_all_notices = false;
                cx.notify();
            }))
        } else {
            button("dismiss", "知道了").on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)))
        };
        let label = list.iter().map(notice_text).collect::<Vec<_>>().join("\n");
        let lines = list.iter().map(|w| div().py(px(2.)).child(notice_text(w))).collect::<Vec<_>>();
        Some(
            div()
                .flex_none()
                .flex()
                .items_start()
                .gap(px(12.))
                .px(px(14.))
                .py(px(10.))
                .border_b_1()
                .border_color(c.line)
                .bg(c.mark)
                .child(icon(IconName::Bell, cx).text_color(c.ink).mt(px(4.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .max_h(px(140.))
                        .overflow_y_scrollbar()
                        .child(div().id("notices").role(Role::Alert).aria_label(label).children(lines).test_support()),
                )
                .child(action),
        )
    }

    /// 现在存在的全部提示，包括不紧急的和已经看过的。
    fn every_notice(&self) -> Vec<Warning> {
        self.once.iter().chain(&self.lasting).cloned().collect()
    }

    fn nav(&self, floating: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let here = &self.listing.query.place;
        let height = if floating { px(40.) } else { px(28.) };
        let shell = cx.entity().downgrade();
        let show_nav_filter =
            self.overview.as_ref().is_some_and(|o| o.projects.len() >= 4) || !self.nav_filter_text.is_empty();
        let items = self.nav.iter().enumerate().map(|(i, item)| {
            let on = &item.place == here && self.page == Page::Files;
            let place = item.place.clone();
            let place_menu = item.place.clone();
            let place_drop = item.place.clone();
            let place_toggle = item.place.clone();
            let client = matches!(item.place, Place::Client(_));
            let is_project = matches!(item.place, Place::Project(_));
            let is_task = matches!(item.place, Place::Task(..));
            let chevron = item.expandable.then(|| {
                let is_expanded = item.expanded;
                let arrow = if is_expanded { IconName::ChevronDown } else { IconName::ChevronRight };
                div()
                    .id(("nav-toggle", i))
                    .flex_none()
                    .p(px(2.))
                    .cursor_pointer()
                    .child(icon(arrow, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        match &place_toggle {
                            Place::Client(c) if is_expanded => {
                                this.collapsed_clients.insert(c.clone());
                            }
                            Place::Client(c) => {
                                this.collapsed_clients.remove(c);
                            }
                            Place::Project(p) if is_expanded => {
                                this.expanded_projects.remove(p);
                                this.collapsed_projects.insert(p.clone());
                            }
                            Place::Project(p) => {
                                this.collapsed_projects.remove(p);
                                this.expanded_projects.insert(p.clone());
                            }
                            _ => {}
                        }
                        this.rebuild(cx);
                    }))
            });
            let quick_add = match &item.place {
                Place::Client(client_name) => {
                    let client_name = client_name.clone();
                    Some(
                        div()
                            .id(("nav-add-proj", i))
                            .flex_none()
                            .p(px(2.))
                            .cursor_pointer()
                            .text_color(c.muted)
                            .hover(|s| s.bg(c.selected).text_color(c.ink))
                            .child(icon(IconName::Plus, cx).size(px(13.)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.register_for_client(client_name.clone(), window, cx);
                            })),
                    )
                }
                Place::Project(project) => {
                    let project = project.clone();
                    Some(
                        div()
                            .id(("nav-add-task", i))
                            .flex_none()
                            .p(px(2.))
                            .cursor_pointer()
                            .text_color(c.muted)
                            .hover(|s| s.bg(c.selected).text_color(c.ink))
                            .child(icon(IconName::Plus, cx).size(px(13.)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.create_task_in(project.clone(), window, cx);
                            })),
                    )
                }
                _ => None,
            };
            let row = div()
                .id(("nav", i))
                .role(Role::TreeItem)
                .aria_label(item.label.clone())
                .aria_selected(on)
                .test_support()
                .relative()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_h(height)
                .ml(if is_task { px(22.) } else { px(8.) })
                .mr(px(16.))
                .pl(if is_task {
                    px(12.)
                } else if is_project && !item.expandable {
                    px(26.)
                } else {
                    px(8.)
                })
                .pr(px(8.))
                .py(px(3.))
                .cursor_pointer()
                .when(is_task, |d| d.border_l_1().border_color(if on { c.accent } else { c.line }))
                .when(client, |d| d.mt(px(8.)).text_size(px(12.)).font_weight(bold()).text_color(c.muted))
                .children(chevron)
                .when(matches!(item.place, Place::All), |d| d.child(icon(IconName::FolderOpen, cx)))
                .when(is_project, |d| d.child(icon(IconName::Folder, cx)))
                .hover(|s| s.bg(c.hover))
                .when(on, |d| {
                    d.bg(c.card).border_1().border_color(c.line).text_color(c.ink).font_weight(bold()).child(marker(cx))
                })
                .child(div().flex_1().min_w_0().truncate().child(SharedString::from(item.label.clone())))
                .children(quick_add)
                .child(badge(item.count.to_string(), cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.nav_focus, cx);
                    this.nav_open = false;
                    this.detail_open = false;
                    this.go(place.clone(), window, cx);
                }))
                .when(is_task, |d| {
                    let Place::Task(proj, task) = item.place.clone() else { return d };
                    let badge = format!("移动任务：{task}");
                    d.on_drag(DragTask { project: proj, task }, move |_, _, _, cx| cx.new(|_| DragBadge(badge.clone())))
                })
                .when(is_project || is_task, |d| {
                    let drop_files_place = place_drop.clone();
                    d.drag_over::<DragFiles>(|s, _, _, cx| {
                        s.bg(colors(cx).mark).border_1().border_color(colors(cx).accent)
                    })
                    .on_drop(cx.listener(move |this, drag: &DragFiles, window, cx| {
                        this.move_files_to_place(drag.ids.clone(), drop_files_place.clone(), window, cx);
                    }))
                })
                .when(is_project, |d| {
                    let Place::Project(dest_proj) = place_drop else { return d };
                    d.drag_over::<DragTask>(|s, _, _, cx| {
                        s.bg(colors(cx).mark).border_1().border_color(colors(cx).accent)
                    })
                    .on_drop(cx.listener(move |this, drag: &DragTask, window, cx| {
                        this.drop_move_task(drag.project.clone(), drag.task.clone(), dest_proj.clone(), window, cx);
                    }))
                });
            let shell = shell.clone();
            row.context_menu(move |menu, _, _| match place_menu.clone() {
                Place::All => {
                    let s1 = shell.clone();
                    let s2 = shell.clone();
                    menu.item(PopupMenuItem::new("登记新项目").on_click(move |_, window, cx| {
                        _ = s1.update(cx, |this, cx| this.register(None, window, cx));
                    }))
                    .item(PopupMenuItem::new("在文件管理器中打开根目录").on_click(
                        move |_, _, cx| {
                            _ = s2.update(cx, |this, cx| this.reveal_place_in_fm(&Place::All, cx));
                        },
                    ))
                }
                Place::Client(client_name) => {
                    let (c1, c2, c3, c4) = (client_name.clone(), client_name.clone(), client_name.clone(), client_name);
                    let (s1, s2, s3, s4) = (shell.clone(), shell.clone(), shell.clone(), shell.clone());
                    menu.item(PopupMenuItem::new("新建项目").on_click(move |_, window, cx| {
                        _ = s1.update(cx, |this, cx| this.register_for_client(c1.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("重命名客户").on_click(move |_, window, cx| {
                        _ = s2.update(cx, |this, cx| this.rename_client_dialog(c2.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("在文件管理器中打开").on_click(move |_, _, cx| {
                        _ = s3.update(cx, |this, cx| this.reveal_place_in_fm(&Place::Client(c3.clone()), cx));
                    }))
                    .separator()
                    .item(PopupMenuItem::new("删除客户").on_click(move |_, window, cx| {
                        _ = s4.update(cx, |this, cx| this.ask_delete_client(c4.clone(), window, cx));
                    }))
                }
                Place::Project(project) => {
                    let (p1, p2, p3, p4, p5) =
                        (project.clone(), project.clone(), project.clone(), project.clone(), project);
                    let (s1, s2, s3, s4, s5) =
                        (shell.clone(), shell.clone(), shell.clone(), shell.clone(), shell.clone());
                    menu.item(PopupMenuItem::new("新建任务").on_click(move |_, window, cx| {
                        _ = s1.update(cx, |this, cx| this.create_task_in(p1.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("新增文件").on_click(move |_, window, cx| {
                        _ = s2.update(cx, |this, cx| this.add_in_place(Place::Project(p2.clone()), window, cx));
                    }))
                    .separator()
                    .item(PopupMenuItem::new("编辑 / 改名 / 移动项目").on_click(move |_, window, cx| {
                        _ = s3.update(cx, |this, cx| this.edit_project_by_name(p3.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("在文件管理器中打开").on_click(move |_, _, cx| {
                        _ = s4.update(cx, |this, cx| this.reveal_place_in_fm(&Place::Project(p4.clone()), cx));
                    }))
                    .separator()
                    .item(PopupMenuItem::new("删除项目").on_click(move |_, window, cx| {
                        _ = s5.update(cx, |this, cx| this.ask_delete_project(p5.clone(), window, cx));
                    }))
                }
                Place::Task(project, task) => {
                    let (p1, t1) = (project.clone(), task.clone());
                    let (p2, t2) = (project.clone(), task.clone());
                    let (p3, t3) = (project.clone(), task.clone());
                    let (p4, t4) = (project, task);
                    let (s1, s2, s3, s4) = (shell.clone(), shell.clone(), shell.clone(), shell.clone());
                    menu.item(PopupMenuItem::new("新增文件").on_click(move |_, window, cx| {
                        _ = s1
                            .update(cx, |this, cx| this.add_in_place(Place::Task(p1.clone(), t1.clone()), window, cx));
                    }))
                    .item(PopupMenuItem::new("改名或移动任务").on_click(move |_, window, cx| {
                        _ = s2.update(cx, |this, cx| this.rename_or_move_task(p2.clone(), t2.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("在文件管理器中打开").on_click(move |_, _, cx| {
                        _ = s3.update(cx, |this, cx| this.reveal_place_in_fm(&Place::Task(p3.clone(), t3.clone()), cx));
                    }))
                    .separator()
                    .item(PopupMenuItem::new("删除任务").on_click(move |_, window, cx| {
                        _ = s4.update(cx, |this, cx| this.ask_delete_task(p4.clone(), t4.clone(), window, cx));
                    }))
                }
            })
        });
        let nav = div()
            .id("nav")
            .role(Role::Tree)
            .aria_label("目录")
            .test_support()
            .key_context("Nav")
            .track_focus(&self.nav_focus)
            .size_full()
            .bg(c.band)
            .border_r_1()
            .border_color(if floating { c.strong_line } else { c.line })
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll)
            .vertical_scrollbar(&self.nav_scroll)
            .py(px(8.))
            .on_action(cx.listener(|this, _: &Up, w, cx| this.move_nav(|i| i.saturating_sub(1), w, cx)))
            .on_action(cx.listener(|this, _: &Down, w, cx| this.move_nav(|i| i + 1, w, cx)))
            .on_action(cx.listener(|this, _: &First, w, cx| this.move_nav(|_| 0, w, cx)))
            .on_action(cx.listener(|this, _: &Last, w, cx| this.move_nav(|_| usize::MAX, w, cx)))
            .on_action(cx.listener(|this, _: &Open, w, cx| {
                this.nav_open = false;
                this.enter_list(w, cx);
            }))
            .on_action(cx.listener(|this, _: &Right, w, cx| {
                this.nav_open = false;
                this.enter_list(w, cx);
            }))
            .on_action(cx.listener(|this, _: &Rename, w, cx| this.rename_nav_current(w, cx)))
            .on_action(cx.listener(|this, _: &Delete, w, cx| this.delete_nav_current(w, cx)))
            .when(show_nav_filter, |d| {
                d.child(
                    div().pl(px(8.)).pr(px(16.)).pb(px(6.)).child(
                        Input::new(&self.nav_filter)
                            .id("nav-filter")
                            .aria_label("筛选目录")
                            .h(px(28.))
                            .bg(c.field)
                            .cleanable(true),
                    ),
                )
            })
            .children(items);
        let count = |n: fn(&Overview) -> usize| self.overview.as_ref().map(|o| n(o));
        let pages = [
            (Page::Projects, "open-projects", "项目登记", IconName::FolderGit2, count(|o| o.projects.len())),
            (Page::Trash, "open-trash", "回收站", IconName::Trash, count(|o| o.trash.len())),
            (Page::Settings, "open-settings", "设置", IconName::Settings, None),
        ];
        let frame = focus_frame(cx);
        let pages = pages.into_iter().map(|(page, id, label, mark, count)| {
            let frame = frame.clone();
            let active = self.page == page;
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .test_support()
                .tab_index(0)
                .focus_visible(|s| s.shadow(frame))
                .relative()
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(34.))
                .mx(px(8.))
                .px(px(8.))
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .when(active, |d| d.bg(c.card).border_1().border_color(c.line).font_weight(bold()).child(marker(cx)))
                .child(icon(mark, cx))
                .child(div().flex_1().child(label))
                .children(count.map(|n| badge(n.to_string(), cx)))
                .on_click(cx.listener(move |this, _, window, cx| this.open_page(page, window, cx)))
        });
        let pages = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(6.))
            .border_t_1()
            .border_r_1()
            .border_color(c.line)
            .bg(c.band)
            .children(pages);
        let tree = div().relative().flex_1().min_h_0().child(nav).child(focus_ring(&self.nav_focus));
        div().size_full().flex().flex_col().child(tree).child(pages)
    }

    /// 折叠态的 48px 图标窄栏（仿 EasyUI Sidebar 的 icon-only 模式，带 tooltip）。
    fn nav_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let here = &self.listing.query.place;
        let all_on = self.page == Page::Files && *here == Place::All;
        let projects: Vec<(ProjectName, usize)> = self
            .nav
            .iter()
            .filter_map(|item| match &item.place {
                Place::Project(p) => Some((p.clone(), item.count)),
                _ => None,
            })
            .collect();
        let proj_icons = projects.into_iter().enumerate().map(|(i, (proj, count))| {
            let on = self.page == Page::Files && here.project() == Some(&proj);
            let label = format!("{} / {}（{count}）", proj.client, proj.name);
            Button::new(("rail-proj", i))
                .ghost()
                .size(px(34.))
                .icon(IconName::Folder)
                .tooltip(label)
                .when(on, |b| b.selected(true))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.go(Place::Project(proj.clone()), window, cx);
                }))
        });
        let pages = [
            (Page::Projects, "rail-projects", "项目登记", IconName::FolderGit2),
            (Page::Trash, "rail-trash", "回收站", IconName::Trash),
            (Page::Settings, "rail-settings", "设置", IconName::Settings),
        ];
        let page_icons = pages.into_iter().map(|(page, id, label, mark)| {
            Button::new(id)
                .ghost()
                .size(px(34.))
                .icon(mark)
                .tooltip(label)
                .when(self.page == page, |b| b.selected(true))
                .on_click(cx.listener(move |this, _, window, cx| this.open_page(page, window, cx)))
        });
        div()
            .w(px(48.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .bg(c.band)
            .border_r_1()
            .border_color(c.line)
            .py(px(8.))
            .gap(px(4.))
            .child(
                Button::new("rail-all")
                    .ghost()
                    .size(px(34.))
                    .icon(IconName::FolderOpen)
                    .tooltip("全部文件")
                    .when(all_on, |b| b.selected(true))
                    .on_click(cx.listener(|this, _, window, cx| this.go(Place::All, window, cx))),
            )
            .child(div().w(px(24.)).h(px(1.)).bg(c.line).my(px(2.)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .children(proj_icons),
            )
            .child(div().w(px(24.)).h(px(1.)).bg(c.line).my(px(2.)))
            .children(page_icons)
    }

    fn list(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let searching = self.finder.active();
        let query = &self.listing.query;
        let (title, place) = match (&self.finder.failed, searching) {
            (Some(_), true) => ("搜索没有完成".to_owned(), query.place.search_label(self.finder.everywhere)),
            (None, true) => {
                let words = self.finder.terms.join(" ");
                let title = if self.finder.running {
                    format!("正在搜索“{words}”……")
                } else {
                    format!("“{words}”找到 {} 个文件", self.listing.total)
                };
                (title, query.place.search_label(self.finder.everywhere))
            }
            _ => {
                let subtitle = if query.extra_filters() > 0 || query.usage.is_some() {
                    format!("{} · 显示 {} 个", query.place.subtitle(), self.listing.total)
                } else {
                    query.place.subtitle()
                };
                (query.place.title(), subtitle)
            }
        };
        let widen = (searching && query.place != Place::All).then(|| {
            let label = if self.finder.everywhere { query.place.narrow_label() } else { "搜全部项目" };
            button("search-scope", label).on_click(cx.listener(|this, _, window, cx| {
                this.finder.everywhere = !this.finder.everywhere;
                this.requery(window, cx);
            }))
        });
        let usages = std::iter::once(None).chain(Usage::ALL.map(Some)).enumerate().map(|(i, usage)| {
            tab(("usage", i), usage.map_or("全部", Usage::as_str), query.usage == usage, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.change_query(|q| q.usage = usage, window, cx)))
                .test_support()
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(self.search_open || searching, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(14.))
                        .py(px(8.))
                        .bg(c.card)
                        .border_b_1()
                        .border_color(c.line)
                        .child(
                            div()
                                .key_context("SearchBox")
                                .flex_1()
                                .min_w_0()
                                .border_1()
                                .border_color(c.line)
                                .bg(c.field)
                                .child(
                                    Input::new(&self.input)
                                        .id("search")
                                        .aria_label("搜索文件名和正文")
                                        .h(px(30.))
                                        .bg(c.field)
                                        .bordered(false)
                                        .cleanable(true)
                                        .prefix(icon(IconName::Search, cx))
                                        .suffix(kbd("Esc", cx)),
                                ),
                        )
                        .child(tool("search-close", "关闭", None).on_click(cx.listener(|this, _, window, cx| {
                            this.leave_search(window, cx);
                        }))),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .child(
                                div()
                                    .id("list-title")
                                    .role(Role::Status)
                                    .aria_label(title.clone())
                                    .test_support()
                                    .text_size(px(18.))
                                    .line_height(px(24.))
                                    .font_weight(bold())
                                    .child(title),
                            )
                            .child(note(cx).child(place)),
                    )
                    .children(widen)
                    .child(
                        button("add", "新增")
                            .primary()
                            .tooltip("Ctrl+N")
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .gap_x(px(14.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(c.line)
                    .children(usages)
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .when(!searching, |d| d.child(self.sort_menu(cx)))
                            .child(self.filter_menu(cx)),
                    ),
            )
            .children(self.batch_bar(cx))
            .children(self.filter_line(cx))
            .children(self.search_notes().map(|text| note(cx).px(px(14.)).py(px(6.)).child(text)))
            .child(self.rows(width, cx))
    }

    fn sort_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.listing.query.sort;
        let label = if current == SortOrder::ChangedDesc { "排序".to_owned() } else { current.label().to_owned() };
        let this = cx.entity().downgrade();
        tool("sort", label, Some(current != SortOrder::ChangedDesc)).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                SortOrder::ALL.into_iter().fold(menu, |menu, order| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(order.label()).checked(current == order).on_click(
                        move |_, window, cx| {
                            _ = this.update(cx, |this, cx| this.change_query(|q| q.sort = order, window, cx));
                        },
                    ))
                })
            },
        )
    }

    fn batch_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let n = self.selected_ids.len();
        (n > 1).then(|| {
            let c = colors(cx);
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(6.))
                .border_b_1()
                .border_color(c.line)
                .bg(c.selected)
                .child(div().font_weight(bold()).text_size(theme::SMALL).child(format!("已选 {n} 个文件")))
                .child(button("batch-move", "移动").on_click(cx.listener(|this, _, window, cx| {
                    this.batch_move_dialog(window, cx);
                })))
                .child(button("batch-tag", "改标签").on_click(cx.listener(|this, _, window, cx| {
                    this.batch_tag_dialog(window, cx);
                })))
                .child(button("batch-delete", "删除").danger().on_click(cx.listener(|this, _, window, cx| {
                    this.batch_delete(window, cx);
                })))
                .child(tool("batch-clear", "取消选择", None).ml_auto().on_click(cx.listener(|this, _, _, cx| {
                    this.selected_ids.clear();
                    cx.notify();
                })))
        })
    }

    fn filter_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.listing.query.clone();
        let tags = self.overview.as_ref().map(|o| query.tags_here(o)).unwrap_or_default();
        let sources = self.overview.as_ref().map(|o| query.sources_here(o)).unwrap_or_default();
        let active = query.extra_filters();
        let label = if active == 0 { "筛选".to_owned() } else { format!("筛选 {active}") };
        let this = cx.entity().downgrade();
        tool("filter", label, Some(active > 0)).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let item = |label: String, on: bool, change: Rc<dyn Fn(&mut Query)>| {
                let this = this.clone();
                PopupMenuItem::new(label).checked(on).on_click(move |_, window, cx| {
                    let change = change.clone();
                    _ = this.update(cx, |this, cx| this.change_query(|q| change(q), window, cx));
                })
            };
            // 不给时间一组加标题：菜单打开时会滚到选中的一项，把标题藏起来。
            let mut menu = menu.scrollable(true).max_h(px(480.));
            for period in Period::ALL {
                let set = Rc::new(move |q: &mut Query| q.period = period);
                menu = menu.item(item(period.label().into(), query.period == period, set));
            }
            if !sources.is_empty() {
                menu = menu.separator().label("来源");
                for (source, count) in &sources {
                    let on = query.source.as_deref() == Some(source.as_str());
                    let name = source.clone();
                    let toggle = Rc::new(move |q: &mut Query| {
                        q.source = if q.source.as_deref() == Some(name.as_str()) { None } else { Some(name.clone()) };
                    });
                    menu = menu.item(item(format!("{source}  {count}"), on, toggle));
                }
            }
            menu = menu.separator().label(if tags.is_empty() { "这里没有带标签的文件" } else { "标签" });
            for (tag, count) in &tags {
                let on = query.tags.contains(tag);
                let name = tag.clone();
                let toggle = Rc::new(move |q: &mut Query| q.toggle_tag(&name));
                menu = menu.item(item(format!("{tag}  {count}"), on, toggle));
            }
            menu
        })
    }

    /// 时间、来源和标签条件收在菜单里，开着的时候另起一行写明，免得忘了。
    fn filter_line(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let query = &self.listing.query;
        (query.extra_filters() > 0).then(|| {
            let mut parts = Vec::new();
            if query.period != Period::All {
                parts.push(query.period.label().to_owned());
            }
            if let Some(source) = &query.source {
                parts.push(format!("来源：{source}"));
            }
            parts.extend(query.tags.iter().map(|t| format!("标签：{t}")));
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(4.))
                .bg(colors(cx).band)
                .child(note(cx).flex_1().min_w_0().child(parts.join("，")))
                .child(tool("clear-filter", "清除", None).on_click(cx.listener(|this, _, window, cx| {
                    this.change_query(Query::clear_extra, window, cx);
                })))
        })
    }

    fn search_notes(&self) -> Option<String> {
        if !self.finder.active() || self.finder.running {
            return None;
        }
        let mut notes = Vec::new();
        if self.listing.total > self.listing.rows.len() {
            notes.push(format!("只列出最近修改的 {} 个。", self.listing.rows.len()));
        }
        if self.listing.partial > 0 {
            let limit = crate::load::size(satchel_core::TEXT_INDEX_LIMIT as u64);
            notes.push(format!("有 {} 个大文件只能搜到开头 {limit} 的内容。", self.listing.partial));
        }
        (!notes.is_empty()).then(|| notes.concat())
    }

    fn rows(&self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        if self.listing.rows.is_empty() {
            return self.no_rows(cx).into_any_element();
        }
        let sizes: Vec<_> = self.listing.rows.iter().map(|r| size(px(0.), r.height())).collect();
        // 太窄时先让出来源，保住文件名。
        let show_source = width >= px(400.);
        let list = v_virtual_list(cx.entity(), "rows", Rc::new(sizes), move |this, range, _, cx| {
            this.visible_rows(range, show_source, cx)
        });
        div()
            .id("file-list")
            .role(Role::ListBox)
            .aria_label("文件列表")
            .test_support()
            .key_context("FileList")
            .track_focus(&self.list_focus)
            .flex_1()
            .min_h_0()
            .relative()
            .on_action(cx.listener(|this, _: &Up, w, cx| this.move_selection(|i| i.saturating_sub(1), w, cx)))
            .on_action(cx.listener(|this, _: &Down, w, cx| this.move_selection(|i| i + 1, w, cx)))
            .on_action(cx.listener(|this, _: &PageUp, w, cx| this.move_selection(|i| i.saturating_sub(10), w, cx)))
            .on_action(cx.listener(|this, _: &PageDown, w, cx| this.move_selection(|i| i + 10, w, cx)))
            .on_action(cx.listener(|this, _: &First, w, cx| this.move_selection(|_| 0, w, cx)))
            .on_action(cx.listener(|this, _: &Last, w, cx| this.move_selection(|_| usize::MAX, w, cx)))
            .on_action(cx.listener(|this, _: &Open, w, cx| this.open_detail(w, cx)))
            .on_action(cx.listener(|this, _: &Right, w, cx| this.open_detail(w, cx)))
            .on_action(cx.listener(|this, _: &Delete, w, cx| {
                if this.selected_ids.len() > 1 {
                    this.batch_delete(w, cx);
                } else {
                    this.delete(w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Rename, w, cx| {
                if let Some(file) = this.preview.read(cx).file().cloned()
                    && this.selected.as_deref() == Some(file.id.as_str())
                {
                    this.relocate_file(file, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selected_ids = this.listing.rows.iter().map(|r| r.file.id.clone()).collect();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Left, w, cx| {
                if window_is_wide(w) && !this.prefs.nav_collapsed {
                    w.focus(&this.nav_focus, cx);
                }
            }))
            .child(list.track_scroll(&self.list_scroll))
            .vertical_scrollbar(&self.list_scroll)
            .child(focus_ring(&self.list_focus))
            .into_any_element()
    }

    fn visible_rows(
        &mut self,
        range: Range<usize>,
        show_source: bool,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement + use<>> {
        let c = colors(cx);
        let this_year = jiff::Zoned::now().year();
        let terms = &self.listing.terms;
        let shell = cx.entity().downgrade();
        let open_with = self.open_with.clone();
        range
            .filter_map(|i| Some((i, self.listing.rows.get(i)?)))
            .map(|(i, row)| {
                let file = row.file.clone();
                let on = self.selected.as_ref() == Some(&file.id) || self.selected_ids.contains(&file.id);
                let place = self.listing.location(&file);
                let lines = row.lines.iter().map(|(n, text)| {
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(div().flex_none().child(n.to_string()))
                        .child(div().flex_1().min_w_0().child(marked(text.clone(), terms, cx)))
                });
                let tag_pills = (!file.tags.is_empty()).then(|| {
                    let shown = file.tags.iter().take(3).map(|t| badge(t.clone(), cx));
                    div().flex().items_center().gap(px(4.)).children(shown)
                });
                let drag_ids = if self.selected_ids.contains(&file.id) && self.selected_ids.len() > 1 {
                    self.selected_ids.iter().cloned().collect::<Vec<_>>()
                } else {
                    vec![file.id.clone()]
                };
                let drag_label = if drag_ids.len() > 1 {
                    format!("移动 {} 个文件", drag_ids.len())
                } else {
                    format!("移动：{}", file.name)
                };
                let drag_payload = DragFiles { ids: drag_ids, label: drag_label };
                let file_id = file.id.clone();
                let file_menu = file.clone();
                let shell = shell.clone();
                let open_with = open_with.clone();
                let item = div()
                    .id(("row", i))
                    .role(Role::ListBoxOption)
                    .aria_label(file.name.clone())
                    .aria_selected(on)
                    .relative()
                    .h(row.height())
                    .w_full()
                    .px(px(14.))
                    .py(px(7.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(2.))
                    .border_b_1()
                    .border_color(c.line)
                    .cursor_pointer()
                    .hover(|s| s.bg(c.hover))
                    .when(on, |d| d.bg(c.selected).child(marker(cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(icon(file_icon(&file.name), cx).text_color(file_icon_color(&file.name, c.dark)))
                            .child(div().flex_1().min_w_0().font_weight(bold()).child(marked(
                                file.name.clone(),
                                terms,
                                cx,
                            )))
                            .child(
                                note(cx)
                                    .text_size(px(12.))
                                    .flex_none()
                                    .text_right()
                                    .child(short_time(&file, this_year)),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(26.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(note(cx).flex_1().min_w_0().truncate().text_size(px(12.)).child(
                                place.unwrap_or_else(|| file.usage.map_or_else(String::new, |u| u.as_str().to_owned())),
                            ))
                            .children(tag_pills)
                            .when(show_source, |d| d.child(badge(file.source.clone(), cx))),
                    )
                    .when(row.found, |d| d.child(note(cx).pl(px(26.)).children(lines)))
                    .on_drag(drag_payload, |drag: &DragFiles, _, _, cx| cx.new(|_| DragBadge(drag.label.clone())))
                    .on_click(cx.listener(move |this, e: &gpui_kit::ClickEvent, window, cx| {
                        if e.modifiers().control {
                            if !this.selected_ids.remove(&file_id) {
                                if let Some(prev) = this.selected.clone() {
                                    this.selected_ids.insert(prev);
                                }
                                this.selected_ids.insert(file_id.clone());
                            }
                            this.anchor_row = Some(i);
                            window.focus(&this.list_focus, cx);
                            cx.notify();
                            return;
                        }
                        if e.modifiers().shift {
                            let start = this.anchor_row.unwrap_or(i);
                            let (lo, hi) = (start.min(i), start.max(i));
                            this.selected_ids = this
                                .listing
                                .rows
                                .iter()
                                .skip(lo)
                                .take(hi - lo + 1)
                                .map(|r| r.file.id.clone())
                                .collect();
                            window.focus(&this.list_focus, cx);
                            cx.notify();
                            return;
                        }
                        this.selected_ids.clear();
                        this.anchor_row = Some(i);
                        if !this.select(Some(i), window, cx) {
                            return;
                        }
                        if window.viewport_size().width <= NARROW {
                            this.open_detail(window, cx);
                        } else {
                            window.focus(&this.list_focus, cx);
                            this.detail_open = true;
                        }
                    }))
                    .test_support();
                item.context_menu(move |menu, _, _| {
                    let opener = Opener::of(&file_menu.name, &open_with);
                    let (f1, f2, f3, f4, f5) =
                        (file_menu.clone(), file_menu.clone(), file_menu.clone(), file_menu.clone(), file_menu.clone());
                    let (s2, s3, s5) = (shell.clone(), shell.clone(), shell.clone());
                    menu.item(PopupMenuItem::new(opener.label()).on_click(move |_, _, _| {
                        _ = opener.run(&f1.path);
                    }))
                    .item(PopupMenuItem::new("改名、移动和标签").on_click(move |_, window, cx| {
                        _ = s2.update(cx, |this, cx| this.relocate_file(f2.clone(), window, cx));
                    }))
                    .item(PopupMenuItem::new("在文件管理器中打开").on_click(move |_, _, cx| {
                        _ = s3.update(cx, |this, cx| this.reveal_file_in_fm(&f3, cx));
                    }))
                    .item(PopupMenuItem::new("复制路径").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(f4.path.display().to_string()));
                    }))
                    .separator()
                    .item(PopupMenuItem::new("删除（移入回收站）").on_click(
                        move |_, window, cx| {
                            _ = s5.update(cx, |this, cx| this.delete_file(f5.clone(), window, cx));
                        },
                    ))
                })
            })
            .collect()
    }

    fn no_rows(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = self.finder.active();
        let filtered = self.listing.query.extra_filters() > 0 || self.listing.query.usage.is_some();
        let place = &self.listing.query.place;
        let sealed = self.overview.as_ref().and_then(|o| {
            let partly = || if filtered { None } else { place.partly_sealed(o) };
            place.sealed(o).or_else(partly)
        });
        let no_projects = self.overview.as_ref().is_some_and(|o| o.projects.is_empty() && o.files.is_empty());
        let mut label = None;
        let body = if let (Some(e), true) = (&self.finder.failed, searching) {
            blank("搜索没有完成", e.clone(), cx)
        } else if searching && self.finder.running {
            blank("正在搜索……", "", cx)
        } else if searching {
            let elsewhere = self.listing.query.place != Place::All && !self.finder.everywhere;
            blank("没有找到", if elsewhere { "换个词，或扩大到全部项目。" } else { "换个词试试。" }, cx)
        } else if let Some((dir, why)) = sealed {
            let hint = format!("{}：{}。里面的文件没有改动，修好后会自动出现。", printable(dir), printable(why));
            label = Some(hint.clone());
            blank("这里的文件暂时读不了", hint, cx)
        } else if filtered {
            blank("没有符合条件的文件", "换一个用途，或清除筛选。", cx).child(
                button("reset-filter", "显示全部").mt(px(8.)).on_click(cx.listener(|this, _, window, cx| {
                    this.change_query(
                        |q| {
                            q.usage = None;
                            q.clear_extra();
                        },
                        window,
                        cx,
                    );
                })),
            )
        } else if no_projects {
            blank("还没有登记项目", "先登记项目，再存入它的资料。也可以在代码目录里用命令行登记：", cx)
                .child(command("satchel project register --client 客户名 --name 项目名", cx))
                .child(
                    button("first-project", "登记项目")
                        .primary()
                        .mt(px(8.))
                        .on_click(cx.listener(|this, _, window, cx| this.register(None, window, cx))),
                )
        } else {
            blank("这里还没有文件", "把文件拖进窗口，或点上方“新增”。也可以用命令行存入：", cx)
                .child(command("satchel add 文件路径", cx))
        };
        let body = body.id("no-rows").when_some(label, |d, label| d.aria_label(label)).test_support();
        div().track_focus(&self.list_focus).flex_1().overflow_y_scrollbar().child(body)
    }

    fn footer(&self, medium: bool, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let counts = self.overview.as_ref().map(|o| format!("{} 个文件，{} 个项目", o.files.len(), o.projects.len()));
        let root = self.overview.as_ref().map(|o| o.root.display().to_string());
        let all = self.every_notice().len();
        let search_on = self.search_open || self.finder.active();
        let state = if let Some(trouble) = &self.trouble {
            Some(format!("{trouble}（会自动再试）"))
        } else if !self.live && self.overview.is_some() {
            Some(format!("系统不允许监视这么多目录，改为每 {} 秒检查一次", POLL.as_secs()))
        } else {
            None
        };
        note(cx)
            .flex_none()
            .h(px(34.))
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(8.))
            .border_t_1()
            .border_color(c.line)
            .bg(c.band)
            .overflow_hidden()
            .whitespace_nowrap()
            .when(medium, |d| {
                d.child(
                    Button::new("menu")
                        .ghost()
                        .size(px(26.))
                        .icon(IconName::Menu)
                        .tooltip("目录")
                        .accessibility_label("目录")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.nav_open = !this.nav_open;
                            if this.nav_open {
                                window.focus(&this.nav_focus, cx);
                            }
                            cx.notify();
                        })),
                )
            })
            .when(!medium, |d| {
                d.child(
                    Button::new("toggle-nav")
                        .ghost()
                        .size(px(26.))
                        .icon(IconName::PanelLeft)
                        .tooltip("折叠/展开目录栏 (Ctrl+B)")
                        .accessibility_label("折叠或展开目录栏")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_nav(cx))),
                )
            })
            .children(counts.map(|t| div().id("counts").aria_label(t.clone()).test_support().flex_none().child(t)))
            .when(!narrow, |d| d.children(root.map(|r| div().min_w_0().truncate().child(r))))
            .children(
                state.map(|s| div().id("trouble").test_support().min_w_0().truncate().text_color(c.danger).child(s)),
            )
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .when(all > 0, |d| {
                        d.child(
                            Button::new("all-notices")
                                .ghost()
                                .h(px(24.))
                                .xsmall()
                                .label(format!("{all} 条提示"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_all_notices = !this.show_all_notices;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("open-search")
                            .ghost()
                            .size(px(26.))
                            .icon(IconName::Search)
                            .selected(search_on)
                            .tooltip("搜索文件名和正文 (Ctrl+K)")
                            .accessibility_label("搜索文件名和正文")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.search_open && !this.finder.active() {
                                    this.leave_search(window, cx);
                                } else {
                                    this.open_search(window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("shortcuts-help")
                            .ghost()
                            .size(px(26.))
                            .icon(IconName::Keyboard)
                            .tooltip("快捷键速查 (Ctrl+/)")
                            .accessibility_label("快捷键速查")
                            .on_click(|_, window, cx| ShortcutsDialog::open(window, cx)),
                    ),
            )
    }

    fn obstacle(&self, problem: &Problem, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let body = div().max_w(px(720.)).flex().flex_col().gap(px(12.)).items_start();
        let title = |t: &'static str| div().text_size(px(22.)).font_weight(bold()).child(t);
        let retry = button("retry", "重新检查").on_click(cx.listener(|this, _, _, _| this.request_refresh()));
        let body = match problem {
            Problem::NotConfigured(path) => {
                let path = printable(&path.display().to_string());
                let form = body
                    .child(title("还没有设置存放目录"))
                    .child("Satchel 要知道把资料放在哪里。先建一个空目录，例如：")
                    .child(command("mkdir -p ~/satchel", cx))
                    .children(self.setup.clone())
                    .child(note(cx).child(format!("选好后会写进配置文件 {path}，以后可以在“设置”里更换。")));
                return self.obstacle_page(form).into_any_element();
            }
            Problem::BadConfig(message) => body
                .child(title("配置文件有错误"))
                // 解析错误用箭头指出位置，等宽才对得准。
                .child(
                    div()
                        .font_family(gpui_kit::component::Theme::global(cx).mono_font_family.clone())
                        .child(message.trim_end().to_owned()),
                )
                .child(div().text_color(c.muted).child("改好保存后，这里会自动恢复。")),
            Problem::BadRoot(message) | Problem::Busy(message) => body
                .child(title("存放目录现在不能用"))
                .child(message.clone())
                .when(matches!(problem, Problem::BadRoot(_)), |d| {
                    let config = satchel_core::Config::location().map(|p| p.display().to_string());
                    d.children(config.ok().map(|path| {
                        format!(
                            "如果是你自己把整个目录移到了别处，把配置文件 {} 里的 root 改成新位置。",
                            printable(&path)
                        )
                    }))
                })
                .child(div().text_color(c.muted).child("恢复后这里会自动刷新，资料没有被改动。")),
        };
        self.obstacle_page(body.child(retry)).into_any_element()
    }

    fn obstacle_page(&self, body: Div) -> impl IntoElement + use<> {
        div()
            .track_focus(&self.list_focus)
            .size_full()
            .overflow_y_scrollbar()
            .px(px(40.))
            .py(px(32.))
            .child(body.id("obstacle").role(Role::Alert).test_support())
    }
}

/// 一直存在、每次扫描都会重新发现的情况。
fn lasting_notices(overview: &Overview) -> Vec<Warning> {
    let broken = overview.broken_projects.iter().map(|b| Warning {
        path: b.name.to_string(),
        message: b.message.clone(),
        urgent: true,
    });
    let trash = overview.unreadable_trash.iter().map(|t| Warning {
        path: String::new(),
        message: format!("回收站条目 {} 读不出来，没有改动它。内容在 {}", t.trash_id, t.directory.display()),
        urgent: false,
    });
    let old = overview.trash.iter().filter(|t| trash::is_old(t)).count();
    let old = (old > 0).then(|| Warning {
        path: String::new(),
        message: format!("回收站里有 {old} 个文件删除超过 {} 天了，可以打开回收站清理", trash::OLD_DAYS),
        urgent: false,
    });
    broken.chain(overview.warnings.iter().cloned()).chain(trash).chain(old).collect()
}

/// 正在看的文件不见了的原因。读不了和被删除是两回事。
fn why_gone(overview: &Overview, file: &FileInfo) -> String {
    let path = file.path.strip_prefix(&overview.root).ok().and_then(Path::to_str).unwrap_or_default();
    let unreadable = overview.warnings.iter().find(|w| w.urgent && !w.path.is_empty() && is_under(path, &w.path));
    unreadable.map_or_else(|| "它可能被删除了，或者正在被移动。".into(), notice_text)
}

fn notice_text(warning: &Warning) -> String {
    if warning.path.is_empty() {
        printable(&warning.message)
    } else {
        format!("{}：{}", printable(&warning.path), printable(&warning.message))
    }
}

/// 选中项左侧的竖条。
fn marker(cx: &App) -> Div {
    div().absolute().left_0().top_0().bottom_0().w(px(3.)).bg(colors(cx).accent)
}

/// 可以复制的一行命令。
fn command(text: &'static str, cx: &App) -> impl IntoElement {
    let c = colors(cx);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .px(px(10.))
                .py(px(4.))
                .border_1()
                .border_color(c.strong_line)
                .bg(c.band)
                .font_family(gpui_kit::component::Theme::global(cx).mono_font_family.clone())
                .text_size(theme::SMALL)
                .child(text),
        )
        .child(tool(SharedString::from(format!("copy-{text}")), "复制", None).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
        }))
}

fn short_time(file: &FileInfo, this_year: i16) -> String {
    let time = file.changed_at.to_zoned(jiff::tz::TimeZone::system());
    time.strftime(if time.year() == this_year { "%m-%d %H:%M" } else { "%Y-%m-%d" }).to_string()
}

fn window_is_wide(window: &Window) -> bool {
    window.viewport_size().width > MEDIUM
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let width = window.viewport_size().width;
        let medium = width <= MEDIUM;
        let narrow = width <= NARROW;
        let ready = self.overview.is_some();
        let show_nav = !medium && !self.prefs.nav_collapsed;
        let show_rail = !medium && self.prefs.nav_collapsed;
        let nav_width = px(self.prefs.nav_width);
        let left_taken = if show_nav {
            nav_width
        } else if show_rail {
            px(48.)
        } else {
            px(0.)
        };
        let list_width = match (narrow, self.prefs.list_width) {
            (true, _) => width,
            (false, Some(w)) => px(w),
            (false, None) => (width - left_taken) * (1. / 2.15),
        }
        .max(px(260.))
        .min((width - left_taken - px(240.)).max(px(260.)));
        self.preview.update(cx, |p, _| p.alone = narrow);

        let nav_splitter = |cx: &mut Context<Self>| {
            div()
                .id("split-nav")
                .w(px(5.))
                .h_full()
                .flex_none()
                .cursor(CursorStyle::ResizeLeftRight)
                .hover(|s| s.bg(c.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.dragging = Some(Splitter::Nav);
                        cx.notify();
                    }),
                )
        };
        let list_splitter = |cx: &mut Context<Self>| {
            div()
                .id("split-list")
                .w(px(5.))
                .h_full()
                .flex_none()
                .cursor(CursorStyle::ResizeLeftRight)
                .border_l_1()
                .border_color(c.line)
                .hover(|s| s.bg(c.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.dragging = Some(Splitter::List);
                        cx.notify();
                    }),
                )
        };

        let main = if let Some(problem) = self.problem.clone() {
            self.obstacle(&problem, cx)
        } else if !ready {
            blank("正在读取存放目录……", "", cx).id("starting").test_support().into_any_element()
        } else if self.page != Page::Files {
            let page = match self.page {
                Page::Projects => self.projects.clone().into_any_element(),
                Page::Settings => self.settings.clone().into_any_element(),
                _ => self.trash.clone().into_any_element(),
            };
            div()
                .size_full()
                .flex()
                .when(show_nav, |d| {
                    d.child(div().w(nav_width).h_full().flex_none().child(self.nav(false, cx))).child(nav_splitter(cx))
                })
                .when(show_rail, |d| d.child(self.nav_rail(cx)))
                .child(div().track_focus(&self.list_focus).flex_1().min_w_0().h_full().child(page))
                .into_any_element()
        } else {
            let show_list = !narrow || !self.detail_open;
            let show_detail = !narrow || self.detail_open;
            let detail = match &self.gone {
                Some(Gone { name, why, .. }) => {
                    let text = format!("“{}”现在看不到了", printable(name));
                    let back = button("back", "返回").mt(px(8.)).on_click(cx.listener(|this, _, window, cx| {
                        this.detail_open = false;
                        window.focus(&this.list_focus, cx);
                        cx.notify();
                    }));
                    let page = blank(text, why.clone(), cx).id("gone").aria_label(why.clone()).test_support();
                    // 窄窗口里没有列表，焦点和返回都要由这一页接住。
                    page.when(narrow, |d| d.track_focus(&self.list_focus).child(back)).into_any_element()
                }
                None => self.preview.clone().into_any_element(),
            };
            div()
                .size_full()
                .flex()
                .when(show_nav, |d| {
                    d.child(div().w(nav_width).h_full().flex_none().child(self.nav(false, cx))).child(nav_splitter(cx))
                })
                .when(show_rail, |d| d.child(self.nav_rail(cx)))
                .when(show_list, |d| {
                    d.child(
                        div()
                            .h_full()
                            .map(|d| if narrow { d.flex_1() } else { d.w(list_width).flex_none() })
                            .min_w_0()
                            .child(self.list(list_width, cx)),
                    )
                })
                .when(!narrow, |d| d.child(list_splitter(cx)))
                .when(show_detail, |d| d.child(div().flex_1().min_w_0().h_full().child(detail)))
                .into_any_element()
        };
        let drawer = medium && self.nav_open && ready;
        div()
            .id("satchel")
            .key_context("Satchel")
            .size_full()
            .flex()
            .flex_col()
            .bg(c.paper)
            .text_color(c.ink)
            .text_size(px((15. * self.prefs.font_scale).round()))
            .line_height(px((22. * self.prefs.font_scale).round()))
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let Some(which) = this.dragging else { return };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.dragging = None;
                    this.prefs.save();
                    return;
                }
                let x = f32::from(e.position.x);
                match which {
                    Splitter::Nav => {
                        this.prefs.nav_width = x.clamp(170., 420.);
                    }
                    Splitter::List => {
                        let nav_offset = if show_nav {
                            this.prefs.nav_width + 5.
                        } else if show_rail {
                            48.
                        } else {
                            0.
                        };
                        this.prefs.list_width = Some((x - nav_offset).clamp(260., 680.));
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging.take().is_some() {
                        this.prefs.save();
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| this.open_search(window, cx)))
            .on_action(cx.listener(|this, _: &FocusList, window, cx| this.enter_list(window, cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.preview.update(cx, |p, cx| p.open_find(window, cx));
            }))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.preview.update(cx, |p, cx| p.step(true, cx))))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.preview.update(cx, |p, cx| p.step(false, cx))))
            .on_action(
                cx.listener(|this, _: &OpenExternal, _, cx| this.preview.update(cx, |p, cx| p.open_external(cx))),
            )
            .on_action(cx.listener(|this, _: &Refresh, _, _| this.request_refresh()))
            .on_action(cx.listener(|this, _: &Save, window, cx| this.preview.update(cx, |p, cx| p.save(window, cx))))
            .on_action(cx.listener(|this, _: &Add, window, cx| this.add(window, cx)))
            .on_action(cx.listener(|this, _: &PasteFile, window, cx| this.paste(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleNav, _, cx| this.toggle_nav(cx)))
            .on_action(cx.listener(|_, _: &ShowShortcuts, window, cx| ShortcutsDialog::open(window, cx)))
            // 刚按过键时，GPUI 不认悬停，拖进来的文件会没有反应；补一次鼠标移动让它切换过来。
            .on_drag_move(|e: &DragMoveEvent<ExternalPaths>, window, cx| {
                if window.last_input_was_keyboard() {
                    let moved = e.event.clone();
                    window.defer(cx, |window, cx| _ = window.dispatch_event(PlatformInput::MouseMove(moved), cx));
                }
            })
            // 框住整个窗口，看得出松手就会存进来。
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_2().border_color(colors(cx).accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.add_files(paths.paths().to_vec(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &Close, window, cx| this.close(window, cx)))
            .children(self.notices(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(main)
                    // 提示条在抽屉下面，不挡住里面的按钮。
                    .children(self.toast(cx))
                    .when(drawer, |d| {
                        d.child(div().id("drawer-backdrop").absolute().inset_0().occlude().on_click(cx.listener(
                            |this, _, _, cx| {
                                this.nav_open = false;
                                cx.notify();
                            },
                        )))
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(270.))
                                .occlude()
                                .child(self.nav(true, cx)),
                        )
                    }),
            )
            .child(self.footer(medium, narrow, cx))
    }
}
